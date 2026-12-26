---
title: サンプル
description: リポジトリに含まれるサンプルのスキーマ、プラグイン、ビューアー。
---

| サンプル | |
|---|---|
| [examples/minimal](https://github.com/Kartore/planetore/tree/main/examples/minimal) | OSM の道路だけを入れた `roads` レイヤー1つと、MapLibre ビューアーページ |
| [examples/openmaptiles-schema](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-schema) | スキーマ YAML だけで書いた OpenMapTiles 3.x（16レイヤー） |
| [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) | planetiler-openmaptiles を移植した、Rust プラグイン版の OpenMapTiles 3.x（16レイヤー） |
| [examples/wasm-plugin](https://github.com/Kartore/planetore/tree/main/examples/wasm-plugin) | 道路用の WASM プラグイン（フィーチャー生成と後処理） |

OpenMapTiles の2つのサンプルは、`--download` で他の入力（Natural Earth、水域ポリゴン、湖の中心線、スキーマだけの版では Sudachi 辞書も）をダウンロードします。これらのタイルを使う地図には「© OpenMapTiles」と「© OpenStreetMap contributors」のクレジットが必要です。スキーマの attribution にはすでに書いてあります。

## minimal

最小のスキーマで、OSM の道路（`highway=*`）を `roads` レイヤー1つにします。

```bash
planetore build examples/minimal/schema.yaml --download -o examples/minimal/data/minimal.pmtiles
```

- `--download` は Geofabrik の北海道抽出データ（スキーマの `url`）を、無ければ `examples/minimal/data/` に取得します
- 別の PBF を読むには `--source osm=PATH` を使います
- 中身を見る：`planetore inspect examples/minimal/data/minimal.pmtiles`（`--tile 14/14625/6016` を付けると1タイルのフィーチャーを JSON で表示）
- 表示する：`planetore serve examples/minimal/data/minimal.pmtiles`

`examples/minimal/index.html` は単体のビューアーページです（unpkg の MapLibre GL JS 5 と pmtiles 4 を使用）。デフォルトで `data/minimal.pmtiles` を表示し、`?file=data/other.pmtiles` で別のファイルを表示できます。道路をクリックすると属性が見え、表示位置は URL に `#zoom/lat/lon` として残ります。

![北海道、z6](../../../../../images/minimal-z6.jpg)

`roads` レイヤー（線）：

| 属性 | 型 | 内容 | ズーム |
|---|---|---|---|
| `class` | String | `highway` の値 | すべて |
| `name` | String | `name:ja`、無ければ `name` | 12以上 |
| `ref` | String | 路線番号 | すべて |
| `oneway` | Boolean | 一方通行 | 14 |
| `layer` | Number | `layer` タグ | すべて |
| `brunnel` | String | `bridge` / `tunnel` | すべて |

道路クラスごとの表示開始ズームは `schema.yaml` の `min_zoom` で決まります（高速道路と幹線は5から、主要道路は7から、など）。

## openmaptiles-schema

スキーマ YAML だけ（[openmaptiles.yaml](https://github.com/Kartore/planetore/blob/main/examples/openmaptiles-schema/openmaptiles.yaml)）で作る OpenMapTiles（OMT）互換タイルです。プラグインなしで OMT 3.x の16レイヤーすべてを、式、リレーション、結合、ラベルの間引き、線・ポリゴンのマージなどスキーマの機能だけで生成します。[examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) は同じレイヤーを Rust プラグインで作ります。

```bash
planetore build examples/openmaptiles-schema/openmaptiles.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-schema/data/openmaptiles.pmtiles
```

- 入力は Natural Earth の22テーブル（Shapefile の zip を展開）、水域ポリゴン（osmdata.openstreetmap.de、約900 MB の zip を展開）、湖の中心線（Planetiler 配布の GeoParquet、約70 MB）、ラベルの改行用の Sudachi 辞書（PyPI wheel、77 MB）です
- 水域ポリゴンは地球全体を覆います。地域の PBF では `--bounds` で範囲を絞らないと、地球全体の海タイルが作られます
- 湖の中心線は省略可能（`optional: true`）。無い場合、湖の名前は線に沿ってではなく点として配置されます
- レイヤーを減らしたり属性を変えたりするには、`extends` でこのスキーマを土台にしたスキーマを書きます

Sudachi 辞書があると、点ラベル（place / poi / water_name / mountain_peak / aerodrome_label / park）の名前に単語境界の改行候補（U+200B）が入ります（スキーマの `segmenter`）。辞書だけを取得するには：

```bash
planetore dict download sudachidict-core examples/openmaptiles-schema/data/sudachi/system.dic
```

`segmenter` 用の `readings` は次のように作ります。

```bash
planetore readings examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-schema/data/readings.tsv
```

ローマ字化（`romanize`）はスキーマではコメントアウトされています。有効にすると、英語名が無い場所の `name:latin` と `name_int` に日本語名のローマ字が入ります。

### プラグイン版との比較

Sudachi 辞書が無い場合、このスキーマは [プラグイン版](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) と同じ16レイヤー・フィーチャーを生成します（属性の順序を除く）。`crates/cli/tests/golden.rs` の `openmaptiles_yaml_matches_plugin` テストが、札幌駅のフィクスチャー（`tests/fixtures/sapporo.osm.pbf`）ですべてのタイルが一致することを確認しています。

プラグインが OSM を読んだ後にやっていることは、スキーマの `collect`（読み込み中に集めるテーブル）、`defer`（読み込み後に評価するルール）、レイヤーの `filter` で表現されています。

| レイヤー | 処理 | YAML 版 |
|---|---|---|
| boundary | 国境の両側の国（`adm0_l` / `adm0_r`） | 国リレーションの way を結合したポリゴン（`reduce: rings`）を `side` で参照 |
| transportation_name | 高速道路のジャンクションのクラスは、そのノードを通る道路の最高クラス | 道路の頂点座標ごとの最高クラス（`each: vertices`）を、ジャンクションの `$coord` で参照 |
| waterway | z6–8 の川はリレーションのメンバーの合計長で選ぶ | リレーションごとの合計長（`each: relations`、`reduce: sum`）をレイヤーの `filter` で比較 |
| water | Natural Earth の湖に重なる OSM の湖の ID を付ける | 湖テーブルから重なる OSM の湖（`each: overlaps`、`reduce: max_by`） |
| poi | 同じ停留所のグループから代表を1つ選び、`agg_stop` を付ける | グループごとの代表（`reduce: representative`） |

既知の制限：英国・アイルランド（`gb-*` / `ie-*`）の `transportation` と `transportation_name` の道路網（`network` 判定）は YAML 版には含まれません（北米の道路網のみ）。

## openmaptiles-plugin

OpenMapTiles（OMT）互換タイルを作る Rust プラグイン（`planetore-openmaptiles`）と、それを使うスキーマです。OMT 3.x の16レイヤーすべてを生成し、既存の OMT スタイルが出力にそのまま使えます。

- `aeroway` は単純なのでスキーマ YAML（`schema.yaml`）で書いています
- 残りの15レイヤーはプラグイン（`src/layers/`、1レイヤー1ファイル）で、`openmaptiles/planetiler-openmaptiles` の `layers/*.java` から移植しました
- `examples/openmaptiles-schema` は同じ16レイヤーをスキーマ YAML だけで作ります

```bash
planetore build examples/openmaptiles-plugin/schema.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-plugin/data/openmaptiles.pmtiles
```

スタイルを付けて表示するには：

```bash
planetore serve examples/openmaptiles-plugin/data/openmaptiles.pmtiles --style style.json
```

### プラグイン設定

スキーマの `plugins:` に書きます。

```yaml
plugins:
  - name: openmaptiles
    sources: [natural_earth, water_polygons, lake_centerlines, osm]  # この順で読む
    # layers: [water, transportation]       # 作るレイヤー（デフォルトはすべて）
    # exclude_layers: [housenumber]          # 省くレイヤー
    # languages: [en, ja, ja-Latn]           # name:xx の言語（デフォルトは OMT のリスト）
    # source_roles: {osm: osm, ...}          # 独自のソース名をプラグインの役割に対応づける
    # building_merge_z13: true               # その他は planetiler-openmaptiles と同じ名前・デフォルト
```

| 設定 | デフォルト | 意味 |
|---|---|---|
| `building_merge_z13` | `true` | z13 で隣り合う建物をマージする（`false` にすると処理が速くなり、z13 の建物も個別の形のまま残る） |
| `building_hide_outlines_with_parts` | `false` | `building:part` で大部分（50%超）が覆われた建物の外形に `hide_3d: true` を設定する |
| `boundary_country_names` | `true` | 国境に `adm0_l` / `adm0_r`（左右の国）を付ける |
| `boundary_osm_only` | `false` | 低ズームでも（z0 から）Natural Earth を使わず、国境と admin_level 4 以下の境界を OSM から取る |
| `transportation_z13_paths` | `false` | z13 から名前の有無にかかわらず細い道（path、track など）を表示する |
| `transportation_name_brunnel` | `false` | transportation_name に `brunnel` を付ける（3ピクセル未満の線には付けない。線はマージされにくくなる） |
| `transportation_name_size_for_shield` | `false` | `ref` がある線は、名前の長さに関係なく6ピクセル以上あれば残す（路線シールドのあるスタイル用） |
| `transportation_name_limit_merge` | `false` | 異なる路線リレーションに属する線（道路の上下線など）同士や、ランプと本線などをマージしない |
| `transportation_name_minor_refs` | `false` | way に `ref` タグが無いとき、ネットワーク不明の路線リレーションの `ref` も参照する |
| `transliterate` | `false` | ラテン文字名が無いとき、キリル文字、ギリシャ文字、ハングルなどを `name:latin` と `name_int` に転写する（Planetiler の `--transliterate`） |

- Natural Earth のテーブル名は拡張子を除いたファイル名です（`ne_10m_lakes` など）
- ソースは `sources` の順に読まれます。Natural Earth の湖は OSM の湖より先に読まれ、名前と位置で照合されます

### Planetiler との違い

- **決定的な順序**：Planetiler では同じ `sort_key` のフィーチャーと同順位の路線リレーションは並列読み込みの順に依存します。Planetore は ID で並べるのでビルドが決定的になりますが、`poi` の同順位の入れ替わりや、重なる路線リレーションの優先順位が変わる場合があります。
- **一方通行の道路**（z12–13 の `transportation`）：Planetiler は一方通行の道路をマージしません。Planetore は向きが保たれる場合（ある線の終点が別の線の始点で、他に接続する線が無い場合）にマージし、合計長を保ったままフィーチャー数を減らします。
- **ポリゴンのマージ**（z12 以下の `landuse`、z13 の `building`）：Planetiler と同じく、近いポリゴンをバッファーで囲んで結合し元に戻した後、0.1ピクセルの許容誤差で簡略化します。
- **Wikidata 翻訳**：Planetiler の `--fetch-wikidata` / `--use-wikidata` は `planetore wikidata` と `build --wikidata FILE` に対応します。`wikidata_names.json` の形式は互換です。どちらもデフォルトではオフです。
- **転写**（`transliterate: true`）：Planetiler は ICU の `Any-Latin` を使います。Planetore はキリル文字、ギリシャ文字、ハングル、ジョージア文字、アルメニア文字を地図向けのローマ字方式で転写し、日本語名は変えません（スキーマ版は `romanize` で日本語をローマ字化できます）。どちらもデフォルトではオフです。

## wasm-plugin

`examples/wasm-plugin` は OSM の道路を `roads` レイヤーに出力し、タイル内で同じ名前の線のうち最も長い線にだけ `name` を残す WASM プラグインです（レイヤー後処理）。

```bash
cd examples/wasm-plugin
cargo build --release --target wasm32-unknown-unknown
```

ビルドされるモジュールは `target/wasm32-unknown-unknown/release/planetore_wasm_example.wasm` です。プロトコルとスキーマ設定は [プラグイン](/ja/guides/plugins/#wasm-プラグイン) を参照してください。
