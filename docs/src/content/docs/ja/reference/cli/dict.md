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
| `-h, --help` | ヘルプを表示する |
