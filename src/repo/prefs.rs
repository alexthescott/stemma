//! Per-user interface preferences, on this node only. A stored value that is no longer valid reads
//! as the default. Why and how colors are checked: docs/decisions/2026-11-30-repo-ui-prefs.md.

use super::{Repo, RepoError, UserId};
use rusqlite::{params, OptionalExtension};
use std::collections::BTreeMap;

/// Account-wide settings and the values each accepts, stored as `ui.<name>`; anything else is
/// refused.
pub const UI_KEYS: &[(&str, &[&str])] = &[
    ("fileView", &["icons", "list"]),
    (
        "fileSort",
        &[
            "name", "size", "kind", "items", "added", "changed", "by", "plays",
        ],
    ),
    ("historyView", &["list", "graph"]),
    ("historyRail", &["narrow", "wide"]),
    ("autoNext", &["on", "off"]),
];

/// The file list's optional columns. `ui.fileColumns` holds the shown ones, comma-separated, each
/// once ("" for none).
pub const FILE_COLUMNS: &[&str] = &["kind", "items", "size", "added", "changed", "by", "plays"];

fn ui_value_ok(name: &str, value: &str) -> bool {
    if name == "fileColumns" {
        let shown: Vec<&str> = value.split(',').filter(|c| !c.is_empty()).collect();
        return shown.join(",") == value
            && shown
                .iter()
                .enumerate()
                .all(|(i, c)| FILE_COLUMNS.contains(c) && !shown[..i].contains(c));
    }
    UI_KEYS
        .iter()
        .any(|(k, values)| *k == name && values.contains(&value))
}

type Result<T> = std::result::Result<T, RepoError>;

/// Paper (page background) in each theme; text shades are checked against these.
pub const LIGHT_PAPER: [u8; 3] = [0xf3, 0xf3, 0xef];
pub const DARK_PAPER: [u8; 3] = [0x0c, 0x0c, 0x0b];
const LIGHT_INK: [u8; 3] = [0x0d, 0x0d, 0x0d];
const DARK_INK: [u8; 3] = [0xec, 0xeb, 0xe4];

/// WCAG AA for normal-size text.
pub const MIN_TEXT_CONTRAST: f64 = 4.5;
/// Minimum fill-to-paper contrast in both themes. Deliberately low: only near-paper colors vanish.
pub const MIN_FILL_CONTRAST: f64 = 1.15;

pub const DEFAULT_ACCENT: &str = "signal";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shades {
    /// Buttons, waveform, tags.
    pub fill: [u8; 3],
    /// Highlight-colored text on the page.
    pub text: [u8; 3],
    /// Text drawn on top of `fill`.
    pub on: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub light: Shades,
    pub dark: Shades,
}

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub palette: Palette,
}

const fn s(fill: u32, text: u32, on: u32) -> Shades {
    Shades {
        fill: rgb(fill),
        text: rgb(text),
        on: rgb(on),
    }
}

const fn rgb(v: u32) -> [u8; 3] {
    let [_, r, g, b] = v.to_be_bytes();
    [r, g, b]
}

/// The built-in highlights, in display order. Ids are stored, so never rename one.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "signal",
        name: "signal",
        palette: Palette {
            light: s(0xff4a1c, 0xc42d00, 0x000000),
            dark: s(0xff5a2e, 0xff7a52, 0x000000),
        },
    },
    Preset {
        id: "cobalt",
        name: "cobalt",
        palette: Palette {
            light: s(0x2f5bff, 0x2246d6, 0xffffff),
            dark: s(0x6b88ff, 0x93a8ff, 0x000000),
        },
    },
    Preset {
        id: "acid",
        name: "acid",
        palette: Palette {
            light: s(0xb8f400, 0x4a6800, 0x000000),
            dark: s(0xc6ff1a, 0xc6ff1a, 0x000000),
        },
    },
    Preset {
        id: "bubblegum",
        name: "bubblegum",
        palette: Palette {
            light: s(0xff3d9a, 0xc0146a, 0x000000),
            dark: s(0xff5cab, 0xff8cc4, 0x000000),
        },
    },
    Preset {
        id: "tide",
        name: "tide",
        palette: Palette {
            light: s(0x00c2b2, 0x00756b, 0x000000),
            dark: s(0x1fe0cf, 0x5eeadf, 0x000000),
        },
    },
    Preset {
        id: "none",
        name: "none (1-bit)",
        palette: Palette {
            light: Shades {
                fill: LIGHT_INK,
                text: LIGHT_INK,
                on: LIGHT_PAPER,
            },
            dark: Shades {
                fill: DARK_INK,
                text: DARK_INK,
                on: DARK_PAPER,
            },
        },
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
    System,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::System => "system",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "light" => Ok(Theme::Light),
            "dark" => Ok(Theme::Dark),
            "system" => Ok(Theme::System),
            other => Err(RepoError::Invalid(format!(
                "unknown theme {other:?} (use light, dark or system)"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// A preset id, or a custom color as lowercase `#rrggbb`.
    pub accent: String,
    pub theme: Theme,
    pub ui: BTreeMap<String, String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            accent: DEFAULT_ACCENT.to_owned(),
            theme: Theme::System,
            ui: BTreeMap::new(),
        }
    }
}

impl Prefs {
    pub fn palette(&self) -> Palette {
        palette(&self.accent).unwrap_or(PRESETS[0].palette)
    }
}

pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// Parses `#rgb` or `#rrggbb` (any case).
pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = match h.len() {
        3 => {
            // `#abc` is `#aabbcc`: each digit doubled, which is the digit times 17.
            let [hi, lo] = u16::from_str_radix(h, 16).ok()?.to_be_bytes();
            [(hi & 0xf) * 17, (lo >> 4) * 17, (lo & 0xf) * 17]
        }
        6 => {
            let n = u32::from_str_radix(h, 16).ok()?;
            rgb(n)
        }
        _ => return None,
    };
    Some(v)
}

fn channel(c: u8) -> f64 {
    let c = f64::from(c) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance.
pub fn luminance(c: [u8; 3]) -> f64 {
    0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
}

/// WCAG contrast ratio, 1.0 to 21.0.
pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a point between two bytes (t is 0..=1) is itself a byte"
)]
fn mix(c: [u8; 3], toward: u8, t: f64) -> [u8; 3] {
    let m = |v: u8| (f64::from(v) + (f64::from(toward) - f64::from(v)) * t).round() as u8;
    [m(c[0]), m(c[1]), m(c[2])]
}

/// The closest shade of `c` (moving toward black on light paper, white on dark) that reads at
/// `MIN_TEXT_CONTRAST` on `paper`.
fn readable_on(c: [u8; 3], paper: [u8; 3]) -> [u8; 3] {
    let toward = if luminance(paper) > 0.5 { 0 } else { 255 };
    (0..=100)
        .map(|i| mix(c, toward, f64::from(i) / 100.0))
        .find(|&m| contrast(m, paper) >= MIN_TEXT_CONTRAST)
        .unwrap_or([toward; 3])
}

/// Black or white, whichever reads better on `fill` (always at least 4.5:1).
fn on_fill(fill: [u8; 3]) -> [u8; 3] {
    if contrast(fill, [0; 3]) >= contrast(fill, [255; 3]) {
        [0; 3]
    } else {
        [255; 3]
    }
}

fn custom_palette(c: [u8; 3]) -> Result<Palette> {
    for (paper, theme) in [(LIGHT_PAPER, "light"), (DARK_PAPER, "dark")] {
        if contrast(c, paper) < MIN_FILL_CONTRAST {
            return Err(RepoError::Invalid(format!(
                "{} is too close to the {theme} theme's background to show up there; pick a {} color",
                hex(c),
                if theme == "light" { "darker or more saturated" } else { "lighter" }
            )));
        }
    }
    let shades = |paper| Shades {
        fill: c,
        text: readable_on(c, paper),
        on: on_fill(c),
    };
    Ok(Palette {
        light: shades(LIGHT_PAPER),
        dark: shades(DARK_PAPER),
    })
}

/// The palette for a stored or proposed accent value: a preset id or a hex color.
pub fn palette(accent: &str) -> Result<Palette> {
    if let Some(p) = PRESETS.iter().find(|p| p.id == accent) {
        return Ok(p.palette);
    }
    match parse_hex(accent) {
        Some(c) => custom_palette(c),
        None => Err(RepoError::Invalid(format!(
            "unknown highlight {accent:?} (use a preset name or a color like #3fd0c9)"
        ))),
    }
}

/// Validates and normalizes an accent value (presets as-is, colors as lowercase `#rrggbb`).
pub fn normalize_accent(accent: &str) -> Result<String> {
    let accent = accent.trim();
    palette(accent)?;
    Ok(match parse_hex(accent) {
        Some(c) if !PRESETS.iter().any(|p| p.id == accent) => hex(c),
        _ => accent.to_owned(),
    })
}

impl Repo {
    /// Anything missing or no longer valid reads as the default.
    pub fn prefs(&self, user_id: UserId) -> Result<Prefs> {
        let get = |key: &str| -> Result<Option<String>> {
            Ok(self
                .conn
                .query_row(
                    "SELECT value FROM user_prefs WHERE user_id = ?1 AND key = ?2",
                    params![user_id, key],
                    |r| r.get(0),
                )
                .optional()?)
        };
        let mut prefs = Prefs::default();
        if let Some(a) = get("accent")?.filter(|a| palette(a).is_ok()) {
            prefs.accent = a;
        }
        if let Some(t) = get("theme")?.and_then(|t| Theme::parse(&t).ok()) {
            prefs.theme = t;
        }
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM user_prefs WHERE user_id = ?1 AND key LIKE 'ui.%'")?;
        let rows = stmt.query_map(params![user_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (key, value) = row?;
            if let Some(name) = key.strip_prefix("ui.") {
                if ui_value_ok(name, &value) {
                    prefs.ui.insert(name.to_owned(), value);
                }
            }
        }
        Ok(prefs)
    }

    /// Stores whichever of the two are given; nothing if either is bad.
    pub fn set_prefs(
        &mut self,
        user_id: UserId,
        accent: Option<&str>,
        theme: Option<&str>,
    ) -> Result<Prefs> {
        let accent = accent.map(normalize_accent).transpose()?;
        let theme = theme.map(Theme::parse).transpose()?;
        let tx = self.conn.transaction()?;
        let put = |key: &str, value: &str| {
            tx.execute(
                "INSERT INTO user_prefs (user_id, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT (user_id, key) DO UPDATE SET value = excluded.value",
                params![user_id, key, value],
            )
        };
        if let Some(a) = &accent {
            put("accent", a)?;
        }
        if let Some(t) = theme {
            put("theme", t.as_str())?;
        }
        tx.commit()?;
        self.prefs(user_id)
    }

    /// Nothing is stored if any is refused.
    pub fn set_ui_prefs(
        &mut self,
        user_id: UserId,
        values: &BTreeMap<String, String>,
    ) -> Result<Prefs> {
        for (name, value) in values {
            if !ui_value_ok(name, value) {
                return Err(RepoError::Invalid(format!(
                    "unknown setting {name:?}={value:?}"
                )));
            }
        }
        let tx = self.conn.transaction()?;
        for (name, value) in values {
            tx.execute(
                "INSERT INTO user_prefs (user_id, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT (user_id, key) DO UPDATE SET value = excluded.value",
                params![user_id, format!("ui.{name}"), value],
            )?;
        }
        tx.commit()?;
        self.prefs(user_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_columns_take_known_names_once_each() {
        for ok in [
            "",
            "kind",
            "changed,kind,size",
            "kind,items,size,added,changed,by,plays",
        ] {
            assert!(ui_value_ok("fileColumns", ok), "{ok:?}");
        }
        for bad in ["kind,kind", "nope", "kind,", ",kind", "kind,,size", "name"] {
            assert!(!ui_value_ok("fileColumns", bad), "{bad:?}");
        }
        assert!(ui_value_ok("fileSort", "changed"));
    }

    fn check_palette(name: &str, p: &Palette) {
        for (shades, paper, theme) in [
            (p.light, LIGHT_PAPER, "light"),
            (p.dark, DARK_PAPER, "dark"),
        ] {
            let t = contrast(shades.text, paper);
            assert!(t >= MIN_TEXT_CONTRAST, "{name} {theme}: text {t:.2}:1");
            let o = contrast(shades.on, shades.fill);
            assert!(o >= MIN_TEXT_CONTRAST, "{name} {theme}: on-fill {o:.2}:1");
            let f = contrast(shades.fill, paper);
            assert!(f >= MIN_FILL_CONTRAST, "{name} {theme}: fill {f:.2}:1");
        }
    }

    #[test]
    fn every_preset_reads_at_aa_on_both_themes() {
        for p in PRESETS {
            check_palette(p.id, &p.palette);
        }
    }

    #[test]
    fn preset_ids_are_unique_and_never_look_like_colors() {
        let mut ids: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), PRESETS.len());
        assert!(PRESETS.iter().all(|p| !p.id.starts_with('#')));
        assert_eq!(PRESETS[0].id, DEFAULT_ACCENT);
    }

    #[test]
    fn contrast_matches_known_values() {
        assert!((contrast([0; 3], [255; 3]) - 21.0).abs() < 1e-9);
        assert!((contrast([0x77; 3], [255; 3]) - 4.48).abs() < 0.01);
    }

    #[test]
    fn custom_colors_get_readable_shades() {
        for c in [
            "#ffd60a", "#3fd0c9", "#8b5cff", "#808080", "#ff0000", "#00ff00", "#2a2a2a", "#c0c0c0",
            "#0000ff",
        ] {
            let p = palette(c).unwrap_or_else(|e| panic!("{c}: {e}"));
            check_palette(c, &p);
            assert_eq!(hex(p.light.fill), c);
        }
    }

    #[test]
    fn custom_colors_too_close_to_either_paper_are_refused() {
        for c in [
            "#ffffff", "#f3f3ef", "#eeeeee", "#000000", "#0c0c0b", "#151515",
        ] {
            let e = palette(c).unwrap_err().to_string();
            assert!(e.contains("too close"), "{c}: {e}");
        }
    }

    #[test]
    fn accents_normalize_and_bad_ones_are_refused() {
        assert_eq!(normalize_accent("cobalt").unwrap(), "cobalt");
        assert_eq!(normalize_accent("#3FD0C9").unwrap(), "#3fd0c9");
        assert_eq!(normalize_accent(" #f80 ").unwrap(), "#ff8800");
        for bad in ["orange", "#12345", "3fd0c9", "#ggg", "", "#3fd0c9;x"] {
            assert!(normalize_accent(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn prefs_round_trip_default_and_ignore_bad_rows() {
        let dir = tempfile::tempdir().unwrap();
        let dd = crate::repo::DataDir::init(&dir.path().join("store")).unwrap();
        let mut repo = Repo::open(&dd).unwrap();
        let id = repo
            .create_user_with_role("ana", "x", crate::repo::Role::Member)
            .unwrap();
        assert_eq!(repo.prefs(id).unwrap(), Prefs::default());

        let p = repo.set_prefs(id, Some("#3FD0C9"), Some("dark")).unwrap();
        assert_eq!(p.accent, "#3fd0c9");
        assert_eq!(p.theme, Theme::Dark);
        let p = repo.set_prefs(id, Some("tide"), None).unwrap();
        assert_eq!((p.accent.as_str(), p.theme), ("tide", Theme::Dark));

        assert!(repo.set_prefs(id, Some("acid"), Some("sepia")).is_err());
        assert_eq!(repo.prefs(id).unwrap().accent, "tide");

        // A row that is no longer valid (say, a preset that was removed) reads as the default.
        repo.conn
            .execute(
                "UPDATE user_prefs SET value = 'retired' WHERE user_id = ?1 AND key = 'accent'",
                [id],
            )
            .unwrap();
        assert_eq!(repo.prefs(id).unwrap().accent, DEFAULT_ACCENT);

        repo.remove_user("ana").unwrap();
        let n: i64 = repo
            .conn
            .query_row("SELECT count(*) FROM user_prefs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
