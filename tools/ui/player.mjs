// Cover art follows the player; the dock and its sheet.
import { check, sleep, mod, keep } from './harness.mjs';

export async function player(ctx) {
  const { page } = ctx;
  // ---------- cover art follows the player from track to track ----------
  // Art and tags arrive separately and in either order; the later one must not wipe the earlier,
  // and art arriving after a track starts must reach the dock without waiting for a play/pause.
  const art = await page.eval(`${mod('player.js')}.then((p) => {
    const img = (c) => 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="' + c + '"/></svg>');
    p.setTrackInfo('ui-a', { artwork: [{ src: img('red') }] });
    p.setTrackInfo('ui-a', { tagTitle: 'track a', artist: 'ui' });
    p.loadTrack({ key: 'ui-a', title: 'a.mp3', src: '' });
    const first = { art: !!p.getTrack().artwork?.length, title: p.getTrack().tagTitle, dock: document.querySelector('.dock-art img')?.getAttribute('src') === img('red') };
    p.loadTrack({ key: 'ui-b', title: 'b.mp3', src: '' });
    const blank = !document.querySelector('.dock-art img');
    p.setTrackInfo('ui-b', { artwork: [{ src: img('blue') }] });
    const late = document.querySelector('.dock-art img')?.getAttribute('src') === img('blue');
    p.clearTrack();
    return { ...first, blank, late };
  })`);
  check(art.art && art.title === 'track a', 'a track keeps its cover art when its tags arrive after it');
  check(art.dock, 'the dock shows the cover art of the track it loads');
  check(art.blank, 'the next track does not keep the previous track\'s cover');
  check(art.late, 'cover art that arrives after the track starts appears in the dock straight away');

  // A thumbnail that has arrived loses the "being made" dither; it used to stay drawn over the picture.
  const thumbDone = await page.eval(`${mod('deskutil.js')}.then(async (d) => {
    const t = document.createElement('div');
    t.className = 'thumb';
    Object.assign(t.style, { position: 'fixed', left: '0', top: '0', width: '40px', height: '40px' });
    document.body.append(t);
    d.lazyThumbnail(t, '/icon-32.png');
    for (let i = 0; i < 50 && !t.querySelector('img'); i++) await new Promise((r) => setTimeout(r, 100));
    const out = { arrived: !!t.querySelector('img'), pending: t.classList.contains('pending') };
    t.remove();
    return out;
  })`);
  check(thumbDone.arrived && !thumbDone.pending, `a thumbnail that has arrived is not covered by the loading dither (${JSON.stringify(thumbDone)})`);

  // Opening a file redraws the page; thumbnails it already had come straight back, not through the
  // dither and the fetch queue again (every icon in the list used to flash when the next song was
  // clicked). A cover-less mp3 (424) is not asked about again; a missed connection is.
  const redrawn = await page.eval(`${mod('deskutil.js')}.then(async (d) => {
    const mk = () => { const t = document.createElement('div'); t.className = 'thumb'; Object.assign(t.style, { position: 'fixed', left: '0', top: '0', width: '40px', height: '40px' }); document.body.append(t); return t; };
    const t = mk();
    d.lazyThumbnail(t, '/icon-32.png');
    const again = { img: !!t.querySelector('img'), arrive: !!t.querySelector('img.arrive'), pending: t.classList.contains('pending') };
    t.remove();
    const f = window.fetch;
    const asked = { none: 0, down: 0 };
    window.fetch = (url, init) => {
      if (String(url).includes('ui-no-cover')) { asked.none++; return Promise.resolve(new Response('failed', { status: 424 })); }
      if (String(url).includes('ui-node-down')) { asked.down++; return Promise.reject(new TypeError('offline')); }
      return f(url, init);
    };
    for (const url of ['/ui-no-cover', '/ui-no-cover', '/ui-node-down', '/ui-node-down']) {
      const t = mk();
      d.lazyThumbnail(t, url, { quiet: true });
      await new Promise((r) => setTimeout(r, 400));
      t.remove();
    }
    window.fetch = f;
    return { ...again, asked };
  })`);
  check(redrawn.img && !redrawn.arrive && !redrawn.pending, `a thumbnail already shown is back at once when the page is redrawn (${JSON.stringify(redrawn)})`);
  check(redrawn.asked.none === 1, `a thumbnail the node said it has none of is not asked for again (${JSON.stringify(redrawn.asked)})`);
  check(redrawn.asked.down === 2, `a thumbnail that missed the node is asked for again (${JSON.stringify(redrawn.asked)})`);

  // No cover in the file: a seeded plate at once, the dithered picture of the sound once peaks arrive.
  const plain = await page.eval(`${mod('player.js')}.then((p) => {
    const q = () => document.querySelector('.dock-art');
    p.loadTrack({ key: 'ui-plain', title: 'plain.mp3', src: '' });
    const plate = q().classList.contains('plate') && ['0', '1', '2', '3'].includes(q().dataset.art) && !q().querySelector('img');
    p.loadTrack({ key: 'ui-plain', title: 'plain.mp3', src: '', peaks: Array.from({ length: 200 }, (_, i) => Math.abs(Math.sin(i / 9))) });
    const c = q().querySelector('canvas.plate-wave');
    const wave = !!c && !q().classList.contains('plate');
    const inked = !!c && c.getContext('2d').getImageData(0, 0, c.width, c.height).data.some((v, i) => i % 4 === 3 && v) ;
    const lock = navigator.mediaSession?.metadata?.artwork?.[0]?.src?.startsWith('data:image/png') ?? true;
    p.clearTrack();
    return { plate, wave, inked, lock };
  })`);
  check(plain.plate, 'a track with no cover gets a seeded dither plate, not a blank square');
  check(plain.wave && plain.inked, 'once its peaks are known the plate becomes a dithered picture of the sound');
  check(plain.lock, 'the lock screen gets that picture as its artwork');

  // The mini player opens a "now playing" sheet with the queue; Escape closes it, stop ends playback.
  const sheet = await page.eval(`${mod('player.js')}.then(async (p) => {
    const tick = () => new Promise((r) => setTimeout(r, 60));
    const q = (sel) => document.querySelector(sel);
    const item = (n) => ({ key: 'ui-q' + n, path: n + '.mp3', title: n + '.mp3', load: async () => ({ src: '' }) });
    p.setQueue('ui-queue', [item(1), item(2), item(3)]);
    p.loadTrack({ key: 'ui-q1', title: '1.mp3', src: '', href: '#/p/x/f/1.mp3' });
    await tick();
    const out = { link: q('.dock-link')?.getAttribute('href'), dock: !q('.dock').hidden && q('.dock-title').textContent === '1.mp3', hasDockClass: document.body.classList.contains('has-dock') };
    q('.dock-open').click(); await tick();
    out.sheet = !!q('.sheet') && q('.sheet').getAttribute('role') === 'dialog' && document.body.classList.contains('sheet-open');
    out.title = q('.sheet-title')?.textContent;
    out.queue = [...document.querySelectorAll('.queue-list li')].map((li) => li.className);
    q('.queue-list li:nth-child(2) button').click(); await tick();
    out.moved = p.getTrack()?.key;
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })); await tick();
    out.closed = !q('.sheet') && !document.body.classList.contains('sheet-open');
    q('.dock-open').click(); await tick();
    const stop = [...document.querySelectorAll('.sheet button')].find((b) => b.textContent === 'stop');
    stop.click(); await tick();
    out.stopped = !q('.sheet') && p.getTrack() === null && q('.dock').hidden;
    return out;
  })`);
  check(sheet.dock && sheet.hasDockClass, 'a loaded track shows in the mini player');
  check(sheet.link === '#/p/x/f/1.mp3', `the mini player's title links to the file's page (${sheet.link})`);
  check(sheet.sheet && sheet.title === '1.mp3', 'the mini player opens the now-playing sheet');
  check(JSON.stringify(sheet.queue) === JSON.stringify(['current', '', '']), `the sheet lists the queue with the current track marked (${JSON.stringify(sheet.queue)})`);
  check(sheet.moved === 'ui-q2', `choosing a queue entry plays it (${sheet.moved})`);
  check(sheet.closed, 'Escape closes the sheet');
  check(sheet.stopped, 'stop on the sheet ends playback and hides the mini player');

  await page.go('#/');
  await page.waitFor("document.querySelector('.project-list')", 'the project list');
  await sleep(500);
  await page.shot('projects.png');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await page.waitFor("document.body.innerText.includes('song.wav')", 'the project page');
  await page.eval("document.querySelector('.win.history .rail-close')?.click()"); // the README shows the history as it starts: the rail
  await page.waitFor("document.querySelector('.history-rail .rail-row')", 'the history rail');
  await sleep(500);
  await page.shot('project.png');
  check(await page.eval("[...document.querySelectorAll('.topbar nav a')].map((a) => a.textContent).join(',')") === 'projects,sync,people,settings', 'the top bar has one sync entry (folders and nodes sit inside it) and no storage entry (it is in settings)');

}
