pub(crate) mod scheduler;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::ManagedProcess;
#[cfg(windows)]
pub use windows::ManagedProcess;

use crate::{Job, Jobs, Output, Result, error, pump};
use quicklauncher::{LaunchStep, toolchain::Toolchain};
use std::{
    io,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

struct Serve {
    steps: std::vec::IntoIter<LaunchStep>,
    cmd: Command,
    port: Option<u16>,
    state: quicklauncher::BuildState,
}

#[derive(Default)]
pub(crate) struct LaunchPipeline {
    serve: Option<Serve>,
    claim: Option<scheduler::Claim>,
    cancelled: bool,
}

#[cfg(test)]
impl LaunchPipeline {
    pub(crate) fn empty_for_test() -> Self {
        Self::default()
    }
}

static CLOSING: RwLock<bool> = RwLock::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);

pub enum ProcessState {
    Running,
    ExitedClean(ExitStatus),
    LeaderExitedWithResiduals(ExitStatus),
}

pub const RESIDUAL_ISSUE: &str = "进程组残留";

#[cfg(unix)]
use unix::port_occupants;
#[cfg(windows)]
use windows::port_occupants;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortOccupant {
    pub pid: u32,
    pub name: String,
}

impl Job {
    pub fn active(&self) -> bool {
        self.busy || self.child.is_some() || self.pipeline.is_some()
    }
    pub fn status_label(&self, out: &Output) -> &'static str {
        let alive = self.child.is_some() || self.pipeline.is_some();
        if self.busy {
            "处理中"
        } else if out.stop_failed && self.child.is_some() {
            "停止失败"
        } else if let Some(issue) = out.process_issue {
            issue
        } else if out.failed && alive {
            "启动异常"
        } else if out.failed {
            "异常"
        } else if out.building && alive {
            "构建中"
        } else if !alive {
            "已停止"
        } else if out.ready {
            "运行中"
        } else {
            "启动中"
        }
    }
    fn reserves(&self, port: u16) -> bool {
        // busy 也可能仅表示正在读取工具配置，扫描端口不代表已占用。
        (self.instance.is_some() && self.module.port == Some(port)) || self.pending == Some(port)
    }
    // 中止后不再推进阶段。仍有进程时保留管线持有的锁，直到确认整个进程组退出。
    fn cancel_pipeline(&mut self) {
        if self.child.is_none() {
            self.pipeline = None;
        } else if let Some(pipeline) = self.pipeline.as_mut() {
            pipeline.cancelled = true;
            if let Some(claim) = &pipeline.claim {
                claim.cancel();
            }
        }
    }
    pub fn refresh(&mut self) {
        if self.pipeline.as_ref().is_some_and(|p| !p.cancelled) {
            // 构建管线运行期间由后台推进线程统一处理步骤退出与衔接，避免误判“进程已退出”。
            return;
        }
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
                self.pipeline = None;
                self.instance = None;
                out.process_issue = None;
                out.evidence.preflight = None;
                out.evidence.exit = Some(status.to_string());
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

fn is_port_conflict_error(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::AddrInUse {
        return true;
    }
    // Windows 下 Java/Tomcat 等以独占模式监听通配地址（0.0.0.0 / [::]）时，
    // 探测绑定回环地址 127.0.0.1 会返回 WSAEACCES（os error 10013）。
    #[cfg(windows)]
    {
        const WSAEACCES: i32 = 10013;
        if e.raw_os_error() == Some(WSAEACCES) {
            return true;
        }
    }
    false
}

pub(crate) fn format_port_occupants(port: u16, occupants: &[PortOccupant]) -> String {
    let shown: Vec<String> = occupants
        .iter()
        .take(3)
        .map(|o| {
            if o.name.is_empty() {
                format!("PID {}", o.pid)
            } else {
                format!("{} (PID {})", o.name, o.pid)
            }
        })
        .collect();
    let suffix = if occupants.len() > 3 {
        format!(" 等 {} 个进程", occupants.len())
    } else {
        String::new()
    };
    format!("端口 {port} 已被占用：{}{suffix}", shown.join("、"))
}

fn format_port_conflict(port: u16, e: &io::Error) -> String {
    if is_port_conflict_error(e) {
        let occupants = port_occupants(port);
        if !occupants.is_empty() {
            return format_port_occupants(port, &occupants);
        }
    }
    format!("端口 {port} 不可用：{e}")
}

pub(crate) fn check_port(port: u16, owner: Option<&ManagedProcess>) -> Result<()> {
    // Windows 下非独占通配监听（0.0.0.0 / [::]）不会被回环 bind 拦截，独占通配监听会返回 10013；
    // 单次查询只读 TCP 监听表（不触发防火墙提示）统一处理通配与回环监听的归属及冲突溯源。
    #[cfg(windows)]
    if let Some(res) = windows::check_listeners(port, owner) {
        return res;
    }
    if let Err(e) = TcpListener::bind(("127.0.0.1", port)) {
        let owned = is_port_conflict_error(&e)
            && owner.is_some_and(|child| child.owns_port_listeners(port));
        if !owned {
            return Err(format_port_conflict(port, &e));
        }
    }
    if let Err(e) = TcpListener::bind(("::1", port))
        && is_port_conflict_error(&e)
    {
        if let Some(child) = owner
            && child.owns_port_listeners(port)
        {
            return Ok(());
        }
        return Err(format_port_conflict(port, &e));
    }
    Ok(())
}

#[cfg(all(test, unix))]
pub fn perform(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> Result<()> {
    perform_with_state(jobs, id, op, instance, true, None, tools).0
}

#[cfg(test)]
pub fn perform_with_state(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    build_deps: bool,
    scope_root: Option<&Path>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> (Result<()>, bool) {
    perform_with_repo(jobs, id, op, instance, build_deps, None, scope_root, tools)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn perform_with_repo(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    build_deps: bool,
    local_repo: Option<&Path>,
    scope_root: Option<&Path>,
    tools: impl FnOnce() -> Result<Toolchain>,
) -> (Result<()>, bool) {
    let scope = scope_root.map(Path::to_owned);
    let fixed = if op == "stop" {
        Ok(Toolchain::default())
    } else {
        tools()
    };
    perform_with_loader(
        jobs,
        id,
        op,
        instance,
        build_deps,
        local_repo,
        move |_, _| Ok((fixed.clone()?, scope.clone())),
    )
}

type LoadTools = dyn Fn(&Path, &str) -> Result<(Toolchain, Option<PathBuf>)> + Send;

struct BuildOptions {
    build_deps: bool,
    local_repo: Option<PathBuf>,
    load: Box<LoadTools>,
}

pub(crate) fn perform_with_loader(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    build_deps: bool,
    local_repo: Option<&Path>,
    load: impl Fn(&Path, &str) -> Result<(Toolchain, Option<PathBuf>)> + Send + 'static,
) -> (Result<()>, bool) {
    let options = BuildOptions {
        build_deps,
        local_repo: local_repo.map(Path::to_owned),
        load: Box::new(load),
    };
    perform_request(jobs, id, op, instance, options, None)
}

fn perform_request(
    jobs: &Jobs,
    id: &str,
    op: &str,
    instance: Option<u64>,
    options: BuildOptions,
    wait: Option<&scheduler::Wait>,
) -> (Result<()>, bool) {
    let closing = CLOSING.read().unwrap();
    if *closing {
        return (Err("应用正在退出".into()), false);
    }
    // busy 期间禁止移除或替换模块，慢操作只持有该次操作的子进程；不提前 take j.pipeline，避免预检期间误触发取消。
    let resume = wait.is_some();
    let (path, project, mut child, mut output, mut port, had_pipeline) = {
        let mut entries = jobs.lock().unwrap();
        let Some(j) = entries.get_mut(id) else {
            return (Err("请重新扫描项目".into()), false);
        };
        if j.busy {
            return (Err("该应用正在处理中".into()), false);
        }
        j.refresh();
        let has_pipeline = j.pipeline.is_some();
        let alive = j.child.is_some() || has_pipeline;
        if resume {
            if instance.is_none()
                || instance != j.instance
                || j.child.is_some()
                || j.pipeline
                    .as_ref()
                    .is_none_or(|p| p.serve.is_some() || p.cancelled)
            {
                return (Err("等待的启动已取消".into()), false);
            }
        } else if op == "start" {
            if alive {
                return (Err("应用已启动".into()), false);
            }
        } else if !alive || instance.is_none() || instance != j.instance {
            return (Err("服务实例已变化，请刷新".into()), false);
        } else if op == "restart" && j.child.is_none() && has_pipeline {
            return (Err("正在切换构建阶段，请稍后重试".into()), false);
        }
        j.busy = true;
        (
            j.path.clone(),
            j.module.project.clone(),
            j.child.take(),
            j.output.clone(),
            j.module.port,
            has_pipeline && !resume,
        )
    };
    let mut next_pipeline: Option<LaunchPipeline> = None;
    let mut preflight = !resume && op != "stop";
    let mut clear_old_pipeline = false;
    let mut waiting = None;
    let result = (|| {
        let mut launch = None;
        if op != "stop" {
            // 等待期间项目环境和全局默认值都可能变化，恢复后在 Jobs 锁外重新读取。
            let (tools, scope) = (options.load)(&path, &project)?;
            let target = quicklauncher::module_port(&path).map_err(error)?;
            if let Some(p) = target {
                {
                    let mut entries = jobs.lock().unwrap();
                    for (key, j) in entries.iter_mut() {
                        j.refresh();
                        if key != id && j.reserves(p) {
                            return Err(format!("端口 {p} 已被应用 {key} 占用"));
                        }
                    }
                    entries.get_mut(id).unwrap().pending = target;
                }
                check_port(p, child.as_ref())?;
            }
            // 预检只构造计划，保留旧管线正在使用的聚合 POM。
            let planning = std::time::Instant::now();
            let mut plan = quicklauncher::module_plan_after_wait(
                &path,
                &tools,
                options.build_deps,
                options.local_repo.as_deref(),
                scope.as_deref(),
                &wait.map(scheduler::Wait::receipts).unwrap_or_default(),
            )
            .map_err(error)?;
            if options.build_deps {
                plan.summary.push(format!(
                    "[QuickLauncher] 依赖分析 {} ms，计划安装批次 {}",
                    planning.elapsed().as_millis(),
                    plan.prep.len()
                ));
            }
            let tool_key = (
                plan.jdk.clone(),
                plan.maven.clone(),
                plan.maven_settings.clone(),
            );
            if let Some(wait) = scheduler::reserve(jobs, id, &plan, &tool_key, wait)? {
                if op == "restart" {
                    return Err("正在构建共享依赖或名额已满，原服务保持运行，请稍后重试".into());
                }
                if !resume {
                    output = Arc::new(Mutex::new(Output::new_started()));
                }
                {
                    let mut out = output.lock().unwrap();
                    out.building = true;
                    out.evidence.begin(true);
                    out.push_line(format!("[QuickLauncher] {}", wait.message()));
                }
                port = target;
                waiting = Some((wait, options));
                next_pipeline = Some(LaunchPipeline::default());
                return Ok(());
            }
            // 本实例仍在构建时旧管线持锁，停止后由 prepare 重新获取。
            if op == "restart" && !had_pipeline {
                plan.reserve_build().map_err(error)?;
            }
            launch = Some((plan, target, tool_key));
        }
        preflight = false;
        if let Some(c) = child.as_mut() {
            clear_old_pipeline = true;
            if had_pipeline {
                let entries = jobs.lock().unwrap();
                if let Some(claim) = entries
                    .get(id)
                    .and_then(|j| j.pipeline.as_ref())
                    .and_then(|p| p.claim.as_ref())
                {
                    claim.cancel();
                }
            }
            {
                let mut out = output.lock().unwrap();
                out.stopping = true;
                out.building = false;
            }
            if let Err(e) = c.stop() {
                let mut out = output.lock().unwrap();
                out.stopping = false;
                out.stop_failed = true;
                out.evidence.preflight = None;
                out.push_line(format!("停止失败：{e}"));
                return Err(e);
            }
            child = None;
            {
                let mut entries = jobs.lock().unwrap();
                let j = entries.get_mut(id).unwrap();
                j.instance = None;
                j.pipeline = None;
            }
            output.lock().unwrap().mark_stopped();
        } else if had_pipeline {
            // 恰好命中构建管线两阶段切换间隙点击停止：立即取消后续阶段并标记为已停止。
            clear_old_pipeline = true;
            {
                let mut entries = jobs.lock().unwrap();
                let j = entries.get_mut(id).unwrap();
                j.instance = None;
                j.pipeline = None;
            }
            let mut out = output.lock().unwrap();
            out.stopping = true;
            out.mark_stopped();
        }
        if let Some((mut plan, target, (jdk, maven, maven_settings))) = launch {
            if op == "restart"
                && let Some(p) = target
            {
                check_port(p, None)?;
            }
            plan.prepare().map_err(error)?;
            let mut prep = plan.prep.into_iter();
            let (first_cmd, first_label, summary, pipeline) =
                if let Some((label, command)) = plan.state.next_install(&mut prep) {
                    (
                        command,
                        Some(label),
                        plan.summary,
                        Some(LaunchPipeline {
                            serve: Some(Serve {
                                steps: prep,
                                state: plan.state,
                                cmd: plan.serve,
                                port: target,
                            }),
                            ..Default::default()
                        }),
                    )
                } else {
                    (plan.serve, None, plan.summary, None)
                };
            let (proc, stdout, stderr) = ManagedProcess::spawn_piped(first_cmd)?;
            if !resume {
                output = Arc::new(Mutex::new(Output::new_started()));
            }
            let mut fresh = output.lock().unwrap();
            if resume {
                fresh.push_line("[QuickLauncher] 等待结束，已重新检查本地依赖".into());
            }
            fresh.building = pipeline.is_some();
            fresh.evidence.begin(pipeline.is_some());
            fresh.evidence.skipped = !options.build_deps;
            if let Some(settings) = maven_settings {
                fresh.push_line(format!(
                    "JDK {}  ·  Maven {}  ·  配置 {}",
                    jdk.display(),
                    maven.display(),
                    settings.display()
                ));
            } else {
                fresh.push_line(format!(
                    "JDK {}  ·  Maven {}",
                    jdk.display(),
                    maven.display()
                ));
            }
            for line in summary {
                fresh.push_line(line);
            }
            if let Some(label) = first_label {
                fresh.push_line(format!("[QuickLauncher] 正在{label}…"));
            }
            drop(fresh);
            pump(stdout, output.clone(), pipeline.is_none());
            pump(stderr, output.clone(), pipeline.is_none());
            child = Some(proc);
            port = target;
            next_pipeline = pipeline;
        }
        Ok(())
    })();
    if preflight && let Err(message) = &result {
        let mut out = output.lock().unwrap();
        out.evidence.preflight = Some(crate::launch_diagnosis::preflight(
            message,
            op == "restart",
            out.epoch,
        ));
    }
    let spawn_pipeline_instance = {
        let mut entries = jobs.lock().unwrap();
        let j = entries.get_mut(id).unwrap();
        let mut assigned = None;
        if result.is_ok() && (child.is_some() || waiting.is_some()) {
            let next_id = if resume {
                instance.unwrap()
            } else {
                NEXT.fetch_add(1, Ordering::Relaxed)
            };
            j.instance = Some(next_id);
            if next_pipeline.is_some() {
                assigned = Some(next_id);
            }
        }
        j.child = child;
        j.module.port = port;
        j.output = output;
        let claim = j.reservation.take();
        match &result {
            Ok(()) => {
                if let Some(pipeline) = &mut next_pipeline {
                    pipeline.claim = claim;
                }
                j.pipeline = next_pipeline;
            }
            Err(e) if resume => fail_wait(j, e),
            Err(_) if clear_old_pipeline => j.cancel_pipeline(),
            Err(_) => {}
        }
        j.pending = None;
        j.busy = false;
        assigned
    };
    if let Some(expected_instance) = spawn_pipeline_instance {
        let jobs_bg = Arc::clone(jobs);
        let id_bg = id.to_string();
        thread::spawn(move || start_pipeline(jobs_bg, id_bg, expected_instance, waiting));
    }
    (result, true)
}

fn start_pipeline(
    jobs_bg: Jobs,
    id_bg: String,
    expected_instance: u64,
    waiting: Option<(scheduler::Wait, BuildOptions)>,
) {
    let Some((wait, options)) = waiting else {
        return advance_pipeline(jobs_bg, id_bg, expected_instance);
    };
    loop {
        if with_live_pipeline(&jobs_bg, &id_bg, expected_instance, |_| ()).is_none() {
            return;
        }
        match wait.ready() {
            Err(e) => {
                with_live_pipeline(&jobs_bg, &id_bg, expected_instance, |j| fail_wait(j, &e));
                return;
            }
            Ok(true) => break,
            Ok(false) => thread::sleep(Duration::from_millis(80)),
        }
    }
    // 预检失败由 perform_request 写入等待实例的日志，已取消的实例不再回写。
    let _ = perform_request(
        &jobs_bg,
        &id_bg,
        "start",
        Some(expected_instance),
        options,
        Some(&wait),
    );
}

fn record_stage_failure(out: &mut Output, stage: &'static str, message: &str) {
    let classified =
        crate::launch_diagnosis::preflight_with_stage(message, stage, false, out.epoch);
    if classified.code != "QL000" {
        out.evidence.preflight = Some(classified);
    } else {
        let index = out.archive.count + out.lines.len();
        out.evidence.record(index, message);
    }
}

fn fail_wait(j: &mut Job, message: &str) {
    j.pipeline = None;
    j.instance = None;
    let mut out = j.output.lock().unwrap();
    out.failed = true;
    out.building = false;
    out.exited = true;
    record_stage_failure(&mut out, "依赖构建", message);
    out.push_line(format!("[QuickLauncher] {message}"));
}

/// 等待 `j.busy` 释放并在确认当前管线实例依然有效且未处于停止中时执行回调。
fn with_live_pipeline<R>(
    jobs: &Jobs,
    id: &str,
    expected_instance: u64,
    f: impl FnOnce(&mut Job) -> R,
) -> Option<R> {
    loop {
        let mut entries = jobs.lock().unwrap();
        let j = entries.get_mut(id)?;
        if j.busy {
            drop(entries);
            thread::sleep(Duration::from_millis(15));
            continue;
        }
        if j.instance != Some(expected_instance)
            || j.pipeline.as_ref().is_none_or(|p| p.cancelled)
            || j.output.lock().unwrap().stopping
        {
            return None;
        }
        return Some(f(j));
    }
}

fn advance_pipeline(jobs: Jobs, id: String, expected_instance: u64) {
    let mut batch_started = std::time::Instant::now();
    let mut batch_number = 1;
    let mut residual_checks: u8 = 0;
    loop {
        thread::sleep(Duration::from_millis(80));
        let next_step = {
            let closing = CLOSING.read().unwrap();
            if *closing {
                return;
            }
            let mut entries = jobs.lock().unwrap();
            let Some(j) = entries.get_mut(&id) else {
                return;
            };
            if j.busy {
                // 等待正在进行中的预检/重启判断完成，不提前退出，防止重启预检失败后断链。
                continue;
            }
            if j.instance != Some(expected_instance)
                || j.pipeline.as_ref().is_none_or(|p| p.cancelled)
            {
                return;
            }
            if j.output.lock().unwrap().stopping {
                j.cancel_pipeline();
                return;
            }
            let Some(c) = j.child.as_mut() else {
                j.pipeline = None;
                return;
            };
            let pid = c.id();
            match c.poll_state() {
                Ok(ProcessState::Running) => {
                    residual_checks = 0;
                    continue;
                }
                Ok(ProcessState::ExitedClean(status)) if status.success() => {
                    residual_checks = 0;
                    // 先取走已退出子进程，但保持 j.pipeline 为 Some 直至下一阶段成功写回 j.child，
                    // 避免过渡窗口内 refresh() 误收割旧进程或前端状态闪烁。
                    j.child = None;
                    let pipeline = j.pipeline.as_mut().unwrap();
                    (j.output.clone(), pipeline.serve.take())
                }
                Ok(ProcessState::ExitedClean(status)) => {
                    j.child = None;
                    j.instance = None;
                    j.pipeline = None;
                    let mut out = j.output.lock().unwrap();
                    out.building = false;
                    out.process_issue = None;
                    out.failed = true;
                    out.exited = true;
                    out.evidence.preflight = None;
                    out.evidence.exit = Some(status.to_string());
                    out.push_line(format!(
                        "[QuickLauncher] 依赖构建失败（{status}），已中止启动"
                    ));
                    return;
                }
                Ok(ProcessState::LeaderExitedWithResiduals(status)) => {
                    // Windows Job Object（mvn.cmd -> java.exe）退出瞬间可能短暂残留句柄，给予短宽限复查。
                    if residual_checks < 3 {
                        residual_checks += 1;
                        continue;
                    }
                    j.cancel_pipeline();
                    let mut out = j.output.lock().unwrap();
                    out.building = false;
                    out.failed = true;
                    out.process_issue = Some(RESIDUAL_ISSUE);
                    out.push_line(format!(
                        "组长已退出（{status}），进程组 {pid} 仍有子进程，可点击停止清理"
                    ));
                    return;
                }
                Err(e) => {
                    j.cancel_pipeline();
                    let mut out = j.output.lock().unwrap();
                    out.building = false;
                    out.failed = true;
                    out.process_issue = Some("状态查询异常");
                    out.push_line(format!("无法确认进程组 {pid} 的状态：{e}"));
                    return;
                }
            }
        };

        let (output, Some(mut target)) = next_step else {
            return;
        };
        output.lock().unwrap().push_line(format!(
            "[QuickLauncher] 安装批次 {batch_number} 完成，耗时 {} ms",
            batch_started.elapsed().as_millis()
        ));
        batch_number += 1;
        let reused = target.state.reuse_after_first_install();
        if reused > 0 {
            output.lock().unwrap().push_line(format!(
                "[QuickLauncher] 公共模块编译接口未变，复用 {reused} 个下游模块"
            ));
        }
        let (is_serve, label, cmd, preflight) = match target.state.next_install(&mut target.steps) {
            Some((label, cmd)) => {
                if with_live_pipeline(&jobs, &id, expected_instance, |j| {
                    j.pipeline.as_mut().unwrap().serve = Some(target);
                })
                .is_none()
                {
                    return;
                }
                (false, Some(label), cmd, Ok(()))
            }
            None => {
                let Serve {
                    cmd, port, state, ..
                } = target;
                if with_live_pipeline(&jobs, &id, expected_instance, |_| ()).is_none() {
                    return;
                }
                let ready = state.finish_with_receipt().map_err(error).map(|receipt| {
                    with_live_pipeline(&jobs, &id, expected_instance, |j| {
                        if let Some(claim) = j.pipeline.as_ref().and_then(|p| p.claim.as_ref()) {
                            claim.complete(receipt);
                        }
                    });
                });
                let ready = ready.and_then(|()| match port {
                    Some(p) => check_port(p, None),
                    None => Ok(()),
                });
                (true, None, cmd, ready)
            }
        };

        // 锁外执行可能耗时的端口检查；随后的 spawn_piped 与入表操作全程持有 CLOSING 读锁，
        // 确保 shutdown 的 CLOSING 写锁会等待新进程入表后再统一回收，杜绝退出孤儿进程。
        let closing = CLOSING.read().unwrap();
        if *closing {
            return;
        }

        let spawned = match preflight {
            Ok(()) => {
                // 在拉起下一阶段子进程前先确认管线未被停止或替换，避免已停止后仍短暂 fork 新进程。
                if with_live_pipeline(&jobs, &id, expected_instance, |_| ()).is_none() {
                    return;
                }
                batch_started = std::time::Instant::now();
                ManagedProcess::spawn_piped(cmd)
            }
            Err(e) => Err(e),
        };
        match spawned {
            Ok((proc, stdout, stderr)) => {
                // 若此时另一线程正持有 j.busy（例如正在执行不改变原管线的停止/重启预检），
                // 在继续持有 CLOSING 读锁的前提下等待 j.busy 释放后再决策，避免误判取消。
                let mut proc = Some(proc);
                let mut pipes = Some((stdout, stderr));
                let mut next_label = label;
                let attached = with_live_pipeline(&jobs, &id, expected_instance, |j| {
                    j.child = proc.take();
                    let mut out = output.lock().unwrap();
                    out.evidence.begin(!is_serve);
                    if is_serve {
                        j.pipeline = None;
                        out.building = false;
                        out.push_line("[QuickLauncher] 本地依赖构建完成，正在启动应用…".into());
                    } else if let Some(lbl) = next_label.take() {
                        out.push_line(format!("[QuickLauncher] 正在{lbl}…"));
                    }
                    drop(out);
                    if let Some((out_pipe, err_pipe)) = pipes.take() {
                        pump(out_pipe, output.clone(), is_serve);
                        pump(err_pipe, output.clone(), is_serve);
                    }
                });
                if attached.is_none() {
                    if let Some(mut p) = proc
                        && let Err(e) = p.stop()
                    {
                        eprintln!("[QuickLauncher] 中止过渡阶段进程失败：{e}");
                    }
                    return;
                }
                if is_serve {
                    return;
                }
            }
            Err(e) => {
                with_live_pipeline(&jobs, &id, expected_instance, |j| {
                    j.child = None;
                    j.instance = None;
                    j.pipeline = None;
                    let mut out = j.output.lock().unwrap();
                    out.building = false;
                    out.failed = true;
                    out.exited = true;
                    out.evidence.begin(!is_serve);
                    let stage = if is_serve {
                        "Tomcat 启动"
                    } else {
                        "依赖构建"
                    };
                    record_stage_failure(&mut out, stage, &e);
                    out.push_line(format!("[QuickLauncher] 启动后续阶段失败：{e}"));
                });
                return;
            }
        }
    }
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
    // Windows 下 NSIS 安装程序在独立进程中执行，若未立即结束当前应用或用户取消安装，需释放 CLOSING 防止永久锁死。
    #[cfg(windows)]
    {
        *CLOSING.write().unwrap() = false;
    }
    #[cfg(not(windows))]
    if result.is_err() {
        *CLOSING.write().unwrap() = false;
    }
    result
}

pub fn stop_all(jobs: &Jobs) -> Result<usize> {
    let closing = CLOSING.read().unwrap();
    if *closing {
        return Err("应用正在退出".into());
    }
    let mut targets = Vec::new();
    let mut skipped_busy = Vec::new();
    let mut stopped = 0usize;
    {
        let mut entries = jobs.lock().unwrap();
        for (id, j) in entries.iter_mut() {
            if j.busy {
                skipped_busy.push(id.clone());
                continue;
            }
            j.refresh();
            if let Some(child) = j.child.take() {
                if let Some(claim) = j.pipeline.as_ref().and_then(|p| p.claim.as_ref()) {
                    claim.cancel();
                }
                j.busy = true;
                j.pending = None;
                targets.push((id.clone(), child, j.output.clone()));
            } else if j.pipeline.is_some() {
                j.pipeline = None;
                j.instance = None;
                j.pending = None;
                let mut out = j.output.lock().unwrap();
                out.stopping = true;
                out.mark_stopped();
                stopped += 1;
            }
        }
    }
    if targets.is_empty() {
        if !skipped_busy.is_empty() {
            if stopped > 0 {
                return Err(format!(
                    "已停止 {stopped} 个服务，另有 {} 个应用正在处理中",
                    skipped_busy.len()
                ));
            }
            return Err(format!(
                "有 {} 个应用正在处理中，请稍后重试",
                skipped_busy.len()
            ));
        }
        return Ok(stopped);
    }
    let results: Vec<(String, Option<ManagedProcess>, Result<()>)> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(targets.len());
        for (id, mut child, output) in targets {
            let id_for_panic = id.clone();
            handles.push((
                id_for_panic,
                scope.spawn(move || {
                    output.lock().unwrap().stopping = true;
                    match child.stop() {
                        Ok(()) => {
                            output.lock().unwrap().mark_stopped();
                            (id, None, Ok(()))
                        }
                        Err(e) => {
                            let mut out = output.lock().unwrap();
                            out.stopping = false;
                            out.building = false;
                            out.stop_failed = true;
                            out.evidence.preflight = None;
                            out.push_line(format!("停止失败：{e}"));
                            (id, Some(child), Err(e))
                        }
                    }
                }),
            ));
        }
        handles
            .into_iter()
            .map(|(id, h)| match h.join() {
                Ok(res) => res,
                Err(_) => (id, None, Err("停止线程异常中止".into())),
            })
            .collect()
    });
    let mut errors = Vec::new();
    {
        let mut entries = jobs.lock().unwrap();
        for (id, child, res) in results {
            if let Some(j) = entries.get_mut(&id) {
                match res {
                    Ok(()) => {
                        j.child = None;
                        j.pipeline = None;
                        j.instance = None;
                        stopped += 1;
                    }
                    Err(e) => {
                        j.child = child;
                        if j.child.is_none() {
                            j.instance = None;
                        }
                        j.cancel_pipeline();
                        errors.push(format!("{id}：{e}"));
                    }
                }
                j.busy = false;
            }
        }
    }
    if !errors.is_empty() {
        return Err(format!("部分服务停止失败：{}", errors.join("；")));
    }
    if !skipped_busy.is_empty() {
        return Err(format!(
            "已停止 {stopped} 个服务，另有 {} 个应用正在处理中",
            skipped_busy.len()
        ));
    }
    Ok(stopped)
}

pub fn shutdown(jobs: &Jobs) {
    *CLOSING.write().unwrap() = true;
    drain_jobs(jobs);
}

fn drain_jobs(jobs: &Jobs) {
    let entries = std::mem::take(&mut *jobs.lock().unwrap());
    thread::scope(|scope| {
        for (id, j) in entries {
            if let Some(mut child) = j.child {
                scope.spawn(move || {
                    if let Err(e) = child.stop() {
                        eprintln!("{id} 停止失败：{e}");
                    }
                    drop(j.pipeline);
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
        pipeline: None,
        reservation: None,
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
            perform_with_state(&jobs, "demo/missing", "start", None, true, None, || {
                Ok(Toolchain::default())
            });
        assert!(missing_res.is_err() && !missing_attempted);

        let (busy_res, busy_attempted) =
            perform_with_state(&jobs, "demo/web", "start", None, true, None, || {
                Ok(Toolchain::default())
            });
        assert!(busy_res.is_err() && !busy_attempted);
    }

    #[test]
    fn mark_stopped_clears_exited_and_with_live_pipeline_blocks_stopped_err() {
        let jobs = Jobs::default();
        let mut job = test_job("demo/web", Default::default(), Some(9080));
        job.instance = Some(9);
        job.pipeline = Some(LaunchPipeline::empty_for_test());
        job.busy = true;
        {
            let mut out = job.output.lock().unwrap();
            out.building = true;
            out.failed = true;
            out.exited = true;
        }
        jobs.lock().unwrap().insert("demo/web".into(), job);

        // 模拟停止操作在另一线程释放 busy 并完成 mark_stopped()，with_live_pipeline 等待后必须放弃写入失败状态。
        let jobs_bg = Arc::clone(&jobs);
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            let mut entries = jobs_bg.lock().unwrap();
            let j = entries.get_mut("demo/web").unwrap();
            j.instance = None;
            j.pipeline = None;
            let mut out = j.output.lock().unwrap();
            out.stopping = true;
            out.mark_stopped();
            j.busy = false;
        });

        let applied = with_live_pipeline(&jobs, "demo/web", 9, |j| {
            let mut out = j.output.lock().unwrap();
            out.failed = true;
            out.exited = true;
        });
        stopper.join().unwrap();
        assert!(applied.is_none());

        let entries = jobs.lock().unwrap();
        let mut out = entries["demo/web"].output.lock().unwrap();
        assert!(!out.failed && !out.exited);
        assert_eq!(out.notice(), None);
    }

    #[test]
    fn record_stage_failure_classifies_preflight_errors_and_preserves_shared_build_line() {
        let mut out = Output {
            failed: true,
            exited: true,
            ..Default::default()
        };
        record_stage_failure(&mut out, "Tomcat 启动", "端口 8080 已被占用：java (PID 42)");
        let port_report = out
            .evidence
            .snapshot(true, true, false, out.epoch)
            .unwrap()
            .resolve();
        assert_eq!(
            (port_report.code, port_report.stage),
            ("NET001", "Tomcat 启动")
        );

        let mut out_cfg = Output::default();
        record_stage_failure(
            &mut out_cfg,
            "依赖构建",
            "Maven 配置文件无效 /a/settings.xml：错误",
        );
        let cfg_report = out_cfg
            .evidence
            .snapshot(true, true, false, out_cfg.epoch)
            .unwrap()
            .resolve();
        assert_eq!((cfg_report.code, cfg_report.stage), ("ENV003", "依赖构建"));

        let mut out_shared = Output::default();
        out_shared.evidence.begin(true);
        record_stage_failure(&mut out_shared, "依赖构建", "共享依赖构建失败或已停止");
        let shared_report = out_shared
            .evidence
            .snapshot(true, true, false, out_shared.epoch)
            .unwrap()
            .resolve();
        assert_eq!(shared_report.code, "QL001");
        assert_eq!(shared_report.line, Some(0));
    }
}
