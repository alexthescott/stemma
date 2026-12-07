# The tray icon is the stemma mark, with a corner glyph per state

## Context

The tray showed a coloured dot: green, amber, red, blue while syncing, grey when unknown. It did
not look like Stemma, and colour alone told the states apart. The owner compared four mockups
(https://claude.ai/artifact/TBMAbSqRh5Ed3ZcGaLEqeb) and chose "d": the calm, all-ink mark, plus
a glyph in the mark's empty top-right corner that reads from across the room.

## Decision

`src/tray/mark.rs` draws the 16-cell logo grid of `tools/gen_icons.py` (a test keeps the two
equal), two pixels a cell:

| state | fork (bottom-right block) | corner glyph | colour |
|---|---|---|---|
| all synced | solid | none | ink |
| needs a sync | hollow | down arrow | ink |
| needs attention | solid | `!` | the whole mark in signal orange |
| syncing | fills in 25/50/75/100% dither steps | one to three dots, counting | ink |
| unknown / offline | the whole mark at 50% dither | `?` | ink |

Syncing animates at 320 ms a frame, through the event loop's `WaitUntil`; every other state
stands still and the loop sleeps.

On macOS the ink states are template images, so the menu bar draws them black or white itself
(it follows the wallpaper as well as dark mode, which an app cannot reliably read). A template
cannot carry colour, so "needs attention" is the one coloured frame, and the whole mark changes
colour rather than mixing orange with an ink the tray would have to guess. Where the tray does
choose the ink (Windows always), it is white.

The macOS icon is 44 px with 6 px of padding, shown at the 22 pt menu-bar height: one point a
cell, whole device pixels at 1x and 2x. Windows gets 32 px with no padding, which its 16 px and
32 px tray sizes divide evenly.

## Consequences

A white icon is faint on a light Windows taskbar. If that matters, read
`SystemUsesLightTheme` from the registry and draw ink black there.
