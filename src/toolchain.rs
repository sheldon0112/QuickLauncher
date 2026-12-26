use crate::{Result, home, user_home};
use quick_xml::{Reader, events::Event};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Toolchain {
    pub jdk: Option<PathBuf>,
    pub maven: Option<PathBuf>,
}

pub fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        path.is_file()
    }
}

pub fn java_bin(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        dir.join("bin").join("java.exe")
    }
    #[cfg(not(windows))]
    {
        dir.join("bin/java")
    }
}

pub fn javac_bin(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        dir.join("bin").join("javac.exe")
    }
    #[cfg(not(windows))]
    {
        dir.join("bin/javac")
    }
}

pub fn maven_bin(dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        for name in ["mvn.cmd", "mvn.bat"] {
            let p = dir.join("bin").join(name);
            if executable(&p) {
                return Some(p);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let p = dir.join("bin/mvn");
        executable(&p).then_some(p)
    }
}

pub fn has_jdk(dir: &Path) -> bool {
    dir.is_absolute() && executable(&java_bin(dir)) && executable(&javac_bin(dir))
}

pub fn has_maven(dir: &Path) -> bool {
    dir.is_absolute() && maven_bin(dir).is_some()
}

pub fn discover_jdks() -> BTreeSet<PathBuf> {
    let mut jdks = BTreeSet::new();
    let user = user_home().ok();

    #[cfg(target_os = "macos")]
    {
        let mut bases = vec![PathBuf::from("/Library/Java/JavaVirtualMachines")];
        if let Some(u) = &user {
            bases.push(u.join("Library/Java/JavaVirtualMachines"));
        }
        for base in bases {
            for entry in fs::read_dir(base).into_iter().flatten().flatten() {
                jdks.insert(entry.path().join("Contents/Home"));
            }
        }
        for opt in ["/opt/homebrew/opt", "/usr/local/opt"] {
            for entry in fs::read_dir(opt).into_iter().flatten().flatten() {
                if entry.file_name().to_string_lossy().starts_with("openjdk") {
                    jdks.insert(entry.path().join("libexec/openjdk.jdk/Contents/Home"));
                }
            }
        }
        if let Some(u) = &user {
            for base in [u.join(".jdks"), u.join(".sdkman/candidates/java")] {
                for entry in fs::read_dir(base).into_iter().flatten().flatten() {
                    let p = entry.path();
                    if p.file_name().is_some_and(|n| n == "current") {
                        continue;
                    }
                    let contents_home = p.join("Contents/Home");
                    if contents_home.is_dir() {
                        jdks.insert(contents_home);
                    } else {
                        jdks.insert(p);
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    {
        if let Some(java_home) = env::var_os("JAVA_HOME") {
            jdks.insert(PathBuf::from(java_home));
        }
        let mut roots = Vec::new();
        if let Some(pf) = env::var_os("ProgramFiles") {
            let pf = PathBuf::from(pf);
            for sub in ["Java", "Eclipse Adoptium", "Microsoft", "Zulu"] {
                roots.push(pf.join(sub));
            }
        }
        if let Some(u) = user {
            roots.push(u.join(".jdks"));
        }
        for base in roots {
            for entry in fs::read_dir(base).into_iter().flatten().flatten() {
                jdks.insert(entry.path());
            }
        }
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = user;
        if let Some(java_home) = env::var_os("JAVA_HOME") {
            jdks.insert(PathBuf::from(java_home));
        }
    }

    jdks
}

pub fn discover_mavens() -> BTreeSet<PathBuf> {
    let mut mavens = BTreeSet::new();
    let user = user_home().ok();

    #[cfg(target_os = "macos")]
    {
        mavens.extend([
            PathBuf::from(
                "/Applications/IntelliJ IDEA.app/Contents/plugins/maven-plugin/lib/maven3",
            ),
            PathBuf::from("/opt/homebrew/opt/maven/libexec"),
            PathBuf::from("/usr/local/opt/maven/libexec"),
        ]);
        if let Some(u) = &user {
            for entry in fs::read_dir(u.join(".sdkman/candidates/maven"))
                .into_iter()
                .flatten()
                .flatten()
            {
                let p = entry.path();
                if p.file_name().is_some_and(|n| n != "current") {
                    mavens.insert(p);
                }
            }
        }
    }

    #[cfg(windows)]
    {
        for key in ["MAVEN_HOME", "M2_HOME"] {
            if let Some(m) = env::var_os(key) {
                mavens.insert(PathBuf::from(m));
            }
        }
        if let Some(u) = user {
            mavens.insert(u.join("work").join("maven"));
        }
        if let Some(pf) = env::var_os("ProgramFiles") {
            let pf = PathBuf::from(pf);
            for entry in fs::read_dir(pf.join("Apache"))
                .into_iter()
                .flatten()
                .flatten()
            {
                mavens.insert(entry.path());
            }
            for entry in fs::read_dir(pf.join("JetBrains"))
                .into_iter()
                .flatten()
                .flatten()
            {
                mavens.insert(entry.path().join(r"plugins\maven\lib\maven3"));
            }
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            let programs = PathBuf::from(local).join("Programs");
            for entry in fs::read_dir(programs).into_iter().flatten().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("intellij idea")
                {
                    mavens.insert(entry.path().join(r"plugins\maven\lib\maven3"));
                }
            }
        }
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = user;
        for key in ["MAVEN_HOME", "M2_HOME"] {
            if let Some(m) = env::var_os(key) {
                mavens.insert(PathBuf::from(m));
            }
        }
    }

    mavens
}

#[cfg(windows)]
fn default_windows_jdk() -> PathBuf {
    if let Some(java_home) = env::var_os("JAVA_HOME") {
        let p = PathBuf::from(java_home);
        if has_jdk(&p) {
            return p;
        }
    }
    discover_jdks()
        .into_iter()
        .find(|p| has_jdk(p))
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Java\jdk1.8.0_201"))
}

#[cfg(windows)]
fn default_windows_maven() -> Result<PathBuf> {
    for key in ["MAVEN_HOME", "M2_HOME"] {
        if let Some(val) = env::var_os(key) {
            let p = PathBuf::from(val);
            if has_maven(&p) {
                return Ok(p);
            }
        }
    }
    let work_maven = home()?.join("maven");
    if has_maven(&work_maven) {
        return Ok(work_maven);
    }
    Ok(discover_mavens()
        .into_iter()
        .find(|p| has_maven(p))
        .unwrap_or(work_maven))
}

impl Toolchain {
    pub fn with_defaults(&self, defaults: &Toolchain) -> Toolchain {
        Toolchain {
            jdk: self.jdk.clone().or_else(|| defaults.jdk.clone()),
            maven: self.maven.clone().or_else(|| defaults.maven.clone()),
        }
    }

    pub fn paths(&self) -> Result<(PathBuf, PathBuf)> {
        #[cfg(windows)]
        let java = self.jdk.clone().unwrap_or_else(default_windows_jdk);
        #[cfg(not(windows))]
        let java = self.jdk.clone().unwrap_or_else(|| {
            "/Library/Java/JavaVirtualMachines/jdk1.8.0_201.jdk/Contents/Home".into()
        });

        #[cfg(windows)]
        let maven = match &self.maven {
            Some(m) => m.clone(),
            None => default_windows_maven()?,
        };
        #[cfg(not(windows))]
        let maven = self.maven.clone().unwrap_or(home()?.join("maven"));

        Ok((java, maven))
    }

    /// 仅读取 settings.xml 中的 `<localRepository>` 路径，忽略注释与其他配置节。
    pub fn local_repository(&self) -> Result<PathBuf> {
        let user = user_home()?;
        let maven = self.paths().ok().map(|(_, m)| m);
        Ok(resolve_local_repository(&user, maven.as_deref()))
    }

    pub fn command(&self) -> Result<Command> {
        let (java, maven) = self.paths()?;
        for bin in [java_bin(&java), javac_bin(&java)] {
            if !java.is_absolute() || !executable(&bin) {
                return Err(format!("未找到可执行文件 {}", bin.display()).into());
            }
        }
        let mvn_bin = if maven.is_absolute() {
            maven_bin(&maven)
        } else {
            None
        }
        .ok_or_else(|| {
            #[cfg(windows)]
            let expected = maven.join("bin").join("mvn.cmd");
            #[cfg(not(windows))]
            let expected = maven.join("bin/mvn");
            format!("未找到可执行文件 {}", expected.display())
        })?;

        let old = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(
            [java.join("bin"), maven.join("bin")]
                .into_iter()
                .chain(env::split_paths(&old)),
        )?;
        let mut cmd = Command::new(mvn_bin);
        cmd.env("JAVA_HOME", java)
            .env("MAVEN_HOME", &maven)
            .env("M2_HOME", maven)
            .env("PATH", path);
        Ok(cmd)
    }
}

#[test]
fn selects_only_child_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("tool home");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let tools = Toolchain {
        jdk: Some(dir.clone()),
        maven: Some(dir.clone()),
    };
    assert!(tools.command().is_err());
    #[cfg(unix)]
    {
        for n in ["java", "javac", "mvn"] {
            std::os::unix::fs::symlink("/usr/bin/true", bin.join(n)).unwrap();
        }
    }
    #[cfg(windows)]
    {
        for n in ["java.exe", "javac.exe", "mvn.cmd"] {
            fs::write(bin.join(n), b"").unwrap();
        }
    }
    let cmd = tools.command().unwrap();
    #[cfg(unix)]
    assert_eq!(cmd.get_program(), bin.join("mvn"));
    #[cfg(windows)]
    assert_eq!(cmd.get_program(), bin.join("mvn.cmd"));
    for key in ["JAVA_HOME", "MAVEN_HOME", "M2_HOME"] {
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == key && v == Some(dir.as_os_str()))
        )
    }
}

fn expand_settings_vars(raw: &str, user_home: &Path) -> String {
    let val = raw.replace("${user.home}", &user_home.to_string_lossy());
    let mut out = String::with_capacity(val.len());
    let mut rest = val.as_str();
    while let Some(start) = rest.find("${env.") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 6..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = &after[..end];
        if !key.is_empty()
            && let Ok(env_val) = env::var(key)
        {
            out.push_str(&env_val);
        } else {
            out.push_str(&rest[start..start + 6 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_local_repository(xml: &str, user_home: &Path) -> Option<PathBuf> {
    let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}'));
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut in_local_repo = false;
    let mut text = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                depth += 1;
                if depth == 2 && e.local_name().as_ref() == "localRepository" {
                    in_local_repo = true;
                    text.clear();
                }
            }
            Ok(Event::Text(e)) if in_local_repo => text.push_str(e.as_ref()),
            Ok(Event::CData(e)) if in_local_repo => text.push_str(e.as_ref()),
            Ok(Event::GeneralRef(e)) if in_local_repo => {
                let entity = format!("&{};", e.as_ref());
                text.push_str(&quick_xml::escape::unescape(&entity).ok()?);
            }
            Ok(Event::End(e)) => {
                if in_local_repo && depth == 2 && e.local_name().as_ref() == "localRepository" {
                    let expanded = expand_settings_vars(text.trim(), user_home);
                    let expanded = expanded.trim();
                    if !expanded.is_empty() && !expanded.contains("${") {
                        return Some(PathBuf::from(expanded));
                    }
                    in_local_repo = false;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => (),
        }
        buf.clear();
    }
    None
}

fn resolve_local_repository(user_home: &Path, maven_home: Option<&Path>) -> PathBuf {
    let mut candidates = vec![user_home.join(".m2").join("settings.xml")];
    if let Some(m) = maven_home {
        candidates.push(m.join("conf").join("settings.xml"));
    }
    for file in candidates {
        if let Ok(bytes) = fs::read(&file) {
            let xml = String::from_utf8_lossy(&bytes);
            if let Some(repo) = parse_local_repository(&xml, user_home) {
                return repo;
            }
        }
    }
    user_home.join(".m2").join("repository")
}

#[test]
fn resolves_local_repository_priority_and_ignores_comments() {
    let tmp = tempfile::tempdir().unwrap();
    let user = tmp.path().join("home");
    let maven = tmp.path().join("maven");
    fs::create_dir_all(user.join(".m2")).unwrap();
    fs::create_dir_all(maven.join("conf")).unwrap();

    // 默认回退到 ~/.m2/repository
    assert_eq!(
        resolve_local_repository(&user, Some(&maven)),
        user.join(".m2/repository")
    );

    // 全局 conf/settings.xml 生效且忽略注释
    fs::write(
        maven.join("conf/settings.xml"),
        r#"<settings><!-- <localRepository>/bad</localRepository> --><localRepository>${user.home}/custom-repo</localRepository></settings>"#,
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven)),
        user.join("custom-repo")
    );

    fs::write(
        user.join(".m2/settings.xml"),
        "<settings><localRepository>${env.QL_MISSING_REPO_TEST_9382}</localRepository></settings>",
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven)),
        user.join("custom-repo")
    );
    assert_eq!(
        resolve_local_repository(&user, None),
        user.join(".m2/repository")
    );
    assert_eq!(
        parse_local_repository(
            "<settings><localRepository>${user.home}</localRepository></settings>",
            Path::new("")
        ),
        None
    );

    assert_eq!(
        parse_local_repository(
            "<settings><localRepository>${env.CARGO_MANIFEST_DIR}</localRepository></settings>",
            &user
        ),
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")))
    );

    // 用户 ~/.m2/settings.xml 优先级高于全局 conf/settings.xml
    fs::write(
        user.join(".m2/settings.xml"),
        r#"<settings><localRepository>/user/repo</localRepository></settings>"#,
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven)),
        PathBuf::from("/user/repo")
    );
}

#[test]
fn resolves_gbk_commented_windows_settings_xml() {
    let tmp = tempfile::tempdir().unwrap();
    let user = tmp.path().join("home");
    let maven = tmp.path().join("maven");
    fs::create_dir_all(user.join(".m2")).unwrap();
    fs::create_dir_all(maven.join("conf")).unwrap();

    // 模拟 Windows 中文环境下含 GBK 注释与 CRLF 的 conf/settings.xml
    let mut gbk_xml = Vec::new();
    gbk_xml.extend_from_slice(b"<?xml version=\"1.0\" encoding=\"GBK\"?>\r\n<settings>\r\n  <!-- ");
    gbk_xml.extend_from_slice(&[0xB1, 0xBE, 0xB5, 0xD8, 0xB2, 0xD6, 0xBF, 0xE2]); // GBK "本地仓库"
    gbk_xml.extend_from_slice(
        b" -->\r\n  <localRepository>D:\\maven\\repo</localRepository>\r\n</settings>\r\n",
    );
    fs::write(maven.join("conf/settings.xml"), &gbk_xml).unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven)),
        PathBuf::from(r"D:\maven\repo")
    );
}

#[test]
fn repository_preserves_xml_entities() {
    let xml = "<settings><localRepository>/tmp/A&amp;B&#47;C&#x26;D<![CDATA[&E]]></localRepository></settings>";
    assert_eq!(
        parse_local_repository(xml, Path::new("/home")),
        Some(PathBuf::from("/tmp/A&B/C&D&E"))
    );
}
