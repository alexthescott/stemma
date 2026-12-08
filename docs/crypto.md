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
| exported node key | Argon2id from a passphrase, then AES-256-GCM | `src/identity/export.rs` | stays: symmetric, so quantum-safe at 256 bits (see "Exporting the node key") |
| snapshot signatures | Ed25519 + ML-DSA-87, one row each | `src/identity/`, `src/identity/pq.rs` | hybrid: the ML-DSA row holds if Ed25519 falls |
| node identity | id = blake3 of both public keys | `src/identity/mod.rs`, `src/repo/node_keys.rs` | names no algorithm (see "Node identity and binding") |
| peer requests, cross-node sign-in | Ed25519 + ML-DSA-87 | `src/identity/`, `src/server/peer/mod.rs` | hybrid: the ML-DSA signature is required once the other node's key is pinned |
| passkeys | ES256, EdDSA, RS256 (the authenticator's choice) | `webauthn-rs`, `src/server/webauthn.rs` | **quantum-vulnerable**, waits on platforms and `webauthn-rs` (see "Passkeys") |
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
front: see `hosting.md`, "Post-quantum HTTPS". To check an address, offer only the hybrid group:
`openssl s_client -connect <host>:443 -groups X25519MLKEM768` (OpenSSL 3.5 or later) must print
`Negotiated TLS1.3 group: X25519MLKEM768`; a handshake failure means classical only.

## Passkeys

A passkey's signature is made by the person's device (Secure Enclave, Windows Hello, a security
key) with what it offers: ES256, EdDSA or RSA, all broken by the same quantum attack as RSA.
Stemma cannot change that, and `webauthn-rs` 0.6 cannot verify an ML-DSA passkey either. What
narrows the risk until then:

- **The public key stays secret.** Forging a passkey needs its public key, and unlike a node key it
  is published nowhere: it lives in the database and travels once, at registration. The
  credential listing answers names, dates and the algorithm only
  (`webauthn_tests::register_list_and_delete_a_passkey` pins the fields), nothing logs a key,
  and backups are owner-only. Keep the store drive encrypted (`hosting.md`, "Own and encrypt the
  store drive").
- **Register over post-quantum TLS**, so the registration cannot be recorded now and its key read
  later: on the node's own computer (`localhost`), or through a proxy that passes the check above.
- **It is a live attack.** A forgery needs a quantum computer at the moment of signing in; nothing
  recorded today lets one sign in later.

Account settings show each passkey's algorithm. When `webauthn-rs` and the platforms support
ML-DSA (COSE algorithms -48, -49, -50), offer it first in registration, ask people to add a new
passkey, and retire the classical ones.

## Signatures

Keys name their algorithm and nodes negotiate which signatures they exchange
(`encoding.md`, "Key and signature algorithms"), so a new algorithm can be added without
breaking older nodes.

Ed25519 signatures cannot be harvested now and forged later the way traffic can be decrypted
later, but snapshot signatures are meant to prove history for years. The plan is hybrid
Ed25519 + ML-DSA-87 signatures, valid only when both parts verify, with existing snapshots signed
again with ML-DSA while Ed25519 is still trustworthy. Snapshots are signed both ways, and a node
adds the ML-DSA signature to its older versions at the next start.

ML-DSA-87 comes from aws-lc-rs (FIPS-validated AWS-LC). A key is stored as its 32-byte seed; the
derivation from seed to key is pinned by a test whose value was checked against RustCrypto's
independent implementation, because a change there would silently replace every stored key.

## Node identity and binding

A node has two keys, `node.key` (Ed25519) and `node.pq.key` (ML-DSA-87), and an **id**: blake3 of
`"stemma-node-id-v1\n<ed25519 hex>\n<mldsa87:hex>"`. `stemma node show` prints all three. Losing
`node.pq.key` gives the node a new ML-DSA key and a new id, which its peers will not accept;
backups copy both files. A store that has history refuses to start with either file missing rather
than make a new one (`repo::refuse_lost_identity`).

### Exporting the node key

`stemma node export-key --to FILE` writes both key files, locked with a passphrase, so they can be
kept off the drive; `stemma node import-key --from FILE` puts them back into a store that has none
(or already the same ones) and never replaces a different key. The nodes page's "back up this node's
key" makes the same file (`POST /api/nodes/key-export`), for an admin at a browser on the node's own
computer who confirmed with a passkey; the key leaves only locked, and the server logs who took it.
The file is text:

```
stemma node key export v1
argon2id m=65536 t=3 p=1
salt <16 bytes hex>
nonce <12 bytes hex>
<AES-256-GCM ciphertext and tag, hex>
```

The key is argon2id (64 MiB, 3 passes, 1 lane) of the passphrase (12 characters at least) and
salt; the first four lines, with their newlines, are the associated data, so changing a parameter
fails to open. Inside is `node.key <hex>\nnode.pq.key <hex>\n`: exactly what the two files hold.

**Binding.** A node's binding states its Ed25519 key, ML-DSA key and id, signed by both keys
(`"stemma-key-bind-v1\n<ed25519>\n<mldsa87>\n<id>"`). Nodes exchange bindings when they pair and
at every start (`POST /api/peer/bind`, answered with the other node's own binding). A node
accepts a binding when it verifies and its Ed25519 key is one it paired with, then in one
transaction:

- pins the ML-DSA key in `node_keys`, beside the Ed25519 key it paired with;
- renames the peer from its Ed25519 key to its id wherever it is recorded: `peers.pubkey`,
  mirror lines, accounts and access that came through it, claims, removals, user-key
  attestations. Labels and notes keep the node string they were written with, because it only
  breaks ties between two edits made at the same second.

A pinned ML-DSA key is never replaced by a later binding: a node whose keys really changed is
unpaired and paired again. That is what holds once Ed25519 can be forged, since a forger can
make a binding with a key of their own. So bindings are worth exchanging *before* that day; a
peer that stays offline past it pairs again with a code (the pairing proof is a keyed BLAKE3
MAC, which a quantum computer does not break).

**On the wire a node is still named by its Ed25519 key**: in a request's `x-stemma-node`, in
sign-in requests and assertions, in what a computer that syncs remembers. That is what older
nodes and clients know, and it says which key to check. Each node maps it to the peer's name
(`Repo::node_name`, `peer_by_signing_key`). A request may be addressed to a node's Ed25519 key or
its id.

**What is checked.** Everything from a peer must carry a good ML-DSA signature under its pinned
key as well as the Ed25519 one, so a forged Ed25519 signature alone gets nowhere. A paired node
that has not bound an ML-DSA key (one older than ML-DSA) is refused everything except
`POST /api/peer/bind`, whose body carries both signatures; that is how a fresh pairing gets its
key pinned. There is no setting to accept Ed25519 alone.

| what | Ed25519 signs | ML-DSA signs |
|---|---|---|
| request | `stemma-peer-v2` fields | the same fields as `stemma-peer-v3`, in `x-stemma-sig-pq` (base64, so the header fits an 8 KB line) |
| sign-in request and assertion | `stemma-signin-request-v1`, `stemma-signin-v1` | the same as `-v2`, in `sig_pq` |

`stemma peer list` shows each peer as `post-quantum` or `ed25519 only`; one that stays
`ed25519 only` needs updating before it can sync again.
