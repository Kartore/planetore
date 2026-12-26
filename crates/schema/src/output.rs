//! `output:` output settings. They are defaults for the `planetore build` options (`-o`,
//! `--bounds`, `--tile-type`, `--tile-compression`, `--max-tile-size`); given options win.
//!
//! ```yaml
//! output:
//!   path: out/parks.pmtiles          # relative to the schema file (or s3://... / gs://...)
//!   bounds: [139.5, 35.5, 140.0, 35.9]
//!   tile_type: mlt
//!   tile_compression: gzip
//!   max_tile_size: 300               # KiB
//!   max_tile_features: 200000
//!   fail_on_oversize: true
//!   tilestats: true                  # or {attributes_limit: 1000, sample_values_limit: 1000, values_limit: 100}
//! ```

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use planetore_core::pmtiles::{TileCompression, TileType};
use serde::Deserialize;

/// Area to output
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bounds {
    /// Do not clip to an area
    World,
    /// `[west, south, east, north]` in degrees
    Box([f64; 4]),
}

/// Parses `world` (`planet`) or `west,south,east,north`
pub fn parse_bounds(s: &str) -> Result<Bounds, String> {
    if matches!(s.trim(), "world" | "planet") {
        return Ok(Bounds::World);
    }
    let v: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|e| format!("bounds: {e}"))?;
    let [w, so, e, n] = v[..] else {
        return Err("bounds must be west,south,east,north".into());
    };
    check_box([w, so, e, n]).map_err(|_| format!("bad bounds {s} (west,south,east,north)"))
}

fn check_box(b: [f64; 4]) -> Result<Bounds, ()> {
    let [w, s, e, n] = b;
    if w < e && s < n && (-180.0..=180.0).contains(&w) && (-180.0..=180.0).contains(&e) {
        Ok(Bounds::Box(b))
    } else {
        Err(())
    }
}

/// Loaded output settings (`None` for fields not written)
#[derive(Debug, Clone, Default)]
pub struct Output {
    /// Output file (resolved against the schema file's directory)
    pub path: Option<PathBuf>,
    pub bounds: Option<Bounds>,
    pub tile_type: Option<TileType>,
    pub tile_compression: Option<TileCompression>,
    /// Max tile size (KiB, after compression)
    pub max_tile_size: Option<u64>,
    /// Max features per tile
    pub max_tile_features: Option<u64>,
    /// Fail if a tile still exceeds the limits after coalescing and dropping
    pub fail_on_oversize: Option<bool>,
    /// Include tilestats in the metadata
    pub tilestats: Option<bool>,
    /// tilestats limits (attributes, distinct values counted, values listed)
    pub tilestats_limits: [Option<u64>; 3],
}

/// Output settings (defaults for `planetore build` options; options given take precedence)
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawOutput {
    /// Output file, relative to the schema file, or an `s3://` / `gs://` URL. As with `-o`, a
    /// `.mbtiles` extension writes MBTiles and a trailing `/` writes a `{z}/{x}/{y}` directory
    #[serde(default)]
    path: Option<String>,
    /// Area to output: `[west, south, east, north]` in degrees or `"west,south,east,north"`; `world`
    /// (or `planet`) for the whole world. Defaults to the bounds in the OSM PBF header
    #[serde(default)]
    bounds: Option<RawBounds>,
    /// Tile format (`mvt` / `mlt`, default `mvt`)
    #[serde(default)]
    tile_type: Option<RawTileType>,
    /// Tile compression (`gzip` / `none`, default `gzip`)
    #[serde(default)]
    tile_compression: Option<RawTileCompression>,
    /// Max tile size (KiB after compression, default 500). Larger tiles are reduced by merging
    /// `coalesce_as_needed` layers and thinning `drop_as_needed` layers (not at max zoom for
    /// thinning)
    #[serde(default)]
    max_tile_size: Option<u64>,
    /// Max features per tile (unlimited by default). Tiles over it are reduced as for the size limit:
    /// `coalesce_as_needed` layers are merged and `drop_as_needed` layers are thinned
    #[serde(default)]
    max_tile_features: Option<u64>,
    /// Fail if a tile still exceeds a limit (size or feature count) after coalescing and dropping
    /// (default false: warn)
    #[serde(default)]
    fail_on_oversize: Option<bool>,
    /// Write `tilestats` into the metadata (Mapbox tilestats format: per-layer feature count,
    /// geometry, attribute value samples and ranges; default false). Counts features at max zoom
    #[serde(default)]
    tilestats: Option<RawTilestats>,
}

/// `tilestats`: `true` or limits
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawTilestats {
    On(bool),
    With(RawTilestatsLimits),
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawTilestatsLimits {
    /// Number of attributes listed (default 1000; tippecanoe `--tile-stats-attributes-limit`)
    #[serde(default)]
    attributes_limit: Option<u64>,
    /// Number of distinct values counted (default 1000; `count` caps here;
    /// `--tile-stats-sample-values-limit`)
    #[serde(default)]
    sample_values_limit: Option<u64>,
    /// Number of sample values listed (default 100; `--tile-stats-values-limit`)
    #[serde(default)]
    values_limit: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawBounds {
    Box([f64; 4]),
    Text(String),
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum RawTileType {
    Mvt,
    Mlt,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum RawTileCompression {
    Gzip,
    None,
}

/// Whether `s` starts with a URL scheme (`s3://`, `https://`, ...). Such paths are kept as they
/// are rather than joined to the schema's directory.
pub(crate) fn has_url_scheme(s: &str) -> bool {
    s.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// `output.path`: object storage URLs as they are, other paths relative to the schema.
fn output_path(p: &str, base_dir: &Path) -> Result<PathBuf> {
    if !has_url_scheme(p) {
        return Ok(base_dir.join(p));
    }
    let url = PathBuf::from(p);
    if !planetore_core::output::is_remote(&url) {
        bail!(
            "output.path: {p}: only {} URLs can be written",
            planetore_core::output::REMOTE_SCHEMES.join(" and ")
        );
    }
    Ok(url)
}

impl RawOutput {
    pub(crate) fn resolve(self, base_dir: &Path) -> Result<Output> {
        let bounds = match self.bounds {
            None => None,
            Some(RawBounds::Box(b)) => Some(check_box(b).map_err(|()| {
                anyhow::anyhow!("output.bounds: bad bounds {b:?} ([west, south, east, north])")
            })?),
            Some(RawBounds::Text(s)) => {
                Some(parse_bounds(&s).map_err(|e| anyhow::anyhow!("output.bounds: {e}"))?)
            }
        };
        if self.max_tile_size == Some(0) {
            bail!("output.max_tile_size: must be above 0 (KiB)");
        }
        if self.max_tile_features == Some(0) {
            bail!("output.max_tile_features: must be above 0");
        }
        Ok(Output {
            path: self.path.map(|p| output_path(&p, base_dir)).transpose()?,
            bounds,
            tile_type: self.tile_type.map(|t| match t {
                RawTileType::Mvt => TileType::Mvt,
                RawTileType::Mlt => TileType::Mlt,
            }),
            tile_compression: self.tile_compression.map(|c| match c {
                RawTileCompression::Gzip => TileCompression::Gzip,
                RawTileCompression::None => TileCompression::None,
            }),
            max_tile_size: self.max_tile_size,
            max_tile_features: self.max_tile_features,
            fail_on_oversize: self.fail_on_oversize,
            tilestats: self
                .tilestats
                .map(|t| !matches!(t, RawTilestats::On(false))),
            tilestats_limits: match self.tilestats {
                Some(RawTilestats::With(l)) => {
                    [l.attributes_limit, l.sample_values_limit, l.values_limit]
                }
                _ => [None; 3],
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_are_parsed() {
        assert_eq!(parse_bounds("world"), Ok(Bounds::World));
        assert_eq!(
            parse_bounds("139.5, 35.5,140,35.9"),
            Ok(Bounds::Box([139.5, 35.5, 140.0, 35.9]))
        );
        assert!(parse_bounds("140,35.5,139.5,35.9").is_err());
        assert!(parse_bounds("1,2,3").is_err());
    }

    /// `output:` paths are relative to the schema file; bounds may be an array or a string
    #[test]
    fn output_is_read_from_the_schema() {
        let s = crate::Schema::from_yaml(
            "name: t\noutput: {path: out/a.pmtiles, bounds: [139, 35, 140, 36], tile_type: mlt, \
             tile_compression: none, max_tile_size: 300, max_tile_features: 1000, \
             fail_on_oversize: true}\nlayers: []\n",
            Path::new("/recipes"),
        )
        .unwrap();
        let o = &s.output;
        assert_eq!(o.path.as_deref(), Some(Path::new("/recipes/out/a.pmtiles")));
        assert_eq!(o.bounds, Some(Bounds::Box([139.0, 35.0, 140.0, 36.0])));
        assert_eq!(o.tile_type, Some(TileType::Mlt));
        assert_eq!(o.tile_compression, Some(TileCompression::None));
        assert_eq!(o.max_tile_size, Some(300));
        assert_eq!(o.max_tile_features, Some(1000));
        assert_eq!(o.fail_on_oversize, Some(true));

        let s = crate::Schema::from_yaml(
            "name: t\noutput: {bounds: world}\nlayers: []\n",
            Path::new("."),
        )
        .unwrap();
        assert_eq!(s.output.bounds, Some(Bounds::World));
        assert!(s.output.path.is_none() && s.output.tile_type.is_none());

        for bad in [
            "{tile_type: png}",
            "{tile_compression: zstd}",
            "{bounds: [10, 5, 0, 6]}",
            "{bounds: '1,2,3'}",
            "{max_tile_size: 0}",
            "{pth: a.pmtiles}",
        ] {
            let y = format!("name: t\noutput: {bad}\nlayers: []\n");
            assert!(
                crate::Schema::from_yaml(&y, Path::new(".")).is_err(),
                "{bad}"
            );
        }
    }

    /// `extends` merges `output` per field; base paths resolve from the base's location
    #[test]
    fn extends_merges_output_by_field() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("base")).unwrap();
        std::fs::write(
            dir.path().join("base/base.yaml"),
            "name: b\noutput: {path: out.pmtiles, tile_type: mlt, max_tile_size: 300}\nlayers: []\n",
        )
        .unwrap();
        let child = dir.path().join("child.yaml");
        std::fs::write(
            &child,
            "extends: base/base.yaml\noutput: {max_tile_size: 100}\n",
        )
        .unwrap();
        let s = crate::Schema::from_text(
            &std::fs::read_to_string(&child).unwrap(),
            crate::SchemaFormat::Yaml,
            dir.path(),
        )
        .unwrap();
        assert_eq!(s.output.path, Some(dir.path().join("base/out.pmtiles")));
        assert_eq!(s.output.tile_type, Some(TileType::Mlt));
        assert_eq!(s.output.max_tile_size, Some(100));
    }

    /// Object storage URLs are not joined to the schema's directory, also from a base schema
    #[test]
    fn output_urls_are_kept() {
        for url in ["s3://bucket/tiles/a.pmtiles", "gs://bucket/a.mbtiles"] {
            let s = crate::Schema::from_yaml(
                &format!("name: t\noutput: {{path: '{url}'}}\nlayers: []\n"),
                Path::new("conf"),
            )
            .unwrap();
            assert_eq!(s.output.path.as_deref(), Some(Path::new(url)));
            assert!(planetore_core::output::is_remote(
                s.output.path.as_deref().unwrap()
            ));

            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("base")).unwrap();
            std::fs::write(
                dir.path().join("base/base.yaml"),
                format!("name: b\noutput: {{path: '{url}'}}\nlayers: []\n"),
            )
            .unwrap();
            std::fs::create_dir(dir.path().join("conf")).unwrap();
            let s = crate::Schema::from_text(
                "extends: ../base/base.yaml\n",
                crate::SchemaFormat::Yaml,
                &dir.path().join("conf"),
            )
            .unwrap();
            assert_eq!(s.output.path.as_deref(), Some(Path::new(url)));
        }
        let e = crate::Schema::from_yaml(
            "name: t\noutput: {path: 'https://example.com/a.pmtiles'}\nlayers: []\n",
            Path::new("."),
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("only s3:// and gs://"), "{e:#}");
        assert!(super::has_url_scheme("s3://b/k") && super::has_url_scheme("https://x"));
        assert!(!super::has_url_scheme("out/a.pmtiles") && !super::has_url_scheme("C:/a"));
    }
}
