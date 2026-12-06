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
- Cache diagnostics: with `RAB_LOG=debug`, every request logs `cache shape` (prefix hash, message/byte/tool counts, First/Same/Append/Return/Rewrite) and every response logs `cache usage` (hit, miss, hit ratio). A `Rewrite` warns with the first changed message index/role and size, or a tools change. Use these before/after changing prompts, recall or compaction; a healthy multi-turn session should show high hit ratios and `Append`/`Same`, not `Rewrite`.

## Memory
- Scopes: global `~/.rab/agent/memory/`, project `<repo>/.rab/memory/`. Entries are Markdown with frontmatter (`name`, `description`, `subject_key`, `pinned`, `updated_at`, optional `expires_at`, optional `volatility`).
- Conflict rule: same `subject_key` — project overrides global; same scope keeps the newest; ordering is deterministic. Expired entries are filtered before conflict resolution, so an expired project entry no longer shadows a live global entry.
- `pinned` entries are injected into the system prompt prefix. `remember` (proactive=ask) records without injecting; `/memory pin` promotes. Changes take effect in the next session, not the current one.
- Non-pinned entries also render a compact `<memory-index>` in the cached prefix (budget `memoryIndexBudgetChars`, default 1200, 0 disables). It lists name + subject_key + truncated description; the `memory` tool reads full details on demand. The index is built from the same session-start snapshot, so later writes do not shift the prefix.
- Non-pinned entries are recalled per turn by local BM25 over ASCII words ≥2 chars plus CJK bigrams (exact-phrase bonus, newer wins ties): at most `memoryRecallLimit` entries (default 4) within `min(memoryRecallMaxChars, ~10% of the context window)`. `memoryRecallMaxChars = 0` disables the cap. Pinned entries never participate in recall. `volatility = "volatile"` scores ×0.75; omitted/`stable` is full weight.
- `expires_at` (RFC3339) removes an entry from `active`, pinned rendering and recall once past; the file stays until pruned. Volatility/expiry are set by `/memory add --expires <days> --volatile` and shown by `show`; updates preserve existing freshness unless explicitly replaced, and clear an already-expired timestamp.
- Recall is injected in `openai_compat` deterministically into **every** user message of the request body (historical ones replay byte-identically so the DeepSeek prefix cache stays valid) — never persisted into session history, never the compaction request. It reads a **session-start snapshot** of active entries, so mid-session memory writes cannot rewrite earlier prefixes. Do not move it into the session/prompt layer: that would pollute history and shift the cached prefix.
- Project memory is meant to be committed with the repo; never store secrets or transient test fixtures there.
- P3 audit: every create/update/pin/unpin/remove/prune appends a JSONL revision to `~/.rab/agent/memory/history.jsonl` (kept outside project git, rotated at 2MB). `history` is best-effort and must never fail the memory operation.
- Staleness uses `updated_at` and `memoryStaleAfterDays` (default 90, 0 disables age-based staleness). `/memory stale` and `/memory prune` always include `expires_at` entries that are already past, even with `--days 0`. Prune records `prune` revisions. Pinned entries are skipped unless `--include-pinned`; `--dry-run` must not modify anything.
- `project` revisions are filtered to the current repo in `/memory history`; entries from other projects stay in the shared history file.

## Compaction
- Compaction is the only intentional prefix-cache reset. Do not rewrite earlier history outside a compaction.
- Default `compaction.mode = "summary"` (LLM summary). `"archive"` writes the folded messages verbatim to `<session-dir>/outputs/fold-<hash>.md` and leaves a pointer in context; it falls back to a session pointer without a session file, and to summary when `--no-session` has no archive target.
- Auto (threshold) compaction runs a second fold only when the summarizable messages reclaim at least `compaction.minReductionRatio` (default 0.10) of context; manual/overflow compaction bypasses that check.
- Archive pointers tell the model to read/grep the fold file; the session JSONL and the fold file are both lossless archives.

## Images and vision
- `-i/--image <path>` is repeatable and accepts comma-separated paths; without a message it seeds the TUI with attachments for the first prompt. In the TUI use `/image <path>`, `/image` (list) and `/image clear`.
- All attachments go through `util::image` (PNG/JPEG/GIF/WebP, 2000px longest side, 4.5MB base64, iterative downscale). Do not add format guessing beyond the extension list.
- Gate on the model's catalog `input` modalities: text-only models must fail fast (CLI) or refuse the attachment (TUI) instead of sending base64 to an unsupported endpoint.
- Images are `Content::Image` blocks in the user message, text first; the same message is persisted, so `-c` replay and later turns include them. Keep the provider's `image_url` data-URL serialization intact.

## Web tools
- `web_fetch` defaults to local fetching: manual redirects, SSRF checks, charset detection, readability (`dom_smoothie`) → Markdown (`htmd`), 50KB output cap and a 10-minute in-process cache. `web.fetchEngine = "firecrawl"` switches to the Firecrawl HTTP API for JS-heavy pages and PDFs.
- `web_search` backends are SearXNG, Brave, Tavily and Firecrawl. Select with `web.searchBackend` or auto-detect from `SEARXNG_URL` / `BRAVE_API_KEY` / `TAVILY_API_KEY` / `FIRECRAWL_API_KEY` (then `FIRECRAWL_BASE_URL`). Never add a silent HTML-scraping search fallback: with no backend, return an actionable setup error.
- Firecrawl is AGPL-3.0 and rab is EPL-2.0: only call it over HTTP, never vendor or link its source. Do not create a separate web service for this; a self-hosted Firecrawl instance is pointed to via `FIRECRAWL_BASE_URL`.
- SSRF blocks loopback/private/link-local/CGNAT/`192.0.0.0/24`/IPv6 ULA by default; `web.allowPrivateHosts = true` is the explicit opt-in. `198.18.0.0/15` stays allowed because Clash/TUN fake-IP DNS uses it.
- API keys stay in environment variables; `web` settings carry only backend selection, endpoints, timeouts and limits.

## Session search
- `session_search` reads local JSONL transcripts under `~/.rab/sessions`: project scope by default, `scope=all` across projects. Caps: 300 newest files, 8 MiB per file; malformed files are skipped.
- Matching is literal phrase first, then all whitespace tokens; results carry title/time/project/snippet and a `rab --session <id>` hint. Do not add embeddings or a persistent index unless scanning is measured to be too slow.
- The search is read-only and must never rewrite or delete session files.

## Print mode contract
- `--json` emits exactly one JSON object on stdout (text, thinking, usage, tools, stopReason, error); progress and thinking stay on stderr; failures exit non-zero.
- Local commands (`/cache-stats`, `/session`, `/memory`) do not call the model and follow the same `--json` contract when enabled.

## Output limits
- All tool output truncation goes through `src/util/truncate.rs` (`truncate_head` for file reads, `truncate_tail` for command output, `truncate_line` for grep lines, `truncate_chars` for web pages). Never duplicate line/byte cap loops in a tool.
- Limits are 2000 lines / 50KB by default (grep lines 500 chars); whichever limit is hit first wins, and normal lines are never cut in half.

## Development loop (Windows host + WSL)
- Build and test inside WSL Ubuntu-24.04; the target directory lives on ext4 (`/root/rab-target`) because `/mnt/d` I/O is slow.
- Canonical check command (Git Bash expands `$`, so use absolute paths and no inline variables):
  `wsl -d Ubuntu-24.04 --user root -- bash -c 'cd /mnt/d/projects/rab-deepseek && /root/.cargo/bin/cargo fmt --all && /root/.cargo/bin/cargo check --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo clippy --workspace --all-targets --target-dir /root/rab-target && /root/.cargo/bin/cargo test --workspace --target-dir /root/rab-target'`
- `zsh` must be installed in the WSL distro; bash-tool tests spawn it.
- Prefer script files over long inline one-liners when a command needs quoting, pipelines, or loops.
- Offline CLI contract smoke: `cargo test --test cli_smoke_tests`. Live smoke (real API cost): `RAB_LIVE=1 RAB_BIN=/root/rab-target/debug/rab bash scripts/live-smoke.sh`.