// Small helpers shared by the file desktop and its menus and dialogs.
import { h, clear } from './dom.js';
import { loadThumbnail } from './previews.js';

const MAC = /Mac|iPhone|iPad/.test(navigator.platform || '');
const MOD = MAC ? '⌘' : 'Ctrl+';
/** Shortcut labels shown in menus and tooltips. */
export const KEYS = { open: '↵', rename: 'F2', del: MAC ? '⌫' : 'Del', copy: `${MOD}C`, cut: `${MOD}X`, paste: `${MOD}V`, dup: `${MOD}D`, info: `${MOD}I`, all: `${MOD}A`, undo: `${MOD}Z` };

/** A remembered choice, if it is one of `allowed`; storage may be blocked. */
export const pref = <T extends string>(key: string, fallback: T, allowed: readonly T[]): T => {
  try { const v = localStorage.getItem(key) as T; return allowed.includes(v) ? v : fallback; } catch { return fallback; }
};
export const setPref = (key: string, v: string) => { try { localStorage.setItem(key, v); } catch { /* blocked */ } };

/** Natural, case-insensitive name order ("track 2" before "track 10"). */
export const byName = (a: string, b: string) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' });
const extOf = (name: string) => (name.includes('.') ? name.split('.').pop()!.toLowerCase() : '');
const KIND_NAMES: Record<string, string> = { image: 'image', audio: 'audio', video: 'video', text: 'text', pdf: 'pdf' };
/** "folder", "audio", "pdf file", ... for an item `{ name, isDir, kind }`. */
export const kindLabel = (it: { name: string; isDir?: boolean; kind?: string }) => (it.isDir ? 'folder' : (KIND_NAMES[it.kind!] || (extOf(it.name) ? `${extOf(it.name)} file` : 'file')));
export const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? '' : 's'}`;

/** Loads an image thumbnail into `thumb` once it scrolls into view. `quiet`: a failure is normal (no embedded art), so keep the icon as is. */
export function lazyThumbnail(thumb: HTMLElement, url: string, { quiet = false }: { quiet?: boolean } = {}) {
  const observer = new IntersectionObserver((seen) => {
    if (!seen.some((i) => i.isIntersecting)) return;
    observer.disconnect();
    const img = h('img', { alt: '', class: 'thumb-img', draggable: 'false' });
    loadThumbnail(img, url, (state) => {
      if (state === 'ready') { clear(thumb); thumb.append(img); }
      else if (state === 'pending') thumb.classList.add('pending');
      else { thumb.classList.remove('pending'); if (state === 'failed' && !quiet) thumb.classList.add('failed'); }
    });
  });
  observer.observe(thumb);
}
