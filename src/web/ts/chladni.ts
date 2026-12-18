// A project's generated picture: a square Chladni plate, picked by a seed the server gives
// (docs/spec.md, "Project pictures"). The same seed always draws the same plate.

const MIN_PAIR = 6;
/** Mode pairs n < m: none so simple they look plain, none so dense they turn to noise on a card. */
export const PAIRS: [number, number][] = [];
for (let m = 2; m <= 12; m++) for (let n = 1; n < m; n++) if (n + m >= MIN_PAIR && n + m <= 20) PAIRS.push([n, m]);
/** How much of the mirrored mode is mixed in; 0 is left out (a plain grid of lines). */
export const MIXES = [-1, -0.75, -0.5, -0.25, 0.25, 0.5, 0.75, 1];
const WIDTHS = [0.05, 0.075, 0.1];
/** The whole plate, its middle, or one corner of it. */
const CROPS = [{ zoom: 1, cx: 0, cy: 0 }, { zoom: 0.7, cx: 0, cy: 0 }, { zoom: 0.5, cx: 0.5, cy: 0.5 }];

export interface PlateParams {
  n: number; m: number; mix: number;
  style: 'sand' | 'fill';
  width: number;
  zoom: number; cx: number; cy: number;
  turned: boolean;
  tint: boolean;
}

// How busy a plate looks is about (n + m) x zoom; below these it reads as a plain shape.
const MIN_BUSY = 6;
const MIN_BUSY_FILL = 9;
const cropsFor = (n: number, m: number) => CROPS.filter((c) => (n + m) * c.zoom >= MIN_BUSY);

/** Every distinct plate there is. */
export const PLATE_COUNT = PAIRS.reduce((sum, [n, m]) => sum + cropsFor(n, m).reduce((k, c) =>
  // sand lines come in WIDTHS; a filled plate has no line width. Both turn and tint (x 2 x 2).
  k + MIXES.length * 4 * (WIDTHS.length + ((n + m) * c.zoom >= MIN_BUSY_FILL ? 1 : 0)), 0), 0);

/** mulberry32: small, fast, and the same in every browser. */
function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function plateParams(seed: number): PlateParams {
  const r = rng(seed);
  const pick = <T>(xs: T[]) => xs[Math.floor(r() * xs.length)];
  const [n, m] = pick(PAIRS);
  const crop = pick(cropsFor(n, m));
  const fillable = (n + m) * crop.zoom >= MIN_BUSY_FILL;
  return {
    n, m, mix: pick(MIXES),
    style: fillable && r() < 0.35 ? 'fill' : 'sand',
    width: pick(WIDTHS),
    ...crop,
    turned: r() < 0.5,
    tint: r() < 0.25,
  };
}

/** Which cells are inked, row by row: `cols` x `rows`, 1 for ink. */
export function plateInk(p: PlateParams, cols: number, rows: number): Uint8Array {
  const vals = new Float64Array(cols * rows);
  let max = 0;
  const aspect = rows / cols;
  for (let j = 0; j < rows; j++) {
    for (let i = 0; i < cols; i++) {
      let x = ((i + 0.5) / cols * 2 - 1) * p.zoom + p.cx;
      let y = ((j + 0.5) / rows * 2 - 1) * p.zoom * aspect + p.cy;
      if (p.turned) [x, y] = [y, x];
      const X = (x + 1) / 2 * Math.PI, Y = (y + 1) / 2 * Math.PI;
      const v = Math.cos(p.n * X) * Math.cos(p.m * Y) + p.mix * Math.cos(p.m * X) * Math.cos(p.n * Y);
      vals[j * cols + i] = v;
      max = Math.max(max, Math.abs(v));
    }
  }
  const ink = new Uint8Array(cols * rows);
  for (let k = 0; k < ink.length; k++) {
    const a = max ? vals[k] / max : 0;
    ink[k] = (p.style === 'sand' ? Math.abs(a) < p.width : a > 0) ? 1 : 0;
  }
  return ink;
}

const COLS = 128, ROWS = 96, CELL = 4;
const drawn = new Map<number, string>();

/** A PNG (data URL) to use as a mask: opaque where inked, clear elsewhere. Kept once drawn. */
export function plateUrl(seed: number): string {
  const have = drawn.get(seed);
  if (have) return have;
  const ink = plateInk(plateParams(seed), COLS, ROWS);
  const c = document.createElement('canvas');
  c.width = COLS * CELL;
  c.height = ROWS * CELL;
  const g = c.getContext('2d')!;
  g.fillStyle = '#000';
  for (let j = 0; j < ROWS; j++) for (let i = 0; i < COLS; i++) if (ink[j * COLS + i]) g.fillRect(i * CELL, j * CELL, CELL, CELL);
  const url = c.toDataURL('image/png');
  drawn.set(seed, url);
  return url;
}
