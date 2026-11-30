// Pointer gestures on the file desktop's surface that need nothing from it but a few callbacks.
import { h } from './dom.js';

interface Point { x: number; y: number }
interface Box { x1: number; x2: number; y1: number; y2: number }
export interface RubberBandOptions {
  selected: Set<string>;
  getItems(): { el?: HTMLElement; path: string }[];
  paint(): void;
  onClickAway(): void;
}

const LONG_PRESS_MS = 550;
const DRAG_THRESHOLD_PX = 4;

/**
 * Long-press opens the menu on touch screens, where there is no right button.
 * `onPress(event, node)` gets the pressed `.item` element, or null for empty space.
 */
export function attachLongPress(surface: HTMLElement, onPress: (event: PointerEvent, node: HTMLElement | null) => void) {
  let timer: ReturnType<typeof setTimeout> | undefined = null!;
  const cancel = () => { clearTimeout(timer); timer = null!; };
  surface.addEventListener('pointerdown', (e) => {
    if (e.pointerType !== 'touch') return;
    const node = (e.target as Element).closest<HTMLElement>('.item');
    clearTimeout(timer);
    timer = setTimeout(() => { timer = null!; onPress(e, node); swallowNextClick(); }, LONG_PRESS_MS);
  });
  for (const type of ['pointerup', 'pointercancel', 'pointermove']) surface.addEventListener(type, cancel);
}

/** The menu a long press opens is under the finger, and lifting it can still send a click: without
 *  this that click chose the menu item it landed on. Only the click that ends this press is eaten. */
function swallowNextClick() {
  const eat = (c: Event) => { c.preventDefault(); c.stopPropagation(); done(); };
  const done = () => { window.removeEventListener('click', eat, true); window.removeEventListener('pointerdown', later, true); };
  const later = () => setTimeout(done, 0); // a new touch: its own click is a real one
  window.addEventListener('click', eat, true);
  window.addEventListener('pointerdown', later, true);
  setTimeout(done, 1500);
}

const rectOf = (a: Point, b: Point): Box => ({
  x1: Math.min(a.x, b.x), x2: Math.max(a.x, b.x), y1: Math.min(a.y, b.y), y2: Math.max(a.y, b.y),
});
const overlaps = (r: DOMRect, box: Box) => r.left < box.x2 && r.right > box.x1 && r.top < box.y2 && r.bottom > box.y1;

/**
 * Rubber band: drag on empty space to select what you sweep over.
 * `selected` is the shared Set of paths; `getItems()` the current items (each with `el`, `path`);
 * `paint()` redraws the selection; `onClickAway()` runs when the pointer never moved (a plain
 * click on empty space, which clears the selection).
 */
export function attachRubberBand(surface: HTMLElement, { selected, getItems, paint, onClickAway }: RubberBandOptions) {
  surface.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || e.pointerType === 'touch' || (e.target as Element).closest('.item,.colhead,input')) return;
    const origin = surface.getBoundingClientRect();
    const start = { x: e.clientX, y: e.clientY };
    const keep = (e.metaKey || e.ctrlKey || e.shiftKey) ? new Set(selected) : new Set<string>();
    let band: HTMLDivElement | null = null;
    surface.setPointerCapture(e.pointerId);

    const move = (m: PointerEvent) => {
      const here = { x: m.clientX, y: m.clientY };
      if (!band && Math.hypot(here.x - start.x, here.y - start.y) < DRAG_THRESHOLD_PX) return;
      if (!band) { band = h('div', { class: 'band' }); surface.append(band); }
      const box = rectOf(start, here);
      Object.assign(band.style, {
        left: `${box.x1 - origin.left}px`, top: `${box.y1 - origin.top}px`,
        width: `${box.x2 - box.x1}px`, height: `${box.y2 - box.y1}px`,
      });
      selected.clear();
      for (const path of keep) selected.add(path);
      for (const it of getItems()) if (overlaps(it.el!.getBoundingClientRect(), box)) selected.add(it.path);
      paint();
    };
    const up: () => void = () => {
      for (const [type, fn] of [['pointermove', move], ['pointerup', up], ['pointercancel', up]] as [string, EventListener][]) {
        surface.removeEventListener(type, fn);
      }
      if (band) band.remove(); else onClickAway();
    };
    surface.addEventListener('pointermove', move);
    surface.addEventListener('pointerup', up);
    surface.addEventListener('pointercancel', up);
  });
}
