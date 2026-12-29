# 争议与待定项交接清单

> 用途：存放“结论有分歧、需要产品决策、或暂无验证条件”的条目。审查清单见 [`HANDOVER_REVIEW.md`](HANDOVER_REVIEW.md)。
> 原则：不把未定的决策伪装成已修复；每条必须写明现状、可选方案、推荐项和阻塞原因。

## 状态约定

1. 每条登记为 `- [ ]`；核实后若原结论不成立，改为 `- [x]` 并写“已核实：不成立”及证据。
2. 做出决策时写明日期、选择与理由；实现完成后回到审查清单勾选对应条目（`P*-*`），这里保留决策记录。
3. 未决策的条目不得在审查清单中提前勾选。
4. 新争议按 D 编号递增追加。

---

## 已核实（结论澄清）

- [x] **D-1** `P1-8` 第 4 点“dry-run 的 `bytes_after` 直接取 `bytes_before`”不成立。
  证据：`Session::prune_images` 在确有清理时按新 JSONL 长度估算 `bytes_after`；只有“无需清理”分支返回 `bytes_before`，该分支显示 `X → X` 语义正确。
  残留：dry-run 的 `bytes_after` 是内存估算值，不是落盘实测值；如要精确报告，需要改为序列化后统计字节数（属 `P1-8` 其余项）。
- [x] **D-2** `P3-19` 的“166 个 modified、其中 140 个纯行尾”数字已过时。
  证据：复核时工作区为 34 个 modified 且全部有实质改动；但 `git ls-files --eol` 仍显示 144 个 CRLF 文件、仓库仍无 `.gitattributes`，底层问题存在。当前状态见 `D-8`。

---

## 待决策

- [x] **D-3** 记忆召回契约（对应 `P1-5` / `P1-6` / `P3-17`）。
  现状：召回注入发生在 provider 层，对**每条历史 user 消息**重算；评分与过期判断使用墙钟（`freshness()` / `is_expired()`），快照按 agent 重建。历史前缀可能因条目跨过过期/年龄带而改写，且召回量不计入 compaction 预算。
  方案 A（推荐）：只向最后一条 user 消息注入召回。前缀天然稳定、请求体积有界，顺带消除时间依赖；代价是模型看不到历史轮次的召回块，需同步 AGENTS。
  方案 B：保留逐条注入，给 `MemoryRecall` 固定 `snapshot_at`，并把召回量计入 `prompt_overhead_tokens` / compaction 阈值。改动更大，跨时间仍可能 `Rewrite`。
  决策记录：2026-12-06 用户选择“暂不做，继续记录”。
  决策（2026-12-07，采用修正方案）：保留“历史 user 消息逐条重放召回”的既有契约（字面方案 A 只注入最后一条，会让上一轮已注入召回的历史 user 在本轮变回原文，从该消息起前缀缓存失效）。改为：① `MemoryRecall.snapshot_at` 固定会话快照时间，过期/新鲜度按该时间计算；② TUI 快照提升到会话级，agent 重建不刷新，`/new`、导入、会话切换与 `/reload` 重建；③ 召回块按每条 user 的 token 上界计入 compaction 阈值；④ 索引移除墙钟派生的新鲜度标记。验证：`recall_uses_the_frozen_snapshot_time`（memory/provider）、`recall_overhead_per_user_tracks_config`、`memory_index_has_no_freshness_markers`；`fmt/check/clippy/test --workspace` 全过。

- [x] **D-4** `prune_images` 的保留策略与实现（对应 `P1-8` 第 1–3、5 点）。
  现状：按文件插入顺序保留最新 N 张，不区分当前分支；整体 `serde_json::Value` 化后 join；图片占位符是独立 text 块；`seek(head)` 失败被忽略。
  方案 A：以 `path_ids()`（当前分支）为基准决定保留集合，其他分支不动；逐行流式改写；把占位符合并进相邻 `Text`；seek 失败在写盘前中止。
  方案 B：维持全局顺序，只修性能与文本块合并，并在 AGENTS 明确“按文件顺序”。
  推荐：A，语义正确但需要分支测试（主分支 2 图 + 后建分支 3 图 + 回到主分支）。
  决策（2026-12-07，采用 A）：只处理根→当前 head 分支的图片，其他分支不动；同分支内按插入顺序保留最新 N 张。同时修占位符合并、dry-run 精确字节、head 恢复失败中止（未做逐行流式改写，留待有性能证据再评估）。验证：`prune_images_only_touches_the_current_branch`、`prune_images_keeps_newest_and_rewrites_file`；`fmt/check/clippy/test --workspace` 全过。

- [x] **D-5** 记忆路径与 `--session` 跨项目语义（对应 `P2-13` / `P3-30`）。
  现状：print 模式用 `agent_session.cwd()`，TUI 的 `MemoryCommand` / `remember` / `memory` 工具与召回 store 仍用进程 cwd；`McpExtension::on_session_start("reload")` 也用进程 cwd 重新加载 MCP 配置。
  方案 A：统一以会话 cwd 为准，`Extension` 增加 `set_cwd` 或在构造时传入会话 cwd。
  方案 B：明确“会话目录 = 进程 cwd”，移除跨项目 `--session` 支持。
  推荐：A（与 `--session` 能力一致），但需要同步 `BuiltinExtension` 的构造与切换路径。
  决策（2026-12-07，采用 A 的窄范围）：项目作用域 = 会话 cwd，适用于记忆（pinned/index/recall、memory 工具与 `/memory`）与 MCP 配置；文件工具、上下文文件与技能仍以启动工作区为准（与 print 模式现状一致，避免跨项目恢复时改变 shell 工具行为）。实现：`Extension::set_cwd`；`BuiltinExtension` 拆分 `cwd`/`memory_cwd`；`McpExtension` 保存 cwd 并在 reload 时读取；main 启动、TUI `switch_to_session` 与 `/reload` 传播。验证：`set_cwd_updates_memory_scope_only`、`reload_uses_the_session_cwd`、`project_cwd_prefers_the_session_cwd`，`fmt/check/clippy/test --workspace` 全过（lib 629）。

- [x] **D-6** `verify` / `upsert` 的记忆语义（对应 `P3-18`）。
  现状：`verify` 只刷 `last_verified_at`，已过期条目仍显示 `已过期`；`upsert` 无条件清空 `last_verified_at`（`updated_at=now` 仍算新鲜）。
  建议：`verify` 遇到 `is_expired()` 时提示先更新 `expires_at`；`upsert` 保留既有 `last_verified_at`，或把 AGENTS 措辞改为“更新会重置 verify 时间”。
  阻塞：与 `D-3` 一起定，避免召回权重语义反复。
  决策（2026-12-07）：`verify` 对已过期条目直接报错（不写 `last_verified_at`），要求先更新内容或 `expires_at`；`upsert` 保留既有 `last_verified_at`（`updated_at` 仍刷新），与 AGENTS“更新保留新鲜度、仅 verify 刷新确认时间”一致。验证：`verify_rejects_expired_entries`、`upsert_preserves_last_verified_at`，`fmt/check/clippy/test --workspace` 全过。

- [x] **D-7** PrefixGuard 开销（对应 `P2-10`）。
  现状：每轮请求无条件 `to_string(messages)` + `messages.to_vec()` 常驻，图片会话下复制量可达数百 MB。
  建议：改为保存每条消息的短哈希 + 角色 + 字节数，判定 First/Same/Append/Return/Rewrite；或仅在 `tracing::enabled!(DEBUG)` 时执行详细诊断。
  阻塞：需要先有请求体积/耗时基准，避免凭感觉重构诊断代码。
  决策（2026-12-07）：先加 ignored 基准 `prefix_guard_large_context_benchmark`（200 条×8KiB，50 次约 63ms/op），再同时采用两条建议：① 指纹化存储（sha256+role+bytes），不再保存完整消息树；② 仅当 DEBUG/WARN 订阅启用时执行诊断（`tracing::enabled!`），默认请求路径跳过；序列化改用 `HashingWriter` 流式写入，避免每条消息的临时 `Vec`。改造后常驻约 13KB（原 1.6MB+），默认路径无诊断开销；未再优化哈希/序列化本身的 ~60ms（仅诊断路径）。验证：`cargo clippy/test --workspace` 全过（lib 636 + 1 ignored benchmark）。

- [x] **D-8** 行尾规范化与提交策略（对应 `P3-19`）。
  决策（2026-12-06）：采用仓库级声明式方案——`.gitattributes` 设 `* text=auto eol=lf`（优先于 Windows `core.autocrlf=true`），`scripts/check-eol.sh` 提供 `--check`/`--fix`，AGENTS 增加 Line endings 约定。已用 `--fix` 路径重写索引与工作区，Windows 与 WSL 的 `git status` 归零。
  未采用：修改全局 `core.autocrlf`（影响其它仓库）、把仓库移到 ext4（与开发循环冲突）、skill（这是仓库本地配置，不是跨项目工作流）。

- [x] **D-14** compaction 生命周期事件（对应 `P3-24`）。
  现状（决策前）：`AgentSession::on_compaction_event` 无调用者，`CompactionEvent::Start/End` 直发空监听器；提前返回路径不发 `End`。
  决策（2026-12-06，采用保留）：不再删除 API；`Start` 上移到所有提前返回检查之后，成功与失败均发 `End`（失败 `aborted=true, result=None`），消除“开始但永不结束”。当前无消费者，作为扩展/UI 预留接入点保留；回调是同步 `Fn` 且压缩在主循环 `await`，实时 UI 进度需先把压缩移出主循环，接入方应只往 `mpsc` 发消息。下一轮审查仍无用途时可再评估删除。

- [x] **D-15** `file_mutation_queue` 的健壮性（对应 `P3-28`）。
  现状（决策前）：等待者通过 `Notify` 链串联，`notify_one` 与清理都在 `f().await` 之后；future 被 drop/panic 时不释放，后续同文件编辑永久挂起。key 为 `resolve_path` 结果（未规范化）。
  决策（2026-12-06，采用 RAII guard）：用一个在 `Drop` 里 `notify_one` 并做“仍是最新则移除”的 guard 覆盖等待+执行+清理，future 被 drop 或 panic 时同样释放等待者；key 改用 `resolve_and_canonicalize`（文件尚不存在时回退到绝对路径）。保留按文件并行的语义，接口不变。
  已实现（2026-12-06）：新增 `QueueSlot`，注册后立即接管释放；失败路径不再由顺序语句负责。回归测试覆盖取消等待者与路径等价 key；`fmt/check/clippy/test` 全过。
  复核（2026-12-07，PASS4）：`P2-30` 指出取消“等待中的”槽位会删除最新条目，后继以 `prev=None` 与仍在运行的操作并发；修复时需重新评估本决策（per-key mutex 或区分 running/waiting）。
  修订（2026-12-07，改为 per-key mutex）：放弃 `Notify` 链与 `QueueSlot`，改为 `HashMap<String, Weak<tokio::sync::Mutex<()>>>`。每个 key 一个异步互斥锁，等待者持有 `Arc` 排队；future 被 drop 只会退出队列，不会释放运行者的锁。仅在 map 锁内确认 `strong_count == 1` 且 weak 仍指向当前锁时移除条目，避免清理与后继升级竞争。key 规范化不变，接口不变；回归测试 `cancelled_waiter_does_not_admit_the_next_waiter` 覆盖“A 运行、B 取消、C 必须等 A”，`fmt/check/clippy/test` 全过。

- [x] **D-16** Rhai user-prompt 钩子错误契约（对应 `P3-40`）。
  决策（2026-12-07，fail-open + 可见告警）：脚本错误不阻断用户提示词，保持与工具/stop 钩子“脚本失败不拖垮主流程”的一致方向；但错误不再静默——`tracing::warn!` 之外直接写 stderr，`RAB_LOG` 未设时也能看到。需要 fail-closed 的钩子应显式返回拒绝原因，而不是依赖运行时错误。理由：fail-closed 会让一个有语法/运行时 bug 的扩展冻结所有输入，对个人 agent 代价过高；关键是让失败可见并写进 AGENTS 契约。
  未采用：错误统一转成 `Some("hook error: …")` 的 fail-closed（会放大脚本 bug 的破坏面），或仅在 `RAB_LOG` 下记录（默认不可见）。

- [x] **D-25** `/memory add` 被拒绝时的 print 模式契约（对应 `P3-127`）。
  现状：门禁拒绝、远端门禁不可用、非法 `--category`、`--expires 0`、key 含秘密都以 `Ok(文本)` 返回，print 模式输出 `ok:true`、退出码 0；`/memory rm <不存在>` 则是 `ok:false` + 非零退出。记忆没有写入，问题只在调用方无法从退出码或 `ok` 判断结果。
  方案 A（推荐）：`add` 里“没有写入”的结局统一返回 `Err`，print 模式得到 `ok:false` + 非零退出；TUI 仍显示同一段中文原因。需要同步 `memory_cmd` 模块内按 `Ok(文本)` 断言的测试，并给 `tests/memory_gate_remote.rs` 补退出码断言。`reclassify` / `verify` 等其它子命令的同类路径一并核对。
  方案 B：维持现状，在 README 的 print 模式契约里写明“本地命令的业务性拒绝以 `text` 返回，`ok` 只表示命令被执行”，脚本需自行解析文本。
  决策（2026-12-30，采用 A）：用户确认按推荐方案处理。实现与验证见 `P3-127`；范围为 `add`、`reclassify` 以及 `pin` / `unpin` / `show` / `verify` / `rm` 的缺参出口，未知子命令与无参 `/memory` 保持返回帮助 / 列表。

## 已核实（PASS8 补充）

- [x] **D-17** `P3-52`“P3-36 测试硬编码 token 算术会成为误报源”不成立（不作为缺陷）。
  证据：两条测试的 fixture 均为 ASCII，`yoagent::context::message_tokens` 对 user 文本按 `bytes/4 + 4` 计算，结果确定；实际阈值 104/208/312 与 1004/2004 仍满足断言。AGENTS 已把 `bytes/4` 写成历史估算的明确口径，估算器变更属于契约变更，相关测试需要同步复核而不是被视作误报。保留可选重构：用 `estimate_entry_tokens` 反推阈值，降低耦合，但不阻塞。

## 已核实（PASS11 OCR 补充）

- [x] **D-18** OCR 的 3 条低收益/不成立意见（不作为缺陷）。
  - 工具钩子每次调用构造 `label` 字符串：仅在 panic/日志路径使用，但 `catch_hook_panic` 的签名依赖它；为省一次分配改 API 不划算，且钩子调用本身已有 Arc/JSON 开销。
  - `test_rhai_user_prompt_unrecognized_return_warns` 与 hooks 测试争用全局告警队列：全仓只有该测试调用 `take_hook_warnings()`，hooks 测试只注册/清除钩子，不会取走告警；断言只要求包含“无法识别”，并发追加不会造成误报。
  - `prune_orphan_user_message` 的锚点回收 fixpoint：候选只来自当前分支前驱链上的 `session/head_anchor`；长线性会话没有锚点，候选集为空；只有交错分支失败才会产生少量锚点，未观察到实际热点。

## 已决策（不采纳）

- [x] **D-9** 全屏 / 鼠标 / 滚动条 / ratatui 替换。
  决策（2026-12-06）：不采纳，保留现有 inline 渲染（终端 scrollback 可用 grep/复制）。理由：替换等于重写约 28k 行 UI 并改变交互范式；鼠标与滚动体验通过零散小改动提升即可。
- [x] **D-10** 完整权限规则引擎（allow / ask / deny + remembered grants + 模式切换）。
  决策（2026-12-06）：不采纳。个人 fork 的 yolo 工作流是刻意选择；2026-12-06 进一步移除唯一的破坏性命令兜底（`8cf53e7`，关闭 `G-7` / `P3-25`），`bash` 完全按原命令执行。恢复拦截需显式要求。
- [x] **D-11** 子代理（spawn_subagent / worktree 隔离 / 嵌套）。
  决策（2026-12-06）：暂不采纳，与精简目标冲突。若将来需要，先做只读 `explore`（不可写、返回摘要），不引入 worktree 隔离。
- [x] **D-12** repo map / codebase graph 注入系统提示。
  决策（2026-12-06）：暂不采纳。增量维护成本高；全量注入会每轮改变前缀，触发 DeepSeek 前缀缓存 `Rewrite`。如要做，必须会话启动时生成一次并保持字节稳定。
- [x] **D-13** 产品化外设：语音输入、Mermaid 渲染、dashboard、telemetry/OTel、自动更新、插件市场。
  决策（2026-12-06）：不采纳。属于 grok-build 的产品化能力，与 rab 精简定位无关。

- [x] **D-19** 编码 loop 底座替换（Strix / Reasonix / grok-build）。
  决策（2026-12-07，保留 yoagent + rab CodingTurnPolicy）：rab 的主身份是 coding agent（`system_prompt.rs` 明确“只处理编程相关任务，以修改和验证代码为交付物”），因此评价 loop 的标准是 plan→edit→verify→repair 闭环与长上下文/前缀缓存稳定性，而不是多 agent 或渗透扫描。Strix 的 loop 主要是 OpenAI Agents SDK 之上的自主渗透编排（生命周期工具、沙箱、多 agent）；Reasonix 是已停止维护的 Go 产品控制面（evidence/guardian/readiness/plan）；grok-build 的 Rust loop 与 session actor/ACP/TUI 深度耦合。三者整体替换都会把 rab 已有 session tree、compaction、DeepSeek 前缀缓存和中文 TUI 重新接一遍，收益低于风险。
  采用：yoagent `agent_loop` 作为薄内核；在 rab 侧新增 CodingTurnPolicy，借 Reasonix 的空答复恢复与缓存纪律、grok-build 的 stationarity/length salvage、Strix 的“自主任务需显式生命周期”思想。
  不采纳：自研 loop kernel；Strix 多 agent/沙箱/审批；Reasonix evidence/guardian/readiness/plan mode；grok-build actor/ACP/telemetry。

- [x] **D-20** 最小 todo/plan 状态（L-3）：暂缓，不实现。
  决策（2026-12-07）：不为 todo 增加专用工具/面板。现有 system prompt 的“先方案后代码”、session tree、compaction 与 stop gate 已覆盖个人交互式编码的大部分计划需求；专用 todo 会常驻工具 schema、要求 TUI 展示与分支/压缩语义，且没有证据表明计划丢失是当前主要失败模式。Reasonix/grok 的 todo 服务于更长的自主任务，与 rab 的轻量定位不匹配。
  重开条件：多步任务在 compaction 后反复丢失计划、用户明确提出清单需求，或 stop gate/验证闭环无法覆盖任务状态。
  未来最小设计：`todo_write`/`todo_read` 只维护 session-backed 清单，作为 append-only 用户可见提示注入，不做 plan mode/审批/硬门禁；TUI 仅显示紧凑清单；需先补分支切换与压缩后的清单语义测试。

- [x] **D-21** Loop 生命周期注入架构（对应 L-4/L-5）。
  决策（2026-12-07）：新增 `Extension::loop_context_hooks`，在每个 LLM 请求前把扩展返回的片段作为 `[loop-context]` 隐藏 user 消息追加到请求尾部；只修改本次请求，不写 session、不显示，最多 8 段/4000 字符，去重并 panic 隔离。`PrefixGuard` 忽略该瞬态尾部，避免把正常的尾部上下文误报为 Rewrite。另加只读 `turn_hooks`（TurnStart/TurnEnd）用于观察，不承担注入。
  借鉴：Reasonix `host_notice.go` 的 turn-tail/去重/上限，以及 grok-build `system_reminder` 与可见 interjection 分离；不采用其 actor/ACP、持久化 interjection 或 UI 广播。
  未做：L-7 可见 steering API；需先固定可见性、去重与每回合上限语义（L-6 Rhai 暴露已于 2026-12-07 完成）。

- [x] **D-22** 有界 Goal Supervisor（对应 L-8）。
  决策（2026-12-08）：仅显式启动（TUI `/goal start` / print `--goal`）；`--verify` 命令必填，只有退出码 0 才完成，模型自报完成无效；默认 28 轮（上限 50，类似 Reasonix 的轮次刹车），goal 总时长默认 3600s，费用上限可选、默认不设；验证失败且连续 2 轮零编辑、零有副作用工具活动即无进展停止（只读 `cat`/`grep`/`git status` 不计活动）；费用/时长刹车在验证前评估——超预算不再启动验证命令，即使验证可能通过也按停止处理，用户可提高预算后重开；TUI 默认每轮失败后暂停，print 无交互 checkpoint 连续跑；续跑提示是可见、持久化的 `[goal N/M]` user 消息，不使用隐藏 loop context，不改系统提示；goal 状态仅内存，`/new`、会话切换/导入与进程退出即清空。
  未采用：无界自动续跑、模型自报完成、goal 状态写入系统提示或隐藏注入、goal 跨进程恢复（v1 不做）、TUI 键位启动（终端事件不可靠，命令更明确）。

- [x] **D-23** 可见 steering（对应 L-7）。
  决策（2026-12-08）：采用声明式 `Extension::steer_hooks`（Rhai `add_steer_hook`），在用户发起的回合开始运行一次；返回消息通过现有 `agent.steer` 队列注入，TUI 正常展示、`MessageEnd` 持久化为 user 消息，print 随首轮 prompt 写入历史并输出到 stderr。同一回合按 `(source, dedupe_key)` 去重，最多 2 条、每条 1000 字符；空 `dedupe_key` 以文本为键。goal、stop gate、overflow retry、empty-final recovery 等宿主续跑不运行，避免扩展消息改变自驱/恢复语义；v1 不提供回合中途注入，也不新增隐藏注入或系统提示修改。
  未采用：全局可变 steer 队列/回合中途竞态注入、跨回合全局去重（会阻止状态提醒重复出现）、扩展消息写入系统提示。

- [x] **D-24** grok-build / Reasonix 第二次对照复审。
  决策（2026-12-08）：只采纳四个 rab 侧、不修改 yoagent 的边界项（已实现）——L-9 steering 投递账本、L-10 goal 失败指纹、L-11 host 归属前缀、L-12 前缀稳定性测试。其余候选（L-13 工具输出 spill、L-14 压缩后图片路径、L-15 checkpoint/rewind、L-16 stationarity 扩展到写/bash、L-17 回合中 host notice、L-18 预算 grace/per-call cancel）保留在审查记录中，标记为“排除（不符合项目方向）”，不进入 backlog、不再跟踪：它们需要新增资产层/控制面、会误伤合法重试或必须修改 yoagent。
  实现口径（2026-12-08）：L-9 仅覆盖 TUI 用户 steer，确认事件为非恢复 user `MessageEnd`，`AgentEnd`/停止/重建时未确认项转入下一回合预加载消息并提示，扩展 host steer 不进入账本；L-10 连续相同指纹即停止（不依赖编辑数），默认 checkpoint 先暂停、用户 `/goal continue` 重置指纹给两次新机会，print 与 `--checkpoint-every 0` 直接停止；L-11 使用固定前缀 `[扩展引导，非用户直接输入]`，TUI/print 共用；L-12 在 `openai_compat` 断言请求 N 的 messages 是 N+1 的字节前缀。全部测试与全量验证见 `HANDOVER_REVIEW.md` 第十八轮。
  不采纳：每次请求 prune 旧 tool result（破坏 DeepSeek 前缀缓存）、actor/ACP/telemetry/multi-agent/goal harness/todo gate/doom loop/circuit breaker（产品控制面）、Windows JobObject（仅 Linux）。
