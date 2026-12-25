use std::fs;
use std::path::Path;

use crate::discovery::{Exercise, discover};

/// Build a mini-checkout: one exercise per language plus two bad ones
/// (malformed config, missing config) and one exercise with solution-file
/// exclusions to exercise.
fn fixture(bench: &Path) {
    for language in ["cpp", "go", "java", "javascript", "python", "rust"] {
        let dir = bench
            .join(language)
            .join("exercises")
            .join("practice")
            .join(format!("{language}-ex"));
        fs::create_dir_all(dir.join(".meta")).unwrap();
        fs::create_dir_all(dir.join(".docs")).unwrap();
        fs::write(
            dir.join(".meta/config.json"),
            r#"{"files": {"solution": ["sol.txt"], "test": ["test.txt"],
                "example": ["example.txt"]}}"#,
        )
        .unwrap();
        fs::write(dir.join("sol.txt"), "solution").unwrap();
        fs::write(dir.join("test.txt"), "test").unwrap();
        fs::write(dir.join("example.txt"), "example").unwrap();
    }

    // Exclusions: Cargo.toml, test file, example file, .meta path, missing.
    let rust = bench
        .join("rust")
        .join("exercises")
        .join("practice")
        .join("exclusions");
    fs::create_dir_all(rust.join(".meta")).unwrap();
    fs::write(
        rust.join(".meta/config.json"),
        r#"{"files": {"solution": ["lib.rs", "Cargo.toml", "go.mod", "lib_test.rs",
            ".meta/config.json", "missing.rs", "subdir"], "test": ["lib_test.rs"],
            "example": ["example.rs"]}}"#,
    )
    .unwrap();
    fs::write(rust.join("lib.rs"), "").unwrap();
    fs::write(rust.join("Cargo.toml"), "").unwrap();
    fs::write(rust.join("go.mod"), "").unwrap();
    fs::write(rust.join("lib_test.rs"), "").unwrap();
    // `subdir` is a directory, not a file: `is_solution_file`'s
    // `is_file` check must drop it from the solution list.
    fs::create_dir_all(rust.join("subdir")).unwrap();

    // Malformed config and missing config: both must be skipped.
    let bad = bench
        .join("python")
        .join("exercises")
        .join("practice")
        .join("malformed");
    fs::create_dir_all(bad.join(".meta")).unwrap();
    fs::write(bad.join(".meta/config.json"), "{not json").unwrap();

    let missing = bench
        .join("python")
        .join("exercises")
        .join("practice")
        .join("no-config");
    fs::create_dir_all(&missing).unwrap();
    fs::write(missing.join("sol.py"), "").unwrap();
}

#[test]
#[ignore = "requires a pinned polyglot checkout; set POLYGLOT_BENCH_DIR to run"]
fn discovers_pinned_checkout_when_env_set() {
    let Ok(bench) = std::env::var("POLYGLOT_BENCH_DIR") else {
        return;
    };
    let found = discover(Path::new(&bench));
    assert_eq!(found.len(), 225, "pinned checkout must yield 225 exercises");
    // The JS un-skipper does not track regex literals, so pin the
    // premise: no JavaScript test file may hold `xtest(` inside a
    // `/.../` span. If this fires, teach the scanner regex state.
    for exercise in found
        .iter()
        .filter(|exercise| exercise.language == "javascript")
    {
        for test_file in &exercise.test_files {
            let path = exercise.dir.join(test_file);
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            for (line_no, line) in content.lines().enumerate() {
                let mut rest = line;
                while let Some(open) = rest.find('/') {
                    let after = &rest[open + 1..];
                    let Some(close) = after.find('/') else {
                        break;
                    };
                    assert!(
                        !after[..close].contains("xtest("),
                        "{}:{}: regex literal contains xtest(",
                        path.display(),
                        line_no + 1
                    );
                    rest = &after[close + 1..];
                }
            }
        }
    }
}

#[test]
fn discovers_one_exercise_per_language_sorted() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let found = discover(dir.path());
    let ids: Vec<String> = found.iter().map(Exercise::id).collect();
    assert_eq!(
        ids,
        vec![
            "cpp/cpp-ex",
            "go/go-ex",
            "java/java-ex",
            "javascript/javascript-ex",
            "python/python-ex",
            "rust/exclusions",
            "rust/rust-ex",
        ]
    );
}

#[test]
fn solution_files_exclude_manifests_tests_examples_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let found = discover(dir.path());
    let exclusions = found
        .iter()
        .find(|exercise| exercise.name == "exclusions")
        .expect("exclusions exercise");
    assert_eq!(exclusions.solution_files, vec!["lib.rs"]);
    assert_eq!(exclusions.test_files, vec!["lib_test.rs"]);
    assert_eq!(exclusions.example_files, vec!["example.rs"]);
}

#[test]
fn non_normalized_entries_are_lexically_normalized() {
    let dir = tempfile::tempdir().unwrap();
    let exercise = dir
        .path()
        .join("python")
        .join("exercises")
        .join("practice")
        .join("spellings");
    fs::create_dir_all(exercise.join(".meta")).unwrap();
    fs::create_dir_all(exercise.join("sub")).unwrap();
    fs::write(
        exercise.join(".meta/config.json"),
        r#"{"files": {"solution": ["./sol.py"], "test": ["sub/../test.py"], "example": ["./example.py"]}}"#,
    )
    .unwrap();
    fs::write(exercise.join("sol.py"), "").unwrap();
    fs::write(exercise.join("test.py"), "").unwrap();
    fs::write(exercise.join("example.py"), "").unwrap();
    let found = discover(dir.path());
    let [only] = found.as_slice() else {
        panic!("expected exactly one exercise, found {found:?}")
    };
    assert_eq!(only.solution_files, vec!["sol.py".to_string()]);
    assert_eq!(only.test_files, vec!["test.py".to_string()]);
    assert_eq!(only.example_files, vec!["example.py".to_string()]);
}

#[test]
fn malformed_and_missing_configs_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let found = discover(dir.path());
    assert!(!found.iter().any(|e| e.name == "malformed"));
    assert!(!found.iter().any(|e| e.name == "no-config"));
}

#[test]
fn empty_bench_discovers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(discover(dir.path()).len(), 0);
}
