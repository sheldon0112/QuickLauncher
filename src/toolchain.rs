use crate::{Result, canonicalize_clean, home, user_home};
use quick_xml::{Reader, events::Event};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{BTreeSet, HashMap},
    env,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Toolchain {
    pub jdk: Option<PathBuf>,
    pub maven: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maven_settings: Option<PathBuf>,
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

pub fn maven_version(dir: &Path) -> String {
    fs::read_dir(dir.join("lib"))
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|e| {
            e.file_name()
                .to_str()?
                .strip_prefix("maven-core-")?
                .strip_suffix(".jar")
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "自定义".into())
}

pub fn has_maven(dir: &Path) -> bool {
    dir.is_absolute() && maven_bin(dir).is_some()
}

pub fn has_maven_settings(path: &Path) -> bool {
    path.is_absolute() && path.is_file()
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
        for key in ["MAVEN_HOME", "M2_HOME"] {
            if let Some(m) = env::var_os(key) {
                mavens.insert(PathBuf::from(m));
            }
        }
        if let Some(u) = &user {
            mavens.insert(u.join("work/maven"));
        }
        mavens.extend([
            PathBuf::from("/Applications/IntelliJ IDEA.app/Contents/plugins/maven/lib/maven3"),
            PathBuf::from(
                "/Applications/IntelliJ IDEA.app/Contents/plugins/maven-plugin/lib/maven3",
            ),
            PathBuf::from("/Applications/IntelliJ IDEA CE.app/Contents/plugins/maven/lib/maven3"),
            PathBuf::from(
                "/Applications/IntelliJ IDEA CE.app/Contents/plugins/maven-plugin/lib/maven3",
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
                mavens.insert(entry.path().join(r"plugins\maven-plugin\lib\maven3"));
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
                    mavens.insert(entry.path().join(r"plugins\maven-plugin\lib\maven3"));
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

#[cfg(not(windows))]
fn default_unix_jdk() -> PathBuf {
    let legacy = PathBuf::from("/Library/Java/JavaVirtualMachines/jdk1.8.0_201.jdk/Contents/Home");
    if has_jdk(&legacy) {
        return legacy;
    }
    if let Some(java_home) = env::var_os("JAVA_HOME") {
        let p = PathBuf::from(java_home);
        if has_jdk(&p) {
            return p;
        }
    }
    discover_jdks()
        .into_iter()
        .find(|p| has_jdk(p))
        .unwrap_or(legacy)
}

#[cfg(not(windows))]
fn default_unix_maven() -> Result<PathBuf> {
    let work_maven = home()?.join("maven");
    if has_maven(&work_maven) {
        return Ok(work_maven);
    }
    for key in ["MAVEN_HOME", "M2_HOME"] {
        if let Some(val) = env::var_os(key) {
            let p = PathBuf::from(val);
            if has_maven(&p) {
                return Ok(p);
            }
        }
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
            maven_settings: self
                .maven_settings
                .clone()
                .or_else(|| defaults.maven_settings.clone()),
        }
    }

    /// 未手动指定 Maven 配置文件时，自动从所属 IDEA 项目的运行配置或 Maven 设置读取 `userSettingsFile`。
    pub fn with_idea_settings(&self, module_dir: &Path, scope_root: Option<&Path>) -> Toolchain {
        self.resolve_idea_settings(module_dir, scope_root, &mut None)
    }

    pub(crate) fn resolve_idea_settings(
        &self,
        module_dir: &Path,
        scope_root: Option<&Path>,
        invalid: &mut Option<String>,
    ) -> Toolchain {
        if self.maven_settings.is_some() {
            return self.clone();
        }
        let mut resolved = self.clone();
        resolved.maven_settings =
            IdeaSettingsLookup::default().lookup(module_dir, scope_root, invalid);
        resolved
    }

    pub fn paths(&self) -> Result<(PathBuf, PathBuf)> {
        #[cfg(windows)]
        let java = self.jdk.clone().unwrap_or_else(default_windows_jdk);
        #[cfg(not(windows))]
        let java = self.jdk.clone().unwrap_or_else(default_unix_jdk);

        #[cfg(windows)]
        let maven = match &self.maven {
            Some(m) => m.clone(),
            None => default_windows_maven()?,
        };
        #[cfg(not(windows))]
        let maven = match &self.maven {
            Some(m) => m.clone(),
            None => default_unix_maven()?,
        };

        Ok((java, maven))
    }

    pub fn local_repository(&self) -> Result<PathBuf> {
        let (_, maven) = self.paths()?;
        Ok(BuildSettings::read(&user_home()?, Some(&maven), self.maven_settings.as_deref())?.0)
    }

    /// 同一启动计划仅解析一次工具路径、校验一次配置文件与可执行文件，并供所有批次复用命令环境。
    pub(crate) fn prepare_launch(&self) -> Result<(ResolvedToolchain, PathBuf, BuildSettings)> {
        let (jdk, maven) = self.paths()?;
        let (repo, settings) =
            BuildSettings::read(&user_home()?, Some(&maven), self.maven_settings.as_deref())?;
        let resolved = ResolvedToolchain::new(jdk, maven, self.maven_settings.clone())?;
        Ok((resolved, repo, settings))
    }

    pub fn command(&self) -> Result<Command> {
        if let Some(path) = &self.maven_settings {
            BuildSettings::read(&user_home()?, None, Some(path))?;
        }
        let (jdk, maven) = self.paths()?;
        Ok(ResolvedToolchain::new(jdk, maven, self.maven_settings.clone())?.command())
    }
}

pub(crate) struct ResolvedToolchain {
    jdk: PathBuf,
    maven: PathBuf,
    mvn_bin: PathBuf,
    path_env: std::ffi::OsString,
    maven_settings: Option<PathBuf>,
}

impl ResolvedToolchain {
    fn new(jdk: PathBuf, maven: PathBuf, maven_settings: Option<PathBuf>) -> Result<Self> {
        for bin in [java_bin(&jdk), javac_bin(&jdk)] {
            if !jdk.is_absolute() || !executable(&bin) {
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
        let path_env = env::join_paths(
            [jdk.join("bin"), maven.join("bin")]
                .into_iter()
                .chain(env::split_paths(&old)),
        )?;
        Ok(Self {
            jdk,
            maven,
            mvn_bin,
            path_env,
            maven_settings,
        })
    }

    pub(crate) fn jdk(&self) -> &Path {
        &self.jdk
    }

    pub(crate) fn maven(&self) -> &Path {
        &self.maven
    }

    pub(crate) fn command(&self) -> Command {
        let mut cmd = Command::new(&self.mvn_bin);
        // 清除外部 JAVACMD，避免 mvn/mvn.cmd 优先使用外部 Java 绕过已选 JDK 与构建指纹。
        cmd.env_remove("JAVACMD")
            .env("JAVA_HOME", &self.jdk)
            .env("MAVEN_HOME", &self.maven)
            .env("M2_HOME", &self.maven)
            .env("PATH", &self.path_env);
        if let Some(settings) = &self.maven_settings {
            cmd.arg("-s").arg(settings);
        }
        cmd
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
        maven_settings: None,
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
    assert!(cmd.get_args().next().is_none());

    let missing_settings = Toolchain {
        maven_settings: Some(tmp.path().join("missing.xml")),
        ..tools.clone()
    };
    assert!(missing_settings.command().is_err());

    let settings = tmp.path().join("settings_custom.xml");
    fs::write(&settings, "<settings/>").unwrap();
    let with_settings = Toolchain {
        maven_settings: Some(settings.clone()),
        ..tools
    };
    let cmd = with_settings.command().unwrap();
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(args, ["-s", settings.to_str().unwrap()]);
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

fn is_xml_name_start(ch: char) -> bool {
    matches!(
        ch,
        ':' | 'A'..='Z'
            | '_'
            | 'a'..='z'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2FF}'
            | '\u{370}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}'
            | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}'
    )
}

fn is_xml_name_char(ch: char) -> bool {
    is_xml_name_start(ch)
        || matches!(
            ch,
            '-' | '.' | '0'..='9' | '\u{B7}' | '\u{0300}'..='\u{036F}' | '\u{203F}'..='\u{2040}'
        )
}

fn is_xml_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(is_xml_name_start) && chars.all(is_xml_name_char)
}

fn is_xml_whitespace(text: &str) -> bool {
    text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
}

fn has_invalid_xml_char(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{0}'..='\u{8}' | '\u{B}' | '\u{C}' | '\u{E}'..='\u{1F}' | '\u{FFFE}' | '\u{FFFF}'
        )
    })
}

fn take_xml_ws(text: &str) -> (&str, bool) {
    let rest = text.trim_start_matches([' ', '\t', '\r', '\n']);
    (rest, rest.len() != text.len())
}

fn take_decl_attr<'a>(text: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
    let rest = text.strip_prefix(key)?;
    let (rest, _) = take_xml_ws(rest);
    let rest = rest.strip_prefix('=')?;
    let (rest, _) = take_xml_ws(rest);
    let quote = rest.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let after_open = &rest[1..];
    let end = after_open.find(quote as char)?;
    Some((&after_open[..end], &after_open[end + 1..]))
}

fn validate_xml_decl(raw: &str) -> Result<()> {
    let rest = raw.strip_prefix("xml").ok_or("无效的 XML 声明")?;
    let (rest, had_ws) = take_xml_ws(rest);
    if !had_ws {
        return Err("XML 声明缺少空白分隔".into());
    }
    let (version, mut rest) = take_decl_attr(rest, "version").ok_or("XML 声明缺少 version 属性")?;
    if !version
        .strip_prefix("1.")
        .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!("不支持的 XML 版本：{version}").into());
    }
    let (next, had_ws) = take_xml_ws(rest);
    if !next.is_empty() {
        if !had_ws {
            return Err("XML 声明属性之间缺少空白分隔".into());
        }
        rest = next;
        if let Some((enc, after)) = take_decl_attr(rest, "encoding") {
            let mut bytes = enc.bytes();
            let valid = bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
                && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
            if !valid {
                return Err(format!("无效的 XML 编码声明：{enc}").into());
            }
            rest = after;
            let (after_enc, enc_ws) = take_xml_ws(rest);
            if !after_enc.is_empty() {
                if !enc_ws {
                    return Err("XML 声明属性之间缺少空白分隔".into());
                }
                rest = after_enc;
            } else {
                rest = "";
            }
        }
        if !rest.is_empty() {
            let (standalone, after) =
                take_decl_attr(rest, "standalone").ok_or("XML 声明包含多余或乱序的属性")?;
            if !matches!(standalone, "yes" | "no") {
                return Err(format!("无效的 XML standalone 声明：{standalone}").into());
            }
            rest = after;
        }
    }
    let (tail, _) = take_xml_ws(rest);
    if !tail.is_empty() {
        return Err("XML 声明包含多余或乱序的属性".into());
    }
    Ok(())
}

fn validate_attr_spacing(raw_attrs: &str) -> Result<()> {
    let bytes = raw_attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        while i < bytes.len() && bytes[i] != b'=' {
            i += 1;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        let Some(&quote) = bytes.get(i) else {
            break;
        };
        if quote != b'"' && quote != b'\'' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        i += 1;
        if let Some(&next) = bytes.get(i)
            && !matches!(next, b' ' | b'\t' | b'\r' | b'\n')
        {
            return Err("XML 属性之间缺少空白分隔".into());
        }
    }
    Ok(())
}

fn take_quoted(text: &str) -> Option<&str> {
    let quote = text.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let after = &text[1..];
    let end = after.find(quote as char)?;
    Some(&after[end + 1..])
}

fn validate_doctype(raw: &str) -> Result<()> {
    let (rest, _) = take_xml_ws(raw);
    let end = rest
        .find([' ', '\t', '\r', '\n', '['])
        .unwrap_or(rest.len());
    let name = &rest[..end];
    if !is_xml_name(name) {
        return Err(format!("非法 DOCTYPE 名称：{name}").into());
    }
    let (mut rest, had_ws) = take_xml_ws(&rest[end..]);
    if rest.is_empty() {
        return Ok(());
    }
    if !rest.starts_with('[') {
        if !had_ws {
            return Err("DOCTYPE 缺少空白分隔".into());
        }
        if let Some(after_sys) = rest.strip_prefix("SYSTEM") {
            let (after_ws, ws) = take_xml_ws(after_sys);
            if !ws {
                return Err("DOCTYPE SYSTEM 缺少空白分隔".into());
            }
            rest = take_quoted(after_ws).ok_or("DOCTYPE SYSTEM 缺少合法字面量")?;
        } else if let Some(after_pub) = rest.strip_prefix("PUBLIC") {
            let (after_ws, ws) = take_xml_ws(after_pub);
            if !ws {
                return Err("DOCTYPE PUBLIC 缺少空白分隔".into());
            }
            let after_pubid = take_quoted(after_ws).ok_or("DOCTYPE PUBLIC 缺少合法公共标识符")?;
            let (after_ws2, ws2) = take_xml_ws(after_pubid);
            if !ws2 {
                return Err("DOCTYPE PUBLIC 缺少空白分隔".into());
            }
            rest = take_quoted(after_ws2).ok_or("DOCTYPE PUBLIC 缺少合法系统标识符")?;
        } else {
            return Err("DOCTYPE 包含无效声明".into());
        }
        let (tail, _) = take_xml_ws(rest);
        rest = tail;
    }
    if rest.is_empty()
        || (rest.starts_with('[')
            && rest
                .trim_end_matches([' ', '\t', '\r', '\n'])
                .ends_with(']'))
    {
        return Ok(());
    }
    Err("DOCTYPE 包含无效或未闭合声明".into())
}

/// 按 XML 1.0 格式规则校验文档完整性及唯一根节点名称，不负责业务字段提取。
pub(crate) fn validate_xml(xml: &str, expected_root: &str) -> Result<()> {
    let xml = xml.trim_start_matches('\u{feff}');
    if has_invalid_xml_char(xml) {
        return Err("XML 包含非法控制字符".into());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    reader.config_mut().check_comments = true;
    let mut at_start = true;
    let mut seen_root = false;
    let mut seen_doctype = false;
    let mut depth = 0usize;
    loop {
        let event = reader.read_event()?;
        let is_first = at_start;
        at_start = false;
        match event {
            Event::Decl(e) => {
                if !is_first {
                    return Err("XML 声明必须位于文档开头且只能出现一次".into());
                }
                validate_xml_decl(e.as_ref())?;
            }
            Event::DocType(e) => {
                if seen_root || depth != 0 || seen_doctype {
                    return Err("DOCTYPE 只能出现在根节点之前且最多一次".into());
                }
                validate_doctype(e.as_ref())?;
                seen_doctype = true;
            }
            Event::PI(e) => {
                let target = e
                    .as_ref()
                    .split([' ', '\t', '\r', '\n'])
                    .next()
                    .unwrap_or("");
                if !is_xml_name(target) || target.eq_ignore_ascii_case("xml") {
                    return Err(format!("无效的 XML 处理指令：{target}").into());
                }
            }
            Event::Start(e) => {
                let name = e.name();
                if !is_xml_name(name.as_ref()) {
                    return Err(format!("非法 XML 元素名：{}", name.as_ref()).into());
                }
                if depth == 0 {
                    if seen_root || e.local_name().as_ref() != expected_root {
                        return Err(format!("配置必须只有一个 {expected_root} 根节点").into());
                    }
                    seen_root = true;
                }
                validate_attr_spacing(&e.as_ref()[name.as_ref().len()..])?;
                for attr in e.attributes() {
                    let attr = attr?;
                    if !is_xml_name(attr.key.as_ref()) {
                        return Err(format!("非法 XML 属性名：{}", attr.key.as_ref()).into());
                    }
                    if attr.value.contains('<') {
                        return Err("XML 属性值不能包含未转义的 <".into());
                    }
                    let normalized = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
                    if has_invalid_xml_char(&normalized) {
                        return Err("XML 属性值包含非法控制字符".into());
                    }
                }
                depth += 1;
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
            }
            Event::CData(_) if depth == 0 => {
                return Err("根节点外存在 CDATA".into());
            }
            Event::GeneralRef(e) => {
                if depth == 0 {
                    return Err("根节点外存在实体引用".into());
                }
                let entity = format!("&{};", e.as_ref());
                let decoded = quick_xml::escape::unescape(&entity)?;
                if has_invalid_xml_char(&decoded) {
                    return Err("XML 实体引用包含非法控制字符".into());
                }
            }
            Event::Text(e) => {
                let raw = e.as_ref();
                if depth == 0 && !is_xml_whitespace(raw) {
                    return Err("根节点外存在文本".into());
                }
                if raw.contains("]]>") {
                    return Err("XML 文本中不能包含 ]]>".into());
                }
                if raw.contains('&') || raw.contains('<') {
                    return Err("XML 文本中包含未转义的特殊字符".into());
                }
            }
            Event::Eof if !seen_root || depth != 0 => {
                return Err(format!("缺少 {expected_root} 根节点或 XML 未闭合").into());
            }
            Event::Eof => return Ok(()),
            _ => (),
        }
    }
}

fn parse_local_repository(xml: &str, user_home: &Path) -> Result<Option<PathBuf>> {
    validate_xml(xml, "settings")?;
    let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}'));
    reader.config_mut().expand_empty_elements = true;
    let mut repository = None;
    let mut depth = 0usize;
    let mut in_local_repo = false;
    let mut text = String::new();
    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                depth += 1;
                if depth == 2 && e.local_name().as_ref() == "localRepository" {
                    in_local_repo = true;
                    text.clear();
                }
            }
            Event::Text(e) if in_local_repo => text.push_str(e.as_ref()),
            Event::CData(e) if in_local_repo => text.push_str(e.as_ref()),
            Event::GeneralRef(e) if in_local_repo => {
                let entity = format!("&{};", e.as_ref());
                text.push_str(&quick_xml::escape::unescape(&entity)?);
            }
            Event::End(e) => {
                if in_local_repo && depth == 2 && e.local_name().as_ref() == "localRepository" {
                    let expanded = expand_settings_vars(text.trim(), user_home);
                    let expanded = expanded.trim();
                    if !expanded.is_empty() && !expanded.contains("${") {
                        repository.get_or_insert_with(|| PathBuf::from(expanded));
                    }
                    in_local_repo = false;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Eof => return Ok(repository),
            _ => (),
        }
    }
}

fn jdk_key(jdk: &Path) -> Result<u64> {
    let home = canonicalize_clean(jdk)?;
    let release = home.join("release");
    let bytes = match fs::read(&release) {
        Ok(data) => Some(data),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("无法读取 JDK 信息 {}：{e}", release.display()).into()),
    };
    Ok(crate::reactor::fingerprint((home, bytes)))
}

// 使用同一份文件内容解析仓库与计算指纹。状态里只保留路径和指纹。
#[derive(Debug, Default)]
pub(crate) struct BuildSettings {
    pub(crate) explicit: bool,
    files: Vec<(PathBuf, Option<u64>)>,
    jdk: Option<(PathBuf, u64)>,
}

impl BuildSettings {
    pub(crate) fn read(
        user: &Path,
        maven: Option<&Path>,
        selected: Option<&Path>,
    ) -> Result<(PathBuf, Self)> {
        let user_file = selected
            .map(Path::to_owned)
            .unwrap_or_else(|| user.join(".m2/settings.xml"));
        let mut repo = None;
        let mut files = Vec::new();
        if selected.is_some() && !has_maven_settings(&user_file) {
            return Err(format!("未找到 Maven 配置文件 {}", user_file.display()).into());
        }
        let user_canon = canonicalize_clean(&user_file).ok();
        let global = maven.map(|m| m.join("conf/settings.xml")).filter(|p| {
            if p == &user_file {
                return false;
            }
            match (&user_canon, canonicalize_clean(p).ok()) {
                (Some(a), Some(b)) => a != &b,
                _ => true,
            }
        });
        for path in std::iter::once(user_file).chain(global) {
            let bytes = read_settings(&path)?;
            if bytes.is_none() && selected == Some(&path) {
                return Err(format!("未找到 Maven 配置文件 {}", path.display()).into());
            }
            if let Some(data) = &bytes {
                let parsed = parse_local_repository(&String::from_utf8_lossy(data), user)
                    .map_err(|e| format!("Maven 配置文件无效 {}：{e}", path.display()))?;
                repo = repo.or(parsed);
            }
            files.push((path, bytes.map(crate::reactor::fingerprint)));
        }
        Ok((
            repo.unwrap_or_else(|| user.join(".m2/repository")),
            Self {
                files,
                explicit: selected.is_some(),
                jdk: None,
            },
        ))
    }

    pub(crate) fn track_jdk(&mut self, path: PathBuf) -> Result<()> {
        let key = jdk_key(&path)?;
        self.jdk = Some((path, key));
        Ok(())
    }

    pub(crate) fn key(&self) -> Option<u64> {
        let present: Vec<_> = self.files.iter().filter(|(_, key)| key.is_some()).collect();
        let settings = (!present.is_empty()).then(|| crate::reactor::fingerprint(present));
        self.jdk.as_ref().map_or(settings, |(_, key)| {
            Some(crate::reactor::fingerprint((settings, key)))
        })
    }

    pub(crate) fn verify(&self) -> Result<()> {
        if let Some((path, key)) = &self.jdk
            && jdk_key(path)? != *key
        {
            return Err("JDK 已变化，请重新启动应用".into());
        }
        for (path, key) in &self.files {
            if read_settings(path)?.map(crate::reactor::fingerprint) != *key {
                return Err(format!("Maven 配置已变化，请重新启动应用：{}", path.display()).into());
            }
        }
        Ok(())
    }
}

fn read_settings(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("无法读取 Maven 配置 {}：{e}", path.display()).into()),
    }
}

#[cfg(test)]
fn resolve_local_repository(user: &Path, maven: Option<&Path>, selected: Option<&Path>) -> PathBuf {
    BuildSettings::read(user, maven, selected).unwrap().0
}

fn has_unexpanded_idea_macro(raw: &str) -> bool {
    let mut rest = raw;
    while let Some(start) = rest.find('$') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('$') else {
            break;
        };
        let name = &after[..end];
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

pub(crate) fn expand_idea_path(
    raw: &str,
    project: &Path,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut remaining = trimmed.replace("$PROJECT_DIR$", "");
    if user_home.is_some() {
        remaining = remaining.replace("$USER_HOME$", "");
    }
    if has_unexpanded_idea_macro(&remaining) {
        return None;
    }
    let mut expanded = trimmed.replace("$PROJECT_DIR$", &project.to_string_lossy());
    if let Some(home) = user_home {
        expanded = expanded.replace("$USER_HOME$", &home.to_string_lossy());
    }
    Some(project.join(expanded))
}

fn resolve_existing_settings(
    raw: &str,
    project: &Path,
    user_home: Option<&Path>,
    invalid: &mut Option<String>,
) -> Option<PathBuf> {
    let file = expand_idea_path(raw, project, user_home)
        .and_then(|path| canonicalize_clean(&path).ok())
        .filter(|path| has_maven_settings(path));
    if file.is_none() {
        invalid.get_or_insert_with(|| raw.to_owned());
    }
    file
}

pub(crate) struct IdeaRunConfig {
    pub(crate) working_dir: String,
    pub(crate) user_settings: Option<String>,
}

pub(crate) struct ParsedIdeaXml {
    pub(crate) run_configs: Vec<IdeaRunConfig>,
    pub(crate) project_settings: Option<String>,
}

#[cfg(test)]
thread_local! {
    static IDEA_CANDIDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static IDEA_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn parse_idea_xml(input: impl BufRead) -> Result<ParsedIdeaXml> {
    #[cfg(test)]
    IDEA_PARSES.set(IDEA_PARSES.get() + 1);
    let mut xml = Reader::from_reader(input);
    xml.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut import_depth: Option<usize> = None;
    let mut maven = false;
    let mut goals = false;
    let mut run = false;
    let mut dir = String::new();
    let mut run_settings = String::new();
    let mut run_configs = Vec::new();
    let mut project_settings = None;

    loop {
        let event = xml.read_event_into(&mut buf)?;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof if depth != 0 => return Err("XML 未闭合".into()),
            _ => (),
        }
        match event {
            Event::Start(e) => {
                let attr = |key: &str| -> Result<String> {
                    Ok(match e.try_get_attribute(key)? {
                        Some(a) => a
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                            .into_owned(),
                        None => String::new(),
                    })
                };
                match e.name().as_ref() {
                    "component" => {
                        if attr("name")?.as_str() == "MavenImportPreferences" {
                            import_depth = Some(depth);
                        }
                    }
                    "configuration" => {
                        maven = attr("type")? == "MavenRunConfiguration";
                        goals = false;
                        run = false;
                        dir.clear();
                        run_settings.clear();
                    }
                    "option" if maven => match attr("name")?.as_str() {
                        "workingDirPath" => dir = attr("value")?,
                        "userSettingsFile" => {
                            let val = attr("value")?;
                            if !val.trim().is_empty() {
                                run_settings = val;
                            }
                        }
                        "goals" => goals = true,
                        _ if goals && attr("value")? == "tomcat7:run" => run = true,
                        _ => (),
                    },
                    "option"
                        if import_depth.is_some()
                            && attr("name")?.as_str() == "userSettingsFile" =>
                    {
                        let val = attr("value")?;
                        if !val.trim().is_empty() && project_settings.is_none() {
                            project_settings = Some(val);
                        }
                    }
                    _ => (),
                }
            }
            Event::End(e) => match e.name().as_ref() {
                "component" => {
                    if import_depth.is_some_and(|d| depth < d) {
                        import_depth = None;
                    }
                }
                "list" if maven => goals = false,
                "configuration" => {
                    if maven && run && !dir.is_empty() {
                        let user_settings =
                            (!run_settings.is_empty()).then(|| std::mem::take(&mut run_settings));
                        run_configs.push(IdeaRunConfig {
                            working_dir: std::mem::take(&mut dir),
                            user_settings,
                        });
                    }
                    maven = false;
                    goals = false;
                    run = false;
                    run_settings.clear();
                }
                _ => (),
            },
            Event::Eof => break,
            _ => (),
        }
        buf.clear();
    }
    Ok(ParsedIdeaXml {
        run_configs,
        project_settings,
    })
}

pub(crate) fn idea_config_files(
    project: &Path,
    follow_links: bool,
    cancelled: impl Fn() -> bool,
    mut warn: impl FnMut(&Path, std::io::Error),
) -> Vec<PathBuf> {
    let idea = project.join(".idea");
    let workspace = idea.join("workspace.xml");
    let mut paths = Vec::new();
    if workspace.is_file() {
        paths.push(workspace);
    }
    for dir in [idea.join("runConfigurations"), project.join(".run")] {
        if cancelled() || !dir.is_dir() {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                warn(&dir, e);
                continue;
            }
        };
        let start = paths.len();
        for entry in entries {
            if cancelled() {
                return paths;
            }
            match entry {
                Ok(e)
                    if e.path().extension().is_some_and(|ext| ext == "xml")
                        && (follow_links || e.file_type().is_ok_and(|ft| ft.is_file())) =>
                {
                    paths.push(e.path())
                }
                Ok(_) => (),
                Err(e) => warn(&dir, e),
            }
        }
        // 保留两个目录的优先级，各自按原文件名排序。
        paths[start..].sort();
    }
    paths
}

pub(crate) fn read_idea_file(path: &Path) -> Result<Arc<ParsedIdeaXml>> {
    // 仅复用未展开的配置。每次重新读内容，大文件或短读仍走流式解析。
    static RECENT: crate::BoundedCache<(u64, Arc<ParsedIdeaXml>)> =
        crate::BoundedCache::new(128, 128 * 64 * 1024);
    let mut input = BufReader::with_capacity(64 * 1024, File::open(path)?);
    let len = input.get_ref().metadata()?.len();
    if len > input.capacity() as u64 || input.fill_buf()?.len() as u64 != len {
        return parse_idea_xml(input).map(Arc::new);
    }
    let key = crate::reactor::fingerprint(input.buffer());
    if let Some(parsed) = RECENT.get(path, |(hash, parsed)| {
        (*hash == key).then(|| Arc::clone(parsed))
    }) {
        return Ok(parsed);
    }
    let parsed = Arc::new(parse_idea_xml(input.buffer())?);
    RECENT.insert(
        path.to_owned(),
        input.buffer().len(),
        (key, Arc::clone(&parsed)),
    );
    Ok(parsed)
}

/// XML 按规范路径复用，展开 $PROJECT_DIR$ 后的工作目录索引按项目隔离。
#[derive(Default)]
pub struct IdeaSettingsLookup {
    files: HashMap<PathBuf, Option<Arc<ParsedIdeaXml>>>,
    projects: HashMap<PathBuf, ProjectRuns>,
}

struct ProjectRuns {
    pending: std::vec::IntoIter<PathBuf>,
    current: Option<(Arc<ParsedIdeaXml>, usize)>,
    by_module: HashMap<PathBuf, Vec<String>>,
    fallback: Option<String>,
}

impl ProjectRuns {
    fn new(project: &Path) -> Self {
        let paths = idea_config_files(project, true, || false, |_, _| {});
        Self {
            pending: paths.into_iter(),
            current: None,
            by_module: HashMap::new(),
            fallback: None,
        }
    }

    fn find(
        &mut self,
        files: &mut HashMap<PathBuf, Option<Arc<ParsedIdeaXml>>>,
        project: &Path,
        module: &Path,
        home: Option<&Path>,
        invalid: &mut Option<String>,
    ) -> Option<PathBuf> {
        // 已索引的候选在未读文件之前。失效时继续按原顺序尝试，不缓存 settings 的有效性。
        if let Some(candidates) = self.by_module.get(module)
            && let Some(path) = candidates
                .iter()
                .find_map(|raw| resolve_existing_settings(raw, project, home, invalid))
        {
            return Some(path);
        }
        loop {
            // 单模块启动命中即停，批量查询从上次命中的下一项继续。
            if let Some((parsed, offset)) = &mut self.current {
                for cfg in &parsed.run_configs[*offset..] {
                    *offset += 1;
                    #[cfg(test)]
                    IDEA_CANDIDATES.set(IDEA_CANDIDATES.get() + 1);
                    let Some(raw) = &cfg.user_settings else {
                        continue;
                    };
                    let Some(dir) = expand_idea_path(&cfg.working_dir, project, home)
                        .and_then(|p| canonicalize_clean(&p).ok())
                    else {
                        continue;
                    };
                    let matched = dir == module;
                    self.by_module.entry(dir).or_default().push(raw.clone());
                    if matched
                        && let Some(found) = resolve_existing_settings(raw, project, home, invalid)
                    {
                        return Some(found);
                    }
                }
                self.current = None;
            }
            let Some(path) = self.pending.next() else {
                break;
            };
            if !path.is_file() {
                continue;
            }
            let Ok(canon) = canonicalize_clean(&path) else {
                continue;
            };
            let parsed = files
                .entry(canon)
                .or_insert_with_key(|file| read_idea_file(file).ok());
            let Some(parsed) = parsed.as_ref() else {
                continue;
            };
            if path == project.join(".idea/workspace.xml") {
                self.fallback = parsed.project_settings.clone();
            }
            self.current = Some((Arc::clone(parsed), 0));
        }
        self.fallback
            .as_ref()
            .and_then(|raw| resolve_existing_settings(raw, project, home, invalid))
    }
}

/// 沿模块目录向上查找，运行配置优先于同项目的导入配置，内层项目优先。
pub fn discover_idea_maven_settings(
    module_dir: &Path,
    scope_root: Option<&Path>,
) -> Option<PathBuf> {
    IdeaSettingsLookup::default().discover(module_dir, scope_root)
}

// 已知项目根时检查到根目录；未限定范围的外部模块仍只查六层祖先。
pub(crate) fn idea_ancestors<'a>(
    module: &'a Path,
    scope: Option<&'a Path>,
    home: Option<&'a Path>,
) -> impl Iterator<Item = &'a Path> {
    module
        .ancestors()
        .take(if scope.is_some() { usize::MAX } else { 7 })
        .take_while(move |dir| Some(*dir) != home && scope.is_none_or(|root| dir.starts_with(root)))
}

impl IdeaSettingsLookup {
    pub fn discover(&mut self, module_dir: &Path, scope_root: Option<&Path>) -> Option<PathBuf> {
        self.lookup(module_dir, scope_root, &mut None)
    }

    fn lookup(
        &mut self,
        module_dir: &Path,
        scope_root: Option<&Path>,
        invalid: &mut Option<String>,
    ) -> Option<PathBuf> {
        let module_canon =
            canonicalize_clean(module_dir).unwrap_or_else(|_| module_dir.to_path_buf());
        let scope_canon =
            scope_root.map(|r| canonicalize_clean(r).unwrap_or_else(|_| r.to_path_buf()));
        let home = user_home()
            .ok()
            .map(|h| canonicalize_clean(&h).unwrap_or(h));
        for anc in idea_ancestors(&module_canon, scope_canon.as_deref(), home.as_deref()) {
            let runs = self
                .projects
                .entry(anc.to_owned())
                .or_insert_with_key(|p| ProjectRuns::new(p));
            if let Some(found) = runs.find(
                &mut self.files,
                anc,
                &module_canon,
                home.as_deref(),
                invalid,
            ) {
                return Some(found);
            }
        }
        None
    }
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
        resolve_local_repository(&user, Some(&maven), None),
        user.join(".m2/repository")
    );

    // 全局 conf/settings.xml 生效且忽略注释
    fs::write(
        maven.join("conf/settings.xml"),
        r#"<settings><!-- <localRepository>/bad</localRepository> --><localRepository>${user.home}/custom-repo</localRepository></settings>"#,
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven), None),
        user.join("custom-repo")
    );

    fs::write(
        user.join(".m2/settings.xml"),
        "<settings><localRepository>${env.QL_MISSING_REPO_TEST_9382}</localRepository></settings>",
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven), None),
        user.join("custom-repo")
    );
    assert_eq!(
        resolve_local_repository(&user, None, None),
        user.join(".m2/repository")
    );
    assert_eq!(
        parse_local_repository(
            "<settings><localRepository>${user.home}</localRepository></settings>",
            Path::new("")
        )
        .unwrap(),
        None
    );

    assert_eq!(
        parse_local_repository(
            "<settings><localRepository>${env.CARGO_MANIFEST_DIR}</localRepository></settings>",
            &user
        )
        .unwrap(),
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")))
    );

    // 用户 ~/.m2/settings.xml 优先级高于全局 conf/settings.xml
    fs::write(
        user.join(".m2/settings.xml"),
        r#"<settings><localRepository>/user/repo</localRepository></settings>"#,
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven), None),
        PathBuf::from("/user/repo")
    );

    // 显式指定 -s 配置文件优先级高于 ~/.m2/settings.xml，缺 localRepository 时回退全局 conf/settings.xml
    let custom = tmp.path().join("settings_custom.xml");
    fs::write(
        &custom,
        r#"<settings><localRepository>/project/repo</localRepository></settings>"#,
    )
    .unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven), Some(&custom)),
        PathBuf::from("/project/repo")
    );
    fs::write(&custom, "<settings></settings>").unwrap();
    assert_eq!(
        resolve_local_repository(&user, Some(&maven), Some(&custom)),
        user.join("custom-repo")
    );
}

#[test]
fn rejects_invalid_settings_even_after_repository() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("custom.xml");
    for xml in [
        "",
        "<project/>",
        "<settings>",
        "<settings/><settings/>",
        "<settings><localRepository>/repo</localRepository><broken></settings>",
        "<settings/><?xml version=\"1.0\"?>",
        " <?xml version=\"1.0\"?><settings/>",
        "<!-- comment --><?xml version=\"1.0\"?><settings/>",
        "<?xml version=\"1.0\"?><?xml version=\"1.0\"?><settings/>",
        "<?XML version=\"1.0\"?><settings/>",
        "<settings><1bad/></settings>",
        "<settings><server 1id=\"a\"/></settings>",
        "<settings><server id=\"a<b\"/></settings>",
        "<settings><password>ab]]>cd</password></settings>",
        "<settings/><!DOCTYPE settings>",
        "<!DOCTYPE settings><!DOCTYPE settings><settings/>",
        "<!DOCTYPE 123><settings/>",
        "<!DOCTYPE settings foo bar><settings/>",
        "<!DOCTYPE settings SYSTEM><settings/>",
        "<settings><!DOCTYPE settings></settings>",
        "<settings><password>a&b</password></settings>",
        "<settings><server id=\"a&b\"/></settings>",
        "<settings><server id=\"a\" id=\"b\"/></settings>",
        "<?xml version=\"1.0\" standalone=\"maybe\"?><settings/>",
        "<?xml version=\"1.0\" bogus=\"1\"?><settings/>",
        "<?xml version=\"1.0\" encoding=\"UTF-8\" extra=\"x\"?><settings/>",
        "<?xml version=\"1.0\" standalone=\"yes\" encoding=\"UTF-8\"?><settings/>",
        "<?xml version=\"1.0\" encoding=\"123bad\"?><settings/>",
        "<settings><a b=\"1\"c=\"2\"/></settings>",
        "<settings><password>bad\u{0}char</password></settings>",
        "<settings><password>&#1;</password></settings>",
        "<settings><server id=\"&#1;\"/></settings>",
    ] {
        fs::write(&path, xml)?;
        let err = BuildSettings::read(tmp.path(), None, Some(&path)).unwrap_err();
        assert!(err.to_string().contains("custom.xml"), "xml={xml}: {err}");
    }
    for valid in [
        "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- ok -->\n<!DOCTYPE settings>\n<settings xmlns=\"http://maven.apache.org/SETTINGS/1.0.0\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"><localRepository>/repo</localRepository><servers><server id=\"a&lt;b\"/></servers></settings>\n<!-- tail -->",
        "<?xml version='1.0' encoding='UTF-8' standalone='no'?><settings><servers><server id=\"a]]>b\"/></servers></settings>",
        "<!DOCTYPE settings SYSTEM \"settings.dtd\"><settings/>",
        "<settings><profiles><profile><id>p1</id></profile></profiles></settings>",
    ] {
        fs::write(&path, valid)?;
        BuildSettings::read(tmp.path(), None, Some(&path))?;
    }
    validate_xml(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><project><build><?m2e ignore?></build></project>",
        "project",
    )?;
    fs::write(
        &path,
        "<settings><localRepository>/repo</localRepository></settings>",
    )?;
    fs::create_dir(tmp.path().join("conf"))?;
    fs::write(tmp.path().join("conf/settings.xml"), "<settings>")?;
    assert!(BuildSettings::read(tmp.path(), Some(tmp.path()), Some(&path)).is_err());
    Ok(())
}

#[test]
fn settings_snapshot_tracks_effective_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let user = tmp.path();
    let maven = user.join("maven");
    let global = maven.join("conf/settings.xml");
    let default = user.join(".m2/settings.xml");
    let selected = user.join("custom.xml");
    fs::create_dir_all(global.parent().unwrap())?;
    fs::create_dir_all(default.parent().unwrap())?;
    fs::write(&selected, "<settings/>")?;
    let read = |file: Option<&Path>| BuildSettings::read(user, Some(&maven), file);
    let (_, initial) = read(None)?;
    let (_, custom) = read(Some(&selected))?;
    fs::write(&default, "<settings/>")?;
    assert!(initial.verify().is_err());
    custom.verify()?;
    fs::write(&global, "<settings/>")?;
    assert!(custom.verify().is_err());
    assert!(read(Some(Path::new("custom.xml"))).is_err());
    assert!(read(Some(user)).is_err());
    assert_eq!(read(Some(&global))?.1.files.len(), 1);
    let (_, both) = read(Some(&selected))?;
    assert_ne!(both.key(), custom.key());
    fs::write(&global, "<settings> </settings>")?;
    assert!(both.verify().is_err());
    Ok(())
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
        resolve_local_repository(&user, Some(&maven), None),
        PathBuf::from(r"D:\maven\repo")
    );
}

#[test]
fn repository_preserves_xml_entities() {
    let xml = "<settings><localRepository>/tmp/A&amp;B&#47;C&#x26;D<![CDATA[&E]]></localRepository></settings>";
    assert_eq!(
        parse_local_repository(xml, Path::new("/home")).unwrap(),
        Some(PathBuf::from("/tmp/A&B/C&D&E"))
    );
}

#[test]
fn discovers_idea_user_settings_with_run_config_precedence() {
    let tmp = tempfile::tempdir().unwrap();
    let root = canonicalize_clean(tmp.path()).unwrap();
    let conf_dir = root.join("maven/conf");
    let proj = root.join("work/proj");
    let web = proj.join("apps/bidder");
    let other_web = proj.join("apps/frame");
    fs::create_dir_all(&conf_dir).unwrap();
    fs::create_dir_all(proj.join(".idea/runConfigurations")).unwrap();
    fs::create_dir_all(&web).unwrap();
    fs::create_dir_all(&other_web).unwrap();

    let proj_settings = conf_dir.join("settings_proj.xml");
    let run_settings = conf_dir.join("settings_run.xml");
    fs::write(&proj_settings, "<settings/>").unwrap();
    fs::write(&run_settings, "<settings/>").unwrap();

    // 1. 项目级 MavenImportPreferences
    fs::write(
        proj.join(".idea/workspace.xml"),
        r#"<project version="4">
  <component name="MavenImportPreferences">
    <option name="generalSettings">
      <MavenGeneralSettings>
        <option name="userSettingsFile" value="$PROJECT_DIR$/../../maven/conf/settings_proj.xml" />
      </MavenGeneralSettings>
    </option>
  </component>
</project>"#,
    )
    .unwrap();
    assert_eq!(
        discover_idea_maven_settings(&web, Some(&proj)),
        Some(proj_settings.clone())
    );

    // 2. 运行配置级 userSettingsFile 优先于项目级，且仅作用于匹配模块
    fs::write(
        proj.join(".idea/runConfigurations/bidder.xml"),
        r#"<component name="ProjectRunConfigurationManager">
  <configuration name="bidder" type="MavenRunConfiguration">
    <MavenSettings>
      <option name="myGeneralSettings">
        <MavenGeneralSettings>
          <option name="userSettingsFile" value="$PROJECT_DIR$/../../maven/conf/settings_run.xml" />
        </MavenGeneralSettings>
      </option>
      <option name="myRunnerParameters">
        <MavenRunnerParameters>
          <option name="goals"><list><option value="tomcat7:run" /></list></option>
          <option name="workingDirPath" value="$PROJECT_DIR$/apps/bidder" />
        </MavenRunnerParameters>
      </option>
    </MavenSettings>
  </configuration>
</component>"#,
    )
    .unwrap();
    assert_eq!(
        discover_idea_maven_settings(&web, Some(&proj)),
        Some(run_settings.clone())
    );
    assert_eq!(
        discover_idea_maven_settings(&other_web, Some(&proj)),
        Some(proj_settings.clone())
    );

    // 3. scope_root 拦截外层 .idea
    assert_eq!(discover_idea_maven_settings(&web, Some(&web)), None);

    // 4. 缺失文件安全忽略，不返回无效路径
    fs::remove_file(&run_settings).unwrap();
    assert_eq!(
        discover_idea_maven_settings(&web, Some(&proj)),
        Some(proj_settings.clone())
    );

    // 5. 6 层深层嵌套目录（与 reactor 对齐）以及非规范符号链接 scope_root 均可正确识别
    let deep_web = proj.join("a/b/c/d/e/deep-web");
    fs::create_dir_all(&deep_web).unwrap();
    assert_eq!(
        discover_idea_maven_settings(&deep_web, Some(&proj)),
        Some(proj_settings.clone())
    );
    #[cfg(unix)]
    {
        let alias = root.join("proj-link");
        std::os::unix::fs::symlink(&proj, &alias).unwrap();
        assert_eq!(
            discover_idea_maven_settings(&deep_web, Some(&alias)),
            Some(proj_settings)
        );
    }

    // 6. 路径自身含合法 '$' 字符不被误杀，未展开的 $UNKNOWN_MACRO$ 仍被拒绝
    let dollar_proj = root.join("team$1/proj");
    let dollar_web = dollar_proj.join("web");
    let dollar_settings = dollar_proj.join("settings$v1.xml");
    fs::create_dir_all(dollar_proj.join(".idea")).unwrap();
    fs::create_dir_all(&dollar_web).unwrap();
    fs::write(&dollar_settings, "<settings/>").unwrap();
    fs::write(
        dollar_proj.join(".idea/workspace.xml"),
        r#"<project><component name="MavenImportPreferences"><option name="generalSettings"><MavenGeneralSettings>
            <option name="userSettingsFile" value="$PROJECT_DIR$/settings$v1.xml" />
        </MavenGeneralSettings></option></component></project>"#,
    )
    .unwrap();
    assert_eq!(
        discover_idea_maven_settings(&dollar_web, Some(&dollar_proj)),
        Some(dollar_settings)
    );
    assert_eq!(
        expand_idea_path(
            "$UNKNOWN_MACRO$/settings.xml",
            &dollar_proj,
            Some(root.as_path())
        ),
        None
    );
}

#[test]
fn shared_idea_xml_is_parsed_once_per_request() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let runs = root.join(".idea/runConfigurations");
    fs::create_dir_all(&runs)?;
    fs::create_dir(root.join(".run"))?;
    for name in ["default", "a", "b"] {
        fs::write(root.join(format!("{name}.xml")), "<settings/>")?;
    }
    fs::write(
        root.join(".idea/workspace.xml"),
        r#"<component name="MavenImportPreferences"><option name="userSettingsFile" value="$PROJECT_DIR$/default.xml"/></component>"#,
    )?;
    fs::write(runs.join("broken.xml"), "<invalid>")?;
    fs::write(runs.join("run.xml"), run_xml("a", "a"))?;
    fs::write(root.join(".run/run.xml"), run_xml("b", "b"))?;
    let mut lookup = IdeaSettingsLookup::default();
    IDEA_PARSES.set(0);
    for i in 0..100 {
        let name = match i {
            0 => "a".to_owned(),
            1 => "b".to_owned(),
            _ => format!("web{i}"),
        };
        let module = root.join(&name);
        fs::create_dir(&module)?;
        let expected = if i < 2 { &name } else { "default" };
        assert_eq!(
            lookup.discover(&module, Some(&root)),
            Some(root.join(format!("{expected}.xml")))
        );
    }
    let a = root.join("a");
    assert_eq!(lookup.discover(&a, Some(&a)), None);
    assert_eq!(IDEA_PARSES.get(), 4);
    fs::write(runs.join("broken.xml"), run_xml("b", "a"))?;
    assert_eq!(
        lookup.discover(&root.join("b"), Some(&root)),
        Some(root.join("b.xml"))
    );
    assert_eq!(IDEA_PARSES.get(), 4);
    assert_eq!(
        discover_idea_maven_settings(&root.join("b"), Some(&root)),
        Some(root.join("a.xml"))
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn shared_idea_symlink_expands_macros_per_project() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let file = root.join("shared.xml");
    fs::write(&file, run_xml("web", "settings"))?;
    let mut lookup = IdeaSettingsLookup::default();
    IDEA_PARSES.set(0);
    for name in ["first", "second"] {
        let project = root.join(name);
        fs::create_dir_all(project.join(".idea"))?;
        fs::create_dir(project.join("web"))?;
        std::os::unix::fs::symlink(&file, project.join(".idea/workspace.xml"))?;
        let settings = project.join("settings.xml");
        fs::write(&settings, "<settings/>")?;
        assert_eq!(
            lookup.discover(&project.join("web"), Some(&project)),
            Some(settings)
        );
    }
    assert_eq!(IDEA_PARSES.get(), 1);
    Ok(())
}

#[cfg(test)]
fn run_xml(module: &str, settings: &str) -> String {
    format!(
        r#"<configuration type="MavenRunConfiguration">
        <option name="workingDirPath" value="$PROJECT_DIR$/{module}"/>
        <option name="goals"><list><option value="tomcat7:run"/></list></option>
        <option name="userSettingsFile" value="$PROJECT_DIR$/{settings}.xml"/>
    </configuration>"#
    )
}

#[test]
fn scan_reuses_idea_xml_and_rechecks_inputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let web = root.join("web");
    fs::create_dir(&web)?;
    fs::create_dir(root.join(".run"))?;
    fs::write(web.join("pom.xml"), "<project/>")?;
    let file = root.join(".run/web.xml");
    fs::write(&file, run_xml("web", "a"))?;
    for name in ["a", "b"] {
        fs::write(root.join(format!("{name}.xml")), "<settings/>")?;
    }
    IDEA_PARSES.set(0);
    assert!(crate::scan(&root)?.contains(&web));
    let lookup = || discover_idea_maven_settings(&web, Some(&root));
    assert_eq!(lookup(), Some(root.join("a.xml")));
    assert_eq!(IDEA_PARSES.get(), 1);
    fs::write(&file, run_xml("web", "b"))?;
    assert_eq!(lookup(), Some(root.join("b.xml")));
    fs::remove_file(root.join("b.xml"))?;
    assert_eq!(lookup(), None);
    assert_eq!(IDEA_PARSES.get(), 2);
    Ok(())
}

#[test]
fn deep_idea_settings_respect_project_scope() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let project = root.join("project");
    let relative = "a/b/c/d/e/f/web";
    let web = project.join(relative);
    fs::create_dir_all(&web)?;
    fs::create_dir(project.join(".run"))?;
    fs::write(web.join("pom.xml"), "<project/>")?;
    fs::write(project.join("custom.xml"), "<settings/>")?;
    fs::write(project.join(".run/web.xml"), run_xml(relative, "custom"))?;
    assert!(crate::scan(&root)?.contains(&web));
    let scope = crate::project_scope_under(&root, &web);
    assert_eq!(
        discover_idea_maven_settings(&web, scope.as_deref()),
        Some(project.join("custom.xml"))
    );
    assert_eq!(
        discover_idea_maven_settings(&web, Some(&project.join("a"))),
        None
    );
    assert_eq!(discover_idea_maven_settings(&web, None), None);
    Ok(())
}

#[test]
fn idea_candidates_scale_linearly() -> Result<()> {
    let mut counts = Vec::new();
    for (n, split) in [(100, false), (200, false), (100, true)] {
        let tmp = tempfile::tempdir()?;
        let root = canonicalize_clean(tmp.path())?;
        fs::create_dir(root.join(".idea"))?;
        fs::create_dir(root.join(".run"))?;
        let mut xml = String::from("<project>");
        for i in 0..n {
            let name = format!("web{i:03}");
            fs::create_dir(root.join(&name))?;
            fs::write(root.join(format!("{name}.xml")), "<settings/>")?;
            let run = run_xml(&name, &name);
            if split {
                fs::write(root.join(format!(".run/{name}.xml")), run)?;
            } else {
                xml.push_str(&run);
            }
        }
        if !split {
            fs::write(root.join(".idea/workspace.xml"), xml + "</project>")?;
        }
        let mut lookup = IdeaSettingsLookup::default();
        IDEA_CANDIDATES.set(0);
        IDEA_PARSES.set(0);
        for i in 0..n {
            let name = format!("web{i:03}");
            assert_eq!(
                lookup.discover(&root.join(&name), Some(&root)),
                Some(root.join(format!("{name}.xml")))
            );
            if i == 0 {
                assert_eq!(IDEA_CANDIDATES.get(), 1);
            }
        }
        for i in (0..n).rev() {
            let name = format!("web{i:03}");
            assert_eq!(
                lookup.discover(&root.join(&name), Some(&root)),
                Some(root.join(format!("{name}.xml")))
            );
        }
        assert_eq!(IDEA_PARSES.get(), if split { n } else { 1 });
        counts.push(IDEA_CANDIDATES.get());
    }
    assert_eq!(counts, [100, 200, 100]);
    Ok(())
}

#[test]
fn indexed_idea_candidates_preserve_fallback_order() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = canonicalize_clean(tmp.path())?;
    let web = root.join("web");
    let runs = root.join(".idea/runConfigurations");
    fs::create_dir_all(&runs)?;
    fs::create_dir(root.join(".run"))?;
    fs::create_dir(&web)?;
    fs::create_dir(root.join("other"))?;
    for name in ["first", "second", "third", "last"] {
        fs::write(root.join(format!("{name}.xml")), "<settings/>")?;
    }
    fs::write(
        root.join(".idea/workspace.xml"),
        format!(
            "<project>{}{}</project>",
            run_xml("web", "missing"),
            run_xml("web", "first")
        ),
    )?;
    fs::write(runs.join("b.xml"), run_xml("web", "third"))?;
    fs::write(runs.join("a.xml"), run_xml("web", "second"))?;
    fs::write(root.join(".run/run.xml"), run_xml("web", "last"))?;
    let mut lookup = IdeaSettingsLookup::default();
    let mut invalid = None;
    assert_eq!(
        lookup.lookup(&root.join("other"), Some(&root), &mut invalid),
        None
    );
    assert!(invalid.is_none());
    for name in ["first", "second", "third", "last"] {
        let path = root.join(format!("{name}.xml"));
        let mut invalid = None;
        assert_eq!(
            lookup.lookup(&web, Some(&root), &mut invalid),
            Some(path.clone())
        );
        assert_eq!(invalid.as_deref(), Some("$PROJECT_DIR$/missing.xml"));
        fs::remove_file(path)?;
    }
    Ok(())
}
