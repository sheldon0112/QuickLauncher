//! 只协调本实例内的启动操作。等待者不持有文件锁，唤醒后重新做预检。
use super::{Jobs, Result};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
struct Completion {
    result: OnceLock<Option<quicklauncher::CompletedBuild>>,
    released: AtomicBool,
}
type Signal = Arc<Completion>;

pub(crate) struct Claim {
    inputs: HashMap<PathBuf, (u64, bool)>,
    tools: (PathBuf, PathBuf, Option<PathBuf>),
    status: Signal,
}

impl Claim {
    pub(super) fn cancel(&self) {
        let _ = self.status.result.set(None);
    }

    pub(super) fn complete(&self, receipt: quicklauncher::CompletedBuild) {
        let _ = self.status.result.set(Some(receipt));
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = self.status.result.set(None);
        self.status.released.store(true, Ordering::Release);
    }
}

pub(super) struct Wait {
    signals: Vec<Signal>,
    carried: Vec<Signal>,
    shared: bool,
}

impl Wait {
    pub(super) fn ready(&self) -> Result<bool> {
        if !self.shared {
            return Ok(self.signals.iter().any(|signal| {
                signal.released.load(Ordering::Acquire)
                    || matches!(signal.result.get(), Some(Some(_)))
            }));
        }
        let mut ready = true;
        for signal in &self.signals {
            match signal.result.get() {
                Some(None) => return Err("共享依赖构建失败或已停止，请重新启动".into()),
                None => ready = false,
                Some(Some(_)) => {}
            }
        }
        Ok(ready)
    }

    fn completed_signals(&self) -> Vec<Signal> {
        let mut carried = Vec::new();
        for signal in self
            .carried
            .iter()
            .chain(self.signals.iter().filter(|_| self.shared))
        {
            if matches!(signal.result.get(), Some(Some(_)))
                && !carried.iter().any(|old| Arc::ptr_eq(old, signal))
            {
                carried.push(signal.clone());
            }
        }
        carried
    }

    pub(super) fn receipts(&self) -> Vec<&quicklauncher::CompletedBuild> {
        self.carried
            .iter()
            .chain(self.signals.iter().filter(|_| self.shared))
            .filter_map(|s| s.result.get()?.as_ref())
            .collect()
    }

    pub(super) fn message(&self) -> &'static str {
        if self.shared {
            "等待共享依赖构建完成"
        } else {
            "等待可用的 Maven 构建名额"
        }
    }
}

pub(super) fn reserve(
    jobs: &Jobs,
    id: &str,
    plan: &quicklauncher::LaunchPlan,
    tools: &(PathBuf, PathBuf, Option<PathBuf>),
    prior: Option<&Wait>,
) -> Result<Option<Wait>> {
    let inputs: HashMap<_, _> = plan
        .state
        .build_inputs()
        .map(|(p, k, w)| (p.to_owned(), (k, w)))
        .collect();
    if inputs.is_empty() {
        return Ok(None);
    }
    let limit = std::thread::available_parallelism().map_or(1, |n| n.get().min(2));
    let mut active = Vec::new();
    let mut shared = Vec::new();
    let mut entries = jobs.lock().unwrap();
    for (key, job) in entries.iter() {
        if key == id {
            continue;
        }
        for claim in job
            .reservation
            .iter()
            .chain(job.pipeline.iter().filter_map(|p| p.claim.as_ref()))
        {
            if matches!(claim.status.result.get(), Some(Some(_))) {
                continue;
            }
            active.push(claim.status.clone());
            let cancelled = matches!(claim.status.result.get(), Some(None));
            let mut overlap = false;
            for (path, (input, write)) in &inputs {
                if let Some((other, other_write)) = claim.inputs.get(path)
                    && (*write || *other_write)
                {
                    if cancelled {
                        return Err("共享依赖的前一次构建正在停止或存在残留，请清理后重试".into());
                    }
                    if input != other || tools != &claim.tools {
                        return Err("同坐标依赖的源码或工具链不同，请在当前构建完成后重试".into());
                    }
                    overlap = true;
                }
            }
            if overlap {
                shared.push(claim.status.clone());
            }
        }
    }
    let carried = prior.map(Wait::completed_signals).unwrap_or_default();
    if !shared.is_empty() {
        return Ok(Some(Wait {
            signals: shared,
            carried,
            shared: true,
        }));
    }
    if plan.prep.is_empty() {
        return Ok(None);
    }
    if active.len() >= limit {
        return Ok(Some(Wait {
            signals: active,
            carried,
            shared: false,
        }));
    }
    entries.get_mut(id).unwrap().reservation = Some(Claim {
        inputs,
        tools: tools.clone(),
        status: Signal::default(),
    });
    Ok(None)
}

#[test]
fn cancelled_claim_notifies_waiters_without_releasing_capacity() {
    let claim = Claim {
        inputs: Default::default(),
        tools: Default::default(),
        status: Default::default(),
    };
    let mut wait = Wait {
        signals: vec![claim.status.clone()],
        carried: Vec::new(),
        shared: true,
    };
    assert!(!wait.ready().unwrap());
    #[cfg(unix)]
    let mut cmd = std::process::Command::new("sleep");
    #[cfg(unix)]
    cmd.arg("10");
    #[cfg(windows)]
    let mut cmd = std::process::Command::new("cmd.exe");
    #[cfg(windows)]
    cmd.args(["/C", "ping -n 10 127.0.0.1 >NUL"]);
    let mut job = super::test_job("web", Default::default(), None);
    job.child = Some(super::ManagedProcess::spawn_piped(cmd).unwrap().0);
    job.pipeline = Some(super::LaunchPipeline {
        claim: Some(claim),
        ..Default::default()
    });
    job.cancel_pipeline();
    assert!(wait.ready().is_err());
    wait.shared = false;
    assert!(!wait.ready().unwrap());
    job.child.take().unwrap().stop().unwrap();
    job.cancel_pipeline();
    assert!(wait.ready().unwrap());
}

#[test]
fn cancelled_claim_rejects_new_shared_request_synchronously_and_isolates_maven_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let repo = root.join("repo");
    let tools_dir = root.join("tools");
    let bin = tools_dir.join("bin");
    fs_setup_fake_tools(&bin);
    let lib = root.join("lib");
    let web_a = root.join("web-a");
    let web_b = root.join("web-b");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&web_a).unwrap();
    std::fs::create_dir_all(&web_b).unwrap();
    std::fs::write(
        lib.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></project>",
    )
    .unwrap();
    let web_pom = "<project><groupId>g</groupId><artifactId>web</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></dependency></dependencies></project>";
    std::fs::write(web_a.join("pom.xml"), web_pom).unwrap();
    std::fs::write(web_b.join("pom.xml"), web_pom).unwrap();
    let s1 = root.join("s1.xml");
    let s2 = root.join("s2.xml");
    std::fs::write(&s1, "<settings/>").unwrap();
    std::fs::write(&s2, "<settings/>").unwrap();

    let tools_a = quicklauncher::toolchain::Toolchain {
        jdk: Some(tools_dir.clone()),
        maven: Some(tools_dir.clone()),
        maven_settings: Some(s1.clone()),
    };
    let plan_a =
        quicklauncher::module_plan_with_options(&web_a, &tools_a, true, Some(&repo), Some(&root))
            .unwrap();
    let plan_b =
        quicklauncher::module_plan_with_options(&web_b, &tools_a, true, Some(&repo), Some(&root))
            .unwrap();

    // 配置路径相同，内容在两次预检之间改变。
    std::fs::write(&s1, "<settings><offline>true</offline></settings>").unwrap();
    let changed =
        quicklauncher::module_plan_with_options(&web_b, &tools_a, true, Some(&repo), Some(&root))
            .unwrap();

    let jobs = Jobs::default();
    jobs.lock()
        .unwrap()
        .insert("a".into(), super::test_job("a", web_a, None));
    jobs.lock()
        .unwrap()
        .insert("b".into(), super::test_job("b", web_b, None));

    let key_a = (tools_dir.clone(), tools_dir.clone(), Some(s1));
    let key_b_diff = (tools_dir.clone(), tools_dir, Some(s2));

    // A 占用构建名额
    assert!(
        reserve(&jobs, "a", &plan_a, &key_a, None)
            .unwrap()
            .is_none()
    );

    assert!(
        reserve(&jobs, "b", &plan_b, &key_a, None)
            .unwrap()
            .is_some()
    );
    assert!(reserve(&jobs, "b", &changed, &key_a, None).is_err());

    // 1. JDK/Maven 相同但 maven_settings 不同，拒绝共享
    let err = reserve(&jobs, "b", &plan_b, &key_b_diff, None)
        .err()
        .unwrap();
    assert!(err.contains("工具链不同"), "{err}");

    // 2. A 的 Claim 取消后（例如正在停止或残留），B 共享同一依赖必须同步报错而非进入 Wait
    {
        let entries = jobs.lock().unwrap();
        entries["a"].reservation.as_ref().unwrap().cancel();
    }
    let err2 = reserve(&jobs, "b", &plan_b, &key_a, None).err().unwrap();
    assert!(err2.contains("正在停止或存在残留"), "{err2}");
}

#[test]
fn second_capacity_wait_preserves_completed_shared_receipts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let repo = root.join("repo");
    let tools_dir = root.join("tools");
    fs_setup_fake_tools(&tools_dir.join("bin"));
    let lib = root.join("lib");
    let web_b = root.join("web-b");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&web_b).unwrap();
    std::fs::write(
        lib.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></project>",
    )
    .unwrap();
    std::fs::write(
        web_b.join("pom.xml"),
        "<project><groupId>g</groupId><artifactId>web-b</artifactId><version>1</version><dependencies><dependency><groupId>g</groupId><artifactId>lib</artifactId><version>1</version></dependency></dependencies></project>",
    )
    .unwrap();
    let tools = quicklauncher::toolchain::Toolchain {
        jdk: Some(tools_dir.clone()),
        maven: Some(tools_dir.clone()),
        maven_settings: None,
    };
    let plan_b =
        quicklauncher::module_plan_with_options(&web_b, &tools, true, Some(&repo), Some(&root))
            .unwrap();
    let key = (tools_dir.clone(), tools_dir, None);

    let jobs = Jobs::default();
    jobs.lock()
        .unwrap()
        .insert("b".into(), super::test_job("b", web_b, None));
    // 用两个不相关活跃 Claim 占满名额（limit 最多为 2）
    for blocker in ["c", "d"] {
        let mut job = super::test_job(blocker, root.join(blocker), None);
        job.reservation = Some(Claim {
            inputs: HashMap::from([(root.join(format!("other-{blocker}")), (1, true))]),
            tools: key.clone(),
            status: Signal::default(),
        });
        jobs.lock().unwrap().insert(blocker.into(), job);
    }

    // 构造前序已完成的共享等待 Wait（携带一份 CompletedBuild 回执）
    let done = Signal::default();
    let _ = done
        .result
        .set(Some(quicklauncher::CompletedBuild::default()));
    let first_wait = Wait {
        signals: vec![done],
        carried: Vec::new(),
        shared: true,
    };
    assert_eq!(first_wait.receipts().len(), 1);

    // 二次进入名额等待后，必须继续保留前序已完成的共享回执
    let second_wait = reserve(&jobs, "b", &plan_b, &key, Some(&first_wait))
        .unwrap()
        .expect("名额已满应进入容量等待");
    assert!(!second_wait.shared);
    assert_eq!(second_wait.receipts().len(), 1);
}

#[cfg(test)]
fn fs_setup_fake_tools(bin: &std::path::Path) {
    std::fs::create_dir_all(bin).unwrap();
    #[cfg(unix)]
    for exe in ["java", "javac", "mvn"] {
        std::os::unix::fs::symlink("/usr/bin/true", bin.join(exe)).unwrap();
    }
    #[cfg(windows)]
    for exe in ["java.exe", "javac.exe", "mvn.cmd"] {
        std::fs::write(bin.join(exe), b"").unwrap();
    }
}
