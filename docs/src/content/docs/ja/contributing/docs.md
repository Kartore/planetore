---
title: ドキュメントへの貢献
description: ドキュメントページの編集、CLI・スキーマリファレンスの再生成、Cloudflare Workers へのデプロイ。
---

ドキュメントは `docs/` にある Starlight サイトです。サイトのソースは `docs/src/` にあり、生成されたリファレンスページはコミットされています。GitHub Actions のワークフローがビルドしたサイトを Cloudflare Workers にデプロイします。

## ローカルでプレビューする

```bash
cd docs
npm install
npm run generate   # CLI とスキーマのリファレンスを更新
npm run dev        # http://localhost:4321
```

`npm run generate` には `planetore` バイナリが必要です（`PLANETORE_BIN`、`target/release/planetore` / `target/debug/planetore` の新しい方を使い、どちらも無ければ `cargo build -p planetore-cli` を実行します）。

本番用のサイトをビルドするには：

```bash
npm run build
npm run preview
```

## プロジェクト構成

```text
docs/
  astro.config.mjs          Starlight の設定、ロケール、サイドバー
  cloudflare.config.ts      cf 用の Cloudflare Workers プロジェクト設定
  src/
    content/docs/           英語ページ（Markdown / MDX）
    content/docs/ja/        日本語ページ（英語と同じパス）
    generated/navigation.json   生成されたサイドバー項目
    styles/custom.css       テーマカラーと小さなスタイル調整
    assets/logo.svg         サイトロゴ
  public/                   静的ファイル（favicon など）
  scripts/
    generate.mjs            両方のジェネレーターを実行し navigation.json を書く
    generate-cli.mjs        `planetore --help` から英語の CLI リファレンスを生成
    generate-schema.mjs     `planetore json-schema` から英語のスキーマリファレンスを生成
    generate-markdown.mjs   dist/ に .md ページと llms.txt / llms-full.txt を書き出す
    check-translations.mjs  英語ページと日本語ページの drift を検知
    new-page.mjs            templates/page.md からページを作成
  templates/page.md         ページの雛形（frontmatter とセクションの骨組み）
  translations.lock.json    日本語訳の英語ソースハッシュ
  images/                   リポジトリの README と共有するスクリーンショット
```

## ページを書く

手書きのページは `src/content/docs/` にあります。ファイルパスがそのままルートになります。`src/content/docs/guides/joins.md` は `/guides/joins/` で配信されます。

テンプレートから新しいページを作ります。

```bash
cd docs
npm run new -- guides/joins "Joins" "Look up attributes from external tables."
```

次に `docs/astro.config.mjs` の `sidebar` に追加します（`translations: { ja: '...' }` も付けます）。ページは Starlight の frontmatter（`title`、`description`、任意の `sidebar` 設定）と、通常の Markdown および Starlight のコンポーネント・ディレクティブを使います。[Starlight の執筆ガイド](https://starlight.astro.build/guides/authoring-content/)を参照してください。

ページの雛形は `docs/templates/page.md` です。新しいページの初期構成を変えたい場合はここを編集します。

## 日本語の翻訳

サイトは Starlight の i18n を使い、英語をルートロケール（`/`）、日本語を `/ja/` で配信します。

- 日本語ページは `src/content/docs/ja/` の同じパスに置きます。たとえば `/ja/guides/joins/` は `src/content/docs/ja/guides/joins.md` です。
- 日本語ページ内のリンクは `/ja/...` を使い、画像の相対パスは `ja/` の階層分だけ調整します。
- サイドバーの項目には `astro.config.mjs` で `translations: { ja: '...' }` を付けます。生成されるリファレンスのサイドバー項目には日本語ラベルが含まれています。
- 日本語訳が無いページは自動的に英語ページにフォールバックします。現在の手書きページと生成されるリファレンスページにはすべて日本語版があります。
- `src/content/docs/ja/reference/` 配下の日本語リファレンスページは通常の Markdown ファイルで、他の日本語ページと同じように直接編集します。生成されるのは英語のリファレンスページだけです。

ページに翻訳があると、ヘッダーに言語切り替えが自動で表示されます。

### 翻訳のずれ（drift）を検知する

`docs/translations.lock.json` には、日本語訳を最後に更新した時点の英語ページの SHA-256 が記録されています。チェックは現在の英語ページと lockfile を比較します。

```bash
cd docs
npm run check:i18n    # 古くなった・無い日本語訳があれば失敗
npm run i18n:update   # 現在の英語ページを「翻訳済み」として記録
```

`npm run check` と GitHub Actions のワークフローが `check:i18n` を実行するので、日本語訳を更新せずに英語ページだけを変更したプルリクエストは失敗します。手順は次のとおりです。

1. 英語ページを編集する。
2. `src/content/docs/ja/` の同じパスにある日本語ページを更新する。
3. `npm run i18n:update` を実行し、新しい英語ソースのハッシュを記録する。
4. 両方のページと `translations.lock.json` をコミットする。

チェックは `reference/**` の生成リファレンスページを含む、すべての英語ページが対象です。すべての英語ページに対応する最新の日本語ページが `src/content/docs/ja/` に揃っていないと失敗します。

## 生成されるリファレンスページ

次のファイルは自動生成されるため、手で編集しないでください。

| パス | 生成元 |
|---|---|
| `src/content/docs/reference/cli/` | `planetore --help` と各サブコマンドの `--help` |
| `src/content/docs/reference/schema/` | `planetore json-schema` |
| `src/generated/navigation.json` | 同じスクリプト（サイドバー項目） |

生成されるのは英語ページだけです。`src/content/docs/ja/reference/cli/` と `src/content/docs/ja/reference/schema/` の日本語ページは通常の Markdown ファイルなので、直接編集して更新後に `npm run i18n:update` を実行します。

CLI（`crates/cli/src/main.rs` とそのモジュール）を変えたら、`npm run generate` を実行して更新された英語ファイルをコミットします。`npm run check:i18n` が英語ソースの変わった日本語リファレンスページを一覧するので、`src/content/docs/ja/reference/` の該当ページを更新して `npm run i18n:update` を実行します。スキーマの構造体や doc コメントを変えたら、`planetore` をビルドし直して `npm run generate` を実行し、エディター用の JSON Schema を `planetore json-schema -o planetore.schema.json` で更新し、影響する日本語リファレンスページを更新して `npm run i18n:update` を実行し、すべてコミットします。

GitHub Actions のワークフローはビルド前にリファレンスを再生成するので、ずれはデプロイ時に検出されます。生成結果をコミットしておくと、Rust ツールチェーンが無くても `npm run build` できます（Cloudflare Workers Builds など）。

## AI / Markdown 出力

`npm run build` は `astro build` の後に `scripts/generate-markdown.mjs` を実行します。生成された静的ファイルはサイトと一緒にデプロイされます。

- 各ページの `/<page>.md`（`/getting-started.md`、`/reference/cli/build.md`、`/ja/guides/schema.md` など）。frontmatter は H1 と引用の説明文になり、ページ内リンクは `.md` を指し、MDX のランディングページのコンポーネントは通常の Markdown になり、画像は `/images/` を指します。
- 英語ドキュメントの `/llms.txt` と `/llms-full.txt`。
- 日本語ドキュメントの `/ja/llms.txt` と `/ja/llms-full.txt`。

`llms.txt` は [llms.txt](https://llmstxt.org/) の形式に従い、全ページの Markdown リンクを一覧します。`llms-full.txt` は全ページを1つに連結したものです。絶対 URL には `SITE_URL`（デフォルト `https://planetore-docs.workers.dev`）を使います。Worker のコードは不要で、`dist/` 内の静的アセットとして配信されます。

## Cloudflare Workers へのデプロイ

サイトは静的サイトなので、アセットのみの Worker として Cloudflare CLI（`cf`）でデプロイします。`docs/cloudflare.config.ts` が Worker 名とアセットのルーティングを設定します。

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

`cf deploy ./dist` は Astro がビルドしたディレクトリを静的アセットとしてアップロードします。Worker スクリプトは不要です。

### 自動デプロイ（GitHub Actions）

`.github/workflows/docs.yml` は `main` への push、プルリクエスト、手動実行で動きます。

1. `planetore` をビルド（生成される CLI・スキーマリファレンス用）
2. `docs/` で `npm ci` と `npm run generate` を実行
3. `npm run check`（`astro check` と `check:i18n`）を実行
4. `npm run build` を実行
5. `npx cf deploy ./dist --dry-run` でデプロイ内容を検証
6. `main`（と手動実行）では `npm run deploy`（`cf deploy ./dist`）を実行

**Settings → Secrets and variables → Actions** に次のリポジトリシークレットを追加します。

| シークレット | 値 |
|---|---|
| `CLOUDFLARE_API_TOKEN` | **Workers Scripts: Edit** 権限のある Cloudflare API トークン |
| `CLOUDFLARE_ACCOUNT_ID` | Cloudflare アカウント ID |

`planetore-docs` がアカウント内で既に使われている場合は、`docs/cloudflare.config.ts` の Worker 名を変えてください。初回デプロイで `*.workers.dev` の URL が表示されます。カスタムドメインを使う場合は `cloudflare.config.ts` に `domains` を追加するか、Cloudflare ダッシュボードで設定します。

### 手元からデプロイする

```bash
cd docs
npm run build
npx cf auth login   # 初回のみ
npm run deploy      # cf deploy ./dist
```

### Cloudflare Workers Builds

GitHub Actions の代わりに Cloudflare ダッシュボードでリポジトリを接続する場合：

- ルートディレクトリ：`docs`
- ビルドコマンド：`npm run build`（生成リファレンスはコミット済み。再生成したい場合は Rust が必要な `npm run generate && npm run build`）
- デプロイコマンド：`npx cf deploy ./dist`

同じブランチで Workers Builds と GitHub Actions のデプロイを両方有効にすると、push のたびに2回デプロイされるので注意してください。

## サイトの URL

`astro.config.mjs` は正規 URL とサイトマップ用に `SITE_URL`（デフォルトは `https://planetore-docs.workers.dev`）を読みます。カスタムドメインを取得したら、ワークフローに `SITE_URL` を設定するか、デフォルト値を編集してください。
