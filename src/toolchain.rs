use crate::{Result, home};
use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Toolchain {
    pub jdk: Option<PathBuf>,
    pub maven: Option<PathBuf>,
}
pub fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
impl Toolchain {
    pub fn paths(&self) -> Result<(PathBuf, PathBuf)> {
        let java = self.jdk.clone().unwrap_or_else(|| {
            "/Library/Java/JavaVirtualMachines/jdk1.8.0_201.jdk/Contents/Home".into()
        });
        let maven = self.maven.clone().unwrap_or(home()?.join("maven"));
        Ok((java, maven))
    }
    pub fn command(&self) -> Result<Command> {
        let (java, maven) = self.paths()?;
        for (dir, bin) in [
            (&java, "bin/java"),
            (&java, "bin/javac"),
            (&maven, "bin/mvn"),
        ] {
            if !dir.is_absolute() || !executable(&dir.join(bin)) {
                return Err(format!("未找到可执行文件 {}", dir.join(bin).display()).into());
            }
        }
        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(
            [java.join("bin"), maven.join("bin")]
                .into_iter()
                .chain(env::split_paths(&old)),
        )?;
        let mut cmd = Command::new(maven.join("bin/mvn"));
        cmd.env("JAVA_HOME", java)
            .env("MAVEN_HOME", &maven)
            .env("M2_HOME", maven)
            .env("PATH", path);
        Ok(cmd)
    }
}
#[test]
fn selects_only_child_environment() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("tool home");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let tools = Toolchain {
        jdk: Some(dir.clone()),
        maven: Some(dir.clone()),
    };
    assert!(tools.command().is_err());
    for n in ["java", "javac", "mvn"] {
        std::os::unix::fs::symlink("/usr/bin/true", bin.join(n)).unwrap();
    }
    let cmd = tools.command().unwrap();
    assert_eq!(cmd.get_program(), bin.join("mvn"));
    for key in ["JAVA_HOME", "MAVEN_HOME", "M2_HOME"] {
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == key && v == Some(dir.as_os_str()))
        )
    }
}
