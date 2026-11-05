"""Regenerates the web UI dither assets: 1-bit Bayer-dithered PNGs, black ink on transparent.

Usage: python3 tools/gen_dither.py src/web/assets/dither

The UI uses them as CSS masks filled with the theme ink or highlight color, so one file works
in both themes. No dependencies beyond the standard library.
"""
import math, struct, sys, zlib, os

OUT = sys.argv[1]
os.makedirs(OUT, exist_ok=True)

B4 = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]]
B8 = [[0]*8 for _ in range(8)]
for y in range(8):
    for x in range(8):
        B8[y][x] = 4 * B4[y % 4][x % 4] + [[0, 2], [3, 1]][y // 4][x // 4]


def png(path, w, h, ink):  # ink(x,y)->bool ; RGBA, black where ink
    rows = []
    for y in range(h):
        r = bytearray([0])
        for x in range(w):
            r += b"\x00\x00\x00\xff" if ink(x, y) else b"\x00\x00\x00\x00"
        rows.append(bytes(r))
    raw = zlib.compress(b"".join(rows), 9)

    def chunk(t, d):
        c = t + d
        return struct.pack(">I", len(d)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) \
        + chunk(b"IDAT", raw) + chunk(b"IEND", b"")
    open(os.path.join(OUT, path), "wb").write(data)


def dithered(path, size, scale, f):
    """f(u,v) -> darkness 0..1 over unit square; each dither cell is scale px."""
    n = size // scale

    def ink(x, y):
        cx, cy = x // scale, y // scale
        d = f((cx + .5) / n, (cy + .5) / n)
        return d * 64 > B8[cy % 8][cx % 8] + .5

    png(path, size, size, ink)


# flat tiles, 2px dither cells, 16x16 tile
for lvl in (6, 12, 25, 50, 75, 88):
    png(f"d{lvl}.png", 16, 16, lambda x, y, l=lvl: l / 100 * 64 > B8[(y // 2) % 8][(x // 2) % 8] + .5)


def sphere(u, v):
    x, y = (u - .5) * 2.3, (v - .52) * 2.3
    r2 = x * x + y * y
    if r2 > 1:
        return .1 + .25 * v * v  # floor shadow-ish
    z = math.sqrt(1 - r2)
    lx, ly, lz = -.5, -.6, .63
    lam = max(0, x * lx + y * ly + z * lz)
    return 1 - (.08 + .92 * lam)


def ripple(u, v):
    x, y = u - .3, v - .7
    r = math.hypot(x, y)
    return .5 + .5 * math.sin(r * 38) * math.exp(-r * 1.6) * .9 - .15 * u


def dunes(u, v):
    h1 = .55 + .08 * math.sin(u * 9) + .04 * math.sin(u * 23 + 1)
    h2 = .72 + .05 * math.sin(u * 6 + 2) + .03 * math.sin(u * 31)
    if v < h1:
        sun = math.hypot(u - .7, v - .3)
        return .95 if sun < .11 else .05 + .3 * (v / h1)
    if v < h2:
        return .45 + .4 * (v - h1) / (h2 - h1)
    return .7 + .3 * (v - h2) / (1 - h2)


def grad(u, v):
    return u


def blob(u, v):
    a = math.atan2(v - .5, u - .5)
    r = math.hypot(u - .5, v - .5)
    edge = .3 + .06 * math.sin(a * 5) + .03 * math.sin(a * 11)
    if r < edge:
        return .9 - .7 * (r / edge) ** 2 * (.5 + .5 * math.cos(a + 2.2))
    return .08 * (1 - v)


dithered("art0.png", 512, 4, sphere)
dithered("art1.png", 512, 4, ripple)
dithered("art2.png", 512, 4, dunes)
dithered("art3.png", 512, 4, blob)
print("ok")
