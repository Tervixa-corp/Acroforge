//! Document loading: cross-reference tables and streams, object streams,
//! stream decoding, and brute-force repair of damaged files.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::filter::{self, DecodeParms};
use crate::lexer::{is_whitespace, Lexer, Token};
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

/// Maximum indirect-reference resolution recursion depth.
const MAX_RESOLVE_DEPTH: usize = 64;
/// Maximum number of entries accepted from an object stream `/N`.
const MAX_OBJSTM_OBJECTS: usize = 100_000;
/// Maximum byte width for a single cross-reference stream `/W` field.
const MAX_XREF_FIELD_WIDTH: i64 = 8;

/// An open PDF document.
///
/// Objects are resolved lazily and memoised. The original file bytes are kept
/// verbatim so that incremental saves never rewrite what was not changed.
pub struct Document {
    data: Vec<u8>,
    xref: HashMap<u32, XrefEntry>,
    cache: RefCell<HashMap<Ref, Object>>,
    objstms: RefCell<HashMap<u32, ObjStm>>,
    resolving: RefCell<HashSet<u32>>,
    resolve_depth: Cell<usize>,
    trailer: Dict,
    /// Human-readable notes about repairs performed while loading.
    pub repairs: Vec<String>,
    /// Object numbers that failed to parse or could not be recovered during loading.
    unreadable_objects: Vec<u32>,
    /// Count of xref generation mismatches corrected against object headers.
    generation_fixes: usize,
    /// True if an object-header scan / xref rebuild was performed while loading.
    rebuilt_xref: bool,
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
            resolving: RefCell::new(HashSet::new()),
            resolve_depth: Cell::new(0),
            trailer: Dict::new(),
            repairs: Vec::new(),
            unreadable_objects: Vec::new(),
            generation_fixes: 0,
            rebuilt_xref: false,
            version,
            crypt: None,
            encrypt_num: None,
            id0: Vec::new(),
        };
        let load_res = doc.load_xref_chain();
        doc.repairs.extend(load_res.log);
        if let Some(msg) = crate::repair::detect_truncated_trailing_update(&doc.data) {
            doc.repairs.push(msg);
            doc.scan_and_merge_missing_objects(false);
        }
        let missing_root_entry = match doc.trailer.get("Root") {
            Some(Object::Ref(r)) => !doc.xref.contains_key(&r.num),
            _ => true,
        };
        if doc.xref.is_empty() || doc.trailer.get("Root").is_none() {
            doc.rebuild_xref();
        } else if load_res.needs_repair || missing_root_entry {
            if missing_root_entry {
                if let Some(Object::Ref(r)) = doc.trailer.get("Root") {
                    doc.repairs.push(format!(
                        "trailer /Root {r} missing from cross-reference index (possible missing /Prev); scanning file"
                    ));
                }
            }
            doc.scan_and_merge_missing_objects(true);
        }
        doc.validate_xref_headers();
        doc.check_missing_prev_reachable();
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

    /// Human-readable log of anomalies detected and repairs performed while loading.
    pub fn repair_log(&self) -> &[String] {
        &self.repairs
    }

    /// Object numbers that failed to parse or could not be recovered while loading.
    pub fn unreadable_objects(&self) -> &[u32] {
        &self.unreadable_objects
    }

    pub(crate) fn generation_fixes(&self) -> usize {
        self.generation_fixes
    }

    pub(crate) fn rebuilt_xref(&self) -> bool {
        self.rebuilt_xref
    }

    pub(crate) fn encrypt_object_number(&self) -> Option<u32> {
        self.encrypt_num
    }

    /// True if the document contains any digital signature dictionaries or signed `/FT /Sig` fields.
    pub fn has_signatures(&self) -> bool {
        crate::repair::detect_signatures(self)
    }

    fn load_xref_chain(&mut self) -> XrefLoadResult {
        let res = load_xref_with_log(&self.data);
        self.xref = res.xref.clone();
        self.trailer = res.trailer.clone();
        res
    }

    /// Validate `InFile` xref entries against their on-disk `N G obj` headers,
    /// correcting generation mismatches and recovering skewed entries from scan.
    fn validate_xref_headers(&mut self) {
        let entries: Vec<(u32, u64, u16)> = self
            .xref
            .iter()
            .filter_map(|(&num, e)| match e {
                XrefEntry::InFile { offset, gen } => Some((num, *offset, *gen)),
                _ => None,
            })
            .collect();
        let mut need_scan = false;
        let mut bad_nums = Vec::new();
        for (num, offset, gen) in entries {
            let off = offset as usize;
            if off >= self.data.len() {
                self.repairs.push(format!(
                    "object {num} xref offset {offset} is past end of file ({} bytes)",
                    self.data.len()
                ));
                bad_nums.push(num);
                need_scan = true;
                continue;
            }
            match crate::repair::peek_object_header(&self.data, off) {
                Some((hdr_num, hdr_gen)) if hdr_num == num => {
                    if hdr_gen != gen {
                        self.xref.insert(
                            num,
                            XrefEntry::InFile {
                                offset,
                                gen: hdr_gen,
                            },
                        );
                        self.generation_fixes += 1;
                        self.repairs.push(format!(
                            "object {num} generation mismatch: xref listed {gen}, header is {hdr_gen}; updated"
                        ));
                    }
                }
                Some((hdr_num, hdr_gen)) => {
                    self.repairs.push(format!(
                        "object {num} xref offset {offset} points to {hdr_num} {hdr_gen} obj; scanning file"
                    ));
                    bad_nums.push(num);
                    need_scan = true;
                }
                None => {
                    self.repairs.push(format!(
                        "object {num} xref offset {offset} lacks valid object header; scanning file"
                    ));
                    bad_nums.push(num);
                    need_scan = true;
                }
            }
        }
        if need_scan {
            for num in bad_nums {
                self.xref.remove(&num);
            }
            self.scan_and_merge_missing_objects(true);
        }
    }

    /// Detect missing `/Prev` pointers where `/Root` exists in the head xref but
    /// objects referenced by `/Root` or `/Pages` are absent from the index.
    fn check_missing_prev_reachable(&mut self) {
        if self.trailer.contains_key("Prev") {
            return;
        }
        let Some(root_ref) = self.catalog_ref() else {
            return;
        };
        let mut missing_found = false;
        let mut stack = vec![root_ref];
        let mut seen = HashSet::new();
        while let Some(r) = stack.pop() {
            if !seen.insert(r.num) || seen.len() > 2_000 {
                continue;
            }
            if !self.xref.contains_key(&r.num) {
                missing_found = true;
                break;
            }
            let Ok(obj) = self.get_ref(r) else {
                continue;
            };
            let mut next_refs = Vec::new();
            collect_direct_refs(&obj, &mut next_refs);
            for nr in next_refs {
                if !self.xref.contains_key(&nr.num) {
                    missing_found = true;
                    break;
                }
                if seen.len() + stack.len() < 2_000 {
                    stack.push(nr);
                }
            }
            if missing_found {
                break;
            }
        }
        if missing_found {
            self.repairs.push(
                "referenced objects missing from cross-reference index (possible missing /Prev); scanning file".into(),
            );
            self.scan_and_merge_missing_objects(true);
        }
    }

    /// Scan object headers and merge any missing/unindexed valid objects into `self.xref`.
    fn scan_and_merge_missing_objects(&mut self, mark_rebuilt: bool) {
        let (headers, unreadable, scan_log) = crate::repair::scan_object_headers(&self.data);
        if mark_rebuilt {
            self.rebuilt_xref = true;
        }
        let mut merged = 0usize;
        for (num, hdr) in headers {
            if !self.xref.contains_key(&num) {
                self.xref.insert(
                    num,
                    XrefEntry::InFile {
                        offset: hdr.offset,
                        gen: hdr.gen,
                    },
                );
                merged += 1;
            }
        }
        if merged > 0 {
            self.repairs
                .push(format!("recovered {merged} unindexed object(s) by scanning file"));
        }
        for num in unreadable {
            if !self.unreadable_objects.contains(&num) {
                self.unreadable_objects.push(num);
            }
        }
        self.unreadable_objects.sort_unstable();
        self.repairs.extend(scan_log);
        self.cache.borrow_mut().clear();
    }

    /// Rebuild the cross-reference index by scanning every `N G obj` header.
    /// Used when the file is damaged or truncated.
    fn rebuild_xref(&mut self) {
        self.rebuilt_xref = true;
        self.repairs.push("cross-reference index rebuilt by scanning objects".into());
        self.xref.clear();
        self.cache.borrow_mut().clear();
        let (headers, unreadable, scan_log) = crate::repair::scan_object_headers(&self.data);
        for (num, hdr) in headers {
            self.xref.insert(
                num,
                XrefEntry::InFile {
                    offset: hdr.offset,
                    gen: hdr.gen,
                },
            );
        }
        for num in unreadable {
            if !self.unreadable_objects.contains(&num) {
                self.unreadable_objects.push(num);
            }
        }
        self.unreadable_objects.sort_unstable();
        self.repairs.extend(scan_log);
        let data = &self.data;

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
            let live: Vec<(u32, u16)> = self
                .xref
                .iter()
                .filter_map(|(&n, e)| match e {
                    XrefEntry::InFile { gen, .. } => Some((n, *gen)),
                    _ => None,
                })
                .collect();
            for (n, gen) in live {
                if let Ok(obj) = self.get_ref(Ref::new(n, gen)) {
                    if let Some(d) = obj.as_dict() {
                        if d.get("Type").and_then(|t| t.as_name()) == Some("Catalog") {
                            trailer.insert("Root".into(), Object::Ref(Ref::new(n, gen)));
                            break;
                        }
                    }
                }
            }
        }
        if trailer.get("Root").is_none() {
            // Search for an encrypt dictionary to report the real reason.
            let live: Vec<(u32, u16)> = self
                .xref
                .iter()
                .filter_map(|(&n, e)| match e {
                    XrefEntry::InFile { gen, .. } => Some((n, *gen)),
                    _ => None,
                })
                .collect();
            for (n, gen) in live {
                if let Ok(obj) = self.get_ref(Ref::new(n, gen)) {
                    if obj.get("Filter").and_then(|v| v.as_name()).is_some()
                        && obj.get("O").is_some()
                        && obj.get("U").is_some()
                    {
                        trailer.insert("Encrypt".into(), Object::Ref(Ref::new(n, gen)));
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
    ///
    /// Enforces generation matching against the current xref entry and parsed
    /// object header, and guards against self-referential/cyclic resolution.
    pub fn get_ref(&self, r: Ref) -> Result<Object> {
        let Some(entry) = self.xref.get(&r.num).copied() else {
            return Ok(Object::Null);
        };
        match entry {
            XrefEntry::Free { .. } => return Ok(Object::Null),
            XrefEntry::InFile { gen, .. } if gen != r.gen => return Ok(Object::Null),
            XrefEntry::InStream { .. } if r.gen != 0 => return Ok(Object::Null),
            _ => {}
        }
        if let Some(o) = self.cache.borrow().get(&r) {
            return Ok(o.clone());
        }

        if self.resolve_depth.get() >= MAX_RESOLVE_DEPTH {
            return Err(Error::Syntax {
                offset: 0,
                msg: format!("object resolution depth exceeded at {r}"),
            });
        }
        if !self.resolving.borrow_mut().insert(r.num) {
            return Err(Error::Syntax {
                offset: 0,
                msg: format!("cyclic indirect object reference {r}"),
            });
        }
        self.resolve_depth.set(self.resolve_depth.get() + 1);
        struct ResolveGuard<'a> {
            doc: &'a Document,
            num: u32,
        }
        impl Drop for ResolveGuard<'_> {
            fn drop(&mut self) {
                self.doc.resolving.borrow_mut().remove(&self.num);
                self.doc
                    .resolve_depth
                    .set(self.doc.resolve_depth.get().saturating_sub(1));
            }
        }
        let _guard = ResolveGuard {
            doc: self,
            num: r.num,
        };

        let obj = match entry {
            XrefEntry::Free { .. } => Object::Null,
            XrefEntry::InFile { offset, .. } => match self.parse_indirect_at(offset as usize) {
                Ok((o, parsed_ref)) if parsed_ref == r => o,
                Ok((_, parsed_ref)) => match self.scan_for_object(r.num, r.gen) {
                    Some(o) => o,
                    None => {
                        return Err(Error::Syntax {
                            offset: offset as usize,
                            msg: format!(
                                "object header mismatch: expected {r}, got {parsed_ref}"
                            ),
                        });
                    }
                },
                Err(e) => {
                    // A wrong offset is common in damaged files; try a scan.
                    match self.scan_for_object(r.num, r.gen) {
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
            (Some(sec), XrefEntry::InFile { gen, .. }) if Some(r.num) != self.encrypt_num => {
                decrypt_object(&obj, sec, r.num, gen)?
            }
            _ => obj,
        };
        self.cache.borrow_mut().insert(r, obj.clone());
        Ok(obj)
    }

    fn scan_for_object(&self, num: u32, gen: u16) -> Option<Object> {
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
                if let (Ok(Token::Int(n)), Ok(Token::Int(g)), Ok(Token::Keyword(k))) = (
                    lex.next_token(),
                    lex.next_token(),
                    lex.next_token(),
                ) {
                    if n == num as i64 && g == gen as i64 && k == "obj" {
                        if let Ok((o, parsed_ref)) = self.parse_indirect_at(at) {
                            if parsed_ref == Ref::new(num, gen) {
                                return Some(o);
                            }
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
        let Some(start) = stm.first.checked_add(off) else {
            return Ok(Object::Null);
        };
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
        let raw_n = stream.dict.get("N").and_then(|o| o.as_i64()).unwrap_or(0);
        if raw_n < 0 {
            return Err(Error::Syntax {
                offset: 0,
                msg: "object stream has negative /N".into(),
            });
        }
        let raw_first = stream.dict.get("First").and_then(|o| o.as_i64()).unwrap_or(0);
        if raw_first < 0 {
            return Err(Error::Syntax {
                offset: 0,
                msg: "object stream has negative /First".into(),
            });
        }
        let first = usize::try_from(raw_first).map_err(|_| Error::Syntax {
            offset: 0,
            msg: "object stream /First out of range".into(),
        })?;
        // Each header entry holds at least two integers and a separator (~3+ bytes).
        let header_len = if first > 0 {
            first.min(data.len())
        } else {
            data.len()
        };
        let max_pairs = header_len.saturating_add(1) / 3;
        let n = usize::try_from(raw_n).unwrap_or(usize::MAX);
        if n > MAX_OBJSTM_OBJECTS || n > max_pairs {
            return Err(Error::Syntax {
                offset: 0,
                msg: format!("object stream /N ({raw_n}) exceeds header bounds"),
            });
        }
        let mut lex = Lexer::new(&data);
        let mut offsets = Vec::new();
        offsets
            .try_reserve(n)
            .map_err(|_| Error::Filter("object stream offset table allocation failed".into()))?;
        for _ in 0..n {
            let num = match lex.next_token() {
                Ok(Token::Int(v)) if v >= 0 => match u32::try_from(v) {
                    Ok(num) => num,
                    Err(_) => break,
                },
                _ => break,
            };
            let off = match lex.next_token() {
                Ok(Token::Int(v)) if v >= 0 => match usize::try_from(v) {
                    Ok(off) => off,
                    Err(_) => break,
                },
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
        parse_indirect_at_in(&self.data, offset, Some(self))
    }
}

/// Parse `N G obj ... endobj` directly from a byte slice, optionally resolving
/// indirect `/Length` references via `doc`.
pub(crate) fn parse_indirect_at_in(
    data: &[u8],
    offset: usize,
    doc: Option<&Document>,
) -> Result<(Object, Ref)> {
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
            .and_then(|o| match o {
                Object::Ref(r) => doc.and_then(|d| d.get_ref(*r).ok().and_then(|v| v.as_i64())),
                other => other.as_i64(),
            })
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
        dict.insert("Length".into(), Object::Int(raw.len() as i64));
        return Ok((Object::Stream(Stream { dict, raw, inline: false }), r));
    }
    let _ = save;
    Ok((obj, r))
}

/// Result of walking the cross-reference chain, including diagnostic repair notes.
#[derive(Default)]
pub(crate) struct XrefLoadResult {
    pub(crate) xref: HashMap<u32, XrefEntry>,
    pub(crate) trailer: Dict,
    pub(crate) loaded_head: bool,
    pub(crate) needs_repair: bool,
    pub(crate) log: Vec<String>,
}

/// Read the cross-reference chain and merged trailer directly from `data`
/// without decoding object streams or triggering brute-force repair.
///
/// Returns `None` if `startxref` is missing or the head xref section cannot be parsed.
pub(crate) fn read_xref_summary(data: &[u8]) -> Option<(HashMap<u32, XrefEntry>, Dict)> {
    let res = load_xref_with_log(data);
    res.loaded_head.then_some((res.xref, res.trailer))
}

/// Walk the `/Prev` and hybrid `/XRefStm` chains while recording any truncation,
/// missing pointer, loop, or parse failure into `XrefLoadResult::log`.
pub(crate) fn load_xref_with_log(data: &[u8]) -> XrefLoadResult {
    let mut res = XrefLoadResult::default();
    let Some(start) = crate::writer::find_startxref(data) else {
        res.needs_repair = true;
        res.log
            .push("missing or unreadable startxref marker".into());
        return res;
    };
    let mut visited = HashSet::new();
    let mut next = Some(start);
    while let Some(off) = next {
        if !visited.insert(off) {
            res.needs_repair = true;
            res.log
                .push(format!("cyclic /Prev cross-reference offset {off}"));
            break;
        }
        if off as usize >= data.len() {
            res.needs_repair = true;
            if !res.loaded_head {
                res.log.push(format!(
                    "startxref offset {off} is past end of file ({} bytes)",
                    data.len()
                ));
            } else {
                res.log.push(format!(
                    "/Prev offset {off} is past end of file ({} bytes)",
                    data.len()
                ));
            }
            break;
        }
        match read_xref_section_in(data, off) {
            Ok((entries, sec_trailer)) => {
                res.loaded_head = true;
                for (num, e) in entries {
                    // Earlier sections win: the chain is newest-first.
                    res.xref.entry(num).or_insert(e);
                }
                let prev = match sec_trailer.get("Prev") {
                    None => None,
                    Some(o) => match o.as_i64() {
                        Some(p) if p >= 0 => Some(p as u64),
                        _ => {
                            res.needs_repair = true;
                            res.log.push("invalid /Prev entry in trailer".into());
                            None
                        }
                    },
                };
                if let Some(xs_obj) = sec_trailer.get("XRefStm") {
                    match xs_obj.as_i64() {
                        Some(xs) if xs >= 0 && (xs as usize) < data.len() => {
                            match read_xref_section_in(data, xs as u64) {
                                Ok((e2, _)) => {
                                    for (num, e) in e2 {
                                        res.xref.entry(num).or_insert(e);
                                    }
                                }
                                Err(e) => {
                                    res.needs_repair = true;
                                    res.log.push(format!(
                                        "failed to read hybrid /XRefStm at offset {xs}: {e}"
                                    ));
                                }
                            }
                        }
                        _ => {
                            res.needs_repair = true;
                            res.log.push(
                                "invalid or out-of-range hybrid /XRefStm offset in trailer".into(),
                            );
                        }
                    }
                }
                for (k, v) in &sec_trailer {
                    res.trailer.entry(k.clone()).or_insert_with(|| v.clone());
                }
                next = prev;
            }
            Err(e) => {
                res.needs_repair = true;
                if !res.loaded_head {
                    res.log.push(format!(
                        "failed to parse cross-reference section at offset {off}: {e}"
                    ));
                } else {
                    res.log.push(format!(
                        "failed to parse /Prev cross-reference section at offset {off}: {e}"
                    ));
                }
                break;
            }
        }
    }
    res
}

fn collect_direct_refs(obj: &Object, out: &mut Vec<Ref>) {
    let mut stack = vec![obj];
    let mut seen = 0usize;
    while let Some(cur) = stack.pop() {
        seen += 1;
        if seen > 4_096 {
            break;
        }
        match cur {
            Object::Ref(r) => out.push(*r),
            Object::Array(items) => stack.extend(items.iter()),
            Object::Dict(d) => stack.extend(d.values()),
            Object::Stream(s) => stack.extend(s.dict.values()),
            _ => {}
        }
    }
}

fn read_xref_section_in(data: &[u8], offset: u64) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
    let offset = usize::try_from(offset).map_err(|_| Error::Syntax {
        offset: usize::MAX,
        msg: "xref offset out of range".into(),
    })?;
    if offset >= data.len() {
        return Err(Error::Syntax {
            offset,
            msg: "xref offset past end of file".into(),
        });
    }
    let mut lex = Lexer::at(data, offset);
    lex.skip_whitespace();
    if lex.starts_with(b"xref") {
        lex.pos += 4;
        read_xref_table_in(&mut lex)
    } else {
        read_xref_stream_in(data, offset)
    }
}

fn read_xref_table_in(lex: &mut Lexer<'_>) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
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
            let off = match lex.next_token()? {
                Token::Int(v) => v,
                _ => {
                    return Err(Error::Syntax {
                        offset: lex.pos,
                        msg: "bad xref entry offset".into(),
                    })
                }
            };
            let gen = match lex.next_token()? {
                Token::Int(v) => v,
                _ => {
                    return Err(Error::Syntax {
                        offset: lex.pos,
                        msg: "bad xref entry gen".into(),
                    })
                }
            };
            let kind = match lex.next_token()? {
                Token::Keyword(k) => k,
                _ => {
                    return Err(Error::Syntax {
                        offset: lex.pos,
                        msg: "bad xref entry type".into(),
                    })
                }
            };
            let Some(num) = start.checked_add(i).and_then(|v| u32::try_from(v).ok()) else {
                break;
            };
            match kind.as_str() {
                "n" => entries.push((
                    num,
                    XrefEntry::InFile {
                        offset: off.max(0) as u64,
                        gen: gen.clamp(0, 65535) as u16,
                    },
                )),
                "f" => entries.push((
                    num,
                    XrefEntry::Free {
                        next_free: off.max(0) as u32,
                    },
                )),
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

fn read_xref_stream_in(data: &[u8], offset: usize) -> Result<(Vec<(u32, XrefEntry)>, Dict)> {
    let (obj, _) = parse_indirect_at_in(data, offset, None)?;
    let Object::Stream(stream) = obj else {
        return Err(Error::Syntax {
            offset,
            msg: "xref offset does not point at a stream".into(),
        });
    };
    let decoded = decode_stream(&stream)?;
    let Some(w_arr) = stream.dict.get("W").and_then(|o| o.as_array()) else {
        return Err(Error::Syntax {
            offset,
            msg: "xref stream missing /W".into(),
        });
    };
    if w_arr.len() != 3 {
        return Err(Error::Syntax {
            offset,
            msg: "xref stream /W must have 3 entries".into(),
        });
    }
    let mut w = [0usize; 3];
    for (slot, obj) in w.iter_mut().zip(w_arr.iter()) {
        let v = obj.as_i64().ok_or_else(|| Error::Syntax {
            offset,
            msg: "xref stream /W entry must be an integer".into(),
        })?;
        if !(0..=MAX_XREF_FIELD_WIDTH).contains(&v) {
            return Err(Error::Syntax {
                offset,
                msg: format!("unsupported xref stream /W field width {v}"),
            });
        }
        *slot = v as usize;
    }
    let row = w[0]
        .checked_add(w[1])
        .and_then(|s| s.checked_add(w[2]))
        .ok_or_else(|| Error::Syntax {
            offset,
            msg: "xref stream row width overflow".into(),
        })?;
    if row == 0 {
        return Err(Error::Syntax {
            offset,
            msg: "xref stream has zero-width rows".into(),
        });
    }

    let size = stream.dict.get("Size").and_then(|o| o.as_i64()).unwrap_or(0);
    let index: Vec<i64> = stream
        .dict
        .get("Index")
        .and_then(|o| o.as_array())
        .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0)).collect())
        .unwrap_or_else(|| vec![0, size]);

    let mut entries = Vec::new();
    let mut pos = 0usize;
    let read_field = |buf: &[u8], pos: &mut usize, width: usize| -> u64 {
        let mut v: u64 = 0;
        for _ in 0..width {
            v = (v << 8) | buf[*pos] as u64;
            *pos += 1;
        }
        v
    };
    for chunk in index.chunks(2) {
        if chunk.len() < 2 {
            break;
        }
        let Ok(start) = u32::try_from(chunk[0]) else {
            break;
        };
        let Ok(count) = u64::try_from(chunk[1]) else {
            break;
        };
        for i in 0..count {
            let Some(end) = pos.checked_add(row) else {
                break;
            };
            if end > decoded.len() {
                break;
            }
            // A zero-width type field defaults to type 1.
            let kind = if w[0] == 0 {
                1
            } else {
                read_field(&decoded, &mut pos, w[0])
            };
            let f2 = read_field(&decoded, &mut pos, w[1]);
            let f3 = read_field(&decoded, &mut pos, w[2]);
            let Some(num) = u32::try_from(i).ok().and_then(|off| start.checked_add(off)) else {
                break;
            };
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

/// Decrypt every string and stream body inside one object using its `(num, gen)`
/// and separate `/StrF` vs `/StmF` crypt-filter selections.
fn decrypt_object(obj: &Object, sec: &SecurityHandler, num: u32, gen: u16) -> Result<Object> {
    Ok(match obj {
        Object::Str(bytes) => Object::Str(sec.decrypt_string(num, gen, bytes)?),
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| decrypt_object(i, sec, num, gen))
                .collect::<Result<Vec<_>>>()?,
        ),
        Object::Dict(d) => Object::Dict(
            d.iter()
                .map(|(k, v)| Ok((k.clone(), decrypt_object(v, sec, num, gen)?)))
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
                .map(|(k, v)| Ok((k.clone(), decrypt_object(v, sec, num, gen)?)))
                .collect::<Result<Dict>>()?;
            let raw = if is_metadata && !sec.encrypt_metadata {
                s.raw.clone()
            } else {
                sec.decrypt_stream(num, gen, &s.raw)?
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

    #[test]
    fn rejects_overflowing_xref_stream_widths() {
        let mut s_dict = Dict::new();
        s_dict.insert("Type".into(), Object::name("XRef"));
        s_dict.insert("Size".into(), Object::Int(2));
        s_dict.insert(
            "W".into(),
            Object::Array(vec![
                Object::Int(3),
                Object::Int(i64::MAX),
                Object::Int(i64::MAX),
            ]),
        );
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n1 0 obj\n");
        crate::writer::write_object(&Object::Stream(Stream::new(s_dict, vec![1])), &mut pdf);
        pdf.extend_from_slice(b"\nendobj\n");
        assert!(matches!(read_xref_stream_in(&pdf, 9), Err(Error::Syntax { .. })));
    }

    #[test]
    fn rejects_excessive_objstm_count() {
        let mut s_dict = Dict::new();
        s_dict.insert("Type".into(), Object::name("ObjStm"));
        s_dict.insert("N".into(), Object::Int(i64::MAX));
        s_dict.insert("First".into(), Object::Int(4));
        let mut b = crate::build::PdfBuilder::new();
        let stm_ref = b.add(Object::Stream(Stream::new(s_dict, b"1 0 null".to_vec())));
        b.root = Some(stm_ref);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        assert!(matches!(doc.ensure_objstm(stm_ref.num), Err(Error::Syntax { .. })));
    }

    #[test]
    fn guards_against_objstm_resolution_cycle() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let xref_pos = pdf.len();
        // Object 1 claims to live inside object stream 1.
        pdf.extend_from_slice(
            format!(
                "1 0 obj\n<< /Type /XRef /Size 2 /W [1 1 1] /Root 1 0 R /Length 6 >>\nstream\n\x00\x00\x01\x02\x01\x00\nendstream\nendobj\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::from_bytes(pdf).unwrap();
        assert!(matches!(doc.get_ref(Ref::new(1, 0)), Err(Error::Syntax { .. })));
    }

    #[test]
    fn validates_generation_and_decrypts_nonzero_generation() {
        let id0 = b"0123456789abcdef";
        let sec = SecurityHandler::new_aes128("pw", "owner", crate::security::permissions::ALL, id0);
        let plain = b"gen-one-secret";
        let cipher = sec.encrypt_string(2, 1, plain).unwrap();

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let off1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let off2 = pdf.len();
        pdf.extend_from_slice(b"2 1 obj\n");
        crate::writer::write_object(&Object::Str(cipher), &mut pdf);
        pdf.extend_from_slice(b"\nendobj\n");
        let off3 = pdf.len();
        pdf.extend_from_slice(b"3 0 obj\n");
        crate::writer::write_object(&Object::Dict(sec.encrypt_dict()), &mut pdf);
        pdf.extend_from_slice(b"\nendobj\n");
        let xref_pos = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 4\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00001 n \n{off3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R /Encrypt 3 0 R /ID [<30313233343536373839616263646566> <30313233343536373839616263646566>] >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let doc = Document::from_bytes_with_password(pdf, b"pw").unwrap();
        // Stale generation 0 must NOT alias object 2 generation 1.
        assert_eq!(doc.get_ref(Ref::new(2, 0)).unwrap(), Object::Null);
        // Matching generation 1 must decrypt with generation 1's per-object key.
        assert_eq!(
            doc.get_ref(Ref::new(2, 1)).unwrap(),
            Object::Str(plain.to_vec())
        );
    }

    #[test]
    fn self_referential_stream_length_does_not_stack_overflow() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.7\n");
        let off1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let off2 = pdf.len();
        pdf.extend_from_slice(b"2 0 obj\n<< /Length 2 0 R >>\nstream\nabc\nendstream\nendobj\n");
        let xref_pos = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 3\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \ntrailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::from_bytes(pdf).unwrap();
        let obj = doc.get_ref(Ref::new(2, 0)).unwrap();
        let Object::Stream(s) = obj else {
            panic!("expected stream");
        };
        assert_eq!(s.raw, b"abc");
    }
}
