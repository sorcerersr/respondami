//! Tests for `highlight.rs`: detection and token-class styling.

use super::highlight::{Language, detect_language, highlight_lines};
use crate::tui::theme::Theme;
use ratatui::style::Color;
use ratatui::text::Line;

/// Highlight `lines` with the gh-dark theme.
fn hl(lines: &[&str], language: Language) -> Vec<Line<'static>> {
    highlight_lines(
        &lines
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>(),
        language,
        &Theme::gh_dark(),
    )
}

/// Foreground color of the first span whose content is exactly `text`.
fn fg_of(line: &Line, text: &str) -> Option<Color> {
    line.spans
        .iter()
        .find(|span| span.content.as_ref() == text)
        .and_then(|span| span.style.fg)
}

fn assert_fg(line: &Line, text: &str, expected: Color) {
    assert_eq!(
        fg_of(line, text),
        Some(expected),
        "span {text:?} should be {expected:?}"
    );
}

fn theme() -> Theme {
    Theme::gh_dark()
}

// ---------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------

#[test]
fn detect_extension_table() {
    let cases: &[(&str, Language)] = &[
        ("src/main.rs", Language::Rust),
        ("script.py", Language::Python),
        ("app.js", Language::JavaScript),
        ("app.ts", Language::JavaScript),
        ("comp.tsx", Language::JavaScript),
        ("run.sh", Language::Shell),
        ("run.bash", Language::Shell),
        ("data.json", Language::Json),
        ("config.toml", Language::Toml),
        ("config.yaml", Language::Yaml),
        ("config.yml", Language::Yaml),
        ("main.c", Language::C),
        ("main.cpp", Language::C),
        ("App.java", Language::Java),
        ("index.html", Language::Html),
        ("style.css", Language::Css),
    ];
    for (path, expected) in cases {
        assert_eq!(detect_language(path), Some(*expected), "{path}");
    }
}

#[test]
fn detect_extension_case_insensitive() {
    assert_eq!(detect_language("SRC/MAIN.RS"), Some(Language::Rust));
    assert_eq!(detect_language("Script.PY"), Some(Language::Python));
}

#[test]
fn detect_special_filenames() {
    assert_eq!(detect_language("Dockerfile"), Some(Language::Shell));
    assert_eq!(detect_language("Dockerfile.dev"), Some(Language::Shell));
    assert_eq!(detect_language("Makefile"), Some(Language::Shell));
    assert_eq!(detect_language("Cargo.toml"), Some(Language::Toml));
    assert_eq!(detect_language(".bashrc"), Some(Language::Shell));
}

#[test]
fn detect_undetected_returns_none() {
    for path in [
        "notes.txt",
        "unknown",
        "main.go",
        "README",
        ".gitignore",
        "archive.tar.gz",
        "src/main",
    ] {
        assert_eq!(detect_language(path), None, "{path}");
    }
}

// ---------------------------------------------------------------------------
// Token classes per language
// ---------------------------------------------------------------------------

#[test]
fn rust_keyword_number_comment() {
    let theme = theme();
    let out = hl(&["fn main() { let x = 42; } // note"], Language::Rust);
    assert_fg(&out[0], "fn", theme.accent);
    assert_fg(&out[0], "42", theme.warning);
    assert_fg(&out[0], "// note", theme.text_dim);
}

#[test]
fn rust_string_is_success() {
    let theme = theme();
    let out = hl(&[r#"let s = "hi";"#], Language::Rust);
    assert_fg(&out[0], "\"hi\"", theme.success);
}

#[test]
fn python_keyword_and_string() {
    let theme = theme();
    let out = hl(&["def f(): return \"x\""], Language::Python);
    assert_fg(&out[0], "def", theme.accent);
    assert_fg(&out[0], "\"x\"", theme.success);
    let out = hl(&["x = 3 # c"], Language::Python);
    assert_fg(&out[0], "3", theme.warning);
    assert_fg(&out[0], "# c", theme.text_dim);
}

#[test]
fn js_template_literal_is_string() {
    let theme = theme();
    let out = hl(&["const x = `tpl`;"], Language::JavaScript);
    assert_fg(&out[0], "const", theme.accent);
    assert_fg(&out[0], "`tpl`", theme.success);
}

#[test]
fn shell_keyword_and_comment() {
    let theme = theme();
    let out = hl(&["if true; then echo hi; fi # c"], Language::Shell);
    assert_fg(&out[0], "if", theme.accent);
    assert_fg(&out[0], "# c", theme.text_dim);
}

#[test]
fn json_keyword_string_number() {
    let theme = theme();
    let out = hl(&[r#"{"k": true, "n": 12}"#], Language::Json);
    assert_fg(&out[0], "true", theme.accent);
    assert_fg(&out[0], "\"k\"", theme.success);
    assert_fg(&out[0], "12", theme.warning);
}

#[test]
fn toml_section_number_comment() {
    let theme = theme();
    let out = hl(&["[server]", "port = 8080 # c"], Language::Toml);
    assert_fg(&out[0], "[server]", theme.accent);
    assert_fg(&out[1], "8080", theme.warning);
    assert_fg(&out[1], "# c", theme.text_dim);
}

#[test]
fn yaml_boolean_case_insensitive() {
    let theme = theme();
    let out = hl(&["enabled: True # c"], Language::Yaml);
    assert_fg(&out[0], "True", theme.accent);
    assert_fg(&out[0], "# c", theme.text_dim);
}

#[test]
fn c_and_java_keywords() {
    let theme = theme();
    let out = hl(&["int main(void)"], Language::C);
    assert_fg(&out[0], "int", theme.accent);
    let out = hl(&["public class Foo"], Language::Java);
    assert_fg(&out[0], "public", theme.accent);
    assert_fg(&out[0], "class", theme.accent);
}

#[test]
fn html_tag_and_attribute_value() {
    let theme = theme();
    let out = hl(&["<div class=\"x\">"], Language::Html);
    assert_fg(&out[0], "<div", theme.accent);
    assert_fg(&out[0], "\"x\"", theme.success);
    let out = hl(&["<!-- hi -->"], Language::Html);
    assert_fg(&out[0], "<!-- hi -->", theme.text_dim);
}

#[test]
fn css_property_number_comment() {
    let theme = theme();
    let out = hl(&["color: #fff; margin: 10px; /* c */"], Language::Css);
    assert_fg(&out[0], "color", theme.accent);
    assert_fg(&out[0], "10px", theme.warning);
    assert_fg(&out[0], "/* c */", theme.text_dim);
}

// ---------------------------------------------------------------------------
// Multi-line state and totality
// ---------------------------------------------------------------------------

#[test]
fn block_comment_state_spans_lines() {
    let theme = theme();
    let out = hl(&["/* start", "middle", "end */ let x = 1;"], Language::Rust);
    assert_eq!(out.len(), 3);
    assert_fg(&out[0], "/* start", theme.text_dim);
    assert_fg(&out[1], "middle", theme.text_dim);
    assert_fg(&out[2], "end */", theme.text_dim);
    assert_fg(&out[2], "1", theme.warning);
}

#[test]
fn python_triple_string_spans_lines() {
    let theme = theme();
    let out = hl(&["x = \"\"\"a", "b", "c\"\"\""], Language::Python);
    assert_fg(&out[1], "b", theme.success);
}

#[test]
fn js_template_literal_spans_lines() {
    let theme = theme();
    let out = hl(&["const s = `a", "b", "c`;"], Language::JavaScript);
    assert_fg(&out[1], "b", theme.success);
}

#[test]
fn unterminated_string_runs_to_eof_without_panic() {
    let theme = theme();
    let out = hl(&["let s = \"abc"], Language::Rust);
    assert_fg(&out[0], "\"abc", theme.success);
}

#[test]
fn totality_every_input_character_lands_in_a_span() {
    let inputs: &[&str] = &[
        "",
        "'",
        "/* unclosed",
        "héllo wörld",
        "let s = 'x';",
        "a\"b\"c",
        "\\\\",
    ];
    for input in inputs {
        let out = hl(&[input], Language::Rust);
        assert_eq!(out.len(), 1, "{input:?}");
        let joined: String = out[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, *input, "{input:?}");
    }
}

#[test]
fn line_count_is_preserved() {
    let out = hl(&["a", "", "b", "/* x", "y */", "c"], Language::Rust);
    assert_eq!(out.len(), 6);
}

// ---------------------------------------------------------------------------
// Review Fix 1 regressions
// ---------------------------------------------------------------------------

/// H-1: lifetimes are plain, not strings — the line tail stays code-colored.
#[test]
fn rust_lifetime_does_not_swallow_the_line() {
    let theme = theme();
    let out = hl(&["fn f<'a>(x: &'a str) { let y = 1; }"], Language::Rust);
    assert_fg(&out[0], "1", theme.warning);
    assert_fg(&out[0], "fn", theme.accent);
}

/// M-1: CSS `@`-rules and YAML `~` are keywords.
#[test]
fn css_at_rule_and_yaml_null_are_keywords() {
    let theme = theme();
    let out = hl(&["@media screen"], Language::Css);
    assert_fg(&out[0], "@media", theme.accent);
    let out = hl(&["key: ~"], Language::Yaml);
    assert_fg(&out[0], "~", theme.accent);
}

/// M-2: nested block comments stay comments until the outer close.
#[test]
fn nested_block_comment_stays_comment() {
    let theme = theme();
    let out = hl(&["/* a /* b */ c */ let x = 1;"], Language::Rust);
    assert_fg(&out[0], "/* a /* b */ c */", theme.text_dim);
    assert_fg(&out[0], "1", theme.warning);
}

/// L-1: mid-word `#` in shell is not a comment.
#[test]
fn shell_mid_word_hash_is_not_a_comment() {
    let theme = theme();
    let out = hl(&["foo#bar # c"], Language::Shell);
    assert_fg(&out[0], "# c", theme.text_dim);
    assert_eq!(fg_of(&out[0], "foo#bar "), Some(theme.text));
}

// ---------------------------------------------------------------------------
// Read/write wiring: fallback, errors, truncation (AC-3, AC-4, AC-6)
// ---------------------------------------------------------------------------

use super::{ReadToolCall, ToolCallMessage, ToolCallRender, ToolCallVariant, WriteToolCall};
use crate::agent::token_estimation::TokenEstimator;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui_md::HeightAware;

fn read_card(path: &str, result: &str, has_error: bool, expanded: bool) -> ReadToolCall {
    ReadToolCall::from_args(
        result,
        has_error,
        false,
        Some(&serde_json::json!({ "path": path })),
        expanded,
    )
}

fn write_card(path: &str, content: &str, has_error: bool) -> WriteToolCall {
    WriteToolCall::from_args(
        "",
        has_error,
        false,
        Some(&serde_json::json!({ "path": path, "content": content })),
        false,
    )
}

/// AC-3: undetected language falls back to the plain path (`None`).
#[test]
fn undetected_read_and_write_stay_plain() {
    let read = read_card(
        "notes.txt",
        "Showing lines 1-1 of 1:\nfn main() {}",
        false,
        false,
    );
    assert!(read.content_lines_styled(&Theme::gh_dark()).is_none());
    let write = write_card("notes.txt", "def f(): pass", false);
    assert!(write.content_lines_styled(&Theme::gh_dark()).is_none());
}

/// AC-1/AC-2: detected languages produce styled lines.
#[test]
fn detected_read_and_write_produce_styled_lines() {
    let read = read_card(
        "main.rs",
        "Showing lines 1-1 of 1:\nfn main() {}",
        false,
        false,
    );
    assert_eq!(
        read.content_lines_styled(&Theme::gh_dark())
            .map(|v| v.len()),
        Some(1)
    );
    let write = write_card("app.py", "def f(): pass", false);
    assert_eq!(
        write
            .content_lines_styled(&Theme::gh_dark())
            .map(|v| v.len()),
        Some(1)
    );
}

/// AC-4: error cards never highlight, even for a detected language.
#[test]
fn error_cards_never_highlight() {
    let read = read_card("main.rs", "Error: no such file", true, false);
    assert!(read.content_lines_styled(&Theme::gh_dark()).is_none());
    let write = write_card("app.py", "def f(): pass", true);
    assert!(write.content_lines_styled(&Theme::gh_dark()).is_none());
}

/// AC-6: highlighting does not change card height (single render path).
#[test]
fn highlighted_card_height_matches_plain_card() {
    let body: String = (1..=15)
        .map(|n| format!("fn f{n}() {{ let x = {n}; }}"))
        .collect::<Vec<_>>()
        .join("\n");
    let highlighted = ToolCallMessage {
        variant: ToolCallVariant::Read(read_card(
            "main.rs",
            &format!("Showing lines 1-15 of 15:\n{body}"),
            false,
            true,
        )),
    };
    let plain = ToolCallMessage {
        variant: ToolCallVariant::Read(read_card(
            "notes.txt",
            &format!("Showing lines 1-15 of 15:\n{body}"),
            false,
            true,
        )),
    };
    let theme = Theme::gh_dark();
    assert_eq!(highlighted.height(60, &theme), plain.height(60, &theme));
}

/// AC-4 (rendered): an error card renders its body in the error color.
#[test]
fn error_card_renders_in_error_color() {
    let msg = ToolCallMessage {
        variant: ToolCallVariant::Read(read_card("main.rs", "Error: no such file", true, false)),
    };
    let area = Rect::new(0, 0, 60, 6);
    let mut buf = Buffer::empty(area);
    msg.render_into(
        area,
        &mut buf,
        &Theme::gh_dark(),
        false,
        &TokenEstimator::heuristic(),
    );
    let (x, y) = (1..6)
        .find_map(|y| {
            (0..59)
                .find(|&x| buf[(x, y)].symbol() == "E" && buf[(x + 1, y)].symbol() == "r")
                .map(|x| (x, y))
        })
        .expect("error body should be rendered");
    assert_eq!(buf[(x, y)].fg, Theme::gh_dark().error);
}
