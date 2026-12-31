# Themes

Respondami ships with two built-in color themes, and you can add your own by
dropping JSON files into a themes directory. Switch themes at runtime from the
command palette (`themes`) — colors apply immediately and your choice is
remembered across restarts.

## Built-in Themes

| Name | Description |
|------|-------------|
| `default` | The classic GitHub-dark-inspired palette Respondami has always used. |
| `dark` | Respondami dark palette. |

### Default theme

![Respondami default theme](images/themes/default.png)

### Dark theme

![Respondami dark theme](images/themes/dark.png)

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

A theme file is JSON with exactly **38 required fields**: `name` plus the 37
semantic color fields. Every color is a `#rrggbb` hex string (e.g. `"#0d1117"`).
The format is strict:

- Missing fields are errors.
- Unknown (extra) fields are errors.
- Invalid hex (`#rgb`, `#rrggbbzz`, non-hex characters, missing `#`) is an error.
- A non-string or empty `name` is an error.

A file that fails validation never breaks the list — it appears in the theme
dialog with a `✗` icon and the parse error, and cannot be selected.

### Fields

Fields are named by usage (semantic roles), not by color.

**Neutral palette**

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

**Text & markdown**

| Field | Purpose |
|-------|---------|
| `heading` | Markdown headings. |
| `link` | Markdown links. |
| `inline_code` | Inline code spans. |
| `list_bullet` | List bullet markers. |

**Tool calls**

| Field | Purpose |
|-------|---------|
| `tool_read` | Read tool call header. |
| `tool_write` | Write tool call header. |
| `tool_edit` | Edit tool call header. |
| `tool_bash` | Bash tool call header. |
| `tool_grep` | Grep tool call header. |
| `tool_find` | Find tool call header. |
| `tool_ls` | Ls tool call header. |
| `tool_error` | Failed tool call header. |
| `diff_add` | Added lines in diffs. |
| `diff_remove` | Removed lines in diffs. |

**Status bar & state**

| Field | Purpose |
|-------|---------|
| `status_ready` | Idle/ready status indicator. |
| `status_streaming` | Streaming status indicator. |
| `status_tool_exec` | Tool-executing status indicator. |
| `status_subagent` | Subagent activity indicator. |
| `status_compacting` | Compaction-in-progress status indicator. |
| `mode_sdd` | SDD work-mode badge. |
| `phase_label` | Phase label in the status bar. |

**Generic semantic roles**

| Field | Purpose |
|-------|---------|
| `success` | General success color. |
| `warning` | Warnings. |
| `error` | Errors. |

**Misc**

| Field | Purpose |
|-------|---------|
| `skill_embedded` | "Embedded" source tag in the skills panel. |
| `help_heading` | Section headings in the help popup. |
| `panel_skills` | Skills panel header and border (welcome screen). |
| `panel_hooks` | Hooks panel header and border (welcome screen). |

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
  "heading": "#6ab0f3",
  "link": "#2aa198",
  "inline_code": "#2aa198",
  "list_bullet": "#2aa198",
  "tool_read": "#2aa198",
  "tool_write": "#859900",
  "tool_edit": "#b58900",
  "tool_bash": "#268bd2",
  "tool_grep": "#6c71c4",
  "tool_find": "#d2a8c6",
  "tool_ls": "#db6d28",
  "tool_error": "#dc322f",
  "diff_add": "#859900",
  "diff_remove": "#dc322f",
  "status_ready": "#859900",
  "status_streaming": "#268bd2",
  "status_tool_exec": "#b58900",
  "status_subagent": "#6c71c4",
  "status_compacting": "#6c71c4",
  "mode_sdd": "#6c71c4",
  "phase_label": "#2aa198",
  "success": "#859900",
  "warning": "#b58900",
  "error": "#dc322f",
  "skill_embedded": "#6c71c4",
  "help_heading": "#6c71c4",
  "panel_skills": "#6c71c4",
  "panel_hooks": "#859900"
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