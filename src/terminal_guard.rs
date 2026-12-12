//! RAII guard that restores terminal state on every exit path.
//!
//! The main loop in [`crate::run`] configures the terminal (raw mode, alternate
//! screen, mouse capture, bracketed paste, Kitty keyboard flags, background
//! color). Before this guard existed, teardown ran only on the two normal quit
//! paths — any error propagated with `?` or any panic left the user's terminal
//! in raw mode with the alternate screen active (review finding H-1).
//!
//! [`TerminalGuard`] owns a [`TeardownSink`] and runs the full teardown sequence
//! in its [`Drop`] implementation, which executes on error propagation, on
//! unwind (the release profile uses unwinding), and on normal quit alike.
//! Restoration is best-effort: failures are logged, never propagated, and the
//! Drop implementation must never panic (a panicking Drop during unwind would
//! abort the process).

use std::fmt;

/// One terminal teardown action.
///
/// Variants are ordered by the sequence in which they must run: reverse of the
/// setup order in `run()` (mouse → bracketed paste → keyboard flags → alternate
/// screen → color → raw mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeardownStep {
    /// Disable button-event mouse tracking (`?1002l`).
    DisableMouseScroll,
    /// Disable bracketed paste mode.
    DisableBracketedPaste,
    /// Pop Kitty keyboard enhancement flags.
    PopKeyboardFlags,
    /// Leave the alternate screen.
    LeaveAlternateScreen,
    /// Reset the background color.
    ResetColor,
    /// Disable raw mode (last — keeps echo sane for everything after).
    DisableRawMode,
}

impl fmt::Display for TeardownStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::DisableMouseScroll => "disable mouse scroll",
            Self::DisableBracketedPaste => "disable bracketed paste",
            Self::PopKeyboardFlags => "pop keyboard flags",
            Self::LeaveAlternateScreen => "leave alternate screen",
            Self::ResetColor => "reset color",
            Self::DisableRawMode => "disable raw mode",
        };
        f.write_str(name)
    }
}

/// Executes a [`TeardownStep`].
///
/// Production wires this to `execute!(stdout(), …)` / `disable_raw_mode()`;
/// tests substitute a recording sink and assert the exact sequence.
pub type TeardownSink = Box<dyn FnMut(TeardownStep)>;

/// Restores terminal state when dropped, on every exit path.
///
/// Create the guard immediately after `enable_raw_mode()` succeeds — if raw
/// mode itself fails, nothing was enabled and there is nothing to restore.
/// Every subsequent `?` in setup or the main loop then unwinds through this
/// guard's [`Drop`], which runs the full teardown sequence.
pub struct TerminalGuard {
    sink: TeardownSink,
}

impl fmt::Debug for TerminalGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TerminalGuard")
    }
}

impl TerminalGuard {
    /// Create a guard that runs `sink` for each teardown step on drop.
    #[must_use = "the guard restores the terminal when dropped; dropping it immediately would defeat its purpose"]
    pub fn new(sink: TeardownSink) -> Self {
        Self { sink }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        for step in [
            TeardownStep::DisableMouseScroll,
            TeardownStep::DisableBracketedPaste,
            TeardownStep::PopKeyboardFlags,
            TeardownStep::LeaveAlternateScreen,
            TeardownStep::ResetColor,
            TeardownStep::DisableRawMode,
        ] {
            (self.sink)(step);
        }
    }
}

/// Build the production sink: runs each step against the real terminal,
/// logging (never propagating) failures.
pub fn production_sink() -> TeardownSink {
    Box::new(|step| {
        use crossterm::event::{DisableBracketedPaste, PopKeyboardEnhancementFlags};
        use crossterm::execute;
        use crossterm::style::ResetColor;
        use crossterm::terminal::LeaveAlternateScreen;
        use std::io::stdout;

        let result = match step {
            TeardownStep::DisableMouseScroll => {
                execute!(stdout(), crate::mouse::DisableMouseScroll)
            }
            TeardownStep::DisableBracketedPaste => {
                execute!(stdout(), DisableBracketedPaste)
            }
            TeardownStep::PopKeyboardFlags => execute!(stdout(), PopKeyboardEnhancementFlags),
            TeardownStep::LeaveAlternateScreen => execute!(stdout(), LeaveAlternateScreen),
            TeardownStep::ResetColor => execute!(stdout(), ResetColor),
            TeardownStep::DisableRawMode => crossterm::terminal::disable_raw_mode(),
        };
        if let Err(e) = result {
            tracing::warn!("terminal teardown step '{step}' failed: {e}");
        }
    })
}
