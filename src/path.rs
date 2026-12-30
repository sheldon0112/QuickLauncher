use crate::Result;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 使用唯一临时文件并原子替换目标文件；Windows 下遇到杀毒软件或并发读取导致的短暂共享冲突时自动重试。
pub fn atomic_write(file: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("quicklauncher");
    let tmp = file.with_file_name(format!(".{name}.{pid}.{seq}.tmp"));
    if let Err(e) = fs::write(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let rename_result = rename_with_retry(&tmp, file);
    if rename_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    rename_result
}

#[cfg(any(windows, test))]
fn is_retryable_rename_error(e: &io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    e.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            e.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        )
}

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..5u8 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if attempt < 4 && is_retryable_rename_error(&e) => {
                    std::thread::sleep(std::time::Duration::from_millis(20 * (attempt as u64 + 1)));
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

pub fn user_home() -> Result<PathBuf> {
    #[cfg(windows)]
    let dir = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"));
    #[cfg(not(windows))]
    let dir = env::var_os("HOME");
    Ok(PathBuf::from(dir.ok_or("缺少用户主目录环境变量")?))
}

#[cfg(any(windows, test))]
fn strip_verbatim_str(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix(r"\\?\")?;
    let bytes = rest.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        Some(rest)
    } else {
        None
    }
}

pub fn canonicalize_clean(path: &Path) -> io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    #[cfg(windows)]
    {
        if let Some(s) = canonical.to_str()
            && let Some(stripped) = strip_verbatim_str(s)
        {
            return Ok(PathBuf::from(stripped));
        }
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_windows_drive_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_str(r"\\?\C:\work\demo\web"),
            Some(r"C:\work\demo\web")
        );
        assert_eq!(strip_verbatim_str(r"\\?\UNC\server\share"), None);
        assert_eq!(strip_verbatim_str(r"C:\work\demo"), None);
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_tmp() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("nested/config.json");
        atomic_write(&file, b"first").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"first");
        atomic_write(&file, b"second").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"second");
        let entries: Vec<_> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.json")]);
    }

    #[test]
    fn retryable_rename_errors_cover_windows_sharing_and_lock_violations() {
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(5)));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(32)));
        assert!(is_retryable_rename_error(&io::Error::from_raw_os_error(33)));
        assert!(!is_retryable_rename_error(&io::Error::from_raw_os_error(2)));
    }

    #[cfg(windows)]
    #[test]
    fn atomic_write_retries_real_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("locked.json");
        fs::write(&file, b"before").unwrap();
        // 仅允许共享读（不允许共享删除/重命名），真实触发 ERROR_SHARING_VIOLATION (32)
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&file)
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(45));
            drop(lock);
        });
        atomic_write(&file, b"after-lock").unwrap();
        releaser.join().unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after-lock");
    }
}
