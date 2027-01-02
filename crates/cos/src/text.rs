//! Text strings, dates and the encoding rules around them.
//!
//! A PDF "text string" is not UTF-8. ISO 32000-1 §7.9.2.2 defines three shapes:
//! PDFDocEncoding (a Latin-1 variant used when there is no BOM), UTF-16BE with
//! a `FE FF` byte-order mark, and UTF-8 with an `EF BB BF` mark. Readers must
//! accept all three; this module does, and always writes UTF-16BE or plain
//! ASCII so the result is unambiguous.

/// Decode a PDF text string into Rust text.
pub fn decode_text_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16be(&bytes[2..]);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16le(&bytes[2..]);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    // PDFDocEncoding: identical to Latin-1 for the range we care about, except
    // for a handful of positions in 0x18..0x20 and 0x80..0xA0.
    bytes.iter().map(|&b| pdf_doc_char(b)).collect()
}

/// Encode a string so any conforming reader decodes it back exactly.
pub fn encode_text_string(text: &str) -> Vec<u8> {
    // Bytes 0x18..=0x1F are remapped to diacritics in PDFDocEncoding, so send
    // them through UTF-16BE to preserve exact round-tripping.
    if text
        .bytes()
        .all(|b| b < 0x80 && !(0x18..=0x1F).contains(&b))
    {
        return text.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFE, 0xFF]);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Map one PDFDocEncoding byte to a character.
fn pdf_doc_char(b: u8) -> char {
    match b {
        0x18 => '\u{02D8}', // breve
        0x19 => '\u{02C7}', // caron
        0x1A => '\u{02C6}', // circumflex
        0x1B => '\u{02D9}', // dotaccent
        0x1C => '\u{02DD}', // hungarumlaut
        0x1D => '\u{02DB}', // ogonek
        0x1E => '\u{02DA}', // ring
        0x1F => '\u{02DC}', // tilde
        0x80 => '\u{2022}', // bullet
        0x81 => '\u{2020}', // dagger
        0x82 => '\u{2021}', // daggerdbl
        0x83 => '\u{2026}', // ellipsis
        0x84 => '\u{2014}', // emdash
        0x85 => '\u{2013}', // endash
        0x86 => '\u{0192}', // florin
        0x87 => '\u{2044}', // fraction
        0x88 => '\u{2039}', // guilsinglleft
        0x89 => '\u{203A}', // guilsinglright
        0x8A => '\u{2212}', // minus
        0x8B => '\u{2030}', // perthousand
        0x8C => '\u{201E}', // quotedblbase
        0x8D => '\u{201C}', // quotedblleft
        0x8E => '\u{201D}', // quotedblright
        0x8F => '\u{2018}', // quoteleft
        0x90 => '\u{2019}', // quoteright
        0x91 => '\u{201A}', // quotesinglbase
        0x92 => '\u{2122}', // trademark
        0x93 => '\u{FB01}', // fi
        0x94 => '\u{FB02}', // fl
        0x95 => '\u{0141}', // Lslash
        0x96 => '\u{0152}', // OE
        0x97 => '\u{0160}', // Scaron
        0x98 => '\u{0178}', // Ydieresis
        0x99 => '\u{017D}', // Zcaron
        0x9A => '\u{0131}', // dotlessi
        0x9B => '\u{0142}', // lslash
        0x9C => '\u{0153}', // oe
        0x9D => '\u{0161}', // scaron
        0x9E => '\u{017E}', // zcaron
        0xA0 => '\u{20AC}', // Euro
        other => other as char,
    }
}

/// A PDF date, `D:YYYYMMDDHHmmSSOHH'mm'`, resolved to civil time.
///
/// The timestamp PDF stores carries its own offset; `offset_minutes` is that
/// offset east of UTC, or `None` when the file says "unknown" (`Z`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub offset_minutes: Option<i32>,
}

impl PdfDate {
    /// Parse a date string, tolerating missing trailing components.
    pub fn parse(text: &str) -> Option<PdfDate> {
        let s = text.trim();
        let s = s.strip_prefix("D:").unwrap_or(s);
        let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() < 4 {
            return None;
        }
        let num = |range: std::ops::Range<usize>, default: u32| -> u32 {
            digits
                .get(range)
                .and_then(|d| d.parse().ok())
                .unwrap_or(default)
        };
        let year: i32 = digits[0..4].parse().ok()?;
        let month = num(4..6, 1).clamp(1, 12);
        let day = num(6..8, 1).clamp(1, 31);
        let hour = num(8..10, 0).min(23);
        let minute = num(10..12, 0).min(59);
        let second = num(12..14, 0).min(59);

        let rest = &s[digits.len().min(s.len())..];
        let offset_minutes = parse_offset(rest);
        Some(PdfDate {
            year,
            month,
            day,
            hour,
            minute,
            second,
            offset_minutes,
        })
    }

    /// Render back into PDF syntax.
    pub fn to_pdf_string(self) -> String {
        let sign = match self.offset_minutes {
            Some(m) if m < 0 => '-',
            Some(_) => '+',
            None => 'Z',
        };
        let mut out = format!(
            "D:{:04}{:02}{:02}{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        );
        if let Some(m) = self.offset_minutes {
            let m = m.abs();
            out.push(sign);
            out.push_str(&format!("{:02}'{:02}'", m / 60, m % 60));
        } else {
            out.push('Z');
        }
        out
    }

    /// The same instant rendered as an ISO 8601 string, for the UI.
    pub fn to_iso(self) -> String {
        let mut out = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        );
        match self.offset_minutes {
            Some(m) => out.push_str(&format!("{}{:02}:{:02}", if m < 0 { '-' } else { '+' }, m.abs() / 60, m.abs() % 60)),
            None => out.push('Z'),
        }
        out
    }
}

fn parse_offset(rest: &str) -> Option<i32> {
    let bytes = rest.as_bytes();
    let (sign, tail) = match bytes.first() {
        Some(b'+') => (1, &rest[1..]),
        Some(b'-') => (-1, &rest[1..]),
        _ => return None,
    };
    let digits: String = tail.chars().filter(|c| c.is_ascii_digit()).collect();
    let hours: i32 = digits.get(0..2).and_then(|d| d.parse().ok()).unwrap_or(0);
    let minutes: i32 = digits.get(2..4).and_then(|d| d.parse().ok()).unwrap_or(0);
    Some(sign * (hours * 60 + minutes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_round_trip() {
        let bytes = encode_text_string("Quarterly Report");
        assert_eq!(bytes, b"Quarterly Report");
        assert_eq!(decode_text_string(&bytes), "Quarterly Report");
    }

    #[test]
    fn all_ascii_bytes_round_trip_including_remapped_controls() {
        for b in 0u8..=0x7F {
            let s = (b as char).to_string();
            let encoded = encode_text_string(&s);
            if (0x18..=0x1F).contains(&b) {
                assert_eq!(&encoded[..2], &[0xFE, 0xFF], "byte {b:#04x} must use UTF-16BE");
            }
            assert_eq!(decode_text_string(&encoded), s, "round-trip failed for byte {b:#04x}");
        }
    }

    #[test]
    fn unicode_round_trip() {
        for s in ["മലയാളം", "Übersicht", "日本語", "emoji 🚀"] {
            let bytes = encode_text_string(s);
            assert_eq!(&bytes[..2], &[0xFE, 0xFF]);
            assert_eq!(decode_text_string(&bytes), s);
        }
    }

    #[test]
    fn utf8_bom_is_accepted() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("héllo".as_bytes());
        assert_eq!(decode_text_string(&bytes), "héllo");
    }

    #[test]
    fn pdf_doc_encoding_special_cases() {
        assert_eq!(decode_text_string(&[0x80, 0x84, 0x93]), "•—ﬁ");
        assert_eq!(decode_text_string(&[0xA0]), "€");
    }

    #[test]
    fn dates_parse_and_format() {
        let d = PdfDate::parse("D:20260107153000+05'30'").unwrap();
        assert_eq!((d.year, d.month, d.day), (2026, 1, 7));
        assert_eq!(d.offset_minutes, Some(330));
        assert_eq!(d.to_pdf_string(), "D:20260107153000+05'30'");
        assert!(d.to_iso().starts_with("2026-01-07T15:30:00+05:30"));

        let z = PdfDate::parse("D:20250101").unwrap();
        assert_eq!(z.offset_minutes, None);
        assert_eq!(z.to_pdf_string(), "D:20250101000000Z");
        assert!(PdfDate::parse("nonsense").is_none());
    }
}
