# rab-specific guidelines
- run `cargo fmt && cargo check` after every code change — both must pass clean with zero warnings
- run `cargo clippy --workspace --all-targets` before submitting or finalizing — zero warnings
- run `cargo test --workspace` before committing; all tests must pass
- reference pi source code in `~/src/cvstree/pi/` for inspiration
- reference yoagent source code in `~/src/cvstree/yoagent/` for reference
- yoagent is a 3rd party library. Never modify it
- mcp implementation inspired by pi-mcp-adapter
- pi-mcp-adapter source code in `~/src/cvstree/pi-mcp-adapter/`
- agent specific ui components in `src/agent/ui`
- UI should use reusable components from `src/tui/` where possible
- use crossterm and terminal directly only in `src/tui/`
- use latest stable version of all dependencies — check crates.io before adding or bumping

# rab-deepseek specialization (personal fork — specialize deliberately, do not generalize)
- This is a personal agent: Simplified Chinese for model/user-visible text and summaries, DeepSeek Flash-first provider defaults (direct `deepseek` provider), Linux + zsh only. Do not preserve Windows/macOS or non-DeepSeek fallbacks unless explicitly asked. The built-in model catalog contains only the direct `deepseek` provider; do not re-add other providers or third-party DeepSeek serving.
- Chinese specialization: translate prompt/summary-visible text only. Never rename or translate existing code identifiers, API paths, JSON/config fields, or database fields.
- Keep changes minimal and targeted; no unrelated refactors or drive-by reformatting.
- Authentication is API-key only (`auth.json` `api_key` entries, currently the `deepseek` provider). There is no OAuth/login flow in this fork; do not re-add one unless explicitly asked.
- A non-official endpoint, if ever needed, is a later, config-only change: point `baseUrl` at the same-format OpenAI-compatible endpoint via user `models.json` (same provider id or a new one with `defaultProvider` set). No code change unless explicitly asked.

## Platform: Linux + zsh only
- The command tool resolves `zsh` on PATH; keep it zsh-only. Do not add PowerShell, Windows shell resolution, or platform shell abstractions.
- Keep zsh guidance in tool descriptions, the system prompt, and tests in sync with this choice.
- Native file search (`grep`/`find`/`ls`) is pure Rust (`ignore` + `regex` + `globset`) and must not reintroduce `rg`/`fd`/system `grep` shell calls.

## DeepSeek provider and catalog
- `deepseek` is the default provider; `deepseek-flash` is the default model, `deepseek-v4-pro` is opt-in via `--model` or settings.
- Model metadata (name, context window, max tokens, input modalities, thinking levels) comes from the official `/models` endpoint: run `rab sync-models --provider deepseek --dry-run` to inspect drift, then without flags to apply. Never hand-edit those fields in `src/provider/models.json`; sync instead. Pricing and `compat` are not reported by the endpoint — keep them hand-maintained.
- `src/provider/models.json` is embedded with `include_str!`; the binary must be rebuilt after syncing.
- Thinking levels are validated against the model's `thinkingLevelMap`. `max` is not expressible as a yoagent `ThinkingLevel`, so it travels as an explicit `reasoning_effort` override; do not silently clamp `max` or `low` to `high`.
- Model resolution: bare ids are canonical, `provider/model` is accepted, and an explicit `--model` that cannot resolve must fail fast with the available-model list.

## Prompt and prefix cache
- Keep the system prompt byte-stable within a session: no wall-clock time in the prefix beyond the frozen session timestamp, no random values, no per-turn dynamic text before the timestamp.
- Pinned memory renders before the session timestamp (inside the cached prefix); per-turn content belongs at the tail.
- DeepSeek requires `reasoning_content` on replayed assistant messages; keep `openai_compat` behavior intact.

## Memory
- Scopes: global `~/.rab/agent/memory/`, project `<repo>/.rab/memory/`. Entries are Markdown with frontmatter (`name`, `description`, `subject_key`, `pinned`, `updated_at`).
- Conflict rule: same `subject_key` — project overrides global; same scope keeps the newest; ordering is deterministic.
- `pinned` entries are injected into the system prompt prefix. `remember` (proactive=ask) records without injecting; `/memory pin` promotes. Changes take effect in the next session, not the current one.
- Non-pinned entries are recalled per turn by keyword scoring (ASCII words ≥2 chars plus CJK bigrams): at most `memoryRecallLimit` entries (default 4) within `memoryRecallMaxChars` (default 2400), 0 disables. Pinned entries never participate in recall.
- Recall is injected in `openai_compat` into the last user message of the request body only — never persisted into session history, never the compaction request. Do not move it into the session/prompt layer: that would pollute history and shift the cached prefix.
- Project memory is meant to be committed with the repo; never store secrets or transient test fixtures there.

## Images and vision
- `-i/--image <path>` is repeatable and accepts comma-separated paths; without a message it seeds the TUI with attachments for the first prompt. In the TUI use `/image <path>`, `/image` (list) and `/image clear`.
- All attachments go through `util::image` (PNG/JPEG/GIF/WebP, 2000px longest side, 4.5MB base64, iterative downscale). Do not add format guessing beyond the extension list.
- Gate on the model's catalog `input` modalities: text-only models must fail fast (CLI) or refuse the attachment (TUI) instead of sending base64 to an unsupported endpoint.
- Images are `Content::Image` blocks in the user message, text first; the same message is persisted, so `-c` replay and later turns include them. Keep the provider's `image_url` data-URL serialization intact.

## Print mode contract
- `--json` emits exactly one JSON object on stdout (text, thinking, usage, tools, stopReason, error); progress and thinking stay on stderr; failures exit non-zero.
- Local commands (`/cache-stats`, `/session`, `/memory`) do not call the model and follow the same `--json` contract when enabled.

## Development loop (Windows host + WSL)
- Build and test inside WSL Ubuntu-24.04; the target directory lives on ext4 (`/root/rab-target`) because `/mnt/d` I/O is slow.
- Canonical check command (Git Bash expands `$`, so use absolute paths and no inline variables):
  `wsl -d Ubuntu-24.04 --user root -- bash -c 'cd /mnt/d/projects/rab-deepseek && /root/.cargo/bin/cargo fmt --all && /root/.cargo/bin/cargo check --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo clippy --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo test --workspace --target-dir /root/rab-target'`
- `zsh` must be installed in the WSL distro; bash-tool tests spawn it.
- Prefer script files over long inline one-liners when a command needs quoting, pipelines, or loops.