# 参与 QuickLauncher 开发

QuickLauncher 使用 Rust、Tauri 2、Vue 3 和 TypeScript。请先了解[模块职责](AGENTS.md)和[运行环境](README.md)。

## 准备环境

在 macOS 上准备 Xcode Command Line Tools、Rust 2024 edition 兼容工具链、Node.js 和 npm。运行真实业务服务另需可信 Maven 工程、JDK 和 Maven。使用仓库已有的锁文件，在根目录执行以下命令。

```sh
npm ci
npm run build
cargo test --locked
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

`npm run build` 执行 Vue 类型检查与 Vite 构建。两个 Rust 包需要分别验证。需要原生窗口时执行 `npm run app`，打开 `src-tauri/target/release/bundle/macos/QuickLauncher.app`。构建不会替换已安装应用。避免同时运行两个实例争抢快捷键。

## 提交改动

1. 缺陷报告写明 macOS、应用版本、触发入口、复现步骤、预期和实际结果。涉及构建时补充 JDK、Maven 版本及脱敏的最小 POM。使用临时工程复现，不要求提供客户代码。
2. 一个变更聚焦一个用户可观察的问题。按[工程验证指南](docs/invariants.zh-CN.md)选择检查项。修改界面时按[界面规范](docs/ui-ux-spec.zh-CN.md)检查键盘操作和两种主题。
3. 提交前检查差异及新增文件。依赖变化同步对应锁文件。不要提交 `node_modules/`、`dist/`、两个 `target/`、`src-tauri/gen/`、本地应用配置或业务日志。
4. PR 说明根因、行为变化和验证证据。涉及进程、配置或权限时写出失败后的恢复方式。报告实际测试覆盖，模拟 IPC、原生应用操作和真实服务验证分开描述。

## 一键发布

在仓库根目录执行。以下版本号仅为示例，**正式命令会推送 main、公开发布并替换本机应用**。

```sh
npm run release -- 0.2.1
```

也接受 `v0.2.1`。脚本只接受高于当前桌面版及 GitHub 最新正式版的三段版本号。CLI 核心包独立版本保持不变。

### 首次准备

- 使用 Apple 芯片 Mac，准备上文开发环境、Chrome 和 GitHub CLI，执行 `npm ci`。确保 Git 能推送到本仓库，`gh auth status` 显示有发布权限的账号，可访问 GitHub API 及附件下载地址。GitHub CLI 须能返回手动触发工作流的运行链接。确保有运行 Release 工作流的权限，Windows 构建使用仓库已配置的 Tauri 签名密钥。
- 保留原始 `~/.tauri/quicklauncher.key` 和 `~/.tauri/quicklauncher.key.pub`，私钥权限设为 `600`。脚本沿用本项目的无口令签名配置。不要把密钥写进仓库或发布附件。自动更新签名与 Apple 公证分别管理。
- 发布前在 `main` 审核并提交本次功能修改，确认本地领先远端的提交都可公开，工作区干净。先停止应用管理的服务，退出构建目录里的测试实例。允许保留一个从 `~/Applications` 启动的空闲实例。

### 演练与正式流程

```sh
npm run release -- 0.2.1 --dry-run
```

演练复制 Git 已跟踪文件的当前内容，复用本机依赖和密钥，真实运行测试、联网读取 GitHub 正式版、签名并挂载校验 DMG。产物在 `src-tauri/target/rehearsals/v0.2.1/`。演练仅验证本地 macOS 包，不触发远端 Windows 构建，不提交、不上传、不替换应用。演练包带有效签名，请勿分发。

正式发布依次执行以下步骤。

1. 核对远程仓库、分支、版本和密钥。更新桌面端 Tauri 配置、Cargo 清单和锁文件、README 下载和校验说明。
2. 运行发布测试、前端测试、两套 Rust 格式检查、Clippy 和测试，复用 `npm run app:update` 签名并验证临时安装，制作 DMG。正式附件保留在 `src-tauri/target/releases/v<版本号>/`。
3. 仅提交上述四个文件并推送。通过 Release 工作流在同一提交上构建 Windows x64 安装包，核对提交、构建结果及安装包校验值，将两端更新地址与签名合入 `latest.json`。创建指向该提交的草稿，核对八个附件的文件名、大小和 SHA-256 后发布为最新正式版。回读标签、公开下载和最新版本接口。
4. 核对安装路径及子进程，退出空闲实例，备份至 `~/Library/Application Support/QuickLauncher Backups/`，替换 `~/Applications/QuickLauncher.app` 并确认完成启动。

### 失败恢复

- 提交前失败会恢复仍与脚本改动一致的版本文件。先用 `git status` 和 `git diff` 检查，再修复重试。强制中断时手动检查这四个文件。
- 提交后失败保留提交和附件。用 `git log -1`、`git status -sb` 和 `gh release list` 核对进度。推送失败时补推原提交。Windows 构建或下载失败时检查对应的 Actions 运行，确认产物来自同一提交，补齐双端清单再公开。草稿不完整时按[发布验证清单](docs/invariants.zh-CN.md#自动更新与发布验证)补齐原附件并核对后再公开。禁止移动已发布标签或覆盖正式附件。
- 已公开但下载验证或安装失败时，先核验公开附件和签名，再按 README 从 DMG 安装。若替换失败且没有运行实例，脚本会尝试恢复旧版。若进程状态不明确，先退出应用，再从备份将 `QuickLauncher.app.bak` 恢复为 `QuickLauncher.app`。

## 安全反馈

发现凭据泄露或意外命令执行等风险时，请通过维护者提供的私密渠道联系。公开讨论仅描述影响和脱敏复现条件，不附密钥、完整配置、内网地址或客户日志。
