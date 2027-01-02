//! Tests for turn orchestration — pre-prompt compaction deferral,
//! in-progress guards, and pending-turn rollback.

use std::collections::HashSet;
use std::path::PathBuf;

use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Terminal, TerminalOptions, Viewport};

use crate::config::Config;
use crate::hooks::{Hook, HookEvent, HookKind, HookSource, ToolMatcher};
use crate::session::{CompactionPlan, SessionStore};
use crate::skills::{Skill, SkillHook, SkillSource};
use crate::tui::{App, AppState, ChatMessage, HookDisplay, WorkMode};
use crate::turn::{
    PendingTurn, restart_agent, rollback_pending_turn, run_turn_with_input,
    start_agents_md_interview, start_turn, undo_turn_setup,
};
use tempfile::TempDir;

/// Build a terminal that never queries the real terminal size.
///
/// `Terminal::new` uses a fullscreen viewport and calls
/// `crossterm::terminal::size()` — which fails in headless environments
/// (CI runners): there is no controlling tty, stdout is a pipe, and the
/// `tput` fallback is unavailable. `Viewport::Fixed` pins the viewport at
/// construction and `autoresize` is a no-op for fixed viewports, so no OS
/// size query happens at all. The tested paths return before any frame is
/// rendered, and the fixed 80×24 area is never inspected by assertions.
fn make_terminal() -> Terminal<CrosstermBackend<std::io::Stdout>> {
    Terminal::with_options(
        CrosstermBackend::new(std::io::stdout()),
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
        },
    )
    .expect("test terminal")
}

async fn make_app() -> App {
    // The session store is re-pointed at a temp dir: tests that create a
    // session must not write into the real `.respondami/sessions/` (the
    // mtime-sorted /resume dialog would show them on top of real sessions).
    // `keep` keeps the dir alive without threading a TempDir through
    // every call site; the leftover /tmp dir is harmless.
    let dir = tempfile::tempdir().unwrap().keep();
    let mut app = App::new(Config::default(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(&dir);
    app
}

/// A compaction task that never finishes — used to trip the in-progress
/// guards. Aborted by the caller at test end.
fn never_finishes_task() -> tokio::task::JoinHandle<anyhow::Result<CompactionPlan>> {
    tokio::spawn(std::future::pending())
}

/// Config that forces the pre-prompt compaction check to fire:
/// tiny context window + zero reserve → `should_compact` is always true.
fn deferral_config() -> Config {
    let mut config = Config::default();
    config.provider.models[0].context_window = 10;
    config.compaction.reserve_tokens = 0;
    config
}

/// A directory-style hook that runs a shell command for a given event.
fn make_hook(event: HookEvent, name: &str, command: &str) -> Hook {
    Hook {
        event,
        name: name.to_string(),
        command: command.to_string(),
        script: None,
        source: HookSource::Project,
        skill_name: None,
        skill_dir: None,
        matcher: ToolMatcher::All,
        kind: HookKind::Command,
        native_fn: None,
        native_args: Vec::new(),
    }
}

// ---- In-progress guards ----

#[tokio::test]
async fn start_turn_blocked_while_compaction_in_progress() {
    let mut app = make_app().await;
    app.compaction_task = Some(never_finishes_task());
    app.editor.input_buffer = "hello world".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    // Typed text stays in the editor — one more Enter re-sends once
    // compaction ends.
    assert_eq!(app.editor.input_buffer, "hello world");
    assert!(app.compaction_task.is_some());
    assert!(app.pending_turn.is_none());
    let (msg, _) = app.ui.status_bar_message.as_ref().expect("status note set");
    assert_eq!(msg, "Compaction in progress — press Esc to cancel");

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn run_turn_with_input_blocked_while_compaction_in_progress() {
    let mut app = make_app().await;
    app.compaction_task = Some(never_finishes_task());
    let pre_len = app.chat.chat_messages.len();
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    // Nothing added to chat and no turn captured.
    assert_eq!(app.chat.chat_messages.len(), pre_len);
    assert!(app.pending_turn.is_none());
    assert!(app.compaction_task.is_some());
    assert!(app.ui.status_bar_message.is_some());

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

// ---- Pre-prompt deferral ----

#[tokio::test]
async fn run_turn_defers_to_background_compaction_when_near_threshold() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    let pre_len = app.chat.chat_messages.len();
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    assert_eq!(app.modal.state, AppState::Compacting);
    assert!(app.compaction_task.is_some());

    let pending = app.pending_turn.take().expect("pending turn captured");
    assert_eq!(pending.input, "hello");
    assert_eq!(pending.restore_input, "hello");
    assert!(pending.created_session);
    assert_eq!(pending.pre_turn_chat_len, pre_len);
    assert!(pending.pre_turn_skills.is_empty());

    // The user message and the compaction note are already visible in chat.
    assert_eq!(app.chat.chat_messages.len(), pre_len + 2);
    assert!(matches!(
        app.chat.chat_messages.last(),
        Some(ChatMessage::System(msg))
            if msg.content == "Context approaching limit. Compacting before sending..."
    ));
    assert!(app.session.session_store.has_active_session());

    // The spawned task sees a header-only session ("Nothing to compact"),
    // so it cannot reach the network. Abort anyway to stay hermetic.
    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn deferral_keeps_typed_text_for_restore_but_launches_with_llm_input() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    let mut terminal = make_terminal();

    // `/skillname` shape: LLM gets the injected prompt, chat shows what was
    // typed, and cancel must restore the typed text.
    let input = "Skill: refine\n\n<skill body>".to_string();
    let display = "/refine do the thing".to_string();

    let quit = run_turn_with_input(
        &mut app,
        input.clone(),
        Some(display.clone()),
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    assert_eq!(pending.input, input);
    assert_eq!(pending.restore_input, display);

    // Chat shows the typed text, not the injected prompt.
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(u) if u.content == display))
    );

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

// ---- UserPromptSubmit / PreCompact hook behavior ----

#[tokio::test]
async fn run_turn_ups_hook_stdout_not_injected_into_model_input() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.config.hook_registry.add(make_hook(
        HookEvent::UserPromptSubmit,
        "ups.sh",
        "echo injected-context",
    ));
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    // Model A: the UserPromptSubmit hook's stdout is a side effect and never
    // reaches the model — the model input is exactly the user's text.
    assert_eq!(pending.input, "hello", "input: {}", pending.input);
    assert_eq!(pending.restore_input, "hello");

    // The TUI user message stays clean (no hook context).
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(u) if u.content == "hello"))
    );

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn run_turn_ups_hook_empty_stdout_not_injected() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.config
        .hook_registry
        .add(make_hook(HookEvent::UserPromptSubmit, "ups.sh", "true"));
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    // No stdout → the model input is exactly the user text.
    assert_eq!(pending.input, "hello");

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn run_turn_precompact_blocked_undoes_turn_setup() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.config.hook_registry.add(make_hook(
        HookEvent::PreCompact,
        "gate.sh",
        "echo no; exit 2",
    ));
    let pre_len = app.chat.chat_messages.len();
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    // No compaction and no deferred turn — the turn was vetoed.
    assert!(app.compaction_task.is_none());
    assert!(app.pending_turn.is_none());
    // The turn setup was undone: chat truncated back to pre-turn length plus
    // the single block note, session discarded, editor restored to the typed
    // text.
    assert_eq!(app.chat.chat_messages.len(), pre_len + 1);
    assert!(!app.session.session_store.has_active_session());
    assert_eq!(app.editor.input_buffer, "hello");
    assert_eq!(app.editor.cursor_pos, "hello".len());
    // The block note is the only surviving message.
    assert!(matches!(
        app.chat.chat_messages.last(),
        Some(ChatMessage::System(s)) if s.content.contains("Compaction blocked by hook")
    ));
}

#[tokio::test]
async fn run_turn_precompact_stdout_captured_for_summary() {
    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.config.hook_registry.add(make_hook(
        HookEvent::PreCompact,
        "pc.sh",
        "echo preserve-me",
    ));
    let mut terminal = make_terminal();

    let quit = run_turn_with_input(
        &mut app,
        "hello".to_string(),
        None,
        HashSet::new(),
        &mut terminal,
    )
    .await
    .expect("run_turn_with_input");

    assert!(!quit);
    // Compaction is deferred and the PreCompact stdout is captured for the
    // summary (applied in `handle_compaction_result`).
    assert!(app.compaction_task.is_some());
    assert!(app.pending_turn.is_some());
    let ctx = app
        .pending_precompact_context
        .take()
        .expect("context captured");
    assert!(ctx.contains("[hook: pc.sh]"), "ctx: {ctx}");
    assert!(ctx.contains("preserve-me"), "ctx: {ctx}");

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

// ---- M1: restart_agent SSE guard ----

#[tokio::test]
async fn restart_agent_creates_sse_guard_when_enabled() {
    let tmp = TempDir::new().unwrap();
    let config = crate::sse_debug::SseDebugConfig::new(tmp.path().to_path_buf());
    crate::logging::set_sse_debug_for_test(config);

    let mut app = make_app().await;
    let agent = restart_agent(&mut app, "hello".to_string(), false);

    // The restart path now carries the SSE capture guard (M1: it was only
    // on the launch path before the extraction).
    assert!(
        agent.sse_guard.is_some(),
        "SSE guard must be created when capture is enabled"
    );
    // Drop the guard to clear the global capture slot for other tests.
    drop(agent);
}

#[tokio::test]
async fn restart_agent_persists_reprompt_flag() {
    let mut app = make_app().await;
    app.session
        .session_store
        .create_session("model".to_string(), 32768, ".".to_string())
        .unwrap();

    drop(restart_agent(
        &mut app,
        "Continue the current task from where you left off.".to_string(),
        true,
    ));
    let last = app
        .session
        .session_store
        .entries()
        .iter()
        .rev()
        .find_map(|e| match e {
            crate::session::SessionEntry::Message {
                message: crate::session::AgentMessage::User { reprompt, .. },
                ..
            } => Some(*reprompt),
            _ => None,
        })
        .expect("a user message was persisted");
    assert!(last, "re-prompt restarts must persist with reprompt: true");

    drop(restart_agent(
        &mut app,
        "genuine follow-up".to_string(),
        false,
    ));
    let last = app
        .session
        .session_store
        .entries()
        .iter()
        .rev()
        .find_map(|e| match e {
            crate::session::SessionEntry::Message {
                message: crate::session::AgentMessage::User { reprompt, .. },
                ..
            } => Some(*reprompt),
            _ => None,
        })
        .expect("a user message was persisted");
    assert!(!last, "launch turns must persist with reprompt: false");
}

// ---- M2: run_tui_hooks Hidden check uniformity ----

#[tokio::test]
async fn run_tui_hooks_hidden_suppresses_messages() {
    let mut app = make_app().await;
    app.config.hook_display = HookDisplay::Hidden;
    app.config
        .hook_registry
        .add(make_hook(HookEvent::UserPromptSubmit, "ups.sh", "echo hi"));
    let pre_len = app.chat.chat_messages.len();

    let (blocked, error, outputs) = crate::hooks::run_tui_hooks(
        &mut app,
        HookEvent::UserPromptSubmit,
        Some("hello".to_string()),
        None,
    )
    .await;

    assert!(!blocked);
    assert_eq!(error, "");
    // The hook ran (stdout collected) but no chat message was pushed.
    assert_eq!(outputs, vec![("ups.sh".to_string(), "hi\n".to_string())]);
    assert_eq!(
        app.chat.chat_messages.len(),
        pre_len,
        "Hidden mode must suppress hook messages"
    );
}

#[tokio::test]
async fn run_tui_hooks_visible_pushes_messages() {
    let mut app = make_app().await;
    // Default display mode is Minimal (visible).
    app.config
        .hook_registry
        .add(make_hook(HookEvent::UserPromptSubmit, "ups.sh", "echo hi"));
    let pre_len = app.chat.chat_messages.len();

    let (blocked, _error, _outputs) = crate::hooks::run_tui_hooks(
        &mut app,
        HookEvent::UserPromptSubmit,
        Some("hello".to_string()),
        None,
    )
    .await;

    assert!(!blocked);
    assert_eq!(app.chat.chat_messages.len(), pre_len + 1);
    assert!(matches!(
        app.chat.chat_messages.last(),
        Some(ChatMessage::Hook(h)) if h.hook_name == "ups.sh" && h.success
    ));
}

// ---- /skillname activation persistence ----

#[tokio::test]
async fn skill_activation_persists_to_session_header() {
    let tmp = TempDir::new().unwrap();
    let skill_dir = tmp.path().join("my-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let skill_path = skill_dir.join("SKILL.md");
    std::fs::write(
        &skill_path,
        "---\nname: my-skill\ndescription: test\n---\nSkill body.",
    )
    .unwrap();

    let dir = TempDir::new().unwrap();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.config.skills = vec![Skill {
        name: "my-skill".to_string(),
        description: "test".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks: Vec::new(),
        file_path: skill_path,
        base_dir: skill_dir,
        source: SkillSource::Global,
        embedded_body: None,
    }];
    // Existing session: the header must receive the activation.
    app.session
        .session_store
        .create_session("model".to_string(), 32768, ".".to_string())
        .unwrap();

    app.editor.input_buffer = "/my-skill".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    assert!(app.active_skills.contains("my-skill"));
    assert!(
        app.session
            .session_store
            .get_activated_skills()
            .contains(&"my-skill".to_string())
    );

    // The tiny context window deferred the turn to background compaction;
    // the header-only session makes it a no-op. Abort to stay hermetic.
    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

// ---- L-6: unknown skill has no command fallback ----

#[tokio::test]
async fn unknown_skill_returns_not_found() {
    // `/zzz` fuzzy-matches no command id, so `parse_slash_command` passes it
    // to `handle_skill_activation`, which must stop the turn with a
    // not-found system message (no fall-through to `run_turn_with_input`).
    let dir = TempDir::new().unwrap();
    let mut app = App::new(Config::default(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(dir.path());
    app.editor.input_buffer = "/zzz".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    let not_found = app
        .chat
        .chat_messages
        .iter()
        .any(|m| matches!(m, ChatMessage::System(s) if s.content.contains("not found")));
    assert!(not_found, "expected a not-found system message");
    assert!(
        !app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(_))),
        "turn must not fall through to run_turn_with_input"
    );
}

// ---- Rollback ----

#[tokio::test]
async fn rollback_pending_turn_restores_pre_turn_state() {
    let mut app = make_app().await;
    let pre_len = app.chat.chat_messages.len();

    // Simulate the state a deferred turn leaves behind: user message +
    // system note in chat, session auto-created, a skill activated, and
    // the editor holding something the user typed later.
    app.add_user_message("typed question");
    app.add_system_message("Context approaching limit. Compacting before sending...");
    app.session
        .session_store
        .create_session("model".to_string(), 32768, ".".to_string())
        .unwrap();
    app.active_skills = HashSet::from(["refine".to_string()]);
    app.editor.input_buffer = "later typing".to_string();
    app.editor.cursor_pos = 0;

    app.pending_turn = Some(PendingTurn {
        input: "typed question".to_string(),
        restore_input: "typed question".to_string(),
        created_session: true,
        pre_turn_chat_len: pre_len,
        pre_turn_skills: HashSet::new(),
    });

    rollback_pending_turn(&mut app).await;

    assert!(app.pending_turn.is_none());
    assert_eq!(app.chat.chat_messages.len(), pre_len);
    // Auto-created session discarded.
    assert!(!app.session.session_store.has_active_session());
    assert!(app.active_skills.is_empty());
    assert_eq!(app.editor.input_buffer, "typed question");
    assert_eq!(app.editor.cursor_pos, "typed question".len());
}

#[tokio::test]
async fn rollback_pending_turn_keeps_existing_session_when_not_created_by_turn() {
    let mut app = make_app().await;
    let pre_len = app.chat.chat_messages.len();

    // Session existed before the turn (created_session = false) — rollback
    // must NOT discard it.
    app.session
        .session_store
        .create_session("model".to_string(), 32768, ".".to_string())
        .unwrap();
    let session_id = app
        .session
        .session_store
        .session_id()
        .expect("active session")
        .to_string();
    app.add_user_message("typed question");

    app.pending_turn = Some(PendingTurn {
        input: "typed question".to_string(),
        restore_input: "typed question".to_string(),
        created_session: false,
        pre_turn_chat_len: pre_len,
        pre_turn_skills: HashSet::new(),
    });

    rollback_pending_turn(&mut app).await;

    assert!(app.session.session_store.has_active_session());
    assert_eq!(
        app.session.session_store.session_id(),
        Some(session_id.as_str())
    );
    assert_eq!(app.chat.chat_messages.len(), pre_len);
    assert_eq!(app.editor.input_buffer, "typed question");
}

#[tokio::test]
async fn rollback_pending_turn_is_noop_when_nothing_pending() {
    let mut app = make_app().await;
    let pre_len = app.chat.chat_messages.len();
    app.editor.input_buffer = "keep me".to_string();

    rollback_pending_turn(&mut app).await;

    assert!(app.pending_turn.is_none());
    assert_eq!(app.chat.chat_messages.len(), pre_len);
    assert_eq!(app.editor.input_buffer, "keep me");
}

// ---- undo_turn_setup: hook registry re-sync ----

/// A skill with one `PreToolUse` hook, loaded into the app's skill set.
async fn app_with_hooked_skill() -> App {
    let mut app = make_app().await;
    // Hermetic: drop any directory hooks loaded from the real config dir so
    // the exact-count assertions below are environment-independent.
    app.config.hook_registry = crate::hooks::HookRegistry::new();
    app.config.skills = vec![Skill {
        name: "refine".to_string(),
        description: "test".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks: vec![SkillHook {
            event: HookEvent::PreToolUse,
            command: "sh /skills/refine/scripts/enforce.sh".to_string(),
            matcher: None,
            kind: HookKind::Command,
            native_fn: None,
            native_args: Vec::new(),
        }],
        file_path: PathBuf::from("/skills/refine/SKILL.md"),
        base_dir: PathBuf::from("/skills/refine"),
        source: SkillSource::Global,
        embedded_body: None,
    }];
    app
}

#[tokio::test]
async fn undo_turn_setup_removes_rolled_back_skill_hooks() {
    let mut app = app_with_hooked_skill().await;
    let pre_len = app.chat.chat_messages.len();

    // The turn activated `/refine` (the `/skillname` path) and its hooks
    // are registered; the pre-turn set was empty.
    app.activate_skill("refine");
    assert_eq!(
        app.config.hook_registry.hooks(HookEvent::PreToolUse).len(),
        1
    );

    undo_turn_setup(
        &mut app,
        pre_len,
        false,
        "typed question".to_string(),
        HashSet::new(),
    )
    .await;

    assert!(app.active_skills.is_empty());
    assert_eq!(app.config.hook_registry.total_count(), 0);
    assert_eq!(app.editor.input_buffer, "typed question");
}

#[tokio::test]
async fn undo_turn_setup_keeps_pre_turn_skill_hooks() {
    let mut app = app_with_hooked_skill().await;
    let pre_len = app.chat.chat_messages.len();

    // The skill was active before the turn and must survive the rollback,
    // with its hooks re-registered from the skill set.
    app.activate_skill("refine");
    let pre_turn_skills = app.active_skills.clone();

    undo_turn_setup(&mut app, pre_len, false, "x".to_string(), pre_turn_skills).await;

    assert!(app.active_skills.contains("refine"));
    assert_eq!(
        app.config.hook_registry.hooks(HookEvent::PreToolUse).len(),
        1
    );
}

// ---- End-to-end regression: /skillname + re-activation survive restart ----

#[tokio::test]
async fn skillname_activation_then_reactivation_survives_agent_restart() {
    // The reported bug: `/refine` (TUI path) never registered hooks into the
    // TUI registry; the model's `activate_skill` call then found the skill
    // already active and the `insert` gate skipped registration. After
    // compaction, the agent restarted from the empty registry and the hooks
    // were gone. This test simulates the full sequence and asserts the
    // restart clone (what `restart_agent` builds) carries the hook.
    let mut app = app_with_hooked_skill().await;

    // 1. `/refine` — the TUI activation path.
    assert!(app.activate_skill("refine"));

    // 2. The model calls `activate_skill` for the already-active skill —
    // the `SkillActivation` event handler runs (idempotent register).
    crate::agent_events::handle_skill_activation_event(&mut app, "refine");

    // 3. Compaction restarts the agent: it clones the TUI registry.
    let restart_registry = app.config.hook_registry.clone();

    let hooks = restart_registry.hooks(HookEvent::PreToolUse);
    assert_eq!(
        hooks.len(),
        1,
        "the restart clone must carry the skill's PreToolUse hook"
    );
    assert_eq!(hooks[0].name, "refine:enforce.sh");
    assert_eq!(hooks[0].skill_name, Some("refine".to_string()));
}

// ---- PendingTurn ----

// ---- SDD first-prompt refine prepend (R-5) ----

/// An app in SDD mode with a `refine` skill that has a body and a config that
/// forces the pre-prompt compaction deferral (so the model input is captured in
/// `pending_turn` without launching the agent).
async fn sdd_app_with_refine() -> App {
    let dir = tempfile::tempdir().unwrap().keep();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(&dir);
    app.config.skills = vec![Skill {
        name: "refine".to_string(),
        description: "test".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks: Vec::new(),
        file_path: PathBuf::from("/skills/refine/SKILL.md"),
        base_dir: PathBuf::from("/skills/refine"),
        source: SkillSource::Embedded,
        embedded_body: Some("Refine skill body.".to_string()),
    }];
    app.mode = WorkMode::Sdd;
    app
}

#[tokio::test]
async fn sdd_first_prompt_prepend() {
    let mut app = sdd_app_with_refine().await;
    app.editor.input_buffer = "do the thing".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");

    // The model input is the mandatory header + refine body prepended to the
    // raw prompt (the same shape as `/refine <prompt>`).
    assert!(
        pending.input.starts_with(
            "The refine skill is now active. You MUST follow the refine skill \
             instructions below for the user's request before doing anything \
             else.\n\nSkill: refine\n\nRefine skill body."
        ),
        "model input must open with the mandatory header + refine body: {}",
        pending.input
    );
    assert!(
        pending.input.ends_with("\n\nUser: do the thing"),
        "raw prompt must follow the body: {}",
        pending.input
    );

    // The chat shows the raw prompt (not the injected prompt).
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(u) if u.content == "do the thing")),
        "display must be the raw prompt"
    );

    // Refine is marked active.
    assert!(app.active_skills.contains("refine"));

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn skillname_args_includes_mandatory_header() {
    // The `/skillname <args>` path must open the model input with the same
    // mandatory header as the SDD prepend (R-1, R-2).
    let dir = tempfile::tempdir().unwrap().keep();
    let mut app = App::new(deferral_config(), PathBuf::from(".")).await;
    app.session.session_store = SessionStore::new(&dir);
    app.config.skills = vec![Skill {
        name: "my-skill".to_string(),
        description: "test".to_string(),
        license: None,
        metadata: std::collections::HashMap::new(),
        hooks: Vec::new(),
        file_path: PathBuf::from("/skills/my-skill/SKILL.md"),
        base_dir: PathBuf::from("/skills/my-skill"),
        source: SkillSource::Embedded,
        embedded_body: Some("My skill body.".to_string()),
    }];
    app.mode = WorkMode::Normal;

    app.editor.input_buffer = "/my-skill do the thing".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    assert!(
        pending.input.starts_with(
            "The my-skill skill is now active. You MUST follow the my-skill skill instructions below for the user's request before doing anything else.\n\nSkill: my-skill\n\nMy skill body."
        ),
        "model input must open with the mandatory header + skill body: {}",
        pending.input
    );
    assert!(
        pending.input.ends_with("\n\nUser: do the thing"),
        "raw args must follow the body: {}",
        pending.input
    );

    // The chat shows the typed text (not the injected prompt).
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(u) if u.content == "/my-skill do the thing")),
        "display must be the typed /skillname text"
    );

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn sdd_second_prompt_no_reprepend() {
    let mut app = sdd_app_with_refine().await;
    // An existing session with a prior message = not the first prompt.
    app.session
        .session_store
        .create_session("model".to_string(), 32768, ".".to_string())
        .unwrap();
    let parent = app.session.session_store.last_entry_id();
    app.session
        .session_store
        .append_message(
            parent,
            crate::session::AgentMessage::user("earlier".to_string()),
        )
        .unwrap();

    app.editor.input_buffer = "second prompt".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    assert_eq!(
        pending.input, "second prompt",
        "second prompt must not re-prepend"
    );
    assert!(!app.active_skills.contains("refine"));

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn normal_mode_never_prepends() {
    let mut app = sdd_app_with_refine().await;
    app.mode = WorkMode::Normal;
    app.editor.input_buffer = "hello".to_string();
    let mut terminal = make_terminal();

    let quit = start_turn(&mut app, &mut terminal)
        .await
        .expect("start_turn");

    assert!(!quit);
    let pending = app.pending_turn.take().expect("pending turn captured");
    assert_eq!(pending.input, "hello", "normal mode must never prepend");
    assert!(!app.active_skills.contains("refine"));

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn pending_turn_derives_debug() {
    let pending = PendingTurn {
        input: "input".to_string(),
        restore_input: "restore".to_string(),
        created_session: true,
        pre_turn_chat_len: 3,
        pre_turn_skills: HashSet::from(["skill".to_string()]),
    };
    let debug = format!("{pending:?}");
    for field in [
        "input",
        "restore_input",
        "created_session",
        "pre_turn_chat_len",
        "pre_turn_skills",
    ] {
        assert!(
            debug.contains(field),
            "Debug output missing `{field}`: {debug}"
        );
    }
}

// ---- start_agents_md_interview (guided AGENTS.md interview entry) ----

/// App rooted at a temp project dir (session store also temp), so
/// `agents_md_target` sees exactly what the test plants.
async fn app_in_dir(dir: &TempDir, config: Config) -> App {
    let mut app = App::new(config, dir.path().to_path_buf()).await;
    app.session.session_store = SessionStore::new(dir.path());
    app
}

#[tokio::test]
async fn agents_md_interview_guarded_during_compaction() {
    let dir = TempDir::new().unwrap();
    let mut app = app_in_dir(&dir, Config::default()).await;
    app.compaction_task = Some(never_finishes_task());
    let mut terminal = make_terminal();

    let quit = start_agents_md_interview(&mut app, &mut terminal)
        .await
        .expect("entry");
    assert!(!quit);
    assert!(
        app.active_skills.is_empty(),
        "no activation during compaction"
    );
    assert!(app.pending_turn.is_none());
    app.compaction_task.take().expect("task").abort();
}

#[tokio::test]
#[cfg(unix)]
async fn agents_md_interview_fails_closed_on_unreadable_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("AGENTS.md");
    std::fs::write(&path, "secret").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root bypasses file permissions; skip rather than fail spuriously.
    if std::fs::read(&path).is_ok() {
        return;
    }

    let mut app = app_in_dir(&dir, Config::default()).await;
    let mut terminal = make_terminal();
    let quit = start_agents_md_interview(&mut app, &mut terminal)
        .await
        .expect("entry");
    assert!(!quit);
    assert!(app.active_skills.is_empty(), "no activation on load error");
    assert!(app.pending_turn.is_none());
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::System(msg) if msg.content.contains("Could not load AGENTS.md"))),
        "expected load-error system message"
    );
}

#[tokio::test]
async fn agents_md_interview_aborts_when_skill_missing() {
    let dir = TempDir::new().unwrap();
    let mut app = app_in_dir(&dir, Config::default()).await;
    app.config.skills.retain(|s| s.name != "agents-md");
    let mut terminal = make_terminal();

    let quit = start_agents_md_interview(&mut app, &mut terminal)
        .await
        .expect("entry");
    assert!(!quit);
    assert!(app.active_skills.is_empty());
    assert!(app.pending_turn.is_none());
}

#[tokio::test]
async fn agents_md_interview_create_defers_with_skill_prepended() {
    let dir = TempDir::new().unwrap();
    let mut app = app_in_dir(&dir, deferral_config()).await;
    let mut terminal = make_terminal();

    let quit = start_agents_md_interview(&mut app, &mut terminal)
        .await
        .expect("entry");
    assert!(!quit);

    // Activation happened before the turn (pre-turn snapshot is empty).
    assert!(app.active_skills.contains("agents-md"));
    let pending = app.pending_turn.take().expect("pending turn captured");
    assert!(pending.pre_turn_skills.is_empty());
    assert!(pending.input.contains("Skill: agents-md"));
    assert!(pending.input.contains("Create AGENTS.md for this project"));
    assert!(
        pending
            .input
            .contains(&dir.path().join("AGENTS.md").display().to_string())
    );
    assert_eq!(
        pending.restore_input,
        "🤖 Create AGENTS.md for this project (guided interview)"
    );
    assert!(
        app.chat
            .chat_messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User(u) if u.content == pending.restore_input))
    );

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}

#[tokio::test]
async fn agents_md_interview_update_targets_loaded_path() {
    let dir = TempDir::new().unwrap();
    let hidden = dir.path().join(".respondami");
    std::fs::create_dir_all(&hidden).unwrap();
    std::fs::write(hidden.join("AGENTS.md"), "# Hidden rules").unwrap();

    let mut app = app_in_dir(&dir, deferral_config()).await;
    let mut terminal = make_terminal();
    start_agents_md_interview(&mut app, &mut terminal)
        .await
        .expect("entry");

    let pending = app.pending_turn.take().expect("pending turn captured");
    assert!(
        pending
            .input
            .contains("Audit and update the existing AGENTS.md")
    );
    assert!(
        pending
            .input
            .contains(&hidden.join("AGENTS.md").display().to_string())
    );
    assert!(pending.restore_input.contains(".respondami/AGENTS.md"));

    if let Some(task) = app.compaction_task.take() {
        task.abort();
    }
}
