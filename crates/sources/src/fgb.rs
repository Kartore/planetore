//! FlatGeobuf reader (`flatgeobuf` crate, read sequentially from the start).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result};
use flatgeobuf::{FallibleStreamingIterator, FgbReader};
use geozero::{ColumnValue, FeatureProperties, GeozeroGeometry, PropertyProcessor};

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options, fmt_f64};

/// Collects attributes as strings.
struct Props(Vec<(String, String)>, Vec<bool>);

impl PropertyProcessor for Props {
    fn property(
        &mut self,
        _idx: usize,
        name: &str,
        v: &ColumnValue,
    ) -> geozero::error::Result<bool> {
        let s = match v {
            ColumnValue::Byte(v) => v.to_string(),
            ColumnValue::UByte(v) => v.to_string(),
            ColumnValue::Bool(v) => v.to_string(),
            ColumnValue::Short(v) => v.to_string(),
            ColumnValue::UShort(v) => v.to_string(),
            ColumnValue::Int(v) => v.to_string(),
            ColumnValue::UInt(v) => v.to_string(),
            ColumnValue::Long(v) => v.to_string(),
            ColumnValue::ULong(v) => v.to_string(),
            ColumnValue::Float(v) => fmt_f64(*v as f64),
            ColumnValue::Double(v) => fmt_f64(*v),
            ColumnValue::String(v) | ColumnValue::Json(v) | ColumnValue::DateTime(v) => {
                v.to_string()
            }
            ColumnValue::Binary(_) => return Ok(false),
        };
        self.0.push((name.to_string(), s));
        self.1.push(matches!(
            v,
            ColumnValue::String(_) | ColumnValue::Json(_) | ColumnValue::DateTime(_)
        ));
        Ok(false)
    }
}

/// Searches the spatial index (packed R-tree). Results are in file order (same as `select_bbox_seq`).
fn search_index(
    path: &Path,
    count: usize,
    node_size: u16,
    b: [f64; 4],
) -> Result<Vec<flatgeobuf::packed_r_tree::SearchResultItem>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = BufReader::new(File::open(path)?);
    let mut head = [0u8; 12];
    f.read_exact(&mut head)?;
    let header_len = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
    f.seek(SeekFrom::Start(12 + header_len))?;
    let index = flatgeobuf::packed_r_tree::PackedRTree::from_buf(&mut f, count, node_size)?;
    Ok(index.search(b[0], b[1], b[2], b[3])?)
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let file = File::open(path)?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    // Read errors (not errors from the feature consumer) are annotated as a possibly damaged file.
    let damaged = || {
        format!("the file is cut short or damaged ({size} bytes; an incomplete copy or download?)")
    };
    let reader = FgbReader::open(BufReader::with_capacity(1 << 20, file))
        .map_err(anyhow::Error::from)
        .with_context(|| format!("read the header: {}", damaged()))?;
    let crs = match options.crs {
        Some(c) => c,
        None => match reader.header().crs() {
            Some(c) if c.code() != 0 || c.wkt().is_some() => {
                let org = c.org().unwrap_or("EPSG");
                // Fall back to the header WKT when the EPSG code is unknown.
                let from_wkt = || c.wkt().and_then(|w| Crs::from_wkt(w).ok());
                if org.eq_ignore_ascii_case("EPSG") && c.code() != 0 {
                    match Crs::from_epsg(c.code() as i64) {
                        Ok(crs) => crs,
                        Err(e) => from_wkt().ok_or(e)?,
                    }
                } else {
                    from_wkt()
                        .with_context(|| format!("CRS {org}:{} is not supported", c.code()))?
                }
            }
            _ => {
                log::warn!(
                    "{}: no CRS in the header; assuming EPSG:4326",
                    path.display()
                );
                Crs::Wgs84
            }
        },
    };
    // With bounds and a spatial index, read only features whose bbox intersects the bounds. Feature
    // numbers (IDs) stay the same as a full read (use the positions returned by the index search).
    let header = reader.header();
    let (count, node_size) = (header.features_count() as usize, header.index_node_size());
    let bbox = options
        .bbox
        .filter(|_| node_size > 0 && count > 0)
        .map(|b| crs.bbox_from_lonlat(b));
    let (mut iter, selected) = match bbox {
        Some(b) => {
            let rows: Vec<i64> = search_index(path, count, node_size, b)
                .with_context(|| format!("read the spatial index: {}", damaged()))?
                .iter()
                .map(|i| i.index as i64 + 1)
                .collect();
            let it = reader
                .select_bbox_seq(b[0], b[1], b[2], b[3])
                .map_err(anyhow::Error::from)
                .with_context(|| format!("read the spatial index: {}", damaged()))?;
            (it, Some(rows))
        }
        None => (
            reader
                .select_all_seq()
                .map_err(anyhow::Error::from)
                .with_context(|| format!("read the spatial index: {}", damaged()))?,
            None,
        ),
    };
    let mut n = 0usize;
    let mut row = 0i64;
    let mut bad = crate::external::Unreadable::default();
    while let Some(feature) = iter
        .next()
        .map_err(anyhow::Error::from)
        .with_context(|| format!("read feature #{}: {}", n + 1, damaged()))?
    {
        row = match &selected {
            Some(rows) => *rows
                .get(n)
                .context("the spatial index and the features disagree")?,
            None => row + 1,
        };
        n += 1;
        let mut b = GeomBuilder::new(crs);
        if feature.geometry().is_some()
            && let Err(e) = feature.process_geom(&mut b)
        {
            // Features with unreadable geometry are read without geometry.
            bad.note(|| format!("feature #{row}: {e:#}"));
            b = GeomBuilder::new(crs);
        }
        let mut props = Props(Vec::new(), Vec::new());
        feature
            .process_properties(&mut props)
            .with_context(|| format!("properties of feature #{row}: {}", damaged()))?;
        f(ExternalFeature {
            id: row,
            props: props.0,
            text: props.1,
            geoms: b.finish(),
        })?;
    }
    bad.warn(path, "geometries");
    Ok(())
}
