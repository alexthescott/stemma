# Per-user interface preferences and highlight colors

## Context

People pick a highlight color and a light or dark theme, plus a few view settings (such as icons or list) that should follow the account rather than the browser. A highlight has to stay legible in both themes, including custom colors nobody hand-checked.

## Decision

* Preferences are key/value rows in `user_prefs`, on this node only; they never sync. Every value is validated before it is stored, and an unknown or no-longer-valid stored value reads back as the default, so a bad row can never break the page. Account-wide view settings are stored as `ui.<name>`, and only the names and values in `UI_KEYS` are accepted.
* A highlight is used three ways in each theme: as a fill (buttons, the played part of a waveform), as text on the page (small marks and links), and as the background behind text (button labels). Presets carry hand-picked text shades. A custom color gets them computed: darkened on light paper or lightened on dark paper just until it reads at 4.5:1 (WCAG AA), with black or white chosen for text on the fill.
* A custom fill only has to differ from the paper by a low ratio (1.15) in both themes: bright yellows and limes are fine as fills because their labels are black; only near-paper colors are refused.
* Preset ids are stored, so a preset is never renamed.

## Consequences

Any custom color either works in both themes or is refused when set. Removing a preset makes accounts that used it fall back to the default.

## Affected files

- `src/repo/prefs.rs`: `UI_KEYS`, `PRESETS`, `MIN_TEXT_CONTRAST`, `MIN_FILL_CONTRAST`, `palette`, `readable_on`, `on_fill`, `Repo::prefs`, `Repo::set_prefs`, `Repo::set_ui_prefs`
