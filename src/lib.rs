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
pub fn command(path: &Path) -> Result<Command> {
    let root = root()?;
    let path = canonicalize_clean(path)?;
    if !path.starts_with(&root) || !path.join("pom.xml").is_file() {
        return Err("请选择工作目录内的 Maven 模块".into());
    }
    if let Some(port) = module_port(&path)? {
        std::net::TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("端口 {port} 不可用：{e}"))?;
    }
    module_command(&path, &toolchain::Toolchain::default())
}
pub fn module_command(path: &Path, tools: &toolchain::Toolchain) -> Result<Command> {
    if canonicalize_clean(path)? != path || !path.join("pom.xml").is_file() {
        return Err("模块路径已变化，请重新添加".into());
    }
    let mut mvn = tools.command()?;
    mvn.current_dir(path);
    if let Some(file) = reactor::aggregate(path)? {
        mvn.arg("-f").arg(file).args([
            "compile",
            "org.apache.tomcat.maven:tomcat7-maven-plugin:2.2:run",
        ]);
    } else {
        mvn.arg("tomcat7:run");
    }
    Ok(mvn)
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
