---
title: Japanese text
description: Segment Japanese labels at word boundaries, learn readings from OSM, romanize names and translate names from Wikidata.
---

Planetore has built-in support for Japanese labels: line-break hints for MapLibre, human-entered readings from OSM, and romanization into `name:latin`.

## Segmenter

A `segmenter:` inserts line-break opportunities (U+200B) at word boundaries in labels. MapLibre wraps at these points.

```yaml
segmenter:
  dictionary: data/sudachi/system.dic   # SudachiDict V1 (in the sudachidict_core wheel)
  download: sudachidict-core            # build --download fetches it if missing
  optional: true                        # continue without segmenting if the dictionary is missing
  layers: [place, poi]                  # all layers if omitted
  attributes: [name, "name:ja"]         # only the expression segment() if omitted
```

| Field | Meaning |
|---|---|
| `engine` | `sudachi` (default), `lindera` (built with the `lindera` feature), or a name provided by a Rust plugin |
| `dictionary` | Dictionary path relative to the schema. Sudachi: a SudachiDict V1 `system.dic`. Lindera: the directory of an unpacked Lindera dictionary release |
| `config` | Config file (Sudachi's `sudachi.json`, e.g. with `userDict`; or passed to a plugin engine) |
| `download` | Dictionary that `build --download` fetches into `dictionary` when missing: `sudachidict-core`, `lindera-ipadic`, `lindera-unidic`, `lindera-sudachidict` or `lindera-ipadic-neologd` |
| `optional` | Warn and continue without segmenting if the dictionary file is missing |
| `min_chars` | Do not make chunks shorter than this (default 2) |
| `layers` | Layers whose `attributes` are segmented (all layers if omitted) |
| `attributes` | Attributes to segment (set by `names` or `attributes`). Only the expression `segment()` if omitted |
| `readings` | TSV files of names and human-given readings (see below) |
| `romanize` | Romanization settings (see below) |

The dictionary is not included in this repository. Fetch it with `planetore dict download`:

```bash
planetore dict download sudachidict-core examples/openmaptiles-schema/data/sudachi/system.dic
```

The expression `segment(text)` segments a value explicitly.

## Readings

`readings` are pairs of names and human-entered readings from OSM (`name:ja-Hira`, `name:ja-Kana`, `name:ja_kana`). They are learned per word and added to Sudachi, and an exact name match uses its reading. They improve where line breaks go and the readings used for romanization.

```bash
planetore readings examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-schema/data/readings.tsv
```

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
```

The TSV has one `name<TAB>reading[<TAB>count]` per line; lines starting with `#` are skipped. `planetore readings` accepts an OSM PBF or a schema (for a schema, its OSM PBF is read and, without `-o`, the output goes to the first file of the schema's `segmenter: {readings: [...]}`). Use `--name-tag` / `--reading-tag` to change the tags searched.

## Romanization

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
  romanize:
    long_vowels: macron     # macron (Ōdōri) / double (Oodoori) / omit (Odori)
    spelling: modern        # modern (kanpai, icchi) / traditional (Shimbashi, Kutchan)
```

| Field | Meaning |
|---|---|
| `long_vowels` | `macron` (default; ā ū ē ō), `double` (repeated vowels: oo, ou) or `omit` (Tokyo) |
| `spelling` | `modern` (default; n before b/m/p and c before ch: kanpai, icchi) or `traditional` (traditional Hepburn: Shimbashi, Kutchan) |
| `from` | Name tags to romanize, searched in order. Default `[name:ja, name]` |
| `reading_tags` | Tags with human-given readings. Default `[name:ja-Hira, name:ja-Kana, name:ja_kana]` |
| `names` | Fill `name:latin` (and `name_int` when `name:en` and `int_name` are absent) with romaji when there is no other Latin name. Default `true`; `false` limits romanization to the `romanize()` expression |
| `layers` | Layers whose names are filled. Defaults to the segmenter's `layers` |

The expression `romanize(name[, reading])` romanizes a value explicitly.

## Wikidata name translations

`planetore wikidata` fetches translations of names for OSM `wikidata` tags from Wikidata and writes a file in Planetiler's `wikidata_names.json` format:

```bash
planetore wikidata examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-plugin/data/wikidata_names.json
planetore build schema.yaml --wikidata examples/openmaptiles-plugin/data/wikidata_names.json
```

`wikidata:` in the schema sets the file path and can make it optional:

```yaml
wikidata: data/wikidata_names.json
# or
wikidata: {path: data/wikidata_names.json, optional: true}
```

Translations fill missing `name:xx` attributes using the feature's `wikidata` tag (`name_en` etc. are unchanged). `build --wikidata FILE` takes precedence. `planetore wikidata` also accepts a schema (reading its OSM PBF, and writing to the schema's `wikidata:` file when `-o` is omitted); if the output file already exists, only missing QIDs (or entries older than `--max-age`) are fetched. In expressions, `wikidata_name('ja')` reads a translated name directly.
