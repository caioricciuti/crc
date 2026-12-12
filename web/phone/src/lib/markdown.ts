// The marks an agent writes with, as far as the page needs them: fenced
// code, headings, lists, tables left as they are, and inside a line `code`,
// **bold** and links. Parsed into a small tree that a component renders
// node by node, so nothing an agent wrote is ever taken for markup.

export type Span =
  | { kind: 'text'; text: string }
  | { kind: 'code'; text: string }
  | { kind: 'bold'; text: string }
  | { kind: 'link'; text: string; href: string };

export type Block =
  | { kind: 'para'; spans: Span[] }
  | { kind: 'head'; spans: Span[] }
  | { kind: 'item'; mark: string; indent: number; spans: Span[] }
  | { kind: 'pre'; text: string };

const MARKS = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\[([^\]\n]+)\]\((https?:\/\/[^)\s]+)\))/g;

export function inline(text: string): Span[] {
  const spans: Span[] = [];
  let at = 0;
  for (const found of text.matchAll(MARKS)) {
    const index = found.index ?? 0;
    if (index > at) spans.push({ kind: 'text', text: text.slice(at, index) });
    if (found[1]) spans.push({ kind: 'code', text: found[1].slice(1, -1) });
    else if (found[2]) spans.push({ kind: 'bold', text: found[2].slice(2, -2) });
    else spans.push({ kind: 'link', text: found[4], href: found[5] });
    at = index + found[0].length;
  }
  if (at < text.length) spans.push({ kind: 'text', text: text.slice(at) });
  return spans;
}

export function blocks(text: string): Block[] {
  const out: Block[] = [];
  const lines = text.split('\n');
  let para: string[] = [];
  const flush = () => {
    if (!para.length) return;
    out.push({ kind: 'para', spans: inline(para.join('\n')) });
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = /^\s*```/.test(line);
    const table = /^\s*\|/.test(line);
    if (fence || table) {
      flush();
      const kept: string[] = [];
      if (fence) {
        for (i++; i < lines.length && !/^\s*```/.test(lines[i]); i++) kept.push(lines[i]);
      } else {
        for (; i < lines.length && /^\s*\|/.test(lines[i]); i++) kept.push(lines[i]);
        i--;
      }
      out.push({ kind: 'pre', text: kept.join('\n') });
      continue;
    }
    const head = line.match(/^#{1,6}\s+(.*)$/);
    const item = line.match(/^(\s*)([-*]|\d+[.)])\s+(.*)$/);
    if (head) {
      flush();
      out.push({ kind: 'head', spans: inline(head[1]) });
    } else if (item) {
      flush();
      out.push({
        kind: 'item',
        mark: /\d/.test(item[2]) ? item[2] : '•',
        indent: Math.min(item[1].length, 8),
        spans: inline(item[3]),
      });
    } else if (!line.trim()) {
      flush();
    } else {
      para.push(line);
    }
  }
  flush();
  return out;
}
