// Signing in on the mini with an account of the laptop: the mini's admin allows it, the person
// signs in at the laptop, confirms, and lands back on the mini as an account of their own.
import { check, PASSWORD } from './harness.mjs';
import { phoneFits } from './audit.mjs';

// True when every button in the page's panel ends inside that panel (a long label or a second
// button must wrap at phone width, not stick out of the box).
export const INSIDE = "(() => { const w = document.querySelector('main .win'); const r = w.getBoundingClientRect(); return [...w.querySelectorAll('.button')].every((b) => b.getBoundingClientRect().right <= r.right + 0.5); })()";

export async function signin(ctx) {
  const { page, aUrl, bUrl } = ctx;
  console.log('Sign in with another node');
  // The scenarios before may have left the tab elsewhere; start on the mini's own page.
  await page.send('Page.navigate', { url: `${aUrl}/#/sync/nodes` });
  await page.waitFor("document.querySelector('.topbar')", 'the mini’s page', 30000);
  await page.go('#/sync/nodes');
  await page.waitFor("document.querySelector('.peer-win .signin-allow button')", 'the sign-in choice for the laptop');
  check(/can’t sign in here with it/.test(await page.text('.peer-win .signin-allow')), 'signing in with a linked node is off until the admin allows it');
  await page.click('.peer-win .signin-allow button');
  await page.waitFor("/can sign in here with it/.test(document.querySelector('.peer-win .signin-allow')?.innerText || '')", 'allowed');
  check(true, 'the admin allows the laptop to sign its people in here');
  // The accounts section shows the same choice beside who is signed in where.
  await page.go('#/sync/accounts');
  await page.settled(); // the page from before the change is on screen until the new one is ready
  await page.waitFor("document.querySelector('#hub-accounts .vouch-win')", 'the accounts section', 15000);
  const listed = await page.text('#hub-accounts .vouch-win');
  check(/laptop[\s\S]*can sign in here with it/.test(listed), `the accounts section lists which nodes may sign people in here (${listed.slice(0, 200)})`);

  // Out, and back in through the laptop.
  await page.eval("document.querySelector('.logout-btn').click()");
  await page.waitFor("document.querySelector('.signin-homes:not([hidden]) button')", 'a "sign in with laptop" button');
  check(/sign in with laptop/.test(await page.text('.signin-homes')), 'the sign-in page offers the laptop');
  await page.click('.signin-homes button');
  // The laptop asks who this is first, then comes back to what it was asked.
  await page.waitFor(`location.origin === ${JSON.stringify(bUrl)} && !!document.querySelector('input[name=name]')`, 'the laptop’s sign-in page', 15000);
  await page.eval(`(() => { document.querySelector('input[name=name]').value = 'admin'; document.querySelector('input[name=password]').value = ${JSON.stringify(PASSWORD)}; document.querySelector('form').requestSubmit(); })()`);
  await page.waitFor("location.hash.startsWith('#/vouch/') && /asks who you are/.test(document.body.innerText)", 'the laptop’s question', 15000);
  check(/wants to sign you in as admin/.test(await page.text('main')), 'the laptop says which node asks and as whom');
  check(await page.eval(INSIDE), 'the sign-in buttons stay inside their panel');
  await page.shot('signin-vouch.png');
  await phoneFits(page, 'vouch for a sign-in');
  await page.eval("[...document.querySelectorAll('main button')].find((b) => /^sign in at /.test(b.textContent)).click()");
  await page.waitFor(`location.origin === ${JSON.stringify(aUrl)} && !!document.querySelector('.topbar')`, 'back on the mini, signed in', 15000);
  const who = await page.eval("document.querySelector('.user-name')?.textContent");
  check(who === 'admin@laptop', `the laptop's admin is an account of their own here, not the mini's admin (${who})`);
  check(!/signin-from/.test(await page.eval('location.href')), 'the spent answer is gone from the address bar');

  // The admin sees where that account signs in from, and can stop it.
  await page.eval("document.querySelector('.logout-btn').click()");
  await page.waitFor("document.querySelector('input[name=name]')", 'sign-in page');
  await page.eval(`(() => { document.querySelector('input[name=name]').value = 'admin'; document.querySelector('input[name=password]').value = ${JSON.stringify(PASSWORD)}; document.querySelector('form').requestSubmit(); })()`);
  // The admin has a passkey, so the password alone no longer opens a session.
  await page.waitFor("/signs in with a passkey/.test(document.body.innerText)", 'the refusal of a password for an admin with a passkey');
  check(!(await page.eval("!!document.querySelector('.topbar')")), 'an admin with a passkey is not let in by the password alone');
  await page.waitFor("document.querySelector('.passkey-row button') && !document.querySelector('.passkey-row').hidden", 'the passkey button');
  // The stand-in authenticator made the passkey non-discoverable; a phone or laptop makes it
  // discoverable, which is what signing in without typing a name needs. Swap in that kind.
  // (Read now, not earlier: its use counter has moved since, and the node refuses one that went back.)
  const now = await page.send('WebAuthn.getCredentials', { authenticatorId: ctx.authenticatorId });
  for (const c of now.credentials) {
    await page.send('WebAuthn.removeCredential', { authenticatorId: ctx.authenticatorId, credentialId: c.credentialId });
    await page.send('WebAuthn.addCredential', { authenticatorId: ctx.authenticatorId, credential: { ...c, isResidentCredential: true } });
  }
  await page.eval("document.querySelector('.passkey-row button').click()");
  await page.waitFor("document.querySelector('.topbar')", 'the mini’s admin again, with the passkey');
  await page.go('#/users');
  await page.waitFor("document.querySelector('.user-list')", 'accounts');
  check(/admin@laptop[\s\S]*via laptop/.test(await page.text('.user-list')), 'the account list says the account signs in via the laptop');
}
