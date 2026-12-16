//! Character encoding of attributes (Shapefile `.dbf` and CSV).
//!
//! Japanese open data is often distributed in Shift_JIS without declaring it. The encoding can be set
//! with the schema's `encoding`; otherwise the first of UTF-8 / Shift_JIS / Windows-1252 that decodes
//! the content cleanly is chosen.

use std::io::Read;

use anyhow::{Result, bail};
use encoding_rs::Encoding;

/// Looks up an encoding by name: WHATWG labels (`shift_jis`, `euc-jp`, `utf-8`, ...) as well as the
/// code page forms found in `.cpg` (`932`, `CP932`, `windows-1252`, `ANSI 1252`, `65001`).
pub fn from_label(label: &str) -> Option<&'static Encoding> {
    let label = label.trim().trim_start_matches('\u{feff}').trim();
    if let Some(e) = Encoding::for_label(label.as_bytes()) {
        return Some(e);
    }
    let lower = label.to_ascii_lowercase();
    let number = ["cp", "windows-", "ansi ", "ansi", "ms", "ibm"]
        .iter()
        .find_map(|p| lower.strip_prefix(p))
        .unwrap_or(&lower)
        .trim();
    let n: u32 = number.parse().ok()?;
    Some(match n {
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        866 => encoding_rs::IBM866,
        20932 | 51932 => encoding_rs::EUC_JP,
        50220 => encoding_rs::ISO_2022_JP,
        65001 => encoding_rs::UTF_8,
        874 | 1250..=1258 => Encoding::for_label(format!("windows-{n}").as_bytes())?,
        28591..=28606 => Encoding::for_label(format!("iso-8859-{}", n - 28590).as_bytes())?,
        _ => return None,
    })
}

/// Parses the schema's `encoding`. Delimiters and quotes are searched byte-wise, so encodings that
/// are not ASCII-compatible (UTF-16 etc.) are rejected.
pub fn parse(label: &str) -> Result<&'static Encoding> {
    let Some(e) = from_label(label) else {
        bail!("unknown encoding '{label}' (e.g. utf-8, shift_jis, euc-jp, windows-1252)");
    };
    if !e.is_ascii_compatible() {
        bail!("encoding '{label}' is not supported (it is not ASCII compatible)");
    }
    Ok(e)
}

/// Detects the encoding from content: UTF-8 if valid UTF-8, else Shift_JIS if valid Shift_JIS, else
/// Windows-1252.
#[derive(Debug)]
pub struct Detector {
    /// Trailing bytes of a UTF-8 character split across chunks.
    utf8_carry: Vec<u8>,
    utf8: bool,
    sjis: Option<encoding_rs::Decoder>,
    scratch: Vec<u8>,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            utf8_carry: Vec::new(),
            utf8: true,
            sjis: Some(encoding_rs::SHIFT_JIS.new_decoder_without_bom_handling()),
            scratch: vec![0; 16 * 1024],
        }
    }
}

impl Detector {
    /// Whether UTF-8 is no longer a candidate (if so, the answer is Shift_JIS or Windows-1252; once
    /// Shift_JIS is also ruled out, reading can stop).
    pub fn settled(&self) -> bool {
        !self.utf8 && self.sjis.is_none()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_ascii() {
            // ASCII is valid in both, but if it follows an incomplete character, that character was
            // truncated.
            if !self.utf8_carry.is_empty() {
                self.utf8 = false;
                self.utf8_carry.clear();
            }
            self.feed_sjis(bytes);
            return;
        }
        if self.utf8 {
            let mut buf = std::mem::take(&mut self.utf8_carry);
            buf.extend_from_slice(bytes);
            match std::str::from_utf8(&buf) {
                Ok(_) => {}
                Err(e) if e.error_len().is_none() => {
                    self.utf8_carry = buf[e.valid_up_to()..].to_vec();
                }
                Err(_) => self.utf8 = false,
            }
        }
        self.feed_sjis(bytes);
    }

    fn feed_sjis(&mut self, mut bytes: &[u8]) {
        let Some(d) = &mut self.sjis else { return };
        loop {
            let (r, read, _) =
                d.decode_to_utf8_without_replacement(bytes, &mut self.scratch, false);
            bytes = &bytes[read..];
            match r {
                encoding_rs::DecoderResult::InputEmpty => return,
                encoding_rs::DecoderResult::OutputFull => {}
                encoding_rs::DecoderResult::Malformed(..) => {
                    self.sjis = None;
                    return;
                }
            }
        }
    }

    pub fn finish(mut self) -> &'static Encoding {
        if self.utf8 && self.utf8_carry.is_empty() {
            return encoding_rs::UTF_8;
        }
        if let Some(mut d) = self.sjis.take() {
            let (r, _, _) = d.decode_to_utf8_without_replacement(&[], &mut self.scratch, true);
            if matches!(r, encoding_rs::DecoderResult::InputEmpty) {
                return encoding_rs::SHIFT_JIS;
            }
        }
        encoding_rs::WINDOWS_1252
    }
}

/// Detects the encoding by reading the rest of the reader.
pub fn detect(mut source: impl Read) -> std::io::Result<&'static Encoding> {
    let mut d = Detector::default();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 || d.settled() {
            break;
        }
        d.feed(&buf[..n]);
    }
    Ok(d.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(from_label("shift_jis"), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(from_label("Shift_JIS"), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(from_label("CP932"), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(from_label("932\r\n"), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(from_label("\u{feff}UTF-8"), Some(encoding_rs::UTF_8));
        assert_eq!(from_label("65001"), Some(encoding_rs::UTF_8));
        assert_eq!(from_label("ANSI 1252"), Some(encoding_rs::WINDOWS_1252));
        assert_eq!(from_label("euc-jp"), Some(encoding_rs::EUC_JP));
        assert_eq!(from_label("28591"), Some(encoding_rs::WINDOWS_1252));
        assert_eq!(from_label("nonsense"), None);
        assert!(parse("utf-16le").is_err());
        assert!(parse("nonsense").is_err());
    }

    fn guess(bytes: &[u8], chunk: usize) -> &'static Encoding {
        let mut d = Detector::default();
        for c in bytes.chunks(chunk) {
            d.feed(c);
        }
        d.finish()
    }

    #[test]
    fn detects() {
        let text = "札幌市中央区 北1条西2丁目、ｶﾀｶﾅ ～";
        let (sjis, _, bad) = encoding_rs::SHIFT_JIS.encode(text);
        assert!(!bad);
        for chunk in [1, 2, 3, 7, 1000] {
            assert_eq!(guess(text.as_bytes(), chunk), encoding_rs::UTF_8, "{chunk}");
            assert_eq!(guess(&sjis, chunk), encoding_rs::SHIFT_JIS, "{chunk}");
        }
        assert_eq!(guess(b"plain ascii", 4), encoding_rs::UTF_8);
        // A sequence invalid in Shift_JIS (0xE9 followed by a space) is Windows-1252.
        assert_eq!(guess(b"caf\xe9 au lait", 4), encoding_rs::WINDOWS_1252);
        // Ends in the middle of a UTF-8 character.
        assert_eq!(guess(&"あ".as_bytes()[..2], 1), encoding_rs::SHIFT_JIS);
        assert_eq!(
            detect(std::io::Cursor::new(sjis.into_owned())).unwrap(),
            encoding_rs::SHIFT_JIS
        );
    }
}
