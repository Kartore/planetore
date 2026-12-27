---
title: "planetore doctor"
description: "コンテナ / バッチ実行向けに実行環境（CPU、メモリ / cgroup 制限、一時・出力ディレクトリ、空き容量）を確認する"
---

コンテナ / バッチ実行向けに実行環境（CPU、メモリ / cgroup 制限、一時・出力ディレクトリ、空き容量）を確認する

## 使い方

```sh
planetore doctor [OPTIONS]
```

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tmp-dir <TMP_DIR>` | 一時ファイル用ディレクトリ（デフォルト：--tmp-dir / PLANETORE_TMP_DIR / システムの一時ディレクトリ） [env: PLANETORE_TMP_DIR=] [default: システムの一時ディレクトリ] |
| `--output-dir <OUTPUT_DIR>` | 出力を書き込むディレクトリ（デフォルト：カレントディレクトリ） |
| `--json` | 結果を JSON として出力する |
| `-h, --help` | ヘルプを表示する |
