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
- `openai_compat` keeps every text block of a text-only tool result, in order, joined with `\n`; MCP can return several content blocks and none may be dropped.
- Cache diagnostics: with `RAB_LOG=debug`, every request logs `cache shape` (prefix hash, message/byte/tool counts, First/Same/Append/Return/Rewrite) and every response logs `cache usage` (hit, miss, hit ratio). When warnings are enabled, a `Rewrite` warns with the first changed message index/role and size, or a tools change. Diagnostics keep only per-message `{sha256, role, bytes}` fingerprints and are skipped entirely unless a DEBUG or WARN tracing subscriber is enabled (`RAB_LOG` unset = no hashing overhead); serialization streams into the hasher (`HashingWriter`). Use these before/after changing prompts, recall or compaction; a healthy multi-turn session should show high hit ratios and `Append`/`Same`, not `Rewrite`.

## Memory
- Scopes: global `~/.rab/agent/memory/`, project `<repo>/.rab/memory/`. Entries are Markdown with frontmatter (`name`, `description`, `subject_key`, `pinned`, `updated_at`, optional `last_verified_at`, optional `expires_at`, optional `volatility`).
- Conflict rule: same `subject_key` — project overrides global; same scope keeps the newest; ordering is deterministic. Expired entries are filtered before conflict resolution, so an expired project entry no longer shadows a live global entry.
- `pinned` entries are injected into the system prompt prefix. `remember` (proactive=ask) records without injecting; `/memory pin` promotes. Changes take effect in the next session, not the current turn; pinned/index rendering and the recall snapshot also refresh on `/reload`, which discards the live agent at the next idle turn so the new provider state is used.
- Non-pinned entries also render a compact `<memory-index>` in the cached prefix (budget `memoryIndexBudgetChars`, default 1200, 0 disables). It lists name + subject_key + truncated description (no wall-clock-derived freshness markers); the `memory` tool reads full details on demand. The index is built from the same session-start snapshot, so later writes do not shift the prefix (an explicit `/reload` rebuilds it).
- Non-pinned entries are recalled per turn by local BM25 over ASCII words ≥2 chars plus CJK bigrams (exact-phrase bonus, newer wins ties): at most `memoryRecallLimit` entries (default 4) within a **character** budget of `min(memoryRecallMaxChars, 2 × window/10)` (floor 256 chars; 2400 chars default when the window is unknown). `memoryRecallMaxChars = 0` removes only the explicit cap — the window-derived character budget still applies, so the injected block stays finite in characters; explicit values above 100k are clamped. Pinned entries never participate in recall. Recall scores are multiplied by the entry's freshness weight (新鲜 1.0, 有效 0.9, 陈旧 0.65, 已过期 0). Expiry and freshness are evaluated at the **frozen session snapshot time** (`MemoryRecall::snapshot_at`); pinned/index filtering uses the same snapshot time through `active_entries_at` / `render_pinned_at` / `render_index_at` whenever a session snapshot exists, so wall-clock passage cannot rewrite replayed views. The non-`_at` wrappers take the wall clock and are for non-session callers/tests only. The TUI keeps this snapshot at session level and reuses it across agent rebuilds; `/new`, import, session switches and `/reload` rebuild it, and a model switch writes the new window back into the recall config. Each user message's recall block is bounded in characters by that budget; the compaction threshold counts it at **1 token/char plus a 160-token wrapper** per user message (`recall_overhead_per_user_tokens`), a strict upper bound under the history estimator (`bytes/4`), including the pure-CJK worst case.
- `expires_at` (RFC3339) removes an entry from `active`, pinned rendering and recall once past; the file stays until pruned. Volatility/expiry are set by `/memory add --expires <days> --volatile` and shown by `show`; updates preserve existing freshness unless explicitly replaced, and clear an already-expired timestamp.
- Recall is injected in `openai_compat` deterministically into **every** user message of the request body (historical ones replay byte-identically so the DeepSeek prefix cache stays valid) — never persisted into session history, never the compaction request. It reads a **session-start snapshot** of active entries, so mid-session memory writes cannot rewrite earlier prefixes; an explicit `/reload` rebuilds that snapshot. Do not move it into the session/prompt layer: that would pollute history and shift the cached prefix.
- Project memory is meant to be committed with the repo; never store secrets or transient test fixtures there.
- P3 audit: every create/update/pin/unpin/remove/prune appends a JSONL revision to `~/.rab/agent/memory/history.jsonl` (kept outside project git, rotated at 2MB). `history` is best-effort and must never fail the memory operation.
- Staleness has two layers: a derived freshness state and the age threshold. `freshness` is computed from `max(last_verified_at, updated_at)` with band `(7d, 30d)` for `volatile` and `(90d, 365d)` otherwise; `evergreen` never ages, `expires_at` is `已过期`. `/memory verify <name-or-subject>` refreshes `last_verified_at` but refuses already-expired entries (update content/`expires_at` first); `/memory add --expires <days> --volatile` and `show` expose the fields. Age-based staleness uses the same `max(last_verified_at, updated_at)` basis and `memoryStaleAfterDays` (default 90, 0 disables age-based staleness), so `verify` protects an entry from age-based pruning; `evergreen` entries are never pruned. `/memory stale` and `/memory prune` always include already-expired or freshness-stale entries. Prune records `prune` revisions. Pinned entries are skipped unless `--include-pinned`; `--dry-run` must not modify anything.
- `project` revisions are filtered to the current repo in `/memory history`; entries from other projects stay in the shared history file.

## Compaction
- Compaction is the only intentional prefix-cache reset. Do not rewrite earlier history outside a compaction.
- Compaction operates on the current root→head branch only; abandoned branches are never summarized. Context reconstruction uses the newest compaction summary plus entries at/after its `firstKeptEntryId` (older compactions are skipped), so already-summarized messages are never replayed.
- Branch-navigation summarization appends a `session/branch_summary` entry to the newly selected branch after the seek; it is replayed as a user message and its summary cost is recorded separately.
- Default `compaction.mode = "summary"` (LLM summary). `"archive"` writes the folded messages verbatim to `<session-dir>/outputs/fold-<hash>.md` and leaves a pointer in context; it falls back to a session pointer without a session file, and to summary when `--no-session` has no archive target.
- Auto (threshold) compaction runs a second fold only when the summarizable messages reclaim at least `compaction.minReductionRatio` (default 0.10) of context; manual/overflow compaction bypasses that check.
- Provider `ContextOverflow` recovery: TUI and print mode compact and resend the current user turn. Controlled by `compaction.overflowRecovery` (default `true`) and `compaction.overflowRetryLimit` (default `1`; `0` disables). With recovery disabled or exhausted, the overflow error is surfaced and the user must `/compact`. `is_context_overflow_error` must inspect `error_message`, not only message content.
- Archive pointers tell the model to read/grep the fold file. The fold preserves all text plus image counts (`[图片 N 张]`), not image bytes; the session JSONL remains the byte-level archive for attached images.

## Images and vision
- `-i/--image <path>` is repeatable and accepts comma-separated paths; without a message it seeds the TUI with attachments for the first prompt. In the TUI use `/image <path>`, `/image` (list) and `/image clear`.
- All attachments go through `util::image` (PNG/JPEG/GIF/WebP, 2000px longest side, 4.5MB base64, iterative downscale). Do not add format guessing beyond the extension list.
- Gate on the model's catalog `input` modalities: text-only models must fail fast (CLI) or refuse the attachment (TUI) instead of sending base64 to an unsupported endpoint.
- Images are `Content::Image` blocks in the user message, text first; the same message is persisted, so `-c` replay and later turns include them. Keep the provider's `image_url` data-URL serialization intact.
- Retention is enforced before sending: at most 8 images per message and 16 images in the compacted context. `util::image::check_image_budget` produces the Chinese refusal; over-budget turns must be rejected (CLI fail fast, TUI status) rather than silently dropping attachments. Tool-produced images (`read`, MCP) count toward the same 16-image context cap; the OpenAI-compatible provider re-checks the serialized context before every request (`check_context_image_budget`) and fails with an actionable `/compact` hint. Compaction releases the context budget; never rewrite earlier history to strip images outside compaction.
- `/session prune-images [--keep N] [--dry-run]` is the explicit maintenance escape hatch for file growth: it rewrites the current session atomically, keeps the newest N image blocks (default 16) **on the current branch only** (other branches are untouched), merges `[图片已清理]` into adjacent text, and rebuilds the in-memory tree at the same head. `--dry-run` only reports counts/exact serialized bytes. Do not run this automatically.

## Web tools
- `web_fetch` defaults to local fetching: manual redirects, SSRF checks, charset detection, readability (`dom_smoothie`) → Markdown (`htmd`), 50KB output cap and a 10-minute in-process cache. `web.fetchEngine = "firecrawl"` switches to the Firecrawl HTTP API for JS-heavy pages and PDFs.
- `web_search` backends are SearXNG, Brave, Tavily and Firecrawl. Select with `web.searchBackend` or auto-detect from `SEARXNG_URL` / `BRAVE_API_KEY` / `TAVILY_API_KEY` / `FIRECRAWL_API_KEY` (then `FIRECRAWL_BASE_URL`). Never add a silent HTML-scraping search fallback: with no backend, return an actionable setup error.
- Firecrawl is AGPL-3.0 and rab is EPL-2.0: only call it over HTTP, never vendor or link its source. Do not create a separate web service for this; a self-hosted Firecrawl instance is pointed to via `FIRECRAWL_BASE_URL`.
- SSRF blocks loopback/private/link-local/CGNAT/`192.0.0.0/24`/IPv6 ULA by default; `web.allowPrivateHosts = true` is the explicit opt-in. `198.18.0.0/15` stays allowed because Clash/TUN fake-IP DNS uses it.
- API keys stay in environment variables; `web` settings carry only backend selection, endpoints, timeouts and limits.

## Workspace selection
- `-C/--cd <dir>` switches the working directory at startup; it accepts any relative or absolute path and is the unambiguous form.
- Bare `rab <path>` switches when the first positional argument looks like a path (`.`, `..`, `~`, `/`, `./…`, `../…`, `~/…`, or an absolute path outside the root) and is an existing directory; only that argument is consumed, so `rab ./proj "fix it"` keeps the prompt. Plain words (`rab notes`) stay prompts, and single-component absolute paths (`/cache-stats`, `/doctor`) stay slash commands.
- A path-like argument that is not a directory fails fast; it never falls back to a prompt.
- The switch happens before settings, session-dir derivation, context-file discovery and memory scope, so all of them use the new directory. Relative `--session`, `--session-dir` and `--export` paths resolve against it.

## Session search
- `session_search` reads local JSONL transcripts in the effective session directory (default `~/.rab/sessions/<encoded-cwd>`, honoring `--session-dir`): project scope by default, `scope=all` across the session root. Caps: 300 newest files, 8 MiB per file; malformed files are skipped.
- `/history <query> [--all] [--limit N]` is the local, no-LLM equivalent; print mode supports it under the same `--json` contract.
- Matching is literal phrase first, then all whitespace tokens; results carry title/time/project/snippet and a resume hint. Same-directory hits use `rab --session <id>` (plus `--session-dir` when the directory is outside `~/.rab/sessions`); hits from another project use the absolute file path `rab --session <path>`. Do not add embeddings or a persistent index unless scanning is measured to be too slow.
- The search is read-only and must never rewrite or delete session files.

## Session persistence
- `Session::flush` writes back to the file it was opened from when that file is inside the target directory (`--session <file>`, `/import`); only new sessions or directory changes derive `<createdAt>_<id>.jsonl`. Do not reintroduce the "always derive from metadata" behaviour — it created duplicate sessions and made prune operate on a copy.
- Writes are append-only when the meta line is unchanged and entries only grow; rewind, prune, import and meta changes fall back to an atomic full rewrite (`write_session_atomic`: temp + `sync_all` + rename). Never use bare `fs::write` on a session file.
- `Session::open` backs a session whose entries fail to parse up to `<name>.corrupt-<timestamp>` (with a warning) before continuing empty; do not silently `unwrap_or_default()`.
- Failed-turn pruning appends a `session/head_anchor` metadata entry when the branch head would otherwise resolve to the wrong line: under the predecessor when it is not the last kept line (e.g. another branch follows), or at root level when the failed user itself is a branch root. Linear turns keep the predecessor as head without an extra entry. The anchor is filtered from LLM context, and because it is the last JSONL line, yoagent's head=last-line rule restores the intended branch after reload. The tree selector resolves a hidden current leaf to its nearest visible ancestor. Before appending a new anchor, old anchors on the current branch that no longer have any kept descendant are reclaimed, so repeated interleaved-branch failures do not accumulate anchors; anchors still referenced by another branch are retained, and root-level anchors are never reclaimed. The tree selector renders a root-level anchor as a visible `（空分支）` node (non-root anchors stay hidden). All trailing `session/*` entries (including `session/compaction` and `session/branch_summary`) are skipped when locating the failed turn, and any compaction attempt prunes the orphan turn first.
- `session_cmd::prune` is the single implementation for print mode and the TUI: `--dry-run` never writes or flushes, streaming turns are rejected in the TUI, and a successful prune rebuilds the chat from the session context.

## Print mode contract
- `--json` emits exactly one JSON object on stdout (text, thinking, usage, tools, stopReason, error); progress and thinking stay on stderr; failures exit non-zero.
- Local commands (`/cache-stats`, `/session`, `/memory`, `/history`) do not call the model and follow the same `--json` contract when enabled.

## Output limits
- All tool output truncation goes through `src/util/truncate.rs` (`truncate_head` for file reads, `truncate_tail` for command output, `truncate_line` for grep lines, `truncate_chars` for web pages). Never duplicate line/byte cap loops in a tool.
- Limits are 2000 lines / 50KB by default (grep lines 500 chars); whichever limit is hit first wins, and normal lines are never cut in half.

## Bash safety
- This personal fork has no sandbox, permission engine, or destructive-command guard: `bash` executes commands as given. The former `deny_destructive_command` net was removed deliberately.
- Do not reintroduce an allow/ask/deny permission layer or a command blocklist unless explicitly asked.

## Background tasks, doctor, stop gate
- `bash` accepts `background: true` and returns a task ID immediately. Background output is memory-only (last 256 KiB per task, at most 32 retained tasks), never persisted; `task_output` reads it (optional `timeout_ms`, capped at 1 hour) and `task_kill` sends SIGTERM to the process group. All background tasks are killed on TUI exit and at the end of print mode.
- `/doctor` is a local, no-LLM command (and `/doctor` in print mode) that reports TERM/COLORTERM, multiplexer/SSH, inferred keyboard protocol, clipboard routes, locale and CJK width. Add a check there instead of guessing when a terminal bug is reported.
- Lifecycle hooks: `Extension::user_prompt_hooks` runs before a user turn; returning `Some(reason)` rejects it (TUI restores the editor text, print exits non-zero with the `--json` error contract). `Extension::session_end_hooks` runs on TUI quit/new/switch and at the end of print mode with `{reason, session_id}`; the print prompt-rejection path also runs it before returning the error. Rhai exposes `add_user_prompt_hook` / `add_session_end_hook`; Rhai hooks run in-process, so a SessionEnd hook that launches an external process must be a native extension. Rhai user-prompt scripts are **fail-open** on script errors: the prompt is allowed and a warning goes to stderr (in addition to `tracing::warn!`); the TUI also drains the hook-warning queue into `status_text` so the error survives screen redraws. A hook that must block on its own failure should return `Some(reason)`. Native hook panics (tool before/after, stop gate and lifecycle hooks) are isolated per registration with `catch_unwind` and only skip that hook; while the TUI owns the terminal, the isolation also suppresses the panic hook's terminal restore and default output for that call, so the session remains usable, and reports the payload through the hook-warning queue. Rhai `print()`/`debug()` are redirected to stderr. All hook registries (tools, stop, lifecycle) are rebuilt together by `install_extension_hooks`, which startup, `/new`, session switches, `/reload` and the `/extensions` toggle use. `/reload` also discards the live agent at the next idle turn so the new system prompt, tools, hooks and frozen recall snapshot take effect together (queued steer/follow-up messages are preserved).
- Stop gate: extensions implement `Extension::stop_hooks` (Rhai: `ext.add_stop_hook(|ctx| ...)`). Returning a non-empty reason blocks the turn from ending and re-submits the reason as the next user message; at most 8 consecutive continuations per user turn. User-requested stops, provider errors and empty responses suppress the gate. Tool hooks, stop hooks and lifecycle hooks are re-registered together by `install_extension_hooks` (startup, `/new`, session switches, `/reload` and the `/extensions` toggle).
- Terminal safety: `tui::terminal::install_panic_hook()` restores kitty flags, bracketed paste, cursor and raw mode on panic; `ProcessTerminal::drop` repeats the best-effort restore.

## Development loop (Windows host + WSL)
- Build and test inside WSL Ubuntu-24.04; the target directory lives on ext4 (`/root/rab-target`) because `/mnt/d` I/O is slow.
- Canonical check command (Git Bash expands `$`, so use absolute paths and no inline variables):
  `wsl -d Ubuntu-24.04 --user root -- bash -c 'cd /mnt/d/projects/rab-deepseek && /root/.cargo/bin/cargo fmt --all && /root/.cargo/bin/cargo check --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo clippy --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo test --workspace --target-dir /root/rab-target'`
- `zsh` must be installed in the WSL distro; bash-tool tests spawn it.
- Prefer script files over long inline one-liners when a command needs quoting, pipelines, or loops.
- Offline CLI contract smoke: `cargo test --test cli_smoke_tests`. Live smoke (real API cost): `RAB_LIVE=1 RAB_BIN=/root/rab-target/debug/rab bash scripts/live-smoke.sh`.
- Network/path probe: `bash scripts/probe-large-upload.sh --sizes 65536,262144 --yes` sends real DeepSeek requests (`max_tokens=1`; without `--yes` it prints a cost estimate and exits) and reports TLS/HTTP failures such as `bad record mac`, 550 or empty replies. Use `--no-auth` for a zero-cost transport-only check. Run it before blaming rab for provider errors.

## Line endings
- The repository is LF-only: `.gitattributes` sets `* text=auto eol=lf`, which overrides Windows `core.autocrlf=true`. Never commit CRLF.
- Before a commit that touches many files, run `bash scripts/check-eol.sh`; it must print OK. `--fix` force-rewrites the index/worktree according to `.gitattributes` and refuses unless the tree is clean.
- If WSL Git reports files as modified while Windows Git is clean, the worktree was checked out as CRLF. Run the check script instead of committing the noise; do not "fix" it with `core.autocrlf` changes in one shell only.

## Updating the installed binary
- There is no self-update command. Use `bash scripts/update.sh` (release, default) or `--debug`: it requires a clean tree, fast-forwards the current branch, normalizes line endings, builds into `$HOME/rab-target`, and points `/usr/local/bin/rab` at the result.
- Build directories default to `$HOME/rab-target`; override with `RAB_TARGET_DIR` / `RAB_INSTALL_DIR` / `CARGO`. Do not use `cargo install` for this fork: it duplicates the binary under `~/.cargo/bin` and drifts from the built target.
- Development keeps using `/root/rab-target/debug/rab` directly; the update script only switches the install symlink.

## Review and handover tracking
- Review findings live only in `HANDOVER_REVIEW.md` (todo list, `[ ]` → `[x]`); decisions and contested claims live in `HANDOVER_DISPUTES.md`. Do not add one-off review reports.
- Mark an item `[x]` only after the fix is implemented and the full fmt/check/clippy/test loop passes; record the date and verification. New findings get the next sequential ID and are appended to their severity section.