//! Wikidata name translations (fills `name:xx` from OSM `wikidata=Q...` tags).
//!
//! The file format matches `wikidata_names.json` written by Planetiler's `--fetch-wikidata`: one
//! JSON array per line, `["<QID number>", {"<lang>": "<name>", ...}, <fetch time in ms>]`.
//! Planetiler's files can be used as is, and files from `planetore wikidata` are readable by
//! Planetiler.
//!
//! Provenance: behaviour follows Planetiler's (Apache-2.0) `util/Wikidata.java` and
//! `util/Translations.java`.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};

use anyhow::{Context, Result, bail};

/// Language/name pairs per QID.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Translations {
    names: HashMap<u64, Vec<(String, String)>>,
    /// Fetch time in milliseconds, kept when rewriting.
    times: HashMap<u64, i64>,
}

impl Translations {
    /// Reads a file in Planetiler's format.
    pub fn load(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
        Self::read(std::io::BufReader::new(file))
            .with_context(|| format!("read {}", path.display()))
    }

    /// Reads one array per line (blank lines are skipped).
    pub fn read(reader: impl BufRead) -> Result<Self> {
        let mut out = Self::default();
        for (n, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let v: serde_json::Value =
                serde_json::from_str(&line).with_context(|| format!("line {}", n + 1))?;
            let (Some(id), Some(map)) = (v.get(0), v.get(1).and_then(|m| m.as_object())) else {
                bail!(
                    "line {}: expected [\"<id>\", {{<lang>: <name>}}, <time>]",
                    n + 1
                );
            };
            // Planetiler writes IDs as strings; numbers are accepted too.
            let id = match id {
                serde_json::Value::String(s) => s.parse::<u64>().ok(),
                serde_json::Value::Number(x) => x.as_u64(),
                _ => None,
            }
            .with_context(|| format!("line {}: bad id {id}", n + 1))?;
            let mut names: Vec<(String, String)> = map
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            names.sort();
            out.names.insert(id, names);
            if let Some(t) = v.get(2).and_then(|t| t.as_i64()) {
                out.times.insert(id, t);
            }
        }
        Ok(out)
    }

    /// Writes in QID order, in Planetiler's format.
    pub fn write(&self, mut w: impl Write) -> Result<()> {
        let mut ids: Vec<u64> = self.names.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let map: serde_json::Map<String, serde_json::Value> = self.names[&id]
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            let row = serde_json::json!([
                id.to_string(),
                map,
                self.times.get(&id).copied().unwrap_or(0)
            ]);
            serde_json::to_writer(&mut w, &row)?;
            w.write_all(b"\n")?;
        }
        Ok(())
    }

    /// Adds names for a QID (replacing existing ones).
    pub fn insert(&mut self, id: u64, mut names: Vec<(String, String)>, time_ms: i64) {
        names.sort();
        self.names.insert(id, names);
        self.times.insert(id, time_ms);
    }

    /// Fetch time in milliseconds (0 for lines without one).
    pub fn time(&self, id: u64) -> Option<i64> {
        self.names
            .contains_key(&id)
            .then(|| self.times.get(&id).copied().unwrap_or(0))
    }

    pub fn contains(&self, id: u64) -> bool {
        self.names.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Name of a QID in a language (language codes must match exactly, including case, as in
    /// Planetiler).
    pub fn get(&self, id: u64, lang: &str) -> Option<&str> {
        let names = self.names.get(&id)?;
        names
            .binary_search_by(|(k, _)| k.as_str().cmp(lang))
            .ok()
            .map(|i| names[i].1.as_str())
    }
}

/// QID number from a `wikidata` tag value (only the `Q123` form, as in Planetiler).
pub fn parse_qid(s: &str) -> Option<u64> {
    let digits = s.strip_prefix('Q')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&n| n > 0)
}

/// Translations used when building name attributes. Looked up per feature, so held as a lock-free
/// pointer. Replaced values are never freed because other threads may still read them (replacement
/// only happens when the file changes under `build --watch`).
static GLOBAL: AtomicPtr<Translations> = AtomicPtr::new(std::ptr::null_mut());
static SET: Mutex<()> = Mutex::new(());

/// Sets the translations used for name attributes. Returns false (no replacement) if unchanged.
pub fn set_global(t: Translations) -> bool {
    let _guard = SET.lock().unwrap_or_else(|e| e.into_inner());
    if global() == Some(&t) {
        return false;
    }
    GLOBAL.store(Box::into_raw(Box::new(t)), Ordering::Release);
    true
}

/// Translations set by [`set_global`].
pub fn global() -> Option<&'static Translations> {
    // SAFETY: GLOBAL only holds pointers from Box::into_raw and they are never freed.
    unsafe { GLOBAL.load(Ordering::Acquire).as_ref() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_planetiler_format() {
        let text = "[\"1490\",{\"en\":\"Tokyo\",\"ja\":\"東京都\"},1700000000000]\n\n[\"36547\",{\"en\":\"Sapporo\"}]\n";
        let t = Translations::read(text.as_bytes()).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t.get(1490, "en"), Some("Tokyo"));
        assert_eq!(t.get(1490, "ja"), Some("東京都"));
        assert_eq!(t.get(1490, "de"), None);
        assert_eq!(t.get(36547, "en"), Some("Sapporo"));
        let mut out = Vec::new();
        t.write(&mut out).unwrap();
        let back = String::from_utf8(out).unwrap();
        assert_eq!(
            back,
            "[\"1490\",{\"en\":\"Tokyo\",\"ja\":\"東京都\"},1700000000000]\n[\"36547\",{\"en\":\"Sapporo\"},0]\n"
        );
        assert!(Translations::read("[1,2]".as_bytes()).is_err());
    }

    #[test]
    fn qids_are_q_and_digits() {
        assert_eq!(parse_qid("Q1490"), Some(1490));
        assert_eq!(parse_qid("q1490"), None);
        assert_eq!(parse_qid("Q"), None);
        assert_eq!(parse_qid("Q12;Q34"), None);
        assert_eq!(parse_qid("Q0"), None);
        assert_eq!(parse_qid(" Q1"), None);
    }

    #[test]
    fn global_can_be_replaced() {
        // Use QIDs that no other test uses (the global is shared by the process).
        let make = |name: &str| {
            let mut t = Translations::default();
            t.insert(999_999_937, vec![("zz".into(), name.into())], 0);
            t
        };
        assert!(set_global(make("a")));
        assert!(
            !set_global(make("a")),
            "the same contents are not stored again"
        );
        assert_eq!(global().unwrap().get(999_999_937, "zz"), Some("a"));
        let before = global().unwrap();
        assert!(set_global(make("b")));
        assert_eq!(global().unwrap().get(999_999_937, "zz"), Some("b"));
        // Threads holding the previous value can still read it.
        assert_eq!(before.get(999_999_937, "zz"), Some("a"));
    }
}
