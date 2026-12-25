//! Respondami — A privacy-first coding agent. One binary, no telemetry, skills-driven.

use mimalloc::MiMalloc;
use respondami::run;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> anyhow::Result<()> {
    // Headless runs never touch the TUI: dispatch on the first argument
    // before any terminal setup.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("run") {
        // Capture (and scrub) the API key before building the tokio
        // runtime: `std::env::remove_var` is unsafe once other
        // threads exist, and the agent's shell tools must not
        // inherit the key.
        // SAFETY: this is the only thread that exists; no tokio
        // runtime or other thread has started yet.
        unsafe { respondami::headless::capture_api_key_env() };
        let code = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(respondami::headless::run_headless(&args[1..]));
        std::process::exit(code);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}
