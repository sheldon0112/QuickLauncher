use crate::{Result, diagnostics::Key, error};
use quicklauncher::Diagnostic;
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
            Some("scan") => "选择用于发现 IDEA 项目的工作目录",
            Some("jdk") => {
                #[cfg(target_os = "macos")]
                {
                    "选择 JDK 目录或 Contents/Home"
                }
                #[cfg(not(target_os = "macos"))]
                {
                    "选择包含 bin/javac 的 JDK 目录"
                }
            }
            Some("maven") => {
                #[cfg(windows)]
                {
                    "选择包含 bin/mvn.cmd 的 Maven 目录"
                }
                #[cfg(not(windows))]
                {
                    "选择包含 bin/mvn 的 Maven 目录"
                }
            }
            _ => "选择包含 pom.xml 的 Maven 应用目录",
        })
        .blocking_pick_folder()
        .map(|p| p.into_path().map_err(error))
        .transpose()
}

#[tauri::command]
pub async fn pick_idea(window: tauri::WebviewWindow) -> Result<Option<PathBuf>> {
    if window.label() != "main" {
        return Err("请在主窗口设置扫描目录".into());
    }
    let app = window.app_handle();
    let dialog = app.dialog().file().set_title(
        #[cfg(windows)]
        "选择 IntelliJ IDEA 程序（idea64.exe）",
        #[cfg(not(windows))]
        "选择 IntelliJ IDEA 应用或可执行文件",
    );
    #[cfg(windows)]
    let dialog = dialog.add_filter("可执行文件", &["exe", "cmd", "bat"]);
    dialog
        .blocking_pick_file()
        .map(|p| p.into_path().map_err(error))
        .transpose()
}

#[tauri::command]
pub async fn pick_maven_settings(window: tauri::WebviewWindow) -> Result<Option<PathBuf>> {
    if window.label() != "main" {
        return Err("请在主窗口选择 Maven 配置文件".into());
    }
    window
        .app_handle()
        .dialog()
        .file()
        .set_title("选择 Maven 配置文件（settings.xml）")
        .add_filter("XML 配置文件", &["xml"])
        .blocking_pick_file()
        .map(|p| p.into_path().map_err(error))
        .transpose()
}
pub fn file(app: &AppHandle) -> Result<PathBuf> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(error)?
        .join("projects.json"))
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScanRoot {
    pub path: PathBuf,
    pub enabled: bool,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub roots: Vec<ScanRoot>,
    pub auto_scan: bool,
    #[serde(default)]
    pub idea_path: Option<PathBuf>,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Projects {
    #[serde(default)]
    roots: Option<Vec<ScanRoot>>,
    #[serde(default)]
    auto_scan: Option<bool>,
    #[serde(default)]
    idea_path: Option<PathBuf>,
    #[serde(default)]
    pub ignored: BTreeSet<Key>,
    #[serde(default)]
    added: BTreeSet<PathBuf>,
    #[serde(default)]
    hidden: BTreeSet<String>,
    #[serde(default)]
    tools: BTreeMap<String, Toolchain>,
}
pub fn group(id: &str) -> &str {
    if Path::new(id).is_absolute() {
        id
    } else {
        id.split(['/', '\\']).next().unwrap_or(id)
    }
}
impl Projects {
    pub fn tools(&self) -> &BTreeMap<String, Toolchain> {
        &self.tools
    }
    pub fn tools_for(&self, project: &str, defaults: &Toolchain) -> Toolchain {
        self.tools
            .get(project)
            .cloned()
            .unwrap_or_default()
            .with_defaults(defaults)
    }
    pub fn idea_path(&self) -> Option<PathBuf> {
        self.idea_path.clone()
    }
    pub fn settings(&self, root: &Path) -> Settings {
        Settings {
            roots: self.roots.clone().unwrap_or_else(|| {
                vec![ScanRoot {
                    path: root.into(),
                    enabled: true,
                }]
            }),
            auto_scan: self.auto_scan.unwrap_or(true),
            idea_path: self.idea_path.clone(),
        }
    }
    fn configure(&mut self, root: &Path, mut settings: Settings) -> Result<Settings> {
        let previous = self.settings(root);
        let mut seen = BTreeSet::new();
        for item in &mut settings.roots {
            if !item.path.is_absolute() {
                return Err("扫描目录必须为绝对路径".into());
            }
            if item.path.is_dir() {
                item.path = quicklauncher::canonicalize_clean(&item.path).map_err(error)?;
            } else if item.path != root && !previous.roots.iter().any(|old| old.path == item.path) {
                return Err(format!("目录不存在或不可访问：{}", item.path.display()));
            }
            if !seen.insert(item.path.clone()) {
                return Err(format!("扫描目录重复：{}", item.path.display()));
            }
        }
        settings.idea_path = match settings.idea_path {
            Some(path) if !path.as_os_str().is_empty() => {
                Some(crate::platform::resolve_idea_path(&path)?)
            }
            _ => None,
        };
        self.roots = Some(settings.roots.clone());
        self.auto_scan = Some(settings.auto_scan);
        self.idea_path = settings.idea_path.clone();
        Ok(settings)
    }
    // 默认工作区继续使用原有相对键，其他工作区按一级目录的绝对路径隔离同名项目。
    pub fn project(&self, root: &Path, path: &Path) -> String {
        if path.starts_with(root) {
            return group(&id(root, path)).into();
        }
        if let Some(base) = self.custom_root(path)
            && let Some(first) = path.strip_prefix(base).ok().and_then(|p| p.iter().next())
        {
            return base.join(first).to_string_lossy().into_owned();
        }
        path.to_string_lossy().into_owned()
    }
    fn custom_root(&self, path: &Path) -> Option<&Path> {
        self.roots
            .as_ref()?
            .iter()
            .filter(|r| r.enabled && path.starts_with(&r.path))
            .map(|r| r.path.as_path())
            .max_by_key(|p| p.components().count())
    }
    /// 推导模块所属的项目作用域根目录，复用扫描根与项目分组边界：
    /// - 扫描根下多级子目录：默认锁定到一级项目目录，防止跨项目误扫和同名坐标串台；
    /// - Web 直接在一级目录或扫描根自身含聚合 `pom.xml`：以扫描根为边界，保留同级共享组件；
    /// - 手动添加且不在任何启用扫描根内的外部模块：返回 `None`。
    pub fn project_scope(&self, root: &Path, path: &Path) -> Option<PathBuf> {
        let base = match self.roots {
            None => root,
            Some(_) => self.custom_root(path)?,
        };
        quicklauncher::project_scope_under(base, path)
    }
    pub fn editable(&self, root: &Path, path: &Path) -> bool {
        self.added.contains(path) && !path.starts_with(root) && self.custom_root(path).is_none()
    }

    fn set_tools_with_defaults(
        &mut self,
        key: &str,
        mut t: Toolchain,
        defaults: &Toolchain,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(jdk) = &mut t.jdk
            && jdk.join("Contents/Home/bin/javac").is_file()
        {
            *jdk = jdk.join("Contents/Home");
        }
        t.maven_settings = match t.maven_settings.take() {
            Some(path) if !path.as_os_str().is_empty() => {
                if !path.is_absolute() {
                    return Err("Maven 配置文件必须为绝对路径".into());
                }
                let canon = quicklauncher::canonicalize_clean(&path)
                    .map_err(|_| format!("未找到 Maven 配置文件 {}", path.display()))?;
                Some(canon)
            }
            _ => None,
        };
        if t == Toolchain::default() {
            self.tools.remove(key);
        } else {
            t.with_defaults(defaults).command().map_err(error)?;
            self.tools.insert(key.into(), t);
        }
        Ok(())
    }

    #[cfg(test)]
    fn set_tools(&mut self, key: &str, t: Toolchain) -> Result<()> {
        self.set_tools_with_defaults(key, t, &Toolchain::default())
    }

    pub fn load(file: &Path) -> Result<Self> {
        let bytes = match fs::read(file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(error(e)),
        };
        let clean = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        // 兼容旧版只保存手动目录数组的配置。
        if let Ok(added) = serde_json::from_slice(clean) {
            return Ok(Self {
                added,
                ..Default::default()
            });
        }
        serde_json::from_slice(clean).map_err(error)
    }
    pub(crate) fn write(&self, file: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(error)?;
        quicklauncher::atomic_write(file, &bytes).map_err(error)
    }
    fn publish(&self, app: &AppHandle, file: &Path) -> Result<()> {
        self.write(file)?;
        mark_changed();
        if let Some(cancel) = app.try_state::<crate::ScanCancel>() {
            cancel.cancel();
        }
        Ok(())
    }
    fn move_project(&mut self, root: &Path, old: &str, key: &str, preserve_tools: bool) {
        let saved = self.tools.remove(old);
        self.remove(root, old);
        if preserve_tools && let Some(saved) = saved {
            self.tools.insert(key.into(), saved);
        }
    }
    fn unhide(&mut self, root: &Path, project: &str, path: &Path) {
        self.hidden.remove(project);
        self.hidden
            .retain(|k| !(Path::new(k).is_absolute() && path.starts_with(k)));
        if let Some(name) = path.strip_prefix(root).ok().and_then(|p| p.iter().next()) {
            self.hidden.remove(name.to_string_lossy().as_ref());
        }
    }

    fn remove(&mut self, root: &Path, key: &str) {
        self.tools.remove(key);
        let added = std::mem::take(&mut self.added);
        self.added = added
            .into_iter()
            .filter(|path| self.project(root, path) != key)
            .collect();
        if !Path::new(key).is_absolute() || self.custom_root(Path::new(key)).is_some() {
            self.hidden.insert(key.into());
        }
    }
    pub fn visible(&self, root: &Path, path: &Path) -> bool {
        if self
            .hidden
            .iter()
            .any(|k| Path::new(k).is_absolute() && path.starts_with(k))
        {
            return false;
        }
        let Some(name) = path.strip_prefix(root).ok().and_then(|p| p.iter().next()) else {
            return true;
        };
        !self.hidden.contains(name.to_string_lossy().as_ref())
    }
    pub fn merge(
        &self,
        root: &Path,
        paths: &mut BTreeSet<PathBuf>,
        warnings: &mut Vec<Diagnostic>,
    ) {
        paths.retain(|p| self.visible(root, p));
        for path in &self.added {
            if !self.visible(root, path) {
                continue;
            }
            if path.join("pom.xml").is_file()
                && quicklauncher::canonicalize_clean(path).as_ref().ok() == Some(path)
            {
                paths.insert(path.clone());
            } else {
                warnings.push(Diagnostic::new(
                    path,
                    "登记目录已变化或缺少 POM",
                    "请检查目录及 pom.xml，必要时重新添加项目",
                ));
            }
        }
    }
}
pub fn id(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root)
        && !rel.as_os_str().is_empty()
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    path.to_string_lossy().into_owned()
}
fn validate(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err("请输入绝对路径".into());
    }
    let path = quicklauncher::canonicalize_clean(path).map_err(|_| "目录不存在或不可访问")?;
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
    let root = quicklauncher::desktop_root().map_err(error)?;
    let file = file(&app)?;
    let path = validate(&path)?;
    let key = id(&root, &path);
    let mut entries = jobs.lock().unwrap();
    let mut data = Projects::load(&file)?;
    let project = data.project(&root, &path);
    if let Some(ref old) = previous {
        if !entries.get(old).is_some_and(|j| j.module.editable) {
            return Err("仅支持修改外部项目目录".into());
        }
        if &key != old && entries.values().any(|j| j.module.project == project) {
            return Err("目标项目已存在".into());
        }
        ensure_stopped(&mut entries, old)?;
        data.move_project(&root, old, &project, tools.is_none());
    }
    if let Some(t) = tools {
        let defaults = crate::preferences::current(&app).default_tools();
        data.set_tools_with_defaults(&project, t, &defaults)?;
    }
    data.unhide(&root, &project, &path);
    data.added.insert(path);
    data.publish(&app, &file)?;
    if let Some(old) = previous.filter(|id| id != &key) {
        entries.remove(&old);
    }
    Ok(key)
}
fn ensure_stopped(
    entries: &mut std::collections::HashMap<String, crate::Job>,
    key: &str,
) -> Result<()> {
    for (id, j) in entries.iter_mut().filter(|(_, j)| j.module.project == key) {
        j.refresh();
        if j.active() {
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
    let root = quicklauncher::desktop_root().map_err(error)?;
    let mut entries = jobs.lock().unwrap();
    if !entries.values().any(|j| j.module.project == key) {
        return Err("未找到该项目，请重新扫描".into());
    }
    ensure_stopped(&mut entries, &key)?;
    let file = file(&app)?;
    let mut data = Projects::load(&file)?;
    data.remove(&root, &key);
    data.publish(&app, &file)?;
    entries.retain(|_, j| j.module.project != key);
    Ok(())
}
#[test]
fn removes_only_launcher_records() {
    let dir = std::env::temp_dir().join(format!("ql-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = quicklauncher::canonicalize_clean(&dir).unwrap();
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
    Projects::load(&file)
        .unwrap()
        .merge(&root, &mut paths, &mut vec![]);
    assert_eq!(paths, BTreeSet::from([other]));
    assert_eq!(fs::read_to_string(pom).unwrap(), contents);
    let abs = root.join("external/project");
    let abs_str = abs.to_str().unwrap();
    assert_eq!(group(abs_str), abs_str);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unhide_clears_ancestor_hidden_entries_and_loads_minimal_bom_projects() {
    let dir = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(dir.path()).unwrap();
    let custom_ws = root.join("custom_ws");
    let proj = custom_ws.join("projA");
    let web = proj.join("web");
    fs::create_dir_all(&web).unwrap();
    fs::write(
        web.join("pom.xml"),
        "<project><artifactId>web</artifactId><packaging>war</packaging></project>",
    )
    .unwrap();
    let mut data = Projects::default();
    data.hidden.insert(proj.to_string_lossy().into_owned());
    assert!(!data.visible(&root, &web));
    let project_key = data.project(&root, &web);
    data.unhide(&root, &project_key, &web);
    data.added.insert(web.clone());
    assert!(data.visible(&root, &web));
    let mut paths = BTreeSet::new();
    let mut warnings = Vec::new();
    data.merge(&root, &mut paths, &mut warnings);
    assert!(paths.contains(&web));

    // UTF-8 BOM 且省略 added/hidden 字段的精简对象也能正常加载
    let file = root.join("projects.json");
    let mut raw = vec![0xEF, 0xBB, 0xBF];
    raw.extend_from_slice(br#"{"roots":[]}"#);
    fs::write(&file, raw).unwrap();
    let loaded = Projects::load(&file).unwrap();
    assert!(loaded.added.is_empty() && loaded.hidden.is_empty());
}

pub(crate) fn load_for(app: &AppHandle) -> Result<Projects> {
    Projects::load(&file(app)?)
}
#[tauri::command]
pub fn set_tools(
    app: AppHandle,
    jobs: tauri::State<'_, crate::Jobs>,
    key: String,
    tools: Toolchain,
) -> Result<()> {
    let entries = jobs.lock().unwrap();
    if !entries.values().any(|j| j.module.project == key) {
        return Err("未找到项目".into());
    }
    let file = file(&app)?;
    let mut data = Projects::load(&file)?;
    let defaults = crate::preferences::current(&app).default_tools();
    data.set_tools_with_defaults(&key, tools, &defaults)?;
    data.write(&file)?;
    mark_tools_changed();
    Ok(())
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
        maven_settings: None,
    };
    assert!(data.set_tools("河北", tools.clone()).is_err());
    #[cfg(unix)]
    for file in ["java", "javac", "mvn"] {
        std::os::unix::fs::symlink("/usr/bin/true", bin.join(file)).unwrap();
    }
    #[cfg(windows)]
    for file in ["java.exe", "javac.exe", "mvn.cmd"] {
        fs::write(bin.join(file), b"").unwrap();
    }
    // 无效的 Maven 配置文件必须被拒绝
    let bad_settings = Toolchain {
        maven_settings: Some(dir.join("missing.xml")),
        ..tools.clone()
    };
    assert!(data.set_tools("河北", bad_settings).is_err());

    let settings = dir.join("settings_cqs.xml");
    fs::write(&settings, "<settings>").unwrap();
    assert!(
        data.set_tools(
            "河北",
            Toolchain {
                maven_settings: Some(settings.clone()),
                ..tools.clone()
            }
        )
        .is_err()
    );
    fs::write(&settings, "<settings/>").unwrap();
    let settings_canon = quicklauncher::canonicalize_clean(&settings).unwrap();
    let tools = Toolchain {
        maven_settings: Some(settings_canon.clone()),
        ..tools
    };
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

pub fn mark_changed() {
    REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    SCAN_REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}
pub fn mark_tools_changed() {
    REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}
pub static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SCAN_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[test]
fn external_without_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let root = dir.join("missing");
    let file = dir.join("projects.json");
    let mut data = Projects::default();
    let tools = Toolchain {
        jdk: Some(dir.join("custom")),
        maven: None,
        maven_settings: None,
    };
    let mut old = String::new();
    for name in ["first", "second"] {
        let path = dir.join(name);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("pom.xml"),
            "<project><artifactId>web</artifactId></project>",
        )
        .unwrap();
        let key = id(&root, &validate(&path).unwrap());
        if old.is_empty() {
            data.tools.insert(key.clone(), tools.clone());
        } else {
            data.move_project(&root, &old, &key, true);
        }
        data.added.insert(path.clone());
        data.write(&file).unwrap();
        data = Projects::load(&file).unwrap();
        assert!(data.tools.get(&key) == Some(&tools));
        assert_eq!(data.added, BTreeSet::from([path]));
        old = key;
    }
    fs::create_dir(&root).unwrap();
    data.remove(&root, &old);
    data.write(&file).unwrap();
    assert!(Projects::load(&file).unwrap().added.is_empty());
    assert!(dir.join("second/pom.xml").is_file());
}

#[test]
fn scan_keeps_modules_with_unknown_or_invalid_ports() {
    let tmp = tempfile::tempdir().unwrap();
    let web = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let config = web.join("projects.json");
    fs::write(&config, serde_json::to_vec(&[&web]).unwrap()).unwrap();
    let jobs = crate::Jobs::default();
    for (value, invalid) in [("${inherited.port}", false), ("99999", true)] {
        fs::write(web.join("pom.xml"), format!(
            "<project><artifactId>web</artifactId><properties><maven.tomcat.port>{value}</maven.tomcat.port></properties></project>"
        )).unwrap();
        let path = validate(&web).unwrap();
        let warnings = crate::collect(&jobs, &web, &config, &Default::default()).unwrap();
        assert_eq!(!warnings.is_empty(), invalid);
        assert_eq!(jobs.lock().unwrap()[&id(&web, &path)].module.port, None);
        assert_eq!(quicklauncher::module_port(&path).is_err(), invalid);
    }
}

#[test]
fn hidden_projects_emit_no_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let root = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let file = root.join("projects.json");
    fs::create_dir_all(root.join("demo/.idea")).unwrap();
    fs::write(root.join("demo/.idea/workspace.xml"), "<bad>").unwrap();
    let jobs = crate::Jobs::default();
    assert_eq!(
        crate::collect(&jobs, &root, &file, &Default::default())
            .unwrap()
            .len(),
        1
    );
    let mut config = Projects::default();
    config.remove(&root, "demo");
    config.write(&file).unwrap();
    assert!(
        crate::collect(&jobs, &root, &file, &Default::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn multiple_scan_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let base = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let root = base.join("default");
    let other = base.join("other");
    for dir in [&root, &other] {
        let project = dir.join("same");
        fs::create_dir_all(project.join(".run")).unwrap();
        fs::create_dir(project.join("web")).unwrap();
        fs::write(
            project.join("web/pom.xml"),
            "<project><artifactId>web</artifactId></project>",
        )
        .unwrap();
        fs::write(project.join(".run/web.xml"),r#"<configuration type="MavenRunConfiguration"><option name="workingDirPath" value="$PROJECT_DIR$/web"/><option name="goals"><option value="tomcat7:run"/></option></configuration>"#).unwrap();
    }
    let file = base.join("projects.json");
    fs::write(&file,serde_json::to_vec(&serde_json::json!({"added":[],"hidden":[],"roots":[{"path":root,"enabled":true},{"path":other,"enabled":true}]})).unwrap()).unwrap();
    let jobs = crate::Jobs::default();
    crate::collect(&jobs, &root, &file, &Default::default()).unwrap();
    let entries = jobs.lock().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.contains_key("same/web"));
    let custom = other.join("same").join("web");
    let key = other.join("same").to_string_lossy().into_owned();
    assert_eq!(entries[custom.to_str().unwrap()].module.project, key);
    assert_eq!(entries["same/web"].module.project, "same");
    drop(entries);
    let mut cfg = Projects::load(&file).unwrap();
    cfg.remove(&root, &key);
    cfg.write(&file).unwrap();
    crate::collect(&jobs, &root, &file, &Default::default()).unwrap();
    assert_eq!(jobs.lock().unwrap().len(), 1);
    assert!(custom.join("pom.xml").is_file());
    cfg.hidden.remove(&key);
    cfg.roots.as_mut().unwrap().push(ScanRoot {
        path: base.join("missing"),
        enabled: true,
    });
    cfg.write(&file).unwrap();
    let warnings = crate::collect(&jobs, &root, &file, &Default::default()).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(jobs.lock().unwrap().len(), 2);
}

#[tauri::command]
pub async fn save_scan_settings(
    window: tauri::WebviewWindow,
    settings: Settings,
) -> Result<Settings> {
    if window.label() != "main" {
        return Err("请在主窗口设置扫描目录".into());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let root = quicklauncher::desktop_root().map_err(error)?;
        let file = file(&app)?;
        let revision = REVISION.load(std::sync::atomic::Ordering::SeqCst);
        let mut data = Projects::load(&file)?;
        let settings = data.configure(&root, settings)?;
        let jobs = app.state::<crate::Jobs>();
        let _guard = jobs.lock().unwrap();
        if revision != REVISION.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("项目配置已变化，请重试".into());
        }
        data.publish(&app, &file)?;
        Ok(settings)
    })
    .await
    .map_err(error)?
}

#[test]
fn scan_settings_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let file = dir.join("projects.json");
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    #[cfg(unix)]
    let alias_path = {
        let link = dir.join("alias");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        link
    };
    #[cfg(windows)]
    let alias_path = other.clone();

    #[cfg(target_os = "macos")]
    let fake_idea = {
        let app = dir.join("IntelliJ IDEA.app");
        fs::create_dir(&app).unwrap();
        app
    };
    #[cfg(windows)]
    let fake_idea = {
        let idea_dir = dir.join("IDEA");
        let bin = idea_dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("idea64.exe");
        fs::write(&exe, b"").unwrap();
        idea_dir
    };
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    let fake_idea = {
        let exe = dir.join("idea");
        std::os::unix::fs::symlink("/usr/bin/true", &exe).unwrap();
        exe
    };

    for old in ["[]", r#"{"added":[],"hidden":["demo"]}"#] {
        fs::write(&file, old).unwrap();
        let mut cfg = Projects::load(&file).unwrap();
        let root = dir.join("default");
        let mut settings = cfg.settings(&root);
        assert!(settings.auto_scan && settings.roots[0].enabled);
        assert_eq!(settings.roots[0].path, root);
        assert!(settings.idea_path.is_none());
        settings.auto_scan = false;
        settings.roots[0].enabled = false;
        settings.roots.push(ScanRoot {
            path: alias_path.clone(),
            enabled: true,
        });
        settings.idea_path = Some(fake_idea.clone());
        cfg.configure(&root, settings.clone()).unwrap();
        cfg.write(&file).unwrap();
        let saved = Projects::load(&file).unwrap().settings(&root);
        assert!(!saved.auto_scan && !saved.roots[0].enabled);
        assert_eq!(saved.roots[1].path, other);
        assert!(saved.idea_path.is_some());
        settings.roots.push(ScanRoot {
            path: other.clone(),
            enabled: true,
        });
        assert!(cfg.configure(&root, settings).is_err());
        assert_eq!(cfg.settings(&root).roots, saved.roots);
    }
}

#[test]
fn project_scope_isolates_workspace_projects_and_preserves_single_project_root() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = quicklauncher::canonicalize_clean(tmp.path()).unwrap();
    let workspace = dir.join("workspace");
    let proj_web = workspace.join("proj-a/Trunk/web");
    let flat_root = dir.join("single-flat");
    let flat_web = flat_root.join("app-web");
    let agg_root = dir.join("single-agg");
    let agg_web = agg_root.join("apps/web");
    let external_web = dir.join("external/web");
    for d in [&proj_web, &flat_web, &agg_web, &external_web] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(
        agg_root.join("pom.xml"),
        "<project><packaging>pom</packaging></project>",
    )
    .unwrap();

    let cfg = Projects {
        roots: Some(vec![
            ScanRoot {
                path: workspace.clone(),
                enabled: true,
            },
            ScanRoot {
                path: flat_root.clone(),
                enabled: true,
            },
            ScanRoot {
                path: agg_root.clone(),
                enabled: true,
            },
        ]),
        ..Default::default()
    };

    let nested = workspace.join("team");
    let web = nested.join("project/apps/web");
    for enabled in [false, true] {
        let roots = vec![
            ScanRoot {
                path: workspace.clone(),
                enabled,
            },
            ScanRoot {
                path: nested.clone(),
                enabled: true,
            },
        ];
        let custom = Projects {
            roots: Some(roots),
            ..Default::default()
        };
        assert_eq!(
            custom.project_scope(&workspace, &web),
            Some(nested.join("project"))
        );
        if !enabled {
            assert_eq!(custom.project_scope(&workspace, &proj_web), None);
        }
    }

    // 1. 多项目工作区：锁定到一级项目目录 proj-a
    assert_eq!(
        cfg.project_scope(&workspace, &proj_web),
        Some(workspace.join("proj-a"))
    );
    // 2. 扫描根直接包含一级 Web 模块（平级有同项目 lib）：保留扫描根本身
    assert_eq!(cfg.project_scope(&workspace, &flat_web), Some(flat_root));
    // 3. 扫描根自身含聚合 pom.xml：保留扫描根本身
    assert_eq!(cfg.project_scope(&workspace, &agg_web), Some(agg_root));
    // 4. 手动添加且不在任何启用扫描根下的外部模块：不设固定边界
    assert_eq!(cfg.project_scope(&workspace, &external_web), None);
}
