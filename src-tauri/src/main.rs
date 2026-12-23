mod desktop;
mod projects;
mod tools;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tauri::{Manager, State};
type Result<T> = std::result::Result<T, String>;
type Jobs = Mutex<HashMap<String, Job>>;
#[derive(Clone, Serialize)]
struct Module {
    id: String,
    port: Option<u16>,
}
#[derive(Default)]
struct Output {
    lines: VecDeque<String>,
    ready: bool,
    url: Option<String>,
    failed: bool,
}
struct Job {
    module: Module,
    path: PathBuf,
    child: Option<Child>,
    output: Arc<Mutex<Output>>,
}
fn pump(pipe: impl Read + Send + 'static, output: Arc<Mutex<Output>>) {
    thread::spawn(move || {
        for bytes in BufReader::new(pipe)
            .split(b'\n')
            .map_while(std::result::Result::ok)
        {
            let line = String::from_utf8_lossy(&bytes);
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
            if out.lines.len() >= 600 {
                out.lines.pop_front();
            }
            out.lines.push_back(line.chars().take(3000).collect());
        }
    });
}
impl Job {
    fn refresh(&mut self) {
        if let Some(c) = self.child.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            self.child = None;
            let mut out = self.output.lock().unwrap();
            out.failed |= !status.success();
            out.lines.push_back(format!("进程已退出 · {status}"));
        }
    }
    fn stop(&mut self) {
        self.refresh();
        if let Some(mut c) = self.child.take() {
            // 子进程单独建组，负 PID 只作用于本次启动的进程组。
            unsafe {
                libc::kill(-(c.id() as i32), libc::SIGTERM);
            }
            for _ in 0..50 {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            if matches!(c.try_wait(), Ok(None)) {
                unsafe {
                    libc::kill(-(c.id() as i32), libc::SIGKILL);
                }
                let _ = c.wait();
            }
            self.output
                .lock()
                .unwrap()
                .lines
                .push_back("已停止服务".into());
        }
    }
}
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
#[tauri::command]
async fn scan(app: tauri::AppHandle, jobs: State<'_, Jobs>) -> Result<Vec<Module>> {
    let root = quicklauncher::root().map_err(error)?;
    let mut paths = quicklauncher::scan(&root).map_err(error)?;
    let mut entries = jobs.lock().unwrap();
    projects::merge(&app, &root, &mut paths)?;
    entries.retain(|_, j| j.child.is_some() || paths.contains(&j.path));
    for path in paths {
        let id = projects::id(&root, &path);
        let xml = fs::read_to_string(path.join("pom.xml")).map_err(error)?;
        let port = xml
            .split_once("<maven.tomcat.port>")
            .and_then(|(_, s)| s.split('<').next()?.trim().parse().ok());
        let module = Module {
            id: id.clone(),
            port,
        };
        entries
            .entry(id)
            .and_modify(|j| j.module = module.clone())
            .or_insert(Job {
                module,
                path,
                child: None,
                output: Default::default(),
            });
    }
    drop(entries);
    Ok(modules(jobs))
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
    states: HashMap<String, String>,
    lines: Vec<String>,
}
#[tauri::command]
async fn snapshot(jobs: State<'_, Jobs>, id: String) -> Result<Snapshot> {
    let mut data = Snapshot {
        states: HashMap::new(),
        lines: vec![],
    };
    for (key, j) in jobs.lock().unwrap().iter_mut() {
        j.refresh();
        let out = j.output.lock().unwrap();
        let status = if out.failed && j.child.is_some() {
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
        if *key == id {
            data.lines = out.lines.iter().cloned().collect();
        }
    }
    Ok(data)
}
#[tauri::command]
async fn action(
    app: tauri::AppHandle,
    jobs: State<'_, Jobs>,
    id: String,
    op: String,
) -> Result<()> {
    let mut entries = jobs.lock().unwrap();
    let mut ports = Vec::new();
    for (key, item) in entries.iter_mut() {
        item.refresh();
        if key != &id && item.child.is_some() {
            ports.extend(item.module.port);
        }
    }
    let j = entries.get_mut(&id).ok_or("请重新扫描项目")?;
    match op.as_str() {
        "stop" => j.stop(),
        "start" | "restart" => {
            let tools = projects::configured(&app)?
                .remove(projects::group(&id))
                .unwrap_or_default();
            let mut cmd = quicklauncher::module_command(&j.path, &tools).map_err(error)?;
            if op == "restart" {
                j.stop();
            }
            if j.child.is_some() {
                return Err("应用已启动".into());
            }
            if let Some(port) = j.module.port
                && (ports.contains(&port) || TcpListener::bind(("127.0.0.1", port)).is_err())
            {
                return Err(format!("端口 {port} 已被占用"));
            }

            let mut child = cmd
                .process_group(0)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(error)?;
            j.output = Default::default();
            let (jdk, maven) = tools.paths().map_err(error)?;
            j.output.lock().unwrap().lines.push_back(format!(
                "JDK {}  ·  Maven {}",
                jdk.display(),
                maven.display()
            ));
            pump(child.stdout.take().unwrap(), j.output.clone());
            pump(child.stderr.take().unwrap(), j.output.clone());
            j.child = Some(child);
        }
        "idea" | "folder" => {
            let mut cmd = Command::new("/usr/bin/open");
            if op == "idea" {
                cmd.args(["-a", "IntelliJ IDEA"]);
            }
            let dir = j
                .path
                .ancestors()
                .find(|p| p.join(".idea").is_dir())
                .unwrap_or(&j.path);
            if !cmd
                .arg(if op == "idea" { dir } else { &j.path })
                .status()
                .map_err(error)?
                .success()
            {
                return Err("打开失败".into());
            }
        }
        "browser" => {
            let out = j.output.lock().unwrap();
            let url = out.url.as_ref().ok_or("未识别到 Tomcat 地址")?;
            Command::new("/usr/bin/open")
                .arg(url)
                .spawn()
                .map_err(error)?
                .wait()
                .map_err(error)?;
        }
        "clear" => j.output.lock().unwrap().lines.clear(),
        _ => return Err("未知操作".into()),
    }
    Ok(())
}
fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .setup(desktop::setup)
        .on_window_event(desktop::window_event)
        .manage(Jobs::default())
        .invoke_handler(tauri::generate_handler![
            scan,
            snapshot,
            action,
            tools::tool_options,
            projects::set_tools,
            projects::add_project,
            projects::remove_project,
            projects::pick_folder,
            desktop::dismiss,
            desktop::quick,
            modules
        ])
        .build(tauri::generate_context!())
        .expect("无法启动 QuickLauncher")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::Reopen {
                    has_visible_windows: false,
                    ..
                }
            ) {
                desktop::show(app, "main");
            }
            if matches!(event, tauri::RunEvent::Exit) {
                for job in app.state::<Jobs>().lock().unwrap().values_mut() {
                    job.stop();
                }
            }
        });
}
