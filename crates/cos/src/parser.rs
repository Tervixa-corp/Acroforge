//! Document loading: cross-reference tables and streams, object streams,
//! stream decoding, and brute-force repair of damaged files.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::filter::{self, DecodeParms};
use crate::lexer::{is_regular, is_whitespace, Lexer, Token};
use crate::object::{Dict, Object, Ref, Stream};
use crate::security::SecurityHandler;

/// Where an object lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XrefEntry {
    /// Object was deleted; a later revision may reuse the number.
    Free { next_free: u32 },
    /// A direct object at a byte offset.
    InFile { offset: u64, gen: u16 },
    /// A compressed object inside an object stream (`/Type /ObjStm`).
    InStream { stream_num: u32, index: u32 },
}

/// A parsed object stream.
#[derive(Clone, Debug)]
struct ObjStm {
    offsets: Vec<(u32, usize)>,
    first: usize,
    data: Vec<u8>,
}

/// An open PDF document.
///
/// Objects are resolved lazily and memoised. The original file bytes are kept
/// verbatim so that incremental saves never rewrite what was not changed.
pub struct Document {
    data: Vec<u8>,
    xref: HashMap<u32, XrefEntry>,
    cache: RefCell<HashMap<u32, Object>>,
    objstms: RefCell<HashMap<u32, ObjStm>>,
    trailer: Dict,
    /// Human-readable notes about repairs performed while loading.
    pub repairs: Vec<String>,
    /// Version from the `%PDF-x.y` header, e.g. "1.7".
    pub version: String,
    /// Active security handler, when the file is encrypted.
    crypt: Option<Arc<SecurityHandler>>,
    /// Object number of the `/Encrypt` dictionary, which is never decrypted.
    encrypt_num: Option<u32>,
    /// First element of the trailer `/ID`.
    id0: Vec<u8>,
}

impl Document {
    // ---------------------------------------------------------------- loading

    /// Open a document, trying the empty password first.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_password(data, b"")
    }

    /// Open a document with a user or owner password.
    ///
    /// Strings and stream bodies are decrypted as objects are loaded, so every
    /// consumer above this layer sees plain bytes.
    pub fn from_bytes_with_password(data: Vec<u8>, password: &[u8]) -> Result<Self> {
        let version = read_header_version(&data);
        let mut doc = Document {
            data,
            xref: HashMap::new(),
            cache: RefCell::new(HashMap::new()),
            objstms: RefCell::new(HashMap::new()),
            trailer: Dict::new(),
            repairs: Vec::new(),
            version,
            crypt: None,
            encrypt_num: None,
            id0: Vec::new(),
        };
        doc.load_xref_chain();
        if doc.xref.is_empty() || doc.trailer.get("Root").is_none() {
            doc.rebuild_xref();
        }
        doc.id0 = first_id(&doc.trailer);
        if let Some(enc) = doc.trailer.get("Encrypt").cloned() {
            let num = match &enc {
                Object::Ref(r) => Some(r.num),
                _ => None,
            };
            let dict = match &enc {
                Object::Ref(r) => match doc.get_ref(*r)? {
                    Object::Dict(d) => d,
                    Object::Stream(s) => s.dict,
                    _ => return Err(Error::Filter("malformed /Encrypt entry".into())),
                },
                Object::Dict(d) => d.clone(),
                _ => return Err(Error::Filter("malformed /Encrypt entry".into())),
            };
            let handler = SecurityHandler::from_encrypt(&dict, &doc.id0, password)
                .map_err(|e| match e {
                    Error::Password | Error::Unsupported(_) | Error::Filter(_) => e,
                    _ => Error::Encrypted,
                })?;
            doc.encrypt_num = num;
            doc.crypt = Some(Arc::new(handler));
            // Objects read before the key was known are stale.
            doc.cache.borrow_mut().clear();
        }
        Ok(doc)
    }

    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let data = std::fs::read(path)?;
        Self::from_bytes(data)
    }

    pub fn open_with_password(
        path: impl AsRef<std::path::Path>,
        password: &[u8],
    ) -> Result<Self> {
        let data = std::fs::read(path)?;
        Self::from_bytes_with_password(data, password)
    }

    /// The active security handler, when the file is encrypted.
    pub fn security(&self) -> Option<&SecurityHandler> {
        self.crypt.as_deref()
    }

    /// The trailer `/ID` first element.
    pub fn file_id(&self) -> &[u8] {
        &self.id0
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Find the final `startxref` offset.
    fn find_startxref(&self) -> Option<u64> {
        let data = &self.data;
        let window = data.len().saturating_sub(4096);
        let tail = &data[window..];
        let needle = b"startxref";
        let mut last = None;
        let mut i = 0;
        while i + needle.len() <= tail.len() {
            if &tail[i..i + needle.len()] == needle {
                last = Some(i);
            }
            i += 1;
        }
        let start = window + last? + needle.len();
        let mut lex = Lexer::at(data, start);
        lex.skip_whitespace();
        match lex.next_token().ok()? {
            Token::Int(v) if v >= 0 => Some(v as u64),
            _ => None,
        }
    }

    fn load_xref_chain(&mut self) {
        let Some(start) = self.find_startxref() else {
            return;
        };
        // Walk the /Prev chain. `visited` guards against loops in hostile files.
        let mut visited = std::collections::HashSet::new();
        let mut next = Some(start);
        let mut first_pass = true;
        while let Some(off) = next {
            if !visited.insert(off) || off as usize >= self.data.len() {
                break;
            }
            match self.read_xref_section(off) {
                Ok((entries, trailer)) => {
                    for (num, e) in entries {
                        // Earlier sections win: the chain is newest-first.
                        self.xref.entry(num).or_insert(e);
                    }
                    let prev = trailer.get("Prev").and_then(|o| o.as_i64());
                    let xref_stm = trailer.get("XRefStm").and_then(|o| o.as_i64());
                    if first_pass {
                        for (k, v) in &trailer {
                            self.trailer.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        first_pass = false;
                    } else {
                        for (k, v) in &trailer {
                            self.trailer.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                    // A hybrid file also has a cross-reference stream.
                    if let Some(xs) = xref_stm {
                        if let Ok((e2, _)) = self.read_xref_section(xs as u64) {
                            for (num, e) in e2 {
                                self.xref.entry(num).or_insert(e);
                            }
                        }
                    }
                    next = prev.map(|p| p as u64);
                }
                Err(_) => break,
            }
        }
    }

    fn read_xref_section(&mut self, offset: u64) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
        let offset = offset as usize;
        if offset >= self.data.len() {
            return Err(Error::Syntax {
                offset,
                msg: "xref offset past end of file".into(),
            });
        }
        let mut lex = Lexer::at(&self.data, offset);
        lex.skip_whitespace();
        if lex.starts_with(b"xref") {
            lex.pos += 4;
            Self::read_xref_table(&mut lex)
        } else {
            self.read_xref_stream(offset)
        }
    }

    fn read_xref_table(lex: &mut Lexer<'_>) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
        let mut entries = Vec::new();
        loop {
            lex.skip_whitespace();
            if lex.starts_with(b"trailer") {
                lex.pos += 7;
                break;
            }
            let tok = lex.next_token()?;
            let (start, count) = match tok {
                Token::Int(s) => match lex.next_token()? {
                    Token::Int(c) => (s, c),
                    _ => break,
                },
                Token::Eof => break,
                _ => break,
            };
            if start < 0 || count < 0 || count > 2_000_000 {
                break;
            }
            for i in 0..count {
                lex.skip_whitespace();
                let tok = lex.next_token()?;
                let off = match tok {
                    Token::Int(v) => v,
                    _ => return Err(Error::Syntax { offset: lex.pos, msg: "bad xref entry offset".into() }),
                };
                let gen = match lex.next_token()? {
                    Token::Int(v) => v,
                    _ => return Err(Error::Syntax { offset: lex.pos, msg: "bad xref entry gen".into() }),
                };
                let kind = match lex.next_token()? {
                    Token::Keyword(k) => k,
                    _ => return Err(Error::Syntax { offset: lex.pos, msg: "bad xref entry type".into() }),
                };
                let num = (start + i) as u32;
                match kind.as_str() {
                    "n" => {
                        entries.push((
                            num,
                            XrefEntry::InFile {
                                offset: off.max(0) as u64,
                                gen: gen.clamp(0, 65535) as u16,
                            },
                        ));
                    }
                    "f" => {
                        entries.push((
                            num,
                            XrefEntry::Free {
                                next_free: off.max(0) as u32,
                            },
                        ));
                    }
                    _ => {}
                }
            }
        }
        let trailer = match lex.parse_object()? {
            Object::Dict(d) => d,
            _ => Dict::new(),
        };
        Ok((entries, trailer))
    }

    fn read_xref_stream(&mut self, offset: usize) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
        let (obj, _) = self.parse_indirect_at(offset)?;
        let Object::Stream(stream) = obj else {
            return Err(Error::Syntax {
                offset,
                msg: "xref offset does not point at a stream".into(),
            });
        };
        let data = decode_stream(&stream)?;
        let w: Vec<usize> = stream
            .dict
            .get("W")
            .and_then(|o| o.as_array())
            .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0).max(0) as usize).collect())
            .unwrap_or_default();
        if w.len() < 3 {
            return Err(Error::Syntax { offset, msg: "xref stream missing /W".into() });
        }
        let size = stream.dict.get("Size").and_then(|o| o.as_i64()).unwrap_or(0);
        let index: Vec<i64> = stream
            .dict
            .get("Index")
            .and_then(|o| o.as_array())
            .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0)).collect())
            .unwrap_or_else(|| vec![0, size]);

        let row = w[0] + w[1] + w[2];
        if row == 0 {
            return Err(Error::Syntax { offset, msg: "xref stream has zero-width rows".into() });
        }
        let mut entries = Vec::new();
        let mut pos = 0usize;
        let read_field = |data: &[u8], pos: &mut usize, width: usize| -> u64 {
            let mut v: u64 = 0;
            for _ in 0..width {
                v = (v << 8) | data.get(*pos).copied().unwrap_or(0) as u64;
                *pos += 1;
            }
            v
        };
        for chunk in index.chunks(2) {
            if chunk.len() < 2 {
                break;
            }
            let (start, count) = (chunk[0].max(0) as u32, chunk[1].max(0) as u64);
            for i in 0..count {
                if pos + row > data.len() {
                    break;
                }
                // A zero-width type field defaults to type 1.
                let kind = if w[0] == 0 {
                    1
                } else {
                    read_field(&data, &mut pos, w[0])
                };
                let f2 = read_field(&data, &mut pos, w[1]);
                let f3 = read_field(&data, &mut pos, w[2]);
                let num = start + i as u32;
                match kind {
                    0 => entries.push((num, XrefEntry::Free { next_free: f2 as u32 })),
                    1 => entries.push((
                        num,
                        XrefEntry::InFile {
                            offset: f2,
                            gen: f3.clamp(0, 65535) as u16,
                        },
                    )),
                    2 => entries.push((
                        num,
                        XrefEntry::InStream {
                            stream_num: f2 as u32,
                            index: f3 as u32,
                        },
                    )),
                    _ => {}
                }
            }
        }
        Ok((entries, stream.dict))
    }

    /// Rebuild the cross-reference index by scanning every `N G obj` header.
    /// Used when the file is damaged or truncated.
    fn rebuild_xref(&mut self) {
        self.repairs.push("cross-reference index rebuilt by scanning objects".into());
        self.xref.clear();
        self.cache.borrow_mut().clear();
        let data = &self.data;
        let mut i = 0usize;
        while i + 3 < data.len() {
            // Skip to a digit.
            if !data[i].is_ascii_digit() {
                i += 1;
                continue;
            }
            let start = i;
            // Must be at a token boundary.
            if start > 0 && is_regular(data[start - 1]) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < data.len() && data[j].is_ascii_digit() {
                j += 1;
            }
            let num: u32 = match std::str::from_utf8(&data[i..j]).ok().and_then(|s| s.parse().ok()) {
                Some(v) => v,
                None => {
                    i = j;
                    continue;
                }
            };
            let mut lex = Lexer::at(data, j);
            lex.skip_whitespace();
            let gen = match lex.next_token() {
                Ok(Token::Int(g)) if (0..=65535).contains(&g) => g as u16,
                _ => {
                    i = j;
                    continue;
                }
            };
            lex.skip_whitespace();
            if !lex.starts_with(b"obj") {
                i = j;
                continue;
            }
            self.xref.insert(num, XrefEntry::InFile { offset: start as u64, gen });
            i = lex.pos + 3;
        }

        // Recover a trailer: prefer a real `/Root`, fall back to a Catalog scan.
        let mut trailer: Dict = Dict::new();
        {
            let mut lex = Lexer::new(data);
            let mut last_trailer: Option<Dict> = None;
            while let Ok(tok) = lex.next_token() {
                if tok == Token::Eof {
                    break;
                }
                if tok.is_keyword("trailer") {
                    if let Ok(Object::Dict(d)) = lex.parse_object() {
                        last_trailer = Some(d);
                    }
                }
            }
            if let Some(d) = last_trailer {
                trailer = d;
            }
        }
        if trailer.get("Root").is_none() {
            let nums: Vec<u32> = self.xref.keys().copied().collect();
            for n in nums {
                if let Ok(obj) = self.get_ref(Ref::new(n, 0)) {
                    if let Some(d) = obj.as_dict() {
                        if d.get("Type").and_then(|t| t.as_name()) == Some("Catalog") {
                            trailer.insert("Root".into(), Object::Ref(Ref::new(n, 0)));
                            break;
                        }
                    }
                }
            }
        }
        if trailer.get("Root").is_none() {
            // Search for an encrypt dictionary to report the real reason.
            for n in self.xref.keys().copied().collect::<Vec<_>>() {
                if let Ok(obj) = self.get_ref(Ref::new(n, 0)) {
                    if obj.get("Filter").and_then(|v| v.as_name()).is_some()
                        && obj.get("O").is_some()
                        && obj.get("U").is_some()
                    {
                        trailer.insert("Encrypt".into(), Object::Ref(Ref::new(n, 0)));
                        break;
                    }
                }
            }
        }
        if let Some(prev) = self.trailer.get("Info").cloned() {
            trailer.entry("Info".into()).or_insert(prev);
        }
        self.trailer = trailer;
    }

    // -------------------------------------------------------------- accessors

    pub fn trailer(&self) -> &Dict {
        &self.trailer
    }

    pub fn catalog_ref(&self) -> Option<Ref> {
        match self.trailer.get("Root") {
            Some(Object::Ref(r)) => Some(*r),
            _ => None,
        }
    }

    /// Number of live (non-free) objects.
    pub fn object_count(&self) -> usize {
        self.xref
            .values()
            .filter(|e| !matches!(e, XrefEntry::Free { .. }))
            .count()
    }

    pub fn xref_entries(&self) -> impl Iterator<Item = (&u32, &XrefEntry)> {
        self.xref.iter()
    }

    /// Resolve an indirect object, memoised.
    pub fn get_ref(&self, r: Ref) -> Result<Object> {
        if let Some(o) = self.cache.borrow().get(&r.num) {
            return Ok(o.clone());
        }
        let Some(entry) = self.xref.get(&r.num).copied() else {
            return Ok(Object::Null);
        };
        let obj = match entry {
            XrefEntry::Free { .. } => Object::Null,
            XrefEntry::InFile { offset, .. } => match self.parse_indirect_at(offset as usize) {
                Ok((o, _)) => o,
                Err(e) => {
                    // A wrong offset is common in damaged files; try a scan.
                    match self.scan_for_object(r.num) {
                        Some(o) => o,
                        None => return Err(e),
                    }
                }
            },
            XrefEntry::InStream { stream_num, index } => self.get_from_objstm(stream_num, index)?,
        };
        let obj = match (&self.crypt, entry) {
            // Objects inside an object stream are already plaintext: the
            // containing stream was decrypted as a whole. The /Encrypt
            // dictionary itself is never encrypted.
            (Some(sec), XrefEntry::InFile { .. }) if Some(r.num) != self.encrypt_num => {
                decrypt_object(&obj, sec, r.num)?
            }
            _ => obj,
        };
        self.cache.borrow_mut().insert(r.num, obj.clone());
        Ok(obj)
    }

    fn scan_for_object(&self, num: u32) -> Option<Object> {
        let needle = format!("{num}");
        let data = &self.data;
        let mut i = 0usize;
        while i < data.len() {
            let idx = data[i..]
                .windows(needle.len())
                .position(|w| w == needle.as_bytes())?;
            let at = i + idx;
            let ok_before = at == 0 || is_whitespace(data[at - 1]) || data[at - 1].is_delimiter_or_open();
            if ok_before {
                let mut lex = Lexer::at(data, at);
                if let (Ok(Token::Int(n)), Ok(Token::Int(_)), Ok(Token::Keyword(k))) = (
                    lex.next_token(),
                    lex.next_token(),
                    lex.next_token(),
                ) {
                    if n == num as i64 && k == "obj" {
                        if let Ok((o, _)) = self.parse_indirect_at(at) {
                            return Some(o);
                        }
                    }
                }
            }
            i = at + needle.len();
        }
        None
    }

    fn get_from_objstm(&self, stream_num: u32, index: u32) -> Result<Object> {
        self.ensure_objstm(stream_num)?;
        let stms = self.objstms.borrow();
        let Some(stm) = stms.get(&stream_num) else {
            return Ok(Object::Null);
        };
        let Some(&(_num, off)) = stm.offsets.get(index as usize) else {
            return Ok(Object::Null);
        };
        let start = stm.first + off;
        if start > stm.data.len() {
            return Ok(Object::Null);
        }
        let mut lex = Lexer::at(&stm.data, start);
        lex.parse_object()
    }

    fn ensure_objstm(&self, stream_num: u32) -> Result<()> {
        if self.objstms.borrow().contains_key(&stream_num) {
            return Ok(());
        }
        let obj = self.get_ref(Ref::new(stream_num, 0))?;
        let Object::Stream(stream) = obj else {
            return Ok(());
        };
        let data = decode_stream(&stream)?;
        let n = stream.dict.get("N").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        let first = stream.dict.get("First").and_then(|o| o.as_i64()).unwrap_or(0).max(0) as usize;
        let mut lex = Lexer::new(&data);
        let mut offsets = Vec::with_capacity(n);
        for _ in 0..n {
            let num = match lex.next_token() {
                Ok(Token::Int(v)) => v as u32,
                _ => break,
            };
            let off = match lex.next_token() {
                Ok(Token::Int(v)) => v.max(0) as usize,
                _ => break,
            };
            offsets.push((num, off));
        }
        self.objstms
            .borrow_mut()
            .insert(stream_num, ObjStm { offsets, first, data });
        Ok(())
    }

    /// Resolve `obj` if it is a reference; otherwise clone it.
    pub fn resolve(&self, obj: &Object) -> Object {
        let mut cur = obj.clone();
        // Guard against reference cycles.
        for _ in 0..32 {
            match cur {
                Object::Ref(r) => match self.get_ref(r) {
                    Ok(o) => cur = o,
                    Err(_) => return Object::Null,
                },
                other => return other,
            }
        }
        Object::Null
    }

    /// Dictionary lookup that resolves references along the way.
    pub fn resolve_get(&self, obj: &Object, key: &str) -> Option<Object> {
        let o = self.resolve(obj);
        o.get(key).map(|v| self.resolve(v))
    }

    // ------------------------------------------------------------- low level

    /// Parse `N G obj ... endobj` at a byte offset.
    fn parse_indirect_at(&self, offset: usize) -> Result<(Object, Ref)> {
        let data = &self.data;
        if offset >= data.len() {
            return Err(Error::Syntax { offset, msg: "object offset past end".into() });
        }
        let mut lex = Lexer::at(data, offset);
        lex.skip_whitespace();
        let num = match lex.next_token()? {
            Token::Int(v) if v >= 0 => v as u32,
            _ => return Err(Error::Syntax { offset, msg: "expected object number".into() }),
        };
        let gen = match lex.next_token()? {
            Token::Int(v) if (0..=65535).contains(&v) => v as u16,
            _ => return Err(Error::Syntax { offset, msg: "expected generation number".into() }),
        };
        match lex.next_token()? {
            Token::Keyword(k) if k == "obj" => {}
            _ => return Err(Error::Syntax { offset, msg: "expected `obj`".into() }),
        }
        let r = Ref::new(num, gen);
        let obj = lex.parse_object()?;

        // Stream body?
        let save = lex.pos;
        lex.skip_whitespace();
        if lex.starts_with(b"stream") {
            let dict = match &obj {
                Object::Dict(d) => d.clone(),
                _ => {
                    return Err(Error::Syntax {
                        offset: lex.pos,
                        msg: "stream without dictionary".into(),
                    })
                }
            };
            lex.pos += 6;
            // The keyword is followed by CRLF or LF (a lone CR is tolerated).
            if lex.peek_byte() == Some(b'\r') {
                lex.pos += 1;
            }
            if lex.peek_byte() == Some(b'\n') {
                lex.pos += 1;
            }
            let body_start = lex.pos;
            let declared = dict
                .get("Length")
                .map(|o| match o {
                    Object::Ref(r) => self.get_ref(*r).ok().and_then(|v| v.as_i64()),
                    other => other.as_i64(),
                })
                .flatten()
                .filter(|v| *v >= 0)
                .map(|v| v as usize);

            let mut end = None;
            let mut raw = Vec::new();
            if let Some(len) = declared {
                let stop = body_start.saturating_add(len);
                if stop <= data.len() {
                    // Trust /Length only if `endstream` follows nearby.
                    let mut probe = Lexer::at(data, stop);
                    probe.skip_whitespace();
                    if probe.starts_with(b"endstream") {
                        raw = data[body_start..stop].to_vec();
                        end = Some(stop);
                    }
                }
            }
            if end.is_none() {
                // Fall back to searching for the `endstream` keyword.
                match find_subslice(&data[body_start..], b"endstream") {
                    Some(idx) => {
                        let mut stop = body_start + idx;
                        // Trim the EOL that precedes `endstream`.
                        if stop > body_start && data[stop - 1] == b'\n' {
                            stop -= 1;
                            if stop > body_start && data[stop - 1] == b'\r' {
                                stop -= 1;
                            }
                        }
                        raw = data[body_start..stop].to_vec();
                        end = Some(stop);
                    }
                    None => {
                        raw = data[body_start..].to_vec();
                        end = Some(data.len());
                    }
                }
            }
            let mut pos = end.unwrap_or(data.len());
            let lex2 = Lexer::at(data, pos);
            if lex2.starts_with(b"endstream") {
                pos = lex2.pos + 9;
            }
            let _ = pos;
            let mut dict = dict;
            dict.insert(
                "Length".into(),
                Object::Int(raw.len() as i64),
            );
            return Ok((Object::Stream(Stream { dict, raw, inline: false }), r));
        }
        let _ = save;
        Ok((obj, r))
    }
}

trait DelimOrOpen {
    fn is_delimiter_or_open(&self) -> bool;
}

impl DelimOrOpen for u8 {
    fn is_delimiter_or_open(&self) -> bool {
        matches!(
            self,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_header_version(data: &[u8]) -> String {
    let head = &data[..data.len().min(1024)];
    if let Some(idx) = find_subslice(head, b"%PDF-") {
        let rest = &head[idx + 5..];
        let end = rest
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b'.'))
            .unwrap_or(rest.len());
        return String::from_utf8_lossy(&rest[..end]).into_owned();
    }
    "1.7".into()
}

/// Decode a stream by applying its /Filter chain.
pub fn decode_stream(stream: &Stream) -> Result<Vec<u8>> {
    let filters = stream_filters(&stream.dict);
    if filters.is_empty() {
        return Ok(stream.raw.clone());
    }
    let parms = stream_decode_parms(&stream.dict);
    let mut data = stream.raw.clone();
    for (i, f) in filters.iter().enumerate() {
        if filter::is_image_codec(f) {
            // Image codecs are consumed by the renderer; leave data encoded.
            break;
        }
        let p = parms.get(i).cloned().flatten();
        data = filter::apply_filter(f, &data, p.as_ref())?;
    }
    Ok(data)
}

/// Filter names in application order.
pub fn stream_filters(dict: &Dict) -> Vec<String> {
    match dict.get("Filter") {
        Some(Object::Name(n)) => vec![n.0.clone()],
        Some(Object::Array(a)) => a
            .iter()
            .filter_map(|o| o.as_name().map(|s| s.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// /DecodeParms entries, aligned with the filter list.
pub fn stream_decode_parms(dict: &Dict) -> Vec<Option<DecodeParms>> {
    let raw = dict.get("DecodeParms").or_else(|| dict.get("DP"));
    let parse = |o: &Object| -> Option<DecodeParms> {
        let d = o.as_dict()?;
        Some(DecodeParms {
            predictor: d.get("Predictor").and_then(|v| v.as_i64()).unwrap_or(1),
            colors: d.get("Colors").and_then(|v| v.as_i64()).unwrap_or(1),
            bits_per_component: d
                .get("BitsPerComponent")
                .and_then(|v| v.as_i64())
                .unwrap_or(8),
            columns: d.get("Columns").and_then(|v| v.as_i64()).unwrap_or(1),
            early_change: d.get("EarlyChange").and_then(|v| v.as_i64()),
        })
    };
    match raw {
        Some(Object::Dict(_)) => vec![parse(raw.unwrap())],
        Some(Object::Array(a)) => a.iter().map(|o| parse(o)).collect(),
        _ => Vec::new(),
    }
}

/// Read a name from a dictionary.
pub fn dict_name(dict: &Dict, key: &str) -> Option<String> {
    dict.get(key).and_then(|o| o.as_name()).map(|s| s.to_string())
}

/// Decrypt every string and stream body inside one object.
fn decrypt_object(obj: &Object, sec: &SecurityHandler, num: u32) -> Result<Object> {
    Ok(match obj {
        Object::Str(bytes) => Object::Str(sec.decrypt(num, 0, bytes)?),
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| decrypt_object(i, sec, num))
                .collect::<Result<Vec<_>>>()?,
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| Ok((k.clone(), decrypt_object(v, sec, num)?)))
                .collect::<Result<Dict>>()?,
        ),
        Object::Stream(s) => {
            let is_metadata = s
                .dict
                .get("Type")
                .and_then(|o| o.as_name())
                .map(|n| n == "Metadata")
                .unwrap_or(false);
            let dict = s
                .dict
                .iter()
                .map(|(k, v)| Ok((k.clone(), decrypt_object(v, sec, num)?)))
                .collect::<Result<Dict>>()?;
            let raw = if is_metadata && !sec.encrypt_metadata {
                s.raw.clone()
            } else {
                sec.decrypt(num, 0, &s.raw)?
            };
            Object::Stream(Stream::new(dict, raw))
        }
        other => other.clone(),
    })
}

/// First element of the trailer `/ID` array (used for key derivation).
fn first_id(trailer: &Dict) -> Vec<u8> {
    trailer
        .get("ID")
        .and_then(|o| o.as_array())
        .and_then(|a| a.first())
        .and_then(|o| o.as_str_bytes())
        .unwrap_or(&[])
        .to_vec()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Build a minimal, valid one-page PDF in memory.
    pub fn minimal_pdf() -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::new();

        let objs: Vec<&[u8]> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
            b"<< /Length 43 >>\nstream\nBT /F1 24 Tf 20 40 Td (Hello AcroForge) Tj ET\nendstream",
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ];
        for (i, body) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objs.len() + 1,
                xref
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn loads_minimal_pdf() {
        let doc = Document::from_bytes(minimal_pdf()).unwrap();
        assert_eq!(doc.version, "1.7");
        assert!(doc.catalog_ref().is_some());
        assert_eq!(doc.object_count(), 5);
        let catalog = doc.resolve(&doc.trailer["Root"].clone());
        assert_eq!(catalog.get("Type").and_then(|t| t.as_name()), Some("Catalog"));
    }

    #[test]
    fn resolves_page_tree() {
        let doc = Document::from_bytes(minimal_pdf()).unwrap();
        let root = doc.catalog_ref().unwrap();
        let catalog = doc.get_ref(root).unwrap();
        let pages = doc.resolve(catalog.get("Pages").unwrap());
        assert_eq!(pages.get("Count").and_then(|c| c.as_i64()), Some(1));
    }

    #[test]
    fn decodes_content_stream() {
        let doc = Document::from_bytes(minimal_pdf()).unwrap();
        let page = doc.get_ref(Ref::new(3, 0)).unwrap();
        let contents = doc.resolve(page.get("Contents").unwrap());
        let Object::Stream(s) = contents else {
            panic!("expected stream");
        };
        let data = decode_stream(&s).unwrap();
        let text = String::from_utf8_lossy(&data);
        assert!(text.contains("Hello AcroForge"), "got: {text}");
    }

    #[test]
    fn repairs_missing_xref() {
        // Chop off the xref table entirely.
        let full = minimal_pdf();
        let cut = find_subslice(&full, b"xref").unwrap();
        let broken = full[..cut].to_vec();
        let doc = Document::from_bytes(broken).unwrap();
        assert!(!doc.repairs.is_empty());
        assert!(doc.catalog_ref().is_some());
        let catalog = doc.resolve(&doc.trailer["Root"].clone());
        assert_eq!(catalog.get("Type").and_then(|t| t.as_name()), Some("Catalog"));
    }

    #[test]
    fn rejects_encrypted() {
        let mut b = crate::build::PdfBuilder::new();
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![])),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        b.id0 = b"0123456789abcdef".to_vec();
        b.id1 = b"0123456789abcdef".to_vec();
        let sec = crate::security::SecurityHandler::new_aes256(
            "correct horse",
            "battery staple",
            crate::security::permissions::ALL,
            &b.id0,
        );
        let bytes = b.finish_encrypted(&sec).unwrap();

        // No password: the document must refuse to open.
        assert!(matches!(Document::from_bytes(bytes.clone()), Err(Error::Password)));
        // Wrong password: still refused.
        assert!(Document::from_bytes_with_password(bytes.clone(), b"wrong").is_err());
        // The right password opens it, and the catalog resolves.
        let doc = Document::from_bytes_with_password(bytes, b"correct horse").unwrap();
        assert!(doc.catalog_ref().is_some());
        assert!(doc.security().is_some());
    }
}
