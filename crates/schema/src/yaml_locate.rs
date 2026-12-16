//! Maps error positions from re-serialized YAML back to the original file.
//!
//! A tree with merge keys (`<<: *anchor`) expanded or args substituted is written back to YAML and
//! re-read as a schema, so line/column in errors refer to that string, not the original file.
//! This follows the error's path (e.g. `layers[12].label_grid`) in the original file instead.
//! Aliases (`*anchor`) map to the anchor, keys brought in by a merge key map to the anchor side.
//! If the path can only be followed partway (e.g. inside a value replaced by an arg), the deepest
//! reachable position is used.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// One step of a path
#[derive(Clone, Debug, PartialEq)]
enum Seg {
    Key(String),
    Index(usize),
}

/// Splits `layers[12].label_grid` into steps, stopping at `?` (a step of unknown path)
fn parse_path(path: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    if path == "." {
        return out;
    }
    for part in path.split('.') {
        let (key, mut rest) = match part.find('[') {
            Some(i) => (&part[..i], &part[i..]),
            None => (part, ""),
        };
        if key == "?" {
            return out;
        }
        if !key.is_empty() {
            out.push(Seg::Key(key.to_string()));
        }
        while let Some(r) = rest.strip_prefix('[') {
            let Some((n, r)) = r.split_once(']') else {
                return out;
            };
            let Ok(n) = n.parse() else {
                return out;
            };
            out.push(Seg::Index(n));
            rest = r;
        }
    }
    out
}

/// Restates an error from re-serialized YAML with its position in the original `text`. Without a
/// known position (`text` is None, e.g. not from a single file) no position is attached.
pub(crate) fn relocate(e: yaml_serde::Error, text: Option<&str>) -> anyhow::Error {
    let full = e.to_string();
    let Some(loc) = e.location() else {
        return anyhow::anyhow!("{full}");
    };
    let suffix = format!(" at line {} column {}", loc.line(), loc.column());
    let body = full.strip_suffix(&suffix).unwrap_or(&full);
    // "path: message" (paths contain no spaces; top-level errors have no path)
    let (path, msg) = match body.split_once(": ") {
        Some((p, m)) if !p.contains(' ') && !p.is_empty() => (p, m),
        _ => (".", body),
    };
    let mut segs = parse_path(path);
    // Unknown keys point at the key itself
    let key = msg
        .strip_prefix("unknown field `")
        .and_then(|r| r.split_once('`'))
        .map(|(k, _)| k.to_string());
    let at_key = key.is_some();
    if let Some(k) = key {
        segs.push(Seg::Key(k));
    }
    let prefix = if path == "." {
        String::new()
    } else {
        format!("{path}: ")
    };
    match text.and_then(|text| locate(text, &segs, at_key)) {
        Some((line, col)) => anyhow::anyhow!("{prefix}{msg} at line {line} column {col}"),
        None => anyhow::anyhow!("{prefix}{msg}"),
    }
}

/// Line and column in the original `text` of the value at a path like
/// `layers[3].features[0].min_zoom` (or the deepest reachable position)
pub(crate) fn locate_path(text: &str, path: &str) -> Option<(usize, usize)> {
    locate(text, &parse_path(path), false)
}

/// Line and column at the end of `segs` (or the deepest reachable position)
fn locate(text: &str, segs: &[Seg], at_key: bool) -> Option<(usize, usize)> {
    // Steps that descend into a merge key, and which mapping in it. Only direct keys are tried first;
    // if a key is found only inside a merge key, record that and walk again.
    let mut via_merge: Vec<(usize, usize)> = Vec::new();
    for _ in 0..=segs.len() {
        let probe = Probe {
            segs,
            step: 0,
            at_key,
            via_merge: &via_merge,
        };
        let res: Result<(), yaml_serde::Error> =
            probe.deserialize(yaml_serde::Deserializer::from_str(text));
        let err = match res {
            Ok(()) => return None,
            Err(e) => e,
        };
        // The message is prefixed by the path
        let msg = err.to_string();
        if let Some((_, rest)) = msg.split_once(RETRY) {
            let mut it = rest.split(' ');
            via_merge.push((it.next()?.parse().ok()?, it.next()?.parse().ok()?));
            continue;
        }
        if !msg.contains(FOUND) {
            return None;
        }
        let loc = err.location()?;
        return Some((loc.line(), loc.column()));
    }
    None
}

const FOUND: &str = "\u{1}found";
const RETRY: &str = "\u{1}retry ";

/// Walks `segs[step..]` and raises FOUND on arrival (or when it cannot go further), so that
/// yaml_serde attaches the position of that value to the error
struct Probe<'a> {
    segs: &'a [Seg],
    step: usize,
    at_key: bool,
    via_merge: &'a [(usize, usize)],
}

impl Probe<'_> {
    fn next(&self) -> Self {
        Probe {
            segs: self.segs,
            step: self.step + 1,
            at_key: self.at_key,
            via_merge: self.via_merge,
        }
    }

    fn merge_choice(&self) -> Option<usize> {
        self.via_merge
            .iter()
            .find(|(s, _)| *s == self.step)
            .map(|(_, i)| *i)
    }
}

impl<'de> DeserializeSeed<'de> for Probe<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        // Raise inside the value on arrival too, so the error gets that value's position
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Probe<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        if let Some(&Seg::Index(n)) = self.segs.get(self.step) {
            let mut i = 0;
            while i < n {
                if seq.next_element::<IgnoredAny>()?.is_none() {
                    return Err(de::Error::custom(FOUND));
                }
                i += 1;
            }
            seq.next_element_seed(self.next())?;
        }
        Err(de::Error::custom(FOUND))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let Some(Seg::Key(want)) = self.segs.get(self.step) else {
            return Err(de::Error::custom(FOUND));
        };
        let last = self.step + 1 == self.segs.len();
        let merge = self.merge_choice();
        // When the key is not direct, which mapping of the merge key holds it
        let mut in_merge = None;
        while let Some(k) = map.next_key_seed(KeyProbe {
            want,
            raise: last && self.at_key && merge.is_none(),
        })? {
            match k {
                KeyIs::Want if merge.is_none() => {
                    map.next_value_seed(self.next())?;
                    return Err(de::Error::custom(FOUND));
                }
                KeyIs::Merge => {
                    if let Some(idx) = merge {
                        map.next_value_seed(MergeProbe {
                            probe: Probe {
                                segs: self.segs,
                                step: self.step,
                                at_key: self.at_key,
                                via_merge: &[],
                            },
                            idx,
                            via_merge: self.via_merge,
                        })?;
                        return Err(de::Error::custom(FOUND));
                    }
                    in_merge = map.next_value_seed(MergeHas { want })?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        match in_merge {
            Some(i) if merge.is_none() => {
                Err(de::Error::custom(format!("{RETRY}{} {i} ", self.step)))
            }
            _ => Err(de::Error::custom(FOUND)),
        }
    }

    // Cannot descend into scalars
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Err(E::custom(FOUND))
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_enum<A: de::EnumAccess<'de>>(self, _: A) -> Result<(), A::Error> {
        Err(de::Error::custom(FOUND))
    }
}

/// Walks again from the same step in the `idx`-th mapping of a merge key value (mapping or list)
struct MergeProbe<'a> {
    probe: Probe<'a>,
    idx: usize,
    via_merge: &'a [(usize, usize)],
}

impl<'de> DeserializeSeed<'de> for MergeProbe<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for MergeProbe<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a mapping or a list of mappings")
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
        // Inside the anchor's mapping, only carry over merge choices for later steps
        let rest: Vec<(usize, usize)> = self
            .via_merge
            .iter()
            .copied()
            .filter(|(s, _)| *s > self.probe.step)
            .collect();
        Probe {
            via_merge: &rest,
            ..self.probe
        }
        .visit_map(map)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        for _ in 0..self.idx {
            if seq.next_element::<IgnoredAny>()?.is_none() {
                return Err(de::Error::custom(FOUND));
            }
        }
        seq.next_element_seed(MergeProbe { idx: 0, ..self })?;
        Err(de::Error::custom(FOUND))
    }
}

/// Whether a merge key value has key `want` (and in which mapping; 0 for a single mapping)
struct MergeHas<'a> {
    want: &'a str,
}

impl<'de> DeserializeSeed<'de> for MergeHas<'_> {
    type Value = Option<usize>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Option<usize>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for MergeHas<'_> {
    type Value = Option<usize>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a mapping or a list of mappings")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<usize>, A::Error> {
        let mut has = false;
        while let Some(k) = map.next_key_seed(KeyProbe {
            want: self.want,
            raise: false,
        })? {
            has |= matches!(k, KeyIs::Want);
            map.next_value::<IgnoredAny>()?;
        }
        Ok(has.then_some(0))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<usize>, A::Error> {
        let mut found = None;
        let mut i = 0;
        while let Some(has) = seq.next_element_seed(MergeHas { want: self.want })? {
            // In a list, earlier mappings win
            if found.is_none() && has.is_some() {
                found = Some(i);
            }
            i += 1;
        }
        Ok(found)
    }
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Option<usize>, E> {
        Ok(None)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Option<usize>, E> {
        Ok(None)
    }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Option<usize>, E> {
        Ok(None)
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Option<usize>, E> {
        Ok(None)
    }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Option<usize>, E> {
        Ok(None)
    }
    fn visit_unit<E: de::Error>(self) -> Result<Option<usize>, E> {
        Ok(None)
    }
}

enum KeyIs {
    Want,
    Merge,
    Other,
}

/// Reads a key and reports whether it is the wanted key or a merge key. With `raise`, raises FOUND
/// at the wanted key's position.
struct KeyProbe<'a> {
    want: &'a str,
    raise: bool,
}

impl KeyProbe<'_> {
    fn check<E: de::Error>(&self, k: &str) -> Result<KeyIs, E> {
        if k == self.want {
            if self.raise {
                return Err(E::custom(FOUND));
            }
            Ok(KeyIs::Want)
        } else if k == "<<" {
            Ok(KeyIs::Merge)
        } else {
            Ok(KeyIs::Other)
        }
    }
}

impl<'de> DeserializeSeed<'de> for KeyProbe<'_> {
    type Value = KeyIs;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<KeyIs, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for KeyProbe<'_> {
    type Value = KeyIs;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a key")
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<KeyIs, E> {
        self.check(v)
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<KeyIs, E> {
        self.check(&v.to_string())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<KeyIs, E> {
        self.check(&v.to_string())
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<KeyIs, E> {
        self.check(&v.to_string())
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<KeyIs, E> {
        self.check(&v.to_string())
    }
    fn visit_unit<E: de::Error>(self) -> Result<KeyIs, E> {
        Ok(KeyIs::Other)
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<KeyIs, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(KeyIs::Other)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<KeyIs, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(KeyIs::Other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, path: &str, at_key: bool) -> Option<(usize, usize)> {
        locate(text, &parse_path(path), at_key)
    }

    #[test]
    fn paths() {
        assert_eq!(
            parse_path("layers[12].label_grid"),
            vec![
                Seg::Key("layers".into()),
                Seg::Index(12),
                Seg::Key("label_grid".into())
            ]
        );
        assert_eq!(parse_path("."), vec![]);
        assert_eq!(parse_path("a.?.b"), vec![Seg::Key("a".into())]);
        assert_eq!(
            parse_path("a[0][1]"),
            vec![Seg::Key("a".into()), Seg::Index(0), Seg::Index(1)]
        );
    }

    const TEXT: &str = "\
name: x
base: &b
  size: 3
  limit: 2
layers:
  - id: a
    grid:
      <<: *b
      limit: 5
  - id: b
    grid: {9: 2, size: 1}
";

    #[test]
    fn plain_and_sequences() {
        assert_eq!(at(TEXT, "layers[1].grid", false), Some((11, 11)));
        // Numeric key
        assert_eq!(at(TEXT, "layers[1].grid.9", false), Some((11, 15)));
        // Position of the key itself
        assert_eq!(at(TEXT, "layers[1].grid.size", true), Some((11, 18)));
        assert_eq!(at(TEXT, "layers[0].id", false), Some((6, 9)));
    }

    #[test]
    fn merge_keys() {
        // Direct keys win
        assert_eq!(at(TEXT, "layers[0].grid.limit", false), Some((9, 14)));
        // Keys from a merge key point to the anchor side
        assert_eq!(at(TEXT, "layers[0].grid.size", false), Some((3, 9)));
        assert_eq!(at(TEXT, "layers[0].grid.size", true), Some((3, 3)));
    }

    #[test]
    fn deepest_reachable() {
        // Stops before the missing step
        assert_eq!(at(TEXT, "layers[1].grid.nothing", false), Some((11, 11)));
        assert_eq!(at(TEXT, "layers[7].grid", false), Some((6, 3)));
    }

    #[test]
    fn relocates_errors_from_rewritten_text() {
        #[derive(serde::Deserialize, Debug)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct G {
            size: u32,
            limit: Option<u32>,
        }
        #[derive(serde::Deserialize, Debug)]
        #[allow(dead_code)]
        struct L {
            grid: G,
        }
        #[derive(serde::Deserialize, Debug)]
        #[allow(dead_code)]
        struct S {
            layers: Vec<L>,
        }
        let text = "\
x: &b
  size: 3
  server: 1
layers:
  - grid:
      <<: *b
";
        let mut v: yaml_serde::Value = yaml_serde::from_str(text).unwrap();
        v.apply_merge().unwrap();
        let rewritten = yaml_serde::to_string(&v).unwrap();
        let e = yaml_serde::from_str::<S>(&rewritten).unwrap_err();
        let msg = relocate(e, Some(text)).to_string();
        assert!(
            msg.starts_with("layers[0].grid: unknown field `server`"),
            "{msg}"
        );
        assert!(msg.ends_with("at line 3 column 3"), "{msg}");
    }
}
