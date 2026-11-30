# Client mode forwards the API to a node and keeps some answers offline

## Context

Client mode serves the whole web app from this binary, but the app's data (projects, files, people,
settings) lives on a node. The browser must not hold the node's device token, and the page should
still show something when no node answers.

## Decision

- Every `/api/*` request except `/api/local/*` is forwarded to the first reachable signed-in node,
  with that node's device token added as a bearer header. The browser never sees the token, and
  node session cookies are dropped.
- Which node is tried first is the person's preference (`node-order.toml` in the config directory);
  the rest follow in sign-in order.
- Which node answers is remembered for `PROBE_TTL`. After that the known answer is still used and a
  fresh round runs in the background, so no request waits on a probe after the first.
- HTTP agents are built once and reused: a ureq agent pools connections (TLS included), and a new
  agent per request cost a full handshake, about half a second per call over a tailnet.
- Listings and small previews are kept on disk (`client::webcache` decides which). While a node
  answers it is still asked every time, so what it refuses stays refused; what it says is unchanged
  comes from disk. When no node answers, what was kept is served marked `x-stemma-offline` and
  everything else answers 503 with `"offline": true`. Changes are never answered from disk.

## Consequences

- Offline browsing works for what was seen before, and never fakes a write.
- A kept copy is only published when the whole body arrived and the browser stayed for all of it.

## Affected files

- `src/server/node_proxy.rs` (`Nodes`, `PROBE_TTL`, `PROBE_AGENT`, `forward`, `offline`, `call_node`)
