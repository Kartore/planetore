import { defineConfig } from 'cf/config';

export default defineConfig({
  worker: {
    name: 'planetore-docs',
    compatibilityDate: '2026-12-26',
    assets: {
      notFoundHandling: '404-page',
    },
  },
});
