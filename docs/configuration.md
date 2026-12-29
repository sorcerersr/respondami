# Configuration

Respondami stores its configuration as a JSON file at:

```
$XDG_CONFIG_HOME/respondami/config.json
```

If `$XDG_CONFIG_HOME` is not set, this defaults to `~/.config/respondami/config.json`.

The file is created automatically with default values on first launch. Existing config files are upgraded in place when new sections are added.

## Full Example

```json
{
  "provider": {
    "type": "openai",
    "url": "http://localhost:8080",
    "api_key": "",
    "active_model": "llama3.2",
    "models": [
      {
        "name": "llama3.2",
        "context_window": 32768,
        "vision": true
      }
    ],
    "strip_images_after_view": false
  },
  "thinking_level": "high",
  "compaction": {
    "enabled": true,
    "mode": "vcc",
    "reserve_tokens": 16384,
    "keep_recent_tokens": 16384,
    "vcc": {
      "smart_keep_tail": true,
      "brief_budget_tokens": 1100
    }
  },
  "ui": {
    "thinking_display": "collapsed",
    "thinking_max_lines": 5,
    "tool_output_expanded": true,
    "hook_display": "minimal",
    "theme": "default"
  },
  "rtk": {
    "enabled": true
  },
  "retry": {
    "enabled": true,
    "max_retries": 3,
    "base_delay_ms": 2000
  },
  "loop_detection": {
    "enabled": true,
    "window": 20,
    "threshold": 8,
    "thinking_window": 10,
    "thinking_threshold": 3,
    "thinking_similarity": 0.95,
    "max_recoveries": 3,
    "reset_after_calls": 50
  }
}
```

## Provider

Settings for connecting to the LLM backend. Four provider types are supported:

- `"openai"` — generic OpenAI-compatible endpoint (llama.cpp, Ollama, vLLM, OpenAI). You configure the model list explicitly; the active model is remembered in the config.
- `"llamacpp"` — a llama.cpp server/router that reports per-model state on `/v1/models`. Models, the active model, context window, and vision are autodetected at runtime, so the config carries no model block. The active model resolves to the server's loaded model at startup.
- `"rustingstrata"` — a [RustingStrata](https://github.com/rustingstrata) inference server. Like `llamacpp`, models, the active model, context window, and vision are autodetected at runtime (no model block), with one addition: per-model vision support is read from RustingStrata's admin-only `/api/models` endpoint when available (see the key note below). The active model resolves to the server's loaded model at startup.
- `"basalt"` — a [Basalt](https://github.com/jesdga95/basalt) inference server (including the Basalt-Ampere fork). Like `llamacpp`, models, the active model, context window, and vision are autodetected at runtime from `/v1/models` (no model block, no `vision` setting), and `reasoning_effort` is clamped against the model's `reasoning.supported_efforts`. The active model resolves to the server's loaded model at startup.

Legacy configs using `"llamacpp"`, `"rustingstrata"`, or `"basalt"` with a model block (or no `type`) are auto-migrated to `"openai"` on load and re-saved with the new type.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `type` | string | `"openai"` | Provider type. One of `"openai"`, `"llamacpp"`, `"rustingstrata"`, or `"basalt"`. |
| `url` | string | `"http://localhost:8080"` | Base URL of the provider server. Must start with `http://` or `https://`. |
| `api_key` | string | `""` | API key for authentication (if required by the server). |
| `vision` | boolean | `false` | `rustingstrata` only. Fallback vision support for models whose support cannot be auto-detected (customer key or unreachable `/api/models`). Ignored by the other types. |
| `active_model` | string | first model | `openai` only. The active model name; updated by the `/model` picker and persisted. `llamacpp`/`rustingstrata`/`basalt` omit this (resolved at startup). |
| `models` | array | one default model | `openai` only. Per-model config, keyed by `name`. Each entry: `name` (string), `context_window` (integer, > 0), `vision` (boolean, default `true`). `llamacpp`/`rustingstrata`/`basalt` omit this (autodetected). |
| `strip_images_after_view` | boolean | `false` | Workaround for some server/provider environments where images in the conversation interfere with prompt caching. When enabled, an image is removed from the context after the model has seen it (a text note is left in its place, and the file can be re-read). |

`thinking_level` (top level) sets the reasoning effort sent as `reasoning_effort` on streaming requests: `none`, `minimal`, `low`, `medium`, `high` (default), `xhigh`, or `max`. Cycle it with `Ctrl+R`; the current level shows in the status bar as `think: <level>`. The level is clamped down to what the loaded model supports (discovered via llama.cpp `/props` or RustingStrata/Basalt `/v1/models`; generic `openai` endpoints send the configured level and step down on rejection). If every supported level is above the configured one, the lowest supported level is sent instead. Compaction requests always use the server default.

For `llamacpp`, `rustingstrata`, and `basalt`, the status bar and `/model` picker show each model's loaded state (`●` loaded / `○` not loaded) and vision support (`◉`), both read from the server. The `read` tool's vision gate follows the autodetected `vision` flag for the active model.

**RustingStrata keys:** RustingStrata exposes per-model vision and loaded state on two endpoints with different access levels. `/v1/models` (the model list and context windows) works with any valid key — or no key on an open server. `/api/models` (per-model vision and loaded state) is **admin-only**: a customer key gets `403`, and respondami then degrades gracefully — it shows only the models the server lists for that key (loaded ones), marks them loaded, and falls back to the configured `vision` value. Use an admin key to get full vision auto-detection and the complete offered-model list.

## Compaction

Controls automatic conversation history compaction to stay within the context window.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | boolean | `true` | Whether automatic compaction is enabled. |
| `mode` | string | `"vcc"` | Compaction strategy. One of: |
| | | | - `"vcc"` — Algorithmic, LLM-free "vector context checkpoint". Deterministic and instant: extracts a structured summary (session goal, file activity, commits, outstanding context, user preferences) plus a ranked transcript brief. No tokens spent on the compaction itself. |
| | | | - `"llm"` — LLM-based summarization. Sends the conversation to the model and uses its summary. Higher quality for nuanced context, but costs tokens and a model call. |
| `reserve_tokens` | integer | `16384` | Number of tokens to reserve for the next response. Compaction triggers when remaining tokens drop below this value. |
| `keep_recent_tokens` | integer | `16384` | Number of recent tokens to preserve during compaction. Older messages are summarized. |
| `vcc.smart_keep_tail` | boolean | `true` | VCC only. When the default 1-turn kept tail is small (≤ 5000 tokens), grow it to the largest number of recent user turns whose tail stays ≤ 25000 tokens, so short turns don't trigger over-aggressive compaction. |
| `vcc.brief_budget_tokens` | integer | `1100` | VCC only. Token floor for the ranked transcript brief. The actual budget scales with the number of conversation blocks between this floor and a fixed 2000-token ceiling. |

Active skills survive compaction in both modes: their full instructions are re-read from disk and appended to the summary, so the model keeps following them after the `activate_skill` messages are cut.

## UI

Display and interaction settings.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `thinking_display` | string | `"collapsed"` | How thinking/reasoning blocks are displayed. One of: |
| | | | - `"hidden"` — Shows only `Thinking...`. Keyboard shortcuts have no effect. |
| | | | - `"collapsed"` — Shows `Thinking... ▼`. Press `Ctrl+O` or `Ctrl+/` to expand. |
| | | | - `"expanded"` — Shows header + recent thinking lines. Press `Ctrl+O` or `Ctrl+/` to collapse. |
| `thinking_max_lines` | integer | `5` | Maximum number of thinking lines visible in `expanded` mode. Shows the most recent lines; older lines grow upward out of view. Only applies when `thinking_display` is `"expanded"`. |
| `tool_output_expanded` | boolean | `true` | Default expanded state for tool call output. When `false`, tool calls show a tail view (last N lines). When `true`, tool calls show full output. Toggle with `Ctrl+T`. |
| `hook_display` | string | `"minimal"` | Display mode for hook messages. One of: |
| | | | - `"minimal"` — Shows only hook status (success/blocked). |
| | | | - `"full"` — Shows hook output and timing details. |
| `file_always_visible` | string[] | `["docs/plans/", "docs/reviews/", "*.png", "*.jpg", "*.jpeg", "*.gif", "*.webp", "*.jsonl"]` | Gitignore-style patterns that stay visible in the `@` file autocomplete even when gitignored or excluded by binary-file detection. The 1 MB size cap and hard-excluded directories still apply. The config file value replaces the default; `[]` disables. |
| `theme` | string | `"default"` | Display name of the active color theme (a built-in or a user theme from `~/.config/respondami/themes/`). When absent or unresolvable, the `default` theme is used. Set it from the `themes` command palette entry or edit it here. See [Themes](themes.md). |

## RTK

Controls RTK command rewrite integration. RTK rewrites shell commands before execution, replacing dangerous or inefficient commands with safer alternatives.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | boolean | `true` | Whether RTK rewrite is enabled. RTK must be installed (v0.23.0+) and on `$PATH` for this to take effect. |

## Retry

Controls automatic retry on transient provider errors (empty responses, network failures).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | boolean | `true` | Whether automatic retry is enabled. |
| `max_retries` | integer | `3` | Maximum number of retry attempts before giving up. |
| `base_delay_ms` | integer | `2000` | Base delay between retries in milliseconds. Uses exponential backoff (delay doubles each attempt). |
| `max_thinking_tokens` | integer | `30000` | Token budget for a thinking-only response (no text, no tool calls). If the model's thinking exceeds this estimate, the response is dropped and retried like an empty response. Set to `0` to disable the guard. |

## Loop Detection

Detects degenerate tool-call loops — the model repeatedly issuing the *same* tool call (identical tool + arguments) without making progress — and automatically recovers by surgically cutting the looped history and re-orienting the model. This is the guard against the failure mode where a model gets stuck re-running the same command (e.g. the same `grep`) for dozens of minutes and tokens.

Detection uses a sliding window of recent tool calls. A call is keyed by its tool name plus a canonical (key-sorted) form of its arguments, so argument order does not matter. When the same key appears at least `threshold` times within the last `window` calls, a loop is declared. Interleaved housekeeping calls (e.g. a periodic `edit` to a progress file) do not mask the loop, because the window counts occurrences rather than requiring a consecutive run.

On detection, the recovery is a **surgical cut**: the session is truncated at the *first* occurrence of the looped call (floored at the last user message, so user messages are never deleted), a `loop-recovery` marker is recorded, and the agent is restarted with a re-orienting prompt that names the repeated call and steers the model to take a *different* action. The pre-loop work and the user's instruction are preserved. The recovery budget (`max_recoveries`) is spent per user turn; after `reset_after_calls` loop-free tool calls the counter decays so a later, distinct loop gets a fresh budget in long sessions. When the budget is exhausted the agent stops and asks for manual intervention (the Stop hook does not fire for this stop).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | boolean | `true` | Whether loop detection is enabled. When `false`, the detector is never consulted. |
| `window` | integer | `20` | Sliding window size (in tool calls) over which frequency is measured. |
| `threshold` | integer | `8` | Number of occurrences of the same call within the window that declares a loop. |
| `thinking_window` | integer | `10` | Sliding window size (in thinking blocks) for the thinking-spiral detector. |
| `thinking_threshold` | integer | `3` | Number of near-identical thinking blocks within the thinking window that declares a spiral. |
| `thinking_similarity` | number | `0.95` | Token-set Jaccard similarity at/above which two thinking blocks count as "the same thought". Must be in `(0.0, 1.0]`; values outside that range (including NaN) are rejected at config load. Lower values catch drifting loops earlier but risk false positives on legitimate iterative reasoning. |
| `max_recoveries` | integer | `3` | Maximum automatic recoveries per user turn before stopping for manual intervention. |
| `reset_after_calls` | integer | `50` | Number of loop-free tool calls after which the recovery counter decays to zero (a later, distinct loop gets a fresh budget). |

## Directory Layout

### Skills

Skills are auto-discovered from these locations (no config option). See [skills.md](./skills.md) for details.

| Scope | Path |
|-------|------|
| Global | `~/.config/respondami/skills/<name>/SKILL.md` |
| Project | `.respondami/skills/<name>/SKILL.md` |

Project-level skills override global skills on name collision.

### Hooks

Hooks are loaded from these locations (no config option). See [hooks.md](./hooks.md) for details.

| Scope | Path |
|-------|------|
| Skill frontmatter | `hooks:` block in `SKILL.md` YAML frontmatter |
| Global | `~/.config/respondami/hooks/<event>/<script>.sh` |
| Project | `.respondami/hooks/<event>/<script>.sh` |

Event directories: `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop`.

### AGENTS.md

Project-specific instructions loaded from:

1. `<project-root>/AGENTS.md` — project root (highest priority)
2. `<project-root>/.respondami/AGENTS.md` — hidden project directory (fallback)

Content is appended to the system prompt on every turn.
