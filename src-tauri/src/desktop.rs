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
    window.hide().map_err(|e| e.to_string())
}
pub fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let registered = app
        .global_shortcut()
        .on_shortcut("Alt+Space", |app, _, event| {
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
        });
    let title = match registered {
        Ok(()) => "快捷启动        ⌥ 空格",
        Err(e) => {
            eprintln!("注册快捷键失败：{e}");
            "快捷启动（快捷键不可用）"
        }
    };
    let menu = MenuBuilder::new(app)
        .text("quick", title)
        .text("main", "打开主窗口")
        .separator()
        .text("exit", "退出 QuickLauncher 并停止服务")
        .build()?;
    TrayIconBuilder::new()
        .icon_templated(Image::from_bytes(include_bytes!("../icons/tray.png"))?)
        .tooltip("QuickLauncher")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "main" => show(app, "main"),
            "quick" => show(app, "quick"),
            "exit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}
pub fn window_event(window: &tauri::Window, event: &WindowEvent) {
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let _ = window.hide();
        }
        WindowEvent::Focused(false) if window.label() == "quick" => {
            let _ = window.hide();
        }
        _ => {}
    }
}
