# site/: the page at the bare domain

A static page for `sndbyte.link`, served by GitHub Pages and built separately from Stemma. It lists the
nodes in `nodes.json`, checks which ones are up, and links to them. It is the first thing people see
and the thing they still see when the Mac Mini is off.

- `nodes.json` lists the nodes: `name`, `url` (must be `https://`) and an optional `note`. Several
  nodes can be listed; each keeps its own address (see `docs/ideas.md`).
- A node counts as up when its public icon (`/icon-32.png`) loads. The page sends nothing anywhere
  and loads nothing from third parties.
- `.github/workflows/pages.yml` publishes this folder when it changes on `main`. Nothing here is
  part of the Stemma binary.

## One-time setup

1. GitHub repository > Settings > Pages > Source: **GitHub Actions**. (Pages from a private repository
   needs a paid plan; otherwise move `site/` to a small public repository of its own.)
2. Settings > Pages > Custom domain: `sndbyte.link`, then tick **Enforce HTTPS** once the
   certificate is issued. The workflow writes the `CNAME` file.
3. In Cloudflare DNS for `sndbyte.link`, add `A` records for the bare domain pointing at GitHub
   Pages (`185.199.108.153`, `185.199.109.153`, `185.199.110.153`, `185.199.111.153`), as
   **DNS only** (grey cloud) so GitHub can issue the certificate.
4. The node gets its own name (e.g. `node.sndbyte.link`) through the tunnel; see
   `docs/hosting.md` §2b.

## Security

The page and the node share a *site* (`sndbyte.link`), so browsers treat requests between them as
same-site. Stemma does not rely on that: its session cookie has no `Domain` (it stays with the node's
own name), and every change needs a CSRF token the page never has. A test pins this
(`a_sibling_page_on_the_bare_domain_gets_neither_the_cookie_nor_a_change`). Anyone who can push to
this repository controls the page, so keep it to the people who can change Stemma itself.

To preview locally: `python3 -m http.server -d site 8000`, then open `http://localhost:8000`.
