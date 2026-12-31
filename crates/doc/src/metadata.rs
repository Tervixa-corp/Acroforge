//! The document information dictionary, and the properties panel.
//!
//! PDF keeps human metadata in two places: the classic `/Info` dictionary and
//! the XMP packet in the catalog's `/Metadata` stream. Acrobat keeps them in
//! sync; AcroForge writes `/Info` authoritatively and leaves XMP alone rather
//! than emitting a packet that disagrees with it.

use std::time::{SystemTime, UNIX_EPOCH};

use acroforge_cos::{
    decode_text_string, encode_text_string, Dict, Document, IncrementalWriter, Object, PdfDate, Ref,
    Result,
};

/// The classic document information dictionary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    /// The application that created the original document.
    pub creator: String,
    /// The application that produced the PDF.
    pub producer: String,
    /// `D:YYYYMMDDHHmmSSOHH'mm'`, verbatim as stored.
    pub creation_date: String,
    pub mod_date: String,
    /// `True`, `False` or `Unknown`.
    pub trapped: String,
}

impl Metadata {
    /// A metadata block that describes AcroForge itself.
    pub fn for_new_document() -> Metadata {
        Metadata {
            producer: format!("AcroForge {}", env!("CARGO_PKG_VERSION")),
            creator: "AcroForge".to_string(),
            creation_date: now_pdf_date(),
            mod_date: now_pdf_date(),
            ..Metadata::default()
        }
    }

    /// Only the fields that actually carry a value.
    pub fn filled(&self) -> bool {
        !(self.title.is_empty()
            && self.author.is_empty()
            && self.subject.is_empty()
            && self.keywords.is_empty())
    }

    /// A readable creation date, when the file has one.
    pub fn creation_iso(&self) -> Option<String> {
        PdfDate::parse(&self.creation_date).map(|d| d.to_iso())
    }

    pub fn mod_iso(&self) -> Option<String> {
        PdfDate::parse(&self.mod_date).map(|d| d.to_iso())
    }

    fn to_dict(&self) -> Dict {
        let mut d = Dict::new();
        let mut put = |key: &str, value: &str| {
            if !value.is_empty() {
                d.insert(key.to_string(), Object::Str(encode_text_string(value)));
            }
        };
        put("Title", &self.title);
        put("Author", &self.author);
        put("Subject", &self.subject);
        put("Keywords", &self.keywords);
        put("Creator", &self.creator);
        put("Producer", &self.producer);
        put("CreationDate", &self.creation_date);
        put("ModDate", &self.mod_date);
        if !self.trapped.is_empty() {
            d.insert("Trapped".to_string(), Object::name(&self.trapped));
        }
        d
    }

    fn from_dict(d: &Dict) -> Metadata {
        let text = |key: &str| {
            d.get(key)
                .and_then(|o| o.as_str_bytes())
                .map(decode_text_string)
                .unwrap_or_default()
        };
        Metadata {
            title: text("Title"),
            author: text("Author"),
            subject: text("Subject"),
            keywords: text("Keywords"),
            creator: text("Creator"),
            producer: text("Producer"),
            creation_date: text("CreationDate"),
            mod_date: text("ModDate"),
            trapped: d
                .get("Trapped")
                .and_then(|o| o.as_name())
                .map(str::to_string)
                .unwrap_or_default(),
        }
    }
}

/// Read the information dictionary.
pub fn read(doc: &Document) -> Metadata {
    let info = doc
        .trailer()
        .get("Info")
        .map(|o| doc.resolve(o))
        .unwrap_or(Object::Null);
    match info.as_dict() {
        Some(d) => Metadata::from_dict(d),
        None => Metadata::default(),
    }
}

/// Write the information dictionary as an incremental revision.
///
/// Only the `/Info` object is rewritten, so a 300 MB scan gains a few hundred
/// bytes and its signatures stay valid.
pub fn write(doc: &Document, meta: &Metadata) -> Result<Vec<u8>> {
    // The writer copies the trailer it is handed, so point it at `/Info`
    // before writing rather than patching the file afterwards.
    let mut trailer = doc.trailer().clone();
    let info_ref = match trailer.get("Info") {
        Some(Object::Ref(r)) => *r,
        _ => Ref::new(next_object_number(doc), 0),
    };
    trailer.insert("Info".into(), Object::Ref(info_ref));

    let next = next_object_number(doc).max(info_ref.num + 1);
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), &trailer, next);
    if let Some(sec) = doc.security() {
        writer.set_security(sec.clone());
    }
    writer.put(info_ref.num, Object::Dict(meta.to_dict()));
    writer.finish()
}

pub(crate) fn incremental_writer(doc: &Document) -> IncrementalWriter<'_> {
    let mut w = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_object_number(doc));
    if let Some(sec) = doc.security() {
        w.set_security(sec.clone());
    }
    w
}

/// The first object number that is definitely unused.
///
/// Live objects are not numbered contiguously — a linearised or incrementally
/// updated file has gaps — so counting them is not enough; take the maximum.
pub fn next_object_number(doc: &Document) -> u32 {
    doc.xref_entries()
        .map(|(num, _)| *num)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1)
}

/// A snapshot of everything the properties panel shows.
#[derive(Clone, Debug)]
pub struct DocumentInfo {
    /// The version from the file header, e.g. `"1.7"`.
    pub version: String,
    pub pages: usize,
    /// Size of the first page in points, after rotation.
    pub first_page: Option<(f64, f64)>,
    /// `None` when the file is not encrypted.
    pub encryption: Option<String>,
    /// Size of the current file image in bytes.
    pub size: usize,
    pub linearized: bool,
    pub metadata: Metadata,
}

/// Read the header version, `%PDF-x.y`.
pub fn version(doc: &Document) -> String {
    let raw = doc.raw_bytes();
    let head = &raw[..raw.len().min(32)];
    let text = String::from_utf8_lossy(head);
    match text.find("%PDF-") {
        Some(i) => {
            let v: String = text[i + 5..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if v.is_empty() {
                "unknown".to_string()
            } else {
                v
            }
        }
        None => "unknown".to_string(),
    }
}

/// Collect the properties panel's facts.
pub fn info(doc: &Document) -> DocumentInfo {
    let page_list = acroforge_render::pages(doc).unwrap_or_default();
    let first_page = page_list
        .first()
        .map(|p| (p.display_width(), p.display_height()));
    let linearized = doc
        .raw_bytes()
        .get(..2048)
        .map(|b| b.windows(11).any(|w| w == b"/Linearized"))
        .unwrap_or(false);
    DocumentInfo {
        version: version(doc),
        pages: page_list.len(),
        first_page,
        encryption: doc.security().map(|s| s.summary()),
        size: doc.raw_bytes().len(),
        linearized,
        metadata: read(doc),
    }
}

/// Current UTC time as a PDF date string.
pub fn now_pdf_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;

    #[test]
    fn writes_and_reads_back() {
        let session = Session::from_bytes(crate::blank_document(), None).unwrap();
        let doc = session.document();
        let mut meta = Metadata::default();
        meta.title = "വാർഷിക റിപ്പോർട്ട്".to_string();
        meta.author = "Tervixa Forge".to_string();
        meta.keywords = "pdf, native, rust".to_string();
        meta.mod_date = now_pdf_date();

        let bytes = write(doc, &meta).unwrap();
        let reopened = Document::from_bytes(bytes).unwrap();
        let back = read(&reopened);
        assert_eq!(back.title, meta.title);
        assert_eq!(back.author, meta.author);
        assert_eq!(back.keywords, meta.keywords);
    }

    #[test]
    fn trapped_round_trips_as_pdf_name() {
        let session = Session::from_bytes(crate::blank_document(), None).unwrap();
        let doc = session.document();
        let mut meta = Metadata::default();
        meta.trapped = "True".to_string();

        let bytes = write(doc, &meta).unwrap();
        let reopened = Document::from_bytes(bytes).unwrap();
        let info = reopened
            .trailer()
            .get("Info")
            .map(|o| reopened.resolve(o))
            .unwrap();
        assert_eq!(
            info.as_dict().and_then(|d| d.get("Trapped")).and_then(|o| o.as_name()),
            Some("True")
        );
        let back = read(&reopened);
        assert_eq!(back.trapped, "True");

        // Re-saving metadata preserves /Trapped /True instead of dropping it.
        let mut meta2 = back;
        meta2.title = "Updated".to_string();
        let bytes2 = write(&reopened, &meta2).unwrap();
        let reopened2 = Document::from_bytes(bytes2).unwrap();
        assert_eq!(read(&reopened2).trapped, "True");
    }

    #[test]
    fn info_reports_the_basics() {
        let session = Session::from_bytes(crate::blank_document(), None).unwrap();
        let i = info(session.document());
        assert_eq!(i.pages, 1);
        assert!(i.version.starts_with('1') || i.version.starts_with('2'));
        assert!(i.encryption.is_none());
        assert!(i.size > 200);
        assert!(i.first_page.is_some());
    }

    #[test]
    fn dates_are_plausible() {
        let s = now_pdf_date();
        assert_eq!(s.len(), 17, "{s}");
        let parsed = PdfDate::parse(&s).unwrap();
        assert!(parsed.year >= 2024 && parsed.year <= 2100);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    }
}
