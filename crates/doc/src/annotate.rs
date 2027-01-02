//! Markup annotations: highlights, notes, ink, shapes, text boxes and links.
//!
//! Coordinates in the UI are *display* space — origin at the top-left of the
//! page as the reader sees it, `y` growing downwards — because that is what a
//! mouse produces. PDF annotation geometry is *user* space, with the origin at
//! the bottom-left and `/Rotate` applied by the viewer. Every function here
//! converts between the two, so callers never have to think about rotation.
//!
//! Each annotation is written with a generated appearance stream. That matters:
//! a viewer that ignores `/QuadPoints` (most of them, for anything other than
//! text markup) still shows the annotation, and AcroForge's own renderer shows
//! the identical result.

use acroforge_cos::{
    encode_text_string, Dict, Document, Error, IncrementalWriter, Object, Ref, Result, Stream,
};
use acroforge_ops::collect_pages;

/// The four text-markup annotations, all of which share the `/QuadPoints`
/// geometry model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
}

impl Mark {
    pub fn subtype(self) -> &'static str {
        match self {
            Mark::Highlight => "Highlight",
            Mark::Underline => "Underline",
            Mark::StrikeOut => "StrikeOut",
            Mark::Squiggly => "Squiggly",
        }
    }
}

/// Colour and weight for a new annotation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnnotStyle {
    /// RGB in the 0..=1 range.
    pub color: (f32, f32, f32),
    /// Opacity, 0..=1. Highlights look right around 0.4.
    pub opacity: f32,
    pub border: f64,
}

impl Default for AnnotStyle {
    fn default() -> Self {
        Self {
            color: (1.0, 0.86, 0.10),
            opacity: 0.4,
            border: 1.0,
        }
    }
}

impl AnnotStyle {
    pub fn highlight() -> Self {
        Self::default()
    }

    pub fn underline() -> Self {
        Self {
            color: (0.85, 0.10, 0.10),
            opacity: 1.0,
            border: 1.5,
        }
    }

    pub fn ink(color: (f32, f32, f32), width: f64) -> Self {
        Self {
            color,
            opacity: 1.0,
            border: width,
        }
    }
}

/// One annotation as read back from a document.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotInfo {
    pub page: usize,
    pub subtype: String,
    /// Normalised user-space rectangle.
    pub rect: [f64; 4],
    pub contents: String,
    pub author: String,
    pub color: Option<(f32, f32, f32)>,
    /// Index within the page's `/Annots` array, for deletion.
    pub index: usize,
}

// ---------------------------------------------------------------------------
// geometry
// ---------------------------------------------------------------------------

/// The crop box and rotation of a page, enough to convert coordinates.
#[derive(Clone, Copy, Debug)]
struct Geom {
    crop: [f64; 4],
    rotate: i32,
}

impl Geom {
    fn of(doc: &Document, page: usize) -> Result<Geom> {
        let pages = collect_pages(doc)?;
        let node = pages
            .get(page)
            .ok_or_else(|| Error::Unsupported(format!("page {page} does not exist")))?;
        Ok(Geom {
            crop: node.crop_box(),
            rotate: node.rotate(),
        })
    }

    /// Display point → user-space point.
    fn point(&self, dx: f64, dy: f64) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.crop;
        match self.rotate {
            90 => (x0 + dy, y0 + dx),
            180 => (x1 - dx, y0 + dy),
            270 => (x1 - dy, y1 - dx),
            _ => (x0 + dx, y1 - dy),
        }
    }

    /// Display rectangle → normalised user-space rectangle.
    fn rect(&self, dx0: f64, dy0: f64, dx1: f64, dy1: f64) -> [f64; 4] {
        let (ax0, ay0) = (dx0.min(dx1), dy0.min(dy1));
        let (ax1, ay1) = (dx0.max(dx1), dy0.max(dy1));
        let corners = [
            self.point(ax0, ay0),
            self.point(ax1, ay0),
            self.point(ax1, ay1),
            self.point(ax0, ay1),
        ];
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (x, y) in corners {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        [x0, y0, x1, y1]
    }
}

// ---------------------------------------------------------------------------
// appearance streams
// ---------------------------------------------------------------------------

/// Build an `XObject` form that paints `content` over a `width` × `height` box.
fn form(width: f64, height: f64, content: String, resources: Option<Dict>) -> Stream {
    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("XObject"));
    dict.insert("Subtype".into(), Object::name("Form"));
    dict.insert(
        "BBox".into(),
        Object::Array(vec![
            Object::Int(0),
            Object::Int(0),
            Object::Real(width.max(0.01)),
            Object::Real(height.max(0.01)),
        ]),
    );
    let mut res = resources.unwrap_or_default();
    // A form without `/Resources` inherits the page's, which is valid but can
    // surprise a viewer that expects an explicit dictionary.
    res.entry("ProcSet".into())
        .or_insert_with(|| Object::Array(vec![Object::name("PDF")]));
    dict.insert("Resources".into(), Object::Dict(res));
    Stream::new(dict, content.into_bytes())
}

fn gs_dict(opacity: f32, multiply: bool) -> Dict {
    let mut d = Dict::new();
    d.insert("ca".into(), Object::Real(opacity.clamp(0.0, 1.0) as f64));
    d.insert("CA".into(), Object::Real(opacity.clamp(0.0, 1.0) as f64));
    if multiply {
        d.insert("BM".into(), Object::name("Multiply"));
    }
    d
}

/// A stroked-line or highlight appearance covering every selected rectangle in
/// display space so separated selections never bridge gaps and marks stay
/// aligned with text on rotated pages.
fn mark_appearance(
    geom: &Geom,
    mark: Mark,
    rects: &[[f64; 4]],
    bbox: [f64; 4],
    style: &AnnotStyle,
) -> Stream {
    let width = (bbox[2] - bbox[0]).abs().max(1.0);
    let height = (bbox[3] - bbox[1]).abs().max(1.0);
    let (r, g, b) = style.color;
    let thickness = style.border.max(0.3);
    let mut content = format!("q\n/GS0 gs\n");
    let multiply = matches!(mark, Mark::Highlight);

    match mark {
        Mark::Highlight => {
            content.push_str(&format!("{r:.4} {g:.4} {b:.4} rg\n"));
            for rect in rects {
                let (ax0, ay0) = (rect[0].min(rect[2]), rect[1].min(rect[3]));
                let (ax1, ay1) = (rect[0].max(rect[2]), rect[1].max(rect[3]));
                let corners = [
                    geom.point(ax0, ay0),
                    geom.point(ax1, ay0),
                    geom.point(ax1, ay1),
                    geom.point(ax0, ay1),
                ];
                content.push_str(&format!(
                    "{:.4} {:.4} m\n{:.4} {:.4} l\n{:.4} {:.4} l\n{:.4} {:.4} l\nh\nf\n",
                    corners[0].0 - bbox[0],
                    corners[0].1 - bbox[1],
                    corners[1].0 - bbox[0],
                    corners[1].1 - bbox[1],
                    corners[2].0 - bbox[0],
                    corners[2].1 - bbox[1],
                    corners[3].0 - bbox[0],
                    corners[3].1 - bbox[1],
                ));
            }
        }
        Mark::Underline | Mark::StrikeOut | Mark::Squiggly => {
            content.push_str(&format!(
                "{r:.4} {g:.4} {b:.4} RG\n{thickness:.4} w\n1 J\n"
            ));
            for rect in rects {
                let (ax0, ay0) = (rect[0].min(rect[2]), rect[1].min(rect[3]));
                let (ax1, ay1) = (rect[0].max(rect[2]), rect[1].max(rect[3]));
                let line_y = if matches!(mark, Mark::StrikeOut) {
                    ay0 + (ay1 - ay0) * 0.6
                } else {
                    ay1
                };
                let p0 = geom.point(ax0, line_y);
                let p1 = geom.point(ax1, line_y);
                let sx = p0.0 - bbox[0];
                let sy = p0.1 - bbox[1];
                let ex = p1.0 - bbox[0];
                let ey = p1.1 - bbox[1];
                if matches!(mark, Mark::Squiggly) {
                    let dx = ex - sx;
                    let dy = ey - sy;
                    let len = (dx * dx + dy * dy).sqrt();
                    let step = (thickness * 2.0).max(1.2);
                    if len > 1e-4 {
                        let tx = dx / len;
                        let ty = dy / len;
                        // Normal pointing "up" in display space (toward ay0).
                        let up0 = geom.point(ax0, line_y - 1.0);
                        let nx = up0.0 - p0.0;
                        let ny = up0.1 - p0.1;
                        let nlen = (nx * nx + ny * ny).sqrt().max(1e-6);
                        let (nx, ny) = (nx / nlen, ny / nlen);
                        content.push_str(&format!("{sx:.4} {sy:.4} m\n"));
                        let mut dist = 0.0;
                        let mut up = true;
                        while dist < len {
                            dist = (dist + step).min(len);
                            let amp = if up { step * 0.5 } else { 0.0 };
                            content.push_str(&format!(
                                "{:.4} {:.4} l\n",
                                sx + tx * dist + nx * amp,
                                sy + ty * dist + ny * amp
                            ));
                            up = !up;
                        }
                        content.push_str("S\n");
                    }
                } else {
                    content.push_str(&format!("{sx:.4} {sy:.4} m\n{ex:.4} {ey:.4} l\nS\n"));
                }
            }
        }
    }

    content.push_str("Q\n");
    let mut res = Dict::new();
    let mut states = Dict::new();
    states.insert("GS0".into(), Object::Dict(gs_dict(style.opacity, multiply)));
    res.insert("ExtGState".into(), Object::Dict(states));
    form(width, height, content, Some(res))
}

/// An outline rectangle appearance, used by the square shape annotation.
fn outline_appearance(width: f64, height: f64, style: &AnnotStyle) -> Stream {
    let (r, g, b) = style.color;
    let t = style.border.max(0.5);
    let content = format!(
        "q\n/GS0 gs\n{r:.4} {g:.4} {b:.4} RG\n{t:.4} w\n{t:.4} {t:.4} {w:.4} {h:.4} re S\nQ\n",
        t = t,
        w = (width - 2.0 * t).max(0.01),
        h = (height - 2.0 * t).max(0.01),
    );
    let mut res = Dict::new();
    let mut states = Dict::new();
    states.insert("GS0".into(), Object::Dict(gs_dict(style.opacity, false)));
    res.insert("ExtGState".into(), Object::Dict(states));
    form(width, height, content, Some(res))
}

/// An elliptical outline appearance, used by the circle shape annotation.
fn ellipse_appearance(width: f64, height: f64, style: &AnnotStyle) -> Stream {
    let (r, g, b) = style.color;
    let t = style.border.max(0.5);
    let rx = ((width - 2.0 * t) * 0.5).max(0.01);
    let ry = ((height - 2.0 * t) * 0.5).max(0.01);
    let cx = width * 0.5;
    let cy = height * 0.5;
    const KAPPA: f64 = 0.5522847498;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    let content = format!(
        "q\n/GS0 gs\n{r:.4} {g:.4} {b:.4} RG\n{t:.4} w\n\
         {x0:.4} {cy:.4} m\n\
         {x0:.4} {cy_pk:.4} {cx_pk:.4} {y1:.4} {cx:.4} {y1:.4} c\n\
         {cx_mk:.4} {y1:.4} {x1:.4} {cy_pk:.4} {x1:.4} {cy:.4} c\n\
         {x1:.4} {cy_mk:.4} {cx_mk:.4} {y0:.4} {cx:.4} {y0:.4} c\n\
         {cx_pk:.4} {y0:.4} {x0:.4} {cy_mk:.4} {x0:.4} {cy:.4} c\n\
         S\nQ\n",
        x0 = cx + rx,
        x1 = cx - rx,
        y0 = cy - ry,
        y1 = cy + ry,
        cx_pk = cx + kx,
        cx_mk = cx - kx,
        cy_pk = cy + ky,
        cy_mk = cy - ky,
    );
    let mut res = Dict::new();
    let mut states = Dict::new();
    states.insert("GS0".into(), Object::Dict(gs_dict(style.opacity, false)));
    res.insert("ExtGState".into(), Object::Dict(states));
    form(width, height, content, Some(res))
}

/// A `FreeText` appearance with a Helvetica body and a thin border.
fn text_appearance(width: f64, height: f64, text: &str, size: f64, style: &AnnotStyle) -> Stream {
    let (r, g, b) = style.color;
    let mut content = String::new();
    content.push_str("q\n/GS0 gs\n");
    content.push_str(&format!(
        "1 1 1 rg\n0 0 {w:.4} {h:.4} re f\n",
        w = width.max(0.01),
        h = height.max(0.01)
    ));
    content.push_str(&format!(
        "{r:.4} {g:.4} {b:.4} RG\n0.7 w\n1 1 {w:.4} {h:.4} re S\n",
        w = (width - 2.0).max(0.01),
        h = (height - 2.0).max(0.01)
    ));
    content.push_str("0 0 0 rg\nBT\n/F0 ");
    content.push_str(&format!("{size:.2} Tf\n"));
    // Start one line down from the top edge; use `Tm` for each absolute baseline.
    let mut y = height - size - 2.0;
    for (idx, line) in text.split('\n').take(200).enumerate() {
        if idx > 0 && y < 0.0 {
            break;
        }
        content.push_str(&format!(
            "1 0 0 1 2.00 {y:.2} Tm\n({}) Tj\n",
            escape_pdf(line),
            y = y.max(0.0)
        ));
        y -= size * 1.2;
    }
    content.push_str("ET\nQ\n");

    let mut res = Dict::new();
    let mut fonts = Dict::new();
    fonts.insert(
        "F0".into(),
        Object::dict([
            ("Type", Object::name("Font")),
            ("Subtype", Object::name("Type1")),
            ("BaseFont", Object::name("Helvetica")),
            ("Encoding", Object::name("WinAnsiEncoding")),
        ]),
    );
    res.insert("Font".into(), Object::Dict(fonts));
    let mut states = Dict::new();
    states.insert("GS0".into(), Object::Dict(gs_dict(style.opacity, false)));
    res.insert("ExtGState".into(), Object::Dict(states));
    form(width, height, content, Some(res))
}

/// An ink appearance: one round-capped polyline per stroke.
fn ink_appearance(
    width: f64,
    height: f64,
    strokes: &[Vec<(f64, f64)>],
    style: &AnnotStyle,
) -> Stream {
    let (r, g, b) = style.color;
    let mut content = format!(
        "q\n/GS0 gs\n{r:.4} {g:.4} {b:.4} RG\n{w:.4} w\n1 J\n1 j\n",
        w = style.border.max(0.3)
    );
    for stroke in strokes {
        let mut iter = stroke.iter();
        if let Some((x, y)) = iter.next() {
            content.push_str(&format!("{x:.4} {y:.4} m\n"));
            for (x, y) in iter {
                content.push_str(&format!("{x:.4} {y:.4} l\n"));
            }
            content.push_str("S\n");
        }
    }
    content.push_str("Q\n");
    let mut res = Dict::new();
    let mut states = Dict::new();
    states.insert("GS0".into(), Object::Dict(gs_dict(style.opacity, false)));
    res.insert("ExtGState".into(), Object::Dict(states));
    form(width, height, content, Some(res))
}

/// A sticky-note icon: yellow body, folded corner, exclamation mark.
fn note_appearance(size: f64) -> Stream {
    let s = size.max(4.0);
    let content = format!(
        concat!(
            "q\n",
            "1 0.94 0.55 rg\n",
            "1 0.72 0.16 RG\n",
            "0.7 w\n",
            "0.5 0.5 {body:.4} {body:.4} re\n",
            "B\n",
            "0.45 0.30 0.02 rg\n",
            "0.5 0.5 {body:.4} {body:.4} re\n",
            "W n\n",
            "{mx:.4} {my:.4} m\n",
            "{mx:.4} {ty:.4} l\n",
            "{tx:.4} {ty:.4} l\n",
            "f\n",
            "Q\n"
        ),
        body = (s - 1.0).max(1.0),
        mx = s * 0.50,
        ty = s * 0.72,
        tx = s * 0.72,
        my = s * 0.50,
    );
    form(s, s, content, None)
}

pub(crate) fn char_to_winansi(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x20..=0x7E).contains(&cp) || (0xA0..=0xFF).contains(&cp) {
        return Some(cp as u8);
    }
    match ch {
        '\u{20AC}' => Some(0x80),
        '\u{201A}' => Some(0x82),
        '\u{0192}' => Some(0x83),
        '\u{201E}' => Some(0x84),
        '\u{2026}' => Some(0x85),
        '\u{2020}' => Some(0x86),
        '\u{2021}' => Some(0x87),
        '\u{02C6}' => Some(0x88),
        '\u{2030}' => Some(0x89),
        '\u{0160}' => Some(0x8A),
        '\u{2039}' => Some(0x8B),
        '\u{0152}' => Some(0x8C),
        '\u{017D}' => Some(0x8E),
        '\u{2018}' => Some(0x91),
        '\u{2019}' => Some(0x92),
        '\u{201C}' => Some(0x93),
        '\u{201D}' => Some(0x94),
        '\u{2022}' => Some(0x95),
        '\u{2013}' => Some(0x96),
        '\u{2014}' => Some(0x97),
        '\u{02DC}' => Some(0x98),
        '\u{2122}' => Some(0x99),
        '\u{0161}' => Some(0x9A),
        '\u{203A}' => Some(0x9B),
        '\u{0153}' => Some(0x9C),
        '\u{017E}' => Some(0x9E),
        '\u{0178}' => Some(0x9F),
        _ => None,
    }
}

/// Encode text as ASCII-safe PDF literal bytes using WinAnsiEncoding.
/// When `strict` is true, returns an error on characters outside WinAnsi.
pub(crate) fn encode_winansi_pdf_literal(text: &str, strict: bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '(' => out.extend_from_slice(b"\\("),
            ')' => out.extend_from_slice(b"\\)"),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\r' => {}
            '\t' => out.push(b' '),
            c if (c as u32) < 32 => out.push(b' '),
            c => match char_to_winansi(c) {
                Some(b) if b >= 0x80 => {
                    out.extend_from_slice(format!("\\{b:03o}").as_bytes());
                }
                Some(b) => out.push(b),
                None if strict => {
                    return Err(Error::Unsupported(format!(
                        "character '{}' (U+{:04X}) cannot be encoded in WinAnsiEncoding",
                        c, c as u32
                    )));
                }
                None => out.push(b'?'),
            },
        }
    }
    Ok(out)
}

pub(crate) fn escape_pdf(text: &str) -> String {
    let bytes = encode_winansi_pdf_literal(text, false).unwrap_or_default();
    String::from_utf8(bytes).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// incremental editing
// ---------------------------------------------------------------------------

/// Owns the incremental revision while a single page's `/Annots` is rewritten.
struct Editor<'a> {
    writer: IncrementalWriter<'a>,
    page_ref: Ref,
    page: Dict,
    /// Set when `/Annots` was an indirect reference that must be rewritten.
    annots_ref: Option<Ref>,
    annots: Vec<Object>,
}

impl<'a> Editor<'a> {
    fn new(doc: &'a Document, page_index: usize) -> Result<Editor<'a>> {
        let pages = collect_pages(doc)?;
        let node = pages
            .get(page_index)
            .ok_or_else(|| Error::Unsupported(format!("page {page_index} does not exist")))?;
        let page_ref = node
            .r
            .ok_or_else(|| Error::Unsupported("page is not an indirect object".into()))?;
        let page = node.dict.clone();

        let (annots_ref, annots) = match page.get("Annots") {
            Some(Object::Ref(r)) => {
                let arr = doc
                    .get_ref(*r)
                    .ok()
                    .and_then(|o| o.as_array().map(|a| a.to_vec()))
                    .unwrap_or_default();
                (Some(*r), arr)
            }
            Some(Object::Array(a)) => (None, a.clone()),
            _ => (None, Vec::new()),
        };

        Ok(Editor {
            writer: crate::metadata::incremental_writer(doc),
            page_ref,
            page,
            annots_ref,
            annots,
        })
    }

    fn alloc(&mut self, obj: Object) -> Ref {
        self.writer.allocate(obj)
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        match self.annots_ref {
            Some(r) => {
                self.writer
                    .put(r.num, Object::Array(self.annots.clone()));
            }
            None => {
                self.page
                    .insert("Annots".into(), Object::Array(self.annots.clone()));
            }
        }
        self.writer
            .put(self.page_ref.num, Object::Dict(self.page.clone()));
        self.writer.finish()
    }
}

/// Assemble an annotation dictionary with the fields every viewer expects.
#[allow(clippy::too_many_arguments)]
fn annot_dict(
    subtype: &str,
    rect: [f64; 4],
    quad_points: Option<Vec<f64>>,
    contents: &str,
    author: &str,
    style: &AnnotStyle,
    appearance: Option<Ref>,
    extra: Dict,
) -> Object {
    let mut d = Dict::new();
    d.insert("Type".into(), Object::name("Annot"));
    d.insert("Subtype".into(), Object::name(subtype));
    d.insert(
        "Rect".into(),
        Object::Array(vec![
            Object::Real(rect[0]),
            Object::Real(rect[1]),
            Object::Real(rect[2]),
            Object::Real(rect[3]),
        ]),
    );
    if let Some(q) = quad_points {
        d.insert(
            "QuadPoints".into(),
            Object::Array(q.into_iter().map(Object::Real).collect()),
        );
    }
    if !contents.is_empty() {
        d.insert("Contents".into(), Object::Str(encode_text_string(contents)));
    }
    if !author.is_empty() {
        d.insert("T".into(), Object::Str(encode_text_string(author)));
    }
    let (r, g, b) = style.color;
    d.insert(
        "C".into(),
        Object::Array(vec![
            Object::Real(r as f64),
            Object::Real(g as f64),
            Object::Real(b as f64),
        ]),
    );
    d.insert("CA".into(), Object::Real(style.opacity as f64));
    d.insert("F".into(), Object::Int(4)); // bit 3: printable
    if let Some(ap) = appearance {
        let mut map = Dict::new();
        map.insert("N".into(), Object::Ref(ap));
        d.insert("AP".into(), Object::Dict(map));
    }
    for (k, v) in extra {
        d.insert(k, v);
    }
    Object::Dict(d)
}

// ---------------------------------------------------------------------------
// public API
// ---------------------------------------------------------------------------

/// Add a text-markup annotation covering one or more display-space rectangles.
pub fn add_mark(
    doc: &Document,
    page_index: usize,
    mark: Mark,
    rects: &[[f64; 4]],
    style: &AnnotStyle,
    contents: &str,
    author: &str,
) -> Result<Vec<u8>> {
    if rects.is_empty() {
        return Err(Error::Unsupported("no area selected".into()));
    }
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;

    // Quad points must be ordered upper-left, upper-right, lower-left,
    // lower-right (ISO 32000-1, 12.5.6.10), i.e. in *user* space with `y`
    // increasing upwards.
    let mut quads = Vec::with_capacity(rects.len() * 8);
    let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for r in rects {
        let (ax0, ay0) = (r[0].min(r[2]), r[1].min(r[3]));
        let (ax1, ay1) = (r[0].max(r[2]), r[1].max(r[3]));
        let ul = geom.point(ax0, ay0);
        let ur = geom.point(ax1, ay0);
        let ll = geom.point(ax0, ay1);
        let lr = geom.point(ax1, ay1);
        quads.extend_from_slice(&[ul.0, ul.1, ur.0, ur.1, ll.0, ll.1, lr.0, lr.1]);
        for (px, py) in [ul, ur, ll, lr] {
            bbox[0] = bbox[0].min(px);
            bbox[1] = bbox[1].min(py);
            bbox[2] = bbox[2].max(px);
            bbox[3] = bbox[3].max(py);
        }
    }

    let appearance = mark_appearance(&geom, mark, rects, bbox, style);
    let ap_ref = editor.alloc(Object::Stream(appearance));

    let mut extra = Dict::new();
    extra.insert(
        "BS".into(),
        Object::dict([
            ("Type", Object::name("Border")),
            ("W", Object::Real(style.border)),
            ("S", Object::name("S")),
        ]),
    );
    let annot = annot_dict(
        mark.subtype(),
        bbox,
        Some(quads),
        contents,
        author,
        style,
        Some(ap_ref),
        extra,
    );
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a sticky note. `at` is a display-space point; the icon is drawn with its
/// top-left corner there.
pub fn add_note(
    doc: &Document,
    page_index: usize,
    at: (f64, f64),
    contents: &str,
    author: &str,
) -> Result<Vec<u8>> {
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;
    let size = 20.0;
    let rect = geom.rect(at.0, at.1, at.0 + size, at.1 + size);
    let ap_ref = editor.alloc(Object::Stream(note_appearance(
        (rect[2] - rect[0]).abs().max(4.0),
    )));

    let style = AnnotStyle {
        color: (1.0, 0.86, 0.2),
        opacity: 1.0,
        border: 1.0,
    };
    let mut extra = Dict::new();
    extra.insert("Name".into(), Object::name("Comment"));
    extra.insert("Open".into(), Object::Bool(false));
    let annot = annot_dict(
        "Text",
        rect,
        None,
        contents,
        author,
        &style,
        Some(ap_ref),
        extra,
    );
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a rectangle or ellipse outline.
pub fn add_shape(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    ellipse: bool,
    style: &AnnotStyle,
    contents: &str,
    author: &str,
) -> Result<Vec<u8>> {
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;
    let rect = geom.rect(
        rect_display[0],
        rect_display[1],
        rect_display[2],
        rect_display[3],
    );
    let width = (rect[2] - rect[0]).abs().max(1.0);
    let height = (rect[3] - rect[1]).abs().max(1.0);
    let ap_stream = if ellipse {
        ellipse_appearance(width, height, style)
    } else {
        outline_appearance(width, height, style)
    };
    let ap_ref = editor.alloc(Object::Stream(ap_stream));

    let mut extra = Dict::new();
    extra.insert("IC".into(), Object::Array(Vec::new()));
    let annot = annot_dict(
        if ellipse { "Circle" } else { "Square" },
        rect,
        None,
        contents,
        author,
        style,
        Some(ap_ref),
        extra,
    );
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a freehand ink annotation. Strokes are in display space.
pub fn add_ink(
    doc: &Document,
    page_index: usize,
    strokes_display: &[Vec<(f64, f64)>],
    style: &AnnotStyle,
    contents: &str,
    author: &str,
) -> Result<Vec<u8>> {
    if strokes_display.iter().all(|s| s.len() < 2) {
        return Err(Error::Unsupported("an ink stroke needs two points".into()));
    }
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;

    // Translate every stroke into user space and track the bounding box.
    let mut user_strokes: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for stroke in strokes_display {
        if stroke.len() < 2 {
            continue;
        }
        let mut converted = Vec::with_capacity(stroke.len());
        for (dx, dy) in stroke {
            let (ux, uy) = geom.point(*dx, *dy);
            bbox[0] = bbox[0].min(ux);
            bbox[1] = bbox[1].min(uy);
            bbox[2] = bbox[2].max(ux);
            bbox[3] = bbox[3].max(uy);
            converted.push((ux, uy));
        }
        user_strokes.push(converted);
    }
    let pad = style.border.max(1.0);
    bbox = [bbox[0] - pad, bbox[1] - pad, bbox[2] + pad, bbox[3] + pad];

    let width = (bbox[2] - bbox[0]).abs().max(1.0);
    let height = (bbox[3] - bbox[1]).abs().max(1.0);
    // The appearance is drawn in its own coordinate system, so shift the
    // strokes so the bounding box starts at the origin.
    let local: Vec<Vec<(f64, f64)>> = user_strokes
        .iter()
        .map(|s| {
            s.iter()
                .map(|(x, y)| (x - bbox[0], y - bbox[1]))
                .collect()
        })
        .collect();
    let ap_ref = editor.alloc(Object::Stream(ink_appearance(
        width, height, &local, style,
    )));

    let ink_list: Vec<Object> = user_strokes
        .iter()
        .map(|s| {
            Object::Array(
                s.iter()
                    .flat_map(|(x, y)| [Object::Real(*x), Object::Real(*y)])
                    .collect(),
            )
        })
        .collect();

    let mut extra = Dict::new();
    extra.insert("InkList".into(), Object::Array(ink_list));
    let annot = annot_dict(
        "Ink",
        bbox,
        None,
        contents,
        author,
        style,
        Some(ap_ref),
        extra,
    );
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a text box.
pub fn add_freetext(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    text: &str,
    font_size: f64,
    style: &AnnotStyle,
    author: &str,
) -> Result<Vec<u8>> {
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;
    let rect = geom.rect(
        rect_display[0],
        rect_display[1],
        rect_display[2],
        rect_display[3],
    );
    let width = (rect[2] - rect[0]).abs().max(8.0);
    let height = (rect[3] - rect[1]).abs().max(8.0);
    let size = font_size.clamp(4.0, 96.0);
    let ap_ref = editor.alloc(Object::Stream(text_appearance(
        width, height, text, size, style,
    )));

    let mut extra = Dict::new();
    extra.insert("DA".into(), Object::Str(format!("/F0 {size} Tf 0 g").into_bytes()));
    extra.insert("Q".into(), Object::Int(0));
    let annot = annot_dict(
        "FreeText",
        rect,
        None,
        text,
        author,
        style,
        Some(ap_ref),
        extra,
    );
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a hyperlink over a display-space rectangle.
pub fn add_link(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    url: &str,
) -> Result<Vec<u8>> {
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;
    let rect = geom.rect(
        rect_display[0],
        rect_display[1],
        rect_display[2],
        rect_display[3],
    );
    let style = AnnotStyle {
        color: (0.1, 0.35, 0.9),
        opacity: 0.0,
        border: 0.0,
    };
    let mut action = Dict::new();
    action.insert("Type".into(), Object::name("Action"));
    action.insert("S".into(), Object::name("URI"));
    action.insert("URI".into(), Object::Str(url.as_bytes().to_vec()));

    let mut extra = Dict::new();
    extra.insert("A".into(), Object::Dict(action));
    extra.insert(
        "Border".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(0)]),
    );
    extra.insert("H".into(), Object::name("I"));
    let annot = annot_dict("Link", rect, None, "", "", &style, None, extra);
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add an internal page link.
pub fn add_goto_link(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    target_page: usize,
) -> Result<Vec<u8>> {
    let target = {
        let pages = collect_pages(doc)?;
        pages
            .get(target_page)
            .and_then(|p| p.r)
            .ok_or_else(|| Error::Unsupported(format!("page {target_page} does not exist")))?
    };
    let geom = Geom::of(doc, page_index)?;
    let mut editor = Editor::new(doc, page_index)?;
    let rect = geom.rect(
        rect_display[0],
        rect_display[1],
        rect_display[2],
        rect_display[3],
    );
    let style = AnnotStyle {
        color: (0.1, 0.35, 0.9),
        opacity: 0.0,
        border: 0.0,
    };
    let mut extra = Dict::new();
    extra.insert(
        "Dest".into(),
        Object::Array(vec![Object::Ref(target), Object::name("Fit")]),
    );
    extra.insert(
        "Border".into(),
        Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(0)]),
    );
    let annot = annot_dict("Link", rect, None, "", "", &style, None, extra);
    let annot_ref = editor.alloc(annot);
    editor.annots.push(Object::Ref(annot_ref));
    editor.finish()
}

/// Add a framed stamp label that stays upright on 0°/90°/180°/270° rotated pages.
pub fn add_stamp_upright(
    doc: &Document,
    page_index: usize,
    rect_display: [f64; 4],
    label: &str,
    color: (f32, f32, f32),
    author: &str,
) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let node = nodes
        .get(page_index)
        .ok_or_else(|| Error::Unsupported(format!("page {page_index} does not exist")))?;
    let page_ref = node
        .r
        .ok_or_else(|| Error::Unsupported("page is not indirect".into()))?;
    let (ux0, uy0) = acroforge_ops::display_to_user(node, rect_display[0], rect_display[3]);
    let (ux1, uy1) = acroforge_ops::display_to_user(node, rect_display[2], rect_display[1]);
    let rect_raw = [ux0.min(ux1), uy0.min(uy1), ux0.max(ux1), uy0.max(uy1)];
    let rot = ((node.rotate() % 360) + 360) % 360;
    let (mut dw, mut dh) = if rot == 90 || rot == 270 {
        (
            (rect_raw[3] - rect_raw[1]).abs(),
            (rect_raw[2] - rect_raw[0]).abs(),
        )
    } else {
        (
            (rect_raw[2] - rect_raw[0]).abs(),
            (rect_raw[3] - rect_raw[1]).abs(),
        )
    };
    dw = dw.max(80.0);
    dh = dh.max(26.0);

    // Counter-rotate the Form XObject appearance so the viewer's clockwise /Rotate
    // leaves the stamp text upright on every page orientation.
    let (uw, uh, cm) = match rot {
        90 => (dh, dw, format!("0 1 -1 0 {dh:.2} 0 cm\n")),
        180 => (dw, dh, format!("-1 0 0 -1 {dw:.2} {dh:.2} cm\n")),
        270 => (dh, dw, format!("0 -1 1 0 0 {dw:.2} cm\n")),
        _ => (dw, dh, String::new()),
    };
    let rect = [rect_raw[0], rect_raw[1], rect_raw[0] + uw, rect_raw[1] + uh];

    let (r, g, b) = color;
    let upper = label.trim().to_uppercase();
    let fs = (dh * 0.45).clamp(9.0, 24.0);
    let est_w = upper.chars().count() as f64 * fs * 0.60;
    let tx = ((dw - est_w) * 0.5).max(4.0);
    let ty = (dh - fs * 0.72) * 0.5;
    let now = crate::metadata::now_pdf_date();

    let mut writer = crate::metadata::incremental_writer(doc);
    let font_ref = writer.allocate(Object::dict([
        ("Type", Object::name("Font")),
        ("Subtype", Object::name("Type1")),
        ("BaseFont", Object::name("Helvetica-Bold")),
        ("Encoding", Object::name("WinAnsiEncoding")),
    ]));
    let mut fonts = Dict::new();
    fonts.insert("AFSt".into(), Object::Ref(font_ref));
    let mut res = Dict::new();
    res.insert("Font".into(), Object::Dict(fonts));

    let ap_stream = format!(
        "q\n{cm}{r:.3} {g:.3} {b:.3} RG\n2 w\n1 1 {:.2} {:.2} re S\n\
         {r:.3} {g:.3} {b:.3} rg\nBT /AFSt {fs:.2} Tf 1 0 0 1 {tx:.2} {ty:.2} Tm ({}) Tj ET\nQ\n",
        dw - 2.0,
        dh - 2.0,
        escape_pdf(&upper)
    );
    let mut ap_dict = Dict::new();
    ap_dict.insert("Type".into(), Object::name("XObject"));
    ap_dict.insert("Subtype".into(), Object::name("Form"));
    ap_dict.insert(
        "BBox".into(),
        Object::Array(vec![
            Object::Int(0),
            Object::Int(0),
            Object::Real(uw),
            Object::Real(uh),
        ]),
    );
    ap_dict.insert("Resources".into(), Object::Dict(res));
    let ap_ref = writer.allocate(Object::Stream(Stream::new(ap_dict, ap_stream.into_bytes())));

    let mut annot = Dict::new();
    annot.insert("Type".into(), Object::name("Annot"));
    annot.insert("Subtype".into(), Object::name("Stamp"));
    annot.insert(
        "Name".into(),
        Object::Name(acroforge_cos::Name(upper.replace(' ', ""))),
    );
    annot.insert(
        "Rect".into(),
        Object::Array(rect.iter().map(|v| Object::Real(*v)).collect()),
    );
    annot.insert(
        "C".into(),
        Object::Array(vec![
            Object::Real(r as f64),
            Object::Real(g as f64),
            Object::Real(b as f64),
        ]),
    );
    annot.insert("CA".into(), Object::Real(1.0));
    annot.insert(
        "BS".into(),
        Object::dict([
            ("Type", Object::name("Border")),
            ("W", Object::Real(2.0)),
            ("S", Object::name("S")),
        ]),
    );
    annot.insert("Contents".into(), Object::Str(encode_text_string(&upper)));
    if !author.is_empty() {
        annot.insert("T".into(), Object::Str(encode_text_string(author)));
    }
    annot.insert("M".into(), Object::Str(encode_text_string(&now)));
    annot.insert("CreationDate".into(), Object::Str(encode_text_string(&now)));
    annot.insert("F".into(), Object::Int(4));
    let mut ap = Dict::new();
    ap.insert("N".into(), Object::Ref(ap_ref));
    annot.insert("AP".into(), Object::Dict(ap));
    let annot_ref = writer.allocate(Object::Dict(annot));

    let mut page_dict = node.dict.clone();
    let mut annots = page_dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
        .unwrap_or_default();
    annots.push(Object::Ref(annot_ref));
    page_dict.insert("Annots".into(), Object::Array(annots));
    writer.put(page_ref.num, Object::Dict(page_dict));
    writer.finish()
}

/// Remove the annotation at `index` from a page.
pub fn delete_annot(doc: &Document, page_index: usize, index: usize) -> Result<Vec<u8>> {
    let mut editor = Editor::new(doc, page_index)?;
    if index >= editor.annots.len() {
        return Err(Error::Unsupported(format!(
            "page {page_index} has no annotation {index}"
        )));
    }
    let removed = editor.annots.remove(index);
    // Free the object so the next revision does not keep it alive.
    if let Object::Ref(r) = removed {
        let in_use_elsewhere = editor.annots.iter().any(|o| matches!(o, Object::Ref(x) if *x == r));
        if !in_use_elsewhere {
            editor.writer.free(r.num);
        }
    }
    editor.finish()
}

/// Every annotation in the document, in page order.
pub fn list_annots(doc: &Document) -> Result<Vec<AnnotInfo>> {
    let pages = collect_pages(doc)?;
    let mut out = Vec::new();
    for (index, node) in pages.iter().enumerate() {
        for (slot, entry) in node.annots().iter().enumerate() {
            let annot = match entry {
                Object::Ref(r) => doc.get_ref(*r)?,
                other => other.clone(),
            };
            let Some(d) = annot.as_dict() else { continue };
            let rect = d
                .get("Rect")
                .and_then(acroforge_ops::rect_of)
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let subtype = d
                .get("Subtype")
                .and_then(|o| o.as_name())
                .unwrap_or("Unknown")
                .to_string();
            let contents = d
                .get("Contents")
                .and_then(|o| o.as_str_bytes())
                .map(acroforge_cos::decode_text_string)
                .unwrap_or_default();
            let author = d
                .get("T")
                .and_then(|o| o.as_str_bytes())
                .map(acroforge_cos::decode_text_string)
                .unwrap_or_default();
            let color = d.get("C").and_then(|o| {
                let arr = o.as_array()?;
                let v: Vec<f32> = arr.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
                match v.len() {
                    1 => Some((v[0], v[0], v[0])),
                    3.. => Some((v[0], v[1], v[2])),
                    _ => None,
                }
            });
            out.push(AnnotInfo {
                page: index,
                subtype,
                rect,
                contents,
                author,
                color,
                index: slot,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blank_document;

    fn doc() -> Document {
        Document::from_bytes(blank_document()).unwrap()
    }

    #[test]
    fn highlight_is_written_and_read_back() {
        let d = doc();
        let bytes = add_mark(
            &d,
            0,
            Mark::Highlight,
            &[[72.0, 700.0, 240.0, 716.0]],
            &AnnotStyle::default(),
            "important",
            "Hritvik",
        )
        .unwrap();
        let d2 = Document::from_bytes(bytes).unwrap();
        let list = list_annots(&d2).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].subtype, "Highlight");
        assert_eq!(list[0].contents, "important");
        assert_eq!(list[0].author, "Hritvik");
        // A4 is 595 x 842, so a display point at y=700 sits at user y=142.
        assert!((list[0].rect[3] - 142.0).abs() < 1.0, "{:?}", list[0].rect);
    }

    #[test]
    fn several_rectangles_make_one_annotation() {
        let d = doc();
        let bytes = add_mark(
            &d,
            0,
            Mark::Underline,
            &[[72.0, 700.0, 240.0, 716.0], [72.0, 720.0, 200.0, 736.0]],
            &AnnotStyle::underline(),
            "",
            "",
        )
        .unwrap();
        let d2 = Document::from_bytes(bytes).unwrap();
        assert_eq!(list_annots(&d2).unwrap().len(), 1);
    }

    #[test]
    fn rotation_moves_coordinates() {
        // A 90-degree page has swapped display dimensions.
        let geom = Geom {
            crop: [0.0, 0.0, 595.0, 842.0],
            rotate: 90,
        };
        let (x, y) = geom.point(0.0, 0.0);
        assert!((x - 0.0).abs() < 1e-9);
        assert!((y - 0.0).abs() < 1e-9);
        // Display bottom-right of a rotated page is user top-right.
        let (x, y) = geom.point(842.0, 595.0);
        assert!((x - 595.0).abs() < 1e-9, "{x}");
        assert!((y - 842.0).abs() < 1e-9, "{y}");
    }

    #[test]
    fn notes_and_shapes_and_ink_all_land() {
        let d = doc();
        let b1 = add_note(&d, 0, (100.0, 100.0), "check this", "me").unwrap();
        let d1 = Document::from_bytes(b1).unwrap();
        let b2 = add_shape(
            &d1,
            0,
            [50.0, 50.0, 200.0, 120.0],
            false,
            &AnnotStyle::underline(),
            "",
            "",
        )
        .unwrap();
        let d2 = Document::from_bytes(b2).unwrap();
        let b3 = add_ink(
            &d2,
            0,
            &[vec![(10.0, 10.0), (40.0, 30.0), (80.0, 20.0)]],
            &AnnotStyle::ink((0.1, 0.1, 0.8), 2.0),
            "",
            "",
        )
        .unwrap();
        let d3 = Document::from_bytes(b3).unwrap();
        let list = list_annots(&d3).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].subtype, "Text");
        assert_eq!(list[1].subtype, "Square");
        assert_eq!(list[2].subtype, "Ink");
    }

    #[test]
    fn deletion_removes_from_the_array() {
        let d = doc();
        let b1 = add_note(&d, 0, (10.0, 10.0), "one", "").unwrap();
        let d1 = Document::from_bytes(b1).unwrap();
        let b2 = add_note(&d1, 0, (40.0, 40.0), "two", "").unwrap();
        let d2 = Document::from_bytes(b2).unwrap();
        assert_eq!(list_annots(&d2).unwrap().len(), 2);
        let b3 = delete_annot(&d2, 0, 0).unwrap();
        let d3 = Document::from_bytes(b3).unwrap();
        let list = list_annots(&d3).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].contents, "two");
    }

    #[test]
    fn freetext_and_links_are_distinct_subtypes() {
        let d = doc();
        let b1 = add_freetext(
            &d,
            0,
            [60.0, 60.0, 300.0, 100.0],
            "Hello\nWorld",
            11.0,
            &AnnotStyle::default(),
            "",
        )
        .unwrap();
        let d1 = Document::from_bytes(b1).unwrap();
        let b2 = add_link(&d1, 0, [60.0, 200.0, 300.0, 220.0], "https://tervixa.in").unwrap();
        let d2 = Document::from_bytes(b2).unwrap();
        let list = list_annots(&d2).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].subtype, "FreeText");
        assert_eq!(list[1].subtype, "Link");
    }

    #[test]
    fn escape_handles_parens_and_unicode() {
        assert_eq!(escape_pdf("a(b)c"), "a\\(b\\)c");
        assert_eq!(escape_pdf("café"), "caf\\351");
        assert_eq!(escape_pdf("€"), "\\200");
        assert_eq!(escape_pdf("日本"), "??");
    }

    #[test]
    fn freetext_uses_absolute_tm_and_ellipse_draws_curves() {
        let stream = text_appearance(120.0, 80.0, "Line 1\nLine 2", 11.0, &AnnotStyle::default());
        let body = String::from_utf8(stream.raw).unwrap();
        assert!(body.contains("1 0 0 1 2.00 67.00 Tm"), "{body}");
        assert!(body.contains("1 0 0 1 2.00 53.80 Tm"), "{body}");
        assert!(!body.contains(" Td"), "{body}");

        let ell = ellipse_appearance(100.0, 60.0, &AnnotStyle::ink((0.1, 0.2, 0.9), 1.5));
        let ebody = String::from_utf8(ell.raw).unwrap();
        assert!(ebody.contains(" c\n"), "ellipse must use bezier curves: {ebody}");
        assert!(!ebody.contains(" re S"), "ellipse must not draw a rectangle: {ebody}");
    }

    #[test]
    fn mark_appearance_draws_each_rect_and_rotates_underline() {
        let geom_rot = Geom {
            crop: [0.0, 0.0, 595.0, 842.0],
            rotate: 90,
        };
        let rects = [[10.0, 20.0, 110.0, 36.0], [10.0, 60.0, 110.0, 76.0]];
        let bbox = [20.0, 10.0, 76.0, 110.0];
        let u = mark_appearance(&geom_rot, Mark::Underline, &rects, bbox, &AnnotStyle::underline());
        let body = String::from_utf8(u.raw).unwrap();
        // Two separate vertical user-space strokes (which display horizontal after /Rotate 90).
        assert_eq!(body.matches("\nS\n").count(), 2, "{body}");
        assert!(body.contains("16.0000 0.0000 m\n16.0000 100.0000 l"), "{body}");
        assert!(body.contains("56.0000 0.0000 m\n56.0000 100.0000 l"), "{body}");

        let geom_0 = Geom {
            crop: [0.0, 0.0, 595.0, 842.0],
            rotate: 0,
        };
        let hb = [10.0, 766.0, 110.0, 822.0];
        let h = mark_appearance(&geom_0, Mark::Highlight, &rects, hb, &AnnotStyle::highlight());
        let hbody = String::from_utf8(h.raw).unwrap();
        assert_eq!(hbody.matches("f\n").count(), 2, "must emit 2 separate fills: {hbody}");
    }

    #[test]
    fn add_stamp_upright_counter_rotates_on_rotated_pages() {
        for (rot, expect_cm, swap_box) in [
            (0, None, false),
            (90, Some("0 1 -1 0 "), true),
            (180, Some("-1 0 0 -1 "), false),
            (270, Some("0 -1 1 0 "), true),
        ] {
            let base = Document::from_bytes(crate::blank_document()).unwrap();
            let rotated_bytes = if rot == 0 {
                crate::blank_document()
            } else {
                acroforge_ops::rotate_pages(&base, &[0], rot).unwrap()
            };
            let d = Document::from_bytes(rotated_bytes).unwrap();
            let stamped = add_stamp_upright(&d, 0, [50.0, 60.0, 190.0, 100.0], "Approved", (0.1, 0.6, 0.2), "QA").unwrap();
            let ds = Document::from_bytes(stamped).unwrap();
            let page = &collect_pages(&ds).unwrap()[0];
            let annot = ds.resolve(&page.annots()[0]);
            let ap_n = annot
                .as_dict()
                .and_then(|a| a.get("AP"))
                .map(|o| ds.resolve(o))
                .and_then(|o| o.as_dict().and_then(|d| d.get("N")).cloned())
                .map(|o| ds.resolve(&o))
                .unwrap();
            let Object::Stream(stream) = ap_n else { panic!("expected stream") };
            let bbox = stream.dict.get("BBox").and_then(acroforge_ops::rect_of).unwrap();
            let (bw, bh) = (bbox[2] - bbox[0], bbox[3] - bbox[1]);
            if swap_box {
                assert!(bh > bw, "rot={rot} should swap BBox w/h: {bbox:?}");
            } else {
                assert!(bw > bh, "rot={rot} should keep w > h: {bbox:?}");
            }
            let body = String::from_utf8_lossy(&stream.raw);
            if let Some(cm) = expect_cm {
                assert!(body.contains(cm), "rot={rot} missing cm {cm}: {body}");
            }
        }
    }
}
