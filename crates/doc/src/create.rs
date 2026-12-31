//! Creating PDFs from scratch, from images, and from plain text / Markdown,
//! plus embedding raster images onto existing pages.

use std::io::Write;
use std::path::Path;

use acroforge_cos::{Dict, Document, Error, IncrementalWriter, Object, PdfBuilder, Result, Stream};
use acroforge_ops::{collect_pages, display_to_user, next_obj_num, pdf_escape_ascii};
use flate2::write::ZlibEncoder;
use flate2::Compression;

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
pub fn blank_pdf(size: PageSize, landscape: bool, page_count: usize, title: &str) -> Vec<u8> {
    let (w, h) = size.dimensions(landscape);
    let count = page_count.max(1);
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
        let stream_data = if i == 0 && !title.trim().is_empty() {
            format!(
                "BT\n/F1 26 Tf\n72 {:.2} Td\n({}) Tj\n/F1 11 Tf\n0 -28 Td\n(Created with AcroForge  -  Tervixa Forge) Tj\nET\n0.09 0.34 0.96 RG\n1.5 w\n72 {:.2} m {:.2} {:.2} l S\n",
                h - 96.0,
                pdf_escape_ascii(title),
                h - 114.0,
                w - 72.0,
                h - 114.0,
            )
            .into_bytes()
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
    let root = b.add(Object::dict([
        ("Type", Object::name("Catalog")),
        ("Pages", Object::Ref(pages_ref)),
    ]));
    b.root = Some(root);
    b.finish().unwrap_or_default()
}

/// Encode raw image bytes (PNG/JPEG/BMP/TIFF/GIF) into a PDF Image XObject dictionary + data.
fn image_to_xobject(bytes: &[u8]) -> Result<(Dict, Vec<u8>, u32, u32)> {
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
        return Ok((dict, bytes.to_vec(), w, h));
    }

    let rgb = decoded.to_rgb8();
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(rgb.as_raw())
        .map_err(|e| Error::Filter(format!("zlib compress image failed: {e}")))?;
    let compressed = enc
        .finish()
        .map_err(|e| Error::Filter(format!("zlib finish failed: {e}")))?;
    dict.insert("ColorSpace".into(), Object::name("DeviceRGB"));
    dict.insert("Filter".into(), Object::name("FlateDecode"));
    Ok((dict, compressed, w, h))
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
        let (dict, raw, w, h) = image_to_xobject(bytes)?;
        let img_ref = b.add_stream(dict, raw);
        let page_w = w as f64 * 0.75;
        let page_h = h as f64 * 0.75;
        // Clamp very large/small images sensibly around Letter scale while preserving aspect.
        let scale = (612.0 / page_w).min(792.0 / page_h).min(1.0);
        let draw_w = (page_w * scale).max(16.0);
        let draw_h = (page_h * scale).max(16.0);
        let name = format!("Im{idx}");
        let content = b.add_stream(
            Dict::new(),
            format!("q {draw_w:.2} 0 0 {draw_h:.2} 0 0 cm /{name} Do Q\n").into_bytes(),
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
                    Object::Real(draw_w),
                    Object::Real(draw_h),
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
        let mut s = String::from("BT\n");
        let mut y = ph - margin - fs;
        for (line, bold) in chunk {
            if !line.is_empty() {
                let (font_name, sz) = if *bold { ("F2", fs + 2.5) } else { ("F1", fs) };
                s.push_str(&format!(
                    "/{font_name} {sz:.1} Tf\n1 0 0 1 {margin:.2} {y:.2} Tm\n({}) Tj\n",
                    pdf_escape_ascii(line)
                ));
            }
            y -= leading;
        }
        s.push_str("ET\n");
        let content = b.add_stream(Dict::new(), s.into_bytes());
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
    let (dict, raw, _iw, _ih) = image_to_xobject(img_bytes)?;

    let (ux0, uy0) = display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = display_to_user(node, rect_display[2], rect_display[1]);
    let x = ux0.min(ux1);
    let y = uy0.min(uy1);
    let w = (ux1 - ux0).abs().max(8.0);
    let h = (uy1 - uy0).abs().max(8.0);

    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_obj_num(doc));
    let mut img_dict = dict;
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
