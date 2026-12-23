// Timestamped comments: a comment at 0:30 stays there after a reload, shows as a mark on the
// waveform, answers to one reply, and a tap on the mark seeks.
import { check, cli, folder, mod } from './harness.mjs';

/** 40 s of 8 kHz 8-bit silence, named .mp3 so the node keeps the original (browsers sniff the bytes). */
function silence(seconds) {
  const n = 8000 * seconds, b = Buffer.alloc(44 + n, 128);
  b.write('RIFF', 0); b.writeUInt32LE(36 + n, 4); b.write('WAVEfmt ', 8); b.writeUInt32LE(16, 16);
  b.writeUInt16LE(1, 20); b.writeUInt16LE(1, 22); b.writeUInt32LE(8000, 24); b.writeUInt32LE(8000, 28);
  b.writeUInt16LE(1, 32); b.writeUInt16LE(8, 34); b.write('data', 36); b.writeUInt32LE(n, 40);
  return b;
}

export async function comments(ctx) {
  const { page, A, aUrl } = ctx;
  console.log('Comments on a track');
  const project = 'Comment Song';
  cli(A, ['project', 'create', project]);
  cli(A, ['snapshot', project, '--dir', folder('comment-song', { 'take.mp3': silence(40) }), '-m', 'a take']);
  const open = async () => {
    await page.go(`#/p/${encodeURIComponent(project)}?path=take.mp3`);
    await page.send('Page.reload', { ignoreCache: false });
    await page.waitFor("document.querySelector('.comments') && document.querySelector('.player canvas')", 'the track page with its comments', 20000);
    await page.waitFor(`${mod('player.js')}.then((p) => p.audio.duration > 39)`, 'the track to load', 20000);
  };
  await open();
  check(await page.eval("document.querySelector('.comments .empty-note')?.textContent.includes('no comments')"), 'a track with no comments says so');

  // Comment at 0:30.
  await page.eval(`${mod('player.js')}.then((p) => { p.audio.currentTime = 30; })`);
  await page.waitFor(`${mod('player.js')}.then((p) => !p.audio.seeking && Math.abs(p.audio.currentTime - 30) < 0.5)`, 'the playhead at 0:30');
  await page.click('.comments button', 'comment here');
  check(await page.eval("document.querySelector('.comment-form')?.innerText.includes('at 0:30')"), 'the comment is aimed at the playhead (0:30)');
  await page.eval(`(() => { const f = document.querySelector('.comment-form'); f.querySelector('textarea').value = 'too much low end here'; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.comment .comment-time')?.textContent === '0:30'", 'the comment in the list');
  check(true, 'the comment is listed at 0:30');
  await page.waitFor("document.querySelector('.wave-mark')", 'its mark on the waveform');
  const left = await page.eval("parseFloat(document.querySelector('.wave-mark').style.left)");
  check(Math.abs(left - 75) < 3, `the mark sits three quarters along a 40 s track (${left}%)`);

  // A reply, one level.
  await page.click('.comment .linklike', 'reply');
  await page.eval(`(() => { const f = document.querySelector('.reply-form'); f.querySelector('textarea').value = 'agreed, rolling it off'; f.requestSubmit(); })()`);
  await page.waitFor("document.querySelector('.comment .reply')?.innerText.includes('rolling it off')", 'the reply');
  check(true, 'a reply sits under its comment');
  check(await page.eval("!document.querySelector('.reply .linklike[onclick], .reply button')?.textContent.includes('reply')"), 'a reply offers no reply of its own');

  // After a reload the comment and its mark are still at 0:30, and a tap on the mark seeks there.
  await open();
  await page.waitFor("document.querySelector('.comment .comment-time')?.textContent === '0:30' && document.querySelector('.wave-mark')", 'the comment after a reload', 20000);
  check(true, 'the comment and its mark are still at 0:30 after a reload');
  await page.eval(`${mod('player.js')}.then((p) => { p.audio.currentTime = 2; })`);
  await page.click('.wave-mark');
  const at = () => page.eval(`${mod('player.js')}.then((p) => p.audio.currentTime)`);
  await page.becomes(`${mod('player.js')}.then((p) => Math.abs(p.audio.currentTime - 30) < 0.5)`, async () => `tapping the mark seeks to the comment (${await at()})`);

  // Deleting the comment takes its reply with it.
  await page.click('.comment button[aria-label^="Delete comment"]');
  await page.waitFor("document.querySelector('.comments .empty-note')", 'the list to empty');
  check(await page.eval("!document.querySelector('.wave-mark') && !document.querySelector('.reply')"), 'deleting the comment removes its mark and its reply');
  await page.go('#/');
}
