//! Transliteration of non-Latin names (Cyrillic, Greek, Hangul, Georgian, Armenian).
//!
//! OpenMapTiles name:latin falls back to a mechanical transliteration of name when no Latin name
//! (name:en etc.) exists (Planetiler uses ICU Any-Latin). Here national/UN systems that read well
//! on map labels are used.
//!
//! - Cyrillic: language guessed from letters. Ukrainian (і ї є ґ) uses the 2010 government system,
//!   Serbian (ђ ћ љ њ џ) Serbian Latin, Macedonian (ѓ ќ ѕ) the government system, and everything
//!   else Russian BGN/PCGN without diacritics (Южно-Сахалинск -> Yuzhno-Sakhalinsk)
//! - Greek: ELOT 743 (Θεσσαλονίκη -> Thessaloniki)
//! - Hangul: Revised Romanization of Korean (2000), including liaison, nasalization and
//!   lateralization
//! - Georgian: 2002 government system (no ' for ejectives)
//! - Armenian: BGN/PCGN (no ')
//!
//! Names containing scripts not handled here (Han, kana, Arabic, ...) are not transliterated
//! (`None`).

/// Transliterates a name. `None` if it has no letters of a handled script or contains letters of
/// an unhandled one.
pub fn transliterate(s: &str) -> Option<String> {
    let mut any = false;
    for c in s.chars() {
        if script(c) != Script::Other {
            any = true;
        } else if c.is_alphabetic()
            && !crate::names::contains_only_latin(Some(c.encode_utf8(&mut [0; 4])))
        {
            return None;
        }
    }
    if !any {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    let cyr = CyrillicLang::detect(&chars);
    let mut out = String::with_capacity(s.len() * 2);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let n = match script(c) {
            Script::Cyrillic => cyrillic(&chars, i, cyr, &mut out),
            Script::Greek => greek(&chars, i, &mut out),
            Script::Hangul => hangul(&chars, i, &mut out),
            Script::Georgian => georgian(&chars, i, &mut out),
            Script::Armenian => armenian(&chars, i, &mut out),
            Script::Other => {
                out.push(c);
                1
            }
        };
        i += n;
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Cyrillic,
    Greek,
    Hangul,
    Georgian,
    Armenian,
    Other,
}

fn script(c: char) -> Script {
    match c as u32 {
        0x0400..=0x052F => Script::Cyrillic,
        0x0370..=0x03FF | 0x1F00..=0x1FFF => Script::Greek,
        0xAC00..=0xD7A3 => Script::Hangul,
        0x10A0..=0x10FF | 0x1C90..=0x1CBF => Script::Georgian,
        0x0531..=0x0587 => Script::Armenian,
        _ => Script::Other,
    }
}

/// Whether `i` starts a word (preceded by a non-letter; apostrophes as in Ukrainian count as
/// inside a word).
fn word_start(chars: &[char], i: usize) -> bool {
    let mut j = i;
    while j > 0 {
        let p = chars[j - 1];
        if is_apostrophe(p) && j >= 2 && chars[j - 2].is_alphabetic() {
            j -= 1;
            continue;
        }
        return !p.is_alphabetic();
    }
    true
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}' | '\u{02BC}')
}

/// Appends transliterated `s` matching the case of the source letter. If the next letter is also
/// uppercase (ЖД) or it sits between uppercase letters, all of `s` is uppercased; otherwise only
/// its first letter.
fn push_cased(out: &mut String, s: &str, chars: &[char], i: usize, len: usize) {
    let c = chars[i];
    if !c.is_uppercase() {
        out.push_str(s);
        return;
    }
    let next = chars.get(i + len);
    let prev = i.checked_sub(1).map(|p| chars[p]);
    let all = next.is_some_and(|n| n.is_uppercase())
        || (prev.is_some_and(|p| p.is_uppercase()) && !next.is_some_and(|n| n.is_lowercase()));
    if all {
        out.push_str(&s.to_uppercase());
    } else {
        push_capitalized(out, s);
    }
}

fn push_capitalized(out: &mut String, s: &str) {
    let mut it = s.chars();
    if let Some(f) = it.next() {
        out.extend(f.to_uppercase());
        out.push_str(it.as_str());
    }
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

// ---- Cyrillic ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CyrillicLang {
    Russian,
    Ukrainian,
    Serbian,
    Macedonian,
}

impl CyrillicLang {
    fn detect(chars: &[char]) -> Self {
        let has = |set: &str| chars.iter().any(|c| set.contains(lower(*c)));
        // An apostrophe inside a word (П'ятихатки) is Ukrainian/Belarusian spelling (Russian uses ъ).
        let apostrophe = chars.windows(3).any(|w| {
            is_apostrophe(w[1])
                && script(w[0]) == Script::Cyrillic
                && script(w[2]) == Script::Cyrillic
        });
        if has("ѓќѕ") {
            CyrillicLang::Macedonian
        } else if has("ђћџљњ") {
            CyrillicLang::Serbian
        } else if has("їєґ") || ((has("і") || apostrophe) && !has("ўәғқңөұүһыэъё"))
        {
            CyrillicLang::Ukrainian
        } else {
            CyrillicLang::Russian
        }
    }
}

const RU_VOWELS: &str = "аеёиоуыэюяіїєөүәұ";

fn cyrillic(chars: &[char], i: usize, lang: CyrillicLang, out: &mut String) -> usize {
    let c = lower(chars[i]);
    let prev = i.checked_sub(1).map(|p| lower(chars[p]));
    let start = word_start(chars, i);
    let s: &str = match lang {
        CyrillicLang::Serbian | CyrillicLang::Macedonian => {
            let mk = lang == CyrillicLang::Macedonian;
            match c {
                'ђ' => "đ",
                'ж' if mk => "zh",
                'ж' => "ž",
                'ј' => "j",
                'љ' => "lj",
                'њ' => "nj",
                'ћ' => "ć",
                'ц' => "c",
                'ч' if mk => "ch",
                'ч' => "č",
                'џ' if mk => "dzh",
                'џ' => "dž",
                'ш' if mk => "sh",
                'ш' => "š",
                'х' => "h",
                'ѓ' => "gj",
                'ќ' => "kj",
                'ѕ' => "dz",
                'и' => "i",
                'й' => "j",
                _ => common_cyrillic(c),
            }
        }
        CyrillicLang::Ukrainian => match c {
            'г' if prev == Some('з') => "gh",
            'г' => "h",
            'ґ' => "g",
            'е' => "e",
            'є' if start => "ye",
            'є' => "ie",
            'и' => "y",
            'і' => "i",
            'ї' if start => "yi",
            'ї' => "i",
            'й' if start => "y",
            'й' => "i",
            'ю' if start => "yu",
            'ю' => "iu",
            'я' if start => "ya",
            'я' => "ia",
            'ь' | 'ъ' => "",
            _ => common_cyrillic(c),
        },
        CyrillicLang::Russian => match c {
            'е' if start || prev.is_some_and(|p| RU_VOWELS.contains(p) || "ьъй".contains(p)) => {
                "ye"
            }
            'е' => "e",
            'ё' if prev.is_some_and(|p| "жчшщц".contains(p)) => "o",
            'ё' => "yo",
            'и' => "i",
            'й' => "y",
            'ы' => "y",
            'э' => "e",
            'ю' => "yu",
            'я' => "ya",
            'ь' | 'ъ' => "",
            'г' => "g",
            'і' => "i",
            'ў' => "w",
            _ => common_cyrillic(c),
        },
    };
    // Word-internal apostrophes (Ukrainian etc.) are not written.
    if lang == CyrillicLang::Ukrainian
        && chars.get(i + 1).is_some_and(|a| is_apostrophe(*a))
        && chars
            .get(i + 2)
            .is_some_and(|n| script(*n) == Script::Cyrillic)
    {
        push_cased(out, s, chars, i, 1);
        return 2;
    }
    if s.is_empty() && !chars[i].is_alphabetic() {
        out.push(chars[i]);
    } else {
        push_cased(out, s, chars, i, 1);
    }
    1
}

/// Cyrillic letters that are the same in every language (or have no other rule).
fn common_cyrillic(c: char) -> &'static str {
    match c {
        'а' => "a",
        'б' => "b",
        'в' => "v",
        'г' => "g",
        'д' => "d",
        'е' => "e",
        'ё' => "yo",
        'ж' => "zh",
        'з' => "z",
        'и' => "i",
        'й' => "y",
        'к' => "k",
        'л' => "l",
        'м' => "m",
        'н' => "n",
        'о' => "o",
        'п' => "p",
        'р' => "r",
        'с' => "s",
        'т' => "t",
        'у' => "u",
        'ф' => "f",
        'х' => "kh",
        'ц' => "ts",
        'ч' => "ch",
        'ш' => "sh",
        'щ' => "shch",
        'ъ' | 'ь' => "",
        'ы' => "y",
        'э' => "e",
        'ю' => "yu",
        'я' => "ya",
        'і' => "i",
        'ї' => "yi",
        'є' => "ye",
        'ґ' => "g",
        'ў' => "w",
        'ј' => "j",
        // Kazakh, Mongolian etc.
        'ә' => "ä",
        'ғ' => "gh",
        'қ' => "q",
        'ң' => "ng",
        'ө' => "ö",
        'ұ' => "u",
        'ү' => "ü",
        'һ' => "h",
        _ => "",
    }
}

// ---- Greek ----

/// Lowercase letter without accent, and whether it has a diaeresis (ϊ ϋ).
fn greek_base(c: char) -> (char, bool) {
    match lower(c) {
        'ά' | 'ᾶ' | 'ὰ' => ('α', false),
        'έ' | 'ὲ' => ('ε', false),
        'ή' | 'ῆ' | 'ὴ' => ('η', false),
        'ί' | 'ῖ' | 'ὶ' => ('ι', false),
        'ό' | 'ὸ' => ('ο', false),
        'ύ' | 'ῦ' | 'ὺ' => ('υ', false),
        'ώ' | 'ῶ' | 'ὼ' => ('ω', false),
        'ϊ' | 'ΐ' => ('ι', true),
        'ϋ' | 'ΰ' => ('υ', true),
        'ς' => ('σ', false),
        c => (c, false),
    }
}

fn greek(chars: &[char], i: usize, out: &mut String) -> usize {
    let (b, _) = greek_base(chars[i]);
    let next = chars.get(i + 1).map(|c| greek_base(*c));
    let after = chars.get(i + 2).map(|c| greek_base(*c).0);
    let start = word_start(chars, i);
    let (s, len): (&str, usize) = match (b, next) {
        ('α' | 'ε' | 'η', Some(('υ', false))) => {
            // v before vowels and voiced consonants, f otherwise (voiceless consonants, word end).
            let voiced = after.is_some_and(|a| "αεηιοωυβγδζλμνρ".contains(a));
            let v = if voiced { "v" } else { "f" };
            let s = match b {
                'α' => ["av", "af"],
                'ε' => ["ev", "ef"],
                _ => ["iv", "if"],
            }[usize::from(v == "f")];
            (s, 2)
        }
        ('ο', Some(('υ', false))) => ("ou", 2),
        ('γ', Some(('γ', _))) => ("ng", 2),
        ('γ', Some(('κ', _))) => ("gk", 2),
        ('γ', Some(('ξ', _))) => ("nx", 2),
        ('γ', Some(('χ', _))) => ("nch", 2),
        ('μ', Some(('π', _))) if start => ("b", 2),
        ('ν', Some(('τ', _))) if start => ("d", 2),
        _ => (
            match b {
                'α' => "a",
                'β' => "v",
                'γ' => "g",
                'δ' => "d",
                'ε' => "e",
                'ζ' => "z",
                'η' => "i",
                'θ' => "th",
                'ι' => "i",
                'κ' => "k",
                'λ' => "l",
                'μ' => "m",
                'ν' => "n",
                'ξ' => "x",
                'ο' => "o",
                'π' => "p",
                'ρ' => "r",
                'σ' => "s",
                'τ' => "t",
                'υ' => "y",
                'φ' => "f",
                'χ' => "ch",
                'ψ' => "ps",
                'ω' => "o",
                _ => {
                    // Greek question mark (;) and ano teleia (·).
                    out.push(match chars[i] {
                        '\u{037E}' => '?',
                        '\u{0387}' => ';',
                        c => c,
                    });
                    return 1;
                }
            },
            1,
        ),
    };
    push_cased(out, s, chars, i, len);
    len
}

// ---- Hangul ----

const INITIALS: [&str; 19] = [
    "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p",
    "h",
];
const VOWELS: [&str; 21] = [
    "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we",
    "wi", "yu", "eu", "ui", "i",
];
/// Final consonants (0 = none), as pronounced at word end or before a consonant.
const FINALS: [&str; 28] = [
    "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "l", "l", "l", "p", "l", "m", "p", "p",
    "t", "t", "ng", "t", "t", "k", "t", "p", "t",
];
/// Final consonant carried over to a following vowel (liaison). ㅇ stays ng; ㅎ disappears.
const LINKED: [&str; 28] = [
    "", "g", "kk", "ks", "n", "nj", "n", "d", "r", "lg", "lm", "lb", "ls", "lt", "lp", "r", "m",
    "b", "ps", "s", "ss", "", "j", "ch", "k", "t", "p", "",
];

/// Class of the final consonant's sound.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Coda {
    None,
    K,
    T,
    P,
    N,
    M,
    Ng,
    L,
}

fn coda(t: usize) -> Coda {
    match FINALS[t] {
        "" => Coda::None,
        "k" => Coda::K,
        "t" => Coda::T,
        "p" => Coda::P,
        "n" => Coda::N,
        "m" => Coda::M,
        "ng" => Coda::Ng,
        _ => Coda::L,
    }
}

fn hangul(chars: &[char], i: usize, out: &mut String) -> usize {
    // Read the following run of Hangul syllables as one word.
    let mut j = i;
    let mut syl: Vec<(usize, usize, usize)> = Vec::new();
    while let Some(&c) = chars.get(j) {
        if script(c) != Script::Hangul {
            break;
        }
        let s = c as usize - 0xAC00;
        syl.push((s / (21 * 28), (s % (21 * 28)) / 28, s % 28));
        j += 1;
    }
    let mut word = String::new();
    for (k, &(l, v, t)) in syl.iter().enumerate() {
        // The initial consonant depends on the previous syllable's final.
        let initial = if k == 0 {
            INITIALS[l]
        } else {
            boundary(syl[k - 1].2, l).1
        };
        word.push_str(initial);
        word.push_str(VOWELS[v]);
        let fin = match syl.get(k + 1) {
            Some(&(nl, _, _)) => boundary(t, nl).0,
            None => FINALS[t],
        };
        word.push_str(fin);
    }
    if word_start(chars, i) {
        push_capitalized(out, &word);
    } else {
        out.push_str(&word);
    }
    j - i
}

/// Spells the previous syllable's final `t` and the next syllable's initial `l`, applying sound
/// changes at the boundary.
fn boundary(t: usize, l: usize) -> (&'static str, &'static str) {
    const IEUNG: usize = 11;
    const RIEUL: usize = 5;
    const NIEUN: usize = 2;
    const MIEUM: usize = 6;
    if t == 0 {
        return ("", INITIALS[l]);
    }
    if l == IEUNG {
        // Liaison (한국어 hangugeo). ㅇ stays ng (영어 yeongeo).
        return if t == 21 { ("ng", "") } else { ("", LINKED[t]) };
    }
    match (coda(t), l) {
        // Lateralization (신라 Silla, 설날 Seollal, 일류 illyu).
        (Coda::L | Coda::N, RIEUL) | (Coda::L, NIEUN) => ("l", "l"),
        // Nasalization of ㄹ (종로 Jongno, 심리 simni).
        (Coda::M | Coda::Ng, RIEUL) => (FINALS[t], "n"),
        // Nasalization (독립 Dongnip, 백마 Baengma, 합리 hamni, 받는 bannun).
        (Coda::K, NIEUN | MIEUM) => ("ng", INITIALS[l]),
        (Coda::K, RIEUL) => ("ng", "n"),
        (Coda::T, NIEUN | MIEUM) => ("n", INITIALS[l]),
        (Coda::T, RIEUL) => ("n", "n"),
        (Coda::P, NIEUN | MIEUM) => ("m", INITIALS[l]),
        (Coda::P, RIEUL) => ("m", "n"),
        _ => (FINALS[t], INITIALS[l]),
    }
}

// ---- Georgian ----

fn georgian(chars: &[char], i: usize, out: &mut String) -> usize {
    let c = chars[i] as u32;
    // Mtavruli (capitals) are mapped to Mkhedruli.
    let c = match c {
        0x1C90..=0x1CBF => c - 0x1C90 + 0x10D0,
        0x10A0..=0x10C5 => c - 0x10A0 + 0x10D0,
        _ => c,
    };
    let s = match char::from_u32(c).unwrap_or(' ') {
        'ა' => "a",
        'ბ' => "b",
        'გ' => "g",
        'დ' => "d",
        'ე' => "e",
        'ვ' => "v",
        'ზ' => "z",
        'თ' => "t",
        'ი' => "i",
        'კ' => "k",
        'ლ' => "l",
        'მ' => "m",
        'ნ' => "n",
        'ო' => "o",
        'პ' => "p",
        'ჟ' => "zh",
        'რ' => "r",
        'ს' => "s",
        'ტ' => "t",
        'უ' => "u",
        'ფ' => "p",
        'ქ' => "k",
        'ღ' => "gh",
        'ყ' => "q",
        'შ' => "sh",
        'ჩ' => "ch",
        'ც' => "ts",
        'ძ' => "dz",
        'წ' => "ts",
        'ჭ' => "ch",
        'ხ' => "kh",
        'ჯ' => "j",
        'ჰ' => "h",
        _ => {
            out.push(chars[i]);
            return 1;
        }
    };
    if word_start(chars, i) {
        push_capitalized(out, s);
    } else {
        out.push_str(s);
    }
    1
}

// ---- Armenian ----

fn armenian(chars: &[char], i: usize, out: &mut String) -> usize {
    let c = lower(chars[i]);
    let start = word_start(chars, i);
    let next = chars.get(i + 1).map(|n| lower(*n));
    let (s, len) = match c {
        'ո' if next == Some('ւ') => ("u", 2),
        'ո' if start => ("vo", 1),
        'ո' => ("o", 1),
        'ե' if start => ("ye", 1),
        'ե' => ("e", 1),
        'և' if start => ("yev", 1),
        'և' => ("ev", 1),
        _ => (
            match c {
                'ա' => "a",
                'բ' => "b",
                'գ' => "g",
                'դ' => "d",
                'զ' => "z",
                'է' => "e",
                'ը' => "y",
                'թ' => "t",
                'ժ' => "zh",
                'ի' => "i",
                'լ' => "l",
                'խ' => "kh",
                'ծ' => "ts",
                'կ' => "k",
                'հ' => "h",
                'ձ' => "dz",
                'ղ' => "gh",
                'ճ' => "ch",
                'մ' => "m",
                'յ' => "y",
                'ն' => "n",
                'շ' => "sh",
                'չ' => "ch",
                'պ' => "p",
                'ջ' => "j",
                'ռ' => "r",
                'ս' => "s",
                'վ' => "v",
                'տ' => "t",
                'ր' => "r",
                'ց' => "ts",
                'ւ' => "v",
                'փ' => "p",
                'ք' => "k",
                'օ' => "o",
                'ֆ' => "f",
                _ => {
                    out.push(chars[i]);
                    return 1;
                }
            },
            1,
        ),
    };
    push_cased(out, s, chars, i, len);
    len
}

#[cfg(test)]
mod tests {
    use super::transliterate as t;

    fn tr(s: &str) -> String {
        t(s).unwrap_or_else(|| panic!("{s} was not transliterated"))
    }

    #[test]
    fn russian_follows_bgn_without_diacritics() {
        assert_eq!(tr("Южно-Сахалинск"), "Yuzhno-Sakhalinsk");
        assert_eq!(tr("улица Пушкина"), "ulitsa Pushkina");
        assert_eq!(tr("Амурская улица"), "Amurskaya ulitsa");
        assert_eq!(tr("Холмск"), "Kholmsk");
        assert_eq!(tr("Невельск"), "Nevelsk");
        assert_eq!(tr("Охотское"), "Okhotskoye");
        assert_eq!(tr("Поронайск"), "Poronaysk");
        assert_eq!(tr("Ельцин"), "Yeltsin");
        assert_eq!(tr("Фёдоров"), "Fyodorov");
        assert_eq!(tr("Щёлково"), "Shcholkovo");
        assert_eq!(tr("Хрущёв"), "Khrushchov");
        assert_eq!(tr("Васильевский остров"), "Vasilyevskiy ostrov");
        assert_eq!(tr("ЖД вокзал"), "ZHD vokzal");
        assert_eq!(tr("Москва 2"), "Moskva 2");
        assert_eq!(tr("Кафе «Ёлка»"), "Kafe «Yolka»");
    }

    #[test]
    fn other_cyrillic_languages_are_detected() {
        // Ukrainian
        assert_eq!(tr("Київ"), "Kyiv");
        assert_eq!(tr("Харків"), "Kharkiv");
        assert_eq!(tr("Запоріжжя"), "Zaporizhzhia");
        assert_eq!(tr("Згурівка"), "Zghurivka");
        assert_eq!(tr("П'ятихатки"), "Piatykhatky");
        assert_eq!(tr("Єнакієве"), "Yenakiieve");
        // Serbian and Macedonian
        assert_eq!(tr("Београд"), "Beograd");
        assert_eq!(tr("Ниш Ћуприја Љубљана"), "Niš Ćuprija Ljubljana");
        assert_eq!(tr("Ѓорче Петров Кичево"), "Gjorche Petrov Kichevo");
        // Kazakh
        assert_eq!(tr("Қарағанды"), "Qaraghandy");
    }

    #[test]
    fn greek_follows_elot_743() {
        assert_eq!(tr("Αθήνα"), "Athina");
        assert_eq!(tr("Θεσσαλονίκη"), "Thessaloniki");
        assert_eq!(tr("Πειραιάς"), "Peiraias");
        assert_eq!(tr("Ευρώπη"), "Evropi");
        assert_eq!(tr("Ναύπακτος"), "Nafpaktos");
        assert_eq!(tr("Αγγελόκαστρο"), "Angelokastro");
        assert_eq!(tr("Μπάρι Ντίνα"), "Bari Dina");
        assert_eq!(tr("Κέρκυρα"), "Kerkyra");
        assert_eq!(tr("Ουρανούπολη"), "Ouranoupoli");
        assert_eq!(tr("ΑΘΗΝΑ"), "ATHINA");
        assert_eq!(tr("Χανιά"), "Chania");
    }

    #[test]
    fn korean_follows_revised_romanization() {
        assert_eq!(tr("서울"), "Seoul");
        assert_eq!(tr("부산광역시"), "Busangwangyeoksi");
        assert_eq!(tr("제주"), "Jeju");
        assert_eq!(tr("한국어"), "Hangugeo");
        assert_eq!(tr("신라"), "Silla");
        assert_eq!(tr("종로"), "Jongno");
        assert_eq!(tr("독립문"), "Dongnimmun");
        assert_eq!(tr("백마"), "Baengma");
        assert_eq!(tr("설날"), "Seollal");
        assert_eq!(tr("울릉도"), "Ulleungdo");
        assert_eq!(tr("독도"), "Dokdo");
        assert_eq!(tr("인천 국제공항"), "Incheon Gukjegonghang");
        assert_eq!(tr("묵호"), "Mukho");
        assert_eq!(tr("영어"), "Yeongeo");
    }

    #[test]
    fn georgian_and_armenian() {
        assert_eq!(tr("თბილისი"), "Tbilisi");
        assert_eq!(tr("ქუთაისი"), "Kutaisi");
        assert_eq!(tr("Երևան"), "Yerevan");
        assert_eq!(tr("Գյումրի"), "Gyumri");
        assert_eq!(tr("Ոսկեպար"), "Voskepar");
    }

    #[test]
    fn other_scripts_are_left_alone() {
        assert_eq!(t("札幌"), None);
        assert_eq!(t("ニセコ"), None);
        assert_eq!(t("Sapporo"), None);
        assert_eq!(t("Москва 東京"), None);
        assert_eq!(t("القاهرة"), None);
        assert_eq!(t(""), None);
        assert_eq!(t("123"), None);
        // Latin parts of mixed names are kept as is.
        assert_eq!(tr("Café Москва"), "Café Moskva");
    }
}
