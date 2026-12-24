pub mod path;
mod reactor;
pub mod toolchain;
pub use path::{canonicalize_clean, user_home};
use quick_xml::{Reader, events::Event};
use std::{
    collections::BTreeSet,
    fs,
    io::BufRead,
    path::{Path, PathBuf},
    process::Command,
};
use walkdir::WalkDir;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    visible: impl Fn(&Path) -> bool,
) -> (BTreeSet<PathBuf>, Vec<Diagnostic>) {
    let mut warnings = Vec::new();
    let mut paths = BTreeSet::new();
    for item in WalkDir::new(root).into_iter().filter_entry(|e| {
        !matches!(
            e.file_name().to_str(),
            Some(".git" | ".svn" | "target" | "node_modules" | "out")
        ) && (e.depth() != 1 || visible(e.path()))
    }) {
        let entry = match item {
            Ok(e) => e,
            Err(e) => {
                let path = e.path().unwrap_or(root);
                if visible(path) {
                    warnings.push(Diagnostic::new(
                        path,
                        "目录读取失败",
                        e.io_error()
                            .map(ToString::to_string)
                            .unwrap_or_else(|| e.to_string()),
                    ));
                }
                continue;
            }
        };
        let p = entry.path();
        if !entry.file_type().is_file() || !p.extension().is_some_and(|s| s == "xml") {
            continue;
        }
        let Some(parent) = p.parent() else { continue };
        let base = if parent.ends_with(".idea/runConfigurations") {
            parent.parent().unwrap()
        } else if parent.file_name().is_some_and(|name| name == ".run")
            || p.ends_with(".idea/workspace.xml")
        {
            parent
        } else {
            continue;
        };
        let project = base.parent().unwrap();
        let dirs = match fs::read(p)
            .map_err(Into::into)
            .and_then(|b| configurations(&b[..]))
        {
            Ok(d) => d,
            Err(e) => {
                warnings.push(Diagnostic::new(p, "IDEA 配置读取失败", e));
                continue;
            }
        };
        for dir in dirs {
            let path = project.join(dir.replace("$PROJECT_DIR$", &project.to_string_lossy()));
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
                    warnings.push(Diagnostic::new(path, "工作目录不可用", e))
                }
                Err(_) => (),
            }
        }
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
