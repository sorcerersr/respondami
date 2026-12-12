//! Tests for hook execution.

use std::path::PathBuf;

use super::executor::{MAX_OUTPUT_BYTES, process_output};
use super::{HookContext, execute_hook};
use crate::hooks::loader::{Hook, HookEvent, HookKind, HookSource};

#[tokio::test]
async fn execute_hook_success() {
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "test.sh".to_string(),
        command: "echo 'hello world'".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "test.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(serde_json::json!({"command": "ls"})),
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.success());
    assert!(result.stdout.contains("hello world"));
    assert_eq!(result.stderr, "");
}

#[tokio::test]
async fn execute_hook_blocking() {
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "block.sh".to_string(),
        command: "echo 'blocked' >&2; exit 2".to_string(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "block.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: Some("Bash".to_string()),
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.blocked());
    assert!(result.stderr.contains("blocked"));
}

#[tokio::test]
async fn execute_hook_non_blocking_error() {
    let hook = Hook {
        event: HookEvent::PostToolUse,
        name: "warn.sh".to_string(),
        command: "echo 'warning' >&2; exit 1".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PostToolUse,
        hook_name: "warn.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: Some("Write".to_string()),
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(!result.success());
    assert!(!result.blocked());
    assert!(result.stderr.contains("warning"));
}

#[tokio::test]
async fn execute_hook_environment_variables() {
    let hook = Hook {
        event: HookEvent::UserPromptSubmit,
        name: "env-test.sh".to_string(),
        command: "echo HOOK_EVENT=$HOOK_EVENT HOOK_NAME=$HOOK_NAME PROMPT=$PROMPT".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::UserPromptSubmit,
        hook_name: "env-test.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: Some("test prompt".to_string()),
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.stdout.contains("HOOK_EVENT=UserPromptSubmit"));
    assert!(result.stdout.contains("HOOK_NAME=env-test.sh"));
    assert!(result.stdout.contains("PROMPT=test prompt"));
}

#[tokio::test]
async fn execute_hook_timeout() {
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "slow.sh".to_string(),
        command: "sleep 31".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "slow.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(!result.success());
    assert!(result.stderr.contains("timed out"));
}

#[tokio::test]
async fn execute_hook_output_truncation() {
    // Generate a large output
    let large_text = "x".repeat(15_000);
    let hook = Hook {
        event: HookEvent::Stop,
        name: "big-output.sh".to_string(),
        command: format!("echo '{large_text}'"),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::Stop,
        hook_name: "big-output.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.stdout.len() <= MAX_OUTPUT_BYTES + 100); // +100 for truncation note
    assert!(result.stdout.contains("truncated"));
}

#[tokio::test]
async fn execute_hook_skill_env_vars() {
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "planning:inject.sh".to_string(),
        command: "echo SKILL_NAME=$SKILL_NAME SKILL_DIR=$SKILL_DIR".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: Some("planning".to_string()),
        skill_dir: Some(PathBuf::from("/skills/planning")),
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "planning:inject.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: Some("Write".to_string()),
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.stdout.contains("SKILL_NAME=planning"));
    assert!(result.stdout.contains("SKILL_DIR=/skills/planning"));
}

#[tokio::test]
async fn execute_hook_no_skill_env_vars_for_directory_hook() {
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "dir.sh".to_string(),
        command: "echo NAME=${SKILL_NAME:-unset} DIR=${SKILL_DIR:-unset}".to_string(),
        script: None,
        source: HookSource::Global,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "dir.sh".to_string(),
        cwd: PathBuf::from("."),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.stdout.contains("NAME=unset"));
    assert!(result.stdout.contains("DIR=unset"));
}

#[tokio::test]
async fn execute_hook_script_path_with_space_and_quote() {
    // M-4: a `script` hook is spawned as `bash <path>` (no `-c`), so the
    // path reaches the script intact even with a space and a quote. `$0`
    // is the script path only in the direct-spawn form (it would be
    // "bash" under `bash -c`).
    let dir = tempfile::TempDir::new().unwrap();
    let script_name = "my 'hook'.sh";
    let script_path = dir.path().join(script_name);
    std::fs::write(&script_path, "#!/bin/bash\necho ZERO=$0").unwrap();

    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: script_name.to_string(),
        command: format!("bash {}", script_path.display()),
        script: Some(script_path.clone()),
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let context = HookContext {
        event: HookEvent::PreToolUse,
        hook_name: script_name.to_string(),
        cwd: dir.path().to_path_buf(),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    };

    let result = execute_hook(&hook, &context).await;
    assert!(result.success(), "stderr: {}", result.stderr);
    assert!(
        result
            .stdout
            .contains(&format!("ZERO={}", script_path.display())),
        "expected $0 to be the script path, got: {}",
        result.stdout
    );
}

fn test_hook(name: &str, command: &str) -> Hook {
    Hook {
        event: HookEvent::PreToolUse,
        name: name.to_string(),
        command: command.to_string(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    }
}

fn test_context(cwd: &std::path::Path) -> HookContext {
    HookContext {
        event: HookEvent::PreToolUse,
        hook_name: "test".to_string(),
        cwd: cwd.to_path_buf(),
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    }
}

#[tokio::test]
async fn execute_hook_syntax_error_stderr_downgrades_veto() {
    // H-4 / AC-3: exit 2 with bash's syntax-error signature is a broken
    // script, not a deliberate veto — downgrade to a non-blocking failure.
    // The signature must carry bash's `line <N>:` locator (review pass 4 M-2).
    let hook = test_hook(
        "broken.sh",
        "echo 'broken.sh: line 1: syntax error near unexpected token' >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(!result.blocked(), "syntax-error exit 2 must not veto");
    assert_eq!(result.exit_code, 1);
    assert!(!result.success());
}

#[tokio::test]
async fn execute_hook_clean_exit_2_still_blocks() {
    // H-4 / AC-3 (control): exit 2 without the syntax-error signature is a
    // deliberate veto and must stay blocking.
    let hook = test_hook("veto.sh", "echo 'nope' >&2; exit 2");
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(result.blocked());
    assert_eq!(result.exit_code, 2);
}

#[tokio::test]
async fn execute_hook_veto_mentioning_syntax_error_still_blocks() {
    // Review pass 3 / M-2 (control): a deliberate veto whose prose mentions
    // "syntax error" must NOT be downgraded — only bash's concrete
    // diagnostic shape (first line) triggers the downgrade.
    let hook = test_hook(
        "guardrail.sh",
        "echo 'blocked: SQL syntax error in generated migration' >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(
        result.blocked(),
        "veto mentioning 'syntax error' in prose must keep its veto"
    );
    assert_eq!(result.exit_code, 2);
}

#[tokio::test]
async fn execute_hook_veto_leading_syntax_error_phrase_still_blocks() {
    // Review pass 4 / M-2 (control): a deliberate guardrail whose first
    // stderr line *leads* with `syntax error: ...` must NOT be downgraded.
    // Only bash's `line <N>: syntax error` locator form triggers the downgrade.
    let hook = test_hook(
        "linter.sh",
        "echo 'syntax error: this migration drops a production table' >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(
        result.blocked(),
        "veto leading with 'syntax error:' must keep its veto"
    );
    assert_eq!(result.exit_code, 2);
}

#[tokio::test]
async fn execute_hook_veto_quoting_linter_locator_still_blocks() {
    // Review pass 5 / M-1 (control): a deliberate veto that quotes a linter's
    // diagnostic — `file.sql: line 42: syntax error in your migration` — has
    // bash's locator shape but NOT one of bash's known suffixes, so it must
    // keep its veto.
    let hook = test_hook(
        "sqlguard.sh",
        "echo 'file.sql: line 42: syntax error in your migration' >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(
        result.blocked(),
        "veto quoting a linter locator must keep its veto"
    );
    assert_eq!(result.exit_code, 2);
}

#[tokio::test]
async fn execute_hook_veto_generic_unexpected_token_suffix_still_blocks() {
    // Review pass 7 / M-1 (control): a deliberate veto shaped like
    // `<path>: line N: syntax error: unexpected token 'DROP'` has bash's
    // locator + phrase but NOT one of bash's concrete suffix forms (bash
    // emits `near unexpected token`, never bare `unexpected token`), so it
    // must keep its veto.
    let hook = test_hook(
        "sqlguard.sh",
        "echo \"guard.sh: line 1: syntax error: unexpected token 'DROP'\" >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(
        result.blocked(),
        "veto with generic 'unexpected token' suffix must keep its veto"
    );
    assert_eq!(result.exit_code, 2);
}

#[tokio::test]
async fn execute_hook_veto_quoting_bash_exact_near_token_form_is_downgraded() {
    // Review pass 12 / M-1 (control): a deliberate veto whose first stderr
    // line quotes bash's *exact* `near unexpected token` diagnostic form is
    // indistinguishable from a real bash syntax error, so it is downgraded
    // like one. This is an inherent limitation of matching bash's real
    // diagnostics (documented on `looks_like_bash_syntax_error`); pinned
    // here so the trade-off is visible if the matcher is ever widened.
    let hook = test_hook(
        "sqlguard.sh",
        "echo \"guard.sh: line 1: syntax error near unexpected token 'DROP'\" >&2; exit 2",
    );
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    assert!(
        !result.blocked(),
        "veto quoting bash's exact 'near unexpected token' form is downgraded (documented limitation), stderr: {}",
        result.stderr
    );
    assert_eq!(result.exit_code, 1);
}

#[tokio::test]
#[cfg(unix)]
async fn execute_hook_bash_c_syntax_error_downgrades_veto() {
    // Review pass 6 / H-1: command hooks (script: None) run as `bash -c`,
    // and bash's own diagnostic for those is `bash: -c: line N: syntax
    // error: ...` — a prefix form the discovery-time `bash -n` gate never
    // sees. The downgrade must accept it, or one typo in a skill command
    // hook vetoes every firing forever.
    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "cmd-hook".to_string(),
        command: "if true; then".to_string(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };
    let result = execute_hook(&hook, &test_context(&PathBuf::from("."))).await;
    // bash exits 2 on the syntax error; the `bash: -c: line N: syntax error`
    // signature must downgrade it to a non-blocking failure.
    assert!(
        !result.blocked(),
        "real bash -c syntax error must not veto, stderr: {}",
        result.stderr
    );
    assert_eq!(result.exit_code, 1);
    // The downgrade log message carries the phrase; stderr itself is bash's
    // raw diagnostic (the warn! goes to the log, not the HookResult).
    assert!(
        result.stderr.contains("syntax error"),
        "stderr should carry bash's diagnostic: {}",
        result.stderr
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn execute_hook_timeout_kills_process_group() {
    // M-16 / AC-5: a hook that backgrounds a grandchild holding the pipes
    // must not leave the grandchild alive after the timeout. The script
    // spawns `sleep 60 &`, records the grandchild pid to a side-channel
    // file, then exits; the pipes stay open via the grandchild, so
    // wait_with_output blocks until the timeout fires and the whole process
    // group is SIGKILLed — taking the grandchild with it.
    let dir = tempfile::TempDir::new().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let script_path = dir.path().join("bg.sh");
    let script = format!(
        "#!/bin/bash\nsleep 60 &\necho $! > '{}'\n",
        pid_file.display()
    );
    std::fs::write(&script_path, script).unwrap();

    let hook = Hook {
        event: HookEvent::PreToolUse,
        name: "bg.sh".to_string(),
        command: format!("bash {}", script_path.display()),
        script: Some(script_path),
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: super::loader::ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    };

    let result = execute_hook(&hook, &test_context(dir.path())).await;
    assert!(!result.success());
    assert!(
        result.stderr.contains("timed out"),
        "stderr: {}",
        result.stderr
    );

    let pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("grandchild pid file")
        .trim()
        .parse()
        .expect("grandchild pid");

    // Poll until the grandchild is dead. A killed-but-unreaped process is a
    // zombie: `kill(pid, 0)` still succeeds on zombies, so we check the
    // process state via /proc instead (Z = killed, gone = reaped).
    let mut dead = false;
    for _ in 0..20 {
        let state = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                s.split(')')
                    .nth(1)
                    .map(|rest| rest.split_whitespace().next().unwrap_or("?").to_string())
            });
        match state.as_deref() {
            None => {
                dead = true;
                break;
            } // /proc entry gone = reaped
            Some("Z") => {
                dead = true;
                break;
            } // zombie = killed, awaiting reap
            Some(_) => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(dead, "grandchild pid {pid} survived the hook timeout");
}

#[test]
fn process_output_multibyte_at_boundary_no_panic() {
    // Build a string where byte MAX_OUTPUT_BYTES falls inside a 3-byte UTF-8 char.
    // "☀" (U+2600) encodes as [0xE2, 0x98, 0x80] — 3 bytes.
    // Pad with ASCII to position the 3-byte char so byte MAX_OUTPUT_BYTES hits its middle.
    let padding = "x".repeat(MAX_OUTPUT_BYTES - 1); // 9999 bytes
    let text = format!("{padding}☀");
    assert_eq!(text.len(), MAX_OUTPUT_BYTES + 2); // 10002 bytes total
    // Byte layout: 0..9998 = 'x' (9999 chars), 9999 = 0xE2, 10000 = 0x98, 10001 = 0x80
    // MAX_OUTPUT_BYTES (10000) falls on the 2nd byte of ☀ — a continuation byte.

    // This must NOT panic — truncate_to_bytes scans backward to find valid boundary.
    let result = process_output(text.as_bytes());
    // Output should be truncated to boundary before the multi-byte char.
    assert!(result.len() <= MAX_OUTPUT_BYTES + 100); // +100 for truncation note
    assert!(result.contains("truncated"));
}
