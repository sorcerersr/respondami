# Changelog

All notable changes to this project are documented here.

## [Unreleased]

## [0.7.0] - 2027-01-02

### Highlights

- **Search tools** — new `grep`, `find`, and `ls` tools with distinct colors, targets, and outcomes
- **Session export** — export sessions to Markdown
- **Tool-card rendering** — edit results render as git-style diffs and read/write cards are syntax-highlighted by language
- **Multi-phase planning** — Phase 3 splits into one gated, independently testable phase per slice when a task has two or more slices

### Features

- Tools: `grep` accepts file or array targets and a `count` mode returning one `path: count` line per matching file
- TUI: resume dialog rendered as a fixed-column table sorted by last activity
- Planning: hook renamed `enforce_2action` → `enforce_planning_update` (rule: “2-Action Rule” → “Planning Update Rule")
- Web: SDD demo video player added, linked from the README

### Bug Fixes

- TUI: preserve indentation in tool cards
- Session: preserve history across compaction and hide behind-the-scenes re-prompts on resume
- TUI: suppress intercepted tool cards on resume
- Markdown: fix overflow table column allocation

## [0.6.0] - 2026-12-29

### Highlights

- **Basalt provider** — new provider; `/v1/models` discovery reports loaded, context-window, and vision state, and `reasoning.supported_efforts` feeds reasoning-effort clamping
- **`reasoning_effort` control** — global `thinking_level` (default `high`), Ctrl+R cycling and status-bar segment; per-provider discovery clamps the level, downgrading on rejection
- **Headless `respondami run`** — flag-only config overrides (`--provider`, `--base-url`, `--thinking`, `--context-window`, `--no-config`) applied in memory, so no `config.json` needs generating
- **Guided `agents-md` skill** — replaces the one-shot `/init` prompt with a probe-first, one-question-at-a-time interview with an approval gate

### Features

- Prompt: responses lead with the direct answer
- Web: project page redesigned around session robustness
- Benchmarking: polyglot-bench moved out to its own repository, driving `respondami run` by flags

### Bug Fixes

- Loop: previews sanitize ANSI escapes
- Headless: missing `RESPONDAMI_API_KEY` is hinted at on 401 discovery
- Planning: stop gate counts Fix sections

### Security

- Dependencies: Dependabot updates (chrono, ignore, libc, similar, tokio, tracing-appender, tracing-subscriber, unicode-segmentation, uuid, walkdir)

## [0.5.0] - 2026-12-16

### Highlights

- **Themes** — a full theme system: built-in themes with a selection dialog, user-defined themes, and persistence across restarts; theme configs use a 35-field semantic role format (e.g. `header_bg`, not raw color names)
- **RustingStrata provider** — new provider with autodetection, including detection of vision support

### Features

- Agent: over-budget thinking is cut off mid-stream instead of running past the budget
- Loop detection: thinking-similarity threshold is now configurable
- SDD: the design template is embedded into the refine skill

## [0.4.0] - 2026-12-13

### Highlights

- **SDD mode** — a first-class spec-driven-development work mode: refine → plan → implement → review, with the plan persisted under `.respondami/planning/`
- **Subagents** — a new `agent` tool delegates focused work to isolated subagents with two built-ins (review, research); live subagent cards, status-bar state, and tokens counted in cumulative usage
- **Self-healing agent** — detection and recovery from thinking-spiral, text-echo, and degenerate tool-call loops, plus retry on transient provider 400s
- **Hardening sweep** — a full review-remediation pass (66 findings): tool limits, atomic writes, terminal-restore guarantees, hook robustness

### Features

- Agent: subagent tool with review/research built-ins; in-place context compaction and loop recovery for subagents; subagents receive skills list and AGENTS.md
- Agent: loop detection + recovery (thinking spiral, text echo, degenerate tool calls); transient-400 retry
- Session: resumed sessions are faithful to how they were left; subagent entries excluded from main compaction
- TUI: subagent cards + status-bar state; auto-compact status bar on overflow; read line ranges; skill names color-coded by source; per-message height caching (perf)
- Image: BMP input accepted, re-encoded to PNG

### Bug Fixes

- TUI: prompt visibility, block cursor placement, empty text blocks, unified height computation
- Tools: bash output cap, process-group kill on timeout, hardened read limits, atomic writes
- Provider: SSE error robustness; ratatui-md height/rendering corrections
- Misc: terminal restored on every exit path; hooks hardened against misbehaving scripts; key-handler shortcuts gated while busy

## [0.3.0] - 2026-11-01

### Features

- Provider: multi-model support with a `/model` picker — per-model `context_window`/`vision`, legacy single-model configs auto-migrate on load
- Provider: llamacpp model autodetection — loaded/vision state from `/v1/models` resolves the active model at runtime; the old LlamaCpp provider is renamed to the generic OpenAI-compatible one, legacy `type: llamacpp` configs migrate on load; the spurious startup "LLM endpoint unreachable" error is gone (model fetch is the reachability check)
- TUI: model select is now a 3-column table (Loaded/Name/Vision); status bar adds a space between the model icon and name; Esc on the picker no longer posts a system message
- Provider: new `strip_images_after_view` option swaps an image for a removal note in live context and session file after the model has seen it, protecting prefix-cache hits on vLLM

### Bug Fixes

- Hooks: skill hooks now survive compaction and no longer double-fire on re-activation
- TUI: the ↑ token counter now restores from max prompt on resume instead of the raw sum, so it stays stable across close/reopen
- TUI: the statistics dialog now leads with cache-aware numbers; the raw sum is a dimmed secondary reference

### Security

- uuid 1.28.0 → 1.29.0
- ignore 0.4.33 → 0.4.34
- similar 3.2.0 → 3.2.1
- unicode-width 0.2.2 → 0.2.3
- rustls 0.23.45 → 0.23.46

## [0.2.1] - 2026-10-25

### Security

- base64 0.22.1 → 0.23.1
- libc 0.2.186 → 0.2.191
- tokio 1.53.3 → 1.54.1
- pulldown-cmark 0.13.4 → 0.13.5
- unicode-normalization 0.1.25 → 0.1.26

## [0.2.0] - 2026-10-25

### Features

- New VCC compaction strategy: deterministic, LLM-free context compaction, now the default (session)
- Skills can now declare lifecycle hooks in frontmatter, with tool matching and model-context injection (hooks)
- New PostCompact hook event with compaction metadata (hooks)

### Bug Fixes

- Agent: a provider task that panics mid-stream now reports a clear stream error instead of a silently truncated response
- Agent: `activate_skill` with an empty name no longer pollutes the active-skills list
- Hooks: PostToolUse hook instructions now reach the model as a separate message and survive session resume
- Hooks: directory hooks are spawned without a shell
- Provider: multibyte UTF-8 characters split across stream chunk boundaries are no longer corrupted
- Provider: reasoning-only turns are kept and replayed as reasoning
- Provider: interleaved thinking phases now render as separate thinking blocks
- Provider: non-streaming completions with an empty response return a clear error
- Session: compacting the whole session no longer drops the first turn
- Session: compaction no longer leaves an orphaned tool result at the start of the kept context
- Session: session file rewrites are now atomic (crash-safe)
- TUI: cancelled read/write/edit tool cards now consistently show the cancelled marker
- TUI: session load failures are surfaced as a system message
- TUI: the welcome screen no longer writes out of bounds on narrow terminals
- TUI: thinking token display uses calibrated estimates
- TUI: hook instructions resume as hook boxes on session load
- Markdown: task lists render correctly and no longer absorb trailing paragraphs
- Markdown: block heights are measured by display width
- Image: animated GIF frame detection no longer miscounts frames
- Tools: the edit tool re-resolves the base file when the file changed
- Tools: the read tool guards against out-of-range offsets
- Other: an empty root AGENTS.md now falls through to `.respondami/AGENTS.md`
- Other: the project statistics dialog distinguishes empty from read errors

## [0.1.0] - 2026-10-21

- Initial release.
