import { h, openDialog } from './dom.js';
import { errorText } from './util.js';
export function formDialog(o) {
    const error = h('p', { class: 'error', role: 'alert' });
    const canSubmit = o.canSubmit ?? (() => true);
    const ok = o.ok ? h('button', { type: 'submit', class: o.okClass ?? 'button primary' }, o.ok) : null;
    const refresh = () => { if (ok)
        ok.disabled = !canSubmit(); };
    const close = () => dialog.close();
    const dialog = h('dialog', o.className ? { class: o.className } : null, h('form', { method: 'dialog', class: 'stack', onsubmit: async (e) => {
            e.preventDefault();
            if (!canSubmit())
                return;
            error.textContent = '';
            if (ok)
                ok.disabled = true;
            try {
                await o.submit(close);
            }
            catch (err) {
                error.textContent = errorText(err);
            }
            if (dialog.open)
                refresh();
        } }, h('h2', null, o.title), ...o.body, error, h('div', { class: 'row end' }, h('button', { type: 'button', class: 'button', onclick: close }, o.cancel ?? 'cancel'), ok)));
    refresh();
    openDialog(dialog);
    o.focus?.focus();
    if (o.focus?.type === 'text')
        o.focus.select();
    return { dialog, error, ok, close, refresh };
}
