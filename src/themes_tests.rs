//! Tests for [`crate::themes`] — hex parsing, strict user-theme validation,
//! directory scanning, and startup theme resolution.

use ratatui::style::Color;

use crate::themes::{
    ThemeEntry, ThemeSource, dark_theme, load_builtin_themes, load_user_themes, parse_hex_color,
    reject_name_collisions, resolve_theme,
};

/// A complete, valid 18-field user theme file.
fn valid_theme_json(name: &str) -> String {
    let mut json = String::new();
    json.push_str("{\n");
    json.push_str(&format!("  \"name\": \"{name}\",\n"));
    for (field, value) in [
        ("bg", "#0d1117"),
        ("bg_dark", "#010409"),
        ("bg_light", "#161b22"),
        ("bg_active", "#171b22"),
        ("text", "#e6edf3"),
        ("text_muted", "#cbced3"),
        ("text_dim", "#6e7681"),
        ("border", "#30363d"),
        ("accent", "#1f6feb"),
        ("green", "#3fb950"),
        ("red", "#ff7b72"),
        ("orange", "#d29922"),
        ("cyan", "#39c5cf"),
        ("blue", "#58a6ff"),
        ("blue_bright", "#79c0ff"),
        ("purple", "#bc8cff"),
    ] {
        json.push_str(&format!("  \"{field}\": \"{value}\",\n"));
    }
    // Drop the trailing comma before the closing brace.
    json.pop();
    json.pop();
    json.push_str("}\n");
    json
}

fn write_theme(dir: &std::path::Path, filename: &str, content: &str) {
    std::fs::write(dir.join(filename), content).unwrap();
}

// ─── hex parser ───

#[test]
fn parse_hex_color_accepts_rrggbb() {
    assert_eq!(
        parse_hex_color("#0d1117").unwrap(),
        Color::Rgb(0x0d, 0x11, 0x17)
    );
    assert_eq!(
        parse_hex_color("#ABCDEF").unwrap(),
        Color::Rgb(0xab, 0xcd, 0xef)
    );
}

#[test]
fn parse_hex_color_rejects_malformed() {
    // Short form
    let _ = parse_hex_color("#0d111").unwrap_err();
    // Alpha suffix (8 digits)
    let _ = parse_hex_color("#6e76811a").unwrap_err();
    // Missing '#'
    let _ = parse_hex_color("0d1117").unwrap_err();
    // Non-hex characters
    let _ = parse_hex_color("#gggggg").unwrap_err();
    // Empty
    let _ = parse_hex_color("#").unwrap_err();
}

// ─── built-in themes ───

#[test]
fn builtin_themes_are_default_and_dark() {
    let entries = load_builtin_themes();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "default");
    assert_eq!(entries[1].name, "dark");
    assert!(entries.iter().all(|e| e.source == ThemeSource::Builtin));
    assert!(entries.iter().all(ThemeEntry::is_selectable));
    assert!(entries.iter().all(|e| e.error.is_none()));
}

#[test]
fn default_builtin_matches_gh_dark() {
    let entries = load_builtin_themes();
    let default = entries[0].theme.as_ref().unwrap();
    let gh_dark = crate::tui::Theme::gh_dark();
    assert_eq!(default.bg, gh_dark.bg);
    assert_eq!(default.bg_dark, gh_dark.bg_dark);
    assert_eq!(default.bg_light, gh_dark.bg_light);
    assert_eq!(default.bg_active, gh_dark.bg_active);
    assert_eq!(default.text, gh_dark.text);
    assert_eq!(default.text_muted, gh_dark.text_muted);
    assert_eq!(default.text_dim, gh_dark.text_dim);
    assert_eq!(default.border, gh_dark.border);
    assert_eq!(default.accent, gh_dark.accent);
    assert_eq!(default.green, gh_dark.green);
    assert_eq!(default.red, gh_dark.red);
    assert_eq!(default.orange, gh_dark.orange);
    assert_eq!(default.cyan, gh_dark.cyan);
    assert_eq!(default.blue, gh_dark.blue);
    assert_eq!(default.blue_bright, gh_dark.blue_bright);
    assert_eq!(default.purple, gh_dark.purple);
}

#[test]
fn dark_builtin_matches_zed_mapping() {
    let dark = dark_theme();
    assert_eq!(dark.bg, Color::Rgb(0x0d, 0x11, 0x17));
    assert_eq!(dark.bg_dark, Color::Rgb(0x01, 0x04, 0x09));
    assert_eq!(dark.bg_light, Color::Rgb(0x16, 0x1b, 0x22));
    assert_eq!(dark.bg_active, Color::Rgb(0x17, 0x1b, 0x22));
    assert_eq!(dark.text, Color::Rgb(0xe6, 0xed, 0xf3));
    assert_eq!(dark.text_muted, Color::Rgb(0xcb, 0xce, 0xd3));
    assert_eq!(dark.text_dim, Color::Rgb(0x6e, 0x76, 0x81));
    assert_eq!(dark.border, Color::Rgb(0x30, 0x36, 0x3d));
    assert_eq!(dark.accent, Color::Rgb(0x1f, 0x6f, 0xeb));
    assert_eq!(dark.green, Color::Rgb(0x3f, 0xb9, 0x50));
    assert_eq!(dark.red, Color::Rgb(0xff, 0x7b, 0x72));
    assert_eq!(dark.orange, Color::Rgb(0xd2, 0x99, 0x22));
    assert_eq!(dark.cyan, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.blue, Color::Rgb(0x58, 0xa6, 0xff));
    assert_eq!(dark.blue_bright, Color::Rgb(0x79, 0xc0, 0xff));
    assert_eq!(dark.purple, Color::Rgb(0xbc, 0x8c, 0xff));
}

// ─── user theme loading ───

#[test]
fn user_theme_valid_file_loads() {
    let dir = tempfile::tempdir().unwrap();
    write_theme(dir.path(), "solarized.json", &valid_theme_json("Solarized"));

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.name, "Solarized");
    assert_eq!(e.source, ThemeSource::User);
    assert!(e.is_selectable());
    assert!(e.error.is_none());
    let theme = e.theme.as_ref().unwrap();
    assert_eq!(theme.bg, Color::Rgb(0x0d, 0x11, 0x17));
    assert_eq!(theme.accent, Color::Rgb(0x1f, 0x6f, 0xeb));
    assert_eq!(theme.purple, Color::Rgb(0xbc, 0x8c, 0xff));
}

#[test]
fn user_theme_missing_field_is_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut json = valid_theme_json("Broken");
    // Remove the "accent" field line.
    let accent_pos = json.find("\"accent\"").unwrap();
    let line_end = json[accent_pos..].find('\n').unwrap() + accent_pos;
    json.replace_range(accent_pos..line_end, "");
    write_theme(dir.path(), "broken.json", &json);

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
    assert_eq!(entries[0].name, "broken"); // stem fallback
}

#[test]
fn user_theme_unknown_field_is_error() {
    let dir = tempfile::tempdir().unwrap();
    let json = valid_theme_json("Extra").replace("\"name\":", "\"extra\": 1, \"name\":");
    write_theme(dir.path(), "extra.json", &json);

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
}

#[test]
fn user_theme_invalid_hex_is_error() {
    let dir = tempfile::tempdir().unwrap();
    let json = valid_theme_json("BadHex").replace("#1f6feb", "#1f6feb1");
    write_theme(dir.path(), "badhex.json", &json);

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
}

#[test]
fn user_theme_invalid_json_is_error() {
    let dir = tempfile::tempdir().unwrap();
    write_theme(dir.path(), "garbage.json", "{ not json at all");

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
    assert_eq!(entries[0].name, "garbage");
}

#[test]
fn user_theme_empty_name_is_error() {
    let dir = tempfile::tempdir().unwrap();
    write_theme(dir.path(), "empty.json", &valid_theme_json(""));

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
}

#[test]
fn user_theme_scan_order_and_filters() {
    let dir = tempfile::tempdir().unwrap();
    write_theme(dir.path(), "b.json", &valid_theme_json("B"));
    write_theme(dir.path(), "a.json", &valid_theme_json("A"));
    write_theme(dir.path(), "notes.txt", "ignored");
    std::fs::create_dir(dir.path().join("subdir.json")).unwrap();

    let entries = load_user_themes(dir.path());
    let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    // Alphabetical by filename; non-json files and directories ignored.
    assert_eq!(names, ["A", "B"]);
}

#[test]
fn user_theme_missing_dir_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let entries = load_user_themes(&dir.path().join("does-not-exist"));
    assert!(entries.is_empty());
}

// ─── startup resolution ───

#[test]
fn resolve_theme_none_falls_back_to_default() {
    let entries = load_builtin_themes();
    let theme = resolve_theme(&entries, None);
    assert_eq!(theme.bg, crate::tui::Theme::gh_dark().bg);
}

#[test]
fn resolve_theme_matches_stored_name() {
    let entries = load_builtin_themes();
    let theme = resolve_theme(&entries, Some("dark"));
    assert_eq!(theme.bg, dark_theme().bg);
}

#[test]
fn resolve_theme_unknown_name_falls_back_to_default() {
    let entries = load_builtin_themes();
    let theme = resolve_theme(&entries, Some("nonexistent"));
    assert_eq!(theme.bg, crate::tui::Theme::gh_dark().bg);
}

#[test]
fn resolve_theme_errored_entry_falls_back_to_default() {
    let dir = tempfile::tempdir().unwrap();
    write_theme(dir.path(), "broken.json", "{ bad");
    let mut entries = load_builtin_themes();
    entries.extend(load_user_themes(dir.path()));

    let theme = resolve_theme(&entries, Some("broken"));
    assert_eq!(theme.bg, crate::tui::Theme::gh_dark().bg);
}

#[test]
fn resolve_theme_first_match_wins_on_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    // Both files claim the same display name; alphabetical order decides.
    write_theme(dir.path(), "a.json", &valid_theme_json("Dupe"));
    write_theme(dir.path(), "b.json", &valid_theme_json("Dupe"));
    let entries = load_user_themes(dir.path());
    let theme = resolve_theme(&entries, Some("Dupe"));
    // a.json's bg is #0d1117 — verify it resolved to a user theme, not the fallback.
    assert_eq!(theme.bg, Color::Rgb(0x0d, 0x11, 0x17));
    assert_ne!(theme.bg, crate::tui::Theme::gh_dark().bg);
}
#[test]
fn reject_name_collisions_marks_later_duplicates() {
    let entries = vec![
        ThemeEntry {
            name: "dup".to_string(),
            source: ThemeSource::Builtin,
            theme: Some(dark_theme()),
            error: None,
        },
        ThemeEntry {
            name: "dup".to_string(),
            source: ThemeSource::User,
            theme: Some(dark_theme()),
            error: None,
        },
        ThemeEntry {
            name: "dup".to_string(),
            source: ThemeSource::User,
            theme: Some(dark_theme()),
            error: None,
        },
        ThemeEntry {
            name: "unique".to_string(),
            source: ThemeSource::User,
            theme: Some(dark_theme()),
            error: None,
        },
    ];
    let out = reject_name_collisions(entries);
    assert!(out[0].is_selectable(), "first occurrence stays selectable");
    assert!(out[1].error.is_some(), "second occurrence errored");
    assert!(out[2].error.is_some(), "third occurrence errored");
    assert!(out[3].is_selectable(), "non-duplicate unaffected");
    assert!(
        out[1].error.as_deref().unwrap().contains("dup"),
        "error message names the collision"
    );
}

#[test]
fn reject_name_collisions_keeps_existing_errors() {
    let entries = vec![
        ThemeEntry {
            name: "broken".to_string(),
            source: ThemeSource::User,
            theme: None,
            error: Some("missing field".to_string()),
        },
        ThemeEntry {
            name: "broken".to_string(),
            source: ThemeSource::User,
            theme: Some(dark_theme()),
            error: None,
        },
    ];
    let out = reject_name_collisions(entries);
    assert_eq!(out[0].error.as_deref(), Some("missing field"));
    assert!(
        out[1].error.is_some(),
        "duplicate of an errored name also rejected"
    );
}
