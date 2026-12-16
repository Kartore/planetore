//! Helpers for tokenizers whose dictionaries use UniDic-style parts of speech (SudachiDict, UniDic,
//! or IPADIC after [`ipadic_pos`]): token and unit kinds, learning word readings from a reading
//! dictionary, and splitting numbered words. Tokenizers provided by plugins can use them too.

use std::collections::HashMap;

use crate::romanize::{Unit, UnitKind, align, is_cjk_ideograph, normalize_reading};
use crate::{Kind, Reading, Token};

/// Token kinds from parts of speech: `(end byte offset, part of speech)` per morpheme, in order.
/// Morphemes that do not advance are skipped and the last token is stretched to `text.len()`
pub fn tokens_from_pos<'a>(
    text: &str,
    morphemes: impl IntoIterator<Item = (usize, &'a [String])>,
) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    for (end, pos) in morphemes {
        if end <= out.last().map_or(0, |t| t.end) || end > text.len() {
            continue;
        }
        let p = |i: usize| pos.get(i).map(String::as_str).unwrap_or("");
        let surface = &text[out.last().map_or(0, |t| t.end)..end];
        let kind = match (p(0), p(1)) {
            ("接頭辞", _) => Kind::Prefix,
            ("接尾辞", _) => Kind::Suffix,
            ("助詞" | "助動詞", _) => Kind::Particle,
            ("名詞", "数詞") => Kind::Number,
            ("補助記号", "括弧開") => Kind::Open,
            ("補助記号", "括弧閉" | "句点" | "読点") => Kind::Close,
            ("空白", _) => Kind::Space,
            ("補助記号", _) => Kind::Symbol,
            _ if surface.chars().all(|c| c.is_numeric()) => Kind::Number,
            _ if surface.chars().all(char::is_whitespace) => Kind::Space,
            _ => Kind::Word,
        };
        out.push(Token { end, kind });
    }
    match out.last_mut() {
        Some(t) => t.end = text.len(),
        None => out.push(Token {
            end: text.len(),
            kind: Kind::Word,
        }),
    }
    out
}

/// Unit kind from a part of speech
pub fn unit_kind(pos: &[String], surface: &str) -> UnitKind {
    let p = |i: usize| pos.get(i).map(String::as_str).unwrap_or("");
    let punct = |c: char| {
        c.is_whitespace()
            || c.is_ascii_punctuation()
            || "（）［］｛｝「」『』【】〔〕・･、。，．！？＆／＋〜～".contains(c)
    };
    if !surface.is_empty() && surface.chars().all(punct) {
        return UnitKind::Break;
    }
    match (p(0), p(1)) {
        ("接頭辞", _) => UnitKind::Prefix,
        ("接尾辞", _) => UnitKind::Suffix,
        ("助詞" | "助動詞", _) => UnitKind::Particle,
        ("名詞", "数詞") => UnitKind::Number,
        ("補助記号" | "空白", _) => UnitKind::Break,
        _ => UnitKind::Word,
    }
}

/// Appends a romanization unit: a counter after a number becomes a suffix, and a suffix at the
/// start or after a break becomes a word
pub fn push_unit(out: &mut Vec<Unit>, surface: &str, reading: &str, pos: &[String]) {
    let mut kind = unit_kind(pos, surface);
    let counter = pos.get(2).is_some_and(|p| p == "助数詞可能");
    match out.last().map(|u| u.kind) {
        Some(UnitKind::Number) if kind == UnitKind::Word && counter => kind = UnitKind::Suffix,
        None | Some(UnitKind::Break) if kind == UnitKind::Suffix => kind = UnitKind::Word,
        _ => {}
    }
    out.push(Unit {
        surface: surface.to_string(),
        reading: reading.to_string(),
        kind,
    });
}

/// IPADIC parts of speech in UniDic style (prefix, suffix, number, symbol, space)
pub fn ipadic_pos(pos: Vec<String>) -> Vec<String> {
    let v = |a: &str, b: &str, c: &str| vec![a.into(), b.into(), c.into(), String::new()];
    match (
        pos[..].first().map(String::as_str),
        pos.get(1).map(String::as_str),
    ) {
        (Some("接頭詞"), _) => v("接頭辞", "", ""),
        (Some("名詞"), Some("接尾")) => {
            let counter = pos.get(2).is_some_and(|p| p == "助数詞");
            v("接尾辞", "名詞的", if counter { "助数詞可能" } else { "" })
        }
        (Some("名詞"), Some("数")) => v("名詞", "数詞", ""),
        (Some("記号"), Some("空白")) => v("空白", "", ""),
        (Some("記号"), Some(p1)) => v("補助記号", p1, ""),
        _ => pos,
    }
}

/// Learns per-word readings from name/reading pairs (majority vote). `units` analyzes a name.
/// Returns only words whose reading differs from the analyzer's, for adding to a user dictionary
pub fn learn_readings(
    units: impl Fn(&str) -> Option<Vec<Unit>>,
    readings: &[Reading],
) -> Vec<Reading> {
    // surface -> (analyzer's reading, reading -> votes)
    let mut votes: HashMap<String, (String, HashMap<String, u32>)> = HashMap::new();
    for (name, reading, count) in readings {
        let Some(units) = units(name) else {
            continue;
        };
        let Some((al, _)) = align(&units, reading) else {
            continue;
        };
        let own: Vec<String> = units
            .iter()
            .map(|u| normalize_reading(&u.reading))
            .collect();
        let al: Vec<String> = al.iter().map(|r| normalize_reading(r)).collect();
        // Numbers and symbols compare differently (digits vs. reading); never count them as differing
        let differs = |k: usize| {
            !matches!(units[k].kind, UnitKind::Number | UnitKind::Break) && al[k] != own[k]
        };
        for (k, u) in units.iter().enumerate() {
            if matches!(u.kind, UnitKind::Break | UnitKind::Number)
                || al[k].is_empty()
                || !u.surface.chars().any(is_cjk_ideograph)
            {
                continue;
            }
            // If a neighbour's reading also differs, the boundary is ambiguous: skip
            if differs(k) && (k > 0 && differs(k - 1) || k + 1 < units.len() && differs(k + 1)) {
                continue;
            }
            let e = votes
                .entry(u.surface.clone())
                .or_insert_with(|| (own[k].clone(), HashMap::new()));
            *e.1.entry(al[k].clone()).or_default() += count;
        }
    }
    let mut out: Vec<Reading> = votes
        .into_iter()
        .filter_map(|(surface, (own, v))| {
            let (best, n) = v
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))?;
            (best != own).then_some((surface, best, n))
        })
        .collect();
    out.sort();
    out
}

/// A learned reading as a dictionary reading: katakana without spaces. `None` if the surface or
/// reading is empty or cannot go in a CSV row
pub fn dictionary_reading(surface: &str, reading: &str) -> Option<String> {
    let reading: String = reading
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            'ぁ'..='ゖ' => char::from_u32(c as u32 + 0x60).unwrap_or(c),
            _ => c,
        })
        .collect();
    let bad = |s: &str| s.is_empty() || s.contains([',', '"', '\n', '\r']);
    (!bad(surface) && !bad(&reading)).then_some(reading)
}

/// Splits words with an embedded number and counter (e.g. "Minami 1-jō", "4-chōme").
/// `reading_of` gives the reading of the part before the number
pub fn split_numbered(units: Vec<Unit>, reading_of: impl Fn(&str) -> Option<String>) -> Vec<Unit> {
    const COUNTERS: [(&str, &str); 7] = [
        ("丁目", "チョウメ"),
        ("条", "ジョウ"),
        ("線", "セン"),
        ("号", "ゴウ"),
        ("番地", "バンチ"),
        ("番", "バン"),
        ("地割", "チワリ"),
    ];
    let numeral = |c: char| "〇一二三四五六七八九十百千".contains(c);
    let mut out = Vec::with_capacity(units.len());
    for u in units {
        let found = (u.kind == UnitKind::Word)
            .then(|| {
                COUNTERS.iter().find_map(|(c, cr)| {
                    let head = u.surface.strip_suffix(c)?;
                    let body = u.reading.replace(crate::romaji::BOUNDARY, "");
                    let rest = body.strip_suffix(cr)?;
                    let n = head.chars().rev().take_while(|c| numeral(*c)).count();
                    let split = head.char_indices().rev().nth(n.checked_sub(1)?)?.0;
                    Some((
                        head[..split].to_string(),
                        head[split..].to_string(),
                        rest.to_string(),
                        *c,
                        *cr,
                    ))
                })
            })
            .flatten();
        let Some((prefix, number, rest, counter, counter_r)) = found else {
            out.push(u);
            continue;
        };
        // The head's reading comes from analyzing the head alone
        let prefix_r = if prefix.is_empty() {
            Some(String::new())
        } else {
            reading_of(&prefix)
        };
        let Some(number_r) = prefix_r.as_deref().and_then(|p| rest.strip_prefix(p)) else {
            out.push(u);
            continue;
        };
        if !prefix.is_empty() {
            out.push(Unit {
                surface: prefix.clone(),
                reading: prefix_r.clone().unwrap_or_default(),
                kind: UnitKind::Word,
            });
        }
        out.push(Unit {
            surface: number,
            reading: number_r.to_string(),
            kind: UnitKind::Number,
        });
        out.push(Unit {
            surface: counter.to_string(),
            reading: counter_r.to_string(),
            kind: UnitKind::Suffix,
        });
    }
    out
}
