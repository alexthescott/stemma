import { post, setCsrf } from './api.js';
const nativeWindow = window.stemmaWindow;
const browserPasskeys = () => typeof window.PublicKeyCredential !== 'undefined' &&
    typeof navigator.credentials?.create === 'function';
export const passkeysSupported = () => nativeWindow ? typeof nativeWindow.passkey === 'function' : browserPasskeys();
function b64urlToBuf(s) {
    const pad = '='.repeat((4 - (s.length % 4)) % 4);
    const bin = atob(s.replace(/-/g, '+').replace(/_/g, '/') + pad);
    const buf = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1)
        buf[i] = bin.charCodeAt(i);
    return buf.buffer;
}
function bufToB64url(buf) {
    let bin = '';
    for (const b of new Uint8Array(buf))
        bin += String.fromCharCode(b);
    return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}
function toCreateOptions(pk) {
    return {
        ...pk,
        challenge: b64urlToBuf(pk.challenge),
        user: { ...pk.user, id: b64urlToBuf(pk.user.id) },
        excludeCredentials: (pk.excludeCredentials || []).map((c) => ({ ...c, id: b64urlToBuf(c.id) })),
    };
}
function toRequestOptions(pk) {
    return {
        ...pk,
        challenge: b64urlToBuf(pk.challenge),
        allowCredentials: (pk.allowCredentials || []).map((c) => ({ ...c, id: b64urlToBuf(c.id) })),
    };
}
function registrationToJSON(cred) {
    return {
        id: cred.id,
        rawId: bufToB64url(cred.rawId),
        type: cred.type,
        response: {
            attestationObject: bufToB64url(cred.response.attestationObject),
            clientDataJSON: bufToB64url(cred.response.clientDataJSON),
        },
    };
}
function assertionToJSON(cred) {
    const r = cred.response;
    return {
        id: cred.id,
        rawId: bufToB64url(cred.rawId),
        type: cred.type,
        response: {
            authenticatorData: bufToB64url(r.authenticatorData),
            clientDataJSON: bufToB64url(r.clientDataJSON),
            signature: bufToB64url(r.signature),
            userHandle: r.userHandle ? bufToB64url(r.userHandle) : null,
        },
    };
}
export class PasskeyCancelled extends Error {
}
function guardCeremony(err) {
    if (err && (err.name === 'NotAllowedError' || err.name === 'AbortError')) {
        throw new PasskeyCancelled(err.message);
    }
    throw err;
}
export async function browserCeremony(kind, publicKey) {
    if (kind === 'create') {
        const cred = await navigator.credentials.create({ publicKey: toCreateOptions(publicKey) });
        return registrationToJSON(cred);
    }
    const cred = await navigator.credentials.get({ publicKey: toRequestOptions(publicKey) });
    return assertionToJSON(cred);
}
async function ceremony(kind, publicKey) {
    try {
        return nativeWindow?.passkey
            ? await nativeWindow.passkey(kind, publicKey)
            : await browserCeremony(kind, publicKey);
    }
    catch (err) {
        return guardCeremony(err);
    }
}
export async function registerPasskey(label, password) {
    const start = await post('/api/webauthn/register/start', { password });
    const credential = await ceremony('create', start.options.publicKey);
    return post('/api/webauthn/register/finish', {
        state_id: start.state_id,
        credential,
        label,
    });
}
export async function confirmWithPasskey() {
    const start = await post('/api/webauthn/confirm/start');
    const credential = await ceremony('get', start.options.publicKey);
    return post('/api/webauthn/confirm/finish', {
        state_id: start.state_id,
        credential,
    });
}
export async function loginWithPasskey() {
    const start = await post('/api/webauthn/login/start');
    const credential = await ceremony('get', start.options.publicKey);
    const r = await post('/api/webauthn/login/finish', {
        state_id: start.state_id,
        credential,
    });
    setCsrf(r.csrf);
    return r;
}
