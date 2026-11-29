//! Hook execution with environment variables, timeout, and output capture.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::tools::truncate_to_bytes;

use super::Hook;

/// Maximum output size before falling back to a temp file.
pub(crate) const MAX_OUTPUT_BYTES: usize = 10_000;

/// Default timeout for hook execution (30 seconds, matching Claude).
const HOOK_TIMEOUT_SECS: u64 = 30;

/// Context passed to a hook script as environment variables.
#[derive(Debug, Clone)]
pub struct HookContext {
    /// The hook event that triggered this execution.
    pub event: super::HookEvent,
    /// The hook name (script filename).
    pub hook_name: String,
    /// Current working directory.
    pub cwd: PathBuf,
    /// Tool name (`PreToolUse`, `PostToolUse` only).
    pub tool_name: Option<String>,
    /// Tool input as JSON (`PreToolUse`, `PostToolUse` only).
    pub tool_input: Option<serde_json::Value>,
    /// Tool result as JSON (`PostToolUse` only).
    pub tool_result: Option<serde_json::Value>,
    /// User's prompt text (`UserPromptSubmit` only).
    pub prompt: Option<String>,
    /// Compaction trigger, `"manual"` or `"auto"` (`PostCompact` only).
    pub compact_trigger: Option<String>,
    /// Number of messages removed by the compaction (`PostCompact` only).
    pub compact_messages_removed: Option<u32>,
}

/// Result of executing a hook.
#[derive(Debug, Clone)]
pub struct HookResult {
    /// Exit code from the hook script.
    pub exit_code: i32,
    /// Standard output (capped at `MAX_OUTPUT_BYTES`).
    pub stdout: String,
    /// Standard error (capped at `MAX_OUTPUT_BYTES`).
    pub stderr: String,
}

impl HookResult {
    /// Returns `true` if the hook was successful (exit 0).
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Returns `true` if the hook blocked the action (exit 2).
    #[must_use]
    pub fn blocked(&self) -> bool {
        self.exit_code == 2
    }
}

/// Execute a hook with the given context.
///
/// `Command` hooks set environment variables from `HookContext`, spawn the
/// shell command, capture stdout/stderr, and return a `HookResult`.
///
/// `Native` hooks dispatch to an in-process function (no shell). In this
/// phase they are no-ops (exit 0, empty output); the real dispatch into the
/// planning module lands with the planning module.
///
/// If the hook script is not found, returns a `HookResult` with exit code 1
/// and a descriptive error in stderr.
pub async fn execute_hook(hook: &Hook, context: &HookContext) -> HookResult {
    // Native hooks dispatch in-process (no shell), into the planning module (or the
    // generic EmitFile). A panic in a native fn is caught and treated as fail-open
    // (allow) so a native hook never crashes the agent loop.
    if hook.kind == super::HookKind::Native {
        let outcome = std::panic::catch_unwind(|| dispatch_native(hook, context));
        let outcome = if let Ok(o) = outcome { o } else {
            tracing::warn!("Native hook '{}' panicked - treating as allow", hook.name);
            crate::planning::HookOutcome::Allow
        };
        return HookResult {
            exit_code: outcome.exit_code(),
            stdout: outcome.stdout().to_string(),
            stderr: outcome.stderr().to_string(),
        };
    }

    // Build environment variables
    let mut env_vars = HashMap::new();
    env_vars.insert("HOOK_EVENT".to_string(), hook.event.to_string());
    env_vars.insert("HOOK_NAME".to_string(), hook.name.clone());
    env_vars.insert("CWD".to_string(), context.cwd.to_string_lossy().to_string());

    if let Some(tool_name) = &context.tool_name {
        env_vars.insert("TOOL_NAME".to_string(), tool_name.clone());
    }
    if let Some(tool_input) = &context.tool_input {
        env_vars.insert("TOOL_INPUT".to_string(), tool_input.to_string());
    }
    if let Some(tool_result) = &context.tool_result {
        env_vars.insert("TOOL_RESULT".to_string(), tool_result.to_string());
    }
    if let Some(prompt) = &context.prompt {
        env_vars.insert("PROMPT".to_string(), prompt.clone());
    }
    if let Some(compact_trigger) = &context.compact_trigger {
        env_vars.insert("COMPACT_TRIGGER".to_string(), compact_trigger.clone());
    }
    if let Some(compact_messages_removed) = &context.compact_messages_removed {
        env_vars.insert(
            "COMPACT_MESSAGES_REMOVED".to_string(),
            compact_messages_removed.to_string(),
        );
    }
    if let Some(skill_name) = &hook.skill_name {
        env_vars.insert("SKILL_NAME".to_string(), skill_name.clone());
    }
    if let Some(skill_dir) = &hook.skill_dir {
        env_vars.insert(
            "SKILL_DIR".to_string(),
            skill_dir.to_string_lossy().to_string(),
        );
    }

    // Spawn the hook. Directory hooks carry a `script` path: spawn it
    // directly as `bash <script>` (no `-c`), so paths with spaces or quotes
    // survive as a single argument. Everything else runs via `bash -c`.
    let mut cmd = if let Some(script) = &hook.script {
        let mut cmd = Command::new("bash");
        cmd.arg(script);
        cmd
    } else {
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(&hook.command);
        cmd
    };
    cmd.kill_on_drop(true)
        .current_dir(&context.cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Set environment variables
    for (key, value) in env_vars {
        cmd.env(key, value);
    }

    // Execute with timeout
    // `kill_on_drop(true)` ensures the child is killed if the timeout fires —
    // `wait_with_output()` takes ownership of `self`, so on timeout the future
    // is dropped and the child is reaped automatically.
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Failed to spawn hook: {e}"),
            };
        }
    };

    let output = tokio::time::timeout(
        Duration::from_secs(HOOK_TIMEOUT_SECS),
        child.wait_with_output(),
    )
    .await;

    let output = match output {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => {
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("Hook execution error: {e}"),
            };
        }
        Err(_) => {
            // Timeout — child is killed by kill_on_drop when the future is dropped.
            return HookResult {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!(
                    "Hook '{}' timed out after {} seconds",
                    hook.name, HOOK_TIMEOUT_SECS
                ),
            };
        }
    };

    // Process output with size cap
    let stdout = process_output(&output.stdout);
    let stderr = process_output(&output.stderr);

    HookResult {
        exit_code: output.status.code().unwrap_or(-1),
        stdout,
        stderr,
    }
}

/// Process raw output bytes, capping at `MAX_OUTPUT_BYTES` with a
/// truncation note when the cap is hit.
pub(crate) fn process_output(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw).to_string();
    if text.len() <= MAX_OUTPUT_BYTES {
        text
    } else {
        // Truncate and add a note
        let truncated = truncate_to_bytes(&text, MAX_OUTPUT_BYTES);
        format!(
            "{}\n\n[Output truncated: {} characters total]",
            truncated,
            text.len()
        )
    }
}

/// Dispatch a native hook to its in-process function.
///
/// `EmitFile` is generic (re-emits a file, marker-wrapped); the remaining
/// variants are planning-specific and dispatch into the planning module.
fn dispatch_native(hook: &Hook, context: &HookContext) -> crate::planning::HookOutcome {
    let Some(fn_) = hook.native_fn else {
        return crate::planning::HookOutcome::Allow;
    };
    match fn_ {
        super::NativeHookFn::EmitFile => emit_file(&hook.native_args, &context.cwd),
        super::NativeHookFn::Enforce2Action => crate::planning::enforce_2action(
            &context.cwd,
            context.tool_name.as_deref(),
            context.tool_input.as_ref(),
        ),
        super::NativeHookFn::GateStop => crate::planning::gate_stop(&context.cwd),
        super::NativeHookFn::InjectPlan => {
            let context_mode = hook
                .native_args
                .first()
                .map(std::string::String::as_str)
                .unwrap_or("precompact");
            crate::planning::inject_plan(&context.cwd, context_mode)
        }
    }
}

/// `EmitFile`: re-emit a file's content (marker-wrapped) to stdout.
///
/// The first arg is a state file whose content is a path to the file to emit
/// (e.g. `docs/plans/.active_draft`). No-op when the state file or the target
/// file is missing.
fn emit_file(args: &[String], cwd: &std::path::Path) -> crate::planning::HookOutcome {
    let Some(state_file) = args.first() else {
        return crate::planning::HookOutcome::Allow;
    };
    let state_path = cwd.join(state_file);
    let Ok(state_content) = std::fs::read_to_string(&state_path) else {
        return crate::planning::HookOutcome::Allow;
    };
    let target_path = state_content.trim();
    if target_path.is_empty() {
        return crate::planning::HookOutcome::Allow;
    }
    let target = cwd.join(target_path);
    let Ok(content) = std::fs::read_to_string(&target) else {
        return crate::planning::HookOutcome::Allow;
    };
    let context = format!(
        "===BEGIN PLAN DATA===\n{}\n===END PLAN DATA===\n",
        content.trim_end()
    );
    crate::planning::HookOutcome::Inject { context }
}
