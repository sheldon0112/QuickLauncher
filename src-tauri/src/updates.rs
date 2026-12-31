use crate::{Jobs, Result, error, process};
use semver::Version;
use serde::Deserialize;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_updater::UpdaterExt;

const RELEASES: &str = "https://github.com/sheldon0112/QuickLauncher/releases/download";
static INSTALLING: AtomicBool = AtomicBool::new(false);

#[cfg(not(windows))]
pub fn installing() -> bool {
    INSTALLING.load(Ordering::Acquire)
}

#[cfg(any(windows, test))]
fn is_dev_build_path(exe: &std::path::Path) -> bool {
    let text = exe
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\");
    text.contains(r"\target\") && (text.contains(r"\debug\") || text.contains(r"\release\"))
}

#[cfg(any(target_os = "macos", test))]
fn is_valid_macos_install_path(exe: &std::path::Path) -> bool {
    let text = exe.to_string_lossy().replace('\\', "/");
    text.ends_with("QuickLauncher.app/Contents/MacOS/quicklauncher-desktop")
        && !text.starts_with("/Volumes/")
        && !text.contains("/AppTranslocation/")
        && !(text.contains("/target/")
            && (text.contains("/release/bundle/") || text.contains("/debug/")))
}

fn ensure_installed_binary() -> Result<()> {
    let exe = std::env::current_exe().map_err(error)?;
    #[cfg(target_os = "macos")]
    {
        if !is_valid_macos_install_path(&exe) {
            return Err(
                "请从已安装的 QuickLauncher.app 更新（勿直接在 DMG、临时目录或构建产物中运行）"
                    .into(),
            );
        }
    }
    #[cfg(windows)]
    {
        if is_dev_build_path(&exe) {
            return Err("请从已安装的 QuickLauncher 更新".into());
        }
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = exe;
        return Err("当前平台暂不支持应用内更新".into());
    }
    Ok(())
}

fn expected_asset(version: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let _ = version;
        "QuickLauncher.app.tar.gz".into()
    }
    #[cfg(windows)]
    {
        format!("QuickLauncher_{version}_x64-setup.exe")
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        format!("QuickLauncher_{version}")
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn newer(current: &Version, tag: &str) -> Result<Option<String>> {
    let v = Version::parse(tag.strip_prefix('v').ok_or("版本标签缺少 v")?).map_err(error)?;
    Ok((v.pre.is_empty() && v.cmp_precedence(current).is_gt()).then(|| v.to_string()))
}

async fn latest(current: &Version) -> Result<Option<String>> {
    let release: Release = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("QuickLauncher")
        .build()
        .map_err(error)?
        .get("https://api.github.com/repos/sheldon0112/QuickLauncher/releases/latest")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(error)?
        .json()
        .await
        .map_err(error)?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    newer(current, &release.tag_name)
}

fn main_only(window: &WebviewWindow) -> Result<()> {
    if window.label() != "main" {
        return Err("请在主窗口更新".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn check_update(window: WebviewWindow) -> Result<(String, Option<String>)> {
    main_only(&window)?;
    let current = &window.package_info().version;
    Ok((current.to_string(), latest(current).await?))
}

#[tauri::command]
pub async fn install_update(window: WebviewWindow, app: AppHandle, version: String) -> Result<()> {
    main_only(&window)?;
    ensure_installed_binary()?;
    process::ensure_idle(&app.state::<Jobs>())?;
    if latest(&app.package_info().version).await?.as_ref() != Some(&version) {
        return Err("发布版本已变化，请重新检查".into());
    }
    let base = format!("{RELEASES}/v{version}");
    let update = app
        .updater_builder()
        .endpoints(vec![format!("{base}/latest.json").parse().map_err(error)?])
        .map_err(error)?
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(error)?
        .check()
        .await
        .map_err(error)?
        .ok_or("没有适用的更新")?;
    if update.version != version
        || update.download_url.as_str() != format!("{base}/{}", expected_asset(&version))
    {
        return Err("更新清单与发布版本不符".into());
    }
    let bytes = update.download(|_, _| {}, || {}).await.map_err(error)?;
    tauri::async_runtime::spawn_blocking(move || {
        if INSTALLING.swap(true, Ordering::AcqRel) {
            return Err("正在安装".into());
        }
        let result = process::install_if_idle(&app.state::<Jobs>(), || {
            update.install(bytes).map_err(error)
        });
        INSTALLING.store(false, Ordering::Release);
        result?;
        #[cfg(not(windows))]
        app.request_restart();
        Ok(())
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_upgrades_only() {
        let current = Version::new(0, 2, 0);
        for tag in ["v0.1.0", "v0.2.0", "v0.2.0+build", "v1.0.0-beta.1"] {
            assert_eq!(newer(&current, tag).unwrap(), None);
        }
        assert_eq!(
            newer(&current, "v0.10.0").unwrap().as_deref(),
            Some("0.10.0")
        );
        assert!(newer(&current, "v../test").is_err());
    }
    #[test]
    fn platform_asset_name_and_dev_guard() {
        #[cfg(target_os = "macos")]
        assert_eq!(expected_asset("0.2.1"), "QuickLauncher.app.tar.gz");
        #[cfg(windows)]
        assert_eq!(expected_asset("0.2.1"), "QuickLauncher_0.2.1_x64-setup.exe");
        assert!(is_dev_build_path(std::path::Path::new(
            r"C:\repo\src-tauri\target\debug\quicklauncher-desktop.exe"
        )));
        assert!(is_dev_build_path(std::path::Path::new(
            r"C:\repo\src-tauri\target\x86_64-pc-windows-msvc\release\quicklauncher-desktop.exe"
        )));
        assert!(!is_dev_build_path(std::path::Path::new(
            r"C:\Users\alice\AppData\Local\QuickLauncher\QuickLauncher.exe"
        )));
        assert!(is_valid_macos_install_path(std::path::Path::new(
            "/Applications/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop"
        )));
        assert!(!is_valid_macos_install_path(std::path::Path::new(
            "/Volumes/QuickLauncher/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop"
        )));
        assert!(!is_valid_macos_install_path(std::path::Path::new(
            "/private/var/folders/xx/AppTranslocation/abc/d/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop"
        )));
        assert!(!is_valid_macos_install_path(std::path::Path::new(
            "/work/src-tauri/target/release/bundle/macos/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop"
        )));
        assert!(!is_valid_macos_install_path(std::path::Path::new(
            "/work/src-tauri/target/aarch64-apple-darwin/release/bundle/macos/QuickLauncher.app/Contents/MacOS/quicklauncher-desktop"
        )));
    }
    #[test]
    #[ignore = "需要访问 GitHub"]
    fn github_release() {
        tauri::async_runtime::block_on(latest(&Version::new(0, 0, 0)))
            .unwrap()
            .unwrap();
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "先执行 npm run app:update 生成签名包"]
fn signed_bundle_install() {
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    use tauri::test::{mock_builder, mock_context, noop_assets};
    let dir = std::path::Path::new("target/release/bundle/macos");
    let manifest = fs::read_to_string(dir.join("latest.json")).unwrap();
    let mut archive = fs::read(dir.join("QuickLauncher.app.tar.gz")).unwrap();
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let mut context = mock_context(noop_assets());
    context
        .config_mut()
        .plugins
        .0
        .insert("updater".into(), config["plugins"]["updater"].clone());
    let app = mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(context)
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let exe = root
        .path()
        .join("QuickLauncher.app/Contents/MacOS/quicklauncher-desktop");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, b"old").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest.json", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let _ = conn.read(&mut [0; 4096]).unwrap();
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            manifest.len(),
            manifest
        )
        .unwrap();
    });
    let updater = app
        .updater_builder()
        .executable_path(&exe)
        .no_proxy()
        .endpoints(vec![url.parse().unwrap()])
        .unwrap()
        .build()
        .unwrap();
    let mut update = tauri::async_runtime::block_on(updater.check())
        .unwrap()
        .unwrap();
    assert_eq!(update.version, config["version"]);
    assert_eq!(
        update.download_url.as_str(),
        format!("{RELEASES}/v{}/QuickLauncher.app.tar.gz", update.version)
    );
    let version = std::mem::replace(&mut update.version, "99.0.0".into());
    assert!(update.verify(&archive).is_err());
    update.version = version;
    archive[0] ^= 1;
    assert!(update.install(&archive).is_err());
    assert_eq!(fs::read(&exe).unwrap(), b"old");
    archive[0] ^= 1;
    update.install(archive).unwrap();
    assert_eq!(
        fs::read(&exe).unwrap(),
        fs::read(dir.join("QuickLauncher.app/Contents/MacOS/quicklauncher-desktop")).unwrap()
    );
}
