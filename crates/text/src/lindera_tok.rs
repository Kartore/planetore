//! Morphological analysis with Lindera (MIT) and a dictionary released by Lindera (IPADIC, UniDic,
//! SudachiDict, ...), loaded from its directory at runtime

use std::borrow::Cow;
use std::path::Path;

use anyhow::{Context, Result};
use lindera::dictionary::{Dictionary, DictionaryBuilder, UserDictionary, load_fs_dictionary};
use lindera::mode::Mode;
use lindera::segmenter::Segmenter as Inner;

use crate::morph::{
    dictionary_reading, ipadic_pos, learn_readings, push_unit, split_numbered, tokens_from_pos,
};
use crate::romanize::Unit;
use crate::{Kind, Reading, Token, Tokenizer};

/// Lindera tokenizer (normal mode). Parts of speech are read in UniDic style, IPADIC's mapped
/// to it ([`ipadic_pos`])
pub struct LinderaTokenizer {
    seg: Inner,
    /// IPADIC-style parts of speech (ipadic, ipadic-neologd)
    ipadic: bool,
    /// Number of words learned from the reading dictionary
    pub learned: usize,
}

/// A morpheme with the fields romanization needs
struct Morpheme {
    surface: String,
    end: usize,
    reading: String,
    pos: Vec<String>,
}

fn is_digits(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_digit() || ('０'..='９').contains(&c))
}

fn is_number(m: &Morpheme) -> bool {
    m.pos.first().is_some_and(|p| p == "名詞") && m.pos.get(1).is_some_and(|p| p == "数詞")
}

impl LinderaTokenizer {
    /// Opens a dictionary directory (the unpacked `lindera-<name>-<version>.zip` of a Lindera
    /// release, with `metadata.json`). Large files are mmapped
    pub fn open(dictionary: &Path) -> Result<Self> {
        let dict = Self::load(dictionary)?;
        Ok(Self::with_dictionary(dict, None))
    }

    /// Like [`open`](Self::open), plus word readings learned from a reading dictionary
    /// ([`learn_readings`]), added as a user dictionary built on the fly. Each entry copies the
    /// fields of the dictionary's entry for 札幌 (a place name), with the surface and reading
    /// replaced
    pub fn with_readings(dictionary: &Path, readings: &[Reading]) -> Result<Self> {
        let base = Self::open(dictionary)?;
        if readings.is_empty() {
            return Ok(base);
        }
        let words = learn_readings(|name| base.units(name), readings);
        let Some(user) = base.user_dictionary(&words)? else {
            return Ok(base);
        };
        let dict = base.seg.dictionary.clone();
        let mut t = Self::with_dictionary(dict, Some(user));
        t.learned = words.len();
        Ok(t)
    }

    fn load(dictionary: &Path) -> Result<Dictionary> {
        if !dictionary.join("metadata.json").is_file() {
            anyhow::bail!(
                "Lindera dictionary not found: {} (give the directory of an unpacked Lindera \
                 dictionary release, with metadata.json)",
                dictionary.display()
            );
        }
        load_fs_dictionary(dictionary)
            .map_err(|e| anyhow::anyhow!("{e}"))
            .with_context(|| format!("reading the Lindera dictionary {}", dictionary.display()))
    }

    fn with_dictionary(dict: Dictionary, user: Option<UserDictionary>) -> Self {
        let ipadic = dict.metadata.name.contains("ipadic");
        Self {
            seg: Inner::new(Mode::Normal, dict, user).keep_whitespace(true),
            ipadic,
            learned: 0,
        }
    }

    /// Builds a user dictionary from the learned readings; `None` if there is nothing to add or
    /// the dictionary has no 札幌 to copy
    fn user_dictionary(&self, words: &[Reading]) -> Result<Option<UserDictionary>> {
        let dict = &self.seg.dictionary;
        let Some(e) = dict
            .prefix_dictionary
            .find_surface("札幌")
            .into_iter()
            .min_by_key(|e| e.word_cost())
        else {
            return Ok(None);
        };
        // Context ids are written in the dictionary's original id space
        let (mut left, mut right) = (e.left_id() as u16, e.right_id() as u16);
        if let Some(map) = &dict.metadata.context_id_map {
            let original =
                |perm: &[u16], id: u16| perm.iter().position(|&x| x == id).map_or(id, |i| i as u16);
            left = original(&map.left, left);
            right = original(&map.right, right);
        }
        let base_cost = e.word_cost();
        let details: Vec<String> = dict
            .word_details(e.word_id().id() as usize)
            .into_iter()
            .map(String::from)
            .collect();
        let quote = |s: &str| {
            if s.contains([',', '"']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        };
        let mut csv = String::new();
        let mut seen = std::collections::HashSet::new();
        for (surface, reading, _) in words {
            let Some(reading) = dictionary_reading(surface, reading) else {
                continue;
            };
            if !seen.insert(surface.as_str()) {
                continue;
            }
            // Cheaper (preferred) than system entries with the same surface
            let cost = dict
                .prefix_dictionary
                .find_surface(surface)
                .iter()
                .map(|e| e.word_cost())
                .min()
                .map_or(base_cost, |c| c.min(base_cost))
                .saturating_sub(1);
            let fields: Vec<String> = details
                .iter()
                .map(|f| match f.as_str() {
                    "札幌" => quote(surface),
                    "サッポロ" => reading.clone(),
                    o => quote(o),
                })
                .collect();
            csv.push_str(&format!(
                "{},{left},{right},{cost},{}\n",
                quote(surface),
                fields.join(",")
            ));
        }
        if csv.is_empty() {
            return Ok(None);
        }
        let user = DictionaryBuilder::new((*dict.metadata).clone())
            .with_system_matrix(&dict.connection_cost_matrix)
            .build_user_dict_from_reader(csv.as_bytes())
            .map_err(|e| anyhow::anyhow!("building the reading dictionary: {e}"))?;
        Ok(Some(user))
    }

    /// Morphemes with UniDic-style parts of speech; runs of digits or of numerals are joined
    /// (Lindera splits "49" into "4" and "9", and "十二" into "十" and "二")
    fn morphemes(&self, text: &str) -> Option<Vec<Morpheme>> {
        let tokens = self.seg.segment(Cow::Borrowed(text)).ok()?;
        let mut out: Vec<Morpheme> = Vec::with_capacity(tokens.len());
        for mut t in tokens {
            let end = t.byte_end;
            let surface = t.surface.to_string();
            let mut get = |f: &str| t.get(f).filter(|v| *v != "*").unwrap_or("").to_string();
            let mut pos = vec![
                get("part_of_speech"),
                get("part_of_speech_subcategory_1"),
                get("part_of_speech_subcategory_2"),
                get("part_of_speech_subcategory_3"),
            ];
            let mut reading = get("reading");
            if self.ipadic {
                pos = ipadic_pos(pos);
            }
            if is_digits(&surface) {
                pos = vec!["名詞".into(), "数詞".into(), String::new(), String::new()];
            } else if !surface.is_empty()
                && surface
                    .chars()
                    .all(|c| !c.is_alphanumeric() && !c.is_whitespace())
            {
                // Without Sudachi's input normalization, full-width symbols are unknown nouns
                let sub = if surface.chars().all(|c| "（(「『【［[｛{〔〈《".contains(c)) {
                    "括弧開"
                } else if surface.chars().all(|c| "）)」』】］]｝}〕〉》".contains(c)) {
                    "括弧閉"
                } else {
                    "一般"
                };
                pos = vec!["補助記号".into(), sub.into(), String::new(), String::new()];
            }
            if reading.is_empty() {
                reading.clone_from(&surface);
            }
            let m = Morpheme {
                surface,
                end,
                reading,
                pos,
            };
            if let Some(last) = out.last_mut()
                && is_number(last)
                && is_number(&m)
                && is_digits(&last.surface) == is_digits(&m.surface)
            {
                last.surface.push_str(&m.surface);
                last.reading.push_str(&m.reading);
                last.end = m.end;
                continue;
            }
            out.push(m);
        }
        Some(out)
    }
}

impl Tokenizer for LinderaTokenizer {
    fn tokens(&self, text: &str) -> Vec<Token> {
        let Some(ms) = self.morphemes(text) else {
            return vec![Token {
                end: text.len(),
                kind: Kind::Word,
            }];
        };
        tokens_from_pos(text, ms.iter().map(|m| (m.end, &m.pos[..])))
    }

    fn units(&self, text: &str) -> Option<Vec<Unit>> {
        let ms = self.morphemes(text)?;
        let mut out: Vec<Unit> = Vec::with_capacity(ms.len());
        for m in &ms {
            push_unit(&mut out, &m.surface, &m.reading, &m.pos);
        }
        Some(split_numbered(out, |head| {
            self.morphemes(head)
                .map(|ms| ms.iter().map(|m| m.reading.as_str()).collect())
        }))
    }

    fn learned_words(&self) -> usize {
        self.learned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Segmenter;

    /// Builds a tiny IPADIC-style dictionary (all connection costs 0)
    fn tiny_dictionary(dir: &Path) -> std::path::PathBuf {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let fields = [
            "surface",
            "left_context_id",
            "right_context_id",
            "cost",
            "part_of_speech",
            "part_of_speech_subcategory_1",
            "part_of_speech_subcategory_2",
            "part_of_speech_subcategory_3",
            "conjugation_type",
            "conjugation_form",
            "base_form",
            "reading",
            "pronunciation",
        ];
        let metadata = serde_json::json!({
            "name": "tiny-ipadic",
            "encoding": "UTF-8",
            "default_word_cost": -10000,
            "default_left_context_id": 0,
            "default_right_context_id": 0,
            "default_field_value": "*",
            "flexible_csv": true,
            "skip_invalid_cost_or_id": false,
            "dictionary_schema": {"fields": fields},
            "user_dictionary_schema": {"fields": ["surface", "part_of_speech", "reading"]},
        });
        std::fs::write(src.join("matrix.def"), "2 2\n0 0 0\n0 1 0\n1 0 0\n1 1 0\n").unwrap();
        std::fs::write(
            src.join("char.def"),
            "DEFAULT 0 1 0\nSPACE 0 1 0\nKANJI 0 0 2\n0x0020 SPACE\n0x4E00..0x9FFF KANJI\n",
        )
        .unwrap();
        std::fs::write(
            src.join("unk.def"),
            "DEFAULT,1,1,10000,名詞,一般,*,*,*,*,*\n\
             SPACE,1,1,10000,記号,空白,*,*,*,*,*\n\
             KANJI,1,1,10000,名詞,一般,*,*,*,*,*\n",
        )
        .unwrap();
        let words = [
            ("札幌", "名詞,固有名詞,地域,一般", "サッポロ"),
            ("空港", "名詞,一般,*,*", "クウコウ"),
            ("新", "接頭詞,名詞接続,*,*", "シン"),
            ("大通", "名詞,一般,*,*", "ダイツウ"),
            ("公園", "名詞,一般,*,*", "コウエン"),
            ("十", "名詞,数,*,*", "ジュウ"),
            ("二", "名詞,数,*,*", "ニ"),
            ("条", "名詞,接尾,助数詞,*", "ジョウ"),
        ];
        let lex: String = words
            .iter()
            .map(|(s, p, r)| format!("{s},1,1,1000,{p},*,*,{s},{r},{r}\n"))
            .collect();
        std::fs::write(src.join("lex.csv"), lex).unwrap();
        let out = dir.join("dict");
        DictionaryBuilder::new(serde_json::from_value(metadata).unwrap())
            .build_dictionary(&src, &out)
            .unwrap();
        out
    }

    #[test]
    fn segments_and_romanizes() {
        let dir = tempfile::tempdir().unwrap();
        let dict = tiny_dictionary(dir.path());
        let s = Segmenter::lindera(&dict, &[]).unwrap();
        // A prefix joins the next word
        assert_eq!(s.segment("新札幌空港"), "新札幌\u{200B}空港");
        assert_eq!(
            s.romanize("札幌空港", None, s.style).as_deref(),
            Some("Sapporo Kūkō")
        );
        // Numerals are joined, and the counter after them is a suffix
        let t = LinderaTokenizer::open(&dict).unwrap();
        let units = t.units("十二条").unwrap();
        assert_eq!(units.len(), 2, "{units:?}");
        assert_eq!(units[0].surface, "十二");
        assert_eq!(units[0].kind, crate::romanize::UnitKind::Number);
        assert_eq!(units[1].kind, crate::romanize::UnitKind::Suffix);
        assert!(LinderaTokenizer::open(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn learns_readings() {
        let dir = tempfile::tempdir().unwrap();
        let dict = tiny_dictionary(dir.path());
        let readings = vec![("大通公園".to_string(), "おおどおりこうえん".to_string(), 3)];
        let s = Segmenter::lindera(&dict, &readings).unwrap();
        assert_eq!(s.readings_info(), (1, 1));
        assert_eq!(s.romanize("大通", None, s.style).as_deref(), Some("Ōdōri"));
        let plain = Segmenter::lindera(&dict, &[]).unwrap();
        assert_eq!(
            plain.romanize("大通", None, plain.style).as_deref(),
            Some("Daitsū")
        );
    }
}
