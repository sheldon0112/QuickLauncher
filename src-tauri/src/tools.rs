use crate::{Result, error};
use quicklauncher::toolchain::{Toolchain, executable};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
#[derive(Serialize)]
struct Choice {
    path: PathBuf,
    version: String,
}
#[derive(Serialize)]
pub struct Options {
    configured: std::collections::BTreeMap<String, Toolchain>,
    jdk: Vec<Choice>,
    maven: Vec<Choice>,
}
fn java_version(dir: &Path) -> String {
    fs::read_to_string(dir.join("release"))
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix("JAVA_VERSION=")
                    .map(|v| v.trim_matches('"').to_owned())
            })
        })
        .unwrap_or_else(|| "自定义".into())
}
fn maven_version(dir: &Path) -> String {
    fs::read_dir(dir.join("lib"))
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|e| {
            e.file_name()
                .to_str()?
                .strip_prefix("maven-core-")?
                .strip_suffix(".jar")
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "自定义".into())
}
#[tauri::command]
pub fn tool_options(app: tauri::AppHandle) -> Result<Options> {
    let (jdk, maven) = Toolchain::default().paths().map_err(error)?;
    let user = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("缺少 HOME")?;
    let mut jdks = BTreeSet::new();
    let mut mavens = BTreeSet::from([
        PathBuf::from("/Applications/IntelliJ IDEA.app/Contents/plugins/maven-plugin/lib/maven3"),
        PathBuf::from("/opt/homebrew/opt/maven/libexec"),
        PathBuf::from("/usr/local/opt/maven/libexec"),
    ]);
    for base in [
        PathBuf::from("/Library/Java/JavaVirtualMachines"),
        user.join("Library/Java/JavaVirtualMachines"),
    ] {
        for entry in fs::read_dir(base).into_iter().flatten().flatten() {
            jdks.insert(entry.path().join("Contents/Home"));
        }
    }
    let configured = crate::projects::configured(&app)?;
    for t in configured.values().cloned() {
        jdks.extend(t.jdk);
        mavens.extend(t.maven);
    }
    jdks.remove(&jdk);
    mavens.remove(&maven);
    let jdk = std::iter::once(jdk)
        .chain(
            jdks.into_iter()
                .filter(|p| executable(&p.join("bin/javac"))),
        )
        .map(|path| Choice {
            version: java_version(&path),
            path,
        })
        .collect();
    let maven = std::iter::once(maven)
        .chain(
            mavens
                .into_iter()
                .filter(|p| executable(&p.join("bin/mvn"))),
        )
        .map(|path| Choice {
            version: maven_version(&path),
            path,
        })
        .collect();
    Ok(Options {
        jdk,
        maven,
        configured,
    })
}
