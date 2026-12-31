//! Loading a PDF font dictionary into something the rasteriser can draw with.
//!
//! Embedded TrueType/OpenType programs are used directly. Everything else falls
//! back to a metrically similar system font, with the PDF's `/Widths` array
//! preserving layout so text does not reflow.

use std::collections::HashMap;
use std::sync::Arc;

use acroforge_cos::object::{Dict, Object};
use acroforge_cos::{decode_stream, Document};

use crate::font::{family_for_base_font, substitute_font, LoadedFont, SimpleEncoding};

/// A font plus its character-code-to-text mapping.
pub struct FontHandle {
    pub font: Arc<LoadedFont>,
    /// `/ToUnicode` mapping, code → UTF-8 text.
    pub to_unicode: HashMap<u16, String>,
    pub bold: bool,
    pub italic: bool,
}

impl FontHandle {
    /// Best-effort text for a character code.
    pub fn text_of(&self, code: u16) -> String {
        if let Some(s) = self.to_unicode.get(&code) {
            return s.clone();
        }
        self.font
            .code_to_unicode(code)
            .map(|c| c.to_string())
            .unwrap_or_default()
    }
}

fn get<'a>(doc: &'a Document, dict: &'a Dict, key: &str) -> Option<Object> {
    dict.get(key).map(|o| doc.resolve(o))
}

fn base_name(obj: Option<Object>) -> String {
    obj.and_then(|o| o.as_name().map(|s| s.to_string()))
        .unwrap_or_default()
}

/// Load a font dictionary.
pub fn load_font(doc: &Document, font_dict: &Dict) -> FontHandle {
    let subtype = base_name(get(doc, font_dict, "Subtype"));
    let base_font = base_name(get(doc, font_dict, "BaseFont"));
    let mut loaded = LoadedFont::new(base_font.clone());
    loaded.base_font = base_font.clone();

    let mut to_unicode = HashMap::new();
    if let Some(Object::Stream(s)) = get(doc, font_dict, "ToUnicode") {
        if let Ok(data) = decode_stream(&s) {
            to_unicode = parse_tounicode(&data);
        }
    }

    let mut bold = false;
    let mut italic = false;

    if subtype == "Type0" {
        loaded.two_byte = true;
        let descendants = get(doc, font_dict, "DescendantFonts")
            .and_then(|o| o.as_array().map(|a| a.to_vec()))
            .unwrap_or_default();
        if let Some(first) = descendants.first() {
            let cid = doc.resolve(first);
            if let Some(cid_dict) = cid.as_dict() {
                let descriptor = cid_dict
                    .get("FontDescriptor")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| o.as_dict().cloned());
                if let Some(desc) = &descriptor {
                    if let Some(bytes) = embedded_program(doc, desc) {
                        let face_index = 0;
                        if let Ok(face) = ttf_parser::Face::parse(&bytes, face_index) {
                            loaded.units_per_em = face.units_per_em() as f64;
                            loaded.ascent =
                                face.ascender() as f64 * 1000.0 / loaded.units_per_em;
                            loaded.descent =
                                face.descender() as f64 * 1000.0 / loaded.units_per_em;
                            loaded.data = Some(Arc::new(bytes));
                            loaded.embedded = true;
                        }
                    }
                    bold = descriptor_flags(desc).0;
                    italic = descriptor_flags(desc).1;
                }
                // /W: [c [w1 w2 ...] first last w]
                if let Some(w) = get(doc, cid_dict, "W").and_then(|o| o.as_array().map(|a| a.to_vec())) {
                    let mut i = 0;
                    while i < w.len() {
                        let Some(first) = doc.resolve(&w[i]).as_i64() else { break };
                        i += 1;
                        if i >= w.len() {
                            break;
                        }
                        let next = doc.resolve(&w[i]);
                        if let Some(list) = next.as_array() {
                            for (k, item) in list.iter().enumerate() {
                                let wid = doc.resolve(item).as_f64().unwrap_or(loaded.default_width);
                                loaded.widths.insert(
                                    (first + k as i64).clamp(0, 65535) as u16,
                                    wid,
                                );
                            }
                            i += 1;
                        } else {
                            let last = next.as_i64().unwrap_or(first);
                            i += 1;
                            let wid = w
                                .get(i)
                                .map(|o| doc.resolve(o))
                                .and_then(|o| o.as_f64())
                                .unwrap_or(loaded.default_width);
                            i += 1;
                            for c in first..=last.min(65535) {
                                loaded.widths.insert(c as u16, wid);
                            }
                        }
                    }
                }
            }
        }
        // Identity-H: two-byte codes are CIDs and map 1:1 to glyph indices.
        loaded.cid_to_gid = None;
        loaded.encoding = SimpleEncoding::Builtin;
    } else {
        loaded.encoding = match get(doc, font_dict, "Encoding") {
            Some(Object::Name(n)) => SimpleEncoding::from_name(&n.0),
            Some(Object::Dict(d)) => {
                let mut enc = base_name(d.get("BaseEncoding").map(|o| doc.resolve(o)));
                if enc.is_empty() {
                    enc = "StandardEncoding".into();
                }
                // /Differences: [code /name /name ...]
                if let Some(diffs) = d.get("Differences").and_then(|o| o.as_array()) {
                    let diffs = diffs.to_vec();
                    let mut code: i64 = 0;
                    for item in diffs {
                        match doc.resolve(&item) {
                            Object::Int(n) => code = n,
                            Object::Name(nm) => {
                                if let Some(u) = crate::font::glyph_name_to_unicode(nm.as_str()) {
                                    loaded.differences.insert(code.clamp(0, 255) as u8, u);
                                }
                                code += 1;
                            }
                            _ => {}
                        }
                    }
                }
                SimpleEncoding::from_name(&enc)
            }
            _ => SimpleEncoding::WinAnsi,
        };

        // Simple-font widths: /FirstChar plus /Widths.
        let first_char = get(doc, font_dict, "FirstChar")
            .and_then(|o| o.as_i64())
            .unwrap_or(0);
        if let Some(widths) = get(doc, font_dict, "Widths").and_then(|o| o.as_array().map(|a| a.to_vec())) {
            for (i, w) in widths.iter().enumerate() {
                let code = first_char + i as i64;
                if !(0..=255).contains(&code) {
                    continue;
                }
                if let Some(v) = doc.resolve(w).as_f64() {
                    loaded.widths.insert(code as u8 as u16, v);
                }
            }
            if let Some(first_w) = loaded.widths.get(&(first_char.clamp(0, 255) as u16)) {
                loaded.default_width = *first_w;
            }
        }

        // Embedded program, if the font is a TrueType/OpenType face.
        if let Some(desc) = get(doc, font_dict, "FontDescriptor").and_then(|o| o.as_dict().cloned()) {
            bold = descriptor_flags(&desc).0;
            italic = descriptor_flags(&desc).1;
            if let Some(bytes) = embedded_program(doc, &desc) {
                if let Ok(face) = ttf_parser::Face::parse(&bytes, 0) {
                    loaded.units_per_em = face.units_per_em() as f64;
                    loaded.ascent = face.ascender() as f64 * 1000.0 / loaded.units_per_em;
                    loaded.descent = face.descender() as f64 * 1000.0 / loaded.units_per_em;
                    loaded.data = Some(Arc::new(bytes));
                    loaded.embedded = true;
                }
            } else {
                // Keep the substitute but retune its family to the real name.
                let fam = family_for_base_font(&base_font);
                if let Some(data) = substitute_font(fam) {
                    if let Ok(face) = ttf_parser::Face::parse(&data, 0) {
                        loaded.units_per_em = face.units_per_em() as f64;
                        loaded.ascent = face.ascender() as f64 * 1000.0 / loaded.units_per_em;
                        loaded.descent = face.descender() as f64 * 1000.0 / loaded.units_per_em;
                        loaded.data = Some(data);
                    }
                }
            }
        } else if base_font.to_ascii_lowercase().contains("symbol")
            || base_font.to_ascii_lowercase().contains("dingbat")
        {
            loaded.encoding = SimpleEncoding::Builtin;
        }
    }

    FontHandle {
        font: Arc::new(loaded),
        to_unicode,
        bold,
        italic,
    }
}

fn descriptor_flags(desc: &Dict) -> (bool, bool) {
    let flags = desc.get("Flags").and_then(|o| o.as_i64()).unwrap_or(0);
    let weight = desc.get("FontWeight").and_then(|o| o.as_i64()).unwrap_or(0);
    let bold = flags & (1 << 18) != 0 || weight >= 600;
    let italic = flags & (1 << 6) != 0
        || desc
            .get("ItalicAngle")
            .and_then(|o| o.as_f64())
            .map(|a| a.abs() > 0.5)
            .unwrap_or(false);
    (bold, italic)
}

/// Extract an embedded font program suitable for `ttf-parser`.
fn embedded_program(doc: &Document, desc: &Dict) -> Option<Vec<u8>> {
    for key in ["FontFile2", "FontFile3", "FontFile"] {
        if let Some(Object::Stream(s)) = desc.get(key).map(|o| doc.resolve(o)) {
            if key == "FontFile" {
                // Type 1 (PostScript) programs are not supported by ttf-parser.
                continue;
            }
            if key == "FontFile3" {
                let subtype = s
                    .dict
                    .get("Subtype")
                    .and_then(|o| o.as_name())
                    .unwrap_or("");
                if subtype == "Type1C" || subtype == "CIDFontType0C" {
                    continue;
                }
            }
            if let Ok(bytes) = decode_stream(&s) {
                if ttf_parser::Face::parse(&bytes, 0).is_ok() {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

/// Parse the `bfchar`/`bfrange` sections of a ToUnicode CMap.
pub fn parse_tounicode(data: &[u8]) -> HashMap<u16, String> {
    let mut map = HashMap::new();
    let text = String::from_utf8_lossy(data);
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut i = 0usize;

    while i < tokens.len() {
        match tokens[i] {
            "beginbfchar" => {
                i += 1;
                while i + 1 < tokens.len() && tokens[i] != "endbfchar" {
                    if let (Some(src), Some(dst)) = (hex_bytes(tokens[i]), hex_bytes(tokens[i + 1])) {
                        map.insert(code_of(&src), utf16_be(&dst));
                    }
                    i += 2;
                }
            }
            "beginbfrange" => {
                i += 1;
                while i + 2 < tokens.len() && tokens[i] != "endbfrange" {
                    let (Some(lo), Some(hi)) = (hex_bytes(tokens[i]), hex_bytes(tokens[i + 1])) else {
                        i += 1;
                        continue;
                    };
                    let (start, end) = (code_of(&lo), code_of(&hi));
                    i += 2;
                    if i >= tokens.len() {
                        break;
                    }
                    if tokens[i].starts_with('[') {
                        // One destination per code, in sequence.
                        let mut code = start;
                        let mut j = i;
                        while j < tokens.len() && !tokens[j].contains(']') {
                            if let Some(dst) = hex_bytes(tokens[j]) {
                                map.insert(code, utf16_be(&dst));
                                code = code.wrapping_add(1);
                            }
                            j += 1;
                        }
                        if j < tokens.len() {
                            if let Some(dst) = hex_bytes(tokens[j]) {
                                map.insert(code, utf16_be(&dst));
                            }
                        }
                        i = j + 1;
                    } else {
                        if let Some(dst) = hex_bytes(tokens[i]) {
                            let base = utf16_units(&dst);
                            if !base.is_empty() {
                                let mut code = start;
                                let mut k = 0u16;
                                while code <= end {
                                    let mut units = base.clone();
                                    let last = units.len() - 1;
                                    units[last] = units[last].wrapping_add(k);
                                    map.insert(code, utf16_text(&units));
                                    k = k.wrapping_add(1);
                                    if code == u16::MAX {
                                        break;
                                    }
                                    code = code.wrapping_add(1);
                                }
                            }
                        }
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
    map
}

/// Decode a `<...>` hex token into its raw bytes.
fn hex_bytes(tok: &str) -> Option<Vec<u8>> {
    let t = tok.trim_matches(|c| c == '<' || c == '>' || c == '[' || c == ']');
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = Vec::new();
    let mut hi: Option<u8> = None;
    for ch in t.chars() {
        let v = ch.to_digit(16)? as u8;
        match hi.take() {
            None => hi = Some(v),
            Some(h) => out.push((h << 4) | v),
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    Some(out)
}

/// A source-code token: one byte is a simple-font code, two are a CID.
fn code_of(bytes: &[u8]) -> u16 {
    match bytes.len() {
        0 => 0,
        1 => bytes[0] as u16,
        _ => ((bytes[0] as u16) << 8) | bytes[1] as u16,
    }
}

/// Big-endian byte pairs become UTF-16 code units.
fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity((bytes.len() + 1) / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        units.push(((bytes[i] as u16) << 8) | bytes[i + 1] as u16);
        i += 2;
    }
    if i < bytes.len() {
        units.push(bytes[i] as u16);
    }
    units
}

fn utf16_be(bytes: &[u8]) -> String {
    utf16_text(&utf16_units(bytes))
}

fn utf16_text(units: &[u16]) -> String {
    let mut s = String::new();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u) && i + 1 < units.len() {
            let lo = units[i + 1];
            if (0xDC00..0xE000).contains(&lo) {
                let c = 0x10000 + ((u as u32 - 0xD800) << 10) + (lo as u32 - 0xDC00);
                if let Some(ch) = char::from_u32(c) {
                    s.push(ch);
                }
                i += 2;
                continue;
            }
        }
        if let Some(ch) = char::from_u32(u as u32) {
            s.push(ch);
        }
        i += 1;
    }
    s
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bfchar_cmap() {
        let cmap = b"/CIDInit /ProcSet findresource begin\n\
            1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
            2 beginbfchar\n<0001> <0041>\n<0002> <0042>\nendbfchar\n";
        let map = parse_tounicode(cmap);
        assert_eq!(map.get(&1).map(|s| s.as_str()), Some("A"));
        assert_eq!(map.get(&2).map(|s| s.as_str()), Some("B"));
    }

    #[test]
    fn parses_bfrange_cmap() {
        let cmap = b"1 beginbfrange\n<0010> <0012> <0030>\n<0020> <0021> [<0061> <0062>]\nendbfrange";
        let map = parse_tounicode(cmap);
        assert_eq!(map.get(&0x10).map(|s| s.as_str()), Some("0"));
        assert_eq!(map.get(&0x11).map(|s| s.as_str()), Some("1"));
        assert_eq!(map.get(&0x12).map(|s| s.as_str()), Some("2"));
        assert_eq!(map.get(&0x20).map(|s| s.as_str()), Some("a"));
        assert_eq!(map.get(&0x21).map(|s| s.as_str()), Some("b"));
    }

    #[test]
    fn surrogate_pairs_combine() {
        let s = utf16_text(&[0xD83D, 0xDE00]);
        assert_eq!(s, "😀");
    }
}
