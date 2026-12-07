//! The tray icon: the stemma mark, with a corner glyph for each state.
//! Why it looks like this: docs/decisions/2026-12-07-tray-icon-mark.md

use super::model::Dot;

pub const CELLS: usize = 16;

/// One frame: a row per line of the 16-cell grid, the low bit the leftmost cell.
pub type Frame = [u16; CELLS];

/// The logo grid of `tools/gen_icons.py` ('o' is the fork); a test keeps the two equal.
const MARK: [&str; CELLS] = [
    "................",
    "..####..........",
    "..####..........",
    "..####..........",
    "..####..........",
    "...##.##........",
    "...##..##.......",
    "...##...##......",
    "...##....##.....",
    "...##.....##....",
    "...##......##...",
    "..####....oooo..",
    "..####....oooo..",
    "..####....oooo..",
    "..####....oooo..",
    "................",
];

const ARROW: [&str; 5] = ["..#..", "..#..", "#.#.#", ".###.", "..#.."];
const BANG: [&str; 5] = ["##", "##", "##", "..", "##"];
const QUESTION: [&str; 6] = [".##.", "#..#", "..#.", ".#..", "....", ".#.."];

/// The fork: four cells square, from column 10, row 11.
const FORK: (usize, usize) = (10, 11);

/// Pure white wherever the tray chooses the ink (Windows, the coloured frame on macOS aside).
pub const INK: (u8, u8, u8) = (255, 255, 255);
/// The signal highlight of the dark theme; it reads on light and dark bars alike.
pub const SIGNAL: (u8, u8, u8) = (0xff, 0x5a, 0x2e);

/// How long each frame of an animated state is shown.
pub const FRAME_TIME: std::time::Duration = std::time::Duration::from_millis(320);

fn set(f: &mut Frame, x: usize, y: usize, on: bool) {
    if on {
        f[y] |= 1 << x;
    } else {
        f[y] &= !(1 << x);
    }
}

fn mark() -> Frame {
    let mut f = [0; CELLS];
    for (y, row) in MARK.iter().enumerate() {
        for (x, c) in row.bytes().enumerate() {
            set(&mut f, x, y, c != b'.');
        }
    }
    f
}

fn glyph(f: &mut Frame, x0: usize, y0: usize, rows: &[&str]) {
    for (dy, row) in rows.iter().enumerate() {
        for (dx, c) in row.bytes().enumerate() {
            if c == b'#' {
                set(f, x0 + dx, y0 + dy, true);
            }
        }
    }
}

/// Keeps a lit cell where the 2x2 Bayer threshold is under `level` (of 4).
fn dithered(x: usize, y: usize, level: u8) -> bool {
    const BAYER: [[u8; 2]; 2] = [[0, 2], [3, 1]];
    BAYER[y % 2][x % 2] < level
}

fn fork(f: &mut Frame, cell: impl Fn(usize, usize) -> bool) {
    for y in FORK.1..FORK.1 + 4 {
        for x in FORK.0..FORK.0 + 4 {
            set(f, x, y, cell(x - FORK.0, y - FORK.1));
        }
    }
}

/// The frames for a state, shown in turn every [`FRAME_TIME`]; one frame means it stands still.
pub fn frames(dot: Dot) -> Vec<Frame> {
    let mut f = mark();
    match dot {
        Dot::Green => vec![f],
        Dot::Amber => {
            fork(&mut f, |x, y| x == 0 || x == 3 || y == 0 || y == 3);
            glyph(&mut f, 10, 1, &ARROW);
            vec![f]
        }
        Dot::Red => {
            glyph(&mut f, 12, 1, &BANG);
            vec![f]
        }
        Dot::Syncing => (1..=4u8)
            .map(|level| {
                let mut f = mark();
                fork(&mut f, |x, y| dithered(x, y, level));
                for x in [10, 12, 14].iter().take(usize::from(level) - 1) {
                    set(&mut f, *x, 3, true);
                }
                f
            })
            .collect(),
        Dot::Grey => {
            for (y, row) in f.iter_mut().enumerate() {
                for x in 0..CELLS {
                    if !dithered(x, y, 2) {
                        *row &= !(1 << x);
                    }
                }
            }
            glyph(&mut f, 10, 1, &QUESTION);
            vec![f]
        }
    }
}

/// The one colour a state is drawn in. Every state but "needs attention" is plain ink, which
/// macOS draws as a template (black or white to suit the menu bar).
pub fn colour(dot: Dot) -> (u8, u8, u8) {
    if dot == Dot::Red {
        SIGNAL
    } else {
        INK
    }
}

/// Square RGBA pixels: each cell `scale` pixels wide, inside `pad` empty pixels on every side.
pub fn rgba(frame: &Frame, (r, g, b): (u8, u8, u8), scale: usize, pad: usize) -> (Vec<u8>, u32) {
    let side = CELLS * scale + 2 * pad;
    let mut px = vec![0u8; side * side * 4];
    for (y, row) in frame.iter().enumerate() {
        for x in (0..CELLS).filter(|x| row & (1 << x) != 0) {
            for py in pad + y * scale..pad + (y + 1) * scale {
                for qx in pad + x * scale..pad + (x + 1) * scale {
                    let i = (py * side + qx) * 4;
                    px[i..i + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
    }
    (px, u32::try_from(side).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(f: &Frame, x: usize, y: usize) -> bool {
        f[y] & (1 << x) != 0
    }

    fn count(f: &Frame) -> u32 {
        f.iter().map(|r| r.count_ones()).sum()
    }

    #[test]
    fn the_mark_is_the_logo_grid_of_gen_icons() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tools/gen_icons.py");
        let src = std::fs::read_to_string(path).expect("tools/gen_icons.py is in the repo");
        let start = src.find("GRID = \"\"\"").expect("gen_icons.py has a GRID") + 10;
        let end = start + src[start..].find("\"\"\"").expect("GRID is closed");
        let rows: Vec<&str> = src[start..end].split_whitespace().collect();
        assert_eq!(
            rows, MARK,
            "the tray mark and the logo grid have drifted apart"
        );
    }

    #[test]
    fn calm_is_the_whole_mark_in_ink() {
        let f = frames(Dot::Green);
        assert_eq!(f, vec![mark()]);
        assert_eq!(colour(Dot::Green), INK);
        assert!(lit(&f[0], 12, 13), "the fork is solid");
        assert_eq!(
            f[0][..5].iter().map(|r| r >> 8).sum::<u16>(),
            0,
            "no corner glyph"
        );
    }

    #[test]
    fn each_state_but_calm_shows_a_corner_glyph() {
        for dot in [Dot::Amber, Dot::Red, Dot::Syncing, Dot::Grey] {
            let last = *frames(dot).last().expect("a state has frames");
            assert!(last[..7].iter().any(|r| r >> 9 != 0), "{dot:?} has a glyph");
        }
    }

    #[test]
    fn a_waiting_fork_is_hollow_and_attention_is_signal() {
        let a = frames(Dot::Amber)[0];
        assert!(lit(&a, 10, 11) && lit(&a, 13, 14) && !lit(&a, 11, 12) && !lit(&a, 12, 13));
        assert_eq!(colour(Dot::Red), SIGNAL);
        assert!(lit(&frames(Dot::Red)[0], 12, 1));
    }

    #[test]
    fn syncing_fills_the_fork_and_counts_dots() {
        let f = frames(Dot::Syncing);
        assert_eq!(f.len(), 4);
        let fork_cells: Vec<u32> = f
            .iter()
            .map(|fr| {
                fr[11..15]
                    .iter()
                    .map(|r| ((r >> 10) & 0xf).count_ones())
                    .sum()
            })
            .collect();
        assert_eq!(fork_cells, [4, 8, 12, 16]);
        let dots: Vec<u32> = f.iter().map(|fr| (fr[3] >> 10).count_ones()).collect();
        assert_eq!(dots, [0, 1, 2, 3]);
    }

    #[test]
    fn unknown_halves_the_mark() {
        let g = frames(Dot::Grey)[0];
        let body: u32 = g[7..].iter().map(|r| r.count_ones()).sum();
        let full: u32 = mark()[7..].iter().map(|r| r.count_ones()).sum();
        assert_eq!(body * 2, full);
    }

    #[test]
    fn pixels_are_whole_cells_inside_the_padding() {
        let f = mark();
        let (px, side) = rgba(&f, INK, 2, 6);
        assert_eq!(side, 44);
        let alpha = |x: usize, y: usize| px[(y * 44 + x) * 4 + 3];
        assert_eq!(alpha(5, 8), 0, "padding stays clear");
        // Cell (2, 1) is the top-left of the archetype: pixels 10..12, 8..10.
        assert_eq!([alpha(10, 8), alpha(11, 9)], [255, 255]);
        assert_eq!(alpha(9, 8), 0);
        let opaque = px.chunks(4).filter(|p| p[3] == 255).count();
        assert_eq!(u32::try_from(opaque).ok(), Some(count(&f) * 4));
    }
}
