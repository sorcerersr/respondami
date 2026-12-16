# Themes

Respondami ships with two built-in color themes, and you can add your own by
dropping JSON files into a themes directory. Switch themes at runtime from the
command palette (`themes`) — colors apply immediately and your choice is
remembered across restarts.

## Built-in Themes

| Name | Description |
|------|-------------|
| `default` | The classic GitHub-dark-inspired palette Respondami has always used. |
| `dark` | The Zed GitHub Dark theme, hand-mapped onto Respondami's color fields. |

## The Themes Directory

User themes live in:

```
~/.config/respondami/themes/
```

Each `*.json` file in that directory is one theme. Files are scanned every time
the theme dialog opens, so dropping a file in and reopening the dialog shows it
without a restart. Non-`.json` files are ignored. A missing directory is fine —
only the built-ins are listed.

## Theme File Format

A theme file is JSON with exactly **17 required fields**: `name` plus the 16
color fields. Every color is a `#rrggbb` hex string (e.g. `"#0d1117"`). The
format is strict:

- Missing fields are errors.
- Unknown (extra) fields are errors.
- Invalid hex (`#rgb`, `#rrggbbzz`, non-hex characters, missing `#`) is an error.
- A non-string or empty `name` is an error.

A file that fails validation never breaks the list — it appears in the theme
dialog with a `✗` icon and the parse error, and cannot be selected.

### Fields

| Field | Purpose |
|-------|---------|
| `name` | Display name shown in the dialog. Also the value stored in `ui.theme`. |
| `bg` | Main background. |
| `bg_dark` | Darker background surfaces. |
| `bg_light` | Lighter background surfaces (panels, headers). |
| `bg_active` | Active/selected row highlight. |
| `text` | Primary text. |
| `text_muted` | Secondary/muted text. |
| `text_dim` | Dimmed text. |
| `border` | Borders and dividers. |
| `accent` | Accent color (built-in theme names, highlights). |
| `green` | Green (success, diffs). |
| `red` | Red (errors, deletions). |
| `orange` | Orange (warnings). |
| `cyan` | Cyan. |
| `blue` | Blue. |
| `blue_bright` | Bright blue. |
| `purple` | Purple. |

### Example

`~/.config/respondami/themes/solarized.json`:

```json
{
  "name": "Solarized",
  "bg": "#002b36",
  "bg_dark": "#00252e",
  "bg_light": "#073642",
  "bg_active": "#0a3a46",
  "text": "#839496",
  "text_muted": "#93a1a1",
  "text_dim": "#657b83",
  "border": "#073642",
  "accent": "#268bd2",
  "green": "#859900",
  "red": "#dc322f",
  "orange": "#b58900",
  "cyan": "#2aa198",
  "blue": "#268bd2",
  "blue_bright": "#6ab0f3",
  "purple": "#6c71c4"
}
```

## Selecting a Theme

Run the `themes` command from the command palette (`Ctrl+G`). The dialog lists
built-ins first, then user themes (alphabetical by filename):

- `●` — the active theme.
- `○` — an available theme.
- `✗` — a theme file that failed to load (shown dimmed with the parse error).

Navigate with `Up`/`Down` (or `j`/`k`). `Enter` applies the highlighted theme —
colors change immediately, the name is written to `ui.theme` in `config.json`,
and the dialog stays open so you can preview themes one by one. `Esc` closes.

## Persistence

The selected theme's display name is stored in `ui.theme` (see
[Configuration](configuration.md)). At startup Respondami matches that name
against the loaded themes; if it is missing, unresolvable, or points at an
errored file, it falls back to `default`. Renaming a theme's `name` field
therefore resets the selection to `default`.