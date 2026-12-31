//! Painting annotations over page content.
//!
//! Two kinds of annotation exist in the wild and both must show up:
//!
//! * ones with an appearance stream (`/AP`), where the producer already drew
//!   the visual — form fields, stamps, text boxes;
//! * "plain" markup, where `/QuadPoints`, `/InkList` or `/L` plus a colour is
//!   the whole definition — highlights, underlines, ink, shapes.
//!
//! The appearance stream always wins, because it is what every other reader
//! shows. When there is none, AcroForge draws the geometry itself so that a
//! highlight added in AcroForge is visible in AcroForge.

use acroforge_cos::{decode_stream, Dict, Document, Object, Stream};

use crate::canvas::{Canvas, StrokeStyle};
use crate::content::Interpreter;
use crate::geom::{Color, Path};
use crate::matrix::Matrix;
use crate::page::PageInfo;

/// Paint every visible annotation of `page` over the rendered page.
pub fn draw_annotations(
    doc: &Document,
    page: &PageInfo,
    pixmap: tiny_skia::Pixmap,
    scale: f64,
) -> tiny_skia::Pixmap {
    let Ok(object) = doc.get_ref(page.object) else {
        return pixmap;
    };
    let Some(dict) = object.as_dict() else {
        return pixmap;
    };
    let Some(annots) = dict.get("Annots").map(|o| doc.resolve(o)) else {
        return pixmap;
    };
    let Some(array) = annots.as_array() else {
        return pixmap;
    };

    let base = page.base_matrix(scale);
    let mut canvas = Canvas::from_pixmap(pixmap);
    for entry in array {
        let annot = doc.resolve(entry);
        let Some(annot) = annot.as_dict() else { continue };
        canvas = draw_one(doc, page, annot, canvas, &base, scale);
    }
    canvas.pixmap
}

const MAX_SQUIGGLY_SEGS: usize = 4_096;

fn is_standard_annot(subtype: &str) -> bool {
    matches!(
        subtype,
        "Text"
            | "Link"
            | "FreeText"
            | "Line"
            | "Square"
            | "Circle"
            | "Polygon"
            | "PolyLine"
            | "Highlight"
            | "Underline"
            | "Squiggly"
            | "StrikeOut"
            | "Stamp"
            | "Caret"
            | "Ink"
            | "Popup"
            | "FileAttachment"
            | "Sound"
            | "Movie"
            | "Widget"
            | "Screen"
            | "PrinterMark"
            | "TrapNet"
            | "Watermark"
            | "3D"
            | "Redact"
    )
}

fn draw_one(
    doc: &Document,
    page: &PageInfo,
    annot: &Dict,
    mut canvas: Canvas,
    base: &Matrix,
    scale: f64,
) -> Canvas {
    let subtype = annot
        .get("Subtype")
        .and_then(|o| o.as_name())
        .unwrap_or("")
        .to_string();
    let flags = annot.get("F").and_then(|o| o.as_i64()).unwrap_or(0);
    // ISO 32000-1 Table 165: bit 1 = Invisible (non-standard types only),
    // bit 2 = Hidden, bit 6 (32) = NoView.
    let invisible = (flags & 1 != 0) && !is_standard_annot(&subtype);
    let hidden = flags & 2 != 0;
    let no_view = flags & 32 != 0;
    if invisible || hidden || no_view {
        return canvas;
    }

    let rect = annot
        .get("Rect")
        .and_then(rect_of)
        .unwrap_or([0.0, 0.0, 0.0, 0.0]);

    // 1. An appearance stream, when present, is the authoritative visual.
    if let Some(ap) = annot
        .get("AP")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
    {
        let as_obj = annot.get("AS").map(|o| doc.resolve(o));
        let state = as_obj.as_ref().and_then(|o| o.as_name());
        if let Some(stream) = appearance_stream(doc, &ap, state) {
            return paint_form(doc, page, &stream, rect, canvas, base);
        }
    }

    // 2. Otherwise draw the geometry.
    let color = color_of(doc, annot.get("C"));
    let opacity = opacity_of(annot, &subtype);
    let color = color.with_alpha(color.a * opacity);
    let bw = border_width(annot);
    let stylus = StrokeStyle {
        width: if bw > 0.0 {
            (bw * scale).max(0.4) as f32
        } else {
            0.0
        },
        ..StrokeStyle::default()
    };

    match subtype.as_str() {
        "Highlight" => {
            for quad in quads(annot) {
                let p = quad_path(quad, base);
                canvas.fill(&p, color, false);
            }
        }
        "Underline" | "StrikeOut" | "Squiggly" => {
            for quad in quads(annot) {
                let (x0, y0, x1, y1) = quad_bbox(quad);
                if !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
                    continue;
                }
                let height = (y1 - y0).abs().max(1.0);
                let mut path = Path::new();
                match subtype.as_str() {
                    "Underline" => {
                        let (ax, ay) = to_device(x0, y0, base);
                        let (bx, by) = to_device(x1, y0, base);
                        path.move_to(ax, ay);
                        path.line_to(bx, by);
                    }
                    "StrikeOut" => {
                        let mid = y0 + height * 0.35;
                        let (ax, ay) = to_device(x0, mid, base);
                        let (bx, by) = to_device(x1, mid, base);
                        path.move_to(ax, ay);
                        path.line_to(bx, by);
                    }
                    _ => {
                        squiggly_path(&mut path, x0, y0, x1, height, base);
                    }
                }
                if !path.is_empty() {
                    let mut styled = stylus.clone();
                    styled.width = (height * 0.12 * scale).max(0.6) as f32;
                    canvas.stroke(&path, color, &styled);
                }
            }
        }
        "Square" | "Circle" => {
            if bw > 0.0 {
                let path = if subtype == "Circle" {
                    ellipse_path(rect, base)
                } else {
                    rect_path(rect, base)
                };
                canvas.stroke(&path, color, &stylus);
            }
        }
        "Polygon" => {
            if bw > 0.0 {
                let verts = annot
                    .get("Vertices")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| {
                        let arr = o.as_array()?;
                        let v: Vec<f64> = arr.iter().filter_map(|item| item.as_f64()).collect();
                        let pts: Vec<(f64, f64)> =
                            v.chunks_exact(2).map(|pair| (pair[0], pair[1])).collect();
                        (pts.len() >= 3).then_some(pts)
                    });
                let path = match verts {
                    Some(pts) => polygon_path(&pts, base),
                    None => rect_path(rect, base),
                };
                canvas.stroke(&path, color, &stylus);
            }
        }
        "Line" => {
            if bw > 0.0 {
                if let Some(points) = annot.get("L").and_then(|o| o.as_array()) {
                    if points.len() >= 4 {
                        let v: Vec<f64> = points.iter().filter_map(|o| o.as_f64()).collect();
                        if v.len() >= 4 {
                            let mut path = Path::new();
                            let (ax, ay) = to_device(v[0], v[1], base);
                            let (bx, by) = to_device(v[2], v[3], base);
                            path.move_to(ax, ay);
                            path.line_to(bx, by);
                            canvas.stroke(&path, color, &stylus);
                        }
                    }
                }
            }
        }
        "Ink" => {
            if bw > 0.0 {
                if let Some(strokes) = annot.get("InkList").and_then(|o| o.as_array()) {
                    for stroke in strokes {
                        let Some(numbers) = stroke.as_array() else { continue };
                        let v: Vec<f64> = numbers.iter().filter_map(|o| o.as_f64()).collect();
                        if v.len() < 4 {
                            continue;
                        }
                        let mut path = Path::new();
                        for pair in v.chunks_exact(2) {
                            let (px, py) = to_device(pair[0], pair[1], base);
                            if path.is_empty() {
                                path.move_to(px, py);
                            } else {
                                path.line_to(px, py);
                            }
                        }
                        let mut styled = stylus.clone();
                        styled.cap = tiny_skia::LineCap::Round;
                        styled.join = tiny_skia::LineJoin::Round;
                        canvas.stroke(&path, color, &styled);
                    }
                }
            }
        }
        // A note with no appearance stream still needs a marker, or the reader
        // would think its comment vanished.
        "Text" | "FreeText" | "Stamp" | "Popup" | "FileAttachment" | "Sound" => {
            let size = (rect[2] - rect[0]).abs().min((rect[3] - rect[1]).abs());
            if size > 0.5 {
                let p = rect_path(rect, base);
                canvas.fill(&p, Color::rgb(1.0, 0.86, 0.32), false);
                if bw > 0.0 {
                    canvas.stroke(&p, Color::rgb(0.55, 0.42, 0.05), &stylus);
                }
            }
        }
        _ => {}
    }

    canvas
}

fn squiggly_path(path: &mut Path, x0: f64, y0: f64, x1: f64, height: f64, base: &Matrix) {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !height.is_finite() || x1 <= x0 {
        return;
    }
    let step = (height * 0.35).max(0.5);
    if !step.is_finite() || !(y0 + step).is_finite() {
        return;
    }
    let mut x = x0;
    let mut up = true;
    let mut segs = 0usize;
    let (sx, sy) = to_device(x, y0, base);
    path.move_to(sx, sy);
    while x < x1 && segs < MAX_SQUIGGLY_SEGS {
        let next_x = (x + step).min(x1);
        if !next_x.is_finite() || next_x <= x {
            break;
        }
        x = next_x;
        let y = if up { y0 + step } else { y0 };
        let (px, py) = to_device(x, y, base);
        path.line_to(px, py);
        up = !up;
        segs += 1;
    }
}

/// Render an `/AP /N` form XObject into the page, mapped from `/BBox` to `/Rect`.
fn paint_form(
    doc: &Document,
    page: &PageInfo,
    stream: &Stream,
    rect: [f64; 4],
    mut canvas: Canvas,
    base: &Matrix,
) -> Canvas {
    let Ok(content) = decode_stream(stream) else {
        return canvas;
    };
    let bbox = stream
        .dict
        .get("BBox")
        .and_then(rect_of)
        .unwrap_or(rect);
    let form_matrix = stream
        .dict
        .get("Matrix")
        .and_then(matrix_of)
        .unwrap_or_else(Matrix::identity);
    let corners = [
        form_matrix.apply(bbox[0], bbox[1]),
        form_matrix.apply(bbox[2], bbox[1]),
        form_matrix.apply(bbox[2], bbox[3]),
        form_matrix.apply(bbox[0], bbox[3]),
    ];
    let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    let bw = max_x - min_x;
    let bh = max_y - min_y;
    if !bw.is_finite() || !bh.is_finite() || bw.abs() < 1e-6 || bh.abs() < 1e-6 {
        return canvas;
    }
    let sx = (rect[2] - rect[0]) / bw;
    let sy = (rect[3] - rect[1]) / bh;

    let placement = form_matrix
        .then(&Matrix::translate(-min_x, -min_y))
        .then(&Matrix::scale(sx, sy))
        .then(&Matrix::translate(rect[0], rect[1]));

    let total = placement.then(base);
    let resources = stream
        .dict
        .get("Resources")
        .map(|o| doc.resolve(o))
        .unwrap_or_else(|| page.resources.clone());

    let saved_clip = canvas.clip_snapshot();
    let clip_corners = [
        (bbox[0], bbox[1]),
        (bbox[2], bbox[1]),
        (bbox[2], bbox[3]),
        (bbox[0], bbox[3]),
    ];
    let clip_path = polygon_path(&clip_corners, &total);
    canvas.intersect_clip(&clip_path, false);

    let mut interp = Interpreter::new(doc, canvas, resources, total, true);
    let _ = interp.run(&content);
    let mut canvas = interp.finish_canvas();
    canvas.set_clip(saved_clip);
    canvas
}

/// Pick the normal appearance, resolving the `/N` state dictionary via `/AS`.
fn appearance_stream(doc: &Document, ap: &Dict, state: Option<&str>) -> Option<Stream> {
    let normal = ap.get("N").map(|o| doc.resolve(o))?;
    match normal {
        Object::Stream(s) => Some(s),
        Object::Dict(states) => {
            let pick = match state {
                // /AS names the state to draw. A name missing from /N draws nothing.
                Some(name) => states.get(name)?.clone(),
                // Without /AS, keep the previous heuristic.
                None => states
                    .iter()
                    .find(|(k, _)| k.as_str() != "Off")
                    .or_else(|| states.iter().next())
                    .map(|(_, v)| v.clone())?,
            };
            match doc.resolve(&pick) {
                Object::Stream(s) => Some(s),
                _ => None,
            }
        }
        _ => None,
    }
}

fn to_device(x: f64, y: f64, base: &Matrix) -> (f64, f64) {
    base.apply(x, y)
}

fn rect_path(rect: [f64; 4], base: &Matrix) -> Path {
    let corners = [
        (rect[0], rect[1]),
        (rect[2], rect[1]),
        (rect[2], rect[3]),
        (rect[0], rect[3]),
    ];
    polygon_path(&corners, base)
}

fn quad_path(quad: [f64; 8], base: &Matrix) -> Path {
    // PDF /QuadPoints order vertices as two opposite edges (p0-p1 and p2-p3);
    // walk the perimeter as p0 -> p1 -> p3 -> p2.
    let pts = [
        (quad[0], quad[1]),
        (quad[2], quad[3]),
        (quad[6], quad[7]),
        (quad[4], quad[5]),
    ];
    polygon_path(&pts, base)
}

fn ellipse_path(rect: [f64; 4], base: &Matrix) -> Path {
    let cx = (rect[0] + rect[2]) / 2.0;
    let cy = (rect[1] + rect[3]) / 2.0;
    let rx = (rect[2] - rect[0]).abs() / 2.0;
    let ry = (rect[3] - rect[1]).abs() / 2.0;
    let mut points = Vec::with_capacity(48);
    for i in 0..48 {
        let t = std::f64::consts::TAU * i as f64 / 48.0;
        points.push((cx + rx * t.cos(), cy + ry * t.sin()));
    }
    polygon_path(&points, base)
}

fn polygon_path(points: &[(f64, f64)], base: &Matrix) -> Path {
    let mut path = Path::new();
    for (i, (x, y)) in points.iter().enumerate() {
        let (dx, dy) = base.apply(*x, *y);
        if i == 0 {
            path.move_to(dx, dy);
        } else {
            path.line_to(dx, dy);
        }
    }
    path.close();
    path
}

fn rect_of(obj: &Object) -> Option<[f64; 4]> {
    let arr = obj.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let v: Vec<f64> = arr.iter().take(4).filter_map(|o| o.as_f64()).collect();
    if v.len() < 4 {
        return None;
    }
    Some([
        v[0].min(v[2]),
        v[1].min(v[3]),
        v[0].max(v[2]),
        v[1].max(v[3]),
    ])
}

fn matrix_of(obj: &Object) -> Option<Matrix> {
    let arr = obj.as_array()?;
    let v: Vec<f64> = arr.iter().filter_map(|o| o.as_f64()).collect();
    if v.len() < 6 {
        return None;
    }
    Some(Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]))
}

/// `/QuadPoints`, as 8 numbers per quad.
fn quads(annot: &Dict) -> Vec<[f64; 8]> {
    let Some(arr) = annot.get("QuadPoints").and_then(|o| o.as_array()) else {
        // Fall back to the rectangle so old or sloppy producers still show.
        return match annot.get("Rect").and_then(rect_of) {
            Some(r) => vec![[r[0], r[3], r[2], r[3], r[0], r[1], r[2], r[1]]],
            None => Vec::new(),
        };
    };
    let v: Vec<f64> = arr.iter().filter_map(|o| o.as_f64()).collect();
    v.chunks_exact(8)
        .map(|c| [c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])
        .collect()
}

fn quad_bbox(q: [f64; 8]) -> (f64, f64, f64, f64) {
    let xs = [q[0], q[2], q[4], q[6]];
    let ys = [q[1], q[3], q[5], q[7]];
    (
        xs.iter().cloned().fold(f64::INFINITY, f64::min),
        ys.iter().cloned().fold(f64::INFINITY, f64::min),
        xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
    )
}

/// `/C` is 0, 1, 3 or 4 components.
fn color_of(doc: &Document, c: Option<&Object>) -> Color {
    let Some(object) = c else {
        return Color::rgb(1.0, 0.86, 0.2);
    };
    let resolved = doc.resolve(object);
    let Some(arr) = resolved.as_array() else {
        return Color::rgb(1.0, 0.86, 0.2);
    };
    if arr.is_empty() {
        return Color::rgb(0.0, 0.0, 0.0).with_alpha(0.0);
    }
    let v: Vec<f32> = arr
        .iter()
        .filter_map(|o| o.as_f64())
        .map(|x| x.clamp(0.0, 1.0) as f32)
        .collect();
    match v.len() {
        1 => Color::from_gray(v[0]),
        3 => Color::rgb(v[0], v[1], v[2]),
        4 => Color::from_cmyk(v[0], v[1], v[2], v[3]),
        _ => Color::rgb(1.0, 0.86, 0.2),
    }
}

fn opacity_of(annot: &Dict, subtype: &str) -> f32 {
    if let Some(v) = annot.get("CA").and_then(|o| o.as_f64()) {
        if (0.0..=1.0).contains(&v) {
            return v as f32;
        }
    }
    // Highlights are meant to tint the text underneath, not hide it.
    if subtype == "Highlight" {
        0.45
    } else {
        1.0
    }
}

fn border_width(annot: &Dict) -> f64 {
    if let Some(bs) = annot.get("BS").and_then(|o| o.as_dict()) {
        if let Some(w) = bs.get("W").and_then(|o| o.as_f64()) {
            return w.max(0.0);
        }
    }
    if let Some(border) = annot.get("Border").and_then(|o| o.as_array()) {
        if let Some(w) = border.get(2).and_then(|o| o.as_f64()) {
            return w.max(0.0);
        }
    }
    2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::Object;

    fn quad_dict() -> Dict {
        let mut d = Dict::new();
        d.insert("Subtype".into(), Object::name("Highlight"));
        d.insert(
            "QuadPoints".into(),
            Object::Array(
                [100.0, 700.0, 200.0, 700.0, 100.0, 720.0, 200.0, 720.0]
                    .iter()
                    .map(|v| Object::Real(*v))
                    .collect(),
            ),
        );
        d.insert("C".into(), Object::Array(vec![Object::Real(1.0), Object::Real(1.0), Object::Int(0)]));
        d
    }

    #[test]
    fn quads_are_read_and_boxed() {
        let d = quad_dict();
        let q = quads(&d);
        assert_eq!(q.len(), 1);
        let (x0, _y0, x1, y1) = quad_bbox(q[0]);
        assert!((x0 - 100.0).abs() < 1e-6);
        assert!((x1 - 200.0).abs() < 1e-6);
        assert!((y1 - 720.0).abs() < 1e-6);
    }

    #[test]
    fn quad_falls_back_to_the_rect() {
        let mut d = Dict::new();
        d.insert(
            "Rect".into(),
            Object::Array(vec![
                Object::Int(10),
                Object::Int(20),
                Object::Int(30),
                Object::Int(40),
            ]),
        );
        assert_eq!(quads(&d).len(), 1);
    }

    #[test]
    fn colours_convert() {
        let doc = any_doc();
        let c = color_of(
            &doc,
            Some(&Object::Array(vec![Object::Real(0.2), Object::Real(0.4), Object::Real(0.6)])),
        );
        assert!((c.r - 0.2).abs() < 0.01);
        let g = color_of(&doc, Some(&Object::Array(vec![Object::Real(0.5)])));
        assert!((g.r - 0.5).abs() < 0.01);
    }

    fn any_doc() -> acroforge_cos::Document {
        use acroforge_cos::{PdfBuilder, Ref};
        let mut b = PdfBuilder::new();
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
        let _ = Ref::new(0, 0);
        acroforge_cos::Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn opacity_defaults_for_highlights() {
        let d = quad_dict();
        assert!((opacity_of(&d, "Highlight") - 0.45).abs() < 1e-6);
        assert!((opacity_of(&d, "Square") - 1.0).abs() < 1e-6);
    }

    #[test]
    fn empty_and_invalid_color_arrays_are_safe() {
        let doc = any_doc();
        let empty = color_of(&doc, Some(&Object::Array(Vec::new())));
        assert_eq!(empty.a, 0.0);
        let two = color_of(&doc, Some(&Object::Array(vec![Object::Int(0), Object::Int(1)])));
        assert_eq!(two.a, 1.0);
    }

    #[test]
    fn squiggly_terminates_on_huge_coordinates() {
        let mut path = Path::new();
        let base = Matrix::identity();
        squiggly_path(&mut path, 1e20, 0.0, 1e20 + 1e6, 1.0, &base);
        assert!(path.segs.len() <= MAX_SQUIGGLY_SEGS + 2);
    }

    #[test]
    fn appearance_stream_respects_as_state() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let off = b.add(Object::Stream(Stream::new(Dict::new(), b"off".to_vec())));
        let yes = b.add(Object::Stream(Stream::new(Dict::new(), b"yes".to_vec())));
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
        let doc = acroforge_cos::Document::from_bytes(b.finish().unwrap()).unwrap();
        let mut states = Dict::new();
        states.insert("Off".into(), Object::Ref(off));
        states.insert("Yes".into(), Object::Ref(yes));
        let mut ap = Dict::new();
        ap.insert("N".into(), Object::Dict(states));

        let picked_off = appearance_stream(&doc, &ap, Some("Off")).unwrap();
        assert_eq!(picked_off.raw, b"off");
        assert!(appearance_stream(&doc, &ap, Some("Missing")).is_none());
        let picked_default = appearance_stream(&doc, &ap, None).unwrap();
        assert_eq!(picked_default.raw, b"yes");
    }

    #[test]
    fn quad_path_keeps_diagonal_perimeter() {
        let q = [0.0, 0.0, 10.0, 10.0, 1.0, -1.0, 11.0, 9.0];
        let p = quad_path(q, &Matrix::identity());
        assert_eq!(
            p.segs,
            vec![
                crate::geom::PathSeg::MoveTo(0.0, 0.0),
                crate::geom::PathSeg::LineTo(10.0, 10.0),
                crate::geom::PathSeg::LineTo(11.0, 9.0),
                crate::geom::PathSeg::LineTo(1.0, -1.0),
                crate::geom::PathSeg::Close,
            ]
        );
    }
}
