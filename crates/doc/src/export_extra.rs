//! Extended export formats: TIFF, Markdown, RTF, XML, CSV, and valid OOXML `.docx`.

use std::io::Write;
use std::path::{Path, PathBuf};

use acroforge_cos::{Error, Result};
use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::metadata;
use crate::search::items_to_text;
use crate::session::Session;

/// Export a single rendered page as a real TIFF file.
pub fn export_tiff(
    session: &Session,
    page_index: usize,
    scale: f64,
    path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let pixmap = session.render(page_index, scale.clamp(0.1, 16.0), 8192)?;
    let w = pixmap.width();
    let h = pixmap.height();
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in pixmap.pixels() {
        let d = px.demultiply();
        rgba.extend_from_slice(&[d.red(), d.green(), d.blue(), d.alpha()]);
    }
    let img = image::RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| Error::Filter("invalid pixmap buffer".into()))?;
    img.save_with_format(&path, image::ImageFormat::Tiff)
        .map_err(|e| Error::Filter(format!("TIFF encode failed: {e}")))?;
    Ok(path)
}

/// Export the whole document as readable Markdown.
pub fn document_markdown(session: &Session, title: &str) -> Result<String> {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", title.trim()));
    for idx in 0..session.page_count() {
        let items = session.page_text(idx)?;
        if idx > 0 {
            out.push_str("\n---\n\n");
        }
        out.push_str(&format!("<!-- Page {} -->\n\n", idx + 1));
        let text = items_to_text(&items);
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                out.push_str(trimmed);
                out.push_str("\n\n");
            }
        }
    }
    Ok(out)
}

/// Export document text as a valid Rich Text Format (`.rtf`) document.
pub fn document_rtf(session: &Session, title: &str) -> Result<String> {
    let mut out = String::from("{\\rtf1\\ansi\\deff0\n{\\fonttbl{\\f0\\fswiss Helvetica;}}\n");
    out.push_str("{\\info{\\title ");
    out.push_str(&rtf_escape(title));
    out.push_str("}{\\author AcroForge - Tervixa Forge}}\n");
    out.push_str("\\f0\\fs28\\b ");
    out.push_str(&rtf_escape(title));
    out.push_str("\\b0\\fs22\\par\\par\n");
    for idx in 0..session.page_count() {
        if idx > 0 {
            out.push_str("\\page\n");
        }
        let text = items_to_text(&session.page_text(idx)?);
        for line in text.lines() {
            out.push_str(&rtf_escape(line));
            out.push_str("\\par\n");
        }
    }
    out.push('}');
    Ok(out)
}

fn rtf_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for &unit in c.encode_utf16(&mut units).iter() {
                    out.push_str(&format!("\\u{}?", unit as i16));
                }
            }
        }
    }
    out
}

/// Export document structure and extracted text as XML.
pub fn document_xml(session: &Session, title: &str) -> Result<String> {
    let meta = metadata::read(session.document());
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<document title=\"{}\" author=\"{}\" pages=\"{}\" generator=\"AcroForge - Tervixa Forge\">\n",
        xml_escape(title),
        xml_escape(&meta.author),
        session.page_count()
    ));
    for idx in 0..session.page_count() {
        let (w, h) = session.page_size(idx).unwrap_or((0.0, 0.0));
        out.push_str(&format!(
            "  <page number=\"{}\" width=\"{w:.2}\" height=\"{h:.2}\">\n",
            idx + 1
        ));
        let text = items_to_text(&session.page_text(idx)?);
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                out.push_str(&format!("    <line>{}</line>\n", xml_escape(trimmed)));
            }
        }
        out.push_str("  </page>\n");
    }
    out.push_str("</document>\n");
    Ok(out)
}

/// Export extracted text lines into CSV format (`page,line,text`).
pub fn document_csv(session: &Session) -> Result<String> {
    let mut out = String::from("page,line,text\n");
    for idx in 0..session.page_count() {
        let text = items_to_text(&session.page_text(idx)?);
        for (li, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let escaped = trimmed.replace('"', "\"\"");
            out.push_str(&format!("{},{},\"{}\"\n", idx + 1, li + 1, escaped));
        }
    }
    Ok(out)
}

/// Export extracted document content as a genuine OOXML `.docx` ZIP file.
pub fn document_docx(session: &Session, title: &str, path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();

    let mut body = String::new();
    body.push_str(&format!(
        "<w:p><w:pPr><w:pStyle w:val=\"Title\"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val=\"36\"/></w:rPr><w:t>{}</w:t></w:r></w:p>",
        xml_escape(title)
    ));
    for idx in 0..session.page_count() {
        if idx > 0 {
            body.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }
        let text = items_to_text(&session.page_text(idx)?);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                body.push_str("<w:p/>");
            } else {
                body.push_str(&format!(
                    "<w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    xml_escape(trimmed)
                ));
            }
        }
    }

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

    let rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>{body}<w:sectPr/></w:body>
</w:document>"#
    );

    let zip_bytes = build_zip(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
    ])?;
    std::fs::write(&path, zip_bytes)?;
    Ok(path)
}

/// Export a single page as an SVG document wrapping the crisp rendered PNG.
pub fn export_page_svg(
    session: &Session,
    page_index: usize,
    scale: f64,
    path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let pix = session.render(page_index, scale.clamp(0.2, 8.0), 8192)?;
    let png = pix
        .encode_png()
        .map_err(|e| Error::Filter(format!("PNG encode failed: {e}")))?;
    let b64 = base64_encode(&png);
    let (w, h) = (pix.width(), pix.height());
    let svg = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
         <image width=\"{w}\" height=\"{h}\" href=\"data:image/png;base64,{b64}\"/>\n\
         </svg>\n"
    );
    std::fs::write(&path, svg)?;
    Ok(path)
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if is_valid_xml_char(c) => out.push(c),
            _ => out.push('\u{FFFD}'),
        }
    }
    out
}

fn is_valid_xml_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg() & 0xEDB8_8320;
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn build_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let checksum = crc32(data);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(data)
            .map_err(|e| Error::Filter(format!("deflate failed: {e}")))?;
        let comp = encoder
            .finish()
            .map_err(|e| Error::Filter(format!("deflate finish failed: {e}")))?;
        let local_offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&8u16.to_le_bytes()); // deflate
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&comp);

        // Central directory entry
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&8u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 3) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0F) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3F] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_docx_rtf_md_xml_csv_and_tiff() {
        let s = Session::blank().unwrap();
        assert!(document_markdown(&s, "Demo").unwrap().contains("AcroForge"));
        assert!(document_rtf(&s, "Demo").unwrap().starts_with("{\\rtf1"));
        assert!(document_xml(&s, "Demo").unwrap().contains("<document"));
        assert!(document_csv(&s).unwrap().contains("AcroForge"));

        let dir = std::env::temp_dir().join("acroforge-export-extra-test");
        std::fs::create_dir_all(&dir).unwrap();
        let docx = dir.join("out.docx");
        document_docx(&s, "Demo", &docx).unwrap();
        let docx_bytes = std::fs::read(&docx).unwrap();
        assert_eq!(&docx_bytes[..4], &[0x50, 0x4B, 0x03, 0x04]);

        let tiff = dir.join("out.tiff");
        export_tiff(&s, 0, 0.5, &tiff).unwrap();
        assert!(std::fs::read(&tiff).unwrap().len() > 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rtf_and_xml_escape_handle_edge_chars() {
        // U+1F600 encodes as surrogate pair 0xD83D 0xDE00 (signed i16: -10179, -8704).
        let emoji = rtf_escape("\u{1F600}");
        assert_eq!(emoji, "\\u-10179?\\u-8704?");
        // BMP >= 0x8000 must be negative.
        assert_eq!(rtf_escape("\u{20AC}"), "\\u8364?");
        assert_eq!(rtf_escape("\u{FFFD}"), "\\u-3?");

        assert_eq!(xml_escape("A & B"), "A &amp; B");
        assert_eq!(xml_escape("A\x01B\u{FFFF}C"), "A\u{FFFD}B\u{FFFD}C");
        assert_eq!(xml_escape("line1\nline2\t!"), "line1\nline2\t!");
    }
}
