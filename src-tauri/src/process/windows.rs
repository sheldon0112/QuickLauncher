use super::ProcessState;
use crate::{Result, error};
use std::{
    io,
    mem::size_of,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, FALSE, HANDLE, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_PROCESS_ID_LIST,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
};

struct JobHandle(HANDLE);

unsafe impl Send for JobHandle {}

impl Drop for JobHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub struct ManagedProcess {
    child: Child,
    job: JobHandle,
}

impl ManagedProcess {
    pub fn spawn_piped(mut cmd: Command) -> Result<(Self, ChildStdout, ChildStderr)> {
        let raw_job = unsafe { CreateJobObjectW(null(), null()) };
        if raw_job.is_null() {
            return Err(format!(
                "创建进程作业对象失败：{}",
                io::Error::last_os_error()
            ));
        }
        let job = JobHandle(raw_job);

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(format!(
                "配置进程作业对象失败：{}",
                io::Error::last_os_error()
            ));
        }

        let mut child = cmd
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(error)?;

        let assigned = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        if assigned == 0 {
            let err = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("绑定进程作业对象失败：{err}"));
        }

        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        Ok((Self { child, job }, stdout, stderr))
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn poll_state(&mut self) -> Result<ProcessState> {
        match self.child.try_wait().map_err(error)? {
            Some(status) => {
                if job_process_count(&self.job)? == 0 {
                    Ok(ProcessState::ExitedClean(status))
                } else {
                    Ok(ProcessState::LeaderExitedWithResiduals(status))
                }
            }
            None => Ok(ProcessState::Running),
        }
    }

    pub fn stop(&mut self) -> Result<()> {
        if matches!(self.poll_state()?, ProcessState::ExitedClean(_)) {
            return Ok(());
        }
        let ok = unsafe { TerminateJobObject(self.job.0, 1) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if matches!(self.poll_state(), Ok(ProcessState::ExitedClean(_))) {
                return Ok(());
            }
            return Err(format!("终止进程组失败：{err}"));
        }
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let state = self.poll_state();
            if matches!(state, Ok(ProcessState::ExitedClean(_))) {
                return Ok(());
            }
            if Instant::now() >= end {
                state?;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        Err("未能确认进程组退出".into())
    }

    pub fn owns_port_listeners(&self, port: u16) -> bool {
        let pids = listening_pids(port);
        if pids.is_empty() {
            return false;
        }
        pids.into_iter().all(|pid| is_pid_in_job(pid, &self.job))
    }
}

fn job_process_count(job: &JobHandle) -> Result<u32> {
    let mut capacity = 16usize;
    loop {
        let bytes = size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() + capacity * size_of::<usize>();
        let words = bytes.div_ceil(size_of::<usize>());
        let mut buf = vec![0usize; words];
        let mut returned = 0u32;
        let ok = unsafe {
            QueryInformationJobObject(
                job.0,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut _,
                (words * size_of::<usize>()) as u32,
                &mut returned,
            )
        };
        if ok != 0 {
            let list = unsafe { &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST) };
            return Ok(list.NumberOfProcessIdsInList);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            capacity *= 2;
            continue;
        }
        return Err(format!("查询进程组状态失败：{err}"));
    }
}

fn is_pid_in_job(pid: u32, job: &JobHandle) -> bool {
    if pid == 0 {
        return false;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if handle.is_null() {
        return false;
    }
    let mut inside = FALSE;
    let ok = unsafe { IsProcessInJob(handle, job.0, &mut inside) };
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && inside != 0
}

fn listening_pids(port: u16) -> Vec<u32> {
    let mut pids = Vec::new();
    collect_tcp_v4(port, &mut pids);
    collect_tcp_v6(port, &mut pids);
    pids
}

fn occupants_from_pids(pids: impl IntoIterator<Item = u32>) -> Vec<super::PortOccupant> {
    let mut seen = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    for pid in pids {
        if pid == 0 || !seen.insert(pid) {
            continue;
        }
        result.push(super::PortOccupant {
            pid,
            name: process_name(pid).unwrap_or_default(),
        });
    }
    result
}

pub(crate) fn port_occupants(port: u16) -> Vec<super::PortOccupant> {
    occupants_from_pids(listening_pids(port))
}

/// 单次读取系统 TCP 监听表判定端口归属与冲突，避免两次快照间 TOCTOU，
/// 且仅对非归属进程解析进程名（同端口重启热路径无需解析进程名）。
pub(crate) fn check_listeners(port: u16, owner: Option<&ManagedProcess>) -> Option<Result<()>> {
    let pids = listening_pids(port);
    if pids.is_empty() {
        return None;
    }
    if let Some(child) = owner
        && pids.iter().all(|&pid| is_pid_in_job(pid, &child.job))
    {
        return Some(Ok(()));
    }
    let foreign: Vec<u32> = match owner {
        Some(child) => pids
            .into_iter()
            .filter(|&pid| !is_pid_in_job(pid, &child.job))
            .collect(),
        None => pids,
    };
    let occupants = occupants_from_pids(foreign);
    if occupants.is_empty() {
        return None;
    }
    Some(Err(super::format_port_occupants(port, &occupants)))
}

fn process_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Some(
        std::path::Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(full),
    )
}

fn collect_tcp_v4(port: u16, pids: &mut Vec<u32>) {
    let mut size = 0u32;
    let ret = unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            FALSE,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    let words = (size as usize).div_ceil(size_of::<u32>());
    let mut buf = vec![0u32; words];
    size = (words * size_of::<u32>()) as u32;
    let ret = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut _,
            &mut size,
            FALSE,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != NO_ERROR {
        return;
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID) };
    let rows =
        unsafe { std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize) };
    for row in rows {
        let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
        if row.dwState == MIB_TCP_STATE_LISTEN as u32 && local_port == port {
            pids.push(row.dwOwningPid);
        }
    }
}

fn collect_tcp_v6(port: u16, pids: &mut Vec<u32>) {
    let mut size = 0u32;
    let ret = unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            FALSE,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return;
    }
    let words = (size as usize).div_ceil(size_of::<u32>());
    let mut buf = vec![0u32; words];
    size = (words * size_of::<u32>()) as u32;
    let ret = unsafe {
        GetExtendedTcpTable(
            buf.as_mut_ptr() as *mut _,
            &mut size,
            FALSE,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != NO_ERROR {
        return;
    }
    let table = unsafe { &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID) };
    let rows =
        unsafe { std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize) };
    for row in rows {
        let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
        if row.dwState == MIB_TCP_STATE_LISTEN as u32 && local_port == port {
            pids.push(row.dwOwningPid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::check_port;
    use std::net::TcpListener;

    #[test]
    fn job_object_stops_child_cleanly() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", "ping -n 10 127.0.0.1 >NUL"]);
        let (mut proc, _, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        assert!(matches!(proc.poll_state().unwrap(), ProcessState::Running));
        proc.stop().unwrap();
        assert!(matches!(
            proc.poll_state().unwrap(),
            ProcessState::ExitedClean(_)
        ));
    }

    #[test]
    fn owned_wrapped_listener_and_foreign_rejection() {
        use std::io::{BufRead, BufReader};
        let mut cmd = Command::new("cmd.exe");
        cmd.args([
            "/C",
            "powershell",
            "-NoProfile",
            "-Command",
            "$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback,0);$l.Start();[Console]::Out.WriteLine($l.LocalEndpoint.Port);[Console]::Out.Flush();Start-Sleep -Seconds 15",
        ]);
        let (mut proc, stdout, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let port: u16 = line
            .trim()
            .trim_start_matches('\u{feff}')
            .parse()
            .unwrap_or_else(|e| panic!("解析端口失败（输出={line:?}）：{e}"));

        let foreign = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let foreign_port = foreign.local_addr().unwrap().port();
        let foreign_err = check_port(foreign_port, Some(&proc)).unwrap_err();
        assert!(
            foreign_err.contains("已被占用") && foreign_err.contains("PID "),
            "实际错误：{foreign_err}"
        );
        assert!(check_port(port, None).is_err());
        check_port(port, Some(&proc)).unwrap();

        proc.stop().unwrap();
        check_port(port, None).unwrap();
    }

    #[test]
    fn wildcard_exclusive_and_shared_listeners_handle_restart_and_conflict() {
        use std::io::{BufRead, BufReader};

        let ipv6_supported = TcpListener::bind(("::", 0)).is_ok();
        let addrs: Vec<&str> = if ipv6_supported {
            vec!["0.0.0.0", "::"]
        } else {
            vec!["0.0.0.0"]
        };

        // 1. 覆盖独占通配监听（0.0.0.0 与 [::]，对应 Java/Tomcat 7 导致回环 bind 返回 os error 10013 的场景）
        for addr in addrs {
            let script = format!(
                "$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Parse('{addr}'),0);$l.ExclusiveAddressUse=$true;$l.Start();[Console]::Out.WriteLine($l.LocalEndpoint.Port);[Console]::Out.Flush();Start-Sleep -Seconds 15"
            );
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/C", "powershell", "-NoProfile", "-Command", &script]);
            let (mut proc, stdout, _) = ManagedProcess::spawn_piped(cmd).unwrap();
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            let port: u16 = line
                .trim()
                .trim_start_matches('\u{feff}')
                .parse()
                .unwrap_or_else(|e| panic!("解析 {addr} 监听端口失败（输出={line:?}）：{e}"));

            // 同端口重启：归属本 Job Object 的通配监听必须放行
            check_port(port, Some(&proc))
                .unwrap_or_else(|e| panic!("归属 {addr}:{port} 监听的重启检查失败：{e}"));

            // 无 owner（外部占口）：必须报告具体占用进程与 PID，而非裸露 os error 10013
            let err = check_port(port, None).unwrap_err();
            assert!(
                err.contains("已被占用") && err.contains("PID "),
                "{addr}:{port} 外部占口未溯源：{err}"
            );

            proc.stop().unwrap();
            check_port(port, None).unwrap();
        }

        // 2. 覆盖非独占通配监听（0.0.0.0 与 [::]，防止回环 bind 漏判冲突）
        let shared_addrs: Vec<&str> = if ipv6_supported {
            vec!["0.0.0.0:0", "[::]:0"]
        } else {
            vec!["0.0.0.0:0"]
        };
        for addr in shared_addrs {
            let foreign = TcpListener::bind(addr).unwrap();
            let port = foreign.local_addr().unwrap().port();
            let err = check_port(port, None).unwrap_err();
            assert!(
                err.contains("已被占用") && err.contains("PID "),
                "{addr} 非独占通配监听未被拦截或未溯源：{err}"
            );
        }

        // 3. 混合占口：本实例监听 127.0.0.1 且外部进程同时监听 ::1，重启必须拒绝且仅报外部占用者
        if ipv6_supported {
            let mut cmd = Command::new("cmd.exe");
            cmd.args([
                "/C",
                "powershell",
                "-NoProfile",
                "-Command",
                "$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback,0);$l.Start();[Console]::Out.WriteLine($l.LocalEndpoint.Port);[Console]::Out.Flush();Start-Sleep -Seconds 15",
            ]);
            let (mut proc, stdout, _) = ManagedProcess::spawn_piped(cmd).unwrap();
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            let port: u16 = line.trim().trim_start_matches('\u{feff}').parse().unwrap();
            if let Ok(foreign_v6) = TcpListener::bind(("::1", port)) {
                let err = check_port(port, Some(&proc)).unwrap_err();
                let my_pid = std::process::id().to_string();
                let owned_pid = proc.id().to_string();
                assert!(
                    err.contains("已被占用")
                        && err.contains(&my_pid)
                        && !err.contains(&format!("PID {owned_pid}")),
                    "混合占口错误信息应只指向外部进程：{err}"
                );
                drop(foreign_v6);
            }
            proc.stop().unwrap();
        }

        // 4. 覆盖无监听 PID 的 10013 错误（如系统保留端口段）仍回退到不可用提示，非 10013 权限错误不误判为冲突
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let unused_port = free.local_addr().unwrap().port();
        drop(free);
        let access_err = io::Error::from_raw_os_error(10013);
        assert!(crate::process::is_port_conflict_error(&access_err));
        assert!(!crate::process::is_port_conflict_error(
            &io::Error::from_raw_os_error(5)
        ));
        let fallback = crate::process::format_port_conflict(unused_port, &access_err);
        assert!(
            fallback.contains(&format!("端口 {unused_port} 不可用")),
            "无占用进程时的 10013 回退文案异常：{fallback}"
        );
    }

    #[test]
    fn windows_restart_lifecycle_with_wildcard_listener() {
        use crate::{
            Jobs,
            process::{perform_with_state, test_job},
        };
        use quicklauncher::toolchain::Toolchain;
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let tools_dir = dir.join("tools");
        let bin = tools_dir.join("bin");
        let web = dir.join("demo-web");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&web).unwrap();

        let probe = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        fs::write(
            web.join("pom.xml"),
            format!(
                "<project><artifactId>demo-web</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties></project>"
            ),
        )
        .unwrap();
        for exe in ["java.exe", "javac.exe"] {
            fs::write(bin.join(exe), b"").unwrap();
        }
        // 模拟真实 Tomcat 7：mvn.cmd 启动 PowerShell 以独占模式监听 0.0.0.0:<port> 并输出就绪日志。
        fs::write(
            bin.join("mvn.cmd"),
            format!(
                "@echo off\r\npowershell -NoProfile -Command \"$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Any,{port});$l.ExclusiveAddressUse=$true;$l.Start();[Console]::Out.WriteLine('Running war on http://localhost:{port}/demo');[Console]::Out.WriteLine('Starting ProtocolHandler');[Console]::Out.Flush();Start-Sleep -Seconds 30\"\r\n"
            ),
        )
        .unwrap();

        let tools = Toolchain {
            jdk: Some(tools_dir.clone()),
            maven: Some(tools_dir),
            maven_settings: None,
        };
        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert("demo/web".into(), test_job("demo/web", web, Some(port)));

        let wait_ready = |jobs: &Jobs| -> u64 {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                {
                    let mut entries = jobs.lock().unwrap();
                    let j = entries.get_mut("demo/web").unwrap();
                    j.refresh();
                    let out = j.output.lock().unwrap();
                    if out.ready && !listening_pids(port).is_empty() {
                        return j.instance.unwrap();
                    }
                }
                assert!(Instant::now() < deadline, "等待测试服务就绪超时");
                thread::sleep(Duration::from_millis(50));
            }
        };

        // 1. 启动
        let (res, _) = perform_with_state(&jobs, "demo/web", "start", None, false, None, || {
            Ok(tools.clone())
        });
        res.unwrap();
        let inst1 = wait_ready(&jobs);

        // 2. 同端口重启（覆盖 check_port(p, Some(&child)) -> stop -> check_port(p, None) -> 重启完整链路）
        let (res, _) = perform_with_state(
            &jobs,
            "demo/web",
            "restart",
            Some(inst1),
            false,
            None,
            || Ok(tools.clone()),
        );
        res.unwrap_or_else(|e| panic!("同端口重启失败：{e}"));
        let inst2 = wait_ready(&jobs);
        assert_ne!(inst1, inst2);

        // 3. 停止并确认端口彻底释放
        let (res, _) =
            perform_with_state(&jobs, "demo/web", "stop", Some(inst2), false, None, || {
                Ok(tools.clone())
            });
        res.unwrap();
        check_port(port, None).unwrap();
    }

    #[test]
    fn leader_exits_with_residual_child() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", "start /B ping -n 20 127.0.0.1 >NUL & exit 0"]);
        let (mut proc, _, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let mut saw_residual = false;
        for _ in 0..40 {
            if matches!(
                proc.poll_state().unwrap(),
                ProcessState::LeaderExitedWithResiduals(_)
            ) {
                saw_residual = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_residual);
        proc.stop().unwrap();
        assert!(matches!(
            proc.poll_state().unwrap(),
            ProcessState::ExitedClean(_)
        ));
    }
}
