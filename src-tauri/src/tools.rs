use crate::{Result, error};
use quicklauncher::toolchain::{Toolchain, discover_jdks, discover_mavens, has_jdk, has_maven};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Serialize)]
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

#[derive(Clone)]
struct DiscoveredTools {
    default_jdk: PathBuf,
    default_maven: PathBuf,
    jdks: BTreeSet<PathBuf>,
    mavens: BTreeSet<PathBuf>,
}

static TOOL_CACHE: OnceLock<Mutex<Option<DiscoveredTools>>> = OnceLock::new();

fn discovered_tools(refresh: bool) -> Result<DiscoveredTools> {
    let lock = TOOL_CACHE.get_or_init(|| Mutex::new(None));
    if !refresh
        && let Ok(guard) = lock.lock()
        && let Some(cached) = guard.as_ref()
    {
        return Ok(cached.clone());
    }
    let (default_jdk, default_maven) = Toolchain::default().paths().map_err(error)?;
    let discovered = DiscoveredTools {
        default_jdk,
        default_maven,
        jdks: discover_jdks(),
        mavens: discover_mavens(),
    };
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(discovered.clone());
    }
    Ok(discovered)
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
pub async fn tool_options(app: tauri::AppHandle, refresh: Option<bool>) -> Result<Options> {
    let force_refresh = refresh.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let base = discovered_tools(force_refresh)?;
        let defaults = crate::preferences::current(&app).default_tools();
        let jdk = defaults.jdk.unwrap_or_else(|| base.default_jdk.clone());
        let maven = defaults.maven.unwrap_or_else(|| base.default_maven.clone());
        let mut jdks = base.jdks;
        let mut mavens = base.mavens;
        jdks.insert(base.default_jdk);
        mavens.insert(base.default_maven);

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
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovered_tools_caches_and_refreshes() {
        let first = discovered_tools(true).unwrap();
        let cached = discovered_tools(false).unwrap();
        assert_eq!(first.default_jdk, cached.default_jdk);
        assert_eq!(first.default_maven, cached.default_maven);
        assert_eq!(first.jdks, cached.jdks);
        assert_eq!(first.mavens, cached.mavens);
    }
}
