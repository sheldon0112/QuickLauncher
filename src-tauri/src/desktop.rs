use crate::{Jobs, error, preferences, projects};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{
    AppHandle, Manager, WindowEvent, image::Image, menu::MenuBuilder, tray::TrayIconBuilder,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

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
pub fn show_logs(app: AppHandle, window: tauri::WebviewWindow, id: String) -> crate::Result<()> {
    if window.label() != "quick" {
        return Err("仅可从快捷窗口定位日志".into());
    }
    if !app.state::<Jobs>().lock().unwrap().contains_key(&id) {
        return Err("应用已移除".into());
    }
    let main = app.get_webview_window("main").ok_or("主窗口不可用")?;
    show(&app, "main");
    let id = serde_json::to_string(&id).map_err(error)?;
    main.eval(format!(
        "window.dispatchEvent(new CustomEvent('show-logs',{{detail:{id}}}))"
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
    let quick_item = tauri::menu::MenuItem::with_id(app, "quick", title, true, None::<&str>)?;
    let silent = prefs.silent;
    app.manage(preferences::Store::new(prefs));
    let menu = MenuBuilder::new(app)
        .item(&quick_item)
        .text("main", "打开主窗口")
        .text("settings", "设置…")
        .separator()
        .text("exit", "退出 QuickLauncher 并停止服务")
        .build()?;

    app.manage(quick_item);
    let builder = TrayIconBuilder::new()
        .tooltip("QuickLauncher")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id.as_ref() {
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
            _ => {}
        });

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
