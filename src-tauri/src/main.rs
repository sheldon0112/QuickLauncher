#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod desktop;
mod diagnostics;
mod platform;
mod process;
mod projects;
mod tools;
mod updates;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};
use tauri::{Manager, State};
type Result<T> = std::result::Result<T, String>;
type Jobs = Mutex<HashMap<String, Job>>;
#[derive(Clone, Serialize)]
struct Module {
    project: String,
    editable: bool,
    id: String,
    port: Option<u16>,
}
#[derive(Default)]
struct Output {
    lines: VecDeque<String>,
    ready: bool,
    url: Option<String>,
    failed: bool,
    stop_failed: bool,
    process_issue: Option<&'static str>,
}
impl Output {
    fn push_line(&mut self, line: String) {
        if self.lines.len() >= 600 {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }
}
struct Job {
    module: Module,
    path: PathBuf,
    child: Option<process::ManagedProcess>,
    busy: bool,
    instance: Option<u64>,
    pending: Option<u16>,
    output: Arc<Mutex<Output>>,
}
fn pump(pipe: impl Read + Send + 'static, output: Arc<Mutex<Output>>) {
    thread::spawn(move || {
        for bytes in BufReader::new(pipe)
            .split(b'\n')
            .map_while(std::result::Result::ok)
        {
            let line = platform::decode_output_line(&bytes);
            let mut out = output.lock().unwrap();
            if let Some((_, url)) = line.split_once("Running war on http://localhost:") {
                out.url = Some(format!(
                    "http://localhost:{}/",
                    url.trim().trim_end_matches('/')
                ));
            }
            if line.contains("Starting ProtocolHandler") {
                out.ready = true;
            }
            if line.contains("BUILD FAILURE") || line.contains("startup failed") {
                out.failed = true;
            }
            out.push_line(line.chars().take(3000).collect());
        }
    });
}
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
#[derive(Serialize)]
struct Scan {
    modules: Vec<Module>,
    warnings: Vec<diagnostics::Notice>,
    settings: projects::Settings,
    default_root: PathBuf,
}
#[tauri::command]
async fn scan(app: tauri::AppHandle, cached: Option<bool>) -> Result<Scan> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = quicklauncher::desktop_root().map_err(error)?;
        let jobs = app.state::<Jobs>();
        let (warnings, settings) = load_catalog(
            &jobs,
            &root,
            &projects::file(&app)?,
            &app.state::<diagnostics::Report>(),
            cached.unwrap_or(false),
        )?;
        Ok(Scan {
            modules: modules(jobs),
            warnings,
            settings,
            default_root: root,
        })
    })
    .await
    .map_err(error)?
}
#[cfg(test)]
fn collect(
    jobs: &Jobs,
    root: &std::path::Path,
    file: &std::path::Path,
    report: &diagnostics::Report,
) -> Result<Vec<diagnostics::Notice>> {
    load_catalog(jobs, root, file, report, false).map(|(warnings, _)| warnings)
}

fn load_catalog(
    jobs: &Jobs,
    root: &std::path::Path,
    file: &std::path::Path,
    report: &diagnostics::Report,
    cached: bool,
) -> Result<(Vec<diagnostics::Notice>, projects::Settings)> {
    use std::sync::atomic::Ordering;
    let revision = projects::REVISION.load(Ordering::SeqCst);
    let config = projects::Projects::load(file).map_err(|e| format!("{}：{e}", file.display()))?;
    let mut catalog = catalog::Catalog::load(&config, root, file, cached);
    if revision != projects::REVISION.load(Ordering::SeqCst) {
        return Err("项目配置已变化，请重新扫描".into());
    }
    if let Err(e) = catalog.save(file) {
        catalog.warnings.push(quicklauncher::Diagnostic::new(
            file.with_file_name("scan-cache.json"),
            "项目缓存写入失败",
            e,
        ));
    }
    let candidates = catalog.modules;
    let warnings = catalog.warnings;
    let warnings = diagnostics::notices(root, &config, warnings);
    let mut entries = jobs.lock().unwrap();
    if revision != projects::REVISION.load(Ordering::SeqCst) {
        return Err("项目配置已变化，请重新扫描".into());
    }
    entries.retain(|id, j| j.active() || candidates.contains_key(id));
    for (id, (module, path)) in candidates {
        entries
            .entry(id)
            .and_modify(|j| {
                if !j.active() {
                    j.module = module.clone();
                    j.path = path.clone();
                }
            })
            .or_insert(Job {
                module,
                path,
                child: None,
                busy: false,
                instance: None,
                pending: None,
                output: Default::default(),
            });
    }
    *report.lock().unwrap() = warnings.clone();
    Ok((warnings, catalog.settings))
}
#[tauri::command]
fn modules(jobs: State<'_, Jobs>) -> Vec<Module> {
    let mut list: Vec<_> = jobs
        .lock()
        .unwrap()
        .values()
        .map(|j| j.module.clone())
        .collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    list
}
#[derive(Serialize)]
struct Snapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog: Option<Vec<Module>>,
    ports: HashMap<String, Option<u16>>,
    instances: HashMap<String, u64>,
    states: HashMap<String, String>,
    lines: Vec<String>,
}
#[tauri::command]
async fn snapshot(jobs: State<'_, Jobs>, id: String) -> Result<Snapshot> {
    Ok(read_snapshot(&jobs, &id))
}
fn read_snapshot(jobs: &Jobs, id: &str) -> Snapshot {
    let mut data = Snapshot {
        catalog: id.is_empty().then(Vec::new),
        ports: HashMap::new(),
        instances: HashMap::new(),
        states: HashMap::new(),
        lines: vec![],
    };
    for (key, j) in jobs.lock().unwrap().iter_mut() {
        j.refresh();
        let out = j.output.lock().unwrap();
        if let Some(list) = data.catalog.as_mut() {
            list.push(j.module.clone());
        }
        data.ports.insert(key.clone(), j.module.port);
        if !j.busy
            && let Some(instance) = j.instance
        {
            data.instances.insert(key.clone(), instance);
        }
        let status = if j.busy {
            "处理中"
        } else if out.stop_failed && j.child.is_some() {
            "停止失败"
        } else if let Some(issue) = out.process_issue {
            issue
        } else if out.failed && j.child.is_some() {
            "启动异常"
        } else if out.failed {
            "异常"
        } else if j.child.is_none() {
            "已停止"
        } else if out.ready {
            "运行中"
        } else {
            "启动中"
        };
        data.states.insert(key.clone(), status.into());
        if key == id {
            data.lines = out.lines.iter().cloned().collect();
        }
    }
    if let Some(list) = data.catalog.as_mut() {
        list.sort_by(|a, b| a.id.cmp(&b.id));
    }
    data
}
#[tauri::command]
async fn action(
    app: tauri::AppHandle,
    id: String,
    op: String,
    instance: Option<u64>,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = app.state::<Jobs>();
        if matches!(op.as_str(), "start" | "stop" | "restart") {
            return process::perform(&jobs, &id, &op, instance, || {
                let project = jobs
                    .lock()
                    .unwrap()
                    .get(&id)
                    .ok_or("请重新扫描项目")?
                    .module
                    .project
                    .clone();
                Ok(projects::configured(&app)?
                    .remove(&project)
                    .unwrap_or_default())
            });
        }
        let (path, output) = {
            let entries = jobs.lock().unwrap();
            let j = entries.get(&id).ok_or("请重新扫描项目")?;
            (j.path.clone(), j.output.clone())
        };
        match op.as_str() {
            "idea" => {
                let target = path
                    .ancestors()
                    .find(|p| p.join(".idea").is_dir())
                    .unwrap_or(&path);
                let configured = projects::Projects::load(&projects::file(&app)?)?.idea_path();
                platform::open_idea(target, configured.as_deref())
            }
            "folder" => platform::open_folder(&path),
            "browser" => {
                let url = output
                    .lock()
                    .unwrap()
                    .url
                    .clone()
                    .ok_or("未识别到 Tomcat 地址")?;
                platform::open_url(&url)
            }
            "clear" => {
                output.lock().unwrap().lines.clear();
                Ok(())
            }
            _ => Err("未知操作".into()),
        }
    })
    .await
    .map_err(error)?
}
fn main() {
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        desktop::show(app, "main");
    }));
    builder
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .setup(desktop::setup)
        .on_window_event(desktop::window_event)
        .manage(Jobs::default())
        .manage(diagnostics::Report::default())
        .invoke_handler(tauri::generate_handler![
            scan,
            diagnostics::scan_action,
            updates::check_update,
            updates::install_update,
            snapshot,
            action,
            tools::tool_options,
            projects::set_tools,
            projects::add_project,
            projects::remove_project,
            projects::pick_folder,
            projects::pick_idea,
            projects::save_scan_settings,
            desktop::dismiss,
            desktop::quick,
            modules
        ])
        .build(tauri::generate_context!())
        .expect("无法启动 QuickLauncher")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if matches!(
                event,
                tauri::RunEvent::Reopen {
                    has_visible_windows: false,
                    ..
                }
            ) {
                desktop::show(app, "main");
            }
            #[cfg(not(windows))]
            if let tauri::RunEvent::ExitRequested { ref api, .. } = event
                && updates::installing()
            {
                api.prevent_exit();
            }
            if matches!(event, tauri::RunEvent::Exit) {
                process::shutdown(&app.state::<Jobs>());
            }
        });
}
