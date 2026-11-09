// A right-click menu, the 2004 kind: a little ruled box at the pointer with a few lines in it.
//
// items: [{ label, onclick, hint?, danger?, disabled?, checked? }, { sep: true }, { heading: 'text' }]
// Arrow keys move, Enter runs, Escape (or a click anywhere else, a scroll, a resize) closes.
// Only one menu is open at a time.
import { h } from './dom.js';

/** A line of a menu: an action, or a separator (`sep`), or a heading. */
export interface MenuEntry {
  label?: string;
  onclick?: () => unknown;
  hint?: string;
  danger?: boolean;
  disabled?: boolean;
  checked?: boolean;
  swatch?: string;
  sep?: boolean;
  heading?: string;
}
export type MenuAction = MenuEntry & { label: string };
export interface MenuOptions { x: number; y: number; items: (MenuEntry | false | null | undefined)[]; label?: string; restore?: Element | null }

let open: { el: HTMLElement; restore?: Element | null; off: () => void } | null = null;

export function closeMenu() {
  if (!open) return;
  const { el, restore, off } = open;
  open = null;
  off();
  el.remove();
  (restore as HTMLElement | null | undefined)?.focus?.({ preventScroll: true });
}

export function openMenu({ x, y, items, label = 'Actions', restore = document.activeElement }: MenuOptions) {
  closeMenu();
  // Drop separators that would lead or trail or double up (items come from conditions).
  const clean: MenuEntry[] = [];
  for (const it of items.filter(Boolean) as MenuEntry[]) {
    if (it.sep && (!clean.length || clean[clean.length - 1].sep)) continue;
    clean.push(it);
  }
  while (clean.length && clean[clean.length - 1].sep) clean.pop();
  if (!clean.length) return;

  const el = h('div', { class: 'ctx-menu', role: 'menu', 'aria-label': label, tabindex: '-1' });
  const buttons: HTMLButtonElement[] = [];
  for (const it of clean) {
    if (it.sep) { el.append(h('div', { class: 'ctx-sep', role: 'separator' })); continue; }
    if (it.heading) { el.append(h('div', { class: 'ctx-heading', role: 'presentation' }, it.heading)); continue; }
    const b = h('button', {
      type: 'button', role: it.checked == null ? 'menuitem' : 'menuitemradio', class: `ctx-item${it.danger ? ' danger' : ''}`,
      disabled: !!it.disabled, tabindex: '-1', ...(it.checked == null ? {} : { 'aria-checked': String(!!it.checked) }),
    },
    h('span', { class: 'ctx-check', 'aria-hidden': 'true' }, it.checked ? '●' : ''),
    h('span', { class: 'ctx-label' }, it.swatch ? h('span', { class: `swatch label-${it.swatch}`, 'aria-hidden': 'true' }) : null, it.swatch ? ' ' : null, it.label),
    it.hint ? h('span', { class: 'ctx-hint' }, it.hint) : null);
    b.addEventListener('click', (e) => {
      e.stopPropagation();
      closeMenu();
      it.onclick?.();
    });
    buttons.push(b);
    el.append(b);
  }

  document.body.append(el);
  // Keep it on screen: flip left/up when it would run off the edge.
  const { innerWidth: vw, innerHeight: vh } = window;
  const r = el.getBoundingClientRect();
  el.style.left = `${Math.max(4, Math.min(x, vw - r.width - 4))}px`;
  el.style.top = `${Math.max(4, y + r.height > vh - 4 ? Math.max(4, y - r.height) : y)}px`;
  el.style.maxHeight = `${vh - 8}px`;

  const enabled = () => buttons.filter((b) => !b.disabled);
  const focusAt = (i: number) => {
    const list = enabled();
    if (list.length) list[(i + list.length) % list.length].focus();
  };
  const onKey = (e: KeyboardEvent) => {
    const list = enabled();
    const at = list.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === 'ArrowDown') { e.preventDefault(); focusAt(at + 1); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); focusAt(at < 0 ? -1 : at - 1); }
    else if (e.key === 'Home') { e.preventDefault(); focusAt(0); }
    else if (e.key === 'End') { e.preventDefault(); focusAt(-1); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closeMenu(); }
    else if (e.key === 'Tab') { e.preventDefault(); closeMenu(); }
  };
  const outside = (e: Event) => { if (!el.contains(e.target as Node)) closeMenu(); };
  const away = () => closeMenu();
  el.addEventListener('keydown', onKey);
  // Capture phase so a click that something else would swallow still closes the menu.
  document.addEventListener('pointerdown', outside, true);
  document.addEventListener('contextmenu', outside, true);
  window.addEventListener('resize', away);
  window.addEventListener('blur', away);
  document.addEventListener('scroll', away, true);
  const off = () => {
    document.removeEventListener('pointerdown', outside, true);
    document.removeEventListener('contextmenu', outside, true);
    window.removeEventListener('resize', away);
    window.removeEventListener('blur', away);
    document.removeEventListener('scroll', away, true);
  };
  open = { el, restore, off };
  focusAt(0);
}
