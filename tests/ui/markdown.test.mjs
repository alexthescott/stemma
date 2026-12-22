import test from 'node:test';
import assert from 'node:assert/strict';

// Just enough of a document to see what the renderer builds.
class El {
  constructor(tag) { this.tag = tag; this.nodeType = 1; this.kids = []; this.attrs = {}; }
  append(...k) { this.kids.push(...k); }
  setAttribute(k, v) { this.attrs[k] = v; }
  set className(v) { this.attrs.class = v; }
  get text() { return this.kids.map((k) => k.text).join(''); }
  find(tag) { return this.kids.flatMap((k) => (k.tag === tag ? [k] : []).concat(k.find?.(tag) ?? [])); }
}
globalThis.document = { createElement: (t) => new El(t), createTextNode: (text) => ({ nodeType: 3, text }) };
const { renderMarkdown } = await import('../../src/web/assets/markdown.js');

test('markup in the text stays text', () => {
  const out = renderMarkdown('<img src=x onerror=alert(1)> <script>x</script>');
  assert.deepEqual([out.find('img').length, out.find('script').length], [0, 0]);
  assert.match(out.text, /<img src=x/);
});

test('only web and mail links can be followed', () => {
  const href = (md) => renderMarkdown(md).find('a').map((a) => a.attrs.href);
  assert.deepEqual(href('[a](https://a.test) [b](mailto:b@b.test)'), ['https://a.test', 'mailto:b@b.test']);
  for (const url of ['javascript:alert(1)', 'data:text/html,x', '//evil.test', 'JaVaScRiPt:x', '/api/logout']) {
    assert.deepEqual(href(`[x](${url})`), [], url);
  }
});

test('every line ends up somewhere, whatever it starts with', () => {
  const md = '# title\n\n- one\n- two\n\n1. first\n\n> said\n\n---\n```\ncode *here*\n```\n';
  const out = renderMarkdown(md);
  assert.deepEqual(['h1', 'ul', 'ol', 'blockquote', 'hr', 'pre'].map((t) => out.find(t).length), [1, 1, 1, 1, 1, 1]);
  assert.equal(out.find('pre')[0].text, 'code *here*');
  for (const odd of ['#', '#no space', '-', '>', '```', '* ', '1.']) renderMarkdown(odd); // must end
});
