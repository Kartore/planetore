//! Patches: delete or cut features of chosen sources under a mask polygon, after tiling.
//!
//! Each patch is a [`Plugin`] using the patch hooks of `planetore-core`:
//!
//! - `clip`: while reading, features that a target source emits (into a target layer) are tagged
//!   ([`Plugin::patch_targets`]). While assembling a tile whose extent overlaps the mask's bbox, the
//!   mask is projected into the tile and each tagged feature is cut in tile coordinates
//!   ([`Plugin::patch_tile`]). Other tiles are assembled exactly as without the patch
//! - `drop`: while reading, each targeted feature is tested as a whole against the mask, before
//!   tiling ([`Plugin::patch_keep`]); one that meets it is left out of every tile and zoom
//!
//! Features to insert are not handled here: they are an ordinary source read by the schema.

pub mod mask;

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use planetore_core::{LayerInfo, Plugin, TileCoord, TileFeature, TilePatch};

pub use mask::{Location, Mask, TileMask};

/// What happens to targeted features that meet the mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchMode {
    /// Keep the parts outside the mask.
    Clip,
    /// Delete the whole feature, from every tile and zoom, if any part of it meets the mask
    /// (decided on its geometry before tiling).
    Drop,
}

impl PatchMode {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "clip" => Self::Clip,
            "drop" => Self::Drop,
            _ => bail!("unknown patch mode '{s}' (clip / drop)"),
        })
    }
}

/// One patch.
#[derive(Debug, Clone)]
pub struct Patch {
    name: String,
    mode: PatchMode,
    /// Source names whose features are targeted.
    targets: BTreeSet<String>,
    /// Layers whose features are targeted (`None`: all).
    layers: Option<BTreeSet<String>>,
    mask: Mask,
}

impl Patch {
    pub fn new(
        name: &str,
        mode: PatchMode,
        targets: impl IntoIterator<Item = String>,
        layers: Option<Vec<String>>,
        mask: Mask,
    ) -> Self {
        Self {
            name: name.to_string(),
            mode,
            targets: targets.into_iter().collect(),
            layers: layers.map(|l| l.into_iter().collect()),
            mask,
        }
    }

    pub fn mode(&self) -> PatchMode {
        self.mode
    }

    pub fn mask(&self) -> &Mask {
        &self.mask
    }
}

/// Reads the polygons of mask files (any external format; the type is inferred from the extension
/// unless `kind` is given).
pub fn load_mask(paths: &[impl AsRef<Path>], kind: Option<&str>) -> Result<Mask> {
    let mut geometries = Vec::new();
    let mut skipped = 0usize;
    for path in paths {
        let path = path.as_ref();
        let kind = match kind {
            Some(k) => k,
            None => planetore_sources::infer_type(path).with_context(|| {
                format!(
                    "cannot tell the type of mask {} from its extension",
                    path.display()
                )
            })?,
        };
        let rows =
            planetore_sources::read_table_with_geometry(kind, path, &Default::default(), None)
                .with_context(|| format!("read mask {}", path.display()))?;
        for (_, g) in rows {
            match g {
                Some(g @ planetore_core::Geometry::Polygon(_)) => geometries.push(g),
                _ => skipped += 1,
            }
        }
    }
    if skipped > 0 {
        log::warn!("mask: skipped {skipped} features that are not polygons");
    }
    Mask::new(geometries).context("the mask has no polygons")
}

impl Plugin for Patch {
    fn name(&self) -> &str {
        &self.name
    }

    /// `clip` cuts tagged features per tile.
    fn patch_targets(&self, source: &str, layer: &LayerInfo) -> bool {
        self.mode == PatchMode::Clip && self.targets_layer(source, layer)
    }

    /// `drop` decides on whole features before tiling.
    fn patch_checks(&self, source: &str, layer: &LayerInfo) -> bool {
        self.mode == PatchMode::Drop && self.targets_layer(source, layer)
    }

    fn patch_keep(&self, feature: &planetore_core::Feature) -> bool {
        !self.mask.intersects(&feature.geometry)
    }

    fn patch_touches(&self, tile: TileCoord) -> bool {
        self.mode == PatchMode::Clip && self.mask.touches(tile)
    }

    fn patch_tile(&self, tile: TileCoord) -> Option<Box<dyn TilePatch + '_>> {
        if self.mode != PatchMode::Clip {
            return None;
        }
        Some(Box::new(Cut {
            mask: self.mask.in_tile(tile)?,
        }))
    }

    /// Tiles the patch changes are left out of the fill cache by the pipeline.
    fn fill_tiles_ignore_position(&self) -> bool {
        true
    }
}

impl Patch {
    fn targets_layer(&self, source: &str, layer: &LayerInfo) -> bool {
        self.targets.contains(source)
            && self.layers.as_ref().is_none_or(|l| l.contains(&layer.name))
    }
}

/// `clip` applied to one tile.
struct Cut {
    mask: TileMask,
}

impl TilePatch for Cut {
    fn apply(&self, feature: &mut TileFeature) -> bool {
        self.mask.cut(&mut feature.geometry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::geom::TileGeometry;
    use planetore_core::{Geometry, Value};

    fn patch(mode: PatchMode) -> Patch {
        // World square 0.25..0.5 (exactly tile 2/1/1).
        let ring = vec![
            [0.25, 0.25],
            [0.5, 0.25],
            [0.5, 0.5],
            [0.25, 0.5],
            [0.25, 0.25],
        ];
        let mask = Mask::new([Geometry::Polygon(vec![vec![ring]])]).unwrap();
        Patch::new(
            "test",
            mode,
            ["osm".to_string()],
            Some(vec!["roads".to_string()]),
            mask,
        )
    }

    fn feature(g: TileGeometry) -> TileFeature {
        TileFeature {
            id: 12,
            sort_key: 0,
            attrs: vec![("class".into(), Value::from("x"))],
            geometry: g,
        }
    }

    #[test]
    fn targets_sources_and_layers() {
        let p = patch(PatchMode::Clip);
        assert!(p.patch_targets("osm", &LayerInfo::new("roads")));
        assert!(!p.patch_targets("osm", &LayerInfo::new("water")));
        assert!(!p.patch_targets("ne", &LayerInfo::new("roads")));
        assert!(!p.patch_checks("osm", &LayerInfo::new("roads")));
        // drop checks whole features instead of tagging them for tiles.
        let p = patch(PatchMode::Drop);
        assert!(p.patch_checks("osm", &LayerInfo::new("roads")));
        assert!(!p.patch_checks("osm", &LayerInfo::new("water")));
        assert!(!p.patch_targets("osm", &LayerInfo::new("roads")));
        assert!(!p.patch_touches(TileCoord::new(2, 1, 1)));
    }

    #[test]
    fn leaves_far_tiles_alone() {
        let p = patch(PatchMode::Clip);
        assert!(p.patch_touches(TileCoord::new(2, 1, 1)));
        assert!(p.patch_touches(TileCoord::new(3, 2, 2)));
        assert!(!p.patch_touches(TileCoord::new(3, 6, 6)));
        assert!(!p.patch_touches(TileCoord::new(14, 0, 0)));
    }

    #[test]
    fn clip_keeps_the_outside() {
        let p = patch(PatchMode::Clip);
        // Tile 3/3/2 is half inside the mask (the mask's right edge is at x = 0.5 = tile x 4).
        let t = p.patch_tile(TileCoord::new(3, 3, 2)).unwrap();
        let mut f = feature(TileGeometry::Line(vec![vec![[2048, 100], [6144, 100]]]));
        assert!(t.apply(&mut f));
        assert_eq!(
            f.geometry,
            TileGeometry::Line(vec![vec![[4096, 100], [6144, 100]]])
        );
        assert_eq!(f.attrs.len(), 1);
        let mut inside = feature(TileGeometry::Point(vec![[100, 100]]));
        assert!(!t.apply(&mut inside));
    }

    #[test]
    fn drop_decides_on_whole_features() {
        let p = patch(PatchMode::Drop);
        assert!(p.patch_tile(TileCoord::new(3, 3, 2)).is_none());
        let line =
            |pts: Vec<[f64; 2]>| planetore_core::Feature::new(0, 12, Geometry::Line(vec![pts]));
        // A long line reaching far from the mask, crossing it.
        assert!(!p.patch_keep(&line(vec![[0.4, 0.3], [0.9, 0.3]])));
        // Touching the mask's boundary counts.
        assert!(!p.patch_keep(&line(vec![[0.5, 0.1], [0.5, 0.9]])));
        assert!(p.patch_keep(&line(vec![[0.6, 0.1], [0.9, 0.9]])));
        // A polygon around the mask meets it; a point in nothing does not.
        let around = vec![vec![
            [0.1, 0.1],
            [0.9, 0.1],
            [0.9, 0.9],
            [0.1, 0.9],
            [0.1, 0.1],
        ]];
        let f = planetore_core::Feature::new(0, 13, Geometry::Polygon(vec![around]));
        assert!(!p.patch_keep(&f));
        let pt = planetore_core::Feature::new(0, 11, Geometry::Point(vec![[0.2, 0.2]]));
        assert!(p.patch_keep(&pt));
    }

    #[test]
    fn parses_modes() {
        assert_eq!(PatchMode::parse("clip").unwrap(), PatchMode::Clip);
        assert_eq!(PatchMode::parse("drop").unwrap(), PatchMode::Drop);
        assert!(PatchMode::parse("erase").is_err());
    }
}
