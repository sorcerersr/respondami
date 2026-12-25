use std::fs;
use std::path::PathBuf;

use crate::discovery::Exercise;
use crate::prompt::assemble_prompt;

fn exercise(dir: PathBuf, solution_files: Vec<&str>) -> Exercise {
    Exercise {
        language: "python".to_string(),
        name: "two-fer".to_string(),
        dir,
        solution_files: solution_files.into_iter().map(str::to_string).collect(),
        test_files: vec![],
        example_files: vec![],
    }
}

#[test]
fn assembles_all_three_docs_plus_addendum() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".docs")).unwrap();
    fs::write(dir.path().join(".docs/introduction.md"), "Intro text.").unwrap();
    fs::write(dir.path().join(".docs/instructions.md"), "Do the thing.").unwrap();
    fs::write(
        dir.path().join(".docs/instructions.append.md"),
        "Extra notes.",
    )
    .unwrap();

    let prompt = assemble_prompt(&exercise(dir.path().to_path_buf(), vec!["two_fer.py"]));

    assert!(prompt.contains("Intro text."));
    assert!(prompt.contains("Do the thing."));
    assert!(prompt.contains("Extra notes."));
    assert!(prompt.contains("two_fer.py"));
    assert!(prompt.contains("python"));
    assert!(
        prompt.find("Intro text.").unwrap() < prompt.find("Do the thing.").unwrap(),
        "introduction precedes instructions"
    );
}

#[test]
fn missing_docs_are_treated_as_empty() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = assemble_prompt(&exercise(
        dir.path().to_path_buf(),
        vec!["nested/two_fer.py"],
    ));
    assert!(
        prompt.contains("two_fer.py"),
        "addendum still present: {prompt}"
    );
    assert!(!prompt.contains("Intro"));
}

#[test]
fn empty_solution_list_uses_generic_addendum() {
    // Discovery filters build manifests, test/example files, hidden
    // paths, and missing entries; an empty list must not fall back to
    // re-reading the raw manifest and naming a test file as a target.
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join(".meta")).unwrap();
    fs::write(
        dir.path().join(".meta/config.json"),
        r#"{"files": {"solution": ["two_fer_test.py", "Cargo.toml", "missing.py"], "test": ["two_fer_test.py"], "example": []}}"#,
    )
    .unwrap();
    fs::write(dir.path().join("two_fer_test.py"), "tests").unwrap();
    fs::write(dir.path().join("Cargo.toml"), "manifest").unwrap();

    let prompt = assemble_prompt(&exercise(dir.path().to_path_buf(), vec![]));

    assert!(!prompt.contains("two_fer_test.py"), "{prompt}");
    assert!(!prompt.contains("Cargo.toml"), "{prompt}");
    assert!(!prompt.contains("Write the solution"), "{prompt}");
    assert!(
        prompt.ends_with("solve this coding kata in python."),
        "{prompt}"
    );
}

#[test]
fn addendum_uses_basenames_only() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = assemble_prompt(&exercise(
        dir.path().to_path_buf(),
        vec!["src/lib.rs", "Cargo.toml"],
    ));
    assert!(prompt.contains("lib.rs"));
    assert!(!prompt.contains("src/lib.rs"));
}
