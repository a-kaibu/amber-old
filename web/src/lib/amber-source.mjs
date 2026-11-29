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

const verifiedBilling = 'examples/billing/ledger.amber';

export const sourceGroups = [
  { title: 'コンパイラ', files: await listAmber('compiler') },
  { title: '実行できるサンプル', files: [
    ...await listAmber('examples/bootstrap'),
    ...await listAmber('examples/verified'),
    verifiedBilling,
  ] },
  { title: '0.18の設計サンプル', files: [
    ...(await listAmber('examples/billing')).filter((file) => file !== verifiedBilling),
    ...await listAmber('examples/indexed'),
    ...await listAmber('examples/linear'),
  ] },
];

export function sourceSlug(path) {
  return path.slice(0, -'.amber'.length);
}

export function readSource(path) {
  return readFile(resolve(repository, path), 'utf8');
}
