//! Working-copy preparation.
//!
//! Copies an exercise from the pristine checkout into the run directory,
//! excluding `.meta/`, `.docs/`, and `.approaches/`, un-skips tests in
//! place (JavaScript `xtest(` → `test(`, Java `@Disabled` lines removed;
//! Rust and C++ are un-skipped by test flags), and writes an `AGENTS.md`
//! naming the native test command. No git repository is created.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::discovery::Exercise;
use crate::scoring::native_test_command;
use respondami::config::normalize_lexically;

/// Hidden directories never copied into a working copy.
pub(crate) const HIDDEN_DIRS: [&str; 4] = [".meta", ".docs", ".approaches", ".git"];

/// Prepare a working copy of `exercise` at `dest` (created if needed).
/// Returns `dest` for chaining.
///
/// # Errors
///
/// Returns an error when the pristine copy cannot be created or a file
/// cannot be copied or un-skipped, or when `dest` is the exercise
/// directory itself or one of its ancestors (removing `dest` would
/// destroy the pristine checkout).
pub fn prepare(exercise: &Exercise, dest: &Path) -> Result<()> {
    // Guard: `dest` is removed wholesale below, so it must never be
    // the pristine exercise directory or an ancestor of it. Resolve
    // symlinks through the nearest existing ancestor on both sides
    // before comparing, so a `dest` reached through a symlinked
    // parent into the pristine checkout cannot slip past the
    // lexical check.
    let absolutize = |candidate: &Path| -> PathBuf {
        let joined = std::env::current_dir().unwrap_or_default().join(candidate);
        let normalized = normalize_lexically(&joined);
        respondami::config::canonicalize_via_ancestor(&normalized).unwrap_or(normalized)
    };
    let dest_abs = absolutize(dest);
    let exercise_abs = absolutize(&exercise.dir);
    if dest_abs == exercise_abs
        || exercise_abs.starts_with(&dest_abs)
        || dest_abs.starts_with(&exercise_abs)
    {
        anyhow::bail!(
            "refusing to prepare: dest {} is the exercise directory, an ancestor of it, or inside it",
            dest.display()
        );
    }
    if fs::symlink_metadata(dest).is_ok() {
        // A regular file (or other non-directory) at `dest` — e.g.
        // the agent replaced the sibling score directory — must be
        // unlinked; `remove_dir_all` fails on non-directories.
        // `symlink_metadata` (not `exists`) so a dangling symlink
        // takes this branch too; symlinks route to `remove_file`,
        // which unlinks the link itself without following it.
        if dest.is_dir() && !dest.is_symlink() {
            fs::remove_dir_all(dest).context("removing stale working copy")?;
        } else {
            fs::remove_file(dest).context("removing stale working copy")?;
        }
    }
    fs::create_dir_all(dest).context("creating working copy")?;
    // The generated AGENTS.md tells the agent to `cd build` for C++;
    // the pristine exercise ships no `build/` directory, so create
    // any step subdirectory up front instead of letting the agent's
    // first local test attempt fail on a missing directory.
    if let Some(steps) = native_test_command(&exercise.language) {
        for step in &steps {
            if let Some(rel) = step.cwd_rel.filter(|rel| *rel != ".") {
                fs::create_dir_all(dest.join(rel)).context("creating command subdirectory")?;
            }
        }
    }
    // Un-skip only declared test files: solution files that happen to
    // contain `xtest(` or `@Disabled` text must not be mutated.
    let test_files: std::collections::HashSet<&Path> =
        exercise.test_files.iter().map(Path::new).collect();
    for entry in WalkDir::new(&exercise.dir) {
        // Fail rather than score an incomplete work copy: an
        // unreadable pristine entry must surface as a prepare
        // error, not a plausible-looking agent failure.
        let entry = entry.context("walking pristine exercise")?;
        let Ok(relative) = entry.path().strip_prefix(&exercise.dir) else {
            continue;
        };
        if relative.components().any(|component| {
            // A non-UTF-8 component converts to `None`, never to a
            // hidden name; treat any dot-prefixed non-UTF-8 name as
            // hidden so trust-boundary dirs cannot slip in via a
            // byte-level spelling.
            match component.as_os_str().to_str() {
                Some(name) => HIDDEN_DIRS.contains(&name),
                None => component.as_os_str().as_encoded_bytes().first() == Some(&b'.'),
            }
        }) {
            continue;
        }
        // Reference solutions from `files.example` must never reach the
        // agent's working copy.
        if exercise
            .example_files
            .iter()
            .any(|example| Path::new(example) == relative)
        {
            continue;
        }
        let target = dest.join(relative);
        if entry.file_type().is_symlink() {
            // Never follow links out of the pristine checkout.
            eprintln!(
                "polyglot-bench: skipping symlink {} in {}",
                relative.display(),
                exercise.dir.display()
            );
            continue;
        }
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target).context("creating directory in working copy")?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).context("creating parent directory")?;
            }
            fs::copy(entry.path(), &target).context("copying exercise file")?;
            if test_files.contains(relative) {
                unskip_in_place(&target, &exercise.language)?;
            }
        }
    }
    let command = native_test_command(&exercise.language)
        .map(|steps| {
            // Join with `cd` only on a directory change: emitting
            // `cd build` per step breaks the single shell line
            // (`build/build` does not exist on the second step).
            let mut current_dir: Option<&str> = None;
            let mut parts: Vec<String> = Vec::new();
            for step in &steps {
                let target = step.cwd_rel.filter(|rel| *rel != ".");
                if target != current_dir {
                    if let Some(rel) = target {
                        parts.push(format!("cd {rel}"));
                    }
                    current_dir = target;
                }
                parts.push(step.command());
            }
            parts.join(" && ")
        })
        .unwrap_or_else(|| "no native test command".to_string());
    fs::write(
        dest.join("AGENTS.md"),
        format!(
            "# {language}/{name}\n\nRun the tests with:\n\n```sh\n{command}\n```\n",
            language = exercise.language,
            name = exercise.name,
            command = command
        ),
    )
    .context("writing AGENTS.md")?;
    if exercise.language == "javascript" {
        symlink_node_modules(dest)?;
    }
    Ok(())
}

/// Link the pre-installed Jest toolchain into a JavaScript copy so the
/// agent can run `npm test` locally, not just at scoring time.
///
/// # Errors
///
/// Propagates failures removing a stale real `node_modules`
/// directory; a missing `/npm-install` toolchain only warns (the
/// copy is usable outside the container) and a symlink failure
/// warns rather than failing the copy.
pub fn symlink_node_modules(dest: &Path) -> Result<()> {
    let source = Path::new("/npm-install/node_modules");
    let target = dest.join("node_modules");
    // `symlink_metadata` sees dangling links too: `exists()` would
    // report a dangling `node_modules` as absent, then `symlink`
    // would fail with `EEXIST` and the missing toolchain would
    // surface only as a spurious `npm test` failure.
    if !source.exists() {
        // Outside the container there is no pre-installed
        // toolchain to link; say so loudly instead of letting
        // every JavaScript run fail opaquely at `npm test`.
        eprintln!(
            "polyglot-bench: warning: {} not found; JavaScript copy at {} has no linked Jest toolchain (run inside the container for pre-installed dependencies)",
            source.display(),
            dest.display()
        );
        return Ok(());
    }
    // A pristine exercise may ship a real (empty) `node_modules`
    // directory; replace it with the pre-installed link instead
    // of silently leaving the agent without a toolchain. A stale
    // symlink pointing elsewhere is relinked for the same reason:
    // keeping it would silently use the wrong toolchain.
    let stale_symlink = fs::symlink_metadata(&target).is_ok_and(|metadata| {
        metadata.file_type().is_symlink() && fs::read_link(&target).is_ok_and(|link| link != source)
    });
    if stale_symlink {
        fs::remove_file(&target).context("removing stale node_modules symlink")?;
    } else if let Ok(metadata) = fs::symlink_metadata(&target)
        && metadata.is_dir()
        && !metadata.file_type().is_symlink()
    {
        fs::remove_dir_all(&target).context("removing stale node_modules directory")?;
    } else if let Ok(metadata) = fs::symlink_metadata(&target)
        && !metadata.is_dir()
        && !metadata.file_type().is_symlink()
    {
        // A regular file named `node_modules`: not a directory we
        // can replace, so the toolchain stays unlinked; warn
        // instead of letting `npm test` fail opaquely.
        eprintln!(
            "polyglot-bench: {} has a regular file at node_modules; Jest toolchain not linked",
            dest.display()
        );
    }
    if fs::symlink_metadata(&target).is_err()
        && let Err(e) = std::os::unix::fs::symlink(source, &target)
    {
        eprintln!(
            "polyglot-bench: could not link node_modules into {}: {e}",
            dest.display()
        );
    }
    Ok(())
}

/// Apply language-specific un-skipping transforms to a copied file.
/// Files that are not valid UTF-8 are left untouched rather than
/// truncated.
fn unskip_in_place(path: &Path, language: &str) -> Result<()> {
    let Ok(content) = fs::read_to_string(path) else {
        return Ok(());
    };
    let transformed = match language {
        "javascript" if is_js_file(path) => unskip_javascript(&content),
        "java" if path.extension().and_then(|ext| ext.to_str()) == Some("java") => {
            // Drop standalone `@Disabled` lines; strip inline
            // `@Disabled` annotations from kept lines so
            // `@Disabled void testX()` cannot stay disabled.
            // `split_inclusive` keeps each line's original ending
            // (`\n` or `\r\n`) and the final line's newline state.
            // Lines inside a block comment or a `\"\"\"` text block
            // are never dropped or stripped: an `@Disabled` there
            // is text, not an annotation.
            let mut in_block_comment = false;
            let mut in_text_block = false;
            let mut kept: Vec<String> = Vec::new();
            for line in content.split_inclusive('\n') {
                let bare = line.trim_end_matches(['\r', '\n']);
                let ending = &line[bare.len()..];
                if !in_block_comment && !in_text_block && is_standalone_disabled(bare) {
                    update_java_lex_state(bare, &mut in_block_comment, &mut in_text_block);
                    continue;
                }
                let stripped = if in_block_comment || in_text_block {
                    bare.to_string()
                } else {
                    strip_inline_disabled(bare)
                };
                update_java_lex_state(bare, &mut in_block_comment, &mut in_text_block);
                kept.push(format!("{stripped}{ending}"));
            }
            kept.join("")
        }
        _ => return Ok(()),
    };
    if transformed == content {
        return Ok(()); // Nothing to un-skip: leave bytes untouched.
    }
    fs::write(path, transformed).context("writing un-skipped file")?;
    Ok(())
}

/// Scan one Java line, toggling block-comment and text-block state.
/// Strings with escapes are skipped so a `"/*"` or `"\"\"\""` inside a
/// literal does not flip state; `//` ends the scan for the line.
fn update_java_lex_state(line: &str, in_block_comment: &mut bool, in_text_block: &mut bool) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if *in_block_comment {
            if bytes.get(i..i + 2) == Some(b"*/") {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if *in_text_block {
            if bytes.get(i..i + 3) == Some(b"\"\"\"") {
                *in_text_block = false;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        match bytes.get(i..i + 2) {
            Some(b"//") => break,
            Some(b"/*") => {
                *in_block_comment = true;
                i += 2;
            }
            _ if bytes.get(i..i + 3) == Some(b"\"\"\"") => {
                *in_text_block = true;
                i += 3;
            }
            _ if bytes[i] == b'"' => {
                // Skip a regular string literal, honoring escapes.
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        // Guarded: a backslash as the final
                        // byte has no next byte to skip.
                        b'\\' if i + 1 < bytes.len() => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            _ if bytes[i] == b'\'' => {
                // Skip a char literal, honoring escapes, so a quote
                // or comment marker inside it cannot flip state.
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        // Guarded: a backslash as the final
                        // byte has no next byte to skip.
                        b'\\' if i + 1 < bytes.len() => i += 2,
                        b'\'' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            _ => i += 1,
        }
    }
}

/// Whether `line` is solely a `@Disabled` annotation: the name,
/// optionally a single-line balanced `(...)` argument list, then
/// only whitespace and an optional `//` comment. A line carrying
/// another annotation (`@Disabled @Test`), a continued name
/// (`@DisabledFoo`), or an unbalanced multi-line argument list is
/// not standalone and must be kept.
fn is_standalone_disabled(line: &str) -> bool {
    let Some(rest) = line.trim_start().strip_prefix("@Disabled") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return true; // bare `@Disabled`
    };
    if first.is_alphanumeric() || first == '_' || first == '$' {
        return false;
    }
    let mut chars = rest.chars().peekable();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut saw_open = false;
    while let Some(c) = chars.next() {
        match c {
            '"' if !in_string => in_string = true,
            '"' if in_string => in_string = false,
            '\\' if in_string => {
                chars.next();
            }
            '(' if !in_string => {
                depth += 1;
                saw_open = true;
            }
            ')' if !in_string => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                if depth == 0 {
                    // Only whitespace or a `//` comment may follow.
                    let tail: String = chars.collect();
                    let tail = tail.trim_start();
                    return tail.is_empty() || tail.starts_with("//");
                }
            }
            _ => {}
        }
    }
    // No argument list: only whitespace or a comment may follow.
    // An open list reaching end of line is multi-line: keep it.
    !saw_open && (rest.trim_start().is_empty() || rest.trim_start().starts_with("//"))
}

/// Remove inline `@Disabled` / single-line `@Disabled(...)`
/// annotations from a kept Java line, leaving `@Test` and every
/// other token intact. Occurrences inside string/char literals,
/// `//` comments, and `/* ... */` blocks are text, not
/// annotations, and are preserved. A multi-line argument list
/// (unbalanced `(` at end of line) is left untouched so no
/// orphaned argument line remains.
fn strip_inline_disabled(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push_str(&line[i..]);
            break;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            // Copy through the closing `*/` (or end of line).
            let end = line[i + 2..]
                .find("*/")
                .map_or(line.len(), |rel| i + 2 + rel + 2);
            out.push_str(&line[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    // Guarded: a backslash as the final
                    // byte has no next byte to skip.
                    b'\\' if i + 1 < bytes.len() => i += 2,
                    b if b == quote => {
                        i += 1;
                        break;
                    }
                    _ => i += 1,
                }
            }
            out.push_str(&line[start..i]);
            continue;
        }
        if line[i..].starts_with("@Disabled") {
            let after = i + "@Disabled".len();
            let boundary = bytes
                .get(after)
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$'));
            if boundary {
                // Java allows whitespace between the annotation
                // name and its argument list; skip it before
                // deciding whether a balanced `(...)` follows.
                let mut paren = after;
                while bytes.get(paren).is_some_and(u8::is_ascii_whitespace) {
                    paren += 1;
                }
                if bytes.get(paren) == Some(&b'(') {
                    if let Some(end) = balanced_paren_end(line, paren) {
                        i = end;
                        continue;
                    }
                } else {
                    i = after;
                    continue;
                }
            }
        }
        // Copy one UTF-8 char verbatim.
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&line[i..i + ch_len]);
        i += ch_len;
    }
    out
}

/// End offset just past the `)` balancing the `(` at `open`, or
/// `None` when the list does not close on this line. Parentheses
/// inside string literals do not count.
fn balanced_paren_end(line: &str, open: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        // Guarded: a backslash as the final
                        // byte has no next byte to skip.
                        b'\\' if i + 1 < bytes.len() => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Byte length of the escape at `i` (the `\` plus the next char),
/// so a multibyte escaped char does not split a UTF-8 boundary.
fn escape_len(content: &str, i: usize) -> usize {
    1 + content[i + 1..].chars().next().map_or(0, char::len_utf8)
}

/// Push the escape sequence at `i` (backslash plus next char) verbatim.
fn push_escape(content: &str, i: usize, out: &mut String) {
    out.push('\\');
    out.extend(content[i + 1..].chars().next());
}

/// Whether `prev` can continue an identifier, making a following
/// `xtest(` part of a longer name.
fn prev_is_ident(prev: Option<char>) -> bool {
    prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// Rewrite standalone `xtest(` calls to `test(`, leaving occurrences
/// inside longer identifiers (`myxtest(`), string literals, and
/// comments untouched. The scan tracks single/double-quoted strings
/// (with escapes), template literals, `//` line comments, and
/// `/* */` block comments; template `${...}` interpolations are
/// treated as literal text, so a call there stays skipped.
/// Known limitation: regex literals are not tracked, so an
/// `xtest(` inside a `/.../` pattern would be rewritten — no
/// pinned exercise test file contains one.
fn unskip_javascript(content: &str) -> String {
    #[derive(PartialEq, Clone, Copy)]
    enum State {
        Code,
        SingleQuote,
        DoubleQuote,
        Template,
        LineComment,
        BlockComment,
    }
    let mut out = String::with_capacity(content.len());
    let bytes = content.as_bytes();
    let mut i = 0;
    let mut state = State::Code;
    // The last char consumed, for the identifier-boundary check.
    // Escapes occur only inside quote/template states, and the
    // closing quote re-enters Code through the fallthrough below,
    // so `prev` is always exact at the boundary check.
    let mut prev: Option<char> = None;
    while i < bytes.len() {
        match state {
            State::Code => {
                // Unicode-aware boundary: a preceding alphanumeric
                // char (e.g. `é` in `éxtest(`) means the call is part
                // of a longer identifier, not standalone. The
                // previous char is tracked incrementally (`prev`),
                // so this stays linear in the input size.
                if !prev_is_ident(prev) && content[i..].starts_with("xtest(") {
                    out.push_str("test(");
                    i += "xtest(".len();
                    prev = Some('(');
                    continue;
                }
                match bytes[i] {
                    b'\'' => state = State::SingleQuote,
                    b'"' => state = State::DoubleQuote,
                    b'`' => state = State::Template,
                    b'/' if bytes.get(i + 1) == Some(&b'/') => state = State::LineComment,
                    b'/' if bytes.get(i + 1) == Some(&b'*') => state = State::BlockComment,
                    _ => {}
                }
            }
            State::SingleQuote => {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    push_escape(content, i, &mut out);
                    i += escape_len(content, i);
                    continue;
                }
                if bytes[i] == b'\'' {
                    state = State::Code;
                }
            }
            State::DoubleQuote => {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    push_escape(content, i, &mut out);
                    i += escape_len(content, i);
                    continue;
                }
                if bytes[i] == b'"' {
                    state = State::Code;
                }
            }
            State::Template => {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    push_escape(content, i, &mut out);
                    i += escape_len(content, i);
                    continue;
                }
                if bytes[i] == b'`' {
                    state = State::Code;
                }
            }
            State::LineComment => {
                if bytes[i] == b'\n' {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    out.push_str("*/");
                    i += 2;
                    prev = Some('/');
                    state = State::Code;
                    continue;
                }
            }
        }
        let Some(next) = content[i..].chars().next() else {
            break;
        };
        out.push(next);
        prev = Some(next);
        i += next.len_utf8();
    }
    out
}

fn is_js_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("js" | "mjs" | "cjs")
    )
}
