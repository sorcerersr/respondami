//! Theme discovery and loading.
//!
//! Two built-in themes ship with the binary (`default` = the historical
//! gh-dark colors, `dark` = the Zed GitHub Dark theme adapted to respondami's
//! 16 color fields). User themes live in `<config_dir>/themes/*.json` and use
//! a strict native format: 17 required fields (`name` plus the 16 colors as
//! `#rrggbb` hex strings). A malformed user file never breaks the list — it
//! becomes a [`ThemeEntry`] with an `error` set and is shown (unselectable)
//! in the theme dialog.

use std::path::Path;

use ratatui::style::Color;
use serde::{Deserialize, Deserializer};

use crate::tui::Theme;

/// Where a theme comes from. Drives the name color in the theme dialog
/// (built-ins in `accent`, user themes in `text_muted`), mirroring the
/// welcome screen's skill-source coloring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeSource {
    /// Ships with the binary (`default`, `dark`).
    Builtin,
    /// Loaded from `<config_dir>/themes/*.json`.
    User,
}

/// A theme as shown in the theme dialog: either a successfully loaded theme
/// or a failed user file with the parse/validation error.
#[derive(Debug, Clone)]
pub struct ThemeEntry {
    /// Display name (built-in constant or the file's `name` field).
    pub name: String,
    /// Built-in vs user origin.
    pub source: ThemeSource,
    /// The loaded theme; `None` when the file failed to load.
    pub theme: Option<Theme>,
    /// Parse/validation error message; `None` when the theme loaded.
    pub error: Option<String>,
}

impl ThemeEntry {
    /// Whether the entry can be selected in the dialog.
    #[must_use]
    pub fn is_selectable(&self) -> bool {
        self.theme.is_some()
    }
}

/// One color field as `#rrggbb` in a user theme file.
#[derive(Debug, Clone, Copy)]
struct HexColor(Color);

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        parse_hex_color(&s)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

/// Parse a `#rrggbb` hex string into a [`Color::Rgb`].
///
/// Accepts exactly `#` + 6 hex digits; anything else (short forms, alpha,
/// missing `#`, non-hex characters) is an error.
pub(crate) fn parse_hex_color(s: &str) -> Result<Color, String> {
    let hex = s
        .strip_prefix('#')
        .ok_or_else(|| format!("color {s:?} must start with '#'"))?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("color {s:?} must be 6 hex digits (#rrggbb)"));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|e| format!("color {s:?} invalid: {e}"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|e| format!("color {s:?} invalid: {e}"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|e| format!("color {s:?} invalid: {e}"))?;
    Ok(Color::Rgb(r, g, b))
}

/// Strict on-disk format for a user theme file: `name` plus all 16 color
/// fields, no unknown fields allowed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserThemeFile {
    name: String,
    bg: HexColor,
    bg_dark: HexColor,
    bg_light: HexColor,
    bg_active: HexColor,
    text: HexColor,
    text_muted: HexColor,
    text_dim: HexColor,
    border: HexColor,
    accent: HexColor,
    green: HexColor,
    red: HexColor,
    orange: HexColor,
    cyan: HexColor,
    blue: HexColor,
    blue_bright: HexColor,
    purple: HexColor,
}

impl UserThemeFile {
    fn into_theme(self) -> Theme {
        let Self {
            bg,
            bg_dark,
            bg_light,
            bg_active,
            text,
            text_muted,
            text_dim,
            border,
            accent,
            green,
            red,
            orange,
            cyan,
            blue,
            blue_bright,
            purple,
            ..
        } = self;
        Theme {
            bg: bg.0,
            bg_dark: bg_dark.0,
            bg_light: bg_light.0,
            bg_active: bg_active.0,
            text: text.0,
            text_muted: text_muted.0,
            text_dim: text_dim.0,
            border: border.0,
            accent: accent.0,
            green: green.0,
            red: red.0,
            orange: orange.0,
            cyan: cyan.0,
            blue: blue.0,
            blue_bright: blue_bright.0,
            purple: purple.0,
        }
    }
}

/// The built-in `dark` theme: the Zed "GitHub Dark Default" theme
/// (`githubdarktheme.json`) hand-mapped onto respondami's 17 fields.
/// See `docs/plans/2026-12-16-themes-design.md` for the key-by-key mapping.
#[must_use]
pub fn dark_theme() -> Theme {
    Theme {
        bg: Color::Rgb(0x0d, 0x11, 0x17),       // background
        bg_dark: Color::Rgb(0x01, 0x04, 0x09),  // surface.background
        bg_light: Color::Rgb(0x16, 0x1b, 0x22), // elevated_surface.background
        // editor.active_line.background (#6e76811a) flattened: 10% #6e7681 over #0d1117
        bg_active: Color::Rgb(0x17, 0x1b, 0x22),
        text: Color::Rgb(0xe6, 0xed, 0xf3),        // text
        text_muted: Color::Rgb(0xcb, 0xce, 0xd3),  // text.muted
        text_dim: Color::Rgb(0x6e, 0x76, 0x81),    // ignored
        border: Color::Rgb(0x30, 0x36, 0x3d),      // border
        accent: Color::Rgb(0x1f, 0x6f, 0xeb),      // border.focused
        green: Color::Rgb(0x3f, 0xb9, 0x50),       // terminal.ansi.green
        red: Color::Rgb(0xff, 0x7b, 0x72),         // terminal.ansi.red
        orange: Color::Rgb(0xd2, 0x99, 0x22),      // terminal.ansi.yellow
        cyan: Color::Rgb(0x39, 0xc5, 0xcf),        // terminal.ansi.cyan
        blue: Color::Rgb(0x58, 0xa6, 0xff),        // terminal.ansi.blue
        blue_bright: Color::Rgb(0x79, 0xc0, 0xff), // terminal.ansi.bright_blue
        purple: Color::Rgb(0xbc, 0x8c, 0xff),      // terminal.ansi.magenta
    }
}

/// The built-in themes, in dialog order: `default` first (the historical
/// gh-dark colors and the fallback when no stored theme resolves).
#[must_use]
pub fn load_builtin_themes() -> Vec<ThemeEntry> {
    vec![
        ThemeEntry {
            name: "default".to_string(),
            source: ThemeSource::Builtin,
            theme: Some(Theme::gh_dark()),
            error: None,
        },
        ThemeEntry {
            name: "dark".to_string(),
            source: ThemeSource::Builtin,
            theme: Some(dark_theme()),
            error: None,
        },
    ]
}

/// Load user themes from `dir` (`<config_dir>/themes`).
///
/// Scans `*.json` files in alphabetical filename order. A missing directory
/// or unreadable entry yields no entries (not an error); non-`.json` files
/// are ignored. Each file that fails to parse or validate becomes an errored
/// [`ThemeEntry`] (display name = file stem) so the dialog can show it with
/// an error icon.
#[must_use]
pub fn load_user_themes(dir: &Path) -> Vec<ThemeEntry> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .filter(|p| p.is_file())
        .collect();
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let stem = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    // A file that exists but cannot be read (permissions, I/O)
                    // becomes an errored entry rather than vanishing, so the
                    // problem stays visible in the dialog.
                    return errored(stem, &format!("read failed: {e}"));
                }
            };
            match serde_json::from_str::<UserThemeFile>(&content) {
                Ok(file) => {
                    let name = file.name.trim();
                    if name.is_empty() {
                        errored(stem, "name must not be empty")
                    } else {
                        ThemeEntry {
                            name: name.to_string(),
                            source: ThemeSource::User,
                            theme: Some(file.into_theme()),
                            error: None,
                        }
                    }
                }
                Err(e) => errored(stem, &e.to_string()),
            }
        })
        .collect()
}

fn errored(stem: String, message: &str) -> ThemeEntry {
    ThemeEntry {
        name: stem,
        source: ThemeSource::User,
        theme: None,
        error: Some(message.to_string()),
    }
}

/// Resolve the startup theme from the stored `ui.theme` display name.
///
/// First match wins in order: built-ins, then user themes (alphabetical by
/// filename, as returned by [`load_user_themes`]). A `None`/unknown name, or
/// a match on an errored entry, falls back to the `default` theme.
#[must_use]
pub fn resolve_theme(entries: &[ThemeEntry], stored: Option<&str>) -> Theme {
    let fallback = Theme::gh_dark();
    let Some(stored) = stored else {
        return fallback;
    };
    entries
        .iter()
        .find(|e| e.name == stored && e.is_selectable())
        .and_then(|e| e.theme.clone())
        .unwrap_or(fallback)
}

/// Mark user themes whose display name collides with an earlier entry as errored.
///
/// Theme identity is the display name and entries are matched in order
/// (built-ins first, then user themes alphabetically by filename), so a user
/// file named `dark`/`default` — or a second user file duplicating an earlier
/// user theme's name — would load and appear selectable, yet [`resolve_theme`]
/// would silently resolve the persisted name to the first match on restart,
/// discarding the user's choice. Surfacing collisions as errors keeps them
/// visible (an unselectable `✗` row) instead of silent.
#[must_use]
pub fn reject_name_collisions(entries: Vec<ThemeEntry>) -> Vec<ThemeEntry> {
    let mut seen_names: Vec<String> = Vec::new();
    entries
        .into_iter()
        .map(|e| {
            if e.theme.is_none() {
                // Already errored (parse/read failure); keep as-is and still
                // record its name so later duplicates are caught too.
                seen_names.push(e.name.clone());
                return e;
            }
            if seen_names.contains(&e.name) {
                ThemeEntry {
                    error: Some(format!("name collides with an earlier theme '{}'", e.name)),
                    theme: None,
                    ..e
                }
            } else {
                seen_names.push(e.name.clone());
                e
            }
        })
        .collect()
}

/// Load the full theme list: built-ins first, then user themes from
/// `<config_dir>/themes/`, with name collisions rejected. Single entry point
/// so startup resolution and the dialog always agree.
#[must_use]
pub fn load_all_themes(config_dir: &Path) -> Vec<ThemeEntry> {
    load_all_themes_with_dir(&config_dir.join("themes"))
}

/// Like [`load_all_themes`], but takes the user-themes directory directly.
/// Tests use this (via `Config::themes_dir_override`) to keep `App::new` off
/// the host's real config directory.
#[must_use]
pub fn load_all_themes_with_dir(themes_dir: &Path) -> Vec<ThemeEntry> {
    let mut entries = load_builtin_themes();
    entries.extend(load_user_themes(themes_dir));
    reject_name_collisions(entries)
}
