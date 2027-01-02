//! Pro-tier PDF capabilities for AcroForge:
//! - Content-stream text replacement & true redaction stripping (`Tj`, `TJ`, `'`, `"`)
//! - Asymmetric Ed25519 digital signatures & verification (over exact `/ByteRange` SHA-256)
//! - XFDF comment import
//! - Attachment deletion
//! - Extended AcroForm builders (ComboBox, RadioButton, Signature field, tooltip)
//! - PDF `/PageLabels` numbering (Decimal, Roman, Alpha, Prefix)
//! - Print-ready PDF preparation (page ranges, grayscale, printer marks)
//! - HTML Compare Report export & deep COS Inspector summary
//! - Optional local offline Tesseract OCR bridge

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use acroforge_cos::{
    decode_stream, decode_text_string, encode_text_string, Dict, Document, Error, Object, Ref,
    Result, Stream,
};
use acroforge_ops::{
    add_printer_marks, collect_pages, display_to_user, extract_pages, page_content_bytes,
    pdf_escape_ascii, PageNode, PrinterMarksOptions,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::advanced::{convert_to_grayscale, CompareReport, SignatureInfo, SignatureStatus};
use crate::annotate::{add_mark, add_note, add_shape, encode_winansi_pdf_literal, AnnotStyle, Mark};
use crate::export_extra::xml_escape;
use crate::forms::read_fields;
use crate::metadata::now_pdf_date;

// ---------------------------------------------------------------------------
// Byte-preserving PDF content-stream lexer (shared with `advanced.rs`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentTokenKind {
    LiteralStr,
    HexStr,
    Name,
    ArrayStart,
    ArrayEnd,
    DictStart,
    DictEnd,
    InlineImage,
    Word,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ContentToken {
    pub kind: ContentTokenKind,
    pub start: usize,
    pub end: usize,
}

#[inline]
fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
fn is_pdf_delim(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// Tokenize a PDF content stream into exact byte spans while preserving comments,
/// whitespace, strings, and binary inline-image (`BI ... ID ... EI`) payloads.
pub(crate) fn lex_content_stream(raw: &[u8]) -> Vec<ContentToken> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let n = raw.len();
    let mut bracket_depth = 0usize;
    let mut dict_depth = 0usize;

    while i < n {
        let b = raw[i];
        if is_pdf_ws(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < n && raw[i] != b'\n' && raw[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let start = i;
            i += 1;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if raw[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if raw[i] == b'(' {
                    depth += 1;
                } else if raw[i] == b')' {
                    depth -= 1;
                }
                i += 1;
            }
            tokens.push(ContentToken {
                kind: ContentTokenKind::LiteralStr,
                start,
                end: i,
            });
            continue;
        }
        if b == b'<' {
            if i + 1 < n && raw[i + 1] == b'<' {
                dict_depth += 1;
                tokens.push(ContentToken {
                    kind: ContentTokenKind::DictStart,
                    start: i,
                    end: i + 2,
                });
                i += 2;
                continue;
            }
            let start = i;
            i += 1;
            while i < n && raw[i] != b'>' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            tokens.push(ContentToken {
                kind: ContentTokenKind::HexStr,
                start,
                end: i,
            });
            continue;
        }
        if b == b'>' && i + 1 < n && raw[i + 1] == b'>' {
            dict_depth = dict_depth.saturating_sub(1);
            tokens.push(ContentToken {
                kind: ContentTokenKind::DictEnd,
                start: i,
                end: i + 2,
            });
            i += 2;
            continue;
        }
        if b == b'[' {
            bracket_depth += 1;
            tokens.push(ContentToken {
                kind: ContentTokenKind::ArrayStart,
                start: i,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        if b == b']' {
            bracket_depth = bracket_depth.saturating_sub(1);
            tokens.push(ContentToken {
                kind: ContentTokenKind::ArrayEnd,
                start: i,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        if b == b'/' {
            let start = i;
            i += 1;
            while i < n && !is_pdf_ws(raw[i]) && !is_pdf_delim(raw[i]) {
                i += 1;
            }
            tokens.push(ContentToken {
                kind: ContentTokenKind::Name,
                start,
                end: i,
            });
            continue;
        }
        if is_pdf_delim(b) {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && !is_pdf_ws(raw[i]) && !is_pdf_delim(raw[i]) {
            i += 1;
        }
        let word = &raw[start..i];
        if word == b"BI" && bracket_depth == 0 && dict_depth == 0 {
            let end = skip_inline_image(raw, i);
            tokens.push(ContentToken {
                kind: ContentTokenKind::InlineImage,
                start,
                end,
            });
            i = end;
            continue;
        }
        tokens.push(ContentToken {
            kind: ContentTokenKind::Word,
            start,
            end: i,
        });
    }
    tokens
}

/// Skip an inline image dictionary and binary payload after `BI`, returning the
/// byte offset right after the terminating `EI` operator (or EOF if malformed).
fn skip_inline_image(raw: &[u8], after_bi: usize) -> usize {
    let n = raw.len();
    let mut i = after_bi;
    let mut data_start = None;
    while i < n {
        if is_pdf_ws(raw[i]) {
            i += 1;
            continue;
        }
        if raw[i] == b'%' {
            while i < n && raw[i] != b'\n' && raw[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if raw[i] == b'(' {
            i += 1;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if raw[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if raw[i] == b'(' {
                    depth += 1;
                } else if raw[i] == b')' {
                    depth -= 1;
                }
                i += 1;
            }
            continue;
        }
        if raw[i] == b'<' {
            if i + 1 < n && raw[i + 1] == b'<' {
                i += 2;
                continue;
            }
            i += 1;
            while i < n && raw[i] != b'>' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            continue;
        }
        if raw[i] == b'/' || raw[i] == b'[' || raw[i] == b']' || raw[i] == b'>' {
            i += 1;
            if raw[i - 1] == b'/' {
                while i < n && !is_pdf_ws(raw[i]) && !is_pdf_delim(raw[i]) {
                    i += 1;
                }
            }
            continue;
        }
        let s = i;
        while i < n && !is_pdf_ws(raw[i]) && !is_pdf_delim(raw[i]) {
            i += 1;
        }
        if &raw[s..i] == b"ID" {
            // Per ISO 32000-1 §8.9.7, a single white-space byte follows `ID`
            // (or CRLF when line-oriented).
            if i + 1 < n && raw[i] == b'\r' && raw[i + 1] == b'\n' {
                data_start = Some(i + 2);
            } else if i < n && is_pdf_ws(raw[i]) {
                data_start = Some(i + 1);
            } else {
                data_start = Some(i);
            }
            break;
        }
    }
    let Some(mut p) = data_start else {
        return n;
    };
    while p + 1 < n {
        if raw[p] == b'E' && raw[p + 1] == b'I' {
            let prev_ok = p > 0 && is_pdf_ws(raw[p - 1]);
            let next_ok = p + 2 >= n || is_pdf_ws(raw[p + 2]) || is_pdf_delim(raw[p + 2]);
            if prev_ok && next_ok && looks_like_post_ei(&raw[p + 2..]) {
                return p + 2;
            }
        }
        p += 1;
    }
    n
}

fn looks_like_post_ei(tail: &[u8]) -> bool {
    let mut i = 0usize;
    let limit = tail.len().min(64);
    while i < limit && is_pdf_ws(tail[i]) {
        i += 1;
    }
    if i >= tail.len() {
        return true;
    }
    let mut printable = 0usize;
    let mut checked = 0usize;
    while i < limit {
        let b = tail[i];
        checked += 1;
        if b.is_ascii_graphic() || is_pdf_ws(b) {
            printable += 1;
        }
        i += 1;
    }
    checked == 0 || printable * 10 >= checked * 9
}

// ---------------------------------------------------------------------------
// Content-stream text stripping & replacement (TRUE redaction + Edit Text)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct DecodedUnit {
    ch: char,
    tok_idx: usize,
    raw_start: usize,
    raw_end: usize,
}

#[derive(Clone)]
struct EncodedSpan {
    tok: ContentToken,
    is_hex: bool,
    is_utf16: bool,
}

fn decode_literal_units(raw: &[u8], tok: ContentToken, tok_idx: usize) -> Vec<DecodedUnit> {
    let mut units = Vec::new();
    let end = tok.end.saturating_sub(if tok.end > tok.start && raw[tok.end - 1] == b')' { 1 } else { 0 });
    let mut j = tok.start + 1;
    while j < end {
        let u_start = j;
        let c = raw[j];
        if c == b'\\' && j + 1 < end {
            let nx = raw[j + 1];
            match nx {
                b'n' => { units.push(DecodedUnit { ch: '\n', tok_idx, raw_start: u_start, raw_end: j + 2 }); j += 2; }
                b'r' => { units.push(DecodedUnit { ch: '\r', tok_idx, raw_start: u_start, raw_end: j + 2 }); j += 2; }
                b't' => { units.push(DecodedUnit { ch: '\t', tok_idx, raw_start: u_start, raw_end: j + 2 }); j += 2; }
                b'b' => { units.push(DecodedUnit { ch: '\x08', tok_idx, raw_start: u_start, raw_end: j + 2 }); j += 2; }
                b'f' => { units.push(DecodedUnit { ch: '\x0C', tok_idx, raw_start: u_start, raw_end: j + 2 }); j += 2; }
                b'(' | b')' | b'\\' => {
                    units.push(DecodedUnit { ch: nx as char, tok_idx, raw_start: u_start, raw_end: j + 2 });
                    j += 2;
                }
                b'\r' | b'\n' => {
                    j += 2;
                    if nx == b'\r' && j < end && raw[j] == b'\n' {
                        j += 1;
                    }
                }
                b'0'..=b'7' => {
                    let mut val = nx - b'0';
                    let mut step = 2;
                    if j + step < end && matches!(raw[j + step], b'0'..=b'7') {
                        val = val.wrapping_mul(8).wrapping_add(raw[j + step] - b'0');
                        step += 1;
                    }
                    if j + step < end && matches!(raw[j + step], b'0'..=b'7') {
                        val = val.wrapping_mul(8).wrapping_add(raw[j + step] - b'0');
                        step += 1;
                    }
                    units.push(DecodedUnit {
                        ch: decode_text_string(&[val]).chars().next().unwrap_or(val as char),
                        tok_idx,
                        raw_start: u_start,
                        raw_end: j + step,
                    });
                    j += step;
                }
                _ => {
                    units.push(DecodedUnit { ch: nx as char, tok_idx, raw_start: u_start, raw_end: j + 2 });
                    j += 2;
                }
            }
            continue;
        }
        units.push(DecodedUnit {
            ch: decode_text_string(&[c]).chars().next().unwrap_or(c as char),
            tok_idx,
            raw_start: u_start,
            raw_end: j + 1,
        });
        j += 1;
    }
    units
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + b - b'a'),
        b'A'..=b'F' => Some(10 + b - b'A'),
        _ => None,
    }
}

fn decode_hex_units(
    raw: &[u8],
    tok: ContentToken,
    tok_idx: usize,
    tounicode: Option<&HashMap<Vec<u8>, String>>,
) -> (Vec<DecodedUnit>, bool) {
    let end = tok.end.saturating_sub(if tok.end > tok.start && raw[tok.end - 1] == b'>' { 1 } else { 0 });
    let mut nibbles: Vec<(u8, usize)> = Vec::new();
    let mut j = tok.start + 1;
    while j < end {
        if let Some(v) = hex_nibble(raw[j]) {
            nibbles.push((v, j));
        }
        j += 1;
    }
    let mut bytes_with_spans: Vec<(u8, usize, usize)> = Vec::new();
    let mut k = 0usize;
    while k < nibbles.len() {
        let (hi, s0) = nibbles[k];
        let (lo, e0) = if k + 1 < nibbles.len() {
            (nibbles[k + 1].0, nibbles[k + 1].1 + 1)
        } else {
            (0, s0 + 1)
        };
        bytes_with_spans.push(((hi << 4) | lo, s0, e0));
        k += 2;
    }

    if let Some(cmap) = tounicode {
        let mut units = Vec::new();
        let mut pos = 0usize;
        let mut matched_two = false;
        while pos < bytes_with_spans.len() {
            if pos + 1 < bytes_with_spans.len() {
                let code2 = vec![bytes_with_spans[pos].0, bytes_with_spans[pos + 1].0];
                if let Some(mapped) = cmap.get(&code2) {
                    matched_two = true;
                    let rs = bytes_with_spans[pos].1;
                    let re = bytes_with_spans[pos + 1].2;
                    for ch in mapped.chars() {
                        units.push(DecodedUnit { ch, tok_idx, raw_start: rs, raw_end: re });
                    }
                    pos += 2;
                    continue;
                }
            }
            let code1 = vec![bytes_with_spans[pos].0];
            if let Some(mapped) = cmap.get(&code1) {
                let rs = bytes_with_spans[pos].1;
                let re = bytes_with_spans[pos].2;
                for ch in mapped.chars() {
                    units.push(DecodedUnit { ch, tok_idx, raw_start: rs, raw_end: re });
                }
                pos += 1;
                continue;
            }
            let (b, rs, re) = bytes_with_spans[pos];
            units.push(DecodedUnit {
                ch: decode_text_string(&[b]).chars().next().unwrap_or(b as char),
                tok_idx,
                raw_start: rs,
                raw_end: re,
            });
            pos += 1;
        }
        return (units, matched_two);
    }

    // Heuristic for unmapped UTF-16BE / 2-byte Identity-H ASCII hex strings (`<00530045...>`).
    let looks_utf16_ascii = bytes_with_spans.len() >= 2
        && bytes_with_spans.len() % 2 == 0
        && bytes_with_spans.chunks_exact(2).all(|c| c[0].0 == 0x00 && c[1].0 >= 0x20);
    if looks_utf16_ascii {
        let units = bytes_with_spans
            .chunks_exact(2)
            .map(|c| DecodedUnit {
                ch: c[1].0 as char,
                tok_idx,
                raw_start: c[0].1,
                raw_end: c[1].2,
            })
            .collect();
        return (units, true);
    }

    let units = bytes_with_spans
        .into_iter()
        .map(|(b, rs, re)| DecodedUnit {
            ch: decode_text_string(&[b]).chars().next().unwrap_or(b as char),
            tok_idx,
            raw_start: rs,
            raw_end: re,
        })
        .collect();
    (units, false)
}

fn encode_replacement_for_token(repl: &str, is_hex: bool, is_utf16: bool) -> Vec<u8> {
    if repl.is_empty() {
        return Vec::new();
    }
    if is_hex {
        let mut out = String::with_capacity(repl.len() * if is_utf16 { 4 } else { 2 });
        if is_utf16 {
            for u in repl.encode_utf16() {
                out.push_str(&format!("{u:04X}"));
            }
        } else {
            for ch in repl.chars() {
                let b = crate::annotate::char_to_winansi(ch).unwrap_or(b'?');
                out.push_str(&format!("{b:02X}"));
            }
        }
        out.into_bytes()
    } else {
        encode_winansi_pdf_literal(repl, false).unwrap_or_default()
    }
}

fn parse_tounicode_cmap(data: &[u8]) -> HashMap<Vec<u8>, String> {
    let mut map = HashMap::new();
    let text = String::from_utf8_lossy(data);
    let mut lines = text.lines();
    let parse_hex_bytes = |tok: &str| -> Option<Vec<u8>> {
        let s = tok.trim().strip_prefix('<')?.strip_suffix('>')?;
        let mut out = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            let hi = hex_nibble(bytes[i])?;
            let lo = hex_nibble(bytes[i + 1])?;
            out.push((hi << 4) | lo);
            i += 2;
        }
        Some(out)
    };
    let decode_utf16_str = |bytes: &[u8]| -> String {
        let u: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    };

    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.ends_with("beginbfchar") {
            while let Some(entry) = lines.next() {
                let et = entry.trim();
                if et.starts_with("endbfchar") {
                    break;
                }
                let parts: Vec<&str> = et.split_whitespace().collect();
                if parts.len() >= 2 {
                    if let (Some(src), Some(dst)) = (parse_hex_bytes(parts[0]), parse_hex_bytes(parts[1])) {
                        map.insert(src, decode_utf16_str(&dst));
                    }
                }
            }
        } else if trimmed.ends_with("beginbfrange") {
            while let Some(entry) = lines.next() {
                let et = entry.trim();
                if et.starts_with("endbfrange") {
                    break;
                }
                let parts: Vec<&str> = et.split_whitespace().collect();
                if parts.len() >= 3 && parts[2].starts_with('<') {
                    if let (Some(lo), Some(hi), Some(dst)) = (
                        parse_hex_bytes(parts[0]),
                        parse_hex_bytes(parts[1]),
                        parse_hex_bytes(parts[2]),
                    ) {
                        if lo.len() == hi.len() && lo.len() <= 2 && dst.len() >= 2 {
                            let start_val = lo.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32);
                            let end_val = hi.iter().fold(0u32, |acc, &b| (acc << 8) | b as u32);
                            let mut dst_val = u16::from_be_bytes([dst[0], dst[1]]) as u32;
                            for code in start_val..=end_val.min(start_val.saturating_add(4096)) {
                                let key = if lo.len() == 1 {
                                    vec![code as u8]
                                } else {
                                    vec![(code >> 8) as u8, code as u8]
                                };
                                if let Some(ch) = char::from_u32(dst_val) {
                                    map.insert(key, ch.to_string());
                                }
                                dst_val += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

fn page_font_tounicode_maps(doc: &Document, page: &PageNode) -> HashMap<String, HashMap<Vec<u8>, String>> {
    let mut out = HashMap::new();
    let Some(res) = page.effective("Resources").map(|o| doc.resolve(o)) else {
        return out;
    };
    let Some(fonts) = res.as_dict().and_then(|d| d.get("Font")).map(|o| doc.resolve(o)) else {
        return out;
    };
    let Some(fdict) = fonts.as_dict() else {
        return out;
    };
    for (name, val) in fdict {
        let obj = doc.resolve(val);
        let Some(tu_obj) = obj.as_dict().and_then(|d| d.get("ToUnicode")).map(|o| doc.resolve(o)) else {
            continue;
        };
        if let Object::Stream(s) = tu_obj {
            if let Ok(decoded) = decode_stream(&s) {
                let cmap = parse_tounicode_cmap(&decoded);
                if !cmap.is_empty() {
                    out.insert(name.clone(), cmap);
                }
            }
        }
    }
    out
}

/// Replace `old` with `new` inside operands of text-showing operators (`Tj`, `TJ`, `'`, `"`)
/// while preserving comments, whitespace, inline-image binary payloads (`BI ... ID ... EI`),
/// and every untouched byte outside each matched span verbatim.
pub fn replace_in_content_stream(raw: &[u8], old: &str, new: &str, case_sensitive: bool) -> (Vec<u8>, usize) {
    replace_in_content_stream_with_cmaps(raw, old, new, case_sensitive, None)
}

fn replace_in_content_stream_with_cmaps(
    raw: &[u8],
    old: &str,
    new: &str,
    case_sensitive: bool,
    cmaps: Option<&HashMap<String, HashMap<Vec<u8>, String>>>,
) -> (Vec<u8>, usize) {
    if old.is_empty() {
        return (raw.to_vec(), 0);
    }
    let tokens = lex_content_stream(raw);
    if tokens.is_empty() {
        return (raw.to_vec(), 0);
    }

    // Byte-range replacements to apply directly to `raw`, sorted and non-overlapping.
    let mut edits: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let mut count = 0usize;
    let mut active_font: Option<String> = None;
    let mut operands: Vec<usize> = Vec::new();
    let mut in_array = false;
    let mut array_items: Vec<usize> = Vec::new();
    let mut dict_depth = 0usize;

    for idx in 0..tokens.len() {
        let tok = tokens[idx];
        match tok.kind {
            ContentTokenKind::DictStart => {
                dict_depth += 1;
            }
            ContentTokenKind::DictEnd => {
                dict_depth = dict_depth.saturating_sub(1);
            }
            ContentTokenKind::InlineImage => {
                operands.clear();
            }
            ContentTokenKind::ArrayStart if dict_depth == 0 => {
                in_array = true;
                array_items.clear();
                operands.push(idx);
            }
            ContentTokenKind::ArrayEnd if dict_depth == 0 => {
                in_array = false;
            }
            ContentTokenKind::LiteralStr | ContentTokenKind::HexStr | ContentTokenKind::Name if dict_depth == 0 => {
                if in_array {
                    array_items.push(idx);
                } else {
                    operands.push(idx);
                }
            }
            ContentTokenKind::Word if dict_depth == 0 => {
                if in_array {
                    continue;
                }
                let word = &raw[tok.start..tok.end];
                if word == b"Tf" {
                    if operands.len() >= 2 {
                        let f_tok = tokens[operands[operands.len() - 2]];
                        if f_tok.kind == ContentTokenKind::Name {
                            let fname = String::from_utf8_lossy(&raw[f_tok.start + 1..f_tok.end]).into_owned();
                            active_font = Some(fname);
                        }
                    }
                    operands.clear();
                    continue;
                }
                let active_cmap = active_font
                    .as_deref()
                    .and_then(|f| cmaps.and_then(|m| m.get(f)));

                let target_tok_indices: Vec<usize> = match word {
                    b"Tj" | b"'" | b"\"" => operands
                        .last()
                        .copied()
                        .filter(|&ti| {
                            matches!(
                                tokens[ti].kind,
                                ContentTokenKind::LiteralStr | ContentTokenKind::HexStr
                            )
                        })
                        .into_iter()
                        .collect(),
                    b"TJ" => {
                        if operands
                            .last()
                            .map(|&ti| tokens[ti].kind == ContentTokenKind::ArrayStart)
                            .unwrap_or(false)
                        {
                            array_items.clone()
                        } else {
                            Vec::new()
                        }
                    }
                    _ => {
                        operands.clear();
                        array_items.clear();
                        continue;
                    }
                };

                if !target_tok_indices.is_empty() {
                    let mut spans = Vec::with_capacity(target_tok_indices.len());
                    let mut combined = String::new();
                    let mut unit_offsets: Vec<(usize, usize, DecodedUnit)> = Vec::new();
                    for ti in target_tok_indices {
                        let st = tokens[ti];
                        let (units, is_hex, is_utf16) = match st.kind {
                            ContentTokenKind::LiteralStr => {
                                (decode_literal_units(raw, st, ti), false, false)
                            }
                            ContentTokenKind::HexStr => {
                                let (u, u16_flag) = decode_hex_units(raw, st, ti, active_cmap);
                                (u, true, u16_flag)
                            }
                            _ => continue,
                        };
                        for u in &units {
                            let bs = combined.len();
                            combined.push(u.ch);
                            let be = combined.len();
                            unit_offsets.push((bs, be, *u));
                        }
                        spans.push(EncodedSpan {
                            tok: st,
                            is_hex,
                            is_utf16,
                        });
                    }

                    let ranges = if case_sensitive {
                        combined
                            .match_indices(old)
                            .map(|(s, m)| (s, s + m.len()))
                            .collect::<Vec<_>>()
                    } else {
                        crate::search::find_all(&combined, old, false)
                    };

                    if !ranges.is_empty() {
                        count += ranges.len();
                        for (ms, me) in ranges {
                            let matched: Vec<DecodedUnit> = unit_offsets
                                .iter()
                                .filter(|(bs, be, _)| *be > ms && *bs < me)
                                .map(|(_, _, u)| *u)
                                .collect();
                            let Some(first) = matched.first() else { continue };
                            let Some(last) = matched.last() else { continue };

                            // Replace inside each touched token while leaving untouched bytes outside verbatim.
                            let mut by_tok: Vec<(usize, usize, usize)> = Vec::new();
                            for u in &matched {
                                match by_tok.last_mut() {
                                    Some((ti, rs, re)) if *ti == u.tok_idx => {
                                        *rs = (*rs).min(u.raw_start);
                                        *re = (*re).max(u.raw_end);
                                    }
                                    _ => by_tok.push((u.tok_idx, u.raw_start, u.raw_end)),
                                }
                            }
                            let _ = &last;
                            for (ti, rs, re) in by_tok {
                                let repl_bytes = if ti == first.tok_idx {
                                    let sp = spans.iter().find(|s| s.tok.start == tokens[ti].start);
                                    let (is_hex, is_utf16) = sp
                                        .map(|s| (s.is_hex, s.is_utf16))
                                        .unwrap_or((false, false));
                                    encode_replacement_for_token(new, is_hex, is_utf16)
                                } else {
                                    Vec::new()
                                };
                                edits.push((rs, re, repl_bytes));
                            }
                        }
                    }
                }
                operands.clear();
                array_items.clear();
            }
            _ => {}
        }
    }

    if edits.is_empty() {
        return (raw.to_vec(), 0);
    }

    edits.sort_by_key(|(s, e, _)| (*s, *e));
    let mut out = Vec::with_capacity(raw.len());
    let mut cursor = 0usize;
    for (s, e, repl) in edits {
        if s < cursor {
            continue;
        }
        out.extend_from_slice(&raw[cursor..s]);
        out.extend_from_slice(&repl);
        cursor = e;
    }
    out.extend_from_slice(&raw[cursor..]);
    (out, count)
}

/// Replace text inside page content streams across the entire document.
/// Returns `(updated_pdf_bytes, total_replacements)`.
pub fn replace_text_in_pdf(
    doc: &Document,
    old: &str,
    new: &str,
    case_sensitive: bool,
) -> Result<(Vec<u8>, usize)> {
    if old.is_empty() {
        return Err(Error::Unsupported("search text cannot be empty".into()));
    }
    let pages = collect_pages(doc)?;
    let mut writer = crate::metadata::incremental_writer(doc);
    let mut total_hits = 0usize;

    for page in &pages {
        let Some(page_ref) = page.r else { continue };
        let raw = page_content_bytes(doc, page);
        if raw.is_empty() {
            continue;
        }
        let cmaps = page_font_tounicode_maps(doc, page);
        let cmap_ref = if cmaps.is_empty() { None } else { Some(&cmaps) };
        let (updated, hits) = replace_in_content_stream_with_cmaps(&raw, old, new, case_sensitive, cmap_ref);
        if hits == 0 {
            continue;
        }
        total_hits += hits;
        let stream = compress_stream(&updated);
        let cref = writer.allocate(Object::Stream(stream));
        let mut pdict = page.dict.clone();
        pdict.insert("Contents".into(), Object::Ref(cref));
        writer.put(page_ref.num, Object::Dict(pdict));
    }

    if total_hits == 0 {
        return Err(Error::Unsupported(format!("text '{old}' not found in content streams")));
    }
    Ok((writer.finish()?, total_hits))
}

/// Strip multiple text targets permanently from a single page's content stream
/// (handles literal strings, hex strings, UTF-16BE/ToUnicode hex, and multi-operand `TJ` arrays).
pub fn strip_texts_from_page_stream(
    doc: &Document,
    page_index: usize,
    targets: &[String],
) -> Result<(Vec<u8>, usize)> {
    let pages = collect_pages(doc)?;
    let Some(page) = pages.get(page_index) else {
        return Err(Error::Unsupported("page out of range".into()));
    };
    let Some(page_ref) = page.r else {
        return Err(Error::Unsupported("page is not indirect".into()));
    };
    let cmaps = page_font_tounicode_maps(doc, page);
    let cmap_ref = if cmaps.is_empty() { None } else { Some(&cmaps) };
    let mut cur = page_content_bytes(doc, page);
    let mut total_hits = 0usize;
    for t in targets {
        let trimmed = t.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (next, hits) = replace_in_content_stream_with_cmaps(&cur, trimmed, "", false, cmap_ref);
        if hits > 0 {
            cur = next;
            total_hits += hits;
        }
    }
    if total_hits == 0 {
        return Ok((doc.raw_bytes().to_vec(), 0));
    }
    let mut writer = crate::metadata::incremental_writer(doc);
    let cref = writer.allocate(Object::Stream(compress_stream(&cur)));
    let mut pdict = page.dict.clone();
    pdict.insert("Contents".into(), Object::Ref(cref));
    writer.put(page_ref.num, Object::Dict(pdict));
    Ok((writer.finish()?, total_hits))
}

fn compress_stream(bytes: &[u8]) -> Stream {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    if enc.write_all(bytes).is_ok() {
        if let Ok(comp) = enc.finish() {
            if comp.len() + 16 < bytes.len() {
                let mut d = Dict::new();
                d.insert("Filter".into(), Object::name("FlateDecode"));
                return Stream::new(d, comp);
            }
        }
    }
    Stream::new(Dict::new(), bytes.to_vec())
}

// ---------------------------------------------------------------------------
// Asymmetric Ed25519 Digital Signatures
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ed25519CertInfo {
    pub field_name: String,
    pub signer: String,
    pub reason: String,
    pub location: String,
    pub date: String,
    pub public_key_b64: String,
    pub valid: bool,
    pub algorithm: String,
    pub message: String,
}

/// Sign a PDF document using a fresh CSPRNG **Ed25519 asymmetric keypair** over the
/// exact `/ByteRange` SHA-256 digest, embedding the public verifying key and visible seal.
/// Returns `(signed_pdf_bytes, public_key_base64)`.
pub fn sign_document_ed25519(
    doc: &Document,
    signer: &str,
    reason: &str,
    location: &str,
    page_index: usize,
    rect_display: [f64; 4],
) -> Result<(Vec<u8>, String)> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let w = (rect[2] - rect[0]).abs().max(165.0);
    let h = (rect[3] - rect[1]).abs().max(52.0);
    let date = now_pdf_date();

    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed)
        .map_err(|e| Error::Filter(format!("CSPRNG failed: {e}")))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();
    let pub_bytes = verifying_key.to_bytes();
    let pub_b64 = B64.encode(pub_bytes);

    let mut writer = crate::metadata::incremental_writer(doc);
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (
            *r,
            doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default(),
        ),
        Some(Object::Dict(d)) => (writer.allocate(Object::Null), d.clone()),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    // 64-byte raw Ed25519 signature placeholder (128 hex chars).
    // Uses private AcroForge Filter/SubFilter so readers do not mistake it for DER PKCS#7.
    let placeholder = vec![0u8; 64];
    let mut sig = Dict::new();
    sig.insert("Type".into(), Object::name("Sig"));
    sig.insert("Filter".into(), Object::name("AcroForge.Ed25519"));
    sig.insert("SubFilter".into(), Object::name("acroforge.ed25519.raw"));
    sig.insert("AFAlg".into(), Object::name("Ed25519-SHA256"));
    sig.insert("AFPubKey".into(), Object::Str(pub_bytes.to_vec()));
    sig.insert("Name".into(), Object::Str(encode_text_string(signer)));
    sig.insert("Reason".into(), Object::Str(encode_text_string(reason)));
    sig.insert("Location".into(), Object::Str(encode_text_string(location)));
    sig.insert("M".into(), Object::Str(encode_text_string(&date)));
    sig.insert(
        "ByteRange".into(),
        Object::Array(vec![
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
            Object::Int(1_000_000_000),
        ]),
    );
    sig.insert("Contents".into(), Object::Str(placeholder));
    let sig_ref = writer.allocate(Object::Dict(sig));

    let font_ref = writer.allocate(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut fonts = Dict::new();
    fonts.insert("AFSig".into(), Object::Ref(font_ref));
    let mut res = Dict::new();
    res.insert("Font".into(), Object::Dict(fonts));

    let ap_stream = format!(
        "q\n0.94 0.96 1 rg 0 0 {w:.2} {h:.2} re f\n\
         0.09 0.34 0.96 RG 1.4 w 0.7 0.7 {:.2} {:.2} re S\n\
         0.09 0.34 0.96 rg BT /AFSig 8.5 Tf 1 0 0 1 8 {:.2} Tm (Digitally signed by {}) Tj ET\n\
         0.18 0.20 0.26 rg BT /AFSig 7.0 Tf 1 0 0 1 8 {:.2} Tm (Reason: {}) Tj ET\n\
         0.32 0.36 0.44 rg BT /AFSig 6.0 Tf 1 0 0 1 8 8 Tm ({} | Ed25519-SHA256 | Key {}...) Tj ET\nQ\n",
        w - 1.4,
        h - 1.4,
        h - 15.0,
        pdf_escape_ascii(signer),
        h - 27.0,
        pdf_escape_ascii(reason),
        pdf_escape_ascii(&date),
        &pub_b64[..8.min(pub_b64.len())]
    );
    let mut ap_dict = Dict::new();
    ap_dict.insert("Type".into(), Object::name("XObject"));
    ap_dict.insert("Subtype".into(), Object::name("Form"));
    ap_dict.insert(
        "BBox".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(w), Object::Real(h)]),
    );
    ap_dict.insert("Resources".into(), Object::Dict(res));
    let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_dict, ap_stream.into_bytes())));

    let mut widget = Dict::new();
    widget.insert("Type".into(), Object::name("Annot"));
    widget.insert("Subtype".into(), Object::name("Widget"));
    widget.insert("FT".into(), Object::name("Sig"));
    widget.insert("T".into(), Object::Str(encode_text_string(&format!("Signature{}", sig_ref.num))));
    widget.insert("V".into(), Object::Ref(sig_ref));
    widget.insert(
        "Rect".into(),
        Object::Array(vec![
            Object::Real(rect[0]),
            Object::Real(rect[1]),
            Object::Real(rect[0] + w),
            Object::Real(rect[1] + h),
        ]),
    );
    widget.insert("F".into(), Object::Int(132));
    widget.insert("P".into(), Object::Ref(page_ref));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    widget.insert("AP".into(), Object::Dict(ap));
    let widget_ref = writer.allocate(Object::Dict(widget));

    let mut fields = af_dict
        .get("Fields")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    fields.push(Object::Ref(widget_ref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    af_dict.insert("SigFlags".into(), Object::Int(3));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(widget_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));

    let mut out = writer.finish()?;

    // Patch ByteRange and sign SHA-256 digest with Ed25519 private key.
    let contents_needle = format!("<{}>", "00".repeat(64));
    let br_needle = "[1000000000 1000000000 1000000000 1000000000]";
    let Some(c_pos) = out.windows(contents_needle.len()).rposition(|w| w == contents_needle.as_bytes()) else {
        return Ok((out, pub_b64));
    };
    let c_end = c_pos + contents_needle.len();
    let (b0, l0, b1, l1) = (0usize, c_pos, c_end, out.len().saturating_sub(c_end));
    let br_rep = format!("[{b0:010} {l0:010} {b1:010} {l1:010}]");
    if let Some(br_pos) = out.windows(br_needle.len()).rposition(|w| w == br_needle.as_bytes()) {
        if br_rep.len() == br_needle.len() {
            out[br_pos..br_pos + br_needle.len()].copy_from_slice(br_rep.as_bytes());
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(&out[b0..b0 + l0]);
    hasher.update(&out[b1..b1 + l1]);
    let digest = hasher.finalize();
    let signature: Signature = signing_key.sign(&digest);
    let hex: String = signature.to_bytes().iter().map(|b| format!("{b:02X}")).collect();
    out[c_pos..c_end].copy_from_slice(format!("<{hex}>").as_bytes());

    Ok((out, pub_b64))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn load_env_trusted_keys() -> Vec<[u8; 32]> {
    let Ok(val) = std::env::var("ACROFORGE_TRUSTED_ED25519_KEYS") else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for part in val.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Ok(bytes) = B64.decode(p) {
            if let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
                keys.push(arr);
                continue;
            }
        }
        if p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut arr = [0u8; 32];
            for (i, slot) in arr.iter_mut().enumerate() {
                if let Ok(b) = u8::from_str_radix(&p[i * 2..i * 2 + 2], 16) {
                    *slot = b;
                }
            }
            keys.push(arr);
        }
    }
    keys
}

fn byte_range_covers_full_file(raw: &[u8], br: &[usize]) -> bool {
    if br.len() != 4 || br[0] != 0 {
        return false;
    }
    let Some(end0) = br[0].checked_add(br[1]) else { return false };
    let Some(end1) = br[2].checked_add(br[3]) else { return false };
    if end0 >= br[2] || end1 != raw.len() {
        return false;
    }
    let gap = raw[end0..br[2]].trim_ascii();
    gap.len() >= 2
        && gap.first() == Some(&b'<')
        && gap.last() == Some(&b'>')
        && gap[1..gap.len() - 1].iter().all(|b| b.is_ascii_hexdigit() || is_pdf_ws(*b))
}

/// Cryptographically verify Ed25519 signatures (plus legacy SHA-256 ByteRange seals)
/// using trusted keys configured via `ACROFORGE_TRUSTED_ED25519_KEYS` (if any).
pub fn verify_signatures_full(doc: &Document) -> Vec<SignatureInfo> {
    let trusted = load_env_trusted_keys();
    verify_signatures_with_trusted_keys(doc, &trusted)
}

/// Cryptographically verify signatures against an explicit list of trusted Ed25519 public keys.
pub fn verify_signatures_with_trusted_keys(
    doc: &Document,
    trusted_keys: &[[u8; 32]],
) -> Vec<SignatureInfo> {
    let Ok(fields) = read_fields(doc) else { return Vec::new() };
    let raw = doc.raw_bytes();
    let mut out = Vec::new();
    for f in fields {
        if !matches!(f.kind, crate::forms::FieldKind::Signature) {
            continue;
        }
        let Some(fnum) = f.ref_num else { continue };
        let Ok(fobj) = doc.get_ref(Ref::new(fnum, 0)) else { continue };
        let Some(vref) = fobj.as_dict().and_then(|d| d.get("V")) else {
            out.push(SignatureInfo {
                field_name: f.name,
                signer: "(unsigned)".into(),
                reason: String::new(),
                location: String::new(),
                date: String::new(),
                valid: false,
                message: "Signature field is unsigned.".into(),
                status: SignatureStatus::Unsigned,
                trusted: false,
                covers_full_file: false,
                key_fingerprint: None,
            });
            continue;
        };
        let vobj = doc.resolve(vref);
        let Some(sig) = vobj.as_dict() else { continue };
        let text = |k: &str| {
            sig.get(k)
                .and_then(|o| o.as_str_bytes())
                .map(decode_text_string)
                .unwrap_or_default()
        };
        let filter = sig.get("Filter").and_then(|o| o.as_name()).unwrap_or("");
        let sub_filter = sig.get("SubFilter").and_then(|o| o.as_name()).unwrap_or("");
        let stored = sig.get("Contents").and_then(|o| o.as_str_bytes()).unwrap_or(&[]);
        let br: Vec<usize> = sig
            .get("ByteRange")
            .and_then(|o| o.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_i64()).map(|x| x.max(0) as usize).collect())
            .unwrap_or_default();

        let range_ok = br.len() == 4
            && br[0].checked_add(br[1]).map(|e| e <= raw.len()).unwrap_or(false)
            && br[2].checked_add(br[3]).map(|e| e <= raw.len()).unwrap_or(false);
        let covers_full_file = range_ok && byte_range_covers_full_file(raw, &br);

        let is_ed25519_sig = stored.len() == 64
            && ((filter == "AcroForge.Ed25519" && sub_filter == "acroforge.ed25519.raw")
                || (filter == "Adobe.PPKLite" && sig.get("AFPubKey").is_some()));
        let is_sha256_seal = stored.len() == 32
            && ((filter == "AcroForge.SHA256" && sub_filter == "acroforge.sha256.seal")
                || (filter == "Adobe.PPKLite" && sub_filter == "adbe.pkcs7.detached"));

        let partial_note = if !covers_full_file {
            " Document was modified after signing (incremental update outside signed /ByteRange)."
        } else {
            ""
        };

        let (valid, trusted, status, key_fingerprint, message) = if range_ok && is_ed25519_sig {
            if let Some(pk_bytes) = sig.get("AFPubKey").and_then(|o| o.as_str_bytes()) {
                let mut hasher = Sha256::new();
                hasher.update(&raw[br[0]..br[0] + br[1]]);
                hasher.update(&raw[br[2]..br[2] + br[3]]);
                let digest = hasher.finalize();
                let pk_arr: Option<[u8; 32]> = pk_bytes.try_into().ok();
                let sig_arr: Option<[u8; 64]> = stored.try_into().ok();
                match (pk_arr, pk_arr.and_then(|b| VerifyingKey::from_bytes(&b).ok()), sig_arr) {
                    (Some(pk_raw), Some(vk), Some(sb)) => {
                        let fp = sha256_hex(&pk_raw);
                        let signature = Signature::from_bytes(&sb);
                        if vk.verify(&digest, &signature).is_ok() {
                            let is_trusted = trusted_keys.iter().any(|tk| tk == &pk_raw);
                            let legacy_note = if filter == "Adobe.PPKLite" {
                                " [legacy non-CMS Filter]"
                            } else {
                                ""
                            };
                            if is_trusted {
                                (
                                    true,
                                    true,
                                    SignatureStatus::Trusted,
                                    Some(fp.clone()),
                                    format!("Ed25519 signature VERIFIED against trusted key (AcroForge-only format{legacy_note}; SHA-256: {fp}).{partial_note}"),
                                )
                            } else {
                                (
                                    true,
                                    false,
                                    SignatureStatus::IntegrityOnlyUntrusted,
                                    Some(fp.clone()),
                                    format!("Ed25519 integrity intact (AcroForge-only format{legacy_note}), but signer identity is SELF-ASSERTED and UNTRUSTED (key SHA-256: {fp}).{partial_note}"),
                                )
                            }
                        } else {
                            (
                                false,
                                false,
                                SignatureStatus::Invalid,
                                Some(fp),
                                "Ed25519 verification FAILED: signed bytes or signature were altered.".into(),
                            )
                        }
                    }
                    _ => (
                        false,
                        false,
                        SignatureStatus::Invalid,
                        None,
                        "Malformed Ed25519 public key or signature bytes.".into(),
                    ),
                }
            } else {
                (
                    false,
                    false,
                    SignatureStatus::Invalid,
                    None,
                    "Missing embedded verifying key (/AFPubKey).".into(),
                )
            }
        } else if range_ok && is_sha256_seal {
            let mut hasher = Sha256::new();
            hasher.update(&raw[br[0]..br[0] + br[1]]);
            hasher.update(&raw[br[2]..br[2] + br[3]]);
            let digest = hasher.finalize();
            if digest.as_slice() == stored {
                let legacy_note = if filter == "Adobe.PPKLite" {
                    " [legacy non-CMS Filter]"
                } else {
                    ""
                };
                (
                    false,
                    false,
                    SignatureStatus::UnkeyedIntegritySeal,
                    None,
                    format!("Unkeyed SHA-256 ByteRange checksum intact (AcroForge-only integrity seal{legacy_note}; does NOT authenticate signer identity).{partial_note}"),
                )
            } else {
                (
                    false,
                    false,
                    SignatureStatus::Invalid,
                    None,
                    "Digest mismatch: document was altered after sealing.".into(),
                )
            }
        } else {
            (
                false,
                false,
                SignatureStatus::Invalid,
                None,
                "Missing, invalid, or unsupported signature format /ByteRange.".into(),
            )
        };

        out.push(SignatureInfo {
            field_name: f.name,
            signer: text("Name"),
            reason: text("Reason"),
            location: text("Location"),
            date: text("M"),
            valid,
            message,
            status,
            trusted,
            covers_full_file,
            key_fingerprint,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Single-pass XML parsing & entity decoding (shared with `advanced.rs`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct XmlElement {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub raw_inner: String,
}

impl XmlElement {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Decode XML predefined and numeric character references in a single pass so
/// nested sequences such as `&amp;lt;` decode to `&lt;` instead of `<`.
pub(crate) fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let ent = &after[..semi];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
        } else {
            out.push('&');
            out.push_str(ent);
            out.push(';');
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn parse_xml_elements(xml: &str, allowed_tags: &[&str]) -> Vec<XmlElement> {
    let mut out = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let n = bytes.len();

    while i < n {
        let Some(rel) = xml[i..].find('<') else { break };
        let start = i + rel;
        if xml[start..].starts_with("<!--") {
            if let Some(end) = xml[start + 4..].find("-->") {
                i = start + 4 + end + 3;
                continue;
            }
            break;
        }
        if xml[start..].starts_with("<?") {
            if let Some(end) = xml[start + 2..].find("?>") {
                i = start + 2 + end + 2;
                continue;
            }
            break;
        }
        if xml[start..].starts_with("<![CDATA[") {
            if let Some(end) = xml[start + 9..].find("]]>") {
                i = start + 9 + end + 3;
                continue;
            }
            break;
        }
        if start + 1 >= n || bytes[start + 1] == b'/' || bytes[start + 1] == b'!' {
            i = start + 1;
            continue;
        }
        let mut p = start + 1;
        while p < n && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' && bytes[p] != b'/' {
            p += 1;
        }
        let tag = &xml[start + 1..p];
        if !allowed_tags.iter().any(|t| *t == tag) {
            i = p;
            continue;
        }
        // Parse attributes inside opening tag.
        let mut attrs = Vec::new();
        let mut self_closing = false;
        while p < n {
            while p < n && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p >= n {
                break;
            }
            if bytes[p] == b'>' {
                p += 1;
                break;
            }
            if bytes[p] == b'/' && p + 1 < n && bytes[p + 1] == b'>' {
                self_closing = true;
                p += 2;
                break;
            }
            let ks = p;
            while p < n && !bytes[p].is_ascii_whitespace() && bytes[p] != b'=' && bytes[p] != b'>' && bytes[p] != b'/' {
                p += 1;
            }
            let key = xml[ks..p].to_string();
            while p < n && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < n && bytes[p] == b'=' {
                p += 1;
                while p < n && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                let val = if p < n && (bytes[p] == b'"' || bytes[p] == b'\'') {
                    let quote = bytes[p];
                    p += 1;
                    let vs = p;
                    while p < n && bytes[p] != quote {
                        p += 1;
                    }
                    let v = xml_unescape(&xml[vs..p]);
                    if p < n {
                        p += 1;
                    }
                    v
                } else {
                    let vs = p;
                    while p < n && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' && bytes[p] != b'/' {
                        p += 1;
                    }
                    xml_unescape(&xml[vs..p])
                };
                if !key.is_empty() {
                    attrs.push((key, val));
                }
            } else {
                p += 1;
            }
        }
        if self_closing {
            out.push(XmlElement {
                tag: tag.to_string(),
                attrs,
                raw_inner: String::new(),
            });
            i = p;
            continue;
        }
        let close = format!("</{tag}>");
        if let Some(rel_end) = xml[p..].find(&close) {
            let raw_inner = xml[p..p + rel_end].to_string();
            out.push(XmlElement {
                tag: tag.to_string(),
                attrs,
                raw_inner,
            });
            i = p + rel_end + close.len();
        } else {
            break;
        }
    }
    out
}

pub(crate) fn user_point_to_display(node: &PageNode, ux: f64, uy: f64, scale_by_user_unit: bool) -> (f64, f64) {
    let [x0, y0, x1, y1] = node.crop_box();
    let unit = if scale_by_user_unit {
        node.dict
            .get("UserUnit")
            .and_then(|o| o.as_f64())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0)
    } else {
        1.0
    };
    let (dx, dy) = match node.rotate() {
        90 => (uy - y0, ux - x0),
        180 => (x1 - ux, uy - y0),
        270 => (y1 - uy, x1 - ux),
        _ => (ux - x0, y1 - uy),
    };
    (dx * unit, dy * unit)
}

pub(crate) fn display_point_to_user(node: &PageNode, dx: f64, dy: f64) -> (f64, f64) {
    let [x0, y0, x1, y1] = node.crop_box();
    let unit = node
        .dict
        .get("UserUnit")
        .and_then(|o| o.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let (dx, dy) = (dx / unit, dy / unit);
    match node.rotate() {
        90 => (x0 + dy, y0 + dx),
        180 => (x1 - dx, y0 + dy),
        270 => (x1 - dy, y1 - dx),
        _ => (x0 + dx, y1 - dy),
    }
}

fn user_rect_to_display(node: &PageNode, r: [f64; 4], scale_by_user_unit: bool) -> [f64; 4] {
    let corners = [
        user_point_to_display(node, r[0], r[1], scale_by_user_unit),
        user_point_to_display(node, r[2], r[1], scale_by_user_unit),
        user_point_to_display(node, r[2], r[3], scale_by_user_unit),
        user_point_to_display(node, r[0], r[3], scale_by_user_unit),
    ];
    let mut dx0 = f64::INFINITY;
    let mut dy0 = f64::INFINITY;
    let mut dx1 = f64::NEG_INFINITY;
    let mut dy1 = f64::NEG_INFINITY;
    for (x, y) in corners {
        dx0 = dx0.min(x);
        dy0 = dy0.min(y);
        dx1 = dx1.max(x);
        dy1 = dy1.max(y);
    }
    [dx0, dy0, dx1, dy1]
}

// ---------------------------------------------------------------------------
// Rich XFDF 3.0 & FDF Comment/Appearance Round-Tripping
// ---------------------------------------------------------------------------

const MAX_XFDF_BYTES: usize = 16 * 1024 * 1024;
const MAX_FDF_BYTES: usize = 32 * 1024 * 1024;
const MAX_AP_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_XFDF_ANNOTS: usize = 10_000;
const MAX_FDF_OBJECTS: usize = 10_000;

fn resolve_inline(doc: &Document, obj: &Object, depth: usize) -> Object {
    if depth >= 10 {
        return obj.clone();
    }
    let resolved = match obj {
        Object::Ref(_) => doc.resolve(obj),
        other => other.clone(),
    };
    match resolved {
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|item| resolve_inline(doc, item, depth + 1))
                .collect(),
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| (k.clone(), resolve_inline(doc, v, depth + 1)))
                .collect(),
        ),
        Object::Stream(s) => {
            let d = s
                .dict
                .iter()
                .map(|(k, v)| (k.clone(), resolve_inline(doc, v, depth + 1)))
                .collect();
            Object::Stream(Stream::new(d, s.raw))
        }
        other => other,
    }
}

fn color_to_hex(c: (f32, f32, f32)) -> String {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", to_u8(c.0), to_u8(c.1), to_u8(c.2))
}

fn parse_hex_color(s: &str) -> Option<(f32, f32, f32)> {
    let h = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0;
    Some((r, g, b))
}

fn subtype_tag_to_pdf(tag: &str) -> &'static str {
    match tag {
        "text" => "Text",
        "highlight" => "Highlight",
        "underline" => "Underline",
        "strikeout" => "StrikeOut",
        "squiggly" => "Squiggly",
        "stamp" => "Stamp",
        "square" => "Square",
        "circle" => "Circle",
        "freetext" => "FreeText",
        "ink" => "Ink",
        "line" => "Line",
        "popup" => "Popup",
        _ => "Text",
    }
}

/// Export all non-widget, non-redact annotations as rich XFDF 3.0 XML including
/// color, opacity, border width/dash, rotation, author, dates, subject, rich text,
/// quad points, and base64-encoded `/AP /N` Form XObject appearance streams.
pub fn export_comments_xfdf_rich(doc: &Document) -> Result<String> {
    let pages = collect_pages(doc)?;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n\
         <annots>\n",
    );

    for (page_idx, page) in pages.iter().enumerate() {
        for entry in page.annots() {
            let resolved = doc.resolve(&entry);
            let Some(d) = resolved.as_dict() else { continue };
            let subtype = d.get("Subtype").and_then(|o| o.as_name()).unwrap_or("Text");
            if subtype == "Widget" || subtype == "Redact" {
                continue;
            }
            let tag = subtype.to_ascii_lowercase();
            let rect = d
                .get("Rect")
                .and_then(acroforge_ops::rect_of)
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let str_field = |k: &str| {
                d.get(k)
                    .and_then(|o| o.as_str_bytes())
                    .map(decode_text_string)
                    .unwrap_or_default()
            };
            let title = str_field("T");
            let contents = str_field("Contents");
            let subject = str_field("Subj");
            let date = str_field("M");
            let creation = str_field("CreationDate");
            let nm = str_field("NM");
            let rc = str_field("RC");
            let name = d.get("Name").and_then(|o| o.as_name()).unwrap_or("");
            let flags = d.get("F").and_then(|o| o.as_i64());
            let opacity = d.get("CA").and_then(|o| o.as_f64());
            let rotation = d.get("Rotate").and_then(|o| o.as_f64());

            let color = d.get("C").and_then(|o| {
                let arr = o.as_array()?;
                let v: Vec<f32> = arr.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
                match v.len() {
                    1 => Some((v[0], v[0], v[0])),
                    3.. => Some((v[0], v[1], v[2])),
                    _ => None,
                }
            });

            let bs = d.get("BS").map(|o| doc.resolve(o));
            let bs_dict = bs.as_ref().and_then(|o| o.as_dict());
            let width = bs_dict.and_then(|b| b.get("W")).and_then(|o| o.as_f64());
            let dashes = bs_dict
                .and_then(|b| b.get("D"))
                .and_then(|o| o.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_f64())
                        .map(|x| format!("{x:.2}"))
                        .collect::<Vec<_>>()
                        .join(",")
                });

            out.push_str(&format!(
                "  <{tag} page=\"{page_idx}\" rect=\"{:.2},{:.2},{:.2},{:.2}\" title=\"{}\"",
                rect[0], rect[1], rect[2], rect[3], xml_escape(&title)
            ));
            if let Some(c) = color {
                out.push_str(&format!(" color=\"{}\"", color_to_hex(c)));
            }
            if let Some(ca) = opacity {
                out.push_str(&format!(" opacity=\"{ca:.3}\""));
            }
            if let Some(w) = width {
                out.push_str(&format!(" width=\"{w:.2}\""));
            }
            if let Some(ref ds) = dashes {
                if !ds.is_empty() {
                    out.push_str(&format!(" dashes=\"{ds}\""));
                }
            }
            if let Some(rot) = rotation {
                out.push_str(&format!(" rotation=\"{rot:.1}\""));
            }
            if !date.is_empty() {
                out.push_str(&format!(" date=\"{}\"", xml_escape(&date)));
            }
            if !creation.is_empty() {
                out.push_str(&format!(" creationdate=\"{}\"", xml_escape(&creation)));
            }
            if !subject.is_empty() {
                out.push_str(&format!(" subject=\"{}\"", xml_escape(&subject)));
            }
            if !nm.is_empty() {
                out.push_str(&format!(" name=\"{}\"", xml_escape(&nm)));
            } else if !name.is_empty() {
                out.push_str(&format!(" icon=\"{}\"", xml_escape(name)));
            }
            if let Some(fl) = flags {
                out.push_str(&format!(" flags=\"{fl}\""));
            }
            if let Some(q) = d.get("QuadPoints").and_then(|o| o.as_array()) {
                let vals: Vec<String> = q
                    .iter()
                    .filter_map(|x| x.as_f64())
                    .map(|x| format!("{x:.2}"))
                    .collect();
                if !vals.is_empty() {
                    out.push_str(&format!(" coords=\"{}\"", vals.join(",")));
                }
            }
            out.push('>');
            out.push_str(&format!("<contents>{}</contents>", xml_escape(&contents)));
            if !rc.is_empty() {
                out.push_str(&format!("<contents-richtext>{}</contents-richtext>", xml_escape(&rc)));
            }

            if let Some(ap_dict) = d
                .get("AP")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().cloned())
            {
                if let Some(Object::Stream(ap_stream)) = ap_dict.get("N").map(|o| doc.resolve(o)) {
                    let raw = decode_stream(&ap_stream).unwrap_or_else(|_| ap_stream.raw.clone());
                    if raw.len() <= MAX_AP_STREAM_BYTES {
                        let mut clean_dict = Dict::new();
                        for (k, v) in &ap_stream.dict {
                            if k != "Filter" && k != "DecodeParms" && k != "Length" {
                                clean_dict.insert(k.clone(), resolve_inline(doc, v, 0));
                            }
                        }
                        let mut dict_buf = Vec::new();
                        acroforge_cos::write_object(&Object::Dict(clean_dict), &mut dict_buf);
                        if dict_buf.len() <= MAX_AP_STREAM_BYTES {
                            out.push_str(&format!(
                                "<appearance encoding=\"acroforge-ap-v1\" dict=\"{}\">{}</appearance>",
                                B64.encode(&dict_buf),
                                B64.encode(&raw)
                            ));
                        }
                    }
                }
            }

            out.push_str(&format!("</{tag}>\n"));
        }
    }
    out.push_str("</annots>\n</xfdf>\n");
    Ok(out)
}

fn apply_rich_xfdf_props(doc_bytes: Vec<u8>, page_idx: usize, el: &XmlElement, rc: Option<&str>, ap_stream: Option<Stream>) -> Result<Vec<u8>> {
    let d = Document::from_bytes(doc_bytes)?;
    let pages = collect_pages(&d)?;
    let Some(node) = pages.get(page_idx) else {
        return Ok(d.raw_bytes().to_vec());
    };
    let annots = node.annots();
    let Some(last_entry) = annots.last() else {
        return Ok(d.raw_bytes().to_vec());
    };
    let Object::Ref(annot_ref) = *last_entry else {
        return Ok(d.raw_bytes().to_vec());
    };
    let Some(mut adict) = d.get_ref(annot_ref).ok().and_then(|o| o.as_dict().cloned()) else {
        return Ok(d.raw_bytes().to_vec());
    };

    let mut writer = crate::metadata::incremental_writer(&d);
    if let Some(c) = el.attr("color").and_then(parse_hex_color) {
        adict.insert(
            "C".into(),
            Object::Array(vec![Object::Real(c.0 as f64), Object::Real(c.1 as f64), Object::Real(c.2 as f64)]),
        );
    }
    if let Some(ca) = el.attr("opacity").and_then(|s| s.parse::<f64>().ok()) {
        adict.insert("CA".into(), Object::Real(ca.clamp(0.0, 1.0)));
    }
    if let Some(rot) = el.attr("rotation").and_then(|s| s.parse::<f64>().ok()) {
        adict.insert("Rotate".into(), Object::Real(rot));
    }
    if let Some(dt) = el.attr("date").filter(|s| !s.is_empty()) {
        adict.insert("M".into(), Object::Str(encode_text_string(dt)));
    }
    if let Some(cdt) = el.attr("creationdate").filter(|s| !s.is_empty()) {
        adict.insert("CreationDate".into(), Object::Str(encode_text_string(cdt)));
    }
    if let Some(subj) = el.attr("subject").filter(|s| !s.is_empty()) {
        adict.insert("Subj".into(), Object::Str(encode_text_string(subj)));
    }
    if let Some(nm) = el.attr("name").filter(|s| !s.is_empty()) {
        adict.insert("NM".into(), Object::Str(encode_text_string(nm)));
    }
    if let Some(icon) = el.attr("icon").filter(|s| !s.is_empty()) {
        adict.insert("Name".into(), Object::Name(acroforge_cos::Name(icon.to_string())));
    }
    if let Some(fl) = el.attr("flags").and_then(|s| s.parse::<i64>().ok()) {
        adict.insert("F".into(), Object::Int(fl));
    }
    if let Some(rc_text) = rc.filter(|s| !s.is_empty()) {
        adict.insert("RC".into(), Object::Str(encode_text_string(rc_text)));
    }
    let width = el.attr("width").and_then(|s| s.parse::<f64>().ok());
    let dashes: Option<Vec<Object>> = el.attr("dashes").map(|ds| {
        ds.split(',')
            .filter_map(|x| x.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(Object::Real)
            .collect()
    });
    if width.is_some() || dashes.as_ref().map(|d| !d.is_empty()).unwrap_or(false) {
        let mut bs = Dict::new();
        bs.insert("Type".into(), Object::name("Border"));
        bs.insert("W".into(), Object::Real(width.unwrap_or(1.0).max(0.0)));
        if let Some(da) = dashes.filter(|a| !a.is_empty()) {
            bs.insert("S".into(), Object::name("D"));
            bs.insert("D".into(), Object::Array(da));
        } else {
            bs.insert("S".into(), Object::name("S"));
        }
        adict.insert("BS".into(), Object::Dict(bs));
    }
    if let Some(ap_s) = ap_stream {
        let ap_ref = writer.allocate(Object::Stream(ap_s));
        let mut ap = Dict::new();
        ap.insert("N".into(), Object::Ref(ap_ref));
        adict.insert("AP".into(), Object::Dict(ap));
    }
    writer.put_ref(annot_ref, Object::Dict(adict));
    writer.finish()
}

fn decode_xfdf_appearance(el: &XmlElement) -> Option<Stream> {
    let ap_el = parse_xml_elements(&el.raw_inner, &["appearance"]).into_iter().next()?;
    let dict_b64 = ap_el.attr("dict")?;
    let raw_b64 = ap_el.raw_inner.trim();
    if dict_b64.len() > MAX_AP_STREAM_BYTES * 2 || raw_b64.len() > MAX_AP_STREAM_BYTES * 2 {
        return None;
    }
    let dict_bytes = B64.decode(dict_b64).ok()?;
    let raw_bytes = B64.decode(raw_b64).ok()?;
    if raw_bytes.len() > MAX_AP_STREAM_BYTES {
        return None;
    }
    let mut lex = acroforge_cos::Lexer::new(&dict_bytes);
    let dict = lex.parse_object().ok()?.as_dict().cloned()?;
    Some(Stream::new(dict, raw_bytes))
}

/// Import rich XFDF 3.0 annotations (`text`, `highlight`, `underline`, `strikeout`,
/// `squiggly`, `stamp`, `square`, `circle`, `freetext`, `ink`, `line`, `popup`),
/// preserving coordinates, styling, dates, rich text, and base64 `<appearance>` streams.
pub fn import_comments_xfdf(doc: &Document, xfdf: &str) -> Result<(Vec<u8>, usize)> {
    if xfdf.len() > MAX_XFDF_BYTES {
        return Err(Error::Unsupported("XFDF payload exceeds maximum allowed size".into()));
    }
    let mut bytes = doc.raw_bytes().to_vec();
    let mut count = 0usize;
    let tags = [
        "text", "highlight", "underline", "strikeout", "squiggly", "stamp", "square", "circle",
        "freetext", "ink", "line", "popup",
    ];

    for el in parse_xml_elements(xfdf, &tags) {
        if count >= MAX_XFDF_ANNOTS {
            break;
        }
        let page = el
            .attr("page")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let title = el
            .attr("title")
            .map(str::to_string)
            .unwrap_or_else(|| "Imported".into());
        let contents = parse_xml_elements(&el.raw_inner, &["contents"])
            .into_iter()
            .next()
            .map(|c| xml_unescape(&c.raw_inner))
            .unwrap_or_default();
        let rc = parse_xml_elements(&el.raw_inner, &["contents-richtext"])
            .into_iter()
            .next()
            .map(|c| xml_unescape(&c.raw_inner));
        let user_rect: [f64; 4] = el
            .attr("rect")
            .map(|r| {
                let v: Vec<f64> = r.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                if v.len() == 4 {
                    [v[0], v[1], v[2], v[3]]
                } else {
                    [72.0, 100.0, 220.0, 130.0]
                }
            })
            .unwrap_or([72.0, 100.0, 220.0, 130.0]);
        let ap_stream = decode_xfdf_appearance(&el);
        let color = el.attr("color").and_then(parse_hex_color).unwrap_or((0.09, 0.34, 0.96));
        let opacity = el.attr("opacity").and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0);
        let border = el.attr("width").and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.5);
        let style = AnnotStyle { color, opacity, border };

        let d = Document::from_bytes(bytes.clone())?;
        let pages = collect_pages(&d)?;
        let Some(node) = pages.get(page) else { continue };
        let disp_rect = user_rect_to_display(node, user_rect, false);
        let disp_rect_stamp = user_rect_to_display(node, user_rect, true);

        let next = if let Some(ap_s) = ap_stream {
            // Preserve exact user-space Rect and custom /AP Form XObject verbatim.
            let Some(page_ref) = node.r else { continue };
            let mut writer = crate::metadata::incremental_writer(&d);
            let ap_ref = writer.allocate(Object::Stream(ap_s));
            let mut adict = Dict::new();
            adict.insert("Type".into(), Object::name("Annot"));
            adict.insert("Subtype".into(), Object::name(subtype_tag_to_pdf(&el.tag)));
            adict.insert("Rect".into(), Object::Array(user_rect.iter().map(|v| Object::Real(*v)).collect()));
            if !contents.is_empty() {
                adict.insert("Contents".into(), Object::Str(encode_text_string(&contents)));
            }
            if !title.is_empty() {
                adict.insert("T".into(), Object::Str(encode_text_string(&title)));
            }
            adict.insert("P".into(), Object::Ref(page_ref));
            adict.insert("F".into(), Object::Int(4));
            let mut ap = Dict::new();
            ap.insert("N".into(), Object::Ref(ap_ref));
            adict.insert("AP".into(), Object::Dict(ap));
            let aref = writer.allocate(Object::Dict(adict));
            let mut pdict = node.dict.clone();
            let mut arr = pdict
                .get("Annots")
                .map(|o| d.resolve(o))
                .and_then(|o| o.as_array().map(|a| a.to_vec()))
                .unwrap_or_default();
            arr.push(Object::Ref(aref));
            pdict.insert("Annots".into(), Object::Array(arr));
            writer.put(page_ref.num, Object::Dict(pdict));
            writer.finish()
        } else {
            match el.tag.as_str() {
                "text" => add_note(&d, page, (disp_rect[0], disp_rect[1]), &contents, &title),
                "highlight" => add_mark(&d, page, Mark::Highlight, &[disp_rect], &AnnotStyle { opacity: el.attr("opacity").and_then(|s| s.parse().ok()).unwrap_or(0.4), color: el.attr("color").and_then(parse_hex_color).unwrap_or((1.0, 0.86, 0.1)), border }, &contents, &title),
                "underline" => add_mark(&d, page, Mark::Underline, &[disp_rect], &style, &contents, &title),
                "strikeout" => add_mark(&d, page, Mark::StrikeOut, &[disp_rect], &style, &contents, &title),
                "squiggly" => add_mark(&d, page, Mark::Squiggly, &[disp_rect], &style, &contents, &title),
                "stamp" => crate::annotate::add_stamp_upright(
                    &d,
                    page,
                    disp_rect_stamp,
                    if contents.is_empty() { "APPROVED" } else { &contents },
                    el.attr("color").and_then(parse_hex_color).unwrap_or((0.09, 0.56, 0.24)),
                    &title,
                ),
                "square" => add_shape(&d, page, disp_rect, false, &style, &contents, &title),
                "circle" => add_shape(&d, page, disp_rect, true, &style, &contents, &title),
                "freetext" => crate::annotate::add_freetext(&d, page, disp_rect, &contents, 11.0, &style, &title),
                _ => {
                    let Some(page_ref) = node.r else { continue };
                    let mut writer = crate::metadata::incremental_writer(&d);
                    let mut adict = Dict::new();
                    adict.insert("Type".into(), Object::name("Annot"));
                    adict.insert("Subtype".into(), Object::name(subtype_tag_to_pdf(&el.tag)));
                    adict.insert("Rect".into(), Object::Array(user_rect.iter().map(|v| Object::Real(*v)).collect()));
                    if !contents.is_empty() {
                        adict.insert("Contents".into(), Object::Str(encode_text_string(&contents)));
                    }
                    if !title.is_empty() {
                        adict.insert("T".into(), Object::Str(encode_text_string(&title)));
                    }
                    adict.insert("P".into(), Object::Ref(page_ref));
                    adict.insert("F".into(), Object::Int(4));
                    let aref = writer.allocate(Object::Dict(adict));
                    let mut pdict = node.dict.clone();
                    let mut arr = pdict
                        .get("Annots")
                        .map(|o| d.resolve(o))
                        .and_then(|o| o.as_array().map(|a| a.to_vec()))
                        .unwrap_or_default();
                    arr.push(Object::Ref(aref));
                    pdict.insert("Annots".into(), Object::Array(arr));
                    writer.put(page_ref.num, Object::Dict(pdict));
                    writer.finish()
                }
            }
        };

        if let Ok(b) = next {
            bytes = apply_rich_xfdf_props(b.clone(), page, &el, rc.as_deref(), None).unwrap_or(b);
            count += 1;
        }
    }
    Ok((bytes, count))
}

/// Export all non-widget, non-redact annotations and their `/AP /N` Form XObject
/// appearances as a standard `%FDF-1.2` Forms Data Format file.
pub fn export_comments_fdf(doc: &Document) -> Result<Vec<u8>> {
    let pages = collect_pages(doc)?;
    let mut objects: Vec<(u32, Object)> = Vec::new();
    let mut next_num = 2u32; // 1 = Root /FDF catalog
    let mut annot_refs: Vec<Object> = Vec::new();

    for (page_idx, page) in pages.iter().enumerate() {
        for entry in page.annots() {
            let resolved = doc.resolve(&entry);
            let Some(mut adict) = resolved.as_dict().cloned() else { continue };
            let subtype = adict.get("Subtype").and_then(|o| o.as_name()).unwrap_or("");
            if subtype == "Widget" || subtype == "Redact" {
                continue;
            }
            adict.remove("P");
            adict.insert("Page".into(), Object::Int(page_idx as i64));

            if let Some(ap_raw) = adict.get("AP").cloned() {
                if let Some(ap_dict) = doc.resolve(&ap_raw).as_dict().cloned() {
                    let mut new_ap = Dict::new();
                    for (state_key, val) in ap_dict {
                        let resolved_val = doc.resolve(&val);
                        if let Object::Stream(s) = resolved_val {
                            let s_dict = s
                                .dict
                                .iter()
                                .map(|(k, v)| (k.clone(), resolve_inline(doc, v, 0)))
                                .collect();
                            let s_num = next_num;
                            next_num += 1;
                            objects.push((s_num, Object::Stream(Stream::new(s_dict, s.raw))));
                            new_ap.insert(state_key, Object::Ref(Ref::new(s_num, 0)));
                        }
                    }
                    if !new_ap.is_empty() {
                        adict.insert("AP".into(), Object::Dict(new_ap));
                    } else {
                        adict.remove("AP");
                    }
                }
            } else {
                // Keep all non-AP entries resolved inline so FDF is standalone.
                adict = adict
                    .iter()
                    .map(|(k, v)| (k.clone(), resolve_inline(doc, v, 0)))
                    .collect();
            }

            let anum = next_num;
            next_num += 1;
            objects.push((anum, Object::Dict(adict)));
            annot_refs.push(Object::Ref(Ref::new(anum, 0)));
        }
    }

    let root = Object::dict([(
        "FDF",
        Object::dict([("Annots", Object::Array(annot_refs))]),
    )]);
    let mut out = b"%FDF-1.2\n%\xE2\xE3\xCF\xD3\n".to_vec();
    out.extend_from_slice(b"1 0 obj\n");
    acroforge_cos::write_object(&root, &mut out);
    out.extend_from_slice(b"\nendobj\n");
    for (num, obj) in objects {
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        acroforge_cos::write_object(&obj, &mut out);
        out.extend_from_slice(b"\nendobj\n");
    }
    out.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
    Ok(out)
}

fn parse_fdf_objects(data: &[u8]) -> Result<(HashMap<u32, Object>, Option<u32>)> {
    if data.len() > MAX_FDF_BYTES {
        return Err(Error::Unsupported("FDF file exceeds maximum allowed size".into()));
    }
    if !data.windows(5).take(64).any(|w| w == b"%FDF-") {
        return Err(Error::Unsupported("invalid FDF header (expected %FDF-)".into()));
    }
    let mut objects = HashMap::new();
    let mut root = None;
    let mut pos = 0usize;
    let n = data.len();

    while pos < n && objects.len() < MAX_FDF_OBJECTS {
        let mut lex = acroforge_cos::Lexer::at(data, pos);
        lex.skip_whitespace();
        let tok_start = {
            let mut probe = data[pos..].iter();
            let mut adv = 0usize;
            while let Some(&b) = probe.next() {
                if is_pdf_ws(b) {
                    adv += 1;
                } else if b == b'%' {
                    adv += 1;
                    while let Some(&c) = probe.next() {
                        adv += 1;
                        if c == b'\n' || c == b'\r' {
                            break;
                        }
                    }
                } else {
                    break;
                }
            }
            pos + adv
        };
        if tok_start >= n {
            break;
        }
        let Ok(t1) = lex.next_token() else { break };
        if let acroforge_cos::Token::Keyword(ref kw) = t1 {
            if kw == "trailer" {
                if let Ok(Object::Dict(td)) = lex.parse_object() {
                    if let Some(Object::Ref(r)) = td.get("Root") {
                        root = Some(r.num);
                    }
                }
                break;
            }
            pos = tok_start + kw.len().max(1);
            continue;
        }
        if let acroforge_cos::Token::Int(num) = t1 {
            let t2 = lex.next_token().ok();
            let t3 = lex.next_token().ok();
            if matches!(t2, Some(acroforge_cos::Token::Int(_)))
                && matches!(t3, Some(acroforge_cos::Token::Keyword(ref k)) if k == "obj")
                && num >= 0
            {
                if let Ok(obj) = lex.parse_object() {
                    objects.insert(num as u32, obj);
                }
                if let Some(end_rel) = data[tok_start..].windows(6).position(|w| w == b"endobj") {
                    pos = tok_start + end_rel + 6;
                    continue;
                }
            }
        }
        pos = tok_start + 1;
    }
    Ok((objects, root))
}

fn copy_fdf_object(
    objs: &HashMap<u32, Object>,
    writer: &mut acroforge_cos::IncrementalWriter<'_>,
    obj: &Object,
    mapped: &mut HashMap<u32, Ref>,
    depth: usize,
) -> Object {
    if depth >= 12 {
        return Object::Null;
    }
    match obj {
        Object::Ref(r) => {
            if let Some(&new_r) = mapped.get(&r.num) {
                return Object::Ref(new_r);
            }
            let Some(src) = objs.get(&r.num) else {
                return Object::Null;
            };
            let placeholder = writer.allocate(Object::Null);
            mapped.insert(r.num, placeholder);
            let copied = copy_fdf_object(objs, writer, src, mapped, depth + 1);
            writer.put(placeholder.num, copied);
            Object::Ref(placeholder)
        }
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| copy_fdf_object(objs, writer, i, mapped, depth + 1))
                .collect(),
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| (k.clone(), copy_fdf_object(objs, writer, v, mapped, depth + 1)))
                .collect(),
        ),
        Object::Stream(s) => {
            let d = s
                .dict
                .iter()
                .map(|(k, v)| (k.clone(), copy_fdf_object(objs, writer, v, mapped, depth + 1)))
                .collect();
            Object::Stream(Stream::new(d, s.raw.clone()))
        }
        other => other.clone(),
    }
}

/// Import annotations (including `/AP` appearance streams and rich properties)
/// from a `%FDF-1.2` Forms Data Format byte buffer into `doc`.
pub fn import_comments_fdf(doc: &Document, fdf_bytes: &[u8]) -> Result<(Vec<u8>, usize)> {
    let (objs, root_num) = parse_fdf_objects(fdf_bytes)?;
    let root_obj = root_num
        .and_then(|n| objs.get(&n))
        .or_else(|| objs.get(&1))
        .ok_or_else(|| Error::Unsupported("FDF file is missing /Root catalog".into()))?;
    let fdf_dict = root_obj
        .as_dict()
        .and_then(|d| d.get("FDF"))
        .and_then(|o| match o {
            Object::Ref(r) => objs.get(&r.num),
            other => Some(other),
        })
        .and_then(|o| o.as_dict())
        .ok_or_else(|| Error::Unsupported("FDF file is missing /FDF dictionary".into()))?;
    let Some(annots_arr) = fdf_dict
        .get("Annots")
        .and_then(|o| match o {
            Object::Ref(r) => objs.get(&r.num),
            other => Some(other),
        })
        .and_then(|o| o.as_array())
    else {
        return Ok((doc.raw_bytes().to_vec(), 0));
    };

    let pages = collect_pages(doc)?;
    let mut writer = crate::metadata::incremental_writer(doc);
    let mut mapped: HashMap<u32, Ref> = HashMap::new();
    let mut page_annots: HashMap<usize, Vec<Object>> = HashMap::new();
    let mut count = 0usize;

    for entry in annots_arr.iter().take(MAX_XFDF_ANNOTS) {
        let src = match entry {
            Object::Ref(r) => objs.get(&r.num),
            other => Some(other),
        };
        let Some(mut adict) = src.and_then(|o| o.as_dict().cloned()) else {
            continue;
        };
        let page_idx = adict
            .remove("Page")
            .and_then(|o| o.as_i64())
            .filter(|&p| p >= 0)
            .unwrap_or(0) as usize;
        let Some(page_node) = pages.get(page_idx) else {
            continue;
        };
        let Some(page_ref) = page_node.r else { continue };
        adict.insert("P".into(), Object::Ref(page_ref));
        adict
            .entry("Type".into())
            .or_insert_with(|| Object::name("Annot"));

        let copied_dict = copy_fdf_object(&objs, &mut writer, &Object::Dict(adict), &mut mapped, 0);
        let new_ref = writer.allocate(copied_dict);
        let list = page_annots.entry(page_idx).or_insert_with(|| {
            page_node
                .dict
                .get("Annots")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_array().map(|a| a.to_vec()))
                .unwrap_or_default()
        });
        list.push(Object::Ref(new_ref));
        count += 1;
    }

    if count == 0 {
        return Ok((doc.raw_bytes().to_vec(), 0));
    }

    for (page_idx, list) in page_annots {
        let page_node = &pages[page_idx];
        if let Some(page_ref) = page_node.r {
            let mut pdict = page_node.dict.clone();
            pdict.insert("Annots".into(), Object::Array(list));
            writer.put_ref(page_ref, Object::Dict(pdict));
        }
    }

    Ok((writer.finish()?, count))
}

/// Remove an embedded file attachment by filename.
pub fn delete_attachment(doc: &Document, target_name: &str) -> Result<Vec<u8>> {
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut names = cat
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let mut ef = names
        .get("EmbeddedFiles")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .ok_or_else(|| Error::Unsupported("no attachments found".into()))?;
    let arr = ef
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();

    let mut kept = Vec::new();
    let mut removed = false;
    for chunk in arr.chunks(2) {
        if chunk.len() < 2 { break; }
        let name = chunk[0].as_str_bytes().map(decode_text_string).unwrap_or_default();
        if name == target_name {
            removed = true;
        } else {
            kept.push(chunk[0].clone());
            kept.push(chunk[1].clone());
        }
    }
    if !removed {
        return Err(Error::Unsupported(format!("attachment '{target_name}' not found")));
    }
    let mut writer = crate::metadata::incremental_writer(doc);
    ef.insert("Names".into(), Object::Array(kept));
    let ef_ref = writer.allocate(Object::Dict(ef));
    names.insert("EmbeddedFiles".into(), Object::Ref(ef_ref));
    let names_ref = writer.allocate(Object::Dict(names));
    cat.insert("Names".into(), Object::Ref(names_ref));
    writer.put(cat_ref.num, Object::Dict(cat));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Extended AcroForm Field Builders (ComboBox, Signature Field, Tooltip)
// ---------------------------------------------------------------------------

/// Create a dropdown ComboBox form field with options list.
pub fn create_combo_box(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
    options: &[&str],
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes.get(page_index).ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node.r.ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let first = options.first().copied().unwrap_or("");

    let mut writer = crate::metadata::incremental_writer(doc);
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (*r, doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default()),
        Some(Object::Dict(d)) => (writer.allocate(Object::Null), d.clone()),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Ch"));
    field.insert("Ff".into(), Object::Int(1 << 17)); // Combo flag
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("V".into(), Object::Str(encode_text_string(first)));
    field.insert("Opt".into(), Object::Array(options.iter().map(|s| Object::Str(encode_text_string(s))).collect()));
    field.insert("Rect".into(), Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()));
    field.insert("DA".into(), Object::Str(b"/Helv 10 Tf 0 g".to_vec()));
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let fref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict.get("Fields").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    fields.push(Object::Ref(fref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut pdict = node.dict.clone();
    let mut annots = pdict.get("Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    annots.push(Object::Ref(fref));
    pdict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(pdict));
    writer.finish()
}

/// Create an empty unsigned Signature field placeholder on `page_index`.
pub fn create_signature_field(
    doc: &Document,
    page_index: usize,
    name: &str,
    rect_display: [f64; 4],
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes.get(page_index).ok_or_else(|| Error::Unsupported("page out of range".into()))?;
    let page_ref = node.r.ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let rect = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];

    let mut writer = crate::metadata::incremental_writer(doc);
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut catalog = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let (af_ref, mut af_dict) = match catalog.get("AcroForm") {
        Some(Object::Ref(r)) => (*r, doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned()).unwrap_or_default()),
        Some(Object::Dict(d)) => (writer.allocate(Object::Null), d.clone()),
        _ => (writer.allocate(Object::Null), Dict::new()),
    };

    let mut field = Dict::new();
    field.insert("Type".into(), Object::name("Annot"));
    field.insert("Subtype".into(), Object::name("Widget"));
    field.insert("FT".into(), Object::name("Sig"));
    field.insert("T".into(), Object::Str(encode_text_string(name)));
    field.insert("TU".into(), Object::Str(encode_text_string("Signature Field")));
    field.insert("Rect".into(), Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()));
    field.insert("F".into(), Object::Int(4));
    field.insert("P".into(), Object::Ref(page_ref));
    let fref = writer.allocate(Object::Dict(field));

    let mut fields = af_dict.get("Fields").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    fields.push(Object::Ref(fref));
    af_dict.insert("Fields".into(), Object::Array(fields));
    writer.put(af_ref.num, Object::Dict(af_dict));
    catalog.insert("AcroForm".into(), Object::Ref(af_ref));
    writer.put(cat_ref.num, Object::Dict(catalog));

    let mut pdict = node.dict.clone();
    let mut annots = pdict.get("Annots").map(|o| doc.resolve(o)).and_then(|o| o.as_array().map(|a| a.to_vec())).unwrap_or_default();
    annots.push(Object::Ref(fref));
    pdict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(pdict));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Page Labels (`/PageLabels`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelStyle {
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
}

impl LabelStyle {
    fn pdf_code(self) -> &'static str {
        match self {
            LabelStyle::Decimal => "D",
            LabelStyle::UpperRoman => "R",
            LabelStyle::LowerRoman => "r",
            LabelStyle::UpperAlpha => "A",
            LabelStyle::LowerAlpha => "a",
        }
    }
}

/// Set logical PDF `/PageLabels` numbering starting at page 0.
pub fn set_page_labels(doc: &Document, prefix: &str, style: LabelStyle, start_at: u32) -> Result<Vec<u8>> {
    let cat_ref = doc.catalog_ref().ok_or_else(|| Error::Unsupported("no catalog".into()))?;
    let mut cat = doc.get_ref(cat_ref)?.as_dict().cloned().unwrap_or_default();
    let mut writer = crate::metadata::incremental_writer(doc);
    let mut entry = Dict::new();
    entry.insert("S".into(), Object::name(style.pdf_code()));
    if !prefix.is_empty() {
        entry.insert("P".into(), Object::Str(encode_text_string(prefix)));
    }
    entry.insert("St".into(), Object::Int(start_at.max(1) as i64));
    let labels = Object::dict([("Nums", Object::Array(vec![Object::Int(0), Object::Dict(entry)]))]);
    cat.insert("PageLabels".into(), labels);
    writer.put(cat_ref.num, Object::Dict(cat));
    writer.finish()
}

// ---------------------------------------------------------------------------
// Compare Report HTML, Print-Ready PDF, COS Inspector & OCR Bridge
// ---------------------------------------------------------------------------

/// Render a standalone HTML diff report summarizing a `CompareReport`.
pub fn compare_report_html(rep: &CompareReport, name_a: &str, name_b: &str) -> String {
    let mut out = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>AcroForge Compare Report</title>\
         <style>body{{font:14px/1.6 system-ui,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#111}}\
         .add{{color:#166534;background:#dcfce7;padding:2px 6px;border-radius:4px}}\
         .rem{{color:#991b1b;background:#fee2e2;padding:2px 6px;border-radius:4px}}\
         section{{border:1px solid #ddd;border-radius:8px;padding:1rem;margin:1rem 0}}</style></head><body>\
         <h1>AcroForge Compare Report</h1><p><strong>A:</strong> {} ({} pages) &nbsp;|&nbsp; \
         <strong>B:</strong> {} ({} pages)</p>",
        xml_escape(name_a), rep.pages_a, xml_escape(name_b), rep.pages_b
    );
    for d in &rep.diffs {
        out.push_str(&format!(
            "<section><h2>Page {} — Pixel Diff: {:.2}%</h2>",
            d.page + 1, d.pixel_diff_pct
        ));
        for l in &d.removed_lines {
            out.push_str(&format!("<p class=\"rem\">− {}</p>", xml_escape(l)));
        }
        for l in &d.added_lines {
            out.push_str(&format!("<p class=\"add\">+ {}</p>", xml_escape(l)));
        }
        if d.added_lines.is_empty() && d.removed_lines.is_empty() {
            out.push_str("<p>No text line differences.</p>");
        }
        out.push_str("</section>");
    }
    out.push_str("<footer><small>Generated by AcroForge · Tervixa Forge (Tervixa.corp)</small></footer></body></html>");
    out
}

/// Parse a 1-based page range spec like `"1-3,5"` into 0-based page indices.
pub fn parse_page_range(spec: &str, max_pages: usize) -> Vec<usize> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("all") {
        return (0..max_pages).collect();
    }
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(x), Ok(y)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                let lo = x.max(1).min(max_pages);
                let hi = y.max(lo).min(max_pages);
                for k in lo..=hi {
                    out.push(k - 1);
                }
            }
        } else if let Ok(k) = p.parse::<usize>() {
            if k >= 1 && k <= max_pages {
                out.push(k - 1);
            }
        }
    }
    if out.is_empty() { (0..max_pages).collect() } else { out }
}

/// Prepare a print-ready PDF subset with optional grayscale conversion and prepress marks.
pub fn prepare_print_pdf(
    doc: &Document,
    page_range: &str,
    grayscale: bool,
    with_marks: bool,
) -> Result<Vec<u8>> {
    let total = collect_pages(doc)?.len();
    let indices = parse_page_range(page_range, total);
    let mut bytes = extract_pages(doc, &indices)?;
    if grayscale {
        bytes = convert_to_grayscale(&Document::from_bytes(bytes)?)?;
    }
    if with_marks {
        bytes = add_printer_marks(&Document::from_bytes(bytes)?, &PrinterMarksOptions::default())?;
    }
    Ok(bytes)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdfInspection {
    pub version: String,
    pub size_bytes: usize,
    pub object_count: usize,
    pub stream_count: usize,
    pub page_count: usize,
    pub trailer_keys: Vec<String>,
    pub has_acroform: bool,
    pub has_outlines: bool,
    pub has_struct_tree: bool,
    pub has_metadata_xmp: bool,
    pub encrypted: bool,
}

/// Deep low-level COS structural inspection of a PDF.
pub fn inspect_raw(doc: &Document) -> PdfInspection {
    let mut stream_count = 0usize;
    let mut object_count = 0usize;
    for (num, _) in doc.xref_entries() {
        object_count += 1;
        if let Ok(Object::Stream(_)) = doc.get_ref(Ref::new(*num, 0)) {
            stream_count += 1;
        }
    }
    let cat = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    PdfInspection {
        version: crate::metadata::version(doc),
        size_bytes: doc.raw_bytes().len(),
        object_count,
        stream_count,
        page_count: collect_pages(doc).map(|v| v.len()).unwrap_or(0),
        trailer_keys: doc.trailer().keys().cloned().collect(),
        has_acroform: cat.contains_key("AcroForm"),
        has_outlines: cat.contains_key("Outlines"),
        has_struct_tree: cat.contains_key("StructTreeRoot"),
        has_metadata_xmp: cat.contains_key("Metadata"),
        encrypted: doc.security().is_some(),
    }
}

/// Run offline OCR via local `tesseract` binary if installed (produces searchable PDF).
pub fn ocr_image_to_pdf(image_path: &Path, out_base: &Path, lang: &str) -> Result<String> {
    let output = std::process::Command::new("tesseract")
        .arg(image_path)
        .arg(out_base)
        .arg("-l")
        .arg(if lang.trim().is_empty() { "eng" } else { lang.trim() })
        .arg("pdf")
        .output();
    match output {
        Ok(res) if res.status.success() => Ok(format!("{}.pdf", out_base.display())),
        Ok(res) => Err(Error::Filter(format!(
            "tesseract failed: {}",
            String::from_utf8_lossy(&res.stderr)
        ))),
        Err(_) => Err(Error::Unsupported(
            "Local OCR requires Tesseract installed on PATH (e.g. winget install UB-Mannheim.TesseractOCR).".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_sign_and_tamper_detection() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let (signed, pk) = sign_document_ed25519(&doc, "Hritvik", "Pro Seal", "India", 0, [72.0, 500.0, 290.0, 560.0]).unwrap();
        assert!(!pk.is_empty());
        let ok = verify_signatures_full(&Document::from_bytes(signed.clone()).unwrap());
        assert_eq!(ok.len(), 1);
        assert!(ok[0].valid, "{}", ok[0].message);
        assert_eq!(ok[0].status, SignatureStatus::IntegrityOnlyUntrusted);
        assert!(!ok[0].trusted);
        assert!(ok[0].covers_full_file);
        assert_eq!(ok[0].key_fingerprint.as_ref().map(String::len), Some(64));

        // Explicit trust list upgrades status to Trusted.
        let pk_arr: [u8; 32] = B64.decode(&pk).unwrap().try_into().unwrap();
        let trusted = verify_signatures_with_trusted_keys(&Document::from_bytes(signed.clone()).unwrap(), &[pk_arr]);
        assert!(trusted[0].trusted);
        assert_eq!(trusted[0].status, SignatureStatus::Trusted);

        // Incremental update appended after signing keeps valid=true but sets covers_full_file=false.
        let d_signed = Document::from_bytes(signed.clone()).unwrap();
        let appended = crate::metadata::write(&d_signed, &crate::metadata::Metadata { title: "After".into(), ..Default::default() }).unwrap();
        let partial = verify_signatures_full(&Document::from_bytes(appended).unwrap());
        assert!(partial[0].valid);
        assert!(!partial[0].covers_full_file);

        let mut tampered = signed;
        let pos = tampered.windows(8).position(|w| w == b"Pro Seal").expect("reason in stream");
        tampered[pos] = b'X';
        let bad = verify_signatures_full(&Document::from_bytes(tampered).unwrap());
        assert!(!bad[0].valid, "tamper must fail Ed25519 verification");
        assert_eq!(bad[0].status, SignatureStatus::Invalid);
    }

    #[test]
    fn replace_skips_inline_images_preserves_glyph_bytes_and_handles_hex_tj() {
        // Inline image containing literal bytes `(SECRET)` must never be modified.
        let img = b"q BI /W 8 /H 1 /CS /G /BPC 8 ID (SECRET) EI Q BT (caf\\351 SECRET) Tj <534543524554> Tj [(SEC) 0 (RET)] TJ ET";
        let (out, hits) = replace_in_content_stream(img, "SECRET", "OK", true);
        assert_eq!(hits, 3);
        let out_s = String::from_utf8_lossy(&out);
        assert!(out_s.contains("ID (SECRET) EI"), "inline image corrupted: {out_s}");
        assert!(out_s.contains("(caf\\351 OK)"), "untouched \\351 lost: {out_s}");
        assert!(out_s.contains("<4F4B> Tj"), "hex string not replaced: {out_s}");
        assert!(out_s.contains("[(OK) 0 ()] TJ"), "TJ array not replaced: {out_s}");
    }

    #[test]
    fn xfdf_round_trips_user_coords_and_decodes_entities_once() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let noted = add_note(&doc, 0, (72.0, 100.0), "A&B <tag> &lt;", "O'Neil & Co").unwrap();
        let xfdf = crate::advanced::export_comments_xfdf(&Document::from_bytes(noted).unwrap()).unwrap();
        let (reimported, n) = import_comments_xfdf(&doc, &xfdf).unwrap();
        assert_eq!(n, 1);
        let list = crate::annotate::list_annots(&Document::from_bytes(reimported).unwrap()).unwrap();
        assert_eq!(list.len(), 1);
        assert!((list[0].rect[1] - 722.0).abs() < 1.0, "rect: {:?}", list[0].rect);
        assert_eq!(list[0].contents, "A&B <tag> &lt;");
        assert_eq!(list[0].author, "O'Neil & Co");
    }

    #[test]
    fn replace_and_strip_text_in_content_stream() {
        let base = crate::create::create_from_text("Line One\nSECRET-123\nLine Three", "Audit", crate::PageSize::A4, 11.0).unwrap();
        let doc = Document::from_bytes(base).unwrap();
        let (edited, hits) = replace_text_in_pdf(&doc, "SECRET-123", "REDACTED-OK", false).unwrap();
        assert_eq!(hits, 1);
        let s = crate::Session::from_bytes(edited, None).unwrap();
        let txt = s.all_text().unwrap();
        assert!(!txt.contains("SECRET-123"));
        assert!(txt.contains("REDACTED-OK"));
    }

    #[test]
    fn xfdf_import_attachment_delete_labels_and_combo() {
        let doc = Document::from_bytes(crate::blank_document()).unwrap();
        let xfdf = "<xfdf><annots><text page=\"0\" rect=\"72,100,92,120\" title=\"QA\"><contents>Imported Note</contents></text></annots></xfdf>";
        let (with_ann, n) = import_comments_xfdf(&doc, xfdf).unwrap();
        assert_eq!(n, 1);
        assert_eq!(crate::annotate::list_annots(&Document::from_bytes(with_ann).unwrap()).unwrap().len(), 1);

        let with_att = crate::advanced::add_attachment(&doc, "demo.txt", b"hi", "").unwrap();
        let without_att = delete_attachment(&Document::from_bytes(with_att).unwrap(), "demo.txt").unwrap();
        assert!(crate::advanced::list_attachments(&Document::from_bytes(without_att).unwrap()).is_empty());

        let with_labels = set_page_labels(&doc, "A-", LabelStyle::UpperRoman, 1).unwrap();
        let d_lbl = Document::from_bytes(with_labels).unwrap();
        assert!(d_lbl.get_ref(d_lbl.catalog_ref().unwrap()).unwrap().as_dict().unwrap().contains_key("PageLabels"));

        let with_combo = create_combo_box(&doc, 0, "Tier", [72.0, 200.0, 220.0, 224.0], &["Pro", "Team", "Enterprise"]).unwrap();
        let with_sig = create_signature_field(&Document::from_bytes(with_combo).unwrap(), 0, "Sig1", [72.0, 260.0, 250.0, 310.0]).unwrap();
        assert_eq!(read_fields(&Document::from_bytes(with_sig).unwrap()).unwrap().len(), 2);

        let insp = inspect_raw(&doc);
        assert_eq!(insp.page_count, 1);
        assert!(insp.object_count >= 4);
    }

    #[test]
    fn rich_xfdf_and_fdf_round_trip_properties_and_appearances() {
        let base = Document::from_bytes(crate::blank_document()).unwrap();
        let stamped = crate::annotate::add_stamp_upright(
            &base,
            0,
            [72.0, 120.0, 220.0, 160.0],
            "Confidential",
            (0.8, 0.1, 0.1),
            "SecTeam",
        )
        .unwrap();
        let d_stamp = Document::from_bytes(stamped).unwrap();

        // Rich XFDF 3.0 round-trip with appearance stream
        let xfdf = export_comments_xfdf_rich(&d_stamp).unwrap();
        assert!(xfdf.contains("color=\"#CC1A1A\""), "xfdf: {xfdf}");
        assert!(xfdf.contains("<appearance encoding=\"acroforge-ap-v1\""), "xfdf: {xfdf}");
        let (from_xfdf, n_xfdf) = import_comments_xfdf(&base, &xfdf).unwrap();
        assert_eq!(n_xfdf, 1);
        let d_xfdf = Document::from_bytes(from_xfdf).unwrap();
        let p_x = &collect_pages(&d_xfdf).unwrap()[0];
        let a_x = d_xfdf.resolve(&p_x.annots()[0]);
        assert!(a_x.as_dict().unwrap().contains_key("AP"), "XFDF appearance lost");

        // FDF round-trip with appearance stream
        let fdf = export_comments_fdf(&d_stamp).unwrap();
        assert!(fdf.starts_with(b"%FDF-1.2"));
        let (from_fdf, n_fdf) = import_comments_fdf(&base, &fdf).unwrap();
        assert_eq!(n_fdf, 1);
        let d_fdf = Document::from_bytes(from_fdf).unwrap();
        let p_f = &collect_pages(&d_fdf).unwrap()[0];
        let a_f = d_fdf.resolve(&p_f.annots()[0]);
        assert!(a_f.as_dict().unwrap().contains_key("AP"), "FDF appearance lost");
        assert_eq!(
            a_f.as_dict()
                .and_then(|d| d.get("T"))
                .and_then(|o| o.as_str_bytes())
                .map(decode_text_string)
                .as_deref(),
            Some("SecTeam")
        );
        assert!(import_comments_fdf(&base, b"not an fdf").is_err());
    }
}
