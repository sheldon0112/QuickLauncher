use crate::{Jobs, error, platform, preferences, process, projects};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{
    AppHandle, Manager, WindowEvent,
    image::Image,
    menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder},
    tray::TrayIconBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

const TRAY_ID: &str = "main-tray";
static TRAY_FINGERPRINT: Mutex<String> = Mutex::new(String::new());

pub fn show(app: &AppHandle, label: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        if label == "quick" {
            let _ = w.eval("window.dispatchEvent(new Event('quick-open'))");
        }
    }
}

#[tauri::command]
pub fn quick(app: AppHandle) {
    show(&app, "quick");
}

#[tauri::command]
pub fn dismiss(window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "settings" {
        return window.destroy().map_err(error);
    }
    window.hide().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn open_settings(app: AppHandle) -> crate::Result<()> {
    if let Some(quick) = app.get_webview_window("quick") {
        let _ = quick.hide();
    }
    if app.get_webview_window("settings").is_some() {
        show(&app, "settings");
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(
        &app,
        "settings",
        tauri::WebviewUrl::App("index.html?settings".into()),
    )
    .title("QuickLauncher 设置")
    .inner_size(720., 520.)
    .min_inner_size(650., 480.)
    .center()
    .build()
    .map_err(error)?;
    Ok(())
}

#[tauri::command]
pub fn show_logs(
    app: AppHandle,
    window: tauri::WebviewWindow,
    id: String,
    diagnosis: Option<bool>,
) -> crate::Result<()> {
    if window.label() != "quick" {
        return Err("仅可从快捷窗口定位日志".into());
    }
    if !app.state::<Jobs>().lock().unwrap().contains_key(&id) {
        return Err("应用已移除".into());
    }
    let main = app.get_webview_window("main").ok_or("主窗口不可用")?;
    show(&app, "main");
    let detail = if diagnosis == Some(true) {
        serde_json::json!({ "id": id, "diagnosis": true })
    } else {
        serde_json::Value::String(id)
    };
    main.eval(format!(
        "window.dispatchEvent(new CustomEvent('show-logs',{{detail:{detail}}}))"
    ))
    .map_err(error)
}

#[tauri::command]
pub fn request_update_check(app: AppHandle, window: tauri::WebviewWindow) -> crate::Result<()> {
    if window.label() != "settings" {
        return Err("请从设置窗口检查更新".into());
    }
    let main = app.get_webview_window("main").ok_or("主窗口不可用")?;
    show(&app, "main");
    main.eval("window.dispatchEvent(new Event('check-update'))")
        .map_err(error)
}

pub fn quick_menu_title(shortcut: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let display = shortcut
            .replace("Ctrl", "⌃")
            .replace("Alt", "⌥")
            .replace("Shift", "⇧")
            .replace("Super", "⌘")
            .replace('+', " ");
        format!("快捷启动        {display}")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let display = shortcut.replace("Super", "Win");
        format!("快捷启动    {display}")
    }
}

pub fn confirm_exit(app: &AppHandle, api: &tauri::ExitRequestApi) {
    static CONFIRMED: AtomicBool = AtomicBool::new(false);
    static ASKING: AtomicBool = AtomicBool::new(false);
    if CONFIRMED.load(Ordering::Acquire)
        || !preferences::current(app).confirm_exit
        || !app.state::<Jobs>().lock().unwrap().values_mut().any(|j| {
            j.refresh();
            j.active()
        })
    {
        return;
    }
    api.prevent_exit();
    if ASKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let handle = app.clone();
    app.dialog()
        .message("退出将停止 QuickLauncher 正在管理的服务，确定退出吗？")
        .title("退出 QuickLauncher")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "停止并退出".into(),
            "取消".into(),
        ))
        .show(move |yes| {
            ASKING.store(false, Ordering::Release);
            if yes {
                CONFIRMED.store(true, Ordering::Release);
                handle.exit(0);
            }
        });
}

pub fn register(app: &AppHandle, shortcut: &str) -> crate::Result<()> {
    app.global_shortcut()
        .on_shortcut(shortcut, |app, _, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(w) = app.get_webview_window("quick")
                    && w.is_focused().unwrap_or(false)
                    && w.is_visible().unwrap_or(false)
                {
                    let _ = w.hide();
                } else {
                    show(app, "quick");
                }
            }
        })
        .map_err(error)
}

struct ActiveTrayItem {
    id: String,
    short_name: String,
    port: Option<u16>,
    status: String,
    busy: bool,
    has_url: bool,
}

fn collect_active_items(app: &AppHandle) -> Vec<ActiveTrayItem> {
    let Some(jobs) = app.try_state::<Jobs>() else {
        return Vec::new();
    };
    let mut list = Vec::new();
    let entries = jobs.lock().unwrap();
    for (id, j) in entries.iter() {
        if !j.active() {
            continue;
        }
        let out = j.output.lock().unwrap();
        let status = j.status_label(&out);
        let short_name = id
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(id.as_str())
            .to_owned();
        list.push(ActiveTrayItem {
            id: id.clone(),
            short_name,
            port: j.module.port,
            status: status.into(),
            busy: j.busy,
            has_url: out.url.is_some() && out.ready,
        });
    }
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

fn build_tray_menu(
    app: &AppHandle,
    quick_title: &str,
    active: &[ActiveTrayItem],
) -> tauri::Result<Menu<tauri::Wry>> {
    let mut builder = MenuBuilder::new(app)
        .text("quick", quick_title)
        .text("main", "打开主窗口")
        .text("settings", "设置…")
        .separator();

    if active.is_empty() {
        let empty = MenuItemBuilder::with_id("status_empty", "暂无运行中的服务")
            .enabled(false)
            .build(app)?;
        builder = builder.item(&empty);
    } else {
        let header =
            MenuItemBuilder::with_id("status_count", format!("运行中服务（{}）", active.len()))
                .enabled(false)
                .build(app)?;
        builder = builder.item(&header);
        for item in active.iter().take(8) {
            let port_text = item.port.map(|p| format!(" :{p}")).unwrap_or_default();
            let label = format!("{}{} · {}", item.short_name, port_text, item.status);
            let open_browser =
                MenuItemBuilder::with_id(format!("svc:browser:{}", item.id), "打开浏览器")
                    .enabled(item.has_url)
                    .build(app)?;
            let restart = MenuItemBuilder::with_id(format!("svc:restart:{}", item.id), "重启")
                .enabled(!item.busy)
                .build(app)?;
            let stop = MenuItemBuilder::with_id(format!("svc:stop:{}", item.id), "停止")
                .enabled(!item.busy)
                .build(app)?;
            let sub = SubmenuBuilder::new(app, label)
                .item(&open_browser)
                .item(&restart)
                .item(&stop)
                .build()?;
            builder = builder.item(&sub);
        }
        if active.len() > 8 {
            let more = MenuItemBuilder::with_id(
                "status_more",
                format!("… 其余 {} 个请在主窗口查看", active.len() - 8),
            )
            .enabled(false)
            .build(app)?;
            builder = builder.item(&more);
        }
        builder = builder.text("stop_all", "停止全部服务");
    }

    builder
        .separator()
        .text("exit", "退出 QuickLauncher 并停止服务")
        .build()
}

pub fn sync_tray(app: &AppHandle) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let shortcut = preferences::current(app).shortcut;
    let quick_title = if app.global_shortcut().is_registered(shortcut.as_str()) {
        quick_menu_title(&shortcut)
    } else {
        "快捷启动（快捷键不可用）".to_string()
    };
    let active = collect_active_items(app);
    let mut fp = quick_title.clone();
    for item in &active {
        fp.push('|');
        fp.push_str(&item.id);
        fp.push(':');
        fp.push_str(&item.status);
        fp.push(':');
        if let Some(p) = item.port {
            fp.push_str(&p.to_string());
        }
        fp.push(':');
        fp.push(if item.busy { '1' } else { '0' });
        fp.push(if item.has_url { '1' } else { '0' });
    }
    let mut last = TRAY_FINGERPRINT.lock().unwrap();
    if *last == fp {
        return;
    }
    if let Ok(menu) = build_tray_menu(app, &quick_title, &active) {
        let _ = tray.set_menu(Some(menu));
    }
    let tooltip = if active.is_empty() {
        "QuickLauncher".to_owned()
    } else {
        format!("QuickLauncher · {} 个服务运行中", active.len())
    };
    let _ = tray.set_tooltip(Some(&tooltip));
    *last = fp;
}

fn handle_tray_menu(app: &AppHandle, id: &str) {
    match id {
        "settings" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = open_settings(app).await {
                    eprintln!("{e}");
                }
            });
        }
        "main" => show(app, "main"),
        "quick" => show(app, "quick"),
        "exit" => app.exit(0),
        "stop_all" => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let jobs = app.state::<Jobs>();
                if let Err(e) = process::stop_all(&jobs) {
                    eprintln!("托盘停止全部服务失败：{e}");
                }
                sync_tray(&app);
            });
        }
        rest if rest.starts_with("svc:") => {
            let mut parts = rest.splitn(3, ':');
            let _ = parts.next();
            let Some(op) = parts.next() else { return };
            let Some(module_id) = parts.next() else {
                return;
            };
            let op = op.to_owned();
            let module_id = module_id.to_owned();
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let jobs = app.state::<Jobs>();
                if op == "browser" {
                    let url = {
                        let entries = jobs.lock().unwrap();
                        entries.get(&module_id).and_then(|j| {
                            j.child
                                .is_some()
                                .then(|| j.output.lock().unwrap().url.clone())
                                .flatten()
                        })
                    };
                    if let Some(url) = url {
                        let _ = platform::open_url(&url);
                    }
                    return;
                }
                if op == "stop" || op == "restart" {
                    let instance = {
                        let entries = jobs.lock().unwrap();
                        entries.get(&module_id).and_then(|j| j.instance)
                    };
                    if let Err(e) = crate::run_job_action(&app, &module_id, &op, instance, None) {
                        eprintln!("托盘执行 {op} ({module_id}) 失败：{e}");
                    }
                }
            });
        }
        _ => {}
    }
}

pub(crate) fn create_startup_windows<R: tauri::Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    for window_config in &app.config().app.windows {
        if matches!(window_config.label.as_str(), "main" | "quick")
            && app.get_webview_window(&window_config.label).is_none()
        {
            tauri::WebviewWindowBuilder::from_config(app, window_config)?.build()?;
        }
    }
    Ok(())
}

pub fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let prefs = preferences::load(&projects::file(app.handle())?.with_file_name("settings.json"))
        .unwrap_or_else(|e| {
            eprintln!("设置读取失败：{e}");
            preferences::Preferences::default()
        });
    let title = if register(app.handle(), &prefs.shortcut).is_ok() {
        quick_menu_title(&prefs.shortcut)
    } else {
        "快捷启动（快捷键不可用）".to_string()
    };
    let silent = prefs.silent;
    preferences::set(app.handle(), prefs);
    create_startup_windows(app.handle())?;

    let menu = build_tray_menu(app.handle(), &title, &[])?;
    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("QuickLauncher")
        .menu(&menu)
        .on_menu_event(|app, event| handle_tray_menu(app, event.id.as_ref()));

    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(Image::from_bytes(include_bytes!("../icons/tray.png"))?);

    #[cfg(not(target_os = "macos"))]
    let builder = builder
        .icon(Image::from_bytes(include_bytes!("../icons/icon.png"))?)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle(), "main");
            }
        });

    builder.build(app)?;
    if !silent {
        show(app.handle(), "main");
    }
    preferences::monitor(app.handle().clone());
    Ok(())
}

pub fn window_event(window: &tauri::Window, event: &WindowEvent) {
    match event {
        WindowEvent::CloseRequested { api, .. } if window.label() != "settings" => {
            api.prevent_close();
            let _ = window.hide();
        }
        WindowEvent::Focused(false)
            if window.label() == "quick" && preferences::current(window.app_handle()).hide_blur =>
        {
            let _ = window.hide();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_creates_only_main_and_quick_after_store_init() {
        let config: tauri::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let labels: Vec<&str> = config
            .app
            .windows
            .iter()
            .map(|w| w.label.as_str())
            .collect();
        assert_eq!(labels, ["main", "quick"]);
        assert!(
            config.app.windows.iter().all(|w| !w.create),
            "配置窗口必须声明 create: false，避免 Windows WebView2 在 desktop::setup 前泵消息触发早期 IPC"
        );

        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        let mut windows = config.app.windows;
        let mut on_demand = windows[0].clone();
        on_demand.label = "settings".into();
        on_demand.create = false;
        windows.push(on_demand);
        context.config_mut().app.windows = windows;

        let app = tauri::test::mock_builder()
            .manage(preferences::Store::default())
            .build(context)
            .unwrap();
        assert!(app.get_webview_window("main").is_none());
        assert!(app.get_webview_window("quick").is_none());

        let mut custom = preferences::Preferences::default();
        custom.silent = true;
        custom.hide_blur = false;
        preferences::set(app.handle(), custom.clone());
        create_startup_windows(app.handle()).unwrap();
        create_startup_windows(app.handle()).unwrap();

        assert!(app.get_webview_window("main").is_some());
        assert!(app.get_webview_window("quick").is_some());
        assert!(app.get_webview_window("settings").is_none());
        assert_eq!(preferences::current(app.handle()), custom);
    }
}
