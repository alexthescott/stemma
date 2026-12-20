// A small player for comparing versions side by side (reconcile, merge, a conversion not saved
// yet), drawn in the app's 1-bit look instead of the browser's own controls. It plays the file on
// its own: the dock's player is paused while it does, and so is any other small player.
import { h, fmtDuration } from './dom.js';
import { audio as dockAudio } from './player.js';
const playing = new Set();
/** `label` names the file and its side for screen readers ("this folder: rain.flac"). */
export function miniPlayer(src, label) {
    const el = h('audio', { preload: 'none', src });
    const play = h('button', { type: 'button', class: 'button small mini-play', 'aria-label': `play ${label}` }, '▶');
    const seek = h('input', { type: 'range', class: 'mini-seek', min: '0', max: '1000', value: '0', step: '1', 'aria-label': `position in ${label}`, disabled: true });
    const time = h('span', { class: 'mini-time muted' }, '0:00');
    const box = h('div', { class: 'mini-player' }, play, seek, time, el);
    const fill = () => {
        const d = el.duration;
        const at = Number.isFinite(d) && d > 0 ? el.currentTime / d : 0;
        seek.value = String(Math.round(at * 1000));
        seek.style.setProperty('--at', `${(at * 100).toFixed(2)}%`);
        time.textContent = Number.isFinite(d) ? `${fmtDuration(el.currentTime)} / ${fmtDuration(d)}` : fmtDuration(el.currentTime);
    };
    const shown = () => {
        const on = !el.paused;
        play.textContent = on ? '❚❚' : '▶';
        play.setAttribute('aria-label', `${on ? 'pause' : 'play'} ${label}`);
        box.classList.toggle('on', on);
    };
    play.addEventListener('click', () => {
        if (!el.paused) {
            el.pause();
            return;
        }
        for (const other of playing)
            if (other !== el)
                other.pause();
        dockAudio.pause();
        el.play().catch(() => { time.textContent = 'can’t play this here'; });
    });
    el.addEventListener('play', () => { playing.add(el); shown(); });
    el.addEventListener('pause', () => { playing.delete(el); shown(); });
    el.addEventListener('ended', () => { el.currentTime = 0; fill(); });
    el.addEventListener('loadedmetadata', () => { seek.disabled = false; fill(); });
    el.addEventListener('timeupdate', fill);
    el.addEventListener('error', () => { time.textContent = 'can’t play this here'; play.disabled = true; });
    seek.addEventListener('input', () => {
        if (Number.isFinite(el.duration))
            el.currentTime = (Number(seek.value) / 1000) * el.duration;
        fill();
    });
    // A player taken off the page stops: the page that showed it has moved on.
    new MutationObserver((_, obs) => { if (!box.isConnected && box.dataset.shown) {
        el.pause();
        obs.disconnect();
    } })
        .observe(document.body, { childList: true, subtree: true });
    requestAnimationFrame(() => { box.dataset.shown = '1'; });
    return box;
}
