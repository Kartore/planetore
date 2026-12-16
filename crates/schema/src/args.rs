//! Schema arguments (`args:`). On load, `${args.NAME}` in strings is replaced with the value.
//!
//! ```yaml
//! args:
//!   area: hokkaido                                   # default only
//!   building_min_zoom: {default: 14, description: min zoom for buildings}
//!   min_height: 0
//!   osm_path: {description: OSM PBF}                 # no default: --arg is required
//! sources:
//!   osm: {type: osm, path: data/${args.area}.osm.pbf}   # inside text: embedded as a string
//! layers:
//!   - name: building
//!     features:
//!       - min_zoom: ${args.building_min_zoom}          # whole string: becomes the value (a number)
//!         include_when: ${num(height) > args.min_height} # inside an expression: a literal
//! ```
//!
//! Values can be overridden with `planetore build --arg building_min_zoom=13`. They are read as a
//! number / boolean when the default is one (without a default, as a number or true / false when
//! they parse as such). Corresponds to `args` in Planetiler's custommap.
//!
//! `defs:` holds named expressions; `defs.NAME` in expressions is replaced with `(expr)`, so a long
//! expression used many times is written once:
//!
//! ```yaml
//! defs:
//!   ne_rank: "near('ne_cities', 50000, 'scalerank', 'name', lower(name))"
//! layers:
//!   - id: place
//!     features:
//!       - min_zoom: ${if(num(defs.ne_rank) <= 5, 2, 4)}
//! ```

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value as J;

/// Arguments given on the command line (name -> value string)
pub type ArgValues = BTreeMap<String, String>;

/// Resolves argument values from the `args:` definitions and the given values
pub(crate) fn resolve(defs: Option<&J>, given: &ArgValues) -> Result<BTreeMap<String, J>> {
    let mut out = BTreeMap::new();
    let defs = match defs {
        None | Some(J::Null) => &serde_json::Map::new(),
        Some(J::Object(m)) => m,
        Some(_) => bail!("args must be a mapping of name to default (or {{default, description}})"),
    };
    for (name, def) in defs {
        if !is_name(name) {
            bail!("bad arg name '{name}' (letters, digits and _, not starting with a digit)");
        }
        let default = match def {
            J::Object(m) => {
                if let Some(k) = m
                    .keys()
                    .find(|k| !matches!(k.as_str(), "default" | "description"))
                {
                    bail!("arg '{name}': unknown key '{k}' (default, description)");
                }
                m.get("default").cloned()
            }
            J::Array(_) => bail!("arg '{name}': a default must be a string, number or boolean"),
            v => Some(v.clone()),
        };
        let v = match (given.get(name), default) {
            (Some(s), Some(d)) => coerce(s, Some(&d)).with_context(|| format!("arg '{name}'"))?,
            (Some(s), None) => coerce(s, None)?,
            (None, Some(J::Null)) | (None, None) => {
                bail!("arg '{name}' has no default: pass it with --arg {name}=VALUE")
            }
            (None, Some(d)) => d,
        };
        out.insert(name.clone(), v);
    }
    if let Some(unknown) = given.keys().find(|k| !out.contains_key(*k)) {
        let known: Vec<&str> = out.keys().map(String::as_str).collect();
        bail!(
            "unknown arg '{unknown}'{} (the schema defines: {})",
            crate::did_you_mean(unknown, known.iter().copied()),
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        );
    }
    Ok(out)
}

/// Named expressions (`defs:`). Values are `(expr)` with `defs.X` and `args.X` already replaced.
pub(crate) type Defs = BTreeMap<String, String>;

/// `defs:` expressions as written, without `${...}` (shown by `planetore check`)
pub(crate) fn written_defs(raw: Option<&J>) -> BTreeMap<String, String> {
    let Some(J::Object(m)) = raw else {
        return BTreeMap::new();
    };
    m.iter()
        .map(|(k, v)| {
            let body = match v {
                J::String(s) => {
                    let t = s.trim();
                    t.strip_prefix("${")
                        .and_then(|x| x.strip_suffix('}'))
                        .unwrap_or(t)
                        .trim()
                        .to_string()
                }
                v => v.to_string(),
            };
            (k.clone(), body)
        })
        .collect()
}

/// Names of defs used nowhere: those not reachable from the defs used by the schema (`used`)
/// through references inside defs
pub(crate) fn unused_defs(raw: Option<&J>, used: &BTreeSet<String>) -> Vec<String> {
    let Some(J::Object(m)) = raw else {
        return Vec::new();
    };
    let mut reached = BTreeSet::new();
    let mut todo: Vec<String> = used.iter().cloned().collect();
    while let Some(n) = todo.pop() {
        if !reached.insert(n.clone()) {
            continue;
        }
        if let Some(J::String(body)) = m.get(&n) {
            todo.extend(referenced_defs(body));
        }
    }
    m.keys()
        .filter(|k| !reached.contains(*k))
        .cloned()
        .collect()
}

/// Reads `defs:` and replaces references to other defs and args
pub(crate) fn resolve_defs(defs: Option<&J>, args: &BTreeMap<String, J>) -> Result<Defs> {
    let raw: BTreeMap<String, String> = match defs {
        None | Some(J::Null) => return Ok(Defs::new()),
        Some(J::Object(m)) => m
            .iter()
            .map(|(k, v)| match v {
                J::String(s) => {
                    if !is_name(k) {
                        bail!(
                            "bad def name '{k}' (letters, digits and _, not starting with a digit)"
                        );
                    }
                    let s = s.trim();
                    let body = s
                        .strip_prefix("${")
                        .and_then(|b| b.strip_suffix('}'))
                        .unwrap_or(s);
                    Ok((k.clone(), body.to_string()))
                }
                _ => bail!("def '{k}' must be an expression string"),
            })
            .collect::<Result<_>>()?,
        Some(_) => bail!("defs must be a mapping of name to an expression"),
    };
    fn expand(
        name: &str,
        raw: &BTreeMap<String, String>,
        args: &BTreeMap<String, J>,
        done: &mut Defs,
        stack: &mut Vec<String>,
    ) -> Result<String> {
        if let Some(d) = done.get(name) {
            return Ok(d.clone());
        }
        if stack.iter().any(|s| s == name) {
            bail!(
                "defs refer to each other in a loop: {} -> {name}",
                stack.join(" -> ")
            );
        }
        let body = raw.get(name).ok_or_else(|| unknown_def(name, raw))?;
        stack.push(name.to_string());
        // Expand the defs this expression uses first
        for r in referenced_defs(body) {
            expand(&r, raw, args, done, stack)?;
        }
        stack.pop();
        let (body, _) =
            replace_in_expr(body, args, done).with_context(|| format!("def '{name}'"))?;
        let out = format!("({body})");
        done.insert(name.to_string(), out.clone());
        Ok(out)
    }
    let mut done = Defs::new();
    for name in raw.keys() {
        expand(name, &raw, args, &mut done, &mut Vec::new())?;
    }
    Ok(done)
}

fn unknown_def(name: &str, defs: &BTreeMap<String, String>) -> anyhow::Error {
    anyhow!(
        "unknown def 'defs.{name}'{} (define it under defs:{})",
        crate::did_you_mean(name, defs.keys().map(String::as_str)),
        if defs.is_empty() {
            String::new()
        } else {
            format!(
                "; defined: {}",
                defs.keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    )
}

/// Names in `defs.NAME` appearing in an expression (outside quotes)
fn referenced_defs(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for_each_ident(body, |ident| {
        if let Some(n) = ident.strip_prefix("defs.") {
            out.push(n.to_string());
        }
    });
    out
}

/// Calls `f` for each identifier in an expression (outside quotes)
fn for_each_ident(body: &str, mut f: impl FnMut(&str)) {
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                i += 1;
                if chars[i - 1] == c {
                    break;
                }
            }
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$' | ':' | '.'))
            {
                i += 1;
            }
            f(&chars[start..i].iter().collect::<String>());
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// Parses a command-line string according to the type of the default
fn coerce(s: &str, default: Option<&J>) -> Result<J> {
    let number = |s: &str| -> Option<J> {
        if let Ok(i) = s.trim().parse::<i64>() {
            return Some(J::from(i));
        }
        let f: f64 = s.trim().parse().ok()?;
        serde_json::Number::from_f64(f).map(J::Number)
    };
    let boolean = |s: &str| match s.trim() {
        "true" | "yes" | "1" => Some(J::Bool(true)),
        "false" | "no" | "0" => Some(J::Bool(false)),
        _ => None,
    };
    Ok(match default {
        Some(J::Number(_)) => number(s).ok_or_else(|| anyhow!("'{s}' is not a number"))?,
        Some(J::Bool(_)) => boolean(s).ok_or_else(|| anyhow!("'{s}' is not true or false"))?,
        Some(_) => J::String(s.to_string()),
        None => number(s)
            .or_else(|| matches!(s.trim(), "true" | "false").then(|| boolean(s).unwrap()))
            .unwrap_or_else(|| J::String(s.to_string())),
    })
}

/// Result of string substitution
#[derive(Debug, PartialEq)]
pub(crate) enum Replaced {
    /// The whole string was `${args.NAME}`: the value itself
    Value(J),
    /// The substituted string
    Text(String),
}

/// Replaces `args.NAME` inside `${...}` in a string; `None` if `args.` does not appear
#[cfg(test)]
pub(crate) fn substitute(s: &str, args: &BTreeMap<String, J>) -> Result<Option<Replaced>> {
    substitute_with(s, args, &Defs::new())
}

/// Replaces `args.NAME` and `defs.NAME` inside `${...}` in a string; `None` if neither appears
pub(crate) fn substitute_with(
    s: &str,
    args: &BTreeMap<String, J>,
    defs: &Defs,
) -> Result<Option<Replaced>> {
    if !s.contains("args.") && !s.contains("defs.") {
        return Ok(None);
    }
    let regions = expr_regions(s);
    if regions.is_empty() {
        return Ok(None);
    }
    // The whole string is one expression
    if let [(start, end)] = regions[..]
        && start == 0
        && end == s.len()
    {
        let body = &s[2..s.len() - 1];
        if let Some(name) = body.trim().strip_prefix("args.")
            && is_name(name)
        {
            return Ok(Some(Replaced::Value(lookup(args, name)?.clone())));
        }
        let (body, changed) = replace_in_expr(body, args, defs)?;
        return Ok(changed.then(|| Replaced::Text(format!("${{{body}}}"))));
    }
    // Inside text: expressions that are only `${args.NAME}` become the value's text (other
    // expressions only get `defs.NAME` replaced)
    let mut out = String::new();
    let mut last = 0;
    let mut changed = false;
    for (start, end) in regions {
        let body = s[start + 2..end - 1].trim();
        if let Some(name) = body.strip_prefix("args.")
            && is_name(name)
        {
            out.push_str(&s[last..start]);
            match lookup(args, name)? {
                J::String(v) => out.push_str(v),
                v => out.push_str(&v.to_string()),
            }
            last = end;
            changed = true;
        } else if body.contains("defs.") {
            let (body, c) = replace_in_expr(body, &BTreeMap::new(), defs)?;
            if c {
                out.push_str(&s[last..start]);
                out.push_str(&format!("${{{body}}}"));
                last = end;
                changed = true;
            }
        }
    }
    out.push_str(&s[last..]);
    Ok(changed.then_some(Replaced::Text(out)))
}

fn lookup<'a>(args: &'a BTreeMap<String, J>, name: &str) -> Result<&'a J> {
    args.get(name).ok_or_else(|| {
        anyhow!(
            "unknown arg 'args.{name}' (define it under args:{})",
            if args.is_empty() {
                String::new()
            } else {
                format!(
                    "; defined: {}",
                    args.keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        )
    })
}

/// Byte ranges from `${` to the matching `}` (`}` inside quotes is not counted)
fn expr_regions(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'$' && b[i + 1] == b'{' {
            let start = i;
            let mut j = i + 2;
            let mut quote: Option<u8> = None;
            let mut depth = 0usize;
            let mut end = None;
            while j < b.len() {
                let c = b[j];
                match quote {
                    Some(q) => {
                        if c == b'\\' {
                            j += 1;
                        } else if c == q {
                            quote = None;
                        }
                    }
                    None => match c {
                        b'\'' | b'"' => quote = Some(c),
                        b'{' => depth += 1,
                        b'}' if depth == 0 => {
                            end = Some(j + 1);
                            break;
                        }
                        b'}' => depth -= 1,
                        _ => {}
                    },
                }
                j += 1;
            }
            match end {
                Some(e) => {
                    out.push((start, e));
                    i = e;
                }
                None => break,
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Replaces `args.NAME` (outside quotes) in an expression with a literal, `defs.NAME` with `(expr)`
fn replace_in_expr(body: &str, args: &BTreeMap<String, J>, defs: &Defs) -> Result<(String, bool)> {
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::new();
    let mut changed = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                i += 1;
                if chars[i - 1] == c {
                    break;
                }
            }
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            // As in the expression lexer, names may contain : and .
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$' | ':' | '.'))
            {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            if let Some(name) = ident.strip_prefix("args.") {
                out.push_str(&literal(lookup(args, name)?));
                changed = true;
            } else if let Some(name) = ident.strip_prefix("defs.") {
                out.push_str(defs.get(name).ok_or_else(|| unknown_def(name, defs))?);
                changed = true;
            } else {
                out.push_str(&ident);
            }
        } else if c.is_ascii_digit() {
            // Do not read characters inside numbers (e.g. 1.5e3) as names
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                out.push(chars[i]);
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok((out, changed))
}

/// Literal to embed in an expression
fn literal(v: &J) -> String {
    match v {
        J::String(s) => {
            let mut out = String::from("'");
            for c in s.chars() {
                if c == '\'' || c == '\\' {
                    out.push('\\');
                }
                out.push(c);
            }
            out.push('\'');
            out
        }
        J::Null => "null".to_string(),
        v => v.to_string(),
    }
}

/// Substitutes strings in a JSON tree (leaving `args` and `defs` untouched). Returns the defs used.
pub(crate) fn apply_json(
    v: &mut J,
    args: &BTreeMap<String, J>,
    defs: &Defs,
) -> Result<BTreeSet<String>> {
    fn walk(
        v: &mut J,
        args: &BTreeMap<String, J>,
        defs: &Defs,
        path: &mut Vec<String>,
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        match v {
            J::String(s) => {
                if s.contains("defs.") {
                    used.extend(referenced_defs(s));
                }
                match substitute_with(s, args, defs).with_context(|| path.join("."))? {
                    Some(Replaced::Value(x)) => *v = x,
                    Some(Replaced::Text(t)) => *s = t,
                    None => {}
                }
            }
            J::Array(a) => {
                for (i, x) in a.iter_mut().enumerate() {
                    path.push(i.to_string());
                    walk(x, args, defs, path, used)?;
                    path.pop();
                }
            }
            J::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if path.is_empty() && (k == "args" || k == "defs") {
                        continue;
                    }
                    path.push(k.clone());
                    walk(x, args, defs, path, used)?;
                    path.pop();
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut used = BTreeSet::new();
    walk(v, args, defs, &mut Vec::new(), &mut used)?;
    Ok(used)
}

/// Substitutes strings in a YAML tree (leaving `args` and `defs` untouched). Returns the defs used.
pub(crate) fn apply_yaml(
    v: &mut yaml_serde::Value,
    args: &BTreeMap<String, J>,
    defs: &Defs,
) -> Result<BTreeSet<String>> {
    use yaml_serde::Value as Y;
    fn walk(
        v: &mut Y,
        args: &BTreeMap<String, J>,
        defs: &Defs,
        path: &mut Vec<String>,
        used: &mut BTreeSet<String>,
    ) -> Result<()> {
        match v {
            Y::String(s) => {
                if s.contains("defs.") {
                    used.extend(referenced_defs(s));
                }
                match substitute_with(s, args, defs).with_context(|| path.join("."))? {
                    Some(Replaced::Value(x)) => *v = yaml_serde::to_value(&x)?,
                    Some(Replaced::Text(t)) => *s = t,
                    None => {}
                }
            }
            Y::Sequence(a) => {
                for (i, x) in a.iter_mut().enumerate() {
                    path.push(i.to_string());
                    walk(x, args, defs, path, used)?;
                    path.pop();
                }
            }
            Y::Mapping(m) => {
                for (k, x) in m.iter_mut() {
                    let key = match k {
                        Y::String(s) => s.clone(),
                        k => format!("{k:?}"),
                    };
                    if path.is_empty() && (key == "args" || key == "defs") {
                        continue;
                    }
                    path.push(key);
                    walk(x, args, defs, path, used)?;
                    path.pop();
                }
            }
            Y::Tagged(t) => walk(&mut t.value, args, defs, path, used)?,
            _ => {}
        }
        Ok(())
    }
    let mut used = BTreeSet::new();
    walk(v, args, defs, &mut Vec::new(), &mut used)?;
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args() -> BTreeMap<String, J> {
        resolve(
            Some(&json!({
                "area": "hokkaido",
                "zoom": {"default": 14, "description": "z"},
                "flag": false,
                "label": "it's",
            })),
            &ArgValues::new(),
        )
        .unwrap()
    }

    #[test]
    fn whole_string_becomes_the_value() {
        let a = args();
        assert_eq!(
            substitute("${args.zoom}", &a).unwrap(),
            Some(Replaced::Value(json!(14)))
        );
        assert_eq!(
            substitute("${ args.flag }", &a).unwrap(),
            Some(Replaced::Value(json!(false)))
        );
    }

    #[test]
    fn inside_text_and_expressions() {
        let a = args();
        assert_eq!(
            substitute("data/${args.area}.osm.pbf", &a).unwrap(),
            Some(Replaced::Text("data/hokkaido.osm.pbf".into()))
        );
        assert_eq!(
            substitute("${if(has(name), args.zoom, 9) + 0.5e1}", &a).unwrap(),
            Some(Replaced::Text("${if(has(name), 14, 9) + 0.5e1}".into()))
        );
        // Quoted text is not replaced; strings are embedded escaped
        assert_eq!(
            substitute("${concat('args.zoom', args.label)}", &a).unwrap(),
            Some(Replaced::Text(r"${concat('args.zoom', 'it\'s')}".into()))
        );
        // Expressions without args are left as is
        assert_eq!(substitute("${has(name)}", &a).unwrap(), None);
        assert_eq!(substitute("plain args.zoom", &a).unwrap(), None);
        assert!(substitute("${args.nope}", &a).is_err());
    }

    #[test]
    fn given_values_follow_the_default_type() {
        let defs = json!({"zoom": 14, "name": "x", "on": true, "req": {"description": "d"}});
        let given: ArgValues = [
            ("zoom", "13"),
            ("name", "12"),
            ("on", "false"),
            ("req", "2.5"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let a = resolve(Some(&defs), &given).unwrap();
        assert_eq!(a["zoom"], json!(13));
        assert_eq!(a["name"], json!("12"));
        assert_eq!(a["on"], json!(false));
        assert_eq!(a["req"], json!(2.5));
        // Mismatched type, unknown name, arg without default
        let bad = |k: &str, v: &str| {
            let g: ArgValues = [(k.to_string(), v.to_string())].into_iter().collect();
            resolve(Some(&defs), &g)
        };
        assert!(bad("zoom", "high").is_err());
        assert!(bad("other", "1").is_err());
        assert!(resolve(Some(&defs), &ArgValues::new()).is_err());
    }

    #[test]
    fn defs_expand_into_expressions() {
        let args: BTreeMap<String, J> = [("min".to_string(), json!(3))].into();
        let raw = json!({
            "big": "${num(population) >= args.min}",
            "rank": "coalesce(num(rank), 9)",
            "both": "defs.big and defs.rank < 5",
            "quoted": "concat('defs.rank', name)",
        });
        let defs = resolve_defs(Some(&raw), &args).unwrap();
        assert_eq!(defs["big"], "(num(population) >= 3)");
        assert_eq!(
            defs["both"],
            "((num(population) >= 3) and (coalesce(num(rank), 9)) < 5)"
        );
        // Quoted text is left alone
        assert_eq!(defs["quoted"], "(concat('defs.rank', name))");
        let sub = |s: &str| substitute_with(s, &args, &defs).unwrap();
        assert_eq!(
            sub("${defs.rank + 1}"),
            Some(Replaced::Text("${(coalesce(num(rank), 9)) + 1}".into()))
        );
        assert_eq!(
            sub("${if(defs.both, args.min, 0)}"),
            Some(Replaced::Text(
                "${if(((num(population) >= 3) and (coalesce(num(rank), 9)) < 5), 3, 0)}".into()
            ))
        );
        // Expressions inside text are replaced too
        assert_eq!(
            sub("rank ${defs.rank}"),
            Some(Replaced::Text("rank ${(coalesce(num(rank), 9))}".into()))
        );
        assert_eq!(sub("${has(name)}"), None);
        assert_eq!(sub("plain defs.rank"), None);
        // Unknown name, reference cycle, non-expression value
        let e = format!(
            "{:#}",
            substitute_with("${defs.rnak}", &args, &defs).unwrap_err()
        );
        assert!(
            e.contains("unknown def 'defs.rnak'") && e.contains("rank"),
            "{e}"
        );
        let e = format!(
            "{:#}",
            resolve_defs(Some(&json!({"a": "defs.b + 1", "b": "defs.a"})), &args).unwrap_err()
        );
        assert!(e.contains("loop"), "{e}");
        assert!(resolve_defs(Some(&json!({"a": 1})), &args).is_err());
        assert!(resolve_defs(Some(&json!({"bad-name": "1"})), &args).is_err());
        assert!(resolve_defs(Some(&json!(["a"])), &args).is_err());
        assert!(resolve_defs(None, &args).unwrap().is_empty());
    }
}
