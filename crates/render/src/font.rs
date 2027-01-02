//! Fonts: embedded TrueType/OpenType outlines, PDF encodings, glyph widths.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ttf_parser::OutlineBuilder;

use crate::geom::Path;

/// Simple-font encodings AcroForge knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimpleEncoding {
    Standard,
    WinAnsi,
    MacRoman,
    /// Symbol/dingbat fonts have their own built-in order.
    Builtin,
}

impl SimpleEncoding {
    pub fn from_name(name: &str) -> Self {
        match name {
            "WinAnsiEncoding" => SimpleEncoding::WinAnsi,
            "MacRomanEncoding" => SimpleEncoding::MacRoman,
            "StandardEncoding" => SimpleEncoding::Standard,
            _ => SimpleEncoding::Standard,
        }
    }
}

/// Adobe Standard Encoding (ISO 32000-1 Annex D.2) byte → Unicode.
const STANDARD_ENCODING: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut i = 0x20;
    while i <= 0x7E {
        t[i] = i as u16;
        i += 1;
    }
    t[0x27] = 0x2019; // quoteright
    t[0x60] = 0x2018; // quoteleft
    t[0xA1] = 0x00A1; // exclamdown
    t[0xA2] = 0x00A2; // cent
    t[0xA3] = 0x00A3; // sterling
    t[0xA4] = 0x2044; // fraction
    t[0xA5] = 0x00A5; // yen
    t[0xA6] = 0x0192; // florin
    t[0xA7] = 0x00A7; // section
    t[0xA8] = 0x00A4; // currency
    t[0xA9] = 0x0027; // quotesingle
    t[0xAA] = 0x201C; // quotedblleft
    t[0xAB] = 0x00AB; // guillemotleft
    t[0xAC] = 0x2039; // guilsinglleft
    t[0xAD] = 0x203A; // guilsinglright
    t[0xAE] = 0xFB01; // fi
    t[0xAF] = 0xFB02; // fl
    t[0xB1] = 0x2013; // endash
    t[0xB2] = 0x2020; // dagger
    t[0xB3] = 0x2021; // daggerdbl
    t[0xB4] = 0x00B7; // periodcentered
    t[0xB6] = 0x00B6; // paragraph
    t[0xB7] = 0x2022; // bullet
    t[0xB8] = 0x201A; // quotesinglbase
    t[0xB9] = 0x201E; // quotedblbase
    t[0xBA] = 0x201D; // quotedblright
    t[0xBB] = 0x00BB; // guillemotright
    t[0xBC] = 0x2026; // ellipsis
    t[0xBD] = 0x2030; // perthousand
    t[0xBF] = 0x00BF; // questiondown
    t[0xC1] = 0x0060; // grave
    t[0xC2] = 0x00B4; // acute
    t[0xC3] = 0x02C6; // circumflex
    t[0xC4] = 0x02DC; // tilde
    t[0xC5] = 0x00AF; // macron
    t[0xC6] = 0x02D8; // breve
    t[0xC7] = 0x02D9; // dotaccent
    t[0xC8] = 0x00A8; // dieresis
    t[0xCA] = 0x02DA; // ring
    t[0xCB] = 0x00B8; // cedilla
    t[0xCD] = 0x02DD; // hungarumlaut
    t[0xCE] = 0x02DB; // ogonek
    t[0xCF] = 0x02C7; // caron
    t[0xD0] = 0x2014; // emdash
    t[0xE1] = 0x00C6; // AE
    t[0xE3] = 0x00AA; // ordfeminine
    t[0xE8] = 0x0141; // Lslash
    t[0xE9] = 0x00D8; // Oslash
    t[0xEA] = 0x0152; // OE
    t[0xEB] = 0x00BA; // ordmasculine
    t[0xF1] = 0x00E6; // ae
    t[0xF5] = 0x0131; // dotlessi
    t[0xF8] = 0x0142; // lslash
    t[0xF9] = 0x00F8; // oslash
    t[0xFA] = 0x0153; // oe
    t[0xFB] = 0x00DF; // germandbls
    t
};

/// WinAnsi (code page 1252) byte → Unicode.
const WIN_ANSI: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as u16;
        i += 1;
    }
    // 0x80..=0x9F differ from Latin-1.
    t[0x80] = 0x20AC; // euro
    t[0x82] = 0x201A;
    t[0x83] = 0x0192;
    t[0x84] = 0x201E;
    t[0x85] = 0x2026;
    t[0x86] = 0x2020;
    t[0x87] = 0x2021;
    t[0x88] = 0x02C6;
    t[0x89] = 0x2030;
    t[0x8A] = 0x0160;
    t[0x8B] = 0x2039;
    t[0x8C] = 0x0152;
    t[0x8E] = 0x017D;
    t[0x91] = 0x2018;
    t[0x92] = 0x2019;
    t[0x93] = 0x201C;
    t[0x94] = 0x201D;
    t[0x95] = 0x2022;
    t[0x96] = 0x2013;
    t[0x97] = 0x2014;
    t[0x98] = 0x02DC;
    t[0x99] = 0x2122;
    t[0x9A] = 0x0161;
    t[0x9B] = 0x203A;
    t[0x9C] = 0x0153;
    t[0x9E] = 0x017E;
    t[0x9F] = 0x0178;
    t
};

/// MacRoman byte → Unicode for the printable range (best effort).
const MAC_ROMAN_HIGH: [u16; 128] = [
    0x00C4, 0x00C5, 0x00C7, 0x00C9, 0x00D1, 0x00D6, 0x00DC, 0x00E1, 0x00E0, 0x00E2, 0x00E4,
    0x00E3, 0x00E5, 0x00E7, 0x00E9, 0x00E8, 0x00EA, 0x00EB, 0x00ED, 0x00EC, 0x00EE, 0x00EF,
    0x00F1, 0x00F3, 0x00F2, 0x00F4, 0x00F6, 0x00F5, 0x00FA, 0x00F9, 0x00FB, 0x00FC, 0x2020,
    0x00B0, 0x00A2, 0x00A3, 0x00A7, 0x2022, 0x00B6, 0x00DF, 0x00AE, 0x00A9, 0x2122, 0x00B4,
    0x00A8, 0x2260, 0x00C6, 0x00D8, 0x221E, 0x00B1, 0x2264, 0x2265, 0x00A5, 0x00B5, 0x2202,
    0x2211, 0x220F, 0x03C0, 0x222B, 0x00AA, 0x00BA, 0x03A9, 0x00E6, 0x00F8, 0x00BF, 0x00A1,
    0x00AC, 0x221A, 0x0192, 0x2248, 0x2206, 0x00AB, 0x00BB, 0x2026, 0x00A0, 0x00C0, 0x00C3,
    0x00D5, 0x0152, 0x0153, 0x2013, 0x2014, 0x201C, 0x201D, 0x2018, 0x2019, 0x00F7, 0x25CA,
    0x00FF, 0x0178, 0x2044, 0x20AC, 0x2039, 0x203A, 0xFB01, 0xFB02, 0x2021, 0x00B7, 0x201A,
    0x201E, 0x2030, 0x00C2, 0x00CA, 0x00C1, 0x00CB, 0x00C8, 0x00CD, 0x00CE, 0x00CF, 0x00CC,
    0x00D3, 0x00D4, 0xF8FF, 0x00D2, 0x00DA, 0x00DB, 0x00D9, 0x0131, 0x02C6, 0x02DC, 0x00AF,
    0x02D8, 0x02D9, 0x02DA, 0x00B8, 0x02DD, 0x02DB, 0x02C7,
];

/// Adobe Glyph List entries AcroForge needs for `/Differences` arrays.
pub fn glyph_name_to_unicode(name: &str) -> Option<u16> {
    // `uniXXXX` and `uXXXX[XX]` forms.
    if let Some(hex) = name.strip_prefix("uni") {
        if hex.len() >= 4 {
            return hex.get(..4).and_then(|h| u16::from_str_radix(h, 16).ok());
        }
    }
    if let Some(hex) = name.strip_prefix('u') {
        if hex.len() >= 4 && hex.len() <= 6 {
            return u16::from_str_radix(hex, 16).ok();
        }
    }
    let v = match name {
        "space" => 0x20,
        "exclam" => 0x21,
        "quotedbl" => 0x22,
        "numbersign" => 0x23,
        "dollar" => 0x24,
        "percent" => 0x25,
        "ampersand" => 0x26,
        "quotesingle" => 0x27,
        "parenleft" => 0x28,
        "parenright" => 0x29,
        "asterisk" => 0x2A,
        "plus" => 0x2B,
        "comma" => 0x2C,
        "hyphen" | "minus" => 0x2D,
        "period" => 0x2E,
        "slash" => 0x2F,
        "zero" => 0x30,
        "one" => 0x31,
        "two" => 0x32,
        "three" => 0x33,
        "four" => 0x34,
        "five" => 0x35,
        "six" => 0x36,
        "seven" => 0x37,
        "eight" => 0x38,
        "nine" => 0x39,
        "colon" => 0x3A,
        "semicolon" => 0x3B,
        "less" => 0x3C,
        "equal" => 0x3D,
        "greater" => 0x3E,
        "question" => 0x3F,
        "at" => 0x40,
        "bracketleft" => 0x5B,
        "backslash" => 0x5C,
        "bracketright" => 0x5D,
        "asciicircum" => 0x5E,
        "underscore" => 0x5F,
        "grave" => 0x60,
        "braceleft" => 0x7B,
        "bar" => 0x7C,
        "braceright" => 0x7D,
        "asciitilde" => 0x7E,
        "exclamdown" => 0xA1,
        "cent" => 0xA2,
        "sterling" => 0xA3,
        "yen" => 0xA5,
        "section" => 0xA7,
        "copyright" => 0xA9,
        "registered" => 0xAE,
        "degree" => 0xB0,
        "plusminus" => 0xB1,
        "mu" => 0xB5,
        "paragraph" => 0xB6,
        "periodcentered" => 0xB7,
        "questiondown" => 0xBF,
        "AE" => 0xC6,
        "multiply" => 0xD7,
        "divide" => 0xF7,
        "germandbls" => 0xDF,
        "ae" => 0xE6,
        "oslash" => 0xF8,
        "dagger" => 0x2020,
        "daggerdbl" => 0x2021,
        "ellipsis" => 0x2026,
        "endash" => 0x2013,
        "emdash" => 0x2014,
        "quoteleft" => 0x2018,
        "quoteright" => 0x2019,
        "quotedblleft" => 0x201C,
        "quotedblright" => 0x201D,
        "bullet" => 0x2022,
        "trademark" => 0x2122,
        "fi" => 0xFB01,
        "fl" => 0xFB02,
        "Euro" => 0x20AC,
        "ellipsisperiod" => 0x2026,
        _ => {
            // Single-character names map to themselves (e.g. `A`, `eacute`
            // falls through to None and is drawn with the substitute font).
            if name.len() == 1 {
                return name.chars().next().map(|c| c as u16);
            }
            return None;
        }
    };
    Some(v)
}

/// Convert a byte in the given simple encoding to Unicode.
pub fn decode_simple(code: u8, enc: SimpleEncoding) -> Option<u16> {
    match enc {
        SimpleEncoding::Standard => {
            let u = STANDARD_ENCODING[code as usize];
            if u != 0 {
                Some(u)
            } else {
                None
            }
        }
        SimpleEncoding::WinAnsi | SimpleEncoding::Builtin => {
            if code >= 0x20 {
                Some(WIN_ANSI[code as usize])
            } else {
                None
            }
        }
        SimpleEncoding::MacRoman => {
            if code < 0x80 {
                Some(code as u16)
            } else {
                Some(MAC_ROMAN_HIGH[(code - 0x80) as usize])
            }
        }
    }
}

/// A glyph outline builder that emits into a [`Path`] in font units.
struct PathBuilder {
    path: Path,
}

impl OutlineBuilder for PathBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(x as f64, y as f64);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(x as f64, y as f64);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        // Elevate a quadratic to a cubic.
        let (px, py) = last_point(&self.path);
        let c1 = (px + 2.0 / 3.0 * (x1 as f64 - px), py + 2.0 / 3.0 * (y1 as f64 - py));
        let c2 = (
            x as f64 + 2.0 / 3.0 * (x1 as f64 - x as f64),
            y as f64 + 2.0 / 3.0 * (y1 as f64 - y as f64),
        );
        self.path.curve_to(c1.0, c1.1, c2.0, c2.1, x as f64, y as f64);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.path.curve_to(
            x1 as f64,
            y1 as f64,
            x2 as f64,
            y2 as f64,
            x as f64,
            y as f64,
        );
    }

    fn close(&mut self) {
        self.path.close();
    }
}

fn last_point(path: &Path) -> (f64, f64) {
    for seg in path.segs.iter().rev() {
        match *seg {
            crate::geom::PathSeg::MoveTo(x, y)
            | crate::geom::PathSeg::LineTo(x, y) => return (x, y),
            crate::geom::PathSeg::CurveTo(_, _, _, _, x, y) => return (x, y),
            crate::geom::PathSeg::Close => {}
        }
    }
    (0.0, 0.0)
}

/// Where the substitute font bytes come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily {
    Sans,
    Serif,
    Mono,
    Symbol,
}

/// Load a substitute font from the operating system once per family.
pub fn substitute_font(family: FontFamily) -> Option<Arc<Vec<u8>>> {
    static CACHE: OnceLock<Mutex<HashMap<FontFamily, Option<Arc<Vec<u8>>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(&family).cloned()) {
        return hit;
    }
    let candidates: &[&str] = match family {
        FontFamily::Sans => &["segoeui.ttf", "arial.ttf", "tahoma.ttf", "DejaVuSans.ttf"],
        FontFamily::Serif => &[
            "times.ttf",
            "georgia.ttf",
            "cambria.ttc",
            "DejaVuSerif.ttf",
        ],
        FontFamily::Mono => &["cour.ttf", "consola.ttf", "DejaVuSansMono.ttf"],
        FontFamily::Symbol => &["seguisym.ttf", "symbol.ttf", "DejaVuSans.ttf"],
    };
    let roots = [
        "C:\\Windows\\Fonts",
        "/usr/share/fonts/truetype/dejavu",
        "/usr/share/fonts/TTF",
        "/System/Library/Fonts",
    ];
    let mut found: Option<Arc<Vec<u8>>> = None;
    'outer: for root in roots {
        for name in candidates {
            let path = std::path::Path::new(root).join(name);
            if let Ok(bytes) = std::fs::read(&path) {
                if ttf_parser::Face::parse(&bytes, 0).is_ok() {
                    found = Some(Arc::new(bytes));
                    break 'outer;
                }
            }
        }
    }
    if let Ok(mut c) = cache.lock() {
        c.insert(family, found.clone());
    }
    found
}

/// Choose a substitute family from a PDF base-font name.
pub fn family_for_base_font(base: &str) -> FontFamily {
    let lower = base.to_ascii_lowercase();
    if lower.contains("courier") || lower.contains("mono") {
        FontFamily::Mono
    } else if lower.contains("times")
        || lower.contains("serif")
        || lower.contains("georgia")
        || lower.contains("garamond")
    {
        FontFamily::Serif
    } else if lower.contains("symbol") || lower.contains("dingbat") {
        FontFamily::Symbol
    } else {
        FontFamily::Sans
    }
}

/// A font ready for drawing and measuring.
pub struct LoadedFont {
    /// Embedded font program, or the OS substitute.
    pub data: Option<Arc<Vec<u8>>>,
    pub face_index: u32,
    pub units_per_em: f64,
    /// `true` when the font program came from the PDF, not the system.
    pub embedded: bool,
    /// Code → advance width, in 1/1000 text-space units.
    pub widths: HashMap<u16, f64>,
    pub default_width: f64,
    /// Explicit `/DW` width for composite CID fonts, taking priority over font metrics.
    pub cid_default_width: Option<f64>,
    /// Two-byte codes (composite fonts).
    pub two_byte: bool,
    pub encoding: SimpleEncoding,
    /// `/Differences`: code → Unicode.
    pub differences: HashMap<u8, u16>,
    /// Identity encodings map code → CID then CID → GID.
    pub cid_to_gid: Option<Vec<u16>>,
    pub base_font: String,
    pub ascent: f64,
    pub descent: f64,
}

impl LoadedFont {
    pub fn new(base_font: String) -> Self {
        let family = family_for_base_font(&base_font);
        let data = substitute_font(family);
        let (units_per_em, ascent, descent) = data
            .as_ref()
            .and_then(|d| ttf_parser::Face::parse(d, 0).ok())
            .map(|f| {
                (
                    f.units_per_em() as f64,
                    f.ascender() as f64 * 1000.0 / f.units_per_em() as f64,
                    f.descender() as f64 * 1000.0 / f.units_per_em() as f64,
                )
            })
            .unwrap_or((1000.0, 800.0, -200.0));
        Self {
            data,
            face_index: 0,
            units_per_em,
            embedded: false,
            widths: HashMap::new(),
            default_width: 500.0,
            cid_default_width: None,
            two_byte: false,
            encoding: SimpleEncoding::WinAnsi,
            differences: HashMap::new(),
            cid_to_gid: None,
            base_font,
            ascent,
            descent,
        }
    }

    /// Number of bytes a single character code occupies.
    pub fn code_len(&self) -> usize {
        if self.two_byte {
            2
        } else {
            1
        }
    }

    /// Resolve a character code to a Unicode scalar for text extraction.
    pub fn code_to_unicode(&self, code: u16) -> Option<char> {
        if self.two_byte {
            char::from_u32(code as u32)
        } else {
            let byte = (code & 0xFF) as u8;
            if let Some(u) = self.differences.get(&byte) {
                return char::from_u32(*u as u32);
            }
            decode_simple(byte, self.encoding).and_then(|u| char::from_u32(u as u32))
        }
    }

    fn resolved_gid(&self, code: u16) -> Option<u16> {
        if self.two_byte {
            // Identity-H: code is the CID.
            if let Some(map) = &self.cid_to_gid {
                return map.get(code as usize).copied().or(Some(code));
            }
            return Some(code);
        }
        let byte = (code & 0xFF) as u8;
        let unicode = if let Some(u) = self.differences.get(&byte) {
            *u as u32
        } else {
            decode_simple(byte, self.encoding).map(|u| u as u32)?
        };
        let data = self.data.as_ref()?;
        let face = ttf_parser::Face::parse(data, self.face_index).ok()?;
        let ch = char::from_u32(unicode)?;
        face.glyph_index(ch).map(|g| g.0)
    }

    /// Advance width for a character code, in 1/1000 text-space units.
    pub fn advance(&self, code: u16) -> f64 {
        if let Some(w) = self.widths.get(&code) {
            return *w;
        }
        if let Some(dw) = self.cid_default_width {
            return dw;
        }
        // Fall back to the font's own advance.
        if let (Some(data), Some(gid)) = (&self.data, self.resolved_gid(code)) {
            if let Ok(face) = ttf_parser::Face::parse(data, self.face_index) {
                if let Some(adv) = face.glyph_hor_advance(ttf_parser::GlyphId(gid)) {
                    return adv as f64 * 1000.0 / self.units_per_em;
                }
            }
        }
        self.default_width
    }

    /// Glyph outline in 1/1000 text-space units (y-up).
    pub fn glyph_path(&self, code: u16) -> Option<Path> {
        let data = self.data.as_ref()?;
        let gid = self.resolved_gid(code)?;
        let face = ttf_parser::Face::parse(data, self.face_index).ok()?;
        let mut builder = PathBuilder {
            path: Path::new(),
        };
        face.outline_glyph(ttf_parser::GlyphId(gid), &mut builder)?;
        if builder.path.is_empty() {
            return None;
        }
        let scale = 1000.0 / self.units_per_em;
        Some(builder.path.transform(&crate::matrix::Matrix::scale(scale, scale)))
    }

    /// Map a Unicode character to a code usable with [`advance`]/[`glyph_path`].
    pub fn unicode_to_code(&self, ch: char) -> Option<u16> {
        if self.two_byte {
            return Some(ch as u32 & 0xFFFF).map(|v| v as u16);
        }
        Some(ch as u32 as u16).filter(|c| *c < 256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_ansi_special_codes() {
        assert_eq!(decode_simple(b'A', SimpleEncoding::WinAnsi), Some(0x41));
        assert_eq!(decode_simple(0x80, SimpleEncoding::WinAnsi), Some(0x20AC));
        assert_eq!(decode_simple(0x95, SimpleEncoding::WinAnsi), Some(0x2022));
    }

    #[test]
    fn standard_and_win_ansi_diverge_correctly() {
        assert_eq!(decode_simple(0x27, SimpleEncoding::Standard), Some(0x2019));
        assert_eq!(decode_simple(0x27, SimpleEncoding::WinAnsi), Some(0x0027));
        assert_eq!(decode_simple(0x60, SimpleEncoding::Standard), Some(0x2018));
        assert_eq!(decode_simple(0x60, SimpleEncoding::WinAnsi), Some(0x0060));
        assert_eq!(decode_simple(0xAE, SimpleEncoding::Standard), Some(0xFB01));
        assert_eq!(decode_simple(0xAE, SimpleEncoding::WinAnsi), Some(0x00AE));
        assert_eq!(decode_simple(0xAF, SimpleEncoding::Standard), Some(0xFB02));
        assert_eq!(decode_simple(0xAF, SimpleEncoding::WinAnsi), Some(0x00AF));
    }

    #[test]
    fn glyph_names() {
        assert_eq!(glyph_name_to_unicode("A"), Some(0x41));
        assert_eq!(glyph_name_to_unicode("bullet"), Some(0x2022));
        assert_eq!(glyph_name_to_unicode("uni20AC"), Some(0x20AC));
        assert_eq!(glyph_name_to_unicode("uniab€"), None);
        assert_eq!(glyph_name_to_unicode("eacute"), None);
    }

    #[test]
    fn substitute_font_loads() {
        let fam = family_for_base_font("Helvetica");
        assert_eq!(fam, FontFamily::Sans);
        // On CI without system fonts this is a soft check.
        if let Some(data) = substitute_font(fam) {
            assert!(ttf_parser::Face::parse(&data, 0).is_ok());
            let font = LoadedFont::new("Helvetica".into());
            assert!(font.advance(b'A' as u16) > 0.0);
            assert!(font.glyph_path(b'A' as u16).is_some());
        }
    }

    #[test]
    fn embedded_font_metrics_are_sane() {
        let font = LoadedFont::new("Helvetica".into());
        let w = font.advance(b'A' as u16);
        assert!(w > 100.0 && w < 1200.0, "width {w} out of range");
    }
}
