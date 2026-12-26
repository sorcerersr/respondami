# Polyglot benchmark

The polyglot benchmark measures how well Respondami solves the
[polyglot-benchmark](https://github.com/Aider-AI/polyglot-benchmark)
exercises — 225 practice exercises across C++, Go, Java, JavaScript,
Python, and Rust — using each language's native test suite. It follows
Aider's scoring semantics: one prompt per exercise, up to two tries, and a
second try that resumes the same session with the test output as feedback.
The harness is `crates/polyglot-bench`; the one-command entry point is
`scripts/polyglot.sh`, which builds the container image (all six
toolchains) and the harness, then runs the harness on the host. The
harness runs the agent and the native test steps in fresh containers
that mount only the exercise copies, so the pristine bench checkout
never enters a container.

## Prerequisites

- **Podman (rootless)** — runs the agent and test containers and
  builds their image. Containers run as root and write into
  bind-mounted host directories; only a rootless setup maps those
  files back to the host user, so the harness fails fast on a
  rootful daemon. The image has a builder stage that compiles `respondami` on
  the same glibc as the final stage, so the binary runs inside the
  container regardless of the host's toolchain; the harness itself
  runs on the host. The image build needs network access (crates.io).
- **cargo** — builds `polyglot-bench` on the host, where the harness
  runs.
- **git** — used to verify the bench checkout.
- **A local model server** reachable from the host, e.g. llama.cpp or
  rustingstrata serving an OpenAI-compatible API. The default base URL is
  `http://host.containers.internal:8080`; point `--base-url` at your server
  (a `localhost`/`127.0.0.1` host is rewritten to `host.containers.internal`
  for you). Set `RESPONDAMI_API_KEY` if the server requires one; the key is
  forwarded by value into agent containers only and never written to disk.
- **The pinned bench checkout.** Clone polyglot-benchmark and check out
  exactly `7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f`:

  ```sh
  git clone https://github.com/Aider-AI/polyglot-benchmark ~/polyglot-benchmark
  git -C ~/polyglot-benchmark checkout 7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f
  ```

  The script refuses to run at any other commit (the `--dry-run`
  preview is the exception: it prints commands without checking the
  pin or tool availability). Override the default
  location with `$POLYGLOT_BENCH_DIR` or `--bench-dir`. To verify discovery
  finds all 225 exercises in the pinned checkout (ignored by default, as
  it needs the checkout on disk):

  ```sh
  POLYGLOT_BENCH_DIR=~/polyglot-benchmark cargo test -p polyglot-bench -- --ignored discovers_pinned_checkout_when_env_set
  ```

## Quick start

One exercise, one try (the smoke test):

```sh
scripts/polyglot.sh --only python/two-fer --tries 1
```

The full suite (225 exercises, two tries each, shuffled with seed 42):

```sh
scripts/polyglot.sh
```

Compare SDD (the default) against normal mode on the same seed:

```sh
scripts/polyglot.sh --mode sdd --seed 42 --run-dir /tmp/polyglot-sdd
scripts/polyglot.sh --mode normal --seed 42 --run-dir /tmp/polyglot-normal
```

If the server requires an API key, export `RESPONDAMI_API_KEY` first
(the harness forwards it into agent containers):

```sh
RESPONDAMI_API_KEY=1234 scripts/polyglot.sh --base-url http://localhost:8080
```

fish does not support the `VAR=value command` prefix form — use
`set -x` or `env` instead:

```fish
set -x RESPONDAMI_API_KEY 1234
scripts/polyglot.sh --base-url http://localhost:8080
```

If discovery still fails with a 401, check that the export is in the
same shell session as the script invocation. The harness warns when
the key is absent from its environment; the key itself is never
written to disk or printed by the harness, but it is forwarded as a
`podman run -e` entry, so it is visible in the host process list
while an agent container runs.

## Script options

`scripts/polyglot.sh --help` is the source of truth; the table below
mirrors it.

| Option | Default | Meaning |
|---|---|---|
| `--bench-dir DIR` | `$POLYGLOT_BENCH_DIR` or `~/polyglot-benchmark` | Bench checkout; must be at the pinned commit |
| `--run-dir DIR` | `~/.local/share/respondami-polyglot/<UTC timestamp>-<PID>` | Host run directory, outside the repo |
| `--context-window N` | `32768` for generated OpenAI configs only (autodetecting providers use model discovery) | Context window for generated OpenAI configs only; `llamacpp`/`rustingstrata` windows come from model discovery |
| `--provider NAME` | `llamacpp` | `openai`, `llamacpp`, or `rustingstrata` |
| `--base-url URL` | `http://host.containers.internal:8080` | Model server URL; `localhost`/`127.0.0.1` hosts are rewritten |
| `--model NAME` | autodiscovered | Model name. Autodiscovery applies to `llamacpp` and `rustingstrata`; `openai` defaults to `llama3.2` unless given |
| `--thinking LEVEL` | `high` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| `--mode MODE` | `sdd` | `sdd` or `normal` |
| `--tries N` | `2` | Attempts per exercise |
| `--wall-min N` | `30` | Per-try wall-clock limit in minutes (0 times out immediately) |
| `--languages a,b` | all | Only these languages |
| `--only lang/name` | all | Only this exercise (repeatable) |
| `--num-tests N` | all | Stop after N exercises (after the seeded shuffle) |
| `--seed N` | `42` | Shuffle seed |
| `--force` | off | Re-run exercises that already have results |
| `--dry-run` | off | Print the build/run commands and exit |
| `--image` | `respondami-polyglot:1` | Container image for agent and test runs |

Every run rebuilds the image (Podman's layer cache keeps unchanged
builds near-instant) and builds the harness in release mode on the
host, then runs the harness and generates a report on the host. The
harness's exit status is propagated when non-zero; if the harness
succeeds but the host-side report step fails, the script exits with
the report step's status.

## How a run works

- **Container isolation.** Each exercise's agent runs in a fresh
  container mounting only the work copy at `/work` and a `state/`
  directory at `/state` (session, config, prompt, feedback). Scoring
  is prepared on the host from the pristine checkout with the agent's
  files overlaid, and only the native test steps run in a container
  mounting only the score copy at `/work`. The pristine bench —
  including `.meta/example.*` reference solutions — is never mounted
  into any container. The image (`docker/polyglot/Dockerfile`)
  contains CMake, Python 3 + pytest, OpenJDK 21, Go 1.22.10
  (checksum-verified), Rust 1.100.1, Node 20 with the Jest toolchain,
  and Gradle 8.7 (checksum-verified), with dependency caches warmed
  only for the build-time warm fixtures (`docker/polyglot/warm/`:
  one Gradle, one Cargo, and one Go sample project, plus the
  `npm-install` manifest). Exercises needing other dependencies can
  still fail under the `--offline` scoring commands — that is
  expected. Agent containers reach the model server through
  `host.containers.internal`; the harness passes
  `--add-host=host.containers.internal:host-gateway` so the name
  resolves to the host. Scoring steps run with `--network none`
  and no env, so they are fully offline by construction. The Go
  step carries no `--offline` flag, so Go exercises needing
  uncached module downloads fail scoring under the network-less
  step — that is expected under offline scoring.
- **Preparation.** Each exercise is copied into a fresh work directory
  with `.meta/`, `.docs/`, and `.approaches/` stripped out and no `.git`
  created, so the agent sees only the exercise itself. JavaScript and Java
  test files are un-skipped so the full suite runs.
- **Generated configs.** The harness writes a per-exercise
  `config.json` in the run directory's `state/` directory from the
  shipped defaults (SDD, high thinking),
  applying `--provider`, `--base-url`, `--thinking`, and `--mode`. The
  API key is never written to the config — `respondami run` captures
  it from `RESPONDAMI_API_KEY` before the runtime starts, applies it
  in memory, and removes it from the process environment so the
  agent's shell tools cannot see it. `llamacpp` and `rustingstrata` configs carry no
  `models` block and autodiscover the loaded model; `openai` configs get
  a `models` entry for the requested model, or `llama3.2` when `--model`
  is omitted. Standalone `respondami run` defaults `--mode` to the loaded
  config's mode; the harness-generated configs ship SDD.
- **Trust boundary.** The agent's container sees only the work copy
  and `state/`; the pristine checkout, including reference
  solutions, is unreachable from inside it. The agent can still edit `/state/config.json` during a try, but
  the harness rewrites the generated config before every try. Scoring is prepared on the host, so agent
  edits to test files or build manifests never reach the score copy.
- **Hooks.** Headless runs fire tool and skill hooks only; the
  TUI-orchestrated `PreCompact`, `Stop`, `PromptSubmission`, and
  `PostCompact` hooks are not run, so a `Stop` hook that would block
  completion interactively has no effect here.
- **Retries.** Try 1 sends the exercise's `.docs` (`introduction`,
  `instructions`, `instructions.append`) plus an addendum naming the
  solution files. If scoring fails, try 2 resumes the same session with
  the last 30 lines of test output as feedback, Aider-style. The loop
  stops at the first pass.
- **Pristine scoring.** Tests run against a fresh copy of the exercise
  with only the agent's solution files overlaid — plus newly created
  helper files that are not build manifests or test-runner config — so
  edits to test files or manifests never affect scoring and a pass
  means the pristine suite passes against the agent's solution.
  Solution files the agent deleted are deleted from the score copy
  too, so a deletion is graded as one.
  Scoring uses each language's native command
  (`python3 -m pytest -rA -p no:cacheprovider`, `go test`,
  `cargo test` offline, `npm test`, `gradle test` offline,
  `cmake` + `make`) with a 180-second timeout
  per step.
- **Resume and `--force`.** Re-running over a run directory skips an
  exercise only when its stored `.respondami.results.json` was
  produced under the same experiment conditions — provider, mode,
  seed, `--tries`, `--wall-min`, `--base-url`, `--context-window`,
  and `--thinking`, plus the model when `--model` was given, and `--image`. A result
  recorded under different conditions is re-run. The provenance
  commits recorded in each result are *not* part of this check:
  rebuilding `respondami` or the harness with the same parameters
  reuses existing results, so pass `--force` after a fix that should
  change outcomes. When `--model` is
  unset, autodiscovery resolves the model inside `respondami run`, so
  the harness cannot verify the stored model still matches the one
  the server would load now: re-run with `--force` if the loaded model
  may have changed. `--force` always redoes every exercise. Result
  files are written atomically, so an interrupted run never leaves a
  truncated result behind.

## Run-directory layout

```text
<run-dir>/
  <language>/<name>/
    .respondami.results.json   outcome of the exercise
    work/<name>/               prepared work directory (shared across tries)
    score/<name>/              pristine copy used for scoring
    state/                     agent state, bind-mounted at /state
      session.jsonl            agent session (resumed across tries)
      config.json              generated harness config
      prompt.md                assembled task prompt for try 1
      feedback-<n>.md          test output fed to try <n>
    agent.out                  agent stdout/stderr, API key redacted
  report.md                    generated by `polyglot-bench report`
  report.json
```

## Results format

`.respondami.results.json` records the provider, resolved model, mode,
seed, the configured experiment parameters, provenance commits, and one
entry per try:

```json
{
  "exercise": "python/two-fer",
  "language": "python",
  "name": "two-fer",
  "provider": "llamacpp",
  "model": "Qwen3-32B-Q6_K_L",
  "mode": "sdd",
  "seed": 42,
  "maxTries": 2,
  "wallMin": 30,
  "base_url": "http://host.containers.internal:8080",
  "context_window": null,
  "thinking_level": "high",
  "image": "respondami-polyglot:1",
  "tries": [
    {
      "try": 1,
      "passed": true,
      "agentExit": 0,
      "timedOut": false,
      "testExit": 0,
      "testTimedOut": false,
      "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 },
      "autoAnswers": 0,
      "handoffs": 0,
      "wallSecs": 12.4
    }
  ],
  "passed": true,
  "spawnFailed": false,
  "harnessFailed": false,
  "wallSecs": 12.4,
  "commits": { "respondami": "…", "bench": "7e0611e77b54e2dea774cdc0aa00cf9f7ed6144f" }
}
```

An exercise passes when any try passes. `agentExit` is the headless
driver's exit code (`0` completed, `1` error, `2` wall-clock timeout);
`testExit` is `null` when scoring was killed or never ran.

## Report

After the host-side run, `scripts/polyglot.sh` runs the report on the host.
You can also regenerate it any time:

```sh
polyglot-bench report --run-dir <run-dir>
```

It scans the run directory for `.respondami.results.json` files (corrupt
files are warned about and skipped) and writes `report.md` and
`report.json`: overall pass rate, groups split by provider, model,
mode, seed, tries, wall limit, base URL, context window, and thinking
level (with per-language breakdowns), and a provenance header
(respondami and bench commits, seed).

## Standalone `respondami run`

The harness drives the headless front end directly; you can use it by
hand. `respondami run --help` is the source of truth:

```text
Usage: respondami run [OPTIONS]

Run the agent headlessly (no TUI) against one task.

Options:
  --task <TEXT>           Task text (exactly one of --task / --task-file)
  --task-file <PATH>      Read the task from a file
  --config <PATH>         Config file (default: the user config)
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
autodiscovery failure, provider failure), and `2` for wall-clock timeout
after the agent task is cancelled and awaited. With `--json`, the final
`done` event carries the exit reason, resolved model, and usage. The
default work mode is the loaded config's mode (SDD in the shipped
defaults and in harness-generated configs); `--mode normal` runs
without the SDD directive, which is the ablation the benchmark
compares against.
