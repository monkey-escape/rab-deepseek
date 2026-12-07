# 审查与修复交接清单

> 用途：跨会话交接的唯一审查记录。所有审查发现都在这里登记、跟踪、关闭；不再保留一次性审查报告。
> 关联文档：需要产品决策或结论有分歧的条目见 [`HANDOVER_DISPUTES.md`](HANDOVER_DISPUTES.md)。
> 基线：`7e54181`（master）+ 当前工作区改动。

## 状态约定

1. 每条问题一律登记为 `- [ ]`，按严重级别（P0→P3）分组；编号全局递增，`P3-19` 之后的新问题从 `P0-20` / `P1-20` / `P2-20` … 继续（编号只表示登记顺序，前缀表示级别）。
2. 修复前在条目内写清方案；修复后必须跑完 `cargo fmt --all`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`，再把 `[ ]` 改为 `[x]`，并追加 `已解决（日期；验证方式）`。
3. 只有“已复核 + 已修复 + 已验证”才允许勾选；仅复核、未修复的条目保持 `[ ]`。
4. 需要决策或结论有分歧的条目移到 `HANDOVER_DISPUTES.md`，这里保留一行 `→ D-n` 指针，不重复描述。
5. 已解决条目不删除；新问题按顺序追加到对应级别末尾，不插进已解决项之间。
6. 不再新增独立审查报告；每轮审查直接更新本文件。

## 验证基线（最近一次）

- `cargo fmt --all -- --check`：通过
- `cargo check --workspace --all-targets`：通过
- `cargo clippy --workspace --all-targets`：零告警
- `cargo test --workspace`：lib 620、tui 297、cli_smoke 13、集成 9/15/1/1/21 全过（含键位与溢出重发边界回归测试；`8cf53e7` 移除 guard 时删除的 3 个测试已抵扣）

---

## 第一轮（2026-12-06 早）

> 原始报告已并入本清单；当轮 6 条均已在提交 `7e54181` 之前修复。

- [x] **R1-1** TUI 切换/Fork/Clone 会话后丢失 `session_dir`，归档压缩静默退化。
  已解决（2026-12-06；`AgentSession::open` 各调用点补齐 `session_dir`，并补 `Extension::set_session_dir`）。
- [x] **R1-2** `read` 工具图片绕过 16 张上下文预算；`role: "tool"` 多模态兼容性未核验。
  已解决（2026-12-06；provider 发送前统一 `check_context_image_budget`；DeepSeek 官方文档 + 实网验证 tool 角色图片可用）。
- [x] **R1-3** `/memory stale|prune` 未豁免 `evergreen` 与刚 `verify` 的条目。
  已解决（2026-12-06；年龄基准改为 `max(last_verified_at, updated_at)`，`evergreen` 不参与年龄清理；AGENTS 已同步）。
- [x] **R1-4** print 模式早期失败不符合 `--json` 契约；`/memory` 使用进程 cwd。
  已解决（2026-12-06；统一 `emit_local_json_error`；`/memory` 改用 `agent_session.cwd()`）。
- [x] **R1-5** Firecrawl `sourceURL` 空串未过滤；Web 扩展缺 mock 测试。
  已解决（2026-12-06；空串过滤 + TcpListener mock 覆盖重定向/截断/上限与四家搜索后端）。
- [x] **R1-6** TUI 跨目录切换会话时 `BuiltinExtension.session_dir` 未刷新。
  已解决（2026-12-06；补 `set_session_dir` 并在切换时同步；当时该路径实际不可达）。
- [x] **R1-7** 工作区未提交改动待整理。
  已并入第二轮 **P3-19** 跟踪。

---

## 第二轮（2026-12-06，PASS2）

> 原第二轮审查报告已合并到此处。逐条复核结论：19 条中 18 条成立；`P1-8` 第 4 点不成立、`P3-19` 数字过时，均见争议文档。

### P0（数据正确性 / 功能不可用）

- [x] **P0-1** `Session::flush` 按元数据重命名，`--session <路径>` / `/import` 产生副本，prune/压缩作用在副本上。
  已解决（2026-12-06；`flush` 优先写回已打开路径，仅新建/换目录时按元数据命名；回归测试 `flush_writes_back_to_opened_path_and_appends`）。
- [x] **P0-2** 每条消息整文件重写且非原子；解析失败静默清空历史。
  已解决（2026-12-06；meta 不变且只增时原子追加，否则 `write_session_atomic`；解析失败备份 `<name>.corrupt-<sha8>` 并告警，相同内容去重；回归测试 `open_backs_up_corrupt_session`）。
- [x] **P0-3** `--fork` 未给 `--session-dir` 时直接失败。
  已解决（2026-12-06；fork 分支自行解析 `sessions_dir` 并传入）。
- [x] **P0-4** `/session prune-images` 流式中可执行；dry-run 写文件；print/TUI 判断不一致。
  已解决（2026-12-06；共用 `session_cmd::prune`；dry-run 不写不 flush；TUI 流式拒绝并重建聊天区；回归测试覆盖 dry-run 不产生副本）。
- [x] **P0-20** 损坏会话备份后仍走追加路径：坏行保留、新条目 id 冲突、文件无法自愈（P0-2 回归）。
  已解决（2026-12-06；解析失败时 `persisted_meta=None` 强制下次全量重建，备份名改为 `<name>.corrupt-<sha8>` 且同内容去重；回归测试 `open_backs_up_corrupt_session`）。

### P1（前缀缓存、预算与目录语义）

- [x] **P1-5** 记忆召回对历史消息的注入依赖墙钟时间，周期性触发前缀 `Rewrite`；快照按 agent 重建而非按会话。 → `D-3`
  已解决（2026-12-07，修正方案）：`MemoryRecall` 增加冻结的 `snapshot_at`，召回/过期判断全部按快照时间（`recall_at` / `is_expired_at` / `freshness_at`）；TUI 把快照提升到 `App.memory_recall`，agent 重建复用，`/new`、导入与会话切换时重建。保留逐条历史重放（字面方案 A 会让历史 user 变回原文，反而击穿前缀缓存）。回归测试 `recall_uses_the_frozen_snapshot_time`（memory + provider 各一条）。
- [x] **P1-6** 召回注入量不计入 compaction/上下文预算，可能把请求推过窗口。 → `D-3`
  已解决（2026-12-07）：`RecallConfig::overhead_tokens_per_user` 给出单条 user 召回块的最坏 token 上界，`AgentSession::recall_overhead_per_user_tokens` 在压缩阈值中按 user 消息数计入；print 与 TUI 启动/切换会话时设置。回归测试 `recall_overhead_per_user_tracks_config`。
  PASS5 补充（2026-12-07）：TUI 模型切换后按新上下文窗口刷新该上界（`App::refresh_recall_overhead`），召回快照条目/时间仍冻结，避免历史重放被改写。`memoryRecallMaxChars = 0` 不再视为无界：显式上限关闭后仍受“上下文窗口约 10%（窗口未知时 2400 字符）”约束，使 compaction 预算始终有确定上界；`/reload` 会按新设置重建召回快照（显式前缀重建点）。
- [x] **P1-7** 启动路径未把有效 `session_dir` 传给 builtin 扩展；`--session-id` 归档压缩静默退化。
  已解决（2026-12-06；main 用 `AgentSession::session_dir()`；`--session-id` 传已解析目录）。
- [x] **P1-8** `prune_images` 按文件顺序而非当前分支保留图片；dry-run 尺寸估算；文本块未合并。 → `D-1`、`D-4`
  （第 4 点“bytes_after 直接取 bytes_before”经复核不成立。）
  已解决（2026-12-07，按 `D-4` 方案 A）：只统计当前分支（`get_branch`）的图片，其他分支原样保留；占位符优先并入相邻文本块；dry-run 报告与实际写出一致的精确序列化字节数；写盘前先恢复 head，失败则中止。报告文案改为“当前分支发现”。回归测试 `prune_images_only_touches_the_current_branch`、`prune_images_keeps_newest_and_rewrites_file`（含 dry-run 字节一致性）。
  PASS5 补充（2026-12-07）：相邻 text 块结构异常（`text` 非字符串）时不再直接删除图片块，而是回退为独立占位文本；测试 `placeholder_survives_malformed_neighbor_text`。
- [x] **P1-9** `/history` 的“继续”提示对跨项目命中不可用。
  已解决（2026-12-06；`SessionHit.path` + 跨目录输出绝对路径；回归测试 `cross_project_hits_use_absolute_path`）。
- [x] **P1-21** meta 行损坏仍静默新建会话（无备份/告警）。
  已解决（2026-12-06；meta 损坏与条目损坏统一走备份 + 告警 + 原路径自愈；回归测试 `open_recovers_corrupt_meta`、`corrupt_backup_is_deduplicated`）。
- [x] **P1-22** 相对 `--session-dir` 仍触发 P0-1 副本。
  已解决（2026-12-06；`build_session` 入口把相对目录规范化为 `cwd.join(dir)`；回归测试 `relative_session_dir_keeps_the_original_file`）。
- [x] **P1-23** `prune_images` 先推进持久化状态再写盘，写失败后盘/内存分叉。
  已解决（2026-12-06；改为写盘成功后再替换内存与状态；回归测试 `prune_write_failure_keeps_memory_and_state`）。

### P2（效率 / 一致性 / 健壮性）

- [x] **P2-10** PrefixGuard 每轮全量克隆并序列化请求（图片场景内存放大）。 → `D-7`
  已解决（2026-12-07）：不再保存/克隆完整 `Vec<Value>`，改为每条消息的 `{sha256, role, bytes}` 指纹（200×8KiB 上下文约 13KB，旧实现常驻约 1.6MB+）；请求诊断只在 DEBUG/WARN 订阅启用时执行（`RAB_LOG` 未开时默认跳过），并移除 `stream` 里的 `body["messages"].cloned()`。基准 `prefix_guard_large_context_benchmark`（ignored，手动运行）：200 条×8KiB、50 次约 61–63ms/op（序列化/哈希主导），默认路径不再付这笔开销。
- [x] **P2-11** `fork_session` 写 `cwd: "."`，与 `Session::fork_from` 不一致。
  已解决（2026-12-06；新增 `target_cwd` 参数，三处 TUI 调用传 `app.cwd`；回归测试 `fork_session_records_target_cwd`）。
- [x] **P2-12** compaction 的 `abort_compaction` 未接入 LLM 调用，实际不可中止。
  已解决（2026-12-06；删除名不副实的 API 与 `compaction_cancel`，不再宣称 pi-compatible abort）。
- [x] **P2-13** TUI 侧记忆读写仍绑定进程 cwd，与 print 模式不一致。 → `D-5`
  已解决（2026-12-07，按 `D-5` 方案 A）：新增 `Extension::set_cwd`；`BuiltinExtension` 拆分 `cwd`（文件工具，仍为启动工作区）与 `memory_cwd`（记忆工具/命令）；TUI recall、记忆选择器与启动 pinned/index 改用会话 cwd；跨项目 `--session` 时 main 以 `session.session().cwd()` 同步扩展。回归测试 `set_cwd_updates_memory_scope_only`、`project_cwd_prefers_the_session_cwd`。
- [x] **P2-14** `file_search` guideline 引用默认关闭的 tree-sitter 工具。
  已解决（2026-12-06；guideline 只保留 grep 语义，tree-sitter 扩展自带指引）。
- [x] **P2-15** `auth.json` 打开/加锁失败会 panic。
  已解决（2026-12-06；改为 `std::io::Result` 传播，reload 告警降级；回归测试 `unopenable_auth_path_returns_error_instead_of_panicking`）。
- [x] **P2-16** `--export` 在 help 中列出但未实现。
  已解决（2026-12-06；实现 `--export <path>`，HTML / `.jsonl` 双格式，`--json` 契约兼容；回归测试 `export_flag_writes_html`）。

### P3（整洁 / 文档一致性）

- [x] **P3-17** 记忆索引在前缀中注入时间派生的新鲜度标记，偏离 AGENTS 描述。 → `D-3`
  已解决（2026-12-07）：`render_index` 不再渲染 `[新鲜/有效/陈旧/已过期]`，索引只含 scope/name/subject_key/截短描述；新鲜度仅用于 `/memory` 列表与召回评分。回归测试 `memory_index_has_no_freshness_markers`。
- [x] **P3-18** `/memory verify` 对已过期条目不生效；`upsert` 清空 `last_verified_at` 与文档措辞不一致。 → `D-6`
  已解决（2026-12-07）：`verify` 对 `expires_at` 已过的条目返回明确错误（先更新内容/过期时间），不再出现“确认成功但仍已过期”；`upsert_with_meta` 保留既有 `last_verified_at`，与 AGENTS“更新保留新鲜度”一致。回归测试 `verify_rejects_expired_entries`、`upsert_preserves_last_verified_at`。
- [x] **P3-19** 行尾噪声：CRLF 文件与缺失的 `.gitattributes` 污染 diff。
  已解决（2026-12-06；新增 `.gitattributes` 强制 `eol=lf`，`scripts/check-eol.sh` 做检查/修复，工作区与索引统一为 LF；见 `D-8`）。

---

## 第三轮（2026-12-06，PASS3）

> 本轮以静态审查为主，覆盖会话持久化、压缩、记忆召回、内置工具、bash 安全网、认证与设置在代理层；当场修复 7 条，另登记 4 条待决策/待办。

### P2（数据正确性 / 一致性）

- [x] **P2-24** print 模式停止闸门每次都打印“连续 8 次未放行，允许本轮结束”，即使实际已续跑（缺 `else`，与 TUI 分支不一致）。
  已解决（2026-12-06；改为 `else` 分支，仅达到上限时输出；`cargo test --workspace` 通过）。
- [x] **P2-25** `auth.json` 写入失败被 `.ok()` 全部吞掉：`set_len/rewind/write_all/flush` 任意一步失败，`set_api_key` 仍返回成功；若 `set_len` 失败而写入成功，还会把新旧 JSON 拼接成非法文件。
  已解决（2026-12-06；`FileAuthStorageBackend::with_lock` 改为传播写入错误，`set_api_key`/`logout` 返回 Err）。
- [x] **P2-26** 现有 `settings.json` 解析失败时被静默当成空对象，下次保存只写已修改字段，用户手写的其它配置被整体覆盖；项目级 `.rab/settings.json` 解析失败也被 `unwrap_or_default()` 静默丢弃。
  已解决（2026-12-06，方案 B + 备份失败中止）：全局设置备份到 `~/.rab/agent/settings-backups/`，项目设置备份到 `<repo>/.rab/settings-backups/`（与源文件同分区，HOME 不可写时项目设置仍能备份），文件名 `settings-<源路径哈希8位>-<时间戳>.json`；备份失败则中止保存并报错，不覆盖原文件也不清空 `modified_fields`；`Settings::load_project` 失败时告警并使用默认值；测试 `test_save_backs_up_corrupt_file`、`test_save_aborts_when_backup_fails`。已知副作用：项目级 `settings-backups/` 目录会出现在 `git status`。
- [x] **P2-27** 溢出恢复从未接入：`AgentSession::check_overflow_compact` 与 `is_context_overflow_error` 没有任何调用者，provider 报 `ContextOverflow` 时不会自动 LLM 压缩并重试，只能靠 yoagent 内部的丢弃式压缩或手动 `/compact`。
  已解决（2026-12-06，按建议）：`is_context_overflow_error` 同时检查 `error_message`；自动恢复由 `compaction.overflowRecovery`（默认 `true`）与 `compaction.overflowRetryLimit`（默认 `1`，`0` 关闭）控制，关闭或达上限时报错并提示 `/compact`；TUI 经 `pending_preloaded_msgs` 重发**完整** user 消息（保留图片），print 重发原 `AgentMessage`；摘要失败不写 compaction entry；测试 `detects_overflow_from_error_message`、`applies_overflow_recovery_config`。
  复审补充（2026-12-06）：重发时仅在 `preloaded` 存在时跳过文本副本，`preloaded` 被 Alt+P 收回时回退文本重发（否则会丢消息）；print 重试时同时清空 `rejected`；回归测试 `overflow_retry_skips_text_only_when_preloaded_exists`。
  复核结论（2026-12-07，PASS4）：TUI 的图像重发与 live Agent 去重已补，但 print 模式仍未把压缩应用到运行中的 Agent（`P1-24`）、恢复失败仍退出 0（`P1-25`）、TUI 会话/聊天仍保留重复 user（`P2-29`）。三条关闭前本项不勾选。
  已解决（2026-12-07；`P1-24`/`P1-25`/`P2-29` 全部关闭后复核：print 通过驱动命令 `ReplaceMessages` 同步压缩上下文并重发完整 user，恢复失败写 `report.error`；TUI/print 均在压缩前裁剪失败回合。验证：`cargo fmt/check/clippy/test --workspace` 全过，lib 624，新增 `print_mode_overflow` 集成测试与 `overflow_recovery_failure_exits_nonzero_with_single_json_object`）。
- [x] **P2-28** `session_search::make_snippet` 用小写副本的字节偏移切原文；`İ` 等字符小写后会变长，偏移可超过原文长度，导致 `text[start..end]` 因 `start > end` panic。
  已解决（2026-12-06；偏移先夹到 `text.len()`；回归测试 `snippet_tolerates_lowercase_byte_offset_growth`、`make_snippet_clamps_out_of_range_position`）。

### P3（健壮性 / 整洁）

- [x] **P3-25** 破坏性命令兜底对 `timeout`/`nice` 的参数剥离不完整：`timeout --signal=KILL 5 rm -rf /`、`nice -n 5 rm -rf /`、`nice 5 rm -rf /` 均可绕过。
  已关闭（2026-12-06，不修复）：按产品决策 `8cf53e7` 移除整个破坏性命令 guard，`bash` 完全按原命令执行；本条的修复与 3 个测试随之删除，不再适用。若将来恢复 guard 需重新登记。
- [x] **P3-26** `edit` 模糊匹配分支把 `newText` 原样拼进内容，模型给出的 CRLF 会在 LF 文件里留下混合行尾。
  已解决（2026-12-06；模糊分支先 `normalize_to_lf`；回归测试 `fuzzy_match_normalizes_crlf_in_new_text`）。
- [x] **P3-27** `mcp` 代理调用的 `args` 不是合法 JSON 时静默当作 `{}` 继续调用。
  已解决（2026-12-06；返回 `invalid_args` 错误结果，不再发起调用）。
- [x] **P3-24** compaction 生命周期事件是死代码：`on_compaction_event` 无调用者，`CompactionEvent::Start/End` 只发给空监听器；且 `_run_compaction` 在阈值/cut point/收益比提前返回时不发 `End`，一旦将来接入会留下“开始但永不结束”的状态。 → `D-14`
  已解决（2026-12-06，保留）：恢复 `CompactionEvent` / `CompactionEventCallback` / `on_compaction_event` / `will_retry`；`Start` 移到所有提前返回检查之后，成功与失败均发 `End`（失败时 `aborted=true, result=None`）。当前仍无消费者，作为扩展/UI 的预留接入点保留，`on_compaction_event` 已注释说明；下一轮审查若无实际用途再评估删除。
- [x] **P3-28** `file_mutation_queue` 在 future 被 drop 或 panic 时既不 `notify_one` 也不清理，同一文件的后续编辑会永久挂起；队列 key 使用未规范化路径，`src/a.rs` 与 `./src/a.rs` 会并行编辑同一文件。 → `D-15`
  已解决（2026-12-06；按 `D-15` 引入 `QueueSlot` RAII guard，注册即接管通知与清理；key 改用 `resolve_and_canonicalize`；回归测试 `cancelled_waiter_does_not_strand_the_queue`、`equivalent_paths_normalize_to_one_key`。后续 `P2-30` 发现取消等待者仍可破坏互斥，2026-12-07 按 `D-15` 修订为 per-key mutex + weak map）。
- [x] **P3-29** Rhai 扩展 hook（before/after/stop）调用失败一律 `.ok()?` 静默丢弃，扩展脚本报错时没有任何日志。
  已解决（2026-12-06；`call_before` / `call_after` / `call_stop` 失败改为 `tracing::warn!` 并带 `<插件>.<工具>.before/after` 或 `<插件>.stop[i]` 标签，仍保持“脚本错误不致命”语义）。
- [x] **P3-30** `McpExtension::on_session_start("reload")` 用进程 cwd（`Path::new(".")`）重新加载 MCP 配置，跨项目的 `--session` 或 TUI 切换后加载的是错误目录的配置。 → `D-5`
  已解决（2026-12-07）：`McpExtension` 保存项目 cwd（`Mutex<PathBuf>`），`from_cwd` 初始化、`set_cwd` 更新、reload 从该目录读取 `.rab/mcp.json`；跨项目启动、TUI `switch_to_session` 与 `/reload` 重建扩展后都会同步 cwd 并触发 reload。回归测试 `reload_uses_the_session_cwd`。
- [x] **P3-31** 压缩摘要请求的 token 不计入会话成本：`_run_compaction` 丢弃 `call_provider_for_summary` 返回的 usage（`_history_usage` / `_prefix_usage` / `_usage`），手动 `/compact`、自动压缩与溢出恢复均受影响，`/session`、footer 成本与 `--json` 的 usage 都少算这部分。
  方案：把摘要 usage 记成 `session/cost` 扩展条目（或至少 `tracing` 记录），并确认不影响 DeepSeek 前缀缓存（costonly 条目不进上下文）。
  已解决（2026-12-07；`call_provider_for_summary` 返回并按摘要模型定价 `(text, usage, cost)`；`_run_compaction` 汇总拆分轮次的多条摘要后写入 `session/cost`（`source=summary`，无 `targetId`，不进上下文），分支摘要同样入账；`Session::total_cost`/`summary_usage` 供 `/session` 与 footer 汇总，print `--json` 通过 `take_last_summary_usage` 并入 usage。回归测试 `summary_cost_and_usage_are_counted`、`overflow_recovery_rebuilds_agent_and_keeps_one_user_copy` 断言 20/10 tokens 与成本入账）。
- [x] **P3-32** 树摘要输入框（`overlays.rs`）把 `Ctrl+Enter` 当换行，与主输入框的 `Ctrl+Enter` = 排队不一致；`Shift+Enter` / `Ctrl+J` 也换行。
  方案：统一为 `Shift+Enter` / `Ctrl+J` 换行，`Ctrl+Enter` 与主界面保持一致；或保留现行为并在帮助中注明该差异。
  已解决（2026-12-07；新增 `classify_summary_prompt_key`：无修饰 Enter/Ctrl+Enter 提交，Shift+Enter/Ctrl+J 换行，Alt+Enter 无动作；输入提示与帮助同步。回归测试 `summary_prompt_matches_main_input_keys`）。

---

## 第四轮（2026-12-07，PASS4 复核）

> 复核 `02ce111..af15be8` 的 9 个提交（溢出恢复重发、print 重试状态、设置备份、键位、guard 移除）。`3abadde` 已修掉此前记录的“备份同秒覆盖”（改为 `settings-backups/` + 毫秒时间戳 + 备份失败中止）；guard 移除与 AGENTS 同步一致，不算缺陷。下列问题仍待处理。

### P1（功能 / CLI 契约）

- [x] **P1-24** print 模式的溢出恢复仍没有把压缩结果应用到运行中的 Agent：`agent` 只在启动时 `with_messages(messages)` 克隆一次上下文，`check_overflow_compact(true)` 只重写 `AgentSession`/会话文件；`6d55a67` 仅清理 `report`/`tool_starts` 状态，随后仍 `req_tx.send` 给同一个 Agent，内存历史未压缩，重试会再次溢出。
  方案：抽出 Agent 构造；恢复时丢弃旧 driver，用 `agent_session.session().build_context()` 重建 Agent 后重发；或给 driver 增加 replace-messages 命令。补 mock provider 的离线回归测试。
  已解决（2026-12-07；驱动通道改为 `DriverCommand::{Prompt, ReplaceMessages}`，压缩成功后先 `build_context()` 同步 Agent，再重发完整 user 消息；回归测试 `overflow_recovery_rebuilds_agent_and_keeps_one_user_copy` 断言重发请求含摘要、不含被摘要历史且本轮 user 只出现一次）。
- [x] **P1-25** print 模式溢出恢复失败仍退出 0：`Ok(false)`（无可压缩历史、已尝试过、缺 API key）分支为空，`Err` 只打印到 stderr；两处都不写 `report.error`，`finalize_report` 返回成功，`--json` 输出空结果。
  方案：`Ok(false)`、`Err` 统一写入 `report.error`；补退出码/JSON 契约测试。
  已解决（2026-12-07；`Ok(false)`/`Err` 均写 `report.error` 并输出中文错误；CLI 契约测试 `overflow_recovery_failure_exits_nonzero_with_single_json_object` 用本地 413 mock 断言非零退出、stdout 恰好一行 JSON、`ok=false` 且 `error` 含“上下文溢出”）。

### P2（数据正确性 / 并发）

- [x] **P2-29** 溢出重试的重复 user 仍未根治：`464c2d2` 只按文本匹配裁剪 **live Agent** 的消息；失败 user 仍留在会话文件与已重建的聊天区，重试后会话/界面出现两条相同请求。print 模式没有做裁剪，仍直接重发。另：按文本 `rposition` 裁剪时，若失败 user 已被摘要掉而存在更早的同文 prompt，可能连同合法的近期消息一起截掉。
  方案：在压缩前先从会话移除本轮孤儿 user（`prune_orphan_user_message` 需在 compaction 追加 head 之前调用），再压缩/重建/重发一次；print 同样先裁剪或改用重建后的上下文；补“会话回放/聊天区只有一份请求”的测试。
  已解决（2026-12-07；`prune_orphan_user_message` 会跳过尾部 `session/*` 元数据并识别“user + 错误 assistant”失败回合；TUI 与 print 都在压缩前调用并删除按文本 `rposition` 的裁剪。回归测试 `prune_failed_turn_keeps_earlier_same_text_context`、`prune_trailing_user_without_response`、`overflow_recovery_rebuilds_agent_and_keeps_one_user_copy`）。
  PASS5 补充（2026-12-07）：失败轮次可能已经产生 tool call/result（工具结果把上下文推过窗口后才 413）；裁剪现在从该轮**最后一个 user** 起整轮移除，不再要求 user 紧邻错误 assistant。若该轮上已分叉出子分支，其后代也一并移除，避免重写后出现未知 parent。回归测试 `prune_failed_turn_after_tool_calls`、`prune_failed_turn_removes_off_branch_children`。
- [x] **P2-30** `file_mutation_queue` 的取消语义仍破坏互斥（本次未改）：A 运行、B 等待、B 被取消后 `QueueSlot::drop` 删除 map 条目，C 以 `prev=None` 立即与 A 并发写同一文件。现有回归测试只在 A 结束后启动 C。
  方案：per-key `Arc<tokio::sync::Mutex<()>>` + weak map；或区分 running/waiting，取消等待者时保留槽位并让后继等待真正的运行者。补“B 取消时 C 启动、A 仍在运行”的测试。
  已解决（2026-12-07；改为 per-key `tokio::sync::Mutex<()>` + `Weak` map，锁 guard 取消安全；仅在 map 锁内确认无 waiter 时清理 weak 条目。回归测试 `cancelled_waiter_does_not_admit_the_next_waiter`：A 持锁、B 取消后 C 必须等 A 释放）。

### P3（健壮性 / 一致性）

- [x] **P3-33** `handle_dequeue` 收回溢出重试消息时只清 `pending_submit`/`pending_preloaded_msgs`，不清 `overflow_retry_submission`；用户修改后重新提交会被当作溢出重试，`start_agent_loop` 不重置 `overflow_recoveries`，新回合可能失去自动恢复额度。
  方案：dequeue 时清除 `overflow_retry_submission`（或把它与 `pending_submit` 生命周期绑定）；补“收回后重新提交会重置恢复计数”的测试。
  已解决（2026-12-07；`handle_dequeue` 收回 `pending_submit` 时清除标志；`start_agent_loop` 用 `classify_turn_start` 要求 `preloaded` 非空才算溢出重试，残留标志按新回合处理并重置计数。回归测试 `dequeued_overflow_retry_becomes_a_fresh_turn`）。
- [x] **P3-34** 键位改动后仍有文档/注释未同步：`src/agent/ui/app/handlers.rs:654` 的注释写 “Alt+Up”，`arch.md` 的键位表仍写 `ACTION_APP_MESSAGE_FOLLOW_UP = Alt+Enter`、`DEQUEUE = Alt+Up`、`ACTION_INPUT_NEW_LINE = Alt+Enter (when idle)`；实际默认为 Ctrl+Enter/Alt+Enter、Alt+P、Shift+Enter/Ctrl+J。
  已解决（2026-12-07；`handlers.rs` 注释改为 Alt+P，`arch.md` 三行键位同步为 Ctrl+Enter/Alt+Enter、Alt+P、Shift+Enter/Ctrl+J；`fmt/check/clippy/test --workspace` 全过，lib 620）。

---

## grok-build 对标项（功能性，不计入缺陷编号）

> 2026-12-06 对比 `xai-org/grok-build` 后整理。只记录值得做/已做的工程项；框架替换与产品化外设的“不采纳”决策见 `D-9`～`D-13`。

- [x] **G-1** panic 时恢复终端（kitty 协议 / bracketed paste / raw mode / 光标）。
  已解决（2026-12-06；`tui::terminal::install_panic_hook` + `ProcessTerminal::drop` 兜底）。
- [x] **G-2** `/doctor` 终端自检（颜色 / 复用器 / SSH / 键盘协议 / 剪贴板 / Locale / CJK 宽度）。
  已解决（2026-12-06；TUI 与 print 模式共用，`--json` 契约兼容）。
- [x] **G-3** `bash` 后台任务，不阻塞回合。
  已解决（2026-12-06；`background: true` + `task_output` / `task_kill` + footer `bg:N`，退出时清理）。
- [x] **G-4** Stop 闸门：回合结束前允许扩展要求继续。
  已解决（2026-12-06；`Extension::stop_hooks` / Rhai `add_stop_hook`，最多 8 次续跑）。
- [x] **G-5** 外部编辑器编辑 prompt。
  已解决（核对发现早已实现：`Ctrl+G` → `$VISUAL`/`$EDITOR`，挂起并恢复 TUI）。
- [x] **G-6** 草稿暂存（`Ctrl+S` 暂存 / 空编辑区恢复），避免长 prompt 被命令打断后丢失。
  已解决（2026-12-06；`App.draft_stash` + `ACTION_APP_DRAFT_STASH`，有内容暂存、空编辑区恢复；测试 `test_ctrl_s_returns_draft_stash`）。
- [x] **G-7** 破坏性命令兜底（`rm -rf /`、`mkfs`、`git push --force` 等）在 `before_tool_call` 链上直接 deny。
  已关闭（2026-12-06，不采纳）：`8cf53e7` 按产品决策移除 `deny_destructive_command`，`bash` 完全按原命令执行；`AGENTS.md` 已同步为“故意移除，不再重新引入”。恢复拦截需显式要求。
- [x] **G-8** footer 增加 turn 计时（当前只有 cost / context% / bg）。
  已解决（2026-12-06；`set_streaming` 维护 `turn_started_at`，运行时显示 `⏱N.Ns`，结束/中断自动清除）。
- [x] **G-9** 生命周期钩子扩展（`UserPromptSubmit` 拒绝、`SessionEnd` 外部进程），对齐 grok 的 hook 覆盖面。
  方案：在现有 stop hook 注册表旁扩展事件枚举；属于可选增强，优先级低于 G-6～G-8。
  已实现（2026-12-07）：新增 `UserPromptContext` / `SessionEndContext` 与注册表；`Extension::user_prompt_hooks` 在用户回合前运行，`Some(reason)` 拒绝（TUI 恢复编辑器内容，print 走 `--json` 错误契约并非零退出）；`Extension::session_end_hooks` 在 TUI quit/new/switch 与 print 结束时运行。Rhai 增加 `add_user_prompt_hook` / `add_session_end_hook`；外部进程型 SessionEnd 钩子由原生扩展实现（Rhai 在进程内运行）。回归测试 `lifecycle_hook_lifecycle`、`test_rhai_lifecycle_hooks`。