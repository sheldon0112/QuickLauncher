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

## 安全反馈

发现凭据泄露或意外命令执行等风险时，请通过维护者提供的私密渠道联系。公开讨论仅描述影响和脱敏复现条件，不附密钥、完整配置、内网地址或客户日志。

参考 [desktop-cc-gui 贡献指南](https://github.com/zhukunpenglinyutong/desktop-cc-gui/blob/385764b61f3aa4eec0ab763e01dc8374895cacb4/CONTRIBUTING.md)。
