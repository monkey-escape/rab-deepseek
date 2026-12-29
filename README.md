# rab

**English** · [简体中文](README.zh-CN.md)

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo.svg" alt="rab logo" width="480">
  </picture>
</p>

> ⚠️ **Work in Progress** — This project is under active development, but already usable with some caveats. APIs, features, and configuration are subject to change.

**rab** is a lightweight, extensible, Rust-based coding agent.

Inspired by [pi coding agent](https://pi.dev).

rab uses [yoagent](https://crates.io/crates/yoagent) as its core agentic loop and provider framework.
Model metadata comes from the official DeepSeek `/models` endpoint and is synced with
`rab sync-models --provider deepseek` — see [Generating models](#-generating-models) below.

> **Personal fork:** rab-deepseek is a personal fork for Linux and macOS with zsh, wired to the direct
> DeepSeek provider with API-key auth only. There is no sandbox or permission layer;
> `bash` runs commands as given.
>
> Clipboard: text copy prefers `pbcopy` (macOS) or `wl-copy`/`xclip`/`xsel` (Linux);
> `/image paste` uses `pngpaste` or the built-in `osascript` on macOS and `wl-paste`/`xclip` on Linux.
> `rab /doctor` reports which tools are actually available.

## Features

- **DeepSeek only** — this fork's built-in catalog contains only the direct
  `deepseek` provider (`deepseek-flash`, `deepseek-v4-pro`); third-party DeepSeek serving is not supported.
- **Rich TUI** — crossterm-based terminal UI with markdown rendering, syntax highlighting,
  image display (Kitty protocol), themes, and customizable keybindings.
- **Interactive & non-interactive modes** — full TUI for chat-style interaction, or pipe-friendly
  print mode for scripts.
- **Session management** — persistent sessions with JSONL storage, session tree, forking,
  branching, and compaction (context window management).
- **Built-in tools** — read, write, edit, bash, grep, find, ls — all with pluggable operations
  for remote execution support.
- **Web research** — `web_fetch` (readability → Markdown, SSRF guard, optional Firecrawl
  engine for JS/PDF) and `web_search` (SearXNG / Brave / Tavily / Firecrawl).
- **Session search** — `session_search` finds past discussions, decisions and commands in
  local JSONL transcripts (current project by default, optionally all projects); `/history`
  offers the same search as a local, no-LLM command.
- **Long-term memory** — project/global Markdown entries with BM25 recall, pinned prefix,
  compact prefix index, freshness states (`/memory verify`), expiry and audit history.
- **Image attachments** — PNG/JPEG/GIF/WebP with downscaling, model capability gating,
  and per-message/session retention caps to keep context and session files bounded;
  `/session prune-images [--keep N] [--dry-run]` clears older image payloads from the current branch of the session file.
- **Tree-sitter AST tools** — `list_symbols`, `find_definition`, `find_callers`, `get_symbol_body`,
  `find_callees` for 20+ languages.
- **MCP support** — Model Context Protocol servers via SSE or WebSocket transport.
- **Slash commands** — built-in commands (`/model`, `/settings`, `/extensions`, `/fork`,
  `/compact`, `/export`, `/import`, etc.).
- **File undo** — `/undo [--dry-run] [--force]` restores the files that the `write` / `edit`
  tools changed in the last turn (each goal iteration is its own step). Checkpoints live in
  memory for the current run only; changes made by `bash` commands are not tracked, and a file
  modified again after the tool wrote it is skipped unless `--force` is given.
- **Extension system** — uniform Extension trait for built-in tools and user extensions.
  Hook system for before/after tool call interception.
- **Rhai scripting** — dynamic extensions via Rhai scripts in `.rhai` files.
  Tools, commands, hooks, and skills definable in plain script.
- **Configurable** — JSON settings with deep merge (global + project-local overrides),
  custom system prompts, skills, prompt templates, themes.
- **Session compaction & branch summarization** — automatic and manual compaction to manage
  context window. Branch navigation with abandoned branch summarization.

## 📛 Name

**rab** is an archaic Slavic word for *slave* or *servant*, commonly found in the phrase **Раб Божији** (*Rab Božiji*) — *Servant of God*. It shares the same origin with a **robot**, carrying the same notion of a servant who performs work on behalf of another — a fitting name for an agent broker that orchestrates tireless AI agents. Some call coding agents *clankers* — a term that evokes clumsy, rattling machinery. *rab* is the opposite: a quiet, devoted servant, faithful rather than noisy.

## ⚡ Quick Start

### Prerequisites

- [Rust](https://rustup.rs/) (latest stable toolchain, edition 2024 requires Rust 1.96.0+)

### Clone and install (recommended)

```bash
git clone https://github.com/monkey-escape/rab-deepseek.git
cd rab-deepseek
bash scripts/update.sh
```

`scripts/update.sh` builds a release binary into `$HOME/rab-target` and links it as
`/usr/local/bin/rab` (falling back to `$HOME/.local/bin` when that is not writable). Run it
again to update; see the script header for `--debug`, `--no-pull` and the `RAB_TARGET_DIR` /
`RAB_INSTALL_DIR` overrides. `zsh` must be on `PATH`.

Do not use `cargo install` for this fork: `cargo install --git` against the upstream URL installs
upstream rab, and `cargo install --path .` leaves a second binary under `~/.cargo/bin` that drifts
from the built target.

### Build without installing

```bash
cargo build --release --target-dir "$HOME/rab-target"
"$HOME/rab-target/release/rab"
```

## 🧩 Generating Models

Model metadata (context window, max tokens, input modalities, thinking levels) comes from the
official DeepSeek `/models` endpoint. Inspect drift, then apply:

```bash
rab sync-models --provider deepseek --dry-run   # inspect drift
rab sync-models --provider deepseek             # apply
```

The result is written to `src/provider/models.json`, which is embedded with `include_str!`;
rebuild the binary afterwards. Pricing and `compat` are not reported by the endpoint and stay
hand-maintained. User overrides in `~/.rab/agent/models.json` are preserved and merged at runtime.

## 🚀 Usage

### Interactive mode (TUI)

```bash
rab
```

### Non-interactive / pipe mode

```bash
rab "list all .rs files in the project"
echo "explain this code" | rab --no-session
```

### Session management

```bash
rab -c                          # Continue most recent session
rab -r                          # Open interactive session picker
rab --session 01J...abc         # Open specific session by partial ID
rab --fork path/to/session.jsonl  # Fork a session
rab --no-session                # Ephemeral mode, don't save
```

## ⚙️ Configuration

Settings are stored in `~/.rab/agent/settings.json` with optional project-local overrides
in `.rab/settings.json`. Same schema as pi.

Key settings:

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `defaultModel` | string | `"deepseek-flash"` | Default model |
| `defaultProvider` | string | `"deepseek"` | Default provider |
| `defaultThinkingLevel` | string | `"high"` | Thinking level |
| `theme` | string | `"dark"` | TUI theme |
| `transport` | string | `"sse"` | MCP transport preference |
| `memoryStaleAfterDays` | number | `90` | Days before a memory entry counts as stale (`0` disables) |
| `memoryIndexBudgetChars` | number | `1200` | Prefix budget for the non-pinned memory index (`0` disables) |
| `glossaryBudgetChars` | number | `4000` | Prefix budget for the `<terminology>` block (`0` disables it) |
| `compaction.mode` | string | `"summary"` | `"summary"` (LLM) or `"archive"` (verbatim fold + pointer) |
| `compaction.minReductionRatio` | number | `0.10` | Minimum context reclaimed before a repeat compaction runs |
| `steeringMode` | string | `"one-at-a-time"` | Turn steering mode |
| `followUpMode` | string | `"all"` | Follow-up mode |
| `extensions` | string[] | `[]` | User extension paths |
| `skills` | string[] | `[]` | Additional skill paths |
| `prompts` | string[] | `[]` | Additional prompt paths |

### Memory content gate

`remember` and `/memory add` reject personal-life, health, relationship, finance, secret and generic-encyclopedia content locally, while allowing coding, architecture, design and technical-idea notes. For gray-zone semantic classification, set `RAB_CONTENT_GATE_URL` (and optional `RAB_CONTENT_GATE_TOKEN`) to a JSON endpoint such as a Cloudflare Worker; secrets are never sent, and timeout/network/protocol failures fail closed. The request/response contract is documented in `AGENTS.md`.

### Keybindings

Built-in defaults can be overridden in `~/.rab/keybindings.json` (action id → list of key ids;
an empty list unbinds the action). Unlisted actions keep their defaults.

```json
{
  "tui.input.submit": ["enter"],
  "tui.input.newLine": ["shift+enter", "ctrl+j"],
  "app.message.followUp": ["ctrl+enter", "alt+enter"],
  "app.message.dequeue": ["alt+p"]
}
```

`shift+enter` / `ctrl+enter` rely on the terminal's keyboard enhancement protocol (kitty);
terminals without it report them as plain `enter`, so keep `ctrl+j` (newline) and `alt+enter`
(queue) as fallbacks. Missing or invalid files fall back to the built-in defaults with a warning.
Other action ids are defined in `tui/src/keybindings.rs`.

### Web research

`web_fetch` works without configuration (local readability extraction). `web_search` needs one
backend, selected by `web.searchBackend` or auto-detected from environment variables:

| Backend | Required configuration |
|---------|------------------------|
| SearXNG (self-hosted) | `SEARXNG_URL`, JSON format enabled in `settings.yml` |
| Brave Search | `BRAVE_API_KEY` |
| Tavily | `TAVILY_API_KEY` |
| Firecrawl | `FIRECRAWL_API_KEY`; self-hosted also `FIRECRAWL_BASE_URL` |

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

Set `web.fetchEngine` to `"firecrawl"` for JS-heavy pages and PDFs. Firecrawl is called over
HTTP only (its AGPL code is not vendored).

## 📁 Storage Layout

```
~/.rab/
├── agent/
│   ├── settings.json           # Global settings
│   ├── auth.json               # API keys
│   ├── models.json             # User model overrides
│   ├── SYSTEM.md               # Custom system prompt
│   ├── APPEND_SYSTEM.md        # Appended system prompt
│   ├── AGENTS.md               # Global context file
│   ├── mcp.json                # MCP server configuration
│   ├── extensions/             # Rhai script plugins (.rhai or dirs with main.rhai)
│   └── prompts/                # Prompt templates (.md files)
├── keybindings.json            # Custom keybindings
├── skills/                     # Agent skills (SKILL.md files)
├── themes/                     # TUI themes
└── sessions/                   # Session files (JSONL)
    └── <cwd-hash>/
        ├── 01J...abc.jsonl
        └── 01J...def.jsonl
```

## 🏗️ Architecture

rab is a two-crate workspace:

- **`rab-agent`** (`src/`) — Core agent logic, CLI, TUI, built-in tools, extensions,
  provider layer, settings, auth.
- **`rab-tui`** (`tui/`) — Reusable terminal UI framework (components, editor,
  markdown rendering, image display, themes).

Key dependencies: [yoagent](https://crates.io/crates/yoagent) 0.14.0 (agent loop, types,
providers), crossterm 0.29 (TUI), tokio (async), tree-sitter 0.26 (AST tools),
rhai 1 (scripting).

See [arch.md](arch.md) for the full architecture documentation.

## 🧪 Testing

```bash
cargo test                          # Run all tests
cargo test --test cli_smoke_tests   # Offline CLI contract smoke
cargo clippy                        # Lint
cargo fmt                           # Format
```

Live smoke (calls the real API and incurs cost):

```bash
RAB_LIVE=1 RAB_BIN=target/debug/rab scripts/live-smoke.sh
```

## ⚖️ License

Copyright © 2026-present Marko Kocic <marko@euptera.com>

This project is licensed under the **Eclipse Public License 2.0 (EPL-2.0)** — see the [LICENSE](LICENSE) file for details.
