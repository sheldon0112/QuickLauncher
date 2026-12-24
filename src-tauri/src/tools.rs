use crate::{Result, error};
use quicklauncher::toolchain::{Toolchain, discover_jdks, discover_mavens, has_jdk, has_maven};
use serde::Serialize;
use std::{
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
    let mut jdks = discover_jdks();
    let mut mavens = discover_mavens();

    let configured = crate::projects::configured(&app)?;
    for t in configured.values().cloned() {
        jdks.extend(t.jdk);
        mavens.extend(t.maven);
    }
    jdks.remove(&jdk);
    mavens.remove(&maven);
    let jdk = std::iter::once(jdk)
        .chain(jdks.into_iter().filter(|p| has_jdk(p)))
        .map(|path| Choice {
            version: java_version(&path),
            path,
        })
        .collect();
    let maven = std::iter::once(maven)
        .chain(mavens.into_iter().filter(|p| has_maven(p)))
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
