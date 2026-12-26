---
title: "planetore dict download"
description: "Download a dictionary, check its SHA-256 and unpack it"
---

Download a dictionary, check its SHA-256 and unpack it

## Usage

```sh
planetore dict download <NAME> <PATH>
```

## Arguments

| Argument | Description |
|---|---|
| `<NAME>` | [possible values: sudachidict-core, lindera-ipadic, lindera-unidic, lindera-sudachidict, lindera-ipadic-neologd] |
| `<PATH>` | Where to put it, as the schema's `segmenter: {dictionary: ...}` names it: the system.dic file for Sudachi, the directory for Lindera |

## Options

| Option | Description |
|---|---|
| `-h, --help` | Print help |
