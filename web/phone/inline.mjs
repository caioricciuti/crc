// Makes the one file crc serves: the built page with its script and its
// style sheet written into it. The page is served under a policy that
// loads nothing from anywhere, so nothing may be left as a reference.

import { readFileSync, writeFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const dist = new URL('./dist/', import.meta.url).pathname;
const out = new URL('../../src/phone/page.html', import.meta.url).pathname;

let html = readFileSync(join(dist, 'index.html'), 'utf8');
const assets = readdirSync(join(dist, 'assets'));
const text = (name) => readFileSync(join(dist, 'assets', name), 'utf8');

// A closing tag inside a script would end it early.
const safe = (code) => code.replaceAll('</script', '<\\/script');

for (const name of assets) {
  if (name.endsWith('.js')) {
    const tag = new RegExp(`<script[^>]*src="[^"]*${name}"[^>]*></script>`);
    if (!tag.test(html)) throw new Error(`no script tag for ${name}`);
    html = html.replace(tag, '');
    html = html.replace('</body>', () => `<script type="module">${safe(text(name))}</script>\n</body>`);
  } else if (name.endsWith('.css')) {
    const tag = new RegExp(`<link[^>]*href="[^"]*${name}"[^>]*>`);
    if (!tag.test(html)) throw new Error(`no link tag for ${name}`);
    html = html.replace(tag, () => `<style>${text(name)}</style>`);
  } else {
    throw new Error(`an asset the page cannot carry: ${name}`);
  }
}

// What is left must point nowhere.
const left = html.match(/<(?:script|link|img|iframe)[^>]*(?:src|href)=/);
if (left) throw new Error(`still refers outside: ${left[0]}`);
if (/url\(\s*['"]?(?!data:)/.test(html)) throw new Error('a style refers to a file');

writeFileSync(out, html.endsWith('\n') ? html : html + '\n');
console.log(`${out}: ${(html.length / 1024).toFixed(1)} KiB`);
