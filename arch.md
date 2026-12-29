# rab-deepseek 架构

本文件描述本 fork 当前的代码结构：模块在哪里、一次请求怎么流动、哪些不变量不能破坏。
行为细则（阈值、默认值、命令语义）以 `AGENTS.md` 为准，这里只给出位置和关系，不重复细则。

上游 rab 的通用架构说明（OAuth、多 provider、Windows 等已从本 fork 删除的部分）
保留在 git 历史里：`git show 18deee1:arch.md`。

## 范围

- 个人用的**纯编码** agent：交付物是修改并验证过的代码。
- 只有直连 `deepseek` provider，只有 API key 认证，没有 OAuth / 登录流程。
- 只支持 Linux 与 macOS，shell 固定为 zsh；平台差异在运行时探测，不用 `#[cfg(target_os)]` 分支。
- 没有沙箱、权限层或危险命令拦截：`bash` 工具按原样执行命令。

## 工作区

Cargo workspace，两个 crate：

| Crate | 目录 | 规模 | 职责 |
|---|---|---|---|
| `rab-agent`（lib 名 `rab`，bin 名 `rab`） | `src/` | 140 个文件 / 6.7 万行 | agent 生命周期、CLI、内置工具、扩展、provider、记忆、设置、agent 专用 UI |
| `rab-tui` | `tui/` | 31 个文件 / 1.5 万行 | 与 agent 无关的终端 UI 框架（组件、编辑器、Markdown、图片、主题、按键） |

核心 agent 循环、消息类型、会话树模型和 MCP 客户端来自第三方 crate **yoagent 0.14**，
本仓库不修改它。`patches/rustls-platform-verifier` 是一份 `[patch.crates-io]` 覆盖，
让 TLS 校验使用 `webpki-root-certs` 而不是平台校验器。

## 分层

```
main.rs                 入口；子命令 sync-models / generate-models，其余交给 cli::run
  │
cli/                    参数解析、工作目录切换、启动编排、print 模式
  │
agent/agent_session.rs  会话生命周期：持久化、压缩、溢出恢复、分支导航
  │        │
  │        ├── agent/session.rs      JSONL 会话文件与会话树（包装 yoagent::Session）
  │        ├── agent/compaction.rs   summary / archive 压缩、分支摘要
  │        ├── agent/loop_policy.rs  循环限额、停滞保护、编码回合状态
  │        ├── agent/recovery.rs     空回复 / 截断的最终回答恢复
  │        └── agent/goal*.rs        有界目标监督（验证命令判定完成）
  │
extension/              Extension trait、工具定义、参数强制转换、全局 hook 注册表
  ├── builtin/          read / write / edit / bash / 后台任务 / 记忆 / 会话命令 / doctor / 导出
  └── extensions/       file_search、tree_sitter、mcp、web、script（Rhai）
  │
provider/               模型目录、认证、OpenAI 兼容流式 provider（含 DeepSeek 适配与缓存诊断）
  │
yoagent                 agent 循环、类型、会话树、MCP 客户端（第三方，不修改）
```

UI 与上面这条链并列：`agent/ui/` 是 agent 专用界面，只通过 `tui/` 的组件访问终端；
`crossterm` 与终端的直接调用只允许出现在 `tui/` 内。

## 模块地图

| 路径 | 文件 / 行数 | 内容 |
|---|---|---|
| `src/cli/` | 6 / 2.7k | `args.rs` 参数；`workspace.rs` `-C` 与裸路径切换；`run.rs` 启动编排与认证预检；`print_mode.rs` 非交互循环；`session.rs` 会话参数解析 |
| `src/agent/`（不含 `ui/`） | 15 / 1.2 万 | 会话、压缩、循环策略、恢复、goal、系统提示词、上下文文件、提示词模板、会话搜索 |
| `src/agent/ui/` | 36 / 1.5 万 | `app/` 事件循环与命令处理；`components/` 选择器、消息、覆盖层；页脚、主题、帮助 |
| `src/builtin/` | 17 / 1.1 万 | 内置工具与本地斜杠命令；`file_mutation_queue.rs` 串行化同一文件的写入；`checkpoint.rs` 记录 `write` / `edit` 改动前的文件内容，供 `/undo` 恢复 |
| `src/extension/` | 5 / 2.6k | `traits.rs` Extension trait；`types.rs` 工具 / 命令 / hook 类型；`hooks.rs` 全局注册表；`coerce.rs` 参数校验 |
| `src/extensions/file_search/` | 2 / 1.3k | 纯 Rust 的 `grep` / `find` / `ls`（`ignore` + `regex` + `globset`） |
| `src/extensions/tree_sitter/` | 27 / 4.5k | 5 个语义工具、20 个语言适配器、编辑后的语法校验 |
| `src/extensions/mcp/` | 6 / 2.1k | MCP 配置、连接（stdio 与 HTTP，后者由 yoagent 处理 SSE / Streamable HTTP）、工具缓存、渲染 |
| `src/extensions/web/` | 3 / 2.1k | `web_fetch`（本地抓取或 Firecrawl）、`web_search`（SearXNG / Brave / Tavily / Firecrawl） |
| `src/extensions/script/` | 2 / 2.0k | Rhai 脚本扩展：工具、命令、各类 hook |
| `src/provider/` | 8 / 4.1k | `registry.rs` 模型解析；`models.rs` + `models.json` 目录；`auth.rs` 凭据；`openai_compat.rs` 请求构造、流式解析、召回注入、缓存诊断；`sync_models.rs` |
| `src/memory.rs`、`src/memory_gate.rs` | 2 / 3.4k | 记忆存储、召回、新鲜度、审计历史；写入前的内容门禁 |
| `src/glossary.rs` | 1 | 术语表三层合并与渲染 |
| `src/settings.rs` | 1 / 1.9k | 全局 + 项目设置的解析与合并 |
| `src/util/` | 7 / 2.2k | 剪贴板路由、图片处理、路径、TLS、截断 |
| `tui/src/` | 31 / 1.5 万 | 组件框架、编辑器、Markdown、diff、图片、自动补全、按键与主题 |
| `tests/` | 12 / 3.0k | print 模式契约、CLI 冒烟、压缩、认证、设置等集成测试 |

## 一次用户回合的流动

1. **启动**（`cli/run.rs`）：切换工作目录 → 加载设置 → 解析模型 → 本地认证预检 →
   构建会话、扩展、工具与 hook → 进入 TUI（`run_interactive`）或 print 模式（`run_print`）。
2. **组装前缀**（`agent/system_prompt.rs`）：系统提示词、上下文文件、术语表、置顶记忆与记忆索引
   都渲染在冻结的会话时间戳之前，整个会话内字节稳定。
3. **用户输入**：先过 `user_prompt_hooks` 和可见 steering hook，再作为普通用户消息追加并持久化。
4. **构造请求**（`provider/openai_compat.rs`）：把非置顶记忆的召回块注入每条用户消息（只在请求体里，
   不落盘），在请求尾部追加隐藏的 `[loop-context]`，并在发送前复核图片预算。
5. **agent 循环**（yoagent）：流式输出 → 工具调用。每次工具调用经过 before / after hook；
   `loop_policy` 负责停滞保护和回合内的读 / 改 / 验证状态。
6. **回合收尾**（`agent_session.rs`）：依次处理最终回答恢复、stop gate、上下文溢出恢复、自动压缩；
   这些都结束之后才评估 goal。
7. **持久化**（`agent/session.rs`）：元数据行不变且只增条目时追加写，其余情况走原子整文件重写。

TUI 与 print 模式共用同一套策略（循环限额、恢复、溢出重试、goal、裁剪），差别只在交互方式。

## 关键不变量

这些约束决定了很多设计取舍，修改相关代码前先读 `AGENTS.md` 的对应小节。

| 不变量 | 落点 | `AGENTS.md` 小节 |
|---|---|---|
| 会话内系统提示词前缀字节稳定；压缩是唯一允许的前缀重置 | `agent/system_prompt.rs`、`agent/compaction.rs` | Prompt and prefix cache、Compaction |
| 动态内容只出现在请求尾部，且不落盘、不显示 | `provider/openai_compat.rs` | Prompt and prefix cache |
| 记忆、术语表使用会话开始时的快照，只在新会话、切换会话或 `/reload` 时刷新 | `memory.rs`、`glossary.rs` | Memory、Terminology registry |
| 记忆写入必须有合法类别并通过内容门禁；秘密在本地拒绝，不出进程 | `memory_gate.rs`、`memory.rs` | Memory |
| 会话文件只追加或原子重写，绝不裸 `fs::write`；解析失败先备份 | `agent/session.rs` | Session persistence |
| goal 只由用户给定的验证命令退出码判定完成，模型自述无效 | `agent/goal.rs`、`agent/goal_runner.rs` | Bounded goal supervisor |
| `write` / `edit` 的本地写入必须经过检查点；`/undo` 不改会话历史 | `builtin/checkpoint.rs` | File checkpoints and `/undo` |
| 工具输出截断统一走一处 | `util/truncate.rs` | Output limits |
| 进程组终止用 `libc::killpg`；循环节拍用 POSIX `poll` | `builtin/bash.rs`、`agent/ui/app/app_impl.rs` | Platform |
| 剪贴板路由表是唯一来源，`/doctor` 从同一张表渲染 | `util/clipboard.rs`、`util/clipboard_image.rs` | Platform |
| print `--json` 在 stdout 只输出一个 JSON 对象 | `cli/print_mode.rs` | Print mode contract |

## 存储布局

```
~/.rab/
├── agent/
│   ├── settings.json      全局设置
│   ├── auth.json          API key（只有 api_key 条目）
│   ├── models.json        用户的 provider / 模型覆盖，运行时与内置目录合并
│   ├── mcp.json           MCP 服务器配置
│   ├── glossary.json      全局术语表
│   ├── SYSTEM.md          自定义系统提示词（整体替换）
│   ├── APPEND_SYSTEM.md   追加到系统提示词
│   ├── AGENTS.md          全局上下文文件
│   ├── extensions/        Rhai 脚本扩展
│   ├── prompts/           提示词模板
│   └── memory/            全局记忆条目；history.jsonl 为审计历史（2MB 轮转）
├── keybindings.json       自定义按键
├── skills/                技能（SKILL.md）
├── themes/                TUI 主题
└── sessions/
    └── <encoded-cwd>/     每个项目一个目录
        ├── <createdAt>_<id>.jsonl
        └── outputs/       archive 压缩写出的 fold-<hash>.md

<repo>/
├── .rab/
│   ├── settings.json      项目级覆盖
│   ├── glossary.json      项目术语表
│   ├── memory/            项目记忆（随仓库提交，不放秘密）
│   ├── SYSTEM.md / APPEND_SYSTEM.md
│   └── extensions/        项目级 Rhai 扩展
└── AGENTS.md / CLAUDE.md  项目上下文（向上逐级查找父目录）
```

会话文件第 1 行是元数据 JSON，其后每行一个 yoagent 条目；压缩、分支摘要、模型切换、
head 锚点等都以 `session/*` 扩展条目的形式存在同一个流里。

## 验证

本地与 CI（`.github/workflows/ci.yml`，Linux + macOS）跑同一组命令：

```bash
cargo fmt --all --check && cargo check --workspace --all-targets \
  && cargo clippy --workspace --all-targets && cargo test --workspace
```

- 测试需要 `PATH` 中有 `zsh`：bash 工具与 goal runner 的测试会真实启动它。
- 会计费的真实 API 冒烟不在 CI 里：`scripts/live-smoke.sh`、`scripts/probe-large-upload.sh`。
- 依赖的许可证、来源与安全公告由 `cargo deny check`（`deny.toml`）检查。

## 已知的结构性欠账

- `src/agent/session.rs`（3.6k 行）、`tui/src/components/editor.rs`（3.2k 行）、
  `src/memory.rs`（2.7k 行）体量过大，是单文件审查成本的主要来源。
- `src/provider/generate_models.rs` 仍保留上游的 `generate-models` 子命令（从 models.dev 拉取多家
  provider）。本 fork 维护目录的方式是 `rab sync-models --provider deepseek`，该子命令与
  “只保留 deepseek”的定位不一致，去留待定。
- 审查发现与争议分别记录在 `HANDOVER_REVIEW.md`、`HANDOVER_DISPUTES.md`，不在本文件重复。
