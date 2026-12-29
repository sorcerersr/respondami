# Headless `respondami run`

`respondami run` runs the agent headlessly (no TUI) against one task.
`respondami run --help` is the source of truth:

```text
Usage: respondami run [OPTIONS]

Run the agent headlessly (no TUI) against one task.

Options:
  --task <TEXT>           Task text (exactly one of --task / --task-file)
  --task-file <PATH>      Read the task from a file
  --config <PATH>         Config file (default: the user config)
  --no-config             Start from built-in defaults; write no config file
  --provider <NAME>       Provider: openai|llamacpp|rustingstrata
  --base-url <URL>        Provider base URL override
  --thinking <LEVEL>      Thinking level: none|minimal|low|medium|high|xhigh|max
  --context-window <N>    Context window for the active model (openai only)
  --mode <sdd|normal>     Work mode override (default: config mode)
  --model <NAME>          Model override
  --session <PATH>        Resume this session file, or create it here
  --wall-min <MINUTES>    Wall-clock budget (default: 30)
  --json                  Emit JSONL events on stdout
  --no-global             Embedded + project skills only
  --max-auto-answers <N>  Auto-answer cap for SDD runs (default: 24)
  -h, --help              Print this help

Exit codes: 0 completed, 1 error, 2 wall-clock timeout
```

Exit codes: `0` for a completed run, `1` for errors (config load,
autodiscovery failure, provider failure), and `2` for wall-clock
timeout after the agent task is cancelled and awaited. With `--json`,
the final `done` event carries the exit reason, resolved model, and
usage.

## Flag-only configuration

`--provider`, `--base-url`, `--thinking`, `--context-window`, and
`--no-config` configure a run without a config file:

- `--no-config` starts from the built-in defaults and never reads or
  writes a config file. It cannot be combined with `--config`.
  Without either flag, the user config is loaded as usual.
- `--provider` replaces the provider block. `--base-url` retargets
  it; on its own, it rewrites the URL of the loaded provider's
  settings.
- `--thinking` sets the thinking level; `--mode` sets the work mode.
  The default work mode is the loaded config's mode (SDD in the
  shipped defaults); `--mode normal` runs without the SDD directive.
- `--model` records a model preference. For `llamacpp` and
  `rustingstrata`, autodiscovery still resolves the loaded model
  (selecting the named one when `--model` is given) and its context
  window; for `openai`, the requested model is pinned, defaulting to
  `llama3.2`, and `--context-window` applies (default `32768`).
  `--context-window` is ignored for autodetecting providers.
- Flags override `--config` values, so a run can layer explicit
  choices over a saved file.

The API key is never a flag and never written to a config file:
`respondami run` captures it from `RESPONDAMI_API_KEY` before the
runtime starts, applies it in memory, and removes it from the
process environment so the agent's shell tools cannot see it. When
`--provider` replaces the provider block, API-key capture still
applies afterwards, so a key is never lost to the replacement.

Headless runs fire tool and skill hooks only; the
TUI-orchestrated `PreCompact`, `Stop`, `PromptSubmission`, and
`PostCompact` hooks are not run, so a `Stop` hook that would block
completion interactively has no effect here.
