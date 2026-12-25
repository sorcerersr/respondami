//! Prompt assembly from an exercise's `.docs` files.
//!
//! Concatenates `introduction.md`, `instructions.md`, and
//! `instructions.append.md` (each optional — a missing file contributes an
//! empty section), then appends Aider's addendum naming the solution files
//! by basename.

use std::borrow::Cow;
use std::fs;
use std::path::Path;

use crate::discovery::Exercise;

/// Build the task prompt for `exercise`.
///
/// Missing doc files are treated as empty sections; the addendum always
/// lists the exercise's solution files by basename.
#[must_use]
pub fn assemble_prompt(exercise: &Exercise) -> String {
    let docs = exercise.dir.join(".docs");
    let sections = [
        read_doc(&docs.join("introduction.md")),
        read_doc(&docs.join("instructions.md")),
        read_doc(&docs.join("instructions.append.md")),
    ];
    let mut prompt = String::new();
    for section in sections {
        let trimmed = section.trim();
        if !trimmed.is_empty() {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(trimmed);
        }
    }
    // Discovery already filters build manifests (Cargo.toml,
    // CMakeLists.txt), test/example files, hidden paths, and missing
    // entries; an empty list therefore means no writable target file,
    // and the generic addendum below is the right answer.
    let files = exercise.solution_files.clone();
    let basenames: Vec<Cow<'_, str>> = files
        .iter()
        .filter_map(|file| Path::new(file).file_name())
        .map(|name| {
            name.to_str()
                .map(Cow::Borrowed)
                .unwrap_or_else(|| Cow::Owned(name.to_string_lossy().into_owned()))
        })
        .collect();
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    if basenames.is_empty() {
        prompt.push_str(&format!(
            "You are an expert programmer. Please solve this coding kata in {language}.",
            language = exercise.language
        ));
    } else {
        prompt.push_str(&format!(
            "You are an expert programmer. Please solve this coding kata in \
             {language}. Write the solution in the following file(s): {files}.",
            language = exercise.language,
            files = basenames.join(", ")
        ));
    }
    prompt
}

fn read_doc(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            if std::str::from_utf8(&bytes).is_err() {
                eprintln!(
                    "polyglot-bench: doc {} is not valid UTF-8; substituting replacement characters",
                    path.display()
                );
            }
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            eprintln!(
                "polyglot-bench: unreadable doc {}: {e}; dropping the section",
                path.display()
            );
            String::new()
        }
    }
}
