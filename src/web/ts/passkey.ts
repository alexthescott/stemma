// The passkey step for Stemma's own window, opened in the person's browser: an app's WebView may
// not use passkeys, a browser may. docs/architecture.md, "The window".
import { browserCeremony } from './webauthn.js';

const asked = new URLSearchParams(location.hash.slice(1));
const kind = asked.get('kind') === 'create' ? 'create' : 'get';
const reply = asked.get('reply') ?? '';
const go = document.getElementById('go') as HTMLButtonElement;
const cancel = document.getElementById('cancel') as HTMLButtonElement;
const error = document.getElementById('error') as HTMLParagraphElement;
const intro = document.getElementById('intro') as HTMLParagraphElement;

/** Only the window that opened this page listens there: one loopback port and a random path. */
const answersWindow = /^http:\/\/localhost:\d+\/[0-9a-f]{32}$/.test(reply);

/** Goes to the window's address with the answer: Stemma's content policy lets this page go to
 * another address but not fetch from one. That address then says the step is done. */
function finish(ok: boolean, value: string) {
  go.disabled = true;
  cancel.disabled = true;
  location.replace(`${reply}?${new URLSearchParams({ ok: ok ? '1' : '0', value })}`);
}

if (!answersWindow) {
  intro.textContent = 'this page is opened by stemma’s window. close this tab.';
  // `.button` sets its own display, which outranks the hidden attribute.
  go.style.display = 'none';
  cancel.style.display = 'none';
}
go.textContent = kind === 'create' ? 'make a passkey' : 'use your passkey';
// Safari runs a ceremony only from a press, so the page waits for one.
go.addEventListener('click', async () => {
  go.disabled = true;
  error.textContent = '';
  try {
    const credential = await browserCeremony(kind, JSON.parse(asked.get('options') ?? 'null'));
    finish(true, JSON.stringify(credential));
  } catch (err) {
    const name = (err as Error)?.name ?? 'Error';
    if (name === 'NotAllowedError' || name === 'AbortError') {
      error.textContent = 'no passkey was used. try again, or cancel.';
      go.disabled = false;
    } else {
      finish(false, name);
    }
  }
});
cancel.addEventListener('click', () => finish(false, 'NotAllowedError'));
