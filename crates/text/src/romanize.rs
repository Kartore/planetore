//! Romanizes Japanese names: split into words, convert readings to Hepburn, capitalize words.
//!
//! A human-given reading (e.g. OSM `name:ja-Hira`) is preferred over the analyzer's reading; it is
//! distributed over the analyzer's word units ([`align`]).
//!
//! Joining rules:
//! - words are separated by spaces and capitalized (Sapporo Eki, Ōdōri Kōen)
//! - one-character words after a proper noun (city, ward, town, village, county, river, lake, ...)
//!   and counters after a number are joined with `-` in lowercase (Sapporo-shi, Kita 17-jō Nishi
//!   7-chōme)
//! - kanji prefixes are joined with `-` (Shin-Chitose); kana prefixes (o, go) are glued directly
//! - particles are lowercase (Mori no Ie); the particles ha, he, wo are written wa, e, o
//! - digits and Latin letters are kept; kanji numerals become Arabic digits (Chūō 1-chōme)

use crate::romaji::{BOUNDARY, Style, kana_to_romaji, to_hiragana};

/// A unit to romanize
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// Surface form
    pub surface: String,
    /// Reading (katakana or hiragana)
    pub reading: String,
    pub kind: UnitKind,
}

/// Unit kind (how it is joined)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// Word (space-separated, capitalized)
    Word,
    /// Lowercase word joined to the previous one with `-` (city, ward, block suffixes, ...)
    Suffix,
    /// Joined to the next word with `-` (new, old, ...)
    Prefix,
    /// Lowercase word (particle)
    Particle,
    /// Number
    Number,
    /// Symbol or whitespace (word boundary)
    Break,
}

pub(crate) fn is_kana(c: char) -> bool {
    matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ')
}

pub(crate) fn is_cjk_ideograph(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '々' | '〆' | 'ヶ' | 'ヵ')
}

/// Converts full-width alphanumerics and symbols to half-width
fn narrow(c: char) -> char {
    match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '\u{3000}' => ' ',
        _ => c,
    }
}

/// Parses a kanji numeral (1 to 9999, including positional notation with the zero character)
fn kanji_number(s: &str) -> Option<u32> {
    let digit = |c: char| {
        "〇一二三四五六七八九"
            .chars()
            .position(|d| d == c)
            .map(|d| d as u32)
    };
    if s.is_empty() {
        return None;
    }
    if !s.chars().any(|c| matches!(c, '十' | '百' | '千')) {
        // positional notation (e.g. 2-0-2-4)
        let mut n = 0u32;
        for c in s.chars() {
            n = n.checked_mul(10)?.checked_add(digit(c)?)?;
        }
        return Some(n);
    }
    let (mut total, mut cur) = (0u32, None::<u32>);
    for c in s.chars() {
        let unit = match c {
            '十' => 10,
            '百' => 100,
            '千' => 1000,
            _ => {
                cur = Some(digit(c)?);
                continue;
            }
        };
        total += cur.take().unwrap_or(1) * unit;
    }
    Some(total + cur.unwrap_or(0))
}

/// Normalizes a reading to hiragana for comparison (drops spaces, middle dots, hyphens and
/// morpheme boundary marks)
pub(crate) fn normalize_reading(s: &str) -> String {
    clean(s, false)
}

fn clean(s: &str, keep_boundary: bool) -> String {
    s.chars()
        .map(|c| narrow(to_hiragana(c)))
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(c, '・' | '･' | '-' | '‐' | '－')
                && (keep_boundary || *c != BOUNDARY)
        })
        .collect()
}

pub(crate) fn capitalize(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().chain(cs).collect(),
        None => String::new(),
    }
}

/// Distributes a human reading (hiragana/katakana) over the units. `None` if it cannot.
///
/// Kana units must match their surface, number units the same digits (or any reading), and kanji
/// units take any reading of one or more characters. Distributions closer to the analyzer's
/// readings score better; the best one wins.
/// The second value is whether any unit's reading differs from the analyzer's
pub fn align(units: &[Unit], reading: &str) -> Option<(Vec<String>, bool)> {
    let r: Vec<char> = normalize_reading(reading).chars().collect();
    let n = units.len();
    const INF: u32 = u32::MAX / 2;
    // dp[i][j]: minimum penalty using the first i units for the first j reading characters
    let mut dp = vec![vec![INF; r.len() + 1]; n + 1];
    let mut back = vec![vec![0usize; r.len() + 1]; n + 1];
    dp[0][0] = 0;
    for (i, u) in units.iter().enumerate() {
        let surface = normalize_reading(&u.surface);
        let own: Vec<char> = normalize_reading(&u.reading).chars().collect();
        let fixed = u.kind == UnitKind::Break
            || (!surface.is_empty() && surface.chars().all(is_kana) && !surface.contains('ー'));
        // Digits of the surface (kanji numerals converted), to match digits written in the reading
        let number = if u.kind == UnitKind::Number {
            kanji_number(&surface).map(|n| n.to_string())
        } else {
            None
        };
        let surface = number.unwrap_or(surface);
        let digits = !surface.is_empty() && surface.chars().all(|c| c.is_ascii_digit());
        let latin = surface.chars().any(|c| c.is_ascii_alphabetic());
        for j in 0..=r.len() {
            if dp[i][j] >= INF {
                continue;
            }
            let mut relax = |k: usize, cost: u32| {
                if dp[i][j] + cost < dp[i + 1][k] {
                    dp[i + 1][k] = dp[i][j] + cost;
                    back[i + 1][k] = j;
                }
            };
            if u.kind == UnitKind::Break {
                relax(j, 0);
                continue;
            }
            if fixed {
                let s: Vec<char> = surface.chars().collect();
                if r[j..].starts_with(&s) {
                    relax(j + s.len(), 0);
                }
                continue;
            }
            if digits {
                let s: Vec<char> = surface.chars().collect();
                if r[j..].starts_with(&s) {
                    relax(j + s.len(), 0);
                }
            }
            if latin {
                // Latin letters may take no reading ("IC" read as "interchange")
                relax(j, 50);
            }
            for k in j + 1..=r.len() {
                // Digits are only taken by number units (above)
                if r[k - 1].is_ascii_digit() {
                    break;
                }
                let cost = if r[j..k] == own[..] {
                    0
                } else {
                    100 + (k - j).abs_diff(own.len()) as u32
                };
                relax(k, cost);
            }
        }
    }
    if dp[n][r.len()] >= INF {
        return None;
    }
    let mut out = vec![String::new(); n];
    let mut j = r.len();
    for i in (1..=n).rev() {
        let s = back[i][j];
        let seg: String = r[s..j].iter().collect();
        let u = &units[i - 1];
        // Keep morpheme boundary marks if it equals the analyzer's reading
        out[i - 1] = if seg == normalize_reading(&u.reading) {
            clean(&u.reading, true)
        } else {
            seg
        };
        j = s;
    }
    Some((out, dp[n][r.len()] >= 100))
}

/// Builds a romanized name from units and readings. `None` if a reading is still kanji (not in
/// the dictionary)
pub fn layout(units: &[Unit], readings: &[String], style: Style) -> Option<String> {
    let mut out = String::new();
    // How the next unit joins the previous one
    #[derive(PartialEq)]
    enum Join {
        Start,
        Space,
        Hyphen,
        Glue,
    }
    let mut join = Join::Start;
    let mut prev = None::<UnitKind>;
    for (u, reading) in units.iter().zip(readings) {
        let surface: String = u.surface.chars().map(narrow).collect();
        if u.kind == UnitKind::Break {
            let t = surface.trim();
            match t {
                "(" | "（" | "[" | "「" | "『" => {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push('(');
                    join = Join::Glue;
                }
                ")" | "）" | "]" | "」" | "』" => {
                    out.push(')');
                    join = Join::Space;
                }
                "&" | "+" | "/" => {
                    out.push(' ');
                    out.push_str(t);
                    join = Join::Space;
                }
                _ => {
                    if join != Join::Start && join != Join::Glue {
                        join = Join::Space;
                    }
                }
            }
            prev = Some(UnitKind::Break);
            continue;
        }
        let text = if u.kind == UnitKind::Number
            && let Some(n) = kanji_number(&surface)
        {
            n.to_string()
        } else if surface.chars().any(|c| c.is_ascii_alphanumeric())
            && surface
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " .,'&-".contains(c))
        {
            // Keep alphanumerics as written (a digit-like reading becomes a number; Latin text
            // wins over a kana reading)
            surface.clone()
        } else {
            let kana = clean(reading, true);
            if kana.is_empty() || kana.chars().any(is_cjk_ideograph) {
                return None;
            }
            match (u.kind, kana.as_str()) {
                (UnitKind::Particle, "は") => "wa".to_string(),
                (UnitKind::Particle, "へ") => "e".to_string(),
                _ => kana_to_romaji(&kana, style),
            }
        };
        if text.is_empty() {
            continue;
        }
        let lower = matches!(u.kind, UnitKind::Suffix | UnitKind::Particle);
        let glue_kana_prefix = prev == Some(UnitKind::Prefix) && join == Join::Glue;
        let sep = match (&join, u.kind) {
            (Join::Start, _) => "",
            (Join::Glue, _) => "",
            (_, UnitKind::Suffix) => "-",
            (Join::Hyphen, _) => "-",
            (Join::Space, _) => " ",
        };
        out.push_str(sep);
        if lower || glue_kana_prefix {
            out.push_str(&text);
        } else {
            out.push_str(&capitalize(&text));
        }
        join = match u.kind {
            UnitKind::Prefix if u.surface.chars().all(is_kana) => Join::Glue,
            UnitKind::Prefix => Join::Hyphen,
            _ => Join::Space,
        };
        prev = Some(u.kind);
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(surface: &str, reading: &str, kind: UnitKind) -> Unit {
        Unit {
            surface: surface.into(),
            reading: reading.into(),
            kind,
        }
    }

    fn own(units: &[Unit]) -> Vec<String> {
        units.iter().map(|u| u.reading.clone()).collect()
    }

    #[test]
    fn kanji_numbers() {
        assert_eq!(kanji_number("一"), Some(1));
        assert_eq!(kanji_number("十七"), Some(17));
        assert_eq!(kanji_number("二十"), Some(20));
        assert_eq!(kanji_number("百五"), Some(105));
        assert_eq!(kanji_number("二〇二四"), Some(2024));
        assert_eq!(kanji_number("北"), None);
    }

    #[test]
    fn lays_out_words() {
        use UnitKind::*;
        let s = Style::default();
        let units = [
            u("札幌", "サッポロ", Word),
            u("市", "シ", Suffix),
            u("中央", "チュウオウ", Word),
            u("区", "ク", Suffix),
        ];
        assert_eq!(
            layout(&units, &own(&units), s).unwrap(),
            "Sapporo-shi Chūō-ku"
        );
        let units = [
            u("北", "キタ", Word),
            u("17", "イチナナ", Number),
            u("条", "ジョウ", Suffix),
            u("西", "ニシ", Word),
            u("七", "ナナ", Number),
            u("丁目", "チョウメ", Suffix),
        ];
        assert_eq!(
            layout(&units, &own(&units), s).unwrap(),
            "Kita 17-jō Nishi 7-chōme"
        );
        let units = [
            u("新", "シン", Prefix),
            u("千歳", "チトセ", Word),
            u("空港", "クウコウ", Word),
        ];
        assert_eq!(
            layout(&units, &own(&units), s).unwrap(),
            "Shin-Chitose Kūkō"
        );
        let units = [
            u("森", "モリ", Word),
            u("の", "ノ", Particle),
            u("家", "イエ", Word),
            u("（", "", Break),
            u("旧", "キュウ", Prefix),
            u("駅", "エキ", Word),
            u("）", "", Break),
        ];
        assert_eq!(
            layout(&units, &own(&units), s).unwrap(),
            "Mori no Ie (Kyū-Eki)"
        );
        let units = [u("美唄", "ビバイ", Word), u("IC", "アイシー", Word)];
        assert_eq!(layout(&units, &own(&units), s).unwrap(), "Bibai IC");
        // a reading left as kanji (not in the dictionary) cannot be romanized
        let units = [u("鰊", "鰊", Word)];
        assert_eq!(layout(&units, &own(&units), s), None);
    }

    #[test]
    fn aligns_human_reading() {
        use UnitKind::*;
        let units = [u("大通", "ダイツウ", Word), u("公園", "コウエン", Word)];
        let (r, differs) = align(&units, "おおどおりこうえん").unwrap();
        assert_eq!(r, ["おおどおり", "こうえん"]);
        assert!(differs);
        assert_eq!(layout(&units, &r, Style::default()).unwrap(), "Ōdōri Kōen");
        let units = [
            u("北", "キタ", Word),
            u("27", "ニナナ", Number),
            u("条", "ジョウ", Suffix),
            u("東", "ヒガシ", Word),
        ];
        let (r, _) = align(&units, "きた27じょうひがし").unwrap();
        assert_eq!(
            layout(&units, &r, Style::default()).unwrap(),
            "Kita 27-jō Higashi"
        );
        // kanji numerals match Arabic digits in the reading
        let units = [
            u("川北", "カワキタ", Word),
            u("一", "イチ", Number),
            u("条", "ジョウ", Suffix),
        ];
        let (r, _) = align(&units, "カワキタ１ジョウ").unwrap();
        assert_eq!(
            layout(&units, &r, Style::default()).unwrap(),
            "Kawakita 1-jō"
        );
        // a kana surface that does not match the reading cannot be aligned
        let units = [u("あずさ", "アズサ", Word)];
        assert_eq!(align(&units, "かえで"), None);
        // Latin letters may take no reading
        let units = [u("美唄", "ビバイ", Word), u("IC", "アイシー", Word)];
        let (r, _) = align(&units, "びばいいんたーちぇんじ").unwrap();
        assert_eq!(layout(&units, &r, Style::default()).unwrap(), "Bibai IC");
    }
}
