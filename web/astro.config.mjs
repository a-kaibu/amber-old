import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { readFileSync } from 'node:fs';

const loadGrammar = (name) => JSON.parse(readFileSync(new URL(`./syntax/${name}.tmLanguage.json`, import.meta.url), 'utf8'));

export default defineConfig({
  site: 'https://a-kaibu.github.io',
  base: '/amber',
  trailingSlash: 'always',
  integrations: [
    starlight({
      title: 'Amber',
      disable404Route: true,
      description: '検証を中心に据えたプログラミング言語 Amber の日本語ドキュメント。',
      locales: { root: { label: '日本語', lang: 'ja' } },
      social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/a-kaibu/amber' }],
      sidebar: [
        { label: 'ガイド', items: [{ slug: 'start' }, { slug: 'verification' }] },
        { label: 'リファレンス', items: [{ slug: 'reference/specification' }, { slug: 'reference/bootstrap' }] },
        { label: 'ソースを読む', link: '/source/' },
      ],
      customCss: ['./src/styles/amber.css'],
      expressiveCode: {
        shiki: { langs: [loadGrammar('amber'), loadGrammar('ebnf')] },
        styleOverrides: { borderRadius: '0.65rem' },
      },
    }),
  ],
});
