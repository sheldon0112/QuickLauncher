use crate::{Result, error};
use std::path::{Path, PathBuf};

pub fn decode_output_line(bytes: &[u8]) -> String {
    let mut text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            #[cfg(windows)]
            {
                decode_windows_ansi(bytes)
                    .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
            }
            #[cfg(not(windows))]
            {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    };
    // 在诊断和归档前统一去掉 SGR 样式，保留普通文本及其他转义序列。
    if text.contains("\x1b[") {
        let mut parts = text.split("\x1b[");
        let mut plain = String::with_capacity(text.len());
        plain.push_str(parts.next().unwrap());
        for part in parts {
            let suffix = part.trim_start_matches(|c| matches!(c, '0'..='9' | ';' | ':'));
            if let Some(rest) = suffix.strip_prefix('m') {
                plain.push_str(rest);
            } else {
                plain.push_str("\x1b[");
                plain.push_str(part);
            }
        }
        text = plain;
    }
    text.truncate(text.trim_end_matches('\r').len());
    text
}

#[cfg(windows)]
fn decode_windows_ansi(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};
    if bytes.is_empty() {
        return Some(String::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let wide_len =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written =
        unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len, wide.as_mut_ptr(), wide_len) };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
}

pub fn resolve_idea_path(input: &Path) -> Result<PathBuf> {
    if !input.is_absolute() {
        return Err("IntelliJ IDEA 路径必须为绝对路径".into());
    }
    #[cfg(target_os = "macos")]
    {
        let canonical = quicklauncher::canonicalize_clean(input)
            .map_err(|_| "IntelliJ IDEA 路径不存在或不可访问")?;
        let is_app = canonical.is_dir()
            && canonical
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
        if is_app || quicklauncher::toolchain::executable(&canonical) {
            return Ok(canonical);
        }
        Err("请选择 IntelliJ IDEA.app 或可执行文件".into())
    }
    #[cfg(windows)]
    {
        let canonical = quicklauncher::canonicalize_clean(input)
            .map_err(|_| "IntelliJ IDEA 路径不存在或不可访问")?;
        if canonical.is_file() {
            return Ok(canonical);
        }
        if canonical.is_dir() {
            for rel in [r"bin\idea64.exe", "idea64.exe"] {
                let candidate = canonical.join(rel);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        Err("未找到有效的 IntelliJ IDEA 程序（请选择 idea64.exe 或安装目录）".into())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let canonical = quicklauncher::canonicalize_clean(input)
            .map_err(|_| "IntelliJ IDEA 路径不存在或不可访问")?;
        if quicklauncher::toolchain::executable(&canonical) {
            return Ok(canonical);
        }
        Err("请选择有效的 IntelliJ IDEA 可执行文件".into())
    }
}

#[cfg(windows)]
fn windows_explorer_exe() -> PathBuf {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(root).join("explorer.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("explorer.exe")
}

pub fn open_folder(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let ok = std::process::Command::new("/usr/bin/open")
            .arg(path)
            .status()
            .map_err(error)?
            .success();
        if ok {
            Ok(())
        } else {
            Err("打开失败".into())
        }
    }
    #[cfg(windows)]
    {
        std::process::Command::new(windows_explorer_exe())
            .arg(path)
            .spawn()
            .map_err(error)?;
        Ok(())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let ok = std::process::Command::new("xdg-open")
            .arg(path)
            .status()
            .map_err(error)?
            .success();
        if ok {
            Ok(())
        } else {
            Err("打开失败".into())
        }
    }
}

pub fn reveal_path(target: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let ok = std::process::Command::new("/usr/bin/open")
            .arg("-R")
            .arg(target)
            .status()
            .map_err(error)?
            .success();
        if ok {
            Ok(())
        } else {
            Err("无法在 Finder 中定位".into())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let canonical =
            quicklauncher::canonicalize_clean(target).unwrap_or_else(|_| target.to_path_buf());
        if canonical.parent().is_none() {
            return open_folder(&canonical);
        }
        let raw_text = canonical.to_string_lossy().replace('/', "\\");
        let text = if raw_text.len() > 3 {
            raw_text.trim_end_matches('\\')
        } else {
            raw_text.as_str()
        };
        if text.contains('"') {
            return Err("路径包含非法字符，无法定位".into());
        }
        std::process::Command::new(windows_explorer_exe())
            .raw_arg(format!("/select,\"{text}\""))
            .spawn()
            .map_err(error)?;
        Ok(())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let dir = if target.is_dir() {
            target
        } else {
            target.parent().unwrap_or(target)
        };
        open_folder(dir)
    }
}

/// 严格校验并归一化本机 Tomcat HTTP 地址，拦截 `@` userinfo 混淆、非数字端口与控制字符。
pub(crate) fn normalize_localhost_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://localhost:")?;
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let port: u16 = rest[..digits].parse().ok()?;
    if port == 0 {
        return None;
    }
    let tail = &rest[digits..];
    if tail.is_empty() {
        return Some(format!("http://localhost:{port}/"));
    }
    if !tail.starts_with('/') || tail.starts_with("//") {
        return None;
    }
    if tail.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '@' | '\\' | '"' | '<' | '>' | '`' | '|' | '^' | '{' | '}'
            )
    }) {
        return None;
    }
    let clean = tail.trim_end_matches('/');
    if clean.is_empty() {
        Some(format!("http://localhost:{port}/"))
    } else {
        Some(format!("http://localhost:{port}{clean}/"))
    }
}

/// 从不可信日志行 `Running war on http://localhost:` 之后的片段安全提取本机 URL。
pub(crate) fn extract_localhost_url(after_prefix: &str) -> Option<String> {
    let token: String = after_prefix
        .chars()
        .take_while(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    normalize_localhost_url(&format!("http://localhost:{token}"))
}

pub fn open_url(url: &str) -> Result<()> {
    let valid = normalize_localhost_url(url).ok_or("仅支持打开本机 Tomcat 地址")?;
    let url = valid.as_str();
    #[cfg(target_os = "macos")]
    {
        let ok = std::process::Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .map_err(error)?
            .success();
        if ok {
            Ok(())
        } else {
            Err("打开失败".into())
        }
    }
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        const SW_SHOWNORMAL: i32 = 1;
        let verb: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
        let ret = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (ret as isize) > 32 {
            Ok(())
        } else {
            Err("打开浏览器失败".into())
        }
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let ok = std::process::Command::new("xdg-open")
            .arg(url)
            .status()
            .map_err(error)?
            .success();
        if ok {
            Ok(())
        } else {
            Err("打开失败".into())
        }
    }
}

pub fn open_idea(project_dir: &Path, configured: Option<&Path>) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if let Some(custom) = configured {
            let resolved = resolve_idea_path(custom)?;
            if resolved.is_dir() {
                let ok = std::process::Command::new("/usr/bin/open")
                    .arg("-a")
                    .arg(resolved)
                    .arg(project_dir)
                    .status()
                    .map_err(error)?
                    .success();
                if !ok {
                    return Err("打开 IntelliJ IDEA 失败".into());
                }
            } else {
                // 直接配置可执行文件时异步拉起，避免阻塞 IPC 线程直至 IDE 关闭。
                std::process::Command::new(resolved)
                    .arg(project_dir)
                    .spawn()
                    .map_err(error)?;
            }
        } else {
            let ok = std::process::Command::new("/usr/bin/open")
                .args(["-a", "IntelliJ IDEA"])
                .arg(project_dir)
                .status()
                .map_err(error)?
                .success();
            if !ok {
                return Err("打开 IntelliJ IDEA 失败".into());
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let exe = match configured {
            Some(custom) => resolve_idea_path(custom)?,
            None => find_windows_idea()
                .ok_or("未找到 IntelliJ IDEA，请在「扫描管理 → 扫描设置」中配置 IDEA 路径")?,
        };
        std::process::Command::new(exe)
            .arg(project_dir)
            .spawn()
            .map_err(error)?;
        Ok(())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let exe = match configured {
            Some(custom) => resolve_idea_path(custom)?,
            None => PathBuf::from("idea"),
        };
        std::process::Command::new(exe)
            .arg(project_dir)
            .spawn()
            .map_err(error)?;
        Ok(())
    }
}

#[cfg(windows)]
fn find_windows_idea() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("idea64.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut bases = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        bases.push(PathBuf::from(local).join("Programs"));
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(key) {
            bases.push(PathBuf::from(pf).join("JetBrains"));
        }
    }
    for base in bases {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("intellij idea")
            {
                continue;
            }
            let exe = entry.path().join("bin").join("idea64.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn copy_bytes_with_command(
    cmd: &mut std::process::Command,
    bytes: &[u8],
) -> Result<bool> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = cmd
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(error)?;
    let written = child.stdin.take().unwrap().write_all(bytes);
    let status = child.wait().map_err(error)?;
    written.map_err(error)?;
    Ok(status.success())
}

#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn copy_with_command(cmd: &mut std::process::Command, path: &Path) -> Result<bool> {
    copy_bytes_with_command(cmd, path.as_os_str().as_encoded_bytes())
}

#[cfg(windows)]
fn copy_wide_to_clipboard(wide: &[u16]) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    const CF_UNICODETEXT: u32 = 13;
    let bytes = std::mem::size_of_val(wide);
    unsafe {
        let mut opened = false;
        for attempt in 0..5u8 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            if attempt < 4 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        if !opened {
            return Err("无法打开剪贴板".into());
        }
        let result = (|| -> Result<()> {
            if EmptyClipboard() == 0 {
                return Err("清空剪贴板失败".into());
            }
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem.is_null() {
                return Err("分配剪贴板内存失败".into());
            }
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                GlobalFree(hmem);
                return Err("锁定剪贴板内存失败".into());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
                return Err("写入剪贴板失败".into());
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

pub fn copy_to_clipboard(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if copy_with_command(&mut std::process::Command::new("/usr/bin/pbcopy"), path)? {
            Ok(())
        } else {
            Err("复制路径失败".into())
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        copy_wide_to_clipboard(&wide)
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = path;
        Err("当前平台暂不支持复制路径".into())
    }
}

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if copy_bytes_with_command(
            &mut std::process::Command::new("/usr/bin/pbcopy"),
            text.as_bytes(),
        )? {
            Ok(())
        } else {
            Err("复制到剪贴板失败".into())
        }
    }
    #[cfg(windows)]
    {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        copy_wide_to_clipboard(&wide)
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = text;
        Err("当前平台暂不支持复制到剪贴板".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_output_line_strips_ansi_styles_only() {
        assert_eq!(
            decode_output_line(b"[\x1b[1;31mERROR\x1b[m] \x1b[0mBUILD FAILURE\r"),
            "[ERROR] BUILD FAILURE"
        );
        assert_eq!(
            decode_output_line(
                "\x1b[38;5;196m中文\x1b[0m [31m \x1b[38:2::1:2:3m日志\x1b[m".as_bytes()
            ),
            "中文 [31m 日志"
        );
        assert_eq!(decode_output_line(b"\x1b[0m"), "");
        assert_eq!(
            decode_output_line(b"\x1b[broken message"),
            "\x1b[broken message"
        );
    }

    #[test]
    fn decode_output_line_handles_utf8_and_crlf() {
        assert_eq!(decode_output_line(b"hello\r"), "hello");
        assert_eq!(decode_output_line("中文日志\r".as_bytes()), "中文日志");
        assert_eq!(decode_output_line(b"plain"), "plain");
    }

    #[test]
    fn open_url_rejects_non_localhost() {
        assert!(open_url("https://example.com").is_err());
        assert!(open_url("http://127.0.0.1:8080").is_err());
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("http://localhost:8080@evil.example/login").is_err());
        assert!(open_url("http://localhost:8080.evil.example/").is_err());
        assert!(open_url("http://localhost:0/").is_err());
        assert!(open_url("http://localhost:99999/").is_err());
        assert!(open_url("http://localhost:8080//evil.example/").is_err());
        assert_eq!(
            normalize_localhost_url("http://localhost:8080/demo").as_deref(),
            Some("http://localhost:8080/demo/")
        );
        assert_eq!(
            extract_localhost_url("8080/epoint-web\x1b[0m").as_deref(),
            Some("http://localhost:8080/epoint-web/")
        );
        assert_eq!(extract_localhost_url("8080@evil.example/login"), None);
    }

    #[test]
    fn resolve_idea_path_rejects_invalid_inputs() {
        assert!(resolve_idea_path(Path::new("relative/idea")).is_err());
        let tmp = tempfile::tempdir().unwrap();
        let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
        assert!(resolve_idea_path(&dir.join("missing")).is_err());
        assert!(resolve_idea_path(&dir).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn copy_text_writes_multiline_utf8() {
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("copied.log");
        let payload = "第一行初始日志\nWARN 中间警告\nERROR 异常堆栈：中文";
        let mut sink = Command::new("/usr/bin/tee");
        sink.arg(&out).stdout(Stdio::null());
        assert!(copy_bytes_with_command(&mut sink, payload.as_bytes()).unwrap());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), payload);
        assert!(
            !copy_bytes_with_command(&mut Command::new("/usr/bin/false"), payload.as_bytes())
                .unwrap_or(false)
        );
    }
}
