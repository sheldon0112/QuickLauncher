use crate::Result;
use std::{
    env, io,
    path::{Path, PathBuf},
};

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
}
