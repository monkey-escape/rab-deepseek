# rab-specific guidelines
- run `cargo fmt && cargo check` after every code change - both must pass clean with zero warnings
- run `cargo clippy` before submitting or finalizing — must pass clean with zero warnings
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
- Authentication is API-key only (`auth.json` `api_key` entries, currently the `deepseek` provider). Do not build, use, or test OAuth/login flows for this fork; leave the dormant OAuth code untouched.
- A non-official endpoint, if ever needed, is a later, config-only change: point `baseUrl` at the same-format OpenAI-compatible endpoint via user `models.json` (same provider id or a new one with `defaultProvider` set). No code change unless explicitly asked.
