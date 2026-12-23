use quicklauncher::{Result, command, root, scan};
use std::{env, os::unix::process::CommandExt};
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
        [cmd, module] if cmd == "start" => Err(command(&root.join(module))?.exec().into()),
        _ => Err("用法：quicklauncher scan | start <模块相对路径>".into()),
    }
}
