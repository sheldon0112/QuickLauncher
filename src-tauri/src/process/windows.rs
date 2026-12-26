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

pub(crate) fn port_occupants(port: u16) -> Vec<super::PortOccupant> {
    let mut seen = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    for pid in listening_pids(port) {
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
