//! `attest_plan`: lock the current `task_plan.md` with a SHA-256 attestation.
//!
//! Mirrors `attest-plan.sh`. Modes: attest (default), show, clear.

use std::path::Path;

use crate::planning::state::{
    clear_attestation, read_attestation, resolve_plan_dir, sha256_file, write_attestation,
};

/// The attest mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestMode {
    /// Lock the current plan (default).
    Attest,
    /// Show the stored attestation.
    Show,
    /// Clear the attestation.
    Clear,
}

/// `attest_plan`: attest / show / clear the plan attestation.
///
/// Returns a human-readable result string.
#[must_use]
pub fn attest_plan(cwd: &Path, mode: AttestMode) -> String {
    let Some(plan) = resolve_plan_dir(cwd) else {
        return "No task_plan.md found. Create a plan first.".to_string();
    };

    match mode {
        AttestMode::Attest => {
            let Some(hash) = sha256_file(&plan.plan_file()) else {
                return format!(
                    "Could not read {} for attestation.",
                    plan.plan_file().display()
                );
            };
            match write_attestation(&plan, &hash) {
                Ok(()) => format!(
                    "Locked {}\nSHA-256: {}... (stored in {})\nHooks will block plan injection until re-attested.",
                    plan.plan_file().display(),
                    &hash[..12.min(hash.len())],
                    plan.attestation_file().display()
                ),
                Err(e) => format!("Failed to write attestation: {e}"),
            }
        }
        AttestMode::Show => match read_attestation(&plan) {
            Some(hash) => format!(
                "Plan: {}\nAttestation: {}\nSHA-256: {}",
                plan.dir.display(),
                plan.attestation_file().display(),
                hash
            ),
            None => "No attestation set.".to_string(),
        },
        AttestMode::Clear => {
            if read_attestation(&plan).is_some() {
                clear_attestation(&plan);
                "Cleared attestation.".to_string()
            } else {
                "No attestation to clear.".to_string()
            }
        }
    }
}
