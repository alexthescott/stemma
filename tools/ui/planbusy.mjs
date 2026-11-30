// The plan page while another sync of the folder is running: a calm "already running" state with
// that sync's progress, never the red error box, and the fresh plan once it ends.
//
// A real second sync can't be held open on purpose from here (the folder lock is an OS file lock,
// and the node answers too fast), so the page's fetch is stubbed for the answers the server gives
// while one runs: `POST /api/local/apply` 409 `{ busy: true, ... }` (src/server/local/mod.rs,
// `busy_answer`; tested for real in src/server/local/reconciling.rs) and the folder listed as busy
// in `GET /api/local/activity`. Everything else goes to the real server.
import { check } from './harness.mjs';

/**
 * Presses "apply this plan" on the plan page for `dir` (every choice made) and checks that the page
 * shows the transfer's progress while it waits, instead of only greying the button. The apply is
 * held in the page until that is seen (a real one is too quick to catch), with the folder's
 * progress stubbed in the activity feed, then sent to the real server.
 */
export async function planApplying(ctx, dir) {
  const { page } = ctx;
  console.log('Plan page while its apply runs');
  await page.eval(`(() => {
    const real = window.__realFetch = window.__realFetch || window.fetch;
    const json = (v) => Promise.resolve(new Response(JSON.stringify(v), { status: 200, headers: { 'content-type': 'application/json' } }));
    let release;
    window.__applyHeld = new Promise((r) => { release = r; });
    window.__releaseApply = release;
    window.fetch = (url, opts = {}) => {
      const u = String(url);
      if (u.startsWith('/api/local/apply') && /"yes":true/.test(String(opts.body || ''))) return window.__applyHeld.then(() => real(url, opts));
      if (u.startsWith('/api/local/activity')) {
        return json({ jobs: [], busy: [{ project: 'Field Recordings', folder: ${JSON.stringify(dir)}, first: false,
          transfer: { direction: 'down', files_done: 3, files_total: 7, bytes_done: 2000000, bytes_total: 9000000, current: 'wind.wav', speed_bps: 0, eta_secs: null },
          by: { what: 'applying a plan', process: 'stemma serve', started: Math.floor(Date.now() / 1000) } }] });
      }
      return real(url, opts);
    };
  })()`);
  try {
    await page.click('button', 'apply this plan');
    await page.waitFor("document.querySelector('.ls-applying')", 'the applying state');
    check(await page.eval("![...document.querySelectorAll('button')].some((b) => /apply this plan/.test(b.textContent))"), 'once apply is pressed the plan gives way to its progress');
    await page.waitFor("/3 of 7 files/.test(document.body.innerText) && /wind\\.wav/.test(document.body.innerText)", "the apply's progress");
    check(true, 'while a plan is applied the page shows files and bytes brought in and the file in hand');
    await page.shot('local-plan-applying.png');
  } finally {
    await page.eval('if (window.__releaseApply) window.__releaseApply(); if (window.__realFetch) window.fetch = window.__realFetch;');
  }
}

/** Run while `dir` is a linked folder with a plan to review (behind or diverged). */
export async function planBusy(ctx, dir) {
  const { page } = ctx;
  console.log('Plan page while another sync runs');
  await page.eval(`(() => {
    const real = window.__realFetch = window.__realFetch || window.fetch;
    const started = Math.floor(Date.now() / 1000) - 30;
    const json = (v, status = 200) => Promise.resolve(new Response(JSON.stringify(v), { status, headers: { 'content-type': 'application/json' } }));
    window.__busyPolls = 0;
    window.__busy = true;
    window.fetch = (url, opts = {}) => {
      const u = String(url);
      if (window.__busy && u.startsWith('/api/local/apply')) {
        return json({ error: 'another sync of this folder is already running (applying a plan, started by \`stemma serve\`, process 1)', busy: true, what: 'applying a plan', by: 'stemma serve', started }, 409);
      }
      if (window.__busy && u.startsWith('/api/local/activity')) {
        if (++window.__busyPolls > 3) { window.__busy = false; return json({ jobs: [], busy: [] }); }
        return json({ jobs: [], busy: [{ project: 'Field Recordings', folder: ${JSON.stringify(dir)}, first: false,
          transfer: { direction: 'down', files_done: 120, files_total: 550, bytes_done: 1200000000, bytes_total: 5500000000, current: 'samples/kick-01.wav', speed_bps: 0, eta_secs: null },
          by: { what: 'applying a plan', process: 'stemma serve', started } }] });
      }
      return real(url, opts);
    };
  })()`);
  try {
    await page.go(`#/folders/plan?dir=${encodeURIComponent(dir)}`);
    await page.waitFor("document.querySelector('.ls-busy')", 'the busy state');
    const t = await page.text();
    check(/already running \(applying a plan, started \d/.test(t), 'a plan asked for while another sync runs says so, with what it is doing and since when');
    check(await page.eval("!(document.querySelector('p.error')?.textContent || '').trim()"), 'a sync already running is not shown in the error box');
    check(!/something went wrong/i.test(t), 'and is not called an error');
    const offered = await page.eval("[...document.querySelectorAll('button')].filter((b) => b.getClientRects().length > 0).map((b) => b.textContent.trim()).filter((t) => /apply|retry|try again/i.test(t))");
    check(offered.length === 0, `the busy state offers no button that could queue a second sync (${offered.join(', ')})`);
    await page.waitFor("/120 of 550 files/.test(document.body.innerText)", 'the running sync\'s progress');
    check(true, 'the busy state shows the running sync\'s progress from the activity feed');
    await page.shot('local-plan-busy.png');
    await page.waitFor("document.querySelector('.ls-conflict') && !document.querySelector('.ls-busy')", 'the fresh plan once the other sync ends', 20000);
    check(true, 'when the other sync ends the page looks again and shows the fresh plan');
  } finally {
    await page.eval('window.__busy = false; if (window.__realFetch) window.fetch = window.__realFetch;');
  }
}
