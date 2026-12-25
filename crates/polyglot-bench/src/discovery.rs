//! Exercise discovery from a polyglot-benchmark checkout.
//!
//! Scans `<bench>/<lang>/exercises/practice/*/.meta/config.json` for the six
//! languages and reads the Exercism `files` block. Solution files exclude
//! build manifests (`Cargo.toml`, `CMakeLists.txt`), test and example
//! files, `.meta/`/`.docs/` paths, and anything missing on disk. A malformed
//! or missing `.meta/config.json` skips the exercise with a warning.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The six languages in the benchmark suite.
pub const LANGUAGES: [&str; 6] = ["cpp", "go", "java", "javascript", "python", "rust"];

/// One discovered practice exercise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exercise {
    /// Language directory name, e.g. `python`.
    pub language: String,
    /// Exercise directory name, e.g. `two-fer`.
    pub name: String,
    /// Exercise directory in the pristine checkout.
    pub dir: PathBuf,
    /// Solution file paths, relative to `dir`.
    pub solution_files: Vec<String>,
    /// Test file paths, relative to `dir`.
    pub test_files: Vec<String>,
    /// Example (reference solution) file paths, relative to `dir`.
    pub example_files: Vec<String>,
}

impl Exercise {
    /// `lang/name` identifier used by `--only` and in result files.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}/{}", self.language, self.name)
    }
}

/// The subset of `.meta/config.json` the harness consumes.
#[derive(Debug, Deserialize)]
pub(crate) struct MetaConfig {
    #[serde(default)]
    pub(crate) files: MetaFiles,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MetaFiles {
    #[serde(default)]
    pub(crate) solution: Vec<String>,
    #[serde(default)]
    pub(crate) test: Vec<String>,
    #[serde(default)]
    pub(crate) example: Vec<String>,
}

/// Discover all exercises under `bench`, warning on stderr for each skipped
/// exercise. The result is sorted by `lang/name` for stable input to the
/// seeded shuffle.
pub fn discover(bench: &Path) -> Vec<Exercise> {
    let mut exercises = Vec::new();
    for language in LANGUAGES {
        let practice_dir = bench.join(language).join("exercises").join("practice");
        let Ok(entries) = fs::read_dir(&practice_dir) else {
            eprintln!(
                "polyglot-bench: no practice directory at {}",
                practice_dir.display()
            );
            continue;
        };
        let mut dirs: Vec<PathBuf> = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let path = entry.path();
                    if path.is_dir() {
                        dirs.push(path);
                    }
                }
                Err(e) => eprintln!(
                    "polyglot-bench: skipping unreadable entry in {}: {e}",
                    practice_dir.display()
                ),
            }
        }
        dirs.sort();
        for dir in dirs {
            match load_exercise(language, &dir) {
                Ok(exercise) => exercises.push(exercise),
                Err(reason) => {
                    eprintln!(
                        "polyglot-bench: skipping {}/{}: {reason}",
                        language,
                        dir.file_name().map_or_else(
                            || "<unknown>".to_string(),
                            |name| name.to_string_lossy().into_owned()
                        )
                    );
                }
            }
        }
    }
    exercises.sort_by_key(Exercise::id);
    exercises
}

fn load_exercise(language: &str, dir: &Path) -> Result<Exercise, String> {
    let meta_path = dir.join(".meta").join("config.json");
    let raw = fs::read_to_string(&meta_path)
        .map_err(|e| format!("cannot read {}: {e}", meta_path.display()))?;
    let meta: MetaConfig = serde_json::from_str(&raw)
        .map_err(|e| format!("malformed {}: {e}", meta_path.display()))?;

    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "exercise directory has no name".to_string())?;

    // Deduplicate preserving first-seen order: a `.meta` list
    // naming the same file twice (`./sol.py`, `sol.py`) would
    // otherwise list it twice in the prompt addendum.
    let dedup = |files: Vec<String>| -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        files
            .into_iter()
            .filter(|file| seen.insert(file.clone()))
            .collect()
    };
    let solution_files = dedup(
        meta.files
            .solution
            .iter()
            .filter_map(|file| normalize_entry(file))
            .filter(|file| is_solution_file(dir, file, &meta.files))
            .collect(),
    );
    let test_files = dedup(
        meta.files
            .test
            .iter()
            .filter_map(|file| normalize_entry(file))
            .collect(),
    );
    let example_files = dedup(
        meta.files
            .example
            .iter()
            .filter_map(|file| normalize_entry(file))
            .collect(),
    );

    Ok(Exercise {
        language: language.to_string(),
        name,
        dir: dir.to_path_buf(),
        solution_files,
        test_files,
        example_files,
    })
}

/// Lexically normalize a `.meta/config.json` file entry: resolve `.` and
/// `..` components without following symlinks, so `prepare`'s exact-match
/// hiding compares like with like. Returns `None` when the entry is
/// absolute, escapes the exercise directory, or names no file.
pub(crate) fn normalize_entry(file: &str) -> Option<String> {
    use std::path::Component;
    let mut parts: Vec<&str> = Vec::new();
    for component in Path::new(file).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// A file counts as an agent-writable solution file when it is listed as a
/// solution, is not a build manifest, test, or example file, is not under
/// `.meta/`/`.docs/`, and exists on disk.
pub(crate) fn is_solution_file(dir: &Path, file: &str, meta_files: &MetaFiles) -> bool {
    // Never let a meta entry escape the exercise directory.
    let path = Path::new(file);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }
    if Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        // The same manifest list scoring protects: discovery must
        // never promise a manifest as a writable solution file.
        .is_some_and(|name| crate::scoring::MANIFEST_BASENAMES.contains(&name))
    {
        return false;
    }
    // Same component-based hidden-dir rule as `prepare`'s
    // HIDDEN_DIRS, so a nested `.meta/` entry is excluded here
    // too and never promised in the prompt addendum.
    // Non-UTF-8 dot-prefixed components count as hidden too,
    // matching `prepare`'s first-byte rule.
    if Path::new(file)
        .components()
        .any(|component| match component.as_os_str().to_str() {
            Some(name) => matches!(name, ".meta" | ".docs" | ".approaches" | ".git"),
            None => component.as_os_str().as_encoded_bytes().first() == Some(&b'.'),
        })
    {
        return false;
    }
    let is_reserved = |list: &[String]| {
        list.iter()
            .filter_map(|entry| normalize_entry(entry))
            .any(|entry| entry == file)
    };
    if is_reserved(&meta_files.test) || is_reserved(&meta_files.example) {
        return false;
    }
    // Match `prepare` and the scoring overlay: a symlinked entry is not a
    // solution file the agent can write through the working copy.
    matches!(
        std::fs::symlink_metadata(dir.join(file)),
        Ok(metadata) if metadata.file_type().is_file()
    )
}
