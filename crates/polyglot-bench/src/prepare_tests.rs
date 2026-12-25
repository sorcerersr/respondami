use std::fs;

use crate::discovery::Exercise;
use crate::prepare::prepare;

fn fixture_exercise(language: &str) -> (tempfile::TempDir, Exercise) {
    let bench = tempfile::tempdir().unwrap();
    let dir = bench
        .path()
        .join(language)
        .join("exercises")
        .join("practice")
        .join("demo");
    fs::create_dir_all(dir.join(".meta")).unwrap();
    fs::create_dir_all(dir.join(".docs")).unwrap();
    fs::create_dir_all(dir.join(".approaches")).unwrap();
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
    fs::write(
        dir.join(".meta/config.json"),
        r#"{"files": {"solution": ["sol.txt"], "test": ["test.txt"], "example": []}}"#,
    )
    .unwrap();
    fs::write(dir.join(".docs/instructions.md"), "instructions").unwrap();
    fs::write(dir.join(".approaches/notes.md"), "approaches").unwrap();
    fs::write(dir.join("sol.txt"), "solution").unwrap();
    fs::write(dir.join("test.txt"), "test").unwrap();
    let exercise = Exercise {
        language: language.to_string(),
        name: "demo".to_string(),
        dir,
        solution_files: vec!["sol.txt".to_string()],
        test_files: vec!["test.txt".to_string()],
        example_files: vec![],
    };
    (bench, exercise)
}

#[test]
fn preparation_excludes_hidden_dirs_and_creates_no_git() {
    let (_bench, exercise) = fixture_exercise("python");
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();

    assert!(out.join("sol.txt").is_file());
    assert!(out.join("test.txt").is_file());
    assert!(!out.join(".meta").exists(), ".meta excluded");
    assert!(!out.join(".docs").exists(), ".docs excluded");
    assert!(!out.join(".approaches").exists(), ".approaches excluded");
    assert!(!out.join(".git").exists(), "no git repository");
    assert!(out.join("AGENTS.md").is_file());
}

#[test]
fn preparation_skips_example_files() {
    let (bench, mut exercise) = fixture_exercise("python");
    fs::write(
        bench
            .path()
            .join("python/exercises/practice/demo/example.txt"),
        "reference solution",
    )
    .unwrap();
    exercise.example_files = vec!["example.txt".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();

    assert!(
        !out.join("example.txt").exists(),
        "example files stay hidden"
    );
    assert!(out.join("sol.txt").is_file());
}

#[test]
fn agents_md_names_the_native_test_command() {
    let (_bench, exercise) = fixture_exercise("rust");
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let agents = fs::read_to_string(out.join("AGENTS.md")).unwrap();
    assert!(agents.contains("cargo test --offline -- --include-ignored"));
}

#[test]
fn agents_md_cpp_runs_from_the_build_directory() {
    // cmake/make run inside `build/` with the source at `..`; the
    // agent-facing command must cd there once — a second `cd build`
    // would fail (`build/build` does not exist) and short-circuit.
    let (_bench, exercise) = fixture_exercise("cpp");
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let agents = fs::read_to_string(out.join("AGENTS.md")).unwrap();
    assert!(
        agents.contains(
            "cd build && cmake -DEXERCISM_RUN_ALL_TESTS=1 -G 'Unix Makefiles' .. && make"
        ),
        "{agents}"
    );
}

#[test]
fn javascript_unskip_ignores_identifiers() {
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(
        exercise.dir.join("demo.test.js"),
        "myxtest('a', () => {});\nxtest('b', () => {});\n",
    )
    .unwrap();
    exercise.test_files = vec!["demo.test.js".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("demo.test.js")).unwrap();
    assert!(
        copied.contains("myxtest('a'"),
        "longer identifiers untouched"
    );
    assert!(copied.contains("test('b'"), "standalone xtest rewritten");
}

#[test]
fn javascript_unskip_preserves_xtest_in_comments_and_strings() {
    // `xtest(` inside a comment or a string literal must survive:
    // rewriting assertion literals would change what the pristine
    // suite checks. Only the bare call is un-skipped.
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(
        exercise.dir.join("demo.test.js"),
        "// xtest('commented out')\nconst label = 'xtest(';\n/* xtest('block') */\nxtest('real', () => {});\n",
    )
    .unwrap();
    exercise.test_files = vec!["demo.test.js".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("demo.test.js")).unwrap();
    assert!(copied.contains("// xtest('commented out')"), "{copied}");
    assert!(copied.contains("const label = 'xtest(';"), "{copied}");
    assert!(copied.contains("/* xtest('block') */"), "{copied}");
    assert!(copied.contains("test('real'"), "{copied}");
}

#[test]
fn java_unskip_drops_only_standalone_disabled_lines() {
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "    @Disabled\n    @Test\n    void a() {}\n    @Disabled @Test\n    void b() {}\n    // @Disabled note\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(
        !copied.contains("    @Disabled\n"),
        "standalone annotation dropped"
    );
    assert!(
        copied.contains("    @Test\n    void b()"),
        "combined line keeps @Test: {copied}"
    );
    assert!(copied.contains("// @Disabled note"), "comment survives");
}

#[test]
fn java_unskip_keeps_combined_and_multiline_disabled() {
    // `@Disabled("reason") @Test` must not lose its `@Test` (a
    // vacuous pass), and a multi-line `@Disabled(` must not be
    // truncated to orphaned argument lines.
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "    @Disabled(\"reason\") @Test\n    void a() {}\n    @Disabled(\n        \"reason\"\n    )\n    @Test\n    void b() {}\n    @Disabled(\"reason\")\n    @Test\n    void c() {}\n    @Disabled // TODO\n    @Test\n    void d() {}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(
        copied.contains("    @Test\n    void a()"),
        "combined line keeps @Test: {copied}"
    );
    assert!(
        copied.contains("@Disabled(\n        \"reason\"\n    )"),
        "multi-line annotation survives whole: {copied}"
    );
    assert_eq!(copied.matches("@Disabled").count(), 1, "{copied}");
    assert_eq!(copied.matches("@Test").count(), 4, "{copied}");
}

#[test]
fn javascript_unskip_rewrites_xtest() {
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(
        exercise.dir.join("demo.test.js"),
        "xtest('a', () => {});\ntest('b', () => {});\n",
    )
    .unwrap();
    exercise.test_files = vec!["demo.test.js".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("demo.test.js")).unwrap();
    assert!(!copied.contains("xtest("));
    assert!(copied.contains("test('a'"));
}

#[test]
fn java_unskip_removes_disabled_annotations() {
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "@Disabled\nvoid testA() {}\n@Test\nvoid testB() {}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(!copied.contains("@Disabled"));
    assert!(copied.contains("void testA() {}"));
    assert!(copied.contains("@Test"));
}

#[test]
fn unskip_never_touches_solution_files() {
    // `sol.txt` is the solution file, not a test file: skip-shaped
    // text in it must be copied verbatim.
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(exercise.dir.join("sol.txt"), "const label = 'xtest(';\n").unwrap();
    exercise.solution_files = vec!["sol.txt".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("sol.txt")).unwrap();
    assert!(copied.contains("'xtest('"), "solution file copied verbatim");
}

#[test]
fn rust_files_are_copied_verbatim() {
    let (_bench, exercise) = fixture_exercise("rust");
    fs::write(exercise.dir.join("test.txt"), "#[ignore]\nfn test_a() {}\n").unwrap();
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("test.txt")).unwrap();
    assert!(
        copied.contains("#[ignore]"),
        "flags handle un-skip, not edits"
    );
}

#[test]
fn preparation_replaces_dangling_symlink_at_dest() {
    // An agent may leave `work/` as a dangling symlink; `exists()`
    // follows it and would skip stale removal, then `create_dir_all`
    // would fail with `AlreadyExists`.
    let (_bench, exercise) = fixture_exercise("python");
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    std::os::unix::fs::symlink(dest.path().join("nowhere"), &out).unwrap();
    prepare(&exercise, &out).unwrap();
    assert!(out.is_dir());
    assert!(!out.is_symlink());
    assert!(out.join("sol.txt").is_file());
}

#[test]
fn java_unskip_leaves_file_without_disabled_untouched() {
    // No annotation to drop: bytes (CRLF endings, no trailing
    // newline) must survive preparation unchanged.
    let (_bench, mut exercise) = fixture_exercise("java");
    let original = "class DemoTest {\r\n    @Test\r\n    void a() {}\r\n}";
    fs::write(exercise.dir.join("DemoTest.java"), original).unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    assert_eq!(
        fs::read(out.join("DemoTest.java")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn cpp_preparation_creates_build_directory() {
    let (_bench, exercise) = fixture_exercise("cpp");
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    assert!(out.join("build").is_dir());
}

#[test]
fn javascript_unskip_handles_multibyte_escape_without_panic() {
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(
        exercise.dir.join("demo.test.js"),
        "const label = '\\\\é xtest('; xtest('real', () => {});\n",
    )
    .unwrap();
    exercise.test_files = vec!["demo.test.js".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("demo.test.js")).unwrap();
    assert!(copied.contains("'\\\\é xtest('"), "{copied}");
    assert!(copied.contains("test('real'"), "{copied}");
}

#[test]
fn java_unskip_keeps_disabled_inside_block_comments_and_text_blocks() {
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "/*\n@Disabled\n*/\n@Disabled\nclass DemoTest {\n    String s = \"\"\"\n@Disabled\n    \"\"\";\n}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert_eq!(copied.matches("@Disabled").count(), 2, "{copied}");
    assert!(copied.contains("/*\n@Disabled\n*/"), "{copied}");
    assert!(copied.contains("\"\"\"\n@Disabled\n    \"\"\""), "{copied}");
}

#[test]
fn java_unskip_strips_inline_disabled_from_method_declarations() {
    // `@Disabled` on the same line as the method must not leave
    // the test disabled; `@Disabled` in a string or comment is
    // text and must survive.
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "    @Disabled void a() {}\n    @Disabled(\"reason\") void b() {}\n    String label = \"@Disabled\";\n    // @Disabled void c() {}\n    @DisabledFoo void d() {}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(copied.contains("void a()"), "{copied}");
    assert!(copied.contains("void b()"), "{copied}");
    assert_eq!(copied.matches("@Disabled").count(), 3, "{copied}");
    assert!(copied.contains("\"@Disabled\""), "string literal survives");
    assert!(copied.contains("// @Disabled void c()"), "comment survives");
    assert!(
        copied.contains("@DisabledFoo"),
        "longer identifier survives"
    );
}

#[test]
fn javascript_unskip_template_literal_interpolation_is_documented_limitation() {
    // Template literals are scanned as opaque text, so `xtest(`
    // inside a `${...}` interpolation is NOT rewritten. The pinned
    // checkout was scanned (0 hits among 832 `xtest(` occurrences),
    // so no scored exercise depends on this; this test pins the
    // limitation so a future change is deliberate.
    let (_bench, mut exercise) = fixture_exercise("javascript");
    fs::write(
        exercise.dir.join("demo.test.js"),
        "const label = `value: ${xtest('nested')}`;\nxtest('top', () => {});\n",
    )
    .unwrap();
    exercise.test_files = vec!["demo.test.js".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("demo.test.js")).unwrap();
    assert!(copied.contains("${xtest('nested')}"), "{copied}");
    assert!(copied.contains("test('top'"), "{copied}");
}

#[test]
fn java_unskip_strips_inline_disabled_with_space_before_paren() {
    // Whitespace between the annotation name and its argument list
    // is legal Java; the whole annotation must go, not just the name.
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "    @Disabled (\"reason\") void a() {}\n    @Disabled  (\"reason\") void b() {}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(!copied.contains("@Disabled"), "{copied}");
    assert!(!copied.contains("reason"), "{copied}");
    assert!(copied.contains("void a()"), "{copied}");
    assert!(copied.contains("void b()"), "{copied}");
}

#[test]
fn java_unskip_trailing_backslash_in_literal_does_not_panic() {
    // A string literal ending in a backslash (unterminated) must
    // not drive the escape advance past the end of the line.
    let (_bench, mut exercise) = fixture_exercise("java");
    fs::write(
        exercise.dir.join("DemoTest.java"),
        "    String s = \"abc\\\n    @Disabled void a() {}\n",
    )
    .unwrap();
    exercise.test_files = vec!["DemoTest.java".to_string()];
    let dest = tempfile::tempdir().unwrap();
    let out = dest.path().join("work");
    prepare(&exercise, &out).unwrap();
    let copied = fs::read_to_string(out.join("DemoTest.java")).unwrap();
    assert!(!copied.contains("@Disabled"), "{copied}");
    assert!(copied.contains("void a()"), "{copied}");
}
