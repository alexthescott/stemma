import { browserCeremony } from './webauthn.js';
const asked = new URLSearchParams(location.hash.slice(1));
const kind = asked.get('kind') === 'create' ? 'create' : 'get';
const reply = asked.get('reply') ?? '';
const go = document.getElementById('go');
const cancel = document.getElementById('cancel');
const error = document.getElementById('error');
const intro = document.getElementById('intro');
const answersWindow = /^http:\/\/localhost:\d+\/[0-9a-f]{32}$/.test(reply);
function finish(ok, value) {
    go.disabled = true;
    cancel.disabled = true;
    location.replace(`${reply}?${new URLSearchParams({ ok: ok ? '1' : '0', value })}`);
}
if (!answersWindow) {
    intro.textContent = 'this page is opened by stemma’s window. close this tab.';
    go.style.display = 'none';
    cancel.style.display = 'none';
}
go.textContent = kind === 'create' ? 'make a passkey' : 'use your passkey';
go.addEventListener('click', async () => {
    go.disabled = true;
    error.textContent = '';
    try {
        const credential = await browserCeremony(kind, JSON.parse(asked.get('options') ?? 'null'));
        finish(true, JSON.stringify(credential));
    }
    catch (err) {
        const name = err?.name ?? 'Error';
        if (name === 'NotAllowedError' || name === 'AbortError') {
            error.textContent = 'no passkey was used. try again, or cancel.';
            go.disabled = false;
        }
        else {
            finish(false, name);
        }
    }
});
cancel.addEventListener('click', () => finish(false, 'NotAllowedError'));
