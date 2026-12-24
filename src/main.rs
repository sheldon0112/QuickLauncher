use quicklauncher::{Result, command, root, scan};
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
            let mut cmd = command(&root.join(module))?;
            #[cfg(unix)]
            {
                Err(cmd.exec().into())
            }
            #[cfg(not(unix))]
            {
                let status = cmd.status()?;
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        _ => Err("用法：quicklauncher scan | start <模块相对路径>".into()),
    }
}
