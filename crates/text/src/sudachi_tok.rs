//! Morphological analysis with Sudachi (sudachi.rs, Apache-2.0, Works Applications)

use std::path::Path;

use anyhow::{Context, Result};
use sudachi::analysis::stateless_tokenizer::StatelessTokenizer;
use sudachi::analysis::{Mode, Tokenize};
use sudachi::config::Config;
use sudachi::dic::build::DictBuilder;
use sudachi::dic::dictionary::JapaneseDictionary;
use sudachi::dic::storage::{Storage, SudachiDicData};

use crate::morph::{
    dictionary_reading, learn_readings, push_unit, split_numbered, tokens_from_pos,
};
use crate::romanize::{Unit, UnitKind};
use crate::{Kind, Reading, Token, Tokenizer};

/// Sudachi tokenizer (split mode C: the longest units; an airport name is one word)
pub struct SudachiTokenizer {
    // `dict` borrows `_system`, so it must be dropped first (fields drop in declaration order)
    dict: JapaneseDictionary,
    _system: Option<memmap2::Mmap>,
    /// Number of words learned from the reading dictionary
    pub learned: usize,
}

impl SudachiTokenizer {
    /// Opens a system dictionary (SudachiDict V1 format, e.g.
    /// `sudachidict_core/resources/system.dic` in the PyPI `sudachidict_core` wheel). The file is
    /// mmapped, so opening is fast.
    ///
    /// `config` is a Sudachi config file (`sudachi.json`, e.g. for `userDict`); Sudachi's default
    /// config if omitted
    pub fn open(dictionary: &Path, config: Option<&Path>) -> Result<Self> {
        if !dictionary.is_file() {
            anyhow::bail!("Sudachi dictionary not found: {}", dictionary.display());
        }
        if let Some(c) = config
            && !c.is_file()
        {
            anyhow::bail!("Sudachi config not found: {}", c.display());
        }
        let cfg = Config::new(
            config.map(Path::to_path_buf),
            None,
            Some(dictionary.to_path_buf()),
        )
        .context("Sudachi config")?;
        let dict = JapaneseDictionary::from_cfg(&cfg).map_err(|e| {
            anyhow::anyhow!(
                "reading the Sudachi dictionary {}: {e} (use a V1 dictionary, e.g. system.dic in \
                 the sudachidict_core wheel; the zip files of SudachiDict are the old format)",
                dictionary.display()
            )
        })?;
        Ok(Self {
            dict,
            _system: None,
            learned: 0,
        })
    }

    /// Like [`open`](Self::open), plus word readings learned from a reading dictionary
    /// (name/reading pairs).
    ///
    /// Each name's reading is distributed over its words
    /// ([`romanize::align`](crate::romanize::align)), each word's reading is decided by majority
    /// vote, and only words whose reading differs from Sudachi's are added via a user dictionary
    /// built on the fly (e.g. learning "Ōdōri" from "Ōdōri Kōen"). User entries beat system
    /// entries with the same surface, so other names containing the word benefit too. Whole names
    /// are not added (that would lose word breaks)
    pub fn with_readings(
        dictionary: &Path,
        config: Option<&Path>,
        readings: &[Reading],
    ) -> Result<Self> {
        let base = Self::open(dictionary, config)?;
        if readings.is_empty() {
            return Ok(base);
        }
        let words = base.learn(readings);
        if words.is_empty() {
            return Ok(base);
        }
        let user = base.user_dictionary(&words)?;
        let cfg = Config::new(
            config.map(Path::to_path_buf),
            None,
            Some(dictionary.to_path_buf()),
        )
        .context("Sudachi config")?;
        drop(base);
        let file = std::fs::File::open(dictionary)
            .with_context(|| format!("opening {}", dictionary.display()))?;
        // SAFETY: the dictionary file is read-only and not modified while running (sudachi.rs
        // mmaps it the same way)
        let map = unsafe { memmap2::Mmap::map(&file)? };
        // SAFETY: `map` is stored in `self._system` and dropped after `dict`
        let system: &'static [u8] =
            unsafe { std::mem::transmute::<&[u8], &'static [u8]>(&map[..]) };
        let mut data = SudachiDicData::new(Storage::Borrowed(system));
        data.add_user(Storage::Owned(user));
        let dict = JapaneseDictionary::from_cfg_storage(&cfg, data)
            .map_err(|e| anyhow::anyhow!("Sudachi with the reading dictionary: {e}"))?;
        Ok(Self {
            dict,
            _system: Some(map),
            learned: words.len(),
        })
    }

    /// Learns per-word readings from name/reading pairs. Returns only words whose reading differs
    /// from Sudachi's
    fn learn(&self, readings: &[Reading]) -> Vec<Reading> {
        learn_readings(|name| self.units(name), readings)
    }

    /// Builds a Sudachi user dictionary from the learned readings
    fn user_dictionary(&self, readings: &[Reading]) -> Result<Vec<u8>> {
        let tok = StatelessTokenizer::new(&self.dict);
        let lexicon = self.dict.lexicon();
        // Use the connection ids of a system-dictionary place name
        let ms = tok
            .tokenize("札幌", Mode::C, false)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let (left, right, base_cost) = lexicon.get_word_param(ms.get(0).word_id());
        let mut csv = String::from(
            "index_form,left_id,right_id,cost,headword,pos1,pos2,pos3,pos4,pos5,pos6,reading_form,\
             normalized_form,dictionary_form,mode,split_a,split_b,word_structure,synonym_groups\n",
        );
        let mut seen = std::collections::HashSet::new();
        for (surface, reading, _) in readings {
            let Some(reading) = dictionary_reading(surface, reading) else {
                continue;
            };
            if !seen.insert(surface.as_str()) {
                continue;
            }
            // Cheaper (preferred) than system entries with the same surface
            let cost = lexicon
                .lookup(surface.as_bytes(), 0)
                .filter(|e| e.end == surface.len())
                .map(|e| lexicon.get_word_param(e.word_id).2)
                .min()
                .map_or(base_cost, |c| c.min(base_cost))
                .saturating_sub(1);
            csv.push_str(&format!(
                "{surface},{left},{right},{cost},{surface},名詞,固有名詞,地名,一般,*,*,{reading},{surface},,A,,,,\n"
            ));
        }
        let mut b = DictBuilder::new_user(&self.dict);
        b.read_lexicon(csv.as_bytes())
            .map_err(|e| anyhow::anyhow!("building the reading dictionary: {e}"))?;
        b.resolve()
            .map_err(|e| anyhow::anyhow!("building the reading dictionary: {e}"))?;
        let mut out = Vec::new();
        b.compile(&mut out)
            .map_err(|e| anyhow::anyhow!("building the reading dictionary: {e}"))?;
        Ok(out)
    }
}

impl Tokenizer for SudachiTokenizer {
    fn tokens(&self, text: &str) -> Vec<Token> {
        let tok = StatelessTokenizer::new(&self.dict);
        let Ok(ms) = tok.tokenize(text, Mode::C, false) else {
            return vec![Token {
                end: text.len(),
                kind: Kind::Word,
            }];
        };
        let grammar = self.dict.grammar();
        tokens_from_pos(
            text,
            ms.iter()
                .map(|m| (m.end(), grammar.pos_components(m.part_of_speech_id()))),
        )
    }

    fn learned_words(&self) -> usize {
        self.learned
    }

    /// Splits mode-C words into mode B (an airport name -> prefix, place, "airport"). A proper noun
    /// followed by city/ward/town/village/county, and numbers with counters, are split into mode-A
    /// units ("Sapporo-shi", "4-chōme"). Other words get mode-A boundary marks in their readings
    /// (so long vowels are not formed across them)
    fn units(&self, text: &str) -> Option<Vec<Unit>> {
        let tok = StatelessTokenizer::new(&self.dict);
        let ms = tok.tokenize(text, Mode::C, false).ok()?;
        let mut out: Vec<Unit> = Vec::with_capacity(ms.len() * 2);
        let mut bs = ms.empty_clone();
        let mut as_ = ms.empty_clone();
        let push = push_unit;
        for i in 0..ms.len() {
            let split = ms.split_into(Mode::B, i, &mut bs).unwrap_or(false);
            let n = if split { bs.len() } else { 1 };
            for j in 0..n {
                let m = if split { bs.get(j) } else { ms.get(i) };
                let surface = m.surface().to_string();
                let reading = m.reading_form().to_string();
                let pos = m.part_of_speech().to_vec();
                // mode-A units
                let list = if split { &bs } else { &ms };
                let idx = if split { j } else { i };
                let parts: Vec<(String, String, Vec<String>)> =
                    if list.split_into(Mode::A, idx, &mut as_).unwrap_or(false) && as_.len() >= 2 {
                        (0..as_.len())
                            .map(|k| {
                                let a = as_.get(k);
                                (
                                    a.surface().to_string(),
                                    a.reading_form().to_string(),
                                    a.part_of_speech().to_vec(),
                                )
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                // Cut the mode-B reading by the mode-A reading lengths (lengths usually survive
                // reading changes)
                let whole: Vec<char> = reading.chars().collect();
                let lens: Vec<usize> = parts.iter().map(|p| p.1.chars().count()).collect();
                if parts.len() < 2 || lens.iter().sum::<usize>() != whole.len() {
                    push(&mut out, &surface, &reading, &pos);
                    continue;
                }
                let mut at = 0;
                let slices: Vec<String> = lens
                    .iter()
                    .map(|l| {
                        let r: String = whole[at..at + l].iter().collect();
                        at += l;
                        r
                    })
                    .collect();
                let p = |k: usize, i: usize| parts[k].2.get(i).map(String::as_str).unwrap_or("");
                // proper noun + city/ward/town/village/county
                let admin = parts.len() == 2
                    && p(0, 1) == "固有名詞"
                    && ["市", "区", "町", "村", "郡"].contains(&parts[1].0.as_str());
                // number + counter
                let numeric = (0..parts.len() - 1).any(|k| {
                    p(k, 1) == "数詞" && (p(k + 1, 2) == "助数詞可能" || p(k + 1, 0) == "接尾辞")
                });
                if admin || numeric {
                    for (k, (s, _, ps)) in parts.iter().enumerate() {
                        push(
                            &mut out,
                            s,
                            &slices[k],
                            if admin && k == 0 { &pos } else { ps },
                        );
                        if admin && k == 1 {
                            out.last_mut().unwrap().kind = UnitKind::Suffix;
                        }
                    }
                } else {
                    // Keep one word; mark morpheme boundaries in the reading (for long vowels)
                    let joined = slices.join(&crate::romaji::BOUNDARY.to_string());
                    push(&mut out, &surface, &joined, &pos);
                }
            }
        }
        Some(split_numbered(out, |head| {
            let tok = StatelessTokenizer::new(&self.dict);
            tok.tokenize(head, Mode::C, false).ok().map(|ms| {
                ms.iter()
                    .map(|m| m.reading_form().to_string())
                    .collect::<String>()
            })
        }))
    }
}

/// Builds a tiny dictionary and config for tests (also used by other crates' tests)
#[doc(hidden)]
pub mod test_support {
    use std::path::{Path, PathBuf};

    use sudachi::dic::build::DictBuilder;

    /// Unknown words become one-character nouns (MeCab-style OOV handling needs POS and
    /// connection ids, so it is not used)
    const CONFIG: &str = r#"{
        "characterDefinitionFile": "char.def",
        "oovProviderPlugin": [
            {"class": "com.worksap.nlp.sudachi.SimpleOovPlugin",
             "oovPOS": ["名詞", "普通名詞", "一般", "*", "*", "*"],
             "leftId": 0, "rightId": 0, "cost": 30000}
        ]
    }"#;

    /// Writes system.dic and sudachi.json into `dir` and returns their paths. Words include
    /// Sapporo, an airport name, chūō, byōin, eki (suffix), no (particle), 17 (numeral), jō
    /// (suffix), dai (prefix) and Ōdōri (deliberately read "Daitsū"); all connection costs are 0
    pub fn tiny_dictionary(dir: &Path) -> (PathBuf, PathBuf) {
        let mut b = DictBuilder::new_system();
        b.read_conn(&b"1 1\n0 0 0\n"[..]).unwrap();
        let header = "index_form,left_id,right_id,cost,headword,pos_id,reading_form,normalized_form,\
                      dictionary_form,mode,split_a,split_b,word_structure,synonym_groups\n";
        let pos = "0,名詞,固有名詞,地名,一般,*,*\n1,名詞,普通名詞,一般,*,*,*\n2,接尾辞,名詞的,一般,*,*,*\n\
                   3,助詞,格助詞,*,*,*,*\n4,名詞,数詞,*,*,*,*\n5,接頭辞,*,*,*,*,*\n";
        b.read_pos(pos.as_bytes()).unwrap();
        let words = [
            ("札幌", 0, "サッポロ"),
            ("新千歳空港", 0, "シンチトセクウコウ"),
            ("千歳", 0, "チトセ"),
            ("空港", 1, "クウコウ"),
            ("駅", 2, "エキ"),
            ("病院", 1, "ビョウイン"),
            ("中央", 1, "チュウオウ"),
            ("区", 2, "ク"),
            ("の", 3, "ノ"),
            ("沢", 1, "サワ"),
            ("十七", 4, "ジュウナナ"),
            ("条", 2, "ジョウ"),
            ("第", 5, "ダイ"),
            ("大通", 1, "ダイツウ"),
            ("公園", 1, "コウエン"),
        ];
        let mut lex = String::from(header);
        for (w, pos, r) in words {
            lex.push_str(&format!("{w},0,0,1000,{w},{pos},{r},{w},,C,,,,\n"));
        }
        b.read_lexicon(lex.as_bytes()).unwrap();
        b.resolve().unwrap();
        let dic = dir.join("system.dic");
        let mut f = std::io::BufWriter::new(std::fs::File::create(&dic).unwrap());
        b.compile(&mut f).unwrap();
        drop(f);
        let cfg = dir.join("sudachi.json");
        std::fs::write(&cfg, CONFIG).unwrap();
        (dic, cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Segmenter;

    #[test]
    fn sudachi_segments_names() {
        let dir = tempfile::tempdir().unwrap();
        let (dic, cfg) = test_support::tiny_dictionary(dir.path());
        let s = Segmenter::sudachi(&dic, Some(&cfg), &[]).unwrap();
        let seg = |t: &str| s.segment(t).replace('\u{200B}', "/");
        assert_eq!(seg("新千歳空港"), "新千歳空港");
        assert_eq!(seg("札幌中央病院"), "札幌/中央/病院");
        assert_eq!(seg("札幌駅"), "札幌駅");
        assert_eq!(seg("札幌の沢病院"), "札幌の沢/病院");
        assert_eq!(seg("第十七条病院"), "第十七条/病院");
        assert_eq!(seg("Sapporo"), "Sapporo");

        assert!(SudachiTokenizer::open(&dir.path().join("none.dic"), None).is_err());
        assert!(SudachiTokenizer::open(&dic, Some(&dir.path().join("none.json"))).is_err());
        // An old-format file (here just a broken one) gives a helpful error
        std::fs::write(dir.path().join("bad.dic"), b"not a dictionary").unwrap();
        let e = SudachiTokenizer::open(&dir.path().join("bad.dic"), None)
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("V1 dictionary"), "{e:#}");
    }

    #[test]
    fn sudachi_romanizes_names() {
        use crate::romaji::{LongVowel, Style};
        let dir = tempfile::tempdir().unwrap();
        let (dic, cfg) = test_support::tiny_dictionary(dir.path());
        let s = Segmenter::sudachi(&dic, Some(&cfg), &[]).unwrap();
        let st = Style::default();
        let r = |t: &str, h: Option<&str>| s.romanize(t, h, st);
        assert_eq!(r("札幌中央病院", None).unwrap(), "Sapporo Chūō Byōin");
        assert_eq!(r("札幌の沢", None).unwrap(), "Sapporo no Sawa");
        assert_eq!(r("第十七条", None).unwrap(), "Dai-17-jō");
        assert_eq!(r("札幌駅 (2)", None).unwrap(), "Sapporo-eki (2)");
        assert_eq!(r("Sapporo", None), None);
        // the dictionary reading is wrong (Daitsū)
        assert_eq!(r("大通公園", None).unwrap(), "Daitsū Kōen");
        // a human reading is distributed over the words
        assert_eq!(
            r("大通公園", Some("おおどおりこうえん")).unwrap(),
            "Ōdōri Kōen"
        );
        assert_eq!(
            r("大通公園", Some("オオドオリ コウエン")).unwrap(),
            "Ōdōri Kōen"
        );
        // if it cannot be distributed, split at the reading's spaces
        assert_eq!(r("札幌", Some("さっぽろ えき")).unwrap(), "Sapporo Eki");
        let omit = Style {
            long: LongVowel::Omit,
            traditional: false,
        };
        assert_eq!(
            s.romanize("大通公園", Some("おおどおりこうえん"), omit)
                .unwrap(),
            "Odori Koen"
        );

        // the reading dictionary fixes readings (also inside compounds)
        let readings = [("大通".to_string(), "おおどおり".to_string(), 1)];
        let s = Segmenter::sudachi(&dic, Some(&cfg), &readings).unwrap();
        assert_eq!(s.romanize("大通公園", None, st).unwrap(), "Ōdōri Kōen");
        assert_eq!(s.segment("大通公園").replace('\u{200B}', "/"), "大通/公園");
    }
}
