---
title: "Japanese text and romanization"
description: "Morphological segmentation, readings and romanization settings."
---

Morphological segmentation, readings and romanization settings. Generated from `planetore.schema.json`; see the [Schema guide](/guides/schema/) for examples.

<a id="rawsegmenter"></a>

## Segmenter (`RawSegmenter`)

Morphological analyzer settings

```yaml
segmenter:
  dictionary: data/sudachi/system.dic   # SudachiDict V1 (in the sudachidict_core wheel)
  download: sudachidict-core            # build --download fetches it if missing
  optional: true                        # continue without segmenting if the dictionary is missing
  layers: [place, poi]                  # all layers if omitted
  attributes: [name, "name:ja"]         # only the expression segment() if omitted
```

| Name | Type | Default | Description |
|---|---|---|---|
| `attributes` | array of string | `[]` | Attributes to segment (set by names or attributes, e.g. [name, "name:ja"]). Only the expression segment() if omitted |
| `config` | string or null | `null` | Config file. sudachi: sudachi.json (e.g. userDict for user dictionaries; Sudachi's default if omitted); a plugin engine: passed to the plugin |
| `dictionary` | string or null | `null` | Dictionary (relative to the schema). sudachi: a SudachiDict V1 system.dic; lindera: the directory of an unpacked Lindera dictionary release (IPADIC, UniDic, ...); a plugin engine: passed to the plugin |
| `download` | string or null | `null` | Dictionary that `build --download` fetches into `dictionary` when it is missing (also `planetore dict download NAME PATH`): sudachidict-core (engine sudachi), lindera-ipadic, lindera-unidic, lindera-sudachidict or lindera-ipadic-neologd (engine lindera) |
| `engine` | string or null | `null` | Morphological analyzer: sudachi (default), lindera (planetore built with the `lindera` feature), or a name a Rust plugin provides (its `tokenizer` hook) |
| `layers` | array of string or null | `null` | Layers whose `attributes` are segmented. All layers if omitted |
| `min_chars` | integer or null | `null` | Do not make chunks shorter than this (characters). Default 2 |
| `optional` | boolean | `false` | If the dictionary file is missing, warn and continue without segmenting |
| `readings` | array of string | `[]` | TSV of names and human-given readings (made from an OSM PBF by `planetore readings`; one `name<TAB>reading[<TAB>count]` per line, lines starting with `#` are skipped). Per-word readings are learned and added to Sudachi; an exact name match uses its reading. Warns if missing |
| `romanize` | [RawRomanize](/reference/schema/text/#rawromanize) or null | — | Romanize Japanese names (the expression `romanize()` and names' name:latin / name_int) |

<a id="rawromanize"></a>

## Romanization (`RawRomanize`)

Romanization settings

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
  romanize:
    long_vowels: macron     # macron (Ōdōri) / double (Oodoori) / omit (Odori)
    spelling: modern        # modern (kanpai, icchi) / traditional (Shimbashi, Kutchan)
```

| Name | Type | Default | Description |
|---|---|---|---|
| `from` | array of string or null | `null` | Name tags to romanize (searched in order). Default [name:ja, name] |
| `layers` | array of string or null | `null` | Layers whose names are filled. Defaults to the segmenter's `layers` |
| `long_vowels` | string or null | `null` | Long vowels: macron (default; ā ū ē ō, the basic form of the 2025 Cabinet Notice on romaji) / double (repeated vowels: oo, ou; allowed by the notice) / omit (Tokyo; common on road signs) |
| `names` | boolean or null | `null` | Fill names' name:latin (and name_int when name:en and int_name are absent) with romaji when there is no other Latin name. Default true; false limits romanization to the expression romanize() |
| `reading_tags` | array of string or null | `null` | Tags with human-given readings (searched in order). Default [name:ja-Hira, name:ja-Kana, name:ja_kana] |
| `spelling` | string or null | `null` | Spelling: modern (default; per the notice, n before b/m/p and c before ch: kanpai, icchi) / traditional (traditional Hepburn: Shimbashi, Kutchan; passports, road signs, station names) |
