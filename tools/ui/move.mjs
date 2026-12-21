// Moving an account's home: a member of the mini presses "move to my node", confirms at the laptop,
// and comes back to an account that now signs in through the laptop. It follows `signin`, which
// leaves the laptop allowed to vouch for people here and the admin signed in with a passkey.
import { check, PASSWORD, cli } from './harness.mjs';
import { phoneFits } from './audit.mjs';
import { INSIDE } from './signin.mjs';

export async function move(ctx) {
  const { page, A, aUrl } = ctx;
  console.log('Move an account to its own node');
  cli(A, ['user', 'add', 'henry']);
  cli(A, ['user', 'passwd', 'henry', '--password-stdin'], `${PASSWORD}\n`);
  const signInAs = async (name) => {
    await page.send('Page.navigate', { url: `${aUrl}/#/login` });
    await page.waitFor("document.querySelector('input[name=name]')", 'sign-in form');
    await page.eval(`(() => { document.querySelector('input[name=name]').value = ${JSON.stringify(name)}; document.querySelector('input[name=password]').value = ${JSON.stringify(PASSWORD)}; document.querySelector('form').requestSubmit(); })()`);
  };
  await signInAs('henry');
  await page.waitFor("document.querySelector('.topbar')", 'henry signed in');
  await page.go('#/settings');
  await page.waitFor("[...document.querySelectorAll('button')].some((b) => /move to my node/.test(b.textContent))", 'the move button');
  await page.eval("[...document.querySelectorAll('button')].find((b) => /move to my node/.test(b.textContent)).click()");
  await page.waitFor("document.querySelector('dialog[open] select')", 'the move dialog offers a node');
  check(/laptop/.test(await page.text('dialog[open] select')), 'the dialog offers the laptop, which may vouch for people here');
  await page.eval(`(() => { const d = document.querySelector('dialog[open]'); d.querySelector('input[type=password]').value = ${JSON.stringify(PASSWORD)}; d.querySelector('form').requestSubmit(); })()`);
  // The laptop still has its admin signed in from the sign-in scenario.
  await page.waitFor("location.hash.startsWith('#/vouch/') && /move your account on/.test(document.body.innerText)", 'the laptop’s question', 15000);
  check(/this node the place its account for you signs in/.test(await page.text('main')), 'the laptop says what moving the account means');
  check(await page.eval(INSIDE), 'the move buttons stay inside their panel');
  await page.shot('move-vouch.png');
  await phoneFits(page, 'move account');
  await page.eval("[...document.querySelectorAll('main button')].find((b) => /move my account to this node/.test(b.textContent)).click()");
  await page.waitFor(`location.origin === ${JSON.stringify(aUrl)} && /now signs in through/.test(document.body.innerText)`, 'back on the mini, moved', 15000);
  check(/now signs in through laptop/.test(await page.text('main')), 'the mini says the account now signs in through the laptop');
  check(/sign in through laptop/.test(await page.text('main')), 'the page offers the sign-in through the laptop');
  await page.shot('move-done.png');
  await phoneFits(page, 'moved account');
  const refused = await page.eval(`fetch('/api/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ name: 'henry', password: ${JSON.stringify(PASSWORD)} }) }).then((r) => r.status)`);
  check(refused === 401, `henry's own password no longer opens the account (${refused})`);

  // Back as the admin, with the passkey (the signin scenario made it usable without a name).
  await page.send('Page.navigate', { url: `${aUrl}/#/login` });
  await page.waitFor("document.querySelector('.passkey-row button') && !document.querySelector('.passkey-row').hidden", 'the passkey button');
  await page.eval("document.querySelector('.passkey-row button').click()");
  await page.waitFor("document.querySelector('.topbar')", 'the admin again');
  await page.go('#/users');
  await page.waitFor("document.querySelector('.user-list')", 'accounts');
  check(/henry[\s\S]*via laptop/.test(await page.text('.user-list')), 'the account list says henry now signs in via the laptop');
}
