//! Extracts (name, reading) pairs such as `name:ja-Hira` from an OSM PBF (`planetore readings`).
//!
//! Passed to the schema's `segmenter: {readings: [...]}`, the pairs let romanization (`romanize`) and
//! line-break candidates (`segment`) learn human-assigned readings per word instead of Sudachi's.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use osmpbf::{Element, ElementReader};

/// Default name tags, in lookup order.
pub const NAME_TAGS: &[&str] = &["name:ja", "name"];
/// Default reading tags, in lookup order.
pub const READING_TAGS: &[&str] = &["name:ja-Hira", "name:ja-Kana", "name:ja_kana"];

fn is_kana_reading(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ' | '・' | '･')
                || c.is_whitespace()
                || c.is_ascii_digit()
                || ('０'..='９').contains(&c)
        })
}

fn has_kanji(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '々'))
}

/// Count of each (name, reading) pair.
pub type Counts = HashMap<(String, String), u32>;

/// Counts pairs of a name containing kanji and its kana reading over PBF nodes, ways and relations.
pub fn extract(path: &Path, name_tags: &[String], reading_tags: &[String]) -> Result<Counts> {
    let reader =
        ElementReader::from_path(path).with_context(|| format!("opening {}", path.display()))?;
    let pick = |tags: &mut dyn Iterator<Item = (&str, &str)>| -> Option<(String, String)> {
        let tags: Vec<(&str, &str)> = tags.collect();
        let get = |k: &str| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        let name = name_tags
            .iter()
            .find_map(|k| get(k))
            .filter(|n| has_kanji(n))?;
        let reading = reading_tags
            .iter()
            .find_map(|k| get(k))
            .filter(|r| is_kana_reading(r))?;
        Some((name.trim().to_string(), reading.trim().to_string()))
    };
    let counts = reader
        .par_map_reduce(
            |e| {
                let pair = match &e {
                    Element::Node(n) => pick(&mut n.tags()),
                    Element::DenseNode(n) => pick(&mut n.tags()),
                    Element::Way(w) => pick(&mut w.tags()),
                    Element::Relation(r) => pick(&mut r.tags()),
                };
                let mut m = Counts::new();
                if let Some(p) = pair {
                    m.insert(p, 1);
                }
                m
            },
            Counts::new,
            |mut a, b| {
                if a.len() < b.len() {
                    return merge(b, a);
                }
                for (k, v) in b {
                    *a.entry(k).or_default() += v;
                }
                a
            },
        )
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(counts)
}

fn merge(mut a: Counts, b: Counts) -> Counts {
    for (k, v) in b {
        *a.entry(k).or_default() += v;
    }
    a
}

/// Writes `name<TAB>reading<TAB>count` lines, sorted by name.
pub fn write_tsv(counts: &Counts, out: &mut dyn Write) -> Result<()> {
    let mut rows: Vec<_> = counts.iter().collect();
    rows.sort();
    writeln!(out, "# name\treading\tcount")?;
    for ((name, reading), n) in rows {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        writeln!(out, "{}\t{}\t{n}", clean(name), clean(reading))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_kana_readings() {
        assert!(is_kana_reading("おおどおり こうえん"));
        assert!(is_kana_reading("キタ19ジョウ"));
        assert!(!is_kana_reading("Ōdōri"));
        assert!(!is_kana_reading("大通"));
        assert!(has_kanji("大通公園"));
        assert!(!has_kanji("さっぽろ"));
        let mut c = Counts::new();
        c.insert(("大通公園".into(), "おおどおりこうえん".into()), 2);
        let mut out = Vec::new();
        write_tsv(&c, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "# name\treading\tcount\n大通公園\tおおどおりこうえん\t2\n"
        );
    }

    #[test]
    fn extracts_pairs_from_a_pbf() {
        let pbf = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sapporo.osm.pbf"
        ));
        let tags = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let c = extract(pbf, &tags(NAME_TAGS), &tags(READING_TAGS)).unwrap();
        assert_eq!(c.len(), 111);
        assert_eq!(
            c.get(&(
                "ザ・札幌タワーズ イーストタワー".into(),
                "ざ・さっぽろたわーず いーすとたわー".into()
            )),
            Some(&1)
        );
        for ((name, reading), n) in &c {
            assert!(
                has_kanji(name) && is_kana_reading(reading) && *n > 0,
                "{name} {reading}"
            );
        }
        // Counts are feature counts (repeated pairs are summed).
        assert!(c.values().sum::<u32>() >= c.len() as u32);
        // No reading tag, no pair.
        assert!(
            extract(pbf, &tags(NAME_TAGS), &tags(&["name:ja-x"]))
                .unwrap()
                .is_empty()
        );
        assert!(extract(Path::new("/nonexistent.osm.pbf"), &[], &[]).is_err());
    }
}
