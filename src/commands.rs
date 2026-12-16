//! Command palette execution — handles slash commands and Ctrl+G menu actions.
//!
//! Maps palette command IDs to their handlers: session management (new, compact,
//! resume), display toggles (thinking, reasoning), model switching, and quit.

use ratatui::Terminal;
use ratatui::backend::Backend;

use crate::config::Config;
use crate::session::SessionStore;
use crate::tui::{App, AppState};

use super::turn::run_turn_with_input;

/// Execute a command from the command palette (Ctrl+G).
///
/// Each palette command acts directly on the app state.
///
/// # Errors
///
/// - Session persistence errors (file I/O).
/// - Provider build errors (`"model"` and `"compact"` arms).
/// - Config persistence errors on toggle arms (`"thinking"`, `"tool_output"`,
///   `"hook_mode"`).
pub async fn execute_palette_command<B: Backend>(
    app: &mut App,
    cmd_id: &str,
    terminal: &mut Terminal<B>,
) -> anyhow::Result<bool>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    match cmd_id {
        "new" => {
            // Guarded: a finished compaction plan applied to the replaced
            // store would corrupt the new session (see `apply_compaction`).
            // Idempotent: replacing an empty store and zeroing already-zero
            // usage are harmless no-ops, so /new always leaves a fresh state.
            if app.compaction_task.is_some() {
                app.notify_compaction_in_progress();
            } else {
                app.session.session_store = SessionStore::new(&app.config.cwd);
                app.chat.chat_messages.clear();
                // Content replaced at a possibly-equal length: the length
                // resync cannot detect it, so invalidate every cached height.
                app.chat.heights.invalidate_all();
                app.active_skills.clear();
                // No skills active — the registry is directory hooks only.
                app.config.hook_registry = crate::hooks::rebuild_hook_registry(
                    &app.config.skills,
                    &app.active_skills,
                    &Config::config_dir(),
                    &app.config.cwd,
                )
                .await;
                app.session.reset_for_new_session();
                app.text_loop_detector.reset();
            }
        }
        "resume" => {
            // Guarded: a finished compaction plan must not be applied to
            // the resumed session's store.
            if app.compaction_task.is_some() {
                app.notify_compaction_in_progress();
            } else {
                app.modal.session_select_matches = app.list_sessions()?;
                if app.modal.session_select_matches.is_empty() {
                    app.add_system_message("No sessions found. Send a message to create one.");
                    app.chat.auto_scroll = true;
                } else {
                    app.modal.session_select_index = 0;
                    app.modal.state = AppState::SessionSelect;
                }
            }
        }
        "quit" | "q" => {
            return Ok(true);
        }
        "compact" => {
            return execute_compact(app, None).await;
        }
        "help" | "h" => {
            app.modal.state = AppState::HelpPopup;
        }
        "model" => {
            // Open the model select popup.
            // `openai`: union configured + discovered models (existing behavior).
            // `llamacpp`: the list is exactly the discovered models (no config
            // union); the fetch also refreshes the live model's loaded/vision/ctx.
            let provider = crate::agent::build_provider(&app.config.config)
                .map_err(|e| anyhow::anyhow!("Failed to build provider: {e}"))?;
            let discovered = match provider.list_models().await {
                Ok(models) => models,
                Err(e) => {
                    // Review L-30: surface the error instead of silently
                    // replacing it with an empty list.
                    tracing::warn!("Failed to fetch models from provider: {e}");
                    app.add_system_message(&format!("Failed to fetch models from provider: {e}"));
                    // Skip the "No models available" message — the fetch error
                    // is already surfaced above.
                    app.chat.auto_scroll = true;
                    return Ok(true);
                }
            };

            let is_llamacpp = matches!(
                app.config.config.provider.settings,
                crate::provider::ProviderSettings::LlamaCpp(_)
            );

            let models: Vec<String> = if is_llamacpp {
                // Store the discovered list and re-resolve the current model's
                // attributes (keep the active model; the picker shows exactly
                // what the server reports).
                app.config.discovered_models = discovered.clone();
                if let Some((ctx, vision, loaded)) =
                    app.config.resolve_discovered(&app.config.model_name)
                {
                    app.config.context_window = ctx;
                    app.config.vision = vision;
                    app.config.loaded = loaded;
                }
                discovered.iter().map(|m| m.name.clone()).collect()
            } else {
                let mut models: Vec<String> = app
                    .config
                    .config
                    .provider
                    .models
                    .iter()
                    .map(|m| m.name.clone())
                    .collect();

                // Merge newly discovered models into config and the picker list.
                for dm in &discovered {
                    if !models.contains(&dm.name) {
                        models.push(dm.name.clone());
                        app.config
                            .config
                            .provider
                            .models
                            .push(crate::config::ModelConfig {
                                name: dm.name.clone(),
                                context_window: dm.context_length.unwrap_or(32768),
                                vision: true,
                            });
                    }
                }
                models
            };

            if models.is_empty() {
                app.add_system_message("No models available. Add models to your config.");
                app.chat.auto_scroll = true;
            } else {
                app.modal.model_select_models = models;
                // Pre-select the current model
                app.modal.model_select_index = app
                    .modal
                    .model_select_models
                    .iter()
                    .position(|m| m == &app.config.model_name)
                    .unwrap_or(0);
                app.modal.model_select_scroll_offset = 0;
                app.modal.state = AppState::ModelSelect;
            }
        }
        "themes" => {
            // Rescan theme entries from disk (built-ins first, then user
            // themes sorted by filename) so dropping a file in and reopening
            // shows it. Pre-select the active theme.
            let entries = crate::themes::load_all_themes(&crate::config::Config::config_dir());
            app.modal.theme_entries = entries;
            // Pre-select the stored theme, but only if it is selectable; a
            // stored name whose file later failed validation would otherwise
            // open the dialog on an unselectable ✗ row where Enter no-ops.
            let stored = app.config.config.ui.theme.as_deref().unwrap_or("");
            app.modal.theme_index = app
                .modal
                .theme_entries
                .iter()
                .position(|e| e.name == stored && e.is_selectable())
                .unwrap_or(0);
            app.modal.state = AppState::ThemeDialog;
        }
        "clear" => {
            app.clear_chat();
        }
        "init" => {
            // Guard before adding the user message — a blocked turn must
            // not leave an orphaned chat message.
            if app.compaction_task.is_some() {
                app.notify_compaction_in_progress();
            } else {
                app.add_user_message(crate::agents_md::GENERATE_CHAT_MESSAGE);
                let prompt = crate::agents_md::GENERATE_PROMPT.to_string();
                return run_turn_with_input(app, prompt, None, app.active_skills.clone(), terminal)
                    .await;
            }
        }
        // Toggle commands — act directly and persist
        "toggle_thinking" => {
            app.config.thinking_display = app.config.thinking_display.toggle();
            app.chat.auto_scroll = true;
            app.save_config()?;
        }
        "toggle_tool_output" => {
            app.toggle_all_tool_output();
            app.save_config()?;
        }
        "toggle_hook_mode" => {
            app.config.hook_display = app.config.hook_display.toggle();
            app.save_config()?;
        }
        "reload_hooks" => {
            // Rebuild from directory hooks plus the currently active skills so
            // skill hooks survive a reload (activation-scoped firing).
            app.config.hook_registry = crate::hooks::rebuild_hook_registry(
                &app.config.skills,
                &app.active_skills,
                &Config::config_dir(),
                &app.config.cwd,
            )
            .await;
            app.add_system_message(&format!(
                "Hooks reloaded: {} active",
                app.config.hook_registry.total_count()
            ));
            app.chat.auto_scroll = true;
        }
        "token_stats" => {
            let cwd = app.config.cwd.clone();
            app.token_stats_task = Some(tokio::task::spawn_blocking(move || {
                super::tui::token_stats::compute_project_stats(&cwd)
            }));
            app.modal.state = AppState::TokenStatsDialog;
        }
        _ => {
            app.add_system_message(&format!("Unknown command: {cmd_id}"));
            app.chat.auto_scroll = true;
        }
    }
    Ok(false)
}

/// Execute a manual compaction with an optional `keep` (number of user turns
/// to keep). `None` uses the strategy's default (smart-keep for VCC, ignored
/// by LLM). `Some(0)` compacts everything. Spawns the task in the background
/// and returns immediately so the main loop can redraw with the sweep animation.
///
/// # Errors
///
/// - Provider build errors.
pub async fn execute_compact(app: &mut App, keep: Option<usize>) -> anyhow::Result<bool> {
    if app.compaction_task.is_some() {
        app.notify_compaction_in_progress();
        return Ok(false);
    }
    if !app.session.session_store.has_active_session() {
        app.add_system_message("No active session to compact.");
        app.chat.auto_scroll = true;
        return Ok(false);
    }

    // Build the provider BEFORE any state change: a build failure must not
    // leave a phantom `Compacting` state or a misleading transcript message
    // (review finding H-2 in the M-20 fix review).
    let entries = app.session.session_store.entries().to_vec();
    let live_config = app.config.live_config();
    let engine = crate::session::CompactionEngine::from_config(&live_config);
    let provider = crate::agent::build_provider(&live_config)?;

    // Close the prompt/palette, show "Compacting..." message, and spawn the
    // strategy's compute task in the background.
    app.modal.state = AppState::Compacting;
    app.add_system_message("Compacting session context...");
    app.chat.auto_scroll = true;

    let config = live_config;
    let cwd = app.config.cwd.clone();
    let skills = app.config.skills.clone();

    // Manual compaction — the PostCompact hook reports trigger = "manual".
    app.compaction_trigger = "manual";
    app.compaction_task = Some(tokio::spawn(async move {
        engine
            .compute_compaction(provider, config, entries, cwd, skills, keep)
            .await
    }));
    Ok(false)
}

/// Get the description for a palette command, including dynamic state info for toggles.
///
/// For toggle commands, appends `[current → next]` to the description.
#[must_use]
pub fn get_palette_command_description(id: &str, app: &App) -> String {
    match id {
        "toggle_thinking" => {
            format!(
                "Toggle thinking display {}",
                app.config.thinking_display.palette_mode_display()
            )
        }
        "toggle_tool_output" => {
            let current = if app.config.tool_output_expanded {
                "expanded"
            } else {
                "collapsed"
            };
            let next = if app.config.tool_output_expanded {
                "collapsed"
            } else {
                "expanded"
            };
            format!("Toggle tool output [{current} → {next}]")
        }
        "toggle_hook_mode" => {
            format!(
                "Toggle hook display {}",
                app.config.hook_display.palette_mode_display()
            )
        }
        _ => {
            // Static description from PaletteCommand
            crate::tui::editor::get_palette_commands()
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.description.to_string())
                .unwrap_or_default()
        }
    }
}
