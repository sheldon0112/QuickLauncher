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
npm run test:ui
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
| 核心 | `resolves_nested_idea_modules_bom_and_detects_missing_and_outdated`、`merges_nested_idea_misc_xml_and_handles_non_utf8_pom`、`deep_bom_truncation_does_not_poison_shallow_cache`、`respects_scope_root_and_filters_classifier_and_non_jar_type`、`module_plan_batches_safe_poms_and_falls_back_on_nested_or_duplicate_ga`、`rejects_mismatched_version_coordinates`、`resolves_local_repository_priority_and_ignores_comments` | IDEA 多级模块清单合并、非 UTF-8 POM 容错、嵌套子模块、BOM 拓扑分层与深度截断防污染、安全批量 `-pl` 与嵌套/重复坐标回退、工作目录边界与 classifier 过滤、本地仓库优先级、缺失与源码/POM 更新增量判定及噪音过滤 |
| 核心 | `selects_only_child_environment` | 检查工具路径和子进程环境 |
| 桌面 | `removes_only_launcher_records` | 旧配置、同名前缀、保留原 POM 与扫描隐藏 |
| 桌面 | `tool_selection_is_scoped_and_resettable` | 环境按项目保存、隔离及恢复默认 |
| 核心 | `partial_scan`、`resolve_port`、`inherited_port_keeps_module_available` | 损坏配置与正常配置并存，忽略端口注释，解析本地属性并拒绝循环，继承属性交给 Maven |
| 桌面 | `hidden_projects_emit_no_diagnostics`、`ignore_restore_and_rediscover` | 隐藏项目内的损坏配置不再提示，重复配置去重。重读规则后提示仍被忽略，补齐 POM 后模块可用 |
| 桌面 | `ignores_are_scoped_and_fail_closed`、`locate_and_copy_exact_path` | 同路径不同类别、批量恢复、损坏配置与过期目标，定位祖先及中文路径复制。以测试进程接收复制内容，不改系统剪贴板 |
| 桌面 | `multiple_scan_roots`、`scan_settings_round_trip` | 多目录同名隔离、隐藏及离线目录，旧配置默认值、开关与目录开关持久化、别名路径去重 |
| 桌面 | `cached_start_then_refresh`、`cache_boundary_and_manual_registration` | 冷启动、缓存不触发发现、增删合并、缓存损坏和越界路径、隐藏项与手动登记隔离 |
| 桌面 | `active_module_survives_background_refresh` | 刷新期间保留正在处理的模块与日志，任务结束后可移除 |
| 桌面 | `external_without_workspace` | 缺少默认目录时登记、迁移、重读设置和移除 |
| 桌面 | `scan_keeps_modules_with_unknown_or_invalid_ports` | 继承端口和无效端口均保留模块，仅无效端口产生扫描提示并阻止启动 |
| 桌面 | `lifecycle`、`pipeline_aborts_on_build_failure_and_supports_skip_mode`、`pipeline_survives_refresh_restart_precheck_failure_and_supports_stop`、`transition_window_blocks_restart_and_allows_stop_all`、`pump_ignores_tomcat_signals_and_failure_keywords_while_building`、`owned_listener`、`wrapped_listener`、`wildcard_exclusive_and_shared_listeners_handle_restart_and_conflict`、`windows_restart_lifecycle_with_wildcard_listener` | 端口变更、多阶段依赖构建衔接、构建中高频刷新与预检失败恢复、阶段切换过渡态拒绝重启并支持 `stop_all`、构建期日志防误报、构建失败中止不启动旧代码、跳过依赖直启、组长和同组子进程监听、Windows 通配地址（`0.0.0.0` / `[::]`）独占（`os error 10013`）及共享监听下的同端口重启、混合占口过滤、外部占口溯源与完整启动/重启/停止链路、外部监听拒绝、预检拒绝不写聚合文件、过期重启、慢停止期间可查询、损坏配置保留 |
| 桌面 | `leader_exits_first`、`escalates_after_timeout` | 组长先退出、信号失败和超时回收 |
| 桌面 | `overlapping_starts_ignore_scan_port`、`restart_reserves_live_and_target_ports` | A 的端口改动后 B 可使用旧扫描端口，重启时仍保护旧实例与预留目标 |
| 桌面 | `residual_group_logs_once`、`query_failure_is_not_startup_failure` | 组长先退出、状态查询失败、重复轮询诊断去重、原实例可停止 |
| 桌面 | `incremental_snapshot_retains_initial_lines_and_handles_clear`、`pump_micro_batch_detects_signals_and_retains_all_lines`、`copy_text_writes_multiline_utf8` | 单周期保留超过 600 行的全部初始与增量日志、每页最多 2048 行，log_end 指向已返回页尾，log_more 表示仍需补拉。includeLogs 为 false 时仅返回状态，避免暂停期间反复传输累积日志。验证清屏重置 epoch，以及多行 UTF-8 日志剪贴板写入 |
| Vue | `tests/windows.mjs` | 延迟工具响应、重新唤起快捷窗口、A → B → A 的旧日志、状态和错误，重新扫描保留当前启动错误，切换模块后忽略旧操作错误。双窗口端口同步、快捷窗口加载恢复、保留操作失败、停止残留实例。侧栏分组独立折叠和搜索恢复，右键取消清屏及按模块清屏。十万行分页时检查 DOM 数量、跨页命中的实际位置及复制顺序，暂停后模拟 300 次状态轮询并验证游标不变，切换模块时丢弃旧尾页。超过 600 行保留初始日志、工具栏与右键复制全部/选中日志及失败反馈、暂停与恢复跟随图标切换。扫描管理单条及批量操作、恢复入口与写入失败 |
| Vue | `tests/windows.mjs` 扫描设置与缓存场景 | 目录增删、停用、关闭自动扫描、手动刷新、刷新失败回退、双窗口选择保护 |

测试名变更时同步更新。使用过滤参数时检查实际执行数量。桌面进程测试使用 macOS 自带工具和 Python 3。`npm run test:ui` 包含构建，使用本机 Chrome 和模拟 IPC，不验证原生快捷键和 WebKit。

## 手动回归场景

优先使用可丢弃的样例工程和端口。每项记录输入、实际结果和清理情况。不要借用用户正在运行的服务做破坏性验证。

| 场景 | 操作 | 必须保持的行为 |
| --- | --- | --- |
| 目录与缓存 | 使用两个含同名模块的临时工作目录，重开并对比缓存与全量发现，切换启动开关 | 两个项目独立，关闭后新增模块须手动刷新才出现。记录相同工作区加载阶段耗时，区分窗口启动总时长 |
| 扫描管理 | 临时工程制造两个缺少 POM 的目录，忽略后重开，恢复后隐藏所属项目，再重新添加 | 模块列表不因忽略变化，隐藏项目不再报警。定位缺失路径时 Finder 选中上级，复制内容仍是原路径 |
| 同名模块 | 两个项目使用相同模块名，一个项目启动后刷新并切换 | 选择、日志、端口与停止目标各自正确 |
| 端口被占 | 用独立测试进程占用目标端口再启动 | 启动器报告冲突，外部进程仍运行 |
| 项目移除 | 右键非当前项目，依次尝试取消、运行中移除、停止后确认、重新扫描及重新添加 | 取消无副作用，运行中拒绝移除，确认后两个窗口均不再列出，原文件内容不变 |
| 日志定位 | 上滑后持续追加超过 600 行，搜索含点号的关键词和同一行多次匹配，复制选中与全部日志，切换模块 | 初始日志完整保留、阅读位置稳定、暂停与恢复图标清晰、复制内容与日志一致、跳转可循环、旧响应不串到新模块 |
| 环境切换 | 为项目 A 切换工具，项目 B 保持默认，重开应用后分别启动 | 检查实际命令和日志。版本查询成功只能证明工具可运行 |
| 本地组件 | 在临时组件中输出 V1，改为 V2 后重启，再无修改重启；另测编译失败 | 核对实际执行版本、类来源及编译范围。构建失败不得继续启动旧代码 |
| 窗口生命周期 | 关闭主窗口，在其他应用前台按 ⌥ Space，从菜单栏恢复，最后明确退出 | 隐藏期间进程存活，快捷窗口不重复触发，退出后自有进程释放端口 |

## 交付证据

- 日志现有保留策略见 `src-tauri/src/main.rs` 的 `Output` 与 `pump`（单周期完整保留，清屏或重启时清空）。验证自动跟随时需核对上滑暂停与滚回恢复后的增量补齐。
- 性能结论须在相同机器和输入下比较。分开记录扫描、编译、连接器启动和首次 HTTP 响应耗时。
- 打包后核对实际打开的路径。可用 `codesign --verify --deep --strict src-tauri/target/release/bundle/macos/QuickLauncher.app` 检查本地签名。Apple 公证需另行核实。

### 本地依赖回归检查

- `isolates_same_gav_across_worktrees` 用两份同坐标工程按 A → B → A 安装。用 `javap -constants` 核对每次的来源，无改动再次启动应为零构建。`unattributed_replacement_reinstalls_local_jar` 覆盖无来源记录的旧仓库在建立基线之后被外部替换。
- `shared_artifact_rejects_overlapping_writers_and_allows_readers` 检查不同 Web 同时写入一个产物会被拒绝，多个只读计划可以并存。`stale_plan_cannot_acknowledge_shared_updates` 在预检后和提交前替换上游 JAR，应拒绝过期记录并保留下游重建计划。
- `inherited_management_uses_child_project_version`、`managed_classifier_type_and_scope`、`child_dependency_overrides_parent` 核对父子项目版本不同、分类器和类型不同、继承测试作用域及子项目覆盖父依赖时的最终安装范围。
- `pom_resource_exclusion_requires_clean` 只修改模块 POM 排除旧资源，必须安排清理。真实构建后用 `jar tf` 确认旧文件消失。核对聚合安装含 `-pl` 及目标坐标，临时仓库中不应新增 `local/quicklauncher-deps*`。
- `repository_preserves_xml_entities` 验证路径中的预定义实体、十进制和十六进制字符引用以及 CDATA。用 Maven 调试输出对照实际仓库路径。
- `pipeline_survives_refresh_restart_precheck_failure_and_supports_stop` 让模拟 Maven 收到 TERM 后等待放行，分别执行全部停止及退出清理，验证进程退出前无法再次获取锁，退出后可获取。持久残留场景也须保持锁。

- `shared_install_invalidates_other_web_downstream` 先让 A 安装共享组件，再启动 B，检查 B 的下游被重编译。用 `parent_and_imported_bom_invalidate_only_consumers` 确认父 POM 和导入 BOM 的变更只影响使用它们的模块。
- `explicit_management_beats_import_in_either_order` 交换显式版本与导入 BOM 的顺序，均应选显式版本。移除显式版本后应选首个声明该依赖的 BOM。
- `only_used_broken_poms_block_launch` 分别损坏已引用、无关及已移除模块的 POM。核对相关错误路径及首次扫描可读取坐标时的诊断。
- `added_old_source_detected_even_from_empty_baseline` 在已记录的空目录添加旧时间戳文件，确认产生构建计划。
- `build_lock_protects_pending_and_rejects_stale_plans` 验证另一计划不能提交或覆盖持锁者的记录。实际用两个进程启动同一模块，检查后发请求被拒绝、原记录不变、锁释放后可重试。
- `builds_provided_with_own_and_inherited_revision` 覆盖编译期依赖和模块、父 POM 定义的版本占位符。
- `deletion_rename_and_failed_rebuild_preserve_last_success` 验证删除 Java 文件、重命名 XML、跨两级传播清理和失败重试。安装前写入 Web 模块的 `target/quicklauncher-sources.pending`，全部安装成功才替换文件清单并移除待重试记录。跳过依赖时不更新记录。
- 连续重启时让旧构建在收到停止信号后读取聚合 POM，应仍能看到旧内容。预检仅生成内存中的 XML，旧进程停止后才原子写入。
- 在隔离 Maven 仓库中修改上游常量，用 `javap -constants` 核对下游新值。删除类和重命名资源后，用 `jar tf` 确认旧条目消失。破坏接口后应中止，修复后重试，再次启动应无构建步骤。
- 让同坐标不同版本的两个 JAR 依次依赖另一个可合批的上游 JAR，检查安装计划从上游开始，拆步后仍保持依赖顺序。
- 在工作区外层 IDEA 清单中同时列出两个项目，移除当前项目的同名组件。CLI 和桌面端都应隔离平行项目。桌面端使用最深的启用扫描根，一级 Web 和聚合根保留同级组件。
- 用户仓库路径展开后为空或仍含占位符时，检查全局配置和默认仓库的回退顺序。构建管道的尾行即使在服务阶段才读到，也只能追加日志。

## 自动更新与发布验证

按[一键发布](../CONTRIBUTING.md#一键发布)执行。修改发布脚本后运行 `node --test tests/release.mjs`，再用高于当前版本的测试版本执行 `npm run release -- <版本号> --dry-run`。确认历史版本说明不变，附件齐全，工作区版本及本机应用未变化。演练不覆盖远端写入和本机真实替换。

- 快捷窗口在下载期间启动服务时，安装必须取消。停止服务后可重试。不得在服务操作或更新期间长时间持有服务表锁。
- 旧版、同版本和预发布版不提示安装。若确认后最新标签发生变化、签名绑定的版本与清单不符或归档被修改，禁止重启。
- 发布 Apple 芯片版时同步修改 `src-tauri/Cargo.toml` 和 `src-tauri/tauri.conf.json` 的版本号并更新锁文件。使用原始签名密钥对 `~/.tauri/quicklauncher.key` 和对应的 `.pub` 文件，私钥只允许所有者读取和写入，需单独安全备份。禁止提交或上传私钥。普通开发使用 `npm run app`，无需私钥。
- 执行 `npm run app:update`，再执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml -- --ignored`。联网测试读取 GitHub 公开版本，安装测试使用回环地址和临时应用副本，检查版本签名、篡改拒绝与正常替换。
- 获得发布授权后，在同一份 `v<版本号>` GitHub Release 草稿中上传 `src-tauri/target/releases/v<版本号>/` 下的 `latest.json`、`QuickLauncher.app.tar.gz` 和 `QuickLauncher.app.tar.gz.sig`，以及手动下载安装用的 DMG 和校验文件。另核对 Windows x64 的 EXE、签名和 SHA-256 校验文件。确认八个附件齐全，清单的两个平台与各自签名文件和下载地址一致，再发布为最新正式版。发布后使用上一版在独立安装目录验证升级与重启。

## 设置回归

- `cargo test --manifest-path src-tauri/Cargo.toml preferences::tests` 与 `desktop::tests::startup_creates_only_main_and_quick_after_store_init` 验证缺省字段、非法字号与组合键、损坏文件保留、通知去重、清屏行为、托管 `Store` 更新与未托管回退，以及 `tauri.conf.json` 配置反序列化后 `main`/`quick` 均声明 `create: false`、启动仅创建常驻窗口且晚于 `Store` 初始化（避免 Windows 下 WebView2 建窗期 `wait_with_pump` 提前派发前端 `preferences` IPC 或焦点事件触发 `extern "system"` 边界内 `abort`）。
- `npm run test:ui` 覆盖设置草稿保存与取消、最小尺寸、快捷键冲突和更换、列表排序及运行中筛选、日志显示与完整复制、关闭自动检查后的手动检查。浏览器使用模拟 IPC，不能验证系统注册。
- 实机分别在 macOS 和 Windows 验证已占用组合键不能替换旧组合、托盘入口、登录自启与静默启动、服务运行中取消退出、手动停止无异常通知及关闭通知后不再弹出。修改系统配置的测试结束后恢复原值。
