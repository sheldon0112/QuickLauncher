use super::ProcessState;
use crate::{Result, error};
use std::{
    ffi::c_void,
    io,
    mem::size_of,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    ptr::{null, null_mut},
    sync::OnceLock,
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
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
};

type NtResumeProcessFn = unsafe extern "system" fn(HANDLE) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
}

fn nt_resume_process_fn() -> Option<NtResumeProcessFn> {
    static RESOLVED: OnceLock<Option<NtResumeProcessFn>> = OnceLock::new();
    *RESOLVED.get_or_init(|| unsafe {
        const NTDLL: [u16; 10] = [
            b'n' as u16,
            b't' as u16,
            b'd' as u16,
            b'l' as u16,
            b'l' as u16,
            b'.' as u16,
            b'd' as u16,
            b'l' as u16,
            b'l' as u16,
            0,
        ];
        let module = GetModuleHandleW(NTDLL.as_ptr());
        if module.is_null() {
            return None;
        }
        let proc = GetProcAddress(module, c"NtResumeProcess".as_ptr().cast());
        if proc.is_null() {
            None
        } else {
            Some(std::mem::transmute::<*const c_void, NtResumeProcessFn>(
                proc,
            ))
        }
    })
}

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

        let resume_fn = nt_resume_process_fn();
        let flags = if resume_fn.is_some() {
            CREATE_NO_WINDOW | CREATE_SUSPENDED
        } else {
            CREATE_NO_WINDOW
        };
        let mut child = cmd
            .creation_flags(flags)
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
        if let Some(resume) = resume_fn {
            let status = unsafe { resume(child.as_raw_handle() as HANDLE) };
            if status != 0 {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("恢复挂起进程失败（NTSTATUS 0x{status:08X}）"));
            }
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
    let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
    let mut returned = 0u32;
    let ok = unsafe {
        QueryInformationJobObject(
            job.0,
            JobObjectBasicAccountingInformation,
            &mut info as *mut _ as *mut _,
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            &mut returned,
        )
    };
    if ok != 0 {
        return Ok(info.ActiveProcesses);
    }
    let err = io::Error::last_os_error();
    Err(format!("查询进程组状态失败：{err}"))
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

fn fetch_tcp_table(family: u32) -> Option<Vec<u32>> {
    let mut size = 0u32;
    let ret = unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            FALSE,
            family,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return None;
    }
    for _ in 0..4 {
        let words = (size as usize).div_ceil(size_of::<u32>());
        let mut buf = vec![0u32; words];
        size = (words * size_of::<u32>()) as u32;
        let ret = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut _,
                &mut size,
                FALSE,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if ret == NO_ERROR {
            return Some(buf);
        }
        if ret != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
    }
    None
}

/// 按 `offset_of!` 安全切片解析 IP Helper TCP 监听表，避免 0 监听时对小缓冲区构造越界表引用与切片溯源 UB。
fn collect_tcp_rows<Row>(family: u32, header_offset: usize, mut inspect: impl FnMut(&Row)) {
    let Some(buf) = fetch_tcp_table(family) else {
        return;
    };
    let buf_bytes = buf.len() * size_of::<u32>();
    if buf_bytes < header_offset {
        return;
    }
    let num_entries = buf[0] as usize;
    let max_entries = (buf_bytes - header_offset) / size_of::<Row>();
    let count = num_entries.min(max_entries);
    if count == 0 {
        return;
    }
    let rows_ptr = unsafe { (buf.as_ptr() as *const u8).add(header_offset).cast::<Row>() };
    let rows = unsafe { std::slice::from_raw_parts(rows_ptr, count) };
    for row in rows {
        inspect(row);
    }
}

fn collect_tcp_v4(port: u16, pids: &mut Vec<u32>) {
    use windows_sys::Win32::NetworkManagement::IpHelper::MIB_TCPROW_OWNER_PID;
    collect_tcp_rows::<MIB_TCPROW_OWNER_PID>(
        AF_INET as u32,
        std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table),
        |row| {
            let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if row.dwState == MIB_TCP_STATE_LISTEN as u32 && local_port == port {
                pids.push(row.dwOwningPid);
            }
        },
    );
}

fn collect_tcp_v6(port: u16, pids: &mut Vec<u32>) {
    use windows_sys::Win32::NetworkManagement::IpHelper::MIB_TCP6ROW_OWNER_PID;
    collect_tcp_rows::<MIB_TCP6ROW_OWNER_PID>(
        AF_INET6 as u32,
        std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
        |row| {
            let local_port = u16::from_be((row.dwLocalPort & 0xFFFF) as u16);
            if row.dwState == MIB_TCP_STATE_LISTEN as u32 && local_port == port {
                pids.push(row.dwOwningPid);
            }
        },
    );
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

    #[test]
    fn job_process_count_handles_more_than_seventeen_processes() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args([
            "/C",
            "powershell",
            "-NoProfile",
            "-Command",
            "1..20 | ForEach-Object { Start-Process -NoNewWindow -FilePath cmd.exe -ArgumentList '/c','ping','-n','15','127.0.0.1' }; Start-Sleep -Seconds 15",
        ]);
        let (mut proc, _, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut peak = 0u32;
        loop {
            let count = job_process_count(&proc.job)
                .unwrap_or_else(|e| panic!("超过 17 个子进程时查询作业计数失败：{e}"));
            peak = peak.max(count);
            if peak >= 18 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "等待子进程数达到 18 超时（峰值 {peak}）"
            );
            thread::sleep(Duration::from_millis(100));
        }
        assert!(matches!(proc.poll_state().unwrap(), ProcessState::Running));
        proc.stop().unwrap();
        assert_eq!(job_process_count(&proc.job).unwrap(), 0);
    }

    #[test]
    fn atomic_job_assignment_handles_fast_exit_and_immediate_grandchild() {
        // 1. 极快退出进程不会在 AssignProcessToJobObject 阶段返回 ERROR_ACCESS_DENIED
        for _ in 0..5 {
            let mut fast = Command::new("cmd.exe");
            fast.args(["/C", "exit 0"]);
            let (mut proc, _, _) = ManagedProcess::spawn_piped(fast).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if matches!(proc.poll_state().unwrap(), ProcessState::ExitedClean(s) if s.success())
                {
                    break;
                }
                assert!(Instant::now() < deadline, "快速退出进程状态未收敛");
                thread::sleep(Duration::from_millis(20));
            }
        }
        // 2. 启动后立即派生后台孙进程并退出父进程，孙进程仍受 Job Object 完整管控
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", "start /B ping -n 20 127.0.0.1 >NUL & exit 0"]);
        let (mut proc, _, _) = ManagedProcess::spawn_piped(cmd).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(
                proc.poll_state().unwrap(),
                ProcessState::LeaderExitedWithResiduals(_)
            ) {
                break;
            }
            assert!(Instant::now() < deadline, "未捕获到作业内残留孙进程");
            thread::sleep(Duration::from_millis(50));
        }
        proc.stop().unwrap();
        assert!(matches!(
            proc.poll_state().unwrap(),
            ProcessState::ExitedClean(_)
        ));
    }

    #[test]
    fn windows_pipeline_builds_deps_serves_aborts_on_failure_and_supports_stop_all() {
        use crate::{
            Jobs,
            process::{perform_with_repo, stop_all, test_job},
        };
        use quicklauncher::toolchain::Toolchain;
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let tools_dir = dir.join("tools");
        let bin = tools_dir.join("bin");
        let repo = dir.join("m2");
        let settings = dir.join("settings.xml");
        let proj = dir.join("demo");
        let core = proj.join("core");
        let web = proj.join("web");
        let web2 = proj.join("web2");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(core.join("src/main/java")).unwrap();
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(&web2).unwrap();

        fs::write(
            &settings,
            format!(
                "<settings><localRepository>{}</localRepository></settings>",
                repo.display()
            ),
        )
        .unwrap();
        fs::write(
            core.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>core</artifactId><version>1.0</version></project>",
        )
        .unwrap();
        fs::write(core.join("src/main/java/Core.java"), "class Core {}").unwrap();

        let p1 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port1 = p1.local_addr().unwrap().port();
        let p2 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port2 = p2.local_addr().unwrap().port();
        drop(p1);
        drop(p2);

        fs::write(
            web.join("pom.xml"),
            format!(
                "<project><groupId>g</groupId><artifactId>web</artifactId><version>1.0</version>\
                 <properties><maven.tomcat.port>{port1}</maven.tomcat.port></properties>\
                 <dependencies><dependency><groupId>g</groupId><artifactId>core</artifactId><version>1.0</version></dependency></dependencies></project>"
            ),
        )
        .unwrap();
        fs::write(
            web2.join("pom.xml"),
            format!(
                "<project><groupId>g</groupId><artifactId>web2</artifactId><version>1.0</version>\
                 <properties><maven.tomcat.port>{port2}</maven.tomcat.port></properties></project>"
            ),
        )
        .unwrap();
        for exe in ["java.exe", "javac.exe"] {
            fs::write(bin.join(exe), b"").unwrap();
        }

        let fail_flag = dir.join("fail.flag");
        let core_repo_dir = repo.join("g").join("core").join("1.0");
        let core_pom = core.join("pom.xml");
        let install_log = dir.join("install.log");
        // 模拟 Windows mvn.cmd：区分 install 阶段（支持失败开关）与 tomcat7:run 阶段（含恶意 URL 注入反例）
        fs::write(
            bin.join("mvn.cmd"),
            format!(
                "@echo off\r\n\
                 setlocal enabledelayedexpansion\r\n\
                 echo %* | findstr /C:\"tomcat7:run\" >NUL\r\n\
                 if %errorlevel%==0 (\r\n\
                   echo [INFO] Running war on http://localhost:{port1}/demo\r\n\
                   echo [INFO] Running war on http://localhost:{port1}@evil.example/hijack\r\n\
                   echo [INFO] Starting ProtocolHandler\r\n\
                   ping -n 30 127.0.0.1 >NUL\r\n\
                   exit /b 0\r\n\
                 )\r\n\
                 echo install >> \"{}\"\r\n\
                 if exist \"{}\" (\r\n\
                   echo [ERROR] COMPILATION ERROR\r\n\
                   exit /b 1\r\n\
                 )\r\n\
                 if not exist \"{}\" mkdir \"{}\"\r\n\
                 echo fake-jar> \"{}\"\r\n\
                 copy /Y \"{}\" \"{}\" >NUL\r\n\
                 exit /b 0\r\n",
                install_log.display(),
                fail_flag.display(),
                core_repo_dir.display(),
                core_repo_dir.display(),
                core_repo_dir.join("core-1.0.jar").display(),
                core_pom.display(),
                core_repo_dir.join("core-1.0.pom").display(),
            ),
        )
        .unwrap();

        let tools = Toolchain {
            jdk: Some(tools_dir.clone()),
            maven: Some(tools_dir),
            maven_settings: Some(settings),
        };
        let jobs = Jobs::default();
        jobs.lock().unwrap().insert(
            "demo/web".into(),
            test_job("demo/web", web.clone(), Some(port1)),
        );
        jobs.lock()
            .unwrap()
            .insert("demo/web2".into(), test_job("demo/web2", web2, Some(port2)));

        // 1. 依赖构建失败必须中止，不得拉起服务且保留 pending 记录
        fs::write(&fail_flag, b"1").unwrap();
        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web",
            "start",
            None,
            true,
            Some(&repo),
            Some(&proj),
            || Ok(tools.clone()),
        );
        res.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let entries = jobs.lock().unwrap();
                let j = entries.get("demo/web").unwrap();
                let out = j.output.lock().unwrap();
                if out.exited && out.failed {
                    assert!(!out.ready);
                    assert!(out.url.is_none());
                    break;
                }
            }
            assert!(Instant::now() < deadline, "等待构建失败中止超时");
            thread::sleep(Duration::from_millis(50));
        }
        assert!(web.join("target/quicklauncher-sources.pending").exists());

        // 2. 修复后重新启动：多阶段构建 -> 衔接 Tomcat 启动，且拦截恶意 @evil.example URL
        fs::remove_file(&fail_flag).unwrap();
        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web",
            "start",
            None,
            true,
            Some(&repo),
            Some(&proj),
            || Ok(tools.clone()),
        );
        res.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let entries = jobs.lock().unwrap();
                let j = entries.get("demo/web").unwrap();
                let out = j.output.lock().unwrap();
                if out.ready {
                    assert!(!out.building);
                    assert_eq!(
                        out.url.as_deref(),
                        Some(format!("http://localhost:{port1}/demo/").as_str())
                    );
                    break;
                }
            }
            assert!(Instant::now() < deadline, "等待多阶段构建后就绪超时");
            thread::sleep(Duration::from_millis(50));
        }
        assert!(core_repo_dir.join("core-1.0.jar").is_file());
        assert!(!web.join("target/quicklauncher-sources.pending").exists());

        // 3. 跳过依赖直启第二个服务，并通过 stop_all 并行清理全部服务
        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web2",
            "start",
            None,
            false,
            Some(&repo),
            Some(&proj),
            || Ok(tools.clone()),
        );
        res.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if jobs.lock().unwrap()["demo/web2"]
                .output
                .lock()
                .unwrap()
                .ready
            {
                break;
            }
            assert!(Instant::now() < deadline, "等待跳过依赖直启就绪超时");
            thread::sleep(Duration::from_millis(50));
        }
        let stopped = stop_all(&jobs).unwrap();
        assert_eq!(stopped, 2);
        let entries = jobs.lock().unwrap();
        for key in ["demo/web", "demo/web2"] {
            let j = &entries[key];
            assert!(!j.active() && !j.busy && j.child.is_none() && j.pipeline.is_none());
        }
    }

    #[test]
    fn windows_shared_build_waits_replans_and_stops_waiter_independently() {
        use crate::{
            Jobs,
            process::{perform_with_repo, stop_all, test_job},
        };
        use quicklauncher::toolchain::Toolchain;
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let tools_dir = dir.join("tools");
        let bin = tools_dir.join("bin");
        let repo = dir.join("m2");
        let settings = dir.join("settings.xml");
        let proj = dir.join("shared");
        let core = proj.join("core");
        let web_a = proj.join("web-a");
        let web_b = proj.join("web-b");
        let web_c = proj.join("web-c");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(core.join("src/main/java")).unwrap();
        for w in [&web_a, &web_b, &web_c] {
            fs::create_dir_all(w).unwrap();
        }
        fs::write(
            &settings,
            format!(
                "<settings><localRepository>{}</localRepository></settings>",
                repo.display()
            ),
        )
        .unwrap();
        fs::write(
            core.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>core</artifactId><version>1.0</version></project>",
        )
        .unwrap();
        fs::write(core.join("src/main/java/Core.java"), "class Core {}").unwrap();

        let mut ports = Vec::new();
        for _ in 0..3 {
            let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            ports.push(l.local_addr().unwrap().port());
            drop(l);
        }
        for ((w, name), port) in [(&web_a, "web-a"), (&web_b, "web-b"), (&web_c, "web-c")]
            .into_iter()
            .zip(ports.iter().copied())
        {
            fs::write(
                w.join("pom.xml"),
                format!(
                    "<project><groupId>g</groupId><artifactId>{name}</artifactId><version>1.0</version>\
                     <properties><maven.tomcat.port>{port}</maven.tomcat.port></properties>\
                     <dependencies><dependency><groupId>g</groupId><artifactId>core</artifactId><version>1.0</version></dependency></dependencies></project>"
                ),
            )
            .unwrap();
        }
        for exe in ["java.exe", "javac.exe"] {
            fs::write(bin.join(exe), b"").unwrap();
        }

        let gate = dir.join("release.flag");
        let count_file = dir.join("install.count");
        let core_repo_dir = repo.join("g").join("core").join("1.0");
        let core_pom = core.join("pom.xml");
        fs::write(
            bin.join("mvn.cmd"),
            format!(
                "@echo off\r\n\
                 echo %* | findstr /C:\"tomcat7:run\" >NUL\r\n\
                 if %errorlevel%==0 (\r\n\
                   echo [INFO] Starting ProtocolHandler\r\n\
                   ping -n 30 127.0.0.1 >NUL\r\n\
                   exit /b 0\r\n\
                 )\r\n\
                 :wait\r\n\
                 if not exist \"{}\" (\r\n\
                   ping -n 1 127.0.0.1 >NUL\r\n\
                   goto wait\r\n\
                 )\r\n\
                 (echo x)>> \"{}\"\r\n\
                 if not exist \"{}\" mkdir \"{}\"\r\n\
                 echo jar-ok> \"{}\"\r\n\
                 copy /Y \"{}\" \"{}\" >NUL\r\n\
                 exit /b 0\r\n",
                gate.display(),
                count_file.display(),
                core_repo_dir.display(),
                core_repo_dir.display(),
                core_repo_dir.join("core-1.0.jar").display(),
                core_pom.display(),
                core_repo_dir.join("core-1.0.pom").display(),
            ),
        )
        .unwrap();

        let tools = Toolchain {
            jdk: Some(tools_dir.clone()),
            maven: Some(tools_dir),
            maven_settings: Some(settings),
        };
        let jobs = Jobs::default();
        for ((id, w), port) in [
            ("shared/web-a", web_a),
            ("shared/web-b", web_b),
            ("shared/web-c", web_c),
        ]
        .into_iter()
        .zip(ports.iter().copied())
        {
            jobs.lock()
                .unwrap()
                .insert(id.into(), test_job(id, w, Some(port)));
        }

        for id in ["shared/web-a", "shared/web-b", "shared/web-c"] {
            let (res, _) = perform_with_repo(
                &jobs,
                id,
                "start",
                None,
                true,
                Some(&repo),
                Some(&proj),
                || Ok(tools.clone()),
            );
            res.unwrap();
        }
        // 确认 web-b 与 web-c 处于共享等待中，然后单独停止 web-c
        let inst_c = {
            let entries = jobs.lock().unwrap();
            assert!(entries["shared/web-b"].output.lock().unwrap().building);
            assert!(entries["shared/web-c"].output.lock().unwrap().building);
            entries["shared/web-c"].instance
        };
        let (res, _) = perform_with_repo(
            &jobs,
            "shared/web-c",
            "stop",
            inst_c,
            true,
            Some(&repo),
            Some(&proj),
            || Ok(tools.clone()),
        );
        res.unwrap();
        assert!(!jobs.lock().unwrap()["shared/web-c"].active());

        // 放行共享安装：web-a 只安装一次 core，web-b 恢复并复用回执，两者均就绪
        fs::write(&gate, b"go").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            {
                let entries = jobs.lock().unwrap();
                if entries["shared/web-a"].output.lock().unwrap().ready
                    && entries["shared/web-b"].output.lock().unwrap().ready
                {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "等待共享构建双方就绪超时");
            thread::sleep(Duration::from_millis(50));
        }
        let installs = fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(installs, 1, "共享依赖应仅安装一次，实际安装 {installs} 次");
        stop_all(&jobs).unwrap();
    }

    #[test]
    fn windows_inherited_port_to_explicit_port_restart_succeeds() {
        use crate::{
            Jobs,
            process::{perform_with_repo, test_job},
        };
        use quicklauncher::toolchain::Toolchain;
        use std::fs;

        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        let tools_dir = dir.join("tools");
        let bin = tools_dir.join("bin");
        let web = dir.join("inherited-web");
        let repo = dir.join("m2");
        let settings = dir.join("settings.xml");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(&repo).unwrap();

        let probe = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        fs::write(
            &settings,
            format!(
                "<settings><localRepository>{}</localRepository></settings>",
                repo.display()
            ),
        )
        .unwrap();
        // 初始 POM 不含 maven.tomcat.port（模拟继承端口 port = None）
        fs::write(
            web.join("pom.xml"),
            "<project><artifactId>inherited-web</artifactId></project>",
        )
        .unwrap();
        for exe in ["java.exe", "javac.exe"] {
            fs::write(bin.join(exe), b"").unwrap();
        }
        fs::write(
            bin.join("mvn.cmd"),
            format!(
                "@echo off\r\npowershell -NoProfile -Command \"$l=[System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback,{port});$l.Start();[Console]::Out.WriteLine('Starting ProtocolHandler');[Console]::Out.Flush();Start-Sleep -Seconds 30\"\r\n"
            ),
        )
        .unwrap();

        let tools = Toolchain {
            jdk: Some(tools_dir.clone()),
            maven: Some(tools_dir),
            maven_settings: Some(settings),
        };
        let jobs = Jobs::default();
        jobs.lock()
            .unwrap()
            .insert("demo/web".into(), test_job("demo/web", web.clone(), None));

        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web",
            "start",
            None,
            false,
            Some(&repo),
            None,
            || Ok(tools.clone()),
        );
        res.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let inst1 = loop {
            {
                let entries = jobs.lock().unwrap();
                let j = &entries["demo/web"];
                if j.output.lock().unwrap().ready && !listening_pids(port).is_empty() {
                    break j.instance.unwrap();
                }
            }
            assert!(Instant::now() < deadline, "等待初始继承端口服务就绪超时");
            thread::sleep(Duration::from_millis(50));
        };

        // 在 POM 显式补配端口后重启：必须识别原 Job Object 监听并允许重启
        fs::write(
            web.join("pom.xml"),
            format!(
                "<project><artifactId>inherited-web</artifactId><properties><maven.tomcat.port>{port}</maven.tomcat.port></properties></project>"
            ),
        )
        .unwrap();
        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web",
            "restart",
            Some(inst1),
            false,
            Some(&repo),
            None,
            || Ok(tools.clone()),
        );
        res.unwrap_or_else(|e| panic!("继承端口补配显式端口后重启失败：{e}"));
        let inst2 = jobs.lock().unwrap()["demo/web"].instance.unwrap();
        assert_ne!(inst1, inst2);
        let (res, _) = perform_with_repo(
            &jobs,
            "demo/web",
            "stop",
            Some(inst2),
            false,
            Some(&repo),
            None,
            || Ok(tools.clone()),
        );
        res.unwrap();
        check_port(port, None).unwrap();
    }
}
