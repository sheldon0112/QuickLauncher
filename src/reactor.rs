use crate::Result;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Pom {
    group_id: Option<String>,
    artifact_id: String,
    version: Option<String>,
    packaging: String,
    properties: std::collections::HashMap<String, String>,
    scope: String,
    parent: Option<Box<Pom>>,
    dependencies: Dependencies,
}
#[derive(Default, Deserialize)]
struct Dependencies {
    #[serde(default)]
    dependency: Vec<Pom>,
}
fn read(dir: &Path) -> Result<Pom> {
    let xml = fs::read_to_string(dir.join("pom.xml"))?;
    Ok(quick_xml::de::from_str(xml.trim_start_matches('\u{feff}'))?)
}
pub fn validate_module(dir: &Path) -> Result<()> {
    application(dir).map(|_| ())
}
fn matches(dep: &Pom, local: &Pom) -> bool {
    let parent = local.parent.as_deref();
    let group = local
        .group_id
        .as_ref()
        .or_else(|| parent?.group_id.as_ref());
    let version = local.version.as_ref().or_else(|| parent?.version.as_ref());
    dep.artifact_id == local.artifact_id
        && matches!(local.packaging.as_str(), "" | "jar")
        && dep
            .group_id
            .as_ref()
            .is_some_and(|g| !g.is_empty() && !g.contains('$') && Some(g) == group)
        && dep
            .version
            .as_ref()
            .is_some_and(|v| !v.is_empty() && !v.contains('$') && Some(v) == version)
}

pub fn aggregate(web: &Path) -> Result<Option<PathBuf>> {
    let base = web.parent().ok_or("缺少项目目录")?;
    let mut pending = vec![read(web)?];
    let mut modules = BTreeSet::new();
    while let Some(pom) = pending.pop() {
        for dep in pom.dependencies.dependency {
            let id = &dep.artifact_id;
            if !matches!(dep.scope.as_str(), "" | "compile" | "runtime")
                || modules.contains(id)
                || id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || id == "."
                || id == ".."
            {
                continue;
            }
            let dir = base.join(id);
            if !dir.join("pom.xml").is_file() || dir.is_symlink() {
                continue;
            }
            let local = read(&dir)?;
            if matches(&dep, &local) {
                modules.insert(id.clone());
                pending.push(local);
            }
        }
    }
    if modules.is_empty() {
        return Ok(None);
    }
    eprintln!(
        "工作区组件：{}",
        modules.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    let mut xml = String::from(
        "<project><modelVersion>4.0.0</modelVersion><groupId>local</groupId><artifactId>quicklauncher</artifactId><version>1</version><packaging>pom</packaging><modules>",
    );
    for id in modules {
        xml.push_str(&format!("<module>../../{id}</module>"));
    }
    xml.push_str("<module>..</module></modules></project>");
    let target = web.join("target");
    fs::create_dir_all(&target)?;
    let file = target.join("quicklauncher.xml");
    fs::write(&file, xml)?;
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn follows_sibling_dependencies_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let pom = |name: &str, deps: &[&str]| -> Result<()> {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir)?;
            let entries = deps.iter().map(|id| {
                format!("<dependency><groupId>g</groupId><artifactId>{id}</artifactId><version>1</version></dependency>")
            }).collect::<String>();
            fs::write(
                dir.join("pom.xml"),
                format!(
                    "<project><parent><groupId>g</groupId><version>1</version></parent><artifactId>{name}</artifactId><dependencies>{entries}</dependencies></project>"
                ),
            )?;
            Ok(())
        };
        pom("管理端", &["a", "b"])?;
        pom("a", &["b", "c"])?;
        pom("b", &[])?;
        pom("c", &[])?;
        let web = root.path().join("管理端");
        let xml = fs::read_to_string(aggregate(&web)?.unwrap())?;
        assert_eq!(xml.matches("<module>").count(), 4);
        assert!(xml.contains("<module>../../c</module>"));
        assert!(aggregate(&root.path().join("b"))?.is_none());
        Ok(())
    }
    #[test]
    fn rejects_incompatible_coordinates() {
        let local = Pom {
            artifact_id: "a".into(),
            group_id: Some("g".into()),
            version: Some("1".into()),
            ..Pom::default()
        };
        for (g, v) in [("other", "1"), ("g", "2"), ("g", "${version}")] {
            let dep = Pom {
                artifact_id: "a".into(),
                group_id: Some(g.into()),
                version: Some(v.into()),
                ..Pom::default()
            };
            assert!(!matches(&dep, &local));
        }
    }
}

fn application(dir: &Path) -> Result<Pom> {
    if !dir.join("pom.xml").is_file() {
        return Err("请选择包含 pom.xml 的应用目录".into());
    }
    let pom = read(dir)?;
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
        fs::write(d.path().join("pom.xml"),format!("<project><artifactId>web</artifactId><properties><!-- <maven.tomcat.port>1</maven.tomcat.port> --><http.port>9081</http.port><maven.tomcat.port>{value}</maven.tomcat.port></properties></project>")).unwrap();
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
