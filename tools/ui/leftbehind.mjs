// A project page left while it is still loading starts nothing on the page that took its place.
import { check, sleep } from './harness.mjs';

export async function leftbehind(ctx) {
  const { page, aUrl } = ctx;
  console.log('A page left while loading');
  await page.fresh(`${aUrl}/#/`, 'the app before leaving a page');
  await page.eval(`(() => {
    const real = window.fetch, observe = IntersectionObserver.prototype.observe;
    window.__watched = 0; window.__asked = 0;
    const gate = new Promise((r) => { window.__release = r; });
    IntersectionObserver.prototype.observe = function (el) { if (el.textContent.includes('song.wav')) window.__watched++; return observe.call(this, el); };
    window.fetch = async (u, o) => { if (String(u?.url ?? u).includes('/Night%20Drive/tree')) { window.__asked++; await gate; } return real(u, o); };
    window.__undo = () => { window.fetch = real; IntersectionObserver.prototype.observe = observe; };
  })()`);
  await page.eval("location.hash = '#/p/Night%20Drive'");
  await page.waitFor('window.__asked > 0', 'the project page to ask for its files');
  await page.eval("location.hash = '#/settings'");
  await page.waitFor("location.hash.startsWith('#/settings') && !document.body.hasAttribute('aria-busy') && document.querySelector('.settings-msg, .settings')", 'the settings page');
  await page.eval('window.__release()');
  await sleep(700); // the check is that nothing starts, so there is nothing to wait for
  check(await page.eval('window.__watched') === 0, 'a project page left while loading starts no waveform loading once its files arrive');
  check(await page.eval("location.hash.startsWith('#/settings') && !document.body.innerText.includes('song.wav')"), 'the page that took its place stays');
  // The same page, stayed on: the watch does start, so the check above can fail.
  await page.eval("location.hash = '#/p/Night%20Drive'");
  await page.waitFor('window.__watched > 0', 'the waveform loading of a page that is stayed on');
  check(true, 'a project page that is stayed on starts loading waveforms');
  await page.eval('window.__undo()');
}
