//! The page tree: inheritance, page geometry and content-stream assembly.

use std::collections::HashSet;

use acroforge_cos::object::{Dict, Object, Ref};
use acroforge_cos::{decode_stream, Document};

use crate::error::{Error, Result};

const MAX_CONTENT_DEPTH: usize = 32;
const MAX_CONTENT_STREAMS: usize = 4_096;

/// One page, with every inheritable attribute already resolved.
#[derive(Clone, Debug)]
pub struct PageInfo {
    pub number: usize,
    pub object: Ref,
    /// Effective crop box, `[x0, y0, x1, y1]` in points.
    pub crop_box: [f64; 4],
    pub media_box: [f64; 4],
    /// `/Rotate`, normalised to `0..360` in multiples of 90.
    pub rotate: i32,
    pub resources: Object,
    /// Decoded and concatenated content streams.
    pub content: Vec<u8>,
    pub user_unit: f64,
}

impl PageInfo {
    /// Width of the visible area after rotation, in points.
    pub fn display_width(&self) -> f64 {
        let (w, h) = self.unrotated_size();
        if matches!(self.normalized_rotation(), 90 | 270) {
            h
        } else {
            w
        }
    }

    pub fn display_height(&self) -> f64 {
        let (w, h) = self.unrotated_size();
        if matches!(self.normalized_rotation(), 90 | 270) {
            w
        } else {
            h
        }
    }

    fn effective_user_unit(&self) -> f64 {
        if self.user_unit.is_finite() && self.user_unit > 0.0 {
            self.user_unit
        } else {
            1.0
        }
    }

    fn unrotated_size(&self) -> (f64, f64) {
        let b = self.crop_box;
        let u = self.effective_user_unit();
        ((b[2] - b[0]).abs() * u, (b[3] - b[1]).abs() * u)
    }

    /// Rotation in degrees normalised into `0..360`.
    pub fn normalized_rotation(&self) -> i32 {
        ((self.rotate % 360) + 360) % 360
    }

    /// Transform from page space to device space at `scale`, following the
    /// `/Rotate` entry (which specifies clockwise display rotation).
    pub fn base_matrix(&self, scale: f64) -> crate::matrix::Matrix {
        use crate::matrix::Matrix;
        let [x0, y0, x1, y1] = self.crop_box;
        let s = scale * self.effective_user_unit();
        match self.normalized_rotation() {
            90 => Matrix::new(0.0, s, s, 0.0, -s * y0, -s * x0),
            180 => Matrix::new(-s, 0.0, 0.0, s, s * x1, -s * y0),
            270 => Matrix::new(0.0, -s, -s, 0.0, s * y1, s * x1),
            _ => Matrix::new(s, 0.0, 0.0, -s, -s * x0, s * y1),
        }
    }
}

fn intersect_boxes(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let out = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    if out[2] - out[0] < 1.0 || out[3] - out[1] < 1.0 {
        None
    } else {
        Some(out)
    }
}

fn box_from(obj: Option<Object>) -> Option<[f64; 4]> {
    let arr = obj.as_ref()?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let mut out = [0f64; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = arr[i].as_f64()?;
    }
    // Normalise so x0 < x1 and y0 < y1.
    if out[0] > out[2] {
        out.swap(0, 2);
    }
    if out[1] > out[3] {
        out.swap(1, 3);
    }
    if out[2] - out[0] < 1.0 || out[3] - out[1] < 1.0 {
        return None;
    }
    Some(out)
}

/// Walk the page tree and return every page in document order.
pub fn pages(doc: &Document) -> Result<Vec<PageInfo>> {
    let mut out = Vec::new();
    let root = doc
        .catalog_ref()
        .ok_or_else(|| Error::Cos(acroforge_cos::Error::Unsupported("no /Root".into())))?;
    let catalog = doc.get_ref(root)?;
    let pages_obj = catalog
        .get("Pages")
        .cloned()
        .unwrap_or_else(|| Object::Ref(root));

    let mut inherited = Dict::new();
    let mut guard = 0usize;
    walk(doc, &pages_obj, &mut inherited, &mut out, &mut guard, 0);

    // Damaged files sometimes lose the page tree; fall back to a scan.
    if out.is_empty() {
        for (num, _) in doc.xref_entries() {
            if let Ok(obj) = doc.get_ref(Ref::new(*num, 0)) {
                if obj.get("Type").and_then(|t| t.as_name()) == Some("Page") {
                    let mut inh = Dict::new();
                    if let Some(p) = obj.get("Parent") {
                        let parent = doc.resolve(p);
                        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
                            if let Some(v) = parent.get(key) {
                                inh.insert(key.to_string(), v.clone());
                            }
                        }
                    }
                    // Leaf attributes override inherited parent attributes.
                    for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
                        if let Some(v) = obj.get(key) {
                            inh.insert(key.to_string(), v.clone());
                        }
                    }
                    let mut tmp = Vec::new();
                    let mut g = 0usize;
                    let r = Ref::new(*num, 0);
                    if let Some(page) = build_page(doc, &r, &inh, &mut tmp, &mut g) {
                        out.push(page);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        return Err(Error::NoPages);
    }
    for (i, p) in out.iter_mut().enumerate() {
        p.number = i + 1;
    }
    Ok(out)
}

fn walk(
    doc: &Document,
    node: &Object,
    inherited: &mut Dict,
    out: &mut Vec<PageInfo>,
    guard: &mut usize,
    depth: usize,
) {
    *guard += 1;
    if *guard > 200_000 || depth > 64 || out.len() > 50_000 {
        return;
    }
    let resolved = doc.resolve(node);
    let Some(dict) = resolved.as_dict() else {
        return;
    };

    let node_type = dict.get("Type").and_then(|t| t.as_name()).unwrap_or("");
    if node_type != "Page" && dict.contains_key("Kids") {
        let mut child_inherited = inherited.clone();
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if let Some(v) = dict.get(key) {
                child_inherited.insert(key.to_string(), v.clone());
            }
        }
        if let Some(kids) = dict.get("Kids").and_then(|k| k.as_array()) {
            for kid in kids {
                walk(doc, kid, &mut child_inherited, out, guard, depth + 1);
            }
        }
        return;
    }

    // A leaf page: fill in whatever the parents provided.
    let mut page_inherited = inherited.clone();
    for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
        if let Some(v) = dict.get(key) {
            page_inherited.insert(key.to_string(), v.clone());
        }
    }
    let r = match node {
        Object::Ref(r) => *r,
        _ => return,
    };
    if let Some(page) = build_page(doc, &r, &page_inherited, out, guard) {
        out.push(page);
    }
}

fn build_page(
    doc: &Document,
    r: &Ref,
    inherited: &Dict,
    _out: &mut Vec<PageInfo>,
    _guard: &mut usize,
) -> Option<PageInfo> {
    let Ok(obj) = doc.get_ref(*r) else { return None };
    let dict = obj.as_dict()?;

    let media = box_from(inherited.get("MediaBox").map(|o| doc.resolve(o)))
        .or_else(|| box_from(dict.get("MediaBox").map(|o| doc.resolve(o))))
        .unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let crop = box_from(inherited.get("CropBox").map(|o| doc.resolve(o)))
        .and_then(|c| intersect_boxes(c, media))
        .unwrap_or(media);

    let rotate = inherited
        .get("Rotate")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_i64())
        .unwrap_or(0) as i32;

    let resources = inherited
        .get("Resources")
        .cloned()
        .or_else(|| dict.get("Resources").cloned())
        .unwrap_or(Object::Null);

    let user_unit = dict
        .get("UserUnit")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);

    let content = load_content(doc, dict.get("Contents"));

    Some(PageInfo {
        number: 0,
        object: *r,
        crop_box: crop,
        media_box: media,
        rotate,
        resources,
        content,
        user_unit,
    })
}

/// `/Contents` may be one stream or an array of streams.
fn load_content(doc: &Document, contents: Option<&Object>) -> Vec<u8> {
    let mut out = Vec::new();
    let Some(contents) = contents else {
        return out;
    };
    let mut visited = HashSet::new();
    let mut count = 0usize;
    append_stream(doc, contents, &mut out, &mut visited, 0, &mut count);
    out
}

fn append_stream(
    doc: &Document,
    obj: &Object,
    out: &mut Vec<u8>,
    visited: &mut HashSet<Ref>,
    depth: usize,
    count: &mut usize,
) {
    if depth > MAX_CONTENT_DEPTH || *count >= MAX_CONTENT_STREAMS {
        return;
    }
    let inserted = match obj {
        Object::Ref(r) => {
            if !visited.insert(*r) {
                return;
            }
            Some(*r)
        }
        _ => None,
    };
    match doc.resolve(obj) {
        Object::Stream(s) => {
            *count += 1;
            match decode_stream(&s) {
                Ok(bytes) => out.extend_from_slice(&bytes),
                Err(_) => {
                    // Undecodable content still contributes its raw bytes;
                    // the interpreter skips what it cannot tokenise.
                    out.extend_from_slice(&s.raw);
                }
            }
            // Separate concatenated streams so operators do not fuse.
            out.push(b'\n');
        }
        Object::Array(items) => {
            for item in items {
                append_stream(doc, &item, out, visited, depth + 1, count);
                if *count >= MAX_CONTENT_STREAMS {
                    break;
                }
            }
        }
        _ => {}
    }
    if let Some(r) = inserted {
        visited.remove(&r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::PdfBuilder;

    fn page_info(crop_box: [f64; 4], rotate: i32, user_unit: f64) -> PageInfo {
        PageInfo {
            number: 1,
            object: Ref::new(1, 0),
            crop_box,
            media_box: crop_box,
            rotate,
            resources: Object::Null,
            content: Vec::new(),
            user_unit,
        }
    }

    #[test]
    fn rotate_270_maps_crop_box_into_positive_surface() {
        let p = page_info([0.0, 0.0, 612.0, 792.0], 270, 1.0);
        assert_eq!(p.display_width(), 792.0);
        assert_eq!(p.display_height(), 612.0);
        let m = p.base_matrix(1.0);
        let xs: Vec<f64> = [(0.0, 0.0), (612.0, 0.0), (0.0, 792.0), (612.0, 792.0)]
            .into_iter()
            .map(|(x, y)| m.apply(x, y).0)
            .collect();
        let ys: Vec<f64> = [(0.0, 0.0), (612.0, 0.0), (0.0, 792.0), (612.0, 792.0)]
            .into_iter()
            .map(|(x, y)| m.apply(x, y).1)
            .collect();
        assert!((xs.iter().cloned().fold(f64::INFINITY, f64::min) - 0.0).abs() < 1e-9);
        assert!((xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - 792.0).abs() < 1e-9);
        assert!((ys.iter().cloned().fold(f64::INFINITY, f64::min) - 0.0).abs() < 1e-9);
        assert!((ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - 612.0).abs() < 1e-9);
    }

    #[test]
    fn normalizes_rotation_for_display_dimensions() {
        let p = page_info([0.0, 0.0, 612.0, 792.0], 450, 1.0);
        assert_eq!(p.display_width(), 792.0);
        assert_eq!(p.display_height(), 612.0);
        let p_neg = page_info([0.0, 0.0, 612.0, 792.0], -90, 1.0);
        assert_eq!(p_neg.display_width(), 792.0);
        assert_eq!(p_neg.display_height(), 612.0);
    }

    #[test]
    fn user_unit_scales_display_size_and_matrix() {
        let p = page_info([0.0, 0.0, 100.0, 200.0], 0, 2.0);
        assert_eq!(p.display_width(), 200.0);
        assert_eq!(p.display_height(), 400.0);
        let (dx, dy) = p.base_matrix(1.0).apply(100.0, 0.0);
        assert!((dx - 200.0).abs() < 1e-9);
        assert!((dy - 400.0).abs() < 1e-9);
    }

    #[test]
    fn crop_box_intersects_media_box_and_cyclic_contents_stop() {
        let mut b = PdfBuilder::new();
        let cyclic = b.add(Object::Array(Vec::new()));
        b.set(cyclic, Object::Array(vec![Object::Ref(cyclic)]));
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(100), Object::Int(100)])),
            ("CropBox", Object::Array(vec![Object::Int(-10), Object::Int(-10), Object::Int(110), Object::Int(110)])),
            ("Contents", Object::Ref(cyclic)),
        ]));
        let pages_ref = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![Object::Ref(page)])),
            ("Count", Object::Int(1)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let list = pages(&doc).unwrap();
        assert_eq!(list[0].crop_box, [0.0, 0.0, 100.0, 100.0]);
        assert!(list[0].content.is_empty());
    }
}
