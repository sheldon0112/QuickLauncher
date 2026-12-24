use crate::{
    Module,
    projects::{self, Projects, Settings},
};
use quicklauncher::Diagnostic;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Cache {
    roots: BTreeSet<PathBuf>,
    ports: BTreeMap<PathBuf, Option<u16>>,
}

pub struct Catalog {
    pub modules: HashMap<String, (Module, PathBuf)>,
    pub warnings: Vec<Diagnostic>,
    pub settings: Settings,
    cache: Option<Cache>,
}

impl Catalog {
    pub fn load_with_cancel(
        config: &Projects,
        root: &Path,
        file: &Path,
        cached: bool,
        is_cancelled: &(impl Fn() -> bool + Sync),
    ) -> Self {
        let settings = config.settings(root);
        let roots: BTreeSet<_> = settings
            .roots
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.path.clone())
            .collect();
        let mut paths = BTreeSet::new();
        let mut warnings = Vec::new();
        let mut ports = BTreeMap::new();
        if cached {
            let path = file.with_file_name("scan-cache.json");
            match fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<Cache>(&bytes) {
                    Ok(cache) if cache.roots == roots => {
                        for (path, port) in cache.ports {
                            if path.is_absolute()
                                && roots.iter().any(|base| path.starts_with(base))
                                && config.visible(root, &path)
                                && path.join("pom.xml").is_file()
                                && quicklauncher::canonicalize_clean(&path).as_ref().ok()
                                    == Some(&path)
                            {
                                paths.insert(path.clone());
                                ports.insert(path, port);
                            }
                        }
                    }
                    Ok(_) => (),
                    Err(e) => warnings.push(Diagnostic::new(path, "项目缓存不可用", e)),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => warnings.push(Diagnostic::new(path, "项目缓存读取失败", e)),
            }
        } else {
            for base in &roots {
                if is_cancelled() {
                    break;
                }
                if !base.is_absolute()
                    || quicklauncher::canonicalize_clean(base).as_ref().ok() != Some(base)
                    || !base.is_dir()
                {
                    warnings.push(Diagnostic::new(
                        base,
                        "扫描目录不可用",
                        "请检查目录是否移动或暂时离线",
                    ));
                    continue;
                }
                let (found, issues) = quicklauncher::discover_visible_with_cancel(
                    base,
                    |path| config.visible(root, path),
                    is_cancelled,
                );
                paths.extend(found);
                warnings.extend(issues);
            }
        }
        if is_cancelled() {
            return Self {
                modules: HashMap::new(),
                warnings: Vec::new(),
                settings,
                cache: None,
            };
        }
        let discovered = paths.clone();
        config.merge(root, &mut paths, &mut warnings);
        let mut modules = HashMap::new();
        for path in paths {
            let port = if let Some(port) = ports.get(&path) {
                *port
            } else {
                match quicklauncher::module_port(&path) {
                    Ok(port) => port,
                    Err(e) => {
                        let invalid = quicklauncher::validate_module(&path).is_err();
                        warnings.push(Diagnostic::new(
                            path.join("pom.xml"),
                            if invalid {
                                "应用 POM 无效"
                            } else {
                                "端口配置无效"
                            },
                            e,
                        ));
                        if invalid {
                            continue;
                        }
                        None
                    }
                }
            };
            if !cached && discovered.contains(&path) {
                ports.insert(path.clone(), port);
            }
            let id = projects::id(root, &path);
            let project = config.project(root, &path);
            let editable = config.editable(root, &path);
            modules.insert(
                id.clone(),
                (
                    Module {
                        id,
                        project,
                        editable,
                        port,
                    },
                    path,
                ),
            );
        }
        Self {
            modules,
            warnings,
            settings,
            cache: (!cached).then_some(Cache { roots, ports }),
        }
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let Some(cache) = &self.cache else {
            return Ok(());
        };
        let path = file.with_file_name("scan-cache.json");
        let bytes = serde_json::to_vec(cache)?;
        quicklauncher::atomic_write(&path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Jobs, diagnostics::Report, load_catalog};

    fn fixture(root: &Path, name: &str) -> PathBuf {
        let project = root.join(name);
        let web = project.join("web");
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(project.join(".run")).unwrap();
        fs::write(web.join("pom.xml"),"<project><artifactId>web</artifactId><properties><maven.tomcat.port>9100</maven.tomcat.port></properties></project>").unwrap();
        fs::write(project.join(".run/app.xml"),r#"<configuration type="MavenRunConfiguration"><option name="workingDirPath" value="$PROJECT_DIR$/web"/><option name="goals"><option value="tomcat7:run"/></option></configuration>"#).unwrap();
        web
    }

    #[test]
    fn cached_start_then_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let root = dir.join("work");
        let file = dir.join("projects.json");
        let web = fixture(&root, "one");
        let scan = |jobs: &Jobs, cached| {
            load_catalog(jobs, &root, &file, &Report::default(), cached).unwrap()
        };
        let cold = Jobs::default();
        scan(&cold, true);
        assert!(cold.lock().unwrap().is_empty());
        scan(&cold, false);
        let cache = dir.join("scan-cache.json");
        let before = fs::read(&cache).unwrap();
        fs::remove_file(root.join("one/.run/app.xml")).unwrap();
        fixture(&root, "two");
        let jobs = Jobs::default();
        scan(&jobs, true);
        let snap = crate::read_snapshot(&jobs, "one/web");
        assert_eq!(snap.ports["one/web"], Some(9100));
        assert_eq!(snap.states.len(), 1);
        assert!(snap.instances.is_empty() && snap.lines.is_empty());
        assert_eq!(fs::read(&cache).unwrap(), before);
        scan(&jobs, false);
        let entries = jobs.lock().unwrap();
        assert!(entries.contains_key("two/web") && !entries.contains_key("one/web"));
        assert!(web.join("pom.xml").exists());
    }

    #[test]
    fn cache_boundary_and_manual_registration() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let root = dir.join("root");
        let file = dir.join("projects.json");
        let web = fixture(&root, "auto");
        let external = fixture(&dir, "manual");
        let outside = fixture(&dir, "outside");
        let jobs = Jobs::default();
        let scan = |cached| load_catalog(&jobs, &root, &file, &Report::default(), cached).unwrap();
        let cache = dir.join("scan-cache.json");
        fs::write(&file, serde_json::to_vec(&[&external]).unwrap()).unwrap();
        fs::write(&cache, "broken").unwrap();
        assert_eq!(scan(true).0.len(), 1);
        assert!(
            jobs.lock()
                .unwrap()
                .contains_key(external.to_str().unwrap())
        );
        scan(false);
        let mut saved: Cache = serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
        assert_eq!(saved.ports.len(), 1);
        saved.ports.insert(outside.clone(), None);
        fs::write(&cache, serde_json::to_vec(&saved).unwrap()).unwrap();
        scan(true);
        assert!(!jobs.lock().unwrap().contains_key(outside.to_str().unwrap()));
        fs::remove_file(web.join("pom.xml")).unwrap();
        scan(true);
        assert_eq!(jobs.lock().unwrap().len(), 1);
        fixture(&root, "auto");
        fs::write(
            &file,
            serde_json::to_vec(&serde_json::json!({"added":[external],"hidden":["auto"]})).unwrap(),
        )
        .unwrap();
        scan(true);
        assert_eq!(jobs.lock().unwrap().len(), 1);
        fs::write(
            &file,
            serde_json::to_vec(
                &serde_json::json!({"added":[external],"hidden":[],"roots":[],"auto_scan":false}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!scan(true).1.auto_scan);
        assert_eq!(jobs.lock().unwrap().len(), 1);
        scan(false);
        assert_eq!(jobs.lock().unwrap().len(), 1);
    }
}

#[test]
fn active_module_survives_background_refresh() {
    use crate::{Jobs, diagnostics::Report, load_catalog};
    let tmp = tempfile::tempdir().unwrap();
    let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let root = dir.join("work");
    let file = dir.join("projects.json");
    let web = root.join("demo/web");
    fs::create_dir_all(&web).unwrap();
    fs::write(
        web.join("pom.xml"),
        "<project><artifactId>web</artifactId></project>",
    )
    .unwrap();
    fs::write(&file, serde_json::to_vec(&[web]).unwrap()).unwrap();
    let jobs = Jobs::default();
    let scan = || load_catalog(&jobs, &root, &file, &Report::default(), false).unwrap();
    scan();
    {
        let mut entries = jobs.lock().unwrap();
        let job = entries.get_mut("demo/web").unwrap();
        job.busy = true;
        job.output.lock().unwrap().push_line("正在启动".into());
    }
    fs::write(&file, "[]").unwrap();
    scan();
    let snap = crate::read_snapshot(&jobs, "demo/web");
    assert_eq!(snap.states["demo/web"], "处理中");
    assert_eq!(snap.lines, ["正在启动"]);
    jobs.lock().unwrap().get_mut("demo/web").unwrap().busy = false;
    scan();
    assert!(jobs.lock().unwrap().is_empty());
}
