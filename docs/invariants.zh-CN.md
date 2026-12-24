# QuickLauncher 工程验证指南

按影响选取检查项。下表中的手动场景是验收要求，不能计入自动测试通过数。

## 选择验证范围

| 修改范围 | 最小检查 |
| --- | --- |
| 纯文档 | 校对命令、路径、链接和差异，单独检查未跟踪文件 |
| Rust 核心或 CLI | 根包格式、测试和 Clippy。共享接口变化同时检查桌面包 |
| Tauri、IPC 或持久化 | 桌面包测试和 Clippy，核对主窗口与快捷窗口，必要时使用临时配置做升级测试 |
| Vue 或样式 | `npm run build`，按[界面规范](ui-ux-spec.zh-CN.md)回放受影响操作 |
| 原生窗口、快捷键或打包 | `npm run app`，在 macOS 打开本次产物并核对窗口、服务和退出行为 |

在仓库根目录执行。首次准备前端依赖用 `npm ci`。若缺少 `dist/`，先构建前端。

```sh
npm run build
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
git diff --check
git diff --cached --check
```

## 现有自动测试

| 包 | 测试名 | 覆盖内容 |
| --- | --- | --- |
| 核心 | `only_maven_tomcat_goals` | 筛选 IDEA Maven 目标与 XML 转义 |
| 核心 | `follows_sibling_dependencies_once`、`rejects_incompatible_coordinates` | 同级依赖递归去重、坐标不匹配 |
| 核心 | `selects_only_child_environment` | 检查工具路径和子进程环境 |
| 桌面 | `removes_only_launcher_records` | 旧配置、同名前缀、保留原 POM 与扫描隐藏 |
| 桌面 | `tool_selection_is_scoped_and_resettable` | 环境按项目保存、隔离及恢复默认 |

测试名变更时同步更新。使用过滤参数时检查实际执行数量。当前 npm 脚本仅包含构建与打包，类型检查不覆盖界面行为。

## 手动回归场景

优先使用可丢弃的样例工程和端口。每项记录输入、实际结果和清理情况。不要借用用户正在运行的服务做破坏性验证。

| 场景 | 操作 | 必须保持的行为 |
| --- | --- | --- |
| 同名模块 | 两个项目使用相同模块名，一个项目启动后刷新并切换 | 选择、日志、端口与停止目标各自正确 |
| 端口被占 | 用独立测试进程占用目标端口再启动 | 启动器报告冲突，外部进程仍运行 |
| 项目移除 | 右键非当前项目，依次尝试取消、运行中移除、停止后确认、重新扫描及重新添加 | 取消无副作用，运行中拒绝移除，确认后两个窗口均不再列出，原文件内容不变 |
| 日志定位 | 上滑后持续追加超过 600 行，搜索含点号的关键词和同一行多次匹配，切换模块 | 阅读位置稳定，跳转可循环，旧响应不串到新模块 |
| 环境切换 | 为项目 A 切换工具，项目 B 保持默认，重开应用后分别启动 | 检查实际命令和日志。版本查询成功只能证明工具可运行 |
| 本地组件 | 在临时组件中输出 V1，改为 V2 后重启，再无修改重启；另测编译失败 | 核对实际执行版本、类来源及编译范围。构建失败不得继续启动旧代码 |
| 窗口生命周期 | 关闭主窗口，在其他应用前台按 ⌥ Space，从菜单栏恢复，最后明确退出 | 隐藏期间进程存活，快捷窗口不重复触发，退出后自有进程释放端口 |

## 交付证据

- 日志现有保留策略见 `src-tauri/src/main.rs` 的 `pump`。验证自动跟随时需要让缓冲区真正发生淘汰。
- 性能结论须在相同机器和输入下比较。分开记录扫描、编译、连接器启动和首次 HTTP 响应耗时。
- 打包后核对实际打开的路径。可用 `codesign --verify --deep --strict src-tauri/target/release/bundle/macos/QuickLauncher.app` 检查本地签名。Apple 公证需另行核实。

参考 [desktop-cc-gui 工程验证指南](https://github.com/zhukunpenglinyutong/desktop-cc-gui/blob/385764b61f3aa4eec0ab763e01dc8374895cacb4/docs/invariants.zh-CN.md)。
