# AGENTS.md

## Commands

All from the repo root.

- Dev: `cargo run`
- Build: `cargo build` (release: `cargo build --release`)
- Test, all: `cargo test --workspace`
- Test, doc: `cargo test --workspace --doc`
- Test, one: `cargo test --workspace <test-name>`
- Lint: `cargo clippy --all-targets --all-features` (must be 0 warnings)
- Format: `cargo fmt --all` (verify: `cargo fmt --all --check`)
- Hooks, once per clone: `./scripts/install-hooks.sh`

Run fmt, lint, and the tests for files you touched before calling a task done.

## Stack

Rust (edition 2024), Cargo workspace: `respondami` + `crates/ratatui-widgets` + `crates/ratatui-md`. ratatui 0.30, crossterm 0.29, tokio 1, tachyonfx 0.25, mimalloc. No other package manager.

## Code style (only what the linter does not enforce)

- No inline `#[cfg(test)]` modules: tests live in sibling `*_tests.rs` files, declared with `#[cfg(test)] mod xxx_tests;` in the immediate parent `mod.rs` (or `src/lib.rs` for top-level).
- No executable doctests: doc examples are prose only, assertions live in sibling `*_tests.rs` files.
- Mark items needed by tests `pub(crate)`; never use `#[cfg(test)]` re-exports.

## Architecture constraints

- New provider: implement `ProviderTrait` and wire it into `Provider::from_settings()` (`src/provider/mod.rs`).
- New tool: implement `ToolHandler` and register it in `ToolRegistry` (`src/tools/mod.rs`).
- Compaction: implement `CompactionStrategy`; selection is by `config.compaction.mode` (`vcc` default, `llm`).

## Boundaries

- Never `git add -f` a `.gitignore`d path (`docs/reviews/`, `docs/plans/`, `.respondami/`, `*.jsonl`) — they are local artifacts by design. If one is already tracked, untrack with `git rm --cached` instead of committing changes to it.
- `.respondami/` is auto-created at startup; never overwrite an existing `.respondami/.gitignore`.

## Git

- Conventional Commits (`feat(...)`, `fix(...)`, `refactor(...)`, `docs(...)`, `chore: ...`).
- Agents never open pull requests.

## Pointers

- `README.md` — project overview and installation.
- `CHANGELOG.md` — release history.
- `todo.md` — deferred work (e.g. real `cached_tokens` from providers).

## Known pitfalls

- **Cache-stable history:** outgoing request prefixes must stay byte-identical and append-only, or vLLM prefix caching misses. Tool-call assistant messages use one canonical shape for both session save and live context (`canonical_turn_blocks`, `src/agent/mod.rs`); `HistoryGuard` only warns on drift, never blocks. Reset the guard baseline after legitimate rewrites: new session, resume, compaction.
- **PostToolUse hooks:** hook blocks are persisted as a `user` message and pushed to live context with the same string. Streaming blocks pass through `finalize_tool_calls` first — empty id/name placeholders and unparseable `arguments` JSON are dropped before anything is persisted or resent.
- **Scroll model:** `scroll_offset = 0` is the *top*; `scroll_to_bottom()` sets `get_max_offset()`. `pinned_scroll` blocks auto-scroll until the user scrolls within 3 rows of the bottom.
- **Drain before finalizing:** `Done` may arrive while `Token`/`Reasoning`/`Usage` events are still buffered in the channel — always call `app.drain_pending_events(&mut rx)` first.
- **JSONL alternation:** save `SaveAssistantMessage` + `SaveToolResult` per tool call (first call gets full content blocks, later calls only their tool call) or the rebuilt context gets consecutive `tool→tool` messages.
- **Tool cancellation:** `CancelGuard` per tool call; `cancelled = has_error && tool_cancel.is_cancelled()`. Bash kills the whole process group (`setpgid(0, 0)` in `pre_exec`). `cancelled` is not persisted.
- **Skill hooks:** fire only while the skill is active; registration is idempotent (remove-then-add) and re-derived from skill files on resume. Bad `ToolMatcher` regex → `Never`. Hook stdout is not injected into model context, except `PreCompact` (via `pending_precompact_context`); a blocked hook (exit 2) blocks with its stderr as the reason.
- **Images:** only via the `read` tool (`process_image_bytes`, `src/image.rs`); base64 is frozen at ingestion and stored inline in the JSONL. OpenAI tool results with images get a wire-only synthetic `Message::User` (never persisted). The `provider.vision` gate (per-model, default `true`) is applied in the agent loop via `apply_vision_gate`, not in the tool.
- **Compaction:** VCC (default) is deterministic and LLM-free; the LLM path uses the `len/4` heuristic, not the calibrated `TokenEstimator`. Active skills are re-injected into the summary in both modes. `apply_compaction` clears `usage` from kept assistant messages (subagent-tagged excepted) to avoid double compaction.
- **Token usage:** max+delta within a request, so the live counter converges to the session's max `prompt_tokens`, not the raw sum. Resume restores `cumulative_usage` (max prompt, sum completions). Use `SessionState::reset_for_new_session()` at session boundaries — the turn-level `reset_request_usage()` preserves `input_tokens` and leaks stale percentages into a fresh session.
- **Test session pollution:** `App::new` points the session store at `cwd/.respondami/sessions`. Any test reaching `create_session` must re-point `app.session.session_store` at a `tempfile` dir, or header-only sessions pollute the real `/resume` list.
