# Respondami

> Privacy-first coding agent. One binary, no telemetry, skills-driven.

![Respondami demo](web/demo/demo.gif)

### SDD demo

Watch a full spec-driven development run — planning files and hooks —
in the [web player](https://sorcerersr.github.io/respondami/#sdd)
or [download the MP4](./web/demo/sdd_demo.mp4).



Privacy and session robustness are the main goals of Respondami. The only outbound network connection is to the configured LLM provider — no update checks, no model-database lookups, no telemetry. Sessions like this are possible:

![The context window and token usage stats of respondami with 20M input tokens](web/long_session_screenshot.png)

Especially with local LLMs — and especially when quantization is used — models tend to loop endlessly or start outputting garbage after a few compaction cycles. Respondami combines several mechanisms to make sessions more robust and reduce the damage from compaction. None of these mechanisms is new in itself; what makes Respondami special is how they are integrated into a single package tuned for local LLMs.

## What does Respondami do to make sessions robust?

### Spec-driven development mode

Respondami defaults to spec-driven development (SDD), based on the ideas of [planning-with-files](https://github.com/OthmanAdi/planning-with-files/). The implementation phase is a fork of the planning-with-files skill, extended and integrated into the SDD workflow. The key idea is using Markdown files as persistent memory. That file-based memory is also used in the design and review phases of the SDD workflow.

### Hooks

Hooks are part of the SDD workflow: they enforce updates to the planning files and inject planning context into the conversation. The original [planning-with-files](https://github.com/OthmanAdi/planning-with-files/) hooks do not work reliably with local LLMs and can even be counterproductive, because they fire too often and confuse the model. Respondami's hooks are optimized for local LLMs instead.

One hook counts reads, writes, and shell calls separately, and blocks further calls once a limit is reached until the model writes its current progress to the planning files. The block message also includes a short summary of the current task, so the model is not flooded with status information on every call. This solves two problems: the model cannot ignore or postpone updating the planning files, and the conversation history stays cleaner.

Another hook appends the full plan (plus the head of the findings file) to the compaction summary, so the model has a solid foundation to continue from after a compaction.

### Algorithm-based compaction

The default compaction mode, VCC, is inspired by [pi-vcc](https://github.com/sting8k/pi-vcc), an algorithm-based compaction mechanism. This makes compaction more deterministic than LLM-generated summaries.

### Loop Guard

Even mid-turn, a local LLM can start looping — for example, in a reasoning loop or a tool-call loop. Respondami's built-in loop guard detects this, cuts the conversation back to just before the loop started, and resends it with a hint that a loop occurred. This can automatically recover from occasional loops. It is not a fix for wrong sampling parameters on the provider side (such as `temperature` or `repeat_penalty`) — those still need to be tuned for the model.

### Subagents

Respondami has two built-in subagents: `review` and `research`. Each run gets its own isolated context, so two runs of the review subagent do not share state and can work independently. This keeps the main conversation clean, but the subagents are not a full-fledged orchestrator.

### Prefix-cache-stable history

Respondami's conversation history is prefix-cache-stable, so providers' prompt caching can be fully utilized — except when loop recovery or compaction rewrites the history.

### How this all comes together

Because the blocking hook keeps the planning files up to date, the pre-compaction hook injects state that has drifted only slightly from the real progress. That is close enough for the LLM to catch up and continue the task without relying on the rest of the conversation. The compaction summary itself then only needs to be a convenience — and because it is algorithmic, deterministic, and unit-testable rather than LLM-generated, it rarely degrades or confuses the model. Long, token-heavy sessions therefore stay usable, the loop guard with automatic recovery keeps sessions alive, and the subagents and cache-stable history keep the conversation focused on the task and the task plan.

## ⚠️ No Permission System

Respondami has **no permission gates** — tool calls execute immediately without asking for approval. The agent has full autonomy to read, write, edit files, and run shell commands. **Run it inside a sandbox** (container, VM, or bubblewrap) to protect your system.

When an agent can access all files and environment variables, and that access is gated only by a permission system, human error opens the door for mistakes: how easily can a malicious call be hidden inside a complex shell command that gets overlooked? A hardened sandbox containing only the project files — and no sensitive data — is far safer and more reliable. This can be inconvenient from time to time, but it removes much of the human-error risk. Human review should then happen on the final result, not on every intermediate step.

## Installation

### From Source

```bash
git clone https://github.com/sorcerersr/respondami.git
cd respondami
cargo build --release
```

The binary is at `target/release/respondami`.

### Prerequisites

- [Rust](https://rustup.rs/) (latest stable)
- [CMake](https://cmake.org/) (required for `aws-lc-sys`)
- A running LLM backend (e.g. [llama.cpp](https://github.com/ggerganov/llama.cpp) server)

## Quick Start

1. **Start your LLM server** (e.g. `llama-server -m model.gguf`)
2. **Run Respondami**: `./target/release/respondami`
3. **Configure**: On first run, Respondami creates `~/.config/respondami/config.json` with defaults. Edit it to point to your LLM server.
4. **Send a message**: Type in the input area and press `Enter`.

For a detailed walkthrough, see [docs/quick-start.md](./docs/quick-start.md).

## Features

### Session & robustness

- **Session management** — conversations persisted as JSONL and resumable across sessions
- **Normal and SDD modes** — spec-driven development (SDD) is the default
- **Automatic compaction** — keeps conversations within the context window; default is VCC (algorithmic, LLM-free), with LLM summarization available via `compaction.mode`
- **Loop Guard** — detects looping models and recovers from the loop
- **Prefix-cache-stable history** — outgoing requests stay byte-identical until compaction or loop recovery rewrites them
- **Subagents** — built-in `review` and `research` subagents, each run in an isolated context

### Extensibility

- **Skills** — self-contained capability packages (open standard, [agentskills.io](https://agentskills.io)), built-in or loaded from disk
- **Hooks** — native and shell-script hooks at lifecycle points to inject context, block actions, or run side effects
- **Project instructions** — `AGENTS.md` loaded into the system prompt on every turn
- **RTK integration** — rewrites shell commands before execution, replacing dangerous or inefficient commands with safer alternatives

### Providers & interface

- **Providers** — generic OpenAI-compatible endpoints (including Ollama and vLLM), plus llama.cpp, RustingStrata, and Basalt with automatic discovery of models, context-window size, and vision support
- **Image input** — images read with the `read` tool are sent to vision-capable models
- **Headless mode** — `respondami run` executes a task without the TUI and can emit JSONL events
- **Retry** — automatic retry on transient provider errors
- **Themes** — built-in themes plus custom JSON themes

## Documentation

| Document                                     | Description                               |
| -------------------------------------------- | ----------------------------------------- |
| [Quick Start](./docs/quick-start.md)         | Getting started, key bindings, status bar |
| [Configuration](./docs/configuration.md)     | All config options, directory layout      |
| [Skills](./docs/skills.md)                   | Using and creating skills                 |
| [Hooks](./docs/hooks.md)                     | Lifecycle hooks, events, examples         |
| [Logging](./docs/logging.md)                 | Log file, debug levels, SSE debug capture |
| [Security](./docs/security.md)               | Threat model, sandboxing recommendations  |
| [Troubleshooting](./docs/troubleshooting.md) | Common issues and fixes                   |

## Development

```bash
cargo build --release            # build
cargo run                        # run the TUI
cargo clippy --all-targets --all-features   # must be clean (0 errors, 0 warnings)
cargo test                                    # all tests must pass
```

## License

Copyright (c) Stefan "Sorcerer" Rabmund

This project is licensed under the MIT license ([LICENSE] or <http://opensource.org/licenses/MIT>)

[LICENSE]: ./LICENSE
