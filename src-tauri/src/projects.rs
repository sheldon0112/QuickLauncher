use crate::{Result, error};
use quicklauncher::toolchain::Toolchain;
use std::collections::BTreeMap;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub async fn pick_folder(app: AppHandle, kind: Option<String>) -> Result<Option<PathBuf>> {
    app.dialog()
        .file()
        .set_title(match kind.as_deref() {
            Some("jdk") => "选择 JDK 目录或 Contents/Home",
            Some("maven") => "选择包含 bin/mvn 的 Maven 目录",
            _ => "选择包含 pom.xml 的 Maven 应用目录",
        })
        .blocking_pick_folder()
        .map(|p| p.into_path().map_err(error))
        .transpose()
}
fn file(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(error)?
        .join("projects.json"))
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Projects {
    added: BTreeSet<PathBuf>,
    hidden: BTreeSet<String>,
    #[serde(default)]
    tools: BTreeMap<String, Toolchain>,
}
pub fn group(id: &str) -> &str {
    if id.starts_with('/') {
        id
    } else {
        id.split('/').next().unwrap_or(id)
    }
}
impl Projects {
    fn set_tools(&mut self, key: &str, mut t: Toolchain) -> Result<()> {
        if let Some(jdk) = &mut t.jdk
            && jdk.join("Contents/Home/bin/javac").is_file()
        {
            *jdk = jdk.join("Contents/Home");
        }
        if t == Toolchain::default() {
            self.tools.remove(key);
        } else {
            t.command().map_err(error)?;
            self.tools.insert(key.into(), t);
        }
        Ok(())
    }

    fn load(file: &Path) -> Result<Self> {
        let bytes = match fs::read(file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(error(e)),
        };
        // 兼容旧版只保存手动目录数组的配置。
        if let Ok(added) = serde_json::from_slice(&bytes) {
            return Ok(Self {
                added,
                ..Default::default()
            });
        }
        serde_json::from_slice(&bytes).map_err(error)
    }
    fn write(&self, file: &Path) -> Result<()> {
        fs::create_dir_all(file.parent().unwrap()).map_err(error)?;
        let tmp = file.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(error)?).map_err(error)?;
        fs::rename(tmp, file).map_err(error)
    }
    fn remove(&mut self, root: &Path, key: &str) {
        self.tools.remove(key);
        self.added.retain(|path| group(&id(root, path)) != key);
        if !key.starts_with('/') {
            self.hidden.insert(key.into());
        }
    }
    fn merge(self, root: &Path, paths: &mut BTreeSet<PathBuf>) {
        paths.retain(|p| p.starts_with(root) && !self.hidden.contains(group(&id(root, p))));
        paths.extend(
            self.added.into_iter().filter(|p| {
                p.join("pom.xml").is_file() && p.canonicalize().as_ref().ok() == Some(p)
            }),
        );
    }
}
pub fn merge(app: &AppHandle, root: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    Projects::load(&file(app)?)?.merge(root, paths);
    Ok(())
}
pub fn id(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}
fn validate(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err("请输入绝对路径".into());
    }
    let path = path.canonicalize().map_err(|_| "目录不存在或不可访问")?;
    quicklauncher::validate_module(&path).map_err(error)?;
    Ok(path)
}
#[tauri::command]
pub fn add_project(
    app: AppHandle,
    jobs: tauri::State<'_, crate::Jobs>,
    path: PathBuf,
    previous: Option<String>,
    tools: Option<Toolchain>,
) -> Result<String> {
    let root = quicklauncher::root().map_err(error)?;
    let file = file(&app)?;
    let path = validate(&path)?;
    let key = id(&root, &path);
    let mut entries = jobs.lock().unwrap();
    let mut data = Projects::load(&file)?;
    if let Some(ref old) = previous {
        if !old.starts_with('/') || !entries.contains_key(old) {
            return Err("仅支持修改外部项目目录".into());
        }
        if &key != old && entries.keys().any(|k| group(k) == group(&key)) {
            return Err("目标项目已存在".into());
        }
        ensure_stopped(&mut entries, old)?;
        data.remove(&root, old);
    }
    if let Some(t) = tools {
        data.set_tools(group(&key), t)?;
    }
    data.hidden.remove(group(&key));
    data.added.insert(path);
    data.write(&file)?;
    if let Some(old) = previous.filter(|id| id != &key) {
        entries.remove(&old);
    }
    Ok(key)
}
fn ensure_stopped(
    entries: &mut std::collections::HashMap<String, crate::Job>,
    key: &str,
) -> Result<()> {
    for (id, j) in entries.iter_mut().filter(|(id, _)| group(id) == key) {
        j.refresh();
        if j.child.is_some() {
            return Err(format!("请先停止正在运行的应用：{id}"));
        }
    }
    Ok(())
}
#[tauri::command]
pub fn remove_project(
    app: AppHandle,
    jobs: tauri::State<'_, crate::Jobs>,
    key: String,
) -> Result<()> {
    let root = quicklauncher::root().map_err(error)?;
    let mut entries = jobs.lock().unwrap();
    if !entries.keys().any(|id| group(id) == key) {
        return Err("未找到该项目，请重新扫描".into());
    }
    ensure_stopped(&mut entries, &key)?;
    let file = file(&app)?;
    let mut data = Projects::load(&file)?;
    data.remove(&root, &key);
    data.write(&file)?;
    entries.retain(|id, _| group(id) != key);
    Ok(())
}
#[test]
fn removes_only_launcher_records() {
    let dir = std::env::temp_dir().join(format!("ql-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = dir.canonicalize().unwrap();
    let module = root.join("示例/web");
    let other = root.join("示例二/web");
    let file = root.join("projects.json");
    fs::create_dir_all(&module).unwrap();
    assert!(validate(&module).is_err());
    let pom = module.join("pom.xml");
    let contents = "<project><artifactId>web</artifactId><packaging>war</packaging></project>";
    fs::write(&pom, contents).unwrap();
    fs::write(&file, serde_json::to_vec(&[&module]).unwrap()).unwrap();
    let mut data = Projects::load(&file).unwrap();
    assert!(!data.added.insert(validate(&module).unwrap()));
    data.remove(&root, "示例");
    data.write(&file).unwrap();
    let mut paths = BTreeSet::from([module.clone(), root.join("示例/other"), other.clone()]);
    Projects::load(&file).unwrap().merge(&root, &mut paths);
    assert_eq!(paths, BTreeSet::from([other]));
    assert_eq!(fs::read_to_string(pom).unwrap(), contents);
    assert_eq!(group("/external/project"), "/external/project");
    fs::remove_dir_all(dir).unwrap();
}

pub fn configured(app: &AppHandle) -> Result<BTreeMap<String, Toolchain>> {
    Ok(Projects::load(&file(app)?)?.tools)
}
#[tauri::command]
pub fn set_tools(
    app: AppHandle,
    jobs: tauri::State<'_, crate::Jobs>,
    key: String,
    tools: Toolchain,
) -> Result<()> {
    let entries = jobs.lock().unwrap();
    if !entries.keys().any(|id| group(id) == key) {
        return Err("未找到项目".into());
    }
    let file = file(&app)?;
    let mut data = Projects::load(&file)?;
    data.set_tools(&key, tools)?;
    data.write(&file)
}

#[test]
fn tool_selection_is_scoped_and_resettable() {
    let mut data: Projects = serde_json::from_str(r#"{"added":[],"hidden":[]}"#).unwrap();
    let dir = std::env::temp_dir().join(format!("ql-tools-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    let tools = Toolchain {
        jdk: Some(dir.clone()),
        maven: Some(dir.clone()),
    };
    assert!(data.set_tools("河北", tools.clone()).is_err());
    for file in ["java", "javac", "mvn"] {
        std::os::unix::fs::symlink("/usr/bin/true", bin.join(file)).unwrap();
    }
    data.set_tools("河北", tools.clone()).unwrap();
    let file = dir.join("projects.json");
    data.write(&file).unwrap();
    let mut data = Projects::load(&file).unwrap();
    assert!(data.tools.get(group("河北/TPFrame")) == Some(&tools));
    assert!(!data.tools.contains_key(group("山东/TPFrame")));
    data.set_tools("河北", Toolchain::default()).unwrap();
    assert!(data.tools.is_empty());
    fs::remove_dir_all(dir).unwrap();
}
