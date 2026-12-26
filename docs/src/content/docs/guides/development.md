---
title: Development
description: Build, test and work on Planetore.
---

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- CI ([.github/workflows/ci.yml](https://github.com/Kartore/planetore/blob/main/.github/workflows/ci.yml)) runs the same checks, plus builds without the default features, with the `lindera` feature, and of the WASM plugin example.
- Golden tests (`crates/cli/tests/golden.rs`) build tiles from the fixtures in `tests/fixtures/` and compare them with `tests/snapshots/`. Update the snapshots after an intended change:

  ```bash
  UPDATE_SNAPSHOTS=1 cargo test -p planetore-cli --test golden
  ```

- How the fixtures are made is described in [tests/fixtures/README.md](https://github.com/Kartore/planetore/blob/main/tests/fixtures/README.md).

## Workspace layout

```text
crates/
  core/      planetore-core     pipeline, external sort, MVT / MLT / PMTiles / MBTiles, plugin trait, merging
  schema/    planetore-schema   schema YAML -> internal representation, tag index, the schema plugin
  sources/   planetore-sources  OSM PBF / XML (node store, multipolygons) and the external formats
  text/      planetore-text     label text: Japanese word boundaries, romanization
  wasm/      planetore-wasm     WASM plugins (wasmi)
  patch/     planetore-patch    patches (remove or clip features inside a mask)
  cloud/     planetore-cloud    S3 / GCS outputs (object_store)
  cli/       planetore-cli      the planetore command
examples/
  minimal/              one roads layer
  openmaptiles-schema/  OpenMapTiles in schema YAML
  openmaptiles-plugin/  OpenMapTiles as a Rust plugin (planetore-openmaptiles)
  wasm-plugin/          a WASM plugin (outside the workspace)
scripts/                fixture generators, release archives, THIRD-PARTY-LICENSES.txt generator
  bench/                planet benchmarks against Planetiler on EC2
docs/                   this Starlight documentation site
```

## Documentation

The documentation site lives in `docs/` and is built with Astro Starlight. See [Contributing to the docs](/contributing/docs/) for how to edit pages, regenerate the CLI and schema references, and deploy to Cloudflare Workers. The root README is the short overview; the site adds guides, examples and a generated reference for every command and schema key.

## License and credits

Planetore is licensed under the [Apache License 2.0](https://github.com/Kartore/planetore/blob/main/LICENSE). Some files are derived from third-party work under their own licenses. [NOTICE](https://github.com/Kartore/planetore/blob/main/NOTICE) lists which files they are, and the license texts are in [LICENSES/](https://github.com/Kartore/planetore/tree/main/LICENSES/). The licenses of the Rust crates compiled into the binary go in `THIRD-PARTY-LICENSES.txt`, which [scripts/third-party-licenses.sh](https://github.com/Kartore/planetore/blob/main/scripts/third-party-licenses.sh) generates for binary distributions.

- The design follows [Planetiler](https://github.com/onthegomap/planetiler) (Apache-2.0). Line merging (LoopLineMerger, FeatureMerge) is translated from it.
- The OpenMapTiles examples are a port of [planetiler-openmaptiles](https://github.com/openmaptiles/planetiler-openmaptiles) (BSD 3-Clause) and use the [OpenMapTiles](https://github.com/openmaptiles/openmaptiles) schema (CC-BY 4.0).
- Map data in the test fixtures and screenshots: © OpenStreetMap contributors, [ODbL](https://www.openstreetmap.org/copyright).
- Japanese word boundaries: [sudachi.rs](https://github.com/WorksApplications/sudachi.rs) and [SudachiDict](https://github.com/WorksApplications/SudachiDict) (Apache-2.0, © Works Applications Co., Ltd.). The dictionary is not included in this repository; it is downloaded by those who use it. The optional `lindera` feature uses [Lindera](https://github.com/lindera/lindera) (MIT).
