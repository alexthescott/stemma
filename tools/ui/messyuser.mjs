// What a careless or unlucky person does: a name the address bar cannot hold, a link a chat app cut
// short, a branch with a long name, a typed address with a stray `%`. Each of these once ended on a
// blank page, a project that could not be opened, or a page that ran off the side.
import { check, sleep, fullHistory } from './harness.mjs';

export async function messyuser(ctx) {
  const { page, aUrl } = ctx;
  console.log('Messy-user walk');
  const start = await page.eval('location.hash');
  await page.go('#/'); await page.settled();
  const csrf = await page.eval("fetch('/api/me').then((r) => r.json()).then((j) => j.csrf)");
  const post = (path, body) => page.eval(`fetch(${JSON.stringify(path)}, { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': ${JSON.stringify(csrf)} }, body: ${JSON.stringify(JSON.stringify(body))} }).then(async (r) => [r.status, await r.text()])`);

  // A project called `..` is dropped from the address by the browser, so it showed on the list, could
  // not be opened, and its row broke the sync page.
  for (const bad of ['.', '..']) {
    const [status] = await post('/api/projects', { name: bad });
    check(status === 400, `a project cannot be called ${JSON.stringify(bad)}`);
  }
  // The same for an account: renaming yourself to `..` is refused before the password is even checked.
  for (const bad of ['.', '..']) {
    const [status] = await post('/api/me/name', { name: bad, current: 'not checked' });
    check(status === 400, `an account cannot be renamed ${JSON.stringify(bad)}`);
  }
  const [okStatus] = await post('/api/projects', { name: '..again' });
  check(okStatus === 200, 'a name that only starts with dots is fine');
  await post(`/api/projects/${encodeURIComponent('..again')}/archive`, {});

  // A hand-typed address with a lone `%` is a name with a `%` in it: the app answers "not found" inside
  // its own page, with its navigation, instead of "URI malformed" on a bare page.
  for (const bad of ['#/p/100%', '#/p/%E0%A4%A', '#/invite/50%']) {
    await page.go(bad); await sleep(900);
    check(await page.eval("!!document.querySelector('.topbar, form, main') || document.body.innerText.trim().length > 0")
      && !/URI malformed/.test(await page.text()), `${bad} does not end on a "URI malformed" page`);
  }
  check(!!(await page.eval("document.querySelector('.topbar')")) || /invalid or has expired/.test(await page.text()), 'the last bad address still leaves a way on');
  await page.go('#/p/100%'); await sleep(700);
  check(await page.eval("!!document.querySelector('.topbar')") && /not found/.test(await page.text()), 'a project address with a lone % says not found, in the app');

  // A share link cut short by a chat app has no valid token. The page must still say something.
  for (const path of ['/s/%E0%A4%A', '/s/abc%']) {
    await page.send('Page.navigate', { url: `${aUrl}${path}` });
    await sleep(1200);
    const text = (await page.text()).trim();
    check(text.length > 0, `${path} shows a page, not a blank one`);
    check(!!(await page.eval("document.querySelector('input[type=password]')")) || /link|share/i.test(text), `${path} offers the password form or says the link is wrong`);
  }

  // A branch with a long name and no spaces (take-2-with-the-new-drum-bus...) stayed on one line and
  // pushed the history out past the screen.
  await page.send('Page.navigate', { url: `${aUrl}/#/` });
  await page.waitFor("document.querySelector('.topbar')", 'the app again');
  await page.settled();
  const long = 'take-2-with-the-new-drum-bus-and-the-parallel-compression-before-the-bridge-'.repeat(3);
  const [fs] = await post(`/api/projects/${encodeURIComponent('Night Drive')}/fork-line`, { from: 'main', line: long });
  check(fs === 200, 'a long branch name is accepted');
  for (const dev of ['phone', 'desktop']) {
    await page.device(dev);
    await page.go(`#/p/${encodeURIComponent('Night Drive')}?line=${encodeURIComponent(long)}`); await page.settled();
    await fullHistory(page);
    await sleep(400);
    const over = await page.eval('document.documentElement.scrollWidth - innerWidth');
    const who = over > 0 ? await page.eval(`[...document.querySelectorAll('body *')].filter((e) => e.getBoundingClientRect().right > innerWidth + 1).slice(0, 3).map((e) => e.tagName.toLowerCase() + '.' + e.className).join(', ')`) : '';
    check(over <= 0, `a long branch name wraps inside the history at ${dev} size (${over}px past the edge: ${who})`);
  }
  await page.restore();
  await post(`/api/projects/${encodeURIComponent('Night Drive')}/delete-line`, { line: long });
  // The share-page visits above replaced the document; later scenarios expect the one they left
  // (nodegone puts back `window.__realFetch`), so hand back a page on the same address.
  await page.eval('window.__realFetch = window.fetch');
  await page.go(start); await page.settled();
}
