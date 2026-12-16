//! Example planetore WASM plugin: emits OSM roads into the `roads` layer
//!
//! ```sh
//! cargo build --release --target wasm32-unknown-unknown
//! # → target/wasm32-unknown-unknown/release/planetore_wasm_example.wasm
//! ```
//!
//! See the planetore-wasm crate docs for the ABI. This module keeps one input and one output
//! buffer and reuses them on every call (a module is only ever called from a single thread).
//!
//! The layer post-processing hook (`planetore_postprocess`) keeps `name` only on the longest line
//! per name within a tile, so the same label does not repeat across the tile.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

/// The parts of the input we use. Strings borrow from the input (only escaped ones are allocated);
/// about 30% less time in the module than parsing into `serde_json::Value`.
#[derive(Deserialize)]
struct Input<'a> {
    #[serde(borrow)]
    geometry: Vec<Cow<'a, str>>,
    #[serde(borrow)]
    tags: BTreeMap<Cow<'a, str>, Cow<'a, str>>,
}

thread_local! {
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// Min zoom for minor / service roads (set with `config: {minor_min_zoom: 13}`)
    static MINOR_MIN_ZOOM: Cell<u64> = const { Cell::new(12) };
}

/// Returns the buffer the host writes the input into
#[unsafe(no_mangle)]
pub extern "C" fn planetore_alloc(len: i32) -> i32 {
    INPUT.with_borrow_mut(|b| {
        b.clear();
        b.resize(len.max(0) as usize, 0);
        b.as_mut_ptr() as i32
    })
}

fn bytes<'a>(ptr: i32, len: i32) -> &'a [u8] {
    // SAFETY: the host writes len bytes at the pointer returned by planetore_alloc before calling,
    // and does not modify them during the call
    unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }
}

/// Receives the schema's `config`
#[unsafe(no_mangle)]
pub extern "C" fn planetore_init(ptr: i32, len: i32) {
    let config: Value = serde_json::from_slice(bytes(ptr, len)).expect("the config is JSON");
    if let Some(z) = config.get("minor_min_zoom").and_then(Value::as_u64) {
        MINOR_MIN_ZOOM.set(z);
    }
}

/// Takes one feature and returns the output feature array as `(ptr << 32) | len` (0 = no output)
#[unsafe(no_mangle)]
pub extern "C" fn planetore_process(ptr: i32, len: i32) -> i64 {
    let input: Input = serde_json::from_slice(bytes(ptr, len)).expect("the input is JSON");
    let out = process(&input);
    if out.is_empty() {
        return 0;
    }
    OUTPUT.with_borrow_mut(|o| {
        *o = serde_json::to_vec(&out).expect("the output is JSON");
        ((o.as_ptr() as i64) << 32) | o.len() as i64
    })
}

fn process(input: &Input) -> Vec<Value> {
    let tag = |k: &str| input.tags.get(k).map(|v| v.as_ref());
    let can_be_line = input.geometry.iter().any(|t| t == "line");
    let Some(highway) = tag("highway") else {
        return Vec::new();
    };
    if !can_be_line || tag("area") == Some("yes") {
        return Vec::new();
    }
    let base = highway.trim_end_matches("_link");
    let (class, min_zoom) = match base {
        "motorway" => ("motorway", 4),
        "trunk" => ("trunk", 5),
        "primary" => ("primary", 7),
        "secondary" => ("secondary", 9),
        "tertiary" => ("tertiary", 11),
        "unclassified" | "residential" | "living_street" => ("minor", MINOR_MIN_ZOOM.get()),
        "service" => ("service", MINOR_MIN_ZOOM.get() + 1),
        _ => return Vec::new(),
    };
    let rank = [
        "motorway",
        "trunk",
        "primary",
        "secondary",
        "tertiary",
        "minor",
        "service",
    ]
    .iter()
    .position(|c| *c == class)
    .unwrap_or(0) as i64;
    let mut attrs = json!({"class": class});
    if base != highway {
        attrs["ramp"] = json!(1);
    }
    if let Some(name) = tag("name") {
        attrs["name"] = json!(name);
    }
    if let Some(layer) = tag("layer").and_then(|l| l.parse::<i64>().ok()) {
        attrs["layer"] = json!(layer);
    }
    vec![json!({
        "layer": "roads",
        "geometry": "line",
        "min_zoom": min_zoom,
        // Draw major roads on top
        "sort_key": 10 - rank,
        "attrs": attrs,
    })]
}

/// A feature in the layer post-processing input. Geometry and attribute values are passed through
/// unparsed (parsing into `serde_json::Value` allocates per coordinate and is several times slower).
#[derive(Deserialize, Serialize)]
struct TileFeature<'a> {
    id: u64,
    sort_key: i32,
    #[serde(borrow)]
    attrs: BTreeMap<Cow<'a, str>, &'a RawValue>,
    #[serde(borrow)]
    geometry: &'a RawValue,
}

#[derive(Deserialize)]
struct PostInput<'a> {
    #[serde(borrow)]
    features: Vec<TileFeature<'a>>,
}

/// Takes one tile's `roads` features and returns them with duplicate names removed (0 if unchanged)
#[unsafe(no_mangle)]
pub extern "C" fn planetore_postprocess(ptr: i32, len: i32) -> i64 {
    let mut input: PostInput = serde_json::from_slice(bytes(ptr, len)).expect("the input is JSON");
    if !keep_longest_names(&mut input.features) {
        return 0;
    }
    OUTPUT.with_borrow_mut(|o| {
        *o = serde_json::to_vec(&input.features).expect("the output is JSON");
        ((o.as_ptr() as i64) << 32) | o.len() as i64
    })
}

/// Keeps `name` only on the longest line with that name (the first one on ties).
/// Returns true if anything changed.
fn keep_longest_names(features: &mut [TileFeature]) -> bool {
    let names: Vec<Option<String>> = features
        .iter()
        .map(|f| {
            f.attrs
                .get("name")
                .and_then(|v| serde_json::from_str(v.get()).ok())
        })
        .collect();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for n in names.iter().flatten() {
        *count.entry(n).or_default() += 1;
    }
    // Only measure names that occur more than once
    let mut longest: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for (i, n) in names.iter().enumerate() {
        let Some(n) = n.as_deref().filter(|n| count[n] > 1) else {
            continue;
        };
        let length = line_length(features[i].geometry);
        let e = longest.entry(n).or_insert((length, i));
        if length > e.0 {
            *e = (length, i);
        }
    }
    for (i, n) in names.iter().enumerate() {
        if let Some(&(_, keep)) = n.as_deref().and_then(|n| longest.get(n))
            && keep != i
        {
            features[i].attrs.remove("name");
        }
    }
    !longest.is_empty()
}

/// Length of `{"type": "line", "coordinates": [[[x, y], ...], ...]}` in tile coordinates
fn line_length(g: &RawValue) -> f64 {
    #[derive(Deserialize)]
    struct Line {
        coordinates: Vec<Vec<[f64; 2]>>,
    }
    let Ok(line) = serde_json::from_str::<Line>(g.get()) else {
        return 0.0;
    };
    line.coordinates
        .iter()
        .flat_map(|l| l.windows(2))
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}
