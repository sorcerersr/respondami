//! Tests for [`crate::terminal_guard`].

use std::cell::RefCell;
use std::rc::Rc;

use crate::terminal_guard::{TeardownStep, TerminalGuard};

/// A sink that records every step it receives.
fn recording_sink() -> (crate::terminal_guard::TeardownSink, Rc<RefCell<Vec<TeardownStep>>>) {
    let recorded: Rc<RefCell<Vec<TeardownStep>>> = Rc::new(RefCell::new(Vec::new()));
    let sink_recorded = Rc::clone(&recorded);
    let sink = Box::new(move |step: TeardownStep| {
        sink_recorded.borrow_mut().push(step);
    });
    (sink, recorded)
}

/// AC-1 / R-5: dropping the guard runs exactly the six steps, in order.
#[test]
fn drop_runs_full_teardown_sequence_in_order() {
    let (sink, recorded) = recording_sink();
    {
        let _guard = TerminalGuard::new(sink);
    }
    assert_eq!(
        *recorded.borrow(),
        vec![
            TeardownStep::DisableMouseScroll,
            TeardownStep::DisableBracketedPaste,
            TeardownStep::PopKeyboardFlags,
            TeardownStep::LeaveAlternateScreen,
            TeardownStep::ResetColor,
            TeardownStep::DisableRawMode,
        ]
    );
}

/// AC-2 / R-1: an error propagated through `?` after guard creation still
/// restores the terminal (Drop runs during the early return).
#[test]
fn error_propagation_restores_terminal() {
    fn setup_that_fails() -> Result<(), String> {
        let (sink, recorded) = recording_sink();
        let _guard = TerminalGuard::new(sink);
        // Simulate a setup step failing after the guard exists.
        Err("setup step failed".to_string())?;
        let _ = recorded; // unreachable
        Ok(())
    }

    let result = setup_that_fails();
    assert!(result.is_err());
    // The guard dropped during the `?` propagation; the recording sink is
    // gone with the frame, so re-run the same shape with an outer recorder.
    let outer: Rc<RefCell<Vec<TeardownStep>>> = Rc::new(RefCell::new(Vec::new()));
    fn setup_with_outer(
        outer: &Rc<RefCell<Vec<TeardownStep>>>,
    ) -> Result<(), String> {
        let recorded = Rc::clone(outer);
        let sink: crate::terminal_guard::TeardownSink =
            Box::new(move |step: TeardownStep| recorded.borrow_mut().push(step));
        let _guard = TerminalGuard::new(sink);
        Err("setup step failed".to_string())?;
        Ok(())
    }
    let result = setup_with_outer(&outer);
    assert!(result.is_err());
    assert_eq!(
        *outer.borrow(),
        vec![
            TeardownStep::DisableMouseScroll,
            TeardownStep::DisableBracketedPaste,
            TeardownStep::PopKeyboardFlags,
            TeardownStep::LeaveAlternateScreen,
            TeardownStep::ResetColor,
            TeardownStep::DisableRawMode,
        ]
    );
}

/// AC-3 / R-3: a panic unwinding through a guarded scope triggers the full
/// teardown (Drop runs during unwind).
#[test]
fn panic_unwind_restores_terminal() {
    let recorded: Rc<RefCell<Vec<TeardownStep>>> = Rc::new(RefCell::new(Vec::new()));
    let sink_recorded = Rc::clone(&recorded);
    let sink: crate::terminal_guard::TeardownSink =
        Box::new(move |step: TeardownStep| sink_recorded.borrow_mut().push(step));

    // Suppress the panic output for this test only.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = TerminalGuard::new(sink);
        panic!("boom");
    }));
    std::panic::set_hook(prev_hook);

    assert!(result.is_err(), "expected the closure to panic");
    assert_eq!(
        *recorded.borrow(),
        vec![
            TeardownStep::DisableMouseScroll,
            TeardownStep::DisableBracketedPaste,
            TeardownStep::PopKeyboardFlags,
            TeardownStep::LeaveAlternateScreen,
            TeardownStep::ResetColor,
            TeardownStep::DisableRawMode,
        ]
    );
}

/// The guard does nothing until dropped (no eager teardown).
#[test]
fn guard_is_inert_until_drop() {
    let (sink, recorded) = recording_sink();
    let guard = TerminalGuard::new(sink);
    assert!(recorded.borrow().is_empty());
    drop(guard);
    assert_eq!(recorded.borrow().len(), 6);
}