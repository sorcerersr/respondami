//! Project-scoped AGENTS.md loading and interview-target selection.
//!
//! Checks two locations in order:
//! 1. `cwd/AGENTS.md` — project root
//! 2. `cwd/.respondami/AGENTS.md` — hidden project dir
//!
//! Returns `Ok(Some(content))` if found and read, `Ok(None)` if neither exists,
//! `Err(e)` if found but unreadable.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILENAME: &str = "AGENTS.md";

/// Decide where an `AGENTS.md` interview should write.
///
/// Returns `Ok(None)` for create mode (no file found; the caller targets
/// `cwd/AGENTS.md`), `Ok(Some(path))` for update mode (the path
/// [`load_agents_md`] actually loaded), and `Err` when a file exists but
/// cannot be read — the caller must not treat that as absent.
///
/// # Errors
///
/// - I/O errors when reading an existing file (permissions, encoding).
///
/// # Examples
///
/// ```no_run
/// let target = respondami::agents_md::agents_md_target(std::path::Path::new("."));
/// ```
pub fn agents_md_target(cwd: &Path) -> io::Result<Option<PathBuf>> {
    Ok(load_agents_md(cwd)?.map(|(_, path)| path))
}

/// Load AGENTS.md content from the project.
///
/// Checks two locations in order:
/// 1. `cwd/AGENTS.md` — project root
/// 2. `cwd/.respondami/AGENTS.md` — hidden project dir
///
/// Returns:
/// - `Ok(Some((content, path)))` if found and read successfully (non-empty)
/// - `Ok(None)` if neither location has a file, or file is empty/whitespace
/// - `Err(e)` if found but unreadable (permissions, encoding, etc.)
///
/// # Errors
///
/// - I/O errors when reading the file (permissions, encoding, etc.).
///
/// # Examples
///
/// ```no_run
/// let found = respondami::agents_md::load_agents_md(std::path::Path::new("."));
/// ```
pub fn load_agents_md(cwd: &Path) -> io::Result<Option<(String, PathBuf)>> {
    let candidates: Vec<PathBuf> = vec![cwd.join(FILENAME), cwd.join(".respondami").join(FILENAME)];

    for path in &candidates {
        if path.exists() {
            let content = fs::read_to_string(path)?;
            if content.trim().is_empty() {
                // Empty file — treat as absent and keep checking the next
                // location (a zero-byte root file must not shadow the hidden one).
                continue;
            }
            return Ok(Some((content, path.clone())));
        }
    }

    Ok(None)
}
