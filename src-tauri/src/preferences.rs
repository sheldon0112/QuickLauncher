use crate::{Jobs, Result, desktop, error, projects};
use quicklauncher::toolchain::Toolchain;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};
use tauri_plugin_notification::NotificationExt;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub shortcut: String,
    pub silent: bool,
    pub confirm_exit: bool,
    pub hide_blur: bool,
    hide_success: bool,
    clear_query: bool,
    scope: String,
    sort: String,
    running_action: String,
    font_size: u8,
    wrap: bool,
    highlight: bool,
    level: String,
    auto_update: bool,
    notify_ready: bool,
    notify_failure: bool,
    notify_exit: bool,
    pub auto_build_deps: bool,
    pub default_jdk: Option<PathBuf>,
    pub default_maven: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            shortcut: if cfg!(target_os = "macos") {
                "Alt+Space"
            } else {
                "Ctrl+Alt+Space"
            }
            .into(),
            silent: false,
            confirm_exit: true,
            hide_blur: true,
            hide_success: true,
            clear_query: true,
            scope: "all".into(),
            sort: "current".into(),
            running_action: "restart".into(),
            font_size: 12,
            wrap: true,
            highlight: true,
            level: "all".into(),
            auto_update: true,
            notify_ready: true,
            notify_failure: true,
            notify_exit: true,
            auto_build_deps: true,
            default_jdk: None,
            default_maven: None,
        }
    }
}

fn normalize_jdk_path(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "macos")]
    if path.join("Contents/Home/bin/javac").is_file() {
        return path.join("Contents/Home");
    }
    path
}

fn trim_optional_path(path: Option<PathBuf>) -> Option<PathBuf> {
    let p = path?;
    if let Some(s) = p.to_str() {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    } else {
        (!p.as_os_str().is_empty()).then_some(p)
    }
}

impl Preferences {
    pub fn default_tools(&self) -> Toolchain {
        Toolchain {
            jdk: self.default_jdk.clone(),
            maven: self.default_maven.clone(),
            maven_settings: None,
        }
    }

    fn normalize(&mut self) {
        self.default_jdk = trim_optional_path(self.default_jdk.take()).map(normalize_jdk_path);
        self.default_maven = trim_optional_path(self.default_maven.take());
    }

    fn validate_tools(&self) -> Result<()> {
        if let Some(ref jdk) = self.default_jdk
            && !quicklauncher::toolchain::has_jdk(jdk)
        {
            return Err(format!(
                "默认 JDK 目录无效（缺少可执行的 java/javac）：{}",
                jdk.display()
            ));
        }
        if let Some(ref maven) = self.default_maven
            && !quicklauncher::toolchain::has_maven(maven)
        {
            return Err(format!(
                "默认 Maven 目录无效（缺少可执行的 mvn）：{}",
                maven.display()
            ));
        }
        Ok(())
    }
    fn validate(&self) -> Result<()> {
        let mut keys = self.shortcut.split('+').collect::<Vec<_>>();
        let key = keys.pop().unwrap_or_default();
        let mut prev_order: Option<usize> = None;
        let mut has_primary_mod = false;
        let valid_mods = keys.iter().all(|k| {
            let order = match *k {
                "Ctrl" => {
                    has_primary_mod = true;
                    0
                }
                "Alt" => {
                    has_primary_mod = true;
                    1
                }
                "Shift" => 2,
                "Super" => {
                    has_primary_mod = true;
                    3
                }
                _ => return false,
            };
            if prev_order.is_some_and(|prev| order <= prev) {
                return false;
            }
            prev_order = Some(order);
            true
        });
        if !(key == "Space" || (key.len() == 1 && key.as_bytes()[0].is_ascii_uppercase()))
            || !has_primary_mod
            || !valid_mods
            || self.shortcut.parse::<Shortcut>().is_err()
        {
            return Err("请选择包含修饰键的有效快捷键".into());
        }
        if !(10..=24).contains(&self.font_size)
            || !matches!(
                self.scope.as_str(),
                "all" | "favorites" | "current" | "running"
            )
            || !matches!(self.sort.as_str(), "current" | "favorites" | "name")
            || !matches!(self.running_action.as_str(), "restart" | "browser" | "logs")
            || !matches!(self.level.as_str(), "all" | "warn" | "error")
        {
            return Err("设置值超出允许范围".into());
        }
        Ok(())
    }
}

pub fn load(path: &Path) -> Result<Preferences> {
    let bytes = match fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Preferences::default()),
        Err(e) => return Err(error(e)),
    };
    let clean = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let mut value: Preferences = serde_json::from_slice(clean).map_err(error)?;
    value.normalize();
    value.validate()?;
    Ok(value)
}

pub type Store = Mutex<Preferences>;

pub fn set<R: tauri::Runtime>(app: &AppHandle<R>, prefs: Preferences) {
    *app.state::<Store>().lock().unwrap() = prefs;
}

pub fn current<R: tauri::Runtime>(app: &AppHandle<R>) -> Preferences {
    app.try_state::<Store>()
        .map(|s| s.lock().unwrap().clone())
        .unwrap_or_default()
}

#[tauri::command]
pub fn preferences(
    app: AppHandle,
    window: WebviewWindow,
    defaults: bool,
) -> Result<(Preferences, bool, bool)> {
    if defaults {
        return Ok((Preferences::default(), false, true));
    }
    let (value, enabled) = if window.label() == "settings" {
        let file = projects::file(&app)?.with_file_name("settings.json");
        // 设置窗口直接返回磁盘上的最新配置，避免修复损坏文件后点击重试仍沿用内存默认值并在保存时覆写。
        let disk =
            load(&file).map_err(|e| format!("无法读取 {}，原文件已保留：{e}", file.display()))?;
        let enabled = app.autolaunch().is_enabled().map_err(error)?;
        (disk, enabled)
    } else {
        (current(&app), false)
    };
    let registered = app.global_shortcut().is_registered(value.shortcut.as_str());
    Ok((value, enabled, registered))
}

fn autostart(app: &AppHandle, on: bool) -> Result<()> {
    let manager = app.autolaunch();
    if on {
        manager.enable()
    } else {
        manager.disable()
    }
    .map_err(|e| format!("无法更改开机启动：{e}"))
}

#[tauri::command]
pub fn save_preferences(
    app: AppHandle,
    window: WebviewWindow,
    mut value: Preferences,
    auto_start: bool,
) -> Result<()> {
    static SAVE_LOCK: Mutex<()> = Mutex::new(());
    if window.label() != "settings" {
        return Err("请在设置窗口保存".into());
    }
    let _guard = SAVE_LOCK.lock().unwrap();
    value.normalize();
    value.validate()?;
    value.validate_tools()?;
    let file = projects::file(&app)?.with_file_name("settings.json");
    load(&file).map_err(|e| format!("无法读取 {}，原文件已保留：{e}", file.display()))?;
    let bytes = serde_json::to_vec_pretty(&value).map_err(error)?;
    let old = current(&app);
    let prev = app.autolaunch().is_enabled().map_err(error)?;
    let changed = old.shortcut != value.shortcut;
    let registered = app.global_shortcut().is_registered(old.shortcut.as_str());
    let need_register = changed || !registered;
    if need_register {
        desktop::register(&app, &value.shortcut)
            .map_err(|e| format!("快捷键不可用，请更换组合：{e}"))?;
    }
    let mut switched = false;
    let mut autostart_changed = false;
    let result = (|| {
        if changed && registered {
            app.global_shortcut()
                .unregister(old.shortcut.as_str())
                .map_err(error)?;
            switched = true;
        }
        if prev != auto_start {
            autostart(&app, auto_start)?;
            autostart_changed = true;
        }
        quicklauncher::atomic_write(&file, &bytes).map_err(error)
    })();
    if let Err(e) = result {
        let mut rollback_errors = Vec::new();
        if need_register && let Err(err) = app.global_shortcut().unregister(value.shortcut.as_str())
        {
            rollback_errors.push(format!("注销新快捷键失败：{err}"));
        }
        if switched && let Err(err) = desktop::register(&app, &old.shortcut) {
            rollback_errors.push(format!("恢复原快捷键失败：{err}"));
        }
        if !rollback_errors.is_empty() {
            desktop::sync_tray(&app);
        }
        if autostart_changed && let Err(err) = autostart(&app, prev) {
            rollback_errors.push(format!("恢复开机启动失败：{err}"));
        }
        if rollback_errors.is_empty() {
            return Err(e);
        }
        return Err(format!(
            "{e}（回滚未完全恢复：{}）",
            rollback_errors.join("；")
        ));
    }
    set(&app, value);
    desktop::sync_tray(&app);
    for label in ["main", "quick"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.eval("window.dispatchEvent(new Event('preferences-changed'))");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Notice {
    Ready,
    Failure,
    Exit,
}

fn format_duration_sec(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

pub fn notify(app: &AppHandle, id: &str, event: Notice, ready_ms: Option<u64>) {
    let p = current(app);
    let title = match event {
        Notice::Ready if p.notify_ready => "启动成功",
        Notice::Failure if p.notify_failure => "启动失败",
        Notice::Exit if p.notify_exit => "服务异常退出",
        _ => return,
    };
    let name = Path::new(id)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let body = match (event, ready_ms) {
        (Notice::Ready, Some(ms)) => format!("{name}（耗时 {}）", format_duration_sec(ms)),
        _ => name.to_string(),
    };
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("通知发送失败：{e}");
    }
}

pub fn monitor(app: AppHandle) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let mut events = Vec::new();
            for (id, job) in app.state::<Jobs>().lock().unwrap().iter_mut() {
                if job.busy {
                    continue;
                }
                job.refresh();
                let mut out = job.output.lock().unwrap();
                if (job.child.is_some() || out.exited)
                    && let Some(event) = out.notice()
                {
                    events.push((id.clone(), event, out.ready_ms));
                }
            }
            for (id, event, ready_ms) in events {
                notify(&app, &id, event, ready_ms);
            }
            desktop::sync_tray(&app);
        }
    });
}

impl crate::Output {
    pub fn notice(&mut self) -> Option<Notice> {
        let crashed = self.exited || self.process_issue == Some(crate::process::RESIDUAL_ISSUE);
        // 首次就绪前已触发失败（如 Context startup failed 早于 Starting ProtocolHandler）优先报启动失败；
        // 已发出就绪通知后运行中再命中失败关键词不误报启动失败，也不吞掉后续异常退出通知。
        let next = if self.ready {
            if crashed {
                Notice::Exit
            } else if self.failed && self.notified.is_none() {
                Notice::Failure
            } else {
                Notice::Ready
            }
        } else if crashed || self.failed {
            Notice::Failure
        } else {
            return None;
        };
        if self.notified == Some(next)
            || matches!(self.notified, Some(Notice::Exit | Notice::Failure))
        {
            return None;
        }
        self.notified = Some(next);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_round_trip_and_preserve_broken_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(load(&path).unwrap(), Preferences::default());
        fs::write(
            &path,
            br#"{"fontSize":18,"shortcut":"Ctrl+Alt+K","silent":true}"#,
        )
        .unwrap();
        let prefs = load(&path).unwrap();
        assert_eq!(prefs.font_size, 18);
        assert!(prefs.silent && prefs.auto_update && prefs.wrap && prefs.auto_build_deps);
        quicklauncher::atomic_write(&path, &serde_json::to_vec(&prefs).unwrap()).unwrap();
        assert_eq!(load(&path).unwrap(), prefs);
        fs::write(&path, b"{broken").unwrap();
        assert!(load(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
    }

    #[test]
    fn settings_validate_ranges_and_shortcuts() {
        Preferences::default().validate().unwrap();
        for json in [
            r#"{"fontSize":9}"#,
            r#"{"fontSize":25}"#,
            r#"{"shortcut":"K"}"#,
            r#"{"shortcut":"Shift+Space"}"#,
            r#"{"shortcut":"Ctrl+Ctrl+K"}"#,
            r#"{"shortcut":"Alt+Ctrl+Space"}"#,
            r#"{"scope":"other"}"#,
            r#"{"runningAction":"stop"}"#,
            r#"{"level":"other"}"#,
        ] {
            assert!(
                serde_json::from_str::<Preferences>(json)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }

    #[test]
    fn notice_is_once_per_transition() {
        let mut out = crate::Output::default();
        assert_eq!(out.notice(), None);
        out.ready = true;
        assert_eq!(out.notice(), Some(Notice::Ready));
        // 运行中命中错误关键词不误报启动失败，也不吞掉后续异常退出通知。
        out.failed = true;
        assert_eq!(out.notice(), None);
        out.clear();
        assert_eq!(out.notice(), None);
        out.exited = true;
        assert_eq!(out.notice(), Some(Notice::Exit));
        assert_eq!(out.notice(), None);
        let mut residual_after_ready = crate::Output {
            ready: true,
            ..Default::default()
        };
        assert_eq!(residual_after_ready.notice(), Some(Notice::Ready));
        residual_after_ready.process_issue = Some(crate::process::RESIDUAL_ISSUE);
        assert_eq!(residual_after_ready.notice(), Some(Notice::Exit));
        assert_eq!(residual_after_ready.notice(), None);
        let mut residual_on_start = crate::Output {
            process_issue: Some(crate::process::RESIDUAL_ISSUE),
            ..Default::default()
        };
        assert_eq!(residual_on_start.notice(), Some(Notice::Failure));
        assert_eq!(residual_on_start.notice(), None);
        let mut failed = crate::Output {
            failed: true,
            ..Default::default()
        };
        assert_eq!(failed.notice(), Some(Notice::Failure));
        failed.exited = true;
        assert_eq!(failed.notice(), None);
    }

    #[test]
    fn default_tools_validate_and_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let jdk_dir = dir.join("jdk");
        let mvn_dir = dir.join("mvn");
        fs::create_dir_all(jdk_dir.join("bin")).unwrap();
        fs::create_dir_all(mvn_dir.join("bin")).unwrap();
        #[cfg(unix)]
        {
            for exe in ["java", "javac"] {
                std::os::unix::fs::symlink("/usr/bin/true", jdk_dir.join("bin").join(exe)).unwrap();
            }
            std::os::unix::fs::symlink("/usr/bin/true", mvn_dir.join("bin/mvn")).unwrap();
        }
        #[cfg(windows)]
        {
            for exe in ["java.exe", "javac.exe"] {
                fs::write(jdk_dir.join("bin").join(exe), b"").unwrap();
            }
            fs::write(mvn_dir.join("bin/mvn.cmd"), b"").unwrap();
        }

        let bad = Preferences {
            default_jdk: Some(dir.join("missing")),
            ..Default::default()
        };
        assert!(bad.validate_tools().is_err());

        let mut ok = Preferences {
            default_jdk: Some(jdk_dir.clone()),
            default_maven: Some(mvn_dir.clone()),
            ..Default::default()
        };
        ok.normalize();
        ok.validate_tools().unwrap();
        let path = dir.join("settings.json");
        quicklauncher::atomic_write(&path, &serde_json::to_vec(&ok).unwrap()).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            loaded.default_tools().jdk.as_deref(),
            Some(jdk_dir.as_path())
        );
        assert_eq!(
            loaded.default_tools().maven.as_deref(),
            Some(mvn_dir.as_path())
        );
    }

    #[test]
    fn store_set_updates_managed_state_and_unmanaged_current_falls_back() {
        let unmanaged = tauri::test::mock_app();
        assert_eq!(current(unmanaged.handle()), Preferences::default());

        let managed = tauri::test::mock_builder()
            .manage(Store::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        assert_eq!(current(managed.handle()), Preferences::default());

        let custom = Preferences {
            font_size: 16,
            silent: true,
            ..Default::default()
        };
        set(managed.handle(), custom.clone());
        assert_eq!(current(managed.handle()), custom);
    }

    #[test]
    fn output_notice_prefers_failure_over_ready_and_load_strips_utf8_bom() {
        let mut out = crate::Output {
            failed: true,
            ready: true,
            ..Default::default()
        };
        assert_eq!(out.notice(), Some(Notice::Failure));
        assert_eq!(out.notice(), None);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut raw = vec![0xEF, 0xBB, 0xBF];
        raw.extend_from_slice(br#"{"fontSize":18,"silent":true}"#);
        fs::write(&path, raw).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.font_size, 18);
        assert!(loaded.silent);

        let mut spaced = Preferences {
            default_jdk: Some(PathBuf::from("   ")),
            default_maven: Some(PathBuf::from("  C:\\Program Files\\Maven  ")),
            ..Default::default()
        };
        spaced.normalize();
        assert_eq!(spaced.default_jdk, None);
        assert_eq!(
            spaced.default_maven,
            Some(PathBuf::from("C:\\Program Files\\Maven"))
        );
    }
}
