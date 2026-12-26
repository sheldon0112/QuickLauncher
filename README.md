# QuickLauncher

[开发协作约定](AGENTS.md) · [贡献指南](CONTRIBUTING.md) · [界面规范](docs/ui-ux-spec.zh-CN.md) · [工程验证指南](docs/invariants.zh-CN.md) · [技术架构](技术架构.md)

**QuickLauncher** 是一款面向 **macOS 与 Windows** 的轻量级 Java / Maven Tomcat 本地启动与管理工具（基于 Rust + Tauri 2 + Vue 3），同时提供桌面端与命令行（CLI）入口。无需打开重型 IDE，即可快速发现项目、按项目切换 JDK/Maven、自动聚合编译本地同级依赖并一键启停服务。

---

## 核心特性

- **双模项目发现**：自动扫描多个工作目录中的 IntelliJ IDEA Maven 启动配置（`.idea/workspace.xml`、`.idea/runConfigurations/*.xml`、`.run/*.xml` 中包含 `tomcat7:run` 的配置），同时支持**直接手动添加任意包含 `pom.xml` 的 Maven 应用目录**（无需在 IDEA 中预先导入）。
- **多线程剪枝极速扫描与缓存**：启动时优先加载本地缓存，后台多线程并行扫描并自动剪枝源码/构建/依赖目录，扫描中途可随时取消或调整目录设置。
- **修改本地组件免 `mvn install` 直接重启**：启动前自动解析 Web 模块依赖的同级本地 JAR 模块，在 `target/quicklauncher.xml` 生成临时聚合 POM，通过 Maven Reactor 按依赖顺序增量编译并拉起 Tomcat，不改写项目原始 `pom.xml`。
- **全局快捷启动与托盘常驻**：macOS 默认使用 **⌥ Space**、Windows 默认使用 **Ctrl+Alt+Space** 随时唤起悬浮搜索窗（支持在设置中心自定义热键与行为），支持按项目名、自定义别名、路径与端口秒搜并回车启停；关闭主窗口仅隐藏到菜单栏 / 系统托盘，托盘菜单实时展示运行中服务并支持打开浏览器、重启、停止与全部停止。
- **全局与项目级隔离 JDK / Maven**：可在设置中心指定全局默认 JDK 与 Maven，也可按项目独立覆盖，仅对对应子进程生效，不修改系统环境变量。
- **运行中服务总览与启动耗时**：点击左下角活动进程数可打开运行中服务总览并一键全部停止；模块卡片实时展示启动耗时，服务就绪通知同步附带耗时。
- **实时增量日志与站内检索**：单个运行周期内保留从启动初始到最新输出的全部运行日志（单行字节有界保护，清屏或重启时清空），支持分页增量拉取、虚拟滚动（暂停或搜索期间复制全部日志仅包含当前快照）、错误/警告自动着色、暂停/恢复跟随、一键复制全部或选中日志、右键清屏以及 **⌘F / Ctrl+F** 关键词高亮跳转。
- **严格进程组边界与双栈端口预检**：macOS 使用独立进程组、Windows 使用 Job Object 隔离整棵子进程树，只管理本实例创建的进程；启动前自动检测 IPv4/IPv6 端口冲突，外部占用时只读展示占用进程的进程名与 PID，绝不强杀。
- **应用内签名自动更新**：后台静默检查 GitHub Releases 最新正式版，下载前校验签名与服务空闲状态，一键更新重启。

---

## 下载与安装

启动 Java 项目需本机预先安装可用的 **JDK** 和 **Maven**。

| 平台 | 下载地址 | 校验文件 |
| --- | --- | --- |
| **macOS（Apple 芯片）** | [下载 v0.2.2 DMG（Apple 芯片）](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.2/QuickLauncher_0.2.2_aarch64.dmg) | [SHA-256 校验文件](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.2/QuickLauncher_0.2.2_aarch64.dmg.sha256) |
| **Windows（x64）** | [下载 v0.2.2 安装包（x64）](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.2/QuickLauncher_0.2.2_x64-setup.exe) | [SHA-256 校验文件](https://github.com/sheldon0112/QuickLauncher/releases/download/v0.2.2/QuickLauncher_0.2.2_x64-setup.exe.sha256) |

查看全部发布版本：[GitHub Releases](https://github.com/sheldon0112/QuickLauncher/releases/latest)

### macOS 安装步骤

1. 下载 DMG 与同名 SHA-256 校验文件，在下载目录执行校验并确认结果为 `OK`：
   ```sh
   shasum -a 256 -c QuickLauncher_0.2.2_aarch64.dmg.sha256
   ```
2. 双击 DMG，将 `QuickLauncher.app` 拖入「应用程序」目录（升级前请先停止服务并从菜单栏退出旧版；若旧版位于 `~/Applications`，请拖至该目录覆盖，避免双份共存）。
3. 推出磁盘映像，从安装目录打开应用。

> v0.2.2 使用临时签名，未经 Apple 公证。若 macOS 提示无法验证开发者，请先核对下载来源和 SHA-256 校验结果；确认信任后，可在「系统设置 → 隐私与安全性」中选择「仍要打开」。

### Windows 安装步骤

1. 下载 x64 安装包（用户目录安装，无需管理员权限）并按需核对 SHA-256。
2. 运行安装程序完成安装，启动后应用常驻系统托盘，支持应用内自动更新。

### 检查和安装更新

- 从桌面版 v0.2.0 起，每次打开应用会在后台静默检查 GitHub Releases 最新正式版；仅发现新版时，左上角标题旁才会显示更新图标。右键点击左上角 QuickLauncher 标题选择「检查更新」可手动触发。
- 发现新版后，请先停止所有运行中的服务，再点击「下载、安装并重启」。应用会校验更新包签名并在原位置替换自身；下载期间若有服务启动，安装会自动取消。请从已安装位置运行更新，勿直接在 DMG 内执行。
- v0.1.0 用户请手动下载安装上方的 v0.2.2 DMG，之后即可直接使用应用内自动更新。

---

## 桌面版使用指南

### 1. 配置扫描目录与 IDEA 路径

- 点击顶部 **「扫描管理 → 扫描设置」**，可添加多个工作目录并逐项启用、停用或移除，也可配置可选的 **IntelliJ IDEA 路径**（留空时自动探测；Windows 支持 `idea64.exe` 或安装目录，macOS 支持 `.app` 或可执行文件）。
- 首次启动默认启用 `~/work/epoint_project_jy`（Windows 为 `%USERPROFILE%\work\epoint_project_jy`）。
- **启动时自动扫描**默认开启：先展示上次缓存与手动登记项，再在后台并行刷新；关闭后仅加载缓存与手动登记项，随时可点击左下角「重新扫描」手动刷新。
- **扫描提示**展示缺失 `pom.xml`、损坏 XML 或越界路径等诊断，支持定位目录、复制原路径，以及逐条/批量「忽略」与「恢复」。

### 2. 添加、编辑与移除项目

- **手动添加**：点击侧栏「添加项目」，选择或粘贴任意包含有效 `pom.xml` 的 Maven 应用目录（非聚合父 POM），无需先在 IDEA 创建运行配置。
- **别名与收藏**：点击项目标题旁按钮可设置显示别名或收藏；侧栏「收藏」与「项目」分组支持独立折叠，搜索时临时展开匹配分组。
- **环境配置**：右键项目选择「编辑项目」或点击应用列表上方的环境信息，可为该项目单独指定 JDK 与 Maven（下次启动或重启生效）。
- **移除项目**：右键选择「删除项目」仅从启动器列表中移除（工作区项目会记入隐藏列表），**绝不删除本地项目文件**；重新添加该项目下的有效模块即可恢复自动发现。

### 3. 设置、快捷键与托盘行为

从主窗口左下角、快捷窗口右侧或菜单栏 / 托盘打开「设置」。点击「保存」应用更改。「恢复默认」只修改草稿，保存后才生效，不影响项目、别名、收藏和扫描目录。

- **通用**：登录自启、启动时隐藏主窗口默认关闭。退出时如有活动服务，默认提示确认。可关闭自动检查更新，仍可手动检查。
- **快捷启动**：点击快捷键输入框，按 Ctrl、Alt 或系统键搭配字母或空格，可额外使用 Shift。支持全部、当前项目、收藏项目和运行中应用四种范围，按当前项目优先、收藏优先或名称排序。可让运行中应用的默认操作改为查看日志或打开网页，也可保留搜索词、取消执行成功或失焦时自动收起。
- **外观与日志**：可调整主题、日志字号（10–24 px）、换行、高亮及筛选。警告按 WARN 识别，错误按 ERROR、Exception 和 FAILURE 识别。搜索范围随筛选变化，「复制全部日志」仍复制当前快照的全部行。
- **通知**：可分别关闭启动成功、启动失败、异常退出通知。通知只含应用名，实际显示取决于系统通知权限。

下表列出默认快捷键。

| 操作 | macOS | Windows |
| --- | --- | --- |
| 打开设置 | `⌘ ,` | `Ctrl + ,` |
| 唤起 / 收起快捷启动窗 | `⌥ Space` | `Ctrl + Alt + Space` |
| 快捷窗内选择与执行 | `↑` / `↓` 选择，`↵` 启动/重启，`⇧↵` 停止 | 同左 |
| 日志区关键词搜索 | `⌘ F`（`↑`/`↓`/`↵` 跳转，`Esc` 关闭） | `Ctrl + F` |
| 隐藏主窗口（服务继续运行） | 关闭窗口或 `⌘ W`（菜单栏 / Dock 恢复） | 关闭窗口（托盘左键或右键恢复） |
| 退出应用并停止全部服务 | `⌘ Q` 或菜单栏「退出」 | 托盘右键「退出」 |

> 若菜单提示“快捷键不可用”，可从菜单栏 / 托盘打开设置并改用其他组合。注册新组合失败时保留原快捷键。

### 4. 修改本地源码后重启（Maven Reactor 聚合）

修改同级业务模块源码后，只需在启动器中点击「重启」（或停止后重新启动），无需打开 IDEA、执行 `mvn install` 或手动拷贝 JAR：

1. 启动前递归查找 Web 模块同级的本地 JAR 工程（目录名与 `artifactId` 一致，且 `groupId`、`version` 匹配，支持继承父坐标）。
2. 在 Web 模块的 `target/quicklauncher.xml` 生成聚合 POM，由 Maven Reactor 按依赖顺序执行 `compile` 与 `org.apache.tomcat.maven:tomcat7-maven-plugin:2.2:run`。
3. 未匹配到本地组件时，自动回退为直接执行 `tomcat7:run`。

> 说明：聚合解析当前仅检查直接声明在 `<dependencies>` 中的默认、`compile` 与 `runtime` 依赖，不解析属性表达式、`<dependencyManagement>` 或 `<profile>`；未匹配项仍交由 Maven 正常解析。

---

## 命令行版（CLI）

核心 Rust 库同时提供独立 CLI，限定在默认工作目录内运行（不读取桌面端的隐藏与忽略规则）：

```sh
cargo build --release
./target/release/quicklauncher scan
./target/release/quicklauncher start '示例项目/WebApp'
```

日志直接输出到终端，按 `Ctrl+C` 停止。**仅启动可信工程**，Maven 会执行目标工程定义的构建逻辑。

---

## 从源码构建与发布

```sh
# 安装前端依赖并验证构建与测试
npm ci
npm run test:ui
cargo test --locked
cargo test --locked --manifest-path src-tauri/Cargo.toml

# 打包本机桌面应用
npm run app        # macOS (.app)
npm run app:win    # Windows (NSIS)
```

维护者在完成[发布环境准备](CONTRIBUTING.md#一键发布)后，可执行以下命令一键发布正式版（演练请追加 `--dry-run`）：

```sh
npm run release -- <版本号>
```

---

## 常见问题与行为说明

- **端口解析与冲突**：启动前读取模块 `pom.xml` 的 `maven.tomcat.port`（支持同文件属性引用）；若端口继承自父 POM 或 Profile，模块仍可正常启动，端口由 Maven 决定。同端口重启允许本实例进程组内子进程监听，外部进程占用时拒绝启动并保留原服务。
- **状态含义**：「运行中」表示已观测到 Tomcat 连接器启动日志，不代表业务接口全部就绪；「进程组残留」表示组长进程已退出但仍有子进程存活，可直接点击停止清理。
- **日志安全与容量**：日志仅作为纯文本与 `<mark>` 高亮渲染（不使用 `v-html`），单个运行周期内保留全部日志直至清屏或重启，单行上限 16KB。
- **目录与配置边界**：移除项目、忽略提示或调整扫描目录均只更新启动器自身配置，不修改或删除任何项目源码、`pom.xml`、`.idea` 配置或用户 Maven `settings.xml`。
