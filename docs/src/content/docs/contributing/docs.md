---
title: Contributing to the docs
description: Edit documentation pages, regenerate the CLI and schema references, and deploy the site to Cloudflare Workers.
---

The documentation is a Starlight site in `docs/`. The site source is in `docs/src/`, generated reference pages are committed, and a GitHub Actions workflow deploys the built site to Cloudflare Workers.

## Preview locally

```bash
cd docs
npm install
npm run generate   # refresh the generated CLI and schema reference
npm run dev        # http://localhost:4321
```

`npm run generate` needs the `planetore` binary (it uses `PLANETORE_BIN`, the newest of `target/release/planetore` / `target/debug/planetore`, or runs `cargo build -p planetore-cli` if neither exists).

Build the production site with:

```bash
npm run build
npm run preview
```

## Project layout

```text
docs/
  astro.config.mjs          Starlight configuration, locales and sidebar
  cloudflare.config.ts      Cloudflare Workers project config for cf
  src/
    content/docs/           English pages (Markdown / MDX)
    content/docs/ja/        Japanese pages (same paths as English)
    generated/navigation.json   generated sidebar entries
    styles/custom.css       theme colors and small style tweaks
    assets/logo.svg         site logo
  public/                   static files (favicon, ...)
  scripts/
    generate.mjs            runs both generators and writes navigation.json
    generate-cli.mjs        English CLI reference from `planetore --help`
    generate-schema.mjs     English schema reference from `planetore json-schema`
    generate-markdown.mjs   writes .md pages and llms.txt / llms-full.txt into dist/
    check-translations.mjs  detects drift between English and Japanese pages
    new-page.mjs            creates a page from templates/page.md
  templates/page.md         page template (frontmatter + section skeleton)
  translations.lock.json    English source hashes of the Japanese translations
  images/                   screenshots shared with the repository README
```

## Write a page

Hand-written pages live in `src/content/docs/`. The file path becomes the route: `src/content/docs/guides/joins.md` is served at `/guides/joins/`.

Create a new page from the template:

```bash
cd docs
npm run new -- guides/joins "Joins" "Look up attributes from external tables."
```

Then add it to the `sidebar` in `docs/astro.config.mjs` (with `translations: { ja: '...' }`). Pages use Starlight frontmatter (`title`, `description`, optional `sidebar` settings) and standard Markdown plus Starlight components and directives. See [Starlight's authoring guide](https://starlight.astro.build/guides/authoring-content/).

The page template is `docs/templates/page.md`. Edit it if every new page should start with different sections.

## Japanese translations

The site uses Starlight's built-in i18n with English as the root locale (`/`) and Japanese under `/ja/`.

- Put a Japanese page at the same path under `src/content/docs/ja/`, for example `src/content/docs/ja/guides/joins.md` for `/ja/guides/joins/`.
- Use `/ja/...` for links inside Japanese pages, and adjust relative image paths for the extra `ja/` directory.
- Add Japanese labels to sidebar items with `translations: { ja: '...' }` in `astro.config.mjs`. Generated reference sidebar entries already include Japanese labels.
- Pages without a Japanese translation automatically fall back to the English page. All current hand-written pages and generated reference pages have Japanese versions.
- Japanese reference pages under `src/content/docs/ja/reference/` are ordinary Markdown files and are edited directly, like every other Japanese page. Only the English reference pages are generated.

The language switcher appears in the header automatically once a page has a translation.

### Detecting translation drift

`docs/translations.lock.json` records the SHA-256 of each English page when its Japanese translation was last updated. The check compares the current English pages with the lockfile:

```bash
cd docs
npm run check:i18n    # fail on stale or missing Japanese translations
npm run i18n:update   # record current English pages as translated
```

`npm run check` and the GitHub Actions workflow run `check:i18n`, so a pull request that changes an English page without updating the Japanese translation fails. The workflow is:

1. Edit the English page.
2. Update the Japanese page under `src/content/docs/ja/` at the same path.
3. Run `npm run i18n:update` to record the new English source hash.
4. Commit both pages and `translations.lock.json`.

The check covers every English page, including the generated reference pages under `reference/**`, and fails until every English page has an up-to-date Japanese counterpart under `src/content/docs/ja/`.

## Generated reference pages

Do not edit these by hand:

| Path | Generated from |
|---|---|
| `src/content/docs/reference/cli/` | `planetore --help` and each subcommand's `--help` |
| `src/content/docs/reference/schema/` | `planetore json-schema` |
| `src/generated/navigation.json` | The same scripts (sidebar entries) |

Only the English pages are generated. The Japanese pages in `src/content/docs/ja/reference/cli/` and `src/content/docs/ja/reference/schema/` are normal Markdown files; edit them directly and run `npm run i18n:update` after updating them.

After changing the CLI (`crates/cli/src/main.rs` and its modules), run `npm run generate` and commit the updated English files. `npm run check:i18n` lists the Japanese reference pages whose English source changed; update those pages under `src/content/docs/ja/reference/` and run `npm run i18n:update`. After changing the schema structs or doc comments, rebuild `planetore`, run `npm run generate`, refresh the editor JSON schema with `planetore json-schema -o planetore.schema.json`, update the affected Japanese reference pages, and run `npm run i18n:update`; commit all of them.

The GitHub Actions workflow regenerates the references before building, so a mismatch is caught at deploy time; committing the output keeps `npm run build` usable without a Rust toolchain (for example in Cloudflare Workers Builds).

## AI / Markdown output

`npm run build` runs `scripts/generate-markdown.mjs` after `astro build`. The generated static files are deployed with the site:

- `/<page>.md` for every page (`/getting-started.md`, `/reference/cli/build.md`, `/ja/guides/schema.md`, ...). Frontmatter becomes an H1 and blockquote description, internal page links point to `.md`, MDX landing-page components become plain Markdown, and images point to `/images/`.
- `/llms.txt` and `/llms-full.txt` for the English documentation.
- `/ja/llms.txt` and `/ja/llms-full.txt` for the Japanese documentation.

`llms.txt` follows the [llms.txt](https://llmstxt.org/) layout and lists Markdown links for every page; `llms-full.txt` concatenates all pages. Absolute links use `SITE_URL` (default `https://planetore-docs.workers.dev`). No Worker code is needed: the files are static assets in `dist/`.

## Deploy to Cloudflare Workers

The site is static, so it is deployed as an assets-only Worker with the Cloudflare CLI (`cf`). `docs/cloudflare.config.ts` sets the Worker name and asset routing:

```ts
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
```

`cf deploy ./dist` uploads the directory built by Astro as static assets; no Worker script is needed.

### Automatic deploy (GitHub Actions)

`.github/workflows/docs.yml` runs on pushes to `main`, pull requests and manual dispatches:

1. Builds `planetore` (for the generated CLI and schema references)
2. Runs `npm ci` and `npm run generate` in `docs/`
3. Runs `npm run check` (`astro check` and `check:i18n`)
4. Runs `npm run build`
5. Runs `npx cf deploy ./dist --dry-run` to validate the deployment
6. On `main` (and manual runs), runs `npm run deploy` (`cf deploy ./dist`)

Add these repository secrets under **Settings → Secrets and variables → Actions**:

| Secret | Value |
|---|---|
| `CLOUDFLARE_API_TOKEN` | A Cloudflare API token with the **Workers Scripts: Edit** permission |
| `CLOUDFLARE_ACCOUNT_ID` | Your Cloudflare account ID |

Change the Worker name in `docs/cloudflare.config.ts` if `planetore-docs` is already taken in your account. The first deploy prints the `*.workers.dev` URL; to use a custom domain, add a `domains` entry in `cloudflare.config.ts` or configure it in the Cloudflare dashboard.

### Deploy from your machine

```bash
cd docs
npm run build
npx cf auth login   # once
npm run deploy      # cf deploy ./dist
```

### Cloudflare Workers Builds

If you connect the repository in the Cloudflare dashboard instead of using GitHub Actions:

- Root directory: `docs`
- Build command: `npm run build` (generated references are committed; use `npm run generate && npm run build` if you want to regenerate them, which needs Rust)
- Deploy command: `npx cf deploy ./dist`

Do not enable both Workers Builds and the GitHub Actions deploy on the same branch, or every push deploys twice.

## Site URL

`astro.config.mjs` reads `SITE_URL` (default `https://planetore-docs.workers.dev`) for canonical URLs and the sitemap. Set `SITE_URL` in the workflow or edit the default once you have a custom domain.
