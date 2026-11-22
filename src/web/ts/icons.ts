// Small stroke icons (16px grid, square caps) for the glance chips and the history rail.
// Decorative: every icon sits next to text or inside a control that has its own label.
const NS = 'http://www.w3.org/2000/svg';

const PATHS: Record<string, string> = {
  sync: 'M2.5 6h9L9 3.5M13.5 10h-9L7 12.5',
  line: 'M4 5v6M12 6.5c0 3-8 2-8 4.5',
  lock: 'M3 7h10v7H3zM5 7V5a3 3 0 0 1 6 0v2',
  people: 'M2 13c0-2.5 1.8-4 4-4s4 1.5 4 4M10.5 3.5a2 2 0 0 1 0 4M12 9.5c1.3.5 2 1.8 2 3.5',
  drive: 'M2 9h12v4.5H2zM3.5 9L5 3.5h6L12.5 9M11 11.25h.5',
  upload: 'M8 11V3M4.5 6.5L8 3l3.5 3.5M3 13.5h10',
  more: 'M3.5 8h.01M8 8h.01M12.5 8h.01',
  widen: 'M6 3H3v3M10 13h3v-3M3 3l4 4M13 13l-4-4',
  narrow: 'M3 7h4V3M13 9H9v4M3 3l4 4M13 13L9 9',
};
const CIRCLES: Record<string, [number, number, number][]> = {
  line: [[4, 3.5, 1.5], [4, 12.5, 1.5], [12, 5, 1.5]],
  people: [[6, 5.5, 2.25]],
};

export function icon(name: keyof typeof PATHS) {
  const s = document.createElementNS(NS, 'svg');
  s.setAttribute('viewBox', '0 0 16 16');
  s.setAttribute('class', `icon icon-${name}`);
  s.setAttribute('aria-hidden', 'true');
  const p = document.createElementNS(NS, 'path');
  p.setAttribute('d', PATHS[name]);
  if (name === 'more') p.setAttribute('stroke-width', '2.5'); // three square dots
  s.append(p);
  for (const [cx, cy, r] of CIRCLES[name] || []) {
    const c = document.createElementNS(NS, 'circle');
    c.setAttribute('cx', String(cx));
    c.setAttribute('cy', String(cy));
    c.setAttribute('r', String(r));
    s.append(c);
  }
  return s;
}
