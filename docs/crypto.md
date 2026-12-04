# Cryptography: what Stemma uses and its quantum status

The inventory NSA's post-quantum guidance asks for, kept honest by
`tests/it/hygiene.rs` (`cryptography_is_used_only_from_the_inventoried_places`): a new use of a
crypto library fails that test until it is added here. The plan and its decisions are in
`decisions/2026-12-04-crypto-post-quantum.md`.

Assume every classical public-key algorithm will be broken: RSA, and the elliptic curves Stemma
uses (Ed25519, X25519, P-256), fall to the same quantum attack. Hashes and 256-bit symmetric keys
only lose margin and stay.

## Inventory

| use | algorithm | where | status |
|---|---|---|---|
| content ids (chunks, manifests, snapshots) | BLAKE3-256 | `src/model/hash.rs`, `encoding.md` | stays: a file-format commitment, ~128-bit preimage strength against a quantum attacker |
| session and API tokens, stored hashed | BLAKE3 over 256-bit random | `src/server/session.rs`, `src/repo/tokens.rs` | stays |
| pairing proof | BLAKE3 keyed MAC from the one-time code | `src/peer/pairing.rs` | stays: symmetric, so quantum-safe |
| passwords | Argon2id | `src/server/auth.rs` | stays |
| user signing key at rest | Argon2id + ChaCha20-Poly1305 (256-bit) | `src/identity/userkey.rs` | stays |
| snapshot signatures (node and user) | Ed25519 + ML-DSA-87, one row each | `src/identity/`, `src/identity/pq.rs` | hybrid: the ML-DSA row holds if Ed25519 falls |
| user keys at rest | both seeds sealed together (`v2`) | `src/identity/userkey.rs` | hybrid |
| node identity; peer-request, sign-in and attestation signatures | Ed25519 | `src/identity/` | **quantum-vulnerable**: hybrid in progress (phase 3d/4 of the decision record) |
| passkeys | ES256, EdDSA, RS256 (the authenticator's choice) | `webauthn-rs`, `src/server/webauthn.rs` | **quantum-vulnerable**, waits on browsers and platforms |
| outgoing HTTPS | rustls on aws-lc-rs, hybrid X25519MLKEM768 first | `src/net/http.rs` | post-quantum key exchange where the server supports it (see Transport) |
| incoming HTTPS | not Stemma's: the proxy in front | `hosting.md` | depends on the proxy (see Transport) |

## Transport

Every outgoing connection (peer pull and push, cross-node sign-in, client mode, the update check)
is built with `net::http::tls()`, which gives rustls the aws-lc-rs provider. Its first key-exchange
group is X25519MLKEM768: X25519 and ML-KEM-768 combined, so the session key is safe if either
holds. A server that does not offer it gets classical X25519. This is the defence against traffic
recorded now and decrypted later; the certificates that authenticate a server are still classical
and are the certificate authorities' to change.

Stemma does not terminate TLS itself. Incoming connections are as post-quantum as the proxy in
front: see `hosting.md`, "Post-quantum HTTPS".

## Signatures

Keys name their algorithm and nodes negotiate which signatures they exchange
(`encoding.md`, "Key and signature algorithms"), so a new algorithm can be added without
breaking older nodes.

Ed25519 signatures cannot be harvested now and forged later the way traffic can be decrypted
later, but snapshot signatures are meant to prove history for years. The plan is hybrid
Ed25519 + ML-DSA-87 signatures, valid only when both parts verify, with existing snapshots signed
again with ML-DSA while Ed25519 is still trustworthy. Snapshots are signed both ways now, and a
node adds the ML-DSA signature to its older versions at the next start; requests, sign-in and
attestations follow (see the decision record).

ML-DSA-87 comes from aws-lc-rs (FIPS-validated AWS-LC). A key is stored as its 32-byte seed; the
derivation from seed to key is pinned by a test whose value was checked against RustCrypto's
independent implementation, because a change there would silently replace every stored key.
