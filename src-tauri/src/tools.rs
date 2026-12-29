use crate::{Jobs, Result, error};
use quicklauncher::toolchain::{
    Toolchain, discover_jdks, discover_mavens, has_jdk, has_maven, maven_version,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::Manager;

#[derive(Clone, Serialize)]
struct Choice {
    path: PathBuf,
    version: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    configured: BTreeMap<String, Toolchain>,
    idea_settings: BTreeMap<String, PathBuf>,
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

fn module_settings(
    jobs: &Jobs,
    projects: &crate::projects::Projects,
    root: &Path,
) -> BTreeMap<String, PathBuf> {
    let paths: Vec<_> = jobs
        .lock()
        .unwrap()
        .iter()
        .map(|(id, job)| (id.clone(), job.path.clone()))
        .collect();
    let mut settings = BTreeMap::new();
    let mut lookup = quicklauncher::toolchain::IdeaSettingsLookup::default();
    for (id, path) in paths {
        let scope = projects.project_scope(root, &path);
        if let Some(found) = lookup.discover(&path, scope.as_deref()) {
            settings.insert(id, found);
        }
    }
    settings
}

fn idea_settings_for_window(
    window: &str,
    load: impl FnOnce() -> BTreeMap<String, PathBuf>,
) -> BTreeMap<String, PathBuf> {
    if window == "main" {
        load()
    } else {
        BTreeMap::new()
    }
}

#[tauri::command]
pub async fn tool_options(window: tauri::WebviewWindow, refresh: Option<bool>) -> Result<Options> {
    let app = window.app_handle().clone();
    let label = window.label().to_owned();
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

        let projects_cfg = crate::projects::load_for(&app)?;
        let configured = projects_cfg.tools().clone();
        let idea_settings = idea_settings_for_window(&label, || {
            quicklauncher::desktop_root()
                .ok()
                .map_or_else(BTreeMap::new, |root| {
                    module_settings(&app.state::<Jobs>(), &projects_cfg, &root)
                })
        });
        for t in configured.values() {
            jdks.extend(t.jdk.iter().cloned());
            mavens.extend(t.maven.iter().cloned());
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
            idea_settings,
        })
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idea_settings_are_keyed_by_module() {
        let tmp = tempfile::tempdir().unwrap();
        let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let jobs = Jobs::default();
        for name in ["a", "b", "default"] {
            let id = format!("demo/{name}");
            let path = root.join(&id);
            fs::create_dir_all(path.join(".idea")).unwrap();
            if name != "default" {
                fs::write(path.join("settings.xml"), "<settings/>").unwrap();
                fs::write(path.join(".idea/workspace.xml"), r#"<component name="MavenImportPreferences"><option name="userSettingsFile" value="$PROJECT_DIR$/settings.xml"/></component>"#).unwrap();
            }
            let mut job = crate::process::test_job(&id, path, None);
            job.module.project = "demo".into();
            jobs.lock().unwrap().insert(id, job);
        }
        assert!(
            idea_settings_for_window("settings", || {
                panic!("设置窗口不应准备或扫描模块配置")
            })
            .is_empty()
        );
        let settings = idea_settings_for_window("main", || {
            module_settings(&jobs, &Default::default(), &root)
        });
        assert_eq!(settings.len(), 2);
        assert_eq!(settings["demo/a"], root.join("demo/a/settings.xml"));
        assert_eq!(settings["demo/b"], root.join("demo/b/settings.xml"));

        // 新一轮 tool_options 必须重新读取已变化的文件。
        fs::write(root.join("demo/a/.idea/workspace.xml"), "<project/>").unwrap();
        let refreshed = idea_settings_for_window("main", || {
            module_settings(&jobs, &Default::default(), &root)
        });
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed["demo/b"], root.join("demo/b/settings.xml"));
    }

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
