# Moving to post-quantum (lattice) cryptography

Status: accepted and built (phases 1–4). How it works now: `docs/crypto.md`.

## Context

NSA's advisory of December 2026 tells owners to move to post-quantum cryptography now, citing
quantum computing and new, undisclosed attacks on "some cryptographic systems currently in use".
It asks for an inventory, a risk assessment, and cryptographic agility. CNSA 2.0 names ML-KEM-1024
and ML-DSA-87, both lattice-based. Stemma is not a National Security System, but it holds people's
unreleased work for years, and its peers trust each other through Ed25519 keys.

Shor's algorithm breaks RSA and elliptic curves alike, so the plan assumes all classical
public-key cryptography falls. The inventory is `docs/crypto.md`.

## Decision

1. **Transport first.** Outgoing TLS uses rustls on aws-lc-rs, which offers hybrid
   X25519MLKEM768 first (`net::http::tls()`); ring, which has no ML-KEM, is gone. Incoming TLS is
   the proxy's: the hosting docs name which proxies are post-quantum.
2. **Library: aws-lc-rs**, for ML-DSA too. It is already in the tree for TLS and AWS-LC's ML-DSA is
   FIPS-validated; since 1.19 its ML-DSA API is stable (`aws_lc_rs::signature`), so it is used
   directly, on by default, from `src/identity/pq.rs`. Rejected: RustCrypto `ml-dsa` 0.1 and
   `fips204` 0.5 (pre-1.0, unaudited); `ml-dsa` serves only to cross-check the seed derivation.
3. **ML-DSA-87**, CNSA 2.0's level, for every signature. A signature is ~4.6 KB (~6.2 KB in base64
   in a request header); within Cloudflare, Caddy and hyper header limits, pinned by a test.
   Keys and signatures stay hex like everything else in the store (~9.3 KB for a signature).
4. **Hybrid, indefinitely.** Each signature is Ed25519 + ML-DSA-87 and is valid only when both
   verify, so a flaw in the new lattice code does not weaken anything.
5. **Agility in the formats** (`docs/encoding.md`, "Key and signature algorithms"). A key names its
   algorithm (`mldsa87:<hex>`; bare hex is Ed25519 and its only spelling), so `snapshot_sigs`
   needs no algorithm column: the signer says it. Nodes tell each other which algorithms they
   accept and send only those, and a signature in an algorithm a build does not know is skipped
   rather than failing the sync. Without this, a node from before phase 3 would refuse every
   pull and push from an upgraded one. Every signed message gets a new versioned prefix when its
   format changes. The table of a node's pinned keys arrives with the node id in phase 4, where
   it is first used.
6. **Rollout.** Peers pin each other's ML-DSA keys through a statement signed by both keys while
   Ed25519 is still trustworthy; new pairings bind both keys right after the code exchange.
   Nothing from a peer is accepted on Ed25519 alone: a peer without a pinned ML-DSA key may only
   send its binding. (First built with a `require_pq` setting, off by default; removed the same
   day, 2026-12-04, once both of the owner's nodes had bound, since every node is the owner's.) Existing snapshots are signed again
   with ML-DSA in the background each time the server starts, only where their Ed25519 signature still verifies
   (`Repo::sign_older_snapshots_with_pq`, additive only).

7. **A new, algorithm-free node id** (`docs/crypto.md`, "Node identity and binding"), 64 hex
   digits like today's keys, so a later key change never renames a node. Each peer learns it from
   the binding in 6 and renames, in one transaction, every place the old key named the node
   (pairings, mirror lines, accounts from other nodes, project access, claims, removals,
   attestations). Rejected: keeping the Ed25519 key as the stored name (ties the name to one
   algorithm forever); pairing everything again (people visiting from other nodes lose their
   access).
8. **On the wire a node keeps naming itself by its Ed25519 key.** Older nodes, sign-in links
   and computers that sync all know a node by it, and it says which key to check; each node maps
   it to the stored name. The id lives in storage and in bindings.

Storage: an ML-DSA row in `snapshot_sigs` is ~14.5 KB (5.2 KB key + 9.3 KB signature, hex), so
1,000 versions add ~15 MB to the database. The full key is the signer, like Ed25519's, so a row
verifies on its own.

User keys were never wired into anything before ML-DSA, so their sealed form went straight to
`v2` (both seeds) with no `v1` keys to carry, and this node's attestations of them are hybrid.
Checking another node's attestation against its pinned ML-DSA key is part of wiring user keys
into the peer protocol, which has not happened yet (`docs/sync-model.md`).

The ML-DSA request signature travels base64 in its header (~6.2 KB), not hex (~9.3 KB), so the
line fits nginx's default 8 KB header buffer. Everything stored stays hex.

Push sends every signature in its finish request, now capped at 128 MB (was 32 MB); past ~8,800
new versions in one push it is too large (`docs/known-bugs.md`).

## Consequences

- aws-lc-sys compiles C; Windows builds use its prebuilt NASM.
- A peer that stays offline past the point Ed25519 can be forged must pair again with a code.
- Passkeys stay classical until browsers and platforms offer ML-DSA in WebAuthn.
- BLAKE3, Argon2id and ChaCha20-Poly1305 are unchanged.

## Affected files

- `src/identity/pq.rs`, `src/identity/mod.rs` (`Alg`, node id, `Binding`, hybrid requests),
  `src/identity/signin.rs`, `src/identity/userkey.rs` (removed 2026-12-05, unwired)
- `src/repo/node_keys.rs` (pinning, binding, renaming), `src/repo/sigs.rs` (hybrid snapshot
  signatures, backfill), `src/db/mod.rs` (v27)
- `src/server/peer/mod.rs` (`require_peer`, `/api/peer/bind`), `src/server/mod.rs` (start-up
  backfill and binding), `src/peer/bind.rs`

- `Cargo.toml`: ureq without ring, rustls on aws-lc-rs
- `src/net/http.rs`: `tls()`, used by every ureq agent (also `net/update.rs`,
  `server/node_proxy.rs`, `tray/shell.rs`)
- `tests/it/hygiene.rs`: crypto inventory and the every-agent check
