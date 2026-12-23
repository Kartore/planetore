//! Conditions (tag filters) and value expressions
//!
//! Conditions:
//! ```yaml
//! highway: [motorway, trunk]   # matches any of these
//! name: true                   # tag present
//! area: false                  # tag absent
//! any_of: [{bridge: "yes"}, {tunnel: "yes"}]
//! not: {access: private}
//! ```
//! All entries of a map must hold (AND); a list needs any one of them (OR).
//!
//! Values:
//! ```yaml
//! class: {tag: highway}                         # tag value
//! layer: {tag: layer, type: integer}            # convert (string / integer / number / boolean)
//! name: {coalesce: [{tag: "name:ja"}, {tag: name}]}
//! brunnel: {match: [{when: {bridge: "yes"}, value: bridge}], default: null}
//! kind: road                                    # constant
//! pop: {join: stats, on: {tag: code}, field: population, type: integer}  # table lookup
//! ele_ft: ${round(meters(ele) * 3.2808399)}     # expression (crate::calc)
//! ```
//!
//! Conditions can also be `${...}` expressions (hold if truthy). Tag names `$source_layer`,
//! `$kind`, `$source` and `$id` compare against feature properties.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow, bail};
use planetore_core::{ElementKind, Geometry, Value};
use serde_json::Value as J;

use crate::calc::{Calc, Ctx, TagKey, ValueSet, calc_source, truthy};
use crate::collect::CollectTable;

use crate::spatial::{Row, SpatialIndex};

/// One row read from a table (column names and values, geometry)
pub type RowWithGeometry = (Vec<(String, String)>, Option<Geometry>);

/// Table looked up by key (the schema's `joins`). Rows are loaded before the build with
/// [`JoinTable::set_rows`].
pub struct JoinTable {
    pub name: String,
    /// Source the table is read from
    pub source: String,
    /// Key column
    pub key: String,
    /// Also keeps geometries (`geometry: true`; used by a rule's `geometry_from`)
    pub with_geometry: bool,
    /// File within the source to read (name without extension)
    pub layer: Option<String>,
    rows: OnceLock<HashMap<String, Row>>,
    geoms: OnceLock<HashMap<String, Geometry>>,
    spatial: OnceLock<SpatialIndex>,
    /// Used by `within` / `near` in expressions (a spatial index is built when loading)
    spatial_used: std::sync::atomic::AtomicBool,
}

/// Result of [`JoinTable::set_rows`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinLoad {
    pub rows: usize,
    /// Rows with an empty key column
    pub without_key: usize,
    /// Rows with a duplicate key (the first row wins)
    pub duplicates: usize,
}

impl JoinTable {
    pub fn new(name: &str, source: &str, key: &str) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
            key: key.into(),
            with_geometry: false,
            layer: None,
            rows: OnceLock::new(),
            geoms: OnceLock::new(),
            spatial: OnceLock::new(),
            spatial_used: Default::default(),
        }
    }

    pub fn with_geometry(mut self, yes: bool) -> Self {
        self.with_geometry = yes;
        self
    }

    pub fn with_layer(mut self, layer: Option<String>) -> Self {
        self.layer = layer;
        self
    }

    /// Loads rows and geometries. For duplicate keys, attributes come from the first row and
    /// geometries of the same kind are merged.
    pub fn set_rows_with_geometry(&self, rows: Vec<RowWithGeometry>) -> Result<JoinLoad> {
        // Spatial index (in read order)
        if self.uses_spatial() {
            let spatial = SpatialIndex::new(
                rows.iter()
                    .map(|(row, g)| (row.clone().into_boxed_slice(), g.clone())),
            );
            self.spatial
                .set(spatial)
                .map_err(|_| anyhow!("join '{}' is already loaded", self.name))?;
        }
        let mut geoms: HashMap<String, Geometry> = HashMap::new();
        let mut plain = Vec::with_capacity(rows.len());
        for (row, g) in rows {
            if let (Some(g), Some(key)) = (
                g,
                row.iter()
                    .find(|(k, _)| *k == self.key)
                    .map(|(_, v)| v.clone()),
            ) {
                match geoms.entry(key) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(g);
                    }
                    std::collections::hash_map::Entry::Occupied(mut e) => match (e.get_mut(), g) {
                        (Geometry::Point(a), Geometry::Point(b)) => a.extend(b),
                        (Geometry::Line(a), Geometry::Line(b)) => a.extend(b),
                        (Geometry::Polygon(a), Geometry::Polygon(b)) => a.extend(b),
                        _ => {}
                    },
                }
            }
            plain.push(row);
        }
        let load = self.set_rows(plain)?;
        self.geoms
            .set(geoms)
            .map_err(|_| anyhow!("join '{}' is already loaded", self.name))?;
        Ok(load)
    }

    /// `within` / `near` in expressions use this table
    pub fn mark_spatial(&self) {
        self.spatial_used
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn uses_spatial(&self) -> bool {
        self.spatial_used.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Spatial index (after loading a `geometry: true` table)
    pub fn spatial(&self) -> Option<&SpatialIndex> {
        self.spatial.get()
    }

    /// Geometry for a key
    pub fn geometry(&self, key: &str) -> Option<&Geometry> {
        self.geoms.get()?.get(key)
    }

    pub fn is_loaded(&self) -> bool {
        self.rows.get().is_some()
    }

    pub fn set_rows(&self, rows: Vec<Vec<(String, String)>>) -> Result<JoinLoad> {
        let mut map = HashMap::with_capacity(rows.len());
        let mut load = JoinLoad {
            rows: rows.len(),
            without_key: 0,
            duplicates: 0,
        };
        for row in rows {
            let Some(key) = row
                .iter()
                .find(|(k, _)| *k == self.key)
                .map(|(_, v)| v.clone())
            else {
                load.without_key += 1;
                continue;
            };
            match map.entry(key) {
                std::collections::hash_map::Entry::Occupied(_) => load.duplicates += 1,
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(row.into_boxed_slice());
                }
            }
        }
        if load.without_key == load.rows && load.rows > 0 {
            bail!(
                "join '{}': no row has the key column '{}'",
                self.name,
                self.key
            );
        }
        self.rows
            .set(map)
            .map_err(|_| anyhow!("join '{}' is already loaded", self.name))?;
        Ok(load)
    }

    pub fn get(&self, key: &str, field: &str) -> Option<&str> {
        let row = self.rows.get()?.get(key)?;
        row.iter()
            .find(|(k, _)| k == field)
            .map(|(_, v)| v.as_str())
    }
}

impl std::fmt::Debug for JoinTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JoinTable({} = {}.{})", self.name, self.source, self.key)
    }
}

impl PartialEq for JoinTable {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// Tables by name (`joins` tables and `collect` tables). `joins` tables can be used as maps.
#[derive(Debug, Clone, Default)]
pub struct Joins {
    tables: BTreeMap<String, Arc<JoinTable>>,
    /// `collect` tables (looked up by `agg` / `side` in expressions)
    pub collects: BTreeMap<String, Arc<CollectTable>>,
    /// The schema's `segmenter:` (`segment` in expressions); `None` if not configured
    pub segmenter: Option<SegmenterRef>,
}

/// Inserts line break opportunities at word boundaries (`segmenter:`). Without a dictionary and
/// with `optional: true` it is empty and returns strings unchanged.
///
/// Opening the dictionary takes 1-2 seconds, so it starts on another thread when the schema is
/// loaded and is awaited on first use (overlapping with setup before reading input and the first
/// OSM pass). If opening failed, [`SegmenterRef::wait`] returns the error (callers then return
/// strings unchanged).
#[derive(Clone, Default)]
pub struct SegmenterRef(Option<Arc<LazySegmenter>>);

struct LazySegmenter {
    done: OnceLock<Result<planetore_text::Segmenter, String>>,
    pending: std::sync::Mutex<
        Option<std::thread::JoinHandle<anyhow::Result<planetore_text::Segmenter>>>,
    >,
    /// An engine left to a plugin, until one provides it ([`SegmenterRef::provide`])
    plugin: std::sync::Mutex<Option<PluginEngine>>,
    /// A dictionary to download first, until [`SegmenterRef::start`]
    download: std::sync::Mutex<Option<(DictDownload, SegmenterOpener)>>,
}

type SegmenterOpener = Box<dyn FnOnce() -> anyhow::Result<planetore_text::Segmenter> + Send>;

/// A `segmenter:` dictionary that is not there yet and can be downloaded (`download: NAME`)
#[derive(Debug, Clone)]
pub struct DictDownload {
    pub dictionary: &'static planetore_text::dictionaries::Dictionary,
    /// The schema's `dictionary:` (resolved)
    pub path: std::path::PathBuf,
    /// `optional: true`: without the dictionary, continue without segmenting
    pub optional: bool,
}

/// A `segmenter:` engine that is not built in: a Rust plugin provides its tokenizer
#[derive(Debug, Clone)]
pub struct PluginEngine {
    pub request: planetore_text::TokenizerRequest,
    pub min_chars: Option<usize>,
    pub style: planetore_text::romaji::Style,
}

impl LazySegmenter {
    fn get(&self) -> &Result<planetore_text::Segmenter, String> {
        self.done.get_or_init(|| {
            let handle = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            match handle.map(|h| h.join()) {
                Some(Ok(r)) => r.map_err(|e| format!("{e:#}")),
                Some(Err(_)) => Err("opening the dictionary panicked".into()),
                None => {
                    if let Some((d, _)) = &*self.download.lock().unwrap_or_else(|e| e.into_inner())
                    {
                        return Err(format!(
                            "dictionary {} is not there (download: {})",
                            d.path.display(),
                            d.dictionary.name
                        ));
                    }
                    match &*self.plugin.lock().unwrap_or_else(|e| e.into_inner()) {
                        Some(p) => Err(format!(
                            "no plugin provided the engine '{}'",
                            p.request.engine
                        )),
                        None => Err("opening the dictionary failed earlier".into()),
                    }
                }
            }
        })
    }
}

fn spawn_open(
    open: impl FnOnce() -> anyhow::Result<planetore_text::Segmenter> + Send + 'static,
) -> std::thread::JoinHandle<anyhow::Result<planetore_text::Segmenter>> {
    std::thread::Builder::new()
        .name("segmenter".into())
        .spawn(open)
        .expect("spawning a thread")
}

impl SegmenterRef {
    /// Without a dictionary (returns strings unchanged)
    pub fn off() -> Self {
        Self(None)
    }

    /// Already opened
    pub fn ready(s: planetore_text::Segmenter) -> Self {
        Self(Some(Arc::new(LazySegmenter {
            done: OnceLock::from(Ok(s)),
            pending: Default::default(),
            plugin: Default::default(),
            download: Default::default(),
        })))
    }

    /// Runs `open` on another thread and waits for it on first use
    pub fn spawn(
        open: impl FnOnce() -> anyhow::Result<planetore_text::Segmenter> + Send + 'static,
    ) -> Self {
        Self(Some(Arc::new(LazySegmenter {
            done: OnceLock::new(),
            pending: std::sync::Mutex::new(Some(spawn_open(open))),
            plugin: Default::default(),
            download: Default::default(),
        })))
    }

    /// Runs `open` once [`Self::start`] is called after downloading the dictionary
    pub fn after_download(
        download: DictDownload,
        open: impl FnOnce() -> anyhow::Result<planetore_text::Segmenter> + Send + 'static,
    ) -> Self {
        Self(Some(Arc::new(LazySegmenter {
            done: OnceLock::new(),
            pending: Default::default(),
            plugin: Default::default(),
            download: std::sync::Mutex::new(Some((download, Box::new(open)))),
        })))
    }

    /// The dictionary to download before opening, until [`Self::start`]
    pub fn pending_download(&self) -> Option<DictDownload> {
        let l = self.0.as_ref()?;
        let d = l.download.lock().unwrap_or_else(|e| e.into_inner());
        d.as_ref().map(|(d, _)| d.clone())
    }

    /// Starts opening the dictionary on another thread once it has been downloaded
    pub fn start(&self) {
        let Some(l) = &self.0 else {
            return;
        };
        let Some((_, open)) = l.download.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        *l.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(spawn_open(open));
    }

    /// Whether opening has not started yet (an engine left to a plugin, or a dictionary to
    /// download); waiting for it now would fail
    pub fn is_deferred(&self) -> bool {
        self.plugin_request().is_some() || self.pending_download().is_some()
    }

    /// Waits for a plugin to provide the engine ([`Self::provide`])
    pub fn for_plugin(engine: PluginEngine) -> Self {
        Self(Some(Arc::new(LazySegmenter {
            done: OnceLock::new(),
            pending: Default::default(),
            plugin: std::sync::Mutex::new(Some(engine)),
            download: Default::default(),
        })))
    }

    /// What to ask plugins for, while the engine is left to a plugin and not provided yet
    pub fn plugin_request(&self) -> Option<planetore_text::TokenizerRequest> {
        let l = self.0.as_ref()?;
        let p = l.plugin.lock().unwrap_or_else(|e| e.into_inner());
        p.as_ref().map(|p| p.request.clone())
    }

    /// Opens a plugin's tokenizer for the engine on another thread (waited for on first use)
    pub fn provide(&self, open: planetore_text::TokenizerOpener) {
        let Some(l) = &self.0 else {
            return;
        };
        let Some(p) = l.plugin.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let handle = spawn_open(move || {
            let tok = open()?;
            let mut s = planetore_text::Segmenter::with_readings(tok, &p.request.readings);
            s.style = p.style;
            if let Some(m) = p.min_chars {
                s.min_chars = m;
            }
            Ok(s)
        });
        *l.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    /// Waits for the dictionary to open; returns the error if it failed
    pub fn wait(&self) -> anyhow::Result<()> {
        match &self.0 {
            Some(l) => l
                .get()
                .as_ref()
                .map(|_| ())
                .map_err(|e| anyhow::anyhow!("{e}")),
            None => Ok(()),
        }
    }

    /// The opened segmenter (waits for it); `None` without a dictionary or if opening failed
    pub fn get(&self) -> Option<&planetore_text::Segmenter> {
        self.0.as_ref()?.get().as_ref().ok()
    }

    /// Whether there is a dictionary (does not wait for it to open)
    pub fn is_on(&self) -> bool {
        self.0.is_some()
    }

    pub fn segment<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        match self.get() {
            Some(s) => s.segment(text),
            None => std::borrow::Cow::Borrowed(text),
        }
    }

    /// Romanizes a Japanese name (`reading` is a human-supplied reading); `None` without a
    /// dictionary
    pub fn romanize(&self, name: &str, reading: Option<&str>) -> Option<String> {
        let s = self.get()?;
        s.romanize(name, reading, s.style)
    }
}

impl std::fmt::Debug for SegmenterRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Segmenter"
        } else {
            "Segmenter(off)"
        })
    }
}

impl PartialEq for SegmenterRef {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Joins {
    pub fn new() -> Self {
        Self::default()
    }
}

impl<const N: usize> From<[(String, Arc<JoinTable>); N]> for Joins {
    fn from(items: [(String, Arc<JoinTable>); N]) -> Self {
        Self {
            tables: BTreeMap::from(items),
            collects: BTreeMap::new(),
            segmenter: None,
        }
    }
}

impl std::ops::Deref for Joins {
    type Target = BTreeMap<String, Arc<JoinTable>>;
    fn deref(&self) -> &Self::Target {
        &self.tables
    }
}

impl std::ops::DerefMut for Joins {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tables
    }
}

impl<'a> IntoIterator for &'a Joins {
    type Item = (&'a String, &'a Arc<JoinTable>);
    type IntoIter = std::collections::btree_map::Iter<'a, String, Arc<JoinTable>>;
    fn into_iter(self) -> Self::IntoIter {
        self.tables.iter()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TagMatch {
    Present,
    Absent,
    In(ValueSet),
}

/// Condition usable for indexing: a tag key and candidate values (`None`: key present suffices)
pub type IndexHint<'a> = (&'a str, Option<&'a [String]>);

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    All(Vec<Filter>),
    Any(Vec<Filter>),
    Not(Box<Filter>),
    Tag(TagKey, TagMatch),
    /// `${...}` expression (holds if truthy)
    Calc(Calc),
}

/// Tag value; names starting with `$` are feature properties
fn lookup<'a>(ctx: &Ctx<'_, 'a>, key: &TagKey) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    if !key.starts_with('$') {
        return ctx.tag(key).map(Cow::Borrowed);
    }
    match &**key {
        "$source_layer" => ctx.f.source_layer.map(Cow::Borrowed),
        "$source" => Some(Cow::Borrowed(ctx.f.source)),
        "$id" => Some(Cow::Owned(ctx.f.id.to_string())),
        "$kind" => Some(Cow::Borrowed(match ctx.f.kind {
            ElementKind::Node => "node",
            ElementKind::Way => "way",
            ElementKind::Relation => "relation",
            ElementKind::Other => "",
        })),
        _ => None,
    }
}

const SPECIAL_KEYS: &[&str] = &["$source_layer", "$source", "$id", "$kind"];

fn check_key(key: &str) -> Result<()> {
    if key.starts_with('$') && !SPECIAL_KEYS.contains(&key) {
        bail!("unknown key '{key}' ({})", SPECIAL_KEYS.join(" / "));
    }
    Ok(())
}

fn scalar_string(v: &J) -> Option<String> {
    match v {
        J::String(s) => Some(s.clone()),
        J::Number(n) => Some(n.to_string()),
        J::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

impl Filter {
    pub fn parse(v: &J) -> Result<Filter> {
        Self::parse_with(v, &Joins::new())
    }

    /// `joins` are the tables available to `join(...)` in expressions
    pub fn parse_with(v: &J, joins: &Joins) -> Result<Filter> {
        match v {
            J::Object(map) => {
                let mut all = Vec::with_capacity(map.len());
                for (k, v) in map {
                    all.push(match k.as_str() {
                        "any_of" => Filter::Any(Self::parse_list(v, joins)?),
                        "all_of" => Filter::All(Self::parse_list(v, joins)?),
                        "not" => Filter::Not(Box::new(Filter::parse_with(v, joins)?)),
                        key => {
                            check_key(key)?;
                            Filter::Tag(TagKey::new(key), Self::parse_tag_match(key, v)?)
                        }
                    });
                }
                Ok(if all.len() == 1 {
                    all.pop().unwrap()
                } else {
                    Filter::All(all)
                })
            }
            J::Array(_) => Ok(Filter::Any(Self::parse_list(v, joins)?)),
            J::String(s) if calc_source(s).is_some() => Ok(Filter::Calc(Calc::parse_with(
                calc_source(s).unwrap(),
                joins,
            )?)),
            _ => bail!("a filter must be a mapping, a list or a ${{...}} expression, got {v}"),
        }
    }

    fn parse_list(v: &J, joins: &Joins) -> Result<Vec<Filter>> {
        match v {
            J::Array(items) => items.iter().map(|i| Filter::parse_with(i, joins)).collect(),
            _ => bail!("expected a list of filters, got {v}"),
        }
    }

    fn parse_tag_match(key: &str, v: &J) -> Result<TagMatch> {
        Ok(match v {
            J::Bool(true) => TagMatch::Present,
            J::Bool(false) | J::Null => TagMatch::Absent,
            J::Array(items) => TagMatch::In(ValueSet::new(
                items
                    .iter()
                    .map(|i| {
                        scalar_string(i).ok_or_else(|| anyhow!("bad value {i} for tag '{key}'"))
                    })
                    .collect::<Result<_>>()?,
            )),
            other => TagMatch::In(ValueSet::new(vec![
                scalar_string(other).ok_or_else(|| anyhow!("bad value {other} for tag '{key}'"))?,
            ])),
        })
    }

    pub fn matches(&self, ctx: &Ctx<'_, '_>) -> bool {
        match self {
            Filter::All(fs) => fs.iter().all(|x| x.matches(ctx)),
            Filter::Any(fs) => fs.iter().any(|x| x.matches(ctx)),
            Filter::Not(x) => !x.matches(ctx),
            Filter::Tag(k, m) => {
                let v = lookup(ctx, k);
                match m {
                    TagMatch::Present => v.is_some(),
                    TagMatch::Absent => v.is_none(),
                    TagMatch::In(vals) => v.is_some_and(|v| vals.has(&v)),
                }
            }
            Filter::Calc(c) => truthy(&c.eval(ctx)),
        }
    }

    /// Whether the expression uses `wikidata_name`
    pub fn uses_wikidata(&self) -> bool {
        let mut used = false;
        self.visit_calcs(&mut |c| used |= c.uses_wikidata());
        used
    }

    /// Relation definition names used by the expression
    pub fn relation_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit_calcs(&mut |c| out.extend(c.relation_names()));
        out
    }

    /// `collect` tables used by the expression
    pub fn collect_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit_calcs(&mut |c| out.extend(c.collect_names()));
        out
    }

    /// Tag names read by the condition (excluding `$` feature properties)
    pub fn tag_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit_tags(&mut out);
        out
    }

    fn visit_tags(&self, out: &mut Vec<String>) {
        match self {
            Filter::All(fs) | Filter::Any(fs) => fs.iter().for_each(|x| x.visit_tags(out)),
            Filter::Not(x) => x.visit_tags(out),
            Filter::Tag(k, _) if k.starts_with('$') => {}
            Filter::Tag(k, _) => out.push(k.to_string()),
            Filter::Calc(c) => out.extend(c.tag_names()),
        }
    }

    fn visit_calcs(&self, f: &mut dyn FnMut(&Calc)) {
        match self {
            Filter::All(fs) | Filter::Any(fs) => fs.iter().for_each(|x| x.visit_calcs(f)),
            Filter::Not(x) => x.visit_calcs(f),
            Filter::Tag(..) => {}
            Filter::Calc(c) => f(c),
        }
    }

    pub(crate) fn visit_calcs_mut(&mut self, f: &mut dyn FnMut(&mut Calc)) {
        match self {
            Filter::All(fs) | Filter::Any(fs) => fs.iter_mut().for_each(|x| x.visit_calcs_mut(f)),
            Filter::Not(x) => x.visit_calcs_mut(f),
            Filter::Tag(..) => {}
            Filter::Calc(c) => f(c),
        }
    }

    /// Condition usable for the tag index: if this condition holds, at least one of the returned
    /// hints holds (key present, or its value among those listed). `None` if none can be derived.
    pub fn index_hint(&self) -> Option<Vec<IndexHint<'_>>> {
        match self {
            Filter::Tag(k, _) if k.starts_with('$') => None,
            Filter::Tag(k, TagMatch::Present) => Some(vec![(k, None)]),
            Filter::Tag(k, TagMatch::In(v)) => Some(vec![(k, Some(v))]),
            Filter::All(fs) => fs.iter().find_map(|f| f.index_hint()),
            // Any branch may hold, so only the union over all branches, if every branch yields one
            Filter::Any(fs) => fs.iter().try_fold(Vec::new(), |mut out, f| {
                out.extend(f.index_hint()?);
                Some(out)
            }),
            _ => None,
        }
    }
}

impl Filter {
    /// Values of tag `key` this condition can hold for (`None` if it can hold for others)
    fn values_of(&self, key: &str) -> Option<Vec<&str>> {
        match self {
            Filter::Tag(k, TagMatch::In(v)) if **k == *key => {
                Some(v.iter().map(String::as_str).collect())
            }
            Filter::All(fs) => fs.iter().find_map(|f| f.values_of(key)),
            Filter::Any(fs) => fs.iter().try_fold(Vec::new(), |mut out, f| {
                out.extend(f.values_of(key)?);
                Some(out)
            }),
            _ => None,
        }
    }

    /// Tags compared with values, other than under `not`
    fn compared_tags<'a>(&'a self, out: &mut Vec<&'a TagKey>) {
        match self {
            Filter::Tag(k, TagMatch::In(_)) if !k.starts_with('$') => out.push(k),
            Filter::All(fs) | Filter::Any(fs) => fs.iter().for_each(|f| f.compared_tags(out)),
            _ => {}
        }
    }
}

/// Cases of a `match` worth trying, by the value of the tag most cases compare (long matches such
/// as road classes compare one tag in every case)
#[derive(Debug, Clone, PartialEq)]
pub struct Dispatch {
    key: TagKey,
    /// Case indices by value, ascending, including `other`
    by_value: planetore_core::fasthash::HashMap<String, Vec<u32>>,
    /// Cases that may hold for any other value or without the tag
    other: Vec<u32>,
}

impl Dispatch {
    /// `None` when too few cases compare the same tag
    fn new(cases: &[(Filter, Expr)]) -> Option<Self> {
        const MIN_CASES: usize = 4;
        let mut keys = Vec::new();
        cases.iter().for_each(|(w, _)| w.compared_tags(&mut keys));
        let covered = |k: &TagKey| {
            cases
                .iter()
                .filter(|(w, _)| w.values_of(k).is_some())
                .count()
        };
        let key = keys.into_iter().max_by_key(|k| covered(k))?.clone();
        if covered(&key) < MIN_CASES {
            return None;
        }
        let values: Vec<Option<Vec<&str>>> = cases.iter().map(|(w, _)| w.values_of(&key)).collect();
        let cases_for = |v: Option<&str>| -> Vec<u32> {
            (0u32..)
                .zip(&values)
                .filter(|(_, vs)| match (vs, v) {
                    (None, _) => true,
                    (Some(vs), Some(v)) => vs.contains(&v),
                    (Some(_), None) => false,
                })
                .map(|(i, _)| i)
                .collect()
        };
        Some(Self {
            by_value: values
                .iter()
                .flatten()
                .flatten()
                .map(|v| (v.to_string(), cases_for(Some(v))))
                .collect(),
            other: cases_for(None),
            key,
        })
    }

    fn candidates(&self, ctx: &Ctx<'_, '_>) -> &[u32] {
        ctx.tag(&self.key)
            .and_then(|v| self.by_value.get(v))
            .unwrap_or(&self.other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    String,
    Integer,
    Number,
    Boolean,
}

impl ValueType {
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "string" => ValueType::String,
            "integer" | "int" => ValueType::Integer,
            "number" | "double" => ValueType::Number,
            "boolean" | "bool" => ValueType::Boolean,
            _ => bail!("unknown type '{s}' (string / integer / number / boolean)"),
        })
    }

    /// Type written to PMTiles vector_layers
    pub fn field_type(self) -> &'static str {
        match self {
            ValueType::String => "String",
            ValueType::Integer | ValueType::Number => "Number",
            ValueType::Boolean => "Boolean",
        }
    }
}

pub fn convert(v: Value, ty: ValueType) -> Option<Value> {
    match (ty, v) {
        (ValueType::String, Value::String(s)) => Some(Value::String(s)),
        (ValueType::String, other) => Some(Value::String(match other {
            Value::Int(i) => i.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::String(_) => unreachable!(),
        })),
        (ValueType::Integer, Value::String(s)) => {
            let s = s.trim();
            s.parse::<i64>()
                .ok()
                .or_else(|| {
                    s.parse::<f64>()
                        .ok()
                        .filter(|d| d.is_finite() && d.abs() < 9e15)
                        .map(|d| d.round() as i64)
                })
                .map(Value::Int)
        }
        (ValueType::Integer, Value::Double(d)) => {
            d.is_finite().then(|| Value::Int(d.round() as i64))
        }
        (ValueType::Integer, Value::Bool(b)) => Some(Value::Int(b as i64)),
        (ValueType::Number, Value::String(s)) => {
            let s = s.trim();
            s.parse::<i64>().map(Value::Int).ok().or_else(|| {
                s.parse::<f64>()
                    .ok()
                    .filter(|d| d.is_finite())
                    .map(Value::Double)
            })
        }
        (ValueType::Number, Value::Bool(b)) => Some(Value::Int(b as i64)),
        (ValueType::Integer | ValueType::Number, v) => Some(v),
        (ValueType::Boolean, Value::String(s)) => match s.as_str() {
            "yes" | "true" | "1" => Some(Value::Bool(true)),
            "no" | "false" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        (ValueType::Boolean, Value::Int(i)) => Some(Value::Bool(i != 0)),
        (ValueType::Boolean, Value::Double(d)) => Some(Value::Bool(d != 0.0)),
        (ValueType::Boolean, Value::Bool(b)) => Some(Value::Bool(b)),
    }
}

/// String used as a table key (floats with integral values have no decimal point)
pub fn key_string(v: Value) -> String {
    match v {
        Value::String(s) => s,
        Value::Int(i) => i.to_string(),
        Value::Double(d) if d.fract() == 0.0 && d.abs() < 1e15 => (d as i64).to_string(),
        Value::Double(d) => d.to_string(),
        Value::Bool(b) => b.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Null,
    Const(Value),
    Tag(TagKey),
    Coalesce(Vec<Expr>),
    /// Cases, default, and which cases to try by a tag's value
    Match(Vec<(Filter, Expr)>, Box<Expr>, Option<Box<Dispatch>>),
    Typed(Box<Expr>, ValueType),
    /// Table lookup (table, key expression, column)
    Join(Arc<JoinTable>, Box<Expr>, String),
    /// `${...}` expression
    Calc(Calc),
}

fn const_value(v: &J) -> Result<Value> {
    Ok(match v {
        J::String(s) => Value::String(s.clone()),
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Double(n.as_f64().ok_or_else(|| anyhow!("bad number {n}"))?),
        },
        _ => bail!("expected a scalar, got {v}"),
    })
}

impl Expr {
    pub fn parse(v: &J) -> Result<Expr> {
        Self::parse_with(v, &Joins::new())
    }

    /// `joins` are the tables available to `{join: ...}`
    pub fn parse_with(v: &J, joins: &Joins) -> Result<Expr> {
        let map = match v {
            J::Null => return Ok(Expr::Null),
            J::Object(map) => map,
            J::Array(_) => bail!("a value must be a scalar or a mapping, got {v}"),
            J::String(s) if calc_source(s).is_some() => {
                return Ok(Expr::Calc(Calc::parse_with(
                    calc_source(s).unwrap(),
                    joins,
                )?));
            }
            scalar => return Ok(Expr::Const(const_value(scalar)?)),
        };
        let mut expr = None;
        let mut set = |e: Expr| -> Result<()> {
            if expr.replace(e).is_some() {
                bail!("use only one of tag / value / coalesce / match / join in {v}");
            }
            Ok(())
        };
        let mut ty = None;
        for (k, x) in map {
            match k.as_str() {
                "tag" => {
                    let t = x.as_str().ok_or_else(|| anyhow!("tag must be a string"))?;
                    check_key(t)?;
                    set(Expr::Tag(TagKey::new(t)))?
                }
                "value" => set(Expr::parse_with(x, joins)?)?,
                "coalesce" => {
                    let J::Array(items) = x else {
                        bail!("coalesce must be a list");
                    };
                    set(Expr::Coalesce(
                        items
                            .iter()
                            .map(|i| Expr::parse_with(i, joins))
                            .collect::<Result<_>>()?,
                    ))?
                }
                "match" => {
                    let J::Array(items) = x else {
                        bail!("match must be a list of {{when, value}}");
                    };
                    let mut cases = Vec::new();
                    for item in items {
                        let when = item
                            .get("when")
                            .ok_or_else(|| anyhow!("match case needs 'when': {item}"))?;
                        let value = item
                            .get("value")
                            .ok_or_else(|| anyhow!("match case needs 'value': {item}"))?;
                        if let Some(extra) = item
                            .as_object()
                            .and_then(|o| o.keys().find(|k| *k != "when" && *k != "value"))
                        {
                            bail!("unknown key '{extra}' in match case");
                        }
                        cases.push((
                            Filter::parse_with(when, joins)?,
                            Expr::parse_with(value, joins)?,
                        ));
                    }
                    let default = map
                        .get("default")
                        .map(|d| Expr::parse_with(d, joins))
                        .transpose()?
                        .unwrap_or(Expr::Null);
                    let dispatch = Dispatch::new(&cases).map(Box::new);
                    set(Expr::Match(cases, Box::new(default), dispatch))?
                }
                "join" => {
                    let name = x
                        .as_str()
                        .ok_or_else(|| anyhow!("join must be the name of a join"))?;
                    let table = joins.get(name).ok_or_else(|| {
                        anyhow!(
                            "unknown join '{name}'{} (define it under 'joins:'; joins: {})",
                            crate::did_you_mean(name, joins.keys().map(String::as_str)),
                            joins.keys().cloned().collect::<Vec<_>>().join(", ")
                        )
                    })?;
                    let on = match map.get("on") {
                        // A string is a tag name
                        Some(J::String(tag)) => Expr::Tag(TagKey::new(tag)),
                        Some(e) => Expr::parse_with(e, joins)?,
                        None => bail!("join needs 'on' (the tag or value to look up)"),
                    };
                    let field = map
                        .get("field")
                        .and_then(|f| f.as_str())
                        .ok_or_else(|| anyhow!("join needs 'field' (the column to take)"))?;
                    set(Expr::Join(table.clone(), Box::new(on), field.to_string()))?
                }
                "on" | "field" => {
                    if !map.contains_key("join") {
                        bail!("'{k}' is only for 'join'");
                    }
                }
                "default" => {
                    if !map.contains_key("match") {
                        bail!("'default' is only for 'match'");
                    }
                }
                "type" => {
                    ty = Some(ValueType::parse(
                        x.as_str().ok_or_else(|| anyhow!("type must be a string"))?,
                    )?)
                }
                other => bail!("unknown key '{other}' in value {v}"),
            }
        }
        let e = expr.ok_or_else(|| {
            anyhow!("value needs one of tag / value / coalesce / match / join: {v}")
        })?;
        Ok(match ty {
            Some(t) => Expr::Typed(Box::new(e), t),
            None => e,
        })
    }

    pub fn eval(&self, ctx: &Ctx<'_, '_>) -> Option<Value> {
        match self {
            Expr::Null => None,
            Expr::Const(v) => Some(v.clone()),
            Expr::Tag(k) => lookup(ctx, k).map(|v| Value::from(v.as_ref())),
            Expr::Coalesce(es) => es.iter().find_map(|e| e.eval(ctx)),
            Expr::Match(cases, default, dispatch) => match dispatch {
                Some(d) => d
                    .candidates(ctx)
                    .iter()
                    .map(|&i| &cases[i as usize])
                    .find(|(w, _)| w.matches(ctx)),
                None => cases.iter().find(|(w, _)| w.matches(ctx)),
            }
            .map_or(&**default, |(_, e)| e)
            .eval(ctx),
            Expr::Typed(e, t) => e.eval(ctx).and_then(|v| convert(v, *t)),
            Expr::Calc(c) => c.eval(ctx),
            Expr::Join(table, on, field) => {
                let key = key_string(on.eval(ctx)?);
                table.get(&key, field).map(Value::from)
            }
        }
    }

    pub fn eval_int(&self, ctx: &Ctx<'_, '_>) -> Option<i64> {
        match self.eval(ctx)? {
            Value::Int(i) => Some(i),
            other => match convert(other, ValueType::Integer)? {
                Value::Int(i) => Some(i),
                _ => None,
            },
        }
    }

    /// Evaluates as a number (`None` if not numeric)
    pub fn eval_f64(&self, ctx: &Ctx<'_, '_>) -> Option<f64> {
        match convert(self.eval(ctx)?, ValueType::Number)? {
            Value::Int(i) => Some(i as f64),
            Value::Double(d) => d.is_finite().then_some(d),
            _ => None,
        }
    }

    /// Constants the expression can return (`Some` if it consists only of constants)
    pub fn constants(&self) -> Option<Vec<Value>> {
        match self {
            Expr::Null => Some(vec![]),
            Expr::Const(v) => Some(vec![v.clone()]),
            Expr::Tag(_) | Expr::Join(..) => None,
            Expr::Calc(c) => c.constant().map(|v| v.into_iter().collect()),
            Expr::Coalesce(es) => {
                let mut out = Vec::new();
                for e in es {
                    out.extend(e.constants()?);
                }
                Some(out)
            }
            Expr::Match(cases, d, _) => {
                let mut out = d.constants()?;
                for (_, e) in cases {
                    out.extend(e.constants()?);
                }
                Some(out)
            }
            Expr::Typed(e, t) => Some(
                e.constants()?
                    .into_iter()
                    .filter_map(|v| convert(v, *t))
                    .collect(),
            ),
        }
    }

    /// Type written to vector_layers
    pub fn field_type(&self) -> &'static str {
        match self {
            Expr::Typed(_, t) => t.field_type(),
            Expr::Const(v) => v.type_name(),
            Expr::Match(cases, d, _) => cases
                .iter()
                .map(|(_, e)| e)
                .chain(std::iter::once(d.as_ref()))
                .find(|e| !matches!(e, Expr::Null))
                .map(|e| e.field_type())
                .unwrap_or("String"),
            Expr::Coalesce(es) => es.first().map(|e| e.field_type()).unwrap_or("String"),
            Expr::Calc(c) => c.field_type(),
            Expr::Null | Expr::Tag(_) | Expr::Join(..) => "String",
        }
    }

    /// Relation definition names used by the expression
    pub fn relation_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit(&mut |e| match e {
            Expr::Calc(c) => out.extend(c.relation_names()),
            Expr::Match(cases, _, _) => {
                for (w, _) in cases {
                    out.extend(w.relation_names());
                }
            }
            _ => {}
        });
        out.sort();
        out.dedup();
        out
    }

    /// Tag names read by the expression
    pub fn tag_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit(&mut |e| match e {
            Expr::Tag(k) => out.push(k.to_string()),
            Expr::Calc(c) => out.extend(c.tag_names()),
            Expr::Match(cases, _, _) => {
                for (w, _) in cases {
                    out.extend(w.tag_names());
                }
            }
            _ => {}
        });
        out.sort();
        out.dedup();
        out
    }

    /// Whether the expression uses `wikidata_name`
    pub fn uses_wikidata(&self) -> bool {
        let mut used = false;
        self.visit(&mut |e| match e {
            Expr::Calc(c) => used |= c.uses_wikidata(),
            Expr::Match(cases, _, _) => used |= cases.iter().any(|(w, _)| w.uses_wikidata()),
            _ => {}
        });
        used
    }

    /// `collect` tables used by the expression
    pub fn collect_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.visit(&mut |e| match e {
            Expr::Calc(c) => out.extend(c.collect_names()),
            Expr::Match(cases, _, _) => {
                for (w, _) in cases {
                    out.extend(w.collect_names());
                }
            }
            _ => {}
        });
        out.sort();
        out.dedup();
        out
    }

    fn visit(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Coalesce(es) => es.iter().for_each(|e| e.visit(f)),
            Expr::Match(cases, d, _) => {
                cases.iter().for_each(|(_, e)| e.visit(f));
                d.visit(f);
            }
            Expr::Typed(e, _) => e.visit(f),
            Expr::Join(_, on, _) => on.visit(f),
            _ => {}
        }
    }
}

impl Expr {
    /// Visits every `${...}`, including those in conditions
    pub(crate) fn visit_calcs_mut(&mut self, f: &mut dyn FnMut(&mut Calc)) {
        match self {
            Expr::Null | Expr::Const(_) | Expr::Tag(_) => {}
            Expr::Coalesce(es) => es.iter_mut().for_each(|e| e.visit_calcs_mut(f)),
            Expr::Match(cases, d, _) => {
                for (w, e) in cases {
                    w.visit_calcs_mut(f);
                    e.visit_calcs_mut(f);
                }
                d.visit_calcs_mut(f);
            }
            Expr::Typed(e, _) | Expr::Join(_, e, _) => e.visit_calcs_mut(f),
            Expr::Calc(c) => f(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmenter_that_failed_to_open() {
        let s = SegmenterRef::spawn(|| anyhow::bail!("broken dictionary"));
        assert!(s.is_on());
        let e = s.wait().unwrap_err();
        assert!(format!("{e:#}").contains("broken dictionary"), "{e:#}");
        // Still the same error after waiting; callers return the string unchanged
        assert!(s.wait().is_err());
        assert_eq!(s.segment("札幌駅"), "札幌駅");
        assert_eq!(s.romanize("札幌駅", None), None);
        assert!(s.get().is_none());
        // Using it without waiting waits for the open there
        let t = SegmenterRef::spawn(|| anyhow::bail!("x"));
        assert_eq!(t.segment("abc"), "abc");
        assert!(t.wait().is_err());
        let off = SegmenterRef::off();
        assert!(!off.is_on() && off.wait().is_ok());
    }
    use planetore_core::{ReadyGeometry, SourceFeature, geom::Geometry};

    fn with_feature(tags: &[(&str, &str)], f: impl FnOnce(&Ctx<'_, '_>)) {
        let g = ReadyGeometry(Geometry::Point(vec![[0.5, 0.5]]));
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags,
            geometry: &g,
        };
        f(&Ctx::new(&sf));
    }

    fn yaml(s: &str) -> J {
        yaml_serde::from_str(s).unwrap()
    }

    #[test]
    fn filters() {
        let f = Filter::parse(&yaml(
            "{highway: [primary, secondary], name: true, area: false}",
        ))
        .unwrap();
        with_feature(&[("highway", "primary"), ("name", "a")], |sf| {
            assert!(f.matches(sf))
        });
        with_feature(&[("highway", "primary")], |sf| assert!(!f.matches(sf)));
        with_feature(
            &[("highway", "primary"), ("name", "a"), ("area", "yes")],
            |sf| assert!(!f.matches(sf)),
        );
        assert_eq!(
            f.index_hint(),
            Some(vec![(
                "highway",
                Some(&["primary".to_string(), "secondary".to_string()][..])
            )])
        );

        let f = Filter::parse(&yaml(
            "{any_of: [{bridge: 'yes'}, {tunnel: 'yes'}], not: {layer: 1}}",
        ))
        .unwrap();
        with_feature(&[("tunnel", "yes")], |sf| assert!(f.matches(sf)));
        with_feature(&[("tunnel", "yes"), ("layer", "1")], |sf| {
            assert!(!f.matches(sf))
        });
        let yes = ["yes".to_string()];
        assert_eq!(
            f.index_hint(),
            Some(vec![("bridge", Some(&yes[..])), ("tunnel", Some(&yes[..]))])
        );
        // Not usable for the index if any branch yields nothing
        let f = Filter::parse(&yaml("{any_of: [{bridge: 'yes'}, {not: {layer: 1}}]}")).unwrap();
        assert_eq!(f.index_hint(), None);
    }

    #[test]
    fn values() {
        let e = Expr::parse(&yaml("{coalesce: [{tag: 'name:ja'}, {tag: name}]}")).unwrap();
        with_feature(&[("name", "Sapporo"), ("name:ja", "札幌")], |sf| {
            assert_eq!(e.eval(sf), Some(Value::from("札幌")))
        });
        with_feature(&[("name", "Sapporo")], |sf| {
            assert_eq!(e.eval(sf), Some(Value::from("Sapporo")))
        });

        let e = Expr::parse(&yaml("{tag: layer, type: integer}")).unwrap();
        with_feature(&[("layer", "-1")], |sf| {
            assert_eq!(e.eval(sf), Some(Value::Int(-1)))
        });
        with_feature(&[("layer", "x")], |sf| assert_eq!(e.eval(sf), None));
        assert_eq!(e.field_type(), "Number");

        let e = Expr::parse(&yaml(
            "{match: [{when: {highway: motorway}, value: 4}, {when: {highway: [trunk, primary]}, value: 7}], default: 12}",
        ))
        .unwrap();
        with_feature(&[("highway", "trunk")], |sf| {
            assert_eq!(e.eval_int(sf), Some(7))
        });
        with_feature(&[("highway", "service")], |sf| {
            assert_eq!(e.eval_int(sf), Some(12))
        });
        let mut c: Vec<i64> = e
            .constants()
            .unwrap()
            .into_iter()
            .map(|v| match v {
                Value::Int(i) => i,
                _ => panic!(),
            })
            .collect();
        c.sort();
        assert_eq!(c, vec![4, 7, 12]);

        let e = Expr::parse(&yaml("{tag: oneway, type: boolean}")).unwrap();
        with_feature(&[("oneway", "yes")], |sf| {
            assert_eq!(e.eval(sf), Some(Value::Bool(true)))
        });
        with_feature(&[("oneway", "-1")], |sf| assert_eq!(e.eval(sf), None));

        assert!(Expr::parse(&yaml("{tag: a, value: b}")).is_err());
        assert!(Expr::parse(&yaml("{tagg: a}")).is_err());
    }
}
