// @ts-check
import { readFileSync } from 'node:fs';
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

const navigation = JSON.parse(
  readFileSync(new URL('./src/generated/navigation.json', import.meta.url), 'utf8'),
);

export default defineConfig({
  site: process.env.SITE_URL ?? 'https://planetore-docs.workers.dev',
  integrations: [
    starlight({
      title: 'Planetore',
      description:
        'A vector tile generator written in Rust. Build PMTiles or MBTiles from OpenStreetMap and other geodata using a schema written in YAML.',
      logo: {
        src: './src/assets/logo.svg',
        alt: 'Planetore',
      },
      favicon: '/favicon.svg',
      locales: {
        root: { label: 'English', lang: 'en' },
        ja: { label: '日本語' },
      },
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/Kartore/planetore',
        },
      ],
      editLink: {
        baseUrl: 'https://github.com/Kartore/planetore/edit/main/docs/',
      },
      customCss: ['./src/styles/custom.css'],
      sidebar: [
        {
          label: 'Start here',
          translations: { ja: 'はじめに' },
          items: [
            { label: 'Overview', link: '/', translations: { ja: '概要' } },
            {
              label: 'Getting started',
              slug: 'getting-started',
              translations: { ja: 'はじめる' },
            },
            {
              label: 'Performance',
              slug: 'performance',
              translations: { ja: 'パフォーマンス' },
            },
          ],
        },
        {
          label: 'Guides',
          translations: { ja: 'ガイド' },
          items: [
            {
              label: 'Commands',
              slug: 'guides/commands',
              translations: { ja: 'コマンド' },
            },
            {
              label: 'Schema',
              slug: 'guides/schema',
              translations: { ja: 'スキーマ' },
            },
            {
              label: 'Expressions',
              slug: 'guides/expressions',
              translations: { ja: '式' },
            },
            {
              label: 'Plugins',
              slug: 'guides/plugins',
              translations: { ja: 'プラグイン' },
            },
            {
              label: 'Japanese text',
              slug: 'guides/japanese-text',
              translations: { ja: '日本語テキスト' },
            },
            {
              label: 'Examples',
              slug: 'guides/examples',
              translations: { ja: 'サンプル' },
            },
            {
              label: 'Development',
              slug: 'guides/development',
              translations: { ja: '開発' },
            },
          ],
        },
        {
          label: 'Reference',
          translations: { ja: 'リファレンス' },
          items: [
            {
              label: 'CLI',
              translations: { ja: 'CLI' },
              items: navigation.cli,
            },
            {
              label: 'Schema',
              translations: { ja: 'スキーマ' },
              items: navigation.schema,
            },
          ],
        },
        {
          label: 'Contributing',
          translations: { ja: 'コントリビュート' },
          items: [
            {
              label: 'Contributing to the docs',
              slug: 'contributing/docs',
              translations: { ja: 'ドキュメントへの貢献' },
            },
          ],
        },
      ],
    }),
  ],
});
