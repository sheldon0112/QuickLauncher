# QuickLauncher

[开发协作约定](AGENTS.md) · [贡献指南](CONTRIBUTING.md) · [界面规范](docs/ui-ux-spec.zh-CN.md) · [工程验证指南](docs/invariants.zh-CN.md) · [技术架构](技术架构.md)

在当前 Mac 上用 Rust 查找 IDEA 的 Maven 启动项，并在前台运行 Tomcat。

```sh
~/.cargo/bin/cargo build --release
./target/release/quicklauncher scan
./target/release/quicklauncher start '河北省大众拍卖平台升级项目/TPFrame'
```

扫描范围为 `~/work/epoint_project_jy`。扫描器读取 IDEA 的 workspace.xml、runConfigurations 和 .run 目录，按模块真实路径去重。缺少 pom.xml 的路径会输出到标准错误。

启动时传入模块目录。程序在该目录使用本机 Oracle JDK 8u201 和 `~/work/maven/bin/mvn`。日志直接显示在终端，按 Ctrl+C 停止。仅启动可信工程，Maven 会执行工程定义的构建逻辑。

## 修改业务源码后重启

保存源码，停止原进程，再运行同一条 `start` 命令。无需打开 IDEA、执行 `mvn install` 或手动复制 JAR。程序不在运行中热替换类。

1. 递归查找 Web 模块同级的 JAR 工程。目录名需要与 artifactId 一致，groupId 和版本必须匹配。支持从父坐标继承组件的 groupId 和版本。
2. 在 Web 模块的 `target/quicklauncher.xml` 写入聚合 POM。Maven Reactor 按依赖顺序执行 `compile` 和 Tomcat 7 插件 2.2 的 `run` 目标。编译失败时 Maven 停止构建。
3. Maven 根据编译状态决定哪些模块需要重新编译。模块发生变化时可能重新编译整个模块。Tomcat 插件还会检查一次编译状态。
4. 未匹配到本地组件时按原方式执行 `tomcat7:run`。当前只检查直接写在 dependencies 中的默认、compile 和 runtime 依赖，不解析属性表达式、dependencyManagement 或 profile。未匹配的依赖仍由 Maven 解析。

## 河北 TPFrame 验证

在 `ZtbCustomMis_DZPM` 中临时添加一个启动时输出版本标记的 Spring 组件。首次运行输出 `QL_PROBE_J2_V1`。仅修改该组件的版本标记，再次运行启动器。Maven 跳过了未修改的 `BaoZhengJinMis_DZPM` 和 `TPFrame`，重新编译了 `ZtbCustomMis_DZPM` 的 244 个源文件（含临时组件）。

可在启动命令前加 `MAVEN_OPTS="-verbose:class"` 检查 JVM 类来源。正常情况下，两个业务组件的加载路径应分别指向工作区中的 `BaoZhengJinMis_DZPM/target/classes/` 和 `ZtbCustomMis_DZPM/target/classes/`。

重启后 Spring 实际输出 `QL_PROBE_J2_V2`，没有输出 V1。登录页 `/TPFrame/customframe4bid/login_TP` 返回 HTTP 200。未执行登录后的业务操作。日志仍提示部门表数据缺失、TABLE_STRUCT 有空 tableid 和 Report 组件地址获取失败。

移除临时组件后，核心业务模块重新编译了原有的 243 个源文件。再次执行无源码改动的聚合编译，三个模块都报告 `Nothing to compile`。已确认测试源码及 class 文件均已移除。

## macOS 桌面版

双击 `~/Applications/QuickLauncher.app`。左侧可搜索模块名、项目目录和自定义别名，项目标题旁可改名、收藏。右上角依次为跟随系统、浅色、深色。选中应用行可切换日志，右侧按钮可打开目录、访问 Tomcat、启动、重启或停止。退出应用会停止它启动的服务。

状态根据 Maven 进程和 Tomcat 启动日志判断，运行中仅表示已观察到 Tomcat 连接器启动，不代表登录或业务接口验证通过。每个模块保留最近 600 行以内的进程输出，退出后清空。详细构建命令及模块边界见[技术架构](技术架构.md)。

### 菜单栏和快捷启动

- 点击红色关闭按钮或按 ⌘W 只隐藏主窗口，已启动的服务继续运行。点击菜单栏闪电图标，选择“打开主窗口”，或点击 Dock 图标即可恢复。
- 按 ⌥ Space 唤起快捷启动，支持搜索项目名、别名、模块路径和端口。使用 ↑ ↓ 选中，回车启动或重启，⇧ 回车停止。Esc、再次按快捷键或切换焦点可收起。
- 若菜单显示“快捷键不可用”，仍可从菜单栏打开快捷窗口。检查其他程序是否占用 ⌥ Space，释放后重新启动 QuickLauncher。
- ⌘Q 或菜单栏的退出选项会结束应用及其管理的服务。

### 搜索日志

按 ⌘F 或点日志工具栏的放大镜，在当前应用的日志快照内搜索。按字面匹配，忽略大小写。黄色标记所有匹配，橙色标记当前项。用 ↑ ↓ 或 Shift+回车、回车循环跳转。Esc 关闭。输入关键词后暂时固定已有日志，关闭后按原跟随状态继续。

### 手动添加项目

点击侧栏“添加项目”，选择或粘贴包含 pom.xml 的 Maven 应用目录，可选填显示名称。无需先在 IDEA 创建运行配置。请逐个添加能够运行 tomcat7:run 的应用模块。工作目录内按一级目录归组，外部模块单独列出。重新扫描时按真实路径合并，原项目文件不变。添加时仅校验目录及 POM，不执行构建。

### 编辑和删除项目

右键侧栏项目，选择“编辑项目”可修改显示名称。工作目录外单独添加的项目还可调整目录。选择“删除项目”并确认后，该组应用将从主窗口和快捷启动中移除。正在运行的应用须先停止。此操作只更新启动器配置，不删除项目文件。自动扫描的项目会保持隐藏，重新添加其中一个应用目录即可恢复自动发现。

### 按项目选择 JDK 和 Maven

在桌面版右键项目并选择“编辑项目”，也可点击应用列表上方的版本信息。JDK 和 Maven 可分别选择默认值、已发现的安装或自定义目录。JDK 支持 .jdk 包或 Contents/Home，Maven 选择包含 bin/mvn 的安装根目录。

同一项目的应用共用选择。保存后下次启动或重启生效，版本栏显示下次使用的环境。选回两项默认值即可恢复 JDK 8u201 和 ~/work/maven。切换 Maven 后应检查该安装的 conf/settings.xml 与用户 ~/.m2/settings.xml，仓库和镜像可能变化。独立命令行仍使用原默认值。
