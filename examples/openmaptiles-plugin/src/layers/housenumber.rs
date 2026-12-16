//! housenumber: house number labels
//!
//! Source: planetiler-openmaptiles `layers/Housenumber.java` (BSD-3-Clause),
//! OpenMapTiles `layers/housenumber` (CC-BY 4.0)
//!
//! Points and polygons (buildings etc.) with addr:housenumber. Polygons are placed at the centroid
//! if convex, else at a point inside. z14 only. Duplicates with the same street / block / number
//! in a tile are reduced to one (preferring ones without name), and points with the same number
//! are combined into one multipoint.

use std::collections::HashMap;
use std::sync::Arc;

use planetore_core::measure::centroid_if_convex;
use planetore_core::{
    Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord, TileFeature,
    Value,
};

use super::register;
use crate::util::{FeatureExt, merge_multi, new_feature, non_empty, remove_attr};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 8.0;
const TEMP_PARTITION: &str = "_partition";
const TEMP_HAS_NAME: &str = "_has_name";
const OSM_SEPARATOR: char = ';';
const DISPLAY_SEPARATOR: &str = "–";

/// Displayed house number: a list like "1;3;5" becomes the range "1–5".
/// Uses min and max if only digits and ';', else the first and last entries.
pub fn display_housenumber(housenumber: &str) -> String {
    if !housenumber.contains(OSM_SEPARATOR) {
        return housenumber.to_string();
    }
    let numbers: Vec<&str> = housenumber
        .split(OSM_SEPARATOR)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let (Some(first), Some(last)) = (numbers.first(), numbers.last()) else {
        // No numbers at all (e.g. ";"): keep as is
        return housenumber.to_string();
    };
    if housenumber
        .chars()
        .any(|c| !(c.is_ascii_digit() || c == OSM_SEPARATOR))
    {
        return format!("{first}{DISPLAY_SEPARATOR}{last}");
    }
    let parsed: Option<Vec<u64>> = numbers.iter().map(|n| n.parse::<u64>().ok()).collect();
    match parsed {
        Some(v) => format!(
            "{}{DISPLAY_SEPARATOR}{}",
            v.iter().min().unwrap(),
            v.iter().max().unwrap()
        ),
        // Overflow etc. (Java also keeps the original value)
        None => housenumber.to_string(),
    }
}

pub struct Housenumber {
    id: LayerId,
}

impl Housenumber {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "housenumber",
            "Everything in OpenStreetMap which contains a `addr:housenumber` tag useful for \
             labelling housenumbers on a map.",
            (14, 14),
            &[("housenumber", "String")],
            shared.max_zoom,
        );
        Self { id }
    }
}

impl OmtLayer for Housenumber {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let Some(raw) = non_empty(f.tag("addr:housenumber")) else {
            return;
        };
        let g = if f.can_be(GeometryType::Point) {
            f.geometry_as(GeometryType::Point)
        } else if f.can_be(GeometryType::Polygon) {
            f.geometry_as(GeometryType::Polygon)
                .and_then(|g| centroid_if_convex(&g))
                .map(|p| Geometry::Point(vec![p]))
        } else {
            None
        };
        let Some(g) = g else {
            return;
        };
        let housenumber = display_housenumber(raw);
        let partition = format!(
            "{}{}{}",
            f.tag("addr:street").unwrap_or(""),
            f.tag("addr:block_number").unwrap_or(""),
            housenumber
        );
        let has_name = f.tag("name").is_some_and(|n| !n.is_empty());
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .attr("housenumber", housenumber)
                .attr(TEMP_PARTITION, partition)
                .attr(TEMP_HAS_NAME, has_name)
                .min_zoom(14),
        );
    }

    fn postprocess(&self, _: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        // Dedup by street / block / number, preferring features without name (then the first one)
        let mut best: HashMap<String, (usize, bool)> = HashMap::new();
        for (i, f) in features.iter_mut().enumerate() {
            let partition = match remove_attr(f, TEMP_PARTITION) {
                Some(Value::String(s)) => s,
                _ => String::new(),
            };
            let has_name = remove_attr(f, TEMP_HAS_NAME) == Some(Value::Bool(true));
            best.entry(partition)
                .and_modify(|b| {
                    if b.1 && !has_name {
                        *b = (i, has_name);
                    }
                })
                .or_insert((i, has_name));
        }
        let mut keep = vec![false; features.len()];
        for (i, _) in best.values() {
            keep[*i] = true;
        }
        let mut i = 0;
        features.retain(|_| {
            i += 1;
            keep[i - 1]
        });
        // Combine points with the same number into one multipoint (shrinks heavy tiles)
        merge_multi(features, GeometryType::Point);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::TileGeometry;

    #[test]
    fn display() {
        assert_eq!(display_housenumber("12"), "12");
        assert_eq!(display_housenumber("5;1;3"), "1–5");
        assert_eq!(display_housenumber("1a;3"), "1a–3");
        assert_eq!(display_housenumber("1; 3"), "1–3");
        assert_eq!(display_housenumber(";"), ";");
        assert_eq!(display_housenumber("3;"), "3–3");
        assert_eq!(
            display_housenumber("99999999999999999999;1"),
            "99999999999999999999;1"
        );
    }

    fn tf(id: u64, number: &str, partition: &str, has_name: bool) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: vec![
                ("housenumber".into(), Value::String(number.into())),
                (TEMP_PARTITION.into(), Value::String(partition.into())),
                (TEMP_HAS_NAME.into(), Value::Bool(has_name)),
            ],
            geometry: TileGeometry::Point(vec![[id as i32, 0]]),
        }
    }

    #[test]
    fn dedup_and_merge() {
        let mut fs = vec![
            tf(1, "1", "A1", true),
            tf(2, "1", "A1", false),
            tf(3, "1", "A1", false),
            tf(4, "1", "B1", true),
            tf(5, "2", "A2", false),
        ];
        Housenumber { id: 0 }.postprocess(TileCoord::new(14, 0, 0), &mut fs, &[]);
        // "1": 2 (street A) and 4 (street B) become one multipoint; "2" is unchanged
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].geometry, TileGeometry::Point(vec![[2, 0], [4, 0]]));
        assert_eq!(fs[0].attrs.len(), 1);
        assert_eq!(fs[1].id, 5);
    }
}
