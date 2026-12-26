#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::ManagedProcess;
#[cfg(windows)]
pub use windows::ManagedProcess;

use crate::{Job, Jobs, Output, Result, error, pump};
use quicklauncher::toolchain::Toolchain;
use std::{
    io,
    net::TcpListener,
    process::ExitStatus,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

static CLOSING: RwLock<bool> = RwLock::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);

pub enum ProcessState {
    Running,
    ExitedClean(ExitStatus),
    LeaderExitedWithResiduals(ExitStatus),
}

pub const RESIDUAL_ISSUE: &str = "进程组残留";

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
        let pid = c.id();
        let state = c.poll_state();
        let mut out = self.output.lock().unwrap();
        let (issue, detail) = match state {
            Ok(ProcessState::Running) => {
                out.process_issue = None;
                return;
            }
            Ok(ProcessState::ExitedClean(status)) => {
                self.child = None;
                self.instance = None;
                out.process_issue = None;
                out.failed |= !status.success();
                out.exited = true;
                out.push_line(format!("进程已退出 · {status}"));
                return;
            }
            Ok(ProcessState::LeaderExitedWithResiduals(status)) => (
                RESIDUAL_ISSUE,
                format!("组长已退出（{status}），进程组 {pid} 仍有子进程，可点击停止清理"),
            ),
            Err(e) => ("状态查询异常", format!("无法确认进程组 {pid} 的状态：{e}")),
        };
        if out.process_issue != Some(issue) {
            out.process_issue = Some(issue);
            out.push_line(detail);
        }
    }
}

pub(crate) fn check_port(port: u16, owner: Option<&ManagedProcess>) -> Result<()> {
    if let Err(e) = TcpListener::bind(("127.0.0.1", port)) {
        if e.kind() == io::ErrorKind::AddrInUse
            && let Some(child) = owner
            && child.owns_port_listeners(port)
        {
            return Ok(());
        }
        return Err(format!("端口 {port} 不可用：{e}"));
    }
    if let Err(e) = TcpListener::bind(("::1", port))
        && e.kind() == io::ErrorKind::AddrInUse
    {
        if let Some(child) = owner
            && child.owns_port_listeners(port)
        {
            return Ok(());
        }
        return Err(format!("端口 {port} 不可用：{e}"));
    }
    Ok(())
}

#[cfg(test)]
pub fn perform(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> Result<()> {
    perform_with_state(jobs, id, op, instance, tools).0
}

pub fn perform_with_state(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> (Result<()>, bool) {
    let closing = CLOSING.read().unwrap();
    if *closing {
        return (Err("应用正在退出".into()), false);
    }
    // busy 期间禁止移除或替换模块，慢操作只持有该次操作的子进程。
    let (path, mut child, mut output, mut port) = {
        let mut entries = jobs.lock().unwrap();
        let Some(j) = entries.get_mut(id) else {
            return (Err("请重新扫描项目".into()), false);
        };
        if j.busy {
            return (Err("该应用正在处理中".into()), false);
        }
        j.refresh();
        if op == "start" {
            if j.child.is_some() {
                return (Err("应用已启动".into()), false);
            }
        } else if j.child.is_none() || instance.is_none() || instance != j.instance {
            return (Err("服务实例已变化，请刷新".into()), false);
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
            if let Err(e) = c.stop() {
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
        if let Some((cmd, target, (jdk, maven))) = launch {
            if op == "restart"
                && let Some(p) = target
            {
                check_port(p, None)?;
            }
            let (proc, stdout, stderr) = ManagedProcess::spawn_piped(cmd)?;
            output = Arc::new(Mutex::new(Output::default()));
            output.lock().unwrap().push_line(format!(
                "JDK {}  ·  Maven {}",
                jdk.display(),
                maven.display()
            ));
            pump(stdout, output.clone());
            pump(stderr, output.clone());
            child = Some(proc);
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
    (result, true)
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
                    if let Err(e) = child.stop() {
                        eprintln!("{id} 停止失败：{e}");
                    }
                });
            }
        }
    });
}

#[cfg(test)]
pub(crate) fn test_job(id: &str, path: std::path::PathBuf, port: Option<u16>) -> Job {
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn check_port_rejects_ipv6_loopback_conflict() {
        let Ok(listener) = TcpListener::bind(("::1", 0)) else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        assert!(check_port(port, None).is_err());
    }

    #[test]
    fn perform_marks_precheck_rejection_not_attempted() {
        let jobs = Jobs::default();
        let mut job = test_job("demo/web", Default::default(), Some(9080));
        job.busy = true;
        jobs.lock().unwrap().insert("demo/web".into(), job);

        let (missing_res, missing_attempted) =
            perform_with_state(&jobs, "demo/missing", "start", None, || {
                Ok(Toolchain::default())
            });
        assert!(missing_res.is_err() && !missing_attempted);

        let (busy_res, busy_attempted) = perform_with_state(
            &jobs,
            "demo/web",
            "start",
            None,
            || Ok(Toolchain::default()),
        );
        assert!(busy_res.is_err() && !busy_attempted);
    }
}
