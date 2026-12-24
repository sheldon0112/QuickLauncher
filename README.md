# QuickLauncher

[开发协作约定](AGENTS.md) · [贡献指南](CONTRIBUTING.md) · [界面规范](docs/ui-ux-spec.zh-CN.md) · [工程验证指南](docs/invariants.zh-CN.md) · [技术架构](技术架构.md)

QuickLauncher 在 macOS 与 Windows 上发现 IDEA 的 Maven 启动配置，支持从桌面或命令行启动 Tomcat。

## 下载并安装桌面版

- **macOS（Apple 芯片）**：[下载 v0.2.1 DMG（Apple 芯片）](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.1/QuickLauncher_0.2.1_aarch64.dmg) · [查看最新版本](https://github.com/sheldon0112/QuickLauncher/releases/latest)
- **Windows（x64）**：[下载 v0.2.1 安装包（x64）](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.1/QuickLauncher_0.2.1_x64-setup.exe) · [SHA-256 校验文件](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.1/QuickLauncher_0.2.1_x64-setup.exe.sha256)（用户目录安装，支持应用内自动更新）

启动 Java 项目还需要本机安装 JDK 和 Maven。

1. macOS 下载 DMG 和同一版本的 [SHA-256 校验文件](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.1/QuickLauncher_0.2.1_aarch64.dmg.sha256)。在下载目录运行 `shasum -a 256 -c QuickLauncher_0.2.1_aarch64.dmg.sha256`，确认结果为 `OK`。
2. 双击 DMG，将 QuickLauncher 拖到「应用程序」。升级前先停止服务并从菜单栏退出旧版。若旧版位于 `~/Applications`，请拖到该目录替换，避免安装两份。
3. 推出磁盘映像，从安装目录打开 QuickLauncher。进入「扫描管理」设置项目目录，右键项目选择「编辑项目」配置 JDK 和 Maven。

v0.2.1 使用临时签名，未经 Apple 公证。若 macOS 提示无法验证开发者，请先核对下载来源和校验结果。确认信任后，可在「系统设置 → 隐私与安全性」中选择「仍要打开」。

### 检查和安装更新

从桌面版 v0.2.0 起，每次打开应用时会在后台检查 GitHub Releases 的最新正式版。仅发现新版时，左上角 QuickLauncher 旁才会出现下载图标。点击图标可重新查看更新提示。右键点击 QuickLauncher 标题，选择「检查更新」可手动检查。自动检查失败不会打断启动，手动检查会显示错误。

发现新版后，先停止所有服务，再点击「下载、安装并重启」。应用会校验更新包签名并在原位置替换自身。下载期间若有服务启动，安装会取消，服务继续运行。请从已安装的应用更新，勿直接在 DMG 内运行。

v0.1.0 用户请手动下载安装上方的 v0.2.1 DMG。此后可在应用内升级，无需单独下载更新归档、签名文件或更新清单。

### 维护者发布

完成[发布环境准备](CONTRIBUTING.md#一键发布)后，执行 `npm run release -- <版本号>` 可打包签名、更新本文下载地址、推送版本提交、公开 GitHub Release 并替换本机应用。仅演练时追加 `--dry-run`。

## 从源码运行命令行版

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

## 桌面版使用说明（macOS / Windows）

点击左侧「收藏」或「项目」标题可分别折叠和展开。搜索时临时展开匹配分组，清空搜索后恢复原状。左侧可搜索模块名、项目目录和自定义别名，项目标题旁可改名、收藏。右上角依次为跟随系统、浅色、深色。选中应用行可切换日志，右侧按钮可打开目录、访问 Tomcat、启动、重启或停止。退出应用会停止它启动的服务。

状态根据 Maven 进程和 Tomcat 启动日志判断，运行中仅表示已观察到 Tomcat 连接器启动，不代表登录或业务接口验证通过。每个模块保留最近 600 行以内的进程输出，退出后清空。详细构建命令及模块边界见[技术架构](技术架构.md)。

### 菜单栏 / 系统托盘和快捷启动

- 关闭主窗口（或 macOS ⌘W）只隐藏主窗口，已启动的服务继续运行。macOS 可从菜单栏或 Dock 恢复，Windows 可左键单击系统托盘图标或右键菜单「打开主窗口」恢复（再次双击桌面图标也会唤起已有实例）。
- 按 **⌥ Space**（macOS）或 **Ctrl+Alt+Space**（Windows）唤起快捷启动，支持搜索项目名、别名、模块路径和端口。使用 ↑ ↓ 选中，回车启动或重启，⇧ 回车停止。Esc、再次按快捷键或切换焦点可收起。
- 若菜单显示“快捷键不可用”，仍可从菜单栏/托盘打开快捷窗口。检查其他程序是否占用快捷键，释放后重新启动 QuickLauncher。
- ⌘Q（macOS）或菜单栏/托盘的退出选项会结束应用及其管理的服务。

### 搜索和清空日志

在日志输出区右键选择「清屏」，或点击工具栏的垃圾桶，可清空当前模块的日志并恢复跟随新输出。其他模块的日志和运行中的服务不受影响。

按 **⌘F**（macOS）或 **Ctrl+F**（Windows）或点日志工具栏的放大镜，在当前应用的日志快照内搜索。按字面匹配，忽略大小写。黄色标记所有匹配，橙色标记当前项。用 ↑ ↓ 或 Shift+回车、回车循环跳转。Esc 关闭。输入关键词后暂时固定已有日志，关闭后按原跟随状态继续。

### 手动添加项目

点击侧栏“添加项目”，选择或粘贴包含 pom.xml 的 Maven 应用目录，可选填显示名称。无需先在 IDEA 创建运行配置。请逐个添加能够运行 tomcat7:run 的应用模块。工作目录内按一级目录归组，外部模块单独列出。重新扫描时按真实路径合并，原项目文件不变。添加时仅校验目录及 POM，不执行构建。

### 编辑和删除项目

右键侧栏项目，选择“编辑项目”可修改显示名称。工作目录外单独添加的项目还可调整目录。选择“删除项目”并确认后，该组应用将从主窗口和快捷启动中移除。正在运行的应用须先停止。此操作只更新启动器配置，不删除项目文件。自动扫描的项目会保持隐藏，重新添加其中一个应用目录即可恢复自动发现。

### 按项目选择 JDK 和 Maven

在桌面版右键项目并选择“编辑项目”，也可点击应用列表上方的版本信息。JDK 和 Maven 可分别选择默认值、已发现的安装或自定义目录。JDK 支持 .jdk 包或 Contents/Home，Maven 选择包含 bin/mvn 的安装根目录。

同一项目的应用共用选择。保存后下次启动或重启生效，版本栏显示下次使用的环境。选回两项默认值即可恢复 JDK 8u201 和 ~/work/maven。切换 Maven 后应检查该安装的 conf/settings.xml 与用户 ~/.m2/settings.xml，仓库和镜像可能变化。独立命令行仍使用原默认值。

### 自动发现、项目登记与扫描管理

打开「扫描管理 → 扫描设置」，可添加多个工作目录、单独启用或停用、移除目录，或重新添加默认目录，也可按需配置自定义的 **IntelliJ IDEA 路径**（留空时自动探测；Windows 支持选择 `idea64.exe` 或安装目录，macOS 支持 `.app` 或可执行文件）。首次使用和旧版升级默认启用 `~/work/epoint_project_jy`（Windows 为 `%USERPROFILE%\work\epoint_project_jy`）。保存目录变更后会立即刷新。取消所有目录的勾选可只使用手动登记的应用。移除扫描目录不会删除文件、删除手动登记或停止运行中的服务。

- **启动时自动扫描** 默认开启。启动时先显示上次发现的模块和手动登记项，再在后台刷新启用的目录。可以在等待期间选择模块和查看日志。后台刷新只发现项目，不启动服务。
- **关闭自动扫描** 后，启动时只读取缓存和手动登记项，不遍历 IDEA 配置。点击左下角「重新扫描」获取新增、移除和配置变化。首次无缓存时也可用此按钮建立缓存。
- **目录与分组** 按模块真实路径去重。不同工作目录下的同名项目分开管理，悬停可查看路径。自动发现会跳过已隐藏的项目，重新添加该项目的有效模块可恢复自动发现。
- **缓存范围** 仅包含已启用目录、自动发现的模块路径和端口。缓存不保存进程或日志。启用目录集合变化时旧缓存失效。启动服务时仍检查实际模块路径、POM、端口和工具。

点击顶部「扫描管理」。数字表示本轮未忽略的提示数。所有提示均已忽略时，仍可进入此窗口。

- **扫描提示** 显示问题类型和完整路径。点击「在 Finder 中显示」选中目标，路径不存在时定位最近仍存在的上级目录。「复制路径」始终复制提示中的原路径。
- **忽略** 仅隐藏该路径的同类提示，可逐条或批量操作。规则保存在启动器的 `projects.json`，重启后仍有效。不会改写 IDEA 配置、移动文件或阻止项目发现。
- **已忽略** 可逐条或全部恢复。修复目录后重新扫描，有效模块会正常出现。标记为「本轮未发现此问题」的规则仍可移除，恢复时不会制造新的提示。

命令行扫描独立运行，不使用桌面端的隐藏和忽略设置。

### 扫描与启动异常

- 默认工作目录不存在时，桌面端仍可添加、编辑和移除外部应用。打开「扫描管理」的「扫描提示」查看缺失路径或损坏的 XML，修复后重新扫描。CLI 仍要求工作目录存在。
- 只改名称或迁移外部应用目录会保留原有 JDK 和 Maven。打开快捷窗口后，等列表和状态加载完成再按回车。
- 启动前重新读取模块 POM 中的 `maven.tomcat.port`，支持数字和当前 POM 内的属性引用。没有声明该属性，或引用了当前 POM 未定义的属性时，项目仍可添加和启动，端口由 Maven 确定。启动器不解析完整的 Maven 有效模型，父 POM、Profile 或命令行覆盖的端口可能与预检不同。
- 同端口重启允许本次启动的 Maven 进程组内 Java 子进程监听。预检遇到配置错误、外部占用或无法确认监听归属时保留原服务。停止失败时可查看日志并重试。启动器只停止本次运行创建的进程组。
- 修改 POM 后启动或重启，主窗口和快捷搜索会随状态刷新同步本次启动解析到的端口，无需重新扫描。并发启动只检查运行实例、已预留的目标端口和系统监听情况。
- 快捷窗口恢复加载后自动清除加载错误。启动、重启或停止失败的提示会保留，便于查看原因。
- 「进程组残留」表示组长已退出但子进程仍在运行，可用停止按钮清理。「状态查询异常」表示暂时无法确认进程状态，可查看日志。相同问题持续期间只记录一次。
