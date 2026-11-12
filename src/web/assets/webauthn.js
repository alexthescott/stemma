// Passkey (WebAuthn) ceremonies on the browser side. The server speaks the standard WebAuthn
// JSON, where binary fields are base64url strings; `navigator.credentials` speaks ArrayBuffers.
// These helpers convert between the two. (Native PublicKeyCredential.parse*/toJSON exist but are
// too new to rely on, so we do it by hand.)
import { post, setCsrf } from './api.js';
export const passkeysSupported = () => typeof window.PublicKeyCredential !== 'undefined' &&
    typeof navigator.credentials?.create === 'function';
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
// Server options object (the inner `publicKey`) -> navigator.credentials.create input.
function toCreateOptions(pk) {
    return {
        ...pk,
        challenge: b64urlToBuf(pk.challenge),
        user: { ...pk.user, id: b64urlToBuf(pk.user.id) },
        excludeCredentials: (pk.excludeCredentials || []).map((c) => ({ ...c, id: b64urlToBuf(c.id) })),
    };
}
// Server options object (the inner `publicKey`) -> navigator.credentials.get input.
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
/** Thrown when the OS prompt is dismissed or no passkey is offered; callers treat it as "cancelled". */
export class PasskeyCancelled extends Error {
}
function guardCeremony(err) {
    // The platform throws NotAllowedError for both an explicit cancel and a timeout.
    if (err && (err.name === 'NotAllowedError' || err.name === 'AbortError')) {
        throw new PasskeyCancelled(err.message);
    }
    throw err;
}
/** Registers a new passkey for the signed-in user. `label` names the device; `password` re-confirms
 * who is asking, so a borrowed session can't plant a passkey that outlives it. */
export async function registerPasskey(label, password) {
    const start = await post('/api/webauthn/register/start', { password });
    let cred;
    try {
        cred = await navigator.credentials.create({ publicKey: toCreateOptions(start.options.publicKey) });
    }
    catch (err) {
        guardCeremony(err);
    }
    return post('/api/webauthn/register/finish', {
        state_id: start.state_id,
        credential: registrationToJSON(cred),
        label,
    });
}
/** Proves the admin at this computer is who they say before a change to its settings. Only a
 * passkey made at `http://localhost` works, so the page must be open at that address. */
export async function confirmWithPasskey() {
    const start = await post('/api/webauthn/confirm/start');
    let cred;
    try {
        cred = await navigator.credentials.get({ publicKey: toRequestOptions(start.options.publicKey) });
    }
    catch (err) {
        guardCeremony(err);
    }
    return post('/api/webauthn/confirm/finish', {
        state_id: start.state_id,
        credential: assertionToJSON(cred),
    });
}
/** Usernameless login. Returns the same `{ user, role, csrf }` shape as a password login. */
export async function loginWithPasskey() {
    const start = await post('/api/webauthn/login/start');
    let cred;
    try {
        cred = await navigator.credentials.get({
            publicKey: toRequestOptions(start.options.publicKey),
            mediation: 'optional',
        });
    }
    catch (err) {
        guardCeremony(err);
    }
    const r = await post('/api/webauthn/login/finish', {
        state_id: start.state_id,
        credential: assertionToJSON(cred),
    });
    setCsrf(r.csrf);
    return r;
}
