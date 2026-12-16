# Respondami

> Privacy-first coding agent. One binary, no telemetry, skills-driven.

Changelog: [CHANGELOG.md](CHANGELOG.md)

Built with [Ratatui] and [Crossterm].

[Ratatui]: https://ratatui.rs
[Crossterm]: https://crossterm.rs

![Respondami demo](web/demo/demo.gif)

## Motivation / Goals

Why another coding agent? Privacy concern where the starting point for me. Even many open source coding agents are having telemetry, update checks, queries to a model database or other remote connections besides the configured llm provider integrated. As someone who almost exclusivly uses a local llm for privacy reasons this is something i do not like. Eventually I started developing Respondami as a coding agent with no other remote connections beside the configured LLM and of course with local LLM engines as a first class provider (currently [llama.cpp](https://github.com/ggml-org/llama.cpp) and [RustingStrata](https://github.com/RustingStudio/RustingStrata)).
So some goals are related to make work with local LLMs reliable. The SDD mode uses markdown files for planning files that are regularily updated by the LLM so after a compaction the llm can recover state from those files. Hooks help to enforce the update of those files and also automatically inject the planning files in the conversation on compaction. A looping guard mechanism detects a looping LLM and performs a recovery. A review subagent performs code review independent from the main conversation and catches bugs and helps to improve code quality. Even with a context window size of 156k i regularily have sessions with 1M to 5M tokenusage with the help of those mechanisms and the optimization towards local LLMs.

## ⚠️ No Permission System

Respondami has **no permission gates** — tool calls execute immediately without asking for approval. The agent has full autonomy to read, write, edit files, and run shell commands. **Run it inside a sandbox** (container, VM, or bubblewrap) to protect your system.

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

- **Session management** — persist conversations as JSONL, resume across sessions
- **Two modes normal and SDD** — with the Spec Driven Development mode as the default
- **Loop Guard** — detect looping LLM and recover fom the loop
- **Automatic compaction** — keeps conversations within the context window. Default is VCC (algorithmic, LLM-free, instant); LLM summarization is available via `compaction.mode`
- **Skills** — self-contained capability packages (open standard, [agentskills.io](https://agentskills.io))
- **Hooks** — shell scripts at lifecycle points to inject context, block actions, or run side effects
- **RTK integration** — automatic command rewriting for safer shell execution
- **Project instructions** — `AGENTS.md` loaded into the system prompt on every turn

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
