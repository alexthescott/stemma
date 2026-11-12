// Lists the nodes in nodes.json and shows which are up. A node is up when its small public icon
// loads: a node that is down behind Cloudflare answers with an HTML error page instead, which an
// <img> refuses, and a node that is off does not answer at all. Nothing else is fetched from it,
// and nothing is sent anywhere.
'use strict';

const TIMEOUT_MS = 8000;

function el(tag, attrs, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  for (const c of children) e.append(c);
  return e;
}

function probe(base) {
  return new Promise((resolve) => {
    const img = new Image();
    const done = (up) => { clearTimeout(timer); img.onload = img.onerror = null; resolve(up); };
    const timer = setTimeout(() => done(false), TIMEOUT_MS);
    img.onload = () => done(img.naturalWidth > 0);
    img.onerror = () => done(false);
    img.referrerPolicy = 'no-referrer';
    img.src = `${base}/icon-32.png?up=${Date.now()}`;
  });
}

function row(node) {
  const state = el('span', { class: 'state checking' }, 'checking');
  const link = el('a', { class: 'button', href: node.url, 'aria-disabled': 'true' }, '[ open ]');
  const who = el('span', { class: 'who' }, node.name, el('small', {}, node.note ? `${node.note} · ${node.url}` : node.url));
  probe(node.url).then((up) => {
    state.className = `state ${up ? 'up' : 'down'}`;
    state.textContent = up ? 'up' : 'down';
    link.setAttribute('aria-disabled', up ? 'false' : 'true');
    link.textContent = up ? '[ open ]' : '[ unreachable ]';
  });
  return el('li', {}, state, who, link);
}

async function main() {
  const list = document.getElementById('nodes');
  try {
    const res = await fetch('nodes.json', { cache: 'no-store' });
    const nodes = (await res.json()).filter((n) => typeof n.url === 'string' && n.url.startsWith('https://'));
    list.replaceChildren(...nodes.map(row));
    if (!nodes.length) list.replaceChildren(el('li', {}, 'no nodes listed yet'));
  } catch {
    list.replaceChildren(el('li', {}, 'could not read the list of nodes'));
  }
}

main();
