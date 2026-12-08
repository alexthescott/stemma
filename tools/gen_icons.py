"""Regenerates the Stemma logo and every browser / home-screen icon from one 16x16 pixel grid.

Usage: python3 tools/gen_icons.py src/web/assets [packaging]

The mark is a stemma: an archetype version at the top that forks into two descendants, the new
fork in the highlight color. The tray icon draws the same grid (src/tray/mark.rs; a test there
fails if the two differ). It is pixel art, so every size is an exact integer upscale of the
grid (no resampling, no blur). No dependencies beyond the standard library.

Writes:
  favicon.svg            tab icon; swaps ink and paper with prefers-color-scheme
  favicon.ico            16/32/48 PNG-in-ICO, for crawlers and anything that asks for /favicon.ico
  icon-32.png            PNG tab icon for browsers without SVG favicons (older Safari)
  apple-touch-icon.png   180px, iOS home screen
  icon-192.png, icon-512.png, icon-maskable-512.png   web app manifest
  logo-ink.svg, logo-sig.svg   the mark without a tile, split by color; the UI uses them as
                               CSS masks so the header logo follows the theme and the user's
                               highlight color

With a second folder (the release packages' icons):
  macos/Stemma.icns      the app's icon, 16 to 1024 px
  windows/stemma.ico     the installer's and shortcuts' icon, 16 to 256 px
  linux/stemma.png       the desktop entry's icon, 512 px
"""
import os, struct, sys, zlib

OUT = sys.argv[1] if len(sys.argv) > 1 else "src/web/assets"
PACKAGING = sys.argv[2] if len(sys.argv) > 2 else None

# '#' = ink/paper stroke, 'o' = highlight, '.' = tile
GRID = """
................
..####..........
..####..........
..####..........
..####..........
...##.##........
...##..##.......
...##...##......
...##....##.....
...##.....##....
...##......##...
..####....oooo..
..####....oooo..
..####....oooo..
..####....oooo..
................
""".split()
N = len(GRID)
assert N == 16 and all(len(r) == N for r in GRID)

# Theme colors, from style.css (default "signal" highlight).
INK_L, PAPER_L, SIG_L = "#0d0d0d", "#f3f3ef", "#ff4a1c"
INK_D, PAPER_D, SIG_D = "#ecebe4", "#0c0c0b", "#ff5a2e"
# Raster icons get one fixed look: the dark tile (paper strokes on ink), which holds up on
# both light and dark home screens and tab bars.
TILE, STROKE, SIG = PAPER_D, INK_D, SIG_D


def rgb(hex_):
    return bytes(int(hex_[i:i + 2], 16) for i in (1, 3, 5))


def cell(gx, gy):
    """Grid value at (gx, gy), '.' outside the grid."""
    if 0 <= gx < N and 0 <= gy < N:
        return GRID[gy][gx]
    return "."


def png_bytes(units, unit_px, size=None):
    """A square opaque PNG: the grid centered on a `units`-cell canvas, each cell unit_px wide.
    With `size`, the canvas is that many pixels and the few left over are tile around it."""
    off = (units - N) // 2
    colors = {".": rgb(TILE), "#": rgb(STROKE), "o": rgb(SIG)}
    size = size or units * unit_px
    pad = (size - units * unit_px) // 2
    tile_row = b"\x00" + rgb(TILE) * size
    rows = [tile_row] * pad
    for gy in range(units):
        row = bytearray([0]) + rgb(TILE) * pad
        for gx in range(units):
            row += colors[cell(gx - off, gy - off)] * unit_px
        row += rgb(TILE) * (size - pad - units * unit_px)
        rows.extend([bytes(row)] * unit_px)
    rows += [tile_row] * (size - len(rows))

    def chunk(t, d):
        c = t + d
        return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
            + chunk(b"IEND", b""))


def app_png(size):
    """An app icon: two cells of tile around the mark, as large as fits `size` exactly. Below
    40 px a cell would be under 2 px, so the mark fills the tile instead."""
    units = 20 if size >= 40 else N
    return png_bytes(units, size // units, size)


def icns_bytes(images):
    """macOS icon container holding PNG payloads, by OSType."""
    body = b"".join(t + struct.pack(">I", 8 + len(d)) + d for t, d in images)
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


def ico_bytes(images):
    """ICO container holding PNG payloads (supported by every current browser)."""
    head = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries, blobs = b"", b""
    for size, data in images:
        entries += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        blobs += data
        offset += len(data)
    return head + entries + blobs


def rects(ch):
    """SVG path data covering every cell equal to `ch`, merged into horizontal runs."""
    d = []
    for y, row in enumerate(GRID):
        x = 0
        while x < N:
            if row[x] == ch:
                start = x
                while x < N and row[x] == ch:
                    x += 1
                d.append(f"M{start} {y}h{x - start}v1h-{x - start}z")
            else:
                x += 1
    return "".join(d)


def write(name, data):
    mode = "wb" if isinstance(data, bytes) else "w"
    with open(os.path.join(OUT, name), mode) as f:
        f.write(data)


# Tab icon: theme-aware. Light chrome gets a paper tile with ink strokes, dark gets the reverse.
write("favicon.svg",
      f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {N} {N}" shape-rendering="crispEdges">'
      f'<style>.t{{fill:{PAPER_L}}}.s{{fill:{INK_L}}}.o{{fill:{SIG_L}}}'
      f'@media (prefers-color-scheme:dark){{.t{{fill:{PAPER_D}}}.s{{fill:{INK_D}}}.o{{fill:{SIG_D}}}}}'
      f'</style><rect class="t" width="{N}" height="{N}"/>'
      f'<path class="s" d="{rects("#")}"/><path class="o" d="{rects("o")}"/></svg>\n')

# Mask sources for the in-app logo: black on transparent, one file per color.
for name, ch in (("logo-ink.svg", "#"), ("logo-sig.svg", "o")):
    write(name, f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {N} {N}" '
                f'shape-rendering="crispEdges"><path d="{rects(ch)}"/></svg>\n')

write("favicon.ico", ico_bytes([(s, png_bytes(N, s // N)) for s in (16, 32, 48)]))
write("icon-32.png", png_bytes(N, 2))
write("icon-192.png", png_bytes(N, 12))
write("icon-512.png", png_bytes(N, 32))
# iOS rounds the corners: two extra cells of tile on each side keep the mark clear of them.
write("apple-touch-icon.png", png_bytes(20, 9))
# Maskable: launchers may crop to a circle covering the middle 80%; at 32 cells the mark
# (12x14 cells) sits well inside it.
write("icon-maskable-512.png", png_bytes(32, 16))
if PACKAGING:
    for sub in ("macos", "windows", "linux"):
        os.makedirs(os.path.join(PACKAGING, sub), exist_ok=True)
    # Each OSType names a pixel size; the @2x ones share a size with a plain one. No icp4-icp6:
    # macOS misreads PNG in those, and draws 16-64 px from the @2x ones.
    icns = [(b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024), (b"ic11", 32),
            (b"ic12", 64), (b"ic13", 256), (b"ic14", 512)]
    write(os.path.join(os.path.abspath(PACKAGING), "macos", "Stemma.icns"),
          icns_bytes([(t, app_png(s)) for t, s in icns]))
    write(os.path.join(os.path.abspath(PACKAGING), "linux", "stemma.png"), app_png(512))
    write(os.path.join(os.path.abspath(PACKAGING), "windows", "stemma.ico"),
          ico_bytes([(s, app_png(s)) for s in (16, 24, 32, 48, 64, 128, 256)]))
print("ok")
