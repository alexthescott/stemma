// Minimal, safe Markdown -> DOM. Builds elements directly (no HTML parsing), and
// only http(s)/mailto links are made clickable.
import { h } from './dom.js';
import type { Kid } from './dom.js';

function safeHref(url: string) {
  return /^(https?:|mailto:)/i.test(url) ? url : null;
}

function inline(text: string) {
  const out: Kid[] = [];
  const re = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\*[^*\s][^*]*\*)|(\[[^\]]+\]\([^)\s]+\))/g;
  let last = 0, m: RegExpExecArray | null;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const t = m[0];
    if (m[1]) out.push(h('code', null, t.slice(1, -1)));
    else if (m[2]) out.push(h('strong', null, t.slice(2, -2)));
    else if (m[3]) out.push(h('em', null, t.slice(1, -1)));
    else {
      const [, label, url] = /\[([^\]]+)\]\(([^)\s]+)\)/.exec(t)!;
      const href = safeHref(url);
      out.push(href ? h('a', { href, target: '_blank', rel: 'noopener noreferrer' }, label) : label);
    }
    last = m.index + t.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

export function renderMarkdown(src: string) {
  const root = h('div', { class: 'markdown' });
  const lines = src.replace(/\r\n?/g, '\n').split('\n');
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (/^```/.test(line)) {
      const code: string[] = [];
      i++;
      while (i < lines.length && !/^```/.test(lines[i])) code.push(lines[i++]);
      i++;
      root.append(h('pre', null, h('code', null, code.join('\n'))));
    } else if (/^#{1,6}\s/.test(line)) {
      const level = line.match(/^#+/)![0].length;
      root.append(h(`h${level}` as 'h1', null, inline(line.replace(/^#+\s*/, ''))));
      i++;
    } else if (/^\s*([-*])\s+/.test(line) || /^\s*\d+\.\s+/.test(line)) {
      const ordered = /^\s*\d+\./.test(line);
      const items: HTMLElement[] = [];
      while (i < lines.length && (/^\s*([-*])\s+/.test(lines[i]) || /^\s*\d+\.\s+/.test(lines[i]))) {
        items.push(h('li', null, inline(lines[i].replace(/^\s*([-*]|\d+\.)\s+/, ''))));
        i++;
      }
      root.append(h(ordered ? 'ol' : 'ul', null, items));
    } else if (/^>\s?/.test(line)) {
      const quote: string[] = [];
      while (i < lines.length && /^>\s?/.test(lines[i])) quote.push(lines[i++].replace(/^>\s?/, ''));
      root.append(h('blockquote', null, inline(quote.join(' '))));
    } else if (/^(---|\*\*\*)\s*$/.test(line)) {
      root.append(h('hr'));
      i++;
    } else if (line.trim() === '') {
      i++;
    } else {
      const para: string[] = [];
      while (i < lines.length && lines[i].trim() !== '' && !/^(#{1,6}\s|```|>\s?|\s*[-*]\s+|\s*\d+\.\s+)/.test(lines[i])) para.push(lines[i++]);
      root.append(h('p', null, inline(para.join(' '))));
    }
  }
  return root;
}
