//! Regex-free, linear-time PII detection and permanent redaction with checksum validation.
//!
//! Supports built-in presets:
//! - Credit cards (13–19 digits with optional spaces/dashes, **Luhn** validated)
//! - IBAN (country code + 2 check digits + 11–30 alphanumeric chars, **Mod-97** validated)
//! - US SSN (`NNN-NN-NNNN` with basic area/group/serial validation)
//! - Email addresses
//! - Phone numbers (international & domestic formats, 7–15 digits)
//! - IPv4 addresses (each octet `0..=255`)
//! - Custom safe linear-time wildcard/glob/regex-lite patterns (`*`, `?`, `#`/`\d`, `@`/`\w`, `[abc]`, `[0-9]`, `{m}`/`{m,n}`, `^`, `$`)

use std::collections::BTreeMap;

use acroforge_cos::{Document, Error, Result};
use serde::{Deserialize, Serialize};

use crate::advanced::{apply_redactions_inner, mark_redaction};
use crate::session::Session;

/// Built-in personally identifiable information (PII) detector presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PiiPreset {
    CreditCard,
    Iban,
    Ssn,
    Email,
    Phone,
    Ipv4,
}

impl PiiPreset {
    pub fn all() -> &'static [PiiPreset] {
        &[
            PiiPreset::CreditCard,
            PiiPreset::Iban,
            PiiPreset::Ssn,
            PiiPreset::Email,
            PiiPreset::Phone,
            PiiPreset::Ipv4,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            PiiPreset::CreditCard => "credit_card",
            PiiPreset::Iban => "iban",
            PiiPreset::Ssn => "ssn",
            PiiPreset::Email => "email",
            PiiPreset::Phone => "phone",
            PiiPreset::Ipv4 => "ipv4",
        }
    }

    pub fn from_name(name: &str) -> Option<PiiPreset> {
        match name.trim().to_ascii_lowercase().as_str() {
            "cc" | "card" | "credit" | "credit_card" | "credit-card" | "creditcard" => {
                Some(PiiPreset::CreditCard)
            }
            "iban" | "bank" => Some(PiiPreset::Iban),
            "ssn" | "social" => Some(PiiPreset::Ssn),
            "email" | "mail" => Some(PiiPreset::Email),
            "phone" | "tel" | "mobile" => Some(PiiPreset::Phone),
            "ip" | "ipv4" => Some(PiiPreset::Ipv4),
            _ => None,
        }
    }
}

/// One validated PII occurrence found on a page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PiiMatch {
    pub page: usize,
    pub preset: String,
    pub value: String,
    /// Display-space bounding rectangle `[x0, y0, x1, y1]`.
    pub rect_display: [f64; 4],
}

/// Summary of a [`redact_pii`] run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PiiRedactReport {
    pub redacted_count: usize,
    pub by_preset: BTreeMap<String, usize>,
    pub matches: Vec<PiiMatch>,
}

/// Validate a payment card number with the ISO/IEC 7812 Luhn algorithm.
pub fn is_valid_luhn(raw: &str) -> bool {
    let mut digits = Vec::with_capacity(20);
    for b in raw.bytes() {
        if b.is_ascii_digit() {
            digits.push((b - b'0') as u32);
        } else if b != b' ' && b != b'-' {
            return false;
        }
    }
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    if digits.iter().all(|&d| d == digits[0]) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let v = if double {
            let x = d * 2;
            if x > 9 { x - 9 } else { x }
        } else {
            d
        };
        sum += v;
        double = !double;
    }
    sum % 10 == 0
}

/// Validate an IBAN using ISO 13616 Mod-97-10 checksum.
pub fn is_valid_iban(raw: &str) -> bool {
    let compact: Vec<u8> = raw
        .bytes()
        .filter(|b| *b != b' ' && *b != b'-')
        .map(|b| b.to_ascii_uppercase())
        .collect();
    if !(15..=34).contains(&compact.len()) {
        return false;
    }
    if !compact[0].is_ascii_uppercase() || !compact[1].is_ascii_uppercase() {
        return false;
    }
    if !compact[2].is_ascii_digit() || !compact[3].is_ascii_digit() {
        return false;
    }
    if !compact[4..].iter().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    // Check rearranged string `[4..]` + `[0..4]` modulo 97 == 1.
    let mut rem = 0u32;
    for &b in compact[4..].iter().chain(compact[..4].iter()) {
        if b.is_ascii_digit() {
            rem = (rem * 10 + (b - b'0') as u32) % 97;
        } else {
            let val = (b - b'A') as u32 + 10;
            rem = (rem * 100 + val) % 97;
        }
    }
    rem == 1
}

fn is_valid_ssn(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 11 || b[3] != b'-' || b[6] != b'-' {
        return false;
    }
    if !b[0..3].iter().all(u8::is_ascii_digit)
        || !b[4..6].iter().all(u8::is_ascii_digit)
        || !b[7..11].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    let area = &s[0..3];
    let group = &s[4..6];
    let serial = &s[7..11];
    area != "000" && area != "666" && !area.starts_with('9') && group != "00" && serial != "0000"
}

fn is_valid_ipv4(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0;
    for p in parts.by_ref() {
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if p.len() > 1 && p.starts_with('0') {
            return false;
        }
        if p.parse::<u16>().map(|v| v > 255).unwrap_or(true) {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn find_credit_cards(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !bytes[i].is_ascii_digit() || (i > 0 && is_word_byte(bytes[i - 1])) {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut digits = 0usize;
        let mut last_digit = i;
        let mut best_end = None;
        while j < n && digits <= 19 {
            let c = bytes[j];
            if c.is_ascii_digit() {
                digits += 1;
                last_digit = j + 1;
                j += 1;
            } else if (c == b' ' || c == b'-') && j + 1 < n && bytes[j + 1].is_ascii_digit() {
                if (13..=19).contains(&digits) && is_valid_luhn(&text[i..last_digit]) {
                    best_end = Some(last_digit);
                }
                j += 1;
            } else {
                break;
            }
        }
        let after_ok = last_digit == n || !is_word_byte(bytes[last_digit]);
        if after_ok && (13..=19).contains(&digits) && is_valid_luhn(&text[i..last_digit]) {
            best_end = Some(last_digit);
        }
        if let Some(end) = best_end {
            out.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

fn find_ibans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 15 <= n {
        if !(bytes[i].is_ascii_uppercase()
            && bytes[i + 1].is_ascii_uppercase()
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit())
            || (i > 0 && is_word_byte(bytes[i - 1]))
        {
            i += 1;
            continue;
        }
        let mut j = i + 4;
        let mut alnum = 4usize;
        let mut last_alnum = j;
        let mut best_end = None;
        while j < n && alnum <= 34 {
            let c = bytes[j];
            if c.is_ascii_alphanumeric() {
                alnum += 1;
                last_alnum = j + 1;
                j += 1;
            } else if (c == b' ' || c == b'-') && j + 1 < n && bytes[j + 1].is_ascii_alphanumeric()
            {
                if (15..=34).contains(&alnum) && is_valid_iban(&text[i..last_alnum]) {
                    best_end = Some(last_alnum);
                }
                j += 1;
            } else {
                break;
            }
        }
        let after_ok = last_alnum == n || !is_word_byte(bytes[last_alnum]);
        if after_ok && (15..=34).contains(&alnum) && is_valid_iban(&text[i..last_alnum]) {
            best_end = Some(last_alnum);
        }
        if let Some(end) = best_end {
            out.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

fn find_ssns(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 11 <= n {
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let after_ok = i + 11 == n || !bytes[i + 11].is_ascii_digit();
        if before_ok && after_ok && is_valid_ssn(&text[i..i + 11]) {
            out.push((i, i + 11));
            i += 11;
            continue;
        }
        i += 1;
    }
    out
}

fn find_emails(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let is_local = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-');
    let is_dom = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.';
    let mut i = 0;
    while i < n {
        if bytes[i] == b'@' {
            let mut s = i;
            while s > 0 && is_local(bytes[s - 1]) {
                s -= 1;
            }
            let mut e = i + 1;
            while e < n && is_dom(bytes[e]) {
                e += 1;
            }
            while e > i + 1 && bytes[e - 1] == b'.' {
                e -= 1;
            }
            if s < i && e > i + 3 {
                let dom = &text[i + 1..e];
                if let Some(dot) = dom.rfind('.') {
                    let tld = &dom[dot + 1..];
                    if dot >= 1 && tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()) {
                        out.push((s, e));
                        i = e;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn find_phones(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let start_ok = bytes[i] == b'+' || bytes[i] == b'(' || bytes[i].is_ascii_digit();
        let before_ok = i == 0 || !is_word_byte(bytes[i - 1]);
        if !start_ok || !before_ok {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut digits = 0usize;
        let mut last_digit = i;
        let mut has_sep = false;
        while j < n && digits <= 15 {
            let c = bytes[j];
            if c.is_ascii_digit() {
                digits += 1;
                last_digit = j + 1;
                j += 1;
            } else if matches!(c, b' ' | b'-' | b'.' | b'(' | b')' | b'+') {
                if j == i && c == b'+' {
                    j += 1;
                } else if matches!(c, b' ' | b'-' | b'.' | b'(' | b')') && j > i {
                    has_sep = true;
                    j += 1;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let after_ok = last_digit == n || !is_word_byte(bytes[last_digit]);
        let candidate = &text[i..last_digit];
        let starts_plus = bytes[i] == b'+';
        let is_valid_len = (10..=15).contains(&digits) || (starts_plus && digits >= 7);
        // Avoid matching dates like 2026-12-31, raw SSNs, or IPv4 addresses.
        let looks_ssn = is_valid_ssn(candidate);
        let looks_ipv4 = is_valid_ipv4(candidate);
        if after_ok && is_valid_len && (has_sep || starts_plus) && !looks_ssn && !looks_ipv4 {
            out.push((i, last_digit));
            i = last_digit;
            continue;
        }
        i += 1;
    }
    out
}

fn find_ipv4s(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if !bytes[i].is_ascii_digit() || (i > 0 && (is_word_byte(bytes[i - 1]) || bytes[i - 1] == b'.')) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            j += 1;
        }
        let mut e = j;
        while e > i && bytes[e - 1] == b'.' {
            e -= 1;
        }
        let after_ok = e == n || !is_word_byte(bytes[e]);
        if after_ok && is_valid_ipv4(&text[i..e]) {
            out.push((i, e));
            i = e;
            continue;
        }
        i = j.max(i + 1);
    }
    out
}

// ---------------------------------------------------------------------------
// Safe linear-time custom pattern matcher (no backtracking ReDoS)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum Atom {
    Literal(char),
    Any,
    Digit,
    Word,
    Class(Vec<(char, char)>, bool), // (ranges, negated)
}

impl Atom {
    fn matches(&self, ch: char) -> bool {
        match self {
            Atom::Literal(c) => ch.eq_ignore_ascii_case(c),
            Atom::Any => ch != '\n',
            Atom::Digit => ch.is_ascii_digit(),
            Atom::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Atom::Class(ranges, neg) => {
                let hit = ranges.iter().any(|&(a, b)| ch >= a && ch <= b);
                if *neg { !hit } else { hit }
            }
        }
    }
}

#[derive(Clone)]
struct Step {
    atom: Atom,
    min: usize,
    max: Option<usize>, // None = unbounded (`*`, `+`)
}

fn compile_custom_pattern(pattern: &str) -> Result<Vec<Step>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut steps = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let atom = match ch {
            '\\' if i + 1 < chars.len() => {
                i += 1;
                match chars[i] {
                    'd' => Atom::Digit,
                    'w' => Atom::Word,
                    other => Atom::Literal(other),
                }
            }
            '#' => Atom::Digit,
            '?' => Atom::Any,
            '*' => {
                // Glob wildcard `*` -> zero or more non-whitespace chars.
                steps.push(Step {
                    atom: Atom::Class(vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')], true),
                    min: 0,
                    max: None,
                });
                i += 1;
                continue;
            }
            '.' => Atom::Any,
            '[' => {
                i += 1;
                let neg = i < chars.len() && chars[i] == '^';
                if neg {
                    i += 1;
                }
                let mut ranges = Vec::new();
                while i < chars.len() && chars[i] != ']' {
                    let lo = chars[i];
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        ranges.push((lo, chars[i + 2]));
                        i += 3;
                    } else {
                        ranges.push((lo, lo));
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return Err(Error::Unsupported("unclosed '[' in custom PII pattern".into()));
                }
                Atom::Class(ranges, neg)
            }
            '^' | '$' => {
                i += 1;
                continue;
            }
            other => Atom::Literal(other),
        };
        i += 1;

        let (min, max) = if i < chars.len() {
            match chars[i] {
                '+' => {
                    i += 1;
                    (1, None)
                }
                '{' => {
                    if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '}') {
                        let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                        let parsed = if let Some((a, b)) = inner.split_once(',') {
                            let lo = a.trim().parse::<usize>().ok();
                            let hi = if b.trim().is_empty() {
                                Some(None)
                            } else {
                                b.trim().parse::<usize>().ok().map(Some)
                            };
                            lo.zip(hi)
                        } else {
                            inner.trim().parse::<usize>().ok().map(|v| (v, Some(v)))
                        };
                        if let Some((lo, hi)) = parsed {
                            i += rel_end + 2;
                            (lo.min(128), hi.map(|h| h.max(lo).min(128)))
                        } else {
                            (1, Some(1))
                        }
                    } else {
                        (1, Some(1))
                    }
                }
                _ => (1, Some(1)),
            }
        } else {
            (1, Some(1))
        };
        steps.push(Step { atom, min, max });
    }
    if steps.is_empty() {
        return Err(Error::Unsupported("custom PII pattern is empty".into()));
    }
    Ok(steps)
}

/// Linear-time greedy NFA-style match starting at char index `start`, capped at 256 chars.
fn match_steps_at(chars: &[char], start: usize, steps: &[Step]) -> Option<usize> {
    let max_end = chars.len().min(start + 256);
    // Track reachable positions across each step using a bounded boolean frontier.
    let width = max_end - start + 1;
    let mut cur = vec![false; width];
    cur[0] = true;
    for step in steps {
        let mut next = vec![false; width];
        for (pos, &alive) in cur.iter().enumerate() {
            if !alive {
                continue;
            }
            let mut count = 0usize;
            if step.min == 0 {
                next[pos] = true;
            }
            let limit = step.max.unwrap_or(width - 1 - pos).min(width - 1 - pos);
            while count < limit {
                if !step.atom.matches(chars[start + pos + count]) {
                    break;
                }
                count += 1;
                if count >= step.min {
                    next[pos + count] = true;
                }
            }
        }
        if !next.iter().any(|&v| v) {
            return None;
        }
        cur = next;
    }
    cur.iter().rposition(|&v| v).filter(|&end| end > 0).map(|end| start + end)
}

fn find_custom(text: &str, pattern: &str) -> Result<Vec<(usize, usize)>> {
    let steps = compile_custom_pattern(pattern)?;
    let char_offsets: Vec<(usize, char)> = text.char_indices().collect();
    let chars: Vec<char> = char_offsets.iter().map(|&(_, c)| c).collect();
    let mut out = Vec::new();
    let mut ci = 0usize;
    while ci < chars.len() {
        if let Some(end_ci) = match_steps_at(&chars, ci, &steps) {
            let bs = char_offsets[ci].0;
            let be = if end_ci < char_offsets.len() {
                char_offsets[end_ci].0
            } else {
                text.len()
            };
            out.push((bs, be));
            ci = end_ci;
        } else {
            ci += 1;
        }
    }
    Ok(out)
}

fn collect_page_spans(items: &[acroforge_render::TextItem]) -> (String, Vec<(usize, usize, [f64; 4])>) {
    let mut combined = String::new();
    let mut spans = Vec::with_capacity(items.len());
    let mut prev: Option<(f64, f64, f64)> = None;
    for item in items {
        if let Some((py, p_end_x, psize)) = prev {
            let sz = psize.max(item.size).max(1.0);
            if (item.y - py).abs() > sz * 0.6 {
                combined.push('\n');
            } else if item.x - p_end_x > sz * 0.18 {
                combined.push(' ');
            }
        }
        let s = combined.len();
        combined.push_str(&item.text);
        let e = combined.len();
        spans.push((s, e, item.bbox()));
        prev = Some((item.y, item.end_x, item.size));
    }
    (combined, spans)
}

fn bbox_for_range(spans: &[(usize, usize, [f64; 4])], hs: usize, he: usize) -> Option<[f64; 4]> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &(ss, se, bb) in spans {
        if se > hs && ss < he {
            x0 = x0.min(bb[0]);
            y0 = y0.min(bb[1]);
            x1 = x1.max(bb[2]);
            y1 = y1.max(bb[3]);
        }
    }
    if x0.is_finite() && x1 > x0 {
        Some([x0, y0, x1, y1])
    } else {
        None
    }
}

/// Scan every page of `doc` for validated PII matches without modifying the document.
pub fn scan_pii(
    doc: &Document,
    presets: &[PiiPreset],
    custom_pattern: Option<&str>,
) -> Result<Vec<PiiMatch>> {
    if doc.security().is_some() {
        return Err(Error::Unsupported(
            "PII scanning of encrypted PDFs requires removing protection first".into(),
        ));
    }
    let custom = custom_pattern.map(str::trim).filter(|s| !s.is_empty());
    if presets.is_empty() && custom.is_none() {
        return Err(Error::Unsupported("select at least one PII preset or custom pattern".into()));
    }
    if let Some(pat) = custom {
        let _ = compile_custom_pattern(pat)?;
    }

    let session = Session::from_bytes(doc.raw_bytes().to_vec(), None)?;
    let mut matches = Vec::new();
    for page_idx in 0..session.page_count() {
        let items = session.page_text(page_idx)?;
        if items.is_empty() {
            continue;
        }
        let (text, spans) = collect_page_spans(&items);
        let mut occupied: Vec<(usize, usize)> = Vec::new();

        for &preset in presets {
            let ranges = match preset {
                PiiPreset::CreditCard => find_credit_cards(&text),
                PiiPreset::Iban => find_ibans(&text),
                PiiPreset::Ssn => find_ssns(&text),
                PiiPreset::Email => find_emails(&text),
                PiiPreset::Phone => find_phones(&text),
                PiiPreset::Ipv4 => find_ipv4s(&text),
            };
            for (hs, he) in ranges {
                if occupied.iter().any(|&(os, oe)| hs < oe && he > os) {
                    continue;
                }
                if let Some(rect_display) = bbox_for_range(&spans, hs, he) {
                    occupied.push((hs, he));
                    matches.push(PiiMatch {
                        page: page_idx,
                        preset: preset.label().to_string(),
                        value: text[hs..he].to_string(),
                        rect_display,
                    });
                }
            }
        }
        if let Some(pat) = custom {
            for (hs, he) in find_custom(&text, pat)? {
                if occupied.iter().any(|&(os, oe)| hs < oe && he > os) {
                    continue;
                }
                if let Some(rect_display) = bbox_for_range(&spans, hs, he) {
                    occupied.push((hs, he));
                    matches.push(PiiMatch {
                        page: page_idx,
                        preset: "custom".to_string(),
                        value: text[hs..he].to_string(),
                        rect_display,
                    });
                }
            }
        }
    }
    Ok(matches)
}

/// Detect validated PII matches across all pages and permanently redact them via
/// content-stream stripping, opaque black box burn, and full non-incremental rewrite.
pub fn redact_pii(
    doc: &Document,
    presets: &[PiiPreset],
    custom_pattern: Option<&str>,
    scrub_metadata: bool,
    author: &str,
) -> Result<(Vec<u8>, PiiRedactReport)> {
    let matches = scan_pii(doc, presets, custom_pattern)?;
    if matches.is_empty() {
        return Err(Error::Unsupported("no matching PII found in document".into()));
    }

    let mut cur_bytes = doc.raw_bytes().to_vec();
    let mut by_preset: BTreeMap<String, usize> = BTreeMap::new();
    let mut targets_by_page: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    for m in &matches {
        let d = Document::from_bytes(cur_bytes)?;
        cur_bytes = mark_redaction(
            &d,
            m.page,
            m.rect_display,
            &format!("PII: {}", m.preset),
            author,
        )?;
        *by_preset.entry(m.preset.clone()).or_insert(0) += 1;
        targets_by_page.entry(m.page).or_default().push(m.value.clone());
    }

    // Strip all matched PII values from their page content streams before final rewrite.
    for (page_idx, targets) in &targets_by_page {
        let d = Document::from_bytes(cur_bytes.clone())?;
        let (next_b, hits) =
            crate::pro_features::strip_texts_from_page_stream(&d, *page_idx, targets)?;
        if hits == 0 {
            return Err(Error::Unsupported(format!(
                "PII redaction failed on page {}: could not strip matched content",
                page_idx + 1
            )));
        }
        cur_bytes = next_b;
    }

    // Verify none of the matched PII values remain in extracted text on any page.
    let verify_session = Session::from_bytes(cur_bytes.clone(), None)?;
    for (page_idx, targets) in &targets_by_page {
        let txt = crate::search::items_to_text(&verify_session.page_text(*page_idx)?);
        for t in targets {
            if txt.contains(t.as_str()) {
                return Err(Error::Unsupported(format!(
                    "PII redaction verification failed on page {}: value remained after stripping",
                    page_idx + 1
                )));
            }
        }
    }

    // Reuse non-incremental burn + metadata scrub + GC rewrite pipeline.
    let d_final = Document::from_bytes(cur_bytes)?;
    let (rebuilt, count) = apply_redactions_inner(&d_final, scrub_metadata, Some(("\u{0000}", true)))?;
    Ok((
        rebuilt,
        PiiRedactReport {
            redacted_count: count,
            by_preset,
            matches,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_luhn_and_iban_mod97() {
        assert!(is_valid_luhn("4532-0151-1283-0366"));
        assert!(!is_valid_luhn("4532-0151-1283-0367"));
        assert!(!is_valid_luhn("1111 1111 1111 1111"));

        assert!(is_valid_iban("GB82 WEST 1234 5698 7654 32"));
        assert!(is_valid_iban("DE89370400440532013000"));
        assert!(!is_valid_iban("GB82 WEST 1234 5698 7654 33"));
    }

    #[test]
    fn finds_all_presets_and_custom_patterns() {
        let sample = concat!(
            "Card 4532-0151-1283-0366 bad 4532-0151-1283-0367\n",
            "IBAN DE89370400440532013000 bad DE89370400440532013001\n",
            "SSN 123-45-6789 Email alice@tervixa.in\n",
            "Phone +91-98765-43210 IP 192.168.10.25 badip 999.1.1.1\n",
            "Emp EMP-4821",
        );
        let pdf = crate::create::create_from_text(sample, "PII Test", crate::PageSize::A4, 10.0).unwrap();
        let doc = Document::from_bytes(pdf).unwrap();
        let hits = scan_pii(&doc, PiiPreset::all(), Some("EMP-####")).unwrap();
        assert!(hits.iter().any(|m| m.preset == "credit_card" && m.value == "4532-0151-1283-0366"));
        assert!(!hits.iter().any(|m| m.value == "4532-0151-1283-0367"));
        assert!(hits.iter().any(|m| m.preset == "iban" && m.value == "DE89370400440532013000"));
        assert!(!hits.iter().any(|m| m.value == "DE89370400440532013001"));
        assert!(hits.iter().any(|m| m.preset == "ssn" && m.value == "123-45-6789"));
        assert!(hits.iter().any(|m| m.preset == "email" && m.value == "alice@tervixa.in"));
        assert!(hits.iter().any(|m| m.preset == "phone"));
        assert!(hits.iter().any(|m| m.preset == "ipv4" && m.value == "192.168.10.25"));
        assert!(hits.iter().any(|m| m.preset == "custom" && m.value == "EMP-4821"));
    }

    #[test]
    fn redact_pii_strips_valid_and_keeps_invalid_checksum() {
        let sample = "Pay 4532-0151-1283-0366 not 4532-0151-1283-0367 done.";
        let pdf = crate::create::create_from_text(sample, "Invoice", crate::PageSize::A4, 11.0).unwrap();
        let doc = Document::from_bytes(pdf).unwrap();
        let (redacted, rep) = redact_pii(&doc, &[PiiPreset::CreditCard], None, true, "QA").unwrap();
        assert_eq!(rep.redacted_count, 1);
        assert_eq!(rep.by_preset.get("credit_card"), Some(&1));
        assert!(!redacted.windows(19).any(|w| w == b"4532-0151-1283-0366"));
        let txt = Session::from_bytes(redacted, None).unwrap().all_text().unwrap();
        assert!(txt.contains("4532-0151-1283-0367"), "invalid checksum should be untouched: {txt}");
    }
}
