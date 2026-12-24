use crate::{
    Jobs, Result, error,
    projects::{self, Projects},
};
use quicklauncher::Diagnostic;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};
use tauri::Manager;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    path: PathBuf,
    kind: String,
}

#[derive(Clone, Serialize)]
pub struct Notice {
    key: Key,
    // 已保存的规则可能在本轮没有命中，恢复时只移除规则。
    detail: Option<String>,
    ignored: bool,
}
pub type Report = Mutex<Vec<Notice>>;

pub fn notices(root: &Path, config: &Projects, warnings: Vec<Diagnostic>) -> Vec<Notice> {
    let mut entries = BTreeMap::new();
    for d in warnings {
        let key = Key {
            path: d.path,
            kind: d.kind.into(),
        };
        entries.insert(key, Some(d.detail));
    }
    for key in &config.ignored {
        if config.visible(root, &key.path) {
            entries.entry(key.clone()).or_insert(None);
        }
    }
    entries
        .into_iter()
        .map(|(key, detail)| Notice {
            ignored: config.ignored.contains(&key),
            key,
            detail,
        })
        .collect()
}

fn finder_target(path: &Path) -> Result<&Path> {
    if !path.is_absolute() {
        return Err("路径无效".into());
    }
    path.ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| "找不到可定位的上级目录".into())
}

fn copy_path(cmd: &mut Command, path: &Path) -> Result<bool> {
    let mut child = cmd
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(error)?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(path.as_os_str().as_encoded_bytes());
    let status = child.wait().map_err(error)?;
    written.map_err(error)?;
    Ok(status.success())
}

fn system_action(op: &str, path: &Path) -> Result<()> {
    let success = match op {
        "reveal" => Command::new("/usr/bin/open")
            .arg("-R")
            .arg(finder_target(path)?)
            .status()
            .map_err(error)?
            .success(),
        "copy" => copy_path(&mut Command::new("/usr/bin/pbcopy"), path)?,
        _ => return Err("不支持的扫描操作".into()),
    };
    if success {
        Ok(())
    } else {
        Err(if op == "copy" {
            "复制路径失败"
        } else {
            "无法在 Finder 中定位"
        }
        .into())
    }
}

fn validate(report: &[Notice], keys: &BTreeSet<Key>) -> Result<()> {
    if keys.is_empty() || report.iter().filter(|n| keys.contains(&n.key)).count() != keys.len() {
        return Err("扫描提示已变化，请重新扫描".into());
    }
    Ok(())
}

fn update(report: &mut Vec<Notice>, keys: &BTreeSet<Key>, ignore: bool, file: &Path) -> Result<()> {
    validate(report, keys)?;
    let mut config = Projects::load(file)?;
    if ignore {
        config.ignored.extend(keys.iter().cloned());
    } else {
        config.ignored.retain(|key| !keys.contains(key));
    }
    config.write(file)?;
    report.retain_mut(|n| {
        n.ignored = config.ignored.contains(&n.key);
        n.ignored || n.detail.is_some()
    });
    Ok(())
}

#[tauri::command]
pub async fn scan_action(
    window: tauri::WebviewWindow,
    op: String,
    keys: BTreeSet<Key>,
) -> Result<Option<Vec<Notice>>> {
    if window.label() != "main" {
        return Err("请在主窗口管理扫描提示".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let report = app.state::<Report>();
        if matches!(op.as_str(), "ignore" | "restore") {
            let file = projects::file(&app)?;
            let jobs = app.state::<Jobs>();
            let _guard = jobs.lock().unwrap();
            let mut items = report.lock().unwrap();
            update(&mut items, &keys, op == "ignore", &file)?;
            projects::mark_changed();
            Ok(Some(items.clone()))
        } else {
            validate(&report.lock().unwrap(), &keys)?;
            if keys.len() != 1 {
                return Err("请选择一条提示".into());
            }
            system_action(&op, &keys.first().unwrap().path)?;
            Ok(None)
        }
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn ignore_restore_and_rediscover() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let file = root.join("projects.json");
        fs::write(&file, r#"{"added":[],"hidden":["other"]}"#).unwrap();
        let web = root.join("demo/web");
        let run = root.join("demo/.run");
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(&run).unwrap();
        let xml = r#"<configuration type="MavenRunConfiguration"><option name="workingDirPath" value="$PROJECT_DIR$/web"/><option name="goals"><option value="tomcat7:run"/></option></configuration>"#;
        for name in ["one.xml", "two.xml"] {
            fs::write(run.join(name), xml).unwrap();
        }
        let jobs = Jobs::default();
        let scan = || crate::collect(&jobs, &root, &file, &Report::default()).unwrap();
        let mut rows = scan();
        assert_eq!(rows.len(), 1);
        let keys = BTreeSet::from([rows[0].key.clone()]);
        update(&mut rows, &keys, true, &file).unwrap();
        assert!(scan()[0].ignored);
        assert!(
            !Projects::load(&file)
                .unwrap()
                .visible(&root, &root.join("other"))
        );
        update(&mut rows, &keys, false, &file).unwrap();
        assert!(!scan()[0].ignored);
        update(&mut rows, &keys, true, &file).unwrap();
        fs::write(
            web.join("pom.xml"),
            "<project><artifactId>web</artifactId></project>",
        )
        .unwrap();
        rows = scan();
        assert!(jobs.lock().unwrap().contains_key("demo/web"));
        assert!(rows[0].ignored && rows[0].detail.is_none());
        update(&mut rows, &keys, false, &file).unwrap();
        assert!(rows.is_empty() && scan().is_empty());
        assert_eq!(fs::read_to_string(run.join("one.xml")).unwrap(), xml);
    }

    #[test]
    fn ignores_are_scoped_and_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join("projects.json");
        fs::write(&file, "[]").unwrap();
        let mut rows = notices(
            dir,
            &Projects::default(),
            vec![
                Diagnostic::new(dir, "原因一", ""),
                Diagnostic::new(dir, "原因二", ""),
                Diagnostic::new(dir.join("web"), "原因一", ""),
            ],
        );
        let first = BTreeSet::from([rows[0].key.clone()]);
        update(&mut rows, &first, true, &file).unwrap();
        assert_eq!(rows.iter().filter(|n| n.ignored).count(), 1);
        let all = rows.iter().map(|n| n.key.clone()).collect();
        update(&mut rows, &all, true, &file).unwrap();
        assert_eq!(Projects::load(&file).unwrap().ignored.len(), 3);
        update(&mut rows, &all, false, &file).unwrap();
        assert!(Projects::load(&file).unwrap().ignored.is_empty());
        let unknown = BTreeSet::from([Key {
            path: dir.join("unknown"),
            kind: "原因一".into(),
        }]);
        assert!(validate(&rows, &unknown).is_err());
        fs::write(&file, "{").unwrap();
        assert!(update(&mut rows, &all, true, &file).is_err());
        assert!(rows.iter().all(|n| !n.ignored));
        assert_eq!(fs::read_to_string(file).unwrap(), "{");
    }

    #[test]
    fn locate_and_copy_exact_path() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("示例 项目：A");
        fs::create_dir(&dir).unwrap();
        let missing = dir.join("missing/web");
        assert_eq!(finder_target(&missing).unwrap(), dir);
        assert_eq!(finder_target(&dir).unwrap(), dir);
        assert!(finder_target(Path::new("relative")).is_err());
        let output = dir.join("copied");
        let mut sink = Command::new("/usr/bin/tee");
        sink.arg(&output).stdout(Stdio::null());
        assert!(copy_path(&mut sink, &missing).unwrap());
        assert_eq!(
            fs::read_to_string(&output).unwrap(),
            missing.to_str().unwrap()
        );
        assert_eq!(finder_target(&output).unwrap(), output);
        assert!(!copy_path(&mut Command::new("/usr/bin/false"), &missing).unwrap_or(false));
    }
}
