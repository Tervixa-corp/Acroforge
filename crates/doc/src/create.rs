//! Creating PDFs from scratch, from images, and from plain text / Markdown,
//! plus embedding raster images onto existing pages.

use std::io::Write;
use std::path::Path;

use acroforge_cos::{Dict, Document, Error, Object, PdfBuilder, Result, Stream};
use acroforge_ops::{collect_pages, display_to_user};
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::annotate::encode_winansi_pdf_literal;

/// Standard paper sizes (portrait dimensions in PDF points, 1/72 inch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageSize {
    A4,
    Letter,
    Legal,
    A3,
    Tabloid,
    Custom(f64, f64),
}

impl PageSize {
    pub fn dimensions(self, landscape: bool) -> (f64, f64) {
        let (w, h) = match self {
            PageSize::A4 => (595.28, 841.89),
            PageSize::Letter => (612.0, 792.0),
            PageSize::Legal => (612.0, 1008.0),
            PageSize::A3 => (841.89, 1190.55),
            PageSize::Tabloid => (792.0, 1224.0),
            PageSize::Custom(w, h) => (w.max(72.0), h.max(72.0)),
        };
        if landscape {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "letter" => PageSize::Letter,
            "legal" => PageSize::Legal,
            "a3" => PageSize::A3,
            "tabloid" => PageSize::Tabloid,
            _ => PageSize::A4,
        }
    }
}

/// Build a blank (or titled) multi-page PDF document.
///
/// For strict Unicode checking on the title, prefer [`try_blank_pdf`].
pub fn blank_pdf(size: PageSize, landscape: bool, page_count: usize, title: &str) -> Vec<u8> {
    build_blank_pdf(size, landscape, page_count, title, false).unwrap_or_default()
}

/// Build a blank (or titled) multi-page PDF document, returning an error if the
/// title contains characters that cannot be represented in Helvetica WinAnsiEncoding.
pub fn try_blank_pdf(
    size: PageSize,
    landscape: bool,
    page_count: usize,
    title: &str,
) -> Result<Vec<u8>> {
    build_blank_pdf(size, landscape, page_count, title, true)
}

fn build_blank_pdf(
    size: PageSize,
    landscape: bool,
    page_count: usize,
    title: &str,
    strict_unicode: bool,
) -> Result<Vec<u8>> {
    let (w, h) = size.dimensions(landscape);
    let count = page_count.max(1);
    let escaped_title = if !title.trim().is_empty() {
        Some(encode_winansi_pdf_literal(title, strict_unicode)?)
    } else {
        None
    };
    let mut b = PdfBuilder::new();

    let font = b.add(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut resources = Dict::new();
    let mut fonts = Dict::new();
    fonts.insert("F1".into(), Object::Ref(font));
    resources.insert("Font".into(), Object::Dict(fonts));

    let pages_ref = b.add(Object::Null);
    let mut kids = Vec::with_capacity(count);
    for i in 0..count {
        let stream_data = if i == 0 {
            if let Some(ref lit) = escaped_title {
                let mut data = format!("BT\n/F1 26 Tf\n72 {:.2} Td\n(", h - 96.0).into_bytes();
                data.extend_from_slice(lit);
                data.extend_from_slice(
                    format!(
                        ") Tj\n/F1 11 Tf\n0 -28 Td\n(Created with AcroForge  -  Tervixa Forge) Tj\nET\n0.09 0.34 0.96 RG\n1.5 w\n72 {:.2} m {:.2} {:.2} l S\n",
                        h - 114.0,
                        w - 72.0,
                        h - 114.0,
                    )
                    .as_bytes(),
                );
                data
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let content = b.add_stream(Dict::new(), stream_data);
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Real(w),
                    Object::Real(h),
                ]),
            ),
            ("Resources", Object::Dict(resources.clone())),
            ("Contents", Object::Ref(content)),
        ]));
        kids.push(Object::Ref(page));
    }

    b.set(
        pages_ref,
        Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(count as i64)),
        ]),
    );
    if !title.trim().is_empty() {
        let info_ref = b.add(Object::dict([(
            "Title",
            Object::Str(acroforge_cos::encode_text_string(title)),
        )]));
        b.info = Some(info_ref);
    }
    let root = b.add(Object::dict([
        ("Type", Object::name("Catalog")),
        ("Pages", Object::Ref(pages_ref)),
    ]));
    b.root = Some(root);
    b.finish()
}

/// Encode raw image bytes (PNG/JPEG/BMP/TIFF/GIF) into a PDF Image XObject dictionary + data,
/// plus an optional DeviceGray `/SMask` stream when the image contains non-opaque alpha.
fn image_to_xobject(bytes: &[u8]) -> Result<(Dict, Vec<u8>, u32, u32, Option<(Dict, Vec<u8>)>)> {
    // JPEG fast path: embed natively with DCTDecode.
    let is_jpeg = bytes.len() > 3 && bytes[0] == 0xFF && bytes[1] == 0xD8;
    let decoded = image::load_from_memory(bytes)
        .map_err(|e| Error::Filter(format!("failed to decode image: {e}")))?;
    let w = decoded.width();
    let h = decoded.height();
    if w == 0 || h == 0 {
        return Err(Error::Filter("image has zero dimension".into()));
    }

    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("XObject"));
    dict.insert("Subtype".into(), Object::name("Image"));
    dict.insert("Width".into(), Object::Int(w as i64));
    dict.insert("Height".into(), Object::Int(h as i64));
    dict.insert("BitsPerComponent".into(), Object::Int(8));

    if is_jpeg && matches!(decoded.color(), image::ColorType::Rgb8) {
        dict.insert("ColorSpace".into(), Object::name("DeviceRGB"));
        dict.insert("Filter".into(), Object::name("DCTDecode"));
        return Ok((dict, bytes.to_vec(), w, h, None));
    }

    let smask = if decoded.color().has_alpha() {
        let rgba = decoded.to_rgba8();
        let pixel_count = (w as usize) * (h as usize);
        let mut rgb_raw = Vec::with_capacity(pixel_count * 3);
        let mut alpha_raw = Vec::with_capacity(pixel_count);
        let mut has_transparency = false;
        for px in rgba.chunks_exact(4) {
            rgb_raw.extend_from_slice(&px[..3]);
            alpha_raw.push(px[3]);
            if px[3] < 255 {
                has_transparency = true;
            }
        }
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&rgb_raw)
            .map_err(|e| Error::Filter(format!("zlib compress image failed: {e}")))?;
        let compressed = enc
            .finish()
            .map_err(|e| Error::Filter(format!("zlib finish failed: {e}")))?;
        dict.insert("ColorSpace".into(), Object::name("DeviceRGB"));
        dict.insert("Filter".into(), Object::name("FlateDecode"));

        if has_transparency {
            let mut sm_enc = ZlibEncoder::new(Vec::new(), Compression::default());
            sm_enc
                .write_all(&alpha_raw)
                .map_err(|e| Error::Filter(format!("zlib compress alpha mask failed: {e}")))?;
            let sm_comp = sm_enc
                .finish()
                .map_err(|e| Error::Filter(format!("zlib finish alpha mask failed: {e}")))?;
            let mut sm_dict = Dict::new();
            sm_dict.insert("Type".into(), Object::name("XObject"));
            sm_dict.insert("Subtype".into(), Object::name("Image"));
            sm_dict.insert("Width".into(), Object::Int(w as i64));
            sm_dict.insert("Height".into(), Object::Int(h as i64));
            sm_dict.insert("ColorSpace".into(), Object::name("DeviceGray"));
            sm_dict.insert("BitsPerComponent".into(), Object::Int(8));
            sm_dict.insert("Filter".into(), Object::name("FlateDecode"));
            return Ok((dict, compressed, w, h, Some((sm_dict, sm_comp))));
        }
        return Ok((dict, compressed, w, h, None));
    } else {
        None
    };

    let rgb = decoded.to_rgb8();
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(rgb.as_raw())
        .map_err(|e| Error::Filter(format!("zlib compress image failed: {e}")))?;
    let compressed = enc
        .finish()
        .map_err(|e| Error::Filter(format!("zlib finish failed: {e}")))?;
    dict.insert("ColorSpace".into(), Object::name("DeviceRGB"));
    dict.insert("Filter".into(), Object::name("FlateDecode"));
    Ok((dict, compressed, w, h, smask))
}

/// Build a PDF document from one or more image files, preserving aspect ratios.
pub fn create_from_images(paths: &[impl AsRef<Path>]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(Error::Unsupported("no images provided".into()));
    }
    let mut items = Vec::with_capacity(paths.len());
    for p in paths {
        let bytes = std::fs::read(p.as_ref())?;
        items.push(bytes);
    }
    create_from_image_bytes(&items)
}

/// Build a PDF from raw encoded image byte buffers.
pub fn create_from_image_bytes(images: &[Vec<u8>]) -> Result<Vec<u8>> {
    if images.is_empty() {
        return Err(Error::Unsupported("no images provided".into()));
    }
    let mut b = PdfBuilder::new();
    let pages_ref = b.add(Object::Null);
    let mut kids = Vec::with_capacity(images.len());

    for (idx, bytes) in images.iter().enumerate() {
        let (mut dict, raw, w, h, smask) = image_to_xobject(bytes)?;
        if let Some((sm_dict, sm_raw)) = smask {
            let sm_ref = b.add_stream(sm_dict, sm_raw);
            dict.insert("SMask".into(), Object::Ref(sm_ref));
        }
        let img_ref = b.add_stream(dict, raw);
        let page_w = w as f64 * 0.75;
        let page_h = h as f64 * 0.75;
        // Fit large images within Letter bounds using a single scale factor to preserve aspect ratio;
        // pad small images to a 16 pt minimum page size instead of stretching them.
        let scale = (612.0 / page_w).min(792.0 / page_h).min(1.0);
        let draw_w = page_w * scale;
        let draw_h = page_h * scale;
        let box_w = draw_w.max(16.0);
        let box_h = draw_h.max(16.0);
        let ox = (box_w - draw_w) * 0.5;
        let oy = (box_h - draw_h) * 0.5;
        let name = format!("Im{idx}");
        let content = b.add_stream(
            Dict::new(),
            format!("q {draw_w:.4} 0 0 {draw_h:.4} {ox:.4} {oy:.4} cm /{name} Do Q\n").into_bytes(),
        );
        let mut xobj = Dict::new();
        xobj.insert(name, Object::Ref(img_ref));
        let mut res = Dict::new();
        res.insert("XObject".into(), Object::Dict(xobj));

        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Real(box_w),
                    Object::Real(box_h),
                ]),
            ),
            ("Resources", Object::Dict(res)),
            ("Contents", Object::Ref(content)),
        ]));
        kids.push(Object::Ref(page));
    }

    b.set(
        pages_ref,
        Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(images.len() as i64)),
        ]),
    );
    let root = b.add(Object::dict([
        ("Type", Object::name("Catalog")),
        ("Pages", Object::Ref(pages_ref)),
    ]));
    b.root = Some(root);
    b.finish()
}

/// Build a paginated multi-page PDF from plain text or Markdown.
pub fn create_from_text(text: &str, title: &str, size: PageSize, font_size: f64) -> Result<Vec<u8>> {
    let (pw, ph) = size.dimensions(false);
    let margin = 56.0;
    let fs = font_size.clamp(7.0, 24.0);
    let leading = fs * 1.42;
    let usable_w = pw - margin * 2.0;
    let max_chars = ((usable_w / (fs * 0.50)) as usize).max(20);
    let lines_per_page = (((ph - margin * 2.0) / leading) as usize).max(5);

    // Simple word-wrap keeping explicit headings/paragraphs.
    let mut wrapped: Vec<(String, bool)> = Vec::new();
    if !title.trim().is_empty() {
        wrapped.push((title.trim().to_string(), true));
        wrapped.push((String::new(), false));
    }
    for raw_line in text.trim_start_matches('\u{FEFF}').lines() {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            wrapped.push((String::new(), false));
            continue;
        }
        let is_heading = trimmed.starts_with('#');
        let clean = if is_heading {
            trimmed.trim_start_matches('#').trim()
        } else {
            trimmed
        };
        let mut cur = String::new();
        for word in clean.split_whitespace() {
            if cur.is_empty() {
                cur.push_str(word);
            } else if cur.len() + 1 + word.len() <= max_chars {
                cur.push(' ');
                cur.push_str(word);
            } else {
                wrapped.push((std::mem::take(&mut cur), is_heading));
                cur.push_str(word);
            }
        }
        if !cur.is_empty() {
            wrapped.push((cur, is_heading));
        }
    }
    if wrapped.is_empty() {
        wrapped.push((" ".to_string(), false));
    }

    let mut b = PdfBuilder::new();
    let f_reg = b.add(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let f_bold = b.add(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica-Bold")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut fonts = Dict::new();
    fonts.insert("F1".into(), Object::Ref(f_reg));
    fonts.insert("F2".into(), Object::Ref(f_bold));
    let mut res = Dict::new();
    res.insert("Font".into(), Object::Dict(fonts));

    let pages_ref = b.add(Object::Null);
    let mut kids = Vec::new();
    for chunk in wrapped.chunks(lines_per_page) {
        let mut s = b"BT\n".to_vec();
        let mut y = ph - margin - fs;
        for (line, bold) in chunk {
            if !line.is_empty() {
                let (font_name, sz) = if *bold { ("F2", fs + 2.5) } else { ("F1", fs) };
                let encoded = encode_winansi_pdf_literal(line, true)?;
                s.extend_from_slice(
                    format!("/{font_name} {sz:.1} Tf\n1 0 0 1 {margin:.2} {y:.2} Tm\n(").as_bytes(),
                );
                s.extend_from_slice(&encoded);
                s.extend_from_slice(b") Tj\n");
            }
            y -= leading;
        }
        s.extend_from_slice(b"ET\n");
        let content = b.add_stream(Dict::new(), s);
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Real(pw),
                    Object::Real(ph),
                ]),
            ),
            ("Resources", Object::Dict(res.clone())),
            ("Contents", Object::Ref(content)),
        ]));
        kids.push(Object::Ref(page));
    }

    let count = kids.len() as i64;
    b.set(
        pages_ref,
        Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(count)),
        ]),
    );
    let root = b.add(Object::dict([
        ("Type", Object::name("Catalog")),
        ("Pages", Object::Ref(pages_ref)),
    ]));
    b.root = Some(root);
    b.finish()
}

/// Overlay a PNG/JPEG/BMP/TIFF image onto an existing page at display-space `[x0, y0, x1, y1]`.
pub fn overlay_image(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    img_bytes: &[u8],
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported(format!("page {page_index} does not exist")))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page object is not indirect".into()))?;
    let (dict, raw, _iw, _ih, smask) = image_to_xobject(img_bytes)?;

    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let x = ux0.min(ux1);
    let y = uy0.min(uy1);
    let w = (ux1 - ux0).abs().max(8.0);
    let h = (uy1 - uy0).abs().max(8.0);

    let mut writer = crate::metadata::incremental_writer(doc);
    let mut img_dict = dict;
    if let Some((mut sm_dict, sm_raw)) = smask {
        sm_dict.insert("Length".into(), Object::Int(sm_raw.len() as i64));
        let sm_ref = writer.allocate(Object::Stream(Stream::new(sm_dict, sm_raw)));
        img_dict.insert("SMask".into(), Object::Ref(sm_ref));
    }
    img_dict.insert("Length".into(), Object::Int(raw.len() as i64));
    let img_ref = writer.allocate(Object::Stream(Stream::new(img_dict, raw)));
    let name = format!("AFIm{}", img_ref.num);
    let overlay_stream = format!("q {w:.2} 0 0 {h:.2} {x:.2} {y:.2} cm /{name} Do Q\n").into_bytes();
    let overlay_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), overlay_stream)));
    let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
    let restore_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));

    let mut parts = vec![Object::Ref(save_ref)];
    match node.dict.get("Contents") {
        Some(Object::Array(arr)) => parts.extend(arr.iter().cloned()),
        Some(Object::Ref(r)) => parts.push(Object::Ref(*r)),
        _ => {}
    }
    parts.push(Object::Ref(restore_ref));
    parts.push(Object::Ref(overlay_ref));

    let mut resources = node
        .effective("Resources")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    let mut xobj = resources
        .get("XObject")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    xobj.insert(name, Object::Ref(img_ref));
    resources.insert("XObject".into(), Object::Dict(xobj));
    let res_ref = writer.allocate(Object::Dict(resources));

    let mut page_dict = node.dict.clone();
    page_dict.insert("Contents".into(), Object::Array(parts));
    page_dict.insert("Resources".into(), Object::Ref(res_ref));
    writer.put(page_ref.num, Object::Dict(page_dict));
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::Ref;

    #[test]
    fn create_from_text_preserves_winansi_and_rejects_unencodable_unicode() {
        let bytes = create_from_text("café — résumé", "Audit", PageSize::A4, 11.0).unwrap();
        let s = crate::Session::from_bytes(bytes, None).unwrap();
        let txt = s.all_text().unwrap();
        assert!(txt.contains("café"), "got: {txt}");
        assert!(create_from_text("日本語", "CJK", PageSize::A4, 11.0).is_err());
        assert!(try_blank_pdf(PageSize::A4, false, 1, "日本語").is_err());
    }

    #[test]
    fn create_from_image_preserves_aspect_ratio_and_overlay_keeps_smask() {
        let img = image::RgbaImage::from_fn(10, 100, |_, y| {
            image::Rgba([255, 0, 0, if y < 50 { 0 } else { 255 }])
        });
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let pdf = create_from_image_bytes(&[png.clone()]).unwrap();
        let doc = Document::from_bytes(pdf).unwrap();
        let pages = collect_pages(&doc).unwrap();
        let content = String::from_utf8_lossy(&acroforge_ops::page_content_bytes(&doc, &pages[0])).into_owned();
        // 10x100 px at 0.75 => 7.5 x 75.0 pt (ratio 1:10 preserved, padded box 16 x 75).
        assert!(content.contains("7.5000 0 0 75.0000"), "content: {content}");

        let base = Document::from_bytes(crate::blank_document()).unwrap();
        let overlaid = overlay_image(&base, 0, [10.0, 10.0, 60.0, 110.0], &png).unwrap();
        let odoc = Document::from_bytes(overlaid).unwrap();
        let has_smask = odoc.xref_entries().any(|(num, _)| {
            odoc.get_ref(Ref::new(*num, 0))
                .ok()
                .and_then(|o| match o {
                    Object::Stream(s) => Some(s.dict.contains_key("SMask")),
                    _ => None,
                })
                .unwrap_or(false)
        });
        assert!(has_smask, "transparent PNG overlay must emit /SMask");
    }
}
