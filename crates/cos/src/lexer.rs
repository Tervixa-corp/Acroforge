//! Byte-level tokenizer for PDF syntax (ISO 32000-1 §7.2).

use crate::error::{Error, Result};
use crate::object::{Name, Object, Ref};

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Int(i64),
    Real(f64),
    Str(Vec<u8>),
    Name(String),
    /// A bare keyword: `obj`, `endobj`, `stream`, `R`, `true`, operators...
    Keyword(String),
    ArrayOpen,
    ArrayClose,
    DictOpen,
    DictClose,
    Eof,
}

impl Token {
    pub fn is_keyword(&self, kw: &str) -> bool {
        matches!(self, Token::Keyword(k) if k == kw)
    }
}

/// Whitespace per ISO 32000-1 table 1, plus the NUL byte.
#[inline]
pub fn is_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

/// Delimiter characters per ISO 32000-1 table 2.
#[inline]
pub fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
pub fn is_regular(b: u8) -> bool {
    !is_whitespace(b) && !is_delimiter(b)
}

/// A cursor over PDF bytes.
pub struct Lexer<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn at(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos: pos.min(data.len()),
        }
    }

    #[inline]
    pub fn peek_byte(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    #[inline]
    pub fn peek_at(&self, off: usize) -> Option<u8> {
        self.data.get(self.pos + off).copied()
    }

    #[inline]
    pub fn bump(&mut self) -> Option<u8> {
        let b = self.data.get(self.pos).copied();
        if b.is_some() {
            self.pos += 1;
        }
        b
    }

    pub fn skip_whitespace(&mut self) {
        while let Some(b) = self.peek_byte() {
            if is_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                // Comment runs to end of line.
                while let Some(c) = self.peek_byte() {
                    self.pos += 1;
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    /// True when the bytes at the cursor equal `needle`.
    pub fn starts_with(&self, needle: &[u8]) -> bool {
        self.data
            .get(self.pos..self.pos + needle.len())
            .map(|s| s == needle)
            .unwrap_or(false)
    }

    /// Exclusive end offset of a keyword/name/number body starting at the cursor.
    fn regular_span(&self) -> usize {
        let mut i = self.pos;
        while i < self.data.len() && is_regular(self.data[i]) {
            i += 1;
        }
        i
    }

    pub fn next_token(&mut self) -> Result<Token> {
        self.skip_whitespace();
        let Some(b) = self.peek_byte() else {
            return Ok(Token::Eof);
        };

        match b {
            b'[' => {
                self.pos += 1;
                Ok(Token::ArrayOpen)
            }
            b']' => {
                self.pos += 1;
                Ok(Token::ArrayClose)
            }
            b'<' => {
                if self.peek_at(1) == Some(b'<') {
                    self.pos += 2;
                    Ok(Token::DictOpen)
                } else {
                    self.pos += 1;
                    self.read_hex_string()
                }
            }
            b'>' => {
                if self.peek_at(1) == Some(b'>') {
                    self.pos += 2;
                    Ok(Token::DictClose)
                } else {
                    Err(self.syntax("unexpected '>'"))
                }
            }
            b'(' => {
                self.pos += 1;
                self.read_literal_string()
            }
            b'/' => {
                self.pos += 1;
                let end = self.regular_span();
                let raw = &self.data[self.pos..end];
                self.pos = end;
                Ok(Token::Name(decode_name(raw)))
            }
            b'{' | b'}' => {
                self.pos += 1;
                Ok(Token::Keyword((b as char).to_string()))
            }
            _ if b == b'+' || b == b'-' || b == b'.' || b.is_ascii_digit() => self.read_number(),
            _ if is_regular(b) => {
                let end = self.regular_span();
                let word = String::from_utf8_lossy(&self.data[self.pos..end]).into_owned();
                self.pos = end;
                Ok(Token::Keyword(word))
            }
            _ => Err(self.syntax("unexpected byte")),
        }
    }

    fn read_number(&mut self) -> Result<Token> {
        let start = self.pos;
        let end = self.regular_span();
        if end == start {
            return Err(self.syntax("empty number"));
        }
        let text = std::str::from_utf8(&self.data[start..end]).unwrap_or("");
        self.pos = end;
        // A number is real if it contains '.', otherwise integer. PDF forbids
        // exponents but some producers emit them.
        if text.contains('.') || text.contains('e') || text.contains('E') {
            text.parse::<f64>()
                .map(Token::Real)
                .map_err(|_| Error::Syntax {
                    offset: start,
                    msg: format!("bad real `{text}`"),
                })
        } else {
            match text.parse::<i64>() {
                Ok(v) => Ok(Token::Int(v)),
                Err(_) => text.parse::<f64>().map(Token::Real).map_err(|_| {
                    Error::Syntax {
                        offset: start,
                        msg: format!("bad number `{text}`"),
                    }
                }),
            }
        }
    }

    /// `( ... )` with balanced parens and backslash escapes.
    fn read_literal_string(&mut self) -> Result<Token> {
        let mut out = Vec::new();
        let mut depth = 1i32;
        loop {
            let Some(b) = self.bump() else {
                return Err(self.syntax("unterminated literal string"));
            };
            match b {
                b'\\' => {
                    let Some(e) = self.bump() else {
                        return Err(self.syntax("unterminated escape"));
                    };
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.peek_byte() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.peek_byte() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + (d - b'0') as u32;
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xff) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(Token::Str(out));
                    }
                    out.push(b')');
                }
                b'\r' => {
                    out.push(b'\n');
                    if self.peek_byte() == Some(b'\n') {
                        self.pos += 1;
                    }
                }
                other => out.push(other),
            }
        }
    }

    fn read_hex_string(&mut self) -> Result<Token> {
        let mut out = Vec::new();
        let mut hi: Option<u8> = None;
        loop {
            let Some(b) = self.bump() else {
                return Err(self.syntax("unterminated hex string"));
            };
            if b == b'>' {
                break;
            }
            let v = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ if is_whitespace(b) => continue,
                _ => return Err(self.syntax("bad hex digit in string")),
            };
            match hi.take() {
                None => hi = Some(v),
                Some(h) => out.push((h << 4) | v),
            }
        }
        if let Some(h) = hi {
            out.push(h << 4);
        }
        Ok(Token::Str(out))
    }

    fn syntax(&self, msg: &str) -> Error {
        Error::Syntax {
            offset: self.pos,
            msg: msg.to_string(),
        }
    }

    /// Parse one object (no `obj`/`endobj` wrapping, no stream body).
    pub fn parse_object(&mut self) -> Result<Object> {
        self.skip_whitespace();
        let tok = self.next_token()?;
        self.object_from_token(tok, 0)
    }

    pub fn object_from_token(&mut self, tok: Token, depth: usize) -> Result<Object> {
        if depth > 256 {
            return Err(self.syntax("object nesting too deep"));
        }
        match tok {
            Token::Int(i) => {
                // Possible indirect reference: `12 0 R`.
                let save = self.pos;
                self.skip_whitespace();
                if let Ok(Token::Int(g)) = self.next_token() {
                    if (0..=65535).contains(&g) {
                        self.skip_whitespace();
                        if let Ok(Token::Keyword(k)) = self.next_token() {
                            if k == "R" {
                                return Ok(Object::Ref(Ref::new(i as u32, g as u16)));
                            }
                        }
                    }
                }
                self.pos = save;
                Ok(Object::Int(i))
            }
            Token::Real(r) => Ok(Object::Real(r)),
            Token::Str(s) => Ok(Object::Str(s)),
            Token::Name(n) => Ok(Object::Name(Name(n))),
            Token::ArrayOpen => {
                let mut items = Vec::new();
                loop {
                    self.skip_whitespace();
                    if self.peek_byte() == Some(b']') {
                        self.pos += 1;
                        break;
                    }
                    if self.peek_byte().is_none() {
                        return Err(self.syntax("unterminated array"));
                    }
                    let t = self.next_token()?;
                    if t == Token::Eof {
                        return Err(self.syntax("unterminated array"));
                    }
                    items.push(self.object_from_token(t, depth + 1)?);
                }
                Ok(Object::Array(items))
            }
            Token::DictOpen => {
                let mut dict = crate::object::Dict::new();
                loop {
                    self.skip_whitespace();
                    if self.peek_at(0) == Some(b'>') && self.peek_at(1) == Some(b'>') {
                        self.pos += 2;
                        break;
                    }
                    if self.peek_byte().is_none() {
                        return Err(self.syntax("unterminated dictionary"));
                    }
                    let key_tok = self.next_token()?;
                    let key = match key_tok {
                        Token::Name(n) => n,
                        Token::DictClose => break,
                        Token::Eof => return Err(self.syntax("unterminated dictionary")),
                        other => {
                            return Err(self.syntax(&format!("dictionary key must be a name, got {other:?}")))
                        }
                    };
                    self.skip_whitespace();
                    let val_tok = self.next_token()?;
                    let value = self.object_from_token(val_tok, depth + 1)?;
                    dict.insert(key, value);
                }
                Ok(Object::Dict(dict))
            }
            Token::Keyword(k) => match k.as_str() {
                "true" => Ok(Object::Bool(true)),
                "false" => Ok(Object::Bool(false)),
                "null" => Ok(Object::Null),
                other => Err(self.syntax(&format!("unexpected keyword `{other}`"))),
            },
            Token::ArrayClose => Err(self.syntax("unexpected ']'")),
            Token::DictClose => Err(self.syntax("unexpected '>>'")),
            Token::Eof => Err(self.syntax("unexpected end of file")),
        }
    }
}

/// Decode `#xx` escapes in a name body.
fn decode_name(raw: &[u8]) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'#' && i + 2 < raw.len() {
            let h = (raw[i + 1] as char).to_digit(16);
            let l = (raw[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    crate::object::name_string_from_bytes(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(src: &str) -> Vec<Token> {
        let mut l = Lexer::new(src.as_bytes());
        let mut out = Vec::new();
        loop {
            let t = l.next_token().unwrap();
            if t == Token::Eof {
                break;
            }
            out.push(t);
        }
        out
    }

    #[test]
    fn numbers_and_names() {
        let t = lex("42 -7 3.5 /Type /A#20B");
        assert_eq!(t[0], Token::Int(42));
        assert_eq!(t[1], Token::Int(-7));
        assert_eq!(t[2], Token::Real(3.5));
        assert_eq!(t[3], Token::Name("Type".into()));
        assert_eq!(t[4], Token::Name("A B".into()));
    }

    #[test]
    fn literal_strings_escapes_and_nesting() {
        let t = lex(r"(a(b)c\n\(x\))");
        assert_eq!(t[0], Token::Str(b"a(b)c\n(x)".to_vec()));
    }

    #[test]
    fn octal_escape() {
        let t = lex(r"(\101\102)");
        assert_eq!(t[0], Token::Str(b"AB".to_vec()));
    }

    #[test]
    fn hex_strings() {
        let t = lex("<48656C6C6F>");
        assert_eq!(t[0], Token::Str(b"Hello".to_vec()));
        // Odd digit count pads with a zero nibble.
        let t = lex("<414>");
        assert_eq!(t[0], Token::Str(vec![0x41, 0x40]));
    }

    #[test]
    fn comments_are_skipped() {
        let t = lex("% a comment\n/x");
        assert_eq!(t[0], Token::Name("x".into()));
    }

    #[test]
    fn indirect_reference() {
        let mut l = Lexer::new(b"12 0 R");
        let o = l.parse_object().unwrap();
        assert_eq!(o, Object::Ref(Ref::new(12, 0)));
    }

    #[test]
    fn nested_dict_and_array() {
        let mut l = Lexer::new(b"<< /A [1 2 3] /B << /C true >> >>");
        let o = l.parse_object().unwrap();
        let d = o.as_dict().unwrap();
        assert_eq!(d["A"].as_array().unwrap().len(), 3);
        assert_eq!(d["B"].get("C").unwrap().as_bool(), Some(true));
    }

    #[test]
    fn unescaped_eol_markers_normalize_to_lf() {
        let mut l = Lexer::new(b"(a\r\nb)(a\rb)(a\nb)(a\\\r\nb)(a\\\rb)(a\\\nb)");
        assert_eq!(l.next_token().unwrap(), Token::Str(b"a\nb".to_vec()));
        assert_eq!(l.next_token().unwrap(), Token::Str(b"a\nb".to_vec()));
        assert_eq!(l.next_token().unwrap(), Token::Str(b"a\nb".to_vec()));
        assert_eq!(l.next_token().unwrap(), Token::Str(b"ab".to_vec()));
        assert_eq!(l.next_token().unwrap(), Token::Str(b"ab".to_vec()));
        assert_eq!(l.next_token().unwrap(), Token::Str(b"ab".to_vec()));
    }

    #[test]
    fn distinct_non_utf8_names_stay_distinct_in_dict() {
        let mut l = Lexer::new(b"<< /F#E9 1 /F#EA 2 >>");
        let o = l.parse_object().unwrap();
        let d = o.as_dict().unwrap();
        assert_eq!(d.len(), 2);
        let k1 = crate::object::name_string_from_bytes(&[b'F', 0xE9]);
        let k2 = crate::object::name_string_from_bytes(&[b'F', 0xEA]);
        assert_eq!(d.get(&k1).and_then(|v| v.as_i64()), Some(1));
        assert_eq!(d.get(&k2).and_then(|v| v.as_i64()), Some(2));
    }
}
