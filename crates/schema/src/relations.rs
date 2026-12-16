//! Schema `relations`: makes values of OSM relations available to their member features.
//!
//! ```yaml
//! relations:
//!   admin:
//!     when: {type: boundary, boundary: administrative}
//!     members: [way]            # all member types if omitted
//!     roles: [outer, inner, ""] # all roles if omitted
//!     sort_by: level            # ascending, ties by ID; ID order if omitted.
//!                               # [a, b] compares by b when a is equal
//!     values:
//!       level: {tag: admin_level, type: integer}
//!       disputed: ${bool(disputed) or has(claimed_by)}
//!       name: {tag: name}
//! ```
//!
//! Pass 1 evaluates `values` for relations matching `when`; member features read them from
//! expressions such as `rel_min('admin', 'level')` (the rel_ functions in [`crate::calc`]).
//! The value name `$id` is the relation ID.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use planetore_core::{ElementKind, GeometrySource, RelationInfo, SourceFeature, Value};
use serde_json::Value as J;

use crate::calc::Ctx;
use crate::expr::{Expr, Filter, Joins};

/// Compares sort values: numerically if both are numbers (or numeric strings), otherwise as
/// strings. Missing values sort last.
fn sort_value_cmp(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Int(x) => Some(*x as f64),
            Value::Double(x) => Some(*x),
            Value::String(s) => s.trim().parse().ok(),
            Value::Bool(b) => Some(*b as i64 as f64),
        }
    }
    fn text(v: &Value) -> std::borrow::Cow<'_, str> {
        match v {
            Value::String(s) => std::borrow::Cow::Borrowed(s.as_str()),
            Value::Int(x) => x.to_string().into(),
            Value::Double(x) => x.to_string().into(),
            Value::Bool(b) => b.to_string().into(),
        }
    }
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => match (num(a), num(b)) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            _ => text(a).cmp(&text(b)),
        },
    }
}

/// Packs name tags into one string (keys and values separated by NUL, tag order preserved)
fn encode_name_tags(tags: &[(&str, &str)]) -> Value {
    let mut s = String::new();
    for (k, v) in tags {
        if (*k == "name" || *k == "int_name" || k.starts_with("name:")) && !v.is_empty() {
            s.push_str(k);
            s.push('\0');
            s.push_str(v);
            s.push('\0');
        }
    }
    Value::String(s)
}

fn decode_name_tags(s: &str) -> Vec<(String, String)> {
    let mut it = s.split('\0');
    let mut out = Vec::new();
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        out.push((k.to_string(), v.to_string()));
    }
    out
}

/// A relation a feature belongs to
#[derive(Debug, Clone, Copy)]
pub struct Membership {
    /// Index of the definition
    pub def: u16,
    /// Index of the relation within the definition, after sorting
    pub record: u32,
}

#[derive(Debug)]
pub struct RelationDef {
    pub name: String,
    when: Option<Filter>,
    members: Option<Vec<ElementKind>>,
    roles: Option<Vec<String>>,
    values: Vec<(String, Expr)>,
    /// Values to sort by (compared in order)
    sort_by: Vec<usize>,
    /// Keep name tags (name, int_name, name:xx) for `names: {from_relation: ...}`
    name_tags: bool,
}

impl RelationDef {
    pub fn parse(name: &str, v: &J, joins: &Joins) -> Result<Self> {
        let J::Object(map) = v else {
            bail!("relation '{name}' must be a mapping");
        };
        let mut def = RelationDef {
            name: name.to_string(),
            when: None,
            members: None,
            roles: None,
            values: Vec::new(),
            sort_by: Vec::new(),
            name_tags: false,
        };
        let mut sort_by: Vec<String> = Vec::new();
        for (k, x) in map {
            match k.as_str() {
                "when" => def.when = Some(Filter::parse_with(x, joins).context("when")?),
                "members" => {
                    let list = string_list(x).context("members")?;
                    def.members = Some(
                        list.iter()
                            .map(|s| {
                                Ok(match s.as_str() {
                                    "node" => ElementKind::Node,
                                    "way" => ElementKind::Way,
                                    "relation" => ElementKind::Relation,
                                    _ => bail!("unknown member kind '{s}' (node / way / relation)"),
                                })
                            })
                            .collect::<Result<_>>()?,
                    );
                }
                "roles" => def.roles = Some(string_list(x).context("roles")?),
                "name_tags" => {
                    def.name_tags = x.as_bool().context("name_tags must be true or false")?
                }
                "values" => {
                    let J::Object(vals) = x else {
                        bail!("values must be a mapping of name → value");
                    };
                    for (vk, vx) in vals {
                        def.values.push((
                            vk.clone(),
                            Expr::parse_with(vx, joins).with_context(|| format!("value '{vk}'"))?,
                        ));
                    }
                }
                "sort_by" => {
                    sort_by = match x {
                        J::String(s) => vec![s.clone()],
                        _ => string_list(x)
                            .context("sort_by must be the name of a value or a list of names")?,
                    }
                }
                other => bail!(
                    "unknown key '{other}' in relation '{name}' (when / members / roles / values / sort_by / name_tags)"
                ),
            }
        }
        for s in sort_by {
            def.sort_by.push(
                def.values
                    .iter()
                    .position(|(k, _)| *k == s)
                    .with_context(|| format!("sort_by '{s}' is not one of the values"))?,
            );
        }
        for (_, e) in &def.values {
            if !e.relation_names().is_empty() {
                bail!("relation values cannot use the rel_ functions");
            }
        }
        Ok(def)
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

/// Input without geometry (used when evaluating relation values)
struct NoGeometry;
impl GeometrySource for NoGeometry {}

/// Values of one relation (in the order of the definition's `values`)
type Values = Box<[Option<Value>]>;

#[derive(Default)]
struct Builder {
    /// Per definition: (relation ID, values)
    records: Vec<Vec<(i64, Values)>>,
    /// (kind, member ID) -> (definition, index within the definition)
    members: planetore_core::fasthash::HashMap<(u8, i64), Vec<(u16, u32)>>,
}

struct Frozen {
    records: Vec<Vec<Values>>,
    members: planetore_core::fasthash::HashMap<(u8, i64), Box<[Membership]>>,
}

/// Relations collected in pass 1
pub struct RelationStore {
    defs: Vec<RelationDef>,
    builder: Mutex<Option<Builder>>,
    frozen: OnceLock<Frozen>,
}

impl std::fmt::Debug for RelationStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RelationStore({})",
            self.defs
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

impl RelationStore {
    pub fn new(defs: Vec<RelationDef>) -> Self {
        let n = defs.len();
        Self {
            defs,
            builder: Mutex::new(Some(Builder {
                records: vec![Vec::new(); n],
                members: Default::default(),
            })),
            frozen: OnceLock::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.defs.iter().map(|d| d.name.as_str())
    }

    pub fn def_index(&self, name: &str) -> Option<u16> {
        self.defs
            .iter()
            .position(|d| d.name == name)
            .map(|i| i as u16)
    }

    /// Index of a value. `$id` is the relation ID (stored last in the values).
    pub fn value_index(&self, def: u16, name: &str) -> Option<usize> {
        let d = &self.defs[def as usize];
        let values = &d.values;
        if name == "$id" {
            return Some(values.len() + d.name_tags as usize);
        }
        values.iter().position(|(k, _)| k == name)
    }

    /// Relation ID
    pub fn relation_id(&self, m: Membership) -> Option<i64> {
        let r = self.record(m.def, m.record);
        match r.last()? {
            Some(Value::Int(id)) => Some(*id),
            _ => None,
        }
    }

    /// Name tags (when the definition has `name_tags: true`)
    pub fn name_tags(&self, m: Membership) -> Option<Vec<(String, String)>> {
        if !self.defs.get(m.def as usize)?.name_tags {
            return None;
        }
        let r = self.record(m.def, m.record);
        match r.get(r.len().checked_sub(2)?)? {
            Some(Value::String(s)) => Some(decode_name_tags(s)),
            _ => Some(Vec::new()),
        }
    }

    /// Whether the definition has `name_tags: true`
    pub fn has_name_tags(&self, def: u16) -> bool {
        self.defs.get(def as usize).is_some_and(|d| d.name_tags)
    }

    /// Value names (definition name -> value names)
    pub fn value_names(&self) -> BTreeMap<&str, Vec<&str>> {
        self.defs
            .iter()
            .map(|d| {
                (
                    d.name.as_str(),
                    d.values.iter().map(|(k, _)| k.as_str()).collect(),
                )
            })
            .collect()
    }

    /// Pass 1: records one relation (called from multiple threads)
    pub fn add(&self, rel: &RelationInfo<'_>) {
        let sf = SourceFeature {
            text_tags: &[],
            source: rel.source,
            source_layer: None,
            kind: ElementKind::Relation,
            id: rel.id,
            tags: rel.tags,
            geometry: &NoGeometry,
        };
        let ctx = Ctx::new(&sf);
        for (di, def) in self.defs.iter().enumerate() {
            if !def.when.as_ref().is_none_or(|w| w.matches(&ctx)) {
                continue;
            }
            let members: Vec<(u8, i64)> = rel
                .members
                .iter()
                .filter(|m| def.members.as_ref().is_none_or(|k| k.contains(&m.kind)))
                .filter(|m| {
                    def.roles
                        .as_ref()
                        .is_none_or(|r| r.iter().any(|x| x == m.role))
                })
                .map(|m| (m.kind as u8, m.id))
                .collect();
            if members.is_empty() {
                continue;
            }
            let values: Values = def
                .values
                .iter()
                .map(|(_, e)| e.eval(&ctx))
                .chain(def.name_tags.then(|| Some(encode_name_tags(rel.tags))))
                .chain(std::iter::once(Some(Value::Int(rel.id))))
                .collect();
            let mut guard = self.builder.lock().unwrap();
            let Some(b) = guard.as_mut() else {
                // Already in pass 2 (should not happen)
                return;
            };
            let idx = b.records[di].len() as u32;
            b.records[di].push((rel.id, values));
            for key in members {
                let v = b.members.entry(key).or_default();
                if !v.contains(&(di as u16, idx)) {
                    v.push((di as u16, idx));
                }
            }
        }
    }

    fn frozen(&self) -> &Frozen {
        self.frozen.get_or_init(|| {
            let b = self.builder.lock().unwrap().take().unwrap_or_default();
            // Sort each definition by (sort_by, ID) and renumber, so the result does not depend on read order
            let mut remap: Vec<Vec<u32>> = Vec::with_capacity(b.records.len());
            let mut records = Vec::with_capacity(b.records.len());
            for (di, recs) in b.records.into_iter().enumerate() {
                let sort_by: &[usize] = self.defs.get(di).map_or(&[], |d| &d.sort_by);
                let mut order: Vec<usize> = (0..recs.len()).collect();
                order.sort_by(|&a, &b| {
                    sort_by
                        .iter()
                        .map(|&s| sort_value_cmp(recs[a].1[s].as_ref(), recs[b].1[s].as_ref()))
                        .find(|o| o.is_ne())
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(recs[a].0.cmp(&recs[b].0))
                });
                let mut back = vec![0u32; recs.len()];
                for (new, &old) in order.iter().enumerate() {
                    back[old] = new as u32;
                }
                let mut recs: Vec<Option<Values>> =
                    recs.into_iter().map(|(_, v)| Some(v)).collect();
                records.push(order.iter().map(|&i| recs[i].take().unwrap()).collect());
                remap.push(back);
            }
            let members = b
                .members
                .into_iter()
                .map(|(k, v)| {
                    let mut m: Vec<Membership> = v
                        .into_iter()
                        .map(|(d, r)| Membership {
                            def: d,
                            record: remap[d as usize][r as usize],
                        })
                        .collect();
                    m.sort_by_key(|m| (m.def, m.record));
                    (k, m.into_boxed_slice())
                })
                .collect();
            Frozen { records, members }
        })
    }

    /// Relations the feature belongs to (by definition, then sort order)
    pub fn memberships(&self, kind: ElementKind, id: i64) -> Vec<Membership> {
        self.frozen()
            .members
            .get(&(kind as u8, id))
            .map(|m| m.to_vec())
            .unwrap_or_default()
    }

    pub fn record(&self, def: u16, record: u32) -> &[Option<Value>] {
        &self.frozen().records[def as usize][record as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calc::Calc;
    use planetore_core::{ReadyGeometry, RelationMember, geom::Geometry};

    fn yaml(s: &str) -> J {
        yaml_serde::from_str(s).unwrap()
    }

    #[test]
    fn values_for_members() {
        let def = RelationDef::parse(
            "admin",
            &yaml(
                "{when: {type: boundary, boundary: administrative}, members: way, sort_by: level,
                  values: {level: {tag: admin_level, type: integer}, name: {tag: name}, disputed: '${bool(disputed)}'}}",
            ),
            &Joins::new(),
        )
        .unwrap();
        let store = RelationStore::new(vec![def]);
        let m = |kind, id| RelationMember {
            kind,
            id,
            role: "outer",
        };
        let rel = |id, tags: &[(&str, &str)], members: &[RelationMember<'_>]| {
            store.add(&RelationInfo {
                source: "osm",
                id,
                tags,
                members,
            })
        };
        let base = [("type", "boundary"), ("boundary", "administrative")];
        rel(
            30,
            &[base[0], base[1], ("admin_level", "4"), ("name", "B")],
            &[m(ElementKind::Way, 1), m(ElementKind::Way, 2)],
        );
        rel(
            20,
            &[
                base[0],
                base[1],
                ("admin_level", "8"),
                ("name", "A"),
                ("disputed", "yes"),
            ],
            &[m(ElementKind::Way, 1), m(ElementKind::Node, 1)],
        );
        rel(10, &[("type", "route")], &[m(ElementKind::Way, 1)]);

        let g = ReadyGeometry(Geometry::Line(vec![vec![[0.0, 0.0], [1.0, 1.0]]]));
        let ev = |src: &str, kind, id| {
            let sf = SourceFeature {
                text_tags: &[],
                source: "osm",
                source_layer: None,
                kind,
                id,
                tags: &[],
                geometry: &g,
            };
            Calc::parse(src)
                .unwrap()
                .eval(&Ctx::new(&sf).with_relations(Some(&store)))
        };
        let w = ElementKind::Way;
        assert_eq!(ev("rel_count('admin')", w, 1), Some(Value::Int(2)));
        assert_eq!(ev("rel_min('admin', 'level')", w, 1), Some(Value::Int(4)));
        assert_eq!(ev("rel_max('admin', 'level')", w, 1), Some(Value::Int(8)));
        // sort_by: level, so B with admin_level 4 comes first
        assert_eq!(
            ev("rel_first('admin', 'name')", w, 1),
            Some(Value::from("B"))
        );
        assert_eq!(
            ev("rel_first('admin', 'name', 'disputed')", w, 1),
            Some(Value::from("A"))
        );
        assert_eq!(
            ev("rel_any('admin', 'disputed')", w, 1),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ev("rel_any('admin', 'disputed')", w, 2),
            Some(Value::Bool(false))
        );
        assert_eq!(
            ev("rel_list('admin', 'name', ',')", w, 1),
            Some(Value::from("B,A"))
        );
        assert_eq!(
            ev("rel_get('admin', 'name', 1)", w, 1),
            Some(Value::from("A"))
        );
        assert_eq!(ev("rel_count('admin')", w, 3), Some(Value::Int(0)));
        assert_eq!(ev("rel_min('admin', 'level')", w, 3), None);
        // members: way, so nodes are not included
        assert_eq!(
            ev("rel_count('admin')", ElementKind::Node, 1),
            Some(Value::Int(0))
        );
        assert_eq!(ev("rel_min('nope', 'level')", w, 1), None);
        assert_eq!(ev("rel_first('admin', '$id')", w, 1), Some(Value::Int(30)));
        assert_eq!(
            ev("rel_list('admin', '$id', ',')", w, 1),
            Some(Value::from("30,20"))
        );
    }

    #[test]
    fn sort_by_several_values() {
        let def = RelationDef::parse(
            "route",
            &yaml("{when: {type: route}, sort_by: [rank, ref], values: {rank: {tag: rank}, ref: {tag: ref}}}"),
            &Joins::new(),
        )
        .unwrap();
        let store = RelationStore::new(vec![def]);
        let members = [RelationMember {
            kind: ElementKind::Way,
            id: 1,
            role: "",
        }];
        let tags: [&[(&str, &str)]; 6] = [
            &[("type", "route"), ("rank", "2"), ("ref", "1")],
            &[("type", "route"), ("rank", "1"), ("ref", "E35")],
            &[("type", "route"), ("rank", "1"), ("ref", "497")],
            &[("type", "route"), ("rank", "1"), ("ref", "10")],
            &[("type", "route"), ("rank", "1")],
            &[("type", "route"), ("ref", "0")],
        ];
        for (i, t) in tags.iter().enumerate() {
            store.add(&RelationInfo {
                source: "osm",
                id: 10 - i as i64,
                tags: t,
                members: &members,
            });
        }
        let g = ReadyGeometry(Geometry::Line(vec![vec![[0.0, 0.0], [1.0, 1.0]]]));
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags: &[],
            geometry: &g,
        };
        let got = Calc::parse("rel_list('route', '$id', ',')")
            .unwrap()
            .eval(&Ctx::new(&sf).with_relations(Some(&store)));
        // Within rank 1, numbers compare numerically (10 < 497) and against strings as strings
        // ("497" < "E35"). Missing values sort last.
        assert_eq!(got, Some(Value::from("7,8,9,6,10,5")));
    }

    #[test]
    fn bad_definitions() {
        let j = Joins::new();
        assert!(RelationDef::parse("a", &yaml("{members: [area]}"), &j).is_err());
        assert!(RelationDef::parse("a", &yaml("{sort_by: x, values: {y: 1}}"), &j).is_err());
        assert!(RelationDef::parse("a", &yaml("{whenn: {}}"), &j).is_err());
    }
}
