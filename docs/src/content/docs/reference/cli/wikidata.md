---
title: "planetore wikidata"
description: "Fetch translations of names for OSM `wikidata` tags from Wikidata and write the file read by `build --wikidata` (same format as Planetiler's `wikidata_names.json`)"
---

Fetch translations of names for OSM `wikidata` tags from Wikidata and write the file read by `build --wikidata` (same format as Planetiler's `wikidata_names.json`)

## Usage

```sh
planetore wikidata [OPTIONS] <INPUTS>...
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUTS>...` | OSM PBF or schema (collects QIDs of features with `name` and `wikidata`) With a schema, reads its OSM PBF; without `-o`, writes to the schema's `wikidata:` file. |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output file; if it exists, only QIDs not yet in it are fetched and added |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--source <NAME=PATH>` | Override a schema source path (as in build, e.g. --source osm=data/hokkaido.osm.pbf) |
| `--arg <NAME=VALUE>` | Value for a schema argument (`args:`), as in build |
| `--batch <BATCH>` | Number of QIDs per query [default: 5000] |
| `--endpoint <ENDPOINT>` | SPARQL endpoint [default: https://query.wikidata.org/bigdata/namespace/wdq/sparql] |
| `--max-age <MAX_AGE>` | Refetch entries older than this (`30d`, `12h`, `90m`, `2w`; Planetiler's `--wikidata-max-age`) Only entries present in the current PBF are refetched. |
| `--limit <LIMIT>` | Maximum number of QIDs to fetch (for testing; Planetiler's `--wikidata-update-limit`) |
| `-h, --help` | Print help (see a summary with '-h') |
