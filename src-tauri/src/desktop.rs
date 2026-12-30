use crate::{Jobs, error, preferences, process, projects};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_notification::NotificationExt;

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
    display_name: String,
    port: Option<u16>,
    status: String,
    busy: bool,
    has_url: bool,
}

fn path_segments(raw: &str) -> Vec<&str> {
    raw.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
}

fn is_abs_display(raw: &str) -> bool {
    Path::new(raw).is_absolute()
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || (raw.len() >= 3
            && raw.as_bytes()[0].is_ascii_alphabetic()
            && raw.as_bytes()[1] == b':'
            && matches!(raw.as_bytes()[2], b'/' | b'\\'))
}

fn project_base_name<'a>(project: &'a str, segs: &[&'a str]) -> &'a str {
    if is_abs_display(project) {
        segs.last().copied().unwrap_or(project)
    } else {
        project
    }
}

fn format_tray_labels(items: &[(String, String)]) -> HashMap<String, String> {
    let mut base_projects: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut module_names: HashMap<(&str, &str), usize> = HashMap::new();
    let parsed: Vec<(&str, &str, Vec<&str>, &str)> = items
        .iter()
        .map(|(id, project)| {
            let segs = path_segments(project);
            let p_base = project_base_name(project, &segs);
            let m_base = path_segments(id).last().copied().unwrap_or(id.as_str());
            base_projects
                .entry(p_base)
                .or_default()
                .insert(project.as_str());
            *module_names.entry((project.as_str(), m_base)).or_insert(0) += 1;
            (id.as_str(), project.as_str(), segs, m_base)
        })
        .collect();

    parsed
        .into_iter()
        .map(|(id, project, segs, m_base)| {
            let p_base = project_base_name(project, &segs);
            let p_label = if is_abs_display(project)
                && base_projects.get(p_base).is_some_and(|s| s.len() > 1)
                && segs.len() >= 2
            {
                format!("{p_base} · {}", segs[segs.len() - 2])
            } else {
                p_base.to_owned()
            };
            let display = if id == project {
                p_label
            } else {
                let m_label = if module_names
                    .get(&(project, m_base))
                    .is_some_and(|&count| count > 1)
                {
                    id.strip_prefix(project)
                        .map(|s| s.trim_start_matches(['/', '\\']))
                        .filter(|s| !s.is_empty())
                        .map(|s| s.replace('\\', "/"))
                        .unwrap_or_else(|| m_base.to_owned())
                } else {
                    m_base.to_owned()
                };
                format!("{p_label} · {m_label}")
            };
            (id.to_owned(), display)
        })
        .collect()
}

fn truncate_notice_body(detail: &str) -> String {
    let first = detail.lines().next().unwrap_or(detail).trim();
    const MAX_CHARS: usize = 200;
    if first.chars().count() <= MAX_CHARS {
        first.to_owned()
    } else {
        let mut s: String = first.chars().take(MAX_CHARS).collect();
        s.push('…');
        s
    }
}

fn notify_tray_error(app: &AppHandle, title: &str, detail: &str) {
    eprintln!("{title}：{detail}");
    let body = truncate_notice_body(detail);
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("托盘错误通知发送失败：{e}");
    }
}

fn active_service_count(app: &AppHandle) -> usize {
    let Some(jobs) = app.try_state::<Jobs>() else {
        return 0;
    };
    let mut count = 0;
    for j in jobs.lock().unwrap().values_mut() {
        j.refresh();
        if j.active() {
            count += 1;
        }
    }
    count
}

fn tray_display_name(jobs: &Jobs, module_id: &str) -> String {
    let pairs: Vec<(String, String)> = {
        let entries = jobs.lock().unwrap();
        entries
            .iter()
            .filter(|(id, j)| j.active() || id.as_str() == module_id)
            .map(|(id, j)| (id.clone(), j.module.project.clone()))
            .collect()
    };
    format_tray_labels(&pairs)
        .remove(module_id)
        .unwrap_or_else(|| {
            path_segments(module_id)
                .last()
                .copied()
                .unwrap_or(module_id)
                .to_owned()
        })
}

fn collect_active_items(app: &AppHandle) -> Vec<ActiveTrayItem> {
    let Some(jobs) = app.try_state::<Jobs>() else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    let entries = jobs.lock().unwrap();
    for (id, j) in entries.iter() {
        if !j.active() {
            continue;
        }
        let out = j.output.lock().unwrap();
        let status = j.status_label(&out);
        raw.push((
            id.clone(),
            j.module.project.clone(),
            j.module.port,
            status.to_owned(),
            j.busy,
            !j.busy && status == "运行中" && out.url.is_some(),
        ));
    }
    let pairs: Vec<(String, String)> = raw
        .iter()
        .map(|(id, project, ..)| (id.clone(), project.clone()))
        .collect();
    let labels = format_tray_labels(&pairs);
    let mut list: Vec<ActiveTrayItem> = raw
        .into_iter()
        .map(|(id, _, port, status, busy, has_url)| {
            let display_name = labels.get(&id).cloned().unwrap_or_else(|| id.clone());
            ActiveTrayItem {
                id,
                display_name,
                port,
                status,
                busy,
                has_url,
            }
        })
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}

fn escape_tray_menu_text(text: &str) -> String {
    #[cfg(windows)]
    {
        text.replace('&', "&&")
    }
    #[cfg(not(windows))]
    {
        text.to_owned()
    }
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
            let port_text = item
                .port
                .map(|p| format!(" :{p}"))
                .unwrap_or_else(|| " · 端口待定".into());
            let label = escape_tray_menu_text(&format!(
                "{}{} · {}",
                item.display_name, port_text, item.status
            ));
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
        let stop_all_title = if active.len() > 1 {
            format!("停止全部 {} 个服务…", active.len())
        } else {
            "停止全部服务".into()
        };
        builder = builder.text("stop_all", stop_all_title);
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
        fp.push_str(&item.display_name);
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
    let updated = build_tray_menu(app, &quick_title, &active)
        .and_then(|menu| tray.set_menu(Some(menu)))
        .is_ok();
    let tooltip = if active.is_empty() {
        "QuickLauncher".to_owned()
    } else {
        format!("QuickLauncher · {} 个服务运行中", active.len())
    };
    let _ = tray.set_tooltip(Some(&tooltip));
    if updated {
        *last = fp;
    }
}

fn run_tray_stop_all(app: AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = app.state::<Jobs>();
        if let Err(e) = process::stop_all(&jobs) {
            notify_tray_error(&app, "停止全部服务失败", &e);
        }
        sync_tray(&app);
    });
}

fn handle_tray_menu(app: &AppHandle, id: &str) {
    match id {
        "settings" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = open_settings(app.clone()).await {
                    notify_tray_error(&app, "无法打开设置", &e);
                }
            });
        }
        "main" => show(app, "main"),
        "quick" => show(app, "quick"),
        "exit" => app.exit(0),
        "stop_all" => {
            static ASKING_STOP_ALL: AtomicBool = AtomicBool::new(false);
            let count = active_service_count(app);
            if count <= 1 {
                run_tray_stop_all(app.clone());
                return;
            }
            if ASKING_STOP_ALL.swap(true, Ordering::AcqRel) {
                return;
            }
            let handle = app.clone();
            app.dialog()
                .message(format!("确定停止全部 {count} 个正在运行的服务吗？"))
                .title("停止全部服务")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "全部停止".into(),
                    "取消".into(),
                ))
                .show(move |yes| {
                    ASKING_STOP_ALL.store(false, Ordering::Release);
                    if yes {
                        run_tray_stop_all(handle);
                    }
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
                    if let Err(e) = crate::open_module_browser(&jobs, &module_id) {
                        let display = tray_display_name(&jobs, &module_id);
                        notify_tray_error(&app, "打开浏览器失败", &format!("{display}：{e}"));
                    }
                    sync_tray(&app);
                    return;
                }
                if op == "stop" || op == "restart" {
                    let instance = {
                        let entries = jobs.lock().unwrap();
                        entries.get(&module_id).and_then(|j| j.instance)
                    };
                    if let Err(e) = crate::run_job_action_with_notify(
                        &app,
                        &module_id,
                        &op,
                        instance,
                        None,
                        false,
                    ) {
                        let display = tray_display_name(&jobs, &module_id);
                        let title = if op == "stop" {
                            "停止服务失败"
                        } else {
                            "重启服务失败"
                        };
                        notify_tray_error(&app, title, &format!("{display}：{e}"));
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

    #[test]
    fn tray_labels_disambiguate_projects_and_submodules() {
        let labels = format_tray_labels(&[
            ("Demo/admin/web".into(), "Demo".into()),
            ("Demo/public/web".into(), "Demo".into()),
            ("C:\\work\\Alpha\\app".into(), "C:\\work\\Alpha".into()),
            ("C:\\other\\Alpha\\app".into(), "C:\\other\\Alpha".into()),
            ("C:\\solo\\standalone".into(), "C:\\solo\\standalone".into()),
            ("C:\\work\\web".into(), "C:\\work\\web".into()),
            ("C:\\other\\web".into(), "C:\\other\\web".into()),
        ]);
        assert_eq!(labels["Demo/admin/web"], "Demo · admin/web");
        assert_eq!(labels["Demo/public/web"], "Demo · public/web");
        assert_eq!(labels["C:\\work\\Alpha\\app"], "Alpha · work · app");
        assert_eq!(labels["C:\\other\\Alpha\\app"], "Alpha · other · app");
        assert_eq!(labels["C:\\solo\\standalone"], "standalone");
        assert_eq!(labels["C:\\work\\web"], "web · work");
        assert_eq!(labels["C:\\other\\web"], "web · other");

        assert_eq!(truncate_notice_body("第一行错误\n第二行堆栈"), "第一行错误");
        let long = "测".repeat(250);
        let cut = truncate_notice_body(&long);
        assert_eq!(cut.chars().count(), 201);
        assert!(cut.ends_with('…'));

        #[cfg(windows)]
        assert_eq!(escape_tray_menu_text("A&B · web"), "A&&B · web");
        #[cfg(not(windows))]
        assert_eq!(escape_tray_menu_text("A&B · web"), "A&B · web");
    }
}
