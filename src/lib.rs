pub mod path;
mod reactor;
pub mod toolchain;
pub use path::{atomic_write, canonicalize_clean, user_home};
use quick_xml::{Reader, events::Event};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// 最大目录探测深度（root 为 0，一级项目为 1，最多支持到 4 层嵌套项目目录）。
const MAX_SCAN_DEPTH: usize = 4;

fn is_pruned_dir(name: &str, depth: usize) -> bool {
    let always = matches!(
        name,
        ".git"
            | ".svn"
            | ".hg"
            | ".idea"
            | ".run"
            | "target"
            | "node_modules"
            | "out"
            | ".gradle"
            | ".mvn"
            | ".m2"
            | ".vscode"
            | ".settings"
            | ".metadata"
            | "__pycache__"
            | "WEB-INF"
            | "META-INF"
            | "WebContent"
            | "webapp"
            | "classes"
            | "coverage"
            | "vendor"
    );
    if always {
        return true;
    }
    // 通用名称（如 temp/packages/public）仅在项目内部（depth >= 1）剪枝，避免误跳过根目录下的一级分组目录。
    depth >= 1
        && matches!(
            name,
            "src"
                | "resources"
                | "static"
                | "public"
                | "assets"
                | "build"
                | "dist"
                | "bin"
                | "obj"
                | "lib"
                | "libs"
                | "log"
                | "logs"
                | "tmp"
                | "temp"
                | "cache"
                | "packages"
        )
}

fn configurations(input: impl BufRead) -> Result<Vec<String>> {
    let mut xml = Reader::from_reader(input);
    xml.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut paths = Vec::new();
    let (mut maven, mut goals, mut run) = (false, false, false);
    let mut dir = String::new();
    let mut depth = 0;
    loop {
        let event = xml.read_event_into(&mut buf)?;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::Eof if depth != 0 => return Err("XML 未闭合".into()),
            _ => (),
        }
        match event {
            Event::Start(e) => {
                let attr = |key: &str| -> Result<String> {
                    Ok(match e.try_get_attribute(key)? {
                        Some(a) => a
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                            .into_owned(),
                        None => String::new(),
                    })
                };
                match e.name().as_ref() {
                    "configuration" => {
                        maven = attr("type")? == "MavenRunConfiguration";
                        run = false;
                        dir.clear();
                    }
                    "option" if maven => match attr("name")?.as_str() {
                        "workingDirPath" => dir = attr("value")?,
                        "goals" => goals = true,
                        _ if goals && attr("value")? == "tomcat7:run" => run = true,
                        _ => (),
                    },
                    _ => (),
                }
            }
            Event::End(e) if e.name().as_ref() == "list" => goals = false,
            Event::End(e) if e.name().as_ref() == "configuration" => {
                if maven && run && !dir.is_empty() {
                    paths.push(std::mem::take(&mut dir));
                }
                maven = false;
                goals = false;
            }
            Event::Eof => break,
            _ => (),
        }
        buf.clear();
    }
    Ok(paths)
}

pub fn scan(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let (paths, warnings) = discover(root);
    for warning in warnings {
        eprintln!(
            "{}：{} {}",
            warning.kind,
            warning.path.display(),
            warning.detail
        );
    }
    Ok(paths)
}
pub struct Diagnostic {
    pub path: PathBuf,
    pub kind: &'static str,
    pub detail: String,
}
impl Diagnostic {
    pub fn new(path: impl Into<PathBuf>, kind: &'static str, detail: impl ToString) -> Self {
        Self {
            path: path.into(),
            kind,
            detail: detail.to_string(),
        }
    }
}
pub fn discover(root: &Path) -> (BTreeSet<PathBuf>, Vec<Diagnostic>) {
    discover_visible(root, |_| true)
}
pub fn discover_visible(
    root: &Path,
    visible: impl Fn(&Path) -> bool + Sync,
) -> (BTreeSet<PathBuf>, Vec<Diagnostic>) {
    discover_visible_with_cancel(root, visible, || false)
}

fn read_config_file(
    xml_path: &Path,
    project: &Path,
    root: &Path,
    visible: &(impl Fn(&Path) -> bool + Sync),
    paths: &mut BTreeSet<PathBuf>,
    warnings: &mut Vec<Diagnostic>,
) {
    let dirs = match File::open(xml_path)
        .map_err(Into::into)
        .and_then(|file| configurations(BufReader::with_capacity(64 * 1024, file)))
    {
        Ok(d) => d,
        Err(e) => {
            warnings.push(Diagnostic::new(xml_path, "IDEA 配置读取失败", e));
            return;
        }
    };
    let project_str = project.to_string_lossy();
    for dir in dirs {
        let path = project.join(dir.replace("$PROJECT_DIR$", &project_str));
        match canonicalize_clean(&path) {
            Ok(dir) if !visible(&dir) => continue,
            Ok(dir) if !dir.starts_with(root) => warnings.push(Diagnostic::new(
                dir,
                "跳过工作区外目录",
                "如需使用，请手动添加该模块",
            )),
            Ok(dir) if dir.join("pom.xml").is_file() => {
                paths.insert(dir);
            }
            Ok(dir) => warnings.push(Diagnostic::new(
                dir,
                "缺少 POM",
                "请检查 IDEA 工作目录下是否有 pom.xml",
            )),
            Err(e) if visible(&path) => {
                warnings.push(Diagnostic::new(path, "工作目录不可用", e));
            }
            Err(_) => (),
        }
    }
}

fn inspect_config_dir(
    dir: &Path,
    project: &Path,
    root: &Path,
    visible: &(impl Fn(&Path) -> bool + Sync),
    paths: &mut BTreeSet<PathBuf>,
    warnings: &mut Vec<Diagnostic>,
    is_cancelled: &(impl Fn() -> bool + Sync),
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if visible(dir) {
                warnings.push(Diagnostic::new(dir, "目录读取失败", e));
            }
            return;
        }
    };
    for item in entries {
        if is_cancelled() {
            return;
        }
        let entry = match item {
            Ok(e) => e,
            Err(e) => {
                if visible(dir) {
                    warnings.push(Diagnostic::new(dir, "目录读取失败", e));
                }
                continue;
            }
        };
        let p = entry.path();
        if entry.file_type().is_ok_and(|ft| ft.is_file())
            && p.extension().is_some_and(|s| s == "xml")
        {
            read_config_file(&p, project, root, visible, paths, warnings);
        }
    }
}

fn inspect_project_dir(
    project: &Path,
    root: &Path,
    visible: &(impl Fn(&Path) -> bool + Sync),
    paths: &mut BTreeSet<PathBuf>,
    warnings: &mut Vec<Diagnostic>,
    is_cancelled: &(impl Fn() -> bool + Sync),
) {
    if is_cancelled() {
        return;
    }
    let idea_dir = project.join(".idea");
    if idea_dir.is_dir() {
        let workspace = idea_dir.join("workspace.xml");
        if workspace.is_file() {
            read_config_file(&workspace, project, root, visible, paths, warnings);
        }
        if is_cancelled() {
            return;
        }
        let run_configs = idea_dir.join("runConfigurations");
        if run_configs.is_dir() {
            inspect_config_dir(
                &run_configs,
                project,
                root,
                visible,
                paths,
                warnings,
                is_cancelled,
            );
        }
    }
    if is_cancelled() {
        return;
    }
    let dot_run = project.join(".run");
    if dot_run.is_dir() {
        inspect_config_dir(
            &dot_run,
            project,
            root,
            visible,
            paths,
            warnings,
            is_cancelled,
        );
    }
}

fn child_dirs(
    dir: &Path,
    depth: usize,
    visible: &(impl Fn(&Path) -> bool + Sync),
    warnings: &mut Vec<Diagnostic>,
    is_cancelled: &(impl Fn() -> bool + Sync),
) -> Vec<PathBuf> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if visible(dir) {
                warnings.push(Diagnostic::new(dir, "目录读取失败", e));
            }
            return Vec::new();
        }
    };
    let mut subdirs = Vec::new();
    for item in entries {
        if is_cancelled() {
            return Vec::new();
        }
        let entry = match item {
            Ok(e) => e,
            Err(e) => {
                if visible(dir) {
                    warnings.push(Diagnostic::new(dir, "目录读取失败", e));
                }
                continue;
            }
        };
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| is_pruned_dir(name, depth))
        {
            continue;
        }
        let child = entry.path();
        if depth == 0 && !visible(&child) {
            continue;
        }
        subdirs.push(child);
    }
    subdirs
}

fn scan_subtree(
    dir: &Path,
    depth: usize,
    root: &Path,
    visible: &(impl Fn(&Path) -> bool + Sync),
    paths: &mut BTreeSet<PathBuf>,
    warnings: &mut Vec<Diagnostic>,
    is_cancelled: &(impl Fn() -> bool + Sync),
) {
    if is_cancelled() {
        return;
    }
    inspect_project_dir(dir, root, visible, paths, warnings, is_cancelled);
    if depth >= MAX_SCAN_DEPTH || is_cancelled() {
        return;
    }
    for child in child_dirs(dir, depth, visible, warnings, is_cancelled) {
        if is_cancelled() {
            return;
        }
        scan_subtree(
            &child,
            depth + 1,
            root,
            visible,
            paths,
            warnings,
            is_cancelled,
        );
    }
}

pub fn discover_visible_with_cancel(
    root: &Path,
    visible: impl Fn(&Path) -> bool + Sync,
    is_cancelled: impl Fn() -> bool + Sync,
) -> (BTreeSet<PathBuf>, Vec<Diagnostic>) {
    let mut paths = BTreeSet::new();
    let mut warnings = Vec::new();
    if is_cancelled() {
        return (paths, warnings);
    }
    inspect_project_dir(
        root,
        root,
        &visible,
        &mut paths,
        &mut warnings,
        &is_cancelled,
    );
    if is_cancelled() {
        return (paths, warnings);
    }
    let subdirs = child_dirs(root, 0, &visible, &mut warnings, &is_cancelled);
    if subdirs.len() <= 1 {
        for child in subdirs {
            scan_subtree(
                &child,
                1,
                root,
                &visible,
                &mut paths,
                &mut warnings,
                &is_cancelled,
            );
        }
        return (paths, warnings);
    }
    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
        .min(subdirs.len());
    let next = AtomicUsize::new(0);
    let results: Vec<(BTreeSet<PathBuf>, Vec<Diagnostic>)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let subdirs = &subdirs;
            let next = &next;
            let visible = &visible;
            let is_cancelled = &is_cancelled;
            handles.push(scope.spawn(move || {
                let mut local_paths = BTreeSet::new();
                let mut local_warnings = Vec::new();
                while !is_cancelled() {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(child) = subdirs.get(idx) else {
                        break;
                    };
                    scan_subtree(
                        child,
                        1,
                        root,
                        visible,
                        &mut local_paths,
                        &mut local_warnings,
                        is_cancelled,
                    );
                }
                (local_paths, local_warnings)
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    for (local_paths, local_warnings) in results {
        paths.extend(local_paths);
        warnings.extend(local_warnings);
    }
    (paths, warnings)
}
pub fn desktop_root() -> Result<PathBuf> {
    let path = home()?.join("epoint_project_jy");
    Ok(canonicalize_clean(&path).unwrap_or(path))
}
pub(crate) fn home() -> Result<PathBuf> {
    Ok(user_home()?.join("work"))
}
pub fn root() -> Result<PathBuf> {
    Ok(canonicalize_clean(&home()?.join("epoint_project_jy"))?)
}
pub struct LaunchStep {
    pub label: String,
    pub command: Command,
}

pub use reactor::BuildState;

pub struct LaunchPlan {
    aggregates: Vec<(PathBuf, String)>,
    pub state: BuildState,
    pub prep: Vec<LaunchStep>,
    pub serve: Command,
    pub summary: Vec<String>,
}

impl LaunchPlan {
    /// 重启已运行服务时先占用构建锁，避免发现其他进程持锁时服务已经停止。
    pub fn reserve_build(&mut self) -> Result<()> {
        self.state.reserve()
    }

    /// 旧进程停止后才允许发布新计划，预检只生成内存中的 XML。
    pub fn prepare(&mut self) -> Result<()> {
        self.state.begin()?;
        for (path, xml) in &self.aggregates {
            atomic_write(path, xml.as_bytes())?;
        }
        if self.prep.is_empty() {
            std::mem::take(&mut self.state).finish()?;
        }
        Ok(())
    }
}

fn format_pending_list(items: &[reactor::PendingModule]) -> String {
    const LIMIT: usize = 8;
    let shown: Vec<String> = items
        .iter()
        .take(LIMIT)
        .map(|item| {
            let tag = match item.reason {
                reactor::BuildReason::Missing => "缺失",
                reactor::BuildReason::Outdated => "已更新",
            };
            format!("{}（{tag}）", item.artifact_id)
        })
        .collect();
    if items.len() > LIMIT {
        format!("{} 等 {} 个", shown.join("、"), items.len())
    } else {
        shown.join("、")
    }
}

pub fn project_scope_under(base: &Path, path: &Path) -> Option<PathBuf> {
    let relative = path.strip_prefix(base).ok()?;
    if relative.iter().count() <= 1 || base.join("pom.xml").is_file() {
        return Some(base.to_path_buf());
    }
    Some(base.join(relative.iter().next()?))
}

pub fn command_plan(path: &Path) -> Result<LaunchPlan> {
    let root = root()?;
    let path = canonicalize_clean(path)?;
    if !path.starts_with(&root) || !path.join("pom.xml").is_file() {
        return Err("请选择工作目录内的 Maven 模块".into());
    }
    if let Some(port) = module_port(&path)? {
        std::net::TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("端口 {port} 不可用：{e}"))?;
    }
    module_plan_with_options(
        &path,
        &toolchain::Toolchain::default(),
        true,
        None,
        project_scope_under(&root, &path).as_deref(),
    )
}

fn partition_batchable(
    web: &Path,
    items: &[reactor::PendingModule],
    collapse_single: bool,
) -> (Vec<reactor::PendingModule>, Vec<reactor::PendingModule>) {
    let (mut batchable, mut single): (Vec<_>, Vec<_>) = items
        .iter()
        .cloned()
        .partition(|item| item.can_batch && reactor::can_aggregate_dir(web, &item.dir));

    // 同批存在相同 (groupId, artifactId) 的多版本模块时，无法在同一个 Reactor 中共存，降级拆步单装。
    let mut ga_counts = std::collections::HashMap::<(&str, &str), usize>::new();
    for item in &batchable {
        *ga_counts
            .entry((item.group_id.as_str(), item.artifact_id.as_str()))
            .or_insert(0) += 1;
    }
    let dup_ga: BTreeSet<(String, String)> = ga_counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|((g, a), _)| (g.to_string(), a.to_string()))
        .collect();
    if !dup_ga.is_empty() {
        let mut unique_batch = Vec::with_capacity(batchable.len());
        for item in batchable {
            if dup_ga.contains(&(item.group_id.clone(), item.artifact_id.clone())) {
                single.push(item);
            } else {
                unique_batch.push(item);
            }
        }
        batchable = unique_batch;
    }
    if collapse_single && batchable.len() == 1 {
        single.append(&mut batchable);
    }
    (batchable, single)
}

// 只安装实际模块，避免将临时聚合 POM 一并写入本地仓库。
fn module_selector(items: &[reactor::PendingModule]) -> String {
    items
        .iter()
        .map(|m| format!("{}:{}", m.group_id, m.artifact_id))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn module_plan_with_options(
    path: &Path,
    tools: &toolchain::Toolchain,
    build_deps: bool,
    local_repo_override: Option<&Path>,
    scope_root: Option<&Path>,
) -> Result<LaunchPlan> {
    if canonicalize_clean(path)? != path || !path.join("pom.xml").is_file() {
        return Err("模块路径已变化，请重新添加".into());
    }
    let mut serve = tools.command()?;
    serve.current_dir(path);
    serve.arg("tomcat7:run");

    if !build_deps {
        return Ok(LaunchPlan {
            aggregates: Vec::new(),
            state: BuildState::default(),
            prep: Vec::new(),
            serve,
            summary: Vec::new(),
        });
    }

    let local_repo = match local_repo_override {
        Some(repo) => repo.to_path_buf(),
        None => tools.local_repository()?,
    };
    let deps = reactor::plan_dependencies(path, &local_repo, scope_root)?;
    if deps.is_empty() {
        return Ok(LaunchPlan {
            aggregates: Vec::new(),
            state: deps.state,
            prep: Vec::new(),
            serve,
            summary: Vec::new(),
        });
    }

    let mut aggregates = Vec::new();
    let mut prep = Vec::new();
    let mut summary = Vec::new();

    if !deps.pom_layers.is_empty() {
        let all_poms = deps.all_poms();
        summary.push(format!(
            "[QuickLauncher] 待安装本地父 POM / BOM（{} 个）：{}",
            deps.pom_count(),
            format_pending_list(&all_poms)
        ));
        for (layer_idx, layer) in deps.pom_layers.iter().enumerate() {
            let (batchable, single) = partition_batchable(path, layer, true);
            if batchable.len() > 1 {
                let agg_name = format!("quicklauncher-poms-{layer_idx}.xml");
                let agg_id = format!("quicklauncher-poms-{layer_idx}");
                let (agg, xml) = reactor::render_aggregator(path, &agg_name, &agg_id, &batchable)?;
                aggregates.push((agg.clone(), xml));
                let mut cmd = tools.command()?;
                cmd.current_dir(path)
                    .arg("-f")
                    .arg(agg)
                    .arg("-pl")
                    .arg(module_selector(&batchable))
                    .arg("install");
                prep.push(LaunchStep {
                    label: format!("批量安装 {} 个父 POM / BOM", batchable.len()),
                    command: cmd,
                });
            }
            for item in single {
                let mut cmd = tools.command()?;
                cmd.current_dir(&item.dir)
                    .arg("-f")
                    .arg(item.dir.join("pom.xml"))
                    .args(["-N", "install"]);
                prep.push(LaunchStep {
                    label: format!("安装父 POM {}", item.artifact_id),
                    command: cmd,
                });
            }
        }
    }

    if !deps.jars.is_empty() {
        summary.push(format!(
            "[QuickLauncher] 待构建本地子模块（{} 个）：{}",
            deps.jars.len(),
            format_pending_list(&deps.jars)
        ));
        // 拆步时仅合并拓扑序中相邻的可聚合模块，避免先安装下游。
        let (_, single) = partition_batchable(path, &deps.jars, false);
        let singles: BTreeSet<_> = single.iter().map(|m| &m.dir).collect();
        let batches = deps.jars.chunk_by(|a, b| {
            a.clean == b.clean && !singles.contains(&a.dir) && !singles.contains(&b.dir)
        });
        for (index, batch) in batches.enumerate() {
            let item = &batch[0];
            if singles.contains(&item.dir) {
                let mut cmd = tools.command()?;
                cmd.current_dir(&item.dir)
                    .arg("-f")
                    .arg(item.dir.join("pom.xml"))
                    .arg("-N")
                    .args(item.clean.then_some("clean"))
                    .args(["install", "-Dmaven.test.skip=true"]);
                prep.push(LaunchStep {
                    label: format!("构建安装本地子模块 {}", item.artifact_id),
                    command: cmd,
                });
                continue;
            }
            let name = if index == 0 {
                "quicklauncher-deps".to_string()
            } else {
                format!("quicklauncher-deps-{index}")
            };
            let (agg, xml) =
                reactor::render_aggregator(path, &format!("{name}.xml"), &name, batch)?;
            aggregates.push((agg.clone(), xml));
            let mut cmd = tools.command()?;
            cmd.current_dir(path)
                .arg("-f")
                .arg(agg)
                .arg("-pl")
                .arg(module_selector(batch))
                .args(item.clean.then_some("clean"))
                .args(["install", "-Dmaven.test.skip=true"]);
            prep.push(LaunchStep {
                label: format!("构建安装 {} 个本地子模块", batch.len()),
                command: cmd,
            });
        }
    }

    Ok(LaunchPlan {
        aggregates,
        state: deps.state,
        prep,
        serve,
        summary,
    })
}
#[test]
fn only_maven_tomcat_goals() {
    let xml = r#"<component>
 <configuration type="MavenRunConfiguration">
 <option name="goals"><list><option value="compile"/><option value="tomcat7:run"/></list></option>
 <option name="workingDirPath" value="$PROJECT_DIR$/河北&amp;测试/TPFrame"/></configuration>
 <configuration type="MavenRunConfiguration"><option name="workingDirPath" value="other"/><option name="goals"><list><option value="install"/></list></option></configuration>
 </component>"#;
    assert_eq!(
        configurations(xml.as_bytes()).unwrap(),
        ["$PROJECT_DIR$/河北&测试/TPFrame"]
    );
}

pub use reactor::{module_port, validate_module};
#[test]
fn partial_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let root = canonicalize_clean(tmp.path()).unwrap();
    fs::create_dir(root.join(".run")).unwrap();
    fs::write(root.join("pom.xml"), "<project/>").unwrap();
    fs::write(root.join(".run/bad.xml"), "<a></b>").unwrap();
    fs::write(root.join(".run/good.xml"),r#"<configuration type="MavenRunConfiguration"><option name="workingDirPath" value="$PROJECT_DIR$"/><option name="goals"><option value="tomcat7:run"/></option></configuration>"#).unwrap();
    let (paths, warnings) = discover(&root);
    assert!(paths.contains(&root));
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].path.ends_with("bad.xml"));
}

#[test]
fn prunes_source_dirs_and_scans_parallel() {
    let tmp = tempfile::tempdir().unwrap();
    let root = canonicalize_clean(tmp.path()).unwrap();
    // 根目录下的 temp/packages 分组目录不应被误剪枝。
    for name in ["alpha", "beta", "temp", "packages"] {
        let project = root.join(name);
        let web = project.join("web");
        fs::create_dir_all(project.join(".idea/runConfigurations")).unwrap();
        fs::create_dir_all(project.join(".idea/libraries")).unwrap();
        fs::create_dir_all(web.join("src/main/java/.run")).unwrap();
        fs::create_dir_all(project.join("temp/.run")).unwrap();
        fs::write(
            web.join("pom.xml"),
            "<project><artifactId>web</artifactId></project>",
        )
        .unwrap();
        fs::write(
            project.join(".idea/runConfigurations/app.xml"),
            r#"<configuration type="MavenRunConfiguration"><option name="workingDirPath" value="$PROJECT_DIR$/web"/><option name="goals"><option value="tomcat7:run"/></option></configuration>"#,
        )
        .unwrap();
        // 这些项目内部目录下的损坏 XML 必须被剪枝跳过，不应产生任何诊断。
        fs::write(project.join(".idea/libraries/bad.xml"), "<broken>").unwrap();
        fs::write(web.join("src/main/java/.run/bad.xml"), "<broken>").unwrap();
        fs::write(project.join("temp/.run/bad.xml"), "<broken>").unwrap();
    }
    let (paths, warnings) = discover(&root);
    assert_eq!(paths.len(), 4);
    assert!(warnings.is_empty());

    let (empty_paths, empty_warnings) = discover_visible_with_cancel(&root, |_| true, || true);
    assert!(empty_paths.is_empty());
    assert!(empty_warnings.is_empty());
}

#[test]
fn module_plan_batches_safe_poms_and_falls_back_on_nested_or_duplicate_ga() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let repo = root.join("m2");
    let tools_dir = root.join("tools");
    let bin = tools_dir.join("bin");
    fs::create_dir_all(&bin)?;
    #[cfg(unix)]
    {
        for exe in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", bin.join(exe))?;
        }
    }
    #[cfg(windows)]
    {
        for exe in ["java.exe", "javac.exe", "mvn.cmd"] {
            fs::write(bin.join(exe), b"")?;
        }
    }
    let tools = toolchain::Toolchain {
        jdk: Some(tools_dir.clone()),
        maven: Some(tools_dir),
    };

    let proj = root.join("proj");
    let web = proj.join("web");
    let bom_a = proj.join("bom-a");
    let bom_b = proj.join("bom-b");
    let nested_bom = proj.join("nested-bom");
    let nested_sub = nested_bom.join("sub-agg");
    let dup_v1 = proj.join("dup-v1");
    let dup_v2 = proj.join("dup-v2");
    for d in [
        proj.join(".idea"),
        web.clone(),
        bom_a.clone(),
        bom_b.clone(),
        nested_sub.clone(),
        dup_v1.clone(),
        dup_v2.clone(),
    ] {
        fs::create_dir_all(d)?;
    }

    fs::write(
        proj.join(".idea/misc.xml"),
        r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
            <option value="$PROJECT_DIR$/web/pom.xml"/>
            <option value="$PROJECT_DIR$/bom-a/pom.xml"/>
            <option value="$PROJECT_DIR$/bom-b/pom.xml"/>
            <option value="$PROJECT_DIR$/nested-bom/pom.xml"/>
            <option value="$PROJECT_DIR$/dup-v1/pom.xml"/>
            <option value="$PROJECT_DIR$/dup-v2/pom.xml"/>
        </list></option></component></project>"#,
    )?;
    fs::write(
        bom_a.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>bom-a</artifactId><version>1</version><packaging>pom</packaging></project>",
    )?;
    fs::write(
        bom_b.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>bom-b</artifactId><version>1</version><packaging>pom</packaging></project>",
    )?;
    // nested-bom 含嵌套聚合子模块 sub-agg，必须回退单装 -N install。
    fs::write(
        nested_bom.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>nested-bom</artifactId><version>1</version><packaging>pom</packaging><modules><module>sub-agg</module></modules></project>",
    )?;
    fs::write(
        nested_sub.join("pom.xml"),
        "<project><parent><groupId>g</groupId><artifactId>nested-bom</artifactId><version>1</version></parent><artifactId>sub-agg</artifactId><packaging>pom</packaging><modules><module>leaf</module></modules></project>",
    )?;
    // dup-v1 / dup-v2 同 (g, dup-bom) 不同版本，必须降级单装 -N install。
    fs::write(
        dup_v1.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>dup-bom</artifactId><version>1</version><packaging>pom</packaging></project>",
    )?;
    fs::write(
        dup_v2.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>dup-bom</artifactId><version>2</version><packaging>pom</packaging></project>",
    )?;
    fs::write(
        web.join("pom.xml"),
        r#"<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><packaging>war</packaging>
            <dependencyManagement><dependencies>
                <dependency><groupId>g</groupId><artifactId>bom-a</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                <dependency><groupId>g</groupId><artifactId>bom-b</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                <dependency><groupId>g</groupId><artifactId>nested-bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                <dependency><groupId>g</groupId><artifactId>dup-bom</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                <dependency><groupId>g</groupId><artifactId>dup-bom</artifactId><version>2</version><type>pom</type><scope>import</scope></dependency>
            </dependencies></dependencyManagement>
        </project>"#,
    )?;

    let plan = module_plan_with_options(&web, &tools, true, Some(&repo), None)?;
    // 预期：bom-a + bom-b 合并 1 步批量 -pl；nested-bom + dup-v1 + dup-v2 各自独立 1 步 -N install，共 4 步。
    assert_eq!(plan.prep.len(), 4);
    let batch_args: Vec<String> = plan.prep[0]
        .command
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(batch_args.iter().any(|a| a == "-pl"));
    assert!(batch_args.iter().any(|a| a == "g:bom-a,g:bom-b"));
    for step in &plan.prep[1..] {
        let args: Vec<String> = step
            .command
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "-N"));
        assert!(args.iter().any(|a| a == "install"));
    }
    Ok(())
}

#[test]
fn module_plan_splits_duplicate_ga_jars_skips_test_compile_and_singles_aggregator_poms()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let repo = root.join("m2");
    let tools_dir = root.join("tools");
    let bin = tools_dir.join("bin");
    fs::create_dir_all(&bin)?;
    #[cfg(unix)]
    {
        for exe in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", bin.join(exe))?;
        }
    }
    #[cfg(windows)]
    {
        for exe in ["java.exe", "javac.exe", "mvn.cmd"] {
            fs::write(bin.join(exe), b"")?;
        }
    }
    let tools = toolchain::Toolchain {
        jdk: Some(tools_dir.clone()),
        maven: Some(tools_dir),
    };

    let proj = root.join("proj");
    let web = proj.join("web");
    let agg_a = proj.join("agg-a");
    let agg_b = proj.join("agg-b");
    let dup_jar_v1 = proj.join("dup-jar-v1");
    let dup_jar_v2 = proj.join("dup-jar-v2");
    let ok_jar = proj.join("ok-jar");
    for d in [
        proj.join(".idea"),
        web.clone(),
        agg_a.join("sub"),
        agg_b.join("sub"),
        dup_jar_v1.clone(),
        dup_jar_v2.clone(),
        ok_jar.clone(),
    ] {
        fs::create_dir_all(d)?;
    }

    fs::write(
        proj.join(".idea/misc.xml"),
        r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
            <option value="$PROJECT_DIR$/web/pom.xml"/>
            <option value="$PROJECT_DIR$/agg-a/pom.xml"/>
            <option value="$PROJECT_DIR$/agg-b/pom.xml"/>
            <option value="$PROJECT_DIR$/dup-jar-v1/pom.xml"/>
            <option value="$PROJECT_DIR$/dup-jar-v2/pom.xml"/>
            <option value="$PROJECT_DIR$/ok-jar/pom.xml"/>
        </list></option></component></project>"#,
    )?;
    // 两个同层父 POM 各自含同名子模块 sub，因带 <modules> 均必须回退单装 -N install。
    fs::write(
        agg_a.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>agg-a</artifactId><version>1</version><packaging>pom</packaging><modules><module>sub</module></modules></project>",
    )?;
    fs::write(
        agg_a.join("sub/pom.xml"),
        "<project><parent><groupId>g</groupId><artifactId>agg-a</artifactId><version>1</version></parent><artifactId>same-sub</artifactId></project>",
    )?;
    fs::write(
        agg_b.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>agg-b</artifactId><version>1</version><packaging>pom</packaging><modules><module>sub</module></modules></project>",
    )?;
    fs::write(
        agg_b.join("sub/pom.xml"),
        "<project><parent><groupId>g</groupId><artifactId>agg-b</artifactId><version>1</version></parent><artifactId>same-sub</artifactId></project>",
    )?;
    fs::write(
        dup_jar_v1.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>dup-jar</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>dup-jar</artifactId><version>2</version></dependency></dependencies></project>",
    )?;
    fs::write(
        dup_jar_v2.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>dup-jar</artifactId><version>2</version><dependencies><dependency><groupId>g</groupId><artifactId>ok-jar</artifactId><version>1</version></dependency></dependencies></project>",
    )?;
    fs::write(
        ok_jar.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>ok-jar</artifactId><version>1</version></project>",
    )?;
    fs::write(
        web.join("pom.xml"),
        r#"<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><packaging>war</packaging>
            <dependencyManagement><dependencies>
                <dependency><groupId>g</groupId><artifactId>agg-a</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
                <dependency><groupId>g</groupId><artifactId>agg-b</artifactId><version>1</version><type>pom</type><scope>import</scope></dependency>
            </dependencies></dependencyManagement>
            <dependencies>
                <dependency><groupId>g</groupId><artifactId>dup-jar</artifactId><version>1</version></dependency>
                <dependency><groupId>g</groupId><artifactId>dup-jar</artifactId><version>2</version></dependency>
                <dependency><groupId>g</groupId><artifactId>ok-jar</artifactId><version>1</version></dependency>
            </dependencies>
        </project>"#,
    )?;

    let aggregate = web.join("target/quicklauncher-deps.xml");
    fs::create_dir_all(web.join("target"))?;
    fs::write(&aggregate, "old pipeline")?;
    let mut plan = module_plan_with_options(&web, &tools, true, Some(&repo), Some(&proj))?;
    assert_eq!(fs::read_to_string(&aggregate)?, "old pipeline");
    plan.prepare()?;
    assert!(fs::read_to_string(&aggregate)?.contains("ok-jar"));
    let mut other = module_plan_with_options(&web, &tools, true, Some(&repo), Some(&proj))?;
    fs::write(&aggregate, "active")?;
    assert!(other.prepare().is_err());
    assert_eq!(fs::read_to_string(&aggregate)?, "active");
    // 预期：agg-a + agg-b 各自单装（2 步），先聚合安装 ok-jar，再依次单装 dup-jar v2、v1，共 5 步。
    assert_eq!(plan.prep.len(), 5);
    for step in &plan.prep[..2] {
        let args: Vec<String> = step
            .command
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "-N"));
        assert!(!args.iter().any(|a| a == "-pl"));
    }
    assert_eq!(
        plan.prep[3].command.get_current_dir(),
        Some(dup_jar_v2.as_path())
    );
    assert_eq!(
        plan.prep[4].command.get_current_dir(),
        Some(dup_jar_v1.as_path())
    );
    for step in &plan.prep[3..] {
        let args: Vec<String> = step
            .command
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "-N"));
        assert!(args.iter().any(|a| a == "clean"));
        assert!(args.iter().any(|a| a == "-Dmaven.test.skip=true"));
    }
    let agg_args: Vec<String> = plan.prep[2]
        .command
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(
        agg_args
            .iter()
            .any(|a| a.ends_with("quicklauncher-deps.xml"))
    );
    assert!(agg_args.windows(2).any(|a| a == ["-pl", "g:ok-jar"]));
    assert!(agg_args.iter().any(|a| a == "-Dmaven.test.skip=true"));
    assert!(!agg_args.iter().any(|a| a == "-DskipTests"));
    Ok(())
}
