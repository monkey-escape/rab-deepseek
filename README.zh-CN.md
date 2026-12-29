# rab

[English](README.md) · **简体中文**

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo.svg" alt="rab logo" width="480">
  </picture>
</p>

> ⚠️ **开发中** — 项目仍在活跃开发，虽已可用，但存在一些注意事项。API、功能与配置均可能变化。

**rab** 是一个轻量、可扩展的 Rust 编程代理。

灵感来自 [pi coding agent](https://pi.dev)。

rab 使用 [yoagent](https://crates.io/crates/yoagent) 作为核心代理循环与供应商框架。
模型元数据来自 DeepSeek 官方 `/models` 接口，通过 `rab sync-models --provider deepseek` 同步
—— 详见下文[生成模型](#-生成模型)。

> **个人分支**：rab-deepseek 是针对 Linux 与 macOS（zsh）的个人分支，只接入直连 DeepSeek 供应商并使用
> API Key 认证。没有沙箱或权限层，`bash` 按原样执行命令。
>
> 剪贴板：文本复制优先用 `pbcopy`（macOS）或 `wl-copy`/`xclip`/`xsel`（Linux）；
> `/image paste` 在 macOS 走 `pngpaste` 或系统自带 `osascript`，在 Linux 走 `wl-paste`/`xclip`。
> `rab /doctor` 会报告当前实际可用的工具。

## 功能特性

- **仅 DeepSeek** — 本分支的内置目录只包含直连的 `deepseek` 供应商（`deepseek-flash`、
  `deepseek-v4-pro`）；不支持第三方 DeepSeek 接入。
- **丰富的 TUI** — 基于 crossterm 的终端界面，支持 Markdown 渲染、语法高亮、
  图片显示（Kitty 协议）、主题与自定义快捷键。
- **交互与非交互模式** — 聊天式交互使用完整 TUI，脚本场景使用便于管道处理的 print 模式。
- **会话管理** — 基于 JSONL 的持久化会话，支持会话树、fork、分支与压缩（上下文窗口管理）。
- **内置工具** — read、write、edit、bash、grep、find、ls，其操作均可插拔，以支持远程执行。
- **网页研究** — `web_fetch`（readability → Markdown、SSRF 防护、可选 Firecrawl 引擎
  处理 JS 页面与 PDF）与 `web_search`（SearXNG / Brave / Tavily / Firecrawl）。
- **会话搜索** — `session_search` 可在本地 JSONL 记录中查找历史讨论、决策与命令
  （默认仅当前项目，可选择全部项目）。
- **Tree-sitter AST 工具** — `list_symbols`、`find_definition`、`find_callers`、
  `get_symbol_body`、`find_callees`，覆盖 20 多种语言。
- **MCP 支持** — 通过 SSE 或 WebSocket 连接 Model Context Protocol 服务器。
- **斜杠命令** — 内置命令（`/model`、`/settings`、`/extensions`、`/fork`、
  `/compact`、`/export`、`/import` 等）。
- **文件撤销** — `/undo [--dry-run] [--force]` 把上一回合 `write` / `edit` 工具改过的文件恢复原状
  （goal 的每一轮各算一步）。检查点只保存在本次运行的内存里；`bash` 命令造成的改动不在追踪范围内，
  工具写入后又被改动的文件默认跳过，加 `--force` 才覆盖。
- **扩展系统** — 统一的 Extension trait，同时服务于内置工具与用户扩展。
  提供工具调用前置/后置拦截的钩子系统。
- **Rhai 脚本** — 通过 `.rhai` 文件编写动态扩展。工具、命令、钩子与技能均可用纯脚本定义。
- **可配置** — JSON 设置支持深度合并（全局 + 项目本地覆盖），可自定义系统提示、
  技能、提示模板与主题。
- **会话压缩与分支摘要** — 支持自动与手动压缩以管理上下文窗口。分支导航时可对被放弃的分支生成摘要。

## 📛 名称由来

**rab** 是古斯拉夫语中表示 *slave*（奴隶）或 *servant*（仆人）的词，常见于短语 **Раб Божији**（*Rab Božiji*）—— 意为 *Servant of God*（上帝的仆人）。它与 **robot** 同源，都带有"代他人劳作之仆"的含义 —— 对编排不知疲倦的 AI 代理的 agent broker 而言，这是个贴切的名字。有人把编程代理称作 *clankers*，暗示笨拙、哐当作响的机器；而 *rab* 恰恰相反：它是一位安静、专注的仆人，可靠而不喧哗。

## ⚡ 快速开始

### 前置要求

- [Rust](https://rustup.rs/)（最新稳定工具链，edition 2024 要求 Rust 1.96.0+）

### 克隆并安装（推荐）

```bash
git clone https://github.com/monkey-escape/rab-deepseek.git
cd rab-deepseek
bash scripts/update.sh
```

`scripts/update.sh` 会把 release 二进制构建到 `$HOME/rab-target`，并软链为
`/usr/local/bin/rab`（该目录不可写时退回 `$HOME/.local/bin`）。更新时再次运行即可；
`--debug`、`--no-pull` 以及 `RAB_TARGET_DIR` / `RAB_INSTALL_DIR` 覆盖项见脚本头部说明。
`PATH` 中必须有 `zsh`。

本 fork 不要使用 `cargo install`：对上游地址执行 `cargo install --git` 装到的是上游 rab；
`cargo install --path .` 则会在 `~/.cargo/bin` 下留下第二份二进制，与构建目录逐渐不一致。

### 仅构建不安装

```bash
cargo build --release --target-dir "$HOME/rab-target"
"$HOME/rab-target/release/rab"
```

## 🧩 生成模型

模型元数据（上下文窗口、最大 token、输入模态、思考档位）来自 DeepSeek 官方 `/models` 接口。
先查看差异，再应用：

```bash
rab sync-models --provider deepseek --dry-run   # 查看差异
rab sync-models --provider deepseek             # 应用
```

结果写入 `src/provider/models.json`，该文件通过 `include_str!` 内嵌，修改后必须重新构建二进制。
价格与 `compat` 不由接口返回，仍需手工维护。`~/.rab/agent/models.json` 中的用户覆盖会在运行时保留并合并。

## 🚀 使用方式

### 交互模式（TUI）

```bash
rab
```

### 非交互 / 管道模式

```bash
rab "list all .rs files in the project"
echo "explain this code" | rab --no-session
```

### 会话管理

```bash
rab -c                          # 继续最近的会话
rab -r                          # 打开交互式会话选择器
rab --session 01J...abc         # 按部分 ID 打开指定会话
rab --fork path/to/session.jsonl  # fork 一个会话
rab --no-session                # 临时模式，不保存
```

## ⚙️ 配置

设置存放在 `~/.rab/agent/settings.json`，可在 `.rab/settings.json` 做项目本地覆盖。
与 pi 使用同一套 schema。

主要设置项：

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `defaultModel` | string | `"deepseek-flash"` | 默认模型 |
| `defaultProvider` | string | `"deepseek"` | 默认供应商 |
| `defaultThinkingLevel` | string | `"high"` | 思考档位 |
| `theme` | string | `"dark"` | TUI 主题 |
| `transport` | string | `"sse"` | MCP 传输偏好 |
| `steeringMode` | string | `"one-at-a-time"` | 轮次内引导模式 |
| `followUpMode` | string | `"all"` | 后续消息模式 |
| `extensions` | string[] | `[]` | 用户扩展路径 |
| `skills` | string[] | `[]` | 额外技能路径 |
| `prompts` | string[] | `[]` | 额外提示模板路径 |

### 快捷键

内置默认值可在 `~/.rab/keybindings.json` 中覆盖（动作 id → 键 id 列表；空列表表示解绑）；
未列出的动作继续用默认值。

```json
{
  "tui.input.submit": ["enter"],
  "tui.input.newLine": ["shift+enter", "ctrl+j"],
  "app.message.followUp": ["ctrl+enter", "alt+enter"],
  "app.message.dequeue": ["alt+p"]
}
```

`shift+enter` / `ctrl+enter` 依赖终端的键盘增强协议（kitty）；不支持该协议的终端会把它们
上报为普通 `enter`，所以保留 `ctrl+j`（换行）与 `alt+enter`（排队）作为回退。文件缺失或
解析失败时回退到内置默认值并打印告警；其余动作 id 见 `tui/src/keybindings.rs`。

### 网页研究

`web_fetch` 无需配置即可使用（本地 readability 提取）。`web_search` 需要指定一个后端，
可通过 `web.searchBackend` 选择，或从环境变量自动探测：

| 后端 | 所需配置 |
|------|----------|
| SearXNG（自建） | `SEARXNG_URL`，并在 `settings.yml` 中启用 JSON 格式 |
| Brave Search | `BRAVE_API_KEY` |
| Tavily | `TAVILY_API_KEY` |
| Firecrawl | `FIRECRAWL_API_KEY`；自建还需 `FIRECRAWL_BASE_URL` |

```json
{
  "web": {
    "searchBackend": "searxng",
    "searchUrl": "http://127.0.0.1:8080",
    "fetchEngine": "local",
    "timeoutSeconds": 20,
    "maxBytes": 5242880,
    "allowPrivateHosts": false
  }
}
```

将 `web.fetchEngine` 设为 `"firecrawl"` 可处理 JS 重页面与 PDF。Firecrawl 仅通过 HTTP 调用
（其 AGPL 代码不会随项目分发）。

## 📁 存储布局

```
~/.rab/
├── agent/
│   ├── settings.json           # 全局设置
│   ├── auth.json               # API 密钥
│   ├── models.json             # 用户模型覆盖
│   ├── SYSTEM.md               # 自定义系统提示
│   ├── APPEND_SYSTEM.md        # 追加的系统提示
│   ├── AGENTS.md               # 全局上下文文件
│   ├── mcp.json                # MCP 服务器配置
│   ├── extensions/             # Rhai 脚本插件（.rhai 文件或含 main.rhai 的目录）
│   └── prompts/                # 提示模板（.md 文件）
├── keybindings.json            # 自定义快捷键
├── skills/                     # 代理技能（SKILL.md 文件）
├── themes/                     # TUI 主题
└── sessions/                   # 会话文件（JSONL）
    └── <cwd-hash>/
        ├── 01J...abc.jsonl
        └── 01J...def.jsonl
```

## 🏗️ 架构

rab 是双 crate 工作区：

- **`rab-agent`**（`src/`）— 核心代理逻辑、CLI、TUI、内置工具、扩展、
  供应商层、设置与鉴权。
- **`rab-tui`**（`tui/`）— 可复用终端 UI 框架（组件、编辑器、
  Markdown 渲染、图片显示、主题）。

主要依赖：[yoagent](https://crates.io/crates/yoagent) 0.14.0（代理循环、类型、
供应商）、crossterm 0.29（TUI）、tokio（异步）、tree-sitter 0.26（AST 工具）、
rhai 1（脚本）。

完整架构说明见 [arch.md](arch.md)。

## 🧪 测试

```bash
cargo test                          # 运行全部测试
cargo test --test cli_smoke_tests   # 离线 CLI 契约冒烟测试
cargo clippy                        # Lint
cargo fmt                           # 格式化
```

在线冒烟（会调用真实 API 并产生费用）：

```bash
RAB_LIVE=1 RAB_BIN=target/debug/rab scripts/live-smoke.sh
```

## ⚖️ 许可证

Copyright © 2026-present Marko Kocic <marko@euptera.com>

本项目基于 **Eclipse Public License 2.0 (EPL-2.0)** 授权 —— 详见 [LICENSE](LICENSE) 文件。