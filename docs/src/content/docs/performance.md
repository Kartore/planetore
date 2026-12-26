---
title: Performance
description: Planet builds compared with Planetiler.
---

Building the whole planet with the OpenMapTiles layers, Planetore was about 4.6 times as fast as Planetiler and used about a fifth of the CPU time:

| | Planetore 0.1.2 | Planetiler 0.11.2 |
|---|---|---|
| Time | **5m57s** | 27m11s – 28m08s |
| CPU time | 5h16m – 5h17m | 25h04m – 25h44m |
| Peak memory (RSS) | 417 – 418 GiB | 330 – 364 GiB |
| Disk reads | 97 GB | 363 – 421 GB |
| Disk writes | 165 – 166 GB | 670 – 675 GB |
| Output (PMTiles, z0–14) | 85.4 GB | 85.2 GB |
| Runs | 2 | 4 |

Measured in December 2026 on AWS r8gd.16xlarge instances (Graviton4, 64 vCPUs, 512 GiB of memory, two local NVMe SSDs in RAID 0) with `planet-261214.osm.pbf` (96 GB).

- **Settings**: Planetore ran [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) with default options, and Planetiler its OpenMapTiles profile with the in-memory settings of its [planet guide](https://github.com/onthegomap/planetiler/blob/v0.11.2/PLANET.md) (`--storage=ram --nodemap-type=array`) and half of the memory as heap (`-Xmx247g`). Both merged buildings at z13 (the default) and left out Wikidata names. The times do not include downloads, and the page cache was dropped before each run.
- **Memory**: Planetore keeps sorted data in memory while there is room, so it uses more on a machine this size. `--sort-memory` limits it. The two have not been compared on smaller machines.
- **Output**: the tilesets are not identical, but close in size and number of tiles (276.3 and 276.4 million). See [the differences from Planetiler](/guides/examples/#differences-from-planetiler).
- **Tuning**: with `--encode-memory 4G`, which reads more tiles ahead of writing, Planetore took 5m25s (one run).

The scripts to run the same comparison on EC2 are in [scripts/bench](https://github.com/Kartore/planetore/tree/main/scripts/bench).

## Useful build options

| Option | Effect |
|---|---|
| `--tmp-dir DIR` | Directory for temporary files (a fast local disk is recommended) |
| `--sort-chunk-size SIZE` | Size of one external sort chunk; about twice this is held in memory |
| `--sort-memory SIZE` | Sorted chunks kept in memory instead of temporary files |
| `--encode-memory SIZE` | Tile batch records read ahead of writing (default: 16 MiB per thread, at least 256 MiB) |
| `--threads N` | Number of threads (default: number of CPUs) |
| `--node-store MODE` | How node coordinates are stored (`auto` / `packed` / `sorted` / `sparse`) |
| `--part K/N` + `merge` | Build parts on different machines, then merge them |
| `--progress-interval SECS` | Progress log interval; `0` disables it |
| `--stats-json FILE` | Also write the final statistics as JSON |

See the [build command reference](/reference/cli/build/) for all options.
