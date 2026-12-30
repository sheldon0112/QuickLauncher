#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod desktop;
mod diagnostics;
mod launch_diagnosis;
mod log_archive;
mod platform;
mod preferences;
mod process;
mod projects;
mod tools;
mod updates;
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};
use tauri::{Manager, State};
type Result<T> = std::result::Result<T, String>;
type Jobs = Arc<Mutex<HashMap<String, Job>>>;
#[derive(Clone, Serialize)]
struct Module {
    project: String,
    editable: bool,
    id: String,
    port: Option<u16>,
}
static NEXT_LOG_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Timing {
    started_at: Option<u64>,
    ready_ms: Option<u64>,
}

struct Output {
    evidence: launch_diagnosis::Evidence,
    notified: Option<preferences::Notice>,
    exited: bool,
    epoch: u64,
    archive: log_archive::Archive,
    lines: Vec<String>,
    ready: bool,
    building: bool,
    url: Option<String>,
    failed: bool,
    stopping: bool,
    stop_failed: bool,
    process_issue: Option<&'static str>,
    started_at: Option<u64>,
    started_instant: Option<std::time::Instant>,
    ready_ms: Option<u64>,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            evidence: Default::default(),
            epoch: NEXT_LOG_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            archive: Default::default(),
            lines: Vec::new(),
            notified: None,
            exited: false,
            ready: false,
            building: false,
            url: None,
            failed: false,
            stopping: false,
            stop_failed: false,
            process_issue: None,
            started_at: None,
            started_instant: None,
            ready_ms: None,
        }
    }
}

impl Output {
    pub(crate) fn new_started() -> Self {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64);
        Self {
            started_at: now_ms,
            started_instant: Some(std::time::Instant::now()),
            ..Self::default()
        }
    }

    fn push_line(&mut self, line: String) {
        self.archive.hot_bytes += line.len();
        self.lines.push(line);
        if self.archive.failed {
            self.archive.evict_fallback(&mut self.lines);
        }
    }

    fn clear(&mut self) {
        self.evidence.clear(self.failed || self.exited);
        self.archive = Default::default();
        self.lines = Vec::new();
        self.epoch = NEXT_LOG_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn mark_stopped(&mut self) {
        self.evidence = Default::default();
        self.process_issue = None;
        self.stop_failed = false;
        self.failed = false;
        self.exited = false;
        self.ready = false;
        self.building = false;
        self.url = None;
        self.started_at = None;
        self.started_instant = None;
        self.ready_ms = None;
        self.push_line("已停止服务".into());
    }
}
struct Job {
    module: Module,
    path: PathBuf,
    child: Option<process::ManagedProcess>,
    busy: bool,
    instance: Option<u64>,
    pending: Option<u16>,
    pipeline: Option<process::LaunchPipeline>,
    reservation: Option<process::scheduler::Claim>,
    output: Arc<Mutex<Output>>,
}
const MAX_LOG_LINE_BYTES: usize = 16 * 1024;

/// 有界按行读取，避免超长无换行日志撑爆内存；超出上限的尾部字节会被安全丢弃直到换行符。
/// 截断发生时自动修剪末尾不完整的 UTF-8 字节序列，避免 Windows 下误判为 ANSI 导致整行乱码。
fn read_bounded_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    buf.clear();
    let mut saw_any = false;
    let mut truncated = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let room = MAX_LOG_LINE_BYTES.saturating_sub(buf.len());
            if pos > room {
                truncated = true;
            }
            buf.extend_from_slice(&available[..pos.min(room)]);
            reader.consume(pos + 1);
            break;
        }
        let room = MAX_LOG_LINE_BYTES.saturating_sub(buf.len());
        if available.len() > room {
            truncated = true;
        }
        buf.extend_from_slice(&available[..available.len().min(room)]);
        let len = available.len();
        reader.consume(len);
    }
    if truncated
        && let Err(e) = std::str::from_utf8(buf)
        && e.error_len().is_none()
    {
        buf.truncate(e.valid_up_to());
    }
    Ok(saw_any)
}

const PUMP_BATCH_LIMIT: usize = 32;

fn pump(pipe: impl Read + Send + 'static, output: Arc<Mutex<Output>>, detect_serve: bool) {
    let generation = output.lock().unwrap().evidence.batch;
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut bytes = Vec::with_capacity(512);
        let mut batch = Vec::with_capacity(PUMP_BATCH_LIMIT);
        while matches!(read_bounded_line(&mut reader, &mut bytes), Ok(true)) {
            batch.push(platform::decode_output_line(&bytes));
            // 仅在内核已把后续完整行送入缓冲区时顺手合并微批，单行输出保持零等待。
            while batch.len() < PUMP_BATCH_LIMIT
                && reader.buffer().contains(&b'\n')
                && matches!(read_bounded_line(&mut reader, &mut bytes), Ok(true))
            {
                batch.push(platform::decode_output_line(&bytes));
            }
            let mut candidates = [false; PUMP_BATCH_LIMIT];
            for (flag, line) in candidates.iter_mut().zip(&batch) {
                *flag = launch_diagnosis::relevant(line);
            }
            let mut out = output.lock().unwrap();
            for (mut line, candidate) in batch.drain(..).zip(candidates) {
                if candidate && generation == out.evidence.batch && !out.stopping {
                    let index = out.archive.count + out.lines.len();
                    out.evidence.record(index, &line);
                }
                if detect_serve && !out.stopping {
                    if let Some((_, url)) = line.split_once("Running war on http://localhost:")
                        && let Some(clean_url) = platform::extract_localhost_url(url)
                    {
                        out.url = Some(clean_url);
                    }
                    if line.contains("Starting ProtocolHandler") && !out.ready {
                        // 就绪前的可恢复异常不能解释日后的异常退出。
                        if !out.failed && !out.exited {
                            out.evidence.clear(false);
                        }
                        out.ready = true;
                        if out.ready_ms.is_none() {
                            out.ready_ms =
                                out.started_instant.map(|t| t.elapsed().as_millis() as u64);
                        }
                    }
                    if line.contains("BUILD FAILURE")
                        || line.contains("startup failed")
                        || line.contains(
                            "Failed to initialize end point associated with ProtocolHandler",
                        )
                        || line.contains(
                            "Failed to start end point associated with ProtocolHandler",
                        )
                    {
                        out.evidence.preflight = None;
                        out.failed = true;
                    }
                }
                if line.len() > 3000
                    && let Some((end, _)) = line.char_indices().nth(3000)
                {
                    line.truncate(end);
                    line.shrink_to_fit();
                }
                out.push_line(line);
            }
            log_archive::spill(&output, out);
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
#[derive(Default)]
pub(crate) struct ScanCancel(std::sync::atomic::AtomicU64);

impl ScanCancel {
    fn begin(&self) -> u64 {
        self.0
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1)
    }

    pub(crate) fn cancel(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn current(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn is_cancelled(&self, ticket: u64) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed) != ticket
    }
}

#[tauri::command]
async fn scan(app: tauri::AppHandle, cached: Option<bool>) -> Result<Scan> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = quicklauncher::desktop_root().map_err(error)?;
        let jobs = app.state::<Jobs>();
        let cached = cached.unwrap_or(false);
        let cancel_state = app.state::<ScanCancel>();
        // 缓存扫描不取消在途全量扫描，但若期间触发了更新的全量扫描或配置变更则主动放弃覆盖写回。
        let ticket = if cached {
            cancel_state.current()
        } else {
            cancel_state.begin()
        };
        let is_cancelled = || cancel_state.is_cancelled(ticket);
        let (warnings, settings) = load_catalog_with_cancel(
            &jobs,
            &root,
            &projects::file(&app)?,
            &app.state::<diagnostics::Report>(),
            cached,
            &is_cancelled,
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

#[cfg(test)]
fn load_catalog(
    jobs: &Jobs,
    root: &std::path::Path,
    file: &std::path::Path,
    report: &diagnostics::Report,
    cached: bool,
) -> Result<(Vec<diagnostics::Notice>, projects::Settings)> {
    load_catalog_with_cancel(jobs, root, file, report, cached, &|| false)
}

fn load_catalog_with_cancel(
    jobs: &Jobs,
    root: &std::path::Path,
    file: &std::path::Path,
    report: &diagnostics::Report,
    cached: bool,
    is_cancelled: &(impl Fn() -> bool + Sync),
) -> Result<(Vec<diagnostics::Notice>, projects::Settings)> {
    load_catalog_with_revision(
        jobs,
        root,
        file,
        report,
        cached,
        &projects::SCAN_REVISION,
        is_cancelled,
    )
}

fn load_catalog_with_revision(
    jobs: &Jobs,
    root: &std::path::Path,
    file: &std::path::Path,
    report: &diagnostics::Report,
    cached: bool,
    scan_revision: &std::sync::atomic::AtomicU64,
    is_cancelled: &(impl Fn() -> bool + Sync),
) -> Result<(Vec<diagnostics::Notice>, projects::Settings)> {
    use std::sync::atomic::Ordering;
    let revision = scan_revision.load(Ordering::SeqCst);
    let config = projects::Projects::load(file).map_err(|e| format!("{}：{e}", file.display()))?;
    let mut catalog = catalog::Catalog::load_with_cancel(&config, root, file, cached, is_cancelled);
    if is_cancelled() || revision != scan_revision.load(Ordering::SeqCst) {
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
    if is_cancelled() || revision != scan_revision.load(Ordering::SeqCst) {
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
                pipeline: None,
                reservation: None,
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
    diagnosis: Option<launch_diagnosis::Report>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    failures: HashMap<String, &'static str>,
    log_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog: Option<Vec<Module>>,
    ports: HashMap<String, Option<u16>>,
    instances: HashMap<String, u64>,
    states: HashMap<String, String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    timings: HashMap<String, Timing>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    urls: HashMap<String, String>,
    lines: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_end: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_reset: Option<bool>,
}
#[tauri::command]
async fn snapshot(
    app: tauri::AppHandle,
    id: String,
    since: Option<u64>,
    epoch: Option<u64>,
    include_logs: Option<bool>,
) -> Result<Snapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = app.state::<Jobs>();
        read_snapshot_since(&jobs, &id, epoch, since, include_logs.unwrap_or(true))
    })
    .await
    .map_err(error)
}
#[cfg(test)]
fn read_snapshot(jobs: &Jobs, id: &str) -> Snapshot {
    read_snapshot_since(jobs, id, None, None, true)
}
const LOG_PAGE_SIZE: usize = 2048;
const LOG_PAGE_BYTES: usize = 512 * 1024;

fn read_snapshot_since(
    jobs: &Jobs,
    id: &str,
    epoch: Option<u64>,
    since: Option<u64>,
    include_logs: bool,
) -> Snapshot {
    let mut data = Snapshot {
        diagnosis: None,
        failures: HashMap::new(),
        log_more: false,
        log_error: None,
        catalog: id.is_empty().then(Vec::new),
        ports: HashMap::new(),
        instances: HashMap::new(),
        states: HashMap::new(),
        timings: HashMap::new(),
        urls: HashMap::new(),
        lines: vec![],
        log_epoch: None,
        log_start: None,
        log_end: None,
        log_reset: None,
    };
    let mut selected = None;
    let mut pending = Vec::new();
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
        if j.child.is_some() || j.pipeline.is_some() {
            if out.started_at.is_some() || out.ready_ms.is_some() {
                data.timings.insert(
                    key.clone(),
                    Timing {
                        started_at: out.started_at,
                        ready_ms: out.ready_ms,
                    },
                );
            }
            if let Some(ref url) = out.url {
                data.urls.insert(key.clone(), url.clone());
            }
        }
        let status = j.status_label(&out);
        data.states.insert(key.clone(), status.into());
        if (id.is_empty() || key == id)
            && !j.busy
            && (!out.stopping || out.evidence.preflight.is_some())
            && let Some(item) = out
                .evidence
                .snapshot(out.failed, out.exited, out.ready, out.epoch)
        {
            pending.push((key.clone(), item));
        }
        if key == id {
            if include_logs {
                selected = Some(Arc::clone(&j.output));
            } else {
                // 暂停阅读时也返回周期，便于区分实例换代和临时处理中。
                data.log_epoch = Some(out.epoch);
            }
        }
    }
    // 规则匹配和摘要生成都在 Jobs 和 Output 锁外进行。
    for (key, item) in pending {
        let report = item.resolve();
        if id.is_empty() {
            data.failures.insert(key, report.title);
        } else {
            data.diagnosis = Some(report);
        }
    }
    // 只持有所选实例的输出锁，避免复制日志时阻塞其他服务的操作。
    if let Some(output) = selected {
        let out = output.lock().unwrap();
        if data
            .diagnosis
            .as_ref()
            .is_some_and(|d| d.epoch != out.epoch)
        {
            data.diagnosis = None;
        }
        if let Some(d) = data.diagnosis.as_mut()
            && d.line.is_some_and(|l| l < out.archive.floor)
        {
            d.line = None;
        }
        let cursor = since.filter(|_| epoch == Some(out.epoch));
        let floor = out.archive.floor as u64;
        let reset = cursor.is_none() || cursor.is_some_and(|c| c < floor);
        let total = out.archive.count + out.lines.len();
        let start = cursor.unwrap_or(0).max(floor).min(total as u64) as usize;
        data.log_epoch = Some(out.epoch);
        if let Some((base, page)) = out.archive.page(start) {
            drop(out);
            match page.read(start - base) {
                Ok(lines) => data.lines = lines,
                Err(e) => data.log_error = Some(format!("读取历史日志失败，可清屏后继续：{e}")),
            }
        } else {
            data.lines = log_archive::limited(&out.lines[start - out.archive.count..]).to_vec();
        }
        let end = start + data.lines.len();
        data.log_start = Some(start as u64);
        data.log_end = Some(end as u64);
        data.log_reset = Some(reset);
        data.log_more = data.log_error.is_none() && end < total;
    }
    if let Some(list) = data.catalog.as_mut() {
        list.sort_by(|a, b| a.id.cmp(&b.id));
    }
    data
}
#[tauri::command]
async fn stop_all(app: tauri::AppHandle) -> Result<usize> {
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = app.state::<Jobs>();
        let res = process::stop_all(&jobs);
        desktop::sync_tray(&app);
        res
    })
    .await
    .map_err(error)?
}

pub(crate) fn run_job_action(
    app: &tauri::AppHandle,
    id: &str,
    op: &str,
    instance: Option<u64>,
    build_deps: Option<bool>,
) -> Result<()> {
    run_job_action_with_notify(app, id, op, instance, build_deps, true)
}

pub(crate) fn run_job_action_with_notify(
    app: &tauri::AppHandle,
    id: &str,
    op: &str,
    instance: Option<u64>,
    build_deps: Option<bool>,
    notify_failure: bool,
) -> Result<()> {
    let jobs = app.state::<Jobs>();
    let should_build = build_deps.unwrap_or_else(|| preferences::current(app).auto_build_deps);
    let handle = app.clone();
    let (result, attempted) = process::perform_with_loader(
        &jobs,
        id,
        op,
        instance,
        should_build,
        None,
        move |path, project| {
            let data = projects::load_for(&handle)?;
            let scope = data.project_scope(&quicklauncher::desktop_root().map_err(error)?, path);
            let defaults = preferences::current(&handle).default_tools();
            let tools = data.tools_for(project, &defaults);
            Ok((tools, scope))
        },
    );
    if notify_failure && op != "stop" && attempted && result.is_err() {
        preferences::notify(app, id, preferences::Notice::Failure, None);
    }
    desktop::sync_tray(app);
    result
}

pub(crate) fn open_module_browser(jobs: &Jobs, id: &str) -> Result<()> {
    let url = resolve_module_browser_url(jobs, id)?;
    platform::open_url(&url)
}

fn resolve_module_browser_url(jobs: &Jobs, id: &str) -> Result<String> {
    let entries = jobs.lock().unwrap();
    let j = entries.get(id).ok_or("请重新扫描项目")?;
    if j.busy {
        return Err("服务正在处理中，请稍候".into());
    }
    if j.child.is_none() {
        return Err(if j.pipeline.is_some() {
            "服务尚未就绪"
        } else {
            "服务未运行"
        }
        .into());
    }
    let out = j.output.lock().unwrap();
    if !out.ready || out.failed || out.stop_failed || out.process_issue.is_some() {
        return Err("服务尚未就绪".into());
    }
    out.url.clone().ok_or_else(|| "未识别到 Tomcat 地址".into())
}

#[tauri::command]
async fn action(
    app: tauri::AppHandle,
    id: String,
    op: String,
    instance: Option<u64>,
    build_deps: Option<bool>,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        if matches!(op.as_str(), "start" | "stop" | "restart") {
            return run_job_action(&app, &id, &op, instance, build_deps);
        }
        let jobs = app.state::<Jobs>();
        if op == "browser" {
            return open_module_browser(&jobs, &id);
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
            "clear" => {
                output.lock().unwrap().clear();
                Ok(())
            }
            _ => Err("未知操作".into()),
        }
    })
    .await
    .map_err(error)?
}

#[tauri::command]
async fn copy_text(window: tauri::WebviewWindow, text: String) -> Result<()> {
    if window.label() != "main" {
        return Err("请在主窗口复制内容".into());
    }
    tauri::async_runtime::spawn_blocking(move || platform::copy_text_to_clipboard(&text))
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
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .setup(desktop::setup)
        .on_window_event(desktop::window_event)
        .manage(Jobs::default())
        .manage(diagnostics::Report::default())
        .manage(ScanCancel::default())
        .manage(preferences::Store::default())
        .invoke_handler(tauri::generate_handler![
            scan,
            diagnostics::scan_action,
            updates::check_update,
            updates::install_update,
            snapshot,
            action,
            stop_all,
            copy_text,
            tools::tool_options,
            projects::set_tools,
            projects::add_project,
            projects::remove_project,
            projects::pick_folder,
            projects::pick_idea,
            projects::pick_maven_settings,
            projects::save_scan_settings,
            desktop::dismiss,
            desktop::quick,
            desktop::open_settings,
            desktop::request_update_check,
            desktop::show_logs,
            preferences::preferences,
            preferences::save_preferences,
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
            if let tauri::RunEvent::ExitRequested { ref api, .. } = event {
                #[cfg(not(windows))]
                let installing = updates::installing();
                #[cfg(windows)]
                let installing = false;
                if installing {
                    api.prevent_exit();
                } else {
                    desktop::confirm_exit(app, api);
                }
            }
            if matches!(event, tauri::RunEvent::Exit) {
                process::shutdown(&app.state::<Jobs>());
            }
        });
}

#[test]
fn read_bounded_line_caps_oversized_lines() {
    // 故意在 MAX_LOG_LINE_BYTES 边界制造半个三字节中文字符，验证截断不会破坏 UTF-8 合法性。
    let mut raw = vec![b'a'; MAX_LOG_LINE_BYTES - 1];
    raw.extend_from_slice("中文日志超长尾部".as_bytes());
    raw.push(b'\n');
    raw.extend_from_slice(b"second line\r\n");
    let mut reader = BufReader::new(raw.as_slice());
    let mut buf = Vec::new();
    assert!(read_bounded_line(&mut reader, &mut buf).unwrap());
    assert!(buf.len() <= MAX_LOG_LINE_BYTES);
    assert!(std::str::from_utf8(&buf).is_ok());
    assert!(read_bounded_line(&mut reader, &mut buf).unwrap());
    assert_eq!(platform::decode_output_line(&buf), "second line");
    assert!(!read_bounded_line(&mut reader, &mut buf).unwrap());
}

#[test]
fn tools_change_does_not_cancel_catalog_scan() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let file = root.join("projects.json");
    let jobs = Jobs::default();
    let before_rev = projects::REVISION.load(Ordering::SeqCst);
    let before_scan = projects::SCAN_REVISION.load(Ordering::SeqCst);
    let mutated = AtomicBool::new(false);
    load_catalog_with_cancel(
        &jobs,
        &root,
        &file,
        &diagnostics::Report::default(),
        false,
        &|| {
            if !mutated.swap(true, Ordering::AcqRel) {
                projects::mark_tools_changed();
            }
            false
        },
    )
    .unwrap();
    assert!(mutated.load(Ordering::Acquire));
    assert!(projects::REVISION.load(Ordering::SeqCst) > before_rev);
    assert_eq!(projects::SCAN_REVISION.load(Ordering::SeqCst), before_scan);

    // 使用独立局部原子变量验证扫描修订号变更会中止发布，避免污染并行执行的全局扫描单测。
    let local_scan_rev = AtomicU64::new(0);
    let changed = AtomicBool::new(false);
    let err = load_catalog_with_revision(
        &jobs,
        &root,
        &file,
        &diagnostics::Report::default(),
        false,
        &local_scan_rev,
        &|| {
            if !changed.swap(true, Ordering::AcqRel) {
                local_scan_rev.fetch_add(1, Ordering::SeqCst);
            }
            false
        },
    );
    assert_eq!(err.err().as_deref(), Some("项目配置已变化，请重新扫描"));
}

#[test]
fn resolve_module_browser_url_enforces_ready_url_and_not_busy() {
    let jobs = Jobs::default();
    assert_eq!(
        resolve_module_browser_url(&jobs, "missing").unwrap_err(),
        "请重新扫描项目"
    );

    let mut job = process::test_job("Demo/Web", PathBuf::from("/tmp/web"), Some(8080));
    job.busy = true;
    jobs.lock().unwrap().insert("Demo/Web".into(), job);
    assert_eq!(
        resolve_module_browser_url(&jobs, "Demo/Web").unwrap_err(),
        "服务正在处理中，请稍候"
    );

    jobs.lock().unwrap().get_mut("Demo/Web").unwrap().busy = false;
    assert_eq!(
        resolve_module_browser_url(&jobs, "Demo/Web").unwrap_err(),
        "服务未运行"
    );

    jobs.lock().unwrap().get_mut("Demo/Web").unwrap().pipeline =
        Some(process::LaunchPipeline::default());
    assert_eq!(
        resolve_module_browser_url(&jobs, "Demo/Web").unwrap_err(),
        "服务尚未就绪"
    );
}

#[test]
fn scan_cancel_invalidates_previous_ticket() {
    let cancel = ScanCancel::default();
    let t1 = cancel.begin();
    assert!(!cancel.is_cancelled(t1));
    let t2 = cancel.begin();
    assert!(cancel.is_cancelled(t1));
    assert!(!cancel.is_cancelled(t2));
    cancel.cancel();
    assert!(cancel.is_cancelled(t2));

    let tmp = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let file = root.join("projects.json");
    let jobs = Jobs::default();
    let err = load_catalog_with_cancel(
        &jobs,
        &root,
        &file,
        &diagnostics::Report::default(),
        false,
        &|| cancel.is_cancelled(t2),
    );
    assert!(err.is_err());
    assert!(jobs.lock().unwrap().is_empty());
}

#[test]
fn long_log_pages_limit_bytes_without_losing_lines() {
    let jobs = Jobs::default();
    let job = process::test_job("web", PathBuf::from("/tmp/web"), None);
    for i in 0..200 {
        job.output
            .lock()
            .unwrap()
            .push_line(format!("{i}{}", "测".repeat(2900)));
    }
    jobs.lock().unwrap().insert("web".into(), job);
    let mut page = read_snapshot(&jobs, "web");
    let mut count = 0;
    loop {
        assert!(page.lines.iter().map(String::len).sum::<usize>() <= 512 * 1024);
        assert!(!page.lines.is_empty());
        for line in &page.lines {
            assert_eq!(line, &format!("{count}{}", "测".repeat(2900)));
            count += 1;
        }
        if !page.log_more {
            break;
        }
        page = read_snapshot_since(&jobs, "web", page.log_epoch, page.log_end, true);
    }
    assert_eq!(count, 200);
}

#[test]
fn incremental_snapshot_retains_initial_lines_and_handles_clear() {
    let jobs = Jobs::default();
    let job = process::test_job("demo/web", PathBuf::from("/tmp/demo/web"), Some(9080));
    let output = job.output.clone();
    jobs.lock().unwrap().insert("demo/web".into(), job);

    {
        let mut out = output.lock().unwrap();
        out.push_line("line 1".into());
        out.push_line("line 2".into());
    }
    let first = read_snapshot_since(&jobs, "demo/web", None, None, true);
    assert_eq!(first.lines, ["line 1", "line 2"]);
    assert_eq!(first.log_reset, Some(true));
    assert_eq!(first.log_end, Some(2));
    let epoch = first.log_epoch;

    // 无新日志时返回空数组
    let idle = read_snapshot_since(&jobs, "demo/web", epoch, first.log_end, true);
    assert!(idle.lines.is_empty());
    assert_eq!(idle.log_reset, Some(false));
    assert_eq!(idle.log_end, Some(2));

    // 新增 2 行时只返回增量
    {
        let mut out = output.lock().unwrap();
        out.push_line("line 3".into());
        out.push_line("line 4".into());
    }
    let delta = read_snapshot_since(&jobs, "demo/web", epoch, first.log_end, true);
    assert_eq!(delta.lines, ["line 3", "line 4"]);
    assert_eq!(delta.log_reset, Some(false));
    assert_eq!(delta.log_end, Some(4));

    // 超过原 600 行后依然完整保留初始日志并支持增量返回
    {
        let mut out = output.lock().unwrap();
        for i in 5..=800 {
            out.push_line(format!("line {i}"));
        }
    }
    let more = read_snapshot_since(&jobs, "demo/web", epoch, delta.log_end, true);
    assert_eq!(more.lines.len(), 796);
    assert_eq!(more.lines.first().map(String::as_str), Some("line 5"));
    assert_eq!(more.lines.last().map(String::as_str), Some("line 800"));
    assert_eq!(more.log_reset, Some(false));
    assert_eq!(more.log_end, Some(800));

    let full = read_snapshot_since(&jobs, "demo/web", None, None, true);
    assert_eq!(full.lines.len(), 800);
    assert_eq!(full.lines.first().map(String::as_str), Some("line 1"));
    assert_eq!(full.lines.last().map(String::as_str), Some("line 800"));
    assert_eq!(full.log_reset, Some(true));

    // 清屏后 epoch 改变，旧游标自动重置为空
    for i in 801..=LOG_PAGE_SIZE + 1 {
        output.lock().unwrap().push_line(format!("line {i}"));
    }
    let paused = read_snapshot_since(&jobs, "demo/web", epoch, more.log_end, false);
    assert!(paused.lines.is_empty());
    assert!(paused.states.contains_key("demo/web"));
    assert_eq!(paused.log_end, None);
    let page = read_snapshot_since(&jobs, "demo/web", None, None, true);
    assert_eq!(page.lines.len(), LOG_PAGE_SIZE);
    assert!(page.log_more);
    let tail = read_snapshot_since(&jobs, "demo/web", epoch, page.log_end, true);
    assert_eq!(tail.lines, [format!("line {}", LOG_PAGE_SIZE + 1)]);
    assert!(!tail.log_more);

    output.lock().unwrap().clear();
    let cleared = read_snapshot_since(&jobs, "demo/web", more.log_epoch, more.log_end, true);
    assert!(cleared.lines.is_empty());
    assert_eq!(cleared.log_reset, Some(true));
    assert_ne!(cleared.log_epoch, more.log_epoch);
    assert_eq!(cleared.log_end, Some(0));
}

#[test]
fn pump_micro_batch_detects_signals_and_retains_all_lines() {
    let mut payload = String::new();
    payload.push_str("Running war on http://localhost:9080/demo\n");
    payload.push_str("Starting ProtocolHandler\n");
    for i in 3..=800 {
        payload.push_str(&format!("batch line {i}\n"));
    }
    payload.push_str("BUILD FAILURE\n");
    let output = Arc::new(Mutex::new(Output::new_started()));
    pump(
        std::io::Cursor::new(payload.into_bytes()),
        output.clone(),
        true,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let out = output.lock().unwrap();
        if out.failed && out.lines.len() == 801 {
            assert!(out.ready);
            assert!(out.started_at.is_some());
            assert!(out.ready_ms.is_some());
            assert_eq!(out.url.as_deref(), Some("http://localhost:9080/demo/"));
            assert_eq!(
                out.lines.first().map(String::as_str),
                Some("Running war on http://localhost:9080/demo")
            );
            assert_eq!(out.lines.last().map(String::as_str), Some("BUILD FAILURE"));
            break;
        }
        drop(out);
        assert!(
            std::time::Instant::now() < deadline,
            "pump 未在超时前消费完毕"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn pump_suppresses_failure_while_stopping() {
    let output = Arc::new(Mutex::new(Output::new_started()));
    output.lock().unwrap().stopping = true;
    pump(
        std::io::Cursor::new(b"BUILD FAILURE\nstartup failed\n".to_vec()),
        output.clone(),
        true,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let out = output.lock().unwrap();
        if out.lines.len() == 2 {
            assert!(!out.failed);
            break;
        }
        drop(out);
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn pump_ignores_tomcat_signals_and_failure_keywords_while_building() {
    // 同时覆盖构建中和切入服务阶段后才读到构建管道尾行的情况。
    for building in [true, false] {
        let output = Arc::new(Mutex::new(Output::new_started()));
        output.lock().unwrap().building = building;
        pump(
        std::io::Cursor::new(
            b"Running war on http://localhost:9080/fake\nStarting ProtocolHandler\nBUILD FAILURE\nstartup failed\n"
                .to_vec(),
        ),
        output.clone(),
        false,
    );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let out = output.lock().unwrap();
            if out.lines.len() == 4 {
                assert!(!out.ready);
                assert!(out.url.is_none());
                assert!(!out.failed);
                break;
            }
            drop(out);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[test]
fn diagnosis_tracks_archived_rows_paused_snapshot_and_same_named_modules() {
    let jobs = Jobs::default();
    let job = process::test_job("one/web", Default::default(), None);
    let output = job.output.clone();
    for key in ["two/web", "three/web"] {
        jobs.lock()
            .unwrap()
            .insert(key.into(), process::test_job(key, Default::default(), None));
    }
    jobs.lock().unwrap().insert("one/web".into(), job);
    let mut payload = String::from("[ERROR] Connection refused\nStarting ProtocolHandler\n");
    payload.push_str(&"normal output\n".repeat(5000));
    payload.push_str("Caused by: NoSuchMethodError\n");
    payload.push_str(&"normal output\n".repeat(5000));
    payload.push_str("BUILD FAILURE\n");
    pump(std::io::Cursor::new(payload), output.clone(), true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !output.lock().unwrap().failed {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let paused = read_snapshot_since(&jobs, "one/web", None, None, false);
    assert!(paused.lines.is_empty());
    let d = paused.diagnosis.unwrap();
    assert_eq!(paused.log_epoch, Some(d.epoch));
    assert_eq!(
        (d.code, d.line, d.stage),
        ("JVM004", Some(5002), "运行期间")
    );
    let page = read_snapshot_since(&jobs, "one/web", Some(d.epoch), Some(5002), true);
    assert_eq!(page.lines[0], "Caused by: NoSuchMethodError");
    let quick = read_snapshot(&jobs, "");
    assert_eq!(quick.failures.len(), 1);
    assert_eq!(quick.failures["one/web"], d.title);
    assert!(quick.diagnosis.is_none());
    assert!(read_snapshot(&jobs, "two/web").diagnosis.is_none());
    output.lock().unwrap().clear();
    assert!(read_snapshot(&jobs, "one/web").diagnosis.is_none());
    assert!(read_snapshot(&jobs, "").failures.is_empty());
}

#[test]
fn pump_detects_tomcat_protocol_handler_bind_failure_without_exit() {
    let jobs = Jobs::default();
    let job = process::test_job("demo/web", Default::default(), None);
    let output = job.output.clone();
    jobs.lock().unwrap().insert("demo/web".into(), job);
    let payload = concat!(
        "严重: Failed to initialize end point associated with ProtocolHandler [\"http-bio-60202\"]\n",
        "java.net.BindException: Address already in use: JVM_Bind <null>:60202\n",
        "信息: Starting Servlet Engine: Apache Tomcat/7.0.47\n"
    );
    pump(std::io::Cursor::new(payload), output.clone(), true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let out = output.lock().unwrap();
        if out.failed && out.lines.len() == 3 {
            assert!(!out.ready);
            break;
        }
        drop(out);
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(std::time::Duration::from_millis(10));
    }
    let snap = read_snapshot(&jobs, "demo/web");
    let d = snap.diagnosis.expect("应立即识别 Tomcat 端口绑定失败");
    assert_eq!(d.code, "NET001");
    assert_eq!(d.title, "端口被占用");
    assert_eq!(d.line, Some(1));
}
