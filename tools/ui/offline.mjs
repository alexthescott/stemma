// Keeping a track offline: only on a device that opens a node from elsewhere, played from the kept
// copy when the node can't be reached, and dropped when the node stops giving the file.
import { check, cli, folder, mod } from './harness.mjs';

/** 3 s of 8 kHz 8-bit silence, named .mp3 so the node keeps the original (browsers sniff the bytes). */
function silence() {
  const n = 24000, b = Buffer.alloc(44 + n, 128);
  b.write('RIFF', 0); b.writeUInt32LE(36 + n, 4); b.write('WAVEfmt ', 8); b.writeUInt32LE(16, 16);
  b.writeUInt16LE(1, 20); b.writeUInt16LE(1, 22); b.writeUInt32LE(8000, 24); b.writeUInt32LE(8000, 28);
  b.writeUInt16LE(1, 32); b.writeUInt16LE(8, 34); b.write('data', 36); b.writeUInt32LE(n, 40);
  return b;
}

export async function offline(ctx) {
  const { page, A, aUrl } = ctx;
  console.log('Offline listening');
  const project = 'Kept Song';
  cli(A, ['project', 'create', project]);
  cli(A, ['snapshot', project, '--dir', folder('kept', { 'silence.mp3': silence() }), '-m', 'a take']);
  const open = async () => {
    await page.go(`#/p/${encodeURIComponent(project)}?path=silence.mp3`);
    await page.waitFor("location.hash.includes('silence.mp3')", 'the address to change');
    await page.send('Page.reload', { ignoreCache: false });
    await page.waitFor("document.querySelector('.viewer-head')?.innerText.includes('silence.mp3')", 'the track page', 20000);
  };
  const keys = "caches.has('stemma-audio-v1').then((has) => has ? caches.open('stemma-audio-v1').then((c) => c.keys()).then((k) => k.length) : 0)";

  // On the node's own computer the files are already there: no choice offered.
  await open();
  check(await page.eval("!document.querySelector('.keep-offline') && !document.querySelector('.keep-project')"), 'the keep offline choice is hidden on the node\u2019s own computer');

  // The same page opened from another device (the node says "remote").
  const { identifier } = await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => { const real = window.fetch; window.__realFetch2 = real;
    window.fetch = (u, o) => String(u?.url ?? u).endsWith('/api/instance') ? Promise.resolve(new Response(JSON.stringify({ kind: 'remote', store: true, local_folders: false }), { headers: { 'content-type': 'application/json' } })) : real(u, o); })()` });
  await open();
  await page.waitFor("document.querySelector('.keep-offline')", 'the keep offline button on a remote device');
  check(true, 'a device that opens the node from elsewhere is offered "keep offline"');
  await page.click('.keep-offline');
  try {
    await page.waitFor(`${keys}.then((n) => n === 1 || !!document.querySelector('.keep-note')?.textContent)`, 'the track to be kept', 15000);
  } catch (e) {
    const seen = await page.eval(`(async () => JSON.stringify({ disabled: document.querySelector('.keep-offline')?.disabled, text: document.querySelector('.keep-offline')?.textContent, keys: await ${keys}, sw: !!navigator.serviceWorker?.controller, hash: location.hash }))()`).catch((x) => String(x));
    throw new Error(`${e.message.split('\n')[0]} ${seen}`);
  }
  const said = await page.eval("document.querySelector('.keep-note')?.textContent || ''");
  if (said) console.log(`  (the page said: ${said})`);
  await page.waitFor("document.querySelector('.keep-offline')?.getAttribute('aria-pressed') === 'true'", 'the button to say it is kept');
  check(true, 'pressing it keeps the track whole in the device cache');

  // The node can't be reached: the kept copy plays and can be scrubbed.
  const played = await page.eval(`${mod('offline.js')}.then(async (o) => {
    const tree = await (await fetch('/api/projects/${encodeURIComponent(project)}/tree?ref=main')).json();
    const e = tree.entries.find((x) => x.path === 'silence.mp3');
    const real = window.fetch;
    window.fetch = (u, init) => (String(u?.url ?? u).includes('/file?') ? Promise.reject(new TypeError('Failed to fetch')) : real(u, init));
    const src = await o.keptSource('${project}', tree.snapshot, e.path, e.file_hash);
    window.fetch = real;
    if (!src) return { src };
    const a = new Audio(src);
    await new Promise((r) => { a.addEventListener('loadedmetadata', r, { once: true }); setTimeout(r, 5000); });
    a.currentTime = 1.5; await new Promise((r) => setTimeout(r, 200));
    return { src: src.slice(0, 5), at: a.currentTime, duration: a.duration };
  })`);
  check(played.src === 'blob:' && Math.abs(played.at - 1.5) < 0.2, `with the node gone the kept copy plays from a blob address and scrubs (${JSON.stringify(played)})`);

  // A session that ran out deletes nothing; the page only asks to sign in again.
  const expired = await page.eval(`Promise.all([${mod('offline.js')}, ${mod('api.js')}]).then(async ([o, m]) => {
    const tree = await (await fetch('/api/projects/${encodeURIComponent(project)}/tree?ref=main')).json();
    const e = tree.entries.find((x) => x.path === 'silence.mp3');
    const real = window.fetch;
    window.fetch = (u, init) => (String(u?.url ?? u).includes('/file?') || String(u) === '/api/me' ? Promise.resolve(new Response('{}', { status: 401 })) : real(u, init));
    await o.keptSource('${project}', tree.snapshot, e.path, e.file_hash);
    await m.get('/api/me').catch(() => {});
    await new Promise((r) => setTimeout(r, 300));
    window.fetch = real;
    return { left: (await o.keptTracks('${project}')).length, hash: location.hash };
  })`);
  check(expired.left === 1 && expired.hash === '#/login', `an expired session keeps the kept track (${JSON.stringify(expired)})`);
  await open();

  // The node stops giving the file to this person: the next answer removes the copy.
  const gone = await page.eval(`${mod('offline.js')}.then(async (o) => {
    const tree = await (await fetch('/api/projects/${encodeURIComponent(project)}/tree?ref=main')).json();
    const e = tree.entries.find((x) => x.path === 'silence.mp3');
    const real = window.fetch;
    window.fetch = (u, init) => (String(u?.url ?? u).includes('/file?') ? Promise.resolve(new Response('', { status: 403 })) : real(u, init));
    const src = await o.keptSource('${project}', tree.snapshot, e.path, e.file_hash);
    window.fetch = real;
    return { src, left: (await o.keptTracks('${project}')).length };
  })`);
  check(gone.src === null && gone.left === 0, `a 403 for a kept file deletes the kept copy (${JSON.stringify(gone)})`);

  await page.send('Page.removeScriptToEvaluateOnNewDocument', { identifier });
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.send('Page.reload', { ignoreCache: false });
  await page.waitFor("document.querySelector('.topbar')", 'the app after the offline scenario');
}
