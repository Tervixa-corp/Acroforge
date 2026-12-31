//! The content-stream interpreter. This is what turns a page's operator stream
//! into pixels: graphics state, paths, text, images and forms.

use std::collections::HashMap;
use std::sync::Arc;

use acroforge_cos::object::{Dict, Object, Stream};
use acroforge_cos::{decode_stream, is_whitespace, Document, Lexer, Token};

use crate::canvas::{Canvas, StrokeStyle};
use crate::error::{Error, Result};
use crate::fontres::{load_font, FontHandle};
use crate::geom::{Color, ColorSpace, Path};
use crate::image::decode_image;
use crate::matrix::Matrix;
use crate::page::PageInfo;

/// One run of text found on a page, positioned in device pixels.
///
/// The extractor emits one item per glyph, which keeps the geometry exact:
/// `x`/`y` is where the glyph is drawn and `end_x`/`end_y` is where the pen
/// lands afterwards, so the item's box is known without guessing at widths.
#[derive(Clone, Debug)]
pub struct TextItem {
    pub x: f64,
    pub y: f64,
    /// Pen position after the glyph, in the same device space as `x`/`y`.
    pub end_x: f64,
    pub end_y: f64,
    pub size: f64,
    pub text: String,
}

impl TextItem {
    /// Approximate bounding box `[x0, y0, x1, y1]` in display space (`y` grows downward).
    pub fn bbox(&self) -> [f64; 4] {
        let dx = self.end_x - self.x;
        let dy = self.end_y - self.y;
        let len = dx.hypot(dy);
        // Display space has y growing downward; rotating baseline direction
        // `(ux, uy)` by -90 deg yields the ascender direction `(uy, -ux)`.
        let (up_x, up_y) = if len > 1e-6 {
            (dy / len, -dx / len)
        } else {
            (0.0, -1.0)
        };
        let descender = self.size * 0.22;
        let ascender = self.size * 0.78;
        let corners = [
            (self.x + up_x * ascender, self.y + up_y * ascender),
            (self.end_x + up_x * ascender, self.end_y + up_y * ascender),
            (self.end_x - up_x * descender, self.end_y - up_y * descender),
            (self.x - up_x * descender, self.y - up_y * descender),
        ];
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        [min_x, min_y, max_x.max(min_x + 0.1), max_y.max(min_y + 0.1)]
    }
}

/// Options controlling rasterisation.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Device pixels per PDF point.
    pub scale: f64,
    /// Hard cap on either dimension, to protect memory.
    pub max_dimension: u32,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            scale: 1.5,
            max_dimension: 8192,
        }
    }
}

/// Graphics state, saved and restored by `q`/`Q`.
#[derive(Clone)]
struct GState {
    ctm: Matrix,
    fill: Color,
    stroke: Color,
    fill_cs: ColorSpace,
    stroke_cs: ColorSpace,
    style: StrokeStyle,
    fill_alpha: f32,
    stroke_alpha: f32,
    font: Option<Arc<FontHandle>>,
    font_size: f64,
    char_space: f64,
    word_space: f64,
    h_scale: f64,
    leading: f64,
    rise: f64,
    render_mode: u8,
}

impl Default for GState {
    fn default() -> Self {
        Self {
            ctm: Matrix::identity(),
            fill: Color::BLACK,
            stroke: Color::BLACK,
            fill_cs: ColorSpace::DeviceGray,
            stroke_cs: ColorSpace::DeviceGray,
            style: StrokeStyle::default(),
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            font: None,
            font_size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            h_scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render_mode: 0,
        }
    }
}

/// Render a page to a bitmap.
pub fn render_page(
    doc: &Document,
    page: &PageInfo,
    opts: &RenderOptions,
) -> Result<tiny_skia::Pixmap> {
    let (mut scale, mut width, mut height) = {
        let s = opts.scale.max(0.01);
        (
            s,
            page.display_width() * s,
            page.display_height() * s,
        )
    };
    let cap = opts.max_dimension.max(16) as f64;
    if width > cap || height > cap {
        let factor = (cap / width.max(height)).min(1.0);
        scale *= factor;
        width = page.display_width() * scale;
        height = page.display_height() * scale;
    }
    let w = width.ceil().clamp(1.0, cap) as u32;
    let h = height.ceil().clamp(1.0, cap) as u32;

    let mut canvas = Canvas::new(w, h)
        .ok_or_else(|| Error::BadContent(format!("cannot allocate a {w}x{h} surface")))?;
    canvas.fill_background(Color::WHITE);

    let resources = doc.resolve(&page.resources);
    let base = page.base_matrix(scale);

    let mut interp = Interpreter::new(doc, canvas, resources, base, true);
    interp.run(&page.content)?;
    Ok(interp.finish())
}

/// Extract the text of a page, in device coordinates at scale 1.
pub fn extract_page_text(doc: &Document, page: &PageInfo) -> Result<Vec<TextItem>> {
    let resources = doc.resolve(&page.resources);
    let base = page.base_matrix(1.0);
    let empty = Canvas::new(1, 1).ok_or_else(|| Error::BadContent("no surface".into()))?;
    let mut interp = Interpreter::new(doc, empty, resources, base, false);
    interp.run(&page.content)?;
    Ok(interp.text_items)
}

fn num(ops: &[Object], i: usize) -> f64 {
    ops.get(i).and_then(|o| o.as_f64()).unwrap_or(0.0)
}

fn int(ops: &[Object], i: usize) -> i64 {
    ops.get(i).and_then(|o| o.as_i64()).unwrap_or(0)
}

fn name_of(obj: Option<&Object>) -> String {
    obj.and_then(|o| o.as_name()).map(|s| s.to_string()).unwrap_or_default()
}

const MAX_GSTATE_DEPTH: usize = 256;
const MAX_CLIP_STACK_BYTES: usize = 128 * 1024 * 1024;
const MAX_COLORSPACE_DEPTH: usize = 8;

/// The interpreter state machine.
pub struct Interpreter<'a> {
    doc: &'a Document,
    canvas: Canvas,
    resources: Object,
    gs: GState,
    stack: Vec<(GState, Option<Arc<tiny_skia::Mask>>, usize)>,
    stack_overflow: usize,
    clip_stack_bytes: usize,
    path: Path,
    cur: (f64, f64),
    sub_start: (f64, f64),
    pending_clip: Option<bool>,
    text_clip_active: bool,
    text_clip_path: Path,
    tm: Matrix,
    tlm: Matrix,
    fonts: HashMap<String, Option<Arc<FontHandle>>>,
    paint: bool,
    depth: usize,
    pub text_items: Vec<TextItem>,
    /// Guard against pathological streams.
    ops_budget: usize,
}

impl<'a> Interpreter<'a> {
    pub fn new(
        doc: &'a Document,
        canvas: Canvas,
        resources: Object,
        base: Matrix,
        paint: bool,
    ) -> Self {
        let gs = GState {
            ctm: base,
            ..GState::default()
        };
        Self {
            doc,
            canvas,
            resources,
            gs,
            stack: Vec::new(),
            stack_overflow: 0,
            clip_stack_bytes: 0,
            path: Path::new(),
            cur: (0.0, 0.0),
            sub_start: (0.0, 0.0),
            pending_clip: None,
            text_clip_active: false,
            text_clip_path: Path::new(),
            tm: Matrix::identity(),
            tlm: Matrix::identity(),
            fonts: HashMap::new(),
            paint,
            depth: 0,
            text_items: Vec::new(),
            ops_budget: 2_000_000,
        }
    }

    pub fn finish(self) -> tiny_skia::Pixmap {
        self.canvas.pixmap
    }

    /// Hand back the drawing surface, so a caller can keep painting on it.
    pub fn finish_canvas(self) -> Canvas {
        self.canvas
    }

    fn resources_dict(&self) -> Option<&Dict> {
        self.resources.as_dict()
    }

    fn resource_lookup(&self, category: &str, name: &str) -> Option<Object> {
        let dict = self.resources_dict()?;
        let cat = dict.get(category).map(|o| self.doc.resolve(o))?;
        let cat = cat.as_dict()?;
        cat.get(name).map(|o| self.doc.resolve(o))
    }

    pub fn run(&mut self, content: &[u8]) -> Result<()> {
        let mut lex = Lexer::new(content);
        let mut ops: Vec<Object> = Vec::new();
        loop {
            if self.ops_budget == 0 {
                return Ok(());
            }
            self.ops_budget -= 1;

            lex.skip_whitespace();
            if lex.peek_byte().is_none() {
                break;
            }
            let tok = match lex.next_token() {
                Ok(t) => t,
                Err(_) => break,
            };
            match tok {
                Token::Eof => break,
                Token::Keyword(k) => {
                    if k == "BI" {
                        self.inline_image(&mut lex)?;
                        ops.clear();
                    } else {
                        self.execute(&k, &ops);
                        ops.clear();
                    }
                }
                other => match lex.object_from_token(other, 0) {
                    Ok(o) => {
                        if ops.len() < 64 {
                            ops.push(o);
                        }
                    }
                    Err(_) => {
                        // A malformed object should not abandon the page.
                        ops.clear();
                    }
                },
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ ops

    fn execute(&mut self, op: &str, ops: &[Object]) {
        match op {
            // Graphics state
            "q" => {
                if self.stack.len() >= MAX_GSTATE_DEPTH {
                    self.stack_overflow += 1;
                } else {
                    let clip = self.canvas.clip_snapshot();
                    let added = match clip.as_ref() {
                        Some(m) => {
                            let already_tracked = self.stack.iter().any(|(_, prev, _)| {
                                prev.as_ref().is_some_and(|p| Arc::ptr_eq(p, m))
                            });
                            if already_tracked {
                                0
                            } else {
                                m.width() as usize * m.height() as usize
                            }
                        }
                        None => 0,
                    };
                    if added > 0
                        && self.clip_stack_bytes.saturating_add(added) > MAX_CLIP_STACK_BYTES
                    {
                        self.ops_budget = 0;
                        return;
                    }
                    self.clip_stack_bytes = self.clip_stack_bytes.saturating_add(added);
                    self.stack.push((self.gs.clone(), clip, added));
                }
            }
            "Q" => {
                if self.stack_overflow > 0 {
                    self.stack_overflow -= 1;
                } else if let Some((gs, clip, added)) = self.stack.pop() {
                    self.clip_stack_bytes = self.clip_stack_bytes.saturating_sub(added);
                    self.gs = gs;
                    self.canvas.set_clip(clip);
                }
            }
            "cm" => {
                if ops.len() >= 6 {
                    let m = Matrix::new(
                        num(ops, 0),
                        num(ops, 1),
                        num(ops, 2),
                        num(ops, 3),
                        num(ops, 4),
                        num(ops, 5),
                    );
                    self.gs.ctm = m.then(&self.gs.ctm);
                }
            }
            "gs" => self.apply_ext_gstate(ops),
            "w" => self.gs.style.width = num(ops, 0) as f32,
            "J" => {
                use tiny_skia::LineCap;
                self.gs.style.cap = match int(ops, 0) {
                    0 => LineCap::Butt,
                    1 => LineCap::Round,
                    _ => LineCap::Square,
                }
            }
            "j" => {
                use tiny_skia::LineJoin;
                self.gs.style.join = match int(ops, 0) {
                    0 => LineJoin::Miter,
                    1 => LineJoin::Round,
                    _ => LineJoin::Bevel,
                }
            }
            "M" => self.gs.style.miter = num(ops, 0) as f32,
            "d" => {
                let arr: Vec<f32> = ops
                    .first()
                    .and_then(|o| o.as_array())
                    .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                    .unwrap_or_default();
                let phase = num(ops, 1) as f32;
                self.gs.style.dash = if arr.is_empty() {
                    None
                } else {
                    Some((arr, phase))
                };
            }

            // Path construction
            "m" => {
                let p = self.pt(num(ops, 0), num(ops, 1));
                self.path.move_to(p.0, p.1);
                self.cur = p;
                self.sub_start = p;
            }
            "l" => {
                let p = self.pt(num(ops, 0), num(ops, 1));
                self.path.line_to(p.0, p.1);
                self.cur = p;
            }
            "c" => {
                let c1 = self.pt(num(ops, 0), num(ops, 1));
                let c2 = self.pt(num(ops, 2), num(ops, 3));
                let p = self.pt(num(ops, 4), num(ops, 5));
                self.path
                    .curve_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                self.cur = p;
            }
            "v" => {
                let c2 = self.pt(num(ops, 0), num(ops, 1));
                let p = self.pt(num(ops, 2), num(ops, 3));
                let c1 = self.cur;
                self.path
                    .curve_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                self.cur = p;
            }
            "y" => {
                let c1 = self.pt(num(ops, 0), num(ops, 1));
                let p = self.pt(num(ops, 2), num(ops, 3));
                self.path
                    .curve_to(c1.0, c1.1, p.0, p.1, p.0, p.1);
                self.cur = p;
            }
            "h" => {
                self.path.close();
                self.cur = self.sub_start;
            }
            "re" => {
                let x = num(ops, 0);
                let y = num(ops, 1);
                let w = num(ops, 2);
                let h = num(ops, 3);
                let a = self.pt(x, y);
                let b = self.pt(x + w, y);
                let c = self.pt(x + w, y + h);
                let d = self.pt(x, y + h);
                self.path.move_to(a.0, a.1);
                self.path.line_to(b.0, b.1);
                self.path.line_to(c.0, c.1);
                self.path.line_to(d.0, d.1);
                self.path.close();
                self.cur = a;
                self.sub_start = a;
            }

            // Path painting
            "S" => self.paint_path(true, false, false, false),
            "s" => {
                self.path.close();
                self.paint_path(true, false, false, false)
            }
            "f" | "F" => self.paint_path(false, true, false, false),
            "f*" => self.paint_path(false, true, false, true),
            "B" => self.paint_path(true, true, false, false),
            "B*" => self.paint_path(true, true, false, true),
            "b" => {
                self.path.close();
                self.paint_path(true, true, false, false)
            }
            "b*" => {
                self.path.close();
                self.paint_path(true, true, false, true)
            }
            "n" => self.paint_path(false, false, false, false),
            "W" => self.pending_clip = Some(false),
            "W*" => self.pending_clip = Some(true),

            // Colour
            "g" => {
                self.gs.fill_cs = ColorSpace::DeviceGray;
                self.gs.fill = Color::from_gray(num(ops, 0) as f32);
            }
            "G" => {
                self.gs.stroke_cs = ColorSpace::DeviceGray;
                self.gs.stroke = Color::from_gray(num(ops, 0) as f32);
            }
            "rg" => {
                self.gs.fill_cs = ColorSpace::DeviceRgb;
                self.gs.fill = Color::rgb(
                    num(ops, 0) as f32,
                    num(ops, 1) as f32,
                    num(ops, 2) as f32,
                );
            }
            "RG" => {
                self.gs.stroke_cs = ColorSpace::DeviceRgb;
                self.gs.stroke = Color::rgb(
                    num(ops, 0) as f32,
                    num(ops, 1) as f32,
                    num(ops, 2) as f32,
                );
            }
            "k" => {
                self.gs.fill_cs = ColorSpace::DeviceCmyk;
                self.gs.fill = Color::from_cmyk(
                    num(ops, 0) as f32,
                    num(ops, 1) as f32,
                    num(ops, 2) as f32,
                    num(ops, 3) as f32,
                );
            }
            "K" => {
                self.gs.stroke_cs = ColorSpace::DeviceCmyk;
                self.gs.stroke = Color::from_cmyk(
                    num(ops, 0) as f32,
                    num(ops, 1) as f32,
                    num(ops, 2) as f32,
                    num(ops, 3) as f32,
                );
            }
            "cs" => {
                let n = name_of(ops.first());
                self.gs.fill_cs = self.resolve_colorspace(&n);
            }
            "CS" => {
                let n = name_of(ops.first());
                self.gs.stroke_cs = self.resolve_colorspace(&n);
            }
            "sc" | "scn" | "SC" | "SCN" => {
                let comps: Vec<f32> = ops
                    .iter()
                    .filter_map(|o| o.as_f64())
                    .map(|v| v as f32)
                    .collect();
                if op.starts_with('s') {
                    let cs = self.gs.fill_cs.clone();
                    self.gs.fill = cs.to_rgb(&comps);
                } else {
                    let cs = self.gs.stroke_cs.clone();
                    self.gs.stroke = cs.to_rgb(&comps);
                }
            }

            // Text
            "BT" => {
                self.tm = Matrix::identity();
                self.tlm = Matrix::identity();
                self.text_clip_active = false;
                self.text_clip_path = Path::new();
            }
            "ET" => {
                if self.paint && (self.text_clip_active || matches!(self.gs.render_mode, 4..=7)) {
                    self.canvas.intersect_clip(&self.text_clip_path, false);
                }
                self.text_clip_active = false;
                self.text_clip_path = Path::new();
            }
            "Tc" => self.gs.char_space = num(ops, 0),
            "Tw" => self.gs.word_space = num(ops, 0),
            "Tz" => self.gs.h_scale = num(ops, 0) / 100.0,
            "TL" => self.gs.leading = num(ops, 0),
            "Ts" => self.gs.rise = num(ops, 0),
            "Tr" => self.gs.render_mode = int(ops, 0).clamp(0, 7) as u8,
            "Tf" => {
                let name = name_of(ops.first());
                let size = num(ops, 1);
                self.gs.font = self.font(&name);
                self.gs.font_size = size;
            }
            "Td" => {
                self.tlm = Matrix::translate(num(ops, 0), num(ops, 1)).then(&self.tlm);
                self.tm = self.tlm;
            }
            "TD" => {
                self.gs.leading = -num(ops, 1);
                self.tlm = Matrix::translate(num(ops, 0), num(ops, 1)).then(&self.tlm);
                self.tm = self.tlm;
            }
            "Tm" => {
                if ops.len() >= 6 {
                    self.tlm = Matrix::new(
                        num(ops, 0),
                        num(ops, 1),
                        num(ops, 2),
                        num(ops, 3),
                        num(ops, 4),
                        num(ops, 5),
                    );
                    self.tm = self.tlm;
                }
            }
            "T*" => self.next_line(),
            "Tj" => {
                if let Some(s) = ops.first().and_then(|o| o.as_str_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            "'" => {
                self.next_line();
                if let Some(s) = ops.first().and_then(|o| o.as_str_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            "\"" => {
                self.gs.word_space = num(ops, 0);
                self.gs.char_space = num(ops, 1);
                self.next_line();
                if let Some(s) = ops.get(2).and_then(|o| o.as_str_bytes()) {
                    let s = s.to_vec();
                    self.show_text(&s);
                }
            }
            "TJ" => {
                if let Some(arr) = ops.first().and_then(|o| o.as_array()) {
                    let arr = arr.to_vec();
                    for item in arr {
                        match item {
                            Object::Str(s) => self.show_text(&s),
                            other => {
                                let adjust = other.as_f64().unwrap_or(0.0);
                                let tx = -adjust / 1000.0
                                    * self.gs.font_size
                                    * self.gs.h_scale;
                                self.tm = Matrix::translate(tx, 0.0).then(&self.tm);
                            }
                        }
                    }
                }
            }

            // XObjects
            "Do" => {
                let name = name_of(ops.first());
                self.do_xobject(&name);
            }

            // Marked content and compatibility: harmless.
            "BMC" | "BDC" | "EMC" | "MP" | "DP" | "BX" | "EX" => {}
            _ => {}
        }
    }

    fn apply_ext_gstate(&mut self, ops: &[Object]) {
        let name = name_of(ops.first());
        let Some(Object::Dict(d)) = self.resource_lookup("ExtGState", &name) else {
            return;
        };
        if let Some(v) = d.get("LW").and_then(|o| o.as_f64()) {
            self.gs.style.width = v as f32;
        }
        if let Some(v) = d.get("LC").and_then(|o| o.as_i64()) {
            use tiny_skia::LineCap;
            self.gs.style.cap = match v {
                0 => LineCap::Butt,
                1 => LineCap::Round,
                _ => LineCap::Square,
            };
        }
        if let Some(v) = d.get("LJ").and_then(|o| o.as_i64()) {
            use tiny_skia::LineJoin;
            self.gs.style.join = match v {
                0 => LineJoin::Miter,
                1 => LineJoin::Round,
                _ => LineJoin::Bevel,
            };
        }
        if let Some(v) = d.get("ML").and_then(|o| o.as_f64()) {
            self.gs.style.miter = v as f32;
        }
        if let Some(d_obj) = d.get("D").map(|o| self.doc.resolve(o)) {
            if let Some(a) = d_obj.as_array() {
                let arr: Vec<f32> = a
                    .first()
                    .map(|o| self.doc.resolve(o))
                    .and_then(|o| {
                        o.as_array().map(|inner| {
                            inner
                                .iter()
                                .map(|v| self.doc.resolve(v).as_f64().unwrap_or(0.0) as f32)
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                let phase = a
                    .get(1)
                    .map(|o| self.doc.resolve(o))
                    .and_then(|o| o.as_f64())
                    .unwrap_or(0.0) as f32;
                self.gs.style.dash = if arr.is_empty() {
                    None
                } else {
                    Some((arr, phase))
                };
            }
        }
        if let Some(v) = d.get("ca").and_then(|o| o.as_f64()) {
            self.gs.fill_alpha = v as f32;
        }
        if let Some(v) = d.get("CA").and_then(|o| o.as_f64()) {
            self.gs.stroke_alpha = v as f32;
        }
    }

    fn resolve_colorspace(&self, name: &str) -> ColorSpace {
        if let Some(obj) = self.resource_lookup("ColorSpace", name) {
            return self.colorspace_from(&obj);
        }
        match name {
            "DeviceGray" | "G" | "CalGray" => ColorSpace::DeviceGray,
            "DeviceCMYK" | "CMYK" => ColorSpace::DeviceCmyk,
            "Pattern" => ColorSpace::Pattern,
            _ => ColorSpace::DeviceRgb,
        }
    }

    fn colorspace_from(&self, obj: &Object) -> ColorSpace {
        self.colorspace_from_inner(obj, 0)
    }

    fn colorspace_from_inner(&self, obj: &Object, depth: usize) -> ColorSpace {
        if depth > MAX_COLORSPACE_DEPTH {
            return ColorSpace::DeviceGray;
        }
        let resolved = self.doc.resolve(obj);
        match resolved {
            Object::Name(n) => match n.0.as_str() {
                "DeviceGray" | "G" | "CalGray" => ColorSpace::DeviceGray,
                "DeviceCMYK" | "CMYK" => ColorSpace::DeviceCmyk,
                "Pattern" => ColorSpace::Pattern,
                _ => ColorSpace::DeviceRgb,
            },
            Object::Array(items) => {
                let head = items.first().and_then(|o| o.as_name()).unwrap_or("");
                match head {
                    "ICCBased" => {
                        let n = items
                            .get(1)
                            .map(|o| self.doc.resolve(o))
                            .and_then(|o| Object::as_i64(&o.get("N").cloned().unwrap_or(Object::Null)))
                            .unwrap_or(3)
                            .clamp(1, 4);
                        ColorSpace::Icc {
                            components: n as usize,
                        }
                    }
                    "Indexed" | "I" => {
                        let base = items
                            .get(1)
                            .map(|o| self.colorspace_from_inner(o, depth + 1))
                            .unwrap_or(ColorSpace::DeviceRgb);
                        let hival = items
                            .get(2)
                            .map(|o| self.doc.resolve(o))
                            .and_then(|o| o.as_i64())
                            .unwrap_or(255)
                            .clamp(0, 65535) as usize;
                        let lookup = match items.get(3).map(|o| self.doc.resolve(o)) {
                            Some(Object::Str(s)) => s,
                            Some(Object::Stream(s)) => decode_stream(&s).unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        ColorSpace::Indexed {
                            base: Box::new(base),
                            lookup,
                            hival,
                        }
                    }
                    "Separation" => ColorSpace::Separation,
                    "CalRGB" | "Lab" => ColorSpace::DeviceRgb,
                    _ => ColorSpace::DeviceRgb,
                }
            }
            _ => ColorSpace::DeviceGray,
        }
    }

    fn font(&mut self, name: &str) -> Option<Arc<FontHandle>> {
        if let Some(hit) = self.fonts.get(name) {
            return hit.clone();
        }
        let handle = self
            .resource_lookup("Font", name)
            .and_then(|o| self.doc.resolve(&o).as_dict().cloned())
            .map(|d| Arc::new(load_font(self.doc, &d)));
        self.fonts.insert(name.to_string(), handle.clone());
        handle
    }

    fn next_line(&mut self) {
        self.tlm = Matrix::translate(0.0, -self.gs.leading).then(&self.tlm);
        self.tm = self.tlm;
    }

    /// Transform a user-space point into device space.
    fn pt(&self, x: f64, y: f64) -> (f64, f64) {
        self.gs.ctm.apply(x, y)
    }

    fn scaled_stroke_style(&self) -> StrokeStyle {
        let mut style = self.gs.style.clone();
        // Line width and dash intervals are defined in user space.
        let s = self.gs.ctm.scale_factor() as f32;
        style.width *= s;
        if let Some((ref mut arr, ref mut phase)) = style.dash {
            for v in arr.iter_mut() {
                *v *= s;
            }
            *phase *= s;
        }
        style
    }

    fn paint_path(&mut self, stroke: bool, fill: bool, _close: bool, even_odd: bool) {
        let clip = self.pending_clip.take();
        if self.paint && !self.path.is_empty() {
            if fill {
                self.canvas
                    .fill(&self.path, self.gs.fill.with_alpha(self.gs.fill_alpha), even_odd);
            }
            if stroke {
                let style = self.scaled_stroke_style();
                self.canvas.stroke(
                    &self.path,
                    self.gs.stroke.with_alpha(self.gs.stroke_alpha),
                    &style,
                );
            }
        }
        // Pending clips apply after painting; an empty path yields an empty clip.
        if let Some(eo) = clip {
            if self.paint {
                self.canvas.intersect_clip(&self.path, eo);
            }
        }
        self.path = Path::new();
        self.cur = (0.0, 0.0);
        self.sub_start = (0.0, 0.0);
    }

    fn show_text(&mut self, bytes: &[u8]) {
        let Some(font) = self.gs.font.clone() else {
            return;
        };
        let two_byte = font.font.two_byte;
        let mut i = 0usize;
        while i < bytes.len() {
            let code: u16 = if two_byte {
                if i + 1 >= bytes.len() {
                    break;
                }
                let c = ((bytes[i] as u16) << 8) | bytes[i + 1] as u16;
                i += 2;
                c
            } else {
                let c = bytes[i] as u16;
                i += 1;
                c
            };

            let width_units = font.font.advance(code);
            let fs = self.gs.font_size;
            let hs = self.gs.h_scale;
            let mut advance = width_units / 1000.0 * fs * hs;
            advance += self.gs.char_space * hs;
            if !two_byte && code == 32 {
                advance += self.gs.word_space * hs;
            }

            if self.paint {
                if matches!(self.gs.render_mode, 4..=7) {
                    self.text_clip_active = true;
                }
                self.draw_glyph(&font, code, fs, hs);
            } else if let Some(txt) = Some(font.text_of(code)).filter(|s| !s.is_empty()) {
                let m = self.tm.then(&self.gs.ctm);
                let (x, y) = m.apply(0.0, self.gs.rise);
                let (dx, dy) = m.apply_vector(advance, 0.0);
                let (ax, ay) = m.apply_vector(0.0, fs);
                let size = ax.hypot(ay);
                self.text_items.push(TextItem {
                    x,
                    y,
                    end_x: x + dx,
                    end_y: y + dy,
                    size,
                    text: txt,
                });
            }

            self.tm = Matrix::translate(advance, 0.0).then(&self.tm);
        }
    }

    fn draw_glyph(&mut self, font: &Arc<FontHandle>, code: u16, fs: f64, hs: f64) {
        if fs.abs() < 1e-6 {
            return;
        }
        let Some(outline) = font.font.glyph_path(code) else {
            return;
        };
        let glyph_to_device = Matrix::new(
            fs * hs / 1000.0,
            0.0,
            0.0,
            fs / 1000.0,
            0.0,
            self.gs.rise,
        )
        .then(&self.tm)
        .then(&self.gs.ctm);

        let device = outline.transform(&glyph_to_device);
        if matches!(self.gs.render_mode, 4..=7) {
            self.text_clip_active = true;
            self.text_clip_path.segs.extend_from_slice(&device.segs);
        }
        match self.gs.render_mode {
            0 | 2 | 4 | 6 => {
                self.canvas
                    .fill_glyph(&device, self.gs.fill.with_alpha(self.gs.fill_alpha));
                if matches!(self.gs.render_mode, 2 | 6) {
                    let style = self.scaled_stroke_style();
                    self.canvas.stroke(
                        &device,
                        self.gs.stroke.with_alpha(self.gs.stroke_alpha),
                        &style,
                    );
                }
            }
            1 | 5 => {
                let style = self.scaled_stroke_style();
                self.canvas.stroke(
                    &device,
                    self.gs.stroke.with_alpha(self.gs.stroke_alpha),
                    &style,
                );
            }
            // 3 (invisible) and 7 (clip) draw nothing.
            _ => {}
        }
    }

    fn do_xobject(&mut self, name: &str) {
        let Some(obj) = self.resource_lookup("XObject", name) else {
            return;
        };
        let resolved = self.doc.resolve(&obj);
        let Object::Stream(stream) = resolved else {
            return;
        };
        let subtype = stream
            .dict
            .get("Subtype")
            .and_then(|o| o.as_name())
            .unwrap_or("");
        match subtype {
            "Image" => {
                if !self.paint {
                    return;
                }
                let img = match decode_image(self.doc, &stream) {
                    Ok(mut i) => {
                        if self.is_image_mask(&stream.dict) {
                            tint_stencil(&mut i.rgba, self.gs.fill);
                        }
                        i
                    }
                    Err(_) => {
                        // Keep the layout: draw a light placeholder.
                        crate::image::DecodedImage::placeholder(4, 4)
                    }
                };
                self.canvas.draw_image(
                    &img.rgba,
                    img.width,
                    img.height,
                    &self.gs.ctm,
                    self.gs.fill_alpha,
                    img.interpolate,
                );
            }
            "Form" => self.form_xobject(&stream),
            _ => {}
        }
    }

    fn is_image_mask(&self, dict: &Dict) -> bool {
        dict.get("ImageMask")
            .or_else(|| dict.get("IM"))
            .map(|o| self.doc.resolve(o))
            .and_then(|o| o.as_bool())
            .unwrap_or(false)
    }

    fn form_xobject(&mut self, stream: &Stream) {
        if self.depth > 12 || self.ops_budget == 0 {
            return;
        }
        let Ok(content) = decode_stream(stream) else {
            return;
        };
        let resources = stream
            .dict
            .get("Resources")
            .map(|o| self.doc.resolve(o))
            .unwrap_or_else(|| self.resources.clone());

        let matrix = stream
            .dict
            .get("Matrix")
            .and_then(|o| o.as_array())
            .filter(|a| a.len() >= 6)
            .map(|a| {
                Matrix::new(
                    a[0].as_f64().unwrap_or(1.0),
                    a[1].as_f64().unwrap_or(0.0),
                    a[2].as_f64().unwrap_or(0.0),
                    a[3].as_f64().unwrap_or(1.0),
                    a[4].as_f64().unwrap_or(0.0),
                    a[5].as_f64().unwrap_or(0.0),
                )
            })
            .unwrap_or_else(Matrix::identity);

        // A form's /BBox clips everything it draws.
        let bbox = stream.dict.get("BBox").and_then(|o| o.as_array()).map(|a| {
            [
                a.first().and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(2).and_then(|v| v.as_f64()).unwrap_or(612.0),
                a.get(3).and_then(|v| v.as_f64()).unwrap_or(792.0),
            ]
        });

        let saved_gs = self.gs.clone();
        let saved_clip = self.canvas.clip_snapshot();
        let saved_path = std::mem::take(&mut self.path);

        self.gs.ctm = matrix.then(&self.gs.ctm);

        if let Some(b) = bbox {
            if self.paint {
                let mut clip_path = Path::new();
                let corners = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])];
                for (i, (x, y)) in corners.iter().enumerate() {
                    let p = self.gs.ctm.apply(*x, *y);
                    if i == 0 {
                        clip_path.move_to(p.0, p.1);
                    } else {
                        clip_path.line_to(p.0, p.1);
                    }
                }
                clip_path.close();
                self.canvas.intersect_clip(&clip_path, false);
            }
        }

        let mut sub = Interpreter::new(
            self.doc,
            std::mem::replace(
                &mut self.canvas,
                Canvas::new(1, 1).expect("1x1 surface"),
            ),
            resources,
            self.gs.ctm,
            self.paint,
        );
        sub.gs = self.gs.clone();
        sub.gs.ctm = self.gs.ctm;
        sub.depth = self.depth + 1;
        sub.ops_budget = self.ops_budget;
        sub.clip_stack_bytes = self.clip_stack_bytes;
        let result = sub.run(&content);
        let _ = result;
        self.ops_budget = sub.ops_budget;
        self.text_items.append(&mut sub.text_items);
        self.canvas = sub.canvas;

        // Restore caller state.
        self.canvas.set_clip(saved_clip);
        self.gs = saved_gs;
        self.path = saved_path;
    }

    fn inline_image(&mut self, lex: &mut Lexer<'_>) -> Result<()> {
        let mut dict = Dict::new();
        loop {
            lex.skip_whitespace();
            match lex.next_token()? {
                Token::Keyword(k) if k == "ID" => break,
                Token::Name(k) => {
                    let value = lex.parse_object()?;
                    dict.insert(k, value);
                }
                Token::Eof => return Ok(()),
                _ => {}
            }
        }
        // Exactly one whitespace byte separates `ID` from the data.
        if let Some(b) = lex.peek_byte() {
            if is_whitespace(b) {
                lex.pos += 1;
            }
        }
        let start = lex.pos;
        let data = lex.data;
        let mut end = data.len();
        let mut i = start;
        while i + 2 < data.len() {
            if is_whitespace(data[i]) && data[i + 1] == b'E' && data[i + 2] == b'I' {
                let after = data.get(i + 3).copied();
                if after.is_none() || is_whitespace(after.unwrap()) {
                    end = i;
                    break;
                }
            }
            i += 1;
        }
        let raw = data[start..end].to_vec();
        lex.pos = (end + 3).min(data.len());

        if !self.paint {
            return Ok(());
        }
        let stream = Stream::new(dict, raw);
        if let Ok(mut img) = decode_image(self.doc, &stream) {
            if self.is_image_mask(&stream.dict) {
                tint_stencil(&mut img.rgba, self.gs.fill);
            }
            self.canvas.draw_image(
                &img.rgba,
                img.width,
                img.height,
                &self.gs.ctm,
                self.gs.fill_alpha,
                img.interpolate,
            );
        }
        Ok(())
    }
}

fn tint_stencil(rgba: &mut [u8], color: Color) {
    let [r, g, b, _] = color.to_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px[0] = r;
        px[1] = g;
        px[2] = b;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_doc() -> Document {
        let mut b = acroforge_cos::PdfBuilder::new();
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(Vec::new())),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn rotated_text_item_bbox_has_vertical_extent() {
        let item = TextItem {
            x: 50.0,
            y: 10.0,
            end_x: 50.0,
            end_y: 22.0,
            size: 10.0,
            text: "A".into(),
        };
        let b = item.bbox();
        assert!((b[2] - b[0] - 10.0).abs() < 1e-6);
        assert!((b[3] - b[1] - 12.0).abs() < 1e-6);
    }

    #[test]
    fn pending_empty_clip_blocks_subsequent_fill() {
        let doc = empty_doc();
        let canvas = Canvas::new(20, 20).unwrap();
        let mut interp = Interpreter::new(&doc, canvas, Object::Null, Matrix::identity(), true);
        interp.canvas.fill_background(Color::WHITE);
        interp.run(b"W n 0 0 0 rg 0 0 20 20 re f").unwrap();
        let px = interp.finish_canvas().pixel(10, 10);
        assert_eq!(px, [255, 255, 255, 255]);
    }

    #[test]
    fn pending_clip_applies_after_stroke() {
        let doc = empty_doc();
        let canvas = Canvas::new(80, 80).unwrap();
        let mut interp = Interpreter::new(&doc, canvas, Object::Null, Matrix::identity(), true);
        interp.canvas.fill_background(Color::WHITE);
        interp
            .run(b"10 w 0 0 0 RG 20 20 40 40 re W S")
            .unwrap();
        // Outer half of the 10-unit stroke at x=17, y=40 must remain visible.
        let px = interp.finish_canvas().pixel(17, 40);
        assert_eq!(px, [0, 0, 0, 255]);
    }

    #[test]
    fn indirect_extgstate_dash_and_indexed_base_resolve() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let gs1 = b.add(Object::dict([
            (
                "D",
                Object::Array(vec![
                    Object::Array(vec![Object::Int(3), Object::Int(2)]),
                    Object::Int(1),
                ]),
            ),
            ("ca", Object::Real(0.5)),
        ]));
        let rgb = b.add(Object::name("DeviceRGB"));
        let cs1 = b.add(Object::Array(vec![
            Object::name("Indexed"),
            Object::Ref(rgb),
            Object::Int(1),
            Object::Str(vec![255, 0, 0, 0, 0, 255]),
        ]));
        let res = Object::dict([
            ("ExtGState", Object::dict([("GS1", Object::Ref(gs1))])),
            ("ColorSpace", Object::dict([("CS1", Object::Ref(cs1))])),
        ]);
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(Vec::new())),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let canvas = Canvas::new(10, 10).unwrap();
        let mut interp = Interpreter::new(&doc, canvas, res, Matrix::identity(), true);
        interp.run(b"/GS1 gs /CS1 cs 1 sc").unwrap();
        assert_eq!(interp.gs.style.dash, Some((vec![3.0, 2.0], 1.0)));
        assert!((interp.gs.fill_alpha - 0.5).abs() < 1e-6);
        assert_eq!(interp.gs.fill.to_rgba8(), [0, 0, 255, 255]);
    }

    #[test]
    fn form_keeps_bbox_clip_and_shares_ops_budget() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let form = b.add(Object::Stream(Stream::new(
            Object::dict([
                ("Subtype", Object::name("Form")),
                (
                    "BBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Int(10),
                        Object::Int(10),
                    ]),
                ),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            b"0 0 0 rg 0 0 40 40 re f".to_vec(),
        )));
        let res = Object::dict([("XObject", Object::dict([("Fm1", Object::Ref(form))]))]);
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(Vec::new())),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let canvas = Canvas::new(40, 40).unwrap();
        let mut interp = Interpreter::new(&doc, canvas, res, Matrix::identity(), true);
        interp.canvas.fill_background(Color::WHITE);
        let start_budget = interp.ops_budget;
        interp.run(b"/Fm1 Do").unwrap();
        assert!(interp.ops_budget < start_budget - 5);
        let out = interp.finish_canvas();
        assert_eq!(out.pixel(5, 5), [0, 0, 0, 255]);
        assert_eq!(out.pixel(25, 25), [255, 255, 255, 255]);
    }
}
