//! `build --explain`: featurizes only the given features and shows which rule or plugin emitted
//! them to which layer, at which zooms and with which attributes (to debug missing features).
//!
//! Wraps the plugin and passes it only the features with the given IDs. Nothing else is emitted,
//! so the output tiles contain just those features (viewable with `serve`).

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use planetore_core::feature::{ElementKind, Feature, LayerData, RelationInfo, SourceFeature};
use planetore_core::mvt::decode_tile;
use planetore_core::{
    FinishedFeature, Geometry, LayerInfo, LayerRegistry, Plugin, TileCoord, TileFeature,
};

/// Feature to inspect: element type (`None` matches any) and ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    kind: Option<u8>,
    id: i64,
}

impl Target {
    /// `w123` / `way/123` / `n1` / `node/1` / `r5` / `relation/5`, or `123` for any type.
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (kind, num) = if let Some((k, n)) = s.split_once('/') {
            (Some(k), n)
        } else {
            match s.find(|c: char| c.is_ascii_digit() || c == '-') {
                Some(0) => (None, s),
                Some(i) => (Some(&s[..i]), &s[i..]),
                None => bail!("bad feature id '{s}' (e.g. w123, way/123, n1, r5 or 123)"),
            }
        };
        let kind = match kind {
            None => None,
            Some("n" | "node") => Some(ElementKind::Node as u8),
            Some("w" | "way") => Some(ElementKind::Way as u8),
            Some("r" | "rel" | "relation") => Some(ElementKind::Relation as u8),
            Some(k) => bail!("bad feature kind '{k}' in '{s}' (node / way / relation)"),
        };
        let id = num
            .parse()
            .map_err(|_| anyhow::anyhow!("bad feature id '{s}'"))?;
        Ok(Self { kind, id })
    }

    fn matches(&self, kind: ElementKind, id: i64) -> bool {
        self.id == id && self.kind.is_none_or(|k| k == kind as u8)
    }

    /// Whether a feature ID (`OSM ID × 10 + type`) matches.
    fn matches_feature_id(&self, fid: u64) -> bool {
        let base = self.id.unsigned_abs().wrapping_mul(10);
        match self.kind {
            Some(k) => fid == base + k as u64,
            None => fid >= base && fid < base + 4,
        }
    }
}

fn kind_name(kind: ElementKind) -> &'static str {
    match kind {
        ElementKind::Node => "node",
        ElementKind::Way => "way",
        ElementKind::Relation => "relation",
        ElementKind::Other => "feature",
    }
}

/// An input feature that was found.
#[derive(Debug, Default)]
struct Found {
    tags: Vec<(String, String)>,
    geometry: Vec<&'static str>,
    /// Plugin name -> description of an emitted feature.
    outputs: Vec<(String, String)>,
    /// Plugin name -> per-rule decision (when the plugin returns explanations).
    reasons: Vec<(String, String)>,
}

/// What the wrapping plugin collected.
#[derive(Default)]
pub struct Recorder {
    /// (source, type, ID) -> what was found.
    found: Mutex<BTreeMap<(String, &'static str, i64), Found>>,
    /// Features emitted after reading finished (plugin, description).
    finished: Mutex<Vec<(String, String)>>,
}

/// Wraps a plugin.
pub struct ExplainPlugin {
    inner: Arc<dyn Plugin>,
    targets: Vec<Target>,
    recorder: Arc<Recorder>,
    layers: LayerRegistry,
}

impl ExplainPlugin {
    pub fn wrap(
        inner: Arc<dyn Plugin>,
        targets: &[Target],
        recorder: &Arc<Recorder>,
        layers: &LayerRegistry,
    ) -> Arc<dyn Plugin> {
        Arc::new(Self {
            inner,
            targets: targets.to_vec(),
            recorder: recorder.clone(),
            layers: layers.clone(),
        })
    }

    fn wanted(&self, f: &SourceFeature<'_>) -> bool {
        self.targets.iter().any(|t| t.matches(f.kind, f.id))
    }

    fn describe(&self, f: &Feature) -> String {
        let layer = &self.layers.get(f.layer).name;
        let (gtype, points) = match &f.geometry {
            Geometry::Point(p) => ("point", p.len()),
            Geometry::Line(ls) => ("line", ls.iter().map(Vec::len).sum()),
            Geometry::Polygon(ps) => ("polygon", ps.iter().flatten().map(Vec::len).sum()),
        };
        let mut s = format!(
            "{layer} z{}-{} {gtype} ({points} points)",
            f.min_zoom, f.max_zoom
        );
        if f.sort_key != 0 {
            let _ = write!(s, " sort_key {}", f.sort_key);
        }
        if f.min_pixel_size != 1.0 {
            let _ = write!(s, " min_pixel_size {}", f.min_pixel_size);
        }
        for a in &f.attrs {
            let _ = write!(s, "\n        {} = {}", a.key, a.value);
            if a.min_zoom > f.min_zoom {
                let _ = write!(s, "  (z{}+)", a.min_zoom);
            }
        }
        s
    }
}

impl Plugin for ExplainPlugin {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn wants_relations(&self) -> bool {
        self.inner.wants_relations()
    }

    fn preprocess_relation(&self, relation: &RelationInfo<'_>) {
        self.inner.preprocess_relation(relation)
    }

    fn source_min_zoom(&self, source: &str) -> Option<u8> {
        self.inner.source_min_zoom(source)
    }

    fn process_feature(&self, feature: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !self.wanted(feature) {
            return;
        }
        let start = out.len();
        self.inner.process_feature(feature, out);
        let mut found = self.recorder.found.lock().unwrap();
        let e = found
            .entry((
                feature.source.to_string(),
                kind_name(feature.kind),
                feature.id,
            ))
            .or_default();
        if e.tags.is_empty() && e.geometry.is_empty() {
            e.tags = feature
                .tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let g = feature.geometry;
            for (ok, name) in [
                (g.can_be_point(), "point"),
                (g.can_be_line(), "line"),
                (g.can_be_polygon(), "polygon"),
            ] {
                if ok {
                    e.geometry.push(name);
                }
            }
        }
        for line in self.inner.explain(feature) {
            e.reasons.push((self.inner.name().to_string(), line));
        }
        for f in &out[start..] {
            e.outputs
                .push((self.inner.name().to_string(), self.describe(f)));
        }
    }

    fn finish_source(&self, source: &str, out: &mut Vec<FinishedFeature>) {
        let start = out.len();
        self.inner.finish_source(source, out);
        self.keep_finished(out, start);
    }

    fn finish_all(&self, out: &mut Vec<FinishedFeature>) {
        let start = out.len();
        self.inner.finish_all(out);
        self.keep_finished(out, start);
    }

    fn postprocess_layer(&self, tile: TileCoord, layer: &LayerInfo, f: &mut Vec<TileFeature>) {
        self.inner.postprocess_layer(tile, layer, f)
    }

    fn postprocess_tile(&self, tile: TileCoord, layers: &mut Vec<LayerData>) {
        self.inner.postprocess_tile(tile, layers)
    }

    fn patch_targets(&self, source: &str, layer: &LayerInfo) -> bool {
        self.inner.patch_targets(source, layer)
    }

    fn patch_checks(&self, source: &str, layer: &LayerInfo) -> bool {
        self.inner.patch_checks(source, layer)
    }

    fn patch_keep(&self, feature: &Feature) -> bool {
        self.inner.patch_keep(feature)
    }

    fn patch_touches(&self, tile: TileCoord) -> bool {
        self.inner.patch_touches(tile)
    }

    fn patch_tile(&self, tile: TileCoord) -> Option<Box<dyn planetore_core::TilePatch + '_>> {
        self.inner.patch_tile(tile)
    }

    fn fill_tiles_ignore_position(&self) -> bool {
        self.inner.fill_tiles_ignore_position()
    }
}

impl ExplainPlugin {
    /// Keeps only the inspected features among those emitted after reading finished.
    fn keep_finished(&self, out: &mut Vec<FinishedFeature>, start: usize) {
        let mut i = start;
        while i < out.len() {
            let fid = out[i].feature.id;
            if self.targets.iter().any(|t| t.matches_feature_id(fid)) {
                self.recorder.finished.lock().unwrap().push((
                    self.inner.name().to_string(),
                    format!(
                        "{} (from {})",
                        self.describe(&out[i].feature),
                        out[i].source
                    ),
                ));
                i += 1;
            } else {
                out.swap_remove(i);
            }
        }
    }
}

/// Which layers and zooms of the output tiles the inspected features survived in, and in how many
/// tiles.
fn in_tiles(
    output: &Path,
    targets: &[Target],
) -> Result<BTreeMap<(u64, String), BTreeMap<u8, usize>>> {
    let mut out: BTreeMap<(u64, String), BTreeMap<u8, usize>> = BTreeMap::new();
    let r = planetore_core::mbtiles::open_as_pmtiles(output)?;
    for e in r.entries()? {
        let data = r.entry_data(&e)?;
        let raw = planetore_core::pmtiles::tile_as_mvt(&r.header, data)?;
        let layers = decode_tile(&raw)
            .with_context(|| format!("tile {}", TileCoord::from_tile_id(e.tile_id)))?;
        for n in 0..e.run_length as u64 {
            let z = TileCoord::from_tile_id(e.tile_id + n).z;
            for l in &layers {
                for f in &l.features {
                    let fid = f.id.unwrap_or(0);
                    if targets.iter().any(|t| t.matches_feature_id(fid)) {
                        *out.entry((fid, l.name.clone()))
                            .or_default()
                            .entry(z)
                            .or_default() += 1;
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Renders the collected results as text.
pub fn report(recorder: &Recorder, targets: &[Target], output: &Path) -> Result<String> {
    let mut s = String::new();
    let found = recorder.found.lock().unwrap();
    for t in targets {
        let any = found
            .keys()
            .any(|(_, k, id)| *id == t.id && t.kind.is_none_or(|kk| kind_name(kind_of(kk)) == *k));
        if !any {
            let _ = writeln!(
                s,
                "{}: not read from any source (no tags, outside the sources, or not in the input)\n",
                match t.kind {
                    Some(k) => format!("{} {}", kind_name(kind_of(k)), t.id),
                    None => t.id.to_string(),
                }
            );
        }
    }
    for ((source, kind, id), f) in found.iter() {
        let _ = writeln!(
            s,
            "{kind} {id} (source '{source}', {})",
            f.geometry.join(" / ")
        );
        for (k, v) in &f.tags {
            let _ = writeln!(s, "    {k}={v}");
        }
        for (plugin, r) in &f.reasons {
            let _ = writeln!(s, "  [{plugin}] {r}");
        }
        if f.outputs.is_empty() {
            let _ = writeln!(s, "  -> no rule or plugin made a feature from it");
        }
        for (plugin, d) in &f.outputs {
            let _ = writeln!(s, "  -> [{plugin}] {d}");
        }
        let _ = writeln!(s);
    }
    for (plugin, d) in recorder.finished.lock().unwrap().iter() {
        let _ = writeln!(s, "made after reading -> [{plugin}] {d}\n");
    }
    let tiles = in_tiles(output, targets)?;
    if tiles.is_empty() {
        let _ = writeln!(s, "in the tiles: none");
    } else {
        let _ = writeln!(s, "in the tiles (feature id, layer: zoom × tiles):");
        for ((fid, layer), zs) in &tiles {
            let zs: Vec<String> = zs.iter().map(|(z, n)| format!("z{z}×{n}")).collect();
            let _ = writeln!(s, "  {fid} {layer}: {}", zs.join(" "));
        }
    }
    Ok(s)
}

fn kind_of(k: u8) -> ElementKind {
    match k {
        1 => ElementKind::Node,
        2 => ElementKind::Way,
        3 => ElementKind::Relation,
        _ => ElementKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::feature::feature_id;

    #[test]
    fn parse_targets() {
        let w = Target::parse("w123").unwrap();
        assert_eq!(w, Target::parse("way/123").unwrap());
        assert!(w.matches(ElementKind::Way, 123));
        assert!(!w.matches(ElementKind::Node, 123));
        assert!(w.matches_feature_id(feature_id(ElementKind::Way, 123)));
        assert!(!w.matches_feature_id(feature_id(ElementKind::Relation, 123)));
        let any = Target::parse("123").unwrap();
        assert!(any.matches(ElementKind::Relation, 123));
        assert!(any.matches_feature_id(1233));
        assert!(Target::parse("x5").is_err());
        assert!(Target::parse("way/abc").is_err());
    }
}
