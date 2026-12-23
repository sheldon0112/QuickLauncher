mod reactor;
pub mod toolchain;
use quick_xml::{Reader, events::Event};
use std::{
    collections::BTreeSet,
    env, fs,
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
    loop {
        match xml.read_event_into(&mut buf)? {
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
    let mut paths = BTreeSet::new();
    for item in WalkDir::new(root).into_iter().filter_entry(|e| {
        !matches!(
            e.file_name().to_str(),
            Some(".git" | ".svn" | "target" | "node_modules" | "out")
        )
    }) {
        let entry = item?;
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
        for dir in configurations(fs::read(p)?.as_slice())? {
            let path = project.join(dir.replace("$PROJECT_DIR$", &project.to_string_lossy()));
            if path.join("pom.xml").is_file() {
                paths.insert(path.canonicalize()?);
            } else {
                eprintln!("缺少 POM：{}", path.display());
            }
        }
    }
    Ok(paths)
}
fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("HOME").ok_or("缺少 HOME")?).join("work"))
}
pub fn root() -> Result<PathBuf> {
    Ok(home()?.join("epoint_project_jy").canonicalize()?)
}
pub fn command(path: &Path) -> Result<Command> {
    let root = root()?;
    let path = path.canonicalize()?;
    if !path.starts_with(&root) || !path.join("pom.xml").is_file() {
        return Err("请选择工作目录内的 Maven 模块".into());
    }
    module_command(&path, &toolchain::Toolchain::default())
}
pub fn module_command(path: &Path, tools: &toolchain::Toolchain) -> Result<Command> {
    if path.canonicalize()? != path || !path.join("pom.xml").is_file() {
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

pub use reactor::validate_module;
