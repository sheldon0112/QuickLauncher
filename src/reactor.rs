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
    if !dir.join("pom.xml").is_file() {
        return Err("请选择包含 pom.xml 的应用目录".into());
    }
    let pom = read(dir)?;
    if pom.artifact_id.is_empty() || pom.packaging == "pom" {
        return Err("请选择具体应用模块，不能选择聚合 POM".into());
    }
    Ok(())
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
