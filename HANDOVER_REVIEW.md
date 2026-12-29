# 审查与修复交接清单

> 用途：跨会话交接的唯一审查记录。所有审查发现都在这里登记、跟踪、关闭；不再保留一次性审查报告。
> 关联文档：需要产品决策或结论有分歧的条目见 [`HANDOVER_DISPUTES.md`](HANDOVER_DISPUTES.md)。
> 基线：`ae7ac07`（master）+ L-9～L-12 工作区改动。

## 状态约定

1. 每条问题一律登记为 `- [ ]`，按严重级别（P0→P3）分组；编号全局递增，`P3-19` 之后的新问题从 `P0-20` / `P1-20` / `P2-20` … 继续（编号只表示登记顺序，前缀表示级别）。
2. 修复前在条目内写清方案；修复后必须跑完 `cargo fmt --all`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`，再把 `[ ]` 改为 `[x]`，并追加 `已解决（日期；验证方式）`。
3. 只有“已复核 + 已修复 + 已验证”才允许勾选；仅复核、未修复的条目保持 `[ ]`。
4. 需要决策或结论有分歧的条目移到 `HANDOVER_DISPUTES.md`，这里保留一行 `→ D-n` 指针，不重复描述。
5. 已解决条目不删除；新问题按顺序追加到对应级别末尾，不插进已解决项之间。
6. 不再新增独立审查报告；每轮审查直接更新本文件。

## 验证基线（最近一次）

- 平台：macOS 26.7 / arm64（Apple clang 21、rustc 1.100.1）原生构建；Linux 侧由同一套可移植调用覆盖
- Linux 原生复验（2026-12-30，第二十五轮）：Ubuntu 24.04 / aarch64、rustc 1.101.0。`fmt --check`、`check --workspace --all-targets --locked`、`clippy --workspace --all-targets --locked -- -D warnings`（零告警）、`test --workspace --locked` 全部通过：lib 854（+1 ignored 基准）、tui 299、auth 9、cli_smoke 19、commands 13、compaction_archive 1、branch_summary 1、memory_gate_remote 7、print_mode_overflow 6、print_mode_session 1、print_mode_goal 3、print_mode_steer 1、print_mode_steer_overflow 2、settings 23、tui_pty 1，doctests rab_tui 1；`cargo deny check`（0.22.3）advisories / bans / licenses / sources 全部 ok；`bash scripts/check-eol.sh` 通过。
- GitHub CI 首次运行（2026-12-30，提交 `8b16957`，run 52613150967）：`check (ubuntu-latest)`、`check (macos-latest)`、`cargo-deny (advisories)`、`cargo-deny (bans licenses sources)` 四个 job 全部通过；macOS 一侧因此也跑过了行尾检查、`fmt`、`check`、`clippy -D warnings` 与全量测试。
- 实况冒烟（2026-12-30，Linux，依赖升级后的二进制）：`RAB_LIVE=1 bash scripts/live-smoke.sh` 三项（基础对话、`web_fetch`、视觉输入）全部通过，确认升级后的 rustls / webpki 根证书对真实 DeepSeek 端点与外部 HTTPS 站点握手正常。
- `cargo fmt --all --check`：通过（2026-12-10，第二十四轮修复后）
- `cargo check --workspace --all-targets`：通过，零告警
- `cargo clippy --workspace --all-targets`：零告警
- `cargo test --workspace`：lib 840（+1 ignored 基准）、tui 299、auth 9、cli_smoke 19、commands 13、compaction_archive 1、branch_summary 1、print_mode_overflow 6、print_mode_session 1、print_mode_goal 3、print_mode_steer 1、print_mode_steer_overflow 2、settings 22，doctests rab_tui 1，全部通过；`bash scripts/check-eol.sh` 通过（2026-12-10，第二十四轮修复后）
- `./target/debug/rab /doctor`：`剪贴板 ✓ pbcopy`、`图片粘贴 ✓ osascript`；TUI 端到端实测 `/copy` → `pbpaste` 一致、`/image paste` 无图与截图两条分支正常、Esc 取消后进程组残留 0（2026-12-10，第二十二轮）
- `sleep_ms_waits_and_handles_zero` 在 6 路 `yes` 满载下跑 25 次 0 失败，新测试本身不 flaky（2026-12-10，第二十四轮）
- PASS12（2026-12-07）：Phase 1（P2-44/P2-45/P3-63/P3-64/P3-65）与 Phase 2（L-1/L-2）完成；Phase 3 的 L-3 评估后暂缓（→ D-20）。
- PASS13（2026-12-07）：L-4 loop context 注入、L-5 turn 观察钩子与 L-6 Rhai 暴露完成；L-7 可见 steering 评估后暂缓。
- PASS18（2026-12-08）：grok-build / Reasonix 对照复审的 L-9～L-12 全部实现并验证（见第十八轮）。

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
  已解决（2026-12-07，修正方案）：`MemoryRecall` 增加冻结的 `snapshot_at`，召回/过期判断全部按快照时间（`recall_at` / `is_expired_at` / `freshness_at`）；TUI 把快照提升到 `App.memory_recall`，agent 重建复用，`/new`、导入、会话切换与 `/reload` 时重建。保留逐条历史重放（字面方案 A 会让历史 user 变回原文，反而击穿前缀缓存）。回归测试 `recall_uses_the_frozen_snapshot_time`（memory + provider 各一条）。
- [x] **P1-6** 召回注入量不计入 compaction/上下文预算，可能把请求推过窗口。 → `D-3`
  已解决（2026-12-07）：`RecallConfig::overhead_tokens_per_user` 给出单条 user 召回块的最坏 token 上界，`AgentSession::recall_overhead_per_user_tokens` 在压缩阈值中按 user 消息数计入；print 与 TUI 启动/切换会话时设置。回归测试 `recall_overhead_per_user_tracks_config`。
  PASS5 补充（2026-12-07）：TUI 模型切换后按新上下文窗口刷新该上界（`App::refresh_recall_overhead`），召回快照条目/时间仍冻结，避免历史重放被改写。`memoryRecallMaxChars = 0` 不再视为无界：显式上限关闭后仍受“上下文窗口约 10%（窗口未知时 2400 字符）”约束，使 compaction 预算始终有确定上界；`/reload` 会按新设置重建召回快照（显式前缀重建点），并标记下一回合重建 Agent，确保系统提示、工具集与召回快照一起生效（流式回合结束后重建，已入队的 steer/follow-up 保留）。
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

## 第五轮（2026-12-07，PASS6 复核）

> 复核 `af15be8..f4b5bec` 的 17 个提交（召回冻结/预算、PrefixGuard 指纹化、prune-images 分支化、失败轮次裁剪、摘要成本入账、生命周期钩子、文件队列 mutex 化、会话级快照）。验证基线全过（见顶部）。下列问题为本轮新发现，均待修复后才可勾选。文档修正（2026-12-07）：AGENTS.md 与 `arch.md` 中“最坏上界 / 约 10% / `/reload` 重建快照”等不准确保证已按现状改写并标注对应条目号，`memory.rs`/`hooks.rs` 相关注释同步；代码修复时须删除这些 known-gap 标注。
>
> 全部解决（2026-12-07）：初版修复 17 条并补回归测试；PASS7 复核（2026-12-07）确认其中 P3-36/38/40/41/42 仍有残余，已回收为 `[ ]` 并在各条追加残余行，其余 12 条保持 `[x]`。回归测试（`prune_*`、`recall_overhead_is_a_strict_token_upper_bound`、`recall_max_chars_is_clamped`、`second_fold_counts_fixed_overhead_in_denominator`、`snapshot_views_share_one_expiry_clock`、`memory_recall_new_at_uses_the_caller_snapshot`、`follow_up_rejection_restores_full_command`、`lifecycle_hook_lifecycle`、`print_prompt_rejection_still_runs_session_end`、`partial_summary_cost_survives_second_segment_failure`、`prune_images_dry_run_uses_write_format_for_unpersisted_session`、`prune_anchor_keeps_branch_across_reopen`、`prune_linear_turn_needs_no_anchor`、`hidden_current_leaf_selects_nearest_visible_ancestor` 等）。P3-42 同时在 print 溢出恢复失败分支把已计费的 summary usage 并入 JSON；P3-38 的启动快照经 `AppConfig.memory_snapshot_at` 传入 TUI，print 则复用 `main` 的 `memory_now`。验证：WSL `/root/rab-target` 下 `cargo fmt/check/clippy/test --workspace --all-targets` 全过（lib 656，全部集成测试通过）。

### P1（功能失效 / 数据正确性）

- [x] **P1-26** `/reload` 重建的召回快照到不了运行中的 provider：reload 分支只替换 `App.memory_recall`（`command_handlers.rs:340`），不丢弃现有 agent；而 provider 的快照在构建时克隆注入（`agent.rs:212,227`），`start_agent_loop` 复用现有 agent 只改 thinking level，`refresh_agent_config` 只推 system prompt/tools。已运行过一轮后改 `memoryRecallLimit: 0` 再 `/reload`，后续每轮仍注入旧快照（含已禁用状态），而会话侧开销计数已按 0 计算，索引与召回视图分叉，直到模型切换/新会话/切会话重建 agent。
  方案：reload 分支在 `refresh_memory_recall()` 后丢弃 agent（`app.agent = None`，注意流式中复用语义，与模型切换一致）；或给 provider 增加召回快照 setter 并同步 live agent。补回归测试：运行一轮 → 改设置 → `/reload` → 下一请求不再含旧召回块。
  已实现（2026-12-07）：`/reload` 设置 `pending_agent_rebuild`，主循环在**非流式**回合丢弃旧 agent（保留已入队 steer/follow-up），下一回合按新快照重建；`reload_rebuild_waits_for_idle` 覆盖等待条件。
- [x] **P1-27** `prune_orphan_user_message` 重建后 head 落到最后一条保留条目而非失败轮次的前驱：`from_jsonl` 把 head 置为 JSONL 最后一行（`session.rs:937-943`），裁剪没有 seek 回 `branch[user_index - 1]`。场景：主分支对话 → 在早期消息分叉出另一支（其条目先于失败轮次写入）→ 回主分支产生失败轮次 → 裁剪后 head 变成另一支的末条，当前上下文复活废弃分支并丢掉主分支前驱，后续追加（重试 user、模型变更、压缩条目）全部挂错分支。对照 `prune_images` 在 `session.rs:189-194` 写盘前正确 seek。
  方案：保留 `user_index > 0` 时的 `branch[user_index - 1].id`，`from_jsonl` 成功后先 `seek(predecessor)` 再赋值，seek 失败返回 false 保持原会话；补“无关分支在前、失败轮次在后”的回归测试（现有 off-branch 测试只覆盖失败轮次自身后代，末条恰好是正确前驱）。
  残余边界（2026-12-07）：若失败 user 本身就是分支根（`user_index == 0`），且会话里还保留其它根分支，yoagent 没有“把 head 置空”的公开 API；当前实现只能保留最后一条 kept 条目为 head，无法回到空分支。该形态需要 import 或手工多根 JSONL，正常 UI 流程不产生；未修改 yoagent。
  补充修复（2026-12-07）：`seek` 只修内存 head，重启会按 JSONL 最后一行恢复；现在裁剪时只有在过滤后最后一条 kept 不是前驱（通常是其它分支排在后面）时，才在完整克隆树上向前驱追加 `session/head_anchor` 元数据（不进入 LLM 上下文），再过滤被删条目，使锚点成为最后一行、head 随 append 持久化，且锚点 id 不复用被删 id。线性失败轮次不写锚点，避免重复失败累积；树选择器把隐藏的当前 leaf 解析到最近可见祖先。`prune_anchor_keeps_branch_across_reopen` 覆盖 flush→reopen→继续追加，`prune_linear_turn_needs_no_anchor` 覆盖线性路径。
  多根残余已解决（2026-12-07）：失败 user 是分支根（`predecessor = None`）且过滤后仍有其它条目时，在 JSONL 末尾追加一条 `parent_id: null` 的根级 `session/head_anchor`（字段由临时 `yoagent::Session` 序列化后只替换唯一 id）。`from_jsonl` 后当前分支为空、head 为该根锚点，其它根/分支保留且可切换；根锚点不参与 P3-45 的回收，后续子锚点仍可正常回收，不会累积或生成孤儿。若失败回合是唯一根，过滤后为空会话（head=None），下一次 append 自动成为新根。回归测试 `prune_multi_root_failed_root_leaves_an_empty_branch`、`repeated_prune_under_a_root_anchor_keeps_the_empty_branch`、`prune_only_root_clears_the_session`。

### P2（契约 / 预算 / 一致性）

- [x] **P2-31** 召回开销不是最坏上界：CJK 文本被低估约 40%。预算按字符计（`memory.rs:837` 的 `chars().count() + 16`、`effective_max_chars` 的 `window/10 * 2` 字符），开销按 `chars/2` 折 token（`memory.rs:719-720`）；但与它在同一求和式里比较的 `history_tokens` 来自 yoagent 的 `estimate_tokens = bytes/4`，中文 3 字节/字 = 0.75 token/字。默认配置（2400 字符预算）最坏中文块约 7284 字节 ≈ 1821 tokens，计入的只有 1280；`max_chars=0` + 128k 窗口时实际可达窗口的 15% 而非声称的 10%。长会话多轮命中时自动压缩触发偏晚，只能靠溢出恢复。现有测试 `recall_overhead_per_user_tracks_config` 只断言 `>0`，掩盖了这一点。ASCII 时又高估约 2 倍，不是处处保守。
  方案：让开销成为所用估算器下的真上界（去掉 `/2` 按 1 token/字符，或按快照条目渲染字节数计算）；补测试：CJK 描述填满预算渲染后断言 `message_tokens(block) <= overhead_tokens_per_user()`。同时修正 AGENTS 与代码注释中“2:1 粗算 / 约 10%”表述。
- [x] **P2-32** print 模式提示词被钩子拒绝时不触发 `SessionEnd`：拒绝路径在 `main.rs:385-398` 直接 `bail!` 返回，绕过 415-419 的 `run_session_end_hooks`，与其他所有 print 退出路径不对称（提交说明承诺“print 结束时运行”，无拒绝例外）。`--json` 错误对象与非零退出本身正确。
  方案：把拒绝收敛到与 `run_print` 相同的 `result` 形态——先发 JSON 错误、跑 SessionEnd、再返回 Err；补 cli_smoke 用例断言拒绝时 SessionEnd 仍执行。
- [x] **P2-33** `/extensions` 开关不重建 stop/生命周期钩子注册表：toggle 回调只调用 `refresh_agent_config`（`overlays.rs:207-216`），而该函数只重注册工具 before/after 钩子（`overlays.rs:355-362`）；stop 与新增的 user-prompt/session-end 钩子只在 `register_hooks`（`run.rs:331-344`）中重建，toggle 路径从不调用。禁用带 `add_user_prompt_hook` 的 Rhai 扩展后提示仍会被拒绝、SessionEnd 仍会触发；启用后反之无效，直到 `/reload` 或重启。
  方案：在 `refresh_agent_config`（toggle、` /new`、切换、reload 的共同重建点）一并按启用状态 clear+重注册 stop 与两类生命周期钩子，与 `run.rs` 对齐；补 toggle 后钩子启停的回归测试。
- [x] **P2-34** Rhai `print()`/`debug()` 默认写 stdout，污染 `--json` 契约（且损坏 TUI 画面）：`rhai.rs:731` 建引擎时未设置 `on_print`/`on_debug`，Rhai 默认回调是 `println!`。生命周期钩子在 print 模式下位于 JSON 发射前后（user-prompt 在前、session-end 在后），钩子里的 `print("done")` 会在唯一 JSON 对象前后插入杂行。工具/stop 钩子此前有同样默认，但生命周期钩子让它新可达。
  方案：建引擎时重定向到 stderr：`engine.on_print(|s| eprintln!("{s}"))`、`on_debug` 同理。
- [x] **P2-35** 尾随 `session/custom_message` 阻止失败轮次裁剪：`is_session_metadata`（`session.rs:1227-1240`）漏了 `KIND_CUSTOM_MESSAGE`，而 `append_session_info` 会以该 kind 写入（如重命名）。失败轮次为 `user → 错误 assistant → session/cost` 后若发生重命名，裁剪的尾部跳过循环停在重命名条目、不满足裁剪条件，孤儿 user 残留并与下一条（同文时）重复。
  方案：把 `KIND_CUSTOM_MESSAGE` 加入 `is_session_metadata`，或统一跳过 `session/*` 中所有非上下文条目；补“重命名后裁剪”回归测试。

### P3（健壮性 / 一致性 / 测试缺口）

- [x] **P3-35** 模型切换的召回开销按副本计算、写不回实际配置：`refresh_recall_overhead`（`app_impl.rs:675-688`）克隆 config、改窗口、算完丢弃，`App.memory_recall.config.context_window_tokens` 不变，重建 agent 仍克隆旧窗口。窗口不同且预算受窗口约束时（自维护 `models.json`），计数开销与实际注入上限分叉。随附目录两模型同为 1Mi 窗口故未触发。
  方案：同时把新窗口写回 `app.memory_recall.config`（条目/`snapshot_at` 不动）；补窗口变化后两者一致的测试。
- [x] **P3-36** 压缩的二次折叠门与事后估算仍不计召回开销：阈值已计入，但 `second_fold_reclaims_enough` 的 `tokens_before`/回收量与 `estimated_tokens_after`（`agent_session.rs:758-767,950-960`）都只算持久化消息。纯由召回开销触发的自动压缩可能因“回收比不足”每轮被跳过；报告的压缩后大小低估后续请求 `kept_user × overhead`。`keep_recent_tokens` 切点同理。
  方案：把 per-user 开销贯穿压缩准备的 token 估算；`estimated_tokens_after` 加上 prompt + 召回开销，与触发侧一致。
  残余（PASS7 复核，2026-12-07，回收为 `[ ]`）：二次折叠分母与 `estimated_tokens_after` 已修；`keep_recent_tokens` 切点与回收量分子仍只算历史 token，纯召回开销触发时仍可能判收益不足而跳过（方向保守）。
  已解决（2026-12-07）：`find_cut_point` / `prepare_compaction` 增加 `per_user_tokens`，反向累计切点时每条 user 额外计入召回块；`second_fold_reclaims_enough` 的回收量分子按被摘要 user 数补 overhead；`_run_compaction` 传入 `recall_overhead_per_user_tokens`。回归测试 `keep_recent_cut_counts_recall_overhead`、`second_fold_counts_recall_overhead_in_numerator`；`fmt/check/clippy/test --workspace` 全过（lib 666）。
- [x] **P3-37** `saturating_mul` 被紧随的裸 `+` 抵消：`agent_session.rs:742-743` 乘法饱和后与 `history_tokens` 裸加，异常大配置（未钳制的 `memoryRecallMaxChars`）下 debug 构建 panic、release 回绕成小值使 `should_compact` 永假。`history_tokens` 的 `.sum()` 同形。
  方案：求和链改 `saturating_add`，并在设置层钳制 `memoryRecallMaxChars`。
- [x] **P3-38** 仍有墙钟过期路径绕过冻结快照：核心召回路径已冻结，但 `render_pinned`/`render_index`（`memory.rs:940,984`）与 `active_entries`（`:607-611`）仍按 `is_expired()` 墙钟过滤；扩展开关走 `refresh_agent_config` 而不刷新快照，pinned/索引可能按墙钟丢条目、召回仍注入，同一会话内两个视图分叉。`MemoryRecall::new` 还在过滤（T1）与取 `snapshot_at`（T2）之间取了两个不同的 now（结果仍稳定，但快照时间并不描述条目快照）；公共 `recall()`/`recall_block()` 墙钟包装层仅供测试，是脚枪。
  方案：提供 `*_at` 版本（`active_entries_at`、`render_pinned_at`、`render_index_at`），`new` 中先取一次 now 再过滤，废弃或标注非 `_at` 包装层。
  残余（PASS7 复核，2026-12-07，回收为 `[ ]`）：`*_at` 主路径与启动共享快照已修；`memoryRecallLimit=0` 时无快照时间，开关扩展重渲 pinned/索引回退墙钟，会话内前缀仍可漂移（召回已关，不影响双视图分叉原场景）。
  已解决（2026-12-07）：`App` 增加会话级 `memory_snapshot_at`（由 `AppConfig.memory_snapshot_at` 初始化，`refresh_memory_recall` 用同一时刻构造 `MemoryRecall::new_at` 并写回）；`refresh_agent_config` 统一经 `render_memory_blocks(..., app.memory_snapshot_at, ...)` 渲染 pinned/索引，`limit=0` 时也回退该快照而非墙钟。回归测试 `memory_blocks_use_the_session_snapshot_time`（过期点位于快照与墙钟之间）；`fmt/check/clippy/test --workspace` 全过。
- [x] **P3-39** `/follow-up` 被拒后只恢复参数不恢复编辑器原文：`command_handlers.rs:793` 传 `&text`（参数）而非整行 `/follow-up <text>`，其他拒绝路径恢复的都是提交前编辑器原文。被拒后编辑器显示裸参数，按 Enter 会以普通 prompt 重新提交（再次触发钩子）而非恢复 follow-up 命令。
  方案：扩展 `CommandResult::FollowUp` 携带原始输入，或在该分支恢复 `format!("/follow-up {text}")`。
- [x] **P3-40** Rhai user-prompt 钩子脚本错误 fail-open 且默认不可见：`rhai.rs:452-462` 出错时 warn 后放行；`RAB_LOG` 未设时无订阅者、warn 直接丢失。若钩子用于拦截敏感内容进 prompt，脚本运行时错误即静默放行。是否 fail-closed 需定契约（与 stop 钩子现行策略不同类）。
  方案（二选一并写进 AGENTS）：错误返回 `Some("hook error: …")` fail-closed；或明确文档化 fail-open 并在 print 模式把错误写入 stderr。建议先决策再实现，必要时移 `HANDOVER_DISPUTES.md`。
  残余（PASS7 复核，2026-12-07，回收为 `[ ]`）：已选 fail-open 并文档化、错误写 stderr；TUI 路径无持久呈现（一行 eprintln 可被重绘覆盖），脚本返回不可识别类型时静默放行。
  已解决（2026-12-07）：`extension/hooks.rs` 增加有界告警队列（`record_hook_warning` / `take_hook_warnings`）；Rhai 参数转换失败、执行失败与返回值非 unit/string/map 均写 stderr + 入队；TUI `reject_user_prompt` 取走告警并与拒绝原因合并写入 `status_text`，重绘后仍可见。回归测试 `test_rhai_user_prompt_unrecognized_return_warns`、`hook warning` 队列断言；AGENTS/arch 同步。
- [x] **P3-41** “SessionEnd 失败被隔离”的注释对 panic 不成立：`hooks.rs:108-122`（含 user-prompt 的 `:92-106`）直接调用钩子无 `catch_unwind`；Rhai 错误被隔离，但原生钩子 panic 会展开：跳过剩余钩子，在 TUI quit 处跳过 `finalize`/`term.stop`（仅靠 panic hook 恢复终端），在 print 处把成功结果变成已发射 JSON 后的 101 退出。
  方案：逐钩子 `catch_unwind` + warn 隔离 panic，或修正注释为“仅脚本错误被隔离”。
  残余（PASS7 复核，2026-12-07，回收为 `[ ]`）：生命周期钩子已 `catch_unwind`；工具 before/after 与 stop 钩子原生 panic 仍展开。AGENTS/arch 表述已于本次文档修正中收窄为仅生命周期钩子，代码补齐后同步恢复。
  已解决（2026-12-07）：`run_before_hooks` / `run_after_hooks` / `run_stop_hooks` 逐注册项 `catch_unwind` + warn 后跳过该钩子；`ToolDefinition::execute` 里直接调用 `before_tool_call` / `after_tool_call` 的 `fn` 指针同样隔离。AGENTS/arch 恢复“所有原生钩子 panic 逐注册隔离”的完整表述。回归测试：panic 的 before/after/stop 钩子后的注册仍生效；`fmt/check/clippy/test --workspace` 全过。
- [x] **P3-42** 分段摘要中第二段失败时丢掉第一段已计费成本：`agent_session.rs:820-866` 先把 history 段 usage 累进局部量，prefix 段失败即在 `:860-863` 中止；聚合写入 `session/cost` 只发生在两段都成功后（`:943-947`）。第一段已向 provider 计费，报错退出后会话成本与 print `--json` usage 都少这部分。
  方案：每段成功后增量入账，或在中止路径先 flush 已累计 usage/cost。
  残余（PASS7 复核，2026-12-07，回收为 `[ ]`）：增量入账已修且无双计，print 溢出失败分支已并入 `--json`；主流程后自动压缩失败分支仍只打 stderr、未把第一段 usage 并入 `--json`（会话成本正确，仅 JSON 少报）。
  已解决（2026-12-07）：抽出 `apply_auto_compact_result`，自动压缩成功/失败都先 `absorb_summary_usage(take_last_summary_usage())` 再决定提示文案；溢出分支统一复用 `absorb_summary_usage`。回归测试 `failed_auto_compaction_still_reports_pending_summary_usage`；`fmt/check/clippy/test --workspace` 全过。
- [x] **P3-43** 裁剪成功后不失效持久化状态，叠加静默 flush 失败可致盘/内存分叉：`prune_orphan_user_message` 只替换 `inner`（`session.rs:937-943`），不更新 `persisted_entries`/`persisted_meta`。设计依赖下次 flush 因条目变少走全量重写，但 `ensure_flushed` 丢弃错误（`:612-614`）：若该次重写失败、后续追加又把条数补回旧值，`can_append`（`:567-572`）会按旧偏移切片追加，文件保留已裁剪行且缺新行，重载时未知 parent。
  方案：裁剪成功后置 `persisted_meta = None`（如 `recovered_session` 在 `:254-255` 的做法），强制下次 flush 全量重写。
- [x] **P3-44** dry-run `bytes_before` 与 `bytes_after` 序列化口径不一致：未持久化会话的估算（`session.rs:111-116`）少算写盘格式的两个换行（`:198`），小 2 字节；已持久化时 `bytes_before` 取磁盘、`bytes_after` 取内存序列化构造，模型/思考等级等条目可未 flush（`agent_session.rs:441-445`）且 dry-run 故意不 flush（`session_cmd.rs:49-52`），而正式运行先 flush——dry-run 预测与正式结果基线不同。
  方案：`bytes_before` 与 `bytes_after` 用同一序列化口径（meta + 条目 JSON + 两端换行）从内存计算。

---

## 第六轮（2026-12-07，PASS7 复核）

> 复核 `8bc32d1..ca3ccf8` 的 3 个提交（`4d03a5c` head_anchor 持久化、`8b3aa15` 树选择器可见祖先、`ca3ccf8` 文档对齐）。验证基线全过（lib 656，见顶部）。核心机制（锚点落盘重载恢复分支、树初始选择落到可见祖先）经场景追踪正确；下列为本轮新发现，另上轮 5 项残余本轮未触及相关文件、原样仍在，逐项复核结论一并附后。

### P2（测试有效性）

- [x] **P2-36** `hidden_current_leaf_selects_nearest_visible_ancestor` 是空转回归测试：fixture 为 root(user) → anchor(leaf)，过滤后仅剩 root，修复前的回退（`selected_index` 保持 0）同样选中 root——把 `8b3aa15` 回退该测试仍会通过，却被 PASS6/HANDOVER 引为 P1-27 补充修复的覆盖。
  方案：改用可区分的 fixture（祖先位于过滤后 index ≥1，如 root → 可见 A → settings/cost → anchor，期望选 A 而非 root）；或直接断言 `select_initial` 返回 id。
  已解决（2026-12-07；fixture 改为 root(user) → 可见 A(user) → `session/cost` → `session/head_anchor`，默认过滤后 A 位于 index 1；断言选中 A 且显式断言不是 root。回退 `8b3aa15` 时 `selected_index` 保持 0 会选中 root，测试失败。验证：`cargo test --workspace` 全过，见顶部基线）。

### P3（健壮性 / 一致性）

- [x] **P3-45** head_anchor 在交错分支失败下仍会累加，与提交标题 “without accumulating anchors” 不符：`session.rs:935-948` 只要 `last_kept_id != predecessor` 就新写锚点，无任何去重/回收（`KIND_HEAD_ANCHOR` 仅创建点与测试）。线性会话 0 个锚点、不间断重试循环恰好 1 个（重试挂在锚点后，前驱即末行），但“裁剪→切到另一分支追加→切回再失败”每轮 +1（锚上锚或同前驱兄弟锚，行永久留在 JSONL 与隐藏树节点）。另：树选择器初始选中可见祖先时直接回车确认会 `set_leaf_id(ancestor)` 把 head 从锚点退回前驱（上下文不变），下一次追加成为锚点的兄弟——这是进入累加循环最易达的 UI 路径。
  方案：裁剪重写时复用/迁移已有锚点（分支上已有 `head_anchor` 祖先时以其为限、或重写中剔除旧锚点后统一在末尾写新锚点）；补“重复裁剪→失败→裁剪锚点计数”与交错分支场景测试；或在 AGENTS/提交说明中把保证收窄为“线性与紧重试循环不累加”。
  已解决（2026-12-07）：写新锚点前先收集当前分支上的旧锚点，用不动点回收“已无保留后代”的锚点（仍被其它分支引用的保留），新锚点挂到回收后最近的保留祖先；上下文不变、锚点数量随分支数而非失败次数增长。回归测试 `repeated_prune_reclaims_superseded_head_anchors`（3 轮交错分支后仍 1 个锚点）、`prune_keeps_anchor_referenced_by_other_branch`（被引用锚点保留、被取代锚点回收，数量保持 2）；原有 `prune_anchor_keeps_branch_across_reopen` / `prune_linear_turn_needs_no_anchor` 继续通过。AGENTS 锚点条目已同步。
- [x] **P3-46** `select_initial` 祖先回溯无环路保护（潜在挂死）：`tree_selector.rs:138-148` 沿 `parent_id` 裸循环，同一文件 `flatten_tree` 有 active-path 防环而此处没有。手工构造的环形条目（X↔Y）会让 `TreeSelector::new` 死循环挂住 UI 线程。当前不可达：唯一生产调用方传 yoagent 条目，`from_jsonl` 拒绝重复 id 与未知/前向 parent（顺带排除环）。属一致性防御缺口。
  方案：回溯带 `visited` 集合或步数上限，与 `flatten_tree` 对齐。
  已解决（2026-12-07）：`select_entry_or_ancestor` 回溯带 `HashSet` visited；回归测试 `cyclic_parent_chain_terminates` 用 X↔Y 环构造 `TreeSelector::new`，构造立即返回且无可见条目。
- [x] **P3-47** 树选择器过滤/搜索切换不保选择身份（既存，非本轮引入）：`apply_filter`（`tree_selector.rs:269-273`）只对 `selected_index` 做数值钳制。锚点叶初始选中祖先 A（index 10/50）后按 `f` 切到 UserOnly，选区落到第 11 条 user（可能是另一分支），回车即在该处分支；切回 `[全部]` 也不恢复叶选区；搜索打字/退格同理。靠 `render` 高亮可见性兜底。
  方案：切换过滤模式时按条目 id 重定位（当前 id 不可见则落最近可见祖先，与 `select_initial` 同规则）。
  已解决（2026-12-07）：`TreeSelector` 保存 entry→parent 映射；`apply_filter` 先记下当前选中 id，过滤后用 `select_entry_or_ancestor` 重定位，找不到才回退数值钳制。回归测试 `filter_switch_keeps_selection_identity`：`[全部]` 下 index 9 的选中项切到 `[用户]` 后仍选中同一 id（数值会落到另一分支）。
- [x] **P3-48** 无可见祖先时回退 `selected_index = 0`（既存）：`select_initial` 回溯耗尽（如锚点挂在 settings 根下、可见条目仅在无关分支）时选第一条 DFS 可见条目，语义任意。无 panic，仅体验问题。
  方案：无可见祖先时显式以根或空选区表示，并在状态栏提示当前叶不可见。
  已解决（2026-12-07）：新增 `hidden_leaf_without_ancestor` 标志，回溯耗尽时仍回退第一条但在状态区显示“当前叶不可见：没有可见祖先，已选中第一条”；移动选区/过滤时清除。回归测试 `hidden_leaf_without_visible_ancestor_falls_back_with_notice` 同时断言选中项与提示文案。
- [x] **P3-49** `overlays.rs:310-316` 调用方注释过时：仍写 `refresh_agent_config` “Called by: `/extensions` toggle, `/reload`”，遗漏 `/new` 与 `switch_to_session` 两个真实调用方，与 `ca3ccf8` 修正后的 AGENTS/arch 表述矛盾。
  方案：注释补全调用方清单（或改为指向 `install_extension_hooks` 的共同重建点说明）。
  已核实（2026-12-07）：`055d8cc` 已把 `/new` 与 `switch_to_session` 补进注释（`git blame` 可见），无需再改；本次仅复核。

### 上轮残余复核（PASS7 当轮记录）

> 下列描述是 PASS7 复核当时的状态；P3-36/38/40/41/42 与 P1-27 多根残余均已在 2026-12-07 的后续修复中关闭（见各条目“已解决”行）。

- **P1-27 多根残余（已解决，2026-12-07）**：失败 user 为分支根（`user_index == 0`）时，裁剪现在追加根级 `session/head_anchor`，当前分支为空、其它根保留；见 P1-27 条目“多根残余已解决”。回归测试 `prune_multi_root_failed_root_leaves_an_empty_branch`、`repeated_prune_under_a_root_anchor_keeps_the_empty_branch`、`prune_only_root_clears_the_session`。
- **P3-36**：`keep_recent_tokens` 切点与二次折叠回收量分子仍只算历史 token（分母与事后估算已修）；纯召回开销触发时仍可能判收益不足而跳过，方向保守。已回收为 `[ ]` 并在条目内追加残余行。
- **P3-38**：`memoryRecallLimit=0` 时 `memory_recall=None`，开关扩展重渲 pinned/索引回退墙钟（`overlays.rs:489`），会话内前缀仍可漂移；召回关闭故不影响双视图分叉原场景。
- **P3-40**：TUI 路径脚本错误仅一行 eprintln（raw-mode 重绘可覆盖），无 `status_text` 呈现；不可识别返回类型静默放行。
- **P3-41**：`catch_unwind` 只覆盖 user-prompt/session-end 生命周期钩子；工具 before/after（`run_before_hooks`/`run_after_hooks` 与 `types.rs` 包装器直调）与 stop 钩子的原生 panic 仍展开。AGENTS/arch 的 “Native hook panics are isolated per registration” 对这两类过宽，应收窄表述或补齐隔离。
- **P3-42**：print 主流程后自动压缩失败分支只打 stderr，不把已落账第一段 summary usage 并入 `--json`（溢出恢复分支已修）；会话成本正确、仅 JSON 少报。

---

## 第七轮（2026-12-07，PASS8 复核）

> 复核范围：本轮未提交的 PASS7 残余修复（P2-36、P3-36/38/40/41/42/45/46/47/48/49）。核心修复方向正确，完整测试通过；复核中发现 1 条测试隔离缺陷（已当场修复）和 4 条残余问题。另确认 P3-49 已由 `055d8cc` 补全，无需再改。
>
> 后续处理（2026-12-07）：P2-38、P3-50 已修复；P3-51 关闭为 won't-fix（依赖树不变量，仅加代码注释）；P3-52 经 D-17 确认不成立。

### P2（测试可靠性 / 终端状态）

- [x] **P2-37** 钩子测试共享进程级注册表却并行执行，套件可间歇失败（实测 10 次 lib 测试中约 1–2 次失败）。
  证据：`hook_lifecycle` / `stop_hook_lifecycle` / `lifecycle_hook_lifecycle` 都操作 `EXTENSION_HOOKS` / `STOP_HOOKS`；`lifecycle_hook_lifecycle` 尾部注册 stop 钩子后调用 `install_extension_hooks(empty)`，并发时会清掉 `stop_hook_lifecycle` 刚注册的钩子，失败点见 `stop_hook_lifecycle` 的 `assert!(run_stop_hooks(&ctx).is_none())`。
  已解决（2026-12-07）：三个测试共用 `TEST_LOCK` 串行化；同时移除 `lifecycle_hook_lifecycle` 里对全局告警队列的精确断言（该队列由 `test_rhai_user_prompt_unrecognized_return_warns` 覆盖，避免跨模块竞争）。验证：`cargo test --workspace --lib` 连续 10 次全部通过；完整 `fmt/check/clippy/test --workspace` 通过。

- [x] **P2-38** 被 `catch_unwind` 隔离的钩子 panic 仍会触发 TUI 的 panic hook，终端被复位后主循环继续运行。
  证据：`main.rs` 无条件调用 `tui::terminal::install_panic_hook()`，其 hook 在任何 panic 时先执行 `restore_terminal_best_effort()`（关闭 kitty 协议 / bracketed paste、显示光标、`disable_raw_mode`）；而 `enable_raw_mode` 只在终端启动时调用一次。原生钩子 panic 虽被 P3-41 捕获，但终端已回到 cooked 模式，后续输入/渲染会退化；默认 hook 还会把 panic 信息写进 raw-mode 画面。
  方案（二选一）：① 在 `rab_tui` 增加线程局部“抑制 panic 输出/终端复位”守卫，钩子调用期间启用，捕获后把 panic payload 写入钩子告警队列；② 在 `ProcessTerminal` 记录“已被 panic hook 复位”标志，下次 draw 前重新启用 raw mode 并重发 kitty/paste 初始化。补一条 TUI 侧测试或至少手动回归说明。
  二次复核（2026-12-07，PASS8）：**成立**。`restore_terminal_best_effort` 用 `TERMINAL_ACTIVE.swap(false)` 保证只复位一次，但 `ProcessTerminal::start`（唯一重新 `enable_raw_mode` 的地方）只在 TUI 启动（`app_impl.rs:912`）和外部编辑器恢复（`handlers.rs:570`）调用；普通回合中钩子 panic 被捕获后没有任何代码重新 `start`，输入线程仍在 cooked 模式下读取。默认 panic hook 还会在 raw-mode 画面上打印 panic。
  已解决（2026-12-07，采用方案 A）：`rab_tui` 增加线程局部 `PANIC_HOOK_OUTPUT` 与 `suppress_panic_hook_if_terminal_active()` 守卫（可嵌套、Drop 恢复），panic hook 在抑制期间直接返回；`catch_hook_panic()` 统一包裹所有工具/stop/生命周期钩子，在 TUI 占用终端时抑制复位与默认输出，并把 payload 写成单行告警进入钩子队列（print 模式终端未激活，保留默认 panic 报告）。回归测试 `panic_suppression_guard_restores_nested_state`、`terminal_inactive_does_not_suppress_panic_output`；完整 `fmt/check/clippy/test --workspace` 通过（lib 668、tui 299）。

### P3（健壮性 / 测试质量）

- [x] **P3-50** P3-48 的“当前叶不可见”提示在过滤/搜索后失效：`apply_filter` 与 `move_up`/`move_down` 无条件清 `hidden_leaf_without_ancestor`，而 `page_up`/`page_down` 不清；输入搜索字符或切过滤会隐藏提示，翻页又保留提示，状态不一致。
  方案：过滤结束后用不修改选区的 `has_visible_ancestor(leaf)` 重新计算该标志（与 `select_entry_or_ancestor` 共用回溯、带 visited），只在选区移动时清除。
  二次复核（2026-12-07，PASS8）：**成立**。`apply_filter`、`move_up`、`move_down` 都清标志，`page_up`/`page_down` 不清；因此搜索/切过滤后提示消失（即使叶仍不可见且无可见祖先），而翻页后提示又保留，甚至仍显示“已选中第一条”。属提示状态与实际选区不一致的低优先体验问题。
  已解决（2026-12-07，采用方案 A）：新增只读 `has_visible_ancestor()`（带 visited），`update_hidden_leaf_notice()` 在构造与每次 `apply_filter` 后按当前过滤结果重算；方向键/翻页不再清除提示，提示文案去掉“已选中第一条”。回归测试 `hidden_leaf_notice_is_recomputed_after_filter_changes`（搜索/清除/导航保留、切到 `[全部]` 后消失）；完整测试通过。

- [x] **P3-51**（防御性，正常流程不可达）P3-45 的锚点回收缺少两处防御：① 祖先/后代回溯没有 `visited`（与 P3-46 同类的环形条目防御缺口）；② 若所有祖先锚点都被回收（如导入的根锚点链），`effective` 仍停在将被删除的 id 上，`source.seek(effective)` 在完整克隆上仍成功，于是新锚点挂在待删父节点下，重写后 `from_jsonl` 因未知 parent 失败，`prune_orphan_user_message` 静默返回 false。
  方案：回溯带 visited；回收后若 `remove_ids.contains(effective)`，放弃本轮回收（或直接返回 false 并保留原会话），避免生成孤儿锚点。
  二次复核（2026-12-07，PASS8）：**部分成立/防御性**。① 环不可达：`yoagent::Session::from_jsonl` 要求 parent 已出现（前向引用即报错），`append`/`seek` 也不会造环；② 只有“根节点本身是 `head_anchor`”的导入/手写 JSONL 才能让整条祖先链都被回收——正常裁剪生成的锚点父节点必然是非锚点前驱。保留为低优先防御缺口，不阻塞功能。
  已关闭（2026-12-07，采用方案 B，不修复）：在 `prune_orphan_user_message` 的回收代码处写明所依赖的 `from_jsonl` 树不变量与“不设 visited/effective 守卫”的理由。P1-27 修复后新增“根级锚点永不回收”约束，`effective` 始终能走到保留祖先，② 的结构性前提消失；visited 仍依赖合法 JSONL 无环，属防御性缺口。不为不可达状态增加分支（与最小改动一致）。

- [x] **P3-52** P3-36 的两条回归测试硬编码 token 算术（400 字符≈100 token、4000 字符≈1000 token），依赖 `message_tokens = bytes/4`。估算器一旦调整（例如 CJK 感知）测试会误报。
  方案：用 `estimate_entry_tokens` / `message_tokens` 从 fixture 反推 `keep_recent_tokens` 与 overhead 阈值，而不是写死 250/100 与 0.15。
  二次复核（2026-12-07，PASS8）：**不成立（不作为缺陷）** → `D-17`。fixture 全是 ASCII、估算器确定性；`message_tokens` 实际为 bytes/4 + 4，阈值仍成立（104/208/312 与 1004/2004）；bytes/4 是 AGENTS 明确的历史估算口径，估算器变更属于契约变更，相关测试本就需要同步复核。若将来确实要降低耦合，可再从 `estimate_entry_tokens` 反推阈值，属可选重构。

---

## 第八轮（2026-12-07，PASS9 复核）

> 复核 `1cefeef`（P1-27 根级 head_anchor）与 `d3b0302`（文档）。逐项检查了失败根裁剪、根锚点构造/序列化、单根空会话、P3-45 回收交互、flush/reopen 与后续 append，未发现功能缺陷；另登记 2 条体验/可观测性缺口，待逐步修复。

### P3（体验 / 可观测性）

- [x] **P3-53** 根级 `head_anchor` 在树选择器中不可见，空分支切换走后无法再选回。
  证据：`entry_display_info` 把未识别的扩展条目归为 `("settings", true, text)`（`tree_selector.rs`），默认过滤隐藏；P1-27 生成的根锚点 `parent_id = None`，`select_initial` 的祖先回溯找不到可见祖先，只能回退第一条并显示“当前叶不可见”。通过树选择器切到其它根后，树里没有任何可见节点代表这条空分支，无法把 head 切回它（空分支无内容，因此无数据损失，但会丢失该分支的继续位置/身份）。
  方案 A（推荐）：在 `entry_display_info` 中把 `kind == KIND_HEAD_ANCHOR && entry.parent_id.is_none()` 渲染为可见节点（如 role `empty`、文本 `（空分支）`），非根锚点继续隐藏；补树选择器测试（默认过滤可见、可选中、切换后恢复）。需要把 `KIND_HEAD_ANCHOR` 提升为 `pub(crate)` 或在 tree 模块复用常量。
  方案 B：维持隐藏，在 AGENTS/帮助中注明“空分支不可从树中重新选中”，不修代码。
  已解决（2026-12-07，采用方案 A）：`KIND_HEAD_ANCHOR` 提升为 `pub(crate)`；`entry_display_info` 对 `parent_id.is_none()` 的锚点返回 `("empty", false, "（空分支）")`，默认过滤可见、可直接选中，非根锚点仍隐藏；渲染时省略 role 标签，行内容保持为可读的 `（空分支）`。回归测试 `root_head_anchor_is_a_visible_empty_branch`（根锚点直接选中、渲染文案、切到其它根后仍在过滤列表）；`fmt/check/clippy/test --workspace` 全过（lib 671）。

- [x] **P3-54** 工具/stop 钩子的 panic 告警要等到下一次用户提示词才显示。
  证据：P2-38 的 `catch_hook_panic` 对所有钩子 panic 调用 `record_hook_warning`，但 TUI 只在 `reject_user_prompt` 里 `take_hook_warnings()`；user-prompt 钩子错误即时显示，工具/stop 钩子的告警会滞留到下一次提交（若用户直接退出则丢失；session-end 的告警也不会被消费）。
  方案 A（推荐）：新增 `drain_hook_warnings(app)`（与 `reject_user_prompt` 共用），在 `TurnEnd`/`AgentEnd` 处理时取走并合并到状态栏；若同时存在 provider 错误，合并显示而不是互相覆盖。补测试覆盖“工具钩子 panic 后回合结束即出现告警”。
  方案 B：仅在 A 的基础上把告警并入 `status_text` 持久字段，避免占用聊天区。
  说明：print 模式终端未激活时 panic 仍由默认 hook 打到 stderr，本项只针对 TUI。
  已解决（2026-12-07，采用方案 A）：`pending_hook_warnings()` 统一取走并拼成一条状态文本，`reject_user_prompt` 复用它；`TurnEnd` 用 `combine_turn_status(provider_error, hook_warnings)` 合并 provider 错误与钩子告警后一次 `show_status`，不再互相覆盖。工具/stop 钩子的 panic 在回合结束时即时显示；session-end 发生在退出路径，告警仅记录到 tracing（终端随后关闭，无法可靠呈现）。回归测试 `turn_status_merges_provider_error_and_hook_warnings`；`fmt/check/clippy/test --workspace` 全过（lib 672）。

---

## 第九轮（2026-12-07，PASS10 根因审查）

> 从 provider 请求体、压缩、会话树、工具结果与 UI 统计逐层审查，重点看 DeepSeek 前缀缓存与分支会话的正确性。用临时集成测试复现了 2 条 P1、1 条 P2；另发现 2 条 P2 与 1 条 P3。修复顺序：**P1-28/29 → P2-40 → P2-39 → P2-41 → P3-55**；先同步 AGENTS/arch 契约，再改代码。复现用临时测试已删除。

### P1（上下文 / 数据正确性）

- [x] **P1-28** 压缩输入混入其它分支：`_run_compaction` 用 `self.inner.get_entries()`（全部条目）调用 `prepare_compaction`，而该函数约定输入是 root→head 路径。后果：`messages_to_summarize` 会包含被放弃分支的消息；`boundary_start`/`previous_summary` 可能来自另一分支；`firstKeptEntryId` 可能指向不在当前路径的条目，压缩后 `build_context` 找不到它，当前分支的保留消息可能整体丢失，摘要内容泄漏其它分支。
  证据（临时集成测试）：构造 `m1,a1` 主分支 + 从 `m1` 分叉的 `OFF-BRANCH` 分支 + 回主分支追加 `m3,a3`；`prepare_compaction(s.get_entries(), ...)` 的 `messages_to_summarize` 为 `["m1","a1","OFF-BRANCH-USER","off-branch-asst"]`，而 `prepare_compaction(&branch, ...)` 为 `["m1","a1"]`。触发路径：`/compact`、自动压缩、溢出恢复、归档压缩。
  方案：`_run_compaction` 改用 `self.inner.get_branch(None)` 作为输入；为避免图片上下文整条克隆，可把 `prepare_compaction` 改为接收 `&[&SessionEntry]`（测试相应调整）。补一条“分叉会话压缩只包含当前分支”的回归测试。
  已解决（2026-12-07）：新增 `AgentSession::compaction_entries()`（`get_branch(None)`），`_run_compaction` 只从当前分支取输入；`find_cut_point` / `prepare_compaction` 改为接收 `&[&SessionEntry]`（测试同步），避免复制图片上下文。回归测试 `compaction_entries_stay_on_the_current_branch`；AGENTS/arch 已先补“压缩仅限当前分支”契约。

- [x] **P1-29** 两次以上压缩后 `build_context` 重放已摘要消息：`session.rs:1230-1251` 的 `past_compaction` 在路径上**第一个** compaction 条目就置位，而不是最后一个；此后所有非 compaction 条目都会追加，包含最后一次摘要已经折叠的消息。
  证据（临时集成测试）：`m1,a1,C1(summary1, keep a1), m2,a2,C2(summary2, keep a2)` 的上下文为 `summary2 + m2 + a2`；`m2` 已被 C2 摘要，却被再次重放。长会话第二次自动压缩后会让上下文膨胀、聊天区重复显示，并可能反复触发压缩。
  方案：先求路径上最后一个 compaction 的下标；扫描时只在“最后一个 compaction 之后”或“`firstKeptEntryId` 之后且不晚于最后一个 compaction”时追加。补“两次压缩不重放已摘要消息”的回归测试（含压缩后新增消息）。
  已解决（2026-12-07）：`build_context` 改为从最新摘要的 `firstKeptEntryId` 位置开始重放（缺失时从最后一次 compaction 之后开始），跳过所有 compaction 条目；较早压缩折叠的内容不再出现。回归测试 `multiple_compactions_do_not_replay_summarized_messages`（两次压缩 + 压缩后新消息）；AGENTS/arch 同步“最新摘要 + firstKept 之后”契约。

### P2（功能 / 恢复路径）

- [x] **P2-39** 分支导航摘要生成后被丢弃：`summarize_branch_navigation` 生成 `full_summary` 并记录摘要成本，`set_branch` 把它作为返回值交给调用方；`app_impl.rs` 的树切换用 `Ok(_)` 忽略返回值，且 `append_branch_summary` 只有测试调用。结果：文档承诺的“被放弃分支摘要进入新分支上下文”不生效，用户为摘要付费但看不到内容。
  证据：`append_branch_summary` 全仓仅 `session.rs:2256` 测试使用；`set_branch` 返回的 `Option<String>` 在生产调用点被丢弃。
  方案：`set_branch` 在 `set_leaf_id` 成功后 `append_branch_summary(old_leaf, &summary, None)` 并 `ensure_flushed`，使摘要成为新分支上的 `session/branch_summary`（不进入失败轮裁剪）；补 mock provider 的回归测试断言切换后上下文包含摘要。
  已解决（2026-12-07）：`set_branch` 在 seek 成功后把摘要追加为新分支上的 `session/branch_summary`（`fromId` = 原 leaf）并 flush；seek 失败时不会追加。新增 `tests/branch_summary.rs`：脚本化 mock 服务端返回摘要后，断言条目 parent 为目标 entry、head 为该摘要、`build_context` 重放摘要内容。

- [x] **P2-40** 尾部 compaction 让失败回合无法被裁剪：`prune_orphan_user_message` 的尾部跳过只认 `is_session_metadata`（排除 compaction/branch summary），若最后一轮失败后自动/手动压缩追加了 `session/compaction`，裁剪会把 compaction 当成最后对话条目而返回 false，失败 user 留到下一回合（可能连续 user / 重复提示）。
  证据（临时集成测试）：`user("failed") → user("prior") → error → append_compaction(...)` 后 `prune_orphan_user_message()` 返回 false。TUI 在 `AgentEnd` 无条件设置 `pending_auto_compact`（`events.rs:255`），手动 `/compact` 也不先裁剪。
  方案：裁剪的“尾部非对话条目”同时包含 `KIND_COMPACTION` 与 `KIND_BRANCH_SUMMARY`（或改名 `is_non_turn_trailing_entry`）；并在自动/手动压缩前先裁剪孤儿回合（或在出错回合后不触发自动压缩），避免为失败回合生成摘要。补两条回归测试（尾部 compaction 可裁剪、压缩前裁剪）。
  已解决（2026-12-07）：尾部判定改为 `is_non_turn_trailing_entry`（所有 `session/*`，含 compaction/branch summary）；`_run_compaction` 在阈值检查后先裁剪孤儿 user 并 flush，自动/手动/溢出压缩都不会为失败回合生成摘要。回归测试 `prune_sees_through_a_trailing_compaction`、`compaction_prunes_the_failed_turn_first`；AGENTS/arch 同步。

- [x] **P2-41** 工具结果中的多段文本被静默丢弃：`build_request_body` 对无图片的 `ToolResult` 取 `content.iter().find_map(Text)` 只发送第一段文本；MCP 适配器会把服务端的多个 content block 1:1 映射为 `Vec<Content::Text>`，因此第二个及之后的文本不会进入请求。
  证据：`openai_compat.rs:865-872`；`mcp/mod.rs` 的 `execute` 将 `McpContent::Text` 逐个转成 `Content::Text`。
  方案：无图片时把全部 `Content::Text` 按顺序用 `\n` 连接（或改为 parts 数组），保留现有单文本为字符串的兼容路径；补 unit test 覆盖多 Text tool result。
  已解决（2026-12-07）：`build_request_body` 的无图片 tool result 改为按顺序收集全部 `Content::Text` 并用 `\n` 连接；单文本仍序列化为字符串。回归测试 `tool_result_keeps_all_text_blocks`。

### P3（UI 一致性）

- [x] **P3-55** 分支切换后部分 UI 仍按“全部条目”统计：footer 的 context% 取 `get_entries()` 中最后一条 assistant（可能是刚放弃的分支），model/thinking 也取最后一个变更条目；`/copy` 的 `CopyLastMessage` 同样从全部条目倒序找 assistant。切到旧分支但尚未追加新消息时，footer 与复制结果会指向错误分支。
  方案：这些“当前状态”读取改用 `get_branch(None)`；成本/token 累计若希望保留文件级总账，明确区分并注明。
  已解决（2026-12-07）：footer 的 context%/最新缓存命中率与 `FooterDataProvider` 的模型变更改读 `get_branch(None)`；`/copy` 的最后 assistant 同样取当前分支；成本/token 累计保持文件级总账不变。回归测试 `model_refresh_uses_the_current_branch`。
  后续修正（P3-62）：model/thinking 是全局运行时状态，不随分支回退；相关读取已从会话条目移到 `Footer::set_active_model` / `set_thinking_level`，context%/缓存命中率仍按当前分支。`model_refresh_uses_the_current_branch` 已随 `FooterDataProvider` 的模型扫描一并移除。

## 第十轮（2026-12-07，PASS11 OCR 审查）

> 使用 Alibaba Open Code Review（`ocr` v1.14.9，`deepseek` provider + `deepseek-flash`）审查 `055d8cc..9bc7ada`。三轮合并覆盖 11/19 个文件（其余因 provider 响应中断/预算耗尽未完成），共 13 条不同意见；修复 10 条，微优化与测试竞态 3 条经复核不成立或收益不足（→ D-18）。修复顺序：分支裁剪 → Rhai/panic → provider/print/API 守卫 → UI 告警。

### P1（数据正确性）

- [x] **P1-30** 切到 user 节点后的分支摘要会被孤儿裁剪误删：P2-40 把所有尾部 `session/*` 当作元数据跳过；`set_branch` 在 seek 到 user 后追加 `session/branch_summary`，下一回合开始或压缩前的 `prune_orphan_user_message` 会跳过摘要、把该 user 当成失败回合，从它起删除 user 与已付费摘要。
  证据（OCR）：`session.rs` 的尾部跳过逻辑；布局 `... user_id -> branch_summary` 由 `AgentSession::set_branch` 直接产生。
  方案：尾部扫描记录是否跳过 `branch_summary`；若最后非元数据条目是 user 且尾部含 `branch_summary`，判定为分支目标并跳过裁剪；error assistant 仍按失败回合裁剪。
  已解决（2026-12-07）：`prune_orphan_user_message` 按上述规则区分分支目标与失败回合；回归测试 `prune_keeps_branch_target_before_trailing_summary` 断言 user 与摘要都保留；AGENTS/arch 同步契约。

### P2（功能 / 健壮性）

- [x] **P2-42** Rhai user-prompt 钩子的合法 map 返回被误报：`#{}` / `#{ block: false }` 在 map 分支中 `blocked=false` 后落到 `!result.is_unit()`，每次提示都产生“返回值无法识别”告警，而告警内容恰好建议用户返回该形式。
  已解决（2026-12-07）：map 分支在 `blocked=false` 时直接 `return None`（放行）；只有非 unit/string/map 的类型告警。回归测试 `test_rhai_user_prompt_pass_map_does_not_warn`；AGENTS/arch 补充放行返回值契约。

- [x] **P2-43** panic payload 只把 `\n`/`\r` 换成空格，`\t`、ESC/OSC 等控制字符会原样进入 `status_text`；`theme::apply_style` 会重新输出文本中的转义码，恶意或异常的钩子 panic 可破坏 TUI 显示。
  已解决（2026-12-07）：`panic_payload_text` 单次遍历把全部 `char::is_control()` 替换为空格，并在截断 200 字符后追加省略号；测试 `panic_payload_text_strips_control_chars`、`panic_payload_text_truncates_after_sanitizing`。

### P3（一致性 / 体验）

- [x] **P3-56** 工具结果的空文本块会产生多余换行：P2-41 的无图片路径拼接所有 `Content::Text`，但未过滤空串；`["", "result"]` 会变成 `"\nresult"`，与图片路径 `content_to_openai` 跳过空文本块的行为不一致。
  已解决（2026-12-07）：拼接前过滤 `text.is_empty()`；`tool_result_keeps_all_text_blocks` 增加空块断言，输出仍为 `first block\nsecond block`。

- [x] **P3-57** print 模式把自动压缩的 `Err` 结果打印成“自动压缩已跳过”，与实际失败语义不符，也不利于排查 P3-42 的 usage 差异。
  已解决（2026-12-07）：改为“自动压缩失败：{message}”；`Skipped` 仍不输出。

- [x] **P3-58** `PanicHookSuppression` 是 `pub` 守卫但未标记 `#[must_use]`；调用点若丢弃返回值会立即恢复 panic hook，静默破坏 P2-38 的隔离。
  已解决（2026-12-07）：给守卫类型加 `#[must_use = "..."]`。

- [x] **P3-59** 树选择器每次过滤/搜索按键都通过 `index_of_entry` 线性扫描 `filtered_indices`，祖先回溯叠加后为 O(n·depth)，大会话搜索可能卡顿。
  已解决（2026-12-07）：`apply_filter` 重建 `visible_positions: HashMap<entry_id, position>`，`index_of_entry` 改为 O(1)；现有过滤/重定位/隐藏 leaf 测试继续覆盖行为。

- [x] **P3-60** TUI 内 `render_memory_blocks` 用 `eprintln!` 输出记忆加载告警，raw mode 下会被下一次重绘覆盖，用户看不到。
  已解决（2026-12-07）：告警改走 `tracing::warn!` + `record_hook_warning`，由回合结束的状态栏统一显示。

- [x] **P3-61** 会话结束钩子期间产生的 panic 告警进入队列后，TUI 退出路径不再消费，诊断丢失。
  已解决（2026-12-07）：退出时在终端恢复后调用 `pending_hook_warnings()` 并写到 stderr；与 P3-60 共用同一队列。

- [x] **P3-62** 分支切换后 footer 的模型显示可能旧值/错误：P3-55 改为只读当前分支的 `session/model_change`，但模型/thinking 变更实际是 app 全局状态，不随分支或会话切换回退。若当前分支没有该条目，footer 保留上一个值；若当前分支只有较旧的条目，则会用旧模型覆盖当前模型；切到旧会话时也会显示该会话的历史模型，而下一请求仍用 `app.model`。
  已解决（2026-12-07，采用“显示运行时状态”）：footer 的 model/provider/thinking 不再从会话条目推断，改由 `Footer::set_active_model` / `set_thinking_level` 在启动、模型切换、思考切换时直接同步；`FooterDataProvider` 删除模型扫描字段与方法。P3-55 的 context%/缓存命中率仍保持当前分支作用域。回归测试 `refresh_keeps_runtime_model_and_thinking` 验证刷新统计不会覆盖运行时模型/思考。

---

## 第十一轮（2026-12-07，PASS12 编码 loop 特化规划）

> 背景：PASS11 后对比了 Strix、Reasonix、grok-build 的 agent loop。结论已记录为 D-19：**保留 yoagent 作为薄内核，在 rab 侧新增 CodingTurnPolicy，不整体替换 loop**。Phase 1 的 loop 健壮性与 Phase 2 的 L-1/L-2 已完成；Phase 3 的 L-3 已评估，结论为暂缓（→ D-20）。
>
> 编码特化的判断标准：plan → edit → verify → repair 闭环是否稳定；DeepSeek 前缀缓存是否保持 append-only；长会话 compaction 是否不丢上下文；中文状态/错误是否可解释。

### 已确认的 loop 缺陷 / 风险

- [x] **P2-44** DeepSeek reasoning-only / 空最终答复不恢复：`events.rs` 在 `AgentEnd` 检测到没有可见文本/工具调用时只显示“模型返回了空响应”，没有重试或可见最终答复恢复。DeepSeek 可能返回 `reasoning_content` 而没有 `content`，用户看到的是一条空回复。
  证据：`src/agent/ui/app/events.rs:303-320`（只检测、不恢复）；`openai_compat.rs` 已正确处理 `reasoning_content` 重放，但没有空答复恢复。空响应与 stop gate 的关系另见 P3-65。
  方案：在回合结束策略中识别“无可见最终答复”（无 Text、无 ToolCall、非 provider error/overflow），追加一条合成恢复消息并重新进入循环；最多 2–3 次；耗尽后以明确错误结束。合成消息必须 append-only，不重写历史；TUI 与 print 共用同一策略，print 失败走 `--json` 错误契约；持久化/UI 展示语义在实现前单独定稿。
  已解决（2026-12-07）：新增 `src/agent/recovery.rs`，TUI 与 print mode 共用 `detect_final_issue`/`RecoveryState`；空答复最多 2 次恢复，合成消息带 `[rab-recovery]` 标记、仅存在于当前请求、不写入 session 也不显示。print 集成测试 `empty_final_recovers_with_visible_answer`、`empty_final_stops_after_recovery_budget` 覆盖成功与预算耗尽。

- [x] **P2-45** `StopReason::Length` 被当作正常结束：provider 把 `finish_reason=length` 映射为 `StopReason::Length`，但事件层/loop 没有专门处理；只要 assistant 有文本，就按普通最终答复结束（或触发 stop gate），用户不知道代码/回答被截断。
  证据：`src/provider/openai_compat.rs:584`；`events.rs` 只按 `ToolUse`/错误/空内容分类，没有 `Length` 分支。
  方案：对 `Length` 且无工具调用的文本回合追加一次“继续未完成回答”的合成消息，最多 1–2 次；TUI 状态栏与 print 输出都标注“已续写/仍被截断”；仍为 `Length` 时明确报错。保持 append-only，不与空答复恢复重复触发。
  已解决（2026-12-07）：同一 `RecoveryState` 对 Length 独立计 2 次；TUI 状态“模型输出被截断，正在续写…”，print 输出同名状态；预算耗尽以中文错误结束。print 集成测试 `length_final_recovers_with_continuation` 覆盖“部分文本 + 续写”两段保留。

- [x] **P3-63** 主 loop 没有实际预算上限：TUI 与 print 模式都设置 `max_turns: usize::MAX`、`max_total_tokens: usize::MAX`、`max_duration: u64::MAX`；模型连续调用工具时可能长时间运行/产生不可控费用。
  证据：`src/agent/ui/app/agent.rs:270-274`、`src/cli/print_mode.rs:199-203`；摘要压缩仍使用独立的 `max_turns=1`，不受影响。
  方案：增加 `agent.maxTurns`（默认 256，`0` 表示不限制）及可选的 `maxDurationSeconds`/`maxTotalTokens` 设置；TUI 状态栏与 print `--json` 都报告停止原因。默认值在实现前确认，避免破坏合法长任务。
  已解决（2026-12-07）：新增 `src/agent/loop_policy.rs` 的 `LoopLimits::from_settings`，TUI 从 `app.settings`、print 从 `AgentSession::loop_limits` 使用同一映射；设置解析/默认值测试覆盖 `maxTurns/maxTotalTokens/maxDurationSeconds` 与 `0=unlimited`。摘要压缩的固定限制不变。

- [x] **P3-64** 缺少重复工具调用/无进展守卫：连续相同 `tool + 参数`（例如反复 `read`/`grep` 同一路径）不会被识别；模型可能在原地打转并持续消耗上下文。当前只有扩展 stop gate，且它面向“要求继续”，不是无进展检测。
  证据：全仓无 stationarity/repeated-tool/no-progress 逻辑；只有 `stop_hooks` 扩展点。
  方案：每回合记录 `(tool_name, normalized_args)` 指纹；连续 3 次相同调用注入一次提醒，连续 5 次停止本轮并报告；v2 再考虑结果哈希/无副作用调用。守卫只做自动保护，不是权限层，不改变 `bash` 按命令执行的约定。
  已解决（2026-12-07）：新增 `StationarityGuard` 并作为 yoagent tool middleware 安装到 TUI/print 主 Agent；只对只读导航工具计数，第 3 次返回 Deny 提醒、第 5 次由 `before_turn` 停止；`bash/edit/write` 等副作用工具重置连击。单元测试覆盖 nudge/hard-stop 与不同参数/工具重置；TUI/print 状态与错误使用同一 `stop_reason`。

- [x] **P3-65** 空响应的 stop gate 契约不一致：`events.rs` 的注释称“用户主动停止、供应商错误、空响应时不触发” stop gate，但实际只有用户主动停止路径设置 `suppress_stop_gate`（`:242`）；空响应分支没有设置，stop hooks 仍会收到空的 `last_assistant_text` 并可能要求继续。
  证据：`src/agent/ui/app/events.rs:242`、`:303-324`；空响应分支只 `break`，未设置 `suppress_stop_gate`。
  方案：先定契约——空响应恢复（P2-44）期间应抑制 stop gate，避免验证钩子把空答复当成“可继续”；恢复失败后是否允许 stop gate 再介入需明确。实现时让注释与代码一致，并补测试。
  已解决（2026-12-07）：`recovery::stop_gate_allowed(recovery_requested, suppressed, had_error)` 统一 TUI/print 判断；空答复/长度恢复及预算耗尽均跳过 stop gate，注释与行为一致。回归测试 `recovery_suppresses_stop_gate`。

### 功能增强（L 系列，不计入缺陷编号）

- [x] **L-1** 编码回合状态：当前 rab 靠 system prompt 要求“先读再改”，但 loop 没有 `read_files`/`edited_files` 状态。增加内存态 `CodingTurnState`，按用户回合重置；先做软策略：`write` 覆盖未读的既有文件时提示。默认不硬阻断，不引入权限层；验证状态由 L-2 处理。
  已解决（2026-12-07）：`CodingTurnState` 在 TUI/print 的 `ToolExecutionStart` 记录 read/write/edit；`write` 覆盖已存在且本回合未读的文件时只显示软状态/print 警告；新文件与 read-before-write 不告警。状态在 fresh 用户回合重置，stop gate/溢出/恢复续跑保留。
  验收：单元测试 `coding_state_warns_on_unread_overwrite` 覆盖未读写、重复写、新文件、读后写；前缀缓存不受影响。

- [x] **L-2** 验证闭环增强：在 L-1 的回合状态上增加 `verification` 跟踪，提供可配置的“编辑后验证提醒/stop gate 建议”，识别 `fmt`/`check`/`clippy`/`test` 等命令；默认软提醒，用户可关闭；是否升级为 stop gate 由后续决策，不默认硬门禁。
  已解决（2026-12-07）：`CodingTurnState` 记录 bash 中的常见验证命令（cargo/pnpm/npm/yarn/go/make/just + fmt/check/clippy/test/lint/build，以及 pytest/eslint/tsc）；验证结果记录 Passed/Failed，编辑后重置为 NotRun；`agent.verifyReminder`（默认 true）控制回合结束的一次性软提醒，不做硬门禁。单元测试覆盖验证通过/失败、编辑后失效、关闭提醒与命令识别。

- [ ] **L-3** 最小 todo/plan 状态：当前没有持久任务清单，只有 prompt 的“先方案后代码”。评估结论：**暂缓，不实现**（→ D-20）。现有 system prompt 的“先方案后代码”、session tree、compaction 和 stop gate 已覆盖个人交互式编码的大部分计划需求；专用 todo 会增加常驻工具 schema、TUI/分支/压缩语义，收益未验证。触发条件与最小设计见 D-20。
  验收（若未来实现）：多步任务可读写清单；清单不污染 LLM 前缀（或作为 append-only 用户可见提示）；TUI 有最小展示；不影响单步任务。

### 范围外（本轮明确不做）

- Strix 的自主渗透生命周期、沙箱、多 agent、审批：与个人编码 agent 目标不符。
- Reasonix 的 evidence ledger、guardian、delivery readiness、plan mode：产品假设过重，且上游已停止维护。
- grok-build 的 actor/ACP/telemetry/TUI 架构：耦合过深，只借 loop 机制。
- 自研 loop kernel：会重复 yoagent 已做对的流式/工具/steering/compaction 逻辑，并放大前缀缓存与 session 回归风险。

### 分阶段开发计划

**Phase 0 — 契约与测试夹具（不改变行为）**
- 明确合成恢复消息的持久化/UI 语义（是否进入 session、是否显示、如何避免被后续 prune 误删）。
- 增加 mock provider / 循环事件测试夹具，先覆盖空答复、`Length`、重复工具调用、预算停止四类场景。
- 更新 HANDOVER/AGENTS/arch 的 draft 契约；不勾选任何实现项。

**Phase 1 — loop 健壮性（P2-44 / P2-45 / P3-63 / P3-64 / P3-65）**
1. [x] 公共 `RecoveryPolicy`、空答复恢复（P2-44）、stop gate 契约（P3-65）。
2. [x] `Length` 续写（P2-45）。
3. [x] 接入可配置预算（P3-63），TUI/print 都报告停止原因。
4. [x] 增加 stationarity 指纹与提醒/停止（P3-64）。
- 依赖：Phase 0 的合成消息语义与测试夹具（已完成恢复部分）。
- 验证：mock 集成测试、缓存 `cache shape` 仍为 `Append`、print `--json` 契约、正常回合回归。

**Phase 2 — 编码不变量（L-1 / L-2）— 已完成**
- [x] 在 Phase 1 的回合状态上增加 read/edited/verification 跟踪与软提醒。
- [x] 先只做状态与提示，不改变工具执行；验证提醒可配置（`agent.verifyReminder`）。
- 验证：工具事件/状态测试、无前缀重写、TUI 状态与 print 输出。

**Phase 3 — 任务结构（L-3）：评估完成，暂缓**
- [x] 评估最小 todo/plan 的收益与成本；结论为暂缓（→ D-20）。
- 未实现；若未来出现明确的计划丢失/多步任务需求，再按 D-20 的最小设计重开。
- 验证（未来）：多步任务、分支切换、压缩后清单保留语义。

**Phase 4 — 收尾**
- 全量 `fmt/check/clippy/test`、`check-eol.sh`；更新 HANDOVER 勾选与验证基线。
- 用 `RAB_LOG=debug` 对比改动前后的 `cache shape`/`cache usage`，确认没有引入 `Rewrite`。
- 未经明确要求不 commit/push。

---

## 第十二轮（2026-12-07，PASS13 生命周期注入）

> 目标：补齐 loop 循环中的上下文/提示词注入与 turn 级观察点。参考了 Reasonix `host_notice.go`（turn-tail、去重、最多 8 条、绝不改缓存前缀）与 grok-build 的 `system_reminder`/interjection 设计（隐藏提醒与可见 steer 分离、安全点注入）。只借思路，不复制实现。

### 功能增强（L 系列）

- [x] **L-4** Loop context 注入：新增 `Extension::loop_context_hooks` 与 `LoopContext { messages }`。每个 LLM 请求前，provider 调用全局 hook 注册表，把结果以 `[loop-context]` 标记追加到**请求尾部**；单个请求最多 8 段/4000 字符，去重、panic 隔离。注入只修改本次请求，不写入 session、不显示在 TUI；`PrefixGuard` 在缓存诊断中忽略该瞬态尾部，历史前缀仍按 append 判定。TUI/print 的主 provider 都安装同一 callback。
  验证：`loop_context_hooks_are_bounded_deduplicated_and_panic_isolated`、`loop_context_is_appended_as_marked_user_message`、`prefix_guard_ignores_transient_loop_context`。

- [x] **L-5** Turn 观察钩子：新增 `Extension::turn_hooks` 与 `TurnContext { phase, last_assistant_text, stop_reason }`；TUI/print 在 `TurnStart`/`TurnEnd` 调用，只读、返回值忽略、panic 隔离。用于日志/telemetry/状态观察，不承担注入。
  验证：`turn_hooks_observe_start_and_end`。

- [x] **L-6** Rhai 暴露：`add_loop_context_hook` / `add_turn_hook`。返回值与预算语义已固定：loop context 处理函数收到 `#{ message_count }`，返回字符串、字符串数组或 `()`，其它类型 fail-open 且每个 hook 只告警一次；预算（8 段/4000 字符、trim、去重）仍由 native `run_loop_context_hooks` 统一执行。turn 处理函数收到 `#{ phase, last_assistant_text, stop_reason }`，返回值忽略；脚本错误同样 fail-open + 每 hook 一次告警。
  验证：`test_rhai_loop_context_and_turn_hooks`（字符串数组返回、空 `()`、turn 观察）、`test_rhai_loop_context_unrecognized_return_warns`（非法返回告警）；`fmt/check/clippy/test --workspace` 全过（lib 701）。

- [x] **L-7** 可见 steering 注入：新增 `Extension::steer_hooks`（Rhai `add_steer_hook`），只在用户发起的回合开始时运行一次；返回的 `SteerMessage` 走现有 `agent.steer` 队列，因此 TUI 正常展示并由 `MessageEnd` 持久化为 user 消息，print 模式随首轮 prompt 写入历史并把文本写到 stderr。宿主续跑（goal/stop gate/overflow retry/empty-final recovery）不运行，避免干扰自驱与恢复。native registry 按 `(source, dedupe_key)` 去重，每回合最多 2 条、每条 1000 字符；Rhai 支持字符串、字符串数组、`#{ dedupe_key, text }` 或混合数组，格式错误 fail-open 并单次告警。验证：`steer_hooks_are_bounded_deduplicated_and_panic_isolated`、`steer_hook_truncates_long_text`、`steer_hooks_run_only_for_user_originated_turns`、`test_rhai_steer_hooks`；`tests/print_mode_steer.rs` 验证 print 会话顺序持久化，`tests/print_mode_steer_overflow.rs` 验证整批裁剪/重发与恢复回合溢出；`fmt/check/clippy/test --workspace` 全过（lib 754）。

### 开源借鉴结论

- Reasonix 的 host notice 队列直接验证了“尾部 append + 去重 + 条数上限”的做法；rab 采用同样的边界，但保持 ephemeral（不写历史）。
- grok-build 把隐藏 `system_reminder` 与可见 interjection 分开，并在工具安全点 drain；rab 先实现隐藏上下文，可见 steering 留作 L-7。
- 不引入它们的 actor/ACP、interjection 持久化或 UI 广播；rab 的 TUI/print 事件层足够承载观察 hook。

---

## 第十三轮（2026-12-07，PASS14 L-6 复核）

> 复核 L-6 Rhai 暴露与 loop context 的预算/缓存交互。确认压缩摘要 provider 不安装 loop context（不会注入摘要请求）、`PrefixGuard` 过滤路径与序列化形态一致；发现并修复 1 条预算缺口。

### P3（预算一致性）

- [x] **P3-66** loop context 未计入 compaction 预算：隐藏尾部每次请求最多 4000 字符（UTF-8 最坏约 4026 token），但 `should_compact` 的固定开销只含系统提示与召回块，`estimated_tokens_after` 同样漏算；接近阈值时可能把请求推过窗口，只能靠溢出恢复。
  已解决（2026-12-07）：`extension::hooks` 导出 `MAX_LOOP_CONTEXT_FRAGMENTS/MAX_LOOP_CONTEXT_CHARS` 与 `LOOP_CONTEXT_MAX_TOKENS = 4100`（按 `bytes/4` 估算器的严格上界）；`loop_context_overhead_tokens()` 仅在有注册钩子时返回该上界。`AgentSession` 增加显式 `loop_context_overhead_tokens` 字段（默认 0），由 TUI 启动、模型切换、召回刷新、`refresh_agent_config`（`/extensions`、`/new`、切换、`/reload`）与 print 启动写入；压缩阈值固定开销、二次折叠分母与 `estimated_tokens_after` 均使用该字段。显式字段避免并行测试查询全局注册表导致阈值抖动。回归测试 `loop_context_overhead_is_reserved_only_when_registered`；`fmt/check/clippy/test --workspace` 全过（lib 702）。

### 功能补齐（2026-12-07）

- **edit 语法验证**：tree-sitter 扩展的 `edit` before-hook 不再是空实现。仅当每条 `oldText` 在原文件中精确、唯一、互不重叠匹配时，重建编辑后的最终内容并复用 `write` 的 delimiter-balance + tree-sitter 校验；模糊匹配、未匹配或重叠编辑跳过校验，交给 `edit` 工具自身报错，避免误拦截。验证：`edit_hook_blocks_invalid_replacement_content`、`edit_hook_allows_valid_replacement_content`、`edit_hook_skips_unmatched_edits`、`edit_hook_validates_the_reconstructed_content`；`fmt/check/clippy/test --workspace` 全过（lib 706）。

- **剪贴板图片输入**：新增 `/image paste`（TUI）。Linux 下优先 `wl-paste`（Wayland），回退 `xclip`（X11）；按 PNG/JPEG/GIF/WebP 优先级选择剪贴板类型，原始字节上限 32 MB，写入系统临时文件后复用现有 `/image <path>` 附件管线（格式、缩放、4.5MB base64 与 8/16 张预算不变）。缺少工具、非图片剪贴板、执行失败均返回中文可操作错误。验证：`prefers_png_regardless_of_list_order`、`ignores_unsupported_types`、`maps_supported_mimes_to_extensions`、`writes_temp_image_with_matching_extension`；`fmt/check/clippy/test --workspace` 全过（lib 710）。

---

## 第十四轮（2026-12-08，有界 Goal Supervisor）

> 目标：在 yoagent 薄内核之上提供显式、有界、确定性的 loop 自驱；不做无界续跑，不改 yoagent，不使用隐藏注入。架构与实现取舍见 `D-22`。

### 功能增强（L 系列）

- [x] **L-8** 有界 Goal Supervisor（TUI + print）。
  - `src/agent/goal.rs`：`GoalSpec` / `GoalPhase` / `GoalAction` / `GoalSupervisor` 状态机。只有验证命令退出码 0 才 `Completed`；默认 28 轮（上限 50）、goal 总时长 3600s（`0` 不限）、可选 USD 上限；验证失败且本轮零编辑连续 2 轮 → 无进展停止；provider error / overflow / stationarity / 用户中断立即停止；TUI `checkpoint_every` 默认 1，失败后等待 `/goal continue`。
  - `src/agent/goal_runner.rs`：复用 `builtin::bash::resolve_shell`，在 workspace cwd 执行 `zsh -c <verify>`；`tokio::process` + 进程组 + 超时（默认 900s）杀进程组；输出清理并截尾 4000 字节。
  - TUI：新增 `/goal start|status|continue|stop`（双引号参数解析）；`App.goal` / `goal_verify_rx` / `goal_submission` / `pending_goal_outcome`；`TurnStartKind::Goal` 按新用户回合重置 recovery/coding/stop-gate 计数但保留 goal；`AgentEnd` 记录回合结果，主循环在 recovery/stop-gate/overflow/auto-compact 都结束后才验证；普通用户输入、Esc/Ctrl+C、`/stop` 暂停 goal；footer 通过 `set_extension_status("goal", ...)` 常驻显示；`/new`、会话切换/导入清空。
  - print：`--goal`、`--goal-verify`、`--goal-max-iterations`、`--goal-checkpoint-every`、`--goal-max-cost`、`--goal-max-duration`、`--goal-verify-timeout`；首轮使用 goal prompt，每轮失败后续跑；忽略交互 checkpoint；`--json` 仅在启用 goal 时附加 `goal: {iterations, completed, stopReason, lastExitCode}`；goal 每轮重置 recovery/gate/stationarity/coding 预算。
  - 续跑提示全部是可见、持久化的 user 消息（`[goal N/M] ...`），不写 `[loop-context]`、不改系统提示，缓存保持 append-only；goal 状态仅内存，不跨会话/进程。
  验证：`agent::goal` 10 项状态机测试、`goal_command_tests` 4 项解析测试、`goal_runner` 4 项执行/超时测试、`print_mode_goal` 3 项脚本化 SSE 集成测试、args goal 解析 2 项；`fmt/check/clippy/test --workspace` 全过（lib 731，print_mode_goal 3）。

---

## 第十五轮（2026-12-08，OCR PASS15）

> 使用 `ocr` v1.14.9（`deepseek` + `deepseek-flash`）审查 `0be319c^..HEAD` 的 Goal Supervisor 代码：19 个代码文件（用户排除 `*.md`，tests 默认排除）。运行 2m08s、802,889 tokens，`status=partial`：500k 聚合预算被超出，4 个分组均报 `review_limit_reached`，19 项中 11 项未完成。下列 10 条来自已完成部分，逐条复核全部成立并修复；覆盖率缺口见本节末尾。
>
> 修复完成后对工作区修复 diff 又跑了一轮 OCR（10 个代码文件，356,802 tokens，`status=partial`，8/10 项因预算未完成），新增 2 条低风险意见（P3-72/P3-73），同样已修复。

### P1（功能 / 退出契约）

- [x] **P1-31** print 模式 goal 与溢出恢复冲突：goal 回合遇到上下文溢出时 `on_turn_finished` 先把 supervisor 置为 `Failed` 并设置 `report.error`；外层溢出恢复随后压缩、清空 error、重发原 goal prompt 并 `continue 'turns`，但 supervisor 已终止，之后永远返回 `None`，验证不再运行、`goal` 报告缺失，最终以 `ok:true` 退出，停止原因也被吞掉。
  已解决（2026-12-08）：当 `overflow_detected && overflow_recovery && overflow_retries < overflow_retry_limit` 时跳过 goal 判定，保持 `Running` 交给外层重试；恢复失败/关闭时才由 goal 判定为失败。回归测试 `goal_survives_overflow_recovery_and_then_verifies`（413 → 两条摘要 → 重试 → 验证通过）。

### P2（行为 / 参数契约）

- [x] **P2-46** print 模式把 `[Agent stopped: ...]`（执行预算/最大 token）当作 `user_interrupted`，错误显示“用户中断”；且该标志跨 goal 轮粘滞，一旦某轮出现就永久停止后续目标。
  已解决（2026-12-08）：`TurnOutcome` 增加 `system_stopped`，goal 映射为“系统停止（执行预算/终止）”；`system_stop_detected` 移入 `'turns` 每轮作用域，不再跨轮粘滞。状态机测试覆盖 system_stopped。
- [x] **P2-47** `/goal` 参数 tokenizer 在双引号内无条件吞掉反斜杠，`--verify "printf 'a\nb'"` 变成 `anb`、`grep '\.'` 变成 `.`，静默改写唯一的完成判定命令。
  已解决（2026-12-08）：仅 `\"` 与 `\\` 转义，其余反斜杠原样保留；回归测试 `backslashes_in_verify_are_preserved`。
- [x] **P2-48** `--goal-*` 子参数在缺少 `--goal` 时除 `--goal-verify` 外都被静默忽略。
  已解决（2026-12-08）：`args::goal_parent_error` 汇总所有 goal 子参数并在缺 `--goal` 时报错；回归测试 `goal_subflags_require_goal_parent`。
- [x] **P2-49** skill/模板展开路径在暂停 goal 之前提前返回，用户消息被 supervisor 当成 goal 轮次自动验证并续跑。
  已解决（2026-12-08）：展开分支在提交前同样调用 `pause_goal("检测到用户输入")`。
- [x] **P2-50** `/image paste` 临时文件路径可预测且用 `fs::write`（跟随符号链接、0644、不清理）；共享 /tmp 下可被预创建/符号链接利用。
  已解决（2026-12-08）：改用 `tempfile::Builder`（随机名、`O_EXCL`、0600）并 `keep()`；新增 `cleanup_temp_images`，在 `/image clear` 与发送成功后删除。`tempfile` 从 dev-dependencies 移到常规依赖；测试断言 0600 与清理行为。
- [x] **P2-51** `wl-paste` 仅按二进制存在选择，X11 会话或 XWayland 下失败后不回退 `xclip`。
  已解决（2026-12-08）：Wayland 读取失败且存在 `xclip` 时回退 X11，错误合并报告。
- [x] **P2-52** 剪贴板工具无超时，`xclip -o` 等卡住会冻结 TUI 输入线程。
  已解决（2026-12-08）：`run_bounded` 以 20ms 轮询 + 5s deadline，超时 kill 子进程并返回中文错误；测试覆盖超时。
- [x] **P2-53** 超时只约束 `try_wait` 循环，后续读取线程 `join()` 仍无界：工具 fork 的后代继承管道时可能永久阻塞，违背“剪贴板工具必须有界返回”。
  已解决（2026-12-08）：读取线程改为 mpsc 汇报，等待 EOF 也加 500ms deadline；超时杀整个进程组让管道关闭。测试 `bounded_runner_does_not_wait_for_orphaned_descendants`（`sleep 5 & printf x`）。
- [x] **P2-54** TUI 中 Ctrl+Enter 进入 follow-up 流时未暂停 goal：消息被当作目标轮次继续验证并自动续跑。
  已解决（2026-12-08）：`handle_follow_up` 在流式与排队两个分支都在 `reject_user_prompt` 之后调用 `pause_goal("检测到用户输入")`；Slash `/follow-up` 同步。
- [x] **P2-55** 无进展刹车只统计 `write`/`edit`，用 `bash`（`sed -i`、`git apply`、`cargo fmt`）完成的合法修改会被当成“未修改文件”，两轮后误停目标。
  已解决（2026-12-08）：`CodingTurnState` 增加 `activity_count`（write/edit/非验证 bash）；`TurnOutcome.activity` 贯穿 TUI 与 print；无进展条件改为“未编辑且无活动”。测试 `coding_state_counts_non_verification_activity`。
- [x] **P2-56** 费用/时长刹车在验证之后才评估：预算已超限仍会启动最长 900 秒的验证命令，且验证输出被丢弃。
  已解决（2026-12-08）：`on_turn_finished` 先检查 `budget_stop_reason` 再进入 `Verifying`；超限直接停止，用户可提高预算后重开。测试 `cost_and_duration_brakes_stop_before_verification`。
- [x] **P2-57** 验证命令固定 `resolve_shell(None)`，忽略 `settings.shellPath`；用户自定义 shell 在 `bash` 工具生效、在 goal 验证不生效。
  已解决（2026-12-08）：`GoalSpec.shell_path` 由 TUI 设置与 print 设置传入，`run_verification` 使用 `resolve_shell(shell_path)`。
- [x] **P2-58** `goal_runner` 用 `child.wait_with_output()` 整体缓冲 stdout/stderr；验证命令输出大量日志时内存无界。
  已解决（2026-12-08）：stdout/stderr 改为并发增量读取，各自只保留尾部 64 KiB；子进程退出后读取任务最多等 500ms，后代持有管道时 abort，不阻塞目标推进。测试 `keeps_only_the_output_tail`（2000 行输出只保留尾部）。

### P3（健壮性 / 低风险）

- [x] **P3-67** `--verify` 无条件下一个 token 作为命令，`--verify --max-duration 60` 会把 flag 当命令。
  已解决（2026-12-08）：取值以 `--` 开头时报用法错误；回归测试 `verify_value_starting_with_flag_is_rejected`。
- [x] **P3-68** 目标文本中以 `--` 开头的词无法表达（引号在 token 化后失效）。
  已解决（2026-12-08）：支持 `--` 终止符，其后全部归入目标；回归测试 `double_dash_terminator_allows_flag_like_objective`。
- [x] **P3-69** `pre_exec` 忽略 `setpgid` 返回值，失败时超时/取消无法杀掉子进程组。
  已解决（2026-12-08）：`setpgid` 失败即让 spawn 报错，并补充 `SAFETY` 注释。
- [x] **P3-70** `continue_after_checkpoint` 无谓克隆 `last_verify.output_tail`。
  已解决（2026-12-08）：改为借用。
- [x] **P3-71** TUI 验证任务的 `JoinHandle` 被丢弃；`/goal stop`、暂停、会话切换只丢弃 oneshot 接收端，验证命令仍可能继续运行并修改工作区。
  已解决（2026-12-08）：`App` 保存 `goal_verify_handle`，暂停/停止/清空时 abort；`goal_runner` 增加 `ProcessGroupGuard`，future 被取消时 drop 即杀整个进程组（正常完成先 disarm）。
- [x] **P3-72** `--verify` 缺值错误提示“把验证命令放在引号里”无效：tokenizer 会去掉引号，`--verify "--max-duration"` 仍被同一条检查拒绝。
  已解决（2026-12-08）：提示改为“检查是否漏写验证命令或调整参数顺序”。
- [x] **P3-73** `goal_parent_error` 只在 print 分支执行，交互式 `rab --goal-max-iterations 5` 仍静默忽略。
  已解决（2026-12-08）：校验移到 settings/model 加载之后、两种模式分发之前；`--json` 仍按契约输出错误对象。
- [x] **P3-74** `/image paste` 的 `Command::output()` 先把整个 stdout 读进内存，32 MB 上限并不约束峰值分配。
  已解决（2026-12-08）：`run_bounded` 用 `.take(limit + 1)` 并发读取 stdout/stderr，超限即报错；测试 `bounded_runner_reads_and_limits_output`。
- [x] **P3-75** `read_bounded` 丢弃读取错误（`let _ =`），部分数据 + I/O 错误会被当成完整输出，`run_bytes` 可能接受被截断的图片。
  已解决（2026-12-08）：返回 `io::Result`，`wait_reader` 将读取失败作为明确错误上报。
- [x] **P3-76** 剪贴板 `sh -c` 测试与 `goal_runner` 的 shell 测试未按平台门控，非 Unix 平台会编译/运行失败。
  已解决（2026-12-08）：剪贴板三个 runner 测试加 `#[cfg(unix)]`，`goal_runner` 测试模块改为 `#[cfg(all(test, unix))]`。
- [x] **P3-77** `/goal` tokenizer 只支持双引号，`--verify 'cargo test'` 会把单引号当成命令的一部分。
  已解决（2026-12-08）：tokenizer 支持 `"` 与 `'` 两种引号；单引号内不做转义。测试 `single_quoted_verify_is_supported`。
- [x] **P3-78** `/goal status` 验证通过文案显示 `exit 0`，与中文状态输出不一致。
  已解决（2026-12-08）：改为 `通过（耗时）`，失败仍显示退出码。

### OCR 覆盖率备注

- 第一轮 `status=partial`：`builtin` 组 grace round 完成；`goal core`、`UI`、`cli/main` 三组 grace round 未完成，第二轮被预算跳过。上述 10 条来自已完成部分，不代表全部文件已被审查。
- 第二轮（修复 diff）`status=partial`：`cli/main` 组中断，8/10 项未完成；2 条意见来自已完成部分。
- 第三轮（不设预算，全 range）`status=partial`：36 项中 35 项在 28 秒内因 `LLM completion error: error reading response body: remote end closed connection` 失败（非预算）；`session 75e9c334`。
- 第四轮（同 session 低并发重试，新建 `session 44275b67`）：36 项中完成 3 项，新增上述 `/image paste` 4 条；其余 33 项仍被 provider 连接重置打断。
- 第五轮（剪贴板修复 diff，低并发）：`status=complete`，4 个文件，新增 P2-53/P3-75/P3-76，全部修复。
- 第六轮（定向审查 `0be319c`，不设 token 预算、低并发）：`status=complete`，19 个代码文件，4,251,029 tokens，12m46s。13 条发现中多条是 `2f081d8` 已修复项的重复确认（JoinHandle 取消、skill/模板暂停、溢出/goal 冲突、`--verify` 取值）；新发现已记入 P2-54～P2-58、P3-77/P3-78 并修复。
- 结论：OCR 覆盖率仍不完整（goal/UI/cli 等大文件组多数未完成）；预算已不是限制，需在网络稳定时以 `--concurrency 1` 分小批（按 commit/目录）复跑。第一轮 session id 为 `3ecaffbc-207e-4a0a-bba3-460beabc577d`。

---

## 第十六轮（2026-12-08，PASS16：L-7 + PASS15 修复复核）

> 对当前工作区 19 个代码文件做全量 OCR（`deepseek-flash`，排除 Markdown/`.zcode`/tests）。首次运行 `status=partial`：5 条意见、12 个文件因 provider TLS 断流失败（6.07M tokens，8m09s，session `24be8e34`）。随后按逻辑组低并发补审：goal core（3 文件，9 条，complete）、goal UI（5 文件，0 条）、extension core（4 文件，0 条）；CLI 与 clipboard 组见覆盖率备注。

### P2（行为 / 契约）

- [x] **P2-59** `/goal` tokenizer 把目标文本中的撇号当引号：`runner's`、`'90s`、`it's` 会静默丢字符或报引号未闭合。
  已解决（2026-12-08）：单引号只在 `--verify` 的值位置生效，目标文本中的单引号全部按字面保留；`--verify 'cargo test'` 继续可用。CLI 组再次确认了词首撇号（`'90s`）问题，最终实现已覆盖。测试 `apostrophes_inside_objective_are_literal`、`leading_apostrophes_in_objective_are_literal`、`single_quoted_verify_is_supported`。
- [x] **P2-60** print 溢出重试与可见 steering 冲突：失败回合的 `main, steer1, steer2` 会被逐条 prune，最后只重发 `main`，会话/重发请求出现重复的主请求并丢失 steering。
  已解决（2026-12-08）：print 跟踪本轮完整 `current_prompts`，溢出时按该批次数逐条裁剪，再整批重发；新增 `tests/print_mode_steer_overflow.rs` 覆盖 413 → 压缩 → 重试。
- [x] **P2-61** 预算刹车移到验证前，可能把“本轮其实已完成”的目标判为失败（验证本可退出 0）。
  保留设计（2026-12-08，D-22）：超预算直接停止，不再启动最长 900 秒的验证命令；用户可提高预算后重开。新增 `over_budget_stops_without_running_verification` 明确该取舍。
- [x] **P2-62** 任意非验证 bash 都算“进展”，只读 `cat`/`grep`/`git status` 会阻止无进展刹车。
  已解决（2026-12-08）：新增保守的只读命令识别（简单命令；管道/重定向/`find -exec`/`sed -i`/`git apply` 等算活动，未知脚本也算活动）；测试 `read_only_bash_recognizer_is_conservative`。
- [x] **P2-63** 验证命令正常退出但后代仍持有管道时，`finish_reader` 只 abort 读取任务，不清理进程组，后台进程可继续改工作区。
  已解决（2026-12-08）：`finish_reader` 返回是否超时；任一流卡住时 `killpg` 清理进程组。测试覆盖超时保留部分输出。
- [x] **P2-64** `run_verification` future 被取消时，读取任务 `JoinHandle` 只被 drop（detach），可能永久阻塞并泄漏管道/缓冲。
  已解决（2026-12-08）：引入 `ReaderTask` Drop guard，取消/错误/超时路径都会 abort 两个读取任务。
- [x] **P2-65** 副作用 bash（`sed -i`/`git apply`）增加 activity 但不失效旧验证结果，回合可能在“已修改但已验证”状态下结束。
  已解决（2026-12-08）：副作用命令调用 `mark_edit()` 清空验证状态；测试 `side_effecting_bash_invalidates_verification`。
- [x] **P2-66** print 把合成恢复提示记为 `current_prompts`：该消息不写入会话，恢复回合再溢出时重试会按 1 条裁剪真实主请求，然后只重发合成恢复提示，导致用户回合永久丢失。
  已解决（2026-12-08）：恢复消息不再覆盖 `current_prompts`，保留上一批已持久化 prompt；新增 `recovery_turn_overflow_keeps_the_persisted_prompt_batch`（长度恢复 → 413 → 压缩 → 重发主请求）。
- [x] **P2-67** TUI `/image paste` 在主事件循环同步读取剪贴板；Wayland 失败回退 X11 时最多约 20 秒冻结渲染与输入。
  已解决（2026-12-08）：剪贴板读取/写临时文件移到后台线程，结果通过 `App.pending_image_paste` 在主循环轮询；读取期间重复 paste 直接提示。模型/数量在结果到达时重新校验。
- [x] **P2-68** `cleanup_temp_images` 按 `/tmp` + `rab-clipboard-` 前缀判断所有权，会误删用户通过 `/image` 添加的同前缀文件。
  已解决（2026-12-08）：模块维护实际创建的路径集合，清理只删除集合内文件；测试 `cleanup_ignores_user_file_with_clipboard_prefix`。

### P3（健壮性 / 低风险）

- [x] **P3-79** 剪贴板图片超限时，读取端提前关闭管道会让工具因 EPIPE 非零退出，`run_bytes` 先判退出码，导致“图片过大”提示被通用读取失败覆盖。
  已解决（2026-12-08）：`run_text`/`run_bytes` 先判输出超限再判退出码；注释说明 EPIPE 场景。
- [x] **P3-80** `killpg` 的 `unsafe` 缺少 `SAFETY` 说明。
  已解决（2026-12-08）：补充 pid 来源、`setpgid` 独立进程组与 best-effort 清理窗口说明。
- [x] **P3-81** 剪贴板失败信息直接嵌入最多 64 KiB stderr，可能污染 TUI 状态栏。
  已解决（2026-12-08）：`failure_message` 截断到 500 字符并加省略号。
- [x] **P3-82** 无进展停因“未修改文件或执行命令”有歧义（可读成“或执行了命令”）。
  已解决（2026-12-08）：改为“既未修改文件也未执行命令”。
- [x] **P3-83** `TurnOutcome.activity` 接入后没有状态机测试，回归可能静默失效。
  已解决（2026-12-08）：新增 `activity_resets_the_no_progress_counter_without_edits`。
- [x] **P3-84** goal_runner 每次 8 KiB 读取都用 `Vec::drain` 搬移 64 KiB，热循环写放大。
  已解决（2026-12-08）：改用 `VecDeque` + `pop_front`，尾部裁剪 O(1)。
- [x] **P3-85** 64 KiB 捕获裁剪与超时部分输出分支未被测试覆盖。
  已解决（2026-12-08）：`keeps_only_the_output_tail` 输出约 180 KB；`timeout_kills_the_command` 断言超时前输出被保留。
- [x] **P3-86** 空 `dedupe_key` 回退到完整原文作为键，超长文本可撑大去重表与返回值（自查发现）。
  已解决（2026-12-08）：先截断文本再生成键，显式键上限 200 字符；`steer_hook_truncates_long_text` 覆盖。

### OCR 覆盖率备注（PASS16）

- 全量 workspace 审查 `24be8e34`：19 文件、5 条意见、12 文件失败（`EOF` / `tls: bad record MAC`），非预算问题；结论为 partial。
- 补审 `fa63ded2`（goal core 3 文件）：complete，9 条，对应上述 P2-61～P2-65、P3-82～P3-85。
- 补审 `489dce1f`（goal UI 5 文件）：complete，0 条。
- 补审 `ff8d5100`（extension core 4 文件）：complete，0 条。
- 补审 `c047b1e9`（CLI/main/commands 4 文件）：complete，2 条；其中词首撇号是 P2-59 的再次确认，新增 P2-66（合成恢复提示导致溢出重试丢主请求）。
- 补审 `0c5bf455`（clipboard 1 文件）：complete，2 条，对应 P2-67/P2-68；P3-79～P3-81 的修复在本次审查中确认。
- `--resume 24be8e34` 因工作区已变化被拒绝，需新开 review。

---

## 第十七轮（2026-12-08，PASS17：完整 range 复核）

> 四个逻辑提交完成后，对稳定范围 `2f081d8..HEAD` 做完整 OCR（`deepseek-flash`，`--concurrency 1 --effort high`，排除 Markdown/`.zcode`/tests）。结果 **complete**：20 个文件全部完成、0 失败、6 条意见（session `f9df9eae`，约 30 分钟）。本轮用于补足分组审查看不到的跨文件问题。

- [x] **P2-69** `goal_runner` 成功路径先 `disarm` 再等待读取任务收尾；若 future 在 500ms 宽限期内被取消，进程组 guard 已失效，后代仍可存活并改工作区。
  已解决（2026-12-08）：`disarm()` 移到读取任务收尾与条件 `killpg` 之后；取消窗口仍由 guard 覆盖。
- [x] **P2-70** 只读命令识别漏掉 `sed -ni`/`sed -Ei`（合并短选项）和 `sed --in-place=.bak`，真实修改被当成只读，既不记 activity 也不失效旧验证。
  已解决（2026-12-08）：短选项簇只要包含 `i`、`--in-place[...]` 均按副作用处理；测试覆盖三种形式。
- [x] **P2-71** `sort -o`、`uniq in out`、`tree -o`、`find -fprint/-fls` 会写文件，却被归为只读，可能让无进展刹车误停。
  已解决（2026-12-08）：`sort`/`tree` 检查输出选项，`uniq` 以第二个位置参数判断输出，`find` 增加写文件动作；只读/副作用测试已扩展。
- [x] **P3-87** 后台 `pending_image_paste` 未在 `/new`、会话切换/导入与 `/image clear` 时丢弃；读取完成后图片可能挂到新会话，或 `/image clear` 后“复活”，接收端丢弃还会泄漏临时文件。
  已解决（2026-12-08）：`clear_session_state` 与 `/image clear` 清空句柄；工作线程在发送失败时删除已写出的临时文件。
- [x] **P3-88** Rhai steering 数组在 native 2 条预算前整体 clone，超大数组造成与脚本输出等量的峰值分配。
  已解决（2026-12-08）：Rhai 侧最多扫描 16 个元素，超出时单次告警；native 仍执行 2 条/1000 字符预算。
- [x] **P3-89** 剪贴板 runner 在子进程已回收后仍对裸 pid 调 `killpg`：若后代已离开进程组，pgid 可能被复用，既可能误杀无关组，也无法解除读取线程阻塞。
  已解决（2026-12-08）：读取端改为非阻塞 + stop 标志，子进程退出后线程自行退出；`killpg` 只在子进程未回收的超时/等待错误路径调用。

### PASS17 修复 diff 补审

> 对 `2840b6b^..HEAD` 的修复 diff 再做一轮完整 OCR：6 文件、0 失败、10 条意见（session `288abbda`）。以下为重审新增项，全部修复。

- [x] **P2-72** 非阻塞读取只重试 `WouldBlock`；`EINTR` 会让信号打断的 `read` 直接报“读取失败”。
  已解决（2026-12-08）：`Interrupted` 直接继续下一轮读取。
- [x] **P2-73** 副作用分类仍有缺口：`find -fprintf`、`sort -no`/`tree -ao` 合并短选项、`sort --out=`/`-T`/`--compress-program`、sed 脚本中的 `w/W/e` 与 `-f` 都会写文件/执行命令，却可能被判只读。
  已解决（2026-12-08）：扩展识别规则并在整条 sed 命令上检查脚本写动作；测试覆盖这些形式。
- [x] **P2-74** channel 缓冲竞态：后台线程已成功发送 `Ok(path)` 后接收端被丢弃，路径随消息一起丢失，临时文件泄漏。
  已解决（2026-12-08）：新增 `TempImageFile` Drop guard，channel/接收端任何时机丢弃都会清理；转交时 `into_path` 解除 guard。
- [x] **P3-90** `fcntl` 设置非阻塞失败时用 `?` 直接返回，已 spawn 的子进程无人回收。
  已解决（2026-12-08）：失败路径先 `killpg` 并 `wait()` 回收，再返回错误。
- [x] **P3-91** 读取线程 5ms 忙轮询造成空转与额外延迟。
  已解决（2026-12-08）：Unix 下用 `poll(2)` 等待可读（50ms 上限），非 Unix 保留 sleep 回退。
- [x] **P3-92** Rhai steering 按原始元素数截断，前 16 个空串/重复项会挤掉后续有效消息。
  已解决（2026-12-08）：扫描最多 64 个元素但只对有效、去重后的消息计数（上限 16），并补测试。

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
---

## 第十八轮（2026-12-08，对照复审：grok-build + Reasonix）

> 只读审查本地源码 `xai-org_grok-build` 与 `esengine_DeepSeek-Reasonix`，目标不是替换架构，而是判断哪些 loop 边界机制适合 rab 的技术栈地基（yoagent、DeepSeek 前缀缓存、Rust/Linux）与个人特化（单 agent、最小改动、中文）。结论：**只采纳四个小而独立的边界项；整体架构、控制面与多 agent 不搬。**

### 适配矩阵

| 候选 | 来源 | rab 现状 | 判定 |
|---|---|---|---|
| Steering 投递账本：记录 in-flight steer，未投递则重放 | grok `xai-grok-shell/.../interjection.rs` | TUI `agent.steer()` fire-and-forget，回合取消时可能丢消息 | **采纳 L-9** |
| Goal 失败指纹：归一化验证明细，连续相同失败暂停 | grok `goal_classifier.rs` / `goal_tracker.go` | 无进展只看编辑/活动，可被注释修改或 `cargo fmt` 绕过 | **采纳 L-10** |
| Host 归属前缀：明确“非用户直接输入” | Reasonix `steertext.go` | L-7 注入普通 user 消息，模型可能误认为用户发言 | **采纳 L-11** |
| 前缀稳定性不变量测试 | grok `xai-chat-state/.../tests.rs` | 有 cache 诊断，但缺少请求 N 是 N+1 字节前缀的断言 | **采纳 L-12** |
| 大工具输出 spill 到 session outputs + 指针 | Reasonix `tool_output_spill.go` | 直接截断，模型无法再读中间内容 | **排除 L-13（不符合方向）** |
| 压缩后保留旧图片路径 | grok `compaction_image_context.rs` | 只保留 `[图片 N 张]`，旧图片不可再读 | **排除 L-14（不符合方向）** |
| 回合级文件快照 / rewind | Reasonix `checkpoints` 设计 | 有对话 session tree，无代码回滚 | **排除 L-15（不符合方向）** |
| Stationarity 扩展到最后写/bash、true noop | grok `turn.rs` | 只对只读工具做 3/5 拦截，设计如此 | **排除 L-16（不符合方向）** |
| 回合中 host notice 队列 | Reasonix `host_notice.go` | L-7 只在用户回合开始注入 | **排除 L-17（不符合方向）** |
| 预算 grace finalization / per-call cancel | Reasonix `run_budget.go` / `call_stop.go` | 需要 yoagent loop 内部注入点或每 call 取消令牌 | **排除 L-18（不符合方向）** |
| 每次请求 prune 旧 tool result | grok `request_builder.rs` | 会改写历史前缀 | **不采纳** |
| actor/ACP/multi-agent / goal harness / todo gate / doom loop / circuit breaker | 两者 | 个人单 agent 定位 | **不采纳** |

### 采纳项（已实现）

- [x] **L-9 Steering 投递账本**：TUI 为每条 `agent.steer()` 记录 in-flight 文本；`MessageStart/MessageEnd` 确认后移除；`AgentEnd` 仍未确认的消息重新排入下一回合（或恢复编辑器）。只改 TUI，不改 yoagent；必须避免重复投递。
  已解决（2026-12-08；`src/agent/ui/app/handlers.rs` 新增 `SteerLedger` 与 `reconcile_pending_steers`，`agent.rs` 两条 TUI steer 路径入账，非恢复 user `MessageEnd` 确认，`AgentEnd`/停止/agent 重建核对；未确认项进入 `saved_queued_msgs` 并显示中文状态，扩展 host steer 原样留队；会话重置清空账本。测试 `steer_ledger_tests::ledger_confirms_fifo_and_drains_remaining`；全量验证见顶部）。
- [x] **L-10 Goal 失败指纹**：对 `VerifyResult.output_tail` 做轻量归一化（去时间/临时路径/行号噪声），同 exit code + 同指纹连续 2 次即暂停/停止；即使本轮有编辑/副作用活动。接入 `GoalSupervisor`，TUI 暂停、print 停止并给出中文原因。
  已解决（2026-12-08；`goal.rs` 新增 `normalize_failure_output`/`failure_fingerprint`，连续相同指纹在无进展检查之后、预算检查之前停止，原因为“连续 2 轮验证失败且输出完全相同”；成功与 `/goal continue` 清空指纹。默认 checkpoint 仍先暂停，用户继续即重置指纹；print 与 `--checkpoint-every 0` 直接触发停止。测试 `identical_failures_stop_even_when_edits_happened`、`different_failure_output_keeps_goal_running`、`failure_fingerprint_ignores_runtime_noise`；全量验证见顶部）。
- [x] **L-11 Host 归属前缀**：L-7 注入文本前加固定的中文 host 前缀，明确“扩展/宿主引导，非用户直接输入”；仍可见、仍持久化，不改变 `SteerMessage` API。TUI/print 共用同一格式化函数。
  已解决（2026-12-08；`extension::HOST_STEER_PREFIX` 与 `host_steer_text` 统一格式化，TUI 注入与 print 首批 prompt 共用；`tests/print_mode_steer.rs` 与 `print_mode_steer_overflow.rs` 断言持久化文本带前缀，原始文本仍只出现一次；全量验证见顶部）。
- [x] **L-12 前缀稳定性测试**：在 provider 请求构造旁加测试：请求 N 的 messages 必须是请求 N+1 的字节前缀（包括 loop-context tail 被忽略/尾部追加的形态）；纯测试，无行为改动。
  已解决（2026-12-08；`openai_compat.rs` 新增 `request_body_extends_existing_messages_without_rewriting_prefix`，先构造请求 N，再追加 ToolResult 与 User 构造请求 N+1，逐字节断言 N 的 `messages` 是 N+1 的前缀；纯测试无行为改动；全量验证见顶部）。

### 已排除候选（保留记录，不进入 backlog）

> 以下候选已完成评估，但不符合项目方向。保留条目用于追溯；它们不设勾选项、不进入 backlog、不再跟踪，也不安排实现。

- **L-13 Tool-output spill — 排除（不符合方向）**：需要 session outputs 资产层、read/grep 路径追踪和防递归机制，偏离当前最小化的截断模型。
- **L-14 旧图片路径 — 排除（不符合方向）**：需要把旧图片写入 session assets 并维护生命周期，与“compaction 只保留图片计数、session JSONL 作为字节归档”的简化设计冲突。
- **L-15 Checkpoint/rewind — 排除（不符合方向）**：属于代码/对话回滚的独立大功能，不是当前单 agent CLI 的演进方向。
- **L-16 Stationarity 扩展到 write/bash — 排除（不符合方向）**：会把合法重试当成循环，偏离现有只读 3/5 站止设计。
- **L-17 回合中 host notice — 排除（不符合方向）**：没有明确扩展用例；L-7 的回合开始注入已覆盖当前需求。
- **L-18 预算 grace finalization / per-call cancel — 排除（不符合方向）**：需要 yoagent 内部 finalization/cancel 注入点，违反本 fork 不修改 yoagent 的硬约束。

### 不采纳原因

- **每次请求 prune 旧 tool result**：会改变历史消息前缀，导致 DeepSeek 前缀缓存 `Rewrite`；若做，只能在 compaction 这个既有断点做。
- **actor/ACP/telemetry/multi-agent/goal harness/todo gate/doom loop/circuit breaker**：产品控制面或服务端能力，与个人单 agent CLI 定位冲突。
- **Windows JobObject 子进程清理**：本 fork 仅 Linux + zsh；进程组清理已覆盖。
- **整体替换 yoagent loop**：维持 D-19 结论。

### 技术栈与特化复核

- **yoagent 不可改**：本次四项都在 rab 侧完成；需要 loop 内部注入点的候选已标记为排除。
- **DeepSeek 前缀缓存**：拒绝任何非 compaction 的历史重写；会引入新缓存层或资产层的候选已标记为排除。
- **Linux + zsh**：不引入 Windows 抽象；子进程继续用进程组，goal/clipboard runner 已做有界收尾。
- **单 agent / 最小改动**：不引入 actor、ACP、多 agent、todo 面板；L-9～L-12 都不新增依赖。
- **中文特化**：host 前缀、失败原因、TUI 状态全部中文；不重命名既有 API/字段。

## 第十九轮（2026-12-09，OCR 启动 API key 预检审查）

> 对启动预检工作区改动执行多轮 OCR（v1.14.9，排除文档与测试默认路径）。各轮先后报告 1、4、3、4、1、3、1 条；合并去重后如下，均在同一工作区修复。OCR 最后两轮受 TLS/网络错误影响未完整覆盖全部文件，但已报告项与人工复核项均已处理。

- [x] **P0-93** 跨 provider key 泄漏：预检回退和非 DeepSeek provider 的空 key 回退可能把 DeepSeek key 发给其它 base_url；TUI `/model` 切换、`build_fresh_agent`、session compaction 三处均可能复用启动 key。
  已解决（2026-12-09；`effective_api_key` 仅在 DeepSeek/未解析默认端点时使用 DeepSeek 回退；TUI 增加 `api_key_provider`，`scoped_fallback_api_key` 只允许 key 所属 provider 回退；`build_fresh_agent`/`switch_model` 按实际 `mc.provider` 判断。测试 `non_deepseek_provider_never_receives_deepseek_key`、`fallback_key_is_scoped_to_its_provider`）。
- [x] **P1-94** key 规范化在预检、registry、sync-models 之间存在 trim/空白差异，预检通过后运行期仍可能发送未 trim 的 key。
  已解决（2026-12-09；`AuthStorage::api_key`/`set_api_key` 统一 trim 并拒绝空白；`provider::auth::normalize_api_key` 供 env 侧复用；`sync_models` 与 `effective_api_key` 使用同一规则。测试 `api_key_is_trimmed_and_blank_is_missing`、`set_api_key_rejects_blank_input`、`resolved_api_key_is_trimmed`）。
- [x] **P2-95** `configured_providers` 仍把空白 key 当已配置，和 `provider_has_auth`/`auth_status_for_provider` 不一致。
  已解决（2026-12-09；统一读取 `AuthStorage::api_key` 的规范化结果；测试 `blank_stored_key_is_not_configured`）。
- [x] **P3-96** 预检/回退测试缺失：环境变量测试使用 `set_var` 会与并行测试产生进程级数据竞争，且未覆盖 provider 归属回退。
  已解决（2026-12-09；删除 `set_var` 测试，改为纯函数 `choose_api_key`/`scoped_fallback_api_key` 测试；`missing_api_key_blocks_tui`、`missing_api_key_blocks_print_with_json_error` 覆盖启动路径）。
- [x] **P3-97** 文档与默认 provider 硬编码：`effective_api_key` 注释未说明非 DeepSeek 分支；`App::new` 用字面量 `"deepseek"` 推导 key 所属 provider。
  已解决（2026-12-09；注释补充分支语义；`api_key_provider` 改为 `model_config.provider.clone()`，跟随实际解析结果；AGENTS/arch 同步）。

## 第二十轮（2026-12-09，`/settings` 设置链路审查）

> 静态审查路径：`SettingsSelector` 菜单项 → `apply_settings_change`/TUI 快捷键 → 运行时消费者 → `Settings::save/load`。未改代码；以下为待决问题。

- [x] **P1-98** 保存的 `compaction.enabled=false` 在 TUI 启动时没有反映到 App/footer：`App::new` 固定 `auto_compact: true`（`src/agent/ui/app/app_impl.rs:646`），`Footer` 默认也是 true（`src/agent/ui/footer.rs:125`），只有 session 使用 settings 值（`src/agent/ui/app/app_impl.rs:371`）。结果 `/settings` 显示“自动压缩开启”、Ctrl 切换需要按两次；session 本身会因 disabled 跳过压缩，但 UI 状态与实际不一致。
  已解决（2026-12-10；`App::new` 从 `settings.get_auto_compact()` 初始化 `auto_compact`，并同步 Footer；session 仍使用同一设置）。
- [x] **P2-99** 保存的 `settings.theme` 在启动时被忽略：`run()` 固定调用 `init_theme(Some("dark"), false)`（`src/agent/ui/app/app_impl.rs:970`），保存 light/自定义主题后重启仍回到 dark；只有当前会话内通过 `/settings` 或 `/reload` 才生效。
  已解决（2026-12-10；`run()` 改为 `init_theme(config.settings.theme.as_deref(), false)`，无效主题仍回退 dark）。
- [x] **P2-100** `/settings` 暴露多项当前 fork 没有运行时消费者的设置：`transport`、`quiet_startup`、`collapse_changelog`、`enable_skill_commands`、`enable_install_telemetry`、`default_project_trust`（grep 仅出现在 `settings.rs`/`settings_selector.rs`/`overlays.rs`）；`double_escape_action`、`tree_filter_mode`、`show_hardware_cursor`、`editor_padding_x`、`output_pad`、`autocomplete_max_visible`（组件有相关能力/默认值，但 App 从未应用设置）；`clear_on_shrink`（`app_impl.rs:981` 固定 `set_clear_on_shrink(false)`）、`terminal-progress`（无 OSC 9;4 生产者）、`http_idle_timeout_ms`（provider 请求未使用超时）。`verbose` 只在启动时影响 header 展开，并不控制日志。菜单会让用户以为这些选项生效，实际无效。
  已解决（2026-12-10；菜单只保留已接线的 10 项；`tree_filter_mode`、`editor_padding_x`、`autocomplete_max_visible` 已接入 TUI/Editor，`/tree` 打开时应用过滤；其余无实现项从菜单移除，schema 字段保留以兼容 pi 配置，但不再在 `/settings` 暴露）。
- [x] **P3-101** 菜单默认值与运行时默认值有偏差（编辑器内边距显示 1，但 `ChatEditor` 固定 0；自动补全显示 7，但 Editor 默认 5）。
  已解决（2026-12-10；运行时从 settings 初始化并 clamp，菜单默认改为 0/5；live change 也同步 Editor）。
- [x] **P3-102** 设置菜单只有 `thinking_level_values` 的单元测试，缺少“每个交互项都有 handler/runtime consumer”的契约测试；上述无消费者选项因此长期未被发现。
  已解决（2026-12-10；新增 `settings_menu_only_lists_wired_options`，固定菜单只包含已接线项；Menu 收缩后由该测试防止 dead item 回归）。
- [x] **P3-103** `Settings::merge` 中 `verbose` 使用 `project.verbose || global.verbose`，项目级 `verbose=false` 无法覆盖全局 true，与“项目设置优先”的合并约定不一致；该字段已从 `/settings` 隐藏，属于配置兼容遗留问题，未在本次扩大 schema 改动。
  方案：字段从 `bool` 改为 `Option<bool>`，区分“未设置”与显式 `false`，合并走与其它字段相同的 `merge_opt`（项目值存在即优先）。
  已解决（2026-12-30）：`src/settings.rs`、`src/agent/ui/app/app_impl.rs`、`src/agent/ui/app/overlays.rs`。`tests/settings_tests.rs` 原有的 `verbose_true_in_either_wins` 把旧行为当作预期，改为 `project_verbose_overrides_global_in_both_directions`（双向覆盖）与 `verbose_falls_back_to_global_when_project_is_silent`。行为变化：全局 `verbose=true` 且项目显式写 `verbose=false` 的配置，此前生效为 true，现在为 false；序列化时显式的 `false` 会写出，未设置仍然省略。

---

## 第二十一轮（2026-12-10，特化审查：术语表 + 编码记忆门禁）

> 范围 `b0647c3..HEAD`（`d3d3010` clippy 清理、`4bdacae` 术语表 + 编码记忆门禁、`9b1eb24` 文档），21 文件 +2686/−103。审查目标是“是否符合 rab-deepseek 特化”，不是通用缺陷扫描；结论是方向一致、无阻断项。
>
> **验证**：本机自建工具链（rustup 1.100.1 + 系统 libc6-dev + 手动解压的 gcc-13/binutils）跑完了 `cargo fmt --all`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`，全部通过，详见顶部“验证基线”。P2-104 ～ P2-107 与 P3-109 ～ P3-112 均已勾选。
>
> 已核实符合特化的部分（不登记为问题）：术语块插在 skills 之后、pinned memory 之前、会话时间戳之前；只在启动/`/new`/会话切换/`/reload` 重建，扩展开关复用旧块；排序与预算均为确定性字符计算；全部用户可见文本为中文；category 值使用 kebab-case 标识符未翻译；未新增依赖（复用已有 `reqwest`/`sha2`）；`scripts/check-eol.sh` 通过。

### P2（门禁 / 契约 / 一致性）

- [x] **P2-104** 记忆门禁有后门：`MemoryStore::upsert`/`upsert_with_meta` 对新条目自动补 `project-knowledge` 且不跑内容门禁，任何内部或未来调用点都能绕过“category 必填 + 内容门禁”，写入未校验内容并直接进入 active/注入。改造前生产路径无调用点（仅测试 fixture），所以属于 API 面风险而非线上缺陷。
  方案：`upsert_inner` 在“无 category 且条目不存在”时 `bail!`，更新既有条目仍沿用原 category；测试 fixture 改用 `#[cfg(test)]` 的 `upsert_legacy_for_test`/`upsert_with_meta_legacy_for_test`（行为等同改造前），保持参数不变以免批量改写引入编译错误。
  已解决（2026-12-10）：`src/memory.rs` 新增两个 `#[cfg(test)]` 辅助，44 处测试调用改名，生产代码零调用；`AGENTS.md` Memory 章节补该约束。唯一需要保留兼容 `upsert` 的用例 `compat_upsert_does_not_promote_legacy_entries` 仍走真实入口，验证“更新旧条目不会补类别”。
- [x] **P2-105** 门禁误伤合法编码描述：`NON_CODING_PATTERNS` 中的 `("百科", "通用百科")` 是裸子串，`实现百科搜索接口的缓存层` 这类真实编码记忆会被拒绝，与同表中刻意豁免的 `健康检查`/`关系数据库` 不一致。
  方案：收窄为 `百科知识`，并补放行/拒绝双向用例。
  已解决（2026-12-10）：`src/memory_gate.rs` 改 pattern，测试新增 `实现百科搜索接口的缓存层`（放行）与 `百科知识：历史事件合集`（拒绝）。
- [x] **P2-106** 门禁同一语义结果不一致：`password is hashed with argon2` 放行，而 `my password is hashed with argon2`、`我的密码是由 Vault 注入` 直接拒绝；放行白名单只覆盖不带主语的形式，用户会认为门禁不稳定。
  方案：把 `我的密码`/`my password` 纳入上下文放行集合，`followed_by_coding_context` 先跳过系动词（`是`/`为`/`is `）再匹配工程动词，保证“换类别/换主语不改变判定”。
  已解决（2026-12-10）：`src/memory_gate.rs`；用例 `我的密码是由 Vault 注入`、`my password is hashed with argon2` 放行，`my password is hunter2` 拒绝（`我的密码是 hunter2` 原有用例保持拒绝）；`AGENTS.md` 记录“带主语与不带主语同判”。
- [x] **P2-107** `/memory add --category=foo` 静默失效：等号形式不会被识别，整段落入 description，最后报“必须用 --category”，错误指向错误的位置。
  方案：显式识别 `--category=`/`-c=` 并提示只接受空格分隔形式（与其它 CLI 选项风格一致），而不是新增等号解析。
  已解决（2026-12-10）：`src/builtin/memory_cmd.rs` 新增 guard 分支与测试 `category_equals_form_is_rejected`。
- [x] **P2-108** 远端内容门禁缺端到端覆盖：`gate_endpoint()` 在 `cfg!(test)` 下恒为 `None`，`validate_memory_content_with_timeout` 的远端分支在单元测试与 `tests/` 下都不可达；目前只有模块内对 `classify_remote_inner` 的协议级直测，fail-closed（超时/非 2xx/无效 JSON → 拒绝写入）没有经过完整入口验证。
  方案：`cfg!(test)` 只影响库内单元测试，`tests/` 下启动的 `rab` 是普通构建；新增集成测试经真实二进制的 `/memory add` 入口，把 `RAB_CONTENT_GATE_URL` 指向本机 mock 服务。
  已解决（2026-12-30）：`tests/memory_gate_remote.rs` 7 个用例——放行（校验 `version` / `task` / `text` 与 `Authorization: Bearer`）、远端拒绝、非 2xx、无效 JSON、无应答超时（受 `COMMAND_GATE_TIMEOUT_MS` 约束）、端点不可达、秘密本地拒绝且 mock 收到 0 个请求；后六项均断言没有记忆文件落盘。连续 3 次通过。测试过程中发现的退出码契约问题另记 **P3-127**。
  方案（本轮不做）：在 `#[cfg(not(test))]` 下保留默认读取，另加测试注入点 + mock server 覆盖完整入口；因需要为测试改生产分支，与“最小改动”冲突，先记录不实现。若今后改动门禁的失败语义，必须先补这层覆盖。

### P3（整洁 / 测试质量）

- [x] **P3-109** `Glossary::insert_entry` 的 `*previous_rank > rank` 分支不可达（注释自认“按优先级升序加载时不应发生”），是死代码，容易让人误以为支持乱序加载。
  方案：删除该分支，或在按 rank 降序加载时才保留；另加一条注释说明加载顺序约定。
  已解决（2026-12-10）：`src/glossary.rs` 删除不可达分支，改为 let-chain 只处理同层重复，并注释“按 rank 升序加载”的前提。
- [x] **P3-110** `settings.rs` 测试名 `test_glossary_budget_default_zero_and_clamp` 与语义不符：默认值是 4000，`0` 只是“关闭”取值，断言里也是先测 4000。
  方案：改名为 `test_glossary_budget_default_clamp_and_disable`。
  已解决（2026-12-10）：`src/settings.rs` 已改名。
- [x] **P3-111** `MemoryStore::find` 两处名称匹配规则不一致：active 分支用 `eq_ignore_ascii_case`，raw 回退分支用 `to_lowercase()` 比较；对非 ASCII 名称（如带重音字母）结果不同，可能出现“active 命中/回退不命中”的分叉。
  方案：统一成一个比较函数（建议 `to_lowercase()`，与 raw 分支一致），并补非 ASCII 名称用例。
  已解决（2026-12-10）：`src/memory.rs` 新增 `matches_target` 供 active 与 raw 回退共用；新增测试 `find_matches_non_ascii_subject_key_case_insensitively`。
- [x] **P3-112** `tests/print_mode_steer_overflow.rs` 用 `#![allow(clippy::await_holding_lock)]` 压掉跨 `await` 持有 `std::sync::Mutex` 的告警；当前串行 runtime 下安全，但切到多线程 runtime 会死锁，而 allow 让这类问题不会在 CI 暴露。
  方案：改用 `tokio::sync::Mutex` 或显式单线程 runtime + `block_on` 串行化，再删除 allow。
  已解决（2026-12-10）：`tests/print_mode_steer_overflow.rs` 改为 `tokio::sync::Mutex::const_new(())` + `.lock().await`，删除 `#![allow(clippy::await_holding_lock)]`，clippy 在无 allow 下零告警。

---

## 第二十二轮（2026-12-10，macOS 移植实测）

> 范围：`2a0186f`（HEAD）在真实 macOS（26.7 / arm64 / rustc 1.100.1 / Apple clang 21）上的首次原生编译与行为验证。目标不是通用缺陷扫描，而是「Linux 已适配的代码在 macOS 上能否编译、能否跑通」。结论：**只有 1 个编译阻塞 + 1 个脚本阻塞 + 1 个测试假设阻塞**，其余平台代码经核查全部可移植。
>
> **环境说明**：macOS 侧此前从未真正编译过（仓库只有 WSL 构建记录），因此 `ppoll` 这类 Linux 专属符号一直没被发现。已在本机安装 rustup stable + clippy + rustfmt 完成实测。

### P0（编译 / 运行阻塞）

- [x] **P0-113** TUI 主循环用 `libc::ppoll` 做节拍睡眠，该符号仅 Linux 提供，macOS（BSD）编译直接失败：`error[E0425]: cannot find function ppoll in crate libc`（`src/agent/ui/app/app_impl.rs:1714`）。这是唯一的编译阻塞。
  方案：改用 POSIX `libc::poll`（`nfds = 0` 时等价于纯超时等待，Linux/macOS 都有），封装为 `sleep_ms`，EINTR 时按剩余时间重试。同时去掉原实现里的 `sigfillset`：它在整个睡眠期间屏蔽所有信号，把 SIGWINCH（窗口变化）和 SIGTERM（退出）也挡在循环之外，属于顺带修掉的隐患。不引入 `#[cfg(target_os)]` 分支，符合 AGENTS.md「平台差异靠运行时/可移植调用解决」的约定。
  已解决（2026-12-10）：`src/agent/ui/app/app_impl.rs` 新增 `sleep_ms`；新增回归测试 `sleep_ms_waits_and_handles_zero`（零时长立即返回、60ms 不被提前唤醒也不明显超出）。`AGENTS.md` 平台章节记录该约束。

### P2（脚本 / 契约）

- [x] **P2-114** `scripts/live-smoke.sh` 用 `${out,,}` 做小写转换，macOS 自带 bash 3.2 不支持该展开，视觉输入检查会直接报 `bad substitution`。
  方案：改用 `printf | tr '[:upper:]' '[:lower:]'`，保持 bash 3.2 兼容。
  已解决（2026-12-10）：`scripts/live-smoke.sh`；`AGENTS.md` 开发循环补充「脚本需兼容 bash 3.2，避免 `${var,,}`/`mapfile`/关联数组」。

### P3（测试假设 / 死代码）

- [x] **P3-115** `test_resolve_and_canonicalize_relative` 硬编码 `/tmp`，而 macOS 的 `/tmp` 是指向 `/private/tmp` 的符号链接，`canonicalize` 后得到 `/private/tmp`，断言必然失败——macOS 上 `cargo test` 唯一的失败项。
  方案：改用 `tempfile` 创建真实目录，比较 canonical 后的结果，不再依赖平台路径布局。
  已解决（2026-12-10）：`src/util/paths.rs`。
- [x] **P3-116** 12 处 `#[cfg(windows)]` / `#[cfg(not(unix))]` 死分支（`paths.rs` 的 `\\?\` verbatim 前缀、`markdown.rs` 的 `WT_SESSION`、`bash.rs`/`goal_runner.rs`/`clipboard_image.rs`/`doctor.rs` 的非 unix 回退）。Linux 与 macOS 都是 unix，这些分支永不编译，只增加阅读成本并让人误以为还支持 Windows。
  方案：全部删除，平台假设直接由代码表达；顺带把永远为真的 `#[cfg(unix)]` 也去掉，并把 `run_bounded` 的 `Option<i32>` fd 参数简化为 `i32`。
  已解决（2026-12-10）：删除后 `rg 'cfg\(windows\)|cfg\(not\(unix\)\)|cfg\(unix\)'` 在 `src`/`tui/src` 下为 0 命中；同时删除只验证 Windows 行为的 `test_strip_verbatim_prefix_normal`（lib 834 → 833）。

### macOS 实测结果（验证清单）

- `cargo fmt --all --check` / `check` / `clippy`：全部通过，零告警。
- `cargo test --workspace`：lib 833（+1 ignored）、tui 299、auth 9、cli_smoke 19、commands 13、compaction_archive 1、branch_summary 1、print_mode_overflow 6、print_mode_session 1、print_mode_goal 3、print_mode_steer 1、print_mode_steer_overflow 2、settings 22、doctests 1，全部通过。
- `./target/debug/rab /doctor`：`剪贴板 ✓ pbcopy`、`图片粘贴 ✓ osascript`（本机未装 pngpaste，与预期一致）。
- **文本复制**：mock provider 返回哨兵串 → TUI `/copy` → `pbpaste` 内容完全一致。
- **图片粘贴**：纯文本剪贴板 → 提示含「没有可用的图片」与「TIFF」；`screencapture -c` 后再 `/image paste` → 「已从剪贴板附加图片（1）」且 `/image` 能列出临时路径。另单独实测 osascript 的 PNG 提取与 `sips` 的 TIFF→PNG 转换均成功。
- **进程组清理**：mock 工具调用起 3 个 `sleep`（`pgid == leader pid`，证实 `pre_exec setpgid(0,0)` 生效）→ Esc 取消 → 残留 0。另有独立探针直接验证 `killpg` 整组清理。
- Linux 侧未在本机复测：`libc::poll` 是标准 POSIX，且 `clipboard_image.rs` 原本就在用它，行为不变。

### P3（既有 flaky，本轮未修）

- [x] **P3-117** `tests/print_mode_goal.rs::print_ignores_checkpoints_and_feeds_verification_output` 在机器高负载下偶发失败：`requests[1]` 里缺少验证命令的 `GOAL_NEEDLE` 输出（第 2 轮 prompt 退化成「（无输出）」）。
  根因：`goal_runner::run_verification` 在 `child.wait()` 返回后调用 `ReaderTask::finish()`，只用 `READER_GRACE = 500ms` 等待读取任务收尾；CPU 被占满时 pump 任务可能拿不到调度，宽限期超时被 `abort`，缓冲区还没被读入就返回，验证输出丢失。生产侧同样存在这个窗口（验证输出被静默丢弃），只是很难触发。
  与本次 macOS 移植无关的证据：在 HEAD（仅把 `ppoll` 换成 `poll` 以便编译）与本次改动版上，各用 4×`yes` 制造 CPU 压力跑 40 次，均 0 失败；无负载时全量 `cargo test --workspace` 连续 3 次干净。单次复现只出现在早期一次加压跑中（第 12 次）。
  方案：不再由调用方用外部定时器判断读取任务“卡住”。`pump` 自己计时：每轮先尝试读取，数据就绪立即取走；只有在确认子进程已退出之后又完整空等一个 `READER_GRACE`（500ms）才认定管道被后代进程占用，另设 `READER_DRAIN_CAP`（2s）兜住后代持续输出的情况。`finish()` 直接等待任务结束，不再 `abort` 一个还没被调度到的读取任务。
  已解决（2026-12-30）：`src/agent/goal_runner.rs`；新增 4 个测试（后代占用管道时保留父进程输出、退出前已写入的数据先排空、子进程运行期间不提前收尾、持续输出时按上限收尾）。原偶发用例在 8 核机器上用 10 路 `yes` 满载连跑 40 次 0 失败。原问题本身复现率很低，这个数字只说明没有回归，不构成“已不可能复现”的证明。
  方案（未实施，需单独决策）：把「等读取任务」与「后代仍持有管道」两件事分开——先无超时地等待读取任务把可读数据读完（EOF 由子进程退出保证），只在确实有后代持有管道时才启用宽限期；或提高宽限期并给 `abort` 路径补一次 `try_read` 收尾。因涉及验证输出的行为语义，留待单独一轮处理。

---

## 第二十三轮（2026-12-10，编码记忆门禁复查）

> 范围：第二十一轮之后的 `59760a9` 工作区改动；复查 `subject_key`/旧 `body` 入口、中文短语误伤、legacy 与 prune 的交互、多 URL 凭证。
>
> **验证**：原生 macOS 26.7 / arm64 上跑完 `cargo fmt --all --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets`（零告警）、`cargo test --workspace`（lib 840，+7 用例），全部通过。这批改动不含平台相关代码，macOS 与 Linux 走同一路径。另用真实二进制复核：把 `我的密码是 hunter2` 作为 `--key` 被拒绝且磁盘零写入；`为服药提醒应用实现本地通知与重试`/`用事件总线记录历史事件并按顺序重放`/`人际关系图的数据模型` 放行，而 `我的服药史很长`/`人际关系问题清单`/`历史冷知识合集` 仍被拒绝。Linux 侧未复跑：该机 `cc`/`gcc`/`clang` 均缺失（`build-essential` 未安装），`cargo clippy` 在 `linker cc not found` 处失败；这批改动不含平台代码，等 Linux 装好工具链后按同一条命令复核即可。

### P2（安全边界 / 数据正确性）

- [x] **P2-118** 门禁误伤合法编码描述：`历史事件`、`服药`、`人际关系` 是裸子串，`用事件总线记录历史事件`、`为服药提醒应用实现本地通知`、`人际关系图的数据模型` 均被拒绝，与“不误伤编码、架构与设计语境”的约束矛盾。
  方案：收窄为 `历史冷知识`、`服药史`、`人际关系问题`，并补放行/拒绝双向用例。
  已解决（2026-12-10）：`src/memory_gate.rs` 改 pattern；`local_gate_allows_coding_architecture_and_design` 新增三条放行用例，`local_gate_rejects_non_coding_content` 新增三条拒绝用例。
- [x] **P2-119** 门禁只校验 `description`：`subject_key` 会进入 `<memory-index>` 和 `memory` 工具输出，但 `remember` 与 `/memory add --key` 不检查它；实测把 `我的密码是 hunter2` 作为键时索引直接输出该文本。
  方案：新增 `memory_gate::validate_secret_material`（凭证前缀、所有 `scheme://user:pass@`、`秘密` 类短语，纯本地），在 `remember`、`/memory add --key` 与 `MemoryStore::upsert_inner` 三处调用，形成入口 + 存储层双重防护。
  已解决（2026-12-10）：`src/memory_gate.rs` 新增函数；`src/builtin/remember.rs`、`src/builtin/memory_cmd.rs`、`src/memory.rs` 调用；测试 `subject_key_secret_material_is_rejected`、`rejects_secret_subject_key_without_writing`、`upsert_rejects_secret_subject_key`、`add_rejects_secret_subject_key`。
- [x] **P2-120** `reclassify` 只校验旧条目 `description`，`body` 中的秘密会随条目重新进入 `active` 并由 `memory` 工具返回。
  方案：`reclassify` 在 description 门禁后对 `before.body` 执行本地秘密检测。
  已解决（2026-12-10）：`src/memory.rs`；测试 `reclassify_rejects_secret_body`。
- [x] **P2-121** `/memory prune` 使用 `load_all()`，会把未迁移的 legacy 条目当普通 stale 清理（400 天旧条目实测进入 `stale_entries`），升级后直接 prune 可能丢失待迁移记忆。
  方案：prune 候选只保留 `is_coding_allowed()` 的条目；统计并提示被跳过的 legacy 数量，删除只能走 `/memory reclassify` 或显式 `/memory rm`。
  已解决（2026-12-10）：`src/builtin/memory_cmd.rs` 新增 `append_legacy_prune_note` 与过滤；测试 `prune_skips_unmigrated_legacy_entries`，原 prune 测试改用带 category 的 fixture。

### P3（边界 / 测试质量）

- [x] **P3-122** `contains_secret_material` 只检查第一个 `://`，`参考 https://example.com 再连 postgres://user:pass@host/db` 通过本地门禁。
  方案：遍历所有 `://` 的 authority。
  已解决（2026-12-10）：`src/memory_gate.rs`；`secret_material_is_rejected_before_remote_classification` 新增多 URL 用例。
- [x] **P3-123** 门禁端点的测试隔离与超时线程：`gate_endpoint` 仅用 `cfg!(test)` 跳过同 crate 单元测试，`tests/cli_smoke_tests.rs` 的 rab helper 未清理 `RAB_CONTENT_GATE_*`，开发机设置后子进程可能发网络请求；`classify_remote_blocking` 超时分支遗留运行中的线程。
  方案：冒烟测试 helper 显式 `env_remove` 三项门禁环境变量；超时分支加注释说明工作线程受 reqwest `timeout_ms` 约束、不 join 以免拖长 UI 命令路径。
  已解决（2026-12-10）：`tests/cli_smoke_tests.rs`、`src/memory_gate.rs`。完整入口的远端 fail-closed 覆盖仍见未解决的 **P2-108**。

---

## 第二十四轮（2026-12-10，macOS 适配与记忆门禁的整体复审）

> 范围：`2a0186f..HEAD` 全部四个提交（`d3e1839` macOS 编译修复、`4fc5f2b` 死分支清理、
> `920d2ff` 记忆门禁安全修复、`afca9b8` 提交信息约定）。审查目标是确认这批改动本身没有
> 引入新问题，以及文档与实现是否一致。
>
> **验证**：macOS 26.7 / arm64 原生；`fmt --check`、`check --all-targets`、
> `clippy --all-targets`（零告警）、`test --workspace`（lib 840）全部通过；
> `scripts/check-eol.sh` 通过。另用 6 路 `yes` 满载跑 `sleep_ms_waits_and_handles_zero`
> 25 次，0 失败，确认新测试本身不 flaky。

### 本轮修正

- [x] **P3-124** `run_bounded` 的 `pid` 在删掉非 unix 分支后恒为 `Some(child.id())`，`kill_process_group(Option<u32>)` 的 `Option` 只剩包装作用，读起来像“pid 可能不存在”，而 std 的 `Child::id()` 一定返回有效 pid。
  方案：`pid` 直接取 `child.id()`，函数改收 `u32` 并保留 `pid > 0` 防御；`goal_runner` 同名函数不动——它用 tokio 的 `Child::id()`，返回 `Option<u32>`，那里的 `Option` 有意义。
  已解决（2026-12-10）：`src/util/clipboard_image.rs`；`clipboard_image` 19 个测试通过（含超时杀进程组、不等待孤儿后代两项）。
- [x] **P3-125** `sleep_ms` 的注释写“向上取整”，实现是 `max(1)`；两者在剩余不足 1ms 时行为不同，注释没有描述代码真正在做的事。
  方案：注释改为“至少取 1ms，避免 `as_millis()` 截断成 0”。
  已解决（2026-12-10）：`src/agent/ui/app/app_impl.rs`。

### 未修复的观察（记录用，非本轮缺陷）

- [ ] **P3-126** 记忆存储层与入口层的秘密检测强度不对称：`MemoryStore::upsert_inner` 只跑 `validate_credential_material`（凭证前缀、URL 内联凭证），不检查「秘密」类短语；入口层 `remember` / `/memory add --key` 跑的是完整的 `validate_secret_material`。
  实测：直接调 `upsert_categorized` 传 `subject_key = "我的密码是 hunter2"` 会被接受，且 `render_index_at` 会把该 key 渲染进 `<memory-index>`。
  不可达的原因：生产写入路径只有 `src/builtin/remember.rs:113` 与 `src/builtin/memory_cmd.rs:153` 两处，都在调用前跑完整 key 校验；自动生成的 key 经 `sanitize_slug` 后非 ASCII 全部变成 `-`（`数据库密码是由 Vault 注入` → `vault`），中文秘密短语不可能进入自动 key。
  维持现状的理由：存储层的弱检查是为自动 key 设计的，若改成完整检查会误伤“数据库密码是由 Vault 注入”这类已通过门禁的合法描述所生成的 key。真正的风险面是“未来新增调用点忘记校验”，因此这里需要的是调用约定而不是加严检查。
  若将来新增写入路径：必须先跑 `validate_secret_material`；`AGENTS.md` 的 Memory 章节已写明入口层与存储层的检查分工。

---

## 第二十五轮（2026-12-30，工程外围与依赖审计）

> 范围：对照同类开源 agent 的工程实践补齐外围设施（CI、工具链锁定、依赖审计、文档），
> 并处理未关闭的 **P2-108**、**P3-117**。本轮首次在 Linux 上原生跑完整验证（见“验证基线”）。

### P1（依赖安全）

- [x] **P1-128** `Cargo.lock` 锁定的版本命中 11 条有修复版本的 RustSec 公告，另有 5 个已被 yank 的版本。TLS 相关的有 `rustls 0.23.42`（RUSTSEC-2026-0285 / 0346 / 0348 / 0349）、`rustls-webpki 0.103.13`（RUSTSEC-2026-0382，可能接受已被取消信任的中间证书）、`webpki-root-certs 1.0.9`（RUSTSEC-2026-0383）；其余为 `h2 0.4.15`（RUSTSEC-2026-0258）、`tokio 1.53.1`（RUSTSEC-2026-0386）、`serde_json 1.0.151`（RUSTSEC-2026-0649 / 0650 / 0659）。此前没有任何依赖审计，所以一直没被发现。
  方案：只做 semver 兼容的定向升级（`cargo update -p ...`），不动 `Cargo.toml` 的版本要求；引入 `deny.toml` 并在 CI 里跑 `cargo deny check`。
  已解决（2026-12-30）：`Cargo.lock`（rustls 0.23.49、rustls-webpki 0.103.17、webpki-root-certs 1.0.12、h2 0.4.21、tokio 1.54.2、serde_json 1.0.157、serde 1.0.230、chacha20 0.10.2、pin-project-lite 0.2.19，连带 aws-lc-rs 1.20.0）。rustls 0.23.49 弃用了 `ClientConfig::builder()`，`src/util/tls.rs` 与 `patches/rustls-platform-verifier` 改为显式取进程级 `CryptoProvider`（未安装时安装 aws-lc-rs 默认实现，与原行为一致）。`cargo deny check` 全部 ok。
  仍然接受的两条（无修复版本，登记在 `deny.toml` 的 `ignore` 并写明复查条件）：`chrono` 无人维护（RUSTSEC-2026-0543）、`eventsource-stream` 在流以 UTF-8 BOM 开头时 panic（RUSTSEC-2026-0733，经 `kameleoon-reqwest-eventsource` 用于 SSE）。

### P3（工程 / 文档）

- [x] **P3-129** 没有 CI，Linux 一侧从未真正跑过验证；没有锁定工具链。
  已解决（2026-12-30）：`.github/workflows/ci.yml`（Linux + macOS 矩阵跑规范检查与行尾检查，另有 `cargo deny` job）、`rust-toolchain.toml`、`Cargo.toml` 的 `rust-version`。首次推送后 workflow 在两个平台全部通过（见“验证基线”）。
- [x] **P3-130** README 的安装步骤指向上游仓库（`cargo install --git` 会装到上游 rab），`Cargo.toml` 的 `repository` 同样指向上游，并且与 `AGENTS.md`“不要用 `cargo install`”相矛盾；`arch.md` 仍在描述已删除的 OAuth、多 provider 等部分，行数标注过期。
  已解决（2026-12-30）：两份 README 的安装段改为克隆本 fork + `scripts/update.sh`；`Cargo.toml` 改 `repository` 并加 `publish = false`（`tui/Cargo.toml` 同时补 `license`）；`arch.md` 按当前代码重写，上游版本保留在 git 历史（`git show 18deee1:arch.md`）。

- [x] **P3-131** `rab generate-models` 子命令是上游遗留：从 models.dev 拉取 github-copilot、opencode 等多家 provider 的模型并改写 `src/provider/models.json`，与“内置目录只保留直连 `deepseek`”的定位矛盾，`rab --help` 里也仍然列着它。本 fork 维护目录的唯一方式是 `rab sync-models --provider deepseek`。
  已解决（2026-12-30）：删除 `src/provider/generate_models.rs`，移除 `src/main.rs` 的子命令分支与 `src/cli/args.rs` 帮助文本里的两处；`arch.md` 同步。删除后 `rab generate-models` 不再是子命令，会按普通提示词处理。

- [x] **P3-132** TUI 没有任何端到端自动化测试：`tests/` 下只有 print 模式与 CLI 契约，TUI 的输入、斜杠命令分发与屏幕输出只能手工验证，`/undo` 这类只存在于 TUI 的功能没有回归保护。
  已解决（2026-12-30）：新增 `tests/tui_pty.rs`。用 `libc::openpty` 开伪终端启动真实的 `rab` 二进制（隔离的 HOME，用户 `models.json` 把 `deepseek` 指向本机脚本化 SSE mock），像用户一样敲键盘，再检查磁盘、屏幕文本与发给模型的请求体。首个用例覆盖 `/undo` 全链路：`write` 工具改写文件、`--dry-run` 不改动、`/undo` 恢复、再次 `/undo` 提示无可撤销项、下一回合请求带撤销提示且原始用户消息仍在历史里、`/quit` 正常退出。所有等待都是“轮询条件 + 60 秒上限”，没有固定时长的 sleep 断言。稳定性：8 核机器空闲时连跑 15 次、10 路 `yes` 满载时连跑 12 次，均 0 失败，无残留进程。尚未在 macOS 上运行过，需由 CI 确认。

### 契约修正

- [x] **P3-127** `/memory add` 的拒绝路径不符合 print 模式的失败契约：内容门禁拒绝、远端门禁不可用、非法 `--category`、`--expires 0`、key 含秘密等情况都以 `Ok(文本)` 返回，print 模式因此输出 `"ok":true`、`"error":null`、退出码 0，拒绝原因只出现在 `text` 里。对比 `/memory rm <不存在>` 是 `ok:false` + 非零退出（`tests/cli_smoke_tests.rs::local_command_failure_keeps_single_json_object`）。脚本调用 `rab --json '/memory add ...'` 无法判断写入是否成功。
  实测：`tests/memory_gate_remote.rs` 的六个拒绝用例里，进程均以 0 退出；记忆确实没有写入，所以这是可观测性问题，不是门禁被绕过。
  未改的原因：`src/builtin/memory_cmd.rs::execute` 里所有用户输入错误统一走 `Ok(文本)`，TUI 把它当普通信息显示，模块内测试也按这个约定写（`run()` 直接 `unwrap`）。改成 `Err` 会同时改变 TUI 的呈现方式和一批测试，属于契约决策（→ D-25）。
  已解决（2026-12-30；D-25 采用方案 A）：`src/builtin/memory_cmd.rs` 新增 `reject()`，`add`、`reclassify`、`pin`、`unpin`、`show`、`verify`、`rm` 里“参数缺失 / 非法、内容被拒绝”的出口统一返回 `Err`；print 模式因此输出 `ok:false` + `error` 并以非零状态退出，TUI 状态栏显示「执行 /memory 失败：<原因>」。模块内 6 个测试改为断言 `Err`；`tests/memory_gate_remote.rs` 的六个拒绝用例补上退出码、单 JSON 对象与 `ok:false` 断言。未知子命令与不带参数的 `/memory` 仍按帮助 / 列表返回 `Ok`。

### 功能增强（L 系列）

- [x] **L-19** 文件改动回滚（`/undo`）。背景：本 fork 没有沙箱、权限层或危险命令拦截，goal 模式又会无人值守连续改文件，此前唯一的保险是用户自己的 git 状态。
  方案：`write` / `edit` 的本地写入统一经过 `builtin::checkpoint::write_tracked`，文件在一个用户回合里第一次被改之前把原内容记到内存；`/undo [--dry-run] [--force]` 恢复最近一个有改动的回合，并删除该回合新建的文件。回合边界与 `CodingTurnState` 的重置点一致（新用户回合、goal 每一轮）。工具写入后又被改动的文件按冲突跳过，`--force` 才覆盖。撤销只动磁盘，不改会话历史；成功后排入一条可见的用户消息，随下一回合告知模型。
  与最初方案的差异：检查点保存在内存而不是会话目录。原因是工具层拿不到会话目录、落盘会把工作区源码复制进 `~/.rab/sessions`，还要另写清理逻辑；代价是进程退出后无法撤销。这与 goal 状态、后台任务输出“仅内存”的既有做法一致。
  不覆盖：`bash` 命令的改动、超过 4 MiB 的原文件、print 模式。
  已解决（2026-12-30）：`src/builtin/checkpoint.rs`（10 个单元测试）、`src/builtin/write.rs`、`src/builtin/edit.rs`、`src/agent/ui/app/agent.rs`、`src/agent/ui/app/app_impl.rs`、`src/agent/ui/app/command_handlers.rs`。端到端实测：本机用 mock DeepSeek SSE 接口 + 伪终端驱动真实 TUI，模型调用 `write` 改写文件后，`/undo --dry-run` 不改文件、`/undo` 恢复原内容、再次 `/undo` 提示无可撤销项，且下一回合的请求体里带有撤销提示；8 项检查全部通过。该实测当时用的是一次性脚本；同一流程随后整理成了 `tests/tui_pty.rs`（见 **P3-132**）。
  实况复验（2026-12-30，真实 DeepSeek `deepseek-flash`，Linux）：同样用伪终端驱动 TUI，模型用 `edit` 改写一个已有文件、用 `write` 新建一个文件；`/undo --dry-run` 不改动，`/undo` 把已有文件恢复原内容并删除新建文件；下一回合在不调用工具的前提下，模型依据撤销提示答出“内容是 hello world、notes.txt 已不存在”。撤销后那一回合的页脚显示缓存命中 95.2%，说明撤销提示以追加方式进入上下文，没有改写前缀。7 项检查全部通过。

