// Changes to this computer, profile pictures and invite links.
import { check, PASSWORD, A_PORT, mod, fullHistory } from './harness.mjs';

export async function account(ctx) {
  const { page, A } = ctx;
  // ---------- changes to this computer need a passkey ----------
  // A virtual authenticator stands in for Touch ID: it answers every prompt as a verified user.
  await page.send('WebAuthn.enable', { enableUI: false });
  const { authenticatorId } = await page.send('WebAuthn.addVirtualAuthenticator', { options: { protocol: 'ctap2', transport: 'internal', hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
  const limitPost = (gb) => `fetch('/api/me').then((r) => r.json()).then((m) => fetch('/api/storage/limit', { method: 'POST', headers: { 'content-type': 'application/json', 'x-csrf-token': m.csrf }, body: JSON.stringify({ limit_bytes: ${gb} * 1e9 }) })).then(async (r) => ({ status: r.status, body: await r.json() }))`;
  const before = await page.eval(limitPost(500));
  check(before.status === 403 && before.body.needs === 'passkey', 'a change to this computer is refused until the admin confirms with a passkey');
  await page.eval(`${mod('webauthn.js')}.then((m) => m.registerPasskey('ui check', ${JSON.stringify(PASSWORD)}))`);
  const keys = await page.send('WebAuthn.getCredentials', { authenticatorId });
  ctx.authenticatorId = authenticatorId;
  ctx.passkeys = keys.credentials;
  check(keys.credentials.length === 1, 'a passkey for this computer is made at http://localhost');
  // The page's own request helper asks for the passkey and sends the change again by itself.
  await page.eval(`${mod('api.js')}.then((m) => m.post('/api/storage/limit', { limit_bytes: 500e9 }))`);
  const after = await page.eval(limitPost(500));
  check(after.status === 200, 'after the passkey prompt the page’s changes go through');
  // ---------- profile pictures ----------
  // A picture set once shows wherever that name does: the top bar, and versions they made.
  const putAvatar = await page.eval(`(async () => {
    const c = document.createElement('canvas'); c.width = c.height = 64;
    const g = c.getContext('2d'); g.fillStyle = '#ff5a2e'; g.fillRect(0, 0, 64, 64); g.fillStyle = '#ecebe4'; g.fillRect(16, 16, 32, 32);
    const blob = await new Promise((r) => c.toBlob(r, 'image/png'));
    const csrf = (await fetch('/api/me').then((r) => r.json())).csrf;
    return (await fetch('/api/me/avatar', { method: 'PUT', headers: { 'x-csrf-token': csrf }, body: blob })).status;
  })()`);
  check(putAvatar === 200, 'a profile picture can be set');
  await page.send('Page.reload');
  await page.waitFor("document.querySelector('.user-link .avatar img')", 'the top bar shows your picture');
  check(true, 'the top bar shows your profile picture');
  await page.go(`#/p/${encodeURIComponent('Night Drive')}`);
  await fullHistory(page);
  await page.waitFor("document.querySelector('.snap-by .avatar img')", 'a version shows its author\'s picture');
  check(true, 'a version shows its author\'s profile picture');
  await page.go('#/users');
  await page.waitFor("document.querySelector('.user-who .avatar')", 'the people page shows avatars');
  check(await page.eval("[...document.querySelectorAll('.user-who .avatar')].length >= 1 && !!document.querySelector('.user-who .avatar img')"), 'the people page shows each person\'s picture, or initials');

  // ---------- invite links point where the invited person can reach ----------
  // This node has no public address: the link is this computer's, and the dialog says so.
  const inviteLink = async (name) => {
    await page.click('button', 'invite someone');
    await page.eval(`(() => { const d = document.querySelector('dialog[open]'); d.querySelector('input').value = ${JSON.stringify(name)}; d.querySelector('form').requestSubmit(); })()`);
    await page.waitFor("document.querySelector('dialog[open] .link-box input')?.value", 'the invite link');
    const r = await page.eval("({ link: document.querySelector('dialog[open] .link-box input').value, who: document.querySelector('dialog[open] .invite-reach').textContent, choices: [...document.querySelectorAll('dialog[open] .invite-addresses button')].map((b) => b.textContent) })");
    await page.eval("document.querySelector('dialog[open]').close()");
    return r;
  };
  const local = await inviteLink('ui-invite-a');
  check(local.link.startsWith(`http://localhost:${A_PORT}/#/invite/`) && /only works on this computer/.test(local.who), 'with no public address the invite link is this computer\'s, and says it only works here');
  // With public addresses (the server ranks them; this stands in for its answer), the widest one
  // is the link, never the localhost the admin happens to be at, and the others are a tap away.
  await page.eval(`(() => { const real = window.fetch; window.__realFetch = real;
    window.fetch = async (u, o) => { const r = await real(u, o); if (!(o && o.method === 'POST' && String(u).endsWith('/api/users'))) return r;
      const j = await r.json(); j.addresses = [{ url: 'https://node.example.com', reach: 'internet' }, { url: 'https://mini.tail1234.ts.net', reach: 'tailnet' }, { url: 'http://localhost:${A_PORT}', reach: 'this-computer' }];
      return new Response(JSON.stringify(j), { status: r.status, headers: r.headers }); }; })()`);
  const pub = await inviteLink('ui-invite-b');
  await page.eval('window.fetch = window.__realFetch');
  check(pub.link.startsWith('https://node.example.com/#/invite/') && /anyone on the internet/.test(pub.who), 'the invite link uses the address that reaches the most people');
  check(JSON.stringify(pub.choices) === JSON.stringify(['anyone', 'tailscale', 'this computer']), 'the node\'s other addresses are offered by who they reach');
  await page.eval(`${mod('api.js')}.then(async (m) => { await m.del(m.accountUrls.user('ui-invite-a')); await m.del(m.accountUrls.user('ui-invite-b')); })`);

}
