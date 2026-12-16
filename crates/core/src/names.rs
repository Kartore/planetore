//! Name attributes (OpenMapTiles name / name_en / name_de / name:latin / name:nonlatin / name_int /
//! name:xx).
//!
//! Provenance: behaviour follows openmaptiles/planetiler-openmaptiles (BSD-3-Clause)
//! `util/OmtLanguageUtils.java` and Planetiler's (Apache-2.0) `LanguageUtils`.

use crate::feature::Value;

/// Letters of the Unicode Latin script (Latin entries of Scripts.txt with category L).
const LATIN: &[(u32, u32)] = &[
    (0x0041, 0x005A),
    (0x0061, 0x007A),
    (0x00AA, 0x00AA),
    (0x00BA, 0x00BA),
    (0x00C0, 0x00D6),
    (0x00D8, 0x00F6),
    (0x00F8, 0x02B8),
    (0x02E0, 0x02E4),
    (0x1D00, 0x1D25),
    (0x1D2C, 0x1D5C),
    (0x1D62, 0x1D65),
    (0x1D6B, 0x1D77),
    (0x1D79, 0x1DBE),
    (0x1E00, 0x1EFF),
    (0x2071, 0x2071),
    (0x207F, 0x207F),
    (0x2090, 0x209C),
    (0x212A, 0x212B),
    (0x2132, 0x2132),
    (0x214E, 0x214E),
    (0x2183, 0x2184),
    (0x2C60, 0x2C7F),
    (0xA722, 0xA787),
    (0xA78B, 0xA7CA),
    (0xA7D0, 0xA7D1),
    (0xA7D3, 0xA7D3),
    (0xA7D5, 0xA7D9),
    (0xA7F2, 0xA7FF),
    (0xAB30, 0xAB5A),
    (0xAB5C, 0xAB64),
    (0xAB66, 0xAB69),
    (0xFB00, 0xFB06),
    (0xFF21, 0xFF3A),
    (0xFF41, 0xFF5A),
    (0x10780, 0x10785),
    (0x10787, 0x107B0),
    (0x107B2, 0x107BA),
    (0x1DF00, 0x1DF1E),
    (0x1DF25, 0x1DF2A),
];

fn is_latin_script(c: char) -> bool {
    let c = c as u32;
    LATIN
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// A letter (Java's `\p{IsLetter}`). Roman numerals (Nl, e.g. U+2160) are not letters.
fn is_letter(c: char) -> bool {
    (c.is_alphabetic() && !('\u{2160}'..='\u{2188}').contains(&c)) || is_latin_script(c)
}

fn is_latin_letter(c: char) -> bool {
    is_latin_script(c) && c.is_alphabetic()
}

/// Java's `\s` (regex default: ASCII whitespace only).
fn is_java_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r')
}

/// Java's `String.trim()` (strips only chars <= U+0020; ideographic space is kept).
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// Whether only Latin letters (plus non-letters) are used (Planetiler's
/// `LanguageUtils.containsOnlyLatinCharacters`: `^[\P{IsLetter}[\p{IsLetter}&&\p{IsLatin}]]+$`).
pub fn contains_only_latin(s: Option<&str>) -> bool {
    let Some(s) = s else {
        return false;
    };
    !s.is_empty() && s.chars().all(|c| !is_letter(c) || is_latin_letter(c))
}

/// Strips accents (approximates Apache Commons `StringUtils.stripAccents`, Latin ranges only),
/// including combining marks (U+0300..U+036F).
pub fn strip_accents(s: &str) -> String {
    // Base letters for U+00C0..U+00FF and U+0100..U+017F ('.' = not decomposable).
    const LATIN1: &str = concat!(
        "AAAAAA.CEEEEIIII",
        ".NOOOOO..UUUUY..",
        "aaaaaa.ceeeeiiii",
        ".nooooo..uuuuy.y",
    );
    const LATIN_EXT_A: &str = concat!(
        "AaAaAaCcCcCcCcDd",
        "..EeEeEeEeEeGgGg",
        "GgGgHh..IiIiIiIi",
        "I...JjKk.LlLlLl.",
        ".LlNnNnNn...OoOo",
        "Oo..RrRrRrSsSsSs",
        "SsTtTt..UuUuUuUu",
        "UuUuWwYyYZzZzZz.",
    );
    s.chars()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .map(|c| {
            let u = c as u32;
            let mapped = match u {
                0xC0..=0xFF => LATIN1.as_bytes()[(u - 0xC0) as usize],
                0x100..=0x17F => LATIN_EXT_A.as_bytes()[(u - 0x100) as usize],
                _ => b'.',
            };
            if mapped == b'.' { c } else { mapped as char }
        })
        .collect()
}

/// Removes the Latin parts (`"Москва (Moscow)"` -> `"Москва"`; Planetiler's
/// `LanguageUtils.removeLatinCharacters`).
pub fn remove_latin(name: &str) -> String {
    if !name.chars().any(is_latin_letter) {
        return java_trim(name).to_string();
    }
    let s: String = name.chars().filter(|c| !is_latin_letter(*c)).collect();
    // Drop brackets left empty, like "( )" or "[-]" (only chars from space to '.' inside).
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '(' || c == '[' {
            let close = if c == '(' { ')' } else { ']' };
            let mut j = i + 1;
            while j < chars.len() && chars[j] != close && (' '..='.').contains(&chars[j]) {
                j += 1;
            }
            if j < chars.len() && chars[j] == close {
                i = j + 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    let junk = |c: char| is_java_space(c) || matches!(c, '.' | '/' | '-');
    let trimmed = out.trim_matches(junk);
    // Collapse whitespace runs (Java's `\s+`) into one space.
    let mut collapsed = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for c in trimmed.chars() {
        if is_java_space(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(c);
            in_space = false;
        }
    }
    java_trim(&collapsed).to_string()
}

/// Whether the key is a `name:xx` name tag (xx is a language).
pub fn is_valid_name_tag(key: &str) -> bool {
    let Some(lang) = key.strip_prefix("name:") else {
        return false;
    };
    // Only valid BCP 47 (like Java's Locale.Builder.setLanguageTag, `_` is rejected), so that
    // name:ja_rm does not end up in name:latin / name_int.
    if lang.contains('_') {
        return false;
    }
    let mut parts = lang.splitn(2, '-');
    let first = parts.next().unwrap_or("");
    (2..=3).contains(&first.len())
        && first.chars().all(|c| c.is_ascii_lowercase())
        && parts.next().is_none_or(|r| {
            !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// Builds name attributes from a tag lookup function (for sources with different column names,
/// such as Natural Earth).
pub fn names_from<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    tags: &[(&'a str, &'a str)],
    languages: &[String],
) -> Vec<(String, Value)> {
    names_from_with(get, tags, languages, || None)
}

/// [`names_from`] plus a name:latin fallback (e.g. romanization) when no Latin name exists.
/// `romanized` is called only if name is non-Latin and name:en etc. have no Latin name either.
/// The result goes to name:latin, and to name_int if int_name and name:en are absent.
pub fn names_from_with<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    tags: &[(&'a str, &'a str)],
    languages: &[String],
    romanized: impl FnOnce() -> Option<String>,
) -> Vec<(String, Value)> {
    names_from_opts(get, tags, languages, romanized, false)
}

/// [`names_from_with`] plus transliteration: if `transliterate` is true and `romanized` gives
/// `None`, name is transliterated ([`crate::translit`]; Planetiler's `--transliterate`, off by
/// default in Planetiler).
pub fn names_from_opts<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    tags: &[(&'a str, &'a str)],
    languages: &[String],
    romanized: impl FnOnce() -> Option<String>,
    transliterate: bool,
) -> Vec<(String, Value)> {
    names_from_full(
        get,
        tags,
        languages,
        romanized,
        transliterate,
        crate::wikidata::global(),
    )
}

/// [`names_from_opts`] with translations. With `wikidata`, translations for the `wikidata` tag
/// (`Q...`) fill `name:xx` missing from tags (only name:xx; name_en, name_de, name:latin etc. come
/// from OSM tags only; same as Planetiler's `--fetch-wikidata` / `use_wikidata`).
pub fn names_from_full<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    tags: &[(&'a str, &'a str)],
    languages: &[String],
    romanized: impl FnOnce() -> Option<String>,
    transliterate: bool,
    wikidata: Option<&crate::wikidata::Translations>,
) -> Vec<(String, Value)> {
    let qid = wikidata.and_then(|_| get("wikidata").and_then(crate::wikidata::parse_qid));
    let name = get("name");
    let int_name = get("int_name");
    let name_en = get("name:en");
    let name_de = get("name:de");
    let is_latin = contains_only_latin(name);
    let latin = if is_latin {
        name
    } else {
        [name_en, int_name, name_de]
            .into_iter()
            .chain(
                tags.iter()
                    .filter(|(k, v)| {
                        *k != "name:en" && *k != "name:de" && is_valid_name_tag(k) && !v.is_empty()
                    })
                    .map(|(_, v)| Some(*v)),
            )
            .find(|v| contains_only_latin(*v))
            .flatten()
    };
    let romanized = if latin.is_none() && !is_latin && name.is_some() {
        romanized().or_else(|| {
            if transliterate {
                name.and_then(crate::translit::transliterate)
            } else {
                None
            }
        })
    } else {
        None
    };
    let latin = latin.or(romanized.as_deref());
    let mut nonlatin = if is_latin {
        None
    } else {
        name.map(remove_latin)
    };
    if nonlatin.as_deref().unwrap_or("") == latin.unwrap_or("\u{0}") {
        nonlatin = None;
    }
    let mut out = Vec::new();
    let mut put = |k: &str, v: Option<&str>| {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            out.push((k.to_string(), Value::String(v.to_string())));
        }
    };
    put("name", name);
    put("name_en", name_en.or(name));
    put("name_de", name_de.or(name).or(name_en));
    put("name:latin", latin);
    put("name:nonlatin", nonlatin.as_deref());
    put("name_int", int_name.or(name_en).or(latin).or(name));
    for lang in languages {
        let key = format!("name:{lang}");
        if key == "name:latin" || key == "name:nonlatin" {
            continue;
        }
        let translated = match (wikidata, qid) {
            (Some(w), Some(q)) => w.get(q, lang),
            _ => None,
        };
        put(&key, get(&key).filter(|v| !v.is_empty()).or(translated));
    }
    out
}

/// OpenMapTiles default languages (those emitted as `name:xx`).
pub const OMT_LANGUAGES: &[&str] = &[
    "af", "am", "ar", "az", "be", "bg", "bn", "br", "bs", "ca", "co", "cs", "cy", "da", "de", "el",
    "en", "eo", "es", "et", "eu", "fa", "fi", "fr", "fy", "ga", "gd", "he", "hi", "hr", "hu", "hy",
    "id", "is", "it", "ja", "ja-Latn", "ja-Hira", "ka", "kk", "kn", "ko", "ko-Latn", "ku", "la",
    "lb", "lt", "lv", "mk", "mt", "ml", "nl", "no", "oc", "pa", "pnb", "pl", "pt", "rm", "ro",
    "ru", "sk", "sl", "sq", "sr", "sr-Latn", "sv", "ta", "te", "th", "tok", "tr", "uk", "ur", "vi",
    "zh", "zh-Hant", "zh-Hans",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents() {
        assert_eq!(strip_accents("Hakodaté"), "Hakodate");
        assert_eq!(strip_accents("Łódź"), "Lodz");
        assert_eq!(strip_accents("札幌"), "札幌");
    }

    #[test]
    fn wikidata_fills_missing_name_tags_only() {
        let t = crate::wikidata::Translations::read(
            "[\"1490\",{\"en\":\"Tokyo\",\"de\":\"Tokio\",\"ko\":\"도쿄도\",\"zh-hans\":\"东京都\"},0]\n"
                .as_bytes(),
        )
        .unwrap();
        let tags = [
            ("name", "東京都"),
            ("name:ko", "도쿄"),
            ("wikidata", "Q1490"),
        ];
        let get = |k: &str| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        let langs: Vec<String> = ["en", "de", "ko", "zh-Hans", "fr"]
            .map(String::from)
            .to_vec();
        let out = names_from_full(get, &tags, &langs, || None, false, Some(&t));
        let v = |k: &str| {
            out.iter().find(|(a, _)| a == k).map(|(_, v)| match v {
                Value::String(s) => s.as_str(),
                _ => "",
            })
        };
        // Languages missing from tags come from translations.
        assert_eq!(v("name:en"), Some("Tokyo"));
        assert_eq!(v("name:de"), Some("Tokio"));
        // Tags win when present.
        assert_eq!(v("name:ko"), Some("도쿄"));
        // Language codes must match exactly (including case); nothing without a translation.
        assert_eq!(v("name:zh-Hans"), None);
        assert_eq!(v("name:fr"), None);
        // name_en, name_de and name:latin come from OSM tags only (as in Planetiler).
        assert_eq!(v("name_en"), Some("東京都"));
        assert_eq!(v("name_de"), Some("東京都"));
        assert_eq!(v("name:latin"), None);
        // Without translations, behaviour is unchanged.
        let plain = names_from_full(get, &tags, &langs, || None, false, None);
        assert!(!plain.iter().any(|(k, _)| k == "name:en"));
    }

    #[test]
    fn latin_detection_follows_planetiler() {
        assert!(contains_only_latin(Some("JB\u{2019}s Bar")));
        assert!(contains_only_latin(Some("Café \u{2014} Bar")));
        assert!(contains_only_latin(Some("ＡＢＣ")));
        assert!(contains_only_latin(Some("Ⅻ")));
        assert!(!contains_only_latin(Some("")));
        assert!(!contains_only_latin(Some("札幌 Sapporo")));
        assert!(!contains_only_latin(Some("Αθήνα")));
    }

    #[test]
    fn remove_latin_trims_like_java() {
        assert_eq!(remove_latin("カフェ\u{3000}"), "カフェ\u{3000}");
        assert_eq!(remove_latin(" 札幌 "), "札幌");
        assert_eq!(remove_latin("札幌 (Sapporo)"), "札幌");
        assert_eq!(remove_latin("Tokyo - 東京"), "東京");
        assert_eq!(remove_latin("ＡＢＣ 東京"), "東京");
        assert_eq!(remove_latin("Sapporo"), "");
    }

    #[test]
    fn non_latin_names_are_transliterated_when_asked_and_there_is_no_latin_name() {
        let get_in = |tags: &'static [(&'static str, &'static str)]| {
            move |k: &str| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v)
        };
        let attr = |out: &[(String, Value)], k: &str| {
            out.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone())
        };
        let on = |tags: &'static [(&'static str, &'static str)]| {
            names_from_opts(get_in(tags), tags, &[], || None, true)
        };
        let tags: &[(&str, &str)] = &[("name", "улица Пушкина")];
        // Default (as in Planetiler): no transliteration.
        assert_eq!(
            attr(&names_from(get_in(tags), tags, &[]), "name:latin"),
            None
        );
        let out = on(tags);
        assert_eq!(
            attr(&out, "name:latin"),
            Some(Value::from("ulitsa Pushkina"))
        );
        assert_eq!(attr(&out, "name_int"), Some(Value::from("ulitsa Pushkina")));
        assert_eq!(
            attr(&out, "name:nonlatin"),
            Some(Value::from("улица Пушкина"))
        );
        assert_eq!(attr(&out, "name_en"), Some(Value::from("улица Пушкина")));
        // A Latin name wins.
        let tags: &[(&str, &str)] = &[("name", "Южно-Сахалинск"), ("name:en", "Yuzhno")];
        let out = on(tags);
        assert_eq!(attr(&out, "name:latin"), Some(Value::from("Yuzhno")));
        // Transliteration disabled.
        let tags: &[(&str, &str)] = &[("name", "서울")];
        let out = names_from_opts(get_in(tags), tags, &[], || None, false);
        assert_eq!(attr(&out, "name:latin"), None);
        assert_eq!(attr(&out, "name_int"), Some(Value::from("서울")));
        // Romanization comes first.
        let out = names_from_opts(get_in(tags), tags, &[], || Some("X".into()), true);
        assert_eq!(attr(&out, "name:latin"), Some(Value::from("X")));
        // Han names are not transliterated.
        let tags: &[(&str, &str)] = &[("name", "札幌")];
        let out = on(tags);
        assert_eq!(attr(&out, "name:latin"), None);
    }
}
