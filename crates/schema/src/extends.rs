//! `extends:` builds a schema on top of another schema.
//!
//! ```yaml
//! extends: ../openmaptiles-schema/openmaptiles.yaml
//! remove_layers: [aerodrome_label]       # drop layers of the base
//! sources:
//!   my_shops: {type: geojson, path: shops.geojson}
//! layers:
//!   - id: poi                            # same id replaces the base layer (keeps its position)
//!     features: [...]
//!   - id: my_layer                       # new layers are appended
//!     features: [...]
//! ```
//!
//! - Merges the parsed YAML trees before deserializing. Relative paths in the base (sources,
//!   dictionaries, WASM modules) are resolved from the base's location.
//! - `layers` merge by `id`, `plugins` by `name`; `sources`, `joins`, `relations`,
//!   `collect` and `args` are replaced per name, `output` per field. Other keys (`name`, `maxzoom`,
//!   `segmenter`, ...) are replaced as a whole.
//! - `extends` may be a list (merged in order), and a base may itself use `extends`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use yaml_serde::{Mapping, Value as Y};

use crate::SchemaFormat;

/// Maximum nesting depth (cycles are detected separately)
const MAX_DEPTH: usize = 16;

/// Whether the text uses `extends` (schemas without it are loaded as before)
pub(crate) fn mentions_extends(text: &str) -> bool {
    text.contains("extends")
}

/// Parses schema text and merges its `extends` chain. Base files are added to `files`.
pub(crate) fn load_text(
    text: &str,
    format: SchemaFormat,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
    files: &mut Vec<PathBuf>,
) -> Result<Y> {
    let mut tree = parse(text, format)?;
    let Y::Mapping(m) = &mut tree else {
        bail!("a schema must be a mapping");
    };
    let Some(ext) = m.remove("extends") else {
        return Ok(tree);
    };
    let bases: Vec<String> = match ext {
        Y::String(s) => vec![s],
        Y::Sequence(v) => v
            .into_iter()
            .map(|x| match x {
                Y::String(s) => Ok(s),
                _ => bail!("extends: expected a path or a list of paths"),
            })
            .collect::<Result<_>>()?,
        _ => bail!("extends: expected a path or a list of paths"),
    };
    if stack.len() >= MAX_DEPTH {
        bail!("extends: too deep (more than {MAX_DEPTH} levels)");
    }
    let mut merged: Option<Y> = None;
    for b in bases {
        let path = dir.join(&b);
        let canonical = path
            .canonicalize()
            .with_context(|| format!("extends: {}", path.display()))?;
        if stack.contains(&canonical) {
            bail!("extends: {} extends itself", path.display());
        }
        let base_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let (text, format) = crate::read_schema_file(&path)?;
        stack.push(canonical);
        files.push(path.clone());
        let mut base = load_text(&text, format, &base_dir, stack, files)
            .with_context(|| format!("extends {}", path.display()))?;
        stack.pop();
        // Rebase the base's paths onto this file's directory. The whole tree is resolved from this
        // file's directory later; rewriting with base_dir would prefix it twice when it is relative.
        resolve_paths(&mut base, Path::new(&b).parent().unwrap_or(Path::new("")));
        merged = Some(match merged {
            None => base,
            Some(m) => merge(m, base)?,
        });
    }
    merge(merged.unwrap_or(Y::Mapping(Mapping::new())), tree)
}

fn parse(text: &str, format: SchemaFormat) -> Result<Y> {
    Ok(match format {
        SchemaFormat::Yaml => {
            let mut v: Y = yaml_serde::from_str(text)?;
            v.apply_merge()?;
            v
        }
        SchemaFormat::Json => {
            let j: serde_json::Value = json5::from_str(text).map_err(|e| anyhow::anyhow!("{e}"))?;
            yaml_serde::to_value(j)?
        }
    })
}

/// Prefixes the base schema's relative paths with the base's location as seen from this file (`dir`)
fn resolve_paths(tree: &mut Y, dir: &Path) {
    // URLs (`s3://...` outputs) are not paths: keep them
    let relative = |s: &str| Path::new(s).is_relative() && !crate::output::has_url_scheme(s);
    let join = |v: &mut Y| match v {
        Y::String(s) if relative(s) => {
            *s = dir.join(s.as_str()).to_string_lossy().into_owned();
        }
        Y::Sequence(xs) => {
            for x in xs {
                if let Y::String(s) = x
                    && relative(s)
                {
                    *s = dir.join(s.as_str()).to_string_lossy().into_owned();
                }
            }
        }
        _ => {}
    };
    if let Some(Y::Mapping(sources)) = tree.get_mut("sources") {
        for (_, s) in sources.iter_mut() {
            if let Some(p) = s.get_mut("path") {
                join(p);
            }
        }
    }
    if let Some(o) = tree.get_mut("output")
        && let Some(p) = o.get_mut("path")
    {
        join(p);
    }
    if let Some(Y::Sequence(patches)) = tree.get_mut("patches") {
        for p in patches {
            for k in ["mask", "insert"] {
                if let Some(v) = p.get_mut(k) {
                    join(v);
                }
            }
        }
    }
    if let Some(sg) = tree.get_mut("segmenter") {
        for k in ["dictionary", "config", "readings"] {
            if let Some(p) = sg.get_mut(k) {
                join(p);
            }
        }
    }
    if let Some(Y::Sequence(plugins)) = tree.get_mut("plugins") {
        for p in plugins {
            if let Some(v) = p.get_mut("wasm") {
                join(v);
            }
        }
    }
}

/// Overlays `over` onto `base`
fn merge(base: Y, over: Y) -> Result<Y> {
    let (Y::Mapping(mut base), Y::Mapping(mut over)) = (base, over) else {
        bail!("a schema must be a mapping");
    };
    if let Some(remove) = over.remove("remove_layers") {
        let ids: Vec<String> = yaml_serde::from_value(remove).context("remove_layers")?;
        // Plugin layers are not in `layers:`; they are removed via the plugin's `exclude_layers`.
        let plugins: Vec<String> = match base.get("plugins") {
            Some(Y::Sequence(p)) => p
                .iter()
                .filter_map(|p| p.get("name").and_then(Y::as_str).map(str::to_string))
                .collect(),
            _ => Vec::new(),
        };
        let missing = |id: &str| {
            if plugins.is_empty() {
                anyhow::anyhow!("remove_layers: the base schema has no layer '{id}'")
            } else {
                anyhow::anyhow!(
                    "remove_layers: the base schema has no layer '{id}' in `layers:`; a layer made by a plugin \
                     ({}) is removed with the plugin's `exclude_layers: [{id}]` (write the plugin's entry again \
                     with the same `name`)",
                    plugins.join(", ")
                )
            }
        };
        let mut empty = Vec::new();
        let layers = match base.get_mut("layers") {
            Some(Y::Sequence(l)) => l,
            _ => &mut empty,
        };
        for id in &ids {
            let before = layers.len();
            layers.retain(|l| l.get("id").and_then(Y::as_str) != Some(id.as_str()));
            if layers.len() == before {
                return Err(missing(id));
            }
        }
    }
    for (k, v) in over {
        let key = k.as_str().unwrap_or("");
        let merged = match (key, base.remove(&k), v) {
            ("layers", Some(Y::Sequence(b)), Y::Sequence(o)) => Y::Sequence(by_key(b, o, "id")),
            ("plugins" | "patches", Some(Y::Sequence(b)), Y::Sequence(o)) => {
                Y::Sequence(by_key(b, o, "name"))
            }
            (
                "sources" | "joins" | "relations" | "collect" | "args" | "defs" | "output",
                Some(Y::Mapping(mut b)),
                Y::Mapping(o),
            ) => {
                for (k, v) in o {
                    b.insert(k, v);
                }
                Y::Mapping(b)
            }
            (_, _, v) => v,
        };
        base.insert(k, merged);
    }
    Ok(Y::Mapping(base))
}

/// Merges lists by `key`: matching items replace the base in place, new ones are appended
fn by_key(mut base: Vec<Y>, over: Vec<Y>, key: &str) -> Vec<Y> {
    for o in over {
        let id = o.get(key).and_then(Y::as_str).map(str::to_string);
        match id.and_then(|id| {
            base.iter()
                .position(|b| b.get(key).and_then(Y::as_str) == Some(id.as_str()))
        }) {
            Some(i) => base[i] = o,
            None => base.push(o),
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    fn y(s: &str) -> Y {
        yaml_serde::from_str(s).unwrap()
    }

    #[test]
    fn merges_by_id_and_name() {
        let base = y(r#"
name: base
maxzoom: 14
sources: {osm: {type: osm, path: a.pbf}, ne: {type: geopackage, path: ne.gpkg}}
layers:
  - {id: water, features: [1]}
  - {id: poi, features: [2]}
  - {id: place, features: [3]}
plugins: [{name: p, sources: [osm]}]
"#);
        let over = y(r#"
name: mine
remove_layers: [place]
sources: {osm: {type: osm, path: b.pbf}, shops: {type: geojson, path: s.geojson}}
layers:
  - {id: poi, features: [9]}
  - {id: shops, features: [8]}
"#);
        let m = merge(base, over).unwrap();
        assert_eq!(
            m,
            y(r#"
name: mine
maxzoom: 14
sources:
  osm: {type: osm, path: b.pbf}
  ne: {type: geopackage, path: ne.gpkg}
  shops: {type: geojson, path: s.geojson}
layers:
  - {id: water, features: [1]}
  - {id: poi, features: [9]}
  - {id: shops, features: [8]}
plugins: [{name: p, sources: [osm]}]
"#)
        );
        let err = merge(y("layers: [{id: a}]"), y("remove_layers: [b]")).unwrap_err();
        assert!(err.to_string().contains("no layer 'b'"), "{err}");
        // For a plugin layer, the error points to the plugin's exclude_layers (even without `layers:`)
        let err = merge(y("plugins: [{name: omt}]"), y("remove_layers: [poi]")).unwrap_err();
        assert!(
            err.to_string().contains("plugin (omt)")
                && err.to_string().contains("exclude_layers: [poi]"),
            "{err}"
        );
    }

    #[test]
    fn base_paths_are_relative_to_the_base() {
        let mut t = y(r#"
sources: {osm: {type: osm, path: data/a.pbf}, abs: {type: osm, path: /x/b.pbf}}
segmenter: {dictionary: dict/system.dic, readings: [r.tsv]}
output: {path: s3://bucket/a.pmtiles}
"#);
        resolve_paths(&mut t, Path::new("/base"));
        assert_eq!(
            t,
            y(r#"
sources: {osm: {type: osm, path: /base/data/a.pbf}, abs: {type: osm, path: /x/b.pbf}}
segmenter: {dictionary: /base/dict/system.dic, readings: [/base/r.tsv]}
output: {path: s3://bucket/a.pmtiles}
"#)
        );
    }
}
