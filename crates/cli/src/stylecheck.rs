//! Checks a style (MapLibre / Mapbox GL JSON) against the output tiles (`planetore check-style`).
//!
//! Collects the `source-layer`s and attributes used by the style's layers (`get` / `has` in
//! filter, layout and paint expressions, legacy filters, `{name}`-style string tokens, and
//! `property` functions) and checks them against the tile metadata (`vector_layers`). With
//! `values`, also reads the tiles to check that each value compared in filters and `match`
//! occurs at least once.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use planetore_core::feature::Value;
use planetore_core::pmtiles::{Entry, PmtilesReader};
use rayon::prelude::*;
use serde_json::Value as J;

/// One entry of the tile metadata's `vector_layers`
#[derive(Debug, Clone, Default)]
pub struct TileLayer {
    pub minzoom: u8,
    pub fields: BTreeSet<String>,
}

pub fn tile_layers(meta: &J) -> BTreeMap<String, TileLayer> {
    let mut out = BTreeMap::new();
    for l in meta["vector_layers"].as_array().into_iter().flatten() {
        let Some(id) = l["id"].as_str() else {
            continue;
        };
        out.insert(
            id.to_string(),
            TileLayer {
                minzoom: l["minzoom"].as_u64().unwrap_or(0).min(255) as u8,
                fields: l["fields"]
                    .as_object()
                    .map(|f| f.keys().cloned().collect())
                    .unwrap_or_default(),
            },
        );
    }
    out
}

/// Attributes used by one style layer, and the values compared against them
#[derive(Debug, Default, PartialEq)]
pub struct Refs {
    pub fields: BTreeSet<String>,
    /// attribute -> values compared for equality (integral numbers without a decimal point)
    pub values: BTreeMap<String, BTreeSet<String>>,
    /// Looks up attribute names built by expressions (`["get", ["concat", "name:", …]]`) or
    /// uses all of them via `["properties"]`
    pub dynamic: bool,
}

impl Refs {
    fn value(&mut self, field: &str, v: &J) {
        let s = match v {
            J::String(s) => s.clone(),
            J::Number(n) => number(n.as_f64().unwrap_or(f64::NAN)),
            J::Bool(b) => b.to_string(),
            _ => return,
        };
        self.values.entry(field.to_string()).or_default().insert(s);
    }
}

fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Names in legacy filters and expressions that are not attributes
fn special(field: &str) -> bool {
    field.starts_with('$')
}

/// Attribute name of `["get", "class"]` (excluding the 3-argument `get` from another object)
fn get_field(v: &J) -> Option<&str> {
    match v.as_array()?.as_slice() {
        [J::String(op), J::String(f)] if op == "get" => Some(f),
        _ => None,
    }
}

/// Walks expressions, filters and functions, collecting attributes and compared values
pub fn collect_refs(v: &J, refs: &mut Refs) {
    match v {
        J::Array(a) => {
            let Some(J::String(op)) = a.first() else {
                a.iter().for_each(|x| collect_refs(x, refs));
                return;
            };
            match (op.as_str(), &a[1..]) {
                ("literal", _) => return,
                ("properties", _) => {
                    refs.dynamic = true;
                    return;
                }
                ("get" | "has" | "!has", [x, ..]) if !x.is_string() => refs.dynamic = true,
                ("get" | "has", [J::String(f)]) | ("!has", [J::String(f), ..]) => {
                    if !special(f) {
                        refs.fields.insert(f.clone());
                    }
                    return;
                }
                // Legacy comparison ["==", "class", "lake"] (as an expression it would compare
                // two strings, which is meaningless)
                ("==" | "!=" | "<" | "<=" | ">" | ">=", [J::String(f), v]) if !v.is_array() => {
                    if !special(f) {
                        refs.fields.insert(f.clone());
                        if matches!(op.as_str(), "==" | "!=") {
                            refs.value(f, v);
                        }
                    }
                    return;
                }
                // Legacy in: ["in", "class", "a", "b"] (the expression form is
                // ["in", needle, array-or-string expression])
                ("in" | "!in", [J::String(f), rest @ ..])
                    if rest.len() != 1 || !rest[0].is_array() =>
                {
                    if !special(f) {
                        refs.fields.insert(f.clone());
                        rest.iter().for_each(|v| refs.value(f, v));
                    }
                    return;
                }
                // Expression comparison: ["==", ["get", "class"], "lake"]
                ("==" | "!=", [x, y]) => {
                    if let (Some(f), false) = (get_field(x), y.is_array() || y.is_object()) {
                        refs.value(f, y);
                    } else if let (Some(f), false) = (get_field(y), x.is_array() || x.is_object()) {
                        refs.value(f, x);
                    }
                }
                // ["match", ["get", "class"], "a", output, ["b", "c"], output, default]
                ("match", [input, rest @ ..]) => {
                    if let Some(f) = get_field(input) {
                        let labels = rest.len().saturating_sub(1) / 2;
                        for label in rest.iter().step_by(2).take(labels) {
                            match label {
                                J::Array(vs) => vs.iter().for_each(|v| refs.value(f, v)),
                                v => refs.value(f, v),
                            }
                        }
                    }
                }
                // Expression in over a string array:
                // ["in", ["get", "class"], ["literal", ["a", "b"]]]
                ("in" | "!in", [x, y]) => {
                    if let (Some(f), Some(vs)) = (
                        get_field(x),
                        y.as_array()
                            .filter(|l| l.first().and_then(J::as_str) == Some("literal"))
                            .and_then(|l| l.get(1))
                            .and_then(J::as_array),
                    ) {
                        vs.iter().for_each(|v| refs.value(f, v));
                    }
                }
                _ => {}
            }
            a[1..].iter().for_each(|x| collect_refs(x, refs));
        }
        J::Object(o) => {
            // Legacy function: {"property": "rank", "stops": [...]}
            if let Some(J::String(f)) = o.get("property") {
                refs.fields.insert(f.clone());
            }
            o.values().for_each(|x| collect_refs(x, refs));
        }
        _ => {}
    }
}

/// Attributes interpolated into strings (`"{name:latin}\n{name:nonlatin}"`)
fn token_fields(s: &str, refs: &mut Refs) {
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let Some(j) = rest[i..].find('}') else {
            break;
        };
        let f = &rest[i + 1..i + j];
        if !f.is_empty() {
            refs.fields.insert(f.to_string());
        }
        rest = &rest[i + j + 1..];
    }
}

/// References of one style layer (filter, layout, paint)
pub fn layer_refs(layer: &J) -> Refs {
    let mut refs = Refs::default();
    if let Some(f) = layer.get("filter") {
        collect_refs(f, &mut refs);
    }
    if let Some(p) = layer.get("paint") {
        collect_refs(p, &mut refs);
    }
    if let Some(J::Object(l)) = layer.get("layout") {
        for (k, v) in l {
            match v {
                J::String(s) if k == "text-field" || k == "icon-image" => {
                    token_fields(s, &mut refs)
                }
                v => collect_refs(v, &mut refs),
            }
        }
    }
    refs
}

/// Layers and attributes used by a style (what `planetore prune` keeps).
///
/// - Keeps the `source-layer` of each style layer using one of `sources` (including layers with
///   `visibility: none`)
/// - Keeps only the attributes those layers use; if a layer builds attribute names with
///   expressions, all attributes of its source-layer are kept
/// - Zooms come from the style layers' minzoom and maxzoom; with a source `tileSize` of 256, tiles
///   are used one zoom higher
pub fn keep_for_style(
    style: &J,
    sources: &BTreeSet<String>,
) -> BTreeMap<String, planetore_core::prune::KeepLayer> {
    let mut keep: BTreeMap<String, planetore_core::prune::KeepLayer> = BTreeMap::new();
    let mut dynamic: BTreeSet<String> = BTreeSet::new();
    for layer in style["layers"].as_array().into_iter().flatten() {
        let (Some(source), Some(source_layer)) =
            (layer["source"].as_str(), layer["source-layer"].as_str())
        else {
            continue;
        };
        if !sources.contains(source) {
            continue;
        }
        let tile_size = style["sources"][source]["tileSize"]
            .as_f64()
            .unwrap_or(512.0);
        let offset = (512.0 / tile_size).log2();
        let lo = layer["minzoom"].as_f64().unwrap_or(0.0) + offset;
        let hi = layer["maxzoom"].as_f64().unwrap_or(f64::INFINITY) + offset;
        let refs = layer_refs(layer);
        if refs.dynamic {
            dynamic.insert(source_layer.to_string());
        }
        let k = keep.entry(source_layer.to_string()).or_default();
        k.fields
            .get_or_insert_with(BTreeSet::new)
            .extend(refs.fields);
        k.zooms.push((lo, hi));
    }
    for l in dynamic {
        keep.get_mut(&l).unwrap().fields = None;
    }
    keep
}

/// Findings
#[derive(Debug, Default)]
pub struct Report {
    /// Number of style layers checked
    pub checked: usize,
    /// source-layer missing from the tiles -> style layers using it
    pub missing_layers: BTreeMap<String, Vec<String>>,
    /// (source-layer, attribute) -> style layers using it
    pub missing_fields: BTreeMap<(String, String), Vec<String>>,
    /// Style layers whose maxzoom is below the tiles' minzoom for the layer
    /// (layer, maxzoom, tile minzoom)
    pub never_shown: Vec<(String, f64, u8)>,
    /// (source-layer, attribute, value) -> style layers comparing it; only when checking `values`
    pub missing_values: BTreeMap<(String, String, String), Vec<String>>,
}

impl Report {
    pub fn has_errors(&self) -> bool {
        !self.missing_layers.is_empty() || !self.missing_fields.is_empty()
    }
}

/// Names of the vector sources to check; all vector sources if `only` is empty
pub fn vector_sources(style: &J, only: &[String]) -> Result<BTreeSet<String>> {
    let sources = style["sources"]
        .as_object()
        .context("the style has no \"sources\"")?;
    let vector: BTreeSet<String> = sources
        .iter()
        .filter(|(_, s)| s["type"] == "vector")
        .map(|(k, _)| k.clone())
        .collect();
    if only.is_empty() {
        if vector.is_empty() {
            bail!("the style has no vector source");
        }
        return Ok(vector);
    }
    for s in only {
        if !vector.contains(s) {
            bail!(
                "the style has no vector source '{s}' (vector sources: {})",
                vector.iter().cloned().collect::<Vec<_>>().join(", ")
            );
        }
    }
    Ok(only.iter().cloned().collect())
}

/// Checks the style against the tile metadata (values are not checked here)
pub fn check(style: &J, sources: &BTreeSet<String>, meta: &J) -> Report {
    let tiles = tile_layers(meta);
    let mut report = Report::default();
    for layer in style["layers"].as_array().into_iter().flatten() {
        let (Some(id), Some(source), Some(source_layer)) = (
            layer["id"].as_str(),
            layer["source"].as_str(),
            layer["source-layer"].as_str(),
        ) else {
            continue;
        };
        if !sources.contains(source) {
            continue;
        }
        report.checked += 1;
        let Some(t) = tiles.get(source_layer) else {
            report
                .missing_layers
                .entry(source_layer.to_string())
                .or_default()
                .push(id.to_string());
            continue;
        };
        let maxzoom = layer["maxzoom"].as_f64().unwrap_or(24.0);
        if maxzoom <= t.minzoom as f64 {
            report
                .never_shown
                .push((id.to_string(), maxzoom, t.minzoom));
        }
        for f in layer_refs(layer).fields {
            if !t.fields.contains(&f) {
                report
                    .missing_fields
                    .entry((source_layer.to_string(), f))
                    .or_default()
                    .push(id.to_string());
            }
        }
    }
    report
}

/// (source-layer, attribute) -> values present in the tiles
pub type TileValues = BTreeMap<(String, String), BTreeSet<String>>;

/// (source-layer, attribute) pairs the style compares against values
pub fn compared_fields(style: &J, sources: &BTreeSet<String>) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for layer in style["layers"].as_array().into_iter().flatten() {
        if let (Some(source), Some(sl)) = (layer["source"].as_str(), layer["source-layer"].as_str())
            && sources.contains(source)
        {
            for f in layer_refs(layer).values.into_keys() {
                out.insert((sl.to_string(), f));
            }
        }
    }
    out
}

fn value_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::Double(d) => number(*d),
        Value::Bool(b) => b.to_string(),
    }
}

/// Reads the tiles and collects the values of the `wanted` pairs (each distinct content once)
pub fn tile_values(
    r: &PmtilesReader,
    zooms: Option<(u8, u8)>,
    wanted: &BTreeSet<(String, String)>,
) -> Result<TileValues> {
    let in_zoom = |z: u8| zooms.is_none_or(|(lo, hi)| lo <= z && z <= hi);
    let contents = crate::stats::content_tiles(r, in_zoom)?;
    let layers: BTreeSet<&str> = wanted.iter().map(|(l, _)| l.as_str()).collect();
    contents
        .par_iter()
        .map(|&((offset, length), t)| -> Result<TileValues> {
            let e = Entry {
                tile_id: 0,
                offset,
                length,
                run_length: 1,
            };
            let read = || -> Result<_> {
                let d = r.entry_data(&e)?;
                let mvt = planetore_core::pmtiles::tile_as_mvt(&r.header, d)?;
                Ok(planetore_core::mvt::decode_tile(&mvt)?)
            };
            let mut out = TileValues::new();
            for l in read().with_context(|| format!("tile {t}"))? {
                if !layers.contains(l.name.as_str()) {
                    continue;
                }
                for f in &l.features {
                    for (k, v) in &f.attrs {
                        let key = (l.name.clone(), k.clone());
                        if wanted.contains(&key) {
                            out.entry(key).or_default().insert(value_string(v));
                        }
                    }
                }
            }
            Ok(out)
        })
        .try_reduce(TileValues::new, |mut a, b| {
            for (k, v) in b {
                a.entry(k).or_default().extend(v);
            }
            Ok(a)
        })
}

/// Adds compared values that never occur in the tiles to `report`
pub fn check_values(
    style: &J,
    sources: &BTreeSet<String>,
    values: &TileValues,
    report: &mut Report,
) {
    for layer in style["layers"].as_array().into_iter().flatten() {
        let (Some(id), Some(source), Some(sl)) = (
            layer["id"].as_str(),
            layer["source"].as_str(),
            layer["source-layer"].as_str(),
        ) else {
            continue;
        };
        if !sources.contains(source) || report.missing_layers.contains_key(sl) {
            continue;
        }
        for (f, vs) in layer_refs(layer).values {
            let key = (sl.to_string(), f);
            if report.missing_fields.contains_key(&key) {
                continue;
            }
            let seen = values.get(&key);
            for v in vs {
                if !seen.is_some_and(|s| s.contains(&v)) {
                    report
                        .missing_values
                        .entry((key.0.clone(), key.1.clone(), v))
                        .or_default()
                        .push(id.to_string());
                }
            }
        }
    }
}

fn layer_list(ids: &[String]) -> String {
    const SHOW: usize = 3;
    let mut s = ids
        .iter()
        .take(SHOW)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if ids.len() > SHOW {
        s += &format!(" and {} more", ids.len() - SHOW);
    }
    s
}

/// `check-style --json`; `missing_values` only with `--values`
pub fn json(report: &Report, sources: &BTreeSet<String>, values: bool) -> J {
    let mut out = serde_json::json!({
        "sources": sources,
        "checked": report.checked,
        "ok": !report.has_errors(),
        "missing_layers": report.missing_layers.iter()
            .map(|(l, ids)| serde_json::json!({"source_layer": l, "used_by": ids}))
            .collect::<Vec<_>>(),
        "missing_fields": report.missing_fields.iter()
            .map(|((l, f), ids)| serde_json::json!({"source_layer": l, "field": f, "used_by": ids}))
            .collect::<Vec<_>>(),
        "never_shown": report.never_shown.iter()
            .map(|(id, maxzoom, minzoom)| serde_json::json!({"layer": id, "maxzoom": maxzoom, "tiles_minzoom": minzoom}))
            .collect::<Vec<_>>(),
    });
    if values {
        out["missing_values"] = report
            .missing_values
            .iter()
            .map(|((l, f, v), ids)| {
                serde_json::json!({"source_layer": l, "field": f, "value": v, "used_by": ids})
            })
            .collect();
    }
    out
}

pub fn text(report: &Report, sources: &BTreeSet<String>, values: bool) -> String {
    let mut out = format!(
        "checked {} style layers on source {}\n",
        report.checked,
        sources
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if !report.missing_layers.is_empty() {
        out += "source-layers not in the tiles:\n";
        for (l, ids) in &report.missing_layers {
            out += &format!("  {l}  (used by {})\n", layer_list(ids));
        }
    }
    if !report.missing_fields.is_empty() {
        out += "fields not in the tiles:\n";
        for ((l, f), ids) in &report.missing_fields {
            out += &format!("  {l}.{f}  (used by {})\n", layer_list(ids));
        }
    }
    if !report.never_shown.is_empty() {
        out += "style layers that end before the tiles have their layer:\n";
        for (id, maxzoom, minzoom) in &report.never_shown {
            out += &format!("  {id}  (maxzoom {maxzoom}, tiles from z{minzoom})\n");
        }
    }
    if values {
        if report.missing_values.is_empty() {
            out += "every value the style compares is in the tiles\n";
        } else {
            out +=
                "values the style compares that no tile has (may just be absent from this area):\n";
            for ((l, f, v), ids) in &report.missing_values {
                out += &format!("  {l}.{f} = {v:?}  (used by {})\n", layer_list(ids));
            }
        }
    }
    if !report.has_errors() && report.never_shown.is_empty() {
        out += "every source-layer and field the style uses is in the tiles\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn refs(layer: J) -> (Vec<String>, Vec<(String, Vec<String>)>) {
        let r = layer_refs(&layer);
        (
            r.fields.into_iter().collect(),
            r.values
                .into_iter()
                .map(|(k, v)| (k, v.into_iter().collect()))
                .collect(),
        )
    }

    #[test]
    fn what_prune_keeps() {
        let style = json!({
            "sources": {"t": {"type": "vector"}, "small": {"type": "vector", "tileSize": 256}},
            "layers": [
                {"id": "bg", "type": "background"},
                {"id": "water", "source": "t", "source-layer": "water", "maxzoom": 8,
                 "filter": ["==", "class", "lake"]},
                {"id": "water-hi", "source": "t", "source-layer": "water", "minzoom": 12,
                 "paint": {"fill-color": ["get", "color"]}},
                {"id": "place", "source": "t", "source-layer": "place",
                 "layout": {"text-field": ["get", ["concat", "name:", ["global-state", "lang"]]]}},
                {"id": "poi", "source": "small", "source-layer": "poi", "minzoom": 14},
            ],
        });
        let sources = ["t".to_string()].into();
        let keep = keep_for_style(&style, &sources);
        assert_eq!(keep.keys().collect::<Vec<_>>(), ["place", "water"]);
        let water = &keep["water"];
        assert_eq!(
            water.fields.as_ref().unwrap().iter().collect::<Vec<_>>(),
            ["class", "color"]
        );
        assert_eq!(water.zooms, [(0.0, 8.0), (12.0, f64::INFINITY)]);
        // All attributes are kept when names are built by expressions
        assert!(keep["place"].fields.is_none());
        let keep = keep_for_style(&style, &["small".to_string()].into());
        assert_eq!(keep["poi"].zooms, [(15.0, f64::INFINITY)]);
        assert!(keep["poi"].fields.as_ref().unwrap().is_empty());
    }

    #[test]
    fn expressions_and_legacy_filters() {
        let (fields, values) = refs(json!({
            "filter": ["all",
                ["==", "$type", "Polygon"],
                ["in", "class", "lake", "river"],
                ["!=", "intermittent", 1],
                ["!has", "brunnel"]],
            "layout": {
                "text-field": "{name:latin}\n{name:nonlatin}",
                "icon-image": ["concat", ["get", "class"], "_11"],
            },
            "paint": {
                "fill-color": ["match", ["get", "subclass"], ["wood", "forest"], "#0a0", "scrub", "#6a6", "#fff"],
                "fill-opacity": {"property": "rank", "stops": [[1, 0.5], [5, 1]]},
                "fill-outline-color": ["case", ["==", ["get", "admin_level"], 2], "#000", "#888"],
                "fill-antialias": ["in", ["get", "kind"], ["literal", ["a", "b"]]],
            },
        }));
        assert_eq!(
            fields,
            [
                "admin_level",
                "brunnel",
                "class",
                "intermittent",
                "kind",
                "name:latin",
                "name:nonlatin",
                "rank",
                "subclass"
            ]
        );
        assert_eq!(
            values,
            vec![
                ("admin_level".into(), vec!["2".into()]),
                ("class".into(), vec!["lake".into(), "river".into()]),
                ("intermittent".into(), vec!["1".into()]),
                ("kind".into(), vec!["a".into(), "b".into()]),
                (
                    "subclass".into(),
                    vec!["forest".into(), "scrub".into(), "wood".into()]
                ),
            ]
        );
    }

    #[test]
    fn expression_in_is_not_a_legacy_filter() {
        // ["in", s, ["get", "name"]] tests whether the name contains s (not an attribute s)
        let (fields, values) = refs(json!({"filter": ["in", "通り", ["get", "name"]]}));
        assert_eq!(fields, ["name"]);
        assert!(values.is_empty());
    }

    #[test]
    fn report_missing_layers_fields_and_zooms() {
        let style = json!({
            "sources": {"v": {"type": "vector"}, "r": {"type": "raster"}},
            "layers": [
                {"id": "bg", "type": "background"},
                {"id": "water", "source": "v", "source-layer": "water", "filter": ["==", "class", "lake"]},
                {"id": "label", "source": "v", "source-layer": "water", "layout": {"text-field": "{name:ja}"}},
                {"id": "roads", "source": "v", "source-layer": "transportation"},
                {"id": "houses", "source": "v", "source-layer": "building", "maxzoom": 13},
                {"id": "other", "source": "x", "source-layer": "nothing"},
            ]
        });
        let meta = json!({"vector_layers": [
            {"id": "water", "minzoom": 0, "maxzoom": 14, "fields": {"class": "String"}},
            {"id": "building", "minzoom": 13, "maxzoom": 14, "fields": {}},
        ]});
        let sources = vector_sources(&style, &[]).unwrap();
        assert_eq!(sources, BTreeSet::from(["v".to_string()]));
        let mut r = check(&style, &sources, &meta);
        assert_eq!(r.checked, 4);
        assert_eq!(
            r.missing_layers,
            BTreeMap::from([("transportation".into(), vec!["roads".into()])])
        );
        assert_eq!(
            r.missing_fields,
            BTreeMap::from([(("water".into(), "name:ja".into()), vec!["label".into()])])
        );
        assert_eq!(r.never_shown, vec![("houses".to_string(), 13.0, 13)]);
        assert!(r.has_errors());

        let wanted = compared_fields(&style, &sources);
        assert_eq!(wanted, BTreeSet::from([("water".into(), "class".into())]));
        let values = TileValues::from([(
            ("water".into(), "class".into()),
            BTreeSet::from(["ocean".into()]),
        )]);
        check_values(&style, &sources, &values, &mut r);
        assert_eq!(
            r.missing_values,
            BTreeMap::from([(
                ("water".into(), "class".into(), "lake".into()),
                vec!["water".into()]
            )])
        );
        assert!(vector_sources(&style, &["r".into()]).is_err());
    }
}
