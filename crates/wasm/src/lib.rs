//! WASM plugins: feature creation written as a WebAssembly module.
//!
//! The third extension tier (schema YAML -> Rust plugin -> WASM). Modules can be written in any
//! language and swapped without rebuilding planetore. They run in an interpreter (wasmi), so they
//! are slower than Rust plugins. Hooks: feature creation, layer postprocessing (only if the module
//! exports `planetore_postprocess`) and tile postprocessing (only if it exports
//! `planetore_postprocess_tile`).
//!
//! ```yaml
//! plugins:
//!   - name: roads
//!     wasm: plugins/roads.wasm      # relative to the schema file
//!     sources: [osm]                # only features from these sources (all if omitted)
//!     keys: [highway]               # only features with any of these tags (all if omitted);
//!                                   # values too: {highway: [motorway, trunk], railway: true}
//!     layers:                       # layers the module writes to
//!       - {id: roads, min_zoom: 4, max_zoom: 14}
//!     exclude_layers: []            # layers not built (features dropped; also --exclude-layers)
//!     config: {min_zoom: 4}         # passed as JSON to the module's planetore_init (optional)
//! ```
//!
//! # Module interface (ABI)
//!
//! Modules have no imports (`wasm32-unknown-unknown`) and export:
//!
//! - `memory`
//! - `planetore_alloc(len: i32) -> i32`: returns a place to write `len` bytes; the host writes the
//!   input there
//! - `planetore_process(ptr: i32, len: i32) -> i64`: takes an input feature (UTF-8 JSON) and
//!   returns the location of an array of output features (UTF-8 JSON) as `(ptr << 32) | len`, or 0
//!   for none. The returned memory must stay unchanged until the next call into the module
//! - `planetore_init(ptr: i32, len: i32)` (optional): the `config` JSON; called once per instance
//! - `planetore_postprocess(ptr: i32, len: i32) -> i64` (optional): layer postprocessing. Takes the
//!   features of one module layer in one tile and returns replacement features, or 0 for no change
//! - `planetore_postprocess_tile(ptr: i32, len: i32) -> i64` (optional): tile postprocessing. Takes
//!   the features of all module layers in one tile and returns replacement layers, or 0 for no
//!   change
//!
//! Input:
//!
//! ```json
//! {"source": "osm", "source_layer": null, "kind": "way", "id": 123,
//!  "geometry": ["line"], "tags": {"highway": "primary", "name": "Route 5"}}
//! ```
//!
//! `kind` is node / way / relation / other; `geometry` lists the shapes the feature can become
//! (point / line / polygon).
//!
//! Output (everything except `layer` and `geometry` is optional):
//!
//! ```json
//! [{"layer": "roads", "geometry": "line", "min_zoom": 6, "max_zoom": 14, "sort_key": 3,
//!   "attrs": {"class": "primary", "lanes": 2}, "buffer": 4, "min_size": 1, "tolerance": 0.1}]
//! ```
//!
//! `geometry` is as in the schema YAML: point / line / polygon / label_point / centroid /
//! centroid_if_convex / innermost_point. Nothing is emitted if the feature cannot take that shape.
//!
//! # Layer postprocessing
//!
//! Input (integer tile coordinates: 0 at top-left, `extent` at bottom-right; the buffer is negative
//! or beyond `extent`):
//!
//! ```json
//! {"tile": {"z": 14, "x": 14552, "y": 6141}, "layer": "roads", "extent": 4096,
//!  "features": [{"id": 1232, "sort_key": 3, "attrs": {"class": "primary"},
//!                "geometry": {"type": "line", "coordinates": [[[0, 0], [10, 20]]]}}]}
//! ```
//!
//! `coordinates` is an array of points for point, of lines (point arrays) for line, and of polygons
//! `coordinates` is an array of points for point, of lines (point arrays) for line, and of polygons
//! (ring arrays; exterior first, rings closed) for polygon. The output is an array of features of
//! the same form (or `{"features": [...]}`), drawn in array order. `id` and `sort_key` default to
//! 0. Output rings need not be closed and may have any orientation. Invalid output leaves that
//! layer of that tile unchanged and logs a warning.
//!
//! # Tile postprocessing
//!
//! After all layer postprocessing, the module's non-empty layers of one tile are passed together,
//! for work across the module's layers (e.g. dropping POI labels that overlap road names). Layers
//! of other plugins and of the schema are not passed.
//!
//! ```json
//! {"tile": {"z": 14, "x": 14552, "y": 6141}, "extent": 4096,
//!  "layers": [{"name": "roads", "features": [...]}, {"name": "labels", "features": [...]}]}
//! ```
//!
//! Features have the same form as in layer postprocessing. The output is `{"layers": [...]}` (or an
//! array of layers) and replaces the features of the listed layers (an empty array clears a layer;
//! module layers absent from the input may be filled). Unlisted layers are unchanged. Invalid
//! output leaves the tile unchanged and logs a warning.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use planetore_core::GeometryType;
use planetore_core::LayerId;
use planetore_core::feature::{Attr, ElementKind, Feature, SourceFeature, Value};
use planetore_core::feature::{LayerData, TileFeature};
use planetore_core::geom::{EXTENT, Geometry, IPoint, TileGeometry};
use planetore_core::measure;
use planetore_core::plugin::{FinishedFeature, LayerInfo, LayerRegistry, Plugin};
use planetore_core::tileid::TileCoord;
use serde_json::{Map, Value as J};
use wasmi::{Engine, Linker, Memory, Module, Store, TypedFunc};

/// How many errors to log (later ones are only counted and reported at the end)
const MAX_LOGGED_ERRORS: usize = 10;

/// One module instance (one per thread at a time)
struct Instance {
    store: Store<()>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    process: TypedFunc<(i32, i32), i64>,
    postprocess: Option<TypedFunc<(i32, i32), i64>>,
    postprocess_tile: Option<TypedFunc<(i32, i32), i64>>,
}

/// Which module function to call
#[derive(Clone, Copy)]
enum Hook {
    Process,
    Layer,
    Tile,
}

impl Instance {
    fn new(engine: &Engine, module: &Module, config: Option<&str>) -> Result<Self> {
        let mut store = Store::new(engine, ());
        let linker = Linker::<()>::new(engine);
        let instance = linker
            .instantiate_and_start(&mut store, module)
            .context("instantiate the module")?;
        let memory = instance
            .get_memory(&store, "memory")
            .context("the module does not export 'memory'")?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&store, "planetore_alloc")
            .context("the module does not export 'planetore_alloc(i32) -> i32'")?;
        let process = instance
            .get_typed_func::<(i32, i32), i64>(&store, "planetore_process")
            .context("the module does not export 'planetore_process(i32, i32) -> i64'")?;
        let postprocess = instance
            .get_typed_func::<(i32, i32), i64>(&store, "planetore_postprocess")
            .ok();
        let postprocess_tile = instance
            .get_typed_func::<(i32, i32), i64>(&store, "planetore_postprocess_tile")
            .ok();
        let mut me = Self {
            store,
            memory,
            alloc,
            process,
            postprocess,
            postprocess_tile,
        };
        if let Some(config) = config {
            match instance.get_typed_func::<(i32, i32), ()>(&me.store, "planetore_init") {
                Ok(init) => {
                    let (ptr, len) = me.write(config.as_bytes())?;
                    init.call(&mut me.store, (ptr, len))
                        .context("planetore_init")?;
                }
                Err(_) => bail!(
                    "'config' is given but the module does not export 'planetore_init(i32, i32)'"
                ),
            }
        }
        Ok(me)
    }

    /// Writes into module memory and returns the location
    fn write(&mut self, bytes: &[u8]) -> Result<(i32, i32)> {
        let len = i32::try_from(bytes.len()).context("input is too large")?;
        let ptr = self
            .alloc
            .call(&mut self.store, len)
            .context("planetore_alloc")?;
        self.memory
            .write(&mut self.store, ptr as u32 as usize, bytes)
            .context("planetore_alloc returned a place outside the memory")?;
        Ok((ptr, len))
    }

    /// Passes the input to the `hook` function and returns its output (`None` if nothing emitted)
    fn call(&mut self, input: &[u8], hook: Hook) -> Result<Option<String>> {
        let (ptr, len) = self.write(input)?;
        let (func, name) = match hook {
            Hook::Process => (Some(self.process), "planetore_process"),
            Hook::Layer => (self.postprocess, "planetore_postprocess"),
            Hook::Tile => (self.postprocess_tile, "planetore_postprocess_tile"),
        };
        let func = func.with_context(|| format!("the module does not export '{name}'"))?;
        let ret = func.call(&mut self.store, (ptr, len)).context(name)?;
        if ret == 0 {
            return Ok(None);
        }
        let (out_ptr, out_len) = (
            (ret as u64 >> 32) as usize,
            (ret as u64 & 0xffff_ffff) as usize,
        );
        let data = self.memory.data(&self.store);
        let bytes = data
            .get(out_ptr..out_ptr.saturating_add(out_len))
            .with_context(|| format!("{name} returned a place outside the memory"))?;
        Ok(Some(
            String::from_utf8(bytes.to_vec()).context("the output is not UTF-8")?,
        ))
    }
}

/// WASM plugin
pub struct WasmPlugin {
    name: String,
    engine: Engine,
    module: Module,
    config: Option<String>,
    sources: Vec<String>,
    /// Tag filter: (key, values; `None` for any value). Empty passes everything
    keys: Vec<(String, Option<Vec<String>>)>,
    /// Layer name -> id (layers the module may write to)
    layers: HashMap<String, LayerId>,
    /// Layers not built (`exclude_layers`, also set by the CLI from `--exclude-layers`);
    /// features for them are dropped silently
    skipped: Vec<String>,
    /// Idle instances
    pool: Mutex<Vec<Instance>>,
    errors: AtomicUsize,
    /// Whether the module exports `planetore_postprocess`
    postprocess: bool,
    /// Whether the module exports `planetore_postprocess_tile`
    postprocess_tile: bool,
    /// Number of layer/tile postprocessing failures
    post_errors: AtomicUsize,
}

impl WasmPlugin {
    /// Builds from one schema `plugins` entry and registers its layers in `registry`.
    /// `options` are the entry's items except `name` and `sources` (`wasm` is already resolved)
    pub fn new(
        name: &str,
        sources: &[String],
        options: &Map<String, J>,
        registry: &mut LayerRegistry,
    ) -> Result<Self> {
        for k in options.keys() {
            if !matches!(
                k.as_str(),
                "wasm" | "keys" | "layers" | "exclude_layers" | "config"
            ) {
                bail!("unknown option '{k}' (wasm / keys / layers / exclude_layers / config)");
            }
        }
        let path = options
            .get("wasm")
            .and_then(J::as_str)
            .context("'wasm' (the path of the module) is required")?;
        let bytes =
            std::fs::read(path).with_context(|| format!("read {}", Path::new(path).display()))?;
        let engine = Engine::default();
        let module = Module::new(&engine, &bytes).with_context(|| format!("load {path}"))?;
        if let Some(i) = module.imports().next() {
            bail!(
                "{path}: the module imports '{}::{}' (modules must not import anything; build for wasm32-unknown-unknown)",
                i.module(),
                i.name()
            );
        }
        let keys = match options.get("keys") {
            None => Vec::new(),
            Some(v) => parse_keys(v)?,
        };
        let mut layers = HashMap::new();
        let defs = match options.get("layers") {
            Some(J::Array(a)) if !a.is_empty() => a,
            _ => bail!("'layers' (the layers the module writes to) is required"),
        };
        let excluded: Vec<&str> = match options.get("exclude_layers") {
            None => Vec::new(),
            Some(J::Array(a)) => a
                .iter()
                .map(|v| v.as_str().context("'exclude_layers' must be layer names"))
                .collect::<Result<_>>()?,
            Some(_) => bail!("'exclude_layers' must be a list of layer names"),
        };
        let mut skipped = Vec::new();
        for d in defs {
            let info = layer_info(d)?;
            if excluded.contains(&info.name.as_str()) {
                skipped.push(info.name);
                continue;
            }
            let name = info.name.clone();
            layers.insert(name, registry.add(info));
        }
        let config = options.get("config").map(J::to_string);
        // Instantiate once now so configuration errors surface early
        let first = Instance::new(&engine, &module, config.as_deref()).context(path.to_string())?;
        let postprocess = first.postprocess.is_some();
        let postprocess_tile = first.postprocess_tile.is_some();
        Ok(Self {
            name: name.to_string(),
            engine,
            module,
            config,
            sources: sources.to_vec(),
            keys,
            layers,
            skipped,
            pool: Mutex::new(vec![first]),
            errors: AtomicUsize::new(0),
            postprocess,
            postprocess_tile,
            post_errors: AtomicUsize::new(0),
        })
    }

    fn wants(&self, f: &SourceFeature<'_>) -> bool {
        !self.layers.is_empty()
            && (self.sources.is_empty() || self.sources.iter().any(|s| s == f.source))
            && (self.keys.is_empty()
                || f.tags.iter().any(|(k, v)| {
                    self.keys.iter().any(|(wk, wv)| {
                        wk == k && wv.as_ref().is_none_or(|vs| vs.iter().any(|x| x == v))
                    })
                }))
    }

    /// Logs a layer/tile postprocessing failure (only the first few)
    fn post_error(&self, what: &str, e: &anyhow::Error) {
        let n = self.post_errors.fetch_add(1, Ordering::Relaxed);
        if n < MAX_LOGGED_ERRORS {
            log::warn!(
                "plugin '{}': {what}: {e:#}{}",
                self.name,
                if n + 1 == MAX_LOGGED_ERRORS {
                    " (further postprocess errors are not shown)"
                } else {
                    ""
                }
            );
        }
    }

    /// Converts tile postprocessing output into layers and features (module layers only)
    fn tile_layers(&self, out: J) -> Result<Vec<(LayerId, Vec<TileFeature>)>> {
        let items = match out {
            J::Array(a) => a,
            J::Object(mut o) => match o.remove("layers") {
                Some(J::Array(a)) => a,
                _ => bail!("the output must be {{\"layers\": [...]}} or a list of layers"),
            },
            _ => bail!("the output must be {{\"layers\": [...]}} or a list of layers"),
        };
        let mut seen = Vec::new();
        items
            .into_iter()
            .map(|item| {
                let J::Object(mut o) = item else {
                    bail!("each output layer must be an object with 'name' and 'features'");
                };
                for k in o.keys() {
                    if !matches!(k.as_str(), "name" | "features") {
                        bail!("unknown key '{k}' in an output layer (name / features)");
                    }
                }
                let name = o
                    .get("name")
                    .and_then(J::as_str)
                    .context("each output layer needs a 'name'")?
                    .to_string();
                let id = *self
                    .layers
                    .get(&name)
                    .with_context(|| format!("layer '{name}' is not one of the module's layers"))?;
                if seen.contains(&id) {
                    bail!("layer '{name}' appears twice in the output");
                }
                seen.push(id);
                let features = match o.remove("features") {
                    Some(J::Array(a)) => a,
                    _ => bail!("layer '{name}': 'features' must be a list"),
                };
                let features = features
                    .into_iter()
                    .map(tile_feature)
                    .collect::<Result<Vec<_>>>()
                    .with_context(|| format!("layer '{name}'"))?;
                Ok((id, features))
            })
            .collect()
    }

    fn error(&self, f: &SourceFeature<'_>, e: &anyhow::Error) {
        let n = self.errors.fetch_add(1, Ordering::Relaxed);
        if n < MAX_LOGGED_ERRORS {
            log::warn!(
                "plugin '{}': {} {} {}: {e:#}",
                self.name,
                f.source,
                kind_name(f.kind),
                f.id
            );
        }
    }

    /// Passes a feature to the module and parses the output JSON
    fn run(&self, f: &SourceFeature<'_>) -> Result<Option<J>> {
        self.call(&input_json(f), Hook::Process)
    }

    /// Passes input to the module's `hook` function and parses the output JSON
    fn call(&self, input: &[u8], hook: Hook) -> Result<Option<J>> {
        let mut inst = match self.pool.lock().unwrap().pop() {
            Some(i) => i,
            None => Instance::new(&self.engine, &self.module, self.config.as_deref())?,
        };
        let out = inst.call(input, hook);
        // A trapped instance has unknown internal state, so do not return it to the pool
        if out.is_ok() {
            self.pool.lock().unwrap().push(inst);
        }
        let Some(text) = out? else {
            return Ok(None);
        };
        Ok(Some(
            serde_json::from_str(&text).context("the output is not JSON")?,
        ))
    }

    fn features(&self, f: &SourceFeature<'_>, out: J, sink: &mut Vec<Feature>) -> Result<()> {
        let items = match out {
            J::Array(a) => a,
            o @ J::Object(_) => vec![o],
            _ => bail!("the output must be a list of features"),
        };
        for item in items {
            let J::Object(o) = item else {
                bail!("each output feature must be an object");
            };
            if let Some(feature) = self.feature(f, &o)? {
                sink.push(feature);
            }
        }
        Ok(())
    }

    fn feature(&self, f: &SourceFeature<'_>, o: &Map<String, J>) -> Result<Option<Feature>> {
        for k in o.keys() {
            if !matches!(
                k.as_str(),
                "layer"
                    | "geometry"
                    | "min_zoom"
                    | "max_zoom"
                    | "sort_key"
                    | "attrs"
                    | "buffer"
                    | "min_size"
                    | "tolerance"
            ) {
                bail!("unknown key '{k}' in an output feature");
            }
        }
        let layer_name = o
            .get("layer")
            .and_then(J::as_str)
            .context("'layer' is required")?;
        if self.skipped.iter().any(|s| s == layer_name) {
            return Ok(None);
        }
        let layer = *self
            .layers
            .get(layer_name)
            .with_context(|| format!("layer '{layer_name}' is not in the plugin's 'layers'"))?;
        let geometry_name = o
            .get("geometry")
            .and_then(J::as_str)
            .context("'geometry' is required")?;
        let int = |k: &str| -> Result<Option<i64>> {
            match o.get(k) {
                None | Some(J::Null) => Ok(None),
                Some(v) => v
                    .as_i64()
                    .map(Some)
                    .with_context(|| format!("'{k}' must be an integer")),
            }
        };
        let num = |k: &str| -> Result<Option<f64>> {
            match o.get(k) {
                None | Some(J::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .map(Some)
                    .with_context(|| format!("'{k}' must be a number")),
            }
        };
        let zoom = |k: &str, default: u8| -> Result<u8> {
            Ok(match int(k)? {
                Some(z) => u8::try_from(z)
                    .ok()
                    .filter(|z| *z <= 30)
                    .with_context(|| format!("'{k}' must be 0..30"))?,
                None => default,
            })
        };
        let min_zoom = zoom("min_zoom", 0)?;
        let max_zoom = zoom("max_zoom", 14)?;
        let Some(geometry) = geometry(f, geometry_name, max_zoom)? else {
            return Ok(None);
        };
        let mut feature = Feature::new(layer, f.feature_id(), geometry);
        feature.min_zoom = min_zoom;
        feature.max_zoom = max_zoom;
        if let Some(k) = int("sort_key")? {
            feature.sort_key = i32::try_from(k).context("'sort_key' is too large")?;
        }
        if let Some(b) = num("buffer")? {
            anyhow::ensure!(b >= 0.0, "'buffer' must be 0 or more, got {b}");
            feature.buffer_px = b;
        }
        if let Some(m) = num("min_size")? {
            feature.min_pixel_size = m;
        }
        if let Some(t) = num("tolerance")? {
            feature.tolerance_px = t;
            feature.tolerance_px_at_max_zoom = t.min(feature.tolerance_px_at_max_zoom);
        }
        match o.get("attrs") {
            None | Some(J::Null) => {}
            Some(J::Object(attrs)) => {
                for (k, v) in attrs {
                    let value = match v {
                        J::Null => continue,
                        J::String(s) => Value::String(s.clone()),
                        J::Bool(b) => Value::Bool(*b),
                        J::Number(n) => match n.as_i64() {
                            Some(i) => Value::Int(i),
                            None => Value::Double(n.as_f64().unwrap_or(f64::NAN)),
                        },
                        _ => bail!("attribute '{k}' must be a string, number or boolean"),
                    };
                    feature.attrs.push(Attr {
                        key: k.clone(),
                        value,
                        min_zoom: 0,
                    });
                }
            }
            Some(_) => bail!("'attrs' must be an object"),
        }
        Ok(Some(feature))
    }
}

/// `keys`: a list of tag keys (`[highway, railway]`) or a map of key -> values
/// (`{highway: [motorway, trunk], railway: true}`; `true` matches any value)
fn parse_keys(v: &J) -> Result<Vec<(String, Option<Vec<String>>)>> {
    let strings = |a: &[J]| -> Result<Vec<String>> {
        a.iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .context("'keys' must be strings")
            })
            .collect()
    };
    Ok(match v {
        J::Array(a) => strings(a)?.into_iter().map(|k| (k, None)).collect(),
        J::Object(o) => o
            .iter()
            .map(|(k, v)| {
                Ok((
                    k.clone(),
                    match v {
                        J::Bool(true) => None,
                        J::String(s) => Some(vec![s.clone()]),
                        J::Array(a) => Some(strings(a)?),
                        _ => bail!("'keys.{k}' must be true, a value or a list of values"),
                    },
                ))
            })
            .collect::<Result<_>>()?,
        _ => bail!("'keys' must be a list of tag names or a map of tag names to values"),
    })
}

fn kind_name(k: ElementKind) -> &'static str {
    match k {
        ElementKind::Node => "node",
        ElementKind::Way => "way",
        ElementKind::Relation => "relation",
        ElementKind::Other => "other",
    }
}

/// JSON for an input feature (written directly, without building a serde_json Value)
fn input_json(f: &SourceFeature<'_>) -> Vec<u8> {
    struct Tags<'a>(&'a [(&'a str, &'a str)]);
    impl serde::Serialize for Tags<'_> {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.collect_map(self.0.iter().map(|(k, v)| (k, v)))
        }
    }
    #[derive(serde::Serialize)]
    struct Input<'a> {
        source: &'a str,
        source_layer: Option<&'a str>,
        kind: &'static str,
        id: i64,
        geometry: Vec<&'static str>,
        tags: Tags<'a>,
    }
    let geometry = [
        (GeometryType::Point, "point"),
        (GeometryType::Line, "line"),
        (GeometryType::Polygon, "polygon"),
    ]
    .into_iter()
    .filter(|(t, _)| f.can_be(*t))
    .map(|(_, n)| n)
    .collect();
    let input = Input {
        source: f.source,
        source_layer: f.source_layer,
        kind: kind_name(f.kind),
        id: f.id,
        geometry,
        tags: Tags(f.tags),
    };
    let mut out = Vec::with_capacity(128 + f.tags.len() * 32);
    serde_json::to_writer(&mut out, &input).expect("JSON of strings and numbers");
    out
}

/// Builds the shape named by the output `geometry` (same names as `geometry` in the schema YAML)
fn geometry(f: &SourceFeature<'_>, name: &str, max_zoom: u8) -> Result<Option<Geometry>> {
    let point = |p: Option<[f64; 2]>| p.map(|p| Geometry::Point(vec![p]));
    let area_or_line = || {
        f.geometry_as(GeometryType::Polygon)
            .or_else(|| f.geometry_as(GeometryType::Line))
            .or_else(|| f.geometry_as(GeometryType::Point))
    };
    Ok(match name {
        "point" => f.geometry_as(GeometryType::Point),
        "line" => f.geometry_as(GeometryType::Line),
        "polygon" => f.geometry_as(GeometryType::Polygon),
        "label_point" => f.label_point(),
        "centroid" => area_or_line().and_then(|g| point(measure::centroid(&g))),
        "centroid_if_convex" => area_or_line().and_then(|g| point(measure::centroid_if_convex(&g))),
        "innermost_point" => {
            let precision = 1.0 / (256.0 * (1u64 << max_zoom) as f64);
            area_or_line().and_then(|g| point(measure::innermost_point(&g, precision)))
        }
        _ => bail!(
            "unknown geometry '{name}' (point / line / polygon / label_point / centroid / centroid_if_convex / innermost_point)"
        ),
    })
}

/// A feature passed to postprocessing (`id` / `sort_key` / `attrs` / `geometry`)
struct TileFeatureJson<'a>(&'a TileFeature);

impl serde::Serialize for TileFeatureJson<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let f = self.0;
        Out {
            id: f.id,
            sort_key: f.sort_key,
            attrs: Attrs(&f.attrs),
            geometry: match &f.geometry {
                TileGeometry::Point(p) => Geom::Point(p),
                TileGeometry::Line(l) => Geom::Line(l),
                TileGeometry::Polygon(p) => Geom::Polygon(p),
            },
        }
        .serialize(s)
    }
}

#[derive(serde::Serialize)]
struct TileJson {
    z: u8,
    x: u32,
    y: u32,
}

impl From<TileCoord> for TileJson {
    fn from(t: TileCoord) -> Self {
        Self {
            z: t.z,
            x: t.x,
            y: t.y,
        }
    }
}

/// Input JSON for tile postprocessing
fn postprocess_tile_input(tile: TileCoord, layers: &[(&str, &[TileFeature])]) -> Vec<u8> {
    #[derive(serde::Serialize)]
    struct Layer<'a> {
        name: &'a str,
        features: Vec<TileFeatureJson<'a>>,
    }
    #[derive(serde::Serialize)]
    struct Input<'a> {
        tile: TileJson,
        extent: u32,
        layers: Vec<Layer<'a>>,
    }
    let input = Input {
        tile: tile.into(),
        extent: EXTENT,
        layers: layers
            .iter()
            .map(|(name, fs)| Layer {
                name,
                features: fs.iter().map(TileFeatureJson).collect(),
            })
            .collect(),
    };
    serde_json::to_vec(&input).expect("JSON of strings and numbers")
}

struct Attrs<'a>(&'a [(String, Value)]);

impl serde::Serialize for Attrs<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.0.iter().map(|(k, v)| {
            let v = match v {
                Value::String(x) => J::from(x.as_str()),
                Value::Int(x) => J::from(*x),
                Value::Double(x) => J::from(*x),
                Value::Bool(x) => J::from(*x),
            };
            (k, v)
        }))
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "type", content = "coordinates", rename_all = "lowercase")]
enum Geom<'a> {
    Point(&'a [IPoint]),
    Line(&'a [Vec<IPoint>]),
    Polygon(&'a [Vec<Vec<IPoint>>]),
}

#[derive(serde::Serialize)]
struct Out<'a> {
    id: u64,
    sort_key: i32,
    attrs: Attrs<'a>,
    geometry: Geom<'a>,
}

/// Input JSON for layer postprocessing
fn postprocess_input(tile: TileCoord, layer: &str, features: &[TileFeature]) -> Vec<u8> {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        tile: TileJson,
        layer: &'a str,
        extent: u32,
        features: Vec<TileFeatureJson<'a>>,
    }
    let input = Input {
        tile: tile.into(),
        layer,
        extent: EXTENT,
        features: features.iter().map(TileFeatureJson).collect(),
    };
    serde_json::to_vec(&input).expect("JSON of strings and numbers")
}

/// Converts layer postprocessing output into features
fn tile_features(out: J) -> Result<Vec<TileFeature>> {
    let items = match out {
        J::Array(a) => a,
        J::Object(mut o) => match o.remove("features") {
            Some(J::Array(a)) => a,
            _ => bail!("the output must be a list of features or {{\"features\": [...]}}"),
        },
        _ => bail!("the output must be a list of features"),
    };
    items.into_iter().map(tile_feature).collect()
}

fn tile_feature(item: J) -> Result<TileFeature> {
    let J::Object(mut o) = item else {
        bail!("each output feature must be an object");
    };
    for k in o.keys() {
        if !matches!(k.as_str(), "id" | "sort_key" | "attrs" | "geometry") {
            bail!("unknown key '{k}' in an output feature (id / sort_key / attrs / geometry)");
        }
    }
    let id = match o.get("id") {
        None | Some(J::Null) => 0,
        Some(v) => v.as_u64().context("'id' must be a non-negative integer")?,
    };
    let sort_key = match o.get("sort_key") {
        None | Some(J::Null) => 0,
        Some(v) => v
            .as_i64()
            .and_then(|k| i32::try_from(k).ok())
            .context("'sort_key' must be a 32-bit integer")?,
    };
    let attrs = match o.remove("attrs") {
        None | Some(J::Null) => Vec::new(),
        Some(J::Object(a)) => a
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| {
                let value = match v {
                    J::String(s) => Value::String(s),
                    J::Bool(b) => Value::Bool(b),
                    J::Number(n) => match n.as_i64() {
                        Some(i) => Value::Int(i),
                        None => Value::Double(n.as_f64().unwrap_or(f64::NAN)),
                    },
                    _ => bail!("attribute '{k}' must be a string, number or boolean"),
                };
                Ok((k, value))
            })
            .collect::<Result<_>>()?,
        Some(_) => bail!("'attrs' must be an object"),
    };
    let J::Object(g) = o.remove("geometry").context("'geometry' is required")? else {
        bail!("'geometry' must be {{\"type\": ..., \"coordinates\": ...}}");
    };
    let ty = g
        .get("type")
        .and_then(J::as_str)
        .context("'geometry.type' is required")?;
    let coords = g
        .get("coordinates")
        .context("'geometry.coordinates' is required")?;
    let geometry = match ty {
        "point" => TileGeometry::Point(points(coords)?),
        "line" => TileGeometry::Line(
            list(coords)?
                .iter()
                .map(points)
                .filter(|l| l.as_ref().map_or(true, |l| l.len() >= 2))
                .collect::<Result<_>>()?,
        ),
        "polygon" => TileGeometry::Polygon(
            list(coords)?
                .iter()
                .map(|p| {
                    list(p)?
                        .iter()
                        .map(|r| {
                            let mut r = points(r)?;
                            if let Some(&first) = r.first()
                                && r.last() != Some(&first)
                            {
                                r.push(first);
                            }
                            Ok(r)
                        })
                        .filter(|r| r.as_ref().map_or(true, |r| r.len() >= 4))
                        .collect::<Result<Vec<_>>>()
                })
                .filter(|p| p.as_ref().map_or(true, |p| !p.is_empty()))
                .collect::<Result<_>>()?,
        ),
        _ => bail!("unknown geometry type '{ty}' (point / line / polygon)"),
    };
    Ok(TileFeature {
        id,
        sort_key,
        attrs,
        geometry,
    })
}

fn list(v: &J) -> Result<&Vec<J>> {
    v.as_array().context("coordinates must be nested lists")
}

fn points(v: &J) -> Result<Vec<IPoint>> {
    list(v)?
        .iter()
        .map(|p| {
            let xy = |i: usize| {
                p.get(i)
                    .and_then(J::as_i64)
                    .and_then(|c| i32::try_from(c).ok())
                    .context("a point must be [x, y] of integers")
            };
            Ok([xy(0)?, xy(1)?])
        })
        .collect()
}

/// One `layers` entry: a layer name or `{id, min_zoom, max_zoom, description}`
fn layer_info(d: &J) -> Result<LayerInfo> {
    let mut info = match d {
        J::String(s) => LayerInfo::new(s),
        J::Object(o) => {
            for k in o.keys() {
                if !matches!(k.as_str(), "id" | "min_zoom" | "max_zoom" | "description") {
                    bail!("unknown key '{k}' in 'layers' (id / min_zoom / max_zoom / description)");
                }
            }
            let mut info = LayerInfo::new(
                o.get("id")
                    .and_then(J::as_str)
                    .context("a layer needs 'id'")?,
            );
            let zoom = |k: &str| -> Result<Option<u8>> {
                o.get(k)
                    .map(|v| {
                        v.as_u64()
                            .and_then(|z| u8::try_from(z).ok())
                            .with_context(|| format!("'{k}' must be a zoom"))
                    })
                    .transpose()
            };
            if let Some(z) = zoom("min_zoom")? {
                info.min_zoom = z;
            }
            if let Some(z) = zoom("max_zoom")? {
                info.max_zoom = z;
            }
            if let Some(s) = o.get("description").and_then(J::as_str) {
                info.description = s.to_string();
            }
            info
        }
        _ => bail!("each of 'layers' must be a name or an object"),
    };
    // The module decides the attributes, so collect them from emitted features
    info.fields_from_data = true;
    Ok(info)
}

impl Plugin for WasmPlugin {
    fn name(&self) -> &str {
        &self.name
    }

    fn process_feature(&self, feature: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !self.wants(feature) {
            return;
        }
        let result = self
            .run(feature)
            .and_then(|o| o.map_or(Ok(()), |o| self.features(feature, o, out)));
        if let Err(e) = result {
            self.error(feature, &e);
        }
    }

    fn postprocess_layer(
        &self,
        tile: TileCoord,
        layer: &LayerInfo,
        features: &mut Vec<TileFeature>,
    ) {
        if !self.postprocess || features.is_empty() || !self.layers.contains_key(&layer.name) {
            return;
        }
        let result = self
            .call(&postprocess_input(tile, &layer.name, features), Hook::Layer)
            .and_then(|o| o.map(tile_features).transpose());
        match result {
            Ok(Some(out)) => *features = out,
            Ok(None) => {}
            Err(e) => self.post_error(&format!("postprocess {} in {tile}", layer.name), &e),
        }
    }

    fn postprocess_tile(&self, tile: TileCoord, layers: &mut Vec<LayerData>) {
        if !self.postprocess_tile {
            return;
        }
        let names: HashMap<LayerId, &str> = self
            .layers
            .iter()
            .map(|(n, &id)| (id, n.as_str()))
            .collect();
        let mine: Vec<(&str, &[TileFeature])> = layers
            .iter()
            .filter(|l| !l.features.is_empty())
            .filter_map(|l| names.get(&l.layer).map(|n| (*n, l.features.as_slice())))
            .collect();
        if mine.is_empty() {
            return;
        }
        let result = self
            .call(&postprocess_tile_input(tile, &mine), Hook::Tile)
            .and_then(|o| o.map(|o| self.tile_layers(o)).transpose());
        match result {
            Ok(Some(out)) => {
                for (id, features) in out {
                    match layers.iter_mut().find(|l| l.layer == id) {
                        Some(l) => l.features = features,
                        None => layers.push(LayerData {
                            layer: id,
                            features,
                        }),
                    }
                }
                layers.retain(|l| !l.features.is_empty() || !names.contains_key(&l.layer));
            }
            Ok(None) => {}
            Err(e) => self.post_error(&format!("postprocess_tile in {tile}"), &e),
        }
    }

    fn finish_all(&self, _out: &mut Vec<FinishedFeature>) {
        let n = self.errors.load(Ordering::Relaxed);
        if n > MAX_LOGGED_ERRORS {
            log::warn!(
                "plugin '{}': {n} features failed ({} more than shown above)",
                self.name,
                n - MAX_LOGGED_ERRORS
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::feature::ReadyGeometry;
    use serde_json::json;

    /// Module that returns `output` regardless of input (0 if `output` is empty)
    fn fixed(output: &str) -> String {
        let len = output.len();
        let escaped: String = output.bytes().map(|b| format!("\\{b:02x}")).collect();
        let ret = if len == 0 {
            0
        } else {
            (16u64 << 32) | len as u64
        };
        format!(
            r#"(module
                 (memory (export "memory") 1)
                 (data (i32.const 16) "{escaped}")
                 (func (export "planetore_alloc") (param i32) (result i32) (i32.const 4096))
                 (func (export "planetore_process") (param i32 i32) (result i64) (i64.const {ret})))"#
        )
    }

    fn plugin(wat: &str, options: J) -> Result<(WasmPlugin, LayerRegistry)> {
        // Tests run in parallel, so use a separate file per call
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "planetore-wasm-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("m.wasm");
        std::fs::write(&path, wat)?;
        let J::Object(mut o) = options else {
            unreachable!()
        };
        o.insert("wasm".into(), J::String(path.display().to_string()));
        o.entry("layers").or_insert(json!(["l"]));
        let mut reg = LayerRegistry::new();
        let p = WasmPlugin::new("t", &["osm".to_string()], &o, &mut reg)?;
        Ok((p, reg))
    }

    fn run(p: &WasmPlugin, tags: &[(&str, &str)], g: Geometry) -> Vec<Feature> {
        let geometry = ReadyGeometry(g);
        let f = SourceFeature {
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 7,
            tags,
            text_tags: &[],
            geometry: &geometry,
        };
        let mut out = Vec::new();
        p.process_feature(&f, &mut out);
        out
    }

    fn square() -> Geometry {
        Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ]]])
    }

    #[test]
    fn makes_features_from_the_output() {
        let (p, reg) = plugin(
            &fixed(
                r#"[{"layer":"l","geometry":"centroid","min_zoom":3,"sort_key":-2,
                     "attrs":{"s":"x","i":2,"d":1.5,"b":true,"n":null}},
                    {"layer":"l","geometry":"line"}]"#,
            ),
            json!({"layers": [{"id": "l", "min_zoom": 2, "description": "d"}]}),
        )
        .unwrap();
        let info = reg.get(0);
        assert_eq!(
            (info.name.as_str(), info.min_zoom, info.description.as_str()),
            ("l", 2, "d")
        );
        assert!(info.fields_from_data);
        // a polygon cannot become a line, so the second feature is not emitted
        let out = run(&p, &[("a", "b")], square());
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!(f.geometry, Geometry::Point(vec![[0.5, 0.5]]));
        assert_eq!((f.id, f.min_zoom, f.max_zoom, f.sort_key), (72, 3, 14, -2));
        let attrs: Vec<(&str, &Value)> =
            f.attrs.iter().map(|a| (a.key.as_str(), &a.value)).collect();
        assert_eq!(
            attrs,
            // attributes in name order (nulls omitted)
            vec![
                ("b", &Value::Bool(true)),
                ("d", &Value::Double(1.5)),
                ("i", &Value::Int(2)),
                ("s", &Value::String("x".into())),
            ]
        );
        // a module that emits nothing
        let (p, _) = plugin(&fixed(""), json!({})).unwrap();
        assert!(run(&p, &[], square()).is_empty());
    }

    #[test]
    fn passes_only_the_wanted_features() {
        let (p, _) = plugin(
            &fixed(r#"[{"layer":"l","geometry":"polygon"}]"#),
            json!({"keys": ["building"]}),
        )
        .unwrap();
        assert!(run(&p, &[("highway", "primary")], square()).is_empty());
        assert_eq!(run(&p, &[("building", "yes")], square()).len(), 1);
        let (p, _) = plugin(
            &fixed(r#"[{"layer":"l","geometry":"polygon"}]"#),
            json!({"keys": {"highway": ["primary", "trunk"], "railway": true, "aeroway": "runway"}}),
        )
        .unwrap();
        assert!(run(&p, &[("highway", "footway")], square()).is_empty());
        assert!(run(&p, &[("aeroway", "taxiway")], square()).is_empty());
        for t in [
            ("highway", "trunk"),
            ("railway", "rail"),
            ("aeroway", "runway"),
        ] {
            assert_eq!(run(&p, &[t], square()).len(), 1, "{t:?}");
        }
        // features for excluded layers are dropped silently (the layer is not registered either)
        let (p, reg) = plugin(
            &fixed(r#"[{"layer":"l","geometry":"polygon"},{"layer":"m","geometry":"polygon"}]"#),
            json!({"layers": ["l", "m"], "exclude_layers": ["l"]}),
        )
        .unwrap();
        assert_eq!(
            reg.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
            ["m"]
        );
        let out = run(&p, &[], square());
        assert_eq!(out.len(), 1);
        assert_eq!(p.errors.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn reports_bad_modules_and_outputs() {
        let err = |wat: &str, o: J| {
            plugin(wat, o)
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        assert!(err("(module)", json!({})).contains("'memory'"));
        assert!(
            err(
                r#"(module (import "env" "f" (func)) (memory (export "memory") 1))"#,
                json!({})
            )
            .contains("imports 'env::f'")
        );
        assert!(err(&fixed(""), json!({"config": {}})).contains("planetore_init"));
        assert!(err(&fixed(""), json!({"layer": ["l"]})).contains("unknown option 'layer'"));
        assert!(err(&fixed(""), json!({"layers": []})).contains("'layers'"));
        // invalid output and traps skip the feature and are counted
        for wat in [
            fixed(r#"[{"layer":"other","geometry":"point"}]"#),
            fixed(r#"[{"layer":"l","geometry":"area"}]"#),
            fixed(r#"[{"layer":"l","geometry":"point","attrs":{"a":[1]}}]"#),
            fixed("not json"),
            r#"(module (memory (export "memory") 1)
                 (func (export "planetore_alloc") (param i32) (result i32) (i32.const 0))
                 (func (export "planetore_process") (param i32 i32) (result i64) unreachable))"#
                .to_string(),
        ] {
            let (p, _) = plugin(&wat, json!({})).unwrap();
            assert!(
                run(&p, &[], Geometry::Point(vec![[0.5, 0.5]])).is_empty(),
                "{wat}"
            );
            assert_eq!(p.errors.load(Ordering::Relaxed), 1, "{wat}");
        }
    }

    #[test]
    fn calls_init_with_the_config() {
        // remembers the length passed to planetore_init and returns it as min_zoom
        let wat = r#"(module
            (memory (export "memory") 1)
            (global $n (mut i32) (i32.const 0))
            (data (i32.const 16) "[{\"layer\":\"l\",\"geometry\":\"point\",\"min_zoom\":0}]")
            (func (export "planetore_alloc") (param i32) (result i32) (i32.const 4096))
            (func (export "planetore_init") (param i32 i32) (global.set $n (local.get 1)))
            (func (export "planetore_process") (param i32 i32) (result i64)
              ;; rewrite the 0 of "min_zoom":0 (byte 16 + 44) to '0' + length
              (i32.store8 (i32.const 60) (i32.add (i32.const 48) (global.get $n)))
              (i64.const 68719476783)))"#;
        let (p, _) = plugin(wat, json!({"config": {"a": 1}})).unwrap();
        let out = run(&p, &[], Geometry::Point(vec![[0.5, 0.5]]));
        // {"a":1} is 7 bytes
        assert_eq!(out[0].min_zoom, 7);
    }

    /// Module that emits nothing at feature creation and runs `post` as the layer postprocessing
    /// body (`(param $p i32) (param $l i32) (result i64)`). `data` is placed at address 16
    fn post_module(post: &str, data: &str) -> String {
        let escaped: String = data.bytes().map(|b| format!("\\{b:02x}")).collect();
        format!(
            r#"(module
                 (memory (export "memory") 1)
                 (data (i32.const 16) "{escaped}")
                 (func (export "planetore_alloc") (param i32) (result i32) (i32.const 4096))
                 (func (export "planetore_process") (param i32 i32) (result i64) (i64.const 0))
                 (func (export "planetore_postprocess") (param $p i32) (param $l i32) (result i64) {post}))"#
        )
    }

    fn tile_features_sample() -> Vec<TileFeature> {
        vec![
            TileFeature {
                id: 12,
                sort_key: -3,
                attrs: vec![
                    ("a".into(), Value::String("x".into())),
                    ("b".into(), Value::Int(2)),
                    ("c".into(), Value::Double(1.5)),
                    ("d".into(), Value::Bool(true)),
                ],
                geometry: TileGeometry::Line(vec![vec![[-5, 0], [10, 4100]]]),
            },
            TileFeature {
                id: 0,
                sort_key: 0,
                attrs: Vec::new(),
                geometry: TileGeometry::Polygon(vec![vec![vec![[0, 0], [8, 0], [8, 8], [0, 0]]]]),
            },
            TileFeature {
                id: 3,
                sort_key: 1,
                attrs: Vec::new(),
                geometry: TileGeometry::Point(vec![[1, 2], [3, 4]]),
            },
        ]
    }

    #[test]
    fn postprocess_gets_and_returns_the_tile_features() {
        // echo the input (it comes back as {"tile": ..., "features": [...]})
        let echo = "(i64.or (i64.shl (i64.extend_i32_u (local.get $p)) (i64.const 32)) (i64.extend_i32_u (local.get $l)))";
        let (p, reg) = plugin(&post_module(echo, ""), json!({})).unwrap();
        let info = reg.get(0).clone();
        let before = tile_features_sample();
        let mut fs = before.clone();
        p.postprocess_layer(TileCoord::new(14, 1, 2), &info, &mut fs);
        assert_eq!(fs, before);

        let input: J =
            serde_json::from_slice(&postprocess_input(TileCoord::new(14, 1, 2), "l", &before))
                .unwrap();
        assert_eq!(input["tile"], json!({"z": 14, "x": 1, "y": 2}));
        assert_eq!(input["extent"], json!(4096));
        assert_eq!(
            input["features"][0],
            json!({"id": 12, "sort_key": -3, "attrs": {"a": "x", "b": 2, "c": 1.5, "d": true},
                   "geometry": {"type": "line", "coordinates": [[[-5, 0], [10, 4100]]]}})
        );
        assert_eq!(
            input["features"][2]["geometry"],
            json!({"type": "point", "coordinates": [[1, 2], [3, 4]]})
        );

        // other plugins' and schema layers are untouched
        let mut other = before.clone();
        let mut trap = LayerInfo::new("other");
        trap.min_zoom = 0;
        let (q, _) = plugin(&post_module("unreachable", ""), json!({})).unwrap();
        q.postprocess_layer(TileCoord::new(14, 1, 2), &trap, &mut other);
        assert_eq!(other, before);
    }

    #[test]
    fn postprocess_output_replaces_the_features() {
        let out = r#"[{"geometry":{"type":"polygon","coordinates":[[[[0,0],[4,0],[4,4]],[[1,1],[2,1]]]]},
                      "attrs":{"k":"v","n":null}},
                     {"id":5,"sort_key":2,"geometry":{"type":"line","coordinates":[[[0,0]],[[1,1],[2,2]]]}}]"#;
        let ret = (16u64 << 32) | out.len() as u64;
        let (p, reg) = plugin(&post_module(&format!("(i64.const {ret})"), out), json!({})).unwrap();
        let info = reg.get(0).clone();
        let mut fs = tile_features_sample();
        p.postprocess_layer(TileCoord::new(14, 1, 2), &info, &mut fs);
        assert_eq!(fs.len(), 2);
        // unclosed exteriors are closed; rings and lines with too few points are dropped
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Polygon(vec![vec![vec![[0, 0], [4, 0], [4, 4], [0, 0]]]])
        );
        assert_eq!(
            fs[0].attrs,
            vec![("k".to_string(), Value::String("v".into()))]
        );
        assert_eq!((fs[1].id, fs[1].sort_key), (5, 2));
        assert_eq!(
            fs[1].geometry,
            TileGeometry::Line(vec![vec![[1, 1], [2, 2]]])
        );

        // returning 0 means no change
        let (p, _) = plugin(&post_module("(i64.const 0)", ""), json!({})).unwrap();
        let mut fs = tile_features_sample();
        p.postprocess_layer(TileCoord::new(14, 1, 2), &info, &mut fs);
        assert_eq!(fs, tile_features_sample());
    }

    #[test]
    fn bad_postprocess_output_leaves_the_layer_as_it_was() {
        for out in [
            r#"{"x": 1}"#,
            r#"[{"geometry":{"type":"circle","coordinates":[]}}]"#,
            r#"[{"geometry":{"type":"point","coordinates":[[1.5,2]]}}]"#,
            r#"[{"color":"red","geometry":{"type":"point","coordinates":[[1,2]]}}]"#,
            "not json",
        ] {
            let ret = (16u64 << 32) | out.len() as u64;
            let (p, reg) =
                plugin(&post_module(&format!("(i64.const {ret})"), out), json!({})).unwrap();
            let info = reg.get(0).clone();
            let mut fs = tile_features_sample();
            p.postprocess_layer(TileCoord::new(14, 1, 2), &info, &mut fs);
            assert_eq!(fs, tile_features_sample(), "{out}");
            assert_eq!(p.post_errors.load(Ordering::Relaxed), 1, "{out}");
        }
        // a trap leaves the layer unchanged
        let (p, reg) = plugin(&post_module("unreachable", ""), json!({})).unwrap();
        let info = reg.get(0).clone();
        let mut fs = tile_features_sample();
        p.postprocess_layer(TileCoord::new(14, 1, 2), &info, &mut fs);
        assert_eq!(fs, tile_features_sample());
    }

    /// Module that runs `body` (`(param $p i32) (param $l i32) (result i64)`) as tile
    /// postprocessing
    fn tile_module(body: &str, data: &str) -> String {
        let escaped: String = data.bytes().map(|b| format!("\\{b:02x}")).collect();
        format!(
            r#"(module
                 (memory (export "memory") 1)
                 (data (i32.const 16) "{escaped}")
                 (func (export "planetore_alloc") (param i32) (result i32) (i32.const 4096))
                 (func (export "planetore_process") (param i32 i32) (result i64) (i64.const 0))
                 (func (export "planetore_postprocess_tile") (param $p i32) (param $l i32) (result i64) {body}))"#
        )
    }

    /// Features of module layers l (0) and m (1), and of another layer `other` (2)
    fn tile_layers_sample() -> Vec<LayerData> {
        let fs = tile_features_sample();
        vec![
            LayerData {
                layer: 0,
                features: fs[..2].to_vec(),
            },
            LayerData {
                layer: 1,
                features: fs[2..].to_vec(),
            },
            LayerData {
                layer: 2,
                features: fs.clone(),
            },
        ]
    }

    fn tile_plugin(wat: &str) -> WasmPlugin {
        let (p, mut reg) = plugin(wat, json!({"layers": ["l", "m"]})).unwrap();
        reg.add(LayerInfo::new("other"));
        p
    }

    #[test]
    fn postprocess_tile_gets_the_module_layers() {
        // echoing the input changes nothing; other layers are not passed
        let echo = "(i64.or (i64.shl (i64.extend_i32_u (local.get $p)) (i64.const 32)) (i64.extend_i32_u (local.get $l)))";
        let p = tile_plugin(&tile_module(echo, ""));
        let mut layers = tile_layers_sample();
        p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(layers, tile_layers_sample());
        assert_eq!(p.post_errors.load(Ordering::Relaxed), 0);

        let fs = tile_features_sample();
        let input: J = serde_json::from_slice(&postprocess_tile_input(
            TileCoord::new(14, 1, 2),
            &[("l", &fs[..2]), ("m", &fs[2..])],
        ))
        .unwrap();
        assert_eq!(input["tile"], json!({"z": 14, "x": 1, "y": 2}));
        assert_eq!(input["extent"], json!(4096));
        assert_eq!(input["layers"][1]["name"], json!("m"));
        assert_eq!(
            input["layers"][1]["features"][0],
            json!({"id": 3, "sort_key": 1, "attrs": {},
                   "geometry": {"type": "point", "coordinates": [[1, 2], [3, 4]]}})
        );

        // not called unless the module exports it (this module only has a trapping layer
        // postprocess)
        let (q, _) = plugin(&post_module("unreachable", ""), json!({})).unwrap();
        let mut layers = tile_layers_sample();
        q.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(layers, tile_layers_sample());
    }

    #[test]
    fn postprocess_tile_output_replaces_the_named_layers() {
        // empty l (the layer disappears) and make m a single point; other is unchanged
        let out = r#"{"layers": [{"name": "l", "features": []},
                                 {"name": "m", "features": [{"id": 9, "geometry": {"type": "point", "coordinates": [[5, 6]]}}]}]}"#;
        let ret = (16u64 << 32) | out.len() as u64;
        let p = tile_plugin(&tile_module(&format!("(i64.const {ret})"), out));
        let mut layers = tile_layers_sample();
        p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].layer, 1);
        assert_eq!(layers[0].features.len(), 1);
        assert_eq!(layers[0].features[0].id, 9);
        assert_eq!(
            layers[0].features[0].geometry,
            TileGeometry::Point(vec![[5, 6]])
        );
        assert_eq!(layers[1], tile_layers_sample()[2]);

        // module layers absent from the input can be filled (an array of layers is also accepted)
        let out = r#"[{"name": "m", "features": [{"geometry": {"type": "point", "coordinates": [[1, 1]]}}]}]"#;
        let ret = (16u64 << 32) | out.len() as u64;
        let p = tile_plugin(&tile_module(&format!("(i64.const {ret})"), out));
        let mut layers = tile_layers_sample();
        layers.remove(1);
        p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(layers.len(), 3);
        assert_eq!(layers[2].layer, 1);
    }

    #[test]
    fn bad_postprocess_tile_output_leaves_the_tile_as_it_was() {
        for out in [
            r#"{"x": 1}"#,
            r#"[{"name": "other", "features": []}]"#,
            r#"[{"name": "l", "features": []}, {"name": "l", "features": []}]"#,
            r#"[{"name": "l", "features": [{"geometry": {"type": "circle", "coordinates": []}}]}]"#,
            r#"[{"name": "l", "features": {}}]"#,
            r#"[{"name": "l", "features": [], "color": "red"}]"#,
            "not json",
        ] {
            let ret = (16u64 << 32) | out.len() as u64;
            let p = tile_plugin(&tile_module(&format!("(i64.const {ret})"), out));
            let mut layers = tile_layers_sample();
            p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
            assert_eq!(layers, tile_layers_sample(), "{out}");
            assert_eq!(p.post_errors.load(Ordering::Relaxed), 1, "{out}");
        }
        let p = tile_plugin(&tile_module("unreachable", ""));
        let mut layers = tile_layers_sample();
        p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(layers, tile_layers_sample());
        // not called when the module's layers have no features
        let mut layers = vec![tile_layers_sample().remove(2)];
        p.postprocess_tile(TileCoord::new(14, 1, 2), &mut layers);
        assert_eq!(p.post_errors.load(Ordering::Relaxed), 1);
    }
}
