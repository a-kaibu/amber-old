import assert from 'node:assert/strict';
import { access, readFile, readdir } from 'node:fs/promises';
import { resolve } from 'node:path';
import { sourceGroups, sourceSlug } from '../src/lib/amber-source.mjs';

const base = '/amber/';
const origin = 'https://a-kaibu.github.io';
const output = 'dist';

function htmlPath(path) {
  if (path === '404/') return resolve(output, '404.html');
  return resolve(output, path.endsWith('/') ? path + 'index.html' : path);
}

async function listHTML(directory) {
  const entries = await readdir(directory, { withFileTypes: true });
  const paths = await Promise.all(entries.map((entry) => {
    const path = directory + '/' + entry.name;
    if (entry.isDirectory()) return listHTML(path);
    return entry.name.endsWith('.html') ? [path] : [];
  }));
  return paths.flat();
}

for (const file of await listHTML(output)) {
  const html = await readFile(file, 'utf8');
  const route = file.slice(output.length + 1).replace(/index\.html$/, '');
  for (const [, link] of html.matchAll(/\b(?:href|src)="([^"]+)"/g)) {
    if (link.startsWith('#')) continue;
    const target = new URL(link, origin + base + route);
    if (target.origin !== origin) continue;
    assert(target.pathname.startsWith(base), `${file}: ${link} is outside ${base}`);
    await access(htmlPath(decodeURIComponent(target.pathname.slice(base.length))))
      .catch(() => assert.fail(`${file}: ${link} is missing from the build`));
  }
}

const pagesWithAmber = [
  'start/',
  'verification/',
  ...sourceGroups.flatMap(({ files }) => files.map((file) => `source/${sourceSlug(file)}/`)),
];
for (const path of pagesWithAmber) {
  const html = await readFile(htmlPath(path), 'utf8');
  const block = html.match(/<pre\b[^>]*data-language="amber"[^>]*>[\s\S]*?<\/pre>/)?.[0];
  assert(block, `${path}: no Amber code block`);
  assert(new Set(block.match(/--0:#[\da-f]{6}/gi)).size > 1, `${path}: Amber syntax was not highlighted`);
  if (path.startsWith('source/')) {
    assert(/class="ln"[^>]*href="#L1"[^>]*>1</.test(block), `${path}: missing line number link`);
    assert(html.includes('aria-label="ファイルツリー"'), `${path}: missing file tree`);
    assert(html.includes('https://github.dev/a-kaibu/amber/blob/main/'), `${path}: missing VS Code for the Web link`);
    const rows = Array.from(block.matchAll(/id="L(\d+)"/g), ([, line]) => Number(line));
    assert(rows.length > 0 && rows.every((line, index) => line === index + 1), `${path}: invalid line anchors`);
    for (const [, line] of html.matchAll(/href="#L(\d+)"/g)) {
      assert(rows.includes(Number(line)), `${path}: line link #L${line} has no target`);
    }
  }
}

for (const [path, symbol] of [
  ['compiler/verify/enum_layout', 'VariantSpec'],
  ['examples/billing/adapter', 'count_flags'],
  ['examples/indexed/series', 'nth'],
  ['examples/linear/transaction', 'Payment'],
]) {
  const html = await readFile(htmlPath(`source/${path}/`), 'utf8');
  assert(html.includes(`class="source-symbol-name">${symbol}</span>`), `${path}: missing outline entry ${symbol}`);
}
const legacySource = await readFile(htmlPath('source/compiler/core/enum_layout/'), 'utf8');
assert(legacySource.includes('href="/amber/source/compiler/verify/enum_layout/"'), 'legacy source link has no destination');
console.log(`Verified deployment links and Amber syntax highlighting on ${pagesWithAmber.length} pages.`);
