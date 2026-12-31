//! 只解释已确认的失败。保留有限的异常线索，不回读归档，不把原始日志放进诊断摘要。
use serde::Serialize;
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};

#[derive(Clone, Serialize, Debug)]
pub struct Report {
    pub code: &'static str,
    pub stage: &'static str,
    pub title: &'static str,
    pub summary: String,
    pub suggestions: Vec<&'static str>,
    pub causes: Vec<&'static str>,
    pub line: Option<usize>,
    pub epoch: u64,
    pub restart: bool,
    pub rebuild: bool,
}

#[derive(Clone, Default)]
pub struct Evidence {
    pub batch: u64,
    building: bool,
    pub skipped: bool,
    pub preflight: Option<Report>,
    hidden: bool,
    pub exit: Option<String>,
    lines: VecDeque<(usize, Arc<str>)>,
}

impl Evidence {
    pub fn begin(&mut self, building: bool) {
        self.batch += 1;
        self.building = building;
        self.lines.clear();
        self.preflight = None;
        self.hidden = false;
        self.exit = None;
    }

    pub fn clear(&mut self, failed: bool) {
        self.lines.clear();
        self.preflight = None;
        self.hidden = failed;
    }

    pub fn record(&mut self, index: usize, text: &str) {
        if self.hidden {
            return;
        }
        if self.lines.len() == 32 {
            self.lines.pop_front();
        }
        self.lines
            .push_back((index, Arc::from(&text[..text.floor_char_boundary(1024)])));
    }

    pub fn snapshot(&self, failed: bool, exited: bool, ready: bool, epoch: u64) -> Option<Pending> {
        if self.preflight.is_none() && (self.hidden || !(failed || exited)) {
            return None;
        }
        let stage = if self.building {
            "依赖构建"
        } else if ready {
            "运行期间"
        } else {
            "Tomcat 启动"
        };
        Some(Pending(self.clone(), stage, epoch))
    }
}

pub struct Pending(Evidence, &'static str, u64);

pub fn relevant(line: &str) -> bool {
    let body = line.trim_start().trim_start_matches("[ERROR]").trim_start();
    if body.starts_with("at ") || body.starts_with("... ") {
        return false;
    }
    line.contains(".java:")
        || [
            "ERROR",
            "Exception",
            "Error",
            "FAILURE",
            "failed",
            "Caused by:",
            "Could not",
            "No plugin found for prefix",
            "timed out",
            "refused",
            "denied",
            "release",
            "already in use",
            "JAVA_HOME",
            "POM",
            "cached in",
            "status code",
            "status:",
            "Unauthorized",
            "Forbidden",
            "authorized",
            "数据库",
            "jdbc:",
            "DataSource",
            "artifact",
            "class file version",
            "major.minor",
            "invalid flag",
            "source release",
            "共享依赖构建",
            "COMPILATION ERROR",
        ]
        .iter()
        .any(|s| line.contains(s))
}

// 顺序决定同一行多条规则的优先级。原始文本只用于匹配，复制内容仅取固定文案。
struct Rule(&'static str, &'static str, &'static str, &'static str, u8);
const RULES: &[Rule] = &[
    Rule(
        "ENV004",
        "JAVA_HOME is not defined correctly",
        "JAVA_HOME 配置异常",
        "检查项目 JDK 目录及其 bin 下的 java 和 javac。",
        8,
    ),
    Rule(
        "ENV005",
        "UnsupportedClassVersionError",
        "Java 运行版本过低",
        "切换到兼容的 JDK，或降低相关依赖的目标编译版本。",
        9,
    ),
    Rule(
        "ENV006",
        "invalid target release",
        "JDK 不支持目标编译版本",
        "检查 Maven 编译插件的 target、release 和项目 JDK。",
        8,
    ),
    Rule(
        "MVN004",
        "PKIX path building failed",
        "证书信任失败",
        "检查远端证书链和当前 JDK 的信任库。",
        10,
    ),
    Rule(
        "MVN005",
        "401 Unauthorized",
        "仓库认证或授权失败",
        "核对 Maven settings.xml 的 server ID 和仓库访问权限。",
        9,
    ),
    Rule(
        "MVN002",
        "Could not find artifact",
        "找不到指定依赖",
        "核对依赖坐标和版本，确认本地模块已安装或仓库已发布该版本。",
        7,
    ),
    Rule(
        "MVN010",
        "No plugin found for prefix",
        "Maven 无法解析插件前缀",
        "检查 POM 中的插件声明和 Maven 插件组，离线时确认本地仓库已有插件及其依赖。",
        7,
    ),
    Rule(
        "MVN009",
        "was cached in the local repository",
        "Maven 缓存了下载失败结果",
        "先确认仓库与网络可用，再检查 Maven 更新策略。",
        6,
    ),
    Rule(
        "MVN008",
        "Non-parseable POM",
        "POM 文件格式错误",
        "根据原始日志中的行列号检查 POM 的 XML 结构。",
        8,
    ),
    Rule(
        "MVN007",
        "COMPILATION ERROR",
        "Java 编译失败",
        "定位首个编译错误，检查源码及依赖版本。",
        6,
    ),
    Rule(
        "MVN003",
        "Could not transfer artifact",
        "Maven 仓库访问失败",
        "检查 Maven 镜像、代理和仓库可用性。",
        5,
    ),
    Rule(
        "MVN006",
        "Non-resolvable parent POM",
        "父 POM 解析失败",
        "检查 parent 坐标、relativePath 和仓库配置。",
        4,
    ),
    Rule(
        "MVN001",
        "Could not resolve dependencies",
        "Maven 依赖解析失败",
        "检查依赖版本、本地安装记录和生效的 Maven 配置。",
        3,
    ),
    Rule(
        "NET001",
        "Address already in use",
        "端口被占用",
        "检查监听进程，或调整项目的端口配置。",
        9,
    ),
    Rule(
        "NET002",
        "Connection refused",
        "目标服务拒绝连接",
        "确认目标服务已启动并监听配置的端口。",
        8,
    ),
    Rule(
        "NET003",
        "connect timed out",
        "连接超时",
        "检查目标地址、网络连通性及代理设置。",
        8,
    ),
    Rule(
        "NET004",
        "UnknownHostException",
        "主机名无法解析",
        "检查目标主机名、DNS 和网络连接。",
        8,
    ),
    Rule(
        "NET005",
        "Read timed out",
        "读取超时",
        "检查目标服务的响应时间和网络状况。",
        8,
    ),
    Rule(
        "APP005",
        "Access denied for user",
        "数据库认证失败",
        "检查数据库账号、授权范围和生效的数据源配置。",
        9,
    ),
    Rule(
        "APP004",
        "Could not resolve placeholder",
        "缺少配置属性",
        "检查生效的应用配置文件和环境变量。",
        8,
    ),
    Rule(
        "APP002",
        "NoSuchBeanDefinitionException",
        "缺少 Spring Bean",
        "检查组件扫描范围和条件装配配置。",
        6,
    ),
    Rule(
        "APP003",
        "UnsatisfiedDependencyException",
        "Spring 依赖注入失败",
        "检查依赖 Bean 的注册及构造参数。",
        3,
    ),
    Rule(
        "APP001",
        "BeanCreationException",
        "Spring Bean 初始化失败",
        "查看异常链，检查 Bean 的初始化配置。",
        2,
    ),
    Rule(
        "JVM001",
        "OutOfMemoryError",
        "JVM 内存不足",
        "检查异常指向的内存区域及 JVM 内存配置。",
        10,
    ),
    Rule(
        "JVM002",
        "ClassNotFoundException",
        "运行时找不到类",
        "检查运行时依赖、作用域和打包内容。",
        8,
    ),
    Rule(
        "JVM003",
        "NoClassDefFoundError",
        "类加载或初始化失败",
        "检查类路径、依赖及更早的类初始化异常。",
        7,
    ),
    Rule(
        "JVM004",
        "NoSuchMethodError",
        "依赖版本可能不兼容",
        "检查编译和运行时所用 JAR 的版本。",
        8,
    ),
    Rule(
        "QL001",
        "共享依赖构建失败或已停止",
        "共享依赖构建未完成",
        "请先检查执行共享构建的应用，完成后再重试。",
        10,
    ),
];

fn matches_rule(
    rule: &Rule,
    text: &str,
    repository: bool,
    has_location: bool,
    stage: &'static str,
) -> bool {
    match rule.0 {
        "MVN005" => {
            repository
                && ["401", "403"]
                    .iter()
                    .any(|s| text.split(|c: char| !c.is_ascii_digit()).any(|n| n == *s))
                && ["status", "Unauthorized", "Forbidden", "authorized"]
                    .iter()
                    .any(|s| text.contains(s))
        }
        "ENV004" => {
            text.contains(rule.1)
                || text.contains("JAVA_HOME environment variable is not defined correctly")
        }
        "MVN007" => text.contains(rule.1) || (has_location && stage != "运行期间"),
        "NET003" => text.contains(rule.1) || text.contains("Connect timed out"),
        "ENV006" => {
            text.contains(rule.1)
                || text.contains("invalid source release")
                || text.contains("invalid flag: --release")
                || (text.contains("release version") && text.contains("not supported"))
        }
        "ENV005" => {
            text.contains(rule.1)
                || text.contains("class file versions up to")
                || text.contains("Unsupported major.minor version")
        }
        _ => text.contains(rule.1),
    }
}

fn location(text: &str) -> Option<String> {
    let (before, after) = text.split_once(".java:")?;
    let name = before.rsplit(['/', '\\', ' ']).next()?;
    if name.is_empty() {
        return None;
    }
    let number = after
        .trim_start_matches('[')
        .split([',', ':', ']', ' '])
        .next()?
        .parse::<u32>()
        .ok()?;
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || "_$-".contains(c))
    {
        return None;
    }
    Some(format!("{name}.java:{number}"))
}

fn detail(code: &str, text: &str) -> Option<String> {
    match code {
        "ENV005" => {
            let version = |s: &str| s.split('.').next()?.parse::<u16>().ok()?.checked_sub(44);
            if let Some((_, target_tail)) = text.split_once("class file version ")
                && let Some((_, current_tail)) = text.split_once("class file versions up to ")
            {
                let target = version(target_tail)?;
                let current = version(current_tail)?;
                return Some(format!(
                    "目标类使用 Java {target} 编译，当前运行环境最高支持 Java {current}。"
                ));
            }
            if let Some((_, tail)) = text.split_once("Unsupported major.minor version ") {
                let target = version(tail.trim())?;
                return Some(format!(
                    "目标类使用 Java {target} 编译，超出当前 JDK 支持的版本。"
                ));
            }
            None
        }
        "APP004" => {
            let key = text.split_once("placeholder '")?.1.split_once('\'')?.0;
            key.chars()
                .all(|c| c.is_alphanumeric() || "._-".contains(c))
                .then(|| format!("缺少属性 {key}"))
        }
        "MVN010" => {
            let prefix = text
                .split_once("No plugin found for prefix '")?
                .1
                .split_once('\'')?
                .0;
            prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                .then(|| format!("找不到前缀为 {prefix} 的插件。"))
        }
        "MVN001" | "MVN002" | "MVN003" => text
            .split_whitespace()
            .map(|s| s.trim_matches(|c: char| matches!(c, ',' | ')' | '(' | '[' | ']' | ':' | ';')))
            .find(|s| {
                s.matches(':').count() >= 3
                    && s.chars().all(|c| c.is_alphanumeric() || ".:_-".contains(c))
                    && s.split(':')
                        .next()
                        .is_some_and(|g| g.chars().any(|c| c.is_ascii_alphabetic()))
            })
            .map(str::to_owned),
        _ => None,
    }
}

pub fn preflight(message: &str, restart: bool, epoch: u64) -> Report {
    preflight_with_stage(message, "启动预检", restart, epoch)
}

pub fn preflight_with_stage(
    message: &str,
    stage: &'static str,
    restart: bool,
    epoch: u64,
) -> Report {
    let (code, title, tip) = if message.starts_with("未找到可执行文件") {
        if message.ends_with("mvn") || message.ends_with("mvn.cmd") {
            (
                "ENV002",
                "Maven 配置无效",
                "检查 Maven 安装目录及 mvn 的执行权限。",
            )
        } else {
            (
                "ENV001",
                "JDK 配置无效",
                "检查 JDK 目录下的 java 和 javac 是否可执行。",
            )
        }
    } else if message.starts_with("未找到 Maven 配置")
        || message.starts_with("无法读取 Maven 配置")
        || message.starts_with("Maven 配置文件无效")
    {
        (
            "ENV003",
            "Maven 配置文件无效",
            "检查 settings.xml 的路径、XML 格式和读取权限。",
        )
    } else if message.starts_with("端口 ")
        && (message.contains("占用")
            || message.contains("Address already in use")
            || message.contains("10048")
            || message.contains("10013"))
    {
        (
            "NET001",
            "端口被占用",
            "检查占用该端口的应用，或调整项目端口。",
        )
    } else {
        ("QL000", "启动预检未通过", "检查启动环境和项目配置后重试。")
    };
    Report {
        code,
        title,
        stage,
        summary: if message.contains("://") || message.contains('=') {
            "请检查启动操作返回的错误信息。".into()
        } else {
            message.chars().take(512).collect()
        },
        suggestions: vec![tip],
        causes: vec![],
        line: None,
        epoch,
        restart,
        rebuild: false,
    }
}

impl Pending {
    pub fn resolve(self) -> Report {
        let Self(e, stage, epoch) = self;
        if let Some(report) = e.preflight {
            return report;
        }
        let mut fallback = Report {
            code: "UNKNOWN",
            stage,
            title: "未识别的错误",
            summary: "未能确定具体原因，请查看原始日志。".into(),
            suggestions: vec![],
            causes: vec![],
            line: e.lines.back().map(|l| l.0),
            epoch,
            restart: false,
            rebuild: false,
        };
        if let Some(exit) = e.exit {
            fallback.summary = format!("进程已退出（{exit}），未能确定具体原因。");
        }
        let mut report = fallback.clone();
        let mut best = 0;
        let mut repository = false;
        let mut database = false;
        let mut chain = VecDeque::new();
        let mut errors = HashSet::new();
        let mut last_context = 0;
        for (index, text) in &e.lines {
            let text = text.as_ref();
            // Maven 的结束标记可能与真正的错误相隔多页，不代表新异常。
            if text.contains("BUILD FAILURE") {
                continue;
            }
            // 深层堆栈帧（at ...）已被预过滤，Caused by 仍属于同一异常链，不应因行距 >100 而清空上下文。
            if (index.saturating_sub(last_context) > 100 && !text.contains("Caused by:"))
                || text.starts_with("Exception in thread")
            {
                report = fallback.clone();
                errors.clear();
                database = false;
                repository = false;
                best = 0;
                chain.clear();
            }
            last_context = *index;
            if text.contains("BeanCreationException") {
                database = false;
            }
            repository |= text.contains("artifact")
                || text.contains("repository")
                || text.contains("dependencies for project");
            database |= [
                "SQLException",
                "jdbc:",
                "java.sql.",
                "DataSource",
                "数据库",
                "org.postgresql",
                "com.mysql",
            ]
            .iter()
            .any(|s| text.contains(s));
            let at = location(text);
            // Maven 会在失败摘要中重复编译输出。保留完整路径、行列号和错误正文区分不同错误。
            if at.is_some() && !errors.insert(text.trim_start_matches("[ERROR]").trim()) {
                continue;
            }
            for rule in RULES {
                if !matches_rule(
                    rule,
                    text,
                    repository && stage != "运行期间",
                    at.is_some(),
                    stage,
                ) {
                    continue;
                }
                if chain.back() != Some(&rule.2) {
                    if chain.len() == 12 {
                        chain.pop_front();
                    }
                    chain.push_back(rule.2);
                }
                let first_location = rule.0 == "MVN007" && errors.len() == 1 && at.is_some();
                let deeper = text.contains("Caused by:") && rule.0 != report.code;
                if rule.4 < best || (rule.4 == best && !first_location && !deeper) {
                    continue;
                }
                best = rule.4;
                report.code = rule.0;
                report.title = match rule.0 {
                    "NET002" if database => "数据库连接被拒绝",
                    "MVN004" if repository => "Maven 仓库证书信任失败",
                    _ => rule.2,
                };
                report.summary = if rule.0 == "MVN007" {
                    at.clone()
                } else {
                    detail(rule.0, text)
                }
                .unwrap_or_default();
                report.line = Some(*index);
                report.suggestions = vec![rule.3];
            }
        }
        if report.code.starts_with("NET") && repository && report.code != "NET001" {
            report
                .suggestions
                .push("检查 Maven 仓库地址、镜像和代理配置。");
        }
        if report.code == "MVN007" && errors.len() > 1 {
            report
                .summary
                .push_str(&format!("（已捕获 {} 条编译错误）", errors.len()));
        }
        if e.skipped && matches!(report.code, "JVM002" | "JVM003" | "JVM004") {
            report.rebuild = true;
            report
                .suggestions
                .push("本次跳过了依赖构建，可尝试构建依赖并重启。");
        }
        if chain.len() > 1 {
            report.causes = chain.into();
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(lines: &[&str]) -> Report {
        let mut evidence = Evidence::default();
        for (i, text) in lines.iter().enumerate() {
            if relevant(text) {
                evidence.record(i, text);
            }
        }
        evidence.snapshot(true, true, false, 5).unwrap().resolve()
    }

    #[test]
    fn all_rules_have_reachable_signatures() {
        for (message, code) in [
            ("未找到可执行文件 /jdk/bin/javac", "ENV001"),
            ("未找到可执行文件 C:\\tools\\bin\\mvn.cmd", "ENV002"),
            ("无法读取 Maven 配置 settings.xml", "ENV003"),
            ("端口 8080 已被占用：java (PID 23)", "NET001"),
        ] {
            let d = preflight(message, true, 6);
            assert_eq!(d.code, code);
            assert!(d.restart && d.line.is_none());
        }
        assert_eq!(RULES.len(), 28);
        for rule in RULES {
            let sample = format!("[ERROR] repository: {}", rule.1);
            assert_eq!(analyze(&[&sample]).code, rule.0, "{sample}");
        }
    }

    #[test]
    fn independent_exception_discards_old_cause_and_compiler_count() {
        let d = analyze(&[
            "java.lang.OutOfMemoryError: Java heap space",
            "Exception in thread \"main\" java.lang.IllegalStateException: broken",
        ]);
        assert_eq!((d.code, d.line), ("UNKNOWN", Some(1)));
        assert!(d.suggestions.is_empty() && d.causes.is_empty());
        let d = analyze(&[
            "/a/Old.java:[2,3] syntax",
            "Exception in thread main",
            "/b/New.java:[3,4] syntax",
        ]);
        assert_eq!(d.summary, "New.java:3");
        let mut e = Evidence::default();
        e.record(1, "Connection refused");
        e.record(105, "java.lang.IllegalStateException: broken");
        let d = e.snapshot(true, true, true, 4).unwrap().resolve();
        assert_eq!((d.code, d.line), ("UNKNOWN", Some(105)));
    }

    #[test]
    fn raw_console_signatures_survive_prefilter() {
        for (line, code) in [
            (
                "The JAVA_HOME environment variable is not defined correctly",
                "ENV004",
            ),
            ("java.lang.NoClassDefFoundError: demo/Service", "JVM003"),
            (
                "Caused by: java.net.BindException: Address already in use",
                "NET001",
            ),
            (
                "Fatal error compiling: invalid target release: 17",
                "ENV006",
            ),
            (
                "No plugin found for prefix 'tomcat7' in the current project",
                "MVN010",
            ),
        ] {
            assert_eq!(analyze(&[line]).code, code, "{line}");
        }
    }

    #[test]
    fn nested_causes_and_context() {
        let d = analyze(&[
            "Could not resolve dependencies for project app",
            "Could not transfer artifact org.example:lib:jar:1",
            "Caused by: PKIX path building failed",
            "BUILD FAILURE",
        ]);
        assert_eq!((d.code, d.line, d.epoch), ("MVN004", Some(2), 5));
        assert_eq!(d.causes.len(), 3);
        assert_eq!(
            analyze(&["Could not transfer artifact org.example:lib:jar:1 status code: 403"]).code,
            "MVN005"
        );
        assert_eq!(analyze(&["[ERROR] request status: 403"]).code, "UNKNOWN");
        assert!(!relevant("[ERROR]     at demo.App.main(App.java:12)"));
        let nested = analyze(&[
            "LifecycleException",
            "BeanCreationException",
            "UnsatisfiedDependencyException",
            "Caused by: java.sql.SQLException",
            "Caused by: java.net.ConnectException: Connection refused",
        ]);
        assert_eq!(nested.title, "数据库连接被拒绝");
        assert_eq!(analyze(&["Connection refused"]).title, "目标服务拒绝连接");
        assert_eq!(
            analyze(&[
                "Caused by: NoSuchMethodError",
                "at org.example.App.main(App.java:72)"
            ])
            .code,
            "JVM004"
        );
    }

    #[test]
    fn safe_parameters_and_compiler_location() {
        let d = analyze(&[
            "UnsupportedClassVersionError: Foo (class file version 61.0), this version only recognizes class file versions up to 52.0",
        ]);
        assert!(d.summary.contains("Java 17") && d.summary.contains("Java 8"));
        let d = analyze(&[
            "COMPILATION ERROR",
            "[ERROR] C:\\app\\Demo.java:[128,4] 找不到符号",
            "[ERROR] /src/Next.java:[30,5]",
        ]);
        assert_eq!(d.line, Some(1));
        assert!(d.summary.contains("Demo.java:128") && d.summary.contains("2 条"));
        let d = analyze(&[
            "Could not find artifact org.example:core:jar:1 in https://foo:secret@repo/ token=secret",
        ]);
        assert_eq!(d.summary, "org.example:core:jar:1");
        assert!(!serde_json::to_string(&d).unwrap().contains("secret"));
        assert_eq!(
            analyze(&["Could not resolve placeholder 'redis.host'"]).summary,
            "缺少属性 redis.host"
        );
    }

    #[test]
    fn maven_repeats_compile_errors_in_summary() {
        let error = "[ERROR] /sample/src/Probe.java:[1,22] 找不到符号";
        let report = analyze(&["[ERROR] COMPILATION ERROR :", error, "BUILD FAILURE", error]);
        assert_eq!(report.summary, "Probe.java:1");
        assert_eq!(report.line, Some(1));
        let distinct = analyze(&[
            error,
            error,
            "[ERROR] /other/Probe.java:[1,22] 找不到符号",
            "[ERROR] /sample/src/Probe.java:[1,33] 找不到符号",
        ]);
        assert_eq!(distinct.summary, "Probe.java:1（已捕获 3 条编译错误）");
    }

    #[test]
    fn maven_missing_tomcat_plugin_prefix() {
        let report = analyze(&[
            "[ERROR] No plugin found for prefix 'tomcat7' in the current project and in the plugin groups [org.apache.maven.plugins] available from the repositories [local]",
            "[ERROR] [Help 1] NoPluginFoundForPrefixException",
        ]);
        assert_eq!(report.code, "MVN010");
        assert!(report.summary.contains("tomcat7"));
        assert_eq!(report.line, Some(0));
    }

    #[test]
    fn bounded_late_output_and_clear() {
        let mut e = Evidence::default();
        e.begin(true);
        for i in 0..1000 {
            e.record(i, "[ERROR] 其他错误");
        }
        assert_eq!(e.lines.len(), 32);
        assert!(e.snapshot(false, false, false, 1).is_none());
        assert_eq!(
            e.snapshot(true, true, false, 1).unwrap().resolve().code,
            "UNKNOWN"
        );
        e.record(1000, "Caused by: OutOfMemoryError");
        assert_eq!(
            e.snapshot(true, true, false, 1).unwrap().resolve().line,
            Some(1000)
        );
        e.clear(true);
        e.record(1001, "NoSuchMethodError");
        assert!(e.snapshot(true, true, false, 2).is_none());
        e.begin(false);
        e.skipped = true;
        e.record(1030, "NoSuchMethodError");
        assert!(e.snapshot(false, false, true, 2).is_none());
        let d = e.snapshot(true, true, true, 2).unwrap().resolve();
        assert_eq!(d.stage, "运行期间");
        assert!(d.rebuild);
    }

    #[test]
    fn diagnosis_handles_preflight_variants_jdk8_deep_stack_and_runtime_java_locations() {
        assert_eq!(
            preflight("Maven 配置文件无效 /a/settings.xml：语法错", false, 1).code,
            "ENV003"
        );
        assert_eq!(
            preflight("端口 8080 不可用：os error 10048", false, 1).code,
            "NET001"
        );
        assert_eq!(
            preflight("端口 8080 不可用：os error 10013", false, 1).code,
            "NET001"
        );

        let jdk8 = analyze(&[
            "java.lang.UnsupportedClassVersionError: demo/Main : Unsupported major.minor version 55.0",
        ]);
        assert_eq!(jdk8.code, "ENV005");
        assert!(jdk8.summary.contains("Java 11"));

        assert_eq!(analyze(&["javac: invalid flag: --release"]).code, "ENV006");
        assert_eq!(
            analyze(&["Fatal error compiling: invalid source release: 17"]).code,
            "ENV006"
        );

        // 含括号目录路径的编译报错仍应正确定位，运行期日志里的 .java:line 不得误判为编译失败
        let win_paren = analyze(&[r"[ERROR] C:\Work (2)\app\Demo.java:[42,9] 找不到符号"]);
        assert_eq!(win_paren.code, "MVN007");
        assert_eq!(win_paren.summary, "Demo.java:42");

        let mut runtime = Evidence::default();
        runtime.record(10, "2026-01-01 ERROR OrderService.java:142 - 业务处理失败");
        let rt_report = runtime.snapshot(true, true, true, 3).unwrap().resolve();
        assert_eq!(rt_report.code, "UNKNOWN");

        // 跨 >100 行栈帧的 Caused by 仍保留数据库异常上下文
        let mut deep = Evidence::default();
        deep.record(10, "BeanCreationException: DataSource jdbc:mysql://db");
        deep.record(
            160,
            "Caused by: java.net.ConnectException: Connection refused",
        );
        let deep_report = deep.snapshot(true, true, false, 4).unwrap().resolve();
        assert_eq!(deep_report.code, "NET002");
        assert_eq!(deep_report.title, "数据库连接被拒绝");
        assert_eq!(deep_report.causes.len(), 2);

        // 时间戳不得被误识别为 Maven GAV 坐标；栈帧格式仍被 location 拒绝
        let ts = analyze(&["10:23:45:123 Could not find artifact org.example:core:jar:1, in repo"]);
        assert_eq!(ts.summary, "org.example:core:jar:1");
        assert_eq!(location("at pkg.Demo.f(Demo.java:42)"), None);

        // 含 .401/.403 或普通 status 的 INFO 日志不得进入预过滤，也不得在 >100 行后抹除真实根因
        assert!(!relevant(
            "2026-01-01 10:00:01.401 INFO Tomcat shutdown complete"
        ));
        assert!(!relevant("2026-01-01 10:00:01.403 INFO port 8403 closed"));
        assert!(!relevant("2026-01-01 10:00:02 INFO Health check status OK"));
        let mut oom = Evidence::default();
        for (i, line) in [
            (10usize, "java.lang.OutOfMemoryError: Java heap space"),
            (150usize, "2026-01-01 10:00:01.401 INFO stopping connector"),
        ] {
            if relevant(line) {
                oom.record(i, line);
            }
        }
        assert_eq!(
            oom.snapshot(true, true, false, 7).unwrap().resolve().code,
            "JVM001"
        );
    }
}
