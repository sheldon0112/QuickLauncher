use super::ProcessState;
use crate::{Result, error};
use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_STOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub struct ManagedProcess {
    child: Child,
}

impl ManagedProcess {
    pub fn spawn_piped(mut cmd: Command) -> Result<(Self, ChildStdout, ChildStderr)> {
        let mut child = cmd
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(error)?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        Ok((Self { child }, stdout, stderr))
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn poll_state(&mut self) -> Result<ProcessState> {
        match self.child.try_wait().map_err(error)? {
            Some(status) => {
                if group_gone(&self.child)? {
                    Ok(ProcessState::ExitedClean(status))
                } else {
                    Ok(ProcessState::LeaderExitedWithResiduals(status))
                }
            }
            None => Ok(ProcessState::Running),
        }
    }

    pub fn stop(&mut self) -> Result<()> {
        #[cfg(test)]
        if FAIL_NEXT_STOP.replace(false) {
            return Err("模拟停止失败".into());
        }
        stop_with(&mut self.child, signal)
    }

    // Maven 包装脚本可能保留组长身份，实际监听者是同组 Java 子进程。
    pub fn owns_port_listeners(&self, port: u16) -> bool {
        owns_listeners(port, &self.child)
    }
}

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

fn stop_with(child: &mut Child, mut send: impl FnMut(&Child, i32) -> Result<bool>) -> Result<()> {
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

fn lsof_bin() -> &'static str {
    if std::path::Path::new("/usr/sbin/lsof").is_file() {
        "/usr/sbin/lsof"
    } else if std::path::Path::new("/usr/bin/lsof").is_file() {
        "/usr/bin/lsof"
    } else {
        "lsof"
    }
}

fn owns_listeners(port: u16, child: &Child) -> bool {
    let group = child.id() as i32;
    if group <= 1 || unsafe { libc::getpgid(group) } != group {
        return false;
    }
    let Ok(out) = Command::new(lsof_bin())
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

pub(crate) fn port_occupants(port: u16) -> Vec<super::PortOccupant> {
    let Ok(out) = Command::new(lsof_bin())
        .args(["-nP", "-F", "pc", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() || out.stdout.is_empty() {
        return Vec::new();
    }
    parse_lsof_occupants(&String::from_utf8_lossy(&out.stdout))
}

fn parse_lsof_occupants(raw: &str) -> Vec<super::PortOccupant> {
    let mut seen = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    let mut current_pid: Option<u32> = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            if let Some(pid) = current_pid
                && seen.insert(pid)
            {
                result.push(super::PortOccupant {
                    pid,
                    name: String::new(),
                });
            }
            current_pid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix('c')
            && let Some(pid) = current_pid
            && seen.insert(pid)
        {
            result.push(super::PortOccupant {
                pid,
                name: rest.trim().replace("\\x20", " "),
            });
        }
    }
    if let Some(pid) = current_pid
        && seen.insert(pid)
    {
        result.push(super::PortOccupant {
            pid,
            name: String::new(),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Jobs,
        process::{check_port, ensure_idle, perform, test_job},
    };
    use quicklauncher::toolchain::Toolchain;
    use std::{fs, net::TcpListener, os::unix::fs::PermissionsExt};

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
        cmd.args([
            "-c",
            r#"import socket, time
s = socket.socket()
s.bind(('127.0.0.1', 0))
s.listen()
print(s.getsockname()[1], flush=True)
time.sleep(10)"#,
        ]);
        let (mut proc, stdout, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let port = line.trim().parse().unwrap();
        let foreign = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let unrelated = check_port(foreign.local_addr().unwrap().port(), Some(&proc));
        let conflict = check_port(port, None);
        let own = check_port(port, Some(&proc));
        proc.stop().unwrap();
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
        stop_with(&mut c, |child, sig| {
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
        assert!(stop_with(&mut c, |_, _| Err("拒绝".into())).is_err());
        assert!(!finished(&mut c).unwrap());
        stop_with(&mut c, signal).unwrap();
        assert!(finished(&mut c).unwrap());
    }

    #[test]
    fn update_requires_idle_jobs() {
        let mut job = test_job("Demo", Default::default(), None);
        job.busy = true;
        let jobs: Jobs = std::sync::Arc::new(std::sync::Mutex::new([("Demo".into(), job)].into()));
        assert!(ensure_idle(&jobs).is_err());
        let child = Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        {
            let mut jobs = jobs.lock().unwrap();
            let job = jobs.get_mut("Demo").unwrap();
            job.busy = false;
            job.child = Some(ManagedProcess { child });
        }
        let blocked = ensure_idle(&jobs).is_err();
        let mut proc = jobs
            .lock()
            .unwrap()
            .get_mut("Demo")
            .unwrap()
            .child
            .take()
            .unwrap();
        proc.child.kill().unwrap();
        proc.child.wait().unwrap();
        assert!(blocked);
        assert!(ensure_idle(&jobs).is_ok());
    }

    #[test]
    fn overlapping_starts_ignore_scan_port() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        for exe in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
                maven_settings: None,
            })
        };
        // 预检同时检查 IPv4 和 IPv6。避开其他并行测试通过端口 0 分配的临时端口段。
        let mut ports = (20_000..40_000).filter(|&port| check_port(port, None).is_ok());
        let old = ports.next().unwrap();
        let new = ports.next().unwrap();
        let jobs = Jobs::default();
        for (id, port) in [("A", new), ("B", old)] {
            let path = dir.join(id);
            fs::create_dir(&path).unwrap();
            fs::write(
                path.join("pom.xml"),
                format!("<project><artifactId>{id}</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties></project>"),
            )
            .unwrap();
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
                c.child.wait().unwrap();
            }
        }
        result.unwrap();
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
        job.child = Some(ManagedProcess { child });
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
        job.child = Some(ManagedProcess { child: c });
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
        let dir = quicklauncher::canonicalize_clean(temp.path()).unwrap();
        let web = dir.join("web");
        let repo = dir.join("repo");
        let id = web.to_str().unwrap();
        for p in ["bin", "web", "lib"] {
            fs::create_dir(dir.join(p)).unwrap();
        }
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let mvn = dir.join("bin/mvn");
        fs::write(
            &mvn,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"install\" ] && { mkdir -p ../repo/a/lib/1; cp ../lib/pom.xml ../repo/a/lib/1/lib-1.pom; echo jar > ../repo/a/lib/1/lib-1.jar; exit 0; }; done\ntrap 'touch stopping; sleep 1; exit 0' TERM\ntouch ready\nwhile :; do sleep 1; done\n",
        )
        .unwrap();
        fs::set_permissions(mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
                maven_settings: None,
            })
        };
        let dep = "<groupId>a</groupId><artifactId>lib</artifactId><version>1</version>";
        fs::write(dir.join("lib/pom.xml"), format!("<project>{dep}</project>")).unwrap();
        let pom = |port: u16| {
            fs::write(
                web.join("pom.xml"),
                format!("<project><artifactId>web</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties><dependencies><dependency>{dep}</dependency></dependencies></project>"),
            )
            .unwrap()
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
        let aggregate = web.join("target/quicklauncher-deps.xml");
        assert!(
            crate::process::perform_with_repo(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                None,
                tools
            )
            .0
            .is_err()
        );
        let blocked = crate::read_snapshot(&jobs, id).diagnosis.unwrap();
        assert_eq!(blocked.code, "NET001");
        assert!(blocked.line.is_none() && blocked.summary.contains(&port.to_string()));
        assert!(!aggregate.exists());
        let free = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        pom(free);
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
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
        crate::process::perform_with_repo(
            &jobs,
            id,
            "restart",
            Some(old),
            true,
            Some(&repo),
            None,
            tools,
        )
        .0
        .unwrap();
        wait("ready");
        fs::remove_file(web.join("stopping")).unwrap();
        let instance = jobs.lock().unwrap()[id].instance.unwrap();
        assert_ne!(old, instance);
        assert_eq!(crate::read_snapshot(&jobs, id).ports[id], Some(free));
        fs::write(&aggregate, "marker").unwrap();
        let broken = dir.join("broken.xml");
        for bad_xml in [
            "<settings><broken></settings>",
            "<settings/><?xml version=\"1.0\"?>",
            "<settings><1bad/></settings>",
            "<settings><server id=\"a<b\"/></settings>",
            "<settings><password>ab]]>cd</password></settings>",
            "<settings/><!DOCTYPE settings>",
            "<settings><a b=\"1\"c=\"2\"/></settings>",
            "<?xml version=\"1.0\" bogus=\"1\"?><settings/>",
            "<settings><password>&#1;</password></settings>",
        ] {
            fs::write(&broken, bad_xml).unwrap();
            for build in [true, false] {
                let err = crate::process::perform_with_repo(
                    &jobs,
                    id,
                    "restart",
                    Some(instance),
                    build,
                    Some(&repo),
                    None,
                    || {
                        Ok(Toolchain {
                            maven_settings: Some(broken.clone()),
                            ..tools()?
                        })
                    },
                )
                .0
                .unwrap_err();
                assert!(err.contains("broken.xml"), "xml={bad_xml} err={err}");
                assert_eq!(jobs.lock().unwrap()[id].instance, Some(instance));
                assert!(!web.join("stopping").exists());
                assert_eq!(fs::read_to_string(&aggregate).unwrap(), "marker");
            }
        }
        // 另一个启动器正在安装时，重启预检不能停止现有服务或改写聚合文件。
        let external = fs::File::open(web.join("target/quicklauncher-sources.lock")).unwrap();
        external.try_lock().unwrap();
        let conflict = crate::process::perform_with_repo(
            &jobs,
            id,
            "restart",
            Some(instance),
            true,
            Some(&repo),
            None,
            tools,
        )
        .0
        .unwrap_err();
        assert!(conflict.contains("正在构建"), "{conflict}");
        assert_eq!(jobs.lock().unwrap()[id].instance, Some(instance));
        assert!(!web.join("stopping").exists());
        drop(external);
        super::FAIL_NEXT_STOP.set(true);
        let err = crate::process::perform_with_repo(
            &jobs,
            id,
            "restart",
            Some(instance),
            true,
            Some(&repo),
            None,
            tools,
        )
        .0
        .unwrap_err();
        assert_eq!(err, "模拟停止失败");
        let failed = crate::read_snapshot(&jobs, id);
        assert_eq!(failed.states[id], "停止失败");
        assert_eq!(failed.instances[id], instance);
        assert!(failed.diagnosis.is_none());
        assert!(
            crate::process::perform_with_repo(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                None,
                tools
            )
            .0
            .is_err()
        );
        assert!(
            crate::process::perform_with_repo(
                &jobs,
                id,
                "restart",
                Some(old),
                true,
                Some(&repo),
                None,
                tools
            )
            .0
            .is_err()
        );
        pom(port);
        assert!(
            crate::process::perform_with_repo(
                &jobs,
                id,
                "restart",
                Some(instance),
                true,
                Some(&repo),
                None,
                tools
            )
            .0
            .is_err()
        );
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

    #[test]
    fn port_conflict_reports_pid_and_process_name() {
        let parsed =
            parse_lsof_occupants("p1000\np1234\ncGoogle\\x20Chrome\np1234\ncjava\np5678\ncnode\n");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].pid, 1000);
        assert_eq!(parsed[0].name, "");
        assert_eq!(parsed[1].pid, 1234);
        assert_eq!(parsed[1].name, "Google Chrome");
        assert_eq!(parsed[2].pid, 5678);
        assert_eq!(parsed[2].name, "node");

        use std::io::{BufRead, BufReader};
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.args([
            "-c",
            r#"import socket, time
s = socket.socket()
s.bind(('127.0.0.1', 0))
s.listen()
print(s.getsockname()[1], flush=True)
time.sleep(10)"#,
        ]);
        let (mut proc, stdout, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let pid = proc.id();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let port: u16 = line.trim().parse().unwrap();
        let err = check_port(port, None).unwrap_err();
        proc.stop().unwrap();
        assert!(err.contains(&format!("PID {pid}")), "实际错误：{err}");
        assert!(err.contains("已被占用"), "实际错误：{err}");
    }

    #[test]
    fn stop_all_stops_multiple_running_jobs() {
        let jobs = Jobs::default();
        for name in ["A", "B"] {
            let mut cmd = Command::new("/bin/sleep");
            cmd.arg("20");
            let (proc, _, _) = ManagedProcess::spawn_piped(cmd).unwrap();
            let mut job = test_job(name, Default::default(), None);
            job.child = Some(proc);
            job.instance = Some(1);
            {
                let mut out = job.output.lock().unwrap();
                out.started_at = Some(1000);
                out.ready_ms = Some(500);
                out.url = Some("http://localhost:9080/".into());
            }
            jobs.lock().unwrap().insert(name.into(), job);
        }
        let mut busy_job = test_job("C", Default::default(), None);
        busy_job.busy = true;
        jobs.lock().unwrap().insert("C".into(), busy_job);

        let err = crate::process::stop_all(&jobs).unwrap_err();
        assert!(
            err.contains("已停止 2 个服务") && err.contains("处理中"),
            "实际：{err}"
        );
        let snap = crate::read_snapshot(&jobs, "A");
        assert_eq!(snap.states["A"], "已停止");
        assert_eq!(snap.states["B"], "已停止");
        assert_eq!(snap.states["C"], "处理中");
        assert!(snap.instances.is_empty());
        assert!(snap.timings.is_empty());
        assert!(snap.urls.is_empty());
    }

    #[test]
    #[ignore = "需要本机 javac 和 jar"]
    fn pipeline_skips_only_compatible_downstream() {
        let tmp = tempfile::tempdir().unwrap();
        let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let web = root.join("web");
        let repo = root.join("repo");
        let id = web.to_str().unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", root.join("bin").join(exe)).unwrap();
        }
        let mvn = root.join("bin/mvn");
        fs::write(
            &mvn,
            r#"#!/bin/sh
set -e
case " $* " in
  *" g:common "*) cp next.jar ../repo/g/common/1/common-1.jar ;;
  *" g:down "*) echo rebuilt > ../repo/g/down/1/down-1.jar; touch downstream ;;
  *" tomcat7:run "*) touch served; exec sleep 30 ;;
  *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(root.clone()),
                maven: Some(root.clone()),
                maven_settings: None,
            })
        };
        let mut deps = String::new();
        for name in ["common", "down", "web"] {
            let dir = root.join(name);
            fs::create_dir_all(dir.join("src/main/java")).unwrap();
            let gav =
                format!("<groupId>g</groupId><artifactId>{name}</artifactId><version>1</version>");
            let pom = format!("<project>{gav}{deps}</project>");
            fs::write(dir.join("pom.xml"), &pom).unwrap();
            let target = repo.join(format!("g/{name}/1"));
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join(format!("{name}-1.pom")), pom).unwrap();
            fs::write(target.join(format!("{name}-1.jar")), "fixture").unwrap();
            deps = format!("<dependencies><dependency>{gav}</dependency></dependencies>");
        }
        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert(id.into(), test_job(id, web.clone(), None));
        let java = root.join("common/src/main/java/Common.java");
        for (index, method) in [
            "int f(){return 1;}",
            "int f(){return 2;}",
            "long f(){return 2;}",
        ]
        .iter()
        .enumerate()
        {
            fs::write(&java, format!("public class Common {{ public {method} }}")).unwrap();
            assert!(
                Command::new("javac")
                    .args(["-proc:none", "-d"])
                    .arg(&web)
                    .arg(&java)
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                Command::new("jar")
                    .current_dir(&web)
                    .args(["cf", "next.jar", "Common.class"])
                    .status()
                    .unwrap()
                    .success()
            );
            if index == 0 {
                fs::copy(web.join("next.jar"), repo.join("g/common/1/common-1.jar")).unwrap();
                fs::write(repo.join("g/down/1/down-1.jar"), "baseline").unwrap();
            }
            crate::process::perform_with_repo(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                None,
                tools,
            )
            .0
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !web.join("served").exists() {
                assert!(
                    Instant::now() < deadline,
                    "{:?}",
                    crate::read_snapshot(&jobs, id).lines
                );
                thread::sleep(Duration::from_millis(20));
            }
            let snap = crate::read_snapshot(&jobs, id);
            perform(&jobs, id, "stop", snap.instances.get(id).copied(), tools).unwrap();
            assert_eq!(
                web.join("downstream").exists(),
                index == 2,
                "{:?}",
                snap.lines
            );
            assert_eq!(
                snap.lines.iter().any(|l| l.contains("复用 1 个下游模块")),
                index == 1,
                "{:?}",
                snap.lines
            );
            fs::remove_file(web.join("served")).unwrap();
        }
    }

    #[test]
    fn shared_build_waits_replans_and_cancels_independently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(root.join("bin")).unwrap();
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", root.join("bin").join(exe)).unwrap();
        }
        let mvn = root.join("bin/mvn");
        fs::write(
            &mvn,
            r#"#!/bin/sh
set -e
case " $* " in
  *" install "*)
    echo install >> ../runs
    while [ ! -e ../allow-install ]; do [ -e ../runs ] || exit 1; sleep 0.03; done
    if [ -e ../fail ]; then exit 1; fi
    name=common
    if [ -f name ]; then name=$(cat name); fi
    dir=../repo/g/$name/1
    mkdir -p "$dir"
    cp "../$name/pom.xml" "$dir/$name-1.pom"
    echo jar > "$dir/$name-1.jar" ;;
  *" tomcat7:run "*) echo "$JAVA_HOME" > served; exec sleep 20 ;;
  *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(root.clone()),
                maven: Some(root.clone()),
                maven_settings: None,
            })
        };
        let jobs = Jobs::default();
        let gav = "<groupId>g</groupId><artifactId>common</artifactId><version>1</version>";
        fs::create_dir(root.join("common")).unwrap();
        fs::write(
            root.join("common/pom.xml"),
            format!("<project>{gav}</project>"),
        )
        .unwrap();
        for id in ["a", "b", "c"] {
            let web = root.join(id);
            fs::create_dir(&web).unwrap();
            fs::write(web.join("pom.xml"),format!("<project><artifactId>{id}</artifactId><dependencies><dependency>{gav}</dependency></dependencies></project>")).unwrap();
            jobs.lock()
                .unwrap()
                .insert(id.into(), test_job(id, web, None));
        }
        let start = |id| {
            let defaults = tools().unwrap();
            let root = root.clone();
            crate::process::perform_with_loader(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                move |_, project| {
                    let data = crate::projects::Projects::load(&root.join("projects.json"))?;
                    Ok((data.tools_for(project, &defaults), Some(root.clone())))
                },
            )
            .0
            .unwrap()
        };
        let wait = |condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "{:?}",
                    crate::read_snapshot(&jobs, "b").lines
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        start("a");
        wait(&|| root.join("runs").exists());
        let other = root.join("other");
        fs::create_dir_all(other.join("bin")).unwrap();
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", other.join("bin").join(exe)).unwrap();
        }
        let mismatch = crate::process::perform_with_repo(
            &jobs,
            "b",
            "start",
            None,
            true,
            Some(&repo),
            Some(&root),
            || {
                Ok(Toolchain {
                    jdk: Some(other.clone()),
                    maven: Some(root.clone()),
                    maven_settings: None,
                })
            },
        )
        .0;
        assert!(mismatch.unwrap_err().contains("工具链"));
        start("b");
        start("c");
        let snap = crate::read_snapshot(&jobs, "c");
        assert_eq!(snap.states["c"], "构建中");
        perform(&jobs, "c", "stop", snap.instances.get("c").copied(), tools).unwrap();
        fs::write(root.join("allow-install"), "").unwrap();
        wait(&|| root.join("a/served").exists() && root.join("b/served").exists());
        assert!(!root.join("c/served").exists());
        assert_eq!(fs::read_to_string(root.join("runs")).unwrap(), "install\n");
        crate::process::stop_all(&jobs).unwrap();
        fs::remove_file(repo.join("g/common/1/common-1.jar")).unwrap();
        for file in ["a/served", "b/served", "allow-install", "runs"] {
            fs::remove_file(root.join(file)).unwrap();
        }
        fs::write(root.join("fail"), "").unwrap();
        start("a");
        wait(&|| root.join("runs").exists());
        start("b");
        fs::write(root.join("allow-install"), "").unwrap();
        wait(&|| crate::read_snapshot(&jobs, "b").states["b"] == "异常");
        assert_eq!(
            crate::read_snapshot(&jobs, "b").diagnosis.unwrap().code,
            "QL001"
        );
        assert!(!root.join("b/served").exists());
        assert_eq!(fs::read_to_string(root.join("runs")).unwrap(), "install\n");
        // 三组互不相交的依赖，前两个安装进程被闸门阻塞，第三个必须等待名额。
        for file in ["allow-install", "runs", "fail"] {
            fs::remove_file(root.join(file)).unwrap();
        }
        for id in ["a", "b", "c"] {
            let name = format!("lib-{id}");
            let dir = root.join(&name);
            fs::create_dir(&dir).unwrap();
            let coord = gav.replace("common", &name);
            fs::write(dir.join("pom.xml"), format!("<project>{coord}</project>")).unwrap();
            fs::write(root.join(id).join("name"), &name).unwrap();
            fs::write(root.join(id).join("pom.xml"),format!("<project><artifactId>{id}</artifactId><dependencies><dependency>{coord}</dependency></dependencies></project>")).unwrap();
            start(id);
        }
        let limit = std::thread::available_parallelism().map_or(1, |n| n.get().min(2));
        assert_eq!(
            jobs.lock()
                .unwrap()
                .values()
                .filter(|j| j.child.is_some())
                .count(),
            limit
        );
        let queued = crate::read_snapshot(&jobs, "c");
        assert!(queued.lines.iter().any(|l| l.contains("构建名额")));
        // 排队期间切换项目 JDK，恢复时实际子进程必须采用新配置。
        let config = serde_json::json!({"added": [], "hidden": [], "tools": {"c": {"jdk": other}}});
        fs::write(root.join("projects.json"), config.to_string()).unwrap();
        fs::write(root.join("allow-install"), "").unwrap();
        wait(&|| {
            ["a", "b", "c"]
                .iter()
                .all(|id| root.join(id).join("served").exists())
        });
        assert_eq!(
            fs::read_to_string(root.join("runs"))
                .unwrap()
                .lines()
                .count(),
            3
        );
        crate::process::stop_all(&jobs).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("c/served")).unwrap().trim(),
            other.to_str().unwrap()
        );
    }

    #[test]
    fn queued_build_reloads_all_tool_sources_and_ignores_stale_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let repo_a = root.join("repo-a");
        let repo_b = root.join("repo-b");
        let settings_a = root.join("settings-a.xml");
        let settings_b = root.join("settings-b.xml");
        fs::write(
            &settings_a,
            format!(
                "<settings><localRepository>{}</localRepository></settings>",
                repo_a.display()
            ),
        )
        .unwrap();
        fs::write(
            &settings_b,
            format!(
                "<settings><localRepository>{}</localRepository></settings>",
                repo_b.display()
            ),
        )
        .unwrap();

        let make_jdk = |name: &str, version: &str| {
            let dir = root.join(name);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(dir.join("release"), format!("JAVA_VERSION=\"{version}\"")).unwrap();
            for exe in ["java", "javac"] {
                std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
            }
            dir
        };
        let jdk_a = make_jdk("jdk-a", "1.8.0_201");
        let jdk_b = make_jdk("jdk-b", "17.0.10");

        let make_maven = |name: &str, tag: &str| {
            let dir = root.join(name);
            fs::create_dir_all(dir.join("bin")).unwrap();
            let mvn = dir.join("bin/mvn");
            let script = format!(
                r#"#!/bin/sh
set -e
settings=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-s" ]; then settings="$a"; prev=""; continue; fi
  if [ "$a" = "-s" ]; then prev="-s"; fi
done
repo="{default_repo}"
if [ -n "$settings" ]; then
  case "$settings" in
    *settings-b.xml) repo="{repo_b}" ;;
    *settings-a.xml) repo="{repo_a}" ;;
  esac
fi
case " $* " in
  *" install "*)
    name=common
    if [ -f name ]; then name=$(cat name); fi
    echo "{tag}:$JAVA_HOME:$MAVEN_HOME:$settings:$name" >> "{root}/runs"
    while [ ! -e "{root}/allow-install" ]; do [ -e "{root}/runs" ] || exit 1; sleep 0.03; done
    dir="$repo/g/$name/1"
    mkdir -p "$dir"
    cp "{root}/$name/pom.xml" "$dir/$name-1.pom"
    echo "{tag}:$JAVA_HOME:$settings" > "$dir/$name-1.jar" ;;
  *" tomcat7:run "*)
    echo "{tag}|$JAVA_HOME|$MAVEN_HOME|$settings" > served
    exec sleep 20 ;;
  *) exit 2 ;;
esac
"#,
                tag = tag,
                default_repo = repo_a.display(),
                repo_a = repo_a.display(),
                repo_b = repo_b.display(),
                root = root.display(),
            );
            fs::write(&mvn, script).unwrap();
            fs::set_permissions(mvn, fs::Permissions::from_mode(0o755)).unwrap();
            dir
        };
        let maven_a = make_maven("maven-a", "A");
        let maven_b = make_maven("maven-b", "B");

        let default_file = root.join("defaults.json");
        let write_defaults = |jdk: &std::path::Path, maven: &std::path::Path| {
            let defaults = Toolchain {
                jdk: Some(jdk.to_path_buf()),
                maven: Some(maven.to_path_buf()),
                maven_settings: Some(settings_a.clone()),
            };
            fs::write(&default_file, serde_json::to_string(&defaults).unwrap()).unwrap();
        };
        write_defaults(&jdk_a, &maven_a);

        let jobs = Jobs::default();
        let make_web = |id: &str, dep: &str| {
            let lib_dir = root.join(dep);
            if !lib_dir.exists() {
                fs::create_dir_all(&lib_dir).unwrap();
                fs::write(
                    lib_dir.join("pom.xml"),
                    format!("<project><groupId>g</groupId><artifactId>{dep}</artifactId><version>1</version></project>"),
                )
                .unwrap();
            }
            let web = root.join(id);
            fs::create_dir_all(&web).unwrap();
            fs::write(web.join("name"), dep).unwrap();
            fs::write(
                web.join("pom.xml"),
                format!("<project><artifactId>{id}</artifactId><dependencies><dependency><groupId>g</groupId><artifactId>{dep}</artifactId><version>1</version></dependency></dependencies></project>"),
            )
            .unwrap();
            jobs.lock()
                .unwrap()
                .insert(id.into(), test_job(id, web, None));
        };

        let start = |id: &str| {
            let root = root.clone();
            let default_file = default_file.clone();
            crate::process::perform_with_loader(
                &jobs,
                id,
                "start",
                None,
                true,
                None,
                move |_, project| {
                    let defaults: Toolchain =
                        serde_json::from_slice(&fs::read(&default_file).map_err(crate::error)?)
                            .map_err(crate::error)?;
                    let data = crate::projects::Projects::load(&root.join("projects.json"))?;
                    Ok((data.tools_for(project, &defaults), Some(root.clone())))
                },
            )
            .0
            .unwrap()
        };

        let wait = |condition: &dyn Fn() -> bool, inspect: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(
                    Instant::now() < deadline,
                    "{inspect}: {:?}",
                    crate::read_snapshot(&jobs, inspect).lines
                );
                thread::sleep(Duration::from_millis(20));
            }
        };

        // 1. 容量排队期间同时变更：项目 Maven、全局默认 JDK、项目 settings（切换到 repo-b）。
        let limit = std::thread::available_parallelism().map_or(1, |n| n.get().min(2));
        let blockers: Vec<String> = (0..limit).map(|i| format!("blk-{i}")).collect();
        for (i, id) in blockers.iter().enumerate() {
            make_web(id, &format!("lib-blk-{i}"));
            start(id);
        }
        make_web("q-mvn", "lib-mvn");
        make_web("q-def", "lib-def");
        make_web("q-set", "lib-set");
        for id in ["q-mvn", "q-def", "q-set"] {
            start(id);
            assert!(
                crate::read_snapshot(&jobs, id)
                    .lines
                    .iter()
                    .any(|l| l.contains("构建名额"))
            );
        }

        // 等待期间修改全局默认 JDK 和 projects.json（项目 Maven + 项目 settings 切换仓库）。
        write_defaults(&jdk_b, &maven_a);
        let cfg = serde_json::json!({
            "added": [],
            "hidden": [],
            "tools": {
                "q-mvn": { "maven": maven_b },
                "q-set": { "maven_settings": settings_b }
            }
        });
        fs::write(root.join("projects.json"), cfg.to_string()).unwrap();
        fs::write(root.join("allow-install"), "").unwrap();

        for id in ["q-mvn", "q-def", "q-set"] {
            wait(&|| root.join(id).join("served").exists(), id);
        }
        crate::process::stop_all(&jobs).unwrap();

        let mvn_served = fs::read_to_string(root.join("q-mvn/served")).unwrap();
        assert_eq!(
            mvn_served.trim(),
            format!(
                "B|{}|{}|{}",
                jdk_b.display(),
                maven_b.display(),
                settings_a.display()
            )
        );
        let def_served = fs::read_to_string(root.join("q-def/served")).unwrap();
        assert_eq!(
            def_served.trim(),
            format!(
                "A|{}|{}|{}",
                jdk_b.display(),
                maven_a.display(),
                settings_a.display()
            )
        );
        let set_served = fs::read_to_string(root.join("q-set/served")).unwrap();
        assert_eq!(
            set_served.trim(),
            format!(
                "A|{}|{}|{}",
                jdk_b.display(),
                maven_a.display(),
                settings_b.display()
            )
        );
        assert!(repo_b.join("g/lib-set/1/lib-set-1.jar").is_file());
        assert!(!repo_a.join("g/lib-set/1/lib-set-1.jar").exists());

        // 2. 等待期间损坏 projects.json，恢复时必须失败且不以旧配置启动服务。
        for file in ["allow-install", "runs"] {
            let _ = fs::remove_file(root.join(file));
        }
        write_defaults(&jdk_a, &maven_a);
        fs::write(root.join("projects.json"), r#"{"added":[],"hidden":[]}"#).unwrap();
        for (i, id) in blockers.iter().enumerate() {
            let dep = format!("lib-blk2-{i}");
            let b_id = format!("{id}-b2");
            make_web(&b_id, &dep);
            start(&b_id);
        }
        make_web("q-bad", "lib-bad");
        start("q-bad");
        assert!(
            crate::read_snapshot(&jobs, "q-bad")
                .lines
                .iter()
                .any(|l| l.contains("构建名额"))
        );
        fs::write(root.join("projects.json"), "{").unwrap();
        fs::write(root.join("allow-install"), "").unwrap();
        wait(
            &|| crate::read_snapshot(&jobs, "q-bad").states["q-bad"] == "异常",
            "q-bad",
        );
        assert!(!root.join("q-bad/served").exists());
        crate::process::stop_all(&jobs).unwrap();

        // 3. 共享等待期间修改环境后，旧构建回执不得让新环境跳过重建。
        for file in ["allow-install", "runs"] {
            let _ = fs::remove_file(root.join(file));
        }
        write_defaults(&jdk_a, &maven_a);
        fs::write(root.join("projects.json"), r#"{"added":[],"hidden":[]}"#).unwrap();
        make_web("share-a", "shared-core");
        make_web("share-b", "shared-core");
        start("share-a");
        wait(&|| root.join("runs").exists(), "share-a");
        start("share-b");
        assert!(
            crate::read_snapshot(&jobs, "share-b")
                .lines
                .iter()
                .any(|l| l.contains("等待"))
        );
        // share-b 在等待期间切换到 jdk_b（仓库仍是 repo-a），不得复用 share-a 用 jdk_a 生成的回执。
        let switched = serde_json::json!({
            "added": [],
            "hidden": [],
            "tools": {
                "share-b": { "jdk": jdk_b }
            }
        });
        fs::write(root.join("projects.json"), switched.to_string()).unwrap();
        fs::write(root.join("allow-install"), "").unwrap();
        wait(
            &|| root.join("share-a/served").exists() && root.join("share-b/served").exists(),
            "share-b",
        );
        crate::process::stop_all(&jobs).unwrap();

        let runs = fs::read_to_string(root.join("runs")).unwrap();
        let shared_runs: Vec<_> = runs
            .lines()
            .filter(|l| l.ends_with(":shared-core"))
            .collect();
        assert_eq!(
            shared_runs.len(),
            2,
            "等待期间切换 JDK 后不能复用旧回执跳过安装：{runs}"
        );
        assert!(
            shared_runs
                .iter()
                .any(|l| l.contains(jdk_a.to_str().unwrap()))
        );
        assert!(
            shared_runs
                .iter()
                .any(|l| l.contains(jdk_b.to_str().unwrap()))
        );
        assert!(
            fs::read_to_string(root.join("share-a/served"))
                .unwrap()
                .contains(jdk_a.to_str().unwrap())
        );
        assert!(
            fs::read_to_string(root.join("share-b/served"))
                .unwrap()
                .contains(jdk_b.to_str().unwrap())
        );
    }

    #[test]
    fn pipeline_aborts_on_build_failure_and_supports_skip_mode() {
        let temp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(temp.path()).unwrap();
        let web = dir.join("web");
        let lib = dir.join("lib");
        let repo = dir.join("repo");
        let id = web.to_str().unwrap();
        for p in ["bin", "web", "lib"] {
            fs::create_dir(dir.join(p)).unwrap();
        }
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let mvn = dir.join("bin/mvn");
        fs::write(
            &mvn,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = \"install\" ] && echo '[ERROR] Could not find artifact demo:core:jar:1' >&2 && echo 'BUILD FAILURE' && exit 1; done\ntouch served\nwhile :; do sleep 1; done\n",
        )
        .unwrap();
        fs::set_permissions(&mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
                maven_settings: None,
            })
        };
        let dep = "<groupId>a</groupId><artifactId>lib</artifactId><version>1</version>";
        fs::write(lib.join("pom.xml"), format!("<project>{dep}</project>")).unwrap();
        fs::write(
            web.join("pom.xml"),
            format!("<project><artifactId>web</artifactId><dependencies><dependency>{dep}</dependency></dependencies></project>"),
        )
        .unwrap();
        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert(id.into(), test_job(id, web.clone(), None));

        // 1. 构建依赖失败（使用隔离本地仓库）：中止启动，不执行 tomcat7:run
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snap = crate::read_snapshot(&jobs, id);
            if snap.states[id] == "异常" {
                assert!(snap.lines.iter().any(|l| l.contains("依赖构建失败")));
                if snap.lines.iter().any(|l| l.contains("demo:core")) {
                    let diagnosis = snap.diagnosis.unwrap();
                    assert_eq!(diagnosis.code, "MVN002");
                    assert_eq!(diagnosis.stage, "依赖构建");
                    assert!(snap.lines[diagnosis.line.unwrap()].contains("demo:core"));
                } else {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                assert!(!web.join("served").exists());
                assert!(!web.join("target/quicklauncher-sources").exists());
                assert!(web.join("target/quicklauncher-sources.pending").exists());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "等待构建失败超时，当前状态：{}",
                snap.states[id]
            );
            thread::sleep(Duration::from_millis(30));
        }

        // 模拟 Maven 返回成功但没有生成依赖，不能进入服务阶段。
        fs::write(
            &mvn,
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = install ] && exit 0; done\ntouch served\n",
        )
        .unwrap();
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snap = crate::read_snapshot(&jobs, id);
            if snap.states[id] == "异常" {
                assert!(snap.lines.iter().any(|line| line.contains("lib-1.jar")));
                assert!(!web.join("served").exists());
                assert!(web.join("target/quicklauncher-sources.pending").exists());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        fs::write(&mvn, "#!/bin/sh\ntouch served\nwhile :; do sleep 1; done\n").unwrap();

        // 2. 跳过依赖直启（build_deps = false）：不生成聚合文件，直接执行 tomcat7:run
        let agg = web.join("target/quicklauncher-deps.xml");
        let _ = fs::remove_file(&agg);
        crate::process::perform_with_repo(
            &jobs,
            id,
            "start",
            None,
            false,
            Some(&repo),
            None,
            tools,
        )
        .0
        .unwrap();
        assert!(!agg.exists());
        let deadline = Instant::now() + Duration::from_secs(3);
        while !web.join("served").exists() {
            assert!(Instant::now() < deadline, "跳过依赖直启超时");
            thread::sleep(Duration::from_millis(20));
        }
        let inst = jobs.lock().unwrap()[id].instance;
        perform(&jobs, id, "stop", inst, tools).unwrap();
    }

    #[test]
    fn pipeline_survives_refresh_restart_precheck_failure_and_supports_stop() {
        let temp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(temp.path()).unwrap();
        let web = dir.join("web");
        let lib = dir.join("lib");
        let repo = dir.join("repo");
        let id = web.to_str().unwrap();
        for p in ["bin", "web", "lib"] {
            fs::create_dir(dir.join(p)).unwrap();
        }
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let mvn = dir.join("bin/mvn");
        fs::write(
            &mvn,
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"install\" ]; then\n    touch building\n    sleep 0.35\n    mkdir -p ../repo/a/lib/1; cp ../lib/pom.xml ../repo/a/lib/1/lib-1.pom; echo jar > ../repo/a/lib/1/lib-1.jar\n    exit 0\n  fi\ndone\ntouch served\nwhile :; do sleep 1; done\n",
        )
        .unwrap();
        fs::set_permissions(&mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
                maven_settings: None,
            })
        };
        let dep = "<groupId>a</groupId><artifactId>lib</artifactId><version>1</version>";
        fs::write(lib.join("pom.xml"), format!("<project>{dep}</project>")).unwrap();
        let write_web_pom = |port_xml: &str| {
            fs::write(
                web.join("pom.xml"),
                format!("<project><artifactId>web</artifactId>{port_xml}<dependencies><dependency>{dep}</dependency></dependencies></project>"),
            )
            .unwrap();
        };
        write_web_pom("");

        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert(id.into(), test_job(id, web.clone(), None));

        // 1. 构建中高频触发 read_snapshot/refresh，且在构建中触发一次预检失败的 restart，
        //    原构建管线必须完好继续并成功衔接启动 tomcat7:run，不能被误杀或断链。
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_building = false;
        let mut triggered_bad_restart = false;
        loop {
            let snap = crate::read_snapshot(&jobs, id);
            if snap.states[id] == "构建中" {
                saw_building = true;
                assert!(snap.timings.contains_key(id));
                if !triggered_bad_restart && web.join("building").exists() {
                    triggered_bad_restart = true;
                    let aggregate = web.join("target/quicklauncher-deps.xml");
                    fs::write(&aggregate, "active plan").unwrap();
                    write_web_pom(
                        "<properties><maven.tomcat.port>0</maven.tomcat.port></properties>",
                    );
                    let inst = snap.instances.get(id).copied();
                    assert!(
                        crate::process::perform_with_repo(
                            &jobs,
                            id,
                            "restart",
                            inst,
                            true,
                            Some(&repo),
                            None,
                            tools
                        )
                        .0
                        .is_err()
                    );
                    // 恢复预检前的输入，原构建才能提交相同的依赖图。
                    write_web_pom("");
                    let failed = crate::read_snapshot(&jobs, id);
                    assert_eq!(failed.instances.get(id).copied(), inst);
                    let report = failed.diagnosis.unwrap();
                    assert!(report.restart && report.line.is_none());
                    assert_eq!(fs::read_to_string(aggregate).unwrap(), "active plan");
                }
            }
            if web.join("served").exists() && snap.states[id] == "启动中" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "等待构建衔接启动超时，当前状态：{}，saw_building={saw_building}",
                snap.states[id]
            );
            thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_building && triggered_bad_restart);
        assert!(web.join("target/quicklauncher-sources").exists());
        assert!(!web.join("target/quicklauncher-sources.pending").exists());
        let inst = jobs.lock().unwrap()[id].instance;
        perform(&jobs, id, "stop", inst, tools).unwrap();

        fs::remove_file(repo.join("a/lib/1/lib-1.jar")).unwrap();
        // 2. 连续重启时，旧构建收到停止信号后仍应能读到自己的聚合文件。
        fs::write(&mvn, "#!/bin/sh\ntrap 'cat target/quicklauncher-deps.xml > at-stop; exit 0' TERM\ntouch building\nwhile :; do sleep 1; done\n").unwrap();
        write_web_pom("");
        let _ = fs::remove_file(web.join("building"));
        let _ = fs::remove_file(web.join("served"));
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let wait_building = || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !web.join("building").exists() {
                assert!(Instant::now() < deadline, "等待进入构建超时");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let aggregate = web.join("target/quicklauncher-deps.xml");
        for marker in ["first", "second"] {
            wait_building();
            fs::remove_file(web.join("building")).unwrap();
            fs::write(&aggregate, marker).unwrap();
            let inst = jobs.lock().unwrap()[id].instance;
            crate::process::perform_with_repo(
                &jobs,
                id,
                "restart",
                inst,
                true,
                Some(&repo),
                None,
                tools,
            )
            .0
            .unwrap();
            assert_eq!(fs::read_to_string(web.join("at-stop")).unwrap(), marker);
            assert!(fs::read_to_string(&aggregate).unwrap().contains("<module>"));
        }
        wait_building();
        // 3. 构建中点击停止，不能拉起 served。
        let inst = jobs.lock().unwrap()[id].instance;
        perform(&jobs, id, "stop", inst, tools).unwrap();
        thread::sleep(Duration::from_millis(500));
        assert!(!web.join("served").exists());
        assert_eq!(crate::read_snapshot(&jobs, id).states[id], "已停止");

        // 4. 全部停止及退出清理时，收到 TERM 的 Maven 仍可能读取聚合文件。
        fs::write(&mvn, "#!/bin/sh\ntrap 'touch stopping; while [ ! -f release ]; do sleep 0.02; done; exit 0' TERM\ntouch building\nwhile :; do sleep 1; done\n").unwrap();
        for exiting in [false, true] {
            for name in ["building", "stopping", "release"] {
                let _ = fs::remove_file(web.join(name));
            }
            crate::process::perform_with_repo(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                None,
                tools,
            )
            .0
            .unwrap();
            wait_building();
            let lock = fs::File::options()
                .read(true)
                .write(true)
                .open(web.join("target/quicklauncher-sources.lock"))
                .unwrap();
            let blocked = thread::scope(|scope| {
                let stop = scope.spawn(|| {
                    if exiting {
                        crate::process::drain_jobs(&jobs);
                    } else {
                        assert_eq!(crate::process::stop_all(&jobs).unwrap(), 1);
                    }
                });
                let deadline = Instant::now() + Duration::from_secs(3);
                while !web.join("stopping").exists() {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(10));
                }
                let blocked = matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock));
                fs::write(web.join("release"), "").unwrap();
                stop.join().unwrap();
                blocked
            });
            assert!(blocked, "确认进程退出前不可释放构建锁");
            lock.try_lock().unwrap();
        }
    }

    #[test]
    fn transition_window_blocks_restart_and_allows_stop_all() {
        let jobs = Jobs::default();
        let mut job = test_job("demo/web", Default::default(), Some(9080));
        job.instance = Some(77);
        job.pipeline = Some(crate::process::LaunchPipeline::empty_for_test());
        {
            let mut out = job.output.lock().unwrap();
            out.building = true;
            out.started_at = Some(1000);
        }
        jobs.lock().unwrap().insert("demo/web".into(), job);

        let snap = crate::read_snapshot(&jobs, "demo/web");
        assert_eq!(snap.states["demo/web"], "构建中");
        assert!(snap.timings.contains_key("demo/web"));

        // 过渡态触发 restart 必须被拒绝，且不得清空 j.pipeline。
        let (res, attempted) = crate::process::perform_with_state(
            &jobs,
            "demo/web",
            "restart",
            Some(77),
            true,
            None,
            || Ok(Toolchain::default()),
        );
        assert!(!attempted);
        assert!(res.unwrap_err().contains("正在切换构建阶段"));
        assert!(jobs.lock().unwrap()["demo/web"].pipeline.is_some());

        // 过渡态执行 stop_all 必须取消管线并准确计入已停止数量。
        assert_eq!(crate::process::stop_all(&jobs).unwrap(), 1);
        let stopped = crate::read_snapshot(&jobs, "demo/web");
        assert_eq!(stopped.states["demo/web"], "已停止");
        assert!(jobs.lock().unwrap()["demo/web"].pipeline.is_none());
    }

    #[test]
    fn pipeline_tolerates_transient_residual_and_catches_persistent_residual() {
        let temp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(temp.path()).unwrap();
        let web = dir.join("web");
        let lib = dir.join("lib");
        let repo = dir.join("repo");
        let id = web.to_str().unwrap();
        for p in ["bin", "web", "lib"] {
            fs::create_dir(dir.join(p)).unwrap();
        }
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", dir.join("bin").join(exe)).unwrap();
        }
        let mvn = dir.join("bin/mvn");
        let write_mvn = |install_body: &str| {
            fs::write(
                &mvn,
                format!(
                    "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"install\" ]; then\n    {install_body}\n  fi\ndone\ntouch served\nwhile :; do sleep 1; done\n"
                ),
            )
            .unwrap();
            fs::set_permissions(&mvn, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let tools = || {
            Ok(Toolchain {
                jdk: Some(dir.clone()),
                maven: Some(dir.clone()),
                maven_settings: None,
            })
        };
        let dep = "<groupId>a</groupId><artifactId>lib</artifactId><version>1</version>";
        fs::write(lib.join("pom.xml"), format!("<project>{dep}</project>")).unwrap();
        fs::write(
            web.join("pom.xml"),
            format!("<project><artifactId>web</artifactId><dependencies><dependency>{dep}</dependency></dependencies></project>"),
        )
        .unwrap();

        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert(id.into(), test_job(id, web.clone(), None));

        // 1. 组长退出后子进程仅短暂存活 ~120ms（模拟 Windows Job Object 退出瞬间残留）：宽限后必须成功推进启动。
        write_mvn(
            "mkdir -p ../repo/a/lib/1; cp ../lib/pom.xml ../repo/a/lib/1/lib-1.pom; echo jar > ../repo/a/lib/1/lib-1.jar; sleep 0.12 &\n    exit 0",
        );
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !web.join("served").exists() {
            let snap = crate::read_snapshot(&jobs, id);
            assert_ne!(snap.states[id], "进程组残留", "短暂残留不应提前误判失败");
            assert!(Instant::now() < deadline, "等待宽限推进启动超时");
            thread::sleep(Duration::from_millis(20));
        }
        let inst = jobs.lock().unwrap()[id].instance;
        perform(&jobs, id, "stop", inst, tools).unwrap();

        fs::remove_file(repo.join("a/lib/1/lib-1.jar")).unwrap();
        // 2. 真正的长期残留子进程（超过宽限期）：必须报告「进程组残留」、中止启动，且可停止清理。
        let _ = fs::remove_file(web.join("served"));
        write_mvn("sleep 15 &\n    exit 0");
        crate::process::perform_with_repo(&jobs, id, "start", None, true, Some(&repo), None, tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snap = crate::read_snapshot(&jobs, id);
            if snap.states[id] == "进程组残留" {
                assert!(!web.join("served").exists());
                let lock = fs::File::open(web.join("target/quicklauncher-sources.lock")).unwrap();
                assert!(matches!(
                    lock.try_lock_shared(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "等待持久残留检测超时，当前状态：{}",
                snap.states[id]
            );
            thread::sleep(Duration::from_millis(25));
        }
        let inst = jobs.lock().unwrap()[id].instance;
        perform(&jobs, id, "stop", inst, tools).unwrap();
        assert_eq!(crate::read_snapshot(&jobs, id).states[id], "已停止");
    }

    #[test]
    fn skip_deps_start_respects_scope_root_for_idea_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let web = root.join("proj/web");
        fs::create_dir_all(root.join(".idea")).unwrap();
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        for exe in ["java", "javac"] {
            std::os::unix::fs::symlink("/usr/bin/true", root.join("bin").join(exe)).unwrap();
        }
        let settings = root.join("settings_outer.xml");
        fs::write(&settings, "<settings/>").unwrap();
        fs::write(
            root.join(".idea/workspace.xml"),
            r#"<project><component name="MavenImportPreferences"><option name="generalSettings"><MavenGeneralSettings>
                <option name="userSettingsFile" value="$PROJECT_DIR$/settings_outer.xml" />
            </MavenGeneralSettings></option></component></project>"#,
        )
        .unwrap();
        fs::write(
            web.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version></project>",
        )
        .unwrap();
        let mvn = root.join("bin/mvn");
        fs::write(
            &mvn,
            "#!/bin/sh\nprintf '%s\n' \"$*\" > args.txt\nexec sleep 20\n",
        )
        .unwrap();
        fs::set_permissions(&mvn, fs::Permissions::from_mode(0o755)).unwrap();
        let tools = || {
            Ok(Toolchain {
                jdk: Some(root.clone()),
                maven: Some(root.clone()),
                maven_settings: None,
            })
        };
        let jobs = Jobs::default();
        let id = "proj/web";
        jobs.lock()
            .unwrap()
            .insert(id.into(), test_job(id, web.clone(), None));

        // 1. 跳过依赖直启且 scope_root 限定在 web 内时，不越界读取外层 .idea/workspace.xml
        crate::process::perform_with_state(&jobs, id, "start", None, false, Some(&web), tools)
            .0
            .unwrap();
        let args_file = web.join("args.txt");
        let deadline = Instant::now() + Duration::from_secs(3);
        while !args_file.exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(&args_file).unwrap().trim(),
            "tomcat7:run"
        );
        crate::process::stop_all(&jobs).unwrap();
        fs::remove_file(&args_file).unwrap();

        // 2. 跳过依赖直启且 scope_root 覆盖外层 .idea 时，自动携带 -s settings_outer.xml
        crate::process::perform_with_state(&jobs, id, "start", None, false, Some(&root), tools)
            .0
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !args_file.exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(&args_file).unwrap().trim(),
            format!("-s {} tomcat7:run", settings.display())
        );
        crate::process::stop_all(&jobs).unwrap();

        // 3. 自动配置失效后直启仍须告知回退目标。
        fs::remove_file(&settings).unwrap();
        crate::process::perform_with_state(&jobs, id, "start", None, false, Some(&root), tools)
            .0
            .unwrap();
        let snapshot = crate::read_snapshot(&jobs, id);
        crate::process::stop_all(&jobs).unwrap();
        assert!(
            snapshot
                .lines
                .iter()
                .any(|line| line.contains("settings_outer.xml") && line.contains("Maven 默认配置"))
        );
    }
}
