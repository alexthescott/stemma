// The node pushes "something changed" and the page hears it without a reload or a focus.
import { check } from './harness.mjs';

export async function live(ctx) {
  const { page } = ctx;
  await page.waitFor("fetch('/api/me').then((r) => r.ok)", 'a signed-in page');
  // The stream is open once the page has been signed in a moment: wait for the node to see a listener.
  await page.eval("window.__changes = 0; window.addEventListener('stemma:changed', () => { window.__changes++; });");
  // Saves the theme it already has: a change the node announces, with nothing visibly different.
  await page.eval("Promise.all([fetch('/api/me').then((r) => r.json()), fetch('/api/me/prefs').then((r) => r.json())]).then(([me, p]) => fetch('/api/me/prefs', { method: 'POST', credentials: 'same-origin', headers: { 'content-type': 'application/json', 'x-csrf-token': me.csrf }, body: JSON.stringify({ theme: p.theme }) }))");
  await page.waitFor('window.__changes > 0', 'the page to hear a change from the node', 10000);
  check(true, 'a change made through the node reaches an open page without a reload');
}
