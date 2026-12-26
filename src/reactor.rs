use crate::{Result, canonicalize_clean, user_home};
use quick_xml::{Reader, events::Event};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Component, Path, PathBuf},
    rc::Rc,
    time::SystemTime,
};

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ParentRef {
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    relative_path: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Dep {
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    scope: String,
    #[serde(rename = "type")]
    dep_type: String,
    classifier: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct Dependencies {
    #[serde(default)]
    dependency: Vec<Dep>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DependencyManagement {
    dependencies: Dependencies,
}

#[derive(Clone, Default, Deserialize)]
struct Modules {
    #[serde(default)]
    module: Vec<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Resource {
    directory: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
struct Resources {
    #[serde(default)]
    resource: Vec<Resource>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Build {
    source_directory: Option<String>,
    resources: Resources,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Pom {
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    packaging: String,
    properties: HashMap<String, String>,
    parent: Option<ParentRef>,
    modules: Modules,
    dependency_management: DependencyManagement,
    dependencies: Dependencies,
    build: Build,
}

struct PomNode {
    dir: PathBuf,
    raw_bytes: Vec<u8>,
    pom: Pom,
    eff_group: Option<String>,
    eff_version: Option<String>,
}

impl PomNode {
    fn is_pom_packaging(&self) -> bool {
        self.pom.packaging.trim() == "pom"
    }

    fn is_jar_packaging(&self) -> bool {
        matches!(self.pom.packaging.trim(), "" | "jar")
    }

    fn coord(&self) -> Option<(String, String, String)> {
        let g = self.eff_group.as_ref()?.trim();
        let a = self.pom.artifact_id.trim();
        let v = self.eff_version.as_ref()?.trim();
        if g.is_empty() || a.is_empty() || v.is_empty() {
            return None;
        }
        Some((g.to_string(), a.to_string(), v.to_string()))
    }

    /// 仅当自身无 `<modules>`（纯父 POM / BOM）时，才可安全并入单次 `-pl` 批量安装；
    /// 含子模块的聚合 POM 回退单独 `-N install`，彻底避免 Reactor 在模型加载期展开未选中子模块引发冲突。
    fn can_batch_pom(&self) -> bool {
        self.coord().is_some() && self.pom.modules.module.iter().all(|m| m.trim().is_empty())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildReason {
    Missing,
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingModule {
    pub group_id: String,
    pub artifact_id: String,
    pub dir: PathBuf,
    pub reason: BuildReason,
    pub can_batch: bool,
    pub clean: bool,
}

#[derive(Debug, Default)]
pub struct DependencyPlan {
    /// 按拓扑层级分组的待安装本地父 POM / BOM：前一层必须先于后一层安装。
    pub pom_layers: Vec<Vec<PendingModule>>,
    pub jars: Vec<PendingModule>,
    pub state: BuildState,
}

impl DependencyPlan {
    pub fn is_empty(&self) -> bool {
        self.pom_layers.is_empty() && self.jars.is_empty()
    }

    pub fn pom_count(&self) -> usize {
        self.pom_layers.iter().map(Vec::len).sum()
    }

    pub fn all_poms(&self) -> Vec<PendingModule> {
        self.pom_layers.iter().flatten().cloned().collect()
    }
}

fn read_pom_file(pom_file: &Path) -> Result<(Vec<u8>, Pom)> {
    let raw_bytes = fs::read(pom_file)?;
    let xml = String::from_utf8_lossy(&raw_bytes);
    let pom: Pom = quick_xml::de::from_str(xml.trim_start_matches('\u{feff}'))?;
    Ok((raw_bytes, pom))
}

fn read_node(pom_file: &Path) -> Result<Rc<PomNode>> {
    let (raw_bytes, pom) = read_pom_file(pom_file)?;
    let eff_group = pom
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            pom.parent
                .as_ref()
                .and_then(|p| p.group_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    let eff_version = pom
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            pom.parent
                .as_ref()
                .and_then(|p| p.version.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);
    let dir = pom_file.parent().ok_or("缺少 POM 所在目录")?.to_path_buf();
    Ok(Rc::new(PomNode {
        dir,
        raw_bytes,
        pom,
        eff_group,
        eff_version,
    }))
}

fn resolve_pom_file(base: &Path, rel: &str) -> Option<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cand = base.join(trimmed);
    let pom = if cand.is_dir() {
        cand.join("pom.xml")
    } else {
        cand
    };
    if !pom.is_file() {
        return None;
    }
    canonicalize_clean(&pom).ok()
}

pub fn validate_module(dir: &Path) -> Result<()> {
    application(dir).map(|_| ())
}

fn parse_idea_maven_files(
    misc_xml: &Path,
    project_root: &Path,
    scope_root: Option<&Path>,
) -> Vec<PathBuf> {
    let Ok(content) = fs::read_to_string(misc_xml) else {
        return Vec::new();
    };
    let mut reader = Reader::from_str(content.trim_start_matches('\u{feff}'));
    reader.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut in_maven = false;
    let mut maven_depth = 0usize;
    let mut depth = 0usize;
    let mut files = Vec::new();
    let root_str = project_root.to_string_lossy();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                depth += 1;
                let name = e.name();
                if name.as_ref() == "component" {
                    let is_mgr = e
                        .try_get_attribute("name")
                        .ok()
                        .flatten()
                        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
                        .is_some_and(|v| v == "MavenProjectsManager");
                    if is_mgr {
                        in_maven = true;
                        maven_depth = depth;
                    }
                } else if in_maven
                    && name.as_ref() == "option"
                    && let Some(val) =
                        e.try_get_attribute("value").ok().flatten().and_then(|a| {
                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()
                        })
                    && val.ends_with("pom.xml")
                {
                    let replaced = val.replace("$PROJECT_DIR$", &root_str);
                    let p = Path::new(&replaced);
                    let joined = if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        project_root.join(p)
                    };
                    if let Ok(canon) = canonicalize_clean(&joined)
                        && canon.is_file()
                        && canon.starts_with(project_root)
                        && scope_root.is_none_or(|r| canon.starts_with(r))
                    {
                        files.push(canon);
                    }
                }
            }
            Ok(Event::End(_)) => {
                if in_maven && depth == maven_depth {
                    in_maven = false;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => (),
        }
        buf.clear();
    }
    files
}

// 仅用于关联损坏 POM 的诊断。读取出错前的顶层坐标，绝不使用残缺模型构建。
fn broken_coord(path: &Path) -> Option<(String, String, String)> {
    let xml = fs::read_to_string(path).ok()?;
    let mut reader = Reader::from_str(&xml);
    let mut depth = 0;
    let (mut g, mut a, mut v) = (None, None, None);
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(e)
                if depth == 1
                    && matches!(
                        e.local_name().as_ref(),
                        "groupId" | "artifactId" | "version"
                    ) =>
            {
                let text = reader.read_text(e.name()).ok()?.trim().to_owned();
                match e.local_name().as_ref() {
                    "groupId" => g = Some(text),
                    "artifactId" => a = Some(text),
                    _ => v = Some(text),
                }
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Eof => break,
            _ => (),
        }
    }
    Some((g?, a?, v?))
}

fn expand_poms(
    seeds: Vec<PathBuf>,
    scope_root: Option<&Path>,
    errors: &mut BTreeMap<PathBuf, String>,
) -> BTreeMap<PathBuf, Rc<PomNode>> {
    let mut nodes = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from(seeds);

    while let Some(pom_file) = queue.pop_front() {
        if !seen.insert(pom_file.clone())
            || !pom_file.is_file()
            || scope_root.is_some_and(|r| !pom_file.starts_with(r))
        {
            continue;
        }
        let node = match read_node(&pom_file) {
            Ok(node) => node,
            Err(e) => {
                errors.insert(pom_file, e.to_string());
                continue;
            }
        };
        let dir = node.dir.clone();
        for m in &node.pom.modules.module {
            if let Some(canon) = resolve_pom_file(&dir, m)
                && scope_root.is_none_or(|r| canon.starts_with(r))
                && !seen.contains(&canon)
            {
                queue.push_back(canon);
            }
        }
        if let Some(ref parent) = node.pom.parent {
            let rp = parent.relative_path.as_deref().unwrap_or("../pom.xml");
            if let Some(canon) = resolve_pom_file(&dir, rp)
                && scope_root.is_none_or(|r| canon.starts_with(r))
                && !seen.contains(&canon)
            {
                queue.push_back(canon);
            }
        }
        nodes.insert(dir, node);
    }
    nodes
}

fn discover_project_poms(
    web: &Path,
    scope_root: Option<&Path>,
    errors: &mut BTreeMap<PathBuf, String>,
) -> BTreeMap<PathBuf, Rc<PomNode>> {
    let home = user_home().ok();
    let mut nodes: Option<BTreeMap<PathBuf, Rc<PomNode>>> = None;

    // 1. 优先读取所属 IDEA 项目的 .idea/misc.xml；遇到多级 .idea 时不提前中断，
    //    合并所有包含当前 web 模块的清单（内层优先保留，外层补充跨目录组件）。
    for anc in web.ancestors().skip(1).take(6) {
        if home.as_deref() == Some(anc) || scope_root.is_some_and(|r| !anc.starts_with(r)) {
            break;
        }
        let misc = anc.join(".idea").join("misc.xml");
        if misc.is_file() {
            let found = parse_idea_maven_files(&misc, anc, scope_root);
            if !found.is_empty() {
                let expanded = expand_poms(found, scope_root, errors);
                if expanded.contains_key(web) {
                    let target = nodes.get_or_insert_with(BTreeMap::new);
                    for (dir, node) in expanded {
                        target.entry(dir).or_insert(node);
                    }
                }
            }
        }
    }

    let mut seed_poms = Vec::new();
    // 2. 无命中 IDEA 清单时，向上寻找覆盖 web 的最高层聚合 POM。
    if nodes.is_none() {
        let mut highest_agg = None;
        for anc in web.ancestors().skip(1).take(4) {
            if home.as_deref() == Some(anc) || scope_root.is_some_and(|r| !anc.starts_with(r)) {
                break;
            }
            let pom_file = anc.join("pom.xml");
            if pom_file.is_file()
                && let Ok(node) = read_node(&pom_file)
                && !node.pom.modules.module.is_empty()
            {
                highest_agg = Some(pom_file);
            }
        }
        if let Some(agg) = highest_agg {
            seed_poms.push(agg);
        }
    }

    // 3. 始终补充 web 直接同级目录（兼容新建但尚未导入 IDEA 的平级组件）。
    if let Some(base) = web.parent()
        && scope_root.is_none_or(|r| base.starts_with(r))
        && let Ok(entries) = fs::read_dir(base)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_symlink() {
                continue;
            }
            if let Some(canon) = resolve_pom_file(&p, "pom.xml")
                && scope_root.is_none_or(|r| canon.starts_with(r))
            {
                seed_poms.push(canon);
            }
        }
    }

    if let Some(web_pom) = resolve_pom_file(web, "pom.xml") {
        seed_poms.push(web_pom);
    }

    match nodes {
        Some(mut existing) => {
            let extra_seeds: Vec<PathBuf> = seed_poms
                .into_iter()
                .filter(|p| p.parent().is_none_or(|d| !existing.contains_key(d)))
                .collect();
            if !extra_seeds.is_empty() {
                for (dir, node) in expand_poms(extra_seeds, scope_root, errors) {
                    existing.entry(dir).or_insert(node);
                }
            }
            existing
        }
        None => expand_poms(seed_poms, scope_root, errors),
    }
}

fn repo_artifact_dir(
    local_repo: &Path,
    group_id: &str,
    artifact_id: &str,
    version: &str,
) -> PathBuf {
    let mut dir = local_repo.to_path_buf();
    for seg in group_id.split('.') {
        if !seg.is_empty() {
            dir.push(seg);
        }
    }
    dir.push(artifact_id);
    dir.push(version);
    dir
}

/// 按 `${key}` 定位做 O(1) 查表替换，避免遍历整个 properties 表分配临时字符串。
fn resolve_props(raw: &str, props: &HashMap<String, String>, node: &PomNode) -> String {
    let mut val = raw.trim().to_string();
    for _ in 0..8 {
        if !val.contains("${") {
            break;
        }
        let mut out = String::with_capacity(val.len());
        let mut rest = val.as_str();
        let mut changed = false;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + 2..];
            let Some(end) = after_open.find('}') else {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            };
            let key = &after_open[..end];
            let replacement = match key {
                "project.version" | "pom.version" => node.eff_version.as_deref(),
                "project.groupId" | "pom.groupId" => node.eff_group.as_deref(),
                "project.parent.version" => node
                    .pom
                    .parent
                    .as_ref()
                    .and_then(|p| p.version.as_deref())
                    .map(str::trim),
                "project.parent.groupId" => node
                    .pom
                    .parent
                    .as_ref()
                    .and_then(|p| p.group_id.as_deref())
                    .map(str::trim),
                _ => props.get(key).map(|s| s.trim()),
            };
            if let Some(rep) = replacement
                && !rep.is_empty()
            {
                out.push_str(rep);
                changed = true;
            } else {
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
            rest = &after_open[end + 1..];
        }
        out.push_str(rest);
        if !changed {
            break;
        }
        val = out;
    }
    val
}

// Maven 以 groupId、artifactId、type、classifier 区分依赖，缺省 type 为 jar。
type DepKey = (String, String, String, String);

impl Dep {
    fn resolved(&self, props: &HashMap<String, String>, node: &PomNode) -> Self {
        let resolve = |s: &str| resolve_props(s, props, node);
        Self {
            group_id: self.group_id.as_deref().map(resolve),
            artifact_id: resolve(&self.artifact_id),
            version: self.version.as_deref().map(resolve),
            scope: resolve(&self.scope),
            dep_type: resolve(&self.dep_type),
            classifier: self.classifier.as_deref().map(resolve),
        }
    }

    fn key(&self) -> DepKey {
        (
            self.group_id.clone().unwrap_or_default(),
            self.artifact_id.clone(),
            if self.dep_type.is_empty() {
                "jar".into()
            } else {
                self.dep_type.clone()
            },
            self.classifier.clone().unwrap_or_default(),
        )
    }

    fn inherit(&mut self, defaults: &Self) {
        if self.version.as_deref().is_none_or(str::is_empty) {
            self.version.clone_from(&defaults.version);
        }
        if self.scope.is_empty() {
            self.scope.clone_from(&defaults.scope);
        }
    }
}

#[derive(Clone, Default)]
struct EffectiveEnv {
    props: HashMap<String, String>,
    dep_mgmt: HashMap<DepKey, Dep>,
    /// 自身与 `<parent>` 链上直接声明的有效 `<dependencies>`（不从 `scope=import` BOM 继承）。
    deps: Vec<Dep>,
    local_poms: BTreeSet<PathBuf>,
    /// 当前节点自身直接 `scope=import` 引入的本地 BOM 目录，供拓扑排序使用。
    direct_local_boms: BTreeSet<PathBuf>,
}

struct Resolver<'a> {
    local_repo: &'a Path,
    nodes: &'a BTreeMap<PathBuf, Rc<PomNode>>,
    by_coord: HashMap<(String, String, String), PathBuf>,
    repo_cache: HashMap<(String, String, String), Option<Rc<PomNode>>>,
    env_cache: HashMap<(String, String, String), Rc<EffectiveEnv>>,
    in_progress: BTreeSet<(String, String, String)>,
}

const MAX_BOM_DEPTH: usize = 8;

fn common_prefix_len(a: &Path, b: &Path) -> usize {
    a.components()
        .zip(b.components())
        .take_while(|(x, y)| x == y)
        .count()
}

fn is_build_dep(dep: &Dep) -> bool {
    matches!(dep.scope.trim(), "" | "compile" | "runtime" | "provided")
        && matches!(dep.dep_type.trim(), "" | "jar" | "pom")
        && dep
            .classifier
            .as_deref()
            .is_none_or(|c| c.trim().is_empty())
}

impl<'a> Resolver<'a> {
    fn new(web: &Path, local_repo: &'a Path, nodes: &'a BTreeMap<PathBuf, Rc<PomNode>>) -> Self {
        let mut by_coord: HashMap<(String, String, String), PathBuf> = HashMap::new();
        for (dir, node) in nodes {
            if let Some(coord) = node.coord() {
                match by_coord.entry(coord) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(dir.clone());
                    }
                    std::collections::hash_map::Entry::Occupied(mut e) => {
                        // 相同坐标出现在多个目录时，优先保留与当前 web 共享路径前缀更长（更邻近）的模块。
                        if common_prefix_len(web, dir) > common_prefix_len(web, e.get()) {
                            e.insert(dir.clone());
                        }
                    }
                }
            }
        }
        Self {
            local_repo,
            nodes,
            by_coord,
            repo_cache: HashMap::new(),
            env_cache: HashMap::new(),
            in_progress: BTreeSet::new(),
        }
    }

    fn read_repo_pom(&mut self, g: &str, a: &str, v: &str) -> Option<Rc<PomNode>> {
        let key = (g.to_string(), a.to_string(), v.to_string());
        if let Some(cached) = self.repo_cache.get(&key) {
            return cached.clone();
        }
        let pom_file = repo_artifact_dir(self.local_repo, g, a, v).join(format!("{a}-{v}.pom"));
        let loaded = pom_file
            .is_file()
            .then(|| read_node(&pom_file).ok())
            .flatten();
        self.repo_cache.insert(key, loaded.clone());
        loaded
    }

    fn find_local_parent(&self, node: &PomNode) -> Option<PathBuf> {
        let parent = node.pom.parent.as_ref()?;
        let pg = parent.group_id.as_deref()?.trim();
        let pa = parent.artifact_id.trim();
        let pv = parent.version.as_deref()?.trim();
        if pg.is_empty() || pa.is_empty() || pv.is_empty() {
            return None;
        }
        let rp = parent.relative_path.as_deref().unwrap_or("../pom.xml");
        if let Some(canon) = resolve_pom_file(&node.dir, rp)
            && let Some(dir) = canon.parent()
            && let Some(loc) = self.nodes.get(dir)
            && loc.coord().as_ref() == Some(&(pg.to_string(), pa.to_string(), pv.to_string()))
        {
            return Some(dir.to_path_buf());
        }
        self.by_coord
            .get(&(pg.to_string(), pa.to_string(), pv.to_string()))
            .cloned()
    }

    fn effective_env(&mut self, node: &Rc<PomNode>, depth: usize) -> Rc<EffectiveEnv> {
        self.effective_env_checked(node, depth).0
    }

    fn effective_env_checked(
        &mut self,
        node: &Rc<PomNode>,
        depth: usize,
    ) -> (Rc<EffectiveEnv>, bool) {
        let cache_key = node.coord();
        if let Some(ref key) = cache_key {
            if let Some(cached) = self.env_cache.get(key) {
                return (Rc::clone(cached), true);
            }
            if !self.in_progress.insert(key.clone()) {
                return (Rc::new(EffectiveEnv::default()), false);
            }
        }

        let mut complete = true;
        let mut env = EffectiveEnv::default();
        let mut chain: Vec<Rc<PomNode>> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut cur = Some(Rc::clone(node));
        while let Some(item) = cur {
            if chain.len() >= 10 {
                complete = false;
                break;
            }
            let key = item.coord().unwrap_or_else(|| {
                (
                    String::new(),
                    item.dir.to_string_lossy().into_owned(),
                    String::new(),
                )
            });
            if !seen.insert(key) {
                complete = false;
                break;
            }
            let local_parent = if self.nodes.contains_key(&item.dir) {
                self.find_local_parent(&item)
            } else {
                item.pom.parent.as_ref().and_then(|p| {
                    let g = p.group_id.as_deref()?.trim().to_string();
                    let a = p.artifact_id.trim().to_string();
                    let v = p.version.as_deref()?.trim().to_string();
                    self.by_coord.get(&(g, a, v)).cloned()
                })
            };
            let next_parent = item.pom.parent.clone();
            chain.push(item);
            if let Some(pdir) = local_parent {
                if let Some(pnode) = self.nodes.get(&pdir) {
                    if pnode.is_pom_packaging() {
                        env.local_poms.insert(pdir);
                    }
                    cur = Some(Rc::clone(pnode));
                } else {
                    cur = None;
                }
            } else if let Some(ref p) = next_parent
                && let (Some(g), Some(v)) = (p.group_id.as_deref(), p.version.as_deref())
            {
                cur = self.read_repo_pom(g.trim(), p.artifact_id.trim(), v.trim());
            } else {
                cur = None;
            }
        }

        for item in chain.iter().rev() {
            for (k, v) in &item.pom.properties {
                env.props.insert(k.clone(), v.trim().to_string());
            }
        }

        // Maven 先合并子项目与父项目显式声明，再按导入顺序填补 BOM 默认值。
        let mut imported = HashMap::new();
        let mut direct = BTreeMap::<DepKey, Dep>::new();
        for (idx, item) in chain.iter().enumerate() {
            // 继承的表达式在子项目中展开。导入 BOM 会递归使用 BOM 自己的项目上下文。
            for dep in &item.pom.dependencies.dependency {
                let dep = dep.resolved(&env.props, node);
                direct
                    .entry(dep.key())
                    .and_modify(|d| d.inherit(&dep))
                    .or_insert(dep);
            }
            for dm in &item.pom.dependency_management.dependencies.dependency {
                let dm = dm.resolved(&env.props, node);
                if dm.scope != "import" || dm.dep_type != "pom" {
                    env.dep_mgmt
                        .entry(dm.key())
                        .and_modify(|d| d.inherit(&dm))
                        .or_insert(dm);
                    continue;
                }
                let dg = dm.group_id.unwrap_or_default();
                let da = dm.artifact_id;
                let dv = dm.version.unwrap_or_default();
                if dg.is_empty()
                    || da.is_empty()
                    || dv.is_empty()
                    || dg.contains('$')
                    || dv.contains('$')
                {
                    continue;
                }
                if depth >= MAX_BOM_DEPTH {
                    complete = false;
                    continue;
                }
                let bom_node = if let Some(bom_dir) = self
                    .by_coord
                    .get(&(dg.clone(), da.clone(), dv.clone()))
                    .cloned()
                {
                    let found = self.nodes.get(&bom_dir).cloned();
                    if let Some(ref bn) = found
                        && bn.is_pom_packaging()
                    {
                        env.local_poms.insert(bom_dir.clone());
                        if idx == 0 {
                            env.direct_local_boms.insert(bom_dir);
                        }
                    }
                    found
                } else {
                    self.read_repo_pom(&dg, &da, &dv)
                };
                if let Some(bom_node) = bom_node {
                    let (bom_env, bom_complete) = self.effective_env_checked(&bom_node, depth + 1);
                    complete &= bom_complete;
                    env.local_poms.extend(bom_env.local_poms.iter().cloned());
                    for (k, v) in &bom_env.dep_mgmt {
                        imported.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                }
            }
        }

        for (key, dep) in imported {
            env.dep_mgmt.entry(key).or_insert(dep);
        }
        for (key, mut dep) in direct {
            if let Some(managed) = env.dep_mgmt.get(&key) {
                dep.inherit(managed);
            }
            if is_build_dep(&dep) {
                env.deps.push(dep);
            }
        }
        let rc = Rc::new(env);
        if let Some(key) = cache_key {
            self.in_progress.remove(&key);
            if complete {
                self.env_cache.insert(key, Rc::clone(&rc));
            }
        }
        (rc, complete)
    }
}

fn pom_bytes_differ(local_bytes: &[u8], repo_pom: &Path) -> bool {
    match fs::read(repo_pom) {
        Ok(repo_bytes) => !local_bytes
            .iter()
            .copied()
            .filter(|&b| b != b'\r')
            .eq(repo_bytes.iter().copied().filter(|&b| b != b'\r')),
        Err(_) => true,
    }
}

fn is_ignored_source_file(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name == "rebel.xml"
}

fn fingerprint(value: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

#[derive(Debug)]
struct Artifact {
    path: PathBuf,
    stamp: Option<String>,
    record: PathBuf,
    previous: String,
    source: Option<String>,
    install: bool,
}

impl Artifact {
    fn inspect(repo: &Path, path: PathBuf, source: Option<String>) -> Result<Self> {
        // 按仓库相对路径共享记录，避免将用户坐标直接拼到元数据目录下。
        let key = fingerprint(path.strip_prefix(repo).unwrap_or(&path));
        let record = repo.join(".quicklauncher").join(format!("{key:016x}"));
        Ok(Self {
            stamp: artifact_stamp(&path),
            previous: read_record(&record)?,
            path,
            record,
            source,
            install: false,
        })
    }

    fn verify(&self) -> Result<()> {
        if artifact_stamp(&self.path) != self.stamp || read_record(&self.record)? != self.previous {
            return Err(format!("本地依赖已变化，请重新启动应用：{}", self.path.display()).into());
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct BuildState {
    file: PathBuf,
    sources: String,
    pending: String,
    artifacts: Vec<Artifact>,
    previous: String,
    previous_pending: String,
    locks: Vec<fs::File>,
}

fn read_record(file: &Path) -> Result<String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("无法读取构建记录 {}：{e}", file.display()).into()),
    }
}

fn artifact_stamp(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let time = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}:{}", time.as_nanos(), meta.len()))
}

// 锁文件保留在原位置，删除后其他进程可能锁定不同的文件。
fn acquire_lock(path: &Path, shared: bool, message: &str) -> Result<fs::File> {
    fs::create_dir_all(path.parent().unwrap())?;
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    let result = if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    };
    match result {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(message.into()),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

impl BuildState {
    pub(crate) fn reserve(&mut self) -> Result<()> {
        if self.file.as_os_str().is_empty() || !self.locks.is_empty() {
            return Ok(());
        }
        let mut locks = vec![acquire_lock(
            &self.file.with_extension("lock"),
            false,
            "该应用正在构建依赖，请稍后重试",
        )?];
        let pending = self.file.with_extension("pending");
        if read_record(&self.file)? != self.previous
            || read_record(&pending)? != self.previous_pending
        {
            return Err("构建记录已变化，请重新启动应用".into());
        }
        for artifact in &self.artifacts {
            let lock = artifact.record.with_extension("lock");
            // 已有普通 Maven 产物、只读仓库无需创建额外文件。
            if artifact.install || lock.exists() {
                locks.push(acquire_lock(
                    &lock,
                    !artifact.install,
                    "其他应用正在使用该本地依赖，请稍后重试",
                )?);
            }
            artifact.verify()?;
        }
        self.locks = locks;
        Ok(())
    }

    pub(crate) fn begin(&mut self) -> Result<()> {
        self.reserve()?;
        if !self.pending.is_empty() {
            crate::atomic_write(
                &self.file.with_extension("pending"),
                self.pending.as_bytes(),
            )?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        if self.file.as_os_str().is_empty() {
            return Ok(());
        }
        if self.locks.is_empty() {
            return Err("未持有依赖构建锁".into());
        }
        // 未安装项只承认预检快照，防止旧计划吞掉另一 Web 刚安装的上游变化。
        for artifact in &self.artifacts {
            if !artifact.install {
                artifact.verify()?;
            }
        }
        for artifact in &self.artifacts {
            let path = &artifact.path;
            let stamp = if artifact.install {
                artifact_stamp(path)
            } else {
                artifact.stamp.clone()
            };
            if let Some(stamp) = stamp {
                if artifact.install
                    && let Some(source) = &artifact.source
                {
                    crate::atomic_write(&artifact.record, format!("{source}\t{stamp}").as_bytes())?;
                }
                self.sources.push_str(&format!("@{path:?}\t{stamp}\n"));
            }
        }
        if self.previous != self.sources {
            crate::atomic_write(&self.file, self.sources.as_bytes())?;
        }
        if !self.pending.is_empty() {
            fs::remove_file(self.file.with_extension("pending"))?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Sources {
    files: BTreeMap<PathBuf, (SystemTime, u64)>,
    latest: Option<SystemTime>,
}

impl Sources {
    fn scan(&mut self, dir: &Path, skip_top_dir: Option<&str>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                if name.starts_with('.') || name == "target" || skip_top_dir == Some(name.as_ref())
                {
                    continue;
                }
                self.scan(&entry.path(), None)?;
            } else if ft.is_file() && !is_ignored_source_file(&name) {
                let meta = entry.metadata()?;
                let modified = meta.modified()?;
                self.files.insert(entry.path(), (modified, meta.len()));
                self.latest = self.latest.max(Some(modified));
            }
        }
        Ok(())
    }
}

fn is_covered_by_src_without_test(trimmed: &str) -> bool {
    let norm = trimmed.replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    if norm == "src" {
        return true;
    }
    let Some(rest) = norm.strip_prefix("src/") else {
        return false;
    };
    rest != "test" && !rest.starts_with("test/")
}

fn collect_sources(node: &PomNode) -> Result<Sources> {
    let mut sources = Sources::default();
    let src_dir = node.dir.join("src");
    if src_dir.is_dir() {
        sources.scan(&src_dir, Some("test"))?;
    }
    let mut extra_dirs = Vec::new();
    if let Some(ref sd) = node.pom.build.source_directory {
        let trimmed = sd.trim();
        if !trimmed.is_empty() && !trimmed.contains('$') && !is_covered_by_src_without_test(trimmed)
        {
            extra_dirs.push(node.dir.join(trimmed));
        }
    }
    for res in &node.pom.build.resources.resource {
        if let Some(ref rd) = res.directory {
            let trimmed = rd.trim();
            if !trimmed.is_empty()
                && !trimmed.contains('$')
                && !is_covered_by_src_without_test(trimmed)
            {
                extra_dirs.push(node.dir.join(trimmed));
            }
        }
    }
    for dir in extra_dirs {
        if dir.is_dir() {
            sources.scan(&dir, None)?;
        }
    }
    Ok(sources)
}

/// 计算本地 POM 的拓扑层级：同时考虑 `<parent>` 继承边与 `<dependencyManagement>` 的 `scope=import` BOM 依赖边。
/// 同层内的 POM 彼此无前置依赖，可在同一批安装；下一层在上一层安装完成后执行。
fn topo_layers_poms(dirs: &BTreeSet<PathBuf>, resolver: &mut Resolver<'_>) -> Vec<Vec<PathBuf>> {
    if dirs.is_empty() {
        return Vec::new();
    }
    let mut prereqs: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for dir in dirs {
        let mut deps = BTreeSet::new();
        if let Some(node) = resolver.nodes.get(dir).cloned() {
            if let Some(parent_dir) = resolver.find_local_parent(&node)
                && dirs.contains(&parent_dir)
                && parent_dir != *dir
            {
                deps.insert(parent_dir);
            }
            let env = resolver.effective_env(&node, 0);
            for bom_dir in &env.direct_local_boms {
                if dirs.contains(bom_dir) && bom_dir != dir {
                    deps.insert(bom_dir.clone());
                }
            }
        }
        prereqs.insert(dir.clone(), deps);
    }

    topo_layers(dirs, &prereqs)
}

fn topo_layers(
    dirs: &BTreeSet<PathBuf>,
    prereqs: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> Vec<Vec<PathBuf>> {
    let mut remaining = dirs.clone();
    let mut placed: BTreeSet<PathBuf> = BTreeSet::new();
    let mut layers = Vec::new();
    while !remaining.is_empty() {
        let ready: Vec<PathBuf> = remaining
            .iter()
            .filter(|dir| {
                prereqs
                    .get(*dir)
                    .is_none_or(|deps| deps.iter().all(|d| placed.contains(d)))
            })
            .cloned()
            .collect();
        if ready.is_empty() {
            // 防御极端循环引用：打破环，剩余项按确定顺序输出。
            layers.push(remaining.into_iter().collect());
            break;
        }
        for dir in &ready {
            remaining.remove(dir);
            placed.insert(dir.clone());
        }
        layers.push(ready);
    }
    layers
}

// 先按原始坐标关联父链，再用继承的属性建立最终索引。
fn resolve_versions(web: &Path, local_repo: &Path, nodes: &mut BTreeMap<PathBuf, Rc<PomNode>>) {
    let mut raw = None;
    let mut versions = BTreeMap::new();
    for (dir, node) in nodes.iter() {
        let version = node.eff_version.as_deref().unwrap_or_default();
        let parent = node
            .pom
            .parent
            .as_ref()
            .and_then(|p| p.version.as_deref())
            .unwrap_or_default();
        if !version.contains("${") && !parent.contains("${") {
            continue;
        }
        let resolver = raw.get_or_insert_with(|| Resolver::new(web, local_repo, nodes));
        // 不同目录可能使用相同的原始占位符，却定义了不同的 revision。
        if let Some(key) = node.coord() {
            resolver.env_cache.remove(&key);
        }
        let env = resolver.effective_env(node, 0);
        versions.insert(
            dir.clone(),
            (
                resolve_props(version, &env.props, node),
                resolve_props(parent, &env.props, node),
            ),
        );
    }
    drop(raw);
    for (dir, (version, parent)) in versions {
        let node = Rc::get_mut(nodes.get_mut(&dir).unwrap()).expect("坐标解析期间节点独占");
        node.eff_version = Some(version);
        if let Some(p) = &mut node.pom.parent {
            p.version = Some(parent);
        }
    }
}

pub fn plan_dependencies(
    web: &Path,
    local_repo: &Path,
    scope_root: Option<&Path>,
) -> Result<DependencyPlan> {
    let web = canonicalize_clean(web)?;
    // 对 scope_root 同样规范化，避免 Windows 目录大小写差异、Junction 或符号链接导致路径前缀匹配失败。
    let scope_owned = scope_root.map(|r| canonicalize_clean(r).unwrap_or_else(|_| r.to_path_buf()));
    let mut errors = BTreeMap::new();
    let mut nodes = discover_project_poms(&web, scope_owned.as_deref(), &mut errors);
    if let Some(e) = errors.get(&web.join("pom.xml")) {
        return Err(format!("无法解析 {}：{e}", web.join("pom.xml").display()).into());
    }
    resolve_versions(&web, local_repo, &mut nodes);
    let Some(web_node) = nodes.get(&web).cloned() else {
        return Err("请选择包含 pom.xml 的应用目录".into());
    };

    let mut resolver = Resolver::new(&web, local_repo, &nodes);
    let mut missing = BTreeSet::new();
    let mut used_poms = BTreeSet::new();
    let mut used_jars = BTreeSet::new();
    let mut jar_deps = BTreeMap::<PathBuf, BTreeSet<PathBuf>>::new();
    let mut pom_deps = BTreeMap::new();
    let mut visited = BTreeSet::from([web.clone()]);
    let mut queue = VecDeque::from([web_node]);

    while let Some(cur) = queue.pop_front() {
        let env = resolver.effective_env(&cur, 0);
        used_poms.extend(env.local_poms.iter().cloned());
        if cur.is_jar_packaging() && !env.local_poms.is_empty() {
            pom_deps.insert(cur.dir.clone(), env.local_poms.clone());
        }

        for dep in &env.deps {
            let dg = dep.group_id.clone().unwrap_or_default();
            let da = dep.artifact_id.clone();
            let dv = dep.version.clone().unwrap_or_default();
            if dg.is_empty()
                || da.is_empty()
                || dv.is_empty()
                || dg.contains('$')
                || dv.contains('$')
            {
                continue;
            }
            let coord = (dg, da, dv);
            let Some(loc_dir) = resolver.by_coord.get(&coord).cloned() else {
                if !errors.is_empty() {
                    missing.insert(coord);
                }
                continue;
            };
            if loc_dir == web {
                continue;
            }
            if let Some(loc_node) = nodes.get(&loc_dir) {
                if loc_node.is_pom_packaging() {
                    used_poms.insert(loc_dir.clone());
                } else if loc_node.is_jar_packaging() && dep.dep_type.trim() != "pom" {
                    used_jars.insert(loc_dir.clone());
                    jar_deps
                        .entry(cur.dir.clone())
                        .or_default()
                        .insert(loc_dir.clone());
                }
                if visited.insert(loc_dir) {
                    queue.push_back(Rc::clone(loc_node));
                }
            }
        }
    }

    let mut plan = DependencyPlan::default();

    let file = web.join("target/quicklauncher-sources");
    let previous = read_record(&file)?;
    let pending = read_record(&file.with_extension("pending"))?;
    if !errors.is_empty() {
        // 找不到本地父 POM 或 BOM 时解析器会尝试仓库，仍需检查它是否为已损坏的本地依赖。
        missing.extend(resolver.repo_cache.keys().cloned());
        // 历史路径必须仍对应当前缺失的坐标，避免已移除的依赖阻塞启动。
        let mut expected = BTreeSet::new();
        for (g, a, v) in &missing {
            let base = repo_artifact_dir(local_repo, g, a, v);
            for ext in ["jar", "pom"] {
                expected.insert(format!("{:?}", base.join(format!("{a}-{v}.{ext}"))));
            }
        }
        for (path, error) in errors {
            let Some(dir) = path.parent() else { continue };
            let prefix = format!("{dir:?} ");
            let known = previous.lines().chain(pending.lines()).any(|line| {
                line.strip_prefix(&prefix)
                    .is_some_and(|artifact| expected.contains(artifact))
            });
            if known || broken_coord(&path).is_some_and(|coord| missing.contains(&coord)) {
                return Err(format!("无法解析本地依赖 {}：{error}", path.display()).into());
            }
        }
    }
    if used_poms.is_empty() && used_jars.is_empty() {
        return Ok(plan);
    }
    let retry: BTreeSet<_> = pending.lines().collect();
    let mut prior = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut stamps = BTreeMap::new();
    // 旧清单只有模块标题与缩进的文件名。保留空模块，区分首次扫描和首次新增文件。
    let mut key = "";
    for line in previous.lines() {
        if let Some((path, stamp)) = line.strip_prefix('@').and_then(|s| s.split_once('\t')) {
            stamps.insert(path, stamp);
        } else if let Some(path) = line.strip_prefix('\t') {
            prior.entry(key).or_default().insert(path);
        } else {
            key = line;
            prior.entry(key).or_default();
        }
    }
    plan.state.file = file;
    let mut changed = BTreeSet::new();
    let mut artifact_times = BTreeMap::new();
    let artifact_changed = |artifact: &Artifact| {
        let path = &artifact.path;
        stamps
            .get(format!("{path:?}").as_str())
            .is_some_and(|stamp| artifact.stamp.as_deref() != Some(*stamp))
    };

    for layer in topo_layers_poms(&used_poms, &mut resolver) {
        let mut pending_layer = Vec::new();
        for dir in layer {
            let Some(node) = nodes.get(&dir) else {
                continue;
            };
            let Some((g, a, v)) = node.coord() else {
                continue;
            };
            let repo_pom = repo_artifact_dir(local_repo, &g, &a, &v).join(format!("{a}-{v}.pom"));
            let mut artifact = Artifact::inspect(local_repo, repo_pom.clone(), None)?;
            let reason = if !repo_pom.is_file() {
                Some(BuildReason::Missing)
            } else if pom_bytes_differ(&node.raw_bytes, &repo_pom) {
                Some(BuildReason::Outdated)
            } else {
                None
            };
            if reason.is_some() || artifact_changed(&artifact) {
                changed.insert(dir.clone());
            }
            plan.state
                .sources
                .push_str(&format!("{dir:?} {repo_pom:?}\n"));
            artifact_times.insert(
                dir.clone(),
                fs::metadata(&repo_pom).and_then(|m| m.modified()).ok(),
            );
            artifact.install = reason.is_some();
            plan.state.artifacts.push(artifact);
            if let Some(reason) = reason {
                pending_layer.push(PendingModule {
                    group_id: g,
                    artifact_id: a,
                    dir,
                    reason,
                    can_batch: node.can_batch_pom(),
                    clean: false,
                });
            }
        }
        if !pending_layer.is_empty() {
            plan.pom_layers.push(pending_layer);
        }
    }

    for dir in topo_layers(&used_jars, &jar_deps).into_iter().flatten() {
        let Some(node) = nodes.get(&dir) else {
            continue;
        };
        let Some((g, a, v)) = node.coord() else {
            continue;
        };
        let rdir = repo_artifact_dir(local_repo, &g, &a, &v);
        let repo_pom = rdir.join(format!("{a}-{v}.pom"));
        let repo_jar = rdir.join(format!("{a}-{v}.jar"));
        let sources = collect_sources(node)?;
        let key = format!("{dir:?} {repo_jar:?}");
        let baseline = prior.remove(key.as_str());
        let known = baseline.is_some();
        let mut old = baseline.unwrap_or_default();
        let mut added = false;
        plan.state.sources.push_str(&format!("{key}\n"));
        let source = format!("{dir:?}\t{:016x}", fingerprint(&sources.files));
        let mut artifact = Artifact::inspect(local_repo, repo_jar.clone(), Some(source.clone()))?;
        for path in sources.files.into_keys() {
            let name = format!("{:?}", path.strip_prefix(&dir).unwrap_or(&path));
            added |= known && !old.remove(name.as_str());
            plan.state.sources.push_str(&format!("\t{name}\n"));
        }
        let installed = fs::metadata(&repo_jar).and_then(|m| m.modified()).ok();
        // 旧清单没有仓库时间记录时，按上下游产物时间兜底。
        let first_check = !stamps.contains_key(format!("{repo_jar:?}").as_str());
        let upstream_changed = jar_deps
            .get(&dir)
            .into_iter()
            .chain(pom_deps.get(&dir))
            .flatten()
            .any(|dep| {
                changed.contains(dep)
                    || first_check
                        && artifact_times
                            .get(dep)
                            .is_some_and(|time| *time > installed)
            });
        let pom_changed = repo_pom.is_file() && pom_bytes_differ(&node.raw_bytes, &repo_pom);
        let replaced = artifact_changed(&artifact);
        // 其他工作副本的同坐标 JAR 不能当作本项目产物。普通源码编辑仍保留增量编译。
        let foreign = match artifact.previous.rsplit_once('\t') {
            Some((owner, stamp)) => {
                artifact.stamp.as_deref() != Some(stamp)
                    || !owner.starts_with(&format!("{dir:?}\t"))
                    || (sources.latest <= installed && owner != source)
            }
            // 兼容无来源记录的旧仓库。基线建立后，来源不明的替换不能直接复用。
            None => replaced,
        };
        let clean = !old.is_empty()
            || retry.contains(key.as_str())
            || upstream_changed
            || pom_changed
            || foreign;
        let reason = if !repo_pom.is_file() || !repo_jar.is_file() {
            Some(BuildReason::Missing)
        } else if clean || added || sources.latest > installed {
            Some(BuildReason::Outdated)
        } else {
            None
        };
        // 同一源码目录已由其他 Web 安装时，只需让消费它的下游失效。
        if reason.is_some() || replaced {
            changed.insert(dir.clone());
        }
        artifact_times.insert(dir.clone(), installed);
        artifact.install = reason.is_some();
        plan.state.artifacts.push(artifact);
        if let Some(reason) = reason {
            plan.state.pending.push_str(&format!("{key}\n"));
            plan.jars.push(PendingModule {
                group_id: g,
                artifact_id: a,
                dir,
                reason,
                can_batch: true,
                clean,
            });
        }
    }
    plan.state.previous = previous;
    plan.state.previous_pending = pending;
    Ok(plan)
}

fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from_comps: Vec<Component<'_>> = from.components().collect();
    let to_comps: Vec<Component<'_>> = to.components().collect();
    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..from_comps.len() {
        rel.push("..");
    }
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    Some(rel)
}

/// 判断模块目录是否与当前 Web 模块位于同一根路径（例如 Windows 同一盘符），能否写入聚合 POM。
pub fn can_aggregate_dir(web: &Path, module_dir: &Path) -> bool {
    let web_base = canonicalize_clean(web).unwrap_or_else(|_| web.to_path_buf());
    relative_path(&web_base.join("target"), module_dir).is_some()
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 在 Web 模块的 `target/<file_name>` 生成临时聚合 POM（仅包含指定本地模块，不含 Web 本身）。
pub fn render_aggregator(
    web: &Path,
    file_name: &str,
    artifact_id: &str,
    modules: &[PendingModule],
) -> Result<(PathBuf, String)> {
    let target = web.join("target");
    let target_canon = canonicalize_clean(&target).unwrap_or(target.clone());
    let mut xml = format!(
        "<project><modelVersion>4.0.0</modelVersion><groupId>local</groupId><artifactId>{}</artifactId><version>1</version><packaging>pom</packaging><modules>",
        escape_xml(artifact_id)
    );
    for item in modules {
        let rel = relative_path(&target_canon, &item.dir)
            .ok_or("模块与当前应用不在同一驱动器，无法写入聚合 POM")?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        xml.push_str("<module>");
        xml.push_str(&escape_xml(&rel_str));
        xml.push_str("</module>");
    }
    xml.push_str("</modules></project>");
    let file = target.join(file_name);
    Ok((file, xml))
}

fn application(dir: &Path) -> Result<Pom> {
    let pom_file = dir.join("pom.xml");
    if !pom_file.is_file() {
        return Err("请选择包含 pom.xml 的应用目录".into());
    }
    let (_, pom) = read_pom_file(&pom_file)?;
    if pom.artifact_id.is_empty() || pom.packaging == "pom" {
        return Err("请选择具体应用模块，不能选择聚合 POM".into());
    }
    Ok(pom)
}

pub fn module_port(dir: &Path) -> Result<Option<u16>> {
    let pom = application(dir)?;
    let mut key = "maven.tomcat.port";
    for _ in 0..=pom.properties.len() {
        let Some(value) = pom.properties.get(key) else {
            // 未声明或继承自父 POM、Profile 的属性交给 Maven 解析。
            return Ok(None);
        };
        let value = value.trim();
        if let Some(name) = value.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
            key = name;
            continue;
        }
        return value
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .map(Some)
            .ok_or_else(|| "无效的 Tomcat 端口".into());
    }
    Err("端口属性循环引用".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn install_fake(
        repo: &Path,
        group: &str,
        artifact: &str,
        version: &str,
        pom_bytes: &[u8],
        with_jar: bool,
    ) {
        let dir = repo_artifact_dir(repo, group, artifact, version);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{artifact}-{version}.pom")), pom_bytes).unwrap();
        if with_jar {
            fs::write(dir.join(format!("{artifact}-{version}.jar")), b"fake-jar").unwrap();
        }
    }

    fn fixture_module(root: &Path, name: &str, body: &str) -> Result<()> {
        let path = root.join(name);
        fs::create_dir_all(&path)?;
        let xml = format!(
            "<project><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version>{body}</project>"
        );
        fs::write(path.join("pom.xml"), &xml)?;
        install_fake(
            &root.join("repo"),
            "g",
            name,
            "1",
            xml.as_bytes(),
            !body.contains("<packaging>pom</packaging>"),
        );
        Ok(())
    }

    fn depends_on(name: &str) -> String {
        format!(
            "<dependencies><dependency><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version></dependency></dependencies>"
        )
    }

    #[test]
    fn isolates_same_gav_across_worktrees() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        for name in ["a", "b"] {
            let tree = root.join(name);
            fixture_module(&tree, "web", &depends_on("lib"))?;
            fixture_module(&tree, "lib", "")?;
            fs::create_dir(tree.join("lib/src"))?;
            fs::write(tree.join("lib/src/branch.txt"), name)?;
        }
        for name in ["a", "b", "a"] {
            let tree = root.join(name);
            let plan = || plan_dependencies(&tree.join("web"), &repo, Some(&tree));
            let mut next = plan()?;
            assert_eq!(next.jars.len(), 1, "应安装 {name} 的组件");
            next.state.begin()?;
            install_fake(
                &repo,
                "g",
                "lib",
                "1",
                &fs::read(tree.join("lib/pom.xml"))?,
                true,
            );
            next.state.finish()?;
            assert!(plan()?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn shared_artifact_rejects_overlapping_writers_and_allows_readers() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        for name in ["a", "b"] {
            fixture_module(&root, name, &depends_on("lib"))?;
        }
        fixture_module(&root, "lib", "")?;
        fs::remove_file(repo.join("g/lib/1/lib-1.jar"))?;
        let plan = |name: &str| plan_dependencies(&root.join(name), &repo, Some(&root));
        let mut first = plan("a")?.state;
        let mut other = plan("b")?.state;
        first.begin()?;
        assert!(other.begin().unwrap_err().to_string().contains("其他应用"));
        assert!(!root.join("b/target/quicklauncher-sources.pending").exists());
        fixture_module(&root, "lib", "")?;
        first.finish()?;
        assert!(other.begin().is_err());
        let mut a = plan("a")?;
        let mut b = plan("b")?;
        assert!(a.is_empty() && b.is_empty());
        a.state.begin()?;
        b.state.begin()?;
        a.state.finish()?;
        b.state.finish()?;
        Ok(())
    }

    #[test]
    fn unattributed_replacement_reinstalls_local_jar() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let plan = || plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root));
        let mut initial = plan()?;
        assert!(initial.is_empty());
        initial.state.begin()?;
        initial.state.finish()?;
        fs::write(root.join("repo/g/lib/1/lib-1.jar"), "other checkout")?;
        assert!(
            plan()?
                .jars
                .iter()
                .any(|j| j.artifact_id == "lib" && j.clean)
        );
        Ok(())
    }

    #[test]
    fn stale_plan_cannot_acknowledge_shared_updates() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "down", &depends_on("lib"))?;
        fixture_module(&root, "web", &depends_on("down"))?;
        let plan = || plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root));
        let mut baseline = plan()?.state;
        baseline.begin()?;
        baseline.finish()?;
        let mut before = plan()?.state;
        let mut during = plan()?.state;
        during.begin()?;
        fs::write(root.join("repo/g/lib/1/lib-1.jar"), "different version")?;
        assert!(during.finish().is_err());
        assert!(before.begin().is_err());
        assert!(
            plan()?
                .jars
                .iter()
                .any(|j| j.artifact_id == "down" && j.clean)
        );
        Ok(())
    }

    #[test]
    fn pom_resource_exclusion_requires_clean() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let pom = root.join("lib/pom.xml");
        fs::write(&pom, fs::read_to_string(&pom)?.replace("</project>",
            "<build><resources><resource><directory>src/main/resources</directory><excludes><exclude>old.txt</exclude></excludes></resource></resources></build></project>"))?;
        let plan = plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root))?;
        assert!(plan.jars[0].clean);
        Ok(())
    }

    fn managed_plan(body: &str, parent_body: &str) -> Result<Vec<String>> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(
            &root,
            "parent",
            &format!("<packaging>pom</packaging>{parent_body}"),
        )?;
        for v in [1, 2] {
            let dir = root.join(format!("v{v}"));
            fs::create_dir(&dir)?;
            fs::write(
                dir.join("pom.xml"),
                format!(
                    "<project><groupId>g</groupId><artifactId>lib</artifactId><version>{v}</version></project>"
                ),
            )?;
        }
        let web = root.join("web");
        fs::create_dir(&web)?;
        fs::write(
            web.join("pom.xml"),
            format!(
                "<project><parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version></parent><artifactId>web</artifactId><version>2</version>{body}</project>"
            ),
        )?;
        Ok(plan_dependencies(&web, &root.join("repo"), Some(&root))?
            .jars
            .into_iter()
            .map(|j| j.dir.file_name().unwrap().to_string_lossy().into_owned())
            .collect())
    }

    #[test]
    fn inherited_management_uses_child_project_version() -> Result<()> {
        let parent = format!(
            "<dependencyManagement>{}</dependencyManagement>",
            depends_on("lib").replace(">1<", ">${project.version}<")
        );
        let dep = depends_on("lib").replace("<version>1</version>", "");
        assert_eq!(managed_plan(&dep, &parent)?, ["v2"]);
        Ok(())
    }

    #[test]
    fn managed_classifier_type_and_scope() -> Result<()> {
        let dep = depends_on("lib").replace("<version>1</version>", "");
        for extra in ["<classifier>tests</classifier>", "<type>test-jar</type>"] {
            let dm = depends_on("lib").replace("</dependency>", &format!("{extra}</dependency><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>2</version></dependency>"));
            assert_eq!(
                managed_plan(
                    &format!("<dependencyManagement>{dm}</dependencyManagement>{dep}"),
                    ""
                )?,
                ["v2"]
            );
        }
        let dm = depends_on("lib").replace("</dependency>", "<scope>test</scope></dependency>");
        let parent = format!("<dependencyManagement>{dm}</dependencyManagement>");
        assert!(managed_plan(&dep, &parent)?.is_empty());
        assert_eq!(
            managed_plan(
                &dep.replace("</dependency>", "<scope>compile</scope></dependency>"),
                &parent
            )?,
            ["v1"]
        );
        Ok(())
    }

    #[test]
    fn child_dependency_overrides_parent() -> Result<()> {
        let parent = depends_on("lib");
        assert_eq!(
            managed_plan(&parent.replace(">1<", ">2<"), &parent)?,
            ["v2"]
        );
        assert!(
            managed_plan(
                &parent.replace("</dependency>", "<scope>test</scope></dependency>"),
                &parent
            )?
            .is_empty()
        );
        Ok(())
    }

    #[test]
    fn build_lock_protects_pending_and_rejects_stale_plans() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        fs::remove_file(root.join("repo/g/lib/1/lib-1.jar"))?;
        let plan = || plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root));
        let pending = root.join("web/target/quicklauncher-sources.pending");
        let mut first = plan()?.state;
        let mut stale = plan()?.state;
        first.begin()?;
        let saved = fs::read(&pending)?;
        let mut second = plan()?.state;
        assert!(second.begin().unwrap_err().to_string().contains("正在构建"));
        assert!(second.finish().is_err());
        assert_eq!(fs::read(&pending)?, saved);
        drop(first);
        assert!(
            stale
                .begin()
                .unwrap_err()
                .to_string()
                .contains("记录已变化")
        );
        let mut retry = plan()?.state;
        retry.begin()?;
        fixture_module(&root, "lib", "")?;
        retry.finish()?;
        assert!(!pending.exists());
        assert!(plan()?.is_empty());
        Ok(())
    }

    #[test]
    fn shared_install_invalidates_other_web_downstream() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fs::create_dir_all(root.join("common/src"))?;
        fs::write(
            root.join("common/src/C.java"),
            "class C { static final int V=1; }",
        )?;
        fixture_module(&root, "common", "")?;
        fixture_module(&root, "down", &depends_on("common"))?;
        fixture_module(&root, "a", &depends_on("common"))?;
        fixture_module(&root, "b", &depends_on("down"))?;
        let plan =
            |name: &str| plan_dependencies(&root.join(name), &root.join("repo"), Some(&root));
        let mut baseline = plan("b")?;
        assert!(baseline.is_empty());
        baseline.state.begin()?;
        baseline.state.finish()?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            root.join("common/src/C.java"),
            "class C { static final int V=2; }",
        )?;
        let mut first = plan("a")?;
        assert_eq!(first.jars.len(), 1);
        first.state.begin()?;
        fs::write(root.join("repo/g/common/1/common-1.jar"), "new common")?;
        first.state.finish()?;
        let second = plan("b")?;
        assert_eq!(second.jars.len(), 1);
        assert_eq!(second.jars[0].artifact_id, "down");
        assert!(second.jars[0].clean);
        Ok(())
    }

    #[test]
    fn parent_and_imported_bom_invalidate_only_consumers() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "bom", "<packaging>pom</packaging>")?;
        fixture_module(
            &root,
            "parent",
            "<packaging>pom</packaging><dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency></dependencies></dependencyManagement>",
        )?;
        fixture_module(
            &root,
            "child",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root, "unrelated", "")?;
        fixture_module(&root,"web",&depends_on("child").replace("</dependencies>", "<dependency><groupId>g</groupId><artifactId>unrelated</artifactId><version>1</version></dependency></dependencies>"))?;
        for name in ["parent", "bom"] {
            let path = root.join(name).join("pom.xml");
            let original = fs::read_to_string(&path)?;
            fs::write(
                &path,
                original.replace(
                    "</project>",
                    "<properties><flag>new</flag></properties></project>",
                ),
            )?;
            let changed = plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root))?;
            assert_eq!(changed.pom_count(), 1);
            assert_eq!(changed.jars.len(), 1);
            assert_eq!(changed.jars[0].artifact_id, "child");
            assert!(changed.jars[0].clean);
            fs::write(path, original)?;
        }
        Ok(())
    }

    #[test]
    fn explicit_management_beats_import_in_either_order() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(
            &root,
            "bom",
            &format!(
                "<packaging>pom</packaging><dependencyManagement>{}</dependencyManagement>",
                depends_on("lib")
            ),
        )?;
        for v in [1, 2] {
            let dir = root.join(format!("v{v}"));
            fs::create_dir_all(&dir)?;
            fs::write(
                dir.join("pom.xml"),
                format!(
                    "<project><groupId>g</groupId><artifactId>lib</artifactId><version>{v}</version></project>"
                ),
            )?;
        }
        let import = "<dependency><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>";
        let direct = "<dependency><groupId>g</groupId><artifactId>lib</artifactId><version>2</version></dependency>";
        for entries in [format!("{import}{direct}"), format!("{direct}{import}")] {
            fixture_module(
                &root,
                "web",
                &format!(
                    "<dependencyManagement><dependencies>{entries}</dependencies></dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId></dependency></dependencies>"
                ),
            )?;
            let plan = plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root))?;
            assert_eq!(plan.jars[0].dir, root.join("v2"));
        }
        // 没有直接声明时，同级 BOM 仍由第一个导入项决定。
        fixture_module(
            &root,
            "other",
            &format!(
                "<packaging>pom</packaging><dependencyManagement><dependencies>{direct}</dependencies></dependencyManagement>"
            ),
        )?;
        for (first, second, expected) in [("bom", "other", "v1"), ("other", "bom", "v2")] {
            let entries = import.replace(">bom<", &format!(">{first}<"))
                + &import.replace(">bom<", &format!(">{second}<"));
            fixture_module(
                &root,
                "web",
                &format!(
                    "<dependencyManagement><dependencies>{entries}</dependencies></dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId></dependency></dependencies>"
                ),
            )?;
            let plan = plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root))?;
            assert_eq!(plan.jars[0].dir, root.join(expected));
        }
        Ok(())
    }

    #[test]
    fn only_used_broken_poms_block_launch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        fixture_module(&root, "extra", "")?;
        let plan = || plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root));
        fs::write(root.join("extra/pom.xml"), "<broken>")?;
        let mut initial = plan()?;
        assert!(initial.is_empty());
        initial.state.begin()?;
        initial.state.finish()?;
        let path = root.join("lib").join("pom.xml");
        fs::write(&path, "<project><broken></project>")?;
        assert!(
            plan()
                .unwrap_err()
                .to_string()
                .contains(&path.display().to_string())
        );
        fixture_module(&root, "web", "")?;
        assert!(plan()?.is_empty(), "已经移除的损坏依赖不影响启动");
        fixture_module(&root, "web", &depends_on("lib"))?;
        fs::remove_file(root.join("web/target/quicklauncher-sources"))?;
        fs::write(
            &path,
            "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></bad>",
        )?;
        assert!(
            plan()
                .unwrap_err()
                .to_string()
                .contains(&path.display().to_string())
        );
        Ok(())
    }

    #[test]
    fn added_old_source_detected_even_from_empty_baseline() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let plan = || plan_dependencies(&root.join("web"), &root.join("repo"), Some(&root));
        let mut initial = plan()?;
        assert!(initial.is_empty());
        initial.state.begin()?;
        initial.state.finish()?;
        fs::create_dir_all(root.join("lib/src"))?;
        fs::File::create(root.join("lib/src/Added.java"))?
            .set_modified(SystemTime::now() - Duration::from_secs(3600))?;
        assert_eq!(plan()?.jars.len(), 1);
        Ok(())
    }

    #[test]
    fn builds_provided_with_own_and_inherited_revision() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let web = root.join("web");
        let repo = root.join("repo");
        for dir in ["web", "lib", "api", "parent"] {
            fs::create_dir(root.join(dir))?;
        }
        fs::write(
            web.join("pom.xml"),
            "<project><artifactId>web</artifactId><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></dependency></dependencies></project>",
        )?;
        fs::write(
            root.join("lib/pom.xml"),
            "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>api</artifactId><version>1</version><scope>provided</scope></dependency></dependencies></project>",
        )?;
        fs::write(
            root.join("parent/pom.xml"),
            "<project><groupId>g</groupId><artifactId>parent</artifactId><version>${revision}</version><properties><revision>1</revision></properties><packaging>pom</packaging></project>",
        )?;
        for coord in [
            "<groupId>g</groupId><version>1</version>",
            "<groupId>g</groupId><version>${revision}</version><properties><revision>1</revision></properties>",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>${revision}</version><relativePath>../parent/pom.xml</relativePath></parent>",
        ] {
            fs::write(
                root.join("api/pom.xml"),
                format!("<project>{coord}<artifactId>api</artifactId></project>"),
            )?;
            let plan = plan_dependencies(&web, &repo, Some(&root))?;
            assert_eq!(
                plan.jars
                    .iter()
                    .map(|m| m.artifact_id.as_str())
                    .collect::<Vec<_>>(),
                ["api", "lib"]
            );
            assert_eq!(plan.pom_count(), usize::from(coord.contains("<parent>")));
        }
        Ok(())
    }

    #[test]
    fn deletion_rename_and_failed_rebuild_preserve_last_success() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let web = root.join("web");
        let repo = root.join("repo");
        fs::create_dir(&web)?;
        for (name, upstream) in [
            ("web", "action"),
            ("action", "service"),
            ("service", "api"),
            ("api", "remote"),
        ] {
            let dir = root.join(name);
            fs::create_dir_all(&dir)?;
            let xml = format!(
                "<project><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>{upstream}</artifactId><version>1</version></dependency></dependencies></project>"
            );
            fs::write(dir.join("pom.xml"), &xml)?;
        }
        let java = root.join("api/src/main/java/Old.java");
        let resource = root.join("api/src/main/resources/old.xml");
        for path in [&java, &resource] {
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "old")?;
        }
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let install = || -> Result<()> {
            for name in ["api", "service", "action"] {
                install_fake(
                    &repo,
                    "g",
                    name,
                    "1",
                    &fs::read(root.join(name).join("pom.xml"))?,
                    true,
                );
            }
            Ok(())
        };
        let mut initial = plan()?;
        initial.state.begin()?;
        install()?;
        initial.state.finish()?;
        assert!(plan()?.is_empty());
        let baseline = web.join("target/quicklauncher-sources");
        let saved = fs::read(&baseline)?;
        fs::remove_file(java)?;
        let mut removed = plan()?;
        assert_eq!(
            removed
                .jars
                .iter()
                .map(|m| m.artifact_id.as_str())
                .collect::<Vec<_>>(),
            ["api", "service", "action"]
        );
        assert!(removed.jars.iter().all(|m| m.clean));
        removed.state.begin()?;
        // 模拟 Maven 已改写仓库后失败，不能据此跳过下次重编译。
        install()?;
        assert_eq!(fs::read(&baseline)?, saved);
        drop(removed);
        let mut retry = plan()?;
        assert_eq!(retry.jars.len(), 3);
        retry.state.begin()?;
        retry.state.finish()?;
        assert!(plan()?.is_empty());
        fs::rename(&resource, resource.with_file_name("new.xml"))?;
        let renamed = plan()?;
        assert_eq!(renamed.jars.len(), 3);
        assert!(renamed.jars.iter().all(|m| m.clean));
        Ok(())
    }

    #[test]
    fn resolves_nested_idea_modules_bom_and_detects_missing_and_outdated() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let project = root.join("demo-platform");
        // 故意令 web-parent 的路径字典序排在 biz-parent 之前，验证 BOM 拓扑顺序仍先装 biz-parent 再装 web-parent。
        let web_parent = project.join("a-web-group/web-parent");
        let web = project.join("a-web-group/apps/portal-web");
        let bom_parent = project.join("z-components/biz-parent");
        let action = bom_parent.join("biz-action");
        let service = bom_parent.join("biz-service");
        let docs_dup = project.join("docs/design/biz-action");

        for d in [
            project.join(".idea"),
            web_parent.clone(),
            web.clone(),
            action.join("src/main/java"),
            service.join("src/main/java"),
            docs_dup.clone(),
        ] {
            fs::create_dir_all(d)?;
        }

        fs::write(
            project.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
                <option value="$PROJECT_DIR$/a-web-group/web-parent/pom.xml"/>
                <option value="$PROJECT_DIR$/a-web-group/apps/portal-web/pom.xml"/>
                <option value="$PROJECT_DIR$/z-components/biz-parent/pom.xml"/>
            </list></option></component></project>"#,
        )?;

        let web_parent_xml = r#"<project>
            <groupId>com.example</groupId>
            <artifactId>web-parent</artifactId>
            <version>1.0.0</version>
            <packaging>pom</packaging>
            <properties><biz.version>2.0.0</biz.version></properties>
            <dependencyManagement><dependencies>
                <dependency>
                    <groupId>com.example</groupId>
                    <artifactId>biz-parent</artifactId>
                    <version>${biz.version}</version>
                    <type>pom</type>
                    <scope>import</scope>
                </dependency>
            </dependencies></dependencyManagement>
        </project>"#;
        fs::write(web_parent.join("pom.xml"), web_parent_xml)?;

        let bom_xml = r#"<project>
            <groupId>com.example</groupId>
            <artifactId>biz-parent</artifactId>
            <version>2.0.0</version>
            <packaging>pom</packaging>
            <modules><module>biz-action</module><module>biz-service</module></modules>
            <dependencyManagement><dependencies>
                <dependency><groupId>com.example</groupId><artifactId>biz-action</artifactId><version>${project.version}</version></dependency>
                <dependency><groupId>com.example</groupId><artifactId>biz-service</artifactId><version>${project.version}</version></dependency>
            </dependencies></dependencyManagement>
        </project>"#;
        fs::write(bom_parent.join("pom.xml"), bom_xml)?;

        let action_xml = r#"<project>
            <parent><groupId>com.example</groupId><artifactId>biz-parent</artifactId><version>2.0.0</version></parent>
            <artifactId>biz-action</artifactId>
            <dependencies><dependency><groupId>com.example</groupId><artifactId>biz-service</artifactId></dependency></dependencies>
        </project>"#;
        fs::write(action.join("pom.xml"), action_xml)?;
        fs::write(action.join("src/main/java/A.java"), "class A {}")?;

        let service_xml = r#"<project>
            <parent><groupId>com.example</groupId><artifactId>biz-parent</artifactId><version>2.0.0</version></parent>
            <artifactId>biz-service</artifactId>
        </project>"#;
        fs::write(service.join("pom.xml"), service_xml)?;
        fs::write(service.join("src/main/java/S.java"), "class S {}")?;

        // 干扰目录里的同名 POM 不应被选中
        fs::write(docs_dup.join("pom.xml"), action_xml)?;

        fs::write(
            web.join("pom.xml"),
            r#"<project>
                <parent><groupId>com.example</groupId><artifactId>web-parent</artifactId><version>1.0.0</version></parent>
                <artifactId>portal-web</artifactId>
                <packaging>war</packaging>
                <dependencies>
                    <dependency><groupId>com.example</groupId><artifactId>biz-action</artifactId></dependency>
                </dependencies>
            </project>"#,
        )?;

        // 1. 本地仓库为空：被 import 的 biz-parent 必须排在第一层，web-parent 排在第二层
        let plan = plan_dependencies(&web, &repo, None)?;
        assert_eq!(plan.pom_layers.len(), 2);
        assert_eq!(plan.pom_layers[0].len(), 1);
        assert_eq!(plan.pom_layers[0][0].artifact_id, "biz-parent");
        assert_eq!(plan.pom_layers[1].len(), 1);
        assert_eq!(plan.pom_layers[1][0].artifact_id, "web-parent");
        assert_eq!(
            plan.jars
                .iter()
                .map(|m| m.artifact_id.as_str())
                .collect::<Vec<_>>(),
            ["biz-service", "biz-action"]
        );
        assert_eq!(plan.jars[1].dir, action);

        let (_, agg_xml) = render_aggregator(
            &web,
            "quicklauncher-deps.xml",
            "quicklauncher-deps",
            &plan.jars,
        )?;

        assert_eq!(agg_xml.matches("<module>").count(), 2);
        assert!(agg_xml.contains("biz-action"));
        assert!(!agg_xml.contains("portal-web"));

        // 2. 全部安装到本地仓库且时间戳晚于源码：计划为空（零构建快路径）
        std::thread::sleep(Duration::from_millis(20));
        install_fake(
            &repo,
            "com.example",
            "web-parent",
            "1.0.0",
            web_parent_xml.as_bytes(),
            false,
        );
        install_fake(
            &repo,
            "com.example",
            "biz-parent",
            "2.0.0",
            bom_xml.as_bytes(),
            false,
        );
        install_fake(
            &repo,
            "com.example",
            "biz-service",
            "2.0.0",
            service_xml.as_bytes(),
            true,
        );
        install_fake(
            &repo,
            "com.example",
            "biz-action",
            "2.0.0",
            action_xml.as_bytes(),
            true,
        );

        // 写入 .DS_Store 和 rebel.xml 噪音文件不应触发重建
        std::thread::sleep(Duration::from_millis(20));
        fs::write(action.join("src/.DS_Store"), b"noise")?;
        fs::write(action.join("src/main/java/rebel.xml"), b"<rebel/>")?;
        assert!(plan_dependencies(&web, &repo, None)?.is_empty());

        let service_src = service.join("src/main/java/Changed.java");
        fs::create_dir_all(service_src.parent().unwrap())?;
        fs::write(
            &service_src,
            "class Changed { static final int VALUE = 2; }",
        )?;
        let changed = plan_dependencies(&web, &repo, None)?;
        assert_eq!(changed.jars.len(), 2);
        assert!(!changed.jars[0].clean);
        assert!(changed.jars[1].clean);
        fs::remove_file(service_src)?;

        // 3. 仅修改 biz-action 的源码：仅命中 biz-action 为 Outdated
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            action.join("src/main/java/A.java"),
            "class A { int v = 2; }",
        )?;
        let updated = plan_dependencies(&web, &repo, None)?;
        assert!(updated.pom_layers.is_empty());
        assert_eq!(updated.jars.len(), 1);
        assert_eq!(updated.jars[0].artifact_id, "biz-action");
        assert_eq!(updated.jars[0].reason, BuildReason::Outdated);

        // 4. 修改 biz-service 的 pom.xml 内容：命中 biz-service 为 Outdated
        fs::write(
            service.join("pom.xml"),
            format!("{service_xml}\n<!-- edited -->"),
        )?;
        let pom_updated = plan_dependencies(&web, &repo, None)?;
        assert_eq!(pom_updated.jars.len(), 2);
        assert!(
            pom_updated
                .jars
                .iter()
                .all(|m| m.reason == BuildReason::Outdated)
        );

        Ok(())
    }

    #[test]
    fn respects_scope_root_and_filters_classifier_and_non_jar_type() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let workspace = root.join("workspace");
        let outside = root.join("outside-lib");
        let web = workspace.join("web");
        let extra = workspace.join("extra");
        for d in [&outside, &web, &extra] {
            fs::create_dir_all(d)?;
        }
        fs::write(
            outside.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>out</artifactId><version>1</version></project>",
        )?;
        fs::write(
            extra.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>extra</artifactId><version>1</version></project>",
        )?;
        fs::write(
            workspace.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>agg</artifactId><version>1</version><packaging>pom</packaging><modules><module>web</module><module>extra</module><module>../outside-lib</module></modules></project>",
        )?;
        fs::write(
            web.join("pom.xml"),
            r#"<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><dependencies>
                <dependency><groupId>g</groupId><artifactId>out</artifactId><version>1</version></dependency>
                <dependency><groupId>g</groupId><artifactId>extra</artifactId><version>1</version><classifier>sources</classifier></dependency>
                <dependency><groupId>g</groupId><artifactId>extra</artifactId><version>1</version><type>test-jar</type></dependency>
            </dependencies></project>"#,
        )?;
        // 限定 scope_root 为 workspace 时，越界的 outside-lib 必须被过滤；带 classifier 或 test-jar 的依赖也不匹配。
        let plan = plan_dependencies(&web, &repo, Some(&workspace))?;
        assert!(plan.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_mismatched_version_coordinates() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let web = root.join("web");
        let lib = root.join("lib");
        fs::create_dir_all(&web)?;
        fs::create_dir_all(&lib)?;
        fs::write(
            lib.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>lib</artifactId><version>2.0</version></project>",
        )?;
        fs::write(
            web.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>web</artifactId><version>1.0</version><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1.0</version></dependency></dependencies></project>",
        )?;
        assert!(plan_dependencies(&web, &repo, None)?.is_empty());
        Ok(())
    }

    #[test]
    fn resolve_port() {
        let d = tempfile::tempdir().unwrap();
        for value in [
            "${http.port}",
            "9081",
            "0",
            "${missing}",
            "${maven.tomcat.port}",
        ] {
            fs::write(
                d.path().join("pom.xml"),
                format!(
                    "<project><artifactId>web</artifactId><properties><!-- <maven.tomcat.port>1</maven.tomcat.port> --><http.port>9081</http.port><maven.tomcat.port>{value}</maven.tomcat.port></properties></project>"
                ),
            )
            .unwrap();
            assert_eq!(
                module_port(d.path()).ok(),
                match value {
                    "9081" | "${http.port}" => Some(Some(9081)),
                    "${missing}" => Some(None),
                    _ => None,
                }
            );
        }
    }

    #[test]
    fn inherited_port_keeps_module_available() -> Result<()> {
        let root = tempfile::tempdir()?;
        let web = root.path().join("web");
        fs::create_dir(&web)?;
        fs::write(
            root.path().join("pom.xml"),
            "<project><groupId>a</groupId><artifactId>base</artifactId><version>1</version><packaging>pom</packaging><properties><http.port>9080</http.port></properties></project>",
        )?;
        fs::write(
            web.join("pom.xml"),
            r#"<project><parent><groupId>a</groupId><artifactId>base</artifactId><version>1</version></parent><artifactId>web</artifactId><properties><maven.tomcat.port>${http.port}</maven.tomcat.port></properties></project>"#,
        )?;
        validate_module(&web)?;
        assert_eq!(module_port(&web)?, None);
        Ok(())
    }

    #[test]
    fn merges_nested_idea_misc_xml_and_handles_non_utf8_pom() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let outer = root.join("platform");
        let inner = outer.join("tp-web");
        let web = inner.join("app-web");
        let comp = outer.join("tp-comp/biz-lib");
        for d in [
            outer.join(".idea"),
            inner.join(".idea"),
            web.clone(),
            comp.clone(),
        ] {
            fs::create_dir_all(d)?;
        }
        // 内层 .idea 只记录 web，外层 .idea 同时记录 web 与跨目录业务组件。
        fs::write(
            inner.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
                <option value="$PROJECT_DIR$/app-web/pom.xml"/>
            </list></option></component></project>"#,
        )?;
        fs::write(
            outer.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
                <option value="$PROJECT_DIR$/tp-web/app-web/pom.xml"/>
                <option value="$PROJECT_DIR$/tp-comp/biz-lib/pom.xml"/>
            </list></option></component></project>"#,
        )?;
        fs::write(
            comp.join("pom.xml"),
            "<project><groupId>com.example</groupId><artifactId>biz-lib</artifactId><version>1.0</version></project>",
        )?;
        // 写入含非法 UTF-8（GBK 字节）注释的 Web POM，验证 validate_module / module_port / plan_dependencies 行为一致。
        let mut gbk_pom = Vec::new();
        gbk_pom.extend_from_slice(b"<project><!-- ");
        gbk_pom.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4]); // GBK "中文"
        gbk_pom.extend_from_slice(
            b" --><groupId>com.example</groupId><artifactId>app-web</artifactId><version>1.0</version><packaging>war</packaging><properties><maven.tomcat.port>9088</maven.tomcat.port></properties><dependencies><dependency><groupId>com.example</groupId><artifactId>biz-lib</artifactId><version>1.0</version></dependency></dependencies></project>",
        );
        fs::write(web.join("pom.xml"), &gbk_pom)?;

        validate_module(&web)?;
        assert_eq!(module_port(&web)?, Some(9088));
        let plan = plan_dependencies(&web, &repo, None)?;
        assert_eq!(plan.jars.len(), 1);
        assert_eq!(plan.jars[0].artifact_id, "biz-lib");
        Ok(())
    }

    #[test]
    fn deep_bom_truncation_does_not_poison_shallow_cache() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let mut nodes = BTreeMap::new();

        // 构造一条长度等于 MAX_BOM_DEPTH 的链：b0 -> b1 -> ... -> b8 -> leaf_bom（含 target-lib 版本）
        let leaf_dir = root.join("leaf-bom");
        fs::create_dir_all(&leaf_dir)?;
        fs::write(
            leaf_dir.join("pom.xml"),
            r#"<project><groupId>g</groupId><artifactId>leaf-bom</artifactId><version>1</version><packaging>pom</packaging>
                <dependencyManagement><dependencies>
                    <dependency><groupId>g</groupId><artifactId>target-lib</artifactId><version>9.9</version></dependency>
                </dependencies></dependencyManagement></project>"#,
        )?;
        let leaf_node = read_node(&leaf_dir.join("pom.xml"))?;
        nodes.insert(leaf_dir, leaf_node);

        for i in (0..=MAX_BOM_DEPTH).rev() {
            let dir = root.join(format!("bom-{i}"));
            fs::create_dir_all(&dir)?;
            let next = if i == MAX_BOM_DEPTH {
                "leaf-bom".to_string()
            } else {
                format!("bom-{}", i + 1)
            };
            fs::write(
                dir.join("pom.xml"),
                format!(
                    r#"<project><groupId>g</groupId><artifactId>bom-{i}</artifactId><version>1</version><packaging>pom</packaging>
                    <dependencyManagement><dependencies>
                        <dependency><groupId>g</groupId><artifactId>{next}</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                    </dependencies></dependencyManagement></project>"#
                ),
            )?;
            nodes.insert(dir.clone(), read_node(&dir.join("pom.xml"))?);
        }

        let mut resolver = Resolver::new(&root, &repo, &nodes);
        // 1. 从 bom-0 进入：bom-MAX_BOM_DEPTH 在 depth == MAX_BOM_DEPTH 时发生截断，不得把残缺结果写入 env_cache。
        let b0 = Rc::clone(&nodes[&root.join("bom-0")]);
        let deep_env = resolver.effective_env(&b0, 0);
        assert!(!deep_env.dep_mgmt.contains_key(&(
            "g".into(),
            "target-lib".into(),
            "jar".into(),
            String::new()
        )));

        // 2. 随后从浅层直接查询 bom-MAX_BOM_DEPTH：必须能完整解析出 leaf-bom 中的 target-lib 版本！
        let shallow_node = Rc::clone(&nodes[&root.join(format!("bom-{MAX_BOM_DEPTH}"))]);
        let shallow_env = resolver.effective_env(&shallow_node, 0);
        assert_eq!(
            shallow_env
                .dep_mgmt
                .get(&("g".into(), "target-lib".into(), "jar".into(), String::new()))
                .and_then(|d| d.version.as_deref()),
            Some("9.9")
        );
        Ok(())
    }

    #[test]
    fn ignores_src_test_changes_but_detects_nested_test_package_and_custom_src2() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let web = root.join("web");
        let lib = root.join("lib");
        let custom = root.join("custom");
        for d in [
            web.clone(),
            lib.join("src/main/java/com/example/test"),
            lib.join("src/test/java"),
            custom.join("src2/java"),
        ] {
            fs::create_dir_all(d)?;
        }

        let lib_xml = "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></project>";
        let custom_xml = "<project><groupId>g</groupId><artifactId>custom</artifactId><version>1</version><build><sourceDirectory>src2/java</sourceDirectory></build></project>";
        fs::write(lib.join("pom.xml"), lib_xml)?;
        fs::write(
            lib.join("src/main/java/com/example/test/Main.java"),
            "class Main {}",
        )?;
        fs::write(lib.join("src/test/java/UnitTest.java"), "class UnitTest {}")?;
        fs::write(custom.join("pom.xml"), custom_xml)?;
        fs::write(custom.join("src2/java/C.java"), "class C {}")?;
        fs::write(
            web.join("pom.xml"),
            r#"<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><dependencies>
                <dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></dependency>
                <dependency><groupId>g</groupId><artifactId>custom</artifactId><version>1</version></dependency>
            </dependencies></project>"#,
        )?;

        std::thread::sleep(Duration::from_millis(20));
        install_fake(&repo, "g", "lib", "1", lib_xml.as_bytes(), true);
        install_fake(&repo, "g", "custom", "1", custom_xml.as_bytes(), true);
        assert!(plan_dependencies(&web, &repo, None)?.is_empty());

        // 1. 修改 src/test 下文件不应触发重建
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            lib.join("src/test/java/UnitTest.java"),
            "class UnitTest { int v = 2; }",
        )?;
        assert!(plan_dependencies(&web, &repo, None)?.is_empty());

        // 2. 修改 src/main 下的深层 test 包业务代码必须触发重建
        fs::write(
            lib.join("src/main/java/com/example/test/Main.java"),
            "class Main { int v = 2; }",
        )?;
        let p1 = plan_dependencies(&web, &repo, None)?;
        assert_eq!(p1.jars.len(), 1);
        assert_eq!(p1.jars[0].artifact_id, "lib");

        // 3. 修改非 src/ 前缀的自定义 sourceDirectory（src2/java）必须触发重建
        fs::write(custom.join("src2/java/C.java"), "class C { int v = 2; }")?;
        let p2 = plan_dependencies(&web, &repo, None)?;
        assert_eq!(p2.jars.len(), 2);
        assert!(p2.jars.iter().any(|m| m.artifact_id == "custom"));
        Ok(())
    }

    #[test]
    fn includes_parent_inherited_direct_dependencies() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let parent = root.join("biz-parent");
        let web = parent.join("app-web");
        let service = parent.join("biz-service");
        for d in [&web, &service] {
            fs::create_dir_all(d)?;
        }
        fs::write(
            parent.join("pom.xml"),
            r#"<project>
                <groupId>g</groupId><artifactId>biz-parent</artifactId><version>1</version><packaging>pom</packaging>
                <modules><module>app-web</module><module>biz-service</module></modules>
                <dependencies>
                    <dependency><groupId>g</groupId><artifactId>biz-service</artifactId><version>${project.version}</version></dependency>
                </dependencies>
            </project>"#,
        )?;
        fs::write(
            service.join("pom.xml"),
            "<project><parent><groupId>g</groupId><artifactId>biz-parent</artifactId><version>1</version></parent><artifactId>biz-service</artifactId></project>",
        )?;
        fs::write(
            web.join("pom.xml"),
            "<project><parent><groupId>g</groupId><artifactId>biz-parent</artifactId><version>1</version></parent><artifactId>app-web</artifactId><packaging>war</packaging></project>",
        )?;

        let plan = plan_dependencies(&web, &repo, Some(&parent))?;
        assert_eq!(plan.pom_count(), 1);
        assert_eq!(plan.jars.len(), 1);
        assert_eq!(plan.jars[0].artifact_id, "biz-service");
        Ok(())
    }

    #[test]
    fn prefers_nearest_module_and_isolates_parallel_projects_with_scope_root() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let proj_a = root.join("a-other");
        let proj_z = root.join("z-current");
        let lib_a = proj_a.join("shared-lib");
        let lib_z = proj_z.join("shared-lib");
        let web_z = proj_z.join("apps/web");
        for d in [
            root.join(".idea"),
            proj_z.join(".idea"),
            lib_a.clone(),
            lib_z.clone(),
            web_z.clone(),
        ] {
            fs::create_dir_all(d)?;
        }

        // 外层工作区残留 .idea/misc.xml 同时包含两个平行项目，且 a-other 路径字典序靠前。
        fs::write(
            root.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
                <option value="$PROJECT_DIR$/a-other/shared-lib/pom.xml"/>
                <option value="$PROJECT_DIR$/z-current/shared-lib/pom.xml"/>
                <option value="$PROJECT_DIR$/z-current/apps/web/pom.xml"/>
            </list></option></component></project>"#,
        )?;
        fs::write(
            proj_z.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
                <option value="$PROJECT_DIR$/shared-lib/pom.xml"/>
                <option value="$PROJECT_DIR$/apps/web/pom.xml"/>
            </list></option></component></project>"#,
        )?;
        let shared_pom = "<project><groupId>g</groupId><artifactId>shared-lib</artifactId><version>1</version></project>";
        fs::write(lib_a.join("pom.xml"), shared_pom)?;
        fs::write(lib_z.join("pom.xml"), shared_pom)?;
        fs::write(
            web_z.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>shared-lib</artifactId><version>1</version></dependency></dependencies></project>",
        )?;

        // 1. 即使 scope_root 为 None（合并了外层 .idea），邻近优先也必须命中 z-current/shared-lib。
        let unscoped = plan_dependencies(&web_z, &repo, None)?;
        assert_eq!(unscoped.jars.len(), 1);
        assert_eq!(unscoped.jars[0].dir, lib_z);

        // 2. 删除 z-current/shared-lib 后，传入项目级 scope_root = Some(&proj_z) 必须彻底隔绝 a-other。
        fs::remove_file(lib_z.join("pom.xml"))?;
        let scope = crate::project_scope_under(&root, &web_z);
        assert_eq!(scope.as_ref(), Some(&proj_z));
        let scoped = plan_dependencies(&web_z, &repo, scope.as_deref())?;
        assert!(scoped.is_empty());
        Ok(())
    }

    #[test]
    fn relative_path_returns_none_without_common_prefix() {
        assert_eq!(
            relative_path(Path::new("/abs/web/target"), Path::new("rel/module")),
            None
        );
        assert!(relative_path(Path::new("/abs/web/target"), Path::new("/abs/lib")).is_some());
    }

    #[test]
    fn canonicalizes_non_canonical_scope_root() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let real_proj = root.join("real-proj");
        let web = real_proj.join("app-web");
        let lib = real_proj.join("app-lib");
        fs::create_dir_all(&web)?;
        fs::create_dir_all(&lib)?;
        fs::write(
            lib.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>app-lib</artifactId><version>1</version></project>",
        )?;
        fs::write(
            web.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>app-web</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>app-lib</artifactId><version>1</version></dependency></dependencies></project>",
        )?;

        // 传入包含 `..` 的未规范化 scope_root（在 Unix 下额外测试符号链接，等价模拟 Windows Junction/大小写差异）
        let non_canonical = real_proj.join("app-web").join("..");
        let plan = plan_dependencies(&web, &repo, Some(&non_canonical))?;
        assert_eq!(plan.jars.len(), 1);
        assert_eq!(plan.jars[0].artifact_id, "app-lib");

        #[cfg(unix)]
        {
            let link_proj = root.join("link-proj");
            std::os::unix::fs::symlink(&real_proj, &link_proj)?;
            let linked_plan = plan_dependencies(&web, &repo, Some(&link_proj))?;
            assert_eq!(linked_plan.jars.len(), 1);
            assert_eq!(linked_plan.jars[0].artifact_id, "app-lib");
        }
        Ok(())
    }
}
