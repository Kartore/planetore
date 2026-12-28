---
title: "planetore wikidata"
description: "OSM の `wikidata` タグに対する名称翻訳を Wikidata から取得し、`build --wikidata` が読むファイルを書き出す（Planetiler の `wikidata_names.json` と同じ形式）"
---

OSM の `wikidata` タグに対する名称翻訳を Wikidata から取得し、`build --wikidata` が読むファイルを書き出す（Planetiler の `wikidata_names.json` と同じ形式）

## 使い方

```sh
planetore wikidata [OPTIONS] <INPUTS>...
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUTS>...` | OSM PBF またはスキーマ（`name` と `wikidata` を持つフィーチャーの QID を集める）。スキーマの場合はその OSM PBF を読み、`-o` が無ければスキーマの `wikidata:` ファイルに書き出す |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力ファイル。存在すればまだ入っていない QID だけを取得して追加する |
| `--source <NAME=PATH>` | スキーマのソースパスを上書きする（build と同様。例：--source osm=data/hokkaido.osm.pbf） |
| `--arg <NAME=VALUE>` | スキーマ引数（`args:`）の値（build と同じ） |
| `--batch <BATCH>` | 1回のクエリあたりの QID 数 [default: 5000] |
| `--endpoint <ENDPOINT>` | SPARQL エンドポイント [default: https://query.wikidata.org/bigdata/namespace/wdq/sparql] |
| `--max-age <MAX_AGE>` | これより古いエントリを再取得する（`30d`、`12h`、`90m`、`2w`。Planetiler の `--wikidata-max-age`）。現在の PBF に存在するエントリだけが再取得される |
| `--limit <LIMIT>` | 取得する QID の最大数（テスト用。Planetiler の `--wikidata-update-limit`） |
| `-h, --help` | ヘルプを表示する（`-h` で概要を表示） |
