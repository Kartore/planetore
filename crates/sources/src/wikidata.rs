//! Collects Wikidata QIDs from an OSM PBF for fetching name translations (`planetore wikidata`).

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use osmpbf::{Element, ElementReader};
use planetore_core::wikidata::parse_qid;

/// Collects QIDs of features (nodes, ways, relations) that have both `name` and `wikidata=Q…`.
/// Unnamed features never use translations, so they are skipped (as in Planetiler's
/// `--fetch-wikidata`).
pub fn qids(path: &Path) -> Result<HashSet<u64>> {
    let reader =
        ElementReader::from_path(path).with_context(|| format!("opening {}", path.display()))?;
    let pick = |tags: &mut dyn Iterator<Item = (&str, &str)>| -> Option<u64> {
        let mut name = false;
        let mut qid = None;
        for (k, v) in tags {
            match k {
                "name" => name = !v.is_empty(),
                "wikidata" => qid = parse_qid(v),
                _ => {}
            }
        }
        qid.filter(|_| name)
    };
    reader
        .par_map_reduce(
            |e| {
                let q = match &e {
                    Element::Node(n) => pick(&mut n.tags()),
                    Element::DenseNode(n) => pick(&mut n.tags()),
                    Element::Way(w) => pick(&mut w.tags()),
                    Element::Relation(r) => pick(&mut r.tags()),
                };
                q.into_iter().collect::<HashSet<u64>>()
            },
            HashSet::new,
            |a, b| {
                let (mut big, small) = if a.len() >= b.len() { (a, b) } else { (b, a) };
                big.extend(small);
                big
            },
        )
        .with_context(|| format!("reading {}", path.display()))
}
