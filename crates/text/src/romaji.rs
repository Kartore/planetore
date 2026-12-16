//! Kana to romaji (Hepburn).
//!
//! Spelling follows the main table of the 2025 Japanese Cabinet notice on romanization (Reiwa 7,
//! Notice No. 4): shi, chi, tsu, fu, ji (for both ji kana), zu (for both zu kana), o (for wo).
//! The moraic n stays n before b/m/p (kanpai); a geminate doubles the consonant, written c before
//! ch (icchi). Before a vowel or y the moraic n is n' (Gen'ya; the notice is silent, so this
//! follows common Hepburn usage).
//!
//! Long vowels have three styles ([`LongVowel`]). Traditional Hepburn as on passports, road signs
//! and station names (m before b/m/p, t before ch: Shimbashi, Kutchan) is also available
//! ([`Style::traditional`]).

/// How long vowels are written
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LongVowel {
    /// Macron (ā ū ē ō; a doubled i stays ii). The notice's default; OSM `name:ja-Latn` mostly
    /// uses it
    #[default]
    Macron,
    /// Repeat vowel letters as in kana (ou, oo; the long-vowel mark repeats the previous vowel).
    /// Allowed by the notice
    Double,
    /// Not marked (Tokyo, Hokkaido). Common on road signs, maps and station names
    Omit,
}

impl std::str::FromStr for LongVowel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "macron" => Ok(Self::Macron),
            "double" => Ok(Self::Double),
            "omit" => Ok(Self::Omit),
            _ => Err(format!(
                "long vowels must be macron, double or omit, not {s:?}"
            )),
        }
    }
}

/// Spelling style
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub long: LongVowel,
    /// Traditional Hepburn (m before b/m/p, t before ch)
    pub traditional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    /// Consonant letters (empty for a bare vowel) and vowel
    Mora(&'static str, char),
    /// Geminate mark (small tsu)
    Sokuon,
    /// Moraic n
    N,
    /// Long-vowel mark
    Long,
    /// Non-kana character (kept as is)
    Other(char),
}

/// Converts full-width katakana to hiragana. The long-vowel mark and non-kana are kept
pub fn to_hiragana(c: char) -> char {
    match c {
        'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
        _ => c,
    }
}

/// Two-character table (contracted sounds and loanword sounds)
fn digraph(a: char, b: char) -> Option<(&'static str, char)> {
    let y = match b {
        'ゃ' => Some('a'),
        'ゅ' => Some('u'),
        'ょ' => Some('o'),
        _ => None,
    };
    if let Some(v) = y {
        let c = match a {
            'き' => "ky",
            'ぎ' => "gy",
            'し' => "sh",
            'じ' | 'ぢ' => "j",
            'ち' => "ch",
            'に' => "ny",
            'ひ' => "hy",
            'び' => "by",
            'ぴ' => "py",
            'み' => "my",
            'り' => "ry",
            'て' => "ty",
            'で' => "dy",
            'ふ' => "fy",
            'ゔ' => "vy",
            _ => return None,
        };
        return Some((c, v));
    }
    let small = match b {
        'ぁ' => 'a',
        'ぃ' => 'i',
        'ぅ' => 'u',
        'ぇ' => 'e',
        'ぉ' => 'o',
        _ => return None,
    };
    let c = match (a, small) {
        ('ふ', 'a' | 'i' | 'e' | 'o') => "f",
        ('ゔ', 'a' | 'i' | 'e' | 'o') => "v",
        ('て', 'i') | ('と', 'u') => "t",
        ('で', 'i') | ('ど', 'u') => "d",
        ('う', 'i' | 'e' | 'o') => "w",
        ('し', 'e') => "sh",
        ('じ', 'e') => "j",
        ('ち', 'e') => "ch",
        ('つ', 'a' | 'i' | 'e' | 'o') => "ts",
        ('い', 'e') => "y",
        ('く', 'a' | 'i' | 'e' | 'o') => "kw",
        ('ぐ', 'a') => "gw",
        ('す', 'i') => "s",
        ('ず', 'i') => "z",
        _ => return None,
    };
    Some((c, small))
}

/// One-character table
fn monograph(a: char) -> Option<Item> {
    let (c, v) = match a {
        'あ' | 'ぁ' => ("", 'a'),
        'い' | 'ぃ' | 'ゐ' => ("", 'i'),
        'う' | 'ぅ' => ("", 'u'),
        'え' | 'ぇ' | 'ゑ' => ("", 'e'),
        'お' | 'ぉ' | 'を' => ("", 'o'),
        'か' | 'ゕ' => ("k", 'a'),
        'き' => ("k", 'i'),
        'く' => ("k", 'u'),
        'け' | 'ゖ' => ("k", 'e'),
        'こ' => ("k", 'o'),
        'が' => ("g", 'a'),
        'ぎ' => ("g", 'i'),
        'ぐ' => ("g", 'u'),
        'げ' => ("g", 'e'),
        'ご' => ("g", 'o'),
        'さ' => ("s", 'a'),
        'し' => ("sh", 'i'),
        'す' => ("s", 'u'),
        'せ' => ("s", 'e'),
        'そ' => ("s", 'o'),
        'ざ' => ("z", 'a'),
        'じ' | 'ぢ' => ("j", 'i'),
        'ず' | 'づ' => ("z", 'u'),
        'ぜ' => ("z", 'e'),
        'ぞ' => ("z", 'o'),
        'た' => ("t", 'a'),
        'ち' => ("ch", 'i'),
        'つ' => ("ts", 'u'),
        'て' => ("t", 'e'),
        'と' => ("t", 'o'),
        'だ' => ("d", 'a'),
        'で' => ("d", 'e'),
        'ど' => ("d", 'o'),
        'な' => ("n", 'a'),
        'に' => ("n", 'i'),
        'ぬ' => ("n", 'u'),
        'ね' => ("n", 'e'),
        'の' => ("n", 'o'),
        'は' => ("h", 'a'),
        'ひ' => ("h", 'i'),
        'ふ' => ("f", 'u'),
        'へ' => ("h", 'e'),
        'ほ' => ("h", 'o'),
        'ば' => ("b", 'a'),
        'び' => ("b", 'i'),
        'ぶ' => ("b", 'u'),
        'べ' => ("b", 'e'),
        'ぼ' => ("b", 'o'),
        'ぱ' => ("p", 'a'),
        'ぴ' => ("p", 'i'),
        'ぷ' => ("p", 'u'),
        'ぺ' => ("p", 'e'),
        'ぽ' => ("p", 'o'),
        'ま' => ("m", 'a'),
        'み' => ("m", 'i'),
        'む' => ("m", 'u'),
        'め' => ("m", 'e'),
        'も' => ("m", 'o'),
        'や' | 'ゃ' => ("y", 'a'),
        'ゆ' | 'ゅ' => ("y", 'u'),
        'よ' | 'ょ' => ("y", 'o'),
        'ら' => ("r", 'a'),
        'り' => ("r", 'i'),
        'る' => ("r", 'u'),
        'れ' => ("r", 'e'),
        'ろ' => ("r", 'o'),
        'わ' | 'ゎ' => ("w", 'a'),
        'ゔ' => ("v", 'u'),
        'っ' => return Some(Item::Sokuon),
        'ん' => return Some(Item::N),
        'ー' => return Some(Item::Long),
        _ => return None,
    };
    Some(Item::Mora(c, v))
}

/// Morpheme boundary mark inside a reading
pub const BOUNDARY: char = '|';

fn items_of(kana: &str) -> Vec<Item> {
    let cs: Vec<char> = kana.chars().map(to_hiragana).collect();
    let mut out = Vec::with_capacity(cs.len());
    let mut i = 0;
    while i < cs.len() {
        if i + 1 < cs.len()
            && let Some((c, v)) = digraph(cs[i], cs[i + 1])
        {
            out.push(Item::Mora(c, v));
            i += 2;
            continue;
        }
        out.push(monograph(cs[i]).unwrap_or(Item::Other(cs[i])));
        i += 1;
    }
    out
}

fn macron(v: char) -> char {
    match v {
        'a' => 'ā',
        'i' => 'ī',
        'u' => 'ū',
        'e' => 'ē',
        'o' => 'ō',
        _ => v,
    }
}

/// Converts kana (hiragana/katakana) to lowercase romaji. Non-kana (digits, Latin, spaces, ...)
/// are kept.
///
/// [`BOUNDARY`] in the reading marks a morpheme boundary; vowels are not lengthened across it
/// (toyo|oka -> toyooka)
pub fn kana_to_romaji(kana: &str, style: Style) -> String {
    let long = style.long;
    let mut items = Vec::new();
    // cut[k]: a morpheme boundary precedes items[k]
    let mut cut = Vec::new();
    for part in kana.split(BOUNDARY) {
        let it = items_of(part);
        cut.extend((0..it.len()).map(|k| k == 0));
        items.extend(it);
    }
    let mut out = String::with_capacity(kana.len());
    let mut i = 0;
    while i < items.len() {
        match items[i] {
            Item::Mora(c, v) => {
                if i > 0 && items[i - 1] == Item::Sokuon && !c.is_empty() {
                    out.push(match c.as_bytes()[0] {
                        b'c' if style.traditional => 't',
                        b => b as char,
                    });
                }
                out.push_str(c);
                // Long vowel within one morpheme (aa, uu, ee, oo, ou)
                let next = items.get(i + 1).filter(|_| !cut[i + 1]);
                let lengthened = matches!(
                    (v, next),
                    ('a', Some(Item::Mora("", 'a')))
                        | ('u', Some(Item::Mora("", 'u')))
                        | ('e', Some(Item::Mora("", 'e')))
                        | ('o', Some(Item::Mora("", 'o' | 'u')))
                );
                if lengthened && long != LongVowel::Double {
                    out.push(if long == LongVowel::Macron {
                        macron(v)
                    } else {
                        v
                    });
                    i += 2;
                    continue;
                }
                out.push(v);
            }
            Item::N => match items.get(i + 1) {
                Some(Item::Mora(c, _)) if c.is_empty() || *c == "y" => out.push_str("n'"),
                Some(Item::Mora("b" | "m" | "p", _)) if style.traditional => out.push('m'),
                _ => out.push('n'),
            },
            Item::Long => {
                if let Some(Item::Mora(_, v)) = i.checked_sub(1).map(|j| items[j]) {
                    match long {
                        LongVowel::Macron => {
                            out.pop();
                            out.push(macron(v));
                        }
                        LongVowel::Double => out.push(v),
                        LongVowel::Omit => {}
                    }
                }
            }
            Item::Sokuon => {}
            Item::Other(c) => out.push(c),
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        kana_to_romaji(s, Style::default())
    }

    fn with(s: &str, long: LongVowel) -> String {
        kana_to_romaji(
            s,
            Style {
                long,
                traditional: false,
            },
        )
    }

    #[test]
    fn hepburn() {
        assert_eq!(r("さっぽろ"), "sapporo");
        assert_eq!(r("しんちとせくうこう"), "shinchitosekūkō");
        assert_eq!(r("ちゅうおう"), "chūō");
        assert_eq!(r("いっち"), "icchi");
        assert_eq!(r("かんぱい"), "kanpai");
        assert_eq!(r("げんや"), "gen'ya");
        assert_eq!(r("しんおおさか"), "shin'ōsaka");
        assert_eq!(r("にいがた"), "niigata");
        assert_eq!(r("とうえい"), "tōei");
        assert_eq!(r("ふじ"), "fuji");
        assert_eq!(r("つづき"), "tsuzuki");
        assert_eq!(r("ファミリーマート"), "famirīmāto");
        assert_eq!(r("ティーカップ"), "tīkappu");
        assert_eq!(r("きた19じょう"), "kita19jō");
        assert_eq!(r("とよおか"), "toyōka");
        assert_eq!(r("とよ|おか"), "toyooka");
        assert_eq!(r("こ|うち"), "kouchi");
        assert_eq!(r("さっ|ぽろ"), "sapporo");
        assert_eq!(with("ほっかいどう", LongVowel::Omit), "hokkaido");
        assert_eq!(with("ほっかいどう", LongVowel::Double), "hokkaidou");
        assert_eq!(with("おおどおり", LongVowel::Double), "oodoori");
        assert_eq!(with("ビール", LongVowel::Double), "biiru");
        assert_eq!(with("ビール", LongVowel::Omit), "biru");
        let t = Style {
            long: LongVowel::Omit,
            traditional: true,
        };
        assert_eq!(kana_to_romaji("しんばし", t), "shimbashi");
        assert_eq!(kana_to_romaji("くっちゃん", t), "kutchan");
        assert_eq!(kana_to_romaji("ほんま", t), "homma");
        assert_eq!(kana_to_romaji("ぐんま", Style::default()), "gunma");
    }
}
