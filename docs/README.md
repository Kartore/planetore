# Planetore documentation

The documentation site is built with [Astro Starlight](https://starlight.astro.build/) and deployed to Cloudflare Workers as a static-assets site.

## Develop

```bash
npm install
npm run generate   # regenerate CLI and schema reference pages
npm run dev        # http://localhost:4321
```

Requirements: Node.js 22.23.4 or later (24 recommended). `npm run generate` also needs the Rust toolchain to build `planetore` if no binary exists in `../target/{release,debug}/planetore` (or set `PLANETORE_BIN`).

```bash
npm run build      # static site in dist/
npm run preview    # preview the production build
npm run check      # Astro / TypeScript check + translation drift check
npm run check:i18n # translation drift check only
npm run i18n:update # record updated English pages as translated
npm run new -- guides/my-page "My page" "One-sentence description"
```

## What is generated

| Path | Source |
|---|---|
| `src/content/docs/reference/cli/` | `planetore --help` and each subcommand's help (`scripts/generate-cli.mjs`) |
| `src/content/docs/reference/schema/` | `planetore json-schema` (`scripts/generate-schema.mjs`) |
| `src/generated/navigation.json` | Sidebar entries for both reference sections |

Only the English reference pages are generated. Their Japanese counterparts under `src/content/docs/ja/reference/cli/` and `src/content/docs/ja/reference/schema/` are ordinary Markdown files: edit them directly, and `npm run generate` leaves them untouched.

The generated files are committed so the site can be built without Rust (for example in Cloudflare Workers Builds). After changing the CLI or schema, run `npm run generate` and commit the result. Do not edit the English generated pages by hand. Also refresh `../planetore.schema.json` with `planetore json-schema -o planetore.schema.json` when schema structs or their doc comments change. `npm run check:i18n` reports which Japanese reference pages need updating; after editing them, run `npm run i18n:update` to record the new English source hashes.

Hand-written pages live in `src/content/docs/`. Use `templates/page.md` (or `npm run new`) as the page template and add hand-written pages to the sidebar in `astro.config.mjs`. See `src/content/docs/contributing/docs.md` for details.

## Languages

The site is bilingual: English is the root locale (`/`) and Japanese is served under `/ja/`. Starlight is configured with `locales: { root: { label: 'English', lang: 'en' }, ja: { label: '日本語' } }` in `astro.config.mjs`.

- English pages: `src/content/docs/<path>.md`
- Japanese pages: `src/content/docs/ja/<path>.md` (same path)
- Sidebar labels have Japanese `translations` in `astro.config.mjs` and in the generated navigation.
- Hand-written guides and the generated CLI / schema reference pages are all translated. Any page without a Japanese translation still falls back to the English page automatically.
- Japanese pages are ordinary Markdown files under `src/content/docs/ja/`, including `ja/reference/`. Edit them directly.
- `translations.lock.json` records the SHA-256 of every English page (hand-written and generated reference pages) when its Japanese translation was last updated. `npm run check:i18n` (also part of `npm run check` and CI) fails when an English page changed or a Japanese translation is missing; after updating a Japanese page, run `npm run i18n:update` to record the new source hash.

## AI / Markdown output

`npm run build` also runs `scripts/generate-markdown.mjs` after Astro builds the HTML. It writes into `dist/`:

- `/<page>.md` for every page (`/getting-started.md`, `/reference/cli/build.md`, `/ja/guides/schema.md`, ...). Frontmatter becomes an H1 and blockquote description, internal page links point to `.md`, MDX landing-page components become plain Markdown, and images point to `/images/`.
- `/llms.txt` — index of the English documentation with Markdown links, following the [llms.txt](https://llmstxt.org/) layout.
- `/llms-full.txt` — all English documentation concatenated in one Markdown file.
- `/ja/llms.txt` and `/ja/llms-full.txt` — the same for Japanese.

Links in `llms.txt` use `SITE_URL` (default `https://planetore-docs.workers.dev`), so set `SITE_URL` when building for a custom domain. The files are static, so `cf deploy ./dist` uploads them without any Worker code.

## Deploy to Cloudflare Workers

`cloudflare.config.ts` configures the `planetore-docs` Worker and `cf deploy ./dist` uploads the built static site as an assets-only Worker.

```bash
npm run build
npx cf auth login   # once
npm run deploy      # cf deploy ./dist
```

Automatic deploys use `.github/workflows/docs.yml` and the Cloudflare CLI (`cf`). Add these secrets to the GitHub repository:

- `CLOUDFLARE_API_TOKEN` — API token with **Workers Scripts: Edit**
- `CLOUDFLARE_ACCOUNT_ID` — Cloudflare account ID

Pushes to `main` that touch the docs, the CLI, the schema or the workflow regenerate the references, build the site, validate with `cf deploy ./dist --dry-run` and deploy. Pull requests only build and validate. Set `SITE_URL` (or edit the default in `astro.config.mjs`) when using a custom domain, and change `name` in `cloudflare.config.ts` if needed.

For Cloudflare Workers Builds, set the root directory to `docs`, build command `npm run build`, deploy command `npx cf deploy ./dist`. Do not enable both Workers Builds and the GitHub Actions deploy for the same branch.
