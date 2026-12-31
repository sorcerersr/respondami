//! Tests for [`crate::themes`] — hex parsing, strict user-theme validation,
//! directory scanning, and startup theme resolution.

use ratatui::style::Color;

use crate::themes::{
    ThemeEntry, ThemeSource, dark_theme, load_builtin_themes, load_user_themes, parse_hex_color,
    reject_name_collisions, resolve_theme,
};

/// A complete, valid 38-field user theme file (name + 37 colors).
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
        ("heading", "#79c0ff"),
        ("link", "#39c5cf"),
        ("inline_code", "#39c5cf"),
        ("list_bullet", "#39c5cf"),
        ("tool_read", "#39c5cf"),
        ("tool_write", "#3fb950"),
        ("tool_edit", "#d29922"),
        ("tool_bash", "#79c0ff"),
        ("tool_grep", "#bc8cff"),
        ("tool_find", "#d2a8c6"),
        ("tool_ls", "#db6d28"),
        ("tool_error", "#ff7b72"),
        ("diff_add", "#3fb950"),
        ("diff_remove", "#ff7b72"),
        ("status_ready", "#3fb950"),
        ("status_streaming", "#58a6ff"),
        ("status_tool_exec", "#d29922"),
        ("status_subagent", "#bc8cff"),
        ("status_compacting", "#bc8cff"),
        ("mode_sdd", "#bc8cff"),
        ("phase_label", "#39c5cf"),
        ("success", "#3fb950"),
        ("warning", "#d29922"),
        ("error", "#ff7b72"),
        ("skill_embedded", "#bc8cff"),
        ("help_heading", "#bc8cff"),
        ("panel_skills", "#bc8cff"),
        ("panel_hooks", "#3fb950"),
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
    assert_eq!(default.heading, gh_dark.heading);
    assert_eq!(default.link, gh_dark.link);
    assert_eq!(default.inline_code, gh_dark.inline_code);
    assert_eq!(default.list_bullet, gh_dark.list_bullet);
    assert_eq!(default.tool_read, gh_dark.tool_read);
    assert_eq!(default.tool_write, gh_dark.tool_write);
    assert_eq!(default.tool_edit, gh_dark.tool_edit);
    assert_eq!(default.tool_bash, gh_dark.tool_bash);
    assert_eq!(default.tool_grep, gh_dark.tool_grep);
    assert_eq!(default.tool_find, gh_dark.tool_find);
    assert_eq!(default.tool_ls, gh_dark.tool_ls);
    assert_eq!(default.tool_error, gh_dark.tool_error);
    assert_eq!(default.diff_add, gh_dark.diff_add);
    assert_eq!(default.diff_remove, gh_dark.diff_remove);
    assert_eq!(default.status_ready, gh_dark.status_ready);
    assert_eq!(default.status_streaming, gh_dark.status_streaming);
    assert_eq!(default.status_tool_exec, gh_dark.status_tool_exec);
    assert_eq!(default.status_subagent, gh_dark.status_subagent);
    assert_eq!(default.status_compacting, gh_dark.status_compacting);
    assert_eq!(default.mode_sdd, gh_dark.mode_sdd);
    assert_eq!(default.phase_label, gh_dark.phase_label);
    assert_eq!(default.success, gh_dark.success);
    assert_eq!(default.warning, gh_dark.warning);
    assert_eq!(default.error, gh_dark.error);
    assert_eq!(default.skill_embedded, gh_dark.skill_embedded);
    assert_eq!(default.help_heading, gh_dark.help_heading);
    assert_eq!(default.panel_skills, gh_dark.panel_skills);
    assert_eq!(default.panel_hooks, gh_dark.panel_hooks);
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
    assert_eq!(dark.heading, Color::Rgb(0x79, 0xc0, 0xff));
    assert_eq!(dark.link, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.inline_code, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.list_bullet, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.tool_read, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.tool_write, Color::Rgb(0x3f, 0xb9, 0x50));
    assert_eq!(dark.tool_edit, Color::Rgb(0xd2, 0x99, 0x22));
    assert_eq!(dark.tool_bash, Color::Rgb(0x79, 0xc0, 0xff));
    assert_eq!(dark.tool_grep, Color::Rgb(0xd7, 0x8b, 0x77));
    assert_eq!(dark.tool_find, Color::Rgb(0xd2, 0xa8, 0xc6));
    assert_eq!(dark.tool_ls, Color::Rgb(0xdb, 0x6d, 0x28));
    assert_eq!(dark.tool_error, Color::Rgb(0xff, 0x7b, 0x72));
    assert_eq!(dark.diff_add, Color::Rgb(0x3f, 0xb9, 0x50));
    assert_eq!(dark.diff_remove, Color::Rgb(0xff, 0x7b, 0x72));
    assert_eq!(dark.status_ready, Color::Rgb(0x3f, 0xb9, 0x50));
    assert_eq!(dark.status_streaming, Color::Rgb(0x58, 0xa6, 0xff));
    assert_eq!(dark.status_tool_exec, Color::Rgb(0xd2, 0x99, 0x22));
    assert_eq!(dark.status_subagent, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.status_compacting, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.mode_sdd, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.phase_label, Color::Rgb(0x39, 0xc5, 0xcf));
    assert_eq!(dark.success, Color::Rgb(0x3f, 0xb9, 0x50));
    assert_eq!(dark.warning, Color::Rgb(0xd2, 0x99, 0x22));
    assert_eq!(dark.error, Color::Rgb(0xff, 0x7b, 0x72));
    assert_eq!(dark.skill_embedded, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.help_heading, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.panel_skills, Color::Rgb(0xbc, 0x8c, 0xff));
    assert_eq!(dark.panel_hooks, Color::Rgb(0x3f, 0xb9, 0x50));
}

// ─── user theme loading ───

#[test]
fn gh_dark_search_tool_colors() {
    use crate::tui::theme::Theme;
    let gh_dark = Theme::gh_dark();
    assert_eq!(gh_dark.tool_grep, Color::Rgb(0xd7, 0x8b, 0x77));
    assert_eq!(gh_dark.tool_find, Color::Rgb(0xd2, 0xa8, 0xc6));
    assert_eq!(gh_dark.tool_ls, Color::Rgb(0xdb, 0x6d, 0x28));
}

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
    assert_eq!(theme.status_subagent, Color::Rgb(0xbc, 0x8c, 0xff));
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
fn user_theme_missing_search_tool_key_is_error() {
    for key in ["tool_grep", "tool_find", "tool_ls"] {
        let dir = tempfile::tempdir().unwrap();
        let json = valid_theme_json("Missing")
            .lines()
            .filter(|line| !line.contains(key))
            .collect::<Vec<_>>()
            .join("\n");
        write_theme(dir.path(), "missing.json", &json);

        let entries = load_user_themes(dir.path());
        assert_eq!(entries.len(), 1, "{key}");
        assert!(!entries[0].is_selectable(), "{key}");
        assert!(entries[0].error.is_some(), "{key}");
    }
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
fn user_theme_old_color_named_format_is_error() {
    let dir = tempfile::tempdir().unwrap();
    // Old format used color-named fields (green, red, etc.) — must fail validation.
    let old_format = concat!(
        "{\n",
        "  \"name\": \"OldTheme\",\n",
        "  \"bg\": \"#0d1117\",\n",
        "  \"bg_dark\": \"#010409\",\n",
        "  \"bg_light\": \"#161b22\",\n",
        "  \"bg_active\": \"#171b22\",\n",
        "  \"text\": \"#e6edf3\",\n",
        "  \"text_muted\": \"#cbced3\",\n",
        "  \"text_dim\": \"#6e7681\",\n",
        "  \"border\": \"#30363d\",\n",
        "  \"accent\": \"#1f6feb\",\n",
        "  \"green\": \"#3fb950\",\n",
        "  \"red\": \"#ff7b72\",\n",
        "  \"orange\": \"#d29922\",\n",
        "  \"cyan\": \"#39c5cf\",\n",
        "  \"blue\": \"#58a6ff\",\n",
        "  \"blue_bright\": \"#79c0ff\",\n",
        "  \"purple\": \"#bc8cff\"\n",
        "}\n",
    );
    write_theme(dir.path(), "old.json", old_format);

    let entries = load_user_themes(dir.path());
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].is_selectable());
    assert!(entries[0].error.is_some());
    assert_eq!(entries[0].name, "old");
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
