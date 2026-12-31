//! The native planning module.
//!
//! Replaces the eight `planning-with-files` shell scripts with native Rust.
//! Exposes the public fns (`init_session`, `resolve_plan_dir`,
//! `check_complete`, `enforce_planning_update`, `gate_stop`, `inject_plan`,
//! `attest_plan`, `set_active_plan`), the five `plan_*` tool handlers, and the
//! `current_phase` pair for the status bar.
//!
//! The through-line: **planning is a convenience layer, not a gate.** Any
//! planning failure degrades to "no plan," which is always a legal state.

pub mod attest;
pub mod check;
pub mod hooks;
pub mod init;
pub mod phase;
pub mod set_active;
pub mod state;
pub mod tools;

pub use attest::{AttestMode, attest_plan};
pub use check::{StatusCounts, check_complete, parse_status_counts, status_summary};
pub use hooks::{HookOutcome, enforce_planning_update, gate_stop, inject_plan};
pub use init::{InitResult, init_session, slugify};
pub use phase::{PhasePair, current_phase};
pub use set_active::set_active_plan;
pub use state::{
    HookState, ResolvedPlan, planning_root, read_attestation, read_hook_state, resolve_plan_dir,
    sha256_file, write_attestation, write_hook_state,
};
pub use tools::{
    handle_plan_tool, plan_attest, plan_check, plan_init, plan_resolve, plan_set_active,
};

#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod hooks_tests;
#[cfg(test)]
mod init_tests;
#[cfg(test)]
mod phase_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod tools_tests;
