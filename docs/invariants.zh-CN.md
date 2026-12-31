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
| 核心 | `alternating_independent_installs_need_two_batches`、`topology_preserves_layers_and_cycle_fallback`、`missing_install_output_keeps_retry_record` | 200 个独立模块交替缺失 JAR 和变更 POM 时只生成两条安装命令。检查分层与循环回退。缺失或空产物不得提交成功记录，修复后可重试 |
| 桌面 | `concurrent_archive_round_trip_and_clear`、`archive_write_failure_keeps_page_and_reports_error`、`archive_enforces_disk_limit_and_bounds_fallback_memory`、`long_log_pages_limit_bytes_without_losing_lines` | 双流合计十万行逐页核对顺序及清屏，模拟只读文件回退、归档体积上限与有界内存淘汰，长中文行分页按 512 KiB 原始文本限制并保留完整行 |
| 核心 | `only_maven_tomcat_goals` | 筛选 IDEA Maven 目标与 XML 转义 |
| 核心 | `resolves_nested_idea_modules_bom_and_detects_missing_and_outdated`、`merges_nested_idea_misc_xml_and_handles_non_utf8_pom`、`deep_bom_truncation_does_not_poison_shallow_cache`、`respects_scope_root_and_filters_classifier_and_non_jar_type`、`module_plan_batches_safe_poms_and_falls_back_on_nested_or_duplicate_ga`、`rejects_mismatched_version_coordinates`、`resolves_local_repository_priority_and_ignores_comments` | IDEA 多级模块清单合并、非 UTF-8 POM 容错、嵌套子模块、BOM 拓扑分层与深度截断防污染、安全批量 `-pl` 与嵌套/重复坐标回退、工作目录边界与 classifier 过滤、本地仓库优先级、缺失与源码/POM 更新增量判定及噪音过滤 |
| 核心 | `selects_only_child_environment`、`discovers_idea_user_settings_with_run_config_precedence`、`module_plan_uses_idea_user_settings_and_explicit_override` | 检查工具路径、子进程环境、IDEA `userSettingsFile` 优先级（手动覆盖 > 运行配置级 > 项目级）、`-s` 命令参数构造与 `next_install` 跳过整批、收窄混合批次及重新判断并行条件 |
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
| 桌面 | `lifecycle`、`pipeline_aborts_on_build_failure_and_supports_skip_mode`、`pipeline_survives_refresh_restart_precheck_failure_and_supports_stop`、`transition_window_blocks_restart_and_allows_stop_all`、`pump_ignores_tomcat_signals_and_failure_keywords_while_building`、`owned_listener`、`wrapped_listener`、`wildcard_exclusive_and_shared_listeners_handle_restart_and_conflict`、`windows_restart_lifecycle_with_wildcard_listener`、`job_process_count_handles_more_than_seventeen_processes`、`atomic_job_assignment_handles_fast_exit_and_immediate_grandchild`、`windows_pipeline_builds_deps_serves_aborts_on_failure_and_supports_stop_all`、`windows_shared_build_waits_replans_and_stops_waiter_independently`、`windows_inherited_port_to_explicit_port_restart_succeeds` | 端口变更、多阶段依赖构建衔接、构建中高频刷新与预检失败恢复、阶段切换过渡态拒绝重启并支持 `stop_all`、构建期日志防误报、构建失败中止不启动旧代码、跳过依赖直启、组长和同组子进程监听、Windows Job Object 原子绑定与 >17 子进程计数、Windows 多阶段构建/失败中止/共享构建等待与独立取消/`stop_all`/继承端口补配重启、Windows 通配地址（`0.0.0.0` / `[::]`）独占（`os error 10013`）及共享监听下的同端口重启、混合占口过滤、外部占口溯源与完整启动/重启/停止链路、外部监听拒绝、预检拒绝不写聚合文件、过期重启、慢停止期间可查询、损坏配置保留 |
| 桌面 | `leader_exits_first`、`escalates_after_timeout` | 组长先退出、信号失败和超时回收 |
| 桌面 | `overlapping_starts_ignore_scan_port`、`restart_reserves_live_and_target_ports` | A 的端口改动后 B 可使用旧扫描端口，重启时仍保护旧实例与预留目标 |
| 桌面 | `residual_group_logs_once`、`query_failure_is_not_startup_failure` | 组长先退出、状态查询失败、重复轮询诊断去重、原实例可停止 |
| 桌面 | `decode_output_line_strips_ansi_styles_only` | 带 ANSI 样式的 Maven 错误前缀还原为 `[ERROR]`，保留中文、普通方括号及非样式转义序列 |
| 桌面 | `incremental_snapshot_retains_initial_lines_and_handles_clear`、`pump_micro_batch_detects_signals_and_retains_all_lines`、`pump_detects_tomcat_protocol_handler_bind_failure_without_exit`、`copy_text_writes_multiline_utf8` | 单周期保留超过 600 行的全部初始与增量日志、每页最多 2048 行，log_end 指向已返回页尾，log_more 表示仍需补拉。includeLogs 为 false 时仅返回状态，避免暂停期间反复传输累积日志。验证清屏重置 epoch、Tomcat 7 `ProtocolHandler` 绑定失败不退出 JVM 时的即时 `NET001` 故障识别，以及多行 UTF-8 日志剪贴板写入 |
| 桌面 | `tools_change_does_not_cancel_catalog_scan`、`resolve_module_browser_url_enforces_ready_url_and_not_busy`、`tray_labels_disambiguate_projects_and_submodules` | 修改项目工具链仅推进配置版本号而不取消进行中的后台扫描；打开浏览器共享校验统一拦截处理中、构建中、未就绪及无 URL；托盘运行中服务名称带项目名并对同名外部目录与同项目同名子模块消歧，通知正文截断首行 |
| Vue | `tests/windows.mjs` | 延迟工具响应、重新唤起快捷窗口、A → B → A 的旧日志、状态和错误，重新扫描保留当前启动错误，切换模块后忽略旧操作错误。双窗口端口同步、快捷窗口加载恢复、保留操作失败、停止残留实例。侧栏分组独立折叠和搜索恢复，右键取消清屏及按模块清屏，工具栏清空日志与运行中总览多服务「全部停止」两步防误触确认。十万行分页时检查 DOM 数量、跨页命中的实际位置及复制顺序，暂停后模拟 300 次状态轮询并验证游标不变，切换模块时丢弃旧尾页。超过 600 行保留初始日志、工具栏与右键复制全部/选中日志及失败反馈、暂停与恢复跟随图标切换。扫描管理单条及批量操作、恢复入口与写入失败。快捷键录制清除旧错与噪声键忽略、外部动作与停服不切日志不污染处理态、多窗口打开浏览器统一判定与「端口待定」一致文案、空态禁用与日志筛选一键临时显示全部 |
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
- Unix 上用 `cargo test --locked build_lock_releases_with_duplicate_descriptor` 验证共享锁与独占锁。保留文件描述符副本时，持锁期间应拒绝其他写入，持锁者退出作用域后应能立即重新加锁。只关闭原文件会让副本延长锁的寿命，导致下一次构建误报占用。
- `builds_provided_with_own_and_inherited_revision` 覆盖编译期依赖和模块、父 POM 定义的版本占位符。
- `deletion_rename_and_failed_rebuild_preserve_last_success` 验证删除 Java 文件、重命名 XML、跨两级传播清理和失败重试。安装前写入 Web 模块的 `target/quicklauncher-sources.pending`，全部安装成功才替换文件清单并移除待重试记录。跳过依赖时不更新记录。
- 连续重启时让旧构建在收到停止信号后读取聚合 POM，应仍能看到旧内容。预检仅生成内存中的 XML，旧进程停止后才原子写入。
- 使用带 `javac` 和 `jar` 的 JDK 执行 `cargo test --locked java_body_change -- --ignored`。100 个模拟模块中，公共模块用真实 JAR，仅改方法体时复用 99 个下游，修改常量、返回类型、资源或在构建中编辑下游时复用数为零。普通测试 `abi_reuse_requires_isolated_change_and_successful_baseline` 和 `abi_reuse_excludes_custom_builds` 覆盖无效归档、重试、多点修改及自定义构建。
- Unix 上执行 `cargo test --locked --manifest-path src-tauri/Cargo.toml pipeline_skips_only -- --ignored`。用模拟 Maven 命令核对真实 JAR 方法体变化时跳过下游、方法签名变化时执行下游，两种情况都应推进到模拟服务。上述自动测试不计入真实 Maven 耗时。
- `external_bom_invalidates_only_its_branch` 覆盖两个 Web 共用模块、外部父 POM 导入 BOM、独立分支、过期回执及安装期间输入变化。修改 BOM 后只允许重建直接依赖和下游。删除后再恢复不得发布旧回执。
- `shared_import_rechecks_nested_bom_before_using_managed_version` 用三个入口验证嵌套 BOM 管理版本变化后重新选择本地依赖。`legacy_external_record_migrates_without_cleaning_unrelated_jars` 验证旧整体指纹迁移、失配兜底与 Web 专用父 POM 变化。
- `cached_model_rechecks_local_and_repository_poms` 验证缓存命中后仍能识别丢失的 JAR、先前缺失的外部父 POM、保留大小和时间戳的外部 POM 替换，以及本地依赖关系变化。`interleaved_plugin_fields_do_not_hide_parent_or_enable_codegen` 验证交错插件字段不会导致父链解析失败，未知插件不得取得复用资格。
- `manifest_only_ignores_main_build_time` 与 `pom_properties_ignores_timestamp_comments_only_in_maven_descriptor` 检查主清单构建时间、`META-INF/maven/.../pom.properties` 时间戳注释、ZIP 重名条目拦截以及含 `BootstrapMethods`（Java 8+ Lambda）类的纯方法体 ABI 复用。
- `stable_hasher_matches_siphash_2_4_vector_and_is_deterministic`、`broken_coord_handles_extra_closing_tag_without_underflow`、`collect_sources_resolves_basedir_properties_and_detects_unowned_old_mtime_edits`、`retryable_rename_errors_cover_windows_sharing_and_lock_violations`、`atomic_write_retries_real_windows_sharing_violation` 与 `java8_lambda_and_anonymous_class_body_change_reuses_downstream`（`--ignored`，需真实 JDK 8+ `javac`/`jar`）验证确定性 SipHash-2-4 指纹、畸形闭合标签防下溢、`${project.basedir}`/`${basedir}` 源码目录展开与无来源旧 JAR 的旧时间戳变更检测、Windows 真实 NTFS `ERROR_SHARING_VIOLATION` 原子替换重试，以及真实 `javac` 生成 Java 8 Lambda 与匿名内部类方法体修改时的下游 ABI 复用。
- `diagnosis_handles_preflight_variants_jdk8_deep_stack_and_runtime_java_locations`、`output_notice_prefers_failure_over_ready_and_load_strips_utf8_bom`、`unhide_clears_ancestor_hidden_entries_and_loads_minimal_bom_projects` 与 `open_url_rejects_non_localhost` 验证 `Maven 配置文件无效`/`10048`/`10013` 预检分类、JDK 8 `major.minor` 版本提取、深层 `Caused by` 异常链保留、运行期 `.java:line` 不误报编译错、日志 URL `@` 混淆拦截、BOM 配置兼容及重加项目清理祖先 `hidden` 记录。
- `cargo test --locked independent_roots -- --ignored` 使用 JDK 编译两个含注解的公共模块，验证普通方法体变化可同时复用下游，任一注解值变化时共同消费者恢复重建，仅依赖兼容根的消费者仍复用。带 Profile 的分支及其子模块继续安装。检查剩余选择器保留 clean 和 install。`standard_plugins_allow_reuse_but_custom_compilers_do_not` 与 `xml_comments_do_not_disable_reuse_and_compiler_argument_is_checked` 核对标准编译插件、XML 注释防误杀、`<compilerArgument>` 精确校验与自定义处理器的边界。
- `changed_inputs_cannot_publish_a_receipt` 在安装期间分别变更源码、本地 POM、仓库配套 POM 和 Maven 配置，检查提交失败且保留待重试记录。`reused_jar_requires_its_companion_pom` 在预检后移除配套 POM，应拒绝启动。`flatten_or_shade_plugin_commit_allows_rewritten_repo_pom` 与 `mixed_batch_pending_pom_does_not_block_abi_reuse` 验证 POM 改写插件提交放行以及后续批次未安装模块不阻断首批 ABI 复用。
- `wrapper_only_does_not_split_shared_installations` 在仅有 Maven Wrapper 的工程先后启动两个服务，检查第二次没有重复安装。加入自定义 Maven 配置后应重新检查来源。`maven_context_ignores_extraneous_files_and_non_dir` 验证 `.mvn` 普通文件、`.mvn/.DS_Store` 及空 `MAVEN_ARGS` 不阻断启动也不误触发隔离。
- `valid_json_with_missing_rows_is_an_archive_error` 将历史页改为等长的空 JSON 数组，确认返回读取错误，避免反复拉取同一页。
- `unchanged_repository_requires_fresh_identical_target` 对比旧目标、不同内容以及新生成的相同内容。模拟命令退出成功但没有更新产物时应保留待重试记录。JDK 用例在确认可复用后替换同长度同修改时间的首批 JAR，提交必须失败。`same_timestamp_pom_and_custom_final_name_jar_are_accepted` 验证同时间戳等长父 POM 更新与自定义 `<finalName>` 目标 JAR 比对。
- `idea_candidates_scale_linearly` 分别用 100、200 个共享 workspace 的模块及 100 份独立运行配置，检查首次命中只遍历一个候选，全部查询后反向再查一遍，累计遍历次数应为 100、200、100。`indexed_idea_candidates_preserve_fallback_order` 先查询其他模块建立索引，再依次删除匹配的 settings 文件，验证同目录候选顺序、文件名排序、跨目录优先级和首个失效路径。
- `shared_idea_xml_is_parsed_once_per_request` 用 100 个模块共享 4 份 XML，核对单次请求只解析 4 次、范围收窄时不越界、损坏文件修复后下次请求立即生效。Unix 用例 `shared_idea_symlink_expands_macros_per_project` 验证两个项目通过符号链接共享 XML 时只解析一次，分别按各自目录展开 `$PROJECT_DIR$`。
- `scan_reuses_idea_xml_and_rechecks_inputs` 验证扫描和查询共用一次解析，等长改写后重新解析，删除 settings 后不沿用旧路径。
- `identical_target_respects_jar_budget` 保持仓库 JAR 大小和修改时间不变。与目标内容相同时，16 MiB 可通过，增加一个字节后应拒绝提交并保留 pending。
- 界面用例“清屏成功后即使快照失败也不能搜索或复制旧日志”和“清屏成功后快照失败会清除旧诊断、定位和复制入口”在清屏后模拟快照异常，核对旧行、旧诊断卡片和定位高亮立即移除，搜索关闭、复制按钮禁用，点击「诊断」显示暂无失败诊断。
- `idea_settings_are_keyed_by_module` 检查设置窗口提前跳过模块配置准备与扫描，主窗口区分同项目两个独立配置和一个默认应用。界面用例 `module-settings` 与 `same-project-refresh` 验证切换后显示当前应用配置、默认应用无徽标、项目名不变时正式扫描替换缓存配置。运行配置文件缺失时检查回退到项目配置，再移除项目配置，检查直启日志明确提示 Maven 默认配置。手动指定和扫描范围之外的文件不应触发自动回退提示。
- `module_plan_uses_idea_user_settings_and_explicit_override` 在同一仓库切换 settings 路径、原地修改配置，检查热启动零安装、旧计划拒绝、提交失败保留重试记录。`settings_snapshot_tracks_effective_files` 检查默认文件新增和全局配置变化，指定 -s 时不跟踪被覆盖的用户文件。
- `independent_parent_context_invalidates_hot_build` 在独立父 POM 的 .mvn 下修改 maven.config，检查旧回执不能复用、下游 clean 和提交前删除配置时拒绝成功。`module_plan_splits_duplicate_ga_jars_skips_test_compile_and_singles_aggregator_poms` 检查独立 JAR 工作目录新增 jvm.config 后拒绝旧计划。
- `migrate_024_owner_with_default_settings` 构造旧版仓库来源与 Web 清单，验证经内部接口与生产入口 `module_plan_with_options`（含 JDK 指纹追踪）升级及热启动均无需重新安装，仓库记录保持原样。指定自定义配置、修改或移除默认配置、来源目录不符或替换 JAR 时应清理重建。
- 界面用例 `draft-refresh` 在编辑 JDK 或配置文件期间返回新的项目工具信息，核对保存请求的三个字段。`epoch-menu` 先打开选区菜单，同周期追加后菜单仍可用，新周期首页成功后菜单关闭，复制全部只包含新日志。
- `deep_idea_settings_respect_project_scope` 和 `deep_idea_project_resolves_local_dependencies_within_scope` 验证七层应用既能读取项目内的运行配置和模块清单，又不会越过项目根。
- `flatten_or_shade_plugin_commit_allows_rewritten_repo_pom` 模拟安装后连续两次热启动，再分别修改仓库及源 POM。`rewritten_parent_pom_invalidates_children_only_on_change`、`rewritten_parent_pom_tracks_build_context` 与 `rewritten_parent_pom_tracks_upstream_parents_and_boms` 覆盖父 POM 改写、切换 settings Profile/JDK/`.mvn`、本地祖父 POM / 跨 Web 预装祖父 POM / 外部仓库父 POM / 本地导入 BOM 变更、旧版缺少上下文记录的保守迁移、仓库替换、插件移除和下游清理。`inactive_rewrite_plugin_and_invalid_repo_pom_cannot_commit_or_reuse`、`tampered_reused_rewritten_pom_rejects_commit_even_with_same_stamp` 与 `rewritten_parent_pom_reinstall_accepts_same_stamp_only_when_installed` 验证仅在 `<pluginManagement>` 声明插件、仓库 POM 损坏/坐标错配、复杂改写 POM（含命名空间前缀、GBK 注释、`<transformers>` 与 `<exclusions>`）放行、构建期间已复用改写 POM 被等长同时间戳替换拒绝提交，以及改写型父 POM 在重装保留相同仓库时间戳时按同版本元数据/内容/文件状态精确区分真实安装与跳过安装。
- `rejects_invalid_settings_even_after_repository` 覆盖仓库路径之后的 XML 损坏、全局配置错误，以及文档外 XML 声明/DOCTYPE、非法 DOCTYPE 名称与声明、非法或乱序 XML 声明属性与非法编码名、属性间缺空白、非法元素与属性名、属性值含 `<` 或裸 `&`、重复属性、文本含 `]]>` 或裸 `&`、无效 standalone、原始及字符引用解码出的非法控制字符，并确认合法命名空间、单引号声明、`SYSTEM` DOCTYPE 与 `<?m2e ...?>` 处理指令不误杀。`lifecycle` 用上述多类损坏配置分别在开启和跳过构建重启路径下验证：实例 ID 不变、原进程未收到停止信号、聚合 POM 未被覆盖且报错含文件路径。
- `changed_inputs_cannot_publish_a_receipt` 在安装时更换 Web 的依赖声明，验证拒绝提交且保留 pending。`module_plan_uses_idea_user_settings_and_explicit_override` 在相同仓库切换 JDK 并切回，验证清理重建、同一 JDK 热启动及预检后 release 文件变化。
- `aggregate_target_context_is_rechecked` 在预检后新增 `target/.mvn/maven.config`，再验证热启动、配置变化重建和提交前删除文件。`default_settings_preserve_legacy_jars_until_changed` 分别验证临时用户与全局 settings 的首次兼容、显式指定、后续修改和删除。临时 HOME 下写入仅含 `<settings/>` 的 `.m2/settings.xml`，再运行 `alternating_independent_installs_need_two_batches` 仍应分两批安装。
- 界面用例 `refresh-failure` 在编辑工具时让正式扫描后的查询失败，验证旧配置隐藏且草稿不写回。`epoch-error` 模拟新实例首页损坏，检查旧日志无法复制，恢复后从首页读取且只复制新内容。`broken-page` 仍应保留同周期日志和游标。
- `cross_layer_parallelism_and_custom_context` 使用两个独立模块和一个共同下游，验证合批并行、旧插件回退和 Web 配置隔离。在临时仓库用 Maven 3.9 和明确版本的标准插件复跑，先中断一次安装使三项都需要 clean，再检查双线程构建顺序以及热启动零安装。
- `cancelled_claim_notifies_waiters_without_releasing_capacity` 在仍持有子进程时取消管线。共享者应立刻收到失败，容量等待者应等到清理完成。`cancelled_claim_rejects_new_shared_request_synchronously_and_isolates_maven_settings` 验证 `maven_settings` 不同时拒绝共享，且取消中的 `Claim` 同步拒绝新共享请求。`second_capacity_wait_preserves_completed_shared_receipts` 验证共享等待完成后二次进入容量等待仍保留已完成回执。
- `slow_archive_does_not_block_pump_or_repopulate_clear` 在持有存储锁时写日志并清屏，检查管道不被阻塞。`unreadable_page_preserves_states_and_cursor` 截断归档后检查状态仍可用，界面用例 `broken-page` 验证保留日志和游标。
- `completed_shared_chain_is_not_installed_twice` 复现两个服务共享公共模块和中间层，确认第二个请求复用本轮已安装的中间层，未变私有模块不影响共享，缺失的私有模块仍单独构建，配套 POM 缺失或输入变化时拒绝复用。`alternating_independent_installs_need_two_batches` 检查两个 100 模块批次的线程参数、未知版本和已有 Maven 配置回退。
- Unix 桌面测试 `shared_build_waits_replans_and_cancels_independently` 用模拟命令阻塞安装，检查三个服务只安装一次共享 JAR、等待者独立取消、工具不一致拒绝、失败传播，以及三组独立安装达到上限后自动恢复；排队时修改临时 `projects.json`，核对子进程收到更新后的 `JAVA_HOME`。`queued_build_reloads_all_tool_sources_and_ignores_stale_receipts` 进一步覆盖等待期间切换项目 Maven、修改全局默认 JDK、更换项目 `maven_settings` 切换仓库、损坏 `projects.json` 失败中止，以及共享等待期间切换环境后拒绝复用旧构建回执。`skip_deps_start_respects_scope_root_for_idea_settings` 验证跳过本地依赖直启时 `scope_root` 截断外层 IDEA `userSettingsFile`。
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

## 启动诊断回归

运行桌面包测试及 npm run test:ui。使用临时应用验证以下反例。

- 先输出内存异常，再输出独立的未知异常，报告不能沿用内存异常或上段编译计数。重启时若停止旧实例失败，保留实例和停止失败提示，不生成预检报告。
- 两个同名模块报同样错误时仍可根据路径与端口区分。折叠报告后从快捷窗口查看诊断，应重新展开。定位后从快捷窗口重启应跟随新实例，手动暂停时应清空旧日志和选区菜单，保持暂停，恢复时只复制新实例内容。搜索期间重启应关闭旧搜索并清除命中。复制诊断不应点亮日志复制按钮。

- 占用临时端口后启动，诊断应显示端口，不能跳转上次日志。重启预检失败仍保留原实例，主动停止无失败卡片。
- 两个同名应用只让一个失败。正常启动前打印可恢复的连接错误，就绪后输出方法缺失并意外退出。只允许失败应用显示方法错误。跨归档页、搜索暂停及级别筛选时，定位仍应命中原始行，恢复跟随后还原筛选。
- 让 Maven 构建缺失依赖，共享等待者应提示共享构建失败。先收到退出状态、后收到错误流时允许更新根因，旧批次和清屏前的诊断不能重新出现。
- 含虚构认证信息和 HTML 的日志按文本展示，复制诊断不得包含原文。清屏、切换模块及重新启动后检查两个窗口均无过期诊断。
- Maven 在失败摘要中重复输出同一编译错误时只计一次并定位首次出现行。同名文件路径或列号不同应分别计数。离线缺少插件前缀映射时显示 MVN010，摘要不带仓库地址。
