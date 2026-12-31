use crate::{Result, canonicalize_clean, user_home};
use quick_xml::{Reader, events::Event};
use serde::{
    Deserialize,
    de::{Deserializer, IgnoredAny, MapAccess, Visitor},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    hash::{Hash, Hasher},
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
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
    final_name: Option<String>,
    source_directory: Option<String>,
    resources: Resources,
    plugins: Option<Plugins>,
    plugin_management: Option<Management>,
    extensions: Option<serde::de::IgnoredAny>,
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
    profiles: Option<serde::de::IgnoredAny>,
}

#[derive(Clone)]
struct PomNode {
    dir: PathBuf,
    raw_bytes: Vec<u8>,
    pom: Pom,
    eff_group: Option<String>,
    eff_version: Option<String>,
}

// 未识别的插件内容仍允许普通构建，只关闭复用和自动并行。
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Management {
    plugins: Plugins,
    #[serde(rename = "$value")]
    extra: Vec<serde::de::IgnoredAny>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Plugins {
    plugin: Vec<Plugin>,
    #[serde(rename = "$value")]
    extra: Vec<serde::de::IgnoredAny>,
}

#[derive(Clone, Default)]
enum ConfigValue {
    Text(String),
    #[default]
    Complex,
}

impl<'de> Deserialize<'de> for ConfigValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ValueVisitor;
        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = ConfigValue;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Maven 插件配置项值")
            }

            fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(ConfigValue::Text(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(ConfigValue::Text(v))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut text: Option<String> = None;
                let mut complex = false;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "$text" {
                        let val: String = map.next_value()?;
                        match &mut text {
                            Some(prev) => prev.push_str(&val),
                            None => text = Some(val),
                        }
                    } else {
                        let _: IgnoredAny = map.next_value()?;
                        complex = true;
                    }
                }
                if complex {
                    Ok(ConfigValue::Complex)
                } else {
                    Ok(ConfigValue::Text(text.unwrap_or_default()))
                }
            }
        }
        deserializer.deserialize_any(ValueVisitor)
    }
}

#[derive(Clone, Default)]
struct PluginConfig {
    entries: Vec<(String, ConfigValue)>,
}

impl<'de> Deserialize<'de> for PluginConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ConfigVisitor;
        impl<'de> Visitor<'de> for ConfigVisitor {
            type Value = PluginConfig;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Maven 插件 <configuration> 块")
            }

            fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E> {
                let mut entries = Vec::new();
                if !v.trim().is_empty() {
                    entries.push(("$text".into(), ConfigValue::Text(v.to_owned())));
                }
                Ok(PluginConfig { entries })
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let val: ConfigValue = map.next_value()?;
                    if key == "$text"
                        && matches!(&val, ConfigValue::Text(text) if text.trim().is_empty())
                    {
                        continue;
                    }
                    entries.push((key, val));
                }
                Ok(PluginConfig { entries })
            }
        }
        deserializer.deserialize_any(ConfigVisitor)
    }
}

const CODEGEN_MARKERS: &[&str] = &["lombok", "kotlin", "aspectj", "mapstruct", "scala-"];

fn has_codegen_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    CODEGEN_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn is_codegen_dep(dep: &Dep) -> bool {
    dep.group_id.as_deref().is_some_and(has_codegen_marker) || has_codegen_marker(&dep.artifact_id)
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Plugin {
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    configuration: Option<PluginConfig>,
    #[serde(rename = "$value")]
    extra: Vec<serde::de::IgnoredAny>,
}

impl Plugin {
    fn compiler_options_safe(&self, parameters_argument: bool) -> bool {
        self.extra.is_empty()
            && self.configuration.as_ref().is_none_or(|config| {
                config.entries.iter().all(|(k, v)| match k.as_str() {
                    "source" | "target" | "release" | "encoding" | "parameters" | "debug"
                    | "showWarnings" => true,
                    "compilerArgument" if parameters_argument => {
                        matches!(v, ConfigValue::Text(text) if text.trim() == "-parameters")
                    }
                    _ => false,
                })
            })
    }
}

fn standard_plugins(build: &Build) -> (bool, bool) {
    if build
        .plugin_management
        .as_ref()
        .is_some_and(|m| !m.extra.is_empty())
    {
        return (false, false);
    }
    let mut parallel = true;
    let plain = build
        .plugins
        .iter()
        .chain(build.plugin_management.iter().map(|m| &m.plugins))
        .all(|plugins| {
            plugins.extra.is_empty()
                && !plugins.plugin.is_empty()
                && plugins.plugin.iter().all(|p| {
                    if !p.extra.is_empty() {
                        return false;
                    }
                    // 仅允许明确指定的稳定 3.x 插件，未知版本保留串行。
                    parallel &= p.version.as_deref().is_some_and(|v| {
                        let mut parts = v.split('.');
                        parts.next() == Some("3")
                            && parts.next().is_some_and(|n| n.parse::<u16>().is_ok())
                            && parts.next().is_some_and(|n| n.parse::<u16>().is_ok())
                            && parts.next().is_none()
                    });
                    p.group_id
                        .as_deref()
                        .is_none_or(|g| g == "org.apache.maven.plugins")
                        && match p.artifact_id.as_str() {
                            "maven-compiler-plugin" => p.compiler_options_safe(false),
                            "maven-jar-plugin"
                            | "maven-resources-plugin"
                            | "maven-install-plugin"
                            | "maven-clean-plugin"
                            | "maven-surefire-plugin" => p.configuration.is_none(),
                            _ => false,
                        }
                })
        });
    (plain, plain && parallel)
}

// flatten-maven-plugin / maven-shade-plugin 会在 install 时改写写入仓库的 POM，不能要求与源码 pom.xml 逐字节一致。
// 仅检查实际生效的 <build><plugins>；单独出现在 <pluginManagement> 中不会执行改写。
fn rewrites_installed_pom(node: &PomNode) -> bool {
    node.pom
        .build
        .plugins
        .iter()
        .flat_map(|ps| &ps.plugin)
        .any(|p| {
            matches!(
                p.artifact_id.as_str(),
                "flatten-maven-plugin" | "maven-shade-plugin"
            )
        })
}

fn sanitize_final_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.contains('$')
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
    {
        return None;
    }
    Some(format!("{name}.jar"))
}

// 外部父 POM 的管理项不一定参与当前 JAR 构建。只放行标准生命周期和已知的元数据插件。
fn inherited_build_safe(node: &PomNode) -> bool {
    let build = &node.pom.build;
    if node.pom.profiles.is_some()
        || build.extensions.is_some()
        || node.has_annotation_processor_property()
    {
        return false;
    }
    for plugins in build
        .plugins
        .iter()
        .chain(build.plugin_management.iter().map(|m| &m.plugins))
    {
        for p in &plugins.plugin {
            let group = p.group_id.as_deref().unwrap_or("org.apache.maven.plugins");
            let id = p.artifact_id.as_str();
            if group == "org.apache.maven.plugins"
                && id == "maven-compiler-plugin"
                && !p.compiler_options_safe(true)
            {
                return false;
            }
        }
    }
    build.plugins.as_ref().is_none_or(|ps| {
        ps.extra.is_empty()
            && ps.plugin.iter().all(|p| {
                matches!(
                    (
                        p.group_id.as_deref().unwrap_or("org.apache.maven.plugins"),
                        p.artifact_id.as_str(),
                    ),
                    (
                        "org.apache.maven.plugins",
                        "maven-compiler-plugin"
                            | "maven-jar-plugin"
                            | "maven-deploy-plugin"
                            | "maven-release-plugin"
                            | "maven-javadoc-plugin",
                    ) | ("pl.project13.maven", "git-commit-id-plugin")
                        | ("org.codehaus.mojo", "buildnumber-maven-plugin")
                        | ("org.zeroturnaround", "jrebel-maven-plugin")
                )
            })
    })
}

impl PomNode {
    fn has_annotation_processor_property(&self) -> bool {
        self.pom
            .properties
            .keys()
            .any(|k| k.to_ascii_lowercase().contains("annotationprocessor"))
    }

    fn build_features(&self) -> (bool, bool) {
        let build = &self.pom.build;
        let plain = build.extensions.is_none()
            && self.pom.profiles.is_none()
            && !self.has_annotation_processor_property()
            && !self.pom.dependencies.dependency.iter().any(is_codegen_dep);
        if !plain {
            (false, false)
        } else if build.plugins.is_none() && build.plugin_management.is_none() {
            (true, true)
        } else {
            standard_plugins(build)
        }
    }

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
    pub(crate) parallel_layer: Option<usize>,
}

#[derive(Debug, Default)]
pub struct DependencyPlan {
    /// 按拓扑层级分组的待安装本地父 POM / BOM：前一层必须先于后一层安装。
    pub pom_layers: Vec<Vec<PendingModule>>,
    pub jars: Vec<PendingModule>,
    pub state: BuildState,
    pub shared: usize,
    pub cache_hit: bool,
    pub cached_modules: usize,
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

impl Pom {
    fn effective_group(&self) -> Option<&str> {
        self.group_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.parent
                    .as_ref()
                    .and_then(|p| p.group_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }

    fn effective_version(&self) -> Option<&str> {
        self.version
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.parent
                    .as_ref()
                    .and_then(|p| p.version.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    }
}

fn parse_pom(raw_bytes: &[u8]) -> Result<Pom> {
    let xml = String::from_utf8_lossy(raw_bytes);
    let pom: Pom = quick_xml::de::from_str(xml.trim_start_matches('\u{feff}'))?;
    Ok(pom)
}

fn read_node(pom_file: &Path) -> Result<Arc<PomNode>> {
    parse_node(pom_file, fs::read(pom_file)?)
}

fn parse_node(pom_file: &Path, raw_bytes: Vec<u8>) -> Result<Arc<PomNode>> {
    // 缓存原始解析结果。每次仍读文件并在锁外逐字节比较，版本展开只修改请求自己的副本。
    static PARSED: crate::BoundedCache<Arc<PomNode>> =
        crate::BoundedCache::new(512, 16 * 1024 * 1024);
    let cacheable = raw_bytes.len() <= 256 * 1024;
    if cacheable
        && let Some(node) = PARSED
            .get(pom_file, |n| Some(Arc::clone(n)))
            .filter(|n| n.raw_bytes == raw_bytes)
    {
        return Ok(node);
    }
    let pom = parse_pom(&raw_bytes)?;
    let eff_group = pom.effective_group().map(str::to_string);
    let eff_version = pom.effective_version().map(str::to_string);
    let dir = pom_file.parent().ok_or("缺少 POM 所在目录")?.to_path_buf();
    let node = Arc::new(PomNode {
        dir,
        raw_bytes,
        pom,
        eff_group,
        eff_version,
    });
    if cacheable {
        PARSED.insert(pom_file.to_owned(), node.raw_bytes.len(), Arc::clone(&node));
    }
    Ok(node)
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
    let raw = fs::read(path).ok()?;
    let xml = String::from_utf8_lossy(&raw);
    let mut reader = Reader::from_str(&xml);
    let mut depth: usize = 0;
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
            Event::End(_) => depth = depth.saturating_sub(1),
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
) -> BTreeMap<PathBuf, Arc<PomNode>> {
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
) -> BTreeMap<PathBuf, Arc<PomNode>> {
    let home = user_home().ok();
    let mut nodes: Option<BTreeMap<PathBuf, Arc<PomNode>>> = None;

    // 1. 优先读取所属 IDEA 项目的 .idea/misc.xml；遇到多级 .idea 时不提前中断，
    //    合并所有包含当前 web 模块的清单（内层优先保留，外层补充跨目录组件）。
    for anc in crate::toolchain::idea_ancestors(web, scope_root, home.as_deref()).skip(1) {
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
                "project.artifactId" | "pom.artifactId" => Some(node.pom.artifact_id.trim()),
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
    external: External,
    props: HashMap<String, String>,
    dep_mgmt: HashMap<DepKey, Dep>,
    imports: Vec<Arc<EffectiveEnv>>,
    abi_safe: bool,
    rewrites_pom: bool,
    final_name: Option<String>,
    /// 自身与 `<parent>` 链上直接声明的有效 `<dependencies>`（不从 `scope=import` BOM 继承）。
    deps: Vec<Dep>,
    local_poms: BTreeSet<PathBuf>,
    /// 当前节点自身直接 `scope=import` 引入的本地 BOM 目录，供拓扑排序使用。
    direct_local_boms: BTreeSet<PathBuf>,
}

impl EffectiveEnv {
    // 显式管理项优先，BOM 按导入顺序查找。共享父模型，避免为每个消费者展开整张表。
    fn managed(&self, key: &DepKey) -> Option<&Dep> {
        fn lookup<'a>(
            env: &'a EffectiveEnv,
            key: &DepKey,
            visited: &mut BTreeSet<*const EffectiveEnv>,
        ) -> Option<&'a Dep> {
            if !visited.insert(env) {
                return None;
            }
            env.dep_mgmt
                .get(key)
                .or_else(|| env.imports.iter().find_map(|bom| lookup(bom, key, visited)))
        }
        if self.imports.is_empty() {
            return self.dep_mgmt.get(key);
        }
        lookup(self, key, &mut BTreeSet::new())
    }
}

struct Resolver<'a> {
    local_repo: &'a Path,
    external: HashMap<std::ffi::OsString, Option<u64>>,
    cached: ModuleCache,
    imports: ImportCache,
    new_imports: ImportCache,
    resolved: ModuleCache,
    hits: usize,
    nodes: &'a BTreeMap<PathBuf, Arc<PomNode>>,
    by_coord: HashMap<(String, String, String), PathBuf>,
    repo_cache: HashMap<(String, String, String), Option<Arc<PomNode>>>,
    env_cache: HashMap<(String, String, String), Arc<EffectiveEnv>>,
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
    fn new(web: &Path, local_repo: &'a Path, nodes: &'a BTreeMap<PathBuf, Arc<PomNode>>) -> Self {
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
            external: HashMap::new(),
            cached: ModuleCache::new(),
            imports: ImportCache::new(),
            new_imports: ImportCache::new(),
            resolved: ModuleCache::new(),
            hits: 0,
            nodes,
            by_coord,
            repo_cache: HashMap::new(),
            env_cache: HashMap::new(),
            in_progress: BTreeSet::new(),
        }
    }

    fn read_repo_pom(
        &mut self,
        g: &str,
        a: &str,
        v: &str,
        inputs: &mut External,
    ) -> Option<Arc<PomNode>> {
        let key = (g.to_string(), a.to_string(), v.to_string());
        let path = repo_artifact_dir(self.local_repo, g, a, v).join(format!("{a}-{v}.pom"));
        let loaded = self.repo_cache.entry(key).or_insert_with(|| {
            let bytes = fs::read(&path).ok();
            self.external
                .insert(path.as_os_str().to_owned(), bytes.as_ref().map(fingerprint));
            parse_node(&path, bytes?).ok()
        });
        let path = path.into_os_string();
        inputs.insert(path.clone(), self.external[&path]);
        loaded.clone()
    }

    fn current_inputs(&mut self, inputs: &External) -> bool {
        inputs.iter().all(|(path, stamp)| {
            self.external
                .entry(path.clone())
                .or_insert_with(|| fs::read(path).ok().map(fingerprint))
                == stamp
        })
    }

    // 仅缓存深度为零的模块结果，避免把截断的 BOM 链或父级上下文带到另一入口。
    fn module(&mut self, node: &Arc<PomNode>) -> Arc<ModuleModel> {
        if let Some(found) = self.resolved.get(&node.dir) {
            return found.clone();
        }
        let value = if let Some(found) = self.cached.remove(&node.dir)
            && self.current_inputs(&found.external)
        {
            self.hits += 1;
            found
        } else {
            let env = self.effective_env(node, 0);
            Arc::new(ModuleModel {
                deps: env.deps.clone(),
                local_poms: env.local_poms.clone(),
                direct_local_boms: env.direct_local_boms.clone(),
                abi_safe: env.abi_safe,
                rewrites_pom: env.rewrites_pom,
                final_name: env.final_name.clone(),
                external: env.external.clone(),
            })
        };
        self.resolved.insert(node.dir.clone(), value.clone());
        value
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

    fn effective_env(&mut self, node: &Arc<PomNode>, depth: usize) -> Arc<EffectiveEnv> {
        self.effective_env_checked(node, depth).0
    }

    fn effective_env_checked(
        &mut self,
        node: &Arc<PomNode>,
        depth: usize,
    ) -> (Arc<EffectiveEnv>, bool) {
        let cache_key = node.coord();
        if let Some(ref key) = cache_key {
            if let Some(cached) = self.env_cache.get(key) {
                return (Arc::clone(cached), true);
            }
            // 只跨请求共享完整的第一层导入，保留相同的最大递归深度。
            if depth == 1
                && let Some((raw, cached)) = self.imports.remove(&node.dir)
                && raw == fingerprint(&node.raw_bytes)
                && self.current_inputs(&cached.external)
            {
                self.env_cache.insert(key.clone(), cached.clone());
                return (cached, true);
            }
            if !self.in_progress.insert(key.clone()) {
                return (Arc::new(EffectiveEnv::default()), false);
            }
        }

        let mut complete = true;
        let mut env = EffectiveEnv::default();
        let mut chain: Vec<Arc<PomNode>> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut cur = Some(Arc::clone(node));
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
                    cur = Some(Arc::clone(pnode));
                } else {
                    cur = None;
                }
            } else if let Some(ref p) = next_parent
                && let (Some(g), Some(v)) = (p.group_id.as_deref(), p.version.as_deref())
            {
                cur =
                    self.read_repo_pom(g.trim(), p.artifact_id.trim(), v.trim(), &mut env.external);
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
        env.rewrites_pom = chain.iter().any(|n| rewrites_installed_pom(n));
        env.final_name = chain
            .iter()
            .find_map(|n| n.pom.build.final_name.as_deref())
            .and_then(|raw| sanitize_final_name(&resolve_props(raw, &env.props, node)));
        env.abi_safe = complete
            && chain.last().is_some_and(|n| n.pom.parent.is_none())
            && chain.iter().all(|n| {
                if self.nodes.contains_key(&n.dir) {
                    n.build_features().0
                } else {
                    inherited_build_safe(n)
                }
            });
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
                    self.read_repo_pom(&dg, &da, &dv, &mut env.external)
                };
                if let Some(bom_node) = bom_node {
                    let (bom_env, bom_complete) = self.effective_env_checked(&bom_node, depth + 1);
                    complete &= bom_complete;
                    env.local_poms.extend(bom_env.local_poms.iter().cloned());
                    env.external.extend(bom_env.external.clone());
                    env.imports.push(bom_env);
                }
            }
        }

        for (key, mut dep) in direct {
            if let Some(managed) = env.managed(&key) {
                dep.inherit(managed);
            }
            if is_build_dep(&dep) {
                env.deps.push(dep);
            }
        }
        env.abi_safe &= complete && !env.deps.iter().any(is_codegen_dep);
        let rc = Arc::new(env);
        if let Some(key) = cache_key {
            self.in_progress.remove(&key);
            if complete {
                if depth == 1 {
                    self.new_imports
                        .insert(node.dir.clone(), (fingerprint(&node.raw_bytes), rc.clone()));
                }
                self.env_cache.insert(key, Arc::clone(&rc));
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

/// 跨编译器版本稳定的确定性 SipHash-2-4 实现，避免磁盘持久化指纹和跨进程锁文件名随 Rust 版本漂移。
struct StableHasher {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    buf: [u8; 8],
    buf_len: usize,
    total_len: usize,
}

impl StableHasher {
    const fn with_keys(k0: u64, k1: u64) -> Self {
        Self {
            v0: k0 ^ 0x736f_6d65_7073_6575,
            v1: k1 ^ 0x646f_7261_6e64_6f6d,
            v2: k0 ^ 0x6c79_6765_6e65_7261,
            v3: k1 ^ 0x7465_6462_7974_6573,
            buf: [0; 8],
            buf_len: 0,
            total_len: 0,
        }
    }

    const fn new() -> Self {
        // 固定键 "quicklauncher_v1"
        Self::with_keys(0x7175_6963_6b6c_6175, 0x6e63_6865_725f_7631)
    }

    #[inline]
    fn sipround(&mut self) {
        self.v0 = self.v0.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(13);
        self.v1 ^= self.v0;
        self.v0 = self.v0.rotate_left(32);
        self.v2 = self.v2.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(16);
        self.v3 ^= self.v2;
        self.v0 = self.v0.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(21);
        self.v3 ^= self.v0;
        self.v2 = self.v2.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(17);
        self.v1 ^= self.v2;
        self.v2 = self.v2.rotate_left(32);
    }

    #[inline]
    fn compress(&mut self, m: u64) {
        self.v3 ^= m;
        self.sipround();
        self.sipround();
        self.v0 ^= m;
    }
}

impl Hasher for StableHasher {
    fn write(&mut self, mut bytes: &[u8]) {
        self.total_len = self.total_len.wrapping_add(bytes.len());
        if self.buf_len > 0 {
            let take = (8 - self.buf_len).min(bytes.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&bytes[..take]);
            self.buf_len += take;
            bytes = &bytes[take..];
            if self.buf_len == 8 {
                let m = u64::from_le_bytes(self.buf);
                self.compress(m);
                self.buf_len = 0;
            }
        }
        while bytes.len() >= 8 {
            let m = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            self.compress(m);
            bytes = &bytes[8..];
        }
        if !bytes.is_empty() {
            self.buf[..bytes.len()].copy_from_slice(bytes);
            self.buf_len = bytes.len();
        }
    }

    fn finish(&self) -> u64 {
        let mut h = Self {
            v0: self.v0,
            v1: self.v1,
            v2: self.v2,
            v3: self.v3,
            buf: self.buf,
            buf_len: self.buf_len,
            total_len: self.total_len,
        };
        let mut tail = ((h.total_len as u64) & 0xff) << 56;
        for (i, &byte) in h.buf[..h.buf_len].iter().enumerate() {
            tail |= (byte as u64) << (i * 8);
        }
        h.compress(tail);
        h.v2 ^= 0xff;
        h.sipround();
        h.sipround();
        h.sipround();
        h.sipround();
        h.v0 ^ h.v1 ^ h.v2 ^ h.v3
    }
}

pub(crate) fn fingerprint(value: impl Hash) -> u64 {
    let mut hash = StableHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

#[derive(Debug)]
struct PomInstallSnapshot {
    content_hash: Option<u64>,
    remote_repos: Option<(String, u64)>,
    version_meta: Option<(String, u64)>,
    #[cfg(unix)]
    file_meta: Option<(u64, i64, i64)>,
    #[cfg(not(unix))]
    artifact_meta: Option<(String, u64)>,
}

fn bounded_file_hash(path: &Path, max_bytes: u64) -> Option<u64> {
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    Some(fingerprint(buf))
}

fn metadata_signature(path: &Path) -> Option<(String, u64)> {
    Some((artifact_stamp(path)?, bounded_file_hash(path, 1024 * 1024)?))
}

#[cfg(unix)]
fn unix_file_meta(path: &Path) -> Option<(u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    meta.is_file()
        .then(|| (meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

impl PomInstallSnapshot {
    fn capture(pom_path: &Path) -> Self {
        let ver_dir = pom_path.parent();
        Self {
            content_hash: bounded_file_hash(pom_path, crate::abi::MAX_JAR),
            remote_repos: ver_dir.and_then(|d| metadata_signature(&d.join("_remote.repositories"))),
            version_meta: ver_dir
                .and_then(|d| metadata_signature(&d.join("maven-metadata-local.xml"))),
            #[cfg(unix)]
            file_meta: unix_file_meta(pom_path),
            #[cfg(not(unix))]
            artifact_meta: ver_dir
                .and_then(Path::parent)
                .and_then(|d| metadata_signature(&d.join("maven-metadata-local.xml"))),
        }
    }

    fn updated(&self, pom_path: &Path) -> bool {
        let after = Self::capture(pom_path);
        if (after.content_hash.is_some() && after.content_hash != self.content_hash)
            || (after.remote_repos.is_some() && after.remote_repos != self.remote_repos)
            || (after.version_meta.is_some() && after.version_meta != self.version_meta)
        {
            return true;
        }
        #[cfg(unix)]
        if after.file_meta.is_some() && after.file_meta != self.file_meta {
            return true;
        }
        #[cfg(not(unix))]
        if self.remote_repos.is_none()
            && after.remote_repos.is_none()
            && self.version_meta.is_none()
            && after.version_meta.is_none()
            && after.artifact_meta.is_some()
            && after.artifact_meta != self.artifact_meta
        {
            return true;
        }
        false
    }
}

#[derive(Debug)]
struct Artifact {
    path: PathBuf,
    coord: (String, String, String),
    stamp: Option<String>,
    record: PathBuf,
    previous: String,
    source: Option<String>,
    install: bool,
    rewrite_source: Option<u64>,
    pom_was_outdated: bool,
    pom_before: Option<PomInstallSnapshot>,
    target_name: Option<String>,
    input: u64,
    external: Option<u64>,
    module_dir: PathBuf,
    compared: Option<Vec<u8>>,
    target_before: Option<String>,
    companion: Option<String>,
}

fn same_file_contents(a: &Path, b: &Path) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (fs::File::open(a), fs::File::open(b)) else {
        return false;
    };
    let (Ok(ma), Ok(mb)) = (fa.metadata(), fb.metadata()) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() > crate::abi::MAX_JAR || ma.len() != mb.len() {
        return false;
    }
    let mut ba = [0_u8; 64 * 1024];
    let mut bb = [0_u8; 64 * 1024];
    let mut remaining = ma.len();
    while remaining > 0 {
        let n = remaining.min(ba.len() as u64) as usize;
        if fa.read_exact(&mut ba[..n]).is_err()
            || fb.read_exact(&mut bb[..n]).is_err()
            || ba[..n] != bb[..n]
        {
            return false;
        }
        remaining -= n as u64;
    }
    fa.read(&mut ba[..1]).ok() == Some(0) && fb.read(&mut bb[..1]).ok() == Some(0)
}

impl Artifact {
    fn input_key(
        node: &PomNode,
        path: &Path,
        source: &Option<String>,
        context: Option<u64>,
    ) -> u64 {
        fingerprint((&node.dir, path, &node.raw_bytes, source, context))
    }

    fn inspect(
        repo: &Path,
        path: PathBuf,
        source: Option<String>,
        node: &PomNode,
        context: Option<u64>,
        rewrite_source: Option<u64>,
    ) -> Result<Self> {
        let coord = node.coord().ok_or("缺少有效 POM 坐标")?;
        // 按仓库相对路径共享记录，避免将用户坐标直接拼到元数据目录下。
        let key = fingerprint(path.strip_prefix(repo).unwrap_or(&path));
        let record = repo.join(".quicklauncher").join(format!("{key:016x}"));
        Ok(Self {
            coord,
            stamp: artifact_stamp(&path),
            previous: read_record(&record)?,
            module_dir: node.dir.clone(),
            compared: None,
            target_before: None,
            companion: source
                .as_ref()
                .and_then(|_| artifact_stamp(&path.with_extension("pom"))),
            external: None,
            input: Self::input_key(node, &path, &source, context),
            path,
            record,
            source,
            install: false,
            rewrite_source,
            pom_was_outdated: false,
            pom_before: None,
            target_name: None,
        })
    }

    // 来源首行沿用原格式。仅改写型插件在第二行记录源码、构建上下文与实际安装的 POM。
    fn owner(&self) -> &str {
        self.previous.lines().next().unwrap_or_default()
    }

    fn pom_record(&self, source: u64) -> Result<String> {
        let pom_path = self.path.with_extension("pom");
        let installed = fs::read(&pom_path)?;
        let xml = String::from_utf8_lossy(&installed);
        crate::toolchain::validate_xml(&xml, "project").map_err(|e| {
            format!(
                "仓库 POM 无法解析，不能确认改写结果 {}：{e}",
                pom_path.display()
            )
        })?;
        let pom = parse_pom(&installed).map_err(|e| {
            format!(
                "仓库 POM 无法解析，不能确认改写结果 {}：{e}",
                pom_path.display()
            )
        })?;
        let (expected_g, expected_a, expected_v) = &self.coord;
        let a = pom.artifact_id.trim();
        let a_ok = !a.is_empty() && (a.contains('$') || a == expected_a);
        let g_ok = pom
            .effective_group()
            .is_some_and(|g| g.contains('$') || g == expected_g);
        let v_ok = pom
            .effective_version()
            .is_some_and(|v| v.contains('$') || v == expected_v);
        if !a_ok || !g_ok || !v_ok {
            return Err(format!(
                "仓库 POM 坐标与模块不匹配，不能确认改写结果：{}",
                pom_path.display()
            )
            .into());
        }
        Ok(format!(
            "!pom {source:016x} {:016x}",
            fingerprint(installed)
        ))
    }

    fn pom_changed(&self, node: &PomNode) -> bool {
        if let Some(record) = self.previous.lines().nth(1) {
            return !self.rewrite_source.is_some_and(|source| {
                self.pom_record(source)
                    .is_ok_and(|current| current == record)
            });
        }
        pom_bytes_differ(&node.raw_bytes, &self.path.with_extension("pom"))
    }

    fn target_jar(&self) -> PathBuf {
        let name = self
            .target_name
            .as_deref()
            .map(std::ffi::OsStr::new)
            .unwrap_or_else(|| self.path.file_name().unwrap());
        self.module_dir.join("target").join(name)
    }

    // 可复现构建、粗粒度时间戳或 flatten 跳过覆写可能保留仓库文件的 stamp。
    // 普通 POM 仅在预检时不同且安装后内容一致时放行；
    // 改写型 POM 需确认仓库 POM 内容、文件状态或同版本元数据在本轮安装期间实际更新（随后由 pom_record 校验 XML 与坐标）；
    // JAR 仅在本轮新生成的目标与仓库逐字节一致时放行。
    fn rebuilt_identically(&self) -> bool {
        if self.source.is_none() {
            if self.rewrite_source.is_some() {
                return self.pom_was_outdated
                    && self
                        .pom_before
                        .as_ref()
                        .is_some_and(|before| before.updated(&self.path));
            }
            return self.pom_was_outdated
                && fs::read(self.module_dir.join("pom.xml"))
                    .is_ok_and(|raw| !pom_bytes_differ(&raw, &self.path));
        }
        let target = self.target_jar();
        if self.target_before == artifact_stamp(&target) {
            return false;
        }
        same_file_contents(&target, &self.path)
    }

    fn installed(&self) -> Result<String> {
        let stamp = installed_stamp(&self.path)?;
        if self.source.is_some() {
            installed_stamp(&self.path.with_extension("pom"))?;
        }
        if self.stamp.as_ref() == Some(&stamp) && !self.rebuilt_identically() {
            return Err(format!("无法确认 Maven 已更新安装产物：{}", self.path.display()).into());
        }
        Ok(stamp)
    }

    fn verify_inputs(&self, context: Option<u64>, check_repo_pom: bool) -> Result<Option<String>> {
        let node = read_node(&self.module_dir.join("pom.xml"))?;
        let source = if self.source.is_some() {
            Some(collect_sources(&node)?.identity(&self.module_dir, context, self.external))
        } else {
            None
        };
        if Self::input_key(&node, &self.path, &source, context) != self.input {
            return Err(format!(
                "构建输入或仓库 POM 已变化，请重新启动应用：{}",
                self.module_dir.display()
            )
            .into());
        }
        if check_repo_pom {
            if self.install {
                if let Some(rewrite) = self.rewrite_source {
                    return Ok(Some(self.pom_record(rewrite)?));
                }
                if pom_bytes_differ(&node.raw_bytes, &self.path.with_extension("pom")) {
                    return Err(format!(
                        "构建输入或仓库 POM 已变化，请重新启动应用：{}",
                        self.module_dir.display()
                    )
                    .into());
                }
            } else if self.pom_changed(&node) {
                return Err(format!(
                    "构建输入或仓库 POM 已变化，请重新启动应用：{}",
                    self.module_dir.display()
                )
                .into());
            }
        }
        Ok(None)
    }

    fn verify(&self) -> Result<()> {
        if self.compared.as_ref().is_some_and(|bytes| {
            crate::abi::snapshot(&self.path, crate::abi::MAX_JAR).as_ref() != Some(bytes)
        }) || (!self.install
            && self.source.is_some()
            && artifact_stamp(&self.path.with_extension("pom")) != self.companion)
            || artifact_stamp(&self.path) != self.stamp
            || read_record(&self.record)? != self.previous
        {
            return Err(format!("本地依赖已变化，请重新启动应用：{}", self.path.display()).into());
        }
        Ok(())
    }
}

/// 仅供已等待同一轮构建的服务使用，不写入磁盘。
#[derive(Default)]
pub struct CompletedBuild(HashMap<PathBuf, (u64, Option<String>, bool)>);

impl CompletedBuild {
    fn matches(&self, artifact: &Artifact) -> Option<bool> {
        let (input, stamp, installed) = self.0.get(&artifact.path)?;
        (*input == artifact.input && stamp.is_some() && *stamp == artifact.stamp)
            .then_some(*installed)
    }
}

#[derive(Debug, Default)]
pub struct BuildState {
    work_dirs: BTreeSet<PathBuf>,
    settings: crate::toolchain::BuildSettings,
    context: Option<u64>,
    file: PathBuf,
    sources: String,
    pending: String,
    artifacts: Vec<Artifact>,
    previous: String,
    previous_pending: String,
    locks: Vec<BuildLock>,
    // 只比较首批中的直接变更，消费者必须覆盖所有变化的上游。
    reuse: BTreeMap<PathBuf, Vec<u8>>,
    consumers: Edges,
    pub(crate) skipped: BTreeSet<PathBuf>,
    model: Option<Arc<Model>>,
}

fn read_record(file: &Path) -> Result<String> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("无法读取构建记录 {}：{e}", file.display()).into()),
    }
}

fn installed_stamp(path: &Path) -> Result<String> {
    let stamp = artifact_stamp(path)
        .ok_or_else(|| format!("安装产物缺失、为空或不可用：{}", path.display()))?;
    fs::File::open(path).map_err(|e| format!("无法读取安装产物 {}：{e}", path.display()))?;
    Ok(stamp)
}

fn artifact_stamp(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let time = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    Some(format!("{}:{}", time.as_nanos(), meta.len()))
}

#[derive(Debug)]
struct BuildLock(fs::File);

impl Drop for BuildLock {
    fn drop(&mut self) {
        // 并行创建子进程时可能短暂共享文件描述符，不能只依赖最后一个副本关闭。
        let _ = self.0.unlock();
    }
}

// 锁文件保留在原位置，删除后其他进程可能锁定不同的文件。
fn acquire_lock(path: &Path, shared: bool, message: &str) -> Result<BuildLock> {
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
        Ok(()) => Ok(BuildLock(file)),
        Err(fs::TryLockError::WouldBlock) => Err(message.into()),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn build_context(
    dirs: &BTreeSet<PathBuf>,
    manifest: &Path,
    settings: Option<u64>,
) -> Result<(Option<u64>, bool)> {
    let mut configs = Vec::new();
    for dir in dirs {
        if let Some(key) = crate::maven_context(dir)? {
            configs.push(key);
        }
    }
    // -f 指定的聚合 POM 与清单位于同一目录。没有独立 .mvn 时继承已检查的 Web 配置。
    if let Some(target) = manifest.parent()
        && target.join(".mvn").is_dir()
    {
        let aggregate = crate::maven_context(target)?;
        // 空目录也可能遮蔽上级配置。
        if aggregate.is_some() || !configs.is_empty() {
            configs.push(fingerprint((target, aggregate)));
        }
    }
    let custom = !configs.is_empty();
    let key = (custom || settings.is_some()).then(|| fingerprint((configs, settings)));
    Ok((key, custom))
}

impl BuildState {
    /// 仅供本实例调度。仓库文件锁及快照复核仍是执行前的最终检查。
    pub fn build_inputs(&self) -> impl Iterator<Item = (&Path, u64, bool)> {
        self.artifacts.iter().flat_map(|a| {
            [
                (a.path.as_path(), a.input, a.install),
                // 不同仓库仍可能同时写同一个模块的 target。
                (a.module_dir.as_path(), a.input, a.install),
            ]
        })
    }

    fn verify_context(&self) -> Result<()> {
        if let Some(model) = &self.model {
            let (path, expected) = &model.web_pom;
            if !fs::read(path).is_ok_and(|bytes| fingerprint(bytes) == *expected) {
                return Err(format!(
                    "Web 模块 POM 已变化或无法读取，请重新启动应用：{}",
                    path.display()
                )
                .into());
            }
            if !model.current() {
                return Err("仓库父 POM 或 BOM 已变化，请重新启动应用".into());
            }
        }
        self.settings.verify()?;
        if build_context(&self.work_dirs, &self.file, self.settings.key())?.0 != self.context {
            return Err("Maven 配置已变化，请重新启动应用".into());
        }
        Ok(())
    }

    pub(crate) fn reserve(&mut self) -> Result<()> {
        self.verify_context()?;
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
        for artifact in &mut self.artifacts {
            if artifact.install && artifact.stamp.is_some() {
                if artifact.source.is_some() {
                    artifact.target_before = artifact_stamp(&artifact.target_jar());
                } else if artifact.rewrite_source.is_some() {
                    artifact.pom_before = Some(PomInstallSnapshot::capture(&artifact.path));
                }
            }
        }
        if !self.pending.is_empty() {
            crate::atomic_write(
                &self.file.with_extension("pending"),
                self.pending.as_bytes(),
            )?;
        }
        Ok(())
    }

    pub fn can_check_reuse(&self) -> bool {
        !self.reuse.is_empty()
    }

    pub(crate) fn confirm_first_batch(&mut self, batch: &[PendingModule]) {
        self.reuse
            .retain(|dir, _| batch.iter().any(|m| &m.dir == dir));
    }

    pub fn reuse_after_first_install(&mut self) -> usize {
        let before = std::mem::take(&mut self.reuse);
        if self.locks.is_empty() || before.is_empty() {
            return 0;
        }
        let mut budget = crate::abi::MAX_JAR;
        let mut compatible = BTreeSet::new();
        let mut snapshots = Vec::new();
        for (idx, root) in self.artifacts.iter().enumerate() {
            let Some(jar) = before.get(&root.module_dir) else {
                continue;
            };
            let Ok(stamp) = root.installed() else {
                continue;
            };
            let Some(bytes) = crate::abi::snapshot(&root.path, budget) else {
                continue;
            };
            budget -= bytes.len() as u64;
            if artifact_stamp(&root.path).as_ref() == Some(&stamp)
                && crate::abi::compatible(jar, &bytes).is_some()
            {
                compatible.insert(root.module_dir.clone());
                snapshots.push((idx, stamp, bytes));
            }
        }
        if compatible.is_empty()
            || self.artifacts.iter().filter(|a| a.install).any(|a| {
                // 仅对首批已安装模块复核仓库 POM；后续尚未安装的批次只复核本地输入未变化。
                let check_repo_pom = before.contains_key(&a.module_dir);
                a.verify_inputs(self.context, check_repo_pom).is_err()
            })
        {
            return 0;
        }
        for (idx, stamp, bytes) in snapshots {
            let root = &mut self.artifacts[idx];
            root.stamp = Some(stamp);
            root.compared = Some(bytes);
        }
        for item in &mut self.artifacts {
            if item.install
                && self
                    .consumers
                    .get(&item.module_dir)
                    .is_some_and(|deps| deps.is_subset(&compatible))
            {
                item.install = false;
                compatible.insert(item.module_dir.clone());
                self.skipped.insert(item.module_dir.clone());
            }
        }
        self.skipped.len()
    }

    pub fn finish(mut self) -> Result<()> {
        self.commit()
    }

    pub fn finish_with_receipt(mut self) -> Result<CompletedBuild> {
        self.commit()?;
        Ok(CompletedBuild(
            self.artifacts
                .into_iter()
                .map(|a| (a.path, (a.input, a.stamp, a.install)))
                .collect(),
        ))
    }

    fn commit(&mut self) -> Result<()> {
        if self.file.as_os_str().is_empty() {
            return Ok(());
        }
        if self.locks.is_empty() {
            return Err("未持有依赖构建锁".into());
        }
        // 先检查实际产物，避免配套 POM 缺失掩盖 JAR 未安装。
        let built = self.artifacts.iter().any(|a| a.install);
        let mut rewritten_poms = Vec::with_capacity(self.artifacts.len());
        for artifact in &mut self.artifacts {
            if artifact.install && artifact.compared.is_none() {
                artifact.stamp = Some(artifact.installed()?);
            }
            let pom_line = if built {
                artifact.verify_inputs(self.context, true)?
            } else {
                None
            };
            rewritten_poms.push(pom_line);
        }
        // 扫描结束后再复核快照，避免长扫描期间产物被其他构建替换。
        self.verify_context()?;
        for artifact in &self.artifacts {
            artifact.verify()?;
        }
        for (artifact, pom_line) in self.artifacts.iter().zip(rewritten_poms) {
            let path = &artifact.path;
            let stamp = &artifact.stamp;
            if let Some(stamp) = stamp {
                if artifact.install {
                    let mut record = artifact
                        .source
                        .as_ref()
                        .map_or_else(String::new, |source| format!("{source}\t{stamp}"));
                    if let Some(pom_line) = pom_line {
                        record.push('\n');
                        record.push_str(&pom_line);
                    }
                    if record != artifact.previous {
                        crate::atomic_write(&artifact.record, record.as_bytes())?;
                    }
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
    fn identity(&self, dir: &Path, context: Option<u64>, external: Option<u64>) -> String {
        let mut source = format!("{dir:?}\t{:016x}", fingerprint(&self.files));
        if let Some(key) = context {
            source.push_str(&format!(":{key:016x}"));
        }
        if let Some(key) = external {
            source.push_str(&format!("+{key:016x}"));
        }
        source
    }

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

fn resolve_custom_source_dir(node: &PomNode, raw: &str) -> Option<PathBuf> {
    let text = resolve_props(raw, &node.pom.properties, node);
    if text.is_empty() {
        return None;
    }
    let rel_from_basedir = text
        .strip_prefix("${project.basedir}")
        .or_else(|| text.strip_prefix("${basedir}"));
    let candidate = if let Some(suffix) = rel_from_basedir {
        if suffix.contains('$') || (!suffix.is_empty() && !suffix.starts_with(['/', '\\'])) {
            return None;
        }
        let suffix = suffix.trim_start_matches(['/', '\\']);
        if suffix.is_empty()
            || Path::new(suffix)
                .components()
                .all(|c| matches!(c, Component::CurDir))
        {
            // 避免把整个模块根目录（含 src/test）纳入源码扫描
            return None;
        }
        if is_covered_by_src_without_test(suffix) {
            return None;
        }
        node.dir.join(suffix)
    } else {
        if text.contains('$') || is_covered_by_src_without_test(&text) {
            return None;
        }
        let path = PathBuf::from(&text);
        if path.is_absolute() {
            if let Ok(rel) = path.strip_prefix(&node.dir)
                && is_covered_by_src_without_test(&rel.to_string_lossy())
            {
                return None;
            }
            path
        } else {
            node.dir.join(path)
        }
    };
    Some(candidate)
}

fn collect_sources(node: &PomNode) -> Result<Sources> {
    let mut sources = Sources::default();
    let src_dir = node.dir.join("src");
    if src_dir.is_dir() {
        sources.scan(&src_dir, Some("test"))?;
    }
    let mut extra_dirs = Vec::new();
    if let Some(ref sd) = node.pom.build.source_directory
        && let Some(dir) = resolve_custom_source_dir(node, sd)
    {
        extra_dirs.push(dir);
    }
    for res in &node.pom.build.resources.resource {
        if let Some(ref rd) = res.directory
            && let Some(dir) = resolve_custom_source_dir(node, rd)
        {
            extra_dirs.push(dir);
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
            let env = resolver.module(&node);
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
    let mut remaining = BTreeMap::new();
    let mut consumers = HashMap::<&PathBuf, Vec<&PathBuf>>::new();
    let mut ready = Vec::new();
    for dir in dirs {
        let deps = prereqs.get(dir);
        if let Some(deps) = deps.filter(|deps| !deps.is_empty()) {
            remaining.insert(dir, deps.len());
            for dep in deps {
                consumers.entry(dep).or_default().push(dir);
            }
        } else {
            ready.push(dir.clone());
        }
    }
    let mut layers = Vec::new();
    while !ready.is_empty() {
        let mut next = Vec::new();
        for dir in &ready {
            for consumer in consumers.remove(dir).unwrap_or_default() {
                let count = remaining.get_mut(consumer).unwrap();
                *count -= 1;
                if *count == 0 {
                    remaining.remove(consumer);
                    next.push(consumer.clone());
                }
            }
        }
        layers.push(ready);
        next.sort_unstable();
        ready = next;
    }
    // 循环依赖仍按原有确定顺序交给 Maven 诊断。
    if !remaining.is_empty() {
        layers.push(remaining.into_keys().cloned().collect());
    }
    layers
}

// 先按原始坐标关联父链，再用继承的属性建立最终索引。
fn resolve_versions(web: &Path, local_repo: &Path, nodes: &mut BTreeMap<PathBuf, Arc<PomNode>>) {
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
        let node = Arc::make_mut(nodes.get_mut(&dir).unwrap());
        node.eff_version = Some(version);
        if let Some(p) = &mut node.pom.parent {
            p.version = Some(parent);
        }
    }
}

type Edges = BTreeMap<PathBuf, BTreeSet<PathBuf>>;

type External = BTreeMap<std::ffi::OsString, Option<u64>>;
type ImportCache = HashMap<PathBuf, (u64, Arc<EffectiveEnv>)>;
type ModuleCache = HashMap<PathBuf, Arc<ModuleModel>>;

struct ModuleModel {
    deps: Vec<Dep>,
    local_poms: BTreeSet<PathBuf>,
    direct_local_boms: BTreeSet<PathBuf>,
    abi_safe: bool,
    rewrites_pom: bool,
    final_name: Option<String>,
    external: External,
}

#[derive(Debug)]
struct Model {
    web_pom: (PathBuf, u64),
    poms: BTreeSet<PathBuf>,
    jars: BTreeSet<PathBuf>,
    jar_deps: Edges,
    pom_deps: Edges,
    pom_layers: Vec<Vec<PathBuf>>,
    abi_safe: BTreeSet<PathBuf>,
    rewrites_pom: BTreeSet<PathBuf>,
    final_names: HashMap<PathBuf, String>,
    count: usize,
    stamps: HashMap<PathBuf, Option<u64>>,
    external: BTreeMap<PathBuf, Option<u64>>,
}

impl Model {
    fn current(&self) -> bool {
        self.external
            .iter()
            .all(|(path, expected)| match fs::read(path) {
                Ok(bytes) => Some(fingerprint(&bytes)) == *expected,
                Err(e) => expected.is_none() && e.kind() == std::io::ErrorKind::NotFound,
            })
    }
}

// 只缓存解析结果，不保存安装决策、源码状态和锁。文件读取与解析均在锁外执行。
#[derive(Default)]
struct ProjectModels {
    modules: ModuleCache,
    imports: ImportCache,
    graphs: VecDeque<(PathBuf, Arc<Model>)>,
}
static MODELS: Mutex<VecDeque<(u64, ProjectModels)>> = Mutex::new(VecDeque::new());

fn model_key(resolver: &Resolver<'_>) -> u64 {
    let mut hash = StableHasher::new();
    resolver.local_repo.hash(&mut hash);
    for (dir, n) in resolver.nodes {
        // 同坐标的候选由 Web 邻近度决定，只有实际选择相同时才允许共享。
        n.coord()
            .and_then(|c| resolver.by_coord.get(&c))
            .hash(&mut hash);
        (
            dir,
            &n.raw_bytes,
            &n.eff_version,
            n.pom.parent.as_ref().and_then(|p| p.version.as_ref()),
        )
            .hash(&mut hash);
    }
    hash.finish()
}

#[cfg(test)]
fn plan_dependencies(web: &Path, repo: &Path, scope: Option<&Path>) -> Result<DependencyPlan> {
    plan_with_receipts(web, repo, scope, &[], Default::default())
}

pub(crate) fn plan_with_receipts(
    web: &Path,
    local_repo: &Path,
    scope_root: Option<&Path>,
    receipts: &[&CompletedBuild],
    settings: crate::toolchain::BuildSettings,
) -> Result<DependencyPlan> {
    let mut coverage: Vec<_> = receipts
        .iter()
        .map(|r| (r, BTreeSet::<PathBuf>::new()))
        .collect();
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
    let key = model_key(&resolver);
    let cached = if errors.is_empty() {
        MODELS
            .lock()
            .unwrap()
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, project)| project.graphs.iter().find(|(w, _)| w == &web))
            .map(|(_, m)| m.clone())
    } else {
        None
    };
    let hit = cached.filter(|m| m.current());
    if hit.is_none()
        && errors.is_empty()
        && let Some((_, project)) = MODELS.lock().unwrap().iter().find(|(k, _)| *k == key)
    {
        resolver.cached = project.modules.clone();
        resolver.imports = project.imports.clone();
    }
    let cache_hit = hit.is_some();
    let model = if let Some(m) = hit {
        m
    } else {
        let mut abi_safe = BTreeSet::new();
        let mut rewrites_pom = BTreeSet::new();
        let mut final_names = HashMap::new();
        let mut used_poms = BTreeSet::new();
        let mut used_jars = BTreeSet::new();
        let mut jar_deps = BTreeMap::<PathBuf, BTreeSet<PathBuf>>::new();
        let mut pom_deps = BTreeMap::new();
        let mut visited = BTreeSet::from([web.clone()]);
        let web_pom = (web.join("pom.xml"), fingerprint(&web_node.raw_bytes));
        let mut queue = VecDeque::from([web_node]);

        while let Some(cur) = queue.pop_front() {
            let env = resolver.module(&cur);
            if env.abi_safe {
                abi_safe.insert(cur.dir.clone());
            }
            if env.rewrites_pom {
                rewrites_pom.insert(cur.dir.clone());
            }
            if let Some(ref name) = env.final_name {
                final_names.insert(cur.dir.clone(), name.clone());
            }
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
                        queue.push_back(Arc::clone(loc_node));
                    }
                }
            }
        }

        let pom_layers = topo_layers_poms(&used_poms, &mut resolver);
        for dir in &used_poms {
            if let Some(module) = resolver.resolved.get(dir) {
                if module.rewrites_pom {
                    rewrites_pom.insert(dir.clone());
                }
                if !module.local_poms.is_empty() {
                    pom_deps.insert(dir.clone(), module.local_poms.clone());
                }
            }
        }
        let mut inputs = HashMap::new();
        for module in resolver.resolved.values() {
            for (path, stamp) in &module.external {
                if inputs.insert(path, stamp).is_some_and(|old| old != stamp) {
                    return Err("仓库父 POM 或 BOM 已变化，请重新启动应用".into());
                }
            }
        }
        let model = Arc::new(Model {
            web_pom,
            poms: used_poms,
            jars: used_jars,
            jar_deps,
            pom_deps,
            pom_layers,
            abi_safe,
            rewrites_pom,
            final_names,
            count: resolver.resolved.len(),
            stamps: resolver
                .resolved
                .iter()
                .map(|(dir, m)| {
                    (
                        dir.clone(),
                        (!m.external.is_empty()).then(|| fingerprint(&m.external)),
                    )
                })
                .collect(),
            external: inputs
                .into_iter()
                .map(|(p, s)| (PathBuf::from(p), *s))
                .collect(),
        });
        if errors.is_empty() {
            let mut models = MODELS.lock().unwrap();
            let mut project = models
                .iter()
                .position(|(k, _)| *k == key)
                .and_then(|i| models.remove(i))
                .map(|(_, m)| m)
                .unwrap_or_default();
            project.modules.extend(resolver.resolved.drain());
            if project.imports.len() + resolver.new_imports.len() > 256 {
                project.imports.clear();
            }
            project
                .imports
                .extend(resolver.new_imports.drain().take(256));
            project.graphs.retain(|(w, _)| w != &web);
            project.graphs.push_front((web.clone(), model.clone()));
            project.graphs.truncate(16);
            models.push_front((key, project));
            models.truncate(16);
        }
        model
    };
    let Model {
        poms: used_poms,
        jars: used_jars,
        jar_deps,
        pom_deps,
        abi_safe,
        rewrites_pom,
        final_names,
        ..
    } = model.as_ref();
    let mut plan = DependencyPlan {
        cache_hit,
        cached_modules: if cache_hit {
            model.count
        } else {
            resolver.hits
        },
        ..Default::default()
    };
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
    // 热启动没有待安装批次，仍须按完整依赖图复核可能独立执行 Maven 的目录。
    // 父 POM 同层只剩一项时会拆步。多版本 JAR 固定拆步，避免工作目录随命中情况改变。
    let mut work_dirs = used_poms.clone();
    work_dirs.insert(web.clone());
    work_dirs.extend(standalone_dirs(
        &web,
        used_jars.iter().filter_map(|dir| {
            let (g, a, _) = nodes.get(dir)?.coord()?;
            Some((dir, (g, a)))
        }),
    ));
    let (context, custom) = build_context(&work_dirs, &file, settings.key())?;
    // 兼容上一版的整体指纹。旧记录已失配时无法还原原先的归属，只能保守一次。
    let legacy = previous.lines().find(|l| l.starts_with("!external "));
    let legacy_changed =
        legacy.is_some_and(|l| l != format!("!external {:016x}", fingerprint(&model.external)));
    // 旧仓库未标记来源的 JAR 只在 Web 清单建立配置基线，不冒领其安装来源。
    let context_tag = context.map(|k| format!("{k:016x}"));
    let baseline_context = context_tag.as_deref().unwrap_or("-");
    let mut context_changed = false;
    plan.state
        .sources
        .push_str(&format!("!context {baseline_context}\n"));
    let mut prior_models = BTreeMap::new();
    let mut prior_sources = BTreeMap::new();
    if custom {
        coverage.clear();
    }
    let retry: BTreeSet<_> = pending.lines().collect();
    let mut prior = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut stamps = BTreeMap::new();
    // 旧清单只有模块标题与缩进的文件名。保留空模块，区分首次扫描和首次新增文件。
    let mut key = "";
    for line in previous.lines() {
        if let Some(previous_context) = line.strip_prefix("!context ") {
            context_changed = previous_context != baseline_context;
        } else if let Some((path, stamp)) = line
            .strip_prefix("!model ")
            .and_then(|s| s.split_once('\t'))
        {
            prior_models.insert(path, stamp);
        } else if let Some((path, hash)) =
            line.strip_prefix("!src ").and_then(|s| s.split_once('\t'))
        {
            prior_sources.insert(path, hash);
        } else if let Some((path, stamp)) = line.strip_prefix('@').and_then(|s| s.split_once('\t'))
        {
            stamps.insert(path, stamp);
        } else if let Some(path) = line.strip_prefix('\t') {
            prior.entry(key).or_default().insert(path);
        } else {
            key = line;
            prior.entry(key).or_default();
        }
    }
    plan.state.file = file;
    plan.state.work_dirs = work_dirs;
    plan.state.settings = settings;
    plan.state.context = context;
    let mut changed = BTreeSet::new();
    let mut artifact_times = BTreeMap::new();
    let artifact_changed = |artifact: &Artifact| {
        let path = &artifact.path;
        stamps
            .get(format!("{path:?}").as_str())
            .is_some_and(|stamp| artifact.stamp.as_deref() != Some(*stamp))
    };
    let rewrite_source = |dir: &Path, node: &PomNode| -> Option<u64> {
        rewrites_pom.contains(dir).then(|| {
            let upstream: Vec<_> = pom_deps
                .get(dir)
                .into_iter()
                .flatten()
                .filter_map(|dep| nodes.get(dep).map(|n| (&n.dir, &n.raw_bytes)))
                .collect();
            fingerprint((
                &node.dir,
                &node.raw_bytes,
                context,
                model.stamps.get(dir).copied().flatten(),
                upstream,
            ))
        })
    };

    for layer in model.pom_layers.clone() {
        let mut pending_layer = Vec::new();
        for dir in layer {
            let Some(node) = nodes.get(&dir) else {
                continue;
            };
            let Some((g, a, v)) = node.coord() else {
                continue;
            };
            let repo_pom = repo_artifact_dir(local_repo, &g, &a, &v).join(format!("{a}-{v}.pom"));
            let mut artifact = Artifact::inspect(
                local_repo,
                repo_pom.clone(),
                None,
                node,
                context,
                rewrite_source(&dir, node),
            )?;
            let reason = if !repo_pom.is_file() {
                Some(BuildReason::Missing)
            } else if artifact.pom_changed(node) {
                Some(BuildReason::Outdated)
            } else {
                None
            };
            artifact.pom_was_outdated = matches!(reason, Some(BuildReason::Outdated));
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
            for (receipt, covered) in &mut coverage {
                if !artifact.install && receipt.matches(&artifact).is_some() {
                    covered.insert(dir.clone());
                }
            }
            plan.state.artifacts.push(artifact);
            if let Some(reason) = reason {
                pending_layer.push(PendingModule {
                    group_id: g,
                    artifact_id: a,
                    dir,
                    reason,
                    can_batch: node.can_batch_pom(),
                    clean: false,
                    parallel_layer: None,
                });
            }
        }
        if !pending_layer.is_empty() {
            plan.pom_layers.push(pending_layer);
        }
    }

    // 有父模型变更或失败重试时禁用 ABI 快捷路径。
    let eligible = !custom && changed.is_empty() && pending.is_empty();
    let mut roots = BTreeSet::new();
    for (level, layer) in topo_layers(used_jars, jar_deps).into_iter().enumerate() {
        let start = plan.jars.len();
        for dir in layer.iter().cloned() {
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
            let external = model.stamps[&dir];
            let stamp = format!("{:016x}", external.unwrap_or_default());
            let prior_model = prior_models.get(format!("{dir:?}").as_str());
            let external_changed = legacy_changed || prior_model.is_some_and(|old| **old != stamp);
            let baseline_known = prior_model.is_some() || legacy.is_some() || external.is_none();
            plan.state
                .sources
                .push_str(&format!("!model {dir:?}\t{stamp}\n"));
            let files_hash = format!("{:016x}", fingerprint(&sources.files));
            let source_hash_changed = prior_sources
                .get(format!("{dir:?}").as_str())
                .is_some_and(|old| **old != files_hash);
            plan.state
                .sources
                .push_str(&format!("!src {dir:?}\t{files_hash}\n"));
            let source = sources.identity(&dir, context, external);
            let mut artifact = Artifact::inspect(
                local_repo,
                repo_jar.clone(),
                Some(source.clone()),
                node,
                context,
                rewrite_source(&dir, node),
            )?;
            artifact.external = external;
            artifact.target_name = final_names.get(&dir).cloned();
            for path in sources.files.into_keys() {
                let name = format!("{:?}", path.strip_prefix(&dir).unwrap_or(&path));
                added |= known && !old.remove(name.as_str());
                plan.state.sources.push('\t');
                plan.state.sources.push_str(&name);
                plan.state.sources.push('\n');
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
            let has_pom = repo_pom.is_file();
            let pom_changed = has_pom && artifact.pom_changed(node);
            let replaced = artifact_changed(&artifact);
            // 其他工作副本的同坐标 JAR 不能当作本项目产物。普通源码编辑仍保留增量编译。
            let owner = artifact.owner().rsplit_once('\t');
            let previous_source = source
                .rsplit_once('+')
                .filter(|_| external.is_some())
                .map(|(base, _)| base);
            // 0.2.4 来源只有目录和源码指纹。只在默认配置下，按原 Web 清单核对后沿用。
            // 迁移只写 Web 的 !context，不把未重新安装的 JAR 标为本次构建。
            let legacy_source = if context.is_some()
                && !custom
                && !plan.state.settings.explicit
                && !context_changed
                && known
                && baseline_known
                && !first_check
                && !replaced
            {
                source.rsplit_once(':').map(|(base, _)| base)
            } else {
                None
            };
            let matches_source = |prior: &str| {
                prior == source || previous_source == Some(prior) || legacy_source == Some(prior)
            };
            let edited = (sources.latest > installed || source_hash_changed)
                && !owner.is_some_and(|(prior, _)| matches_source(prior));
            let foreign = match owner {
                Some((owner, installed_stamp)) => {
                    let id = owner.rsplit_once('\t').map_or("", |(_, id)| id);
                    let prior_context = id
                        .split('+')
                        .next()
                        .and_then(|s| s.split_once(':'))
                        .map(|(_, v)| v);
                    // 移除默认配置后两边都可能没有上下文后缀，仍须检查 Web 基线。
                    (prior_context != context_tag.as_deref() && legacy_source != Some(owner))
                        || (prior_context.is_none() && context_changed && !replaced)
                        || artifact.stamp.as_deref() != Some(installed_stamp)
                        || !owner.starts_with(&format!("{dir:?}\t"))
                        || id
                            .split_once('+')
                            .is_some_and(|(_, v)| external.is_none() || v != stamp)
                        || (!matches_source(owner) && (sources.latest <= installed || custom))
                }
                // 兼容无来源记录的旧仓库。基线建立后，来源不明的替换或旧时间戳源码修改必须 clean，
                // 避免 maven-compiler/resources 插件因 target/classes 更新时间更晚而跳过重编。
                None => {
                    replaced
                        || custom
                        || plan.state.settings.explicit
                        || context_changed
                        || (source_hash_changed && sources.latest <= installed)
                }
            };
            let clean = external_changed
                || !old.is_empty()
                || retry.contains(key.as_str())
                || upstream_changed
                || pom_changed
                || foreign;
            let reason = if !has_pom || artifact.stamp.is_none() {
                Some(BuildReason::Missing)
            } else if clean || added || edited {
                Some(BuildReason::Outdated)
            } else {
                None
            };
            if eligible
                && reason.is_some()
                && known
                && baseline_known
                && !external_changed
                && !first_check
                && !foreign
                && !replaced
                && has_pom
                && artifact.stamp.is_some()
                && !pom_changed
                && !added
                && old.is_empty()
                && abi_safe.contains(&dir)
            {
                if edited && !clean {
                    roots.insert(dir.clone());
                } else if upstream_changed && !edited {
                    let deps: BTreeSet<_> = jar_deps
                        .get(&dir)
                        .into_iter()
                        .flatten()
                        .filter(|dep| changed.contains(*dep))
                        .cloned()
                        .collect();
                    if !deps.is_empty()
                        && deps
                            .iter()
                            .all(|d| roots.contains(d) || plan.state.consumers.contains_key(d))
                    {
                        plan.state.consumers.insert(dir.clone(), deps);
                    }
                }
            }
            // 同一源码目录已由其他 Web 安装时，只需让消费它的下游失效。
            if reason.is_some() || replaced {
                changed.insert(dir.clone());
            }
            // 按每份回执单独核对整条上游链。未覆盖的消费者仍需感知 changed。
            let mut shared = false;
            for (receipt, covered) in &mut coverage {
                let Some(built) = receipt.matches(&artifact) else {
                    continue;
                };
                if !has_pom
                    || pom_changed
                    || foreign
                    || retry.contains(key.as_str())
                    || (reason.is_some()
                        && (!built
                            || artifact.owner()
                                != format!("{source}\t{}", artifact.stamp.as_ref().unwrap())))
                    || !jar_deps
                        .get(&dir)
                        .into_iter()
                        .chain(pom_deps.get(&dir))
                        .flatten()
                        .all(|d| covered.contains(d))
                {
                    continue;
                }
                covered.insert(dir.clone());
                shared |= reason.is_some();
            }
            let reason = if shared {
                plan.shared += 1;
                None
            } else {
                reason
            };
            artifact_times.insert(dir.clone(), installed);
            artifact.install = reason.is_some();
            plan.state.artifacts.push(artifact);
            if let Some(reason) = reason {
                plan.state.pending.push_str(&format!("{key}\n"));
                plan.jars.push(PendingModule {
                    group_id: g,
                    artifact_id: a,
                    can_batch: !plan.state.work_dirs.contains(&dir),
                    dir,
                    reason,
                    clean,
                    parallel_layer: Some(level),
                });
            }
        }
        // 仅合并同层独立模块。循环依赖的兜底层保持原序。
        let batch = &mut plan.jars[start..];
        if layer.iter().any(|dir| {
            jar_deps
                .get(dir)
                .is_some_and(|deps| deps.iter().any(|dep| layer.binary_search(dep).is_ok()))
        }) {
            for m in batch {
                plan.state.consumers.remove(&m.dir);
                roots.remove(&m.dir);
                m.parallel_layer = None;
            }
        } else if batch.iter().any(|m| !m.clean) && batch.iter().any(|m| m.clean) {
            batch.sort_by_key(|m| m.clean);
        }
    }
    let mut parallel = true;
    let plain = plan.jars.len() > 1
        && used_poms.iter().chain(used_jars.iter()).all(|dir| {
            nodes.get(dir).is_some_and(|n| {
                let (plain, safe) = n.build_features();
                parallel &= safe;
                plain && (n.pom.parent.is_none() || resolver.find_local_parent(n).is_some())
            })
        });
    if !plain || !parallel || custom {
        for m in &mut plan.jars {
            m.parallel_layer = None;
        }
    }
    if !plan.state.consumers.is_empty() {
        let mut budget = crate::abi::MAX_JAR;
        let first: BTreeSet<_> = plan
            .jars
            .iter()
            .take_while(|m| !m.clean)
            .map(|m| &m.dir)
            .collect();
        for a in &plan.state.artifacts {
            if first.contains(&a.module_dir)
                && roots.contains(&a.module_dir)
                && a.install
                && let Some(bytes) = crate::abi::snapshot(&a.path, budget)
            {
                budget -= bytes.len() as u64;
                plan.state.reuse.insert(a.module_dir.clone(), bytes);
            }
        }
    }
    plan.state.model = Some(model);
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

// 入口已规范化 Web 目录。跨盘模块及同一 Reactor 内同 GA 多版本必须单独安装。
pub(crate) fn standalone_dirs<'a>(
    web: &Path,
    items: impl Iterator<Item = (&'a PathBuf, (String, String))>,
) -> BTreeSet<PathBuf> {
    let base = web.join("target");
    let mut dirs = BTreeSet::new();
    let mut first = HashMap::new();
    for (dir, ga) in items {
        if relative_path(&base, dir).is_none() {
            dirs.insert(dir.clone());
        } else if let Some(other) = first.insert(ga, dir) {
            dirs.insert(other.clone());
            dirs.insert(dir.clone());
        }
    }
    dirs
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
    let pom = parse_pom(&fs::read(&pom_file)?)?;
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

    fn install_pending(state: &BuildState) -> Result<()> {
        for a in &state.artifacts {
            if a.install && a.stamp == artifact_stamp(&a.path) && a.compared.is_none() {
                fs::write(&a.path, format!("rebuilt {:?}", SystemTime::now()))?;
            }
        }
        Ok(())
    }

    #[test]
    fn changed_inputs_cannot_publish_a_receipt() -> Result<()> {
        for change in ["web", "source", "pom", "context", "module"] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(&root, "web", &depends_on("lib"))?;
            fixture_module(&root, "lib", "")?;
            let jar = repo.join("g/lib/1/lib-1.jar");
            fs::remove_file(&jar)?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::write(&jar, "rebuilt")?;
            match change {
                "web" => fixture_module(&root, "web", &depends_on("other"))?,
                "source" => {
                    fs::create_dir_all(root.join("lib/src"))?;
                    fs::write(root.join("lib/src/C.java"), "class C {}")?;
                }
                "pom" => fs::write(jar.with_extension("pom"), "<project/>")?,
                "context" => {
                    fs::create_dir(web.join(".mvn"))?;
                    fs::write(web.join(".mvn/maven.config"), "-Pother")?;
                }
                _ => fs::write(root.join("lib/pom.xml"), "<project/>")?,
            }
            assert!(state.finish_with_receipt().is_err(), "{change}");
            assert!(web.join("target/quicklauncher-sources.pending").exists());
            assert!(!web.join("target/quicklauncher-sources").exists());
        }
        Ok(())
    }

    #[test]
    fn reused_jar_requires_its_companion_pom() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        fixture_module(&root, "lib", "")?;
        let repo = root.join("repo");
        let mut state = plan_dependencies(&root.join("web"), &repo, Some(&root))?.state;
        fs::remove_file(repo.join("g/lib/1/lib-1.pom"))?;
        assert!(state.begin().is_err());
        Ok(())
    }

    #[test]
    fn unchanged_repository_requires_fresh_identical_target() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        fixture_module(&root, "web", &depends_on("lib"))?;
        fixture_module(&root, "lib", "")?;
        fs::create_dir_all(root.join("lib/src"))?;
        fs::create_dir_all(root.join("lib/target"))?;
        let target = root.join("lib/target/lib-1.jar");
        fs::write(&target, "fake-jar")?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.join("lib/src/A.java"), "class A {}")?;
        let plan = || plan_dependencies(&root.join("web"), &repo, Some(&root));
        for content in [None, Some("unrelated"), Some("fake-jar")] {
            let mut next = plan()?;
            assert_eq!(next.jars.len(), 1);
            next.state.begin()?;
            if let Some(bytes) = content {
                fs::write(&target, bytes)?;
            }
            assert_eq!(next.state.finish().is_ok(), content == Some("fake-jar"));
        }
        assert!(plan()?.is_empty());
        Ok(())
    }

    #[test]
    fn identical_target_respects_jar_budget() -> Result<()> {
        for size in [crate::abi::MAX_JAR, crate::abi::MAX_JAR + 1] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(&root, "web", &depends_on("lib"))?;
            fixture_module(&root, "lib", "")?;
            fs::File::create(repo.join("g/lib/1/lib-1.jar"))?.set_len(size)?;
            fs::remove_file(repo.join("g/lib/1/lib-1.pom"))?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::copy(root.join("lib/pom.xml"), repo.join("g/lib/1/lib-1.pom"))?;
            fs::create_dir_all(root.join("lib/target"))?;
            fs::File::create(root.join("lib/target/lib-1.jar"))?.set_len(size)?;
            let accepted = size == crate::abi::MAX_JAR;
            assert_eq!(state.finish().is_ok(), accepted, "{size}");
            assert_eq!(
                web.join("target/quicklauncher-sources.pending").exists(),
                !accepted
            );
        }
        Ok(())
    }

    #[test]
    fn missing_install_output_keeps_retry_record() -> Result<()> {
        for (ext, empty) in [("jar", false), ("pom", false), ("jar", true), ("pom", true)] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            fixture_module(&root, "lib", "")?;
            let repo = root.join("repo");
            let web = root.join("web");
            let missing = repo.join(format!("g/lib/1/lib-1.{ext}"));
            if empty {
                fs::write(&missing, [])?;
            } else {
                fs::remove_file(&missing)?;
            }
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            assert!(
                state
                    .finish()
                    .unwrap_err()
                    .to_string()
                    .contains(&format!("lib-1.{ext}"))
            );
            assert!(web.join("target/quicklauncher-sources.pending").exists());
            assert!(!web.join("target/quicklauncher-sources").exists());
            fixture_module(&root, "lib", "")?;
            let mut retry = plan_dependencies(&web, &repo, Some(&root))?;
            assert!(retry.jars[0].clean);
            retry.state.begin()?;
            install_pending(&retry.state)?;
            retry.state.finish()?;
            assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn aggregate_target_context_is_rechecked() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let web = root.join("web");
        let repo = root.join("repo");
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut stale = plan()?;
        let config = web.join("target/.mvn/maven.config");
        fs::create_dir_all(config.parent().unwrap())?;
        fs::write(&config, "-Pdev")?;
        assert!(stale.state.begin().is_err());
        let mut first = plan()?;
        assert!(first.jars[0].clean);
        first.state.begin()?;
        install_pending(&first.state)?;
        first.state.finish()?;
        assert!(plan()?.is_empty());
        fs::write(&config, "-Pprod")?;
        let mut next = plan()?;
        assert!(next.jars[0].clean);
        next.state.begin()?;
        install_pending(&next.state)?;
        fs::remove_file(config)?;
        assert!(next.state.finish_with_receipt().is_err());
        Ok(())
    }

    #[test]
    fn default_settings_preserve_legacy_jars_until_changed() -> Result<()> {
        for file in [".m2/settings.xml", "maven/conf/settings.xml"] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let web = root.join("web");
            fixture_module(&root, "lib", "")?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let config = root.join(file);
            fs::create_dir_all(config.parent().unwrap())?;
            fs::write(&config, "<settings/>")?;
            let plan = |selected: Option<&Path>| {
                let (_, settings) = crate::toolchain::BuildSettings::read(
                    &root,
                    Some(&root.join("maven")),
                    selected,
                )?;
                plan_with_receipts(&web, &root.join("repo"), Some(&root), &[], settings)
            };
            let mut first = plan(None)?;
            assert!(first.is_empty(), "{file}");
            first.state.begin()?;
            first.state.finish()?;
            assert!(plan(None)?.is_empty());
            assert!(plan(Some(&config))?.jars[0].clean);
            fs::write(&config, "<settings><offline>true</offline></settings>")?;
            assert!(plan(None)?.jars[0].clean);
            fs::remove_file(config)?;
            assert!(plan(None)?.jars[0].clean);
        }
        Ok(())
    }

    #[test]
    fn migrate_024_owner_with_default_settings() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let web = root.join("web");
        let repo = root.join("repo");
        let lib = root.join("lib");
        fixture_module(&root, "lib", "")?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let jar = repo_artifact_dir(&repo, "g", "lib", "1").join("lib-1.jar");
        let stamp = artifact_stamp(&jar).unwrap();
        let record = repo
            .join(".quicklauncher")
            .join(format!("{:016x}", fingerprint(jar.strip_prefix(&repo)?)));
        fs::create_dir_all(record.parent().unwrap())?;
        let owner = format!(
            "{lib:?}\t{:016x}\t{stamp}",
            fingerprint(&Sources::default().files)
        );
        fs::write(&record, &owner)?;
        let manifest = web.join("target/quicklauncher-sources");
        fs::create_dir_all(manifest.parent().unwrap())?;
        fs::write(&manifest, format!("{lib:?} {jar:?}\n@{jar:?}\t{stamp}\n"))?;
        let maven = root.join("maven");
        let config = maven.join("conf/settings.xml");
        fs::create_dir_all(config.parent().unwrap())?;
        fs::write(&config, "<settings/>")?;
        let plan = |selected: Option<&Path>| {
            let (_, settings) =
                crate::toolchain::BuildSettings::read(&root, Some(&maven), selected)?;
            plan_with_receipts(&web, &repo, Some(&root), &[], settings)
        };
        assert!(plan(Some(&config))?.jars[0].clean);
        let mut first = plan(None)?;
        assert!(first.is_empty());
        first.state.begin()?;
        first.state.finish()?;
        assert_eq!(fs::read_to_string(&record)?, owner);
        assert!(plan(None)?.is_empty());
        fs::write(&config, "<settings><offline>true</offline></settings>")?;
        assert!(plan(None)?.jars[0].clean);
        fs::remove_file(&config)?;
        assert!(plan(None)?.jars[0].clean);
        fs::write(&config, "<settings/>")?;
        fs::write(&record, owner.replace(&format!("{lib:?}"), "other"))?;
        assert!(plan(None)?.jars[0].clean);
        fs::write(&record, owner)?;
        fs::write(&jar, "replaced jar")?;
        assert!(plan(None)?.jars[0].clean);

        // 经生产入口 module_plan_with_options（含 JDK 指纹追踪）同样应平滑迁移 0.2.4 记录。
        let tools_dir = root.join("tools");
        let bin = tools_dir.join("bin");
        fs::create_dir_all(&bin)?;
        #[cfg(unix)]
        for exe in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", bin.join(exe))?;
        }
        #[cfg(windows)]
        for exe in ["java.exe", "javac.exe", "mvn.cmd"] {
            fs::write(bin.join(exe), b"")?;
        }
        let stamp_after = artifact_stamp(&jar).unwrap();
        let owner_after = format!(
            "{lib:?}\t{:016x}\t{stamp_after}",
            fingerprint(&Sources::default().files)
        );
        fs::write(&record, &owner_after)?;
        fs::write(
            &manifest,
            format!("{lib:?} {jar:?}\n@{jar:?}\t{stamp_after}\n"),
        )?;
        let tools = crate::toolchain::Toolchain {
            jdk: Some(tools_dir.clone()),
            maven: Some(tools_dir),
            maven_settings: None,
        };
        let mut migrated =
            crate::module_plan_with_options(&web, &tools, true, Some(&repo), Some(&root))?;
        assert!(migrated.prep.is_empty());
        migrated.prepare()?;
        assert_eq!(fs::read_to_string(&record)?, owner_after);
        assert!(
            crate::module_plan_with_options(&web, &tools, true, Some(&repo), Some(&root))?
                .prep
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn alternating_independent_installs_need_two_batches() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let mut deps = String::from("<dependencies>");
        for i in 0..200 {
            let name = format!("lib{i:03}");
            fixture_module(&root, &name, "")?;
            if i % 2 == 0 {
                fs::remove_file(repo.join(format!("g/{name}/1/{name}-1.jar")))?;
            } else {
                fs::write(repo.join(format!("g/{name}/1/{name}-1.pom")), "old")?;
            }
            deps.push_str(&format!("<dependency><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version></dependency>"));
        }
        fixture_module(&root, "web", &format!("{deps}</dependencies>"))?;
        let plan = plan_dependencies(&web, &repo, Some(&root))?;
        assert_eq!(plan.jars.len(), 200);
        assert_eq!(plan.jars.iter().filter(|j| j.clean).count(), 100);
        assert_eq!(plan.jars.chunk_by(|a, b| a.clean == b.clean).count(), 2);
        let bin = root.join("bin");
        fs::create_dir_all(&bin)?;
        #[cfg(unix)]
        for name in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", bin.join(name))?;
        }
        #[cfg(windows)]
        for name in ["java.exe", "javac.exe", "mvn.cmd"] {
            fs::write(bin.join(name), "")?;
        }
        let tools = crate::toolchain::Toolchain {
            jdk: Some(root.clone()),
            maven: Some(root.clone()),
            maven_settings: None,
        };
        let launch = crate::module_plan_with_options(&web, &tools, true, Some(&repo), Some(&root))?;
        assert_eq!(launch.prep.len(), 2);
        for (i, step) in launch.prep.iter().enumerate() {
            let args: Vec<_> = step.command().get_args().collect();
            assert_eq!(args.iter().any(|a| *a == "clean"), i == 1);
            let selector = args.windows(2).find(|pair| pair[0] == "-pl").unwrap()[1];
            assert_eq!(selector.to_string_lossy().split(',').count(), 100);
        }
        assert!(
            launch
                .prep
                .iter()
                .all(|s| !s.command().get_args().any(|a| a == "-T"))
        );
        fs::create_dir(root.join("lib"))?;
        fs::write(root.join("lib/maven-core-3.9.6.jar"), "fixture")?;
        let parallel =
            crate::module_plan_with_options(&web, &tools, true, Some(&repo), Some(&root))?;
        if std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4)
            && std::env::var_os("MAVEN_ARGS").is_none()
        {
            for step in parallel.prep {
                let args = step.command().get_args().collect::<Vec<_>>();
                assert!(args.windows(2).any(|a| a == ["-T", "2"]));
            }
        }
        fs::create_dir(root.join(".mvn"))?;
        fs::write(root.join(".mvn/maven.config"), "-T 1")?;
        let configured =
            crate::module_plan_with_options(&web, &tools, true, Some(&repo), Some(&root))?;
        assert!(
            configured
                .prep
                .iter()
                .all(|s| !s.command().get_args().any(|a| a == "-T"))
        );
        Ok(())
    }

    #[test]
    fn topology_preserves_layers_and_cycle_fallback() {
        let dirs = ["a", "b", "c", "d", "e", "f"].map(PathBuf::from);
        let [a, b, c, d, e, f] = dirs.clone();
        let deps = BTreeMap::from([
            (a.clone(), BTreeSet::from([b.clone(), c.clone()])),
            (d.clone(), BTreeSet::from([a.clone()])),
            (e.clone(), BTreeSet::from([f.clone()])),
            (f.clone(), BTreeSet::from([e.clone()])),
        ]);
        assert_eq!(
            topo_layers(&dirs.into(), &deps),
            vec![vec![b, c], vec![a], vec![d], vec![e, f]]
        );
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
            install_pending(&next.state)?;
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

    #[cfg(unix)]
    #[test]
    fn build_lock_releases_with_duplicate_descriptor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("build.lock");
        for shared in [false, true] {
            let owner = acquire_lock(&path, shared, "持锁失败")?;
            // 模拟并行启动子进程时仍存活的描述符副本。
            let duplicate = owner.0.try_clone()?;
            assert_eq!(
                acquire_lock(&path, false, "占用").unwrap_err().to_string(),
                "占用"
            );
            drop(owner);
            let _next = acquire_lock(&path, false, "锁未释放")?;
            drop(duplicate);
        }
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
    fn wrapper_only_does_not_split_shared_installations() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        fs::create_dir_all(root.join(".mvn/wrapper"))?;
        fixture_module(&root, "lib", "")?;
        for name in ["a", "b"] {
            fixture_module(&root, name, &depends_on("lib"))?;
        }
        let plan = |name: &str| plan_dependencies(&root.join(name), &repo, Some(&root));
        fs::remove_file(repo.join("g/lib/1/lib-1.jar"))?;
        let mut first = plan("a")?.state;
        first.begin()?;
        install_pending(&first)?;
        first.finish()?;
        if std::env::var_os("MAVEN_ARGS").is_none() {
            assert!(plan("b")?.is_empty());
        }
        fs::write(root.join(".mvn/maven.config"), "-Pcustom")?;
        assert!(!plan("b")?.is_empty());
        Ok(())
    }

    fn minimal_jar(ret_opcode: u8) -> Vec<u8> {
        // 最小合法 Java 8 类字节码：`public class C { public int f() { return 1 or 2; } }`
        let mut class = Vec::new();
        class.extend_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52]);
        class.extend_from_slice(&8u16.to_be_bytes()); // constant_pool_count = 8 (1..=7)
        let push_utf8 = |buf: &mut Vec<u8>, s: &str| {
            buf.push(1);
            buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        push_utf8(&mut class, "C"); // #1
        class.extend_from_slice(&[7, 0, 1]); // #2 Class #1
        push_utf8(&mut class, "java/lang/Object"); // #3
        class.extend_from_slice(&[7, 0, 3]); // #4 Class #3
        push_utf8(&mut class, "f"); // #5
        push_utf8(&mut class, "()I"); // #6
        push_utf8(&mut class, "Code"); // #7
        class.extend_from_slice(&0x0021u16.to_be_bytes()); // PUBLIC | SUPER
        class.extend_from_slice(&2u16.to_be_bytes()); // this_class
        class.extend_from_slice(&4u16.to_be_bytes()); // super_class
        class.extend_from_slice(&0u16.to_be_bytes()); // interfaces
        class.extend_from_slice(&0u16.to_be_bytes()); // fields
        class.extend_from_slice(&1u16.to_be_bytes()); // methods
        class.extend_from_slice(&0x0001u16.to_be_bytes()); // PUBLIC
        class.extend_from_slice(&5u16.to_be_bytes()); // name "f"
        class.extend_from_slice(&6u16.to_be_bytes()); // desc "()I"
        class.extend_from_slice(&1u16.to_be_bytes()); // attributes_count
        class.extend_from_slice(&7u16.to_be_bytes()); // "Code"
        class.extend_from_slice(&14u32.to_be_bytes()); // attribute_length
        class.extend_from_slice(&1u16.to_be_bytes()); // max_stack
        class.extend_from_slice(&1u16.to_be_bytes()); // max_locals
        class.extend_from_slice(&2u32.to_be_bytes()); // code_length
        class.extend_from_slice(&[ret_opcode, 0xAC]); // iconst_1/2; ireturn
        class.extend_from_slice(&0u16.to_be_bytes()); // exception_table
        class.extend_from_slice(&0u16.to_be_bytes()); // code attrs
        class.extend_from_slice(&0u16.to_be_bytes()); // class attrs

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            zw.start_file("C.class", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zw, &class).unwrap();
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn maven_context_ignores_extraneous_files_and_non_dir() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        // 普通文件 .mvn 不得阻断启动
        let proj_file = root.join("file-mvn");
        let web_file = proj_file.join("web");
        fs::create_dir_all(&web_file)?;
        fs::write(proj_file.join(".mvn"), "not a directory")?;
        if std::env::var_os("MAVEN_ARGS").is_none_or(|v| v.is_empty()) {
            assert_eq!(crate::maven_context(&web_file)?, None);
        }

        // .mvn 目录内含 .DS_Store / README 等无关文件时不应触发隔离
        let proj = root.join("ds-store");
        fs::create_dir_all(proj.join(".mvn/wrapper"))?;
        fs::write(proj.join(".mvn/.DS_Store"), "finder")?;
        fs::write(proj.join(".mvn/README.md"), "note")?;
        fixture_module(&proj, "lib", "")?;
        for name in ["a", "b"] {
            fixture_module(&proj, name, &depends_on("lib"))?;
        }
        let repo_ds = proj.join("repo");
        fs::remove_file(repo_ds.join("g/lib/1/lib-1.jar"))?;
        let mut first = plan_dependencies(&proj.join("a"), &repo_ds, Some(&proj))?.state;
        first.begin()?;
        install_pending(&first)?;
        first.finish()?;
        if std::env::var_os("MAVEN_ARGS").is_none_or(|v| v.is_empty()) {
            assert_eq!(crate::maven_context(&proj.join("a"))?, None);
            assert!(plan_dependencies(&proj.join("b"), &repo_ds, Some(&proj))?.is_empty());
        }
        let _ = repo;
        Ok(())
    }

    #[test]
    fn flatten_or_shade_plugin_commit_allows_rewritten_repo_pom() -> Result<()> {
        for plugin in ["flatten-maven-plugin", "maven-shade-plugin"] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            let build = format!(
                "<build><plugins><plugin><artifactId>{plugin}</artifactId><version>1.0.0</version></plugin></plugins></build>"
            );
            fixture_module(&root, "lib", &build)?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let jar = repo.join("g/lib/1/lib-1.jar");
            fs::remove_file(&jar)?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::write(&jar, "rebuilt-jar")?;
            // 模拟 flatten / shade 插件写入改写后的仓库 POM（与源码 pom.xml 字节不同）
            fs::write(
                jar.with_extension("pom"),
                "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version><!-- flattened --></project>",
            )?;
            state.finish_with_receipt()?;
            assert!(!web.join("target/quicklauncher-sources.pending").exists());
            let plan = || plan_dependencies(&web, &repo, Some(&root));
            for _ in 0..2 {
                let mut hot = plan()?;
                assert!(hot.is_empty(), "{plugin}");
                hot.state.begin()?;
                hot.state.finish()?;
            }
            let pom = jar.with_extension("pom");
            let installed = fs::read(&pom)?;
            fs::write(&pom, "<project/>")?;
            assert!(plan()?.jars[0].clean);
            fs::write(&pom, installed)?;
            let local = root.join("lib/pom.xml");
            fs::write(
                &local,
                fs::read_to_string(&local)?.replace("1.0.0", "1.0.1"),
            )?;
            assert!(plan()?.jars[0].clean);
        }
        Ok(())
    }

    #[test]
    fn rewritten_parent_pom_invalidates_children_only_on_change() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        fixture_module(
            &root,
            "parent",
            "<packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
        )?;
        fixture_module(
            &root,
            "lib",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let pom = repo.join("g/parent/1/parent-1.pom");
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        fs::remove_file(&pom)?;
        let mut state = plan()?.state;
        state.begin()?;
        fs::write(
            &pom,
            "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><!-- flattened --></project>",
        )?;
        install_pending(&state)?;
        state.finish()?;
        assert!(plan()?.is_empty());
        fs::write(
            &pom,
            "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><!-- replaced --></project>",
        )?;
        let changed = plan()?;
        assert_eq!(changed.pom_count(), 1);
        assert!(changed.jars[0].clean);
        // 移除插件后，普通父 POM 不应继续使用旧的改写记录。
        let local = root.join("parent/pom.xml");
        fs::write(
            &local,
            "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging></project>",
        )?;
        let mut state = plan()?.state;
        state.begin()?;
        fs::copy(&local, &pom)?;
        install_pending(&state)?;
        state.finish()?;
        assert!(plan()?.is_empty());
        Ok(())
    }

    #[test]
    fn rewritten_parent_pom_tracks_build_context() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let jdk_a = root.join("jdk-a");
        let jdk_b = root.join("jdk-b");
        fs::create_dir_all(&jdk_a)?;
        fs::create_dir_all(&jdk_b)?;
        fs::write(jdk_a.join("release"), "JAVA_VERSION=\"1.8.0_201\"")?;
        fs::write(jdk_b.join("release"), "JAVA_VERSION=\"17.0.10\"")?;
        let settings_file = root.join("settings.xml");
        let write_settings = |profile: &str| {
            fs::write(
                &settings_file,
                format!(
                    "<settings><localRepository>{}</localRepository><activeProfiles><activeProfile>{profile}</activeProfile></activeProfiles></settings>",
                    repo.display()
                ),
            )
        };
        write_settings("profile-a")?;

        fixture_module(
            &root,
            "parent",
            "<packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
        )?;
        fixture_module(
            &root,
            "lib",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let repo_pom = repo.join("g/parent/1/parent-1.pom");
        let flattened = "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><!-- flattened --></project>";
        let plan_with = |jdk: &Path| -> Result<DependencyPlan> {
            let (resolved_repo, mut settings) =
                crate::toolchain::BuildSettings::read(&root, None, Some(&settings_file))?;
            settings.track_jdk(jdk.to_path_buf())?;
            plan_with_receipts(&web, &resolved_repo, Some(&root), &[], settings)
        };

        // 1. 首次使用 profile-a + jdk-a 安装改写后的父 POM，热启动应为零构建。
        fs::remove_file(&repo_pom)?;
        let mut first = plan_with(&jdk_a)?;
        assert_eq!(first.pom_count(), 1);
        first.state.begin()?;
        fs::write(&repo_pom, flattened)?;
        install_pending(&first.state)?;
        first.state.finish()?;
        assert!(plan_with(&jdk_a)?.is_empty());

        // 2. 切换 settings.xml 激活 Profile（仓库与父 POM 源码不变）必须重建父 POM 并清理下游。
        write_settings("profile-b")?;
        let profile_changed = plan_with(&jdk_a)?;
        assert_eq!(profile_changed.pom_count(), 1);
        assert!(profile_changed.jars[0].clean);

        // 恢复 profile-a 后热启动仍可复用。
        write_settings("profile-a")?;
        assert!(plan_with(&jdk_a)?.is_empty());

        // 3. 切换 JDK 必须重建改写型父 POM 并清理下游。
        let jdk_changed = plan_with(&jdk_b)?;
        assert_eq!(jdk_changed.pom_count(), 1);
        assert!(jdk_changed.jars[0].clean);

        // 4. 修改父 POM 所在目录的 .mvn/maven.config 必须重建改写型父 POM 并清理下游。
        fs::create_dir_all(root.join("parent/.mvn"))?;
        fs::write(root.join("parent/.mvn/maven.config"), "-Palt")?;
        let mvn_changed = plan_with(&jdk_a)?;
        assert_eq!(mvn_changed.pom_count(), 1);
        assert!(mvn_changed.jars[0].clean);
        fs::remove_dir_all(root.join("parent/.mvn"))?;
        assert!(plan_with(&jdk_a)?.is_empty());

        // 5. 旧版缺少构建上下文的 !pom 记录应执行一次保守重建，提交后恢复热启动。
        let key = fingerprint(repo_pom.strip_prefix(&repo).unwrap());
        let record = repo.join(".quicklauncher").join(format!("{key:016x}"));
        let legacy_source =
            fingerprint((root.join("parent"), fs::read(root.join("parent/pom.xml"))?));
        fs::write(
            &record,
            format!(
                "\n!pom {legacy_source:016x} {:016x}",
                fingerprint(flattened.as_bytes())
            ),
        )?;
        let mut migrated = plan_with(&jdk_a)?;
        assert_eq!(migrated.pom_count(), 1);
        migrated.state.begin()?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&repo_pom, flattened)?;
        install_pending(&migrated.state)?;
        migrated.state.finish()?;
        assert!(plan_with(&jdk_a)?.is_empty());
        Ok(())
    }

    #[test]
    fn inactive_rewrite_plugin_and_invalid_repo_pom_cannot_commit_or_reuse() -> Result<()> {
        // 1. 仅在 pluginManagement 中声明 maven-shade-plugin，未实际激活时不得放行损坏或改写后的仓库 POM。
        {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(
                &root,
                "lib",
                "<build><pluginManagement><plugins><plugin><artifactId>maven-shade-plugin</artifactId><version>3.5.0</version></plugin></plugins></pluginManagement></build>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let jar = repo.join("g/lib/1/lib-1.jar");
            fs::remove_file(&jar)?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::write(&jar, "rebuilt-jar")?;
            fs::write(jar.with_extension("pom"), "not valid xml")?;
            assert!(state.finish_with_receipt().is_err());
            assert!(web.join("target/quicklauncher-sources.pending").exists());
            assert!(!plan_dependencies(&web, &repo, Some(&root))?.is_empty());
        }

        // 2. 实际启用了 flatten-maven-plugin，但仓库 POM 损坏、缺坐标或坐标错配时必须拒绝提交且保留 pending。
        for bad_pom in [
            "not valid xml",
            "<project><groupId>g</groupId><artifactId>lib</artifactId><broken></project>",
            "<settings><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></settings>",
            "<project/>",
            "<project><groupId>g</groupId><artifactId>wrong</artifactId><version>1</version></project>",
            "<project><groupId>other</groupId><artifactId>lib</artifactId><version>1</version></project>",
            "<project><groupId>g</groupId><artifactId>lib</artifactId><version>2</version></project>",
        ] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(
                &root,
                "lib",
                "<build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId><version>1.5.0</version></plugin></plugins></build>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let jar = repo.join("g/lib/1/lib-1.jar");
            fs::remove_file(&jar)?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::write(&jar, "rebuilt-jar")?;
            fs::write(jar.with_extension("pom"), bad_pom)?;
            assert!(
                state.finish_with_receipt().is_err(),
                "无效改写仓库 POM 应拒绝提交：{bad_pom}"
            );
            assert!(web.join("target/quicklauncher-sources.pending").exists());
            let key = fingerprint(jar.strip_prefix(&repo).unwrap());
            assert!(
                !repo
                    .join(".quicklauncher")
                    .join(format!("{key:016x}"))
                    .exists(),
                "失败提交不得写入来源记录：{bad_pom}"
            );
            assert!(!plan_dependencies(&web, &repo, Some(&root))?.is_empty());
        }

        // 3. 父 POM 在 pluginManagement 中管理插件、子模块在 plugins 中实际激活时，合法改写 POM（含继承 GAV、占位符、复杂插件配置、命名空间前缀及 GBK 注释）可提交并热复用。
        let mut gbk_pom = b"<?xml version=\"1.0\" encoding=\"GBK\"?>\r\n<project><!-- ".to_vec();
        gbk_pom.extend_from_slice(&[0xB1, 0xBE, 0xB5, 0xD8]);
        gbk_pom.extend_from_slice(
            b" --><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></project>",
        );
        for valid_pom in [
            b"<project><parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version></parent><artifactId>lib</artifactId><!-- shade --></project>".as_slice(),
            b"<project><groupId>g</groupId><artifactId>lib</artifactId><version>${revision}</version><!-- shade --></project>".as_slice(),
            br#"<m:project xmlns:m="http://maven.apache.org/POM/4.0.0"><m:groupId>g</m:groupId><m:artifactId>lib</m:artifactId><m:version>1</m:version></m:project>"#.as_slice(),
            br#"<?xml version="1.0" encoding="UTF-8"?><project xmlns="http://maven.apache.org/POM/4.0.0"><groupId>g</groupId><artifactId>lib</artifactId><version>1</version><properties><empty.prop/><a.b>1</a.b></properties><dependencies><dependency><groupId>org.slf4j</groupId><artifactId>slf4j-api</artifactId><version>1.7.36</version><exclusions><exclusion><groupId>c</groupId><artifactId>d</artifactId></exclusion></exclusions></dependency></dependencies><build><plugins><plugin><artifactId>maven-shade-plugin</artifactId><configuration combine.children="append"><transformers><transformer implementation="a"/><transformer implementation="b"/></transformers></configuration></plugin></plugins></build></project>"#.as_slice(),
            gbk_pom.as_slice(),
        ] {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(
                &root,
                "parent",
                "<packaging>pom</packaging><build><pluginManagement><plugins><plugin><artifactId>maven-shade-plugin</artifactId><version>3.5.0</version></plugin></plugins></pluginManagement></build>",
            )?;
            fixture_module(
                &root,
                "lib",
                "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent><build><plugins><plugin><artifactId>maven-shade-plugin</artifactId></plugin></plugins></build>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let jar = repo.join("g/lib/1/lib-1.jar");
            fs::remove_file(&jar)?;
            let mut state = plan_dependencies(&web, &repo, Some(&root))?.state;
            state.begin()?;
            fs::write(&jar, "rebuilt-jar")?;
            fs::write(jar.with_extension("pom"), valid_pom)?;
            state.finish_with_receipt()?;
            assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn rewritten_parent_pom_tracks_upstream_parents_and_boms() -> Result<()> {
        // 1. 本地祖父 POM 修改（以及另一 Web 先安装新版祖父 POM 后），启用 flatten 的中间父 POM 必须重装。
        {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(
                &root,
                "grand",
                "<packaging>pom</packaging><properties><ver>1</ver></properties>",
            )?;
            fixture_module(
                &root,
                "parent",
                "<parent><groupId>g</groupId><artifactId>grand</artifactId><version>1</version><relativePath>../grand/pom.xml</relativePath></parent><packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
            )?;
            fixture_module(
                &root,
                "lib",
                "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let grand_pom = repo.join("g/grand/1/grand-1.pom");
            let parent_pom = repo.join("g/parent/1/parent-1.pom");
            fs::remove_file(&parent_pom)?;
            let mut first = plan_dependencies(&web, &repo, Some(&root))?.state;
            first.begin()?;
            fs::write(
                &parent_pom,
                "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><properties><ver>1</ver></properties></project>",
            )?;
            install_pending(&first)?;
            first.finish()?;
            assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());

            fs::write(
                root.join("grand/pom.xml"),
                "<project><groupId>g</groupId><artifactId>grand</artifactId><version>1</version><packaging>pom</packaging><properties><ver>2</ver></properties></project>",
            )?;
            let next = plan_dependencies(&web, &repo, Some(&root))?;
            let poms: Vec<_> = next.all_poms().into_iter().map(|m| m.artifact_id).collect();
            assert_eq!(poms, ["grand", "parent"]);
            assert!(next.jars[0].clean);

            // 即使其他 Web 已提前将新版 grand 安装入库，仍必须重装展平的 parent。
            fs::copy(root.join("grand/pom.xml"), &grand_pom)?;
            let next_after_grand = plan_dependencies(&web, &repo, Some(&root))?;
            let poms: Vec<_> = next_after_grand
                .all_poms()
                .into_iter()
                .map(|m| m.artifact_id)
                .collect();
            assert_eq!(poms, ["parent"]);
            assert!(next_after_grand.jars[0].clean);
        }

        // 2. 仓库外部父 POM 修改后，继承它的改写型本地父 POM 必须重装。
        {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            let ext_dir = repo.join("ext/ext-parent/1");
            fs::create_dir_all(&ext_dir)?;
            let ext_pom = ext_dir.join("ext-parent-1.pom");
            fs::write(
                &ext_pom,
                "<project><groupId>ext</groupId><artifactId>ext-parent</artifactId><version>1</version><packaging>pom</packaging><properties><k>v1</k></properties></project>",
            )?;
            fixture_module(
                &root,
                "parent",
                "<parent><groupId>ext</groupId><artifactId>ext-parent</artifactId><version>1</version><relativePath/></parent><packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
            )?;
            fixture_module(
                &root,
                "lib",
                "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let parent_pom = repo.join("g/parent/1/parent-1.pom");
            fs::remove_file(&parent_pom)?;
            let mut first = plan_dependencies(&web, &repo, Some(&root))?.state;
            first.begin()?;
            fs::write(
                &parent_pom,
                "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><properties><k>v1</k></properties></project>",
            )?;
            install_pending(&first)?;
            first.finish()?;
            assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());

            fs::write(
                &ext_pom,
                "<project><groupId>ext</groupId><artifactId>ext-parent</artifactId><version>1</version><packaging>pom</packaging><properties><k>v2</k></properties></project>",
            )?;
            let next = plan_dependencies(&web, &repo, Some(&root))?;
            let poms: Vec<_> = next.all_poms().into_iter().map(|m| m.artifact_id).collect();
            assert_eq!(poms, ["parent"]);
            assert!(next.jars[0].clean);
        }

        // 3. 本地导入 BOM 修改后，导入它的改写型本地父 POM 必须重装。
        {
            let tmp = tempfile::tempdir()?;
            let root = canonicalize_clean(tmp.path())?;
            let repo = root.join("repo");
            let web = root.join("web");
            fixture_module(
                &root,
                "bom",
                "<packaging>pom</packaging><dependencyManagement><dependencies><dependency><groupId>ext</groupId><artifactId>dep</artifactId><version>1</version></dependency></dependencies></dependencyManagement>",
            )?;
            fixture_module(
                &root,
                "parent",
                "<packaging>pom</packaging><dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency></dependencies></dependencyManagement><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
            )?;
            fixture_module(
                &root,
                "lib",
                "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
            )?;
            fixture_module(&root, "web", &depends_on("lib"))?;
            let parent_pom = repo.join("g/parent/1/parent-1.pom");
            fs::remove_file(&parent_pom)?;
            let mut first = plan_dependencies(&web, &repo, Some(&root))?.state;
            first.begin()?;
            fs::write(
                &parent_pom,
                "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging></project>",
            )?;
            install_pending(&first)?;
            first.finish()?;
            assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());

            fs::write(
                root.join("bom/pom.xml"),
                "<project><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><packaging>pom</packaging><dependencyManagement><dependencies><dependency><groupId>ext</groupId><artifactId>dep</artifactId><version>2</version></dependency></dependencies></dependencyManagement></project>",
            )?;
            let next = plan_dependencies(&web, &repo, Some(&root))?;
            let poms: Vec<_> = next.all_poms().into_iter().map(|m| m.artifact_id).collect();
            assert_eq!(poms, ["bom", "parent"]);
            assert!(next.jars[0].clean);
        }
        Ok(())
    }

    #[test]
    fn tampered_reused_rewritten_pom_rejects_commit_even_with_same_stamp() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        fixture_module(
            &root,
            "lib-a",
            "<build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
        )?;
        fixture_module(&root, "lib-b", "")?;
        let web_deps = format!("{}{}", depends_on("lib-a"), depends_on("lib-b"))
            .replace("</dependencies><dependencies>", "");
        fixture_module(&root, "web", &web_deps)?;

        let jar_a = repo.join("g/lib-a/1/lib-a-1.jar");
        let pom_a = jar_a.with_extension("pom");
        let jar_b = repo.join("g/lib-b/1/lib-b-1.jar");
        fs::remove_file(&jar_a)?;

        let pom_v1 = "<project><groupId>g</groupId><artifactId>lib-a</artifactId><version>1</version><!-- v1 --></project>";
        let pom_v2 = "<project><groupId>g</groupId><artifactId>lib-a</artifactId><version>1</version><!-- v2 --></project>";
        assert_eq!(pom_v1.len(), pom_v2.len());

        let mut first = plan_dependencies(&web, &repo, Some(&root))?.state;
        first.begin()?;
        fs::write(&jar_a, "jar-a")?;
        fs::write(&pom_a, pom_v1)?;
        first.finish()?;

        fs::remove_file(&jar_b)?;
        let plan = plan_dependencies(&web, &repo, Some(&root))?;
        assert_eq!(plan.jars.len(), 1);
        assert_eq!(plan.jars[0].artifact_id, "lib-b");
        let mut state = plan.state;
        state.begin()?;
        fs::write(&jar_b, "jar-b-new")?;

        let mtime = fs::metadata(&pom_a)?.modified()?;
        fs::write(&pom_a, pom_v2)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&pom_a)?
            .set_modified(mtime)?;

        assert!(state.finish().is_err());
        assert!(web.join("target/quicklauncher-sources.pending").exists());

        // 无旧 !pom 记录的改写型父 POM（初始仓库 POM 与源码一致）在构建期间被同时间戳篡改，同样必须拒绝提交。
        let tmp2 = tempfile::tempdir()?;
        let root2 = canonicalize_clean(tmp2.path())?;
        let repo2 = root2.join("repo");
        let web2 = root2.join("web");
        fixture_module(
            &root2,
            "parent",
            "<packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build><!-- v1 -->",
        )?;
        fixture_module(
            &root2,
            "lib-b",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root2, "web", &depends_on("lib-b"))?;
        let parent_repo_pom = repo2.join("g/parent/1/parent-1.pom");
        let jar_b2 = repo2.join("g/lib-b/1/lib-b-1.jar");
        fs::remove_file(&jar_b2)?;
        let mut state2 = plan_dependencies(&web2, &repo2, Some(&root2))?.state;
        state2.begin()?;
        fs::write(&jar_b2, "new-b")?;
        let mtime2 = fs::metadata(&parent_repo_pom)?.modified()?;
        let replaced = fs::read_to_string(&parent_repo_pom)?.replace("v1", "v2");
        fs::write(&parent_repo_pom, replaced)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&parent_repo_pom)?
            .set_modified(mtime2)?;
        assert!(state2.finish().is_err());
        assert!(web2.join("target/quicklauncher-sources.pending").exists());
        Ok(())
    }

    #[test]
    fn rewritten_parent_pom_reinstall_accepts_same_stamp_only_when_installed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let settings_file = root.join("settings.xml");
        let write_settings = |profile: &str| {
            fs::write(
                &settings_file,
                format!(
                    "<settings><localRepository>{}</localRepository><activeProfiles><activeProfile>{profile}</activeProfile></activeProfiles></settings>",
                    repo.display()
                ),
            )
        };
        write_settings("p1")?;

        fixture_module(
            &root,
            "parent",
            "<packaging>pom</packaging><build><plugins><plugin><artifactId>flatten-maven-plugin</artifactId></plugin></plugins></build>",
        )?;
        fixture_module(
            &root,
            "lib",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root, "web", &depends_on("lib"))?;

        let ver_dir = repo.join("g/parent/1");
        let repo_pom = ver_dir.join("parent-1.pom");
        let repo_jar = repo.join("g/lib/1/lib-1.jar");
        let remote_repos = ver_dir.join("_remote.repositories");
        let version_meta = ver_dir.join("maven-metadata-local.xml");
        let flattened_v1 = "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><description>v1</description></project>";
        let flattened_v2 = "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><description>v2</description></project>";
        assert_eq!(flattened_v1.len(), flattened_v2.len());
        let install_lib = |tag: &str| -> Result<()> {
            std::thread::sleep(Duration::from_millis(15));
            fs::write(&repo_jar, format!("rebuilt-lib-{tag}"))?;
            Ok(())
        };

        let plan = || -> Result<DependencyPlan> {
            let (resolved_repo, settings) =
                crate::toolchain::BuildSettings::read(&root, None, Some(&settings_file))?;
            plan_with_receipts(&web, &resolved_repo, Some(&root), &[], settings)
        };

        // 首次安装改写型父 POM 与版本目录元数据。
        fs::remove_file(&repo_pom)?;
        let mut first = plan()?;
        assert_eq!(first.pom_count(), 1);
        first.state.begin()?;
        fs::write(&repo_pom, flattened_v1)?;
        fs::write(&remote_repos, "#t1\nparent-1.pom>=\n")?;
        install_lib("first")?;
        first.state.finish()?;
        assert!(plan()?.is_empty());

        // 1. 假安装 / maven.install.skip=true：仓库 POM 与元数据均未更新，必须拒绝提交并保留重试记录。
        write_settings("p2")?;
        let mut skipped = plan()?;
        assert_eq!(skipped.pom_count(), 1);
        skipped.state.begin()?;
        install_lib("skipped")?;
        let err = skipped.state.finish().unwrap_err().to_string();
        assert!(err.contains("无法确认 Maven 已更新安装产物"), "{err}");
        assert!(web.join("target/quicklauncher-sources.pending").exists());
        assert_eq!(plan()?.pom_count(), 1);

        // 2. 仅删除 _remote.repositories 不得误判为已安装。
        let mut deleted_meta = plan()?;
        deleted_meta.state.begin()?;
        fs::remove_file(&remote_repos)?;
        install_lib("deleted")?;
        assert!(deleted_meta.state.finish().is_err());
        fs::write(&remote_repos, "#t1\nparent-1.pom>=\n")?;

        // 3. 模拟 flatten 跳过覆写导致仓库 POM mtime 与内容未变，但版本目录 _remote.repositories 已更新。
        let mut meta_reinstalled = plan()?;
        assert_eq!(meta_reinstalled.pom_count(), 1);
        meta_reinstalled.state.begin()?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&remote_repos, "#t2\nparent-1.pom>=\n")?;
        install_lib("meta")?;
        meta_reinstalled.state.finish()?;
        assert!(!web.join("target/quicklauncher-sources.pending").exists());
        assert!(plan()?.is_empty());

        // 4. 模拟 SNAPSHOT 场景仅更新同版本目录 maven-metadata-local.xml，仓库 POM 自身保持不动。
        write_settings("p3")?;
        let mut snapshot_meta = plan()?;
        assert_eq!(snapshot_meta.pom_count(), 1);
        snapshot_meta.state.begin()?;
        fs::write(
            &version_meta,
            "<metadata><versioning><lastUpdated>20261229140001</lastUpdated></versioning></metadata>",
        )?;
        install_lib("snapshot")?;
        snapshot_meta.state.finish()?;
        assert!(plan()?.is_empty());

        // 5. 同秒等长内容更新（v1 -> v2，mtime 与长度均不变且无元数据变化）应通过提交并恢复热启动。
        write_settings("p4")?;
        let fixed_time = fs::metadata(&repo_pom)?.modified()?;
        let mut same_len_content = plan()?;
        assert_eq!(same_len_content.pom_count(), 1);
        same_len_content.state.begin()?;
        fs::write(&repo_pom, flattened_v2)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&repo_pom)?
            .set_modified(fixed_time)?;
        install_lib("content")?;
        same_len_content.state.finish()?;
        assert!(plan()?.is_empty());

        // 6. Unix 下无版本元数据变更但仓库 POM 被覆写并恢复原 mtime（模拟 Maven 3.6 -llr 同内容重装）应通过。
        #[cfg(unix)]
        {
            write_settings("p5")?;
            let saved_time = fs::metadata(&repo_pom)?.modified()?;
            let mut unix_rewrite = plan()?;
            assert_eq!(unix_rewrite.pom_count(), 1);
            unix_rewrite.state.begin()?;
            std::thread::sleep(Duration::from_millis(20));
            fs::write(&repo_pom, flattened_v2)?;
            fs::OpenOptions::new()
                .write(true)
                .open(&repo_pom)?
                .set_modified(saved_time)?;
            install_lib("unix")?;
            unix_rewrite.state.finish()?;
            assert!(plan()?.is_empty());
        }

        // 7. 安全底线：即使版本元数据已更新，损坏或错配坐标的仓库 POM 仍必须被 pom_record 拒绝。
        write_settings("p6")?;
        let saved_time = fs::metadata(&repo_pom)?.modified()?;
        let mut broken = plan()?;
        assert_eq!(broken.pom_count(), 1);
        broken.state.begin()?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&remote_repos, "#t3\nparent-1.pom>=\n")?;
        fs::write(
            &repo_pom,
            "<project><groupId>g</groupId><artifactId>wrong</artifactId><version>1</version></project>",
        )?;
        fs::OpenOptions::new()
            .write(true)
            .open(&repo_pom)?
            .set_modified(saved_time)?;
        install_lib("broken")?;
        assert!(broken.state.finish().is_err());
        assert!(web.join("target/quicklauncher-sources.pending").exists());
        Ok(())
    }

    #[test]
    fn mixed_batch_pending_pom_does_not_block_abi_reuse() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        fixture_module(&root, "common", "")?;
        fixture_module(&root, "down", &depends_on("common"))?;
        fixture_module(&root, "a-other", "")?;
        let web_deps = format!("{}{}", depends_on("down"), depends_on("a-other"))
            .replace("</dependencies><dependencies>", "");
        fixture_module(&root, "web", &web_deps)?;

        let common_jar = repo.join("g/common/1/common-1.jar");
        fs::create_dir_all(root.join("common/src/main/java"))?;
        fs::write(root.join("common/src/main/java/C.java"), "v1")?;

        // 从缺失 JAR 建立基线，避免源码与仓库时间戳相同时改写未计划安装的产物。
        fs::remove_file(&common_jar)?;
        let mut base = plan_dependencies(&web, &repo, Some(&root))?;
        base.state.begin()?;
        fs::write(&common_jar, minimal_jar(0x04))?;
        install_pending(&base.state)?;
        base.state.finish()?;
        assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());

        // 1. 即使同层字典序靠前的模块 a-other 需要 clean（POM 变更），排在后面的 common（仅改方法体）也应重排至首批并启用 ABI 复用
        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.join("common/src/main/java/C.java"), "v2")?;
        fs::write(
            root.join("a-other/pom.xml"),
            "<project><groupId>g</groupId><artifactId>a-other</artifactId><version>1</version><!-- changed --></project>",
        )?;

        let mut plan = plan_dependencies(&web, &repo, Some(&root))?;
        // 确认 common 被重排到首批（clean = false），a-other 与 down 均排在后续 clean 批次
        assert_eq!(plan.jars.len(), 3);
        assert_eq!(plan.jars[0].artifact_id, "common");
        assert!(!plan.jars[0].clean);
        assert!(plan.jars[1..].iter().all(|m| m.clean));
        plan.state.confirm_first_batch(&plan.jars[..1]);
        plan.state.begin()?;

        // 仅模拟完成批次 1（安装 common 的新 ABI 兼容 JAR；此时 a-other 的仓库 POM 仍是旧值！）
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&common_jar, minimal_jar(0x05))?;

        let reused = plan.state.reuse_after_first_install();
        assert_eq!(reused, 1, "未安装的后续批次 POM 变更不应阻断首批 ABI 复用");
        assert!(plan.state.skipped.contains(&root.join("down")));
        assert!(!plan.state.skipped.contains(&root.join("a-other")));
        Ok(())
    }

    #[test]
    fn same_timestamp_pom_and_custom_final_name_jar_are_accepted() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");

        // 1. 本地父 POM 等长修改后，即使 mtime 与长度不变，只要内容已更新为新 POM 即可通过提交
        let parent_v1 = "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><properties><k>1</k></properties></project>";
        let parent_v2 = "<project><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><properties><k>2</k></properties></project>";
        assert_eq!(parent_v1.len(), parent_v2.len());
        fs::create_dir_all(root.join("parent"))?;
        fs::write(root.join("parent/pom.xml"), parent_v1)?;
        install_fake(&repo, "g", "parent", "1", parent_v1.as_bytes(), false);
        let repo_parent = repo.join("g/parent/1/parent-1.pom");
        let fixed_time = fs::metadata(&repo_parent)?.modified()?;

        // 2. 使用 ${project.artifactId} 的自定义 finalName JAR 在仓库 stamp 不变且 target/<finalName>.jar 刚重建并与仓库一致时通过
        let lib_xml = "<project><parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version></parent><artifactId>lib</artifactId><build><finalName>custom-${project.artifactId}</finalName></build></project>";
        fs::create_dir_all(root.join("lib/target"))?;
        fs::create_dir_all(root.join("lib/src"))?;
        fs::write(root.join("lib/pom.xml"), lib_xml)?;
        install_fake(&repo, "g", "lib", "1", lib_xml.as_bytes(), true);
        let target_jar = root.join("lib/target/custom-lib.jar");
        fs::write(&target_jar, "fake-jar")?;
        fixture_module(&root, "web", &depends_on("lib"))?;

        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.join("parent/pom.xml"), parent_v2)?;
        fs::write(root.join("lib/src/A.java"), "class A {}")?;

        let mut plan = plan_dependencies(&web, &repo, Some(&root))?;
        assert_eq!(plan.pom_layers.len(), 1);
        assert_eq!(plan.jars.len(), 1);
        plan.state.begin()?;
        // 写入新父 POM 内容，但刻意保持与旧仓库 POM 完全相同的 mtime（同长度 + 同 mtime）
        fs::write(&repo_parent, parent_v2)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&repo_parent)?
            .set_modified(fixed_time)?;
        // 仅更新 target/custom-lib.jar（与仓库 fake-jar 内容逐字节相同，仓库 stamp 未变）
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&target_jar, "fake-jar")?;
        plan.state.finish()?;
        assert!(plan_dependencies(&web, &repo, Some(&root))?.is_empty());
        Ok(())
    }

    #[test]
    fn independent_parent_context_invalidates_hot_build() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        fixture_module(&root, "parent", "<packaging>pom</packaging>")?;
        fixture_module(
            &root,
            "lib",
            "<parent><groupId>g</groupId><artifactId>parent</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent>",
        )?;
        fixture_module(&root, "web", &depends_on("lib"))?;
        let config = root.join("parent/.mvn/maven.config");
        fs::create_dir_all(config.parent().unwrap())?;
        fs::write(&config, "-Pdev")?;
        fs::remove_file(repo.join("g/parent/1/parent-1.pom"))?;
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut first = plan()?;
        assert_eq!(first.pom_count(), 1);
        first.state.begin()?;
        install_pending(&first.state)?;
        fs::copy(
            root.join("parent/pom.xml"),
            repo.join("g/parent/1/parent-1.pom"),
        )?;
        let receipt = first.state.finish_with_receipt()?;
        assert!(plan()?.is_empty());
        fs::write(&config, "-Puat")?;
        let mut next =
            plan_with_receipts(&web, &repo, Some(&root), &[&receipt], Default::default())?;
        assert_eq!(next.jars.len(), 1);
        assert!(next.jars[0].clean);
        next.state.begin()?;
        install_pending(&next.state)?;
        fs::remove_file(config)?;
        assert!(next.state.finish_with_receipt().is_err());
        Ok(())
    }

    #[test]
    fn cross_layer_parallelism_and_custom_context() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let compiler = "<build><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><version>3.13.0</version></plugin></plugins></build>";
        fixture_module(&root, "left", compiler)?;
        fixture_module(&root, "right", "")?;
        let deps = format!("{}{}", depends_on("left"), depends_on("right"))
            .replace("</dependencies><dependencies>", "");
        fixture_module(&root, "join", &deps)?;
        fixture_module(&root, "web", &depends_on("join"))?;
        fixture_module(&root, "other", &depends_on("join"))?;
        for name in ["left", "right", "join"] {
            fs::remove_file(repo.join(format!("g/{name}/1/{name}-1.jar")))?;
        }
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut first = plan()?;
        first.state.begin()?;
        drop(first);
        let mut retry = plan()?;
        assert!(retry.jars.iter().all(|m| m.clean));
        assert!(crate::parallel_batch(&retry.jars));
        assert!(!crate::parallel_batch(&retry.jars[1..]));
        retry.state.begin()?;
        install_pending(&retry.state)?;
        let receipt = retry.state.finish_with_receipt()?;
        for name in ["web", "other"] {
            fs::create_dir(root.join(name).join(".mvn"))?;
            fs::write(
                root.join(name).join(".mvn/maven.config"),
                format!("-P{name}"),
            )?;
        }
        let mut custom =
            plan_with_receipts(&web, &repo, Some(&root), &[&receipt], Default::default())?;
        assert_eq!(custom.shared, 0);
        assert_eq!(custom.jars.len(), 3);
        custom.state.begin()?;
        install_pending(&custom.state)?;
        custom.state.finish()?;
        assert!(plan()?.is_empty());
        assert_eq!(
            plan_dependencies(&root.join("other"), &repo, Some(&root))?
                .jars
                .len(),
            3
        );
        fs::write(web.join(".mvn/maven.config"), "-Pchanged")?;
        assert_eq!(plan()?.jars.len(), 3);
        fixture_module(&root, "left", &compiler.replace("3.13.0", "2.0.0"))?;
        assert!(!crate::parallel_batch(&plan()?.jars));
        Ok(())
    }

    #[test]
    fn external_bom_invalidates_only_its_branch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let bom = "<project><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><packaging>pom</packaging></project>";
        install_fake(&repo, "g", "bom", "1", bom.as_bytes(), false);
        let parent = "<project><groupId>g</groupId><artifactId>base</artifactId><version>1</version><packaging>pom</packaging><dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency></dependencies></dependencyManagement></project>";
        install_fake(&repo, "g", "base", "1", parent.as_bytes(), false);
        fixture_module(
            &root,
            "lib",
            "<parent><groupId>g</groupId><artifactId>base</artifactId><version>1</version><relativePath/></parent>",
        )?;
        fixture_module(&root, "consumer", &depends_on("lib"))?;
        fixture_module(&root, "other", "")?;
        fixture_module(
            &root,
            "web",
            &depends_on("consumer").replace(
                "</dependencies>",
                &depends_on("other").replace("<dependencies>", ""),
            ),
        )?;
        fixture_module(&root, "second", &depends_on("lib"))?;
        let plan = |name: &str| plan_dependencies(&root.join(name), &repo, Some(&root));
        let mut first = plan("web")?;
        first.state.begin()?;
        install_pending(&first.state)?;
        first.state.finish()?;
        assert!(plan("web")?.is_empty());
        let second = plan("second")?;
        assert_eq!(second.cached_modules, 1);
        assert_eq!(second.state.artifacts.len(), 1);
        assert!(plan("second")?.cache_hit);
        let file = repo.join("g/bom/1/bom-1.pom");
        fs::write(&file, format!("{bom} "))?;
        let mut changed = plan("web")?;
        assert!(!changed.cache_hit);
        assert_eq!(changed.cached_modules, 3);
        assert_eq!(
            changed
                .jars
                .iter()
                .map(|m| m.artifact_id.as_str())
                .collect::<Vec<_>>(),
            ["lib", "consumer"]
        );
        assert!(changed.jars.iter().all(|m| m.clean));
        changed.state.begin()?;
        install_pending(&changed.state)?;
        let receipt = changed.state.finish_with_receipt()?;
        assert!(plan("web")?.is_empty());
        fs::remove_file(&file)?;
        let mut retried = plan_with_receipts(
            &root.join("web"),
            &repo,
            Some(&root),
            &[&receipt],
            Default::default(),
        )?;
        assert_eq!(retried.shared, 0);
        assert_eq!(retried.jars.len(), 2);
        retried.state.begin()?;
        install_pending(&retried.state)?;
        fs::write(file, bom)?;
        assert!(retried.state.finish().is_err());
        Ok(())
    }

    #[test]
    fn shared_import_rechecks_nested_bom_before_using_managed_version() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let import = |name: &str| {
            format!(
                "<dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency></dependencies></dependencyManagement>"
            )
        };
        let install = |name: &str, body: &str| {
            install_fake(&repo,"g",name,"1",format!("<project><groupId>g</groupId><artifactId>{name}</artifactId><version>1</version><packaging>pom</packaging>{body}</project>").as_bytes(),false)
        };
        install("outer", &import("inner"));
        let inner = format!(
            "<dependencyManagement>{}</dependencyManagement>",
            depends_on("lib")
        );
        install("inner", &inner);
        fixture_module(&root, "lib", "")?;
        for name in ["one", "two", "three"] {
            fixture_module(
                &root,
                name,
                &format!(
                    "{}{}",
                    import("outer"),
                    depends_on("lib").replace("<version>1</version>", "")
                ),
            )?;
        }
        let plan = |name: &str| plan_dependencies(&root.join(name), &repo, Some(&root));
        assert_eq!(plan("one")?.state.artifacts.len(), 1);
        assert_eq!(plan("two")?.cached_modules, 1);
        install("inner", &inner.replace(">1<", ">2<"));
        assert!(plan("three")?.state.artifacts.is_empty());
        assert!(plan("one")?.state.artifacts.is_empty());
        Ok(())
    }

    #[test]
    fn legacy_external_record_migrates_without_cleaning_unrelated_jars() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let parent = "<parent><groupId>g</groupId><artifactId>base</artifactId><version>1</version></parent>";
        fixture_module(&root, "web", &format!("{parent}{}", depends_on("lib")))?;
        fixture_module(&root, "lib", "")?;
        let xml = b"<project><groupId>g</groupId><artifactId>base</artifactId><version>1</version></project>";
        install_fake(&repo, "g", "base", "1", xml, false);
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut first = plan()?;
        let file = first.state.file.clone();
        let legacy = format!(
            "!external {:016x}\n",
            fingerprint(&first.state.model.as_ref().unwrap().external)
        );
        first.state.begin()?;
        install_pending(&first.state)?;
        first.state.finish()?;
        fs::write(
            &file,
            format!(
                "{legacy}{}",
                fs::read_to_string(&file)?
                    .lines()
                    .filter(|l| !l.starts_with("!model "))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        )?;
        let mut migrated = plan()?;
        assert!(migrated.is_empty());
        migrated.state.begin()?;
        migrated.state.finish()?;
        assert!(fs::read_to_string(&file)?.contains("!model "));
        fs::remove_file(repo.join("g/base/1/base-1.pom"))?;
        assert!(plan()?.is_empty());
        fs::write(&file, legacy)?;
        assert!(plan()?.jars[0].clean);
        Ok(())
    }

    #[test]
    fn cached_model_rechecks_local_and_repository_poms() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        fixture_module(&root, "lib", "")?;
        let parent = "<parent><groupId>g</groupId><artifactId>base</artifactId><version>1</version><relativePath/></parent>";
        fixture_module(&root, "web", parent)?;
        let plan = || plan_dependencies(&root.join("web"), &repo, Some(&root));
        assert!(!plan()?.cache_hit);
        assert!(plan()?.cache_hit);
        let external = repo.join("g/base/1/base-1.pom");
        fs::create_dir_all(external.parent().unwrap())?;
        let xml = format!(
            "<project><groupId>g</groupId><artifactId>base</artifactId><version>1</version><packaging>pom</packaging>{}</project>",
            depends_on("lib")
        );
        fs::write(&external, &xml)?;
        assert!(!plan()?.cache_hit);
        let mut hit = plan()?;
        assert!(hit.cache_hit);
        assert!(
            hit.state
                .artifacts
                .iter()
                .any(|a| a.module_dir.ends_with("lib"))
        );
        fs::remove_file(repo.join("g/lib/1/lib-1.jar"))?;
        hit = plan()?;
        assert!(hit.cache_hit && hit.jars.len() == 1);
        let time = fs::metadata(&external)?.modified()?;
        fs::write(&external, xml.replace(">lib<", ">alt<"))?;
        fs::OpenOptions::new()
            .write(true)
            .open(&external)?
            .set_modified(time)?;
        assert!(hit.state.begin().is_err());
        assert!(!plan()?.cache_hit);
        assert!(plan()?.state.artifacts.is_empty());
        fixture_module(&root, "web", &depends_on("lib"))?;
        assert!(!plan()?.cache_hit);
        assert_eq!(plan()?.jars.len(), 1);
        Ok(())
    }

    #[test]
    fn interleaved_plugin_fields_do_not_hide_parent_or_enable_codegen() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for (plugin, allowed) in [
            ("maven-jar-plugin", true),
            ("custom-codegen", false),
            ("maven-compiler-plugin", false),
        ] {
            let xml = format!(
                "<build><plugins><plugin><artifactId>{plugin}</artifactId><executions><execution><id>one</id></execution></executions><configuration><archive/></configuration><inherited>true</inherited></plugin></plugins></build>"
            );
            fixture_module(tmp.path(), "parent", &xml)?;
            let node = read_node(&tmp.path().join("parent/pom.xml"))?;
            assert_eq!(inherited_build_safe(&node), allowed);
        }
        Ok(())
    }

    #[test]
    fn standard_plugins_allow_reuse_but_custom_compilers_do_not() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for (options, allowed) in [
            (
                "<source>8</source><target>8</target><encoding>UTF-8</encoding>",
                true,
            ),
            ("<compilerArgs><arg>-processor</arg></compilerArgs>", false),
            ("<annotationProcessorPaths/>", false),
            ("<nested><a><b/></a></nested>", false),
        ] {
            let body = format!(
                "<build><pluginManagement><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><version>3.11.0</version><configuration>{options}</configuration></plugin></plugins></pluginManagement></build>"
            );
            fixture_module(tmp.path(), "common", &body)?;
            assert_eq!(
                read_node(&tmp.path().join("common/pom.xml"))?
                    .build_features()
                    .0,
                allowed
            );
        }
        Ok(())
    }

    #[test]
    fn xml_comments_do_not_disable_reuse_and_compiler_argument_is_checked() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        // 1. 注释中的代码生成关键词与编译器参数不得误杀本地模块或外部父 POM
        let commented = r#"
            <!-- lombok kotlin aspectj mapstruct scala- <annotationProcessorPaths/> <compilerArgument>-processor Foo</compilerArgument> -->
            <build><pluginManagement><plugins><plugin>
                <artifactId>maven-compiler-plugin</artifactId>
                <version>3.11.0</version>
                <configuration>
                    <!-- <compilerArgument>-Xlint</compilerArgument> -->
                    <source>8</source>
                    <target>8</target>
                </configuration>
            </plugin></plugins></pluginManagement></build>
        "#;
        fixture_module(tmp.path(), "commented", commented)?;
        let commented_node = read_node(&tmp.path().join("commented/pom.xml"))?;
        assert_eq!(commented_node.build_features(), (true, true));
        assert!(inherited_build_safe(&commented_node));

        // 2. 外部父 POM 放行 -parameters，拒绝其他参数、重复混合参数及 annotationProcessor 属性
        for (body, allowed) in [
            (
                "<build><pluginManagement><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><configuration><compilerArgument>-parameters</compilerArgument></configuration></plugin></plugins></pluginManagement></build>",
                true,
            ),
            (
                "<build><pluginManagement><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><configuration><compilerArgument>-Xlint:all</compilerArgument></configuration></plugin></plugins></pluginManagement></build>",
                false,
            ),
            (
                "<build><pluginManagement><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><configuration><compilerArgument>-parameters</compilerArgument><compilerArgument>-processor Foo</compilerArgument></configuration></plugin></plugins></pluginManagement></build>",
                false,
            ),
            (
                "<properties><maven.compiler.annotationProcessorPaths>x</maven.compiler.annotationProcessorPaths></properties>",
                false,
            ),
        ] {
            fixture_module(tmp.path(), "parent-arg", body)?;
            let node = read_node(&tmp.path().join("parent-arg/pom.xml"))?;
            assert_eq!(inherited_build_safe(&node), allowed, "body={body}");
        }

        // 3. groupId 命中代码生成标记同样禁用复用与并行
        fixture_module(
            tmp.path(),
            "group-codegen",
            "<dependencies><dependency><groupId>org.projectlombok</groupId><artifactId>helper</artifactId><version>1</version></dependency></dependencies>",
        )?;
        assert_eq!(
            read_node(&tmp.path().join("group-codegen/pom.xml"))?.build_features(),
            (false, false)
        );
        Ok(())
    }

    #[test]
    fn abi_reuse_excludes_custom_builds() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for extra in [
            "<build><plugins><plugin><artifactId>codegen</artifactId></plugin></plugins></build>",
            "<build><pluginManagement><plugins/></pluginManagement></build>",
            "<build><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><executions><execution><id>generate</id></execution></executions></plugin></plugins></build>",
            "<profiles><profile><id>generated</id></profile></profiles>",
            "<build><extensions><extension/></extensions></build>",
            &depends_on("lombok"),
        ] {
            fixture_module(tmp.path(), "common", extra)?;
            assert!(
                !read_node(&tmp.path().join("common/pom.xml"))?
                    .build_features()
                    .0
            );
        }
        Ok(())
    }

    #[test]
    fn abi_reuse_requires_isolated_change_and_successful_baseline() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        for (module, body) in [
            ("common", String::new()),
            ("down", depends_on("common")),
            ("web", depends_on("down")),
        ] {
            fs::create_dir_all(root.join(module).join("src/main/java"))?;
            fs::write(root.join(module).join("src/main/java/X.java"), "class X {}")?;
            fixture_module(&root, module, &body)?;
        }
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut baseline = plan()?.state;
        baseline.begin()?;
        baseline.finish()?;
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            root.join("common/src/main/java/X.java"),
            "class X { int f(){return 1;} }",
        )?;
        let mut next = plan()?.state;
        assert!(next.can_check_reuse());
        next.begin()?;
        fs::write(repo.join("g/common/1/common-1.jar"), "invalid archive")?;
        assert_eq!(next.reuse_after_first_install(), 0);
        drop(next);
        let mut retry = plan()?.state;
        assert!(!retry.can_check_reuse());
        retry.begin()?;
        fixture_module(&root, "common", "")?;
        fixture_module(&root, "down", &depends_on("common"))?;
        retry.finish()?;
        std::thread::sleep(Duration::from_millis(20));
        for name in ["common", "down"] {
            fs::write(
                root.join(name).join("src/main/java/X.java"),
                "class X { int f(){return 2;} }",
            )?;
        }
        assert!(!plan()?.state.can_check_reuse());
        Ok(())
    }

    #[test]
    #[ignore = "需要本机 javac 和 jar"]
    fn independent_roots_require_all_interfaces_to_match() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let names = ["left", "right"];
        let write = |value: usize, flag: usize| -> Result<()> {
            for name in names {
                let dir = root.join(name).join("src/main/java");
                fs::create_dir_all(&dir)?;
                let annotation = if name == "left" { flag } else { 0 };
                fs::write(
                    dir.join("Api.java"),
                    format!(
                        "@interface Flag {{int value();}} @Flag({annotation}) public class Api {{ int f(){{return {value};}} }}"
                    ),
                )?;
            }
            Ok(())
        };
        let install = || -> Result<()> {
            for name in names {
                let dir = root.join(name);
                let classes = dir.join("classes");
                fs::create_dir_all(&classes)?;
                assert!(
                    std::process::Command::new("javac")
                        .args(["-proc:none", "-d"])
                        .arg(&classes)
                        .arg(dir.join("src/main/java/Api.java"))
                        .status()?
                        .success()
                );
                assert!(
                    std::process::Command::new("jar")
                        .arg("cf")
                        .arg(repo.join(format!("g/{name}/1/{name}-1.jar")))
                        .arg("-C")
                        .arg(&classes)
                        .arg(".")
                        .status()?
                        .success()
                );
            }
            Ok(())
        };
        write(1, 0)?;
        for name in names {
            fixture_module(
                &root,
                name,
                "<build><plugins><plugin><artifactId>maven-compiler-plugin</artifactId><configuration><source>8</source></configuration></plugin></plugins></build>",
            )?;
        }
        install()?;
        let deps = format!("{}{}", depends_on("left"), depends_on("right"))
            .replace("</dependencies><dependencies>", "");
        fixture_module(&root, "down", &deps)?;
        fixture_module(&root, "right-only", &depends_on("right"))?;
        fixture_module(
            &root,
            "custom",
            &format!(
                "{}<profiles><profile><id>x</id></profile></profiles>",
                depends_on("right")
            ),
        )?;
        fixture_module(&root, "custom-child", &depends_on("custom"))?;
        let body = ["down", "right-only", "custom-child"]
            .map(depends_on)
            .join("")
            .replace("</dependencies><dependencies>", "");
        fixture_module(&root, "web", &body)?;
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut base = plan()?.state;
        base.begin()?;
        base.finish()?;
        for (v, flag, expected) in [(2, 0, 2), (3, 1, 1)] {
            std::thread::sleep(Duration::from_millis(20));
            write(v, flag)?;
            let mut next = plan()?;
            assert_eq!(next.jars.len(), 6);
            next.state.begin()?;
            install()?;
            assert_eq!(next.state.reuse_after_first_install(), expected);
            assert!(next.state.skipped.contains(&root.join("right-only")));
            assert_eq!(next.state.skipped.contains(&root.join("down")), flag == 0);
            let step = crate::LaunchStep::deferred_jar(
                std::process::Command::new("mvn"),
                &next.jars[2..],
                false,
            );
            let (_, command) = next.state.next_install(&mut std::iter::once(step)).unwrap();
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(args[0], "-pl");
            assert_eq!(&args[2..], ["clean", "install", "-Dmaven.test.skip=true"]);
            let selector = args[1].to_string_lossy();
            assert!(!selector.contains("right-only"));
            assert!(selector.contains("g:custom-child"));
            assert_eq!(selector.contains("g:down"), flag == 1);
            install_pending(&next.state)?;
            next.state.finish()?;
        }
        Ok(())
    }

    #[test]
    #[ignore = "需要本机 javac 和 jar"]
    fn java_body_change_reuses_only_unchanged_consumers() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let src = root.join("common/src/main/java");
        fs::create_dir_all(&src)?;
        let java = src.join("Common.java");
        let write = |body: &str| {
            fs::write(
                &java,
                format!("@Deprecated public class Common {{ {body} }}"),
            )
        };
        let install = || -> Result<()> {
            let classes = root.join("classes");
            fs::create_dir_all(&classes)?;
            assert!(
                std::process::Command::new("javac")
                    .arg("-proc:none")
                    .arg("-d")
                    .arg(&classes)
                    .arg(&java)
                    .status()?
                    .success()
            );
            assert!(
                std::process::Command::new("jar")
                    .arg("cf")
                    .arg(repo.join("g/common/1/common-1.jar"))
                    .arg("-C")
                    .arg(&classes)
                    .arg(".")
                    .status()?
                    .success()
            );
            Ok(())
        };
        write("public static final int V=1; public String get(){return \"a\";}")?;
        fixture_module(&root, "common", "")?;
        install()?;
        let mut previous = String::from("common");
        for i in 1..100 {
            let next = format!("lib{i}");
            fixture_module(&root, &next, &depends_on(&previous))?;
            previous = next;
        }
        fixture_module(&root, "web", &depends_on(&previous))?;
        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut baseline = plan()?.state;
        baseline.begin()?;
        baseline.finish()?;
        for (body, expected) in [
            (
                "public static final int V=1; public String get(){return \"changed\";}",
                99,
            ),
            (
                "public static final int V=2; public String get(){return \"changed\";}",
                0,
            ),
            (
                "public static final int V=2; public int get(){return 42;}",
                0,
            ),
        ] {
            std::thread::sleep(Duration::from_millis(20));
            write(body)?;
            let mut next = plan()?;
            assert_eq!(next.jars.len(), 100);
            next.state.begin()?;
            install()?;
            let skipped = next.state.reuse_after_first_install();
            assert_eq!(skipped, expected);
            if expected > 0 {
                assert_eq!(next.state.artifacts.iter().filter(|a| a.install).count(), 1);
            }
            install_pending(&next.state)?;
            next.state.finish()?;
            assert!(plan()?.is_empty());
        }
        // 即使方法体兼容，资源变化或构建中出现新的下游编辑也必须回退。
        for resource in [false, true] {
            std::thread::sleep(Duration::from_millis(20));
            write(if resource {
                "public static final int V=2; public int get(){return 44;}"
            } else {
                "public static final int V=2; public int get(){return 43;}"
            })?;
            let mut next = plan()?;
            assert!(next.state.can_check_reuse());
            next.state.begin()?;
            if resource {
                fs::write(root.join("classes/config.properties"), "key=value")?;
            }
            install()?;
            if !resource {
                fs::create_dir_all(root.join("lib1/src"))?;
                fs::write(root.join("lib1/src/Extra.java"), "class Extra {}")?;
            }
            assert_eq!(next.state.reuse_after_first_install(), 0);
            if !resource {
                fs::remove_file(root.join("lib1/src/Extra.java"))?;
            }
            install_pending(&next.state)?;
            next.state.finish()?;
        }
        fs::remove_file(root.join("classes/config.properties"))?;
        std::thread::sleep(Duration::from_millis(20));
        write("public static final int V=2; public int get(){return 45;}")?;
        let mut next = plan()?;
        next.state.begin()?;
        fs::write(root.join("classes/config.properties"), "key=value")?;
        install()?;
        assert_eq!(next.state.reuse_after_first_install(), 99);
        let root_jar = &next
            .state
            .artifacts
            .iter()
            .find(|a| a.install)
            .unwrap()
            .path;
        let stamp = fs::metadata(root_jar)?.modified()?;
        fs::write(root_jar, vec![0; fs::metadata(root_jar)?.len() as usize])?;
        fs::OpenOptions::new()
            .write(true)
            .open(root_jar)?
            .set_modified(stamp)?;
        assert!(next.state.finish().is_err());
        assert!(!plan()?.is_empty());
        Ok(())
    }

    #[test]
    fn completed_shared_chain_is_not_installed_twice() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        fs::create_dir_all(root.join("common/src"))?;
        let file = root.join("common/src/Common.java");
        fs::write(&file, "class Common {}")?;
        fixture_module(&root, "common", "")?;
        fixture_module(&root, "down", &depends_on("common"))?;
        let plan = |name: &str| plan_dependencies(&root.join(name), &repo, Some(&root));
        fixture_module(&root, "private", "")?;
        for name in ["a", "b"] {
            let mut body = depends_on("down");
            if name == "b" {
                body = format!("{}{}", body, depends_on("private"))
                    .replace("</dependencies><dependencies>", "");
            }
            fixture_module(&root, name, &body)?;
            let mut baseline = plan(name)?.state;
            baseline.begin()?;
            baseline.finish()?;
        }
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&file, "class Common { int x; }")?;
        let mut owner = plan("a")?;
        assert_eq!(owner.jars.len(), 2);
        owner.state.begin()?;
        assert!(owner.state.finish_with_receipt().is_err());
        assert!(root.join("a/target/quicklauncher-sources.pending").exists());
        let mut owner = plan("a")?;
        owner.state.begin()?;
        fixture_module(&root, "common", "")?;
        fixture_module(&root, "down", &depends_on("common"))?;
        let receipt = owner.state.finish_with_receipt()?;
        let companion = repo.join("g/down/1/down-1.pom");
        fs::remove_file(&companion)?;
        let follow = || {
            plan_with_receipts(
                &root.join("b"),
                &repo,
                Some(&root),
                &[&receipt],
                Default::default(),
            )
        };
        assert_eq!(follow()?.shared, 0);
        fs::copy(root.join("down/pom.xml"), companion)?;
        assert_eq!(plan("b")?.jars.len(), 1);
        let mut follower = follow()?;
        assert_eq!(follower.shared, 1);
        assert!(follower.is_empty());
        let private = repo.join("g/private/1/private-1.jar");
        let saved = fs::metadata(&private)?.modified()?;
        fs::remove_file(&private)?;
        let partial = follow()?;
        assert_eq!(partial.shared, 1);
        assert_eq!(partial.jars.len(), 1);
        assert_eq!(partial.jars[0].artifact_id, "private");
        fs::write(&private, b"fake-jar")?;
        fs::OpenOptions::new()
            .write(true)
            .open(&private)?
            .set_modified(saved)?;
        follower.state.begin()?;
        follower.state.finish()?;
        assert!(plan("b")?.is_empty());
        fs::write(&file, "class Common { long changed; }")?;
        assert_eq!(follow()?.shared, 0);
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
        install_pending(&retry.state)?;
        retry.state.finish()?;
        assert!(plan()?.is_empty());
        fs::rename(&resource, resource.with_file_name("new.xml"))?;
        let renamed = plan()?;
        assert_eq!(renamed.jars.len(), 3);
        assert!(renamed.jars.iter().all(|m| m.clean));
        Ok(())
    }

    #[test]
    fn deep_idea_project_resolves_local_dependencies_within_scope() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let web = root.join("a/b/c/d/e/f/web");
        fixture_module(&root, "lib", "")?;
        fixture_module(web.parent().unwrap(), "web", &depends_on("lib"))?;
        fs::create_dir(root.join(".idea"))?;
        fs::write(
            root.join(".idea/misc.xml"),
            r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
            <option value="$PROJECT_DIR$/a/b/c/d/e/f/web/pom.xml"/>
            <option value="$PROJECT_DIR$/lib/pom.xml"/>
        </list></option></component></project>"#,
        )?;
        let repo = root.join("empty");
        assert!(plan_dependencies(&web, &repo, Some(&root.join("a")))?.is_empty());
        let plan = plan_dependencies(&web, &repo, Some(&root))?;
        assert_eq!(plan.jars[0].dir, root.join("lib"));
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
        let b0 = Arc::clone(&nodes[&root.join("bom-0")]);
        let deep_env = resolver.effective_env(&b0, 0);
        assert!(
            deep_env
                .managed(&("g".into(), "target-lib".into(), "jar".into(), String::new()))
                .is_none()
        );

        // 2. 随后从浅层直接查询 bom-MAX_BOM_DEPTH：必须能完整解析出 leaf-bom 中的 target-lib 版本！
        let shallow_node = Arc::clone(&nodes[&root.join(format!("bom-{MAX_BOM_DEPTH}"))]);
        let shallow_env = resolver.effective_env(&shallow_node, 0);
        assert_eq!(
            shallow_env
                .managed(&("g".into(), "target-lib".into(), "jar".into(), String::new()))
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

    #[test]
    fn stable_hasher_matches_siphash_2_4_vector_and_is_deterministic() {
        // RFC / SipHash-2-4 官方 15 字节标准测试向量
        let mut h = StableHasher::with_keys(0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908);
        let input: Vec<u8> = (0u8..15).collect();
        h.write(&input);
        assert_eq!(h.finish(), 0xa129_ca61_49be_45e5);
        // 分片写入与整块写入结果必须一致
        let mut chunked = StableHasher::with_keys(0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908);
        chunked.write(&input[..3]);
        chunked.write(&input[3..9]);
        chunked.write(&input[9..]);
        assert_eq!(chunked.finish(), 0xa129_ca61_49be_45e5);
        assert_eq!(
            fingerprint("org/example/demo/1.0/demo-1.0.jar"),
            fingerprint("org/example/demo/1.0/demo-1.0.jar")
        );
    }

    #[test]
    fn broken_coord_handles_extra_closing_tag_without_underflow() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stray_lead = tmp.path().join("lead.xml");
        fs::write(&stray_lead, "</stray><project/>")?;
        assert_eq!(broken_coord(&stray_lead), None);

        let stray_tail = tmp.path().join("tail.xml");
        fs::write(
            &stray_tail,
            "<project><groupId>g</groupId><artifactId>a</artifactId><version>1</version></project></stray>",
        )?;
        assert_eq!(
            broken_coord(&stray_tail),
            Some(("g".into(), "a".into(), "1".into()))
        );
        Ok(())
    }

    #[test]
    fn collect_sources_resolves_basedir_properties_and_detects_unowned_old_mtime_edits()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("m2");
        let web = root.join("web");
        let core = root.join("core");
        fs::create_dir_all(&web)?;
        fs::create_dir_all(core.join("custom-src"))?;
        fs::create_dir_all(core.join("extra-res"))?;
        fs::write(
            core.join("pom.xml"),
            r#"<project>
                <groupId>g</groupId><artifactId>core</artifactId><version>1.0</version>
                <properties><extra.res>extra-res</extra.res></properties>
                <build>
                    <sourceDirectory>${project.basedir}/custom-src</sourceDirectory>
                    <resources><resource><directory>${basedir}/${extra.res}</directory></resource></resources>
                </build>
            </project>"#,
        )?;
        fs::write(
            web.join("pom.xml"),
            r#"<project>
                <groupId>g</groupId><artifactId>web</artifactId><version>1.0</version>
                <dependencies><dependency><groupId>g</groupId><artifactId>core</artifactId><version>1.0</version></dependency></dependencies>
            </project>"#,
        )?;
        let src_file = core.join("custom-src/A.java");
        let res_file = core.join("extra-res/a.xml");
        let old_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let newer_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_001_000);
        fs::write(&src_file, "class A {}")?;
        fs::write(&res_file, "<a/>")?;
        fs::File::options()
            .write(true)
            .open(&src_file)?
            .set_modified(old_time)?;
        fs::File::options()
            .write(true)
            .open(&res_file)?
            .set_modified(old_time)?;

        // 预先在仓库放置无来源记录的旧 JAR（模拟外部 mvn install），且时间戳晚于源码
        let rdir = repo.join("g/core/1.0");
        fs::create_dir_all(&rdir)?;
        let repo_jar = rdir.join("core-1.0.jar");
        let repo_pom = rdir.join("core-1.0.pom");
        fs::write(&repo_jar, b"jar")?;
        fs::write(&repo_pom, fs::read(core.join("pom.xml"))?)?;
        fs::File::options()
            .write(true)
            .open(&repo_jar)?
            .set_modified(newer_time)?;

        // 首次热启动建立基线（零构建）
        let mut first = plan_dependencies(&web, &repo, None)?;
        assert!(first.is_empty());
        first.state.begin()?;
        first.state.finish()?;

        // 模拟 git checkout：修改 custom-src 文件，且修改后时间戳仍早于 repo_jar
        fs::write(&src_file, "class A { int x = 1; }")?;
        fs::File::options()
            .write(true)
            .open(&src_file)?
            .set_modified(old_time + std::time::Duration::from_secs(10))?;
        let second = plan_dependencies(&web, &repo, None)?;
        assert_eq!(second.jars.len(), 1);
        assert_eq!(second.jars[0].artifact_id, "core");
        assert!(
            second.jars[0].clean,
            "旧时间戳源码变更必须安排 clean，防止 maven-compiler 跳过重编"
        );

        // 同样验证 ${basedir}/${extra.res} 资源目录旧时间戳变更可识别并触发 clean
        fs::write(&src_file, "class A {}")?;
        fs::File::options()
            .write(true)
            .open(&src_file)?
            .set_modified(old_time)?;
        fs::write(&res_file, "<a v='2'/>")?;
        fs::File::options()
            .write(true)
            .open(&res_file)?
            .set_modified(old_time + std::time::Duration::from_secs(20))?;
        let third = plan_dependencies(&web, &repo, None)?;
        assert_eq!(third.jars.len(), 1);
        assert_eq!(third.jars[0].artifact_id, "core");
        assert!(
            third.jars[0].clean,
            "旧时间戳资源变更必须安排 clean，防止 maven-resources 跳过覆写"
        );

        // ${project.basedir}/. 指向模块根目录时不得误将 src/test 纳入源码扫描
        let raw_bytes = fs::read(core.join("pom.xml"))?;
        let pom = parse_pom(&raw_bytes)?;
        let node = PomNode {
            dir: core.clone(),
            raw_bytes,
            pom,
            eff_group: None,
            eff_version: None,
        };
        assert!(resolve_custom_source_dir(&node, "${project.basedir}/.").is_none());
        assert!(resolve_custom_source_dir(&node, "${project.basedir}extra").is_none());
        Ok(())
    }

    #[test]
    #[ignore = "需要本机 javac 和 jar"]
    fn java8_lambda_and_anonymous_class_body_change_reuses_downstream() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        let repo = root.join("repo");
        let web = root.join("web");
        let src = root.join("common/src/main/java");
        fs::create_dir_all(&src)?;
        let java = src.join("LambdaApi.java");
        let write_src = |val: &str, extra_lambda: bool| -> Result<()> {
            let extra = if extra_lambda {
                "java.util.function.Supplier<Integer> s2 = () -> 42; s2.get();"
            } else {
                ""
            };
            fs::write(
                &java,
                format!(
                    r#"public class LambdaApi {{
                        public String run() {{
                            java.util.function.Supplier<String> s = () -> "{val}";
                            Runnable r = new Runnable() {{
                                public void run() {{
                                    String x = "{val}";
                                    if (x.isEmpty()) throw new RuntimeException();
                                }}
                            }};
                            r.run();
                            {extra}
                            return s.get();
                        }}
                    }}"#
                ),
            )?;
            Ok(())
        };
        let compile_jar = || -> Result<()> {
            let classes = root.join("common/classes");
            if classes.exists() {
                fs::remove_dir_all(&classes)?;
            }
            fs::create_dir_all(&classes)?;
            assert!(
                std::process::Command::new("javac")
                    .args(["-proc:none", "-d"])
                    .arg(&classes)
                    .arg(&java)
                    .status()?
                    .success()
            );
            assert!(
                std::process::Command::new("jar")
                    .arg("cf")
                    .arg(repo.join("g/common/1/common-1.jar"))
                    .arg("-C")
                    .arg(&classes)
                    .arg(".")
                    .status()?
                    .success()
            );
            Ok(())
        };
        write_src("v1", false)?;
        fixture_module(&root, "common", "")?;
        compile_jar()?;
        fixture_module(&root, "service", &depends_on("common"))?;
        fixture_module(&root, "web", &depends_on("service"))?;

        let plan = || plan_dependencies(&web, &repo, Some(&root));
        let mut base = plan()?.state;
        base.begin()?;
        base.finish()?;

        // 1. 仅修改 Lambda 和匿名内部类方法体：真实 javac 字节码含 BootstrapMethods + EnclosingMethod，必须复用下游 service
        std::thread::sleep(Duration::from_millis(20));
        write_src("v2", false)?;
        let mut body_edit = plan()?;
        assert_eq!(body_edit.jars.len(), 2);
        body_edit.state.begin()?;
        compile_jar()?;
        assert_eq!(
            body_edit.state.reuse_after_first_install(),
            1,
            "真实 javac 编译的 Java 8 Lambda + 匿名内部类仅改方法体时必须复用下游"
        );
        body_edit.state.finish()?;

        // 2. 新增一个 Lambda（改变合成 lambda$ 方法表）：必须保守拒绝复用，重建下游
        std::thread::sleep(Duration::from_millis(20));
        write_src("v3", true)?;
        let mut added_lambda = plan()?;
        assert_eq!(added_lambda.jars.len(), 2);
        added_lambda.state.begin()?;
        compile_jar()?;
        assert_eq!(added_lambda.state.reuse_after_first_install(), 0);
        install_pending(&added_lambda.state)?;
        added_lambda.state.finish()?;
        Ok(())
    }
}
