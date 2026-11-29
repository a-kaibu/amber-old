import { readdir, readFile } from 'node:fs/promises';
import { resolve } from 'node:path';

const repository = resolve(process.cwd(), '..');

async function listAmber(directory) {
  const entries = await readdir(resolve(repository, directory), { withFileTypes: true });
  const paths = await Promise.all(entries.map((entry) => {
    const path = `${directory}/${entry.name}`;
    if (entry.isDirectory()) return listAmber(path);
    return entry.isFile() && entry.name.endsWith('.amber') ? [path] : [];
  }));
  return paths.flat().sort();
}

const verifiedBilling = [
  'examples/billing/ledger.amber',
  'examples/billing/concurrency.amber',
  'examples/billing/concurrency_sim_test.amber',
  'examples/billing/replication.amber',
  'examples/billing/replication_sim_test.amber',
];

export const sourceGroups = [
  { title: 'コンパイラ', files: await listAmber('compiler') },
  { title: '実行できるサンプル', files: [
    ...await listAmber('examples/bootstrap'),
    ...await listAmber('examples/verified'),
    ...verifiedBilling,
  ] },
  { title: '0.18の設計サンプル', files: [
    ...(await listAmber('examples/billing')).filter((file) => !verifiedBilling.includes(file)),
    ...await listAmber('examples/indexed'),
    ...await listAmber('examples/linear'),
  ] },
];

export function sourceSlug(path) {
  return path.slice(0, -'.amber'.length);
}

export function sourceHref(base, path) {
  const slug = sourceSlug(path).split('/').map(encodeURIComponent).join('/');
  return `${base}/source/${slug}/`;
}

export const sourceFiles = sourceGroups.flatMap(({ files }) => files).sort();

function buildTree(files) {
  const root = new Map();
  for (const file of files) {
    const parts = file.split('/');
    let siblings = root;
    for (const [index, name] of parts.entries()) {
      const path = parts.slice(0, index + 1).join('/');
      if (path === file) {
        siblings.set(name, { name, path });
      } else {
        if (!siblings.has(name)) siblings.set(name, { name, path, children: new Map() });
        siblings = siblings.get(name).children;
      }
    }
  }
  const toArray = (nodes) => Array.from(nodes.values(), (node) => node.children
    ? { ...node, children: toArray(node.children) }
    : node);
  return toArray(root);
}

export const sourceTree = buildTree(sourceFiles);

export function readSource(path) {
  return readFile(resolve(repository, path), 'utf8');
}

export function sourceSymbols(code) {
  const declaration = /^(?:private\s+)?(?:linear\s+)?(fn|type|enum|struct|test|property|fuzz|simulation|benchmark|protocol)\s+([A-Za-z_]\w*)\b/;
  const external = /^(?:private\s+)?extern\s+go\s+(?:checked|trusted)\s+"(?:[^"\\]|\\.)*"\s+[\w.]+\s+(fn)\s+([A-Za-z_]\w*)\b/;
  return code.split(/\r\n?|\n/).flatMap((line, index) => {
    const match = declaration.exec(line.trimStart()) ?? external.exec(line.trimStart());
    return match ? [{ kind: match[1], name: match[2], line: index + 1 }] : [];
  });
}
