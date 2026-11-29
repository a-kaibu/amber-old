import { mkdir, readFile, writeFile } from 'node:fs/promises';

const sources = [
  {
    source: '../../SPEC.md',
    slug: 'specification',
    title: '言語仕様',
    description: 'Amberの型、式、状態、契約、検証規則。',
    links: {
      'compiler/SPEC.md': '../bootstrap/',
      'examples/linear/transaction.amber': '../../source/examples/linear/transaction/',
      'examples/billing/adapter.amber': '../../source/examples/billing/adapter/',
    },
  },
  {
    source: '../../compiler/SPEC.md',
    slug: 'bootstrap',
    title: 'ブートストラップ用の構文',
    description: 'セルフホストコンパイラを記述する構文とビルド手順。',
    links: {
      'compiler.amber': '../../source/compiler/compiler/',
      '../SPEC.md': '../specification/',
      '../standalone/seed/compiler.ir': 'https://github.com/a-kaibu/amber/blob/main/standalone/seed/compiler.ir',
      '../standalone/README.md': 'https://github.com/a-kaibu/amber/tree/main/standalone',
    },
  },
];

const output = new URL('../src/content/docs/reference/', import.meta.url);
await mkdir(output, { recursive: true });
for (const { source, slug, title, description, links } of sources) {
  const markdown = await readFile(new URL(source, import.meta.url), 'utf8');
  const body = markdown.replace(/^# [^\r\n]+\r?\n/, '').trimStart()
    .replace(/\]\(([^)]+)\)/g, (match, target) => links[target] ? `](${links[target]})` : match);
  const frontmatter = `---\ntitle: ${title}\ndescription: ${description}\n---\n\n`;
  await writeFile(new URL(`${slug}.md`, output), frontmatter + body);
}
