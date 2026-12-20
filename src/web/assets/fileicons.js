// 1-bit file icons: 16 x 16 pixel glyphs drawn in currentColor. '#' is ink, 'o' a 50% checker,
// '.' empty. The page outline and the glyph inside it are separate paths (.fi-base, .fi-mark), so CSS
// can color the glyph alone (a playing track's waveform).
const NS = 'http://www.w3.org/2000/svg';
const GLYPHS = {
    folder: [
        '................',
        '................',
        '.#####..........',
        '.#...#..........',
        '.#....#########.',
        '.#............#.',
        '.##############.',
        '.#oooooooooooo#.',
        '.#oooooooooooo#.',
        '.#oooooooooooo#.',
        '.#oooooooooooo#.',
        '.#oooooooooooo#.',
        '.#oooooooooooo#.',
        '.##############.',
        '................',
        '................',
    ],
    audio: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#.....#....#..',
        '..#.....#....#..',
        '..#...#.#....#..',
        '..#...#.#.#..#..',
        '..#.#.#.#.#..#..',
        '..#.#.#.#.#..#..',
        '..#.#.#.#.#..#..',
        '..#...#.#.#..#..',
        '..#...#.#....#..',
        '..#.....#....#..',
        '..#.....#....#..',
        '..############..',
    ],
    image: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#.##.......#..',
        '..#.##.......#..',
        '..#..........#..',
        '..#......#...#..',
        '..#.....###..#..',
        '..#..#.#####.#..',
        '..############..',
        '..#oooooooooo#..',
        '..#oooooooooo#..',
        '..#oooooooooo#..',
        '..############..',
    ],
    video: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#...#......#..',
        '..#...##.....#..',
        '..#...###....#..',
        '..#...####...#..',
        '..#...#####..#..',
        '..#...####...#..',
        '..#...###....#..',
        '..#...##.....#..',
        '..#...#......#..',
        '..#..........#..',
        '..############..',
    ],
    text: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#.######...#..',
        '..#..........#..',
        '..#.########.#..',
        '..#..........#..',
        '..#.########.#..',
        '..#..........#..',
        '..#.########.#..',
        '..#..........#..',
        '..#.#####....#..',
        '..#..........#..',
        '..############..',
    ],
    pdf: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#.######...#..',
        '..#..........#..',
        '..#.########.#..',
        '..#..........#..',
        '..#.oooooooo.#..',
        '..#.oooooooo.#..',
        '..#.oooooooo.#..',
        '..#.oooooooo.#..',
        '..#.oooooooo.#..',
        '..#..........#..',
        '..############..',
    ],
    other: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..#..........#..',
        '..############..',
    ],
    session: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..#..o....o..#..',
        '..#..o...###.#..',
        '..#..o...###.#..',
        '..#..o....o..#..',
        '..#..o....o..#..',
        '..#.###...o..#..',
        '..#.###...o..#..',
        '..#..o....o..#..',
        '..#..o....o..#..',
        '..#..........#..',
        '..############..',
    ],
    midi: [
        '..#########.....',
        '..#.......##....',
        '..#.......#.#...',
        '..#.......####..',
        '..#..........#..',
        '..############..',
        '..#.######.#.#..',
        '..#.######.#.#..',
        '..#.######.#.#..',
        '..#.######.#.#..',
        '..#..#..#..#.#..',
        '..#..#..#..#.#..',
        '..#..#..#..#.#..',
        '..#..#..#..#.#..',
        '..#..#..#..#.#..',
        '..############..',
    ],
    archive: [
        '..#########.....',
        '..#....#..##....',
        '..#.....#.#.#...',
        '..#....#..####..',
        '..#.....#....#..',
        '..#....#.....#..',
        '..#.....#....#..',
        '..#....#.....#..',
        '..#.....#....#..',
        '..#...####...#..',
        '..#...#..#...#..',
        '..#...#..#...#..',
        '..#...####...#..',
        '..#..........#..',
        '..#..........#..',
        '..############..',
    ],
};
// Kinds the server names (preview/mod.rs); the rest go by extension.
const BY_KIND = { dir: 'folder', image: 'image', audio: 'audio', video: 'video', text: 'text', pdf: 'pdf' };
const BY_EXT = {};
for (const e of ['als', 'alp', 'logicx', 'ptx', 'ptf', 'flp', 'rpp', 'cpr', 'song', 'bwproject', 'aup3', 'band', 'reason'])
    BY_EXT[e] = 'session';
for (const e of ['mid', 'midi'])
    BY_EXT[e] = 'midi';
for (const e of ['zip', 'rar', '7z', 'tar', 'gz', 'tgz', 'xz', 'bz2'])
    BY_EXT[e] = 'archive';
const extOf = (name) => (name.includes('.') ? name.split('.').pop().toLowerCase() : '');
/** `kind` from the server ('dir' for a folder); `name` picks a glyph for kinds it doesn't name. */
export function fileIconName(kind, name = '') {
    return BY_KIND[kind || ''] || BY_EXT[extOf(name)] || 'other';
}
const lit = (c, x, y) => c === '#' || (c === 'o' && (x + y) % 2 === 0);
/** One path of unit squares, a horizontal run at a time. */
export function glyphPath(rows, keep) {
    let d = '';
    rows.forEach((r, y) => {
        for (let x = 0; x < r.length; x++) {
            if (!(lit(r[x], x, y) && keep(x, y)))
                continue;
            let n = 1;
            while (x + n < r.length && lit(r[x + n], x + n, y) && keep(x + n, y))
                n++;
            d += `M${x} ${y}h${n}v1h-${n}z`;
            x += n - 1;
        }
    });
    return d;
}
const paths = new Map();
function pathsFor(name) {
    let p = paths.get(name);
    if (!p) {
        const rows = GLYPHS[name];
        const edge = (x, y) => name === 'folder' || GLYPHS.other[y][x] === '#';
        p = { base: glyphPath(rows, edge), mark: glyphPath(rows, (x, y) => !edge(x, y)) };
        paths.set(name, p);
    }
    return p;
}
/** Decorative: it always sits beside the file's name. */
export function fileIcon(kind, name = '') {
    const glyph = fileIconName(kind, name);
    const { base, mark } = pathsFor(glyph);
    const s = document.createElementNS(NS, 'svg');
    s.setAttribute('viewBox', '0 0 16 16');
    s.setAttribute('class', `file-icon fi-${glyph}`);
    s.setAttribute('aria-hidden', 'true');
    s.setAttribute('shape-rendering', 'crispEdges');
    for (const [cls, d] of [['fi-base', base], ['fi-mark', mark]]) {
        if (!d)
            continue;
        const p = document.createElementNS(NS, 'path');
        p.setAttribute('class', cls);
        p.setAttribute('d', d);
        s.append(p);
    }
    return s;
}
