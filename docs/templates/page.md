---
title: {{title}}
description: {{description}}
---

<!--
  Page template for the Planetore documentation.

  Create a page from this template with:
    npm run new -- guides/my-page "My page" "One-sentence description"

  Pages live in src/content/docs/ and become routes by their file path:
    src/content/docs/guides/my-page.md -> /guides/my-page/

  Japanese translations use the same path under src/content/docs/ja/:
    src/content/docs/ja/guides/my-page.md -> /ja/guides/my-page/
  Use /ja/... links inside Japanese pages.

  Add hand-written pages to the sidebar in astro.config.mjs (with translations: { ja: '...' }).
  Reference pages under reference/cli/ and reference/schema/ are generated in English by
  `npm run generate`; edit their Japanese counterparts under ja/reference/ directly and run
  `npm run i18n:update` when you update a translation.
-->

## Overview

Explain what this page is about and who it is for.

## Example

```yaml
name: example
minzoom: 0
maxzoom: 14
sources:
  osm:
    type: osm
    path: data/hokkaido-latest.osm.pbf
layers: []
```

## Related

- [Getting started](/getting-started/)
- [Schema guide](/guides/schema/)
