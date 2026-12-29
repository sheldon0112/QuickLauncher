use quicklauncher::{Result, command_plan, root, scan};
use std::env;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

fn main() -> Result<()> {
    let root = root()?;
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "scan" => {
            for path in scan(&root)? {
                println!("{}", path.strip_prefix(&root).unwrap_or(&path).display());
            }
            Ok(())
        }
        [cmd, module] if cmd == "start" => {
            let mut plan = command_plan(&root.join(module))?;
            for line in &plan.summary {
                eprintln!("{line}");
            }
            plan.prepare()?;
            for step in &mut plan.prep {
                if !step.retain_pending(&plan.state) {
                    continue;
                }
                eprintln!("[QuickLauncher] 正在{}…", step.label);
                let status = step.command.status()?;
                if !status.success() {
                    return Err(format!("{}失败（{status}）", step.label).into());
                }
                let reused = plan.state.reuse_after_first_install();
                if reused > 0 {
                    eprintln!("[QuickLauncher] 公共模块编译接口未变，复用 {reused} 个下游模块");
                }
            }
            if !plan.prep.is_empty() {
                plan.state.finish()?;
            }
            #[cfg(unix)]
            {
                Err(plan.serve.exec().into())
            }
            #[cfg(not(unix))]
            {
                let status = plan.serve.status()?;
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        _ => Err("用法：quicklauncher scan | start <模块相对路径>".into()),
    }
}
