# QuickLauncher 开发与 Agent 协作约定

适用于整个仓库。技术文档用中文 Markdown。先读[技术架构](技术架构.md)，再按任务查阅[界面规范](docs/ui-ux-spec.zh-CN.md)和[工程验证指南](docs/invariants.zh-CN.md)。

## 开始与收尾

1. 查看 `git status -sb`、`git diff` 和 `git diff --cached`，保留已有修改。涉及已安装应用时，先确认运行的版本、活动服务与配置位置。
2. 陈述假设、影响范围和可验证的完成条件。修复问题先复现，沿界面、IPC、Rust、子进程追到根因。能通过源码或临时样例确认的先自行验证。
3. 只改与目标直接相关的代码。共享逻辑只保留一份。清理本次产生的废弃引用和临时文件，避免无关格式化、依赖升级和预设扩展。
4. 按影响执行验证。交付说明列出实际结果、未测项和生效条件。仅在用户明确要求时提交、推送、发布或替换已安装版本，分别确认操作范围。

## 代码归属

| 改动 | 首先查看 | 需要一起检查 |
| --- | --- | --- |
| IDEA 发现、路径、命令 | `src/lib.rs`、`src/main.rs` | CLI 与桌面端的路径权限差异 |
| 本地依赖、运行环境 | `src/reactor.rs`、`src/toolchain.rs` | `src-tauri/src/tools.rs`、项目设置与实际子进程 |
| 模块、进程、日志 | `src-tauri/src/main.rs` | `ui/App.vue`、`ui/Quick.vue`、`ui/LogSearch.ts` |
| 项目持久化 | `src-tauri/src/projects.rs` | `ui/ProjectDialog.vue`、前端别名和收藏 |
| 主窗口、菜单栏、快捷键 | `src-tauri/src/desktop.rs`、`src-tauri/tauri.conf.json` | `ui/main.ts`、两个窗口的焦点与生命周期 |

- 业务规则归 Rust，原生窗口与授权归 Tauri，显示和交互归 Vue。主窗口与快捷窗口复用同一份服务状态和操作命令。调整 IPC 时核对命令注册、参数名、可空字段、返回值、错误与所有调用方。
- 模块 ID 必须能区分不同目录下的同名应用。显示名称、端口或当前高亮项不能代替操作目标。异步响应写回前核对模块及请求是否仍有效。
- 保留现有配置兼容性。读写 `projects.json` 时考虑旧版目录数组、缺少 `tools` 的对象和损坏文件。解析失败要保留原数据并反馈。别名、主题和收藏在 WebView 本地存储中，排查时分别检查。

## 不可越过的操作边界

- 发现项目、聚焦、刷新及轮询只读取必要信息。执行 Maven、打开外部程序、停止服务必须有明确的用户动作。使用分离的可执行路径与参数，禁止把输入拼成 shell 脚本。
- CLI 限定在工作目录内。桌面端允许显式添加的外部模块。启动前核对规范路径、POM 和工具可执行文件。不要因支持外部项目而放开任意路径执行。
- 只管理本实例创建的进程组。端口占用要报告冲突，不按端口、进程名或系统 Java 列表杀进程。禁止在持锁期间新增长时间等待或跨越异步挂起点。
- 从启动器移除项目仅更新启动器状态。不得删除项目目录，改写原始 POM、IDEA 配置或用户 Maven 设置。聚合 POM 放在 Web 模块的 `target/quicklauncher.xml`。
- 扫描结果、项目名和日志按不可信文本处理。禁止用 `v-html` 展示日志。新增 IPC、Tauri 插件或权限时说明用途、调用窗口和失败行为，避免向 WebView 暴露凭据或任意命令。
- 仓库公开。新增示例使用虚构项目与占位路径。提交前检查日志、截图、调试文件、私服地址和认证信息。禁止提交本机工作目录报告及构建产物。

## 维护

改变可见行为时同步更新 README 和对应规范。新增跨模块约束时记录可复现反例及验证方法。工具命令以仓库的 npm 脚本和两个 Cargo 清单为准。

本规范参考 [desktop-cc-gui 的协作约定](https://github.com/zhukunpenglinyutong/desktop-cc-gui/blob/385764b61f3aa4eec0ab763e01dc8374895cacb4/AGENTS.md)，针对 QuickLauncher 的 macOS、Vue 和 Maven 工作流编写。
