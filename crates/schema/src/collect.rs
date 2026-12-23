//! Schema `collect`: tables that aggregate values while features are read.
//!
//! Rules evaluated after reading (`defer`) and tile post-processing expressions read values with
//! `agg('table', key)`, and the values of polygons left/right of a line with `side('table', 'left')`.
//!
//! ```yaml
//! collect:
//!   river_length:              # total length of members per river relation
//!     source: osm
//!     when: {waterway: true}
//!     each: relations          # per relation the feature belongs to (key: relation ID)
//!     relation: river
//!     value: ${$length}
//!     reduce: sum
//! ```
//!
//! - Key (`each`):
//!   - omitted: value of the `key` expression
//!   - `vertices`: vertex coordinates of lines / polygons (only keys registered by `keys_from`;
//!     point coordinates are `$coord` in expressions)
//!   - `relations`: IDs of relations of the `relation` definition the feature belongs to. rel_
//!     functions in expressions only see that relation.
//!   - `overlaps`: rows of the `join` (a `geometry: true` table) whose bbox overlaps the feature's
//!     polygon; the key is the row's key column. With `match: {column, value}`, if some row's value
//!     matches, only that row (the largest polygon per table) is used. `$overlap_area` in
//!     expressions is the overlap area (same unit as `$world_area`).
//! - Features whose `value` is null are not collected (defaults to 1).
//! - Reduction (`reduce`): max / min / sum / count / first / last (by smallest / largest feature
//!   ID) / min_by / max_by (feature with min / max `by`, ties by smaller feature ID; null `by` is
//!   skipped) / representative (among features with min `by`, the point closest to the overall
//!   centroid; null `by` is skipped) / rings (join lines into polygons for `side`; value from the
//!   smallest feature ID).
//! - All results are independent of read order (sum adds in fixed point).

use planetore_core::fasthash::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{Context, Result, bail};
use planetore_core::geom::{Geometry, Point};
use planetore_core::measure::{IndexedRings, assemble_rings, intersection_area, line_sides};
use planetore_core::{GeometryType, Value};
use serde_json::Value as J;

use crate::calc::Ctx;
use crate::expr::{Expr, Filter, JoinTable, Joins, key_string};
use crate::relations::RelationStore;

/// Equator length in meters
const WORLD_CIRCUMFERENCE_METERS: f64 = 40_075_016.685_578_49;
/// Fixed-point scale for sum (2^32), so the total does not depend on addition order
const SUM_SCALE: f64 = 4_294_967_296.0;

/// How keys are derived
pub enum Each {
    Key(Expr),
    Vertices,
    Relations(String),
    Overlaps {
        joins: Vec<Arc<JoinTable>>,
        matching: Option<(String, Expr)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reduce {
    Max,
    Min,
    Sum,
    Count,
    First,
    Last,
    MinBy,
    MaxBy,
    Representative,
    Rings,
}

impl Reduce {
    fn parse(s: &str) -> Result<Self> {
        use Reduce::*;
        Ok(match s {
            "max" => Max,
            "min" => Min,
            "sum" => Sum,
            "count" => Count,
            "first" => First,
            "last" => Last,
            "min_by" => MinBy,
            "max_by" => MaxBy,
            "representative" => Representative,
            "rings" => Rings,
            _ => bail!(
                "unknown reduce '{s}' (max / min / sum / count / first / last / min_by / max_by / representative / rings)"
            ),
        })
    }
}

/// `keys_from`: features that register the keys to collect beforehand
struct KeysFrom {
    sources: Vec<String>,
    when: Option<Filter>,
    key: Expr,
}

/// Value collected from one feature
#[derive(Clone)]
struct Contribution {
    id: u64,
    value: Value,
    by: f64,
    point: Option<Point>,
    lines: Vec<Vec<Point>>,
}

enum Acc {
    Empty,
    Num(f64),
    Count(u64),
    Sum(i128),
    Pick { id: u64, by: f64, value: Value },
    Points(Vec<Contribution>),
    Lines(Vec<Contribution>),
}

/// Final value after reading
#[derive(Debug, Clone, Default)]
pub struct Final {
    pub value: Option<Value>,
    /// reduce: rings polygons (closed rings), indexed for the point tests of `side`
    pub rings: IndexedRings,
}

pub struct CollectTable {
    pub name: String,
    pub sources: Vec<String>,
    when: Option<Filter>,
    each: Each,
    value: Option<Expr>,
    by: Option<Expr>,
    pub reduce: Reduce,
    keys_from: Option<KeysFrom>,
    state: RwLock<HashMap<String, Mutex<Acc>>>,
    /// `each: vertices`: the registered keys that are coordinates, as bits. Nearly all vertices are
    /// none of them, which this tells without writing a key per vertex
    coords: RwLock<HashSet<[u64; 2]>>,
    frozen: OnceLock<HashMap<String, Final>>,
}

impl std::fmt::Debug for CollectTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CollectTable({}, {:?})", self.name, self.reduce)
    }
}

impl PartialEq for CollectTable {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

fn string_list(v: &J) -> Result<Vec<String>> {
    match v {
        J::String(s) => Ok(vec![s.clone()]),
        J::Array(items) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_string)
                    .context("expected a list of strings")
            })
            .collect(),
        _ => bail!("expected a string or a list of strings"),
    }
}

/// Coordinate key (the same for `$coord` and `each: vertices`)
pub fn coord_key(p: Point) -> String {
    format!("{:016x}{:016x}", p[0].to_bits(), p[1].to_bits())
}

/// Bits of the coordinates [`coord_key`] wrote (`None` for other strings)
fn coord_bits(key: &str) -> Option<[u64; 2]> {
    if key.len() != 32 || !key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let half = |r| u64::from_str_radix(&key[r], 16).ok();
    Some([half(0..16)?, half(16..32)?])
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Double(d) => Some(*d),
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|d| d.is_finite()),
    }
}

fn number(d: f64) -> Option<Value> {
    if !d.is_finite() {
        None
    } else if d.fract() == 0.0 && d.abs() < 9e15 {
        Some(Value::Int(d as i64))
    } else {
        Some(Value::Double(d))
    }
}

impl CollectTable {
    /// `joins` are the tables for `each: overlaps` and the expression `join` function
    pub fn parse(name: &str, v: &J, joins: &Joins, relations: &RelationStore) -> Result<Self> {
        let J::Object(map) = v else {
            bail!("collect '{name}' must be a mapping");
        };
        let mut sources = None;
        let mut when = None;
        let mut each = None;
        let mut relation = None;
        let mut join_names = None;
        let mut matching = None;
        let mut key = None;
        let mut value = None;
        let mut by = None;
        let mut reduce = None;
        let mut keys_from = None;
        for (k, x) in map {
            match k.as_str() {
                "source" => sources = Some(string_list(x).context("source")?),
                "when" => when = Some(Filter::parse_with(x, joins).context("when")?),
                "each" => {
                    each = Some(
                        x.as_str()
                            .context("each must be vertices / relations / overlaps")?
                            .to_string(),
                    )
                }
                "relation" => {
                    relation = Some(
                        x.as_str()
                            .context("relation must be the name of a relation definition")?
                            .to_string(),
                    )
                }
                "join" => join_names = Some(string_list(x).context("join")?),
                "match" => {
                    let J::Object(m) = x else {
                        bail!("match must be {{column: ..., value: ...}}");
                    };
                    let column = m
                        .get("column")
                        .and_then(J::as_str)
                        .context("match.column must be a column name")?;
                    let value =
                        Expr::parse_with(m.get("value").context("match needs a value")?, joins)
                            .context("match.value")?;
                    if m.len() != 2 {
                        bail!("match takes only column and value");
                    }
                    matching = Some((column.to_string(), value));
                }
                "key" => key = Some(Expr::parse_with(x, joins).context("key")?),
                "value" => value = Some(Expr::parse_with(x, joins).context("value")?),
                "by" => by = Some(Expr::parse_with(x, joins).context("by")?),
                "reduce" => {
                    reduce = Some(Reduce::parse(
                        x.as_str().context("reduce must be a string")?,
                    )?)
                }
                "keys_from" => {
                    let J::Object(m) = x else {
                        bail!("keys_from must be {{source: ..., when: ..., key: ...}}");
                    };
                    let mut kf = KeysFrom {
                        sources: Vec::new(),
                        when: None,
                        key: Expr::Null,
                    };
                    for (kk, kx) in m {
                        match kk.as_str() {
                            "source" => kf.sources = string_list(kx).context("keys_from.source")?,
                            "when" => {
                                kf.when =
                                    Some(Filter::parse_with(kx, joins).context("keys_from.when")?)
                            }
                            "key" => {
                                kf.key = Expr::parse_with(kx, joins).context("keys_from.key")?
                            }
                            other => {
                                bail!("unknown key '{other}' in keys_from (source / when / key)")
                            }
                        }
                    }
                    if kf.sources.is_empty() || kf.key == Expr::Null {
                        bail!("keys_from needs source and key");
                    }
                    keys_from = Some(kf);
                }
                other => bail!(
                    "unknown key '{other}' in collect '{name}' \
                     (source / when / each / relation / join / match / key / value / by / reduce / keys_from)"
                ),
            }
        }
        let sources = sources.context("collect needs source")?;
        let reduce = reduce.context("collect needs reduce")?;
        if each.is_some() && key.is_some() {
            bail!("key cannot be set with each (the key comes from each)");
        }
        let each = match each.as_deref() {
            None => {
                if relation.is_some() || join_names.is_some() || matching.is_some() {
                    bail!("relation / join / match go with each: relations / overlaps");
                }
                Each::Key(key.context("collect needs key (or each)")?)
            }
            Some("vertices") => {
                if keys_from.is_none() {
                    bail!(
                        "each: vertices needs keys_from (only the registered keys are collected)"
                    );
                }
                Each::Vertices
            }
            Some("relations") => {
                let r = relation.context("each: relations needs relation")?;
                if relations.def_index(&r).is_none() {
                    bail!(
                        "unknown relation '{r}'{} (define it under 'relations:')",
                        crate::did_you_mean(&r, relations.names())
                    );
                }
                Each::Relations(r)
            }
            Some("overlaps") => {
                let mut tables = Vec::new();
                for j in join_names.context("each: overlaps needs join")? {
                    let t = joins.get(&j).with_context(|| {
                        format!(
                            "unknown join '{j}'{}",
                            crate::did_you_mean(&j, joins.keys().map(String::as_str))
                        )
                    })?;
                    if !t.with_geometry {
                        bail!("join '{j}' needs 'geometry: true' for each: overlaps");
                    }
                    t.mark_spatial();
                    tables.push(t.clone());
                }
                Each::Overlaps {
                    joins: tables,
                    matching,
                }
            }
            Some(other) => bail!("unknown each '{other}' (vertices / relations / overlaps)"),
        };
        if matches!(reduce, Reduce::MinBy | Reduce::MaxBy) && by.is_none() {
            bail!("reduce: min_by / max_by needs by");
        }
        Ok(Self {
            name: name.to_string(),
            sources,
            when,
            each,
            value,
            by,
            reduce,
            keys_from,
            state: RwLock::new(HashMap::default()),
            coords: RwLock::new(HashSet::default()),
            frozen: OnceLock::new(),
        })
    }

    /// Expressions (expressions used while collecting cannot use `agg` / `side`)
    pub fn exprs(&self) -> Vec<&Expr> {
        let mut out: Vec<&Expr> = [&self.value, &self.by].into_iter().flatten().collect();
        match &self.each {
            Each::Key(k) => out.push(k),
            Each::Overlaps {
                matching: Some((_, e)),
                ..
            } => out.push(e),
            _ => {}
        }
        if let Some(kf) = &self.keys_from {
            out.push(&kf.key);
        }
        out
    }

    pub fn filters(&self) -> Vec<&Filter> {
        self.when
            .iter()
            .chain(self.keys_from.iter().flat_map(|k| k.when.iter()))
            .collect()
    }

    /// Relation definition name (for `each: relations`)
    pub fn relation(&self) -> Option<&str> {
        match &self.each {
            Each::Relations(r) => Some(r),
            _ => None,
        }
    }

    /// Description of the table (shown by `planetore check`), e.g. `each: relations (river), reduce: sum`
    pub fn describe(&self) -> String {
        let each = match &self.each {
            Each::Key(_) => "key".to_string(),
            Each::Vertices => "vertices".to_string(),
            Each::Relations(r) => format!("relations ({r})"),
            Each::Overlaps { joins, .. } => format!(
                "overlaps ({})",
                joins
                    .iter()
                    .map(|j| j.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        let reduce = format!("{:?}", self.reduce);
        let mut r = String::new();
        for (i, c) in reduce.chars().enumerate() {
            if c.is_ascii_uppercase() && i > 0 {
                r.push('_');
            }
            r.push(c.to_ascii_lowercase());
        }
        format!("each: {each}, reduce: {r}")
    }

    /// Sources of `keys_from`
    pub fn keys_sources(&self) -> &[String] {
        self.keys_from.as_ref().map_or(&[], |k| &k.sources)
    }

    /// Type written to vector_layers
    pub fn field_type(&self) -> &'static str {
        match self.reduce {
            Reduce::Max | Reduce::Min | Reduce::Sum | Reduce::Count => "Number",
            _ => self.value.as_ref().map_or("Number", |e| e.field_type()),
        }
    }

    /// Registers keys if the feature is a `keys_from` feature
    pub fn register(&self, ctx: &Ctx<'_, '_>) {
        let Some(kf) = &self.keys_from else {
            return;
        };
        if !kf.sources.iter().any(|s| s == ctx.f.source)
            || !kf.when.as_ref().is_none_or(|w| w.matches(ctx))
        {
            return;
        }
        let Some(key) = kf.key.eval(ctx) else {
            return;
        };
        let key = key_string(key);
        if self.state.read().unwrap().contains_key(&key) {
            return;
        }
        if matches!(self.each, Each::Vertices)
            && let Some(c) = coord_bits(&key)
        {
            self.coords.write().unwrap().insert(c);
        }
        self.state
            .write()
            .unwrap()
            .entry(key)
            .or_insert_with(|| Mutex::new(Acc::Empty));
    }

    /// Collects values from a feature
    pub fn contribute(&self, ctx: &Ctx<'_, '_>) {
        if !self.sources.iter().any(|s| s == ctx.f.source)
            || !self.when.as_ref().is_none_or(|w| w.matches(ctx))
        {
            return;
        }
        match &self.each {
            Each::Key(k) => {
                if let Some(key) = k.eval(ctx) {
                    self.add(key_string(key), ctx);
                }
            }
            Each::Vertices => {
                if self.coords.read().unwrap().is_empty() {
                    return;
                }
                let g = if ctx.f.can_be(GeometryType::Line) {
                    ctx.geometry(GeometryType::Line)
                } else if ctx.f.can_be(GeometryType::Polygon) {
                    ctx.geometry(GeometryType::Polygon)
                } else {
                    None
                };
                let coords = self.coords.read().unwrap();
                let registered = |p: &&Point| coords.contains(&p.map(f64::to_bits));
                let points: Vec<Point> = match g {
                    Some(Geometry::Line(ls)) => {
                        ls.iter().flatten().filter(registered).copied().collect()
                    }
                    Some(Geometry::Polygon(ps)) => ps
                        .iter()
                        .flatten()
                        .flatten()
                        .filter(registered)
                        .copied()
                        .collect(),
                    _ => return,
                };
                drop(coords);
                if points.is_empty() {
                    return;
                }
                let Some(c) = self.contribution(ctx) else {
                    return;
                };
                let state = self.state.read().unwrap();
                for p in points {
                    if let Some(acc) = state.get(&coord_key(p)) {
                        acc.lock().unwrap().update(self.reduce, c.clone());
                    }
                }
            }
            Each::Relations(def_name) => {
                let Some(store) = ctx.relations() else {
                    return;
                };
                let Some(def) = store.def_index(def_name) else {
                    return;
                };
                for m in ctx.memberships().iter().filter(|m| m.def == def) {
                    let Some(id) = store.relation_id(*m) else {
                        continue;
                    };
                    let sub = Ctx::new(ctx.f)
                        .with_relations(Some(store))
                        .with_memberships(vec![*m]);
                    self.add(id.to_string(), &sub);
                }
            }
            Each::Overlaps { joins, matching } => {
                if !ctx.f.can_be(GeometryType::Polygon) {
                    return;
                }
                let Some(g) = ctx.geometry(GeometryType::Polygon) else {
                    return;
                };
                let Some(bbox) = g.bbox() else {
                    return;
                };
                let mut cands: Vec<(&JoinTable, u32)> = Vec::new();
                if let Some((column, e)) = matching
                    && let Some(v) = e.eval(ctx).map(key_string).filter(|v| !v.is_empty())
                {
                    for j in joins {
                        let Some(ix) = j.spatial() else {
                            continue;
                        };
                        // Largest polygon per table (earlier row on ties)
                        let mut best: Option<(u32, f64)> = None;
                        for r in ix.rows_where(column, &v) {
                            let a = ix
                                .row_geometry(r)
                                .map_or(0.0, planetore_core::measure::area);
                            if best.is_none_or(|(_, b)| a > b) {
                                best = Some((r, a));
                            }
                        }
                        if let Some((r, _)) = best {
                            cands.push((j, r));
                        }
                    }
                }
                if cands.is_empty() {
                    for j in joins {
                        if let Some(ix) = j.spatial() {
                            cands.extend(ix.overlapping(bbox).into_iter().map(|r| (&**j, r)));
                        }
                    }
                }
                for (j, r) in cands {
                    let ix = j.spatial().unwrap();
                    let Some(key) = crate::spatial::field(ix.row(r), &j.key) else {
                        continue;
                    };
                    let a = ix
                        .row_geometry(r)
                        .map_or(0.0, |rg| intersection_area(rg, g));
                    let sub = Ctx::new(ctx.f)
                        .with_relations(ctx.relations())
                        .with_overlap_area(
                            a * WORLD_CIRCUMFERENCE_METERS * WORLD_CIRCUMFERENCE_METERS,
                        );
                    self.add(key.to_string(), &sub);
                }
            }
        }
    }

    fn contribution(&self, ctx: &Ctx<'_, '_>) -> Option<Contribution> {
        let value = match &self.value {
            Some(e) => e.eval(ctx)?,
            None => Value::Int(1),
        };
        let by = match &self.by {
            Some(e) => e.eval(ctx).as_ref().and_then(num),
            None => Some(0.0),
        };
        let by = match self.reduce {
            Reduce::MinBy | Reduce::MaxBy | Reduce::Representative => by?,
            _ => by.unwrap_or(0.0),
        };
        let point = match self.reduce {
            Reduce::Representative => Some(ctx.point()?),
            _ => None,
        };
        let lines = match self.reduce {
            Reduce::Rings => match ctx.geometry(GeometryType::Line)? {
                Geometry::Line(ls) => ls.clone(),
                _ => return None,
            },
            _ => Vec::new(),
        };
        Some(Contribution {
            id: ctx.f.feature_id(),
            value,
            by,
            point,
            lines,
        })
    }

    fn add(&self, key: String, ctx: &Ctx<'_, '_>) {
        let Some(c) = self.contribution(ctx) else {
            return;
        };
        {
            let state = self.state.read().unwrap();
            if let Some(acc) = state.get(&key) {
                acc.lock().unwrap().update(self.reduce, c);
                return;
            }
            if self.keys_from.is_some() {
                return;
            }
        }
        let mut state = self.state.write().unwrap();
        state
            .entry(key)
            .or_insert_with(|| Mutex::new(Acc::Empty))
            .get_mut()
            .unwrap()
            .update(self.reduce, c);
    }

    /// Finishes collecting and fixes the values (no-op after the first call)
    pub fn freeze(&self) {
        self.frozen.get_or_init(|| {
            let state = std::mem::take(&mut *self.state.write().unwrap());
            state
                .into_iter()
                .map(|(k, acc)| (k, acc.into_inner().unwrap().finish(self.reduce)))
                .collect()
        });
    }

    /// Final value (None before `freeze`)
    pub fn get(&self, key: &str) -> Option<&Final> {
        self.frozen.get()?.get(key)
    }

    /// Number of collected keys (after `freeze`)
    pub fn len(&self) -> usize {
        self.frozen.get().map_or(0, HashMap::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Value of the polygon on the left (`left`) or right of a line feature. Candidates are polygons in
    /// this table for relations of `relation` the feature belongs to. `offset` is the distance from
    /// the line (meters, no latitude correction).
    pub fn side(&self, ctx: &Ctx<'_, '_>, left: bool, offset: f64) -> Option<Value> {
        let Each::Relations(def_name) = &self.each else {
            return None;
        };
        let store = ctx.relations()?;
        let def = store.def_index(def_name)?;
        let frozen = self.frozen.get()?;
        let line = match ctx.geometry(GeometryType::Line)? {
            Geometry::Line(ls) => ls.first()?,
            _ => return None,
        };
        let mut regions: Vec<(i64, &IndexedRings)> = Vec::new();
        for m in ctx.memberships().iter().filter(|m| m.def == def) {
            let Some(id) = store.relation_id(*m) else {
                continue;
            };
            if regions.iter().any(|r| r.0 == id) {
                continue;
            }
            if let Some(f) = frozen.get(&id.to_string())
                && !f.rings.is_empty()
            {
                regions.push((id, &f.rings));
            }
        }
        let (l, r) = line_sides(&regions, line, offset / WORLD_CIRCUMFERENCE_METERS);
        let pick = if left { l } else { r }?;
        frozen.get(&pick.to_string())?.value.clone()
    }
}

impl Acc {
    fn update(&mut self, reduce: Reduce, c: Contribution) {
        use Reduce::*;
        match reduce {
            Max | Min => {
                let Some(v) = num(&c.value) else {
                    return;
                };
                *self = match self {
                    Acc::Num(x) if reduce == Max => Acc::Num(x.max(v)),
                    Acc::Num(x) => Acc::Num(x.min(v)),
                    _ => Acc::Num(v),
                };
            }
            Sum => {
                let Some(v) = num(&c.value) else {
                    return;
                };
                let add = (v * SUM_SCALE).round() as i128;
                *self = match self {
                    Acc::Sum(x) => Acc::Sum(*x + add),
                    _ => Acc::Sum(add),
                };
            }
            Count => {
                *self = match self {
                    Acc::Count(n) => Acc::Count(*n + 1),
                    _ => Acc::Count(1),
                };
            }
            First | Last | MinBy | MaxBy => {
                let better = match self {
                    Acc::Pick { id, by, .. } => match reduce {
                        First => c.id < *id,
                        Last => c.id > *id,
                        MinBy => c.by < *by || (c.by == *by && c.id < *id),
                        _ => c.by > *by || (c.by == *by && c.id < *id),
                    },
                    _ => true,
                };
                if better {
                    *self = Acc::Pick {
                        id: c.id,
                        by: c.by,
                        value: c.value,
                    };
                }
            }
            Representative => match self {
                Acc::Points(v) => v.push(c),
                _ => *self = Acc::Points(vec![c]),
            },
            Rings => match self {
                Acc::Lines(v) => v.push(c),
                _ => *self = Acc::Lines(vec![c]),
            },
        }
    }

    fn finish(self, reduce: Reduce) -> Final {
        let value = |v: Option<Value>| Final {
            value: v,
            rings: IndexedRings::default(),
        };
        match self {
            Acc::Empty => value((reduce == Reduce::Count).then_some(Value::Int(0))),
            Acc::Num(x) => value(number(x)),
            Acc::Count(n) => value(Some(Value::Int(n as i64))),
            Acc::Sum(x) => value(number(x as f64 / SUM_SCALE)),
            Acc::Pick { value: v, .. } => value(Some(v)),
            Acc::Points(mut v) => {
                // Among those with min `by`, the one closest to the overall centroid (smaller feature ID on ties)
                v.sort_by_key(|c| c.id);
                let n = v.len() as f64;
                let cx = v.iter().filter_map(|c| c.point).map(|p| p[0]).sum::<f64>() / n;
                let cy = v.iter().filter_map(|c| c.point).map(|p| p[1]).sum::<f64>() / n;
                let best = v.iter().map(|c| c.by).fold(f64::INFINITY, f64::min);
                let mut pick: Option<(&Contribution, f64)> = None;
                for c in v.iter().filter(|c| c.by == best) {
                    let Some(p) = c.point else {
                        continue;
                    };
                    let d = ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt();
                    if pick.is_none_or(|(_, md)| d < md) {
                        pick = Some((c, d));
                    }
                }
                value(pick.map(|(c, _)| c.value.clone()))
            }
            Acc::Lines(mut v) => {
                v.sort_by_key(|c| c.id);
                let first = v.first().map(|c| c.value.clone());
                let lines: Vec<Vec<Point>> = v.into_iter().flat_map(|c| c.lines).collect();
                Final {
                    value: first,
                    rings: IndexedRings::new(assemble_rings(lines)),
                }
            }
        }
    }
}
