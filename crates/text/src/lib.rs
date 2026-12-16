//! Label text processing: insert line-break hints (U+200B ZERO WIDTH SPACE) at word boundaries in
//! Japanese names.
//!
//! MapLibre GL JS (and Mapbox GL) may wrap a label at U+200B. Once a string contains any U+200B,
//! breaks between kanji/kana get a penalty (+150) and the U+200B positions win (`shaping.ts`:
//! `determineLineBreaks` / `calculatePenalty`). Without hints, any kanji/kana gap is an equally
//! good break, so names get split mid-word.
//!
//! Word boundaries come from a morphological analyzer ([`Tokenizer`]: Sudachi, Lindera with the
//! `lindera` feature, or one provided by a plugin) and are
//! thinned out to suit map labels ([`break_points`]):
//! - no break after a prefix, around suffixes and particles, after a number (before its counter),
//!   after an opening bracket, or before a closing bracket or symbol
//! - no break between two hiragana (hiragana names missing from the dictionary split per character)
//! - no hint next to whitespace, or where neither side is kanji/kana (e.g. between alphanumerics)
//! - no one-character chunks (joined to the previous chunk, or to the next one if it is the first
//!   chunk or a direction-like character)

use std::borrow::Cow;

pub mod dictionaries;
#[cfg(feature = "lindera")]
mod lindera_tok;
pub mod morph;
pub mod romaji;
pub mod romanize;
#[cfg(feature = "sudachi")]
mod sudachi_tok;
#[cfg(feature = "lindera")]
pub use lindera_tok::LinderaTokenizer;
#[cfg(feature = "sudachi")]
pub use sudachi_tok::{SudachiTokenizer, test_support};

/// One reading dictionary entry (name, reading, count)
pub type Reading = (String, String, u32);

/// Turns a wave dash after kana into a long vowel mark (shop and facility names use it that way)
fn long_vowel_marks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev = None::<char>;
    for c in s.chars() {
        let kana_before = prev.is_some_and(romanize::is_kana);
        out.push(if matches!(c, '〜' | '～') && kana_before {
            'ー'
        } else {
            c
        });
        prev = Some(c);
    }
    out
}

/// Marks a position where a line break is allowed
pub const ZWSP: char = '\u{200B}';

/// Morpheme kind (only what break thinning needs)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Word,
    /// Prefix; joins the next morpheme
    Prefix,
    /// Suffix; joins the previous morpheme
    Suffix,
    /// Particle or auxiliary verb; joins both neighbours
    Particle,
    /// Number; joins the following counter
    Number,
    /// Opening bracket; joins the next morpheme
    Open,
    /// Closing bracket or punctuation; joins the previous morpheme
    Close,
    /// Other symbol (e.g. a middle dot); joins the previous morpheme
    Symbol,
    /// Whitespace (already a break opportunity)
    Space,
}

/// A morpheme: end byte offset and kind. It starts where the previous one ends
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub end: usize,
    pub kind: Kind,
}

/// Splits text into morphemes
pub trait Tokenizer: Send + Sync {
    /// Morphemes with increasing end offsets; the last one ends at `text.len()`
    fn tokens(&self, text: &str) -> Vec<Token>;

    /// Units for romanization (surface, reading, joining). `None` if the analyzer has no readings
    fn units(&self, _text: &str) -> Option<Vec<romanize::Unit>> {
        None
    }

    /// Number of words learned from the reading dictionary (for reports)
    fn learned_words(&self) -> usize {
        0
    }
}

/// What the schema's `segmenter:` asks for: the engine name, its files (resolved against the
/// schema's directory) and the reading dictionary
#[derive(Debug, Clone, Default)]
pub struct TokenizerRequest {
    pub engine: String,
    pub dictionary: Option<std::path::PathBuf>,
    pub config: Option<std::path::PathBuf>,
    /// Name/reading pairs (schema `readings:`); a tokenizer may learn word readings from them
    /// ([`morph::learn_readings`]). Whole-name matches are handled by [`Segmenter`]
    pub readings: Vec<Reading>,
}

/// Opens a tokenizer; runs on another thread while input is being set up
pub type TokenizerOpener = Box<dyn FnOnce() -> anyhow::Result<Box<dyn Tokenizer>> + Send>;

/// Inserts line-break hints into label text
pub struct Segmenter {
    tokenizer: Box<dyn Tokenizer>,
    /// Minimum chunk length in characters
    pub min_chars: usize,
    /// Romanization style (schema `romanize:`)
    pub style: romaji::Style,
    /// Names and readings from the reading dictionary (used as-is when the whole name matches)
    known: std::collections::HashMap<String, String>,
    /// Number of words learned from the reading dictionary and added to the analyzer
    learned: usize,
    /// Instance id, so the per-thread result cache can tell segmenters apart
    id: u64,
}

impl Segmenter {
    pub fn new(tokenizer: Box<dyn Tokenizer>) -> Self {
        Self {
            tokenizer,
            min_chars: 2,
            style: romaji::Style::default(),
            known: Default::default(),
            learned: 0,
            id: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
        }
    }

    /// With a reading dictionary: names it has are read as given
    pub fn with_readings(tokenizer: Box<dyn Tokenizer>, readings: &[Reading]) -> Self {
        let learned = tokenizer.learned_words();
        let mut s = Self::new(tokenizer);
        s.known = known_readings(readings);
        s.learned = learned;
        s
    }

    /// Builds from a Sudachi dictionary (SudachiDict V1 `system.dic`), an optional config
    /// (`sudachi.json`) and a reading dictionary (surface/reading pairs,
    /// [`SudachiTokenizer::with_readings`])
    #[cfg(feature = "sudachi")]
    pub fn sudachi(
        dictionary: &std::path::Path,
        config: Option<&std::path::Path>,
        readings: &[Reading],
    ) -> anyhow::Result<Self> {
        let tok = SudachiTokenizer::with_readings(dictionary, config, readings)?;
        Ok(Self::with_readings(Box::new(tok), readings))
    }

    /// Builds from a Lindera dictionary directory (IPADIC, UniDic, SudachiDict, ... as released
    /// by Lindera) and a reading dictionary ([`LinderaTokenizer::with_readings`])
    #[cfg(feature = "lindera")]
    pub fn lindera(dictionary: &std::path::Path, readings: &[Reading]) -> anyhow::Result<Self> {
        let tok = LinderaTokenizer::with_readings(dictionary, readings)?;
        Ok(Self::with_readings(Box::new(tok), readings))
    }

    /// Number of names in the reading dictionary, and of words learned from it
    pub fn readings_info(&self) -> (usize, usize) {
        (self.known.len(), self.learned)
    }

    /// The reading of `name` if the reading dictionary has the whole name
    pub fn known_reading(&self, name: &str) -> Option<&str> {
        self.known.get(name).map(String::as_str)
    }

    /// Romanizes a Japanese name ([`romanize`]). `reading` is a human-given kana reading; without
    /// it, the reading dictionary is used when it has the whole name.
    /// A reading is distributed over the word units; if that fails (or the reading has spaces and
    /// differs from the analyzer's), the reading is split into words at its spaces.
    /// Returns `None` if there is no kanji/kana, or a kanji has no known reading
    pub fn romanize(
        &self,
        name: &str,
        reading: Option<&str>,
        style: romaji::Style,
    ) -> Option<String> {
        if !name.chars().any(is_cjk) {
            return None;
        }
        let name = long_vowel_marks(&name.replace(ZWSP, ""));
        let units = self.refine_units(self.tokenizer.units(&name)?);
        let reading = reading.or_else(|| self.known_reading(&name)).filter(|r| {
            let r = romanize::normalize_reading(r);
            !r.is_empty()
                && r.chars()
                    .all(|c| romanize::is_kana(c) || c.is_ascii_alphanumeric())
        });
        if let Some(r) = reading {
            // A reading with spaces uses the analyzer's units only if it matches them exactly
            let spaced = r.contains(char::is_whitespace);
            if let Some((rs, differs)) = romanize::align(&units, r)
                && !(spaced && differs)
            {
                return romanize::layout(&units, &rs, style);
            }
            // Could not distribute: split the reading at its spaces
            let words: Vec<String> = r
                .split(|c: char| c.is_whitespace() || c == '・')
                .filter(|w| !w.is_empty())
                .map(|w| {
                    romanize::capitalize(&romaji::kana_to_romaji(
                        &romanize::normalize_reading(w),
                        style,
                    ))
                })
                .collect();
            return (!words.is_empty()).then(|| words.join(" "));
        }
        let readings: Vec<String> = units.iter().map(|u| u.reading.clone()).collect();
        romanize::layout(&units, &readings, style)
    }

    /// Adjusts analyzer units to how romanized words are joined:
    /// - split a trailing station suffix (eki) that the dictionary fused into one word
    ///   ("Sapporo Eki")
    /// - merge runs of hiragana-only units into one word ("Shikaoi")
    fn refine_units(&self, units: Vec<romanize::Unit>) -> Vec<romanize::Unit> {
        use romanize::{Unit, UnitKind};
        let boundary = romaji::BOUNDARY.to_string();
        let mut split: Vec<Unit> = Vec::with_capacity(units.len() + 1);
        let mut units = units.into_iter().peekable();
        while let Some(u) = units.next() {
            let reading = u.reading.replace(romaji::BOUNDARY, "");
            // Ward/town/village fused after a city or county suffix (-> "Chūō-ku")
            let after_admin = split.last().is_some_and(|p| {
                p.kind == UnitKind::Suffix
                    && ["市", "郡", "都", "道", "府", "県"].contains(&p.surface.as_str())
            });
            let admin = after_admin
                .then(|| {
                    [
                        ("区", "ク"),
                        ("町", "チョウ"),
                        ("町", "マチ"),
                        ("村", "ソン"),
                        ("村", "ムラ"),
                        ("市", "シ"),
                    ]
                    .into_iter()
                    .find_map(|(c, r)| {
                        let head = u.surface.strip_suffix(c).filter(|h| !h.is_empty())?;
                        let head_r = reading.strip_suffix(r).filter(|h| !h.is_empty())?;
                        Some((head, head_r, c, r))
                    })
                })
                .flatten();
            // Prefecture suffix (-> "Tōkyō-to"), only after 2+ characters (Kyōto stays one word)
            let prefecture = [("都", "ト"), ("府", "フ"), ("県", "ケン")]
                .into_iter()
                .find_map(|(c, r)| {
                    let head = u
                        .surface
                        .strip_suffix(c)
                        .filter(|h| h.chars().count() >= 2)?;
                    let head_r = reading.strip_suffix(r).filter(|h| !h.is_empty())?;
                    Some((head, head_r, c, r))
                });
            if u.kind == UnitKind::Word
                && let Some((head, head_r, c, r)) = admin.or(prefecture)
            {
                self.push_head(&mut split, head, head_r);
                split.push(Unit {
                    surface: c.into(),
                    reading: r.into(),
                    kind: UnitKind::Suffix,
                });
                continue;
            }
            let head = u.surface.strip_suffix('駅').filter(|h| !h.is_empty());
            let head_reading = reading
                .strip_suffix("エキ")
                .or_else(|| reading.strip_suffix("えき"))
                .filter(|r| !r.is_empty());
            match (u.kind, head, head_reading) {
                (UnitKind::Word, Some(head), Some(head_reading)) => {
                    self.push_head(&mut split, head, head_reading);
                    // "Ekimae" (station front) is one word
                    let mae = units.next_if(|n| n.surface == "前").is_some();
                    split.push(Unit {
                        surface: if mae { "駅前" } else { "駅" }.into(),
                        reading: if mae { "エキマエ" } else { "エキ" }.into(),
                        kind: UnitKind::Word,
                    });
                }
                _ => split.push(u),
            }
        }
        // Merge runs of hiragana-only units into one word: hiragana names missing from the
        // dictionary split finely and their head becomes a (lowercase) particle. A particle in the
        // middle keeps the split ("Kodomo no Kuni").
        let hiragana = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| matches!(c, 'ぁ'..='ゖ' | 'ー' | 'ゝ' | 'ゞ'))
        };
        let particle = |u: &Unit| {
            u.kind == UnitKind::Particle
                && ["の", "が", "と", "に", "へ", "を", "や", "は", "で"]
                    .contains(&u.surface.as_str())
        };
        let mut out: Vec<Unit> = Vec::with_capacity(split.len());
        let mut i = 0;
        while i < split.len() {
            let chunk_start = i == 0 || split[i - 1].kind == UnitKind::Break;
            // A chunk (between breaks) that is all hiragana is one word even with particles
            // ("Kurinosato")
            let chunk_end = (i..split.len())
                .find(|&k| split[k].kind == UnitKind::Break)
                .unwrap_or(split.len());
            let whole = chunk_start && split[i..chunk_end].iter().all(|u| hiragana(&u.surface));
            let mut j = i;
            while j < split.len()
                && hiragana(&split[j].surface)
                && split[j].kind != UnitKind::Break
                && (whole || !particle(&split[j]) || (j == i && chunk_start))
            {
                j += 1;
            }
            if j - i >= 2 {
                let run = &split[i..j];
                out.push(Unit {
                    surface: run.iter().map(|u| u.surface.as_str()).collect(),
                    reading: run
                        .iter()
                        .map(|u| u.reading.as_str())
                        .collect::<Vec<_>>()
                        .join(&boundary),
                    kind: UnitKind::Word,
                });
                i = j;
            } else {
                out.push(split[i].clone());
                i += 1;
            }
        }
        out
    }

    /// Appends a head split off a word. Re-analyzes it ("Shin-Sapporo"); keeps it as one word if
    /// the reading would change
    fn push_head(&self, out: &mut Vec<romanize::Unit>, head: &str, reading: &str) {
        let parts = self.tokenizer.units(head).filter(|ps| {
            let r: String = ps.iter().map(|p| p.reading.as_str()).collect();
            r.replace(romaji::BOUNDARY, "") == reading
        });
        match parts {
            Some(ps) => out.extend(ps),
            None => out.push(romanize::Unit {
                surface: head.to_string(),
                reading: reading.to_string(),
                kind: romanize::UnitKind::Word,
            }),
        }
    }

    /// Text with [`ZWSP`] at word boundaries. Unchanged if it has no kanji/kana or already has them
    pub fn segment<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if !text.chars().any(is_cjk) || text.contains(ZWSP) {
            return Cow::Borrowed(text);
        }
        // Road names etc. repeat a lot, so cache results per thread
        // (keyed by segmenter and min_chars; cleared when full)
        type Cache = (
            (u64, usize),
            std::collections::HashMap<Box<str>, Option<Box<str>>>,
        );
        thread_local! {
            static CACHE: std::cell::RefCell<Cache> = Default::default();
        }
        const CACHE_LIMIT: usize = 1 << 16;
        let me = (self.id, self.min_chars);
        let hit = CACHE.with_borrow(|(owner, map)| {
            if *owner == me {
                map.get(text).cloned()
            } else {
                None
            }
        });
        if let Some(hit) = hit {
            return match hit {
                Some(s) => Cow::Owned(s.into_string()),
                None => Cow::Borrowed(text),
            };
        }
        let out = self.segment_uncached(text);
        CACHE.with_borrow_mut(|(owner, map)| {
            if *owner != me || map.len() >= CACHE_LIMIT {
                map.clear();
                *owner = me;
            }
            let v = match &out {
                Cow::Owned(s) => Some(s.as_str().into()),
                Cow::Borrowed(_) => None,
            };
            map.insert(text.into(), v);
        });
        out
    }

    fn segment_uncached<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let tokens = self.tokenizer.tokens(text);
        let points = break_points(text, &tokens, self.min_chars);
        if points.is_empty() {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(text.len() + points.len() * ZWSP.len_utf8());
        let mut last = 0;
        for p in points {
            out.push_str(&text[last..p]);
            out.push(ZWSP);
            last = p;
        }
        out.push_str(&text[last..]);
        Cow::Owned(out)
    }
}

/// The most frequent reading for each name
fn known_readings(readings: &[Reading]) -> std::collections::HashMap<String, String> {
    use std::collections::HashMap;
    let mut votes: HashMap<&str, HashMap<&str, u32>> = HashMap::new();
    for (name, reading, count) in readings {
        *votes.entry(name).or_default().entry(reading).or_default() += count;
    }
    votes
        .into_iter()
        .filter_map(|(name, v)| {
            let (best, _) = v
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))?;
            Some((name.to_string(), best.to_string()))
        })
        .collect()
}

/// Kanji, kana, full-width symbols etc.: characters MapLibre may break between
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF       // Hangul Jamo
        | 0x2E80..=0x2FDF     // CJK radicals
        | 0x3000..=0x30FF     // CJK symbols, hiragana, katakana
        | 0x3100..=0x31FF
        | 0x3200..=0x9FFF     // enclosed characters, CJK unified ideographs
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7FF     // Hangul
        | 0xF900..=0xFAFF     // CJK compatibility ideographs
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF     // full-/half-width forms, half-width katakana
        | 0x20000..=0x3FFFF)
}

/// One-character words that attach to the following word (directions, up/down, new/old, ordinal)
const FORWARD: &str = "東西南北上下中新旧元第";

fn is_hiragana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{309F}' | 'ー')
}

/// Where to insert [`ZWSP`] (byte offsets, ascending): morpheme boundaries thinned for map labels
pub fn break_points(text: &str, tokens: &[Token], min_chars: usize) -> Vec<usize> {
    let mut cuts: Vec<usize> = Vec::new();
    let mut start = 0;
    for (i, w) in tokens.windows(2).enumerate() {
        let (l, r) = (w[0], w[1]);
        // A trailing number (e.g. exit number) joins the previous morpheme
        let trailing_number = r.kind == Kind::Number
            && tokens
                .get(i + 2)
                .is_none_or(|t| matches!(t.kind, Kind::Space | Kind::Close));
        let at = l.end;
        let lc = text[start..at].chars().next_back();
        let rc = text[at..r.end].chars().next();
        start = at;
        let (Some(lc), Some(rc)) = (lc, rc) else {
            continue;
        };
        let ok = !trailing_number
            && !matches!(
                l.kind,
                Kind::Space | Kind::Prefix | Kind::Open | Kind::Number | Kind::Particle
            )
            && !matches!(
                r.kind,
                Kind::Space | Kind::Suffix | Kind::Close | Kind::Symbol | Kind::Particle
            )
            && !lc.is_whitespace()
            && !rc.is_whitespace()
            && (is_cjk(lc) || is_cjk(rc))
            && !(is_hiragana(lc) && is_hiragana(rc));
        if ok {
            cuts.push(at);
        }
    }
    if min_chars <= 1 {
        return cuts;
    }
    // Remove short chunks: the first chunk and one-character direction-like chunks join the next
    // chunk, others join the previous one. Whitespace already allows a break, so a short part after
    // whitespace joins the next chunk and one before whitespace joins the previous chunk.
    let forward = |chunk: &str| {
        let mut cs = chunk.chars();
        matches!((cs.next(), cs.next()), (Some(c), None) if FORWARD.contains(c))
    };
    let len = |s: &str| s.chars().count();
    'fix: while !cuts.is_empty() {
        let mut bounds = Vec::with_capacity(cuts.len() + 2);
        bounds.push(0);
        bounds.extend(&cuts);
        bounds.push(text.len());
        // Chunk i is bounds[i]..bounds[i + 1]; cuts[i - 1] is its left cut, cuts[i] its right cut
        for i in 0..bounds.len() - 1 {
            let chunk = &text[bounds[i]..bounds[i + 1]];
            let (has_left, has_right) = (i > 0, i < cuts.len());
            if chunk.contains(char::is_whitespace) {
                let first = chunk.split(char::is_whitespace).next().unwrap_or("");
                let last = chunk.rsplit(char::is_whitespace).next().unwrap_or("");
                if has_left && len(first) < min_chars {
                    cuts.remove(i - 1);
                    continue 'fix;
                }
                if has_right && len(last) < min_chars {
                    cuts.remove(i);
                    continue 'fix;
                }
            } else if len(chunk) < min_chars {
                if !has_left || (has_right && forward(chunk)) {
                    cuts.remove(i);
                } else {
                    cuts.remove(i - 1);
                }
                continue 'fix;
            }
        }
        break;
    }
    cuts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Morphemes are separated by `|`; a leading character sets the kind (`^` prefix, `$` suffix,
    /// `~` particle, `#` number, `(` open, `)` close, `*` symbol, `_` space).
    /// Returns the text with `/` at break points
    fn run(spec: &str) -> String {
        let mut text = String::new();
        let mut tokens = Vec::new();
        for part in spec.split('|') {
            let (kind, s) = match part.chars().next() {
                Some('^') => (Kind::Prefix, &part[1..]),
                Some('$') => (Kind::Suffix, &part[1..]),
                Some('~') => (Kind::Particle, &part[1..]),
                Some('#') => (Kind::Number, &part[1..]),
                Some('(') if part.len() > 1 => (Kind::Open, &part[1..]),
                Some(')') if part.len() > 1 => (Kind::Close, &part[1..]),
                Some('*') => (Kind::Symbol, &part[1..]),
                Some('_') => (Kind::Space, " "),
                _ => (Kind::Word, part),
            };
            text.push_str(s);
            tokens.push(Token {
                end: text.len(),
                kind,
            });
        }
        let points = break_points(&text, &tokens, 2);
        let mut out = String::new();
        let mut last = 0;
        for p in points {
            out.push_str(&text[last..p]);
            out.push('/');
            last = p;
        }
        out.push_str(&text[last..]);
        out
    }

    #[test]
    fn picks_word_boundaries() {
        assert_eq!(run("札幌|共立|五輪|橋|病院"), "札幌/共立/五輪橋/病院");
        assert_eq!(run("新千歳空港"), "新千歳空港");
        // numbers and counters, one-character directions
        assert_eq!(run("北|#17|条|西|#7|丁目"), "北17条/西7丁目");
        assert_eq!(run("東十五条南|#七|丁目"), "東十五条南/七丁目");
        assert_eq!(run("昭和|^第|#6|街区|公園"), "昭和/第6街区/公園");
        // particles
        assert_eq!(run("辰五郎|~の|沢|林道"), "辰五郎の沢/林道");
        // hiragana pairs, one-character chunks
        assert_eq!(run("め|む|ろ|駅前|プラザ"), "めむろ/駅前/プラザ");
        assert_eq!(run("円|山手|保育園"), "円山手/保育園");
        // brackets, symbols, whitespace
        assert_eq!(
            run("ル|*・|シロシ|(（|アイヌ|文化|)）"),
            "ル・/シロシ/（アイヌ/文化）"
        );
        assert_eq!(run("菊水駅|_|出入口|#6"), "菊水駅 出入口6");
        // one character after whitespace joins the next chunk
        assert_eq!(run("民有林|林道|_|朱|太川|幌内"), "民有林/林道 朱太川/幌内");
        assert_eq!(run("国道|#5|号|線"), "国道/5号線");
        assert_eq!(run("富士|町|#六|丁目"), "富士町/六丁目");
        assert_eq!(run("#九|条|通|#十二|丁目"), "九条通/十二丁目");
        // no hints between alphanumerics
        assert_eq!(run("JR|北海道"), "JR/北海道");
        assert_eq!(run("Miru|_|Niseko"), "Miru Niseko");
        assert_eq!(run("第|#１|ペアリフト|_|((|No|#1"), "第１ペアリフト (No1");
    }

    struct Chars;
    impl Tokenizer for Chars {
        fn tokens(&self, text: &str) -> Vec<Token> {
            text.char_indices()
                .map(|(i, c)| Token {
                    end: i + c.len_utf8(),
                    kind: Kind::Word,
                })
                .collect()
        }
    }

    /// Analyzer returning fixed units per text ("surface/reading/kind" separated by spaces;
    /// kinds W S P ~ # _)
    struct Fixed(Vec<(&'static str, &'static str)>);
    impl Tokenizer for Fixed {
        fn tokens(&self, text: &str) -> Vec<Token> {
            vec![Token {
                end: text.len(),
                kind: Kind::Word,
            }]
        }
        fn units(&self, text: &str) -> Option<Vec<romanize::Unit>> {
            use romanize::{Unit, UnitKind};
            let spec = self.0.iter().find(|(t, _)| *t == text)?.1;
            Some(
                spec.split(' ')
                    .map(|u| {
                        let mut f = u.split('/');
                        let surface = f.next().unwrap().replace('_', " ");
                        let reading = f
                            .next()
                            .unwrap()
                            .replace('|', &romaji::BOUNDARY.to_string());
                        let kind = match f.next().unwrap() {
                            "S" => UnitKind::Suffix,
                            "P" => UnitKind::Prefix,
                            "~" => UnitKind::Particle,
                            "#" => UnitKind::Number,
                            "_" => UnitKind::Break,
                            _ => UnitKind::Word,
                        };
                        Unit {
                            surface,
                            reading,
                            kind,
                        }
                    })
                    .collect(),
            )
        }
    }

    #[test]
    fn romanize_splits_fused_station_and_ward_names() {
        let s = Segmenter::new(Box::new(Fixed(vec![
            ("札幌駅", "札幌駅/サッポロ|エキ/W"),
            ("札幌", "札幌/サッポロ/W"),
            ("新札幌駅", "新札幌駅/シンサッポロ|エキ/W"),
            ("新札幌", "新/シン/P 札幌/サッポロ/W"),
            ("長都駅前", "長都駅/オサツ|エキ/W 前/ゼン/S"),
            ("長都", "長都/オサツ/W"),
            (
                "札幌市中央区",
                "札幌/サッポロ/W 市/シ/S 中央区/チュウオウク/W",
            ),
            ("中央", "中央/チュウオウ/W"),
            (
                "東京都千代田区",
                "東京都/トウキョウト/W 千代田区/チヨダク/W",
            ),
            ("東京", "東京/トウキョウ/W"),
            ("千代田", "千代田/チヨダ/W"),
            ("京都", "京都/キョウト/W"),
            ("しかおい", "しか/シカ/~ おい/オイ/W"),
            (
                "道の駅 しかおい",
                "道の駅/ミチノエキ/W _/キゴウ/_ しか/シカ/~ おい/オイ/W",
            ),
            ("道の", "道/ミチ/W の/ノ/~"),
            (
                "ゆいまーる厚沢部",
                "ゆい/ユイ/W まー/マー/W る/ル/~ 厚沢部/アッサブ/W",
            ),
            ("こどもの国", "こども/コドモ/W の/ノ/~ 国/クニ/W"),
            ("くりのさと", "くり/クリ/W の/ノ/~ さと/サト/W"),
            ("森のさと", "森/モリ/W の/ノ/~ さと/サト/W"),
        ])));
        let r = |t: &str| s.romanize(t, None, romaji::Style::default()).unwrap();
        assert_eq!(r("札幌駅"), "Sapporo Eki");
        // the head is re-analyzed ("Shin" is a prefix)
        assert_eq!(r("新札幌駅"), "Shin-Sapporo Eki");
        // "Ekimae" is one word
        assert_eq!(r("長都駅前"), "Osatsu Ekimae");
        // ward after a city; prefecture suffix only after 2+ characters
        assert_eq!(r("札幌市中央区"), "Sapporo-shi Chūō-ku");
        assert_eq!(r("東京都千代田区"), "Tōkyō-to Chiyoda-ku");
        assert_eq!(r("京都"), "Kyōto");
        // a hiragana-only chunk is one word (its head is not treated as a particle)
        assert_eq!(r("しかおい"), "Shikaoi");
        assert_eq!(r("道の駅 しかおい"), "Michi no Eki Shikaoi");
        // a wave dash after kana is a long vowel
        assert_eq!(r("ゆいま～る厚沢部"), "Yuimāru Assabu");
        // a particle in the middle keeps the split
        assert_eq!(r("こどもの国"), "Kodomo no Kuni");
        assert_eq!(r("森のさと"), "Mori no Sato");
        // all hiragana is one word
        assert_eq!(r("くりのさと"), "Kurinosato");
    }

    #[test]
    fn segment_inserts_zwsp() {
        let mut s = Segmenter::new(Box::new(Chars));
        // one-character chunks join the previous one, leaving no breaks
        assert_eq!(s.segment("北海道札幌"), "北海道札幌");
        s.min_chars = 1;
        assert_eq!(s.segment("札幌"), "札\u{200B}幌");
        // no kanji/kana; already has hints
        assert!(matches!(s.segment("Sapporo"), Cow::Borrowed(_)));
        assert!(matches!(s.segment("北\u{200B}海道"), Cow::Borrowed(_)));
    }

    #[test]
    fn segment_results_are_remembered_per_segmenter() {
        let mut s = Segmenter::new(Box::new(Chars));
        s.min_chars = 1;
        assert_eq!(s.segment("札幌"), "札\u{200B}幌");
        // second call hits the cache
        assert_eq!(s.segment("札幌"), "札\u{200B}幌");
        // changing min_chars bypasses the cache
        s.min_chars = 2;
        assert_eq!(s.segment("札幌"), "札幌");
        // each segmenter has its own cache
        let mut t = Segmenter::new(Box::new(Fixed(vec![])));
        t.min_chars = 1;
        assert_eq!(t.segment("札幌"), "札幌");
        assert_eq!(s.segment("札幌"), "札幌");
        s.min_chars = 1;
        assert_eq!(s.segment("札幌"), "札\u{200B}幌");
        assert_eq!(t.segment("札幌"), "札幌");
    }
}
