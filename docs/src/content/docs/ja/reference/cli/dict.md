---
title: "planetore dict"
description: "スキーマの `segmenter:` 用の辞書をダウンロードする（`segmenter: {download: NAME}` のスキーマでは `build --download` が行う）、または一覧する"
---

スキーマの `segmenter:` 用の辞書をダウンロードする（`segmenter: {download: NAME}` のスキーマでは `build --download` が行う）、または一覧する

## 使い方

```sh
planetore dict <COMMAND>
```

## サブコマンド

| コマンド | 説明 |
|---|---|
| [`dict list`](/ja/reference/cli/dict-list/) | ダウンロードできる辞書を一覧する |
| [`dict download`](/ja/reference/cli/dict-download/) | 辞書をダウンロードし、SHA-256 を確認して展開する |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | ヘルプを表示する |
