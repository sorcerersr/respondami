//! `SessionSelect` handler — composed from `NavigationLayer` and `StateTransitionLayer`.
//!
//! Handles:
//! - List navigation (Up/Down/j/k)
//! - Enter (load selected session), Esc (cancel)
//! - Ctrl+D (quit)

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use crate::tui::{App, AppState};

use super::layers::{NavigationLayer, StateTransitionLayer, TransitionAction};
use super::KeyHandler;

/// Load the selected session and rebuild the chat display.
async fn do_load_session(app: &mut App) -> anyhow::Result<()> {
    let selected = &app.modal.session_select_matches[app.modal.session_select_index];
    app.session.session_store.load_session(&selected.path)?;
    app.chat.chat_messages.clear();
    // Restore cumulative token usage from saved session data (max prompt,
    // sum completions — the live counter's semantics, so the status bar
    // shows the pre-close value after resume)
    let (input_tokens, output_tokens) = app.session.session_store.cumulative_usage();
    app.session.cumulative_usage = crate::session::RequestTokenUsage {
        input_tokens,
        output_tokens,
        estimated: false,
    };
    // Restore current context usage from the last real request in the session
    let (current_input, current_output) = app.session.session_store
        .last_request_usage()
        .unwrap_or((0, 0));
    app.session.current_request_usage = crate::session::RequestTokenUsage {
        input_tokens: current_input,
        output_tokens: current_output,
        estimated: false,
    };
    // Restore token rate tracker from saved entries
    let (tokens, seconds) = app.session.session_store.total_token_rate();
    app.restore_tracker(tokens, seconds);
    // Restore activated skills from session metadata
    let activated = app.session.session_store.get_activated_skills();
    app.active_skills = activated.into_iter().collect();
    // Rebuild the hook registry so skill hooks of the restored active skills
    // fire again (activation-scoped; directory hooks are re-discovered too).
    app.config.hook_registry = crate::hooks::rebuild_hook_registry(
        &app.config.skills,
        &app.active_skills,
        &crate::config::Config::config_dir(),
        &app.config.cwd,
    )
    .await;
    // Rebuild chat display from session using the adapter
    let adapter = crate::session::SessionDisplayAdapter::new(app.config.tool_output_expanded);
    app.chat.chat_messages = adapter.build_messages(app.session.session_store.entries());
    // The message list was fully replaced — drop all cached heights.
    app.chat.heights.invalidate_all();
    // Resumed session — the next outgoing prefix legitimately differs from
    // whatever the guard saw last, so reset the baseline. The text-echo
    // detector window is per-task: a resumed session starts fresh.
    app.session.reset_history_guard();
    app.text_loop_detector.reset();
    // `llamacpp`: refresh the model list on resume so the status bar's loaded
    // icon reflects the server's current state. Best-effort; silent on failure.
    app.spawn_model_fetch(true);
    app.modal.state = AppState::Idle;
    app.chat.auto_scroll = true;
    Ok(())
}

/// Handler for the session select modal.
#[derive(Debug)]
pub struct SessionSelectHandler;

#[async_trait(?Send)]
impl KeyHandler for SessionSelectHandler {
    async fn handle(
        &self,
        app: &mut App,
        key: &KeyEvent,
        _terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    ) -> anyhow::Result<bool> {
        // 1. State transitions
        let mut transitions = StateTransitionLayer::new()
            .with_enter(Box::new(|app| {
                // `do_load_session` is async (rebuilds the hook registry via
                // `spawn_blocking`); the enter callback is sync, so drive the
                // future to completion with `block_in_place`. CONTRACT:
                // `block_in_place` requires a multi-thread runtime worker
                // thread — the app's `#[tokio::main]` provides one. A
                // current-thread runtime (e.g. a bare `#[tokio::test]`) would
                // panic here, and `App` is not `Send` (it holds the animation
                // context's `Rc`/`dyn Shader`), so a scoped-thread bridge is
                // not an option (review pass 8, M-2). The debug assertion
                // below catches that misuse in debug/test builds.
                debug_assert!(
                    matches!(
                        tokio::runtime::Handle::current().runtime_flavor(),
                        tokio::runtime::RuntimeFlavor::MultiThread
                    ),
                    "session-select enter callback requires a multi-thread runtime (block_in_place)"
                );
                let fut = do_load_session(app);
                // Restore the error handling (review pass 6, M-1): a failed
                // load must surface as a log line + user message, not vanish.
                if let Err(e) =
                    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fut))
                {
                    tracing::error!("Failed to load session: {e}");
                    app.add_system_message(&format!("Failed to load session: {e}"));
                }
                TransitionAction::None
            }))
            .with_esc(Box::new(|app| {
                app.modal.state = AppState::Idle;
                app.add_system_message("Session selection cancelled.");
                app.chat.auto_scroll = true;
            }));

        if let Some(action) = transitions.handle(app, key) {
            match action {
                TransitionAction::Send => unreachable!("SessionSelect never sends"),
                TransitionAction::RunTurnWithInput(_) => unreachable!("SessionSelect never runs turn with input"),
                TransitionAction::None => return Ok(false),
            }
        }

        // 2. Navigation
        let mut navigation = NavigationLayer::new(
            Box::new(|app| app.modal.session_select_matches.len()),
            Box::new(|app| app.modal.session_select_index),
            Box::new(|app, idx| {
                app.modal.session_select_index = idx;
            }),
        );

        if navigation.handle(app, key)? {
            return Ok(false);
        }

        Ok(false)
    }
}
