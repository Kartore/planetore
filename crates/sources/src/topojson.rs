//! Converts TopoJSON (`{"type": "Topology", "objects": {...}, "arcs": [...], "transform": {...}}`)
//! into GeoJSON features.
//!
//! Arcs are decoded to coordinates (undoing quantization and delta encoding when `transform` is
//! present) and object geometries are rebuilt as GeoJSON geometries. A GeometryCollection object
//! yields one feature per member geometry (the usual TopoJSON layout; `id` and `properties` come from
//! each geometry). `layer` selects the object to read; when omitted, all objects in `objects` order.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value as J, json};

struct Topology {
    arcs: Vec<Vec<[f64; 2]>>,
    /// Dequantization (scale, translate).
    transform: Option<([f64; 2], [f64; 2])>,
}

impl Topology {
    fn parse(t: &Map<String, J>) -> Result<Self> {
        let transform = match t.get("transform") {
            Some(tr) => {
                let pair = |k: &str| -> Result<[f64; 2]> {
                    let a = tr
                        .get(k)
                        .and_then(J::as_array)
                        .with_context(|| format!("transform.{k} must be an array"))?;
                    match (a.first().and_then(J::as_f64), a.get(1).and_then(J::as_f64)) {
                        (Some(x), Some(y)) => Ok([x, y]),
                        _ => bail!("transform.{k} must be two numbers"),
                    }
                };
                Some((pair("scale")?, pair("translate")?))
            }
            None => None,
        };
        let mut arcs = Vec::new();
        for (i, arc) in t
            .get("arcs")
            .and_then(J::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let pts = arc
                .as_array()
                .with_context(|| format!("arc #{i} must be an array"))?;
            let (mut x, mut y) = (0.0, 0.0);
            let mut out = Vec::with_capacity(pts.len());
            for p in pts {
                let (Some(a), Some(b)) =
                    (p.get(0).and_then(J::as_f64), p.get(1).and_then(J::as_f64))
                else {
                    bail!("arc #{i} has a position that is not two numbers");
                };
                out.push(match transform {
                    // Quantized arcs are deltas from the previous point.
                    Some((s, t)) => {
                        x += a;
                        y += b;
                        [x * s[0] + t[0], y * s[1] + t[1]]
                    }
                    None => [a, b],
                });
            }
            arcs.push(out);
        }
        Ok(Self { arcs, transform })
    }

    /// A position (Point / MultiPoint coordinates, not delta-encoded).
    fn position(&self, p: &J) -> Result<J> {
        let (Some(a), Some(b)) = (p.get(0).and_then(J::as_f64), p.get(1).and_then(J::as_f64))
        else {
            bail!("a position must be two numbers");
        };
        let [x, y] = match self.transform {
            Some((s, t)) => [a * s[0] + t[0], b * s[1] + t[1]],
            None => [a, b],
        };
        Ok(json!([x, y]))
    }

    /// Joins a list of arc indices into one line (negative `~i` means arc i reversed); shared joints
    /// appear once.
    fn line(&self, idx: &J) -> Result<Vec<J>> {
        let list = idx
            .as_array()
            .context("arcs must be an array of arc indexes")?;
        let mut out: Vec<[f64; 2]> = Vec::new();
        for i in list {
            let i = i.as_i64().context("an arc index must be an integer")?;
            let (k, rev) = if i < 0 { (!i, true) } else { (i, false) };
            let arc = self
                .arcs
                .get(k as usize)
                .with_context(|| format!("arc #{k} does not exist"))?;
            let skip = usize::from(!out.is_empty());
            if rev {
                out.extend(arc.iter().rev().skip(skip));
            } else {
                out.extend(arc.iter().skip(skip));
            }
        }
        Ok(out.into_iter().map(|[x, y]| json!([x, y])).collect())
    }

    fn lines(&self, a: &J) -> Result<Vec<J>> {
        a.as_array()
            .context("arcs must be an array")?
            .iter()
            .map(|l| self.line(l).map(J::Array))
            .collect()
    }

    /// Converts a TopoJSON geometry into a GeoJSON geometry (null if `type` is null).
    fn geometry(&self, g: &J) -> Result<J> {
        let t = match g.get("type") {
            None | Some(J::Null) => return Ok(J::Null),
            Some(t) => t.as_str().context("geometry type must be a string")?,
        };
        let arcs = || g.get("arcs").context("geometry has no arcs");
        let coords = || g.get("coordinates").context("geometry has no coordinates");
        Ok(match t {
            "Point" => json!({"type": t, "coordinates": self.position(coords()?)?}),
            "MultiPoint" => {
                let ps = coords()?
                    .as_array()
                    .context("coordinates must be an array")?
                    .iter()
                    .map(|p| self.position(p))
                    .collect::<Result<Vec<_>>>()?;
                json!({"type": t, "coordinates": ps})
            }
            "LineString" => json!({"type": t, "coordinates": self.line(arcs()?)?}),
            "MultiLineString" | "Polygon" => {
                json!({"type": t, "coordinates": self.lines(arcs()?)?})
            }
            "MultiPolygon" => {
                let ps = arcs()?
                    .as_array()
                    .context("arcs must be an array")?
                    .iter()
                    .map(|p| self.lines(p).map(J::Array))
                    .collect::<Result<Vec<_>>>()?;
                json!({"type": t, "coordinates": ps})
            }
            "GeometryCollection" => {
                let gs = g
                    .get("geometries")
                    .and_then(J::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .map(|g| self.geometry(g))
                    .filter(|g| !matches!(g, Ok(J::Null)))
                    .collect::<Result<Vec<_>>>()?;
                json!({"type": t, "geometries": gs})
            }
            other => bail!("unknown TopoJSON geometry type '{other}'"),
        })
    }

    /// Turns a geometry into a feature (`id` and `properties` come from the geometry).
    fn feature(&self, g: &J) -> Result<J> {
        let mut f = json!({
            "type": "Feature",
            "geometry": self.geometry(g)?,
            "properties": g.get("properties").cloned().unwrap_or_else(|| json!({})),
        });
        if let Some(id) = g.get("id") {
            f["id"] = id.clone();
        }
        Ok(f)
    }
}

/// Converts a TopoJSON Topology (the top-level object) into GeoJSON features passed to `f` in order.
pub fn for_each_feature(
    topo: &Map<String, J>,
    layer: Option<&str>,
    f: &mut dyn FnMut(J) -> Result<()>,
) -> Result<()> {
    let t = Topology::parse(topo)?;
    let objects = topo
        .get("objects")
        .and_then(J::as_object)
        .context("Topology has no objects")?;
    let chosen: Vec<(&String, &J)> = match layer {
        Some(name) => {
            let o = objects.get_key_value(name).with_context(|| {
                format!(
                    "no object '{name}' in the TopoJSON (objects: {})",
                    objects.keys().cloned().collect::<Vec<_>>().join(", ")
                )
            })?;
            vec![o]
        }
        None => objects.iter().collect(),
    };
    for (name, o) in chosen {
        let r = (|| -> Result<()> {
            if o.get("type").and_then(J::as_str) == Some("GeometryCollection") {
                for g in o
                    .get("geometries")
                    .and_then(J::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    f(t.feature(g)?)?;
                }
                Ok(())
            } else {
                f(t.feature(o)?)
            }
        })();
        r.with_context(|| format!("TopoJSON object '{name}'"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(text: &str, layer: Option<&str>) -> Vec<J> {
        let v: J = serde_json::from_str(text).unwrap();
        let mut out = Vec::new();
        for_each_feature(v.as_object().unwrap(), layer, &mut |f| {
            out.push(f);
            Ok(())
        })
        .unwrap();
        out
    }

    /// Example from the spec (quantized arcs and a reversed arc ~i).
    #[test]
    fn quantized_topology() {
        let text = r#"{
          "type": "Topology",
          "transform": {"scale": [0.5, 0.25], "translate": [100, 10]},
          "objects": {
            "areas": {"type": "GeometryCollection", "geometries": [
              {"type": "Polygon", "id": 7, "properties": {"name": "A"}, "arcs": [[0, 1]]},
              {"type": "Polygon", "properties": {"name": "B"}, "arcs": [[2, -1]]}
            ]},
            "spot": {"type": "Point", "properties": {"name": "P"}, "coordinates": [4, 8]}
          },
          "arcs": [
            [[2, 0], [0, 4]],
            [[2, 4], [-2, 0], [0, -4], [2, 0]],
            [[2, 0], [2, 0], [0, 4], [-2, 0]]
          ]
        }"#;
        let fs = collect(text, None);
        assert_eq!(fs.len(), 3);
        // Arc 0 (shared edge): (101,10) (101,11); arc 1: (101,11) (100,11) (100,10) (101,10)
        assert_eq!(
            fs[0]["geometry"]["coordinates"],
            json!([[
                [101.0, 10.0],
                [101.0, 11.0],
                [100.0, 11.0],
                [100.0, 10.0],
                [101.0, 10.0]
            ]])
        );
        assert_eq!(fs[0]["id"], json!(7));
        assert_eq!(fs[0]["properties"]["name"], json!("A"));
        // Arc 2, then arc 0 reversed (~0 = -1).
        assert_eq!(
            fs[1]["geometry"]["coordinates"],
            json!([[
                [101.0, 10.0],
                [102.0, 10.0],
                [102.0, 11.0],
                [101.0, 11.0],
                [101.0, 10.0]
            ]])
        );
        // Point coordinates are only dequantized, not delta-decoded.
        assert_eq!(fs[2]["geometry"]["coordinates"], json!([102.0, 12.0]));
        // `layer` selects one object.
        assert_eq!(collect(text, Some("spot")).len(), 1);
    }

    #[test]
    fn plain_topology_and_lines() {
        let text = r#"{
          "type": "Topology",
          "objects": {"roads": {"type": "GeometryCollection", "geometries": [
            {"type": "LineString", "arcs": [0, 1]},
            {"type": "MultiLineString", "arcs": [[0], [-2]]},
            {"type": null, "properties": {"empty": true}}
          ]}},
          "arcs": [[[0, 0], [1, 1]], [[1, 1], [2, 1]]]
        }"#;
        let fs = collect(text, None);
        assert_eq!(
            fs[0]["geometry"]["coordinates"],
            json!([[0.0, 0.0], [1.0, 1.0], [2.0, 1.0]])
        );
        assert_eq!(
            fs[1]["geometry"]["coordinates"],
            json!([[[0.0, 0.0], [1.0, 1.0]], [[2.0, 1.0], [1.0, 1.0]]])
        );
        assert_eq!(fs[2]["geometry"], J::Null);
    }
}
