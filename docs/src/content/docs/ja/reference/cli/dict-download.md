---
title: "planetore dict download"
description: "辞書をダウンロードし、SHA-256 を確認して展開する"
---

辞書をダウンロードし、SHA-256 を確認して展開する

## 使い方

```sh
planetore dict download <NAME> <PATH>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<NAME>` | [取りうる値: sudachidict-core, lindera-ipadic, lindera-unidic, lindera-sudachidict, lindera-ipadic-neologd] |
| `<PATH>` | 置き場所。スキーマの `segmenter: {dictionary: ...}` が指定する形で、Sudachi は system.dic ファイル、Lindera はディレクトリ |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | ヘルプを表示する |
