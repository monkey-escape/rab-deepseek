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

- [ ] **P1-5** 记忆召回对历史消息的注入依赖墙钟时间，周期性触发前缀 `Rewrite`；快照按 agent 重建而非按会话。 → `D-3`
- [ ] **P1-6** 召回注入量不计入 compaction/上下文预算，可能把请求推过窗口。 → `D-3`
- [x] **P1-7** 启动路径未把有效 `session_dir` 传给 builtin 扩展；`--session-id` 归档压缩静默退化。
  已解决（2026-12-06；main 用 `AgentSession::session_dir()`；`--session-id` 传已解析目录）。
- [ ] **P1-8** `prune_images` 按文件顺序而非当前分支保留图片；dry-run 尺寸估算；文本块未合并。 → `D-1`、`D-4`
  （第 4 点“bytes_after 直接取 bytes_before”经复核不成立。）
- [x] **P1-9** `/history` 的“继续”提示对跨项目命中不可用。
  已解决（2026-12-06；`SessionHit.path` + 跨目录输出绝对路径；回归测试 `cross_project_hits_use_absolute_path`）。
- [x] **P1-21** meta 行损坏仍静默新建会话（无备份/告警）。
  已解决（2026-12-06；meta 损坏与条目损坏统一走备份 + 告警 + 原路径自愈；回归测试 `open_recovers_corrupt_meta`、`corrupt_backup_is_deduplicated`）。
- [x] **P1-22** 相对 `--session-dir` 仍触发 P0-1 副本。
  已解决（2026-12-06；`build_session` 入口把相对目录规范化为 `cwd.join(dir)`；回归测试 `relative_session_dir_keeps_the_original_file`）。
- [x] **P1-23** `prune_images` 先推进持久化状态再写盘，写失败后盘/内存分叉。
  已解决（2026-12-06；改为写盘成功后再替换内存与状态；回归测试 `prune_write_failure_keeps_memory_and_state`）。

### P2（效率 / 一致性 / 健壮性）

- [ ] **P2-10** PrefixGuard 每轮全量克隆并序列化请求（图片场景内存放大）。 → `D-7`
- [x] **P2-11** `fork_session` 写 `cwd: "."`，与 `Session::fork_from` 不一致。
  已解决（2026-12-06；新增 `target_cwd` 参数，三处 TUI 调用传 `app.cwd`；回归测试 `fork_session_records_target_cwd`）。
- [x] **P2-12** compaction 的 `abort_compaction` 未接入 LLM 调用，实际不可中止。
  已解决（2026-12-06；删除名不副实的 API 与 `compaction_cancel`，不再宣称 pi-compatible abort）。
- [ ] **P2-13** TUI 侧记忆读写仍绑定进程 cwd，与 print 模式不一致。 → `D-5`
- [x] **P2-14** `file_search` guideline 引用默认关闭的 tree-sitter 工具。
  已解决（2026-12-06；guideline 只保留 grep 语义，tree-sitter 扩展自带指引）。
- [x] **P2-15** `auth.json` 打开/加锁失败会 panic。
  已解决（2026-12-06；改为 `std::io::Result` 传播，reload 告警降级；回归测试 `unopenable_auth_path_returns_error_instead_of_panicking`）。
- [x] **P2-16** `--export` 在 help 中列出但未实现。
  已解决（2026-12-06；实现 `--export <path>`，HTML / `.jsonl` 双格式，`--json` 契约兼容；回归测试 `export_flag_writes_html`）。

### P3（整洁 / 文档一致性）

- [ ] **P3-17** 记忆索引在前缀中注入时间派生的新鲜度标记，偏离 AGENTS 描述。 → `D-3`
- [ ] **P3-18** `/memory verify` 对已过期条目不生效；`upsert` 清空 `last_verified_at` 与文档措辞不一致。 → `D-6`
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
- [ ] **P2-28** `session_search::make_snippet` 用小写副本的字节偏移切原文；`İ` 等字符小写后会变长，偏移可超过原文长度，导致 `text[start..end]` 因 `start > end` panic。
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
  已解决（2026-12-06；按 `D-15` 引入 `QueueSlot` RAII guard，注册即接管通知与清理；key 改用 `resolve_and_canonicalize`；回归测试 `cancelled_waiter_does_not_strand_the_queue`、`equivalent_paths_normalize_to_one_key`）。
- [x] **P3-29** Rhai 扩展 hook（before/after/stop）调用失败一律 `.ok()?` 静默丢弃，扩展脚本报错时没有任何日志。
  已解决（2026-12-06；`call_before` / `call_after` / `call_stop` 失败改为 `tracing::warn!` 并带 `<插件>.<工具>.before/after` 或 `<插件>.stop[i]` 标签，仍保持“脚本错误不致命”语义）。
- [ ] **P3-30** `McpExtension::on_session_start("reload")` 用进程 cwd（`Path::new(".")`）重新加载 MCP 配置，跨项目的 `--session` 或 TUI 切换后加载的是错误目录的配置。 → `D-5`
- [ ] **P3-31** 压缩摘要请求的 token 不计入会话成本：`_run_compaction` 丢弃 `call_provider_for_summary` 返回的 usage（`_history_usage` / `_prefix_usage` / `_usage`），手动 `/compact`、自动压缩与溢出恢复均受影响，`/session`、footer 成本与 `--json` 的 usage 都少算这部分。
  方案：把摘要 usage 记成 `session/cost` 扩展条目（或至少 `tracing` 记录），并确认不影响 DeepSeek 前缀缓存（costonly 条目不进上下文）。
- [ ] **P3-32** 树摘要输入框（`overlays.rs`）把 `Ctrl+Enter` 当换行，与主输入框的 `Ctrl+Enter` = 排队不一致；`Shift+Enter` / `Ctrl+J` 也换行。
  方案：统一为 `Shift+Enter` / `Ctrl+J` 换行，`Ctrl+Enter` 与主界面保持一致；或保留现行为并在帮助中注明该差异。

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
- [ ] **G-9** 生命周期钩子扩展（`UserPromptSubmit` 拒绝、`SessionEnd` 外部进程），对齐 grok 的 hook 覆盖面。
  方案：在现有 stop hook 注册表旁扩展事件枚举；属于可选增强，优先级低于 G-6～G-8。