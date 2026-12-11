# Code Review — 2026-12-07 (pre-release)

- **Scope mode**: Project (whole workspace)
- **Scope target**: `respondami` workspace — main crate + `ratatui-widgets` + `ratatui-md`
- **Languages detected**: Rust (edition 2024)
- **Files in scope**: 226 `.rs` files — 62,328 LOC (37,185 non-test / 25,143 test)
- **Focus**: Pre-release health check ahead of the release after 0.3.0 (HEAD is 48 commits past tag `0.3.0`): potential issues, correctness, code quality
- **Methodology**: review skill, five passes. Pass 0 (project understanding), Pass 3 (dependency audit), and release-gate baselines (`cargo clippy --all-targets --all-features`, `cargo test --workspace`, `cargo audit`) run by the orchestrator. Passes 1/2/4 (correctness, quality, guideline compliance) run per-area by review subagents across 7 areas, then consolidated, deduplicated, and re-verified by the orchestrator. Test files are in scope at reduced scrutiny (real defects only). Clippy-enforced rules are out of scope (tooling precedence).
- **Status**: ✅ complete

## Findings

IDs are globally sequential within each severity group. The area each finding came from (agent-core, provider-tools, session, support, tui-state, tui-messages/editor, widget crates) is evident from its `Location` paths.

### Critical

_(none)_

<!-- ANCHOR-C -->

### High

### [H-1] Subagent compaction entries hijack the main compaction's live window — silent loss of unsummarized main history
- **Location**: `src/session/compaction/vcc/cut.rs:39-58` — `find_live_start` (also consumed by `vcc.rs:159`, `llm.rs:41`, applied by `manager.rs` `apply_compaction`)
- **Issue**: `find_live_start` uses `rposition(|e| matches!(e, SessionEntry::Compaction { .. }))` with no `subagent_id: None` filter. Subagent transcript compactions (`apply_subagent_compaction`) write tagged `Compaction { subagent_id: Some(..) }` entries into the *same* session JSONL. When the newest Compaction entry is a subagent's, the main compaction's live window starts at the subagent compaction's `first_kept_entry_id` — an index *inside the subagent entry block*. VCC then compacts the prefix `[live_start, cut_index)`, and `apply_compaction` rewrites the file as `[header, compaction, entries[cut_index..]]` — dropping every main-conversation entry before `cut_index` (including real user/assistant history predating the subagent run) that the summary never covered.
- **Why it matters**: Silent data loss of main conversation history after any session where (a) a subagent ran, (b) its context was compacted (shipped feature), and (c) the main session later compacts before another main compaction occurs. The lost messages are gone from the JSONL. The LLM path shares `find_live_start`, but its `serialize_for_summary(&entries, cut_index)` covers `[0, cut_index)`, so the LLM summary still covers the dropped prefix — its exposure is mis-anchored cut points (over-compaction or MIN_KEEP_MESSAGES rejection), not data loss.
- **Suggested fix**: Filter to main-thread compactions: `rposition(|e| matches!(e, SessionEntry::Compaction { subagent_id: None, .. }))` in `find_live_start`; add the same filter to both `previous_summary` searches (see M-13). Add a regression test: main entries → subagent block → subagent compaction → more main entries → VCC compute → assert pre-subagent main entries survive in the kept tail.
- **Verified**: ✓ Orchestrator traced the full call path — `CompactionEngine::perform` (compaction.rs:206) passes `session.entries().to_vec()` (all entries, subagent-tagged included) → `VccCompaction::compute` (vcc.rs:143) calls `cut::find_live_start(&entries)` → rposition matches the tagged subagent Compaction → `entries.iter().position(|e| e.id() == kept_id)` resolves inside the subagent block → prefix excludes earlier main entries → `SessionStore::apply_compaction` keeps only `[header, compaction, entries[cut..]]`. Reachable via normal subagent use + auto-compaction.
- **Status**: fixed in 303a615 — `find_live_start` now filters `subagent_id: None`; regression tests `live_start_ignores_subagent_compaction` (cut_tests) and `vcc_compute_with_subagent_compaction_keeps_main_history` (vcc_tests).

### [H-2] F1/Ctrl+G unconditionally overwrite working states — kills agent cancellation mid-turn and aborts in-flight compaction
- **Location**: `src/key_handler/layers/streaming_ui.rs:26-30` (F1 arm), `src/key_handler/idle.rs:36-42` (Ctrl+G callback); traced via `src/tui/app.rs:313-321` (`is_working`), `src/tui/app.rs:325-335` (`is_modal` — Compacting not included), `src/tui/app.rs:786-788` (`current_handler` maps Compacting→Idle), `src/lib.rs:290-306` (compaction abort branch), `src/turn.rs:679` (forced Idle at turn end), `src/agent_events.rs:887-899` (cancel gate)
- **Issue**: The F1 arm sets `app.modal.state = AppState::HelpPopup` with no check of the current state, and the module doc claims these shortcuts "don't … modify any state that would interfere with LLM work" — but `modal.state` *is* the LLM-interference surface:
  - **During Streaming/ToolExec/Subagent**: `is_working()` matches only Streaming/ToolExec/Subagent/Compacting, so once F1 flips state to HelpPopup, the streaming loop's cancel arms (`_ if app.is_working() && (Esc || Ctrl+C)`) stop matching. Esc/Ctrl+C then fall through to `_ => {}` and **cooperative cancellation is dead for the remainder of the turn**. The activity animation also stops and the status bar shows "Ready" while the agent is still running. At turn end, `launch_agent_turn` force-sets `AppState::Idle`, so the help popup vanishes on its own.
  - **During Compacting**: `lib.rs:290` captures `was_compacting`, then the abort branch (`lib.rs:299-306`) fires on *any* state change away from Compacting. F1 (via ModalLayer, which does not block Compacting since it isn't in `is_modal()`) sets HelpPopup → the branch **aborts the background compaction task, rolls back the pending turn, and prints "Compaction cancelled."** — the user only wanted help. Ctrl+G does the same via the Idle handler's callback (Compacting maps to Idle; Ctrl+G sets CommandPalette → same abort branch).
- **Why it matters**: Two documented shortcuts (F1 "Help", Ctrl+G "Palette" — both listed in the help popup) become destructive: mid-turn they disable the only user-initiated cancel path (Esc/Ctrl+C), and mid-compaction they silently kill the compaction and roll back the deferred turn. Aggravator: the streaming loop has **no Ctrl+D arm** (see M-2), so after F1 mid-turn the user cannot quit either — stuck until the turn ends naturally.
- **Suggested fix**: Make the F1 arm state-aware: record the overridden state and restore it in `help_popup.rs` on Esc instead of hard-coding Idle; alternatively refuse F1 while `is_working()` or Compacting. For the compaction abort, the guard in `lib.rs` should key off the pressed key (Esc/Ctrl+C) rather than inferring cancel from a state change.
- **Verified**: ✓ Orchestrator re-verified against source — F1 arm sets HelpPopup unconditionally (streaming_ui.rs:26-29); `is_working()` excludes HelpPopup (app.rs:313-321); cancel gate requires `is_working()` and otherwise falls through (agent_events.rs:887-899); `is_modal()` does not include Compacting (app.rs:325-335), so ModalLayer lets F1 through during Compacting (modal.rs:44-52); lib.rs abort branch keys off state change, not the key (lib.rs:290-306, read in full this session).
- **Status**: fixed in 727619b — F1 refuses while `is_working()` (streaming_ui.rs); Ctrl+G refuses while Compacting (idle.rs `ctrl_g_callback`); regression tests `f1_refused_while_streaming`/`f1_refused_while_compacting`/`f1_refused_while_tool_exec` (streaming_ui_tests) and `ctrl_g_refused_while_compacting`/`ctrl_g_opens_palette_when_idle` (idle_tests).

### [H-3] Autocomplete key handling ignores the app state — steals keys and edits the input buffer while the help popup is open
- **Location**: `src/key_handler/mod.rs:176-184` (step 4 runs unconditionally), `src/key_handler/mod.rs:186-233` (`handle_autocomplete`; doc claims "Only active in Idle state" — the code never checks state), entry point `src/key_handler/layers/streaming_ui.rs:26-30` (F1 does not clear `autocomplete_mode`), `src/tui/autocomplete.rs:65-75` (file Enter/Tab splice a path into the buffer), `src/tui/autocomplete.rs:219-225` (skill Enter/Tab overwrite the whole buffer)
- **Issue**: `handle_key_event` runs autocomplete handling (step 4) before the state handler (step 5) for **every** state, contradicting its own doc comment. F1 from Idle with a live `@`/`/` popup opens HelpPopup but leaves `autocomplete_mode` set. From then on every key is consumed by the *invisible* autocomplete handler while the help popup is on screen: file mode Enter/Tab splices the selected path into the input buffer (silent draft mutation); the first Esc closes the autocomplete, not the help popup. Asymmetry: the file branch guards `!matches.is_empty()` but the skill branch does not — on a zero-skill install, typing `/` creates an empty Skill popup whose handler **eats every key** (Enter is consumed *instead of sending the message*, even in Idle).
- **Why it matters**: Reachable through a documented shortcut (F1 help) in ordinary use: open help mid-`@`-query → press Enter → a file path is spliced into the draft with no visible cause. The zero-skill Enter-eating means a user who types `/…` and presses Enter gets no send on a fresh install. Key theft with destructive buffer mutation is exactly the class of bug the "only in Idle" doc says cannot happen.
- **Suggested fix**: Gate step 4 on `app.modal.state == AppState::Idle` (matching the doc), or clear `autocomplete_mode` on any state transition (F1 arm included). Add the `!matches.is_empty()` guard to the skill branch for parity.
- **Verified**: ✓ Orchestrator re-verified against source — step 4 calls `handle_autocomplete(app, key)?` with no state check while its doc says "Only active in Idle state" (mod.rs:176-190, read in full); the Skill match arm has no empty guard while the File arm has `if !matches.is_empty()` (mod.rs:191-215); the F1 arm in streaming_ui.rs sets only `modal.state` — `autocomplete_mode` untouched.
- **Status**: fixed in 727619b — `handle_autocomplete` now gates on `AppState::Idle` (moved inside the fn, `pub(crate)`) and the skill branch has the `!matches.is_empty()` guard; regression tests `autocomplete_not_handled_outside_idle`/`empty_skill_popup_does_not_eat_enter`/`skill_popup_still_works_in_idle` (mod_tests).

### [M-1] Phantom skill activation: false confirmation + agent/TUI contract mismatch
- **Location**: `src/agent/mod.rs:822-828` (unconditional `SkillActivation` event), `src/agent/mod.rs:843-860` (`activate_skill` result — no else branch); `src/agent_events.rs:944-950` (`handle_skill_activation_event`)
- **Issue**: When the model calls `activate_skill` with a name that is not in `ctx.skills`: (1) the `SkillActivation` event is sent to the TUI **before** any existence check (mod.rs:822-828); (2) the tool result defaults to `"Skill '{name}' activated."` — the `if let Some(skill)` at mod.rs:845 has no else branch, so the model gets a false confirmation with no skill body and no error; (3) the TUI handler inserts the phantom name into `app.active_skills` unconditionally (agent_events.rs:945) and persists it to the session header via `add_activated_skill` (950), registering hooks only when found (946-948). The agent side explicitly tracks only confirmed skills while the TUI side tracks unconditionally — the two modules disagree on what "activated" means.
- **Why it matters**: Model hallucinations of skill names do occur in practice. The model then believes the skill's instructions are in context and proceeds as if guided by them (they were never injected); the phantom name pollutes the session header (which drives compaction re-injection and resume), the TUI's active-skills state, and any status indicator — surviving across restarts.
- **Suggested fix**: Validate existence first. If the skill is not found, return an error tool result (`"Error: skill 'x' not found. Available skills: ..."`) and do not send `SkillActivation`. In `handle_skill_activation_event`, only insert into `active_skills` when the name matches `config.skills` (or make the agent the single source of truth and have the TUI trust the validated event).

### [M-2] "Ctrl+D to force quit" is unreachable during streaming
- **Location**: `src/agent_events.rs:896` (the message), `src/agent_events.rs:844-925` (inner key loop — no `Ctrl+D` arm; falls through `_ => {}` at 908/925); `Ctrl+D` is handled only in `src/key_handler/global.rs:24`, which the main loop never reaches while `process_agent_events` blocks it
- **Issue**: When Esc is pressed during an agent turn, the TUI shows `"Cancelling... (Ctrl+D to force quit)"` (agent_events.rs:896). But while `process_agent_events` runs, the main loop is blocked inside it; only the inner key handler processes input, and it handles PageUp/PageDown/Esc/Ctrl+C/UI shortcuts — not Ctrl+D. The global Ctrl+D handler runs only between main-loop iterations, i.e. never during streaming.
- **Why it matters**: If a turn resists cooperative cancellation (a tool that ignores `CancelGuard`, or a long retry backoff — see M-4), the user follows the on-screen instruction and presses Ctrl+D: nothing happens. The only remaining escapes are waiting it out or killing the process from another terminal. The promise on screen is dead.
- **Suggested fix**: Handle Ctrl+D in the inner key loop: abort the agent task (`agent_handle.abort()`), tear down the terminal, and return `quit = true` from `process_agent_events`. Alternatively, remove the promise from the message.

### [M-3] Agent-task panic silently kills the turn — no user feedback
- **Location**: `src/agent_events.rs:824-833` (`Ok(None)` arm — sets `done = true` with no message when no compaction is pending), `src/agent_events.rs:931-934` (`let _ = tokio::time::timeout(5s, agent_handle).await` — `JoinError` discarded)
- **Issue**: If the agent task panics, its `tx` senders drop; the consumer's `Ok(None)` arm (no pending compaction) just sets `done = true`, and `launch_agent_turn` returns the app to Idle. No system message, no error event, no visual distinction from a quiet model. The 5-second join at 934 discards the `JoinError` entirely. The panic is only written to the log file by the panic hook.
- **Why it matters**: The user sees streaming stop and the spinner disappear with partial output and zero indication that the turn crashed — error swallowing on exactly the path that exists because the agent task is untrusted, bug-prone code. During a pre-release period with real bug risk, crash-turned-silent-death will be misread as "the model finished".
- **Suggested fix**: In the `Ok(None)` arm, inspect the finished `agent_handle` (e.g. `agent_handle.is_panicked()` / await it and match on `JoinError`) and add a system message such as `"Agent crashed: {panic}"` before returning; surface non-`Ok` join results at line 934 instead of `let _ =`.

### [M-4] Retry backoff sleep is not abortable — contrary to its own documentation
- **Location**: `src/agent/mod.rs:1912` (doc: "Sleeps with exponential backoff (abortable via `cancel_rx`)"), `src/agent/mod.rs:1967-1975` (plain `tokio::time::sleep(delay).await`; cancellation only checked **after** the sleep)
- **Issue**: `handle_retry` documents the backoff sleep as abortable via `cancel_rx`, but the code sleeps unconditionally and checks `*cancel_rx.borrow()` only once the sleep completes. The delay is exponential from `base_delay_ms`, or the server-provided `retry_after` on 429/503 — which can be 60+ seconds.
- **Why it matters**: During rate-limit backoff the turn ignores Esc for the whole delay: the UI shows "Cancelling..." (agent_events.rs:896) while the agent sleeps; the user has no way to cut it short (Ctrl+D is also dead — M-2). Documentation staliness ("abortable") masks the behavior from future maintainers.
- **Suggested fix**: `tokio::select! { _ = tokio::time::sleep(delay) => {}, _ = cancel_rx.changed() => { let _ = tx.send(AgentEvent::Done(Err(AbortReason::UserCancelled))).await; return false; } }` — and fix the doc comment either way.

### [M-5] Tautological / empty tests claim regression coverage they do not provide
- **Location**: `src/agent_events_tests.rs:97` (`drain_pending_events_processes_all_event_types`); `src/agent/mod_tests.rs:292` (`hook_registry_blocks_pre_tool_use` — empty body), `src/agent/mod_tests.rs:301` (`agent_loop_rejects_empty_response`), `src/agent/mod_tests.rs:331` (`scroll_to_bottom_on_all_exit_paths_logic`)
- **Issue**: None of these four tests executes production code. The drain test re-implements the drain loop inside the test and only feeds event types it already handles — it cannot catch a production regression (e.g. the `include_usage = false` bug its doc comment references would still pass). `hook_registry_blocks_pre_tool_use` is a comment-only empty function. `agent_loop_rejects_empty_response` re-states the condition in the test body (and its premise is stale — production *retries* empty responses with backoff). `scroll_to_bottom_on_all_exit_paths_logic` asserts `!false`/`!true` tautologies without calling `process_agent_events`.
- **Why it matters**: Four "regression" tests pass even if every behavior they name is broken — false confidence going into release, and inflated coverage metrics.
- **Suggested fix**: Delete the three vacuous `mod_tests.rs` tests or replace them with real ones: call `App::drain_pending_events` with a prepared `App` and a channel pre-loaded with all event types and assert on observable side effects; test hook blocking through the registry API; test the empty-response retry path via `run_agent_with_snapshot_with_provider` with a stub provider.

### [M-6] Read tool loads the entire file into memory before applying limits
- **Location**: `src/tools/read.rs:88` — `ReadTool::execute` (`tokio::fs::read(&path).await`)
- **Issue**: `execute` reads the **whole** file before the line/byte limits (`MAX_LINES`/`MAX_BYTES`) are applied. No size pre-check (the `tokio::fs::metadata` call at `read.rs:80` only verifies existence). For a multi-GB file this allocates the entire file; for a special file that never reaches EOF (`/dev/zero`, a FIFO) it allocates until OOM. `String::from_utf8_lossy(&bytes).to_string()` and `content.lines().collect()` add further full-size copies.
- **Why it matters**: A model asked to read a path that happens to be huge (or a device file) can OOM the TUI. The tool is general-purpose (any path), so the trigger is one bad `path` argument away.
- **Suggested fix**: Check `metadata.len()` after the existence check and reject (or stream) files above a generous threshold; better, stream with `tokio::io::BufReader` and stop once `MAX_LINES`/`MAX_BYTES` is reached.

### [M-7] BMP detection uses a 2-byte magic — text files starting with "BM" become unreadable
- **Location**: `src/image.rs:74` — `sniff_mime` (`bytes.starts_with(b"BM")`); consumed at `src/tools/read.rs:98-115`
- **Issue**: `sniff_mime` classifies any input beginning with the two bytes `BM` as `image/bmp` — the weakest magic in the chain (JPEG/PNG/GIF/WebP all use ≥4 distinctive bytes). When `read` sniffs a non-BMP file starting with `BM`, it takes the image branch (read.rs:98), `process_image` fails in the strict BMP decoder, and the tool returns a **hard error** (`read.rs:115`) instead of the file's text content. The text/binary path is never reached.
- **Why it matters**: Any text file whose first two bytes are `BM` cannot be read by the `read` tool at all — the model gets an opaque decode error and must fall back to `bash`. The sniff is irreversible once it matches.
- **Suggested fix**: Validate the BMP header beyond the 2-byte tag (plausible LE file size at bytes 2..6, reserved fields at 6..10), or on decode failure for a sniffed image fall back to the text/binary path instead of erroring.

### [M-8] Read tool silently ignores schema-valid float `offset`/`limit` (e.g. `5.0`)
- **Location**: `src/tools/read.rs:84-85` — `ReadTool::execute`; schema declares `"type": "number"` at `read.rs:42-43`
- **Issue**: `offset`/`limit` are parsed with `serde_json::Value::as_u64`, which returns `None` for any JSON **float**. The schema advertises `"number"`, so `{"offset": 5.0}` is schema-valid — but `as_u64` yields `None`, the offset is silently dropped, and the read starts at line 1 instead of line 5. Same for `limit: 10.0` → falls back to `MAX_LINES`.
- **Why it matters**: LLMs frequently emit `5.0`/`10.0` for `number`-typed fields. The model receives completely wrong content with **no error feedback**, so it cannot detect or correct the mistake.
- **Suggested fix**: Accept integral floats (`as_u64().or_else(|| v.as_f64().and_then(|f| if f.fract() == 0.0 && f >= 0.0 { Some(f as u64) } else { None }))`); optionally reject non-integral floats with a clear error. (`bash.rs` already does the right thing for `timeout` via `as_f64`.)

### [M-9] SSE in-stream error detection misses the standard nested `{"error":{"message":…}}` shape
- **Location**: `src/provider/sse.rs:303-309` — `parse_sse_stream`; remaining-buffer path at `sse.rs:330-338`
- **Issue**: When a provider sends an error JSON in an SSE `data:` line, the code only inspects the **top-level** `message` field. The OpenAI-standard error shape nests it (`{"error":{"message":"…"}}`): `get("message")` returns `None`, and the line falls through to `serde_json::from_str::<SseChunk>` — which succeeds (serde ignores the unknown `error` field) — so nothing is dispatched. The error is silently swallowed; the stream ends with `chunks_received == 0` and the caller sees `EmptyResponse` (retryable). The remaining-buffer path doesn't even attempt the overflow check.
- **Why it matters**: A context-overflow error delivered in-band (the exact scenario the comment at sse.rs:301 anticipates) is misclassified as a retryable empty response. The agent retries the **same overflowing prompt**, burns the retry budget instead of triggering compaction (`ContextOverflow` is the signal that routes to compaction).
- **Suggested fix**: Check both shapes (`error_obj.get("message").or_else(|| error_obj.get("error").and_then(|e| e.get("message")))`), apply the same check to the remaining-buffer path, and prefer structured `error.type` detection via the existing `is_context_overflow` logic.

### [M-10] `accumulate_tool_call` allocates unboundedly from a provider-controlled index
- **Location**: `src/provider/mod.rs:411-416` — `accumulate_tool_call`
- **Issue**: `let idx = delta.index as usize; while pending.len() <= idx { pending.push(…) }` grows the `pending` vector to `index + 1` slots with **no upper bound**. `delta.index` comes verbatim from the provider's SSE `tool_calls[].index`. A buggy or malicious server emitting a large index forces hundreds of millions of allocations → OOM/hang. The existing test only exercises index 2.
- **Why it matters**: Remote-triggerable resource exhaustion against any HTTP provider — one malformed response can exhaust memory before any tool call is validated.
- **Suggested fix**: Cap the index gap (clamp or reject indices beyond a sane bound such as the number of declared tools, or a hard ceiling like 64/256) and log dropped deltas.

### [M-11] `ping_inner` misclassifies every error as a network/connection failure
- **Location**: `src/provider/openai.rs:273-292` — `ping_inner` (error mapping at `openai.rs:288-291`)
- **Issue**: All errors are mapped to `ProviderError::Network(io::Error::new(ErrorKind::ConnectionRefused, e))`. HTTP 401 (bad API key), 404 (model not found), and 400 (bad request) are collapsed into "connection refused", discarding the async-openai `Api` error's status code and message.
- **Why it matters**: The startup endpoint check surfaces this as `LLM endpoint unreachable: … Connection refused`. A misconfigured key or wrong model name is reported as the server being down. It also marks the failure retryable (`Network(_) => true`), so a permanent config error is treated as transient.
- **Suggested fix**: Map by variant: `Error::Api(e)` → an `Http { status, body }` variant, `Error::Reqwest(_)` → `Network`. At minimum preserve the underlying message/status.

### [M-12] Inconsistent base-URL normalization: `/models` gets `/v1`, `/chat/completions` does not
- **Location**: `src/provider/openai.rs:130` — `stream_chat_inner` (`format!("{}/chat/completions", self.url)`); `complete_inner` via async-openai `api_base` (`openai.rs:71`); `fetch_models_body` via `models_endpoint_url` (`openai.rs:231`, `335-342`)
- **Issue**: `models_endpoint_url` appends `/v1` when absent, so model discovery hits `{url}/v1/models`. The chat paths use the raw base URL: streaming builds `{url}/chat/completions`, `complete_inner` passes `settings.url` straight to `with_api_base`. The two endpoints disagree on whether `/v1` is part of the base.
- **Why it matters**: For a base URL without `/v1` that expects `/v1` routing, model discovery **succeeds** while every chat request 404s — a working model list and a permanently broken chat. For `/v1`-suffixed URLs (llama.cpp/vLLM) both work, masking the inconsistency in the default configuration.
- **Suggested fix**: Normalize once in `from_settings` (store a canonical base) and use it for both chat and models; document the expected base-URL form.

### [M-13] `previous_summary` searches ignore `subagent_id` — subagent summaries bleed into the main summary
- **Location**: `src/session/compaction/vcc.rs:240-246` and `src/session/compaction/llm.rs:100-106` — `compute`
- **Issue**: Both strategies locate the previous summary with `entries.iter().rev().find_map(...)`, matching subagent-tagged compactions too. If a subagent's transcript compaction is the newest Compaction entry, its summary is treated as the main session's previous summary: VCC folds it in via `merge_previous`, and the LLM path's update-mode prompt instructs the model to "PRESERVE all existing information from the previous summary".
- **Why it matters**: The main session summary becomes contaminated with an unrelated subagent's transcript content — wrong goals, wrong files, wasted summary budget — for every subsequent compaction that merges it in.
- **Suggested fix**: Match `SessionEntry::Compaction { summary, subagent_id: None, .. }` in both searches.
- **Status**: fixed in 303a615 — both `previous_summary` searches (vcc.rs, llm.rs) filter `subagent_id: None`; regression test `vcc_compute_ignores_subagent_previous_summary` (vcc_tests).

### [M-14] `find_text_loop_cut_index` scans from session start — over-cut deletes legitimate work when the repeated text also occurred earlier
- **Location**: `src/session/manager.rs:117-141` — `find_text_loop_cut_index` (caller: `src/agent_events.rs:1042`)
- **Issue**: The text-echo detector is frequency-based, not consecutive-run-based (loop_detector.rs:12-15 — deliberate; intervening tool calls defeat run checks). The cut locator, however, scans from the *start* of the session for the first assistant message whose normalized text equals the repeat key, and cuts from the user message preceding it. If the repeated text also appeared once legitimately *before* the loop (e.g. a short "Done." produced early and later repeated when stuck), the cut lands before that first occurrence and deletes everything between it and the loop — including real work.
- **Why it matters**: Silent loss of a large middle stretch of the session under a plausible coincidence. The tool-call variant (`find_loop_cut_index`) is floor-anchored at the last user message and does not have this exposure; the text variant trades that safety for Stop-hook re-prompt handling without bounding the scan to the detection window.
- **Suggested fix**: Carry the loop's window start (or first in-window occurrence index) in `LoopReport` and cut from there; or scan backward from the session end for the first occurrence of a repeated *run*, falling back to the current start-scan only when the report indicates a re-prompt cycle.
- **Verified**: ✓ Orchestrator traced call path — `agent_events.rs:1036-1050` handles `LoopKind::TextEcho` by calling `find_text_loop_cut_index(&entries, &report.canonical_args)` on the full entry list; the detector fires on threshold-count within a sliding window (loop_detector.rs:32-46); `apply_loop_cut` rewrites the file keeping `entries[..cut_index]` — a cut anchored at a pre-loop occurrence drops the entire post-first-occurrence history.

### [M-15] `estimate_tokens_from_entries` (LLM path) doesn't exclude subagent usage
- **Location**: `src/session/compaction/llm.rs:158-172`
- **Issue**: Scans for the last Assistant message's `usage` with no `subagent_id: None` filter, unlike `SessionStore::estimate_context_tokens` which does filter. A subagent transcript message can supply `tokens_before`.
- **Why it matters**: `tokens_before` feeds compaction reporting and the stats dialog; the inconsistency between the two estimators makes compaction-trigger decisions harder to reason about.
- **Suggested fix**: Add `subagent_id: None` to the pattern, mirroring `SessionStore::estimate_context_tokens`.
- **Status**: fixed in 303a615 — `estimate_tokens_from_entries` filters `subagent_id: None`; regression test `estimate_tokens_from_entries_ignores_subagent_usage` (compaction_tests).

### [M-16] Logging promises "keeping 7 daily files" but retention is not implemented — rotated logs accumulate forever
- **Location**: `src/logging.rs:47` and `src/logging.rs:64-65` — `init` docs + `rolling::daily` call
- **Issue**: Both doc comments claim the appender keeps "7 daily files". `tracing_appender::rolling::daily()` builds without `max_log_files`, and pruning runs only `if let Some(max_files)` (verified in tracing-appender 0.2.5 source). Nothing else in the codebase prunes `.respondami/logs/`.
- **Why it matters**: One log file is added per day indefinitely — unbounded disk growth for long-lived installs, and a documented retention behavior that does not exist.
- **Suggested fix**: `RollingFileAppender::builder().rotation(Rotation::DAILY).filename_prefix(LOG_FILE).max_log_files(7).build(&log_dir)` — or correct the docs.

### [M-17] AGENTS.md describes the removed G2 hook-injection model and a non-existent EMA
- **Location**: `AGENTS.md` — "Skill Hooks (frontmatter `hooks:`)" section (model-context injection G2 paragraph) and file-map entry for `src/context/token_tracker.rs`
- **Issue**: AGENTS.md still documents that "`UserPromptSubmit` and `PreToolUse` stdout is tail-appended to the user message / tool result" and that PostToolUse stdout is "injected as a separate, salient `user` message… persisted via `SaveHookInstruction`" — all removed in `253e599` (shipped in 0.3.0); `SaveHookInstruction` no longer exists in `src/` (grep-confirmed) and the `hooks/mod.rs` header documents the side-effects-only model. The file map also describes `TokenRateTracker` as "EMA + provider correction" — no EMA exists in the code.
- **Why it matters**: AGENTS.md is injected into the model's context every session and is the canonical agent-memory document; it actively misinforms both the model and contributors about the hook→model boundary (a security-relevant contract) and the token-tracking architecture.
- **Suggested fix**: Rewrite the Skill Hooks section to the side-effects-only model (two exceptions: PreCompact stdout, blocked-hook reasons; `display_adapter.rs` frame parsing is backward-compat for old sessions only); drop the "EMA" claim or implement it.

### [M-18] Char arms without modifier guards swallow Ctrl+\<char\> as literal input (6 sites)
- **Location**: `src/key_handler/command_palette.rs:104-107`, `src/tui/autocomplete.rs:131-150`, `src/tui/autocomplete.rs:264-283`, `src/key_handler/layers/input.rs:74,126-160`, `src/key_handler/layers/navigation.rs:57-66`, `src/key_handler/compact_keep_prompt.rs:40`
- **Issue**: Only specific combos are guarded (autocomplete Ctrl+C/Ctrl+K/Ctrl+., idle `/` trigger checks `!CONTROL`), but the catch-all `Char(c)` arms accept any modifiers. Consequences: in the command palette, Ctrl+O/Ctrl+T type `o`/`t` into the filter; with a file popup open, Ctrl+G types `g`; in the main input, Ctrl+A/E/W/U insert literal letters at the cursor — corrupting drafts for muscle-memory users (Ctrl+W is the universal delete-word); Ctrl+K/J in lists navigate although Ctrl+K means "clear input" in Idle.
- **Why it matters**: Silent input corruption and broken promises for documented shortcuts, inconsistent with the guarded combos two lines above in the same match arms.
- **Suggested fix**: A shared `fn plain_char(key: &KeyEvent) -> Option<char>` helper returning `Some(c)` only when modifiers are NONE (plus SHIFT for uppercase), used by every `Char` arm.

### [M-19] Popup width arithmetic underflows when the chat area is narrower than 2 columns
- **Location**: `src/tui/layout.rs:1010-1013` (model-select popup: `.min(area.width)` then `popup_width as usize - 2`), `src/tui/layout.rs:454` (file-autocomplete popup: `(popup_width - 2).max(1)`, u16)
- **Issue**: Both popups clamp the minimum width to 40 then take `.min(area.width)`, so on a terminal of width ≤ 1, `popup_width` can be 0 or 1 and the subsequent `- 2` underflows: debug builds panic; release builds wrap to a huge value; the model-select path then computes `name_w` from the wrapped value → `" ".repeat(huge)` → allocation failure/abort.
- **Why it matters**: Crash-class at extreme resize (reachable via tmux/split resizing). Unconditional panic in debug builds, abort candidate in release.
- **Suggested fix**: `popup_width.saturating_sub(2).max(1)`, or early-return when `area.width < 20` (the file popup already early-returns on `popup_height < 2`; add the symmetric width guard).

### [M-20] `input_area_height` wraps text at the full terminal width while the editor renders at width−2
- **Location**: `src/tui/layout.rs:33-35` (`input_area_height` passes `app.ui.terminal_width`), `src/tui/layout.rs:90-95` (`terminal_width = area.width`, but `input_area_width = area.width - 2`), `src/tui/layout.rs:1209-1216` (input area inner rect is `width - 2`, handed to `EditorRenderer` which wraps at it)
- **Issue**: The input area's height is computed by wrapping the buffer at `terminal_width` (W), but the renderer wraps at the inner width (W−2). For lines whose display width falls in the mismatch band, the height calc counts one fewer visual line than the renderer produces → the input area is one row too short; the wrapped tail is hidden until the cursor moves onto it, and the window jumps at the boundary.
- **Why it matters**: Typing up to the wrap boundary (a very common motion) clips the line end and the input area flickers between 1 and 2 rows. The correct field (`input_area_width`) already exists and is used for cursor movement.
- **Suggested fix**: Pass `app.ui.input_area_width` at layout.rs:34 (one-word change).

### [M-21] Scroll state leaks across `/clear`, `/new`, and `/resume` — `pinned_scroll` silently disables auto-scroll re-arming
- **Location**: `src/tui/app.rs:648-650` (`clear_chat` resets no scroll fields), `src/tui/chat_state.rs:48-51`, `src/tui/app.rs:997-1002` (`maybe_auto_scroll` gated on `pinned_scroll`), `src/key_handler/session_select.rs:69` (resume sets `auto_scroll` but leaves `pinned_scroll`), traced: `src/commands.rs:40`, `src/event_loop.rs:203-254` + `src/agent_events.rs:100,137`
- **Issue**: If the user has scrolled up before `/clear` or `/new`, `auto_scroll=false` + `pinned_scroll=true` + a stale `scroll_offset` survive into the new conversation: streaming output grows below the viewport and the view stays pinned at the stale offset. Worse, the leaked `pinned_scroll=true` makes every `maybe_auto_scroll()` call a no-op — the compaction-completion and agent-error paths can no longer re-arm auto-follow for the rest of the session. `/resume` likewise never clears `pinned_scroll`.
- **Why it matters**: After `/clear` following a scroll-up, the user watches a frozen viewport while the new conversation streams elsewhere — an "app hung" presentation; the persistent leak then suppresses auto-follow on compaction/error paths indefinitely.
- **Suggested fix**: Reset all scroll state in `clear_chat()` (`scroll_offset = 0; auto_scroll = true; pinned_scroll = false; last_total_height = 0;` — the height-cache `invalidate_all` half is already fixed in `clear_chat`); clear `pinned_scroll` in `do_load_session`; route `/new` through `clear_chat()` (done — `commands.rs` now calls `clear_chat`).

### [M-22] `switch_model` doc claims the openai model selection is "(persisted)" — nothing is ever saved to disk
- **Location**: `src/tui/app.rs:800-808` (doc), `src/tui/app.rs:822-836` (openai branch mutates in-memory state only; no `save_config` in `switch_model` or any caller)
- **Issue**: The doc comment (and the misleadingly-named test `switch_model_openai_writes_config`) tell the maintainer that a model switch is persisted; the code never calls `save_config()`, so the selection reverts on restart. The sibling `llamacpp` branch explicitly documents "persists nothing" as intentional — the openai branch's "(persisted)" claim is the opposite.
- **Why it matters**: Users who pick a model via the popup reasonably expect it to stick across restarts; it silently doesn't.
- **Suggested fix**: Either persist (warn-on-failure like `toggle_mode`) or correct the doc to "live for this session only" and rename the test.

### [M-23] `ToolCallMessage::height` never counts the bash rtk meta line that render adds — bash card's last row clipped when rtk state flips
- **Location**: `src/tui/messages/tool_call/mod.rs:407-413` (`height`: bash meta hardcoded `None`) vs `:516-529` (`render_into`: meta `Some("(→ {command})")` when `!rtk_active && msg.rtk_original.is_some()`)
- **Issue**: For a bash call whose command was rewritten by rtk, the renderer shows a `(→ <rewritten>)` meta line only when `rtk_active` is false at render time; the height path always passes `meta: None` (its signature never receives `rtk_active`). Whenever the card is not collapsed, render produces exactly one row more than the cached height.
- **Why it matters**: If rtk availability or the config flips mid-session, every affected bash card renders one row taller than allocated → the meta line (or last output line) is silently clipped; the mismatch persists in the height cache until invalidated.
- **Suggested fix**: Resolve display target and meta at variant-construction time (store on `ToolCallVariant::Bash` like `Pending` stores its target) so `height` and `render_into` read the same fields; or thread `rtk_active` through `ChatMessage::height` and extend `CacheKey`.

### [M-24] Block cursor at the end of a full-width segment is drawn one column past the area and truncated away — cursor invisible at the wrap boundary
- **Location**: `src/tui/editor/renderer.rs:110-112` (`rest.is_empty()` → `Span::styled(" ", block_style)`), `:146-148` (`Paragraph` with no `.wrap()` → `LineTruncator`), `:48` (`wrap_width = area.width`)
- **Issue**: When the cursor sits at the end of a segment whose display width equals the wrap width, the cursor line is `segment + block-space` = `area.width + 1`; with no wrapping configured, `LineTruncator` drops the overflowing cell — the block cursor space is exactly the cell that gets cut.
- **Why it matters**: Reachable in ordinary use: typing a line that fills the inner width exactly (Latin at the wrap edge; CJK at even inner widths — width-2 chars fill 78-column interiors perfectly, so 39 CJK chars put the cursor in the dead state after every keystroke).
- **Suggested fix**: When `rest.is_empty()`, style the **last** character of `before` with `block_style` instead of pushing a space.

### [M-25] `cursor_backspace` documents a `# Panics` condition the code explicitly guards against
- **Location**: `src/tui/editor/cursor.rs:182-187` (doc `# Panics`) vs `:197` (`let Some(...) = prev_char_offset(...) else { return; };`)
- **Issue**: The canonical `# Panics` section claims a panic condition the implementation handles with an early `return`. The function cannot panic, so the section is actively misleading.
- **Suggested fix**: Delete the `# Panics` section (a one-line "no-ops when no previous character exists" suffices).
- **Guideline**: rust 03_documentation.md §M-CANONICAL-DOCS

### [M-26] "No clipping — `ScrollView` handles viewport" doc comments reference a widget that doesn't exist and a clipping behavior that doesn't exist
- **Location**: `src/tui/messages/mod.rs:99-101`, `src/tui/messages/assistant_message.rs:31`
- **Issue**: Both docs promise "Messages render in full (no clipping — `ScrollView` handles viewport)". There is no `ScrollView` anywhere in the workspace (grep: zero hits outside these comments), and clipping is precisely what happens: `ChatRenderer` renders each message into a temp buffer of exactly the cached height (messages/mod.rs:222-240). The comment states the opposite of the real contract and invites exactly the M-27/M-28/M-23 mistake.
- **Suggested fix**: Replace with the actual contract: "Renders into `area`, which the caller sizes to `height()`; rows beyond `area.height` are clipped — `height()` must never under-count." Fix both sites.

### [M-27] `normalize_list_markers` rewrites bullet glyphs inside code fences and indented code
- **Location**: `crates/ratatui-md/src/parsing.rs:42-61` — runs over every raw line before parsing, with no fence/indented-code tracking
- **Issue**: Lines inside fenced blocks beginning with •, ◦, ▪, ■, ●, ○, ◇, ▸ are rewritten to `- `; regular paragraph lines starting with such glyphs also become list items.
- **Why it matters**: LLM output frequently contains bullet lists inside code examples; those blocks render with corrupted content ("- " where the source says "•"). The rendered code no longer matches what the model produced.
- **Suggested fix**: Track fence state during normalization (toggle on `^\s*(`{3,}|~{3,})`, skip inside fences/indented code), or move normalization into the event loop.

### [M-28] A list item with two or more nested lists loses the text between them
- **Location**: `crates/ratatui-md/src/parsing.rs:177` — `last_item.text = Text::from(std::mem::take(&mut current_lines));` (Start(List) branch)
- **Issue**: The accumulated text is moved by **assignment**, overwriting text from an earlier nested list. The `End(Item)` handler at :244-250 explicitly uses `extend` "instead of replace" for the same hazard — Start(List) was not fixed. Legal CommonMark (`- A` / `  - sub1` / `  B` / `  - sub2`) renders "B" only; "A" disappears.
- **Why it matters**: Silent content loss in rendered assistant messages; LLMs do emit multi-list item bodies.
- **Suggested fix**: Mirror End(Item): `last_item.text.lines.extend(...)` instead of assignment; add a regression test.

### [M-29] Code spans inside links and links inside table cells break link rendering
- **Location**: `crates/ratatui-md/src/parsing.rs:381-390` (`Event::Code` never checks `in_link`), `:362-380` (`Event::Text` checks `in_table` before `in_link`), `End(Link)` fallback at :276-287
- **Issue**: (a) `` [`cargo`](url) `` — the code push goes to `current_spans` instead of `link_text`; `End(Link)` falls back to the URL → renders "url (url)" plus a stray code span. (b) `[text](url)` in a table cell: the label lands in the cell while `End(Link)` pushes "url (url)" into `current_spans` — outside the table.
- **Why it matters**: Both patterns occur in LLM markdown; output is visibly wrong (duplicated URL text, misplaced content).
- **Suggested fix**: In `Event::Code`, append styled code text to `link_text` when `in_link`; in `Event::Text`, check `in_link` before `in_table`.

### [M-30] `table::render` panics on ragged rows / empty headers with rows (public API)
- **Location**: `crates/ratatui-md/src/table.rs:118-124` — `header_wrapped[ci]` for `ci in 0..num_cols`, but `header_wrapped` holds only `min(headers.len(), num_cols)` entries
- **Issue**: Any row longer than `headers` — or empty headers with non-empty rows — indexes out of bounds. `MarkdownRenderer` cannot produce this (pulldown-cmark pads/drops cells), but `ContentBlock::Table`/`render_block` are public, and `height.rs` explicitly tolerates ragged rows (`row.iter().take(num_cols)`) — height and render disagree on the same input.
- **Why it matters**: Latent panic in the crate's public API; any direct consumer (or future parser change) can crash the TUI.
- **Suggested fix**: Build `header_wrapped` for exactly `num_cols` columns, defaulting missing headers to empty strings (mirroring the data-row handling).

### [M-31] Table cell wrapping splits CJK text by char count → columns overflow
- **Location**: `crates/ratatui-md/src/table.rs:14-35` — `wrap_text` chunks over-long words with `i += max_width` (char count, not display width)
- **Issue**: `max_width` is in display cells but chunks take `max_width` **chars**; for CJK (width 2/char) each chunk occupies double the column. CJK has no spaces, so any long cell goes through this path (a test codifies the char-chunk behavior).
- **Why it matters**: CJK table cells overflow their column: padding saturates at 0, the row exceeds `area.width`, borders/subsequent columns are cut — broken table rendering. Also disagrees with `height.rs::wrapped_line_count` (display-width based), so heights disagree too.
- **Suggested fix**: Chunk by display width (`chunk_width + ch.width() <= max_width`, wide char that doesn't fit goes on its own line) — matching `wrapped_line_count`.

### [M-32] Horizontal rule renders at half width ("─" is 1 cell, not 2)
- **Location**: `crates/ratatui-md/src/rule.rs:16-18` — comment claims "'─' is a wide character (2 cells)" and uses `num_chars = area.width.div_ceil(2)`
- **Issue**: U+2500 is East Asian Width Ambiguous; unicode-width 0.2 reports width 1, and ratatui's buffer treats it as 1. `div_ceil(width/2)` chars covers only half the area; the rest stays background fill.
- **Why it matters**: Every `---` rule in assistant output renders as a short dash line — a common markdown element, always visually wrong under the app's width model. (The `render_rule_width_10` test passes under both interpretations because it counts dash cells, not coverage.)
- **Suggested fix**: `let num_chars = area.width as usize;` Update the test to assert full coverage.

### [M-33] `AutocompletePopup::area()` can return a rect wider than the terminal; width measured in bytes
- **Location**: `crates/ratatui-widgets/src/autocomplete_popup.rs:227-268` — `popup_width = (longest + 2).clamp(min_width, max_width)` where `longest = item.len()` (bytes); `_terminal_height` ignored; `popup_x` clamps to 0 but the width is never clamped
- **Issue**: On terminals narrower than `max_width`, `area()` returns a rect whose right edge exceeds the buffer; rendering writes border cells via `buf[(x, y)]` → `Buffer::index_of` panics (out-of-area indexing is not clipped). Byte-based `longest` also overstates width for CJK items while `render_into` truncates by display width — the two disagree.
- **Why it matters**: Latent panic + wrong sizing in the crate's public positioning API. In-repo the app builds its own popup rects and never calls `area()`, so no live impact today.
- **Suggested fix**: Clamp `popup_width` to the terminal width (shrink or return `None` when below `min_width`); use `item.width()` (unicode-width, already a dependency) instead of `item.len()`.

### [L-1] `output_forwarder` is not aborted on flush timeout
- **Location**: `src/agent/mod.rs:1063-1066`
- **Issue**: The comment says "Give forwarder a moment to flush, then abort if needed", but `tokio::time::timeout(Duration::from_millis(50), output_forwarder).await` only drops the `JoinHandle` on expiry — the spawned task is *not* aborted. Under backpressure the forwarder keeps running (blocked on send) until the TUI drains it, and trailing `ToolOutput` chunks can land in the channel *after* `ToolCallDone`, disturbing display ordering.
- **Suggested fix**: Keep the handle and call `output_forwarder.abort()` when the timeout expires (or after the `Ok` branch), matching the comment's stated intent; `cancel_watcher.abort()` two lines above shows the pattern.

### [L-2] "Save pair" triplet duplicated across 7 call sites
- **Location**: `src/agent/mod.rs:793-818`, `860-877`, `890-902`, `960-978`, `1159-1167`, `1292-1309`, `1422-1429`
- **Issue**: The same ~25-line block — `push_persisted_context_pair` + `SaveAssistantMessage` + `SaveToolResult` — is copy-pasted at every early-return path. The invariant it protects (no orphaned tool calls; live and persisted histories stay byte-identical for prefix caching) is subtle, and any future change must be replicated across all seven sites or histories silently diverge.
- **Suggested fix**: Extract a helper, e.g. `async fn persist_tool_pair(ctx: &mut ToolCtx, tc: &ToolCall, result: String, images: Vec<ImageContent>, blocks: Vec<ContentBlock>)`, and call it from each site.

### [L-3] Stale comments: "max+delta pattern" and `transition_to_idle` docs
- **Location**: `src/agent/mod.rs:657` and `src/event_loop.rs:196` (both describe usage accumulation as a "max+delta pattern"; the code is a pure `max()`); `src/event_loop.rs:321-326` (`transition_to_idle` doc says "and reset the compaction task"; the body only sets `app.modal.state = AppState::Idle`)
- **Issue**: Comments promise behavior the code does not have. The `transition_to_idle` doc is actively misleading on the compaction-error path.
- **Suggested fix**: Update the comments to match the code, or implement the documented behavior if it was intended.

### [L-4] `approx_token_count` is dead code
- **Location**: `src/agent/token_estimation.rs:152`
- **Issue**: `pub fn approx_token_count` has zero production callers (only its own unit tests); the doc comment claims it is "for callers that don't have an estimator in scope", but no such callers exist. `pub` API so dead-code lint won't flag it.
- **Suggested fix**: Delete it, or make it `pub(crate)`/`#[cfg(test)]` if kept for tests only.

### [L-5] Unstructured log message in `log_context_before_retry`
- **Location**: `src/agent/mod.rs:1845-1849`
- **Issue**: `tracing::info!(messages = total, "Context before retry:\n{}", lines.join("\n"))` uses runtime string formatting instead of a message template with named properties, against the structured-logging rule.
- **Suggested fix**: `tracing::info!(messages = total, preview = %lines.join("\n"), "Context before retry")`.
- **Guideline**: rust 08_universal_guidelines.md §M-LOG-STRUCTURED

### [L-6] Read tool's line-limit hint hardcodes `MAX_LINES` even when a smaller user `limit` caused truncation
- **Location**: `src/tools/read.rs:216-224`
- **Issue**: The hint prints `({} line limit)` with `MAX_LINES` (2000), but truncation may have been caused by the caller's smaller `limit` (`effective_limit`, read.rs:139). `read(path, limit=10)` on a 5,000-line file reports "(2000 line limit)", implying 2000 lines could be returned.
- **Suggested fix**: Print `effective_limit` instead of `MAX_LINES` in the hint.

### [L-7] Read tool re-reads image files from disk although the bytes are already in memory
- **Location**: `src/tools/read.rs:99` — `process_image(&path)`; `src/image.rs:88-91`
- **Issue**: `execute` already read the file into `bytes` and sniffed the MIME from those bytes, but for images calls `process_image(&path)`, which re-reads the file **synchronously** (`std::fs::read`) and re-sniffs. Double read (TOCTOU), blocking I/O on the runtime thread; `process_image_bytes(&bytes)` exists but is unused on this path.
- **Suggested fix**: Call `process_image_bytes(&bytes)` (already `pub`) in read.rs:99.

### [L-8] `ImageError::DecodeFailed` is dead code; decode/encode failures are mislabeled as `Io`
- **Location**: `src/image.rs:54` (variant, constructed nowhere); decode failure mapped to `Io` at `image.rs:102`; encode failure at `image.rs:146`
- **Issue**: `DecodeFailed` is never constructed; decode/encode errors are wrapped as `ImageError::Io("decode failed: …")`, so the variant is dead and `Io` (documented as "I/O failure reading the file") covers codec failures.
- **Suggested fix**: Route codec failures to `DecodeFailed` (add `EncodeFailed` or reuse with context), or delete the variant and fix the `Io` docs.

### [L-9] Re-encoded images keep the original MIME type although the bytes are PNG
- **Location**: `src/image.rs:118-119` (`mime_type: mime.to_string()`); re-encode target at `image.rs:135-148`
- **Issue**: `re_encode` converts everything except JPEG to **PNG**, but `ImageContent.mime_type` is set from the **sniffed original** MIME. A static GIF/WebP is re-encoded to PNG bytes yet labeled `image/gif`/`image/webp`; the data URL built in `openai.rs:616` therefore declares a MIME that contradicts the payload.
- **Suggested fix**: Set `mime_type` from the format actually written by `re_encode`.

### [L-10] Tool-call debug preview falls back to logging the entire argument string; misleading field name
- **Location**: `src/provider/mod.rs:496-502`
- **Issue**: `tool_call_id = %raw.get(..30).unwrap_or(raw)` — `String::get(..30)` returns `None` when byte 30 is not a UTF-8 boundary, and the fallback is the **full** argument string (a 100 KB `write` payload lands entirely in the debug log). The field is also named `tool_call_id` but holds an arguments preview.
- **Suggested fix**: Boundary-safe preview (`raw.chars().take(30)`), rename to `args_preview`.

### [L-11] RTK rewrite timeout leaves the child process running
- **Location**: `src/tools/rtk.rs:139-152` — `rewrite_command`
- **Issue**: On timeout the `output()` future is dropped, but the `rtk rewrite` child is **not** killed — tokio's `Child` defaults to `kill_on_drop(false)`, so the process is orphaned. A hung `rtk` binary leaks a process per timed-out rewrite; orphans hold the RTK db lock.
- **Suggested fix**: `kill_on_drop(true)` (or spawn + `child.kill()` on timeout).

### [L-12] Write/edit tools truncate-then-write in place (non-atomic)
- **Location**: `src/tools/write.rs:83`; `src/tools/edit.rs:175`
- **Issue**: Both tools overwrite the target in place with `tokio::fs::write`; a crash, OOM-kill, or disk-full mid-write leaves the file truncated/partial. No temp-file + atomic-rename pattern.
- **Suggested fix**: Write to a sibling temp file, `fsync`, then `rename` over the target.

### [L-13] `parse_models_basic` and `parse_models_rich` duplicate the same parsing scaffolding
- **Location**: `src/provider/openai.rs:353-380` and `openai.rs:391-432`
- **Issue**: ~25 near-identical lines (JSON parse → `data` array → filter → context-length resolution). A fix to the shared logic must be applied twice; the parsers can silently diverge in tolerance.
- **Suggested fix**: Extract a shared entry-extraction helper, or delegate basic to rich.

### [L-14] SSE parser drops `data:` lines without a space and mishandles `\r\n` line endings
- **Location**: `src/provider/sse.rs:293` (`strip_prefix("data: ")`); `[DONE]` comparison at `sse.rs:295`; line splitting at `sse.rs:281-285`
- **Issue**: (1) Only the prefix `"data: "` (exactly one space) matches; the SSE spec makes the space optional, so `data:{"error":…}` is silently dropped. (2) Lines split on `\n` only — a trailing `\r` makes the `data == "[DONE]"` exact comparison fail, so the sentinel is missed and a spurious parse error is recorded.
- **Suggested fix**: Strip an optional single space; `trim_end_matches('\r')` each line before processing.

### [L-15] Garbled doc comment on the `CURRENT_TURN` global
- **Location**: `src/sse_debug.rs:152-153`
- **Issue**: The doc ends with an orphaned fragment line ("the request body. Cleared at the end of the turn.") copied from another function's doc.
- **Suggested fix**: Replace with a single coherent doc.

### [L-16] Undocumented diagnostic/tuning magic values
- **Location**: `src/provider/sse.rs:238` (`RawLineBuffer::new(20)`); `src/provider/mod.rs:498`, `507`; `src/provider/sse.rs:341`; `src/sse_debug.rs:91`; `src/provider/openai.rs:237` (5 s model-fetch timeout); `src/tools/rtk.rs:112` (`TIMEOUT_MS = 3000`, named, no rationale)
- **Issue**: Several inline magic values carry no comment explaining the choice, contrary to M-DOCUMENTED-MAGIC. The two timeouts (5 s model fetch, 3 s RTK rewrite) are the most consequential — they interact with external server response times.
- **Suggested fix**: Add a one-line comment or named constant to each, especially the two timeouts.
- **Guideline**: rust 08_universal_guidelines.md §M-DOCUMENTED-MAGIC

### [L-17] Logging follows the classic tracing style, not the structured-event/message-template convention
- **Location**: throughout the area, e.g. `src/provider/sse.rs:339-343`, `src/provider/mod.rs:496-502`, `src/sse_debug.rs:113`, `src/tools/rtk.rs:131`
- **Issue**: M-LOG-STRUCTURED calls for named dot-notation events and `{{property}}` message templates; the area consistently uses classic `tracing::warn!(field = value, "plain message")`. Established codebase-wide convention → reported once per the consistency policy.
- **Suggested fix**: Project-wide decision: adopt named events + templates in new logging, or record the deviation as an accepted local convention.
- **Guideline**: rust 08_universal_guidelines.md §M-LOG-STRUCTURED

### [L-18] `apply_loop_cut` keeps stale Assistant `usage` — inconsistent with the double-compaction guard
- **Location**: `src/session/manager.rs` — `apply_loop_cut` (~640-700)
- **Issue**: `apply_compaction` clears `usage` from kept Assistant messages to prevent stale `prompt_tokens` from re-triggering compaction; `apply_loop_cut` does not. After a loop cut, `estimate_context_tokens` returns the last kept Assistant's pre-cut `prompt_tokens`, ignoring messages appended after it (underestimate) — minor estimation skew and an asymmetry with the documented guard.
- **Suggested fix**: Either clear usage like `apply_compaction`, or document why the loop path keeps it.

### [L-19] `apply_loop_cut` local variable `messages_removed` actually holds the kept count
- **Location**: `src/session/manager.rs` — `apply_loop_cut` (~668)
- **Issue**: `messages_removed` counts messages *kept* (entries before the cut); the returned removed-count is `messages_before - messages_removed`. Correct result, misleading name.
- **Suggested fix**: Rename to `messages_kept`.

### [L-20] `should_compact` always true when `context_window < reserve_tokens`
- **Location**: `src/session/compaction.rs:66-72` — `CompactionSettings::should_compact`
- **Issue**: `current_tokens >= context_window.saturating_sub(reserve_tokens)` — a misconfigured window smaller than the reserve saturates to 0, making the trigger fire on every turn.
- **Suggested fix**: Validate `reserve_tokens < context_window` at config load, or disable with a warning.

### [L-21] `save_token_rate` panics on serialization and swallows I/O errors
- **Location**: `src/session/manager.rs` — `save_token_rate` (~555-565)
- **Issue**: `.expect("TokenRateEntry serialization failed")` (a panic path) and `append_entry_to_disk(...).ok()` silently drop persistence failures.
- **Suggested fix**: Log instead of expect; log the append error at debug level.

### [L-22] `add_activated_skill` persistence failure is log-only
- **Location**: `src/session/manager.rs` — `add_activated_skill` (~265-280)
- **Issue**: Returns `()`; a failed `rewrite_session_file` is `tracing::error!`-only. The skill stays active in memory but is lost on resume, with no caller recourse.
- **Suggested fix**: Return `anyhow::Result<()>` or surface a TUI warning.

### [L-23] `rewrite_session_file` doesn't fsync the directory after rename
- **Location**: `src/session/manager.rs` — `rewrite_session_file` (~1075-1095)
- **Issue**: The temp-file → fsync → rename pattern is correct for content atomicity, but without a directory fsync the rename itself may not be durable across power loss.
- **Suggested fix**: Best-effort `File::open(dir)?.sync_all()` after rename.

### [L-24] `select_ranked_brief_blocks` scores with identical modified/read path sets
- **Location**: `src/session/compaction/vcc/rank.rs:170-174`
- **Issue**: `read_files` is a clone of `modified_files` (both = all block paths), so `score_block` adds +18 *and* +6 to every path-bearing block uniformly; the read/modified distinction from `sections::extract_files` is not used.
- **Suggested fix**: Populate the two sets from `sections::extract_files`, or collapse to one `path_files` set and one bonus.

### [L-25] `create_session` mutates in-memory state before the disk write
- **Location**: `src/session/manager.rs` — `create_session` (~240-260)
- **Issue**: `entries` is cleared and the header pushed before `append_entry_to_disk`; on I/O failure the method returns `Err` but the store holds a header-only phantom session.
- **Suggested fix**: Write to disk first, or roll back `entries` on failure.

### [L-26] No defensive `cut_index >= 1` validation in the rewrite paths
- **Location**: `src/session/manager.rs` — `apply_compaction`, `apply_loop_cut`
- **Issue**: `apply_compaction` with `cut_index = 0` would duplicate the session header; `apply_loop_cut` with `cut_index = 0` would drop it. All current callers guarantee ≥ 1, so this is hardening, not a live bug.
- **Suggested fix**: `debug_assert!(cut_index >= 1)` or an early error in both methods.

### [L-27] Hook children inherit the TUI's raw-mode stdin
- **Location**: `src/hooks/executor.rs:145-148` — `Command` construction
- **Issue**: tokio's `Command::stdin` defaults to `inherit`; the executor never configures stdin, so hook children share the TUI's terminal input. A hook that reads stdin blocks until the 30 s timeout and steals raw-mode keystrokes.
- **Suggested fix**: `.stdin(Stdio::null())`.

### [L-28] Malformed skill frontmatter produces a misleading "missing or empty description" warning
- **Location**: `src/skills.rs:196-198` (`noyalib::from_str(...).ok()` → `None`), `src/skills.rs:513-521`
- **Issue**: A YAML parse error in a skill's frontmatter collapses to "no frontmatter", so the diagnostic reads `missing or empty description` even when a description is present but unparseable — pointing users at the wrong field.
- **Suggested fix**: Distinguish parse failure in `parse_frontmatter` and emit `malformed frontmatter: <yaml error>`.

### [L-29] `<location>` in the skills system-prompt block is not XML-escaped
- **Location**: `src/skills.rs:727-731` — `format_skills_for_prompt`
- **Issue**: `<name>`/`<description>` go through `xml_escape`, but `<location>` is interpolated raw. Project paths containing `&` or `<` produce malformed XML in the system prompt.
- **Suggested fix**: Wrap the location in `xml_escape`.

### [L-30] `/model` swallows provider discovery errors and shows a misleading message
- **Location**: `src/commands.rs:85` (`list_models().await.unwrap_or_default()`), `src/commands.rs:134`
- **Issue**: A fetch error is silently replaced with an empty list. For llamacpp, an unreachable server shows "No models available. Add models to your config.", blaming the config for a network failure.
- **Suggested fix**: On `Err`, log and surface "Failed to fetch models from provider: {e}".

### [L-31] `needs_migration` is always true for llamacpp configs → config.json rewritten on every startup
- **Location**: `src/config.rs:652-670`, `src/config.rs:232-275`
- **Issue**: The migration check treats "no `provider.models`" as outdated, but the current llamacpp serialization intentionally omits `models`. Every `Config::load()` for a llamacpp user triggers `config.save()` — mtime churn, a recurring non-atomic-write window (L-34), and hand-added unknown keys dropped on first rewrite.
- **Suggested fix**: Scope the models check to non-llamacpp providers.

### [L-32] `Config::save` is non-atomic — a crash mid-write leaves an unparseable config and the app refuses to start
- **Location**: `src/config.rs:703-711` — `save()` (`fs::write`)
- **Issue**: `fs::write` truncates then writes; a crash mid-write leaves a truncated `config.json`; the next load fails and the app exits (`src/lib.rs:100` `Config::load()?`) with no recovery path. Compounded by L-31 (llamacpp rewrites on every startup).
- **Suggested fix**: Write `config.json.tmp`, `sync_all`, then `fs::rename` over the target.

### [L-33] `file_always_visible` migration overwrites an explicit user value equal to the old default
- **Location**: `src/config.rs:678-683`
- **Issue**: If the user explicitly set exactly the old default list, the migration replaces it with the new expanded list — indistinguishable from an outdated file (the code comment acknowledges the ambiguity).
- **Suggested fix**: Gate on an unambiguous signal (e.g. a `ui` version marker), or document the overwrite.

### [L-34] Logging doc claims a RUST_LOG floor that does not exist
- **Location**: `src/logging.rs:49-50`
- **Issue**: "minimum floor of `info` (cannot be lowered below info)" — in fact `RUST_LOG=debug/trace/off` is all honored; the default applies only when the var is unset.
- **Suggested fix**: Correct the doc, or implement an actual floor.

### [L-35] `TokenRateTracker` session totals are dead state; docs describe mechanisms that don't exist
- **Location**: `src/context/token_tracker.rs:21`, `:33-34`, `:68-77`, `:160-167`
- **Issue**: `session_tokens`/`session_seconds` are accumulated and seeded via `restore()` but never read (displayed totals come from `session_store.total_token_rate()`); `last_token_estimate` is written and never read. Two sources of truth, one dead; AGENTS.md's "EMA" claim is stale (see M-17).
- **Suggested fix**: Remove the dead state and `restore()` (or expose a getter); correct the module header.

### [L-36] `commands_tests.rs`: 10 of 13 tests assert against hand-written constants and can never fail against production changes
- **Location**: `src/commands_tests.rs:4-97`
- **Issue**: `palette_command_unknown_shows_error` asserts a formatted string equals itself; others assert hand-written arrays/`true`. None invoke `commands.rs` — false coverage for palette command handling.
- **Suggested fix**: Delete the vacuous tests or drive the real dispatcher (construct an `App`, invoke the command, assert on `chat_messages`/`modal.state`).

### [L-37] Vacuous and contract-contradicting tests in the area (false coverage)
- **Location**: `src/key_handler/layers/modal_tests.rs:18-91` (6 of 8 tests), `src/tui/app_tests.rs:119-128` (`auto_scroll_guarded_by_pinned_scroll`), `src/tui/app_tests.rs:688-693` (`work_mode_invalid_deserializes_to_sdd`)
- **Issue**: (a) `modal_tests.rs`: five tests construct a `KeyEvent` and assert on **the key's own fields** (`assert_eq!(key.code, KeyCode::Char('d'))`) — they never call `ModalLayer::handle`; a sixth asserts a hardcoded state list matches itself. Deleting the Ctrl+D or F1 handling would fail zero tests. (b) `auto_scroll_guarded_by_pinned_scroll` computes `let should = !pinned; assert!(!should)` — pure tautology; `App::maybe_auto_scroll` is never exercised. (c) `work_mode_invalid_deserializes_to_sdd` is named for a contract that doesn't exist — `serde_json::from_str::<WorkMode>("\"bogus\"")` actually **fails** (mode.rs documents invalid values as config errors); the test passes only via `.unwrap_or_default()`, certifying the opposite of the real contract.
- **Why it matters**: False coverage — regressions in exactly the code paths of H-2/M-21 would pass CI; the work-mode test would mislead a maintainer into "fixing" deserialization and breaking the config-error contract.
- **Suggested fix**: Rewrite the modal tests to call `ModalLayer::handle` and assert on state changes; replace the app_tests tautology with a real `maybe_auto_scroll` drive; rename (c) to `work_mode_invalid_fails_deserialization` and assert `is_err()`.

### [L-38] Duplicated page-size constants coupled only by comments
- **Location**: `src/key_handler/command_palette.rs:20-21` (`PALETTE_PAGE_SIZE = 15`, doc: "matches `LayoutRenderer::PALETTE_MAX_VISIBLE`") vs `src/tui/layout.rs:1225` (no import); `src/tui/autocomplete.rs:22-23` vs `src/tui/editor/renderer.rs:21` (layout.rs imports the editor's constant in some places, duplicates in others)
- **Issue**: The palette's scroll window and the renderer's visible window are separate constants that must agree; likewise the autocomplete handlers' `clamp_scroll` vs the popup renderer's page size. If one side changes, the selected item can render outside the visible window with no compile-time signal.
- **Suggested fix**: Single source of truth per constant: make `PALETTE_MAX_VISIBLE` `pub(crate)` and import it; have `autocomplete.rs` import `editor::FILE_POPUP_PAGE_SIZE` like layout.rs already does.

### [L-39] `SessionSelect` Esc emits "Session selection cancelled." which clobbers the welcome screen — contradicting the documented policy in `model_select`
- **Location**: `src/key_handler/session_select.rs:95-99` vs `src/key_handler/model_select.rs:31-34`
- **Issue**: Opening `/resume` from the welcome screen and pressing Esc appends a system message, replacing the welcome screen — the exact harm `model_select` documents avoiding ("Cancelling … changes nothing, so no system message is emitted").
- **Suggested fix**: Match `model_select`'s policy: drop the message, or emit it only when the chat is non-empty.

### [L-40] `cursor_line_col` duplicated verbatim in wrap.rs instead of reusing cursor.rs's public function
- **Location**: `src/tui/editor/wrap.rs:128-143` (private copy) vs `src/tui/editor/cursor.rs:56-73` (`pub fn cursor_line_col`)
- **Issue**: Two copies of line/col arithmetic that must agree can drift (e.g. `'
'`-boundary attribution changes), silently desyncing wrap and cursor logic.
- **Suggested fix**: `use super::cursor::cursor_line_col;` in wrap.rs and delete the private copy.

### [L-41] `parse_file_references` is dead production code
- **Location**: `src/tui/editor/commands.rs:35-49`; re-exported at `src/tui/editor/mod.rs:26-30` and `src/tui/mod.rs:45`; exercised only by tests
- **Issue**: Whole-repo grep shows no production caller — `@`-reference handling goes through `FileDiscovery`/autocomplete instead. The module doc still advertises it as a feature; dead code with live tests gives false coverage.
- **Suggested fix**: Delete the function, its re-exports, its tests, and the module-doc mention — or wire it up if @-file injection was intended (it isn't working today).

### [L-42] HookMessage header text is constructed twice (height and render_full) with no shared source
- **Location**: `src/tui/messages/hook_message.rs:46-56` vs `:142-155` — same `"{indicator} hook: {event} - {name}{tool_suffix}"` format built independently
- **Issue**: Currently benign (`FilledHeaderBar`'s header row is truncated, not wrapped, so height contribution is constant 2), but any future change that makes the header wraps silently desyncs height from render — the area's recurring bug class.
- **Suggested fix**: Extract `fn header_text(&self) -> String` used by both paths (subagent.rs already does this).

### [L-43] `SkillActivationMessage::height` is a constant 3 and ignores width/wrapping
- **Location**: `src/tui/messages/skill_activation_message.rs:20-24` vs `:34+` (`render_into` uses `FilledHeaderBar`, which wraps via `count_wrapped_lines`)
- **Issue**: A skill name wider than the chat area minus borders renders a 4+ row bar while the cached height stays 3 → bottom border and wrapped tail clipped.
- **Suggested fix**: Mirror hook_message: construct the `FilledHeaderBar` and return `widget.height(width)`.

### [L-44] Welcome screen two-column layout sizes panels for a hooks column it never renders, and panel heights ignore content wrapping
- **Location**: `src/tui/messages/welcome_screen.rs:241-245` (`panel_content_height = skills.max(hooks).max(context)`), `:371-418` (two-column renders only Skills | Context), `:387` (`panel_h` clamp)
- **Issue**: (a) With many hooks, `hooks_line_count` inflates two-column panel heights, stretching both visible panels with empty rows. (b) Both layouts count raw content lines, but `FilledHeaderBar` wraps content — long names on narrow terminals need more rows than allocated → bottom borders clipped.
- **Suggested fix**: (a) In two-column mode use `skills.max(context)`; (b) size panels with `FilledHeaderBar::height(panel_width)` and delete the hand-rolled arithmetic.

### [L-45] Welcome-screen text helpers ignore `area.x` — latent misplacement if the area is ever non-zero-offset
- **Location**: `src/tui/messages/welcome_screen.rs:54-71`, `:73-90`, `:92-140` — all index `buf[(col, row)]` with area-relative columns, while panel rects in the same file correctly use `area.x + …`
- **Issue**: Today correct (only called with the full chat area, `x = 0`), but the first caller passing an offset area would draw the art left of the area, overlapping unrelated UI.
- **Suggested fix**: Add `area.x` to the column base in all three helpers.

### [L-46] Heading level is parsed and stored but never used
- **Location**: `crates/ratatui-md/src/types.rs:21` (`Heading { level: u8, .. }`); `heading.rs` (single `theme.heading_style()` regardless of level); `height.rs:163` (ignores level)
- **Issue**: H1–H6 all render identically; `MdTheme` exposes only one `heading_style()`. The `level` field is dead data in the public API.
- **Suggested fix**: Render level-dependent styles (new theme method with a default), or document that `level` is informational only.

### [L-47] Too-narrow table fallback: height says 1 line, renderer may draw more
- **Location**: `crates/ratatui-md/src/height.rs:179-181` (`if available < num_cols { return 1 }`) vs `crates/ratatui-md/src/table.rs:76-83` (fallback renders `headers.join(" | ")` through a wrapping Paragraph)
- **Issue**: When columns cannot be laid out, `height()` reserves exactly 1 line, but the fallback paragraph wraps long header text to 2+ lines → clipped.
- **Suggested fix**: Mirror the fallback in height (`wrapped_line_count` of `headers.join(" | ")`), or truncate the fallback text to one line.

### [L-48] Footnote references silently dropped despite ENABLE_FOOTNOTES; definitions render as stray paragraphs
- **Location**: `crates/ratatui-md/src/parsing.rs:32` (`ENABLE_FOOTNOTES`); catch-all `_ => {}` at :415 swallows `Event::FootnoteReference` and `TagEnd::FootnoteDefinition`
- **Issue**: `[^1]` markers vanish; the definition block's text flows through the generic Text handler and renders as an unlabelled paragraph at the document end. The flag creates a false impression of support.
- **Suggested fix**: Handle both events (render "[^n]" inline; labelled definition section), or drop ENABLE_FOOTNOTES and strip `[^...]` markers in a pre-pass.

### [L-49] Block-quote fidelity: multiple paragraphs merge; nested lists/code lose quote context
- **Location**: `crates/ratatui-md/src/parsing.rs:290-300` — `End(Paragraph)` is a no-op while `in_block_quote`; `Start(List)`/`Start(CodeBlock)` flush to top-level blocks
- **Issue**: Multi-paragraph quotes lose paragraph separation; lists/code inside a quote become sibling top-level blocks (no left border, no quote context); nested quotes collapse.
- **Suggested fix**: Insert a blank `Line` between paragraphs inside a quote; propagate quote context (or document the flattening).

### [L-50] Ordered-list bullet width assumptions are inconsistent (100+ items under-count; continuation indent misaligned)
- **Location**: `crates/ratatui-md/src/list.rs:43` (`bullet_width = prefix.chars().count() + if ordered { 4 } else { 2 }`), :66-69 (actual bullet is 3/4/5 chars for 1/2/3-digit numbers), :82 (continuation indent always 2)
- **Issue**: Single-digit lists over-reserve (safe); 100+ items under-count → potential clipping (rare); ordered continuation lines indent by 2 while the bullet "N. " is 3 wide → one-column misalignment (cosmetic).
- **Suggested fix**: Build the bullet string first and use its display width for both height and continuation indent.

### [L-51] Command palette: dead cursor-splitting code; name padding is char-based
- **Location**: `crates/ratatui-widgets/src/command_palette_overlay.rs:160-162` (`cursor_col = input_text.len()` — bytes; `after` always empty), `:196-201` (`{: <name_width$}` pads by char count)
- **Issue**: The before/cursor/after split is dead code (cursor always at end); a real cursor position would panic on multi-byte input. The 20-char padding misaligns rows for CJK command names.
- **Suggested fix**: Remove the dead split, or accept a real cursor position and slice on char/display-width boundaries; pad with a display-width-aware helper.

### [L-52] `FilledHeaderBar` header fill guards the bottom edge but not the right edge
- **Location**: `crates/ratatui-widgets/src/filled_header_bar.rs:172-190` — early return on vertical overflow, but the fill loop writes `buf[(area.x + x, area.y)]` with no right-edge check
- **Issue**: An area extending past the buffer's right edge panics in the manual fill. Asymmetric robustness; unreachable with current in-repo layouts, but the widget is a public library.
- **Suggested fix**: Extend the guard (`if area.x + width > buf right edge { skip/clamp }`) or write through a clipped helper.

### [L-53] Manifests reference a README.md that does not exist
- **Location**: `crates/ratatui-widgets/Cargo.toml:7` and `crates/ratatui-md/Cargo.toml:7` (`readme = "README.md"`)
- **Issue**: `cargo package`/`publish` warns about the missing readme; extracted crates ship without documentation.
- **Suggested fix**: Add a short README.md per crate, or drop the `readme` key.

<!-- ANCHOR-L -->

## Release-Gate Baselines

Orchestrator-run before consolidation (2026-12-08):

| Gate | Command | Result |
|------|---------|--------|
| Lint | `cargo clippy --all-targets --all-features` | ✅ clean (exit 0, zero warnings) |
| Tests | `cargo test --workspace` | ✅ 1,748 passed / 0 failed — matches the AGENTS.md expected count |
| Security | `cargo audit` | ❌ 15 vulnerabilities + 5 warnings → resolved in `50667c3` (dep update); only chrono (unmaintained, no fix) remains |

## Compliance Table (Pass 4)

| Language | Guidelines skill | Files loaded | must-violations | should-violations |
|----------|------------------|--------------|-----------------|-------------------|
| Rust | `rust-guidelines` (on disk at `~/.config/respondami/skills/rust-guidelines`, compliance date 2026-02-21) | evaluated: `01_ai`, `02_application`, `03_documentation`, `06_performance`, `08_universal`; N/A: `04_ffi` (no FFI beyond `bash.rs` `unsafe` with `// Safety:` comments), `05`/`09`–`12` library guidelines (application crate), `07_safety` (no `unsafe` in app code) | 2 cited: M-25 (03 §M-CANONICAL-DOCS → Medium per mapping); L-17 (08 §M-LOG-STRUCTURED — scored Low per the consistency policy: established codebase-wide convention, reported once) | 0 filed; 2 noted-not-filed (03 §M-FIRST-DOC-SENTENCE, provider area — long first sentences in `sse.rs`) |

**Coverage gap**: the widget-crates subagent reported "no Rust guidelines skill available" and skipped Pass 4, but the skill is on disk and was loaded by every other area — crate findings were not guideline-screened.

## Dependency Audit (Pass 3)

Manual cross-check by the crates area (ratatui 0.30.2, unicode-width 0.2.3, pulldown-cmark 0.13.6 — all current, no advisories) plus the full-tree `cargo audit` run by the orchestrator. **Update 2026-12-11**: all fixable advisories resolved via `50667c3` (`cargo update`); resolved versions verified in `Cargo.lock` (serde_json 1.0.157, quinn-proto 0.11.19, rustls-webpki 0.103.17, webpki-root-certs 1.0.12, url 2.5.9, crossbeam-epoch 0.9.21, quinn-udp 0.5.16, lru 0.18.5, rustix 1.1.6). Only chrono remains (unmaintained, no fixed release).

| Crate | Resolved | Advisory | Fix |
|-------|----------|----------|-----|
| serde_json | 1.0.154 | RUSTSEC-2026-0649 / -0650 / -0659 | ≥1.0.157 |
| quinn-proto | 0.11.16 | RUSTSEC-2026-0338 / -0339 / -0340 (high) / -0341 (high) / -0342 / -0523 / -0524 | ≥0.11.19 |
| rustls-webpki | 0.103.15 | RUSTSEC-2026-0382 | ≥0.103.16 |
| webpki-root-certs | 1.0.7 | RUSTSEC-2026-0383 | ≥1.0.10 |
| url | 2.5.8 | RUSTSEC-2026-0592 | ≥2.5.9 |
| crossbeam-epoch | 0.9.18 | RUSTSEC-2026-0204 | ≥0.9.20 |
| quinn-udp | 0.5.14 | RUSTSEC-2026-0538 | ≥0.5.16 |
| lru *(unsound)* | 0.18.0 | RUSTSEC-2026-0253 | ≥0.18.2 |
| rustix *(unsound)* | 1.1.4 | RUSTSEC-2026-0486 | ≥1.1.6 |
| chrono *(unmaintained)* | 0.4.45 | RUSTSEC-2026-0543 | no fix available |
| chacha20 / pin-project-lite *(yanked)* | 0.10.1 / 0.2.17 | — | transitive |

## Summary

| Severity | Count |
|----------|-------|
| Critical | 0 |
| High | 3 |
| Medium | 33 |
| Low | 53 |
| **Total** | **89** |

Top pre-release priorities:

1. **H-1** Subagent compaction entries hijack the main compaction's live window — silent loss of unsummarized main history (pairs with M-13).
2. **H-2** F1/Ctrl+G unconditionally overwrite working states — kills agent cancellation mid-turn and aborts in-flight compaction.
3. **H-3** Autocomplete key handling ignores the app state — steals keys and edits the input buffer while the help popup is open.
4. **Height/render parity residue** (M-23, M-26, L-43–L-47): the shared word-aware `wrapped_line_count` helper (`crates/ratatui-widgets/src/wrap.rs`) now exists — apply it to the remaining height paths and add a per-message-type render-vs-height parity test.

---

*Review completed 2026-12-08. Findings consolidated from 7 area sub-reports (`docs/reviews/parts/2026-12-07-code-review/`); all Critical/High findings re-verified by the orchestrator against source (see each finding's `Verified` line); IDs renumbered globally.*

*Updated 2026-12-11: re-verified all findings against the current tree; 16 findings fixed since the review were removed and the remainder renumbered — old IDs H-1, H-2, H-4, H-6, H-8, H-9, M-16, M-17, M-20, M-26, M-27, M-32, M-39, M-41, L-27, L-29 — fixed by `19a27f2`, `f1462d0`, `b7607b8`, `da11ca7`, `c39a02f`, `50667c3`, `c12495d`.*