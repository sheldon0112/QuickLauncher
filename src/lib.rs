mod abi;
pub mod path;
mod reactor;
pub mod toolchain;
pub use path::{atomic_write, canonicalize_clean, user_home};
use std::{
    collections::{BTreeSet, VecDeque},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
pub use toolchain::discover_idea_maven_settings;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// 进程级路径索引有界缓存：按路径去重、最近写入优先，并同时受条目数和字节预算限制。
pub(crate) struct BoundedCache<V> {
    entries: Mutex<VecDeque<(PathBuf, usize, V)>>,
    max_entries: usize,
    max_bytes: usize,
}

impl<V> BoundedCache<V> {
    pub(crate) const fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
            max_entries,
            max_bytes,
        }
    }

    pub(crate) fn get<T>(&self, path: &Path, map: impl FnOnce(&V) -> Option<T>) -> Option<T> {
        let entries = self.entries.lock().unwrap();
        entries
            .iter()
            .find(|(p, _, _)| p.as_os_str() == path.as_os_str())
            .and_then(|(_, _, value)| map(value))
    }

    pub(crate) fn insert(&self, path: PathBuf, size: usize, value: V) {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|(p, _, _)| p.as_os_str() != path.as_os_str());
        entries.push_front((path, size, value));
        let mut budget = self.max_bytes;
        let keep = entries
            .iter()
            .take(self.max_entries)
            .take_while(|(_, bytes, _)| {
                let Some(left) = budget.checked_sub(*bytes) else {
                    return false;
                };
                budget = left;
                true
            })
            .count();
        entries.truncate(keep);
    }
}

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
    let parsed = match toolchain::read_idea_file(xml_path) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(Diagnostic::new(xml_path, "IDEA 配置读取失败", e));
            return;
        }
    };
    let home = user_home().ok();
    for cfg in &parsed.run_configs {
        let path = toolchain::expand_idea_path(&cfg.working_dir, project, home.as_deref())
            .unwrap_or_else(|| project.join(&cfg.working_dir));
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
    let files = toolchain::idea_config_files(project, false, is_cancelled, |dir, e| {
        if visible(dir) {
            warnings.push(Diagnostic::new(dir, "目录读取失败", e));
        }
    });
    for file in files {
        if is_cancelled() {
            return;
        }
        read_config_file(&file, project, root, visible, paths, warnings);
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
    let canonical = canonicalize_clean(root).unwrap_or_else(|_| root.to_path_buf());
    let root = canonical.as_path();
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
enum StepKind {
    Ready(String, Command),
    Deferred {
        command: Command,
        batch: Vec<reactor::PendingModule>,
        parallel: bool,
    },
}

pub struct LaunchStep(StepKind);

fn jar_step(
    mut command: Command,
    batch: &[reactor::PendingModule],
    parallel: bool,
) -> (String, Command) {
    let item = &batch[0];
    let mut label = if item.can_batch {
        command.arg("-pl").arg(module_selector(batch));
        format!("构建安装 {} 个本地子模块", batch.len())
    } else {
        command.arg("-N");
        format!("构建安装本地子模块 {}", item.artifact_id)
    };
    command
        .args(item.clean.then_some("clean"))
        .args(["install", "-Dmaven.test.skip=true"]);
    if parallel && parallel_batch(batch) {
        command.args(["-T", "2"]);
        label.push_str("（2 线程）");
    }
    (label, command)
}

impl LaunchStep {
    fn ready(label: String, command: Command) -> Self {
        Self(StepKind::Ready(label, command))
    }

    fn jar(command: Command, batch: &[reactor::PendingModule], parallel: bool) -> Self {
        let (label, command) = jar_step(command, batch, parallel);
        Self::ready(label, command)
    }

    // 可能被 ABI 复用的批次保留基础命令和成员，执行前按剩余模块生成目标参数。
    pub(crate) fn deferred_jar(
        command: Command,
        batch: &[reactor::PendingModule],
        parallel: bool,
    ) -> Self {
        Self(StepKind::Deferred {
            command,
            batch: batch.to_vec(),
            parallel,
        })
    }

    #[cfg(test)]
    pub(crate) fn command(&self) -> &Command {
        match &self.0 {
            StepKind::Ready(_, command) | StepKind::Deferred { command, .. } => command,
        }
    }
}

impl BuildState {
    pub fn next_install(
        &self,
        steps: &mut impl Iterator<Item = LaunchStep>,
    ) -> Option<(String, Command)> {
        steps.find_map(|step| match step.0 {
            StepKind::Ready(label, command) => Some((label, command)),
            StepKind::Deferred {
                command,
                mut batch,
                parallel,
            } => {
                batch.retain(|m| !self.skipped.contains(&m.dir));
                (!batch.is_empty()).then(|| jar_step(command, &batch, parallel))
            }
        })
    }
}

pub use reactor::{BuildState, CompletedBuild};

pub struct LaunchPlan {
    aggregates: Vec<(PathBuf, String)>,
    pub state: BuildState,
    pub prep: Vec<LaunchStep>,
    pub serve: Command,
    pub summary: Vec<String>,
    pub jdk: PathBuf,
    pub maven: PathBuf,
    pub maven_settings: Option<PathBuf>,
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

fn partition_poms(
    web: &Path,
    items: &[reactor::PendingModule],
) -> (Vec<reactor::PendingModule>, Vec<reactor::PendingModule>) {
    let standalone = reactor::standalone_dirs(
        web,
        items
            .iter()
            .filter(|m| m.can_batch)
            .map(|m| (&m.dir, (m.group_id.clone(), m.artifact_id.clone()))),
    );
    let (mut batchable, mut single): (Vec<_>, Vec<_>) = items
        .iter()
        .cloned()
        .partition(|item| item.can_batch && !standalone.contains(&item.dir));
    if batchable.len() == 1 {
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

// 自定义 Maven 参数只在同一 Web 内建立基线。指纹中不保存配置原文。
fn maven_context(web: &Path) -> Result<Option<u64>> {
    let args = std::env::var_os("MAVEN_ARGS").filter(|v| !v.is_empty());
    let mut files = Vec::new();
    for dir in web.ancestors().map(|p| p.join(".mvn")) {
        // 仅检查可访问的真实目录，避免无权限祖先目录或同名普通文件阻断启动。
        if !dir.is_dir() {
            continue;
        }
        // 只关注实际改变 Maven 行为的三个配置文件，自动忽略 wrapper、.DS_Store 等无关条目。
        let mut dir_files = Vec::with_capacity(3);
        for name in ["maven.config", "jvm.config", "extensions.xml"] {
            let path = dir.join(name);
            if !path.try_exists()? {
                dir_files.push(None);
                continue;
            }
            let meta = path.metadata()?;
            if !meta.is_file() {
                return Err(format!("无法安全读取 Maven 配置：{}", path.display()).into());
            }
            let mut input = BufReader::new(File::open(path)?);
            let mut hash = 0_u64;
            loop {
                let chunk = input.fill_buf()?;
                let len = chunk.len();
                if len == 0 {
                    break;
                }
                hash = reactor::fingerprint((hash, chunk));
                input.consume(len);
            }
            dir_files.push(Some(hash));
        }
        if dir_files.iter().any(Option::is_some) {
            files = dir_files;
        }
        break;
    }
    Ok((args.is_some() || !files.is_empty()).then(|| reactor::fingerprint((web, args, files))))
}

// Maven 负责跨层依赖顺序，至少有两个同层模块才有并行收益。
fn parallel_batch(batch: &[reactor::PendingModule]) -> bool {
    batch.iter().all(|m| m.parallel_layer.is_some())
        && batch
            .windows(2)
            .any(|pair| pair[0].parallel_layer == pair[1].parallel_layer)
}

fn parallel_maven(maven: &Path) -> bool {
    if !std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4) {
        return false;
    }
    let version = toolchain::maven_version(maven);
    version.starts_with("3.8.") || version.starts_with("3.9.")
}

pub fn module_plan_with_options(
    path: &Path,
    tools: &toolchain::Toolchain,
    build_deps: bool,
    local_repo_override: Option<&Path>,
    scope_root: Option<&Path>,
) -> Result<LaunchPlan> {
    module_plan_after_wait(
        path,
        tools,
        build_deps,
        local_repo_override,
        scope_root,
        &[],
    )
}

pub fn module_plan_after_wait(
    path: &Path,
    tools: &toolchain::Toolchain,
    build_deps: bool,
    local_repo_override: Option<&Path>,
    scope_root: Option<&Path>,
    receipts: &[&CompletedBuild],
) -> Result<LaunchPlan> {
    if canonicalize_clean(path)? != path || !path.join("pom.xml").is_file() {
        return Err("模块路径已变化，请重新添加".into());
    }
    let mut invalid = None;
    let effective = tools.resolve_idea_settings(path, scope_root, &mut invalid);
    let tools = &effective;
    let (resolved, repo, mut settings) = tools.prepare_launch()?;
    let mut serve = resolved.command();
    serve.current_dir(path);
    serve.arg("tomcat7:run");

    let mut summary = Vec::new();
    if let Some(raw) = invalid {
        let fallback = tools
            .maven_settings
            .as_ref()
            .map_or_else(|| "Maven 默认配置".to_string(), |p| p.display().to_string());
        summary.push(format!(
            "[QuickLauncher] IDEA 指定的 Maven 配置文件 {raw:?} 无法定位，已回退到 {fallback}"
        ));
    }
    if !build_deps {
        return Ok(LaunchPlan {
            aggregates: Vec::new(),
            state: BuildState::default(),
            prep: Vec::new(),
            serve,
            summary,
            jdk: resolved.jdk().to_path_buf(),
            maven: resolved.maven().to_path_buf(),
            maven_settings: tools.maven_settings.clone(),
        });
    }

    settings.track_jdk(resolved.jdk().to_path_buf())?;
    let local_repo = local_repo_override.unwrap_or(&repo);
    let mut deps = reactor::plan_with_receipts(path, local_repo, scope_root, receipts, settings)?;
    if deps.cache_hit {
        summary.push("[QuickLauncher] 已复用有效依赖模型（完整依赖图）".into());
    } else if deps.cached_modules > 0 {
        summary.push(format!(
            "[QuickLauncher] 已复用有效依赖模型 {} 个",
            deps.cached_modules
        ));
    }
    if deps.shared > 0 {
        summary.push(format!(
            "[QuickLauncher] 已核对共享安装结果，复用本轮依赖 {} 个",
            deps.shared
        ));
    }
    if deps.is_empty() {
        return Ok(LaunchPlan {
            aggregates: Vec::new(),
            state: deps.state,
            prep: Vec::new(),
            serve,
            summary,
            jdk: resolved.jdk().to_path_buf(),
            maven: resolved.maven().to_path_buf(),
            maven_settings: tools.maven_settings.clone(),
        });
    }

    let mut aggregates = Vec::new();
    let mut prep = Vec::new();

    if !deps.pom_layers.is_empty() {
        let all_poms = deps.all_poms();
        summary.push(format!(
            "[QuickLauncher] 待安装本地父 POM / BOM（{} 个）：{}",
            deps.pom_count(),
            format_pending_list(&all_poms)
        ));
        for (layer_idx, layer) in deps.pom_layers.iter().enumerate() {
            let (batchable, single) = partition_poms(path, layer);
            if batchable.len() > 1 {
                let agg_name = format!("quicklauncher-poms-{layer_idx}.xml");
                let agg_id = format!("quicklauncher-poms-{layer_idx}");
                let (agg, xml) = reactor::render_aggregator(path, &agg_name, &agg_id, &batchable)?;
                aggregates.push((agg.clone(), xml));
                let mut cmd = resolved.command();
                cmd.current_dir(path)
                    .arg("-f")
                    .arg(agg)
                    .arg("-pl")
                    .arg(module_selector(&batchable))
                    .arg("install");
                prep.push(LaunchStep::ready(
                    format!("批量安装 {} 个父 POM / BOM", batchable.len()),
                    cmd,
                ));
            }
            for item in single {
                let mut cmd = resolved.command();
                cmd.current_dir(&item.dir)
                    .arg("-f")
                    .arg(item.dir.join("pom.xml"))
                    .args(["-N", "install"]);
                prep.push(LaunchStep::ready(
                    format!("安装父 POM {}", item.artifact_id),
                    cmd,
                ));
            }
        }
    }

    if !deps.jars.is_empty() {
        summary.push(format!(
            "[QuickLauncher] 计划构建本地子模块（{} 个）：{}",
            deps.jars.len(),
            format_pending_list(&deps.jars)
        ));
        let parallel = deps.jars.iter().any(|item| item.parallel_layer.is_some())
            && parallel_maven(resolved.maven());
        // 拆步时仅合并拓扑序中相邻的可聚合模块，避免先安装下游。
        let batches = deps
            .jars
            .chunk_by(|a, b| a.clean == b.clean && a.can_batch && b.can_batch);
        for (index, batch) in batches.enumerate() {
            if index == 0 {
                deps.state.confirm_first_batch(batch);
            }
            let mut cmd = resolved.command();
            let item = &batch[0];
            if item.can_batch {
                let name = if index == 0 {
                    "quicklauncher-deps".to_string()
                } else {
                    format!("quicklauncher-deps-{index}")
                };
                let (agg, xml) =
                    reactor::render_aggregator(path, &format!("{name}.xml"), &name, batch)?;
                cmd.current_dir(path).arg("-f").arg(&agg);
                aggregates.push((agg, xml));
            } else {
                cmd.current_dir(&item.dir)
                    .arg("-f")
                    .arg(item.dir.join("pom.xml"));
            }
            let step = if index > 0 && deps.state.can_check_reuse() {
                LaunchStep::deferred_jar(cmd, batch, parallel)
            } else {
                LaunchStep::jar(cmd, batch, parallel)
            };
            prep.push(step);
        }
    }

    Ok(LaunchPlan {
        aggregates,
        state: deps.state,
        prep,
        serve,
        summary,
        jdk: resolved.jdk().to_path_buf(),
        maven: resolved.maven().to_path_buf(),
        maven_settings: tools.maven_settings.clone(),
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
        toolchain::parse_idea_xml(xml.as_bytes())
            .unwrap()
            .run_configs
            .into_iter()
            .map(|cfg| cfg.working_dir)
            .collect::<Vec<_>>(),
        ["$PROJECT_DIR$/河北&测试/TPFrame"]
    );
    assert!(toolchain::parse_idea_xml("<component><configuration>".as_bytes()).is_err());
    assert_eq!(
        toolchain::expand_idea_path(
            "$USER_HOME$/work/app",
            Path::new("/proj"),
            Some(Path::new("/Users/demo")),
        ),
        Some(PathBuf::from("/Users/demo/work/app"))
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
        maven_settings: None,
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
        .command()
        .get_args()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(batch_args.iter().any(|a| a == "-pl"));
    assert!(batch_args.iter().any(|a| a == "g:bom-a,g:bom-b"));
    for step in &plan.prep[1..] {
        let args: Vec<String> = step
            .command()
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
        maven_settings: None,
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
            .command()
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "-N"));
        assert!(!args.iter().any(|a| a == "-pl"));
    }
    assert_eq!(
        plan.prep[3].command().get_current_dir(),
        Some(dup_jar_v2.as_path())
    );
    assert_eq!(
        plan.prep[4].command().get_current_dir(),
        Some(dup_jar_v1.as_path())
    );
    for step in &plan.prep[3..] {
        let args: Vec<String> = step
            .command()
            .get_args()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "-N"));
        assert!(args.iter().any(|a| a == "clean"));
        assert!(args.iter().any(|a| a == "-Dmaven.test.skip=true"));
    }
    let agg_args: Vec<String> = plan.prep[2]
        .command()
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
    drop(plan);
    let mut stale = module_plan_with_options(&web, &tools, true, Some(&repo), Some(&proj))?;
    fs::create_dir_all(dup_jar_v2.join(".mvn"))?;
    fs::write(dup_jar_v2.join(".mvn/jvm.config"), "-Denv=uat")?;
    assert!(stale.prepare().is_err());
    let fresh = module_plan_with_options(&web, &tools, true, Some(&repo), Some(&proj))?;
    assert_ne!(
        stale.state.build_inputs().collect::<Vec<_>>(),
        fresh.state.build_inputs().collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn module_plan_uses_idea_user_settings_and_explicit_override() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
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
    let repo_idea = root.join("repo_idea");
    let repo_manual = root.join("repo_manual");
    let settings_idea = root.join("settings_idea.xml");
    let settings_manual = root.join("settings_manual.xml");
    fs::write(
        &settings_idea,
        format!(
            "<settings><localRepository>{}</localRepository></settings>",
            repo_idea.display()
        ),
    )?;
    fs::write(
        &settings_manual,
        format!(
            "<settings><localRepository>{}</localRepository></settings>",
            repo_manual.display()
        ),
    )?;

    let proj = root.join("proj");
    let web = proj.join("web");
    let lib = proj.join("lib");
    fs::create_dir_all(proj.join(".idea"))?;
    fs::create_dir_all(&web)?;
    fs::create_dir_all(&lib)?;
    fs::write(
        proj.join(".idea/misc.xml"),
        r#"<project><component name="MavenProjectsManager"><option name="originalFiles"><list>
            <option value="$PROJECT_DIR$/web/pom.xml"/>
            <option value="$PROJECT_DIR$/lib/pom.xml"/>
        </list></option></component></project>"#,
    )?;
    fs::write(
        proj.join(".idea/workspace.xml"),
        r#"<project><component name="MavenImportPreferences"><option name="generalSettings"><MavenGeneralSettings>
            <option name="userSettingsFile" value="$PROJECT_DIR$/../settings_idea.xml"/>
        </MavenGeneralSettings></option></component></project>"#,
    )?;
    fs::write(
        lib.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></project>",
    )?;
    fs::write(
        web.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><packaging>war</packaging><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></dependency></dependencies></project>",
    )?;

    // 1. 未手动配置时自动应用 IDEA settings_idea.xml（含 -s 及对应 localRepository）
    let base_tools = toolchain::Toolchain {
        jdk: Some(tools_dir.clone()),
        maven: Some(tools_dir.clone()),
        maven_settings: None,
    };
    let plan = module_plan_with_options(&web, &base_tools, true, None, Some(&proj))?;
    assert_eq!(
        plan.maven_settings.as_deref(),
        Some(settings_idea.as_path())
    );
    let serve_args: Vec<_> = plan
        .serve
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        serve_args,
        ["-s", settings_idea.to_str().unwrap(), "tomcat7:run"]
    );
    assert_eq!(plan.prep.len(), 1);
    let prep_args: Vec<_> = plan.prep[0]
        .command()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&prep_args[..2], ["-s", settings_idea.to_str().unwrap()]);
    assert!(
        plan.state
            .build_inputs()
            .any(|(p, _, _)| p.starts_with(&repo_idea))
    );

    // 仓库相同也必须区分 settings 路径和内容，提交前再次核对。
    let mut first = plan;
    first.prepare()?;
    let installed = repo_idea.join("g/lib/1/lib-1.jar");
    fs::create_dir_all(installed.parent().unwrap())?;
    fs::copy(lib.join("pom.xml"), installed.with_extension("pom"))?;
    fs::write(&installed, "first")?;
    first.state.finish()?;
    let replan = |t| module_plan_with_options(&web, t, true, None, Some(&proj));
    assert!(replan(&base_tools)?.prep.is_empty());
    // 仓库及 Maven 配置不变时，切换 JDK 仍须清理旧字节码。
    let jdk = root.join("other-jdk");
    fs::create_dir_all(jdk.join("bin"))?;
    for exe in [
        toolchain::java_bin(&tools_dir),
        toolchain::javac_bin(&tools_dir),
    ] {
        fs::copy(&exe, jdk.join("bin").join(exe.file_name().unwrap()))?;
    }
    let other = toolchain::Toolchain {
        jdk: Some(jdk),
        ..base_tools.clone()
    };
    let mut switched = replan(&other)?;
    assert_eq!(switched.prep.len(), 1);
    assert!(switched.prep[0].command().get_args().any(|a| a == "clean"));
    let mut stale_jdk = replan(&base_tools)?;
    fs::write(tools_dir.join("release"), "JAVA_VERSION=17")?;
    assert!(stale_jdk.prepare().is_err());
    assert_eq!(replan(&base_tools)?.prep.len(), 1);
    fs::remove_file(tools_dir.join("release"))?;
    assert!(replan(&base_tools)?.prep.is_empty());
    switched.prepare()?;
    fs::write(&installed, "rebuilt with other JDK")?;
    switched.state.finish()?;
    assert!(replan(&other)?.prep.is_empty());
    let mut restored = replan(&base_tools)?;
    assert_eq!(restored.prep.len(), 1);
    restored.prepare()?;
    fs::write(&installed, "first")?;
    restored.state.finish()?;
    let alternate = root.join("alternate.xml");
    fs::copy(&settings_idea, &alternate)?;
    let alternate_tools = toolchain::Toolchain {
        maven_settings: Some(alternate),
        ..base_tools.clone()
    };
    assert_eq!(replan(&alternate_tools)?.prep.len(), 1);
    let change = |profile: &str| {
        fs::write(
            &settings_idea,
            format!(
                "<settings><localRepository>{}</localRepository><activeProfiles><activeProfile>{profile}</activeProfile></activeProfiles></settings>",
                repo_idea.display()
            ),
        )
    };
    change("dev")?;
    let mut stale = replan(&base_tools)?;
    assert_eq!(stale.prep.len(), 1);
    change("uat")?;
    assert!(stale.prepare().is_err());
    let mut building = replan(&base_tools)?;
    building.prepare()?;
    fs::write(&installed, "second")?;
    change("prd")?;
    assert!(building.state.finish_with_receipt().is_err());
    assert!(web.join("target/quicklauncher-sources.pending").exists());

    // 匹配模块的无效运行配置应明确提示实际回退目标，不影响手动指定的配置。
    fs::create_dir_all(proj.join(".run"))?;
    fs::write(
        proj.join(".run/web.xml"),
        r#"<configuration type="MavenRunConfiguration">
        <option name="workingDirPath" value="$PROJECT_DIR$/web"/>
        <option name="goals"><list><option value="tomcat7:run"/></list></option>
        <option name="userSettingsFile" value="$PROJECT_DIR$/missing.xml"/>
    </configuration>"#,
    )?;
    let fallback = replan(&base_tools)?;
    assert!(
        fallback
            .summary
            .iter()
            .any(|s| s.contains("missing.xml") && s.contains("settings_idea.xml"))
    );
    assert_eq!(fallback.maven_settings.as_ref(), Some(&settings_idea));
    fs::remove_file(&settings_idea)?;
    let defaulted = module_plan_with_options(&web, &base_tools, false, None, Some(&proj))?;
    assert!(defaulted.maven_settings.is_none());
    assert!(
        defaulted
            .summary
            .iter()
            .any(|s| s.contains("missing.xml") && s.contains("Maven 默认"))
    );

    // 2. 手动配置优先于 IDEA 配置
    let manual_tools = toolchain::Toolchain {
        maven_settings: Some(settings_manual.clone()),
        ..base_tools.clone()
    };
    let plan2 = module_plan_with_options(&web, &manual_tools, true, None, Some(&proj))?;
    assert_eq!(
        plan2.maven_settings.as_deref(),
        Some(settings_manual.as_path())
    );
    assert!(!plan2.summary.iter().any(|s| s.contains("missing.xml")));
    let serve_args2: Vec<_> = plan2
        .serve
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        serve_args2,
        ["-s", settings_manual.to_str().unwrap(), "tomcat7:run"]
    );
    assert!(
        plan2
            .state
            .build_inputs()
            .any(|(p, _, _)| p.starts_with(&repo_manual))
    );

    // 3. 跳过依赖直启（build_deps = false）仍受 scope_root 边界约束，不越界读取外层 .idea
    let skip_bounded = module_plan_with_options(&web, &base_tools, false, None, Some(&web))?;
    assert_eq!(skip_bounded.maven_settings, None);
    assert!(skip_bounded.summary.is_empty());
    let skip_args: Vec<_> = skip_bounded
        .serve
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(skip_args, ["tomcat7:run"]);

    // 4. 跳过整批后收窄混合批次，保留环境、目录、-s 和构建目标。
    let mut state = BuildState::default();
    state.skipped.insert(proj.join("lib-a"));
    let members = ["lib-a", "lib-b", "lib-c"].map(|name| reactor::PendingModule {
        group_id: "g".into(),
        artifact_id: name.into(),
        dir: proj.join(name),
        reason: reactor::BuildReason::Outdated,
        can_batch: true,
        clean: true,
        parallel_layer: Some(0),
    });
    let step = |batch: &[reactor::PendingModule]| -> Result<LaunchStep> {
        let mut cmd = manual_tools.command()?;
        cmd.current_dir(&web)
            .args(["-f", "target/quicklauncher-deps.xml"]);
        Ok(LaunchStep::deferred_jar(cmd, batch, true))
    };
    let mut steps = [step(&members[..1])?, step(&members[..2])?, step(&members)?].into_iter();
    let (label, command) = state.next_install(&mut steps).unwrap();
    assert_eq!(label, "构建安装 1 个本地子模块");
    assert_eq!(command.get_current_dir(), Some(web.as_path()));
    assert!(
        command
            .get_envs()
            .any(|(k, v)| k == "JAVA_HOME" && v == Some(tools_dir.as_os_str()))
    );
    assert!(
        command
            .get_envs()
            .any(|(k, v)| k == "JAVACMD" && v.is_none())
    );
    let retained_args: Vec<_> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(retained_args.iter().filter(|a| *a == "-s").count(), 1);
    assert!(
        retained_args
            .windows(2)
            .any(|w| w == ["-s", settings_manual.to_str().unwrap()])
    );
    assert_eq!(
        &retained_args[2..],
        [
            "-f",
            "target/quicklauncher-deps.xml",
            "-pl",
            "g:lib-b",
            "clean",
            "install",
            "-Dmaven.test.skip=true"
        ]
    );
    let (label, parallel) = state.next_install(&mut steps).unwrap();
    assert!(label.contains("2 线程"));
    let args: Vec<_> = parallel.get_args().collect();
    assert!(args.windows(2).any(|w| w == ["-pl", "g:lib-b,g:lib-c"]));
    assert_eq!(&args[args.len() - 2..], ["-T", "2"]);
    assert!(state.next_install(&mut steps).is_none());
    Ok(())
}

#[test]
fn discover_canonicalizes_non_canonical_root() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let project = root.join("demo");
    let web = project.join("web");
    fs::create_dir_all(project.join(".idea"))?;
    fs::create_dir_all(&web)?;
    fs::write(
        web.join("pom.xml"),
        "<project><artifactId>web</artifactId></project>",
    )?;
    fs::write(
        project.join(".idea/workspace.xml"),
        r#"<project><component name="RunManager"><configuration type="MavenRunConfiguration">
            <MavenSettings><option name="myRunnerParameters"><MavenRunnerParameters>
                <option name="workingDirPath" value="$PROJECT_DIR$/web"/>
                <option name="goals"><list><option value="tomcat7:run"/></list></option>
            </MavenRunnerParameters></option></MavenSettings>
        </configuration></component></project>"#,
    )?;
    let non_canonical = root.join("demo").join("..");
    let (paths, warnings) = discover(&non_canonical);
    assert!(
        warnings.is_empty(),
        "{:?}",
        warnings
            .iter()
            .map(|w| (&w.kind, &w.detail))
            .collect::<Vec<_>>()
    );
    assert_eq!(paths, BTreeSet::from([web]));
    Ok(())
}
