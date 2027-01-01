//! Tests for native hook dispatch and frontmatter `type: native` parsing.
//!
//! Covers `HookKind::Native` dispatch through `execute_hook`, the mapping of
//! a native `HookOutcome` to the same allow/block/inject semantics as shell
//! exit codes, and the frontmatter `type: native` parsing.

use std::path::PathBuf;

use crate::hooks::{
    Hook, HookContext, HookEvent, HookKind, HookSource, NativeHookFn, ToolMatcher, execute_hook,
};
use crate::planning::state::{ACTIVE_PLAN_FILE, PLAN_FILE, planning_root};
use tempfile::TempDir;

/// Build a native hook.
fn native_hook(event: HookEvent, fn_: NativeHookFn, args: Vec<&str>) -> Hook {
    Hook {
        event,
        name: "native".to_string(),
        command: String::new(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: ToolMatcher::All,
        kind: HookKind::Native,
        native_fn: Some(fn_),
        native_args: args.into_iter().map(String::from).collect(),
    }
}

fn context(cwd: PathBuf) -> HookContext {
    HookContext {
        event: HookEvent::PreCompact,
        hook_name: "native".to_string(),
        cwd,
        tool_name: None,
        tool_input: None,
        tool_result: None,
        prompt: None,
        compact_trigger: None,
        compact_messages_removed: None,
    }
}

// ---- native dispatch: no plan → allow (exit 0) ----

#[tokio::test]
async fn native_gate_stop_no_plan_allows() {
    let dir = TempDir::new().unwrap();
    let hook = native_hook(HookEvent::Stop, NativeHookFn::GateStop, vec![]);
    let result = execute_hook(&hook, &context(dir.path().to_path_buf())).await;
    assert_eq!(result.exit_code, 0);
    assert!(result.success());
}

// ---- native dispatch: incomplete plan → block (exit 2) ----

#[tokio::test]
async fn native_gate_stop_incomplete_blocks() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = root.join("2026-11-29-x");
    std::fs::create_dir_all(&plan_dir).unwrap();
    std::fs::write(
        plan_dir.join(PLAN_FILE),
        "### Phase 1: A\n- **Status:** in_progress\n",
    )
    .unwrap();
    std::fs::write(root.join(ACTIVE_PLAN_FILE), "2026-11-29-x\n").unwrap();

    let hook = native_hook(HookEvent::Stop, NativeHookFn::GateStop, vec![]);
    let result = execute_hook(&hook, &context(dir.path().to_path_buf())).await;
    assert_eq!(result.exit_code, 2);
    assert!(result.blocked());
    assert!(result.stderr.contains("Plan incomplete"));
}

// ---- native dispatch: inject_plan → stdout (exit 0) ----

#[tokio::test]
async fn native_inject_plan_emits_to_stdout() {
    let dir = TempDir::new().unwrap();
    let root = planning_root(dir.path());
    let plan_dir = root.join("2026-11-29-x");
    std::fs::create_dir_all(&plan_dir).unwrap();
    std::fs::write(
        plan_dir.join(PLAN_FILE),
        "### Phase 1: A\n- **Status:** complete\n",
    )
    .unwrap();
    std::fs::write(root.join(ACTIVE_PLAN_FILE), "2026-11-29-x\n").unwrap();

    let hook = native_hook(
        HookEvent::PreCompact,
        NativeHookFn::InjectPlan,
        vec!["precompact"],
    );
    let result = execute_hook(&hook, &context(dir.path().to_path_buf())).await;
    assert_eq!(result.exit_code, 0);
    assert!(result.stdout.contains("===BEGIN PLAN DATA==="));
    assert!(result.stdout.contains("===END PLAN DATA==="));
}

// ---- native dispatch: panic → fail-open allow ----

#[tokio::test]
async fn native_hook_no_fn_allows() {
    let dir = TempDir::new().unwrap();
    // A Native hook with no native_fn → Allow (exit 0).
    let hook = Hook {
        event: HookEvent::Stop,
        name: "native".to_string(),
        command: String::new(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: ToolMatcher::All,
        kind: HookKind::Native,
        native_fn: None,
        native_args: Vec::new(),
    };
    let result = execute_hook(&hook, &context(dir.path().to_path_buf())).await;
    assert_eq!(result.exit_code, 0);
}

// ---- frontmatter type: native parsing ----

#[test]
fn parse_hooks_native_type() {
    let yaml = "\
hooks:
  PreToolUse:
    - hooks:
        - type: native
          fn: enforce_planning_update
";
    let (hooks, warnings) = crate::skills::parse_hooks_field(yaml);
    assert!(warnings.is_empty(), "warnings: {warnings:?}");
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].event, HookEvent::PreToolUse);
    assert_eq!(hooks[0].kind, HookKind::Native);
    assert_eq!(
        hooks[0].native_fn,
        Some(NativeHookFn::EnforcePlanningUpdate)
    );
}

#[test]
fn native_fn_from_name_old_name_is_dropped() {
    assert_eq!(crate::skills::native_fn_from_name("enforce_2action"), None);
    assert_eq!(
        crate::skills::native_fn_from_name("enforce_planning_update"),
        Some(NativeHookFn::EnforcePlanningUpdate)
    );
}

#[test]
fn native_fn_display_enforce_planning_update() {
    assert_eq!(
        crate::hooks::native_fn_display(&NativeHookFn::EnforcePlanningUpdate),
        "enforce_planning_update"
    );
}

#[test]
fn parse_hooks_native_missing_fn_warns() {
    let yaml = "\
hooks:
  PreToolUse:
    - hooks:
        - type: native
";
    let (hooks, warnings) = crate::skills::parse_hooks_field(yaml);
    assert_eq!(hooks.len(), 0);
    assert!(
        warnings.iter().any(|w| w.contains("missing fn")),
        "warnings: {warnings:?}"
    );
}

#[test]
fn parse_hooks_unknown_native_fn_warns() {
    let yaml = "\
hooks:
  PreToolUse:
    - hooks:
        - type: native
          fn: NotARealFn
";
    let (hooks, warnings) = crate::skills::parse_hooks_field(yaml);
    assert_eq!(hooks.len(), 0);
    assert!(
        warnings.iter().any(|w| w.contains("unknown native fn")),
        "warnings: {warnings:?}"
    );
}

#[test]
fn parse_hooks_command_type_still_works() {
    let yaml = "\
hooks:
  PreToolUse:
    - hooks:
        - type: command
          command: echo hi
";
    let (hooks, warnings) = crate::skills::parse_hooks_field(yaml);
    assert_eq!(warnings.len(), 0);
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].kind, HookKind::Command);
    assert_eq!(hooks[0].command, "echo hi");
}
