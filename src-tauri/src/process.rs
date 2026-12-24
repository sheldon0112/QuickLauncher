use crate::{Job, Jobs, Output, Result, error, pump};
use quicklauncher::toolchain::Toolchain;
use std::{
    io,
    net::TcpListener,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static CLOSING: RwLock<bool> = RwLock::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);

// 仅接受由 process_group(0) 创建且一直由本实例跟踪的组。
fn signal(child: &Child, sig: i32) -> Result<bool> {
    let pid = child.id() as i32;
    if pid <= 1 {
        return Err("无效的进程组".into());
    }
    if unsafe { libc::kill(-pid, sig) } == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else {
        Err(format!("进程组 {pid}：{e}"))
    }
}
fn group_gone(child: &Child) -> Result<bool> {
    if !signal(child, 0)? {
        return Ok(true);
    }
    // 组长已回收，若原 PID 再次出现便不能继续认定为本实例的进程组。
    if unsafe { libc::getpgid(child.id() as i32) } != -1
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    {
        return Err("无法确认进程组归属，已取消停止".into());
    }
    Ok(false)
}
fn finished(child: &mut Child) -> Result<bool> {
    if child.try_wait().map_err(error)?.is_some() {
        return group_gone(child);
    }
    if unsafe { libc::getpgid(child.id() as i32) } != child.id() as i32 {
        return Err("进程组已变化，请刷新后重试".into());
    }
    Ok(false)
}
fn stop(child: &mut Child, mut send: impl FnMut(&Child, i32) -> Result<bool>) -> Result<()> {
    for (sig, seconds) in [(libc::SIGTERM, 5), (libc::SIGKILL, 2)] {
        if finished(child)? {
            return Ok(());
        }
        send(child, sig)?;
        let end = Instant::now() + Duration::from_secs(seconds);
        // macOS 回收组内最后的子进程时，状态探测可能暂时失败。
        // 只重试退出确认，发送信号失败仍立即上报，超时前必须重新核实归属。
        loop {
            let state = finished(child);
            if matches!(state, Ok(true)) {
                return Ok(());
            }
            if Instant::now() >= end {
                state?;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    Err("未能确认进程组退出".into())
}
impl Job {
    pub fn active(&self) -> bool {
        self.busy || self.child.is_some()
    }
    fn reserves(&self, port: u16) -> bool {
        // busy 也可能仅表示正在读取工具配置，扫描端口不代表已占用。
        (self.instance.is_some() && self.module.port == Some(port)) || self.pending == Some(port)
    }
    pub fn refresh(&mut self) {
        let Some(c) = self.child.as_mut() else { return };
        let state = c.try_wait().map_err(error).and_then(|status| match status {
            Some(status) => Ok(Some((status, group_gone(c)?))),
            None => Ok(None),
        });
        let mut out = self.output.lock().unwrap();
        let (issue, detail) = match state {
            Ok(None) => {
                out.process_issue = None;
                return;
            }
            Ok(Some((status, true))) => {
                self.child = None;
                self.instance = None;
                out.process_issue = None;
                out.failed |= !status.success();
                out.push_line(format!("进程已退出 · {status}"));
                return;
            }
            Ok(Some((status, false))) => (
                "进程组残留",
                format!(
                    "组长已退出（{status}），进程组 {} 仍有子进程，可点击停止清理",
                    c.id()
                ),
            ),
            Err(e) => (
                "状态查询异常",
                format!("无法确认进程组 {} 的状态：{e}", c.id()),
            ),
        };
        if out.process_issue != Some(issue) {
            out.process_issue = Some(issue);
            out.push_line(detail);
        }
    }
}
// Maven 包装脚本可能保留组长身份，实际监听者是同组 Java 子进程。
fn owns_listeners(port: u16, child: &Child) -> bool {
    let group = child.id() as i32;
    if group <= 1 || unsafe { libc::getpgid(group) } != group {
        return false;
    }
    let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-t", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    else {
        return false;
    };
    out.status.success()
        && !out.stdout.is_empty()
        && String::from_utf8_lossy(&out.stdout).lines().all(|line| {
            line.parse::<i32>()
                .is_ok_and(|pid| pid > 1 && unsafe { libc::getpgid(pid) } == group)
        })
}
fn check_port(port: u16, owner: Option<&Child>) -> Result<()> {
    if let Err(e) = TcpListener::bind(("127.0.0.1", port)) {
        if e.kind() == io::ErrorKind::AddrInUse
            && let Some(child) = owner
            && owns_listeners(port, child)
        {
            return Ok(());
        }
        return Err(format!("端口 {port} 不可用：{e}"));
    }
    Ok(())
}

pub fn perform(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> Result<()> {
    let closing = CLOSING.read().unwrap();
    if *closing {
        return Err("应用正在退出".into());
    }
    // busy 期间禁止移除或替换模块，慢操作只持有该次操作的子进程。
    let (path, mut child, mut output, mut port) = {
        let mut entries = jobs.lock().unwrap();
        let j = entries.get_mut(id).ok_or("请重新扫描项目")?;
        if j.busy {
            return Err("该应用正在处理中".into());
        }
        j.refresh();
        if op == "start" {
            if j.child.is_some() {
                return Err("应用已启动".into());
            }
        } else if j.child.is_none() || instance.is_none() || instance != j.instance {
            return Err("服务实例已变化，请刷新".into());
        }
        j.busy = true;
        (
            j.path.clone(),
            j.child.take(),
            j.output.clone(),
            j.module.port,
        )
    };
    let result = (|| {
        let mut launch = None;
        if op != "stop" {
            let tools = tools()?;
            let paths = tools.paths().map_err(error)?;
            let target = quicklauncher::module_port(&path).map_err(error)?;
            if let Some(p) = target {
                {
                    let mut entries = jobs.lock().unwrap();
                    for (key, j) in entries.iter_mut() {
                        j.refresh();
                        if key != id && j.reserves(p) {
                            return Err(format!("端口 {p} 已被占用"));
                        }
                    }
                    entries.get_mut(id).unwrap().pending = target;
                }
                check_port(p, child.as_ref().filter(|_| port == target))?;
            }
            // 构造命令可能写聚合 POM，必须晚于冲突检查，早于停止旧服务。
            let cmd = quicklauncher::module_command(&path, &tools).map_err(error)?;
            launch = Some((cmd, target, paths));
        }
        if let Some(c) = child.as_mut() {
            if let Err(e) = stop(c, signal) {
                let mut out = output.lock().unwrap();
                out.stop_failed = true;
                out.push_line(format!("停止失败：{e}"));
                return Err(e);
            }
            child = None;
            jobs.lock().unwrap().get_mut(id).unwrap().instance = None;
            let mut out = output.lock().unwrap();
            out.process_issue = None;
            out.stop_failed = false;
            out.failed = false;
            out.push_line("已停止服务".into());
        }
        if let Some((mut cmd, target, (jdk, maven))) = launch {
            if op == "restart"
                && let Some(p) = target
            {
                check_port(p, None)?;
            }
            let mut c = cmd
                .process_group(0)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(error)?;
            output = Arc::new(Mutex::new(Output::default()));
            output.lock().unwrap().push_line(format!(
                "JDK {}  ·  Maven {}",
                jdk.display(),
                maven.display()
            ));
            pump(c.stdout.take().unwrap(), output.clone());
            pump(c.stderr.take().unwrap(), output.clone());
            child = Some(c);
            port = target;
        }
        Ok(())
    })();
    let mut entries = jobs.lock().unwrap();
    let j = entries.get_mut(id).unwrap();
    if result.is_ok() && child.is_some() {
        j.instance = Some(NEXT.fetch_add(1, Ordering::Relaxed));
    }
    j.child = child;
    j.module.port = port;
    j.output = output;
    j.pending = None;
    j.busy = false;
    result
}
pub fn ensure_idle(jobs: &Jobs) -> Result<()> {
    if jobs.lock().unwrap().values_mut().any(|job| {
        job.refresh();
        job.active()
    }) {
        return Err("请先停止所有服务，再安装更新".into());
    }
    Ok(())
}

pub fn install_if_idle(jobs: &Jobs, install: impl FnOnce() -> Result<()>) -> Result<()> {
    {
        let mut closing = CLOSING
            .try_write()
            .map_err(|_| "服务正在操作，请稍后重试")?;
        if *closing {
            return Err("应用正在退出".into());
        }
        ensure_idle(jobs)?;
        *closing = true;
    }
    let result = install();
    if result.is_err() {
        *CLOSING.write().unwrap() = false;
    }
    result
}

pub fn shutdown(jobs: &Jobs) {
    *CLOSING.write().unwrap() = true;
    let entries = std::mem::take(&mut *jobs.lock().unwrap());
    thread::scope(|scope| {
        for (id, j) in entries {
            if let Some(mut child) = j.child {
                scope.spawn(move || {
                    if let Err(e) = stop(&mut child, signal) {
                        eprintln!("{id} 停止失败：{e}");
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn owned_listener() {
        listener_case(false);
    }
    #[test]
    fn wrapped_listener() {
        listener_case(true);
    }
    fn listener_case(wrapped: bool) {
        use std::io::{BufRead, BufReader};
        let mut cmd = if wrapped {
            let mut wrapper = Command::new("/bin/sh");
            wrapper.args(["-c", r#""$@" & wait"#, "wrapper", "/usr/bin/python3"]);
            wrapper
        } else {
            Command::new("/usr/bin/python3")
        };
        let mut c = cmd
            .args([
                "-c",
                r#"import socket, time
s = socket.socket()
s.bind(('127.0.0.1', 0))
s.listen()
print(s.getsockname()[1], flush=True)
time.sleep(10)"#,
            ])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(c.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line.trim().parse().unwrap();
        let foreign = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let unrelated = check_port(foreign.local_addr().unwrap().port(), Some(&c));
        let conflict = check_port(port, None);
        let own = check_port(port, Some(&c));
        stop(&mut c, signal).unwrap();
        assert!(unrelated.is_err());
        assert!(conflict.is_err());
        own.unwrap();
        check_port(port, None).unwrap();
    }
    #[test]
    fn escalates_after_timeout() {
        let mut c = Command::new("/bin/sleep")
            .arg("20")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut signals = Vec::new();
        stop(&mut c, |child, sig| {
            signals.push(sig);
            if sig == libc::SIGTERM {
                Ok(true)
            } else {
                signal(child, sig)
            }
        })
        .unwrap();
        assert_eq!(signals, [libc::SIGTERM, libc::SIGKILL]);
        assert!(finished(&mut c).unwrap());
    }
    #[test]
    fn leader_exits_first() {
        let mut c = Command::new("/bin/sh")
            .args(["-c", "sleep 15 & exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        c.wait().unwrap();
        assert!(!finished(&mut c).unwrap());
        assert!(stop(&mut c, |_, _| Err("拒绝".into())).is_err());
        assert!(!finished(&mut c).unwrap());
        stop(&mut c, signal).unwrap();
        assert!(finished(&mut c).unwrap());
    }
    fn test_job(id: &str, path: std::path::PathBuf, port: Option<u16>) -> Job {
        Job {
            module: crate::Module {
                project: id.into(),
                editable: false,
                id: id.into(),
                port,
            },
            path,
            child: None,
            busy: false,
            instance: None,
            pending: None,
            output: Default::default(),
        }
    }

    #[test]
    fn update_requires_idle_jobs() {
        let mut job = test_job("Demo", Default::default(), None);
        job.busy = true;
        let jobs = Jobs::new([("Demo".into(), job)].into());
        assert!(ensure_idle(&jobs).is_err());
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        {
            let mut jobs = jobs.lock().unwrap();
            let job = jobs.get_mut("Demo").unwrap();
            job.busy = false;
            job.child = Some(child);
        }
        let blocked = ensure_idle(&jobs).is_err();
        child = jobs
            .lock()
            .unwrap()
            .get_mut("Demo")
            .unwrap()
            .child
            .take()
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(blocked);
        assert!(ensure_idle(&jobs).is_ok());
    }

    #[test]
    fn overlapping_starts_ignore_scan_port() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        for exe in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
            })
        };
        let a = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let b = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let old = b.local_addr().unwrap().port();
        let jobs = Jobs::default();
        for (id, listener) in [("A", a), ("B", b)] {
            let path = dir.join(id);
            fs::create_dir(&path).unwrap();
            let port = listener.local_addr().unwrap().port();
            fs::write(path.join("pom.xml"),format!("<project><artifactId>{id}</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties></project>")).unwrap();
            jobs.lock()
                .unwrap()
                .insert(id.into(), test_job(id, path, Some(old)));
        }
        // A 进入启动预检后暂停，在读取新端口之前启动 B。
        let result = perform(&jobs, "A", "start", None, || {
            perform(&jobs, "B", "start", None, tools)?;
            tools()
        });
        for j in jobs.lock().unwrap().values_mut() {
            if let Some(mut c) = j.child.take() {
                c.wait().unwrap();
            }
        }
        result.unwrap();
    }

    #[test]
    fn restart_reserves_live_and_target_ports() {
        let mut job = test_job("A", Default::default(), Some(9080));
        job.busy = true;
        job.pending = Some(9090);
        assert!(job.reserves(9090));
        assert!(!job.reserves(9080));
        job.instance = Some(42);
        assert!(job.reserves(9080) && job.reserves(9090));
        job.instance = None;
        job.pending = None;
        assert!(!job.reserves(9080) && !job.reserves(9090));
    }

    #[test]
    fn query_failure_is_not_startup_failure() {
        let mut job = test_job("A", Default::default(), None);
        let child = Command::new("/usr/bin/true")
            .process_group(0)
            .spawn()
            .unwrap();
        // 单独回收该测试子进程，让 Child::try_wait 真实返回 ECHILD。
        let pid = child.id() as i32;
        assert_eq!(unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) }, pid);
        job.child = Some(child);
        job.instance = Some(1);
        let jobs = Jobs::default();
        jobs.lock().unwrap().insert("A".into(), job);
        crate::read_snapshot(&jobs, "A");
        let snap = crate::read_snapshot(&jobs, "A");
        assert_eq!(snap.states["A"], "状态查询异常");
        assert_eq!(snap.lines.len(), 1);
        assert!(snap.lines[0].contains("无法确认进程组"));
    }

    #[test]
    fn residual_group_logs_once() {
        let mut job = test_job("A", Default::default(), None);
        let mut c = Command::new("/bin/sh")
            .args(["-c", "sleep 15 & exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        c.wait().unwrap();
        job.child = Some(c);
        job.instance = Some(42);
        let jobs = Jobs::default();
        jobs.lock().unwrap().insert("A".into(), job);
        crate::read_snapshot(&jobs, "A");
        let snap = crate::read_snapshot(&jobs, "A");
        perform(&jobs, "A", "stop", Some(42), || unreachable!()).unwrap();
        assert_eq!(snap.states["A"], "进程组残留");
        assert_eq!(snap.instances["A"], 42);
        assert_eq!(
            snap.lines
                .iter()
                .filter(|line| line.contains("组长已退出"))
                .count(),
            1
        );
        let stopped = crate::read_snapshot(&jobs, "A");
        assert_eq!(stopped.states["A"], "已停止");
        assert!(stopped.instances.is_empty());
    }
    #[test]
    fn lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let web = dir.join("web");
        let id = web.to_str().unwrap();
        for p in ["bin", "web", "lib"] {
            fs::create_dir(dir.join(p)).unwrap();
        }
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let mvn = dir.join("bin/mvn");
        fs::write(&mvn,"#!/bin/sh\ntrap 'touch stopping; sleep 1; exit 0' TERM\ntouch ready\nwhile :; do sleep 1; done\n").unwrap();
        fs::set_permissions(mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
            })
        };
        let dep = "<groupId>a</groupId><artifactId>lib</artifactId><version>1</version>";
        fs::write(dir.join("lib/pom.xml"), format!("<project>{dep}</project>")).unwrap();
        let pom = |port: u16| {
            fs::write(web.join("pom.xml"),format!("<project><artifactId>web</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties><dependencies><dependency>{dep}</dependency></dependencies></project>")).unwrap()
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        pom(port);
        let file = dir.join("projects.json");
        fs::write(&file, serde_json::to_vec(&[&web]).unwrap()).unwrap();
        let jobs = Jobs::default();
        let root = dir.join("missing");
        let scan = || crate::collect(&jobs, &root, &file, &Default::default());
        assert!(!scan().unwrap().is_empty());
        let aggregate = web.join("target/quicklauncher.xml");
        assert!(perform(&jobs, id, "start", None, tools).is_err());
        assert!(!aggregate.exists());
        let free = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        pom(free);
        perform(&jobs, id, "start", None, tools).unwrap();
        let wait = |name: &str| {
            for _ in 0..200 {
                if web.join(name).exists() {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("超时 {name}");
        };
        wait("ready");
        let old = jobs.lock().unwrap()[id].instance.unwrap();
        fs::remove_file(web.join("ready")).unwrap();
        perform(&jobs, id, "restart", Some(old), tools).unwrap();
        wait("ready");
        fs::remove_file(web.join("stopping")).unwrap();
        let instance = jobs.lock().unwrap()[id].instance.unwrap();
        assert_ne!(old, instance);
        assert_eq!(crate::read_snapshot(&jobs, id).ports[id], Some(free));
        fs::write(&aggregate, "marker").unwrap();
        assert!(perform(&jobs, id, "start", None, tools).is_err());
        assert!(perform(&jobs, id, "restart", Some(old), tools).is_err());
        pom(port);
        assert!(perform(&jobs, id, "restart", Some(instance), tools).is_err());
        assert_eq!(fs::read_to_string(&aggregate).unwrap(), "marker");
        fs::write(&file, "{").unwrap();
        assert!(scan().is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{");
        fs::write(&file, "[]").unwrap();
        scan().unwrap();
        assert!(jobs.lock().unwrap()[id].child.is_some());
        thread::scope(|scope| {
            let task = scope.spawn(|| perform(&jobs, id, "stop", Some(instance), tools));
            wait("stopping");
            assert!(jobs.try_lock().unwrap()[id].busy);
            assert!(perform(&jobs, id, "stop", Some(instance), tools).is_err());
            task.join().unwrap().unwrap();
        });
        assert!(perform(&jobs, id, "stop", Some(instance), tools).is_err());
        fs::create_dir(&root).unwrap();
        scan().unwrap();
        assert!(jobs.lock().unwrap().is_empty());
        assert!(web.join("pom.xml").exists());
    }
}
