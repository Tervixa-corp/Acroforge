//! The page tree: inheritance, page geometry and content-stream assembly.

use acroforge_cos::object::{Dict, Object, Ref, Stream};
use acroforge_cos::{decode_stream, Document};

use crate::error::{Error, Result};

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
        if self.rotate == 90 || self.rotate == 270 {
            h
        } else {
            w
        }
    }

    pub fn display_height(&self) -> f64 {
        let (w, h) = self.unrotated_size();
        if self.rotate == 90 || self.rotate == 270 {
            w
        } else {
            h
        }
    }

    fn unrotated_size(&self) -> (f64, f64) {
        let b = self.crop_box;
        ((b[2] - b[0]).abs(), (b[3] - b[1]).abs())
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
        let w = x1 - x0;
        let _ = w;
        let s = scale;
        match self.normalized_rotation() {
            90 => Matrix::new(0.0, s, s, 0.0, -s * y0, -s * x0),
            180 => Matrix::new(-s, 0.0, 0.0, s, s * x1, -s * y0),
            270 => Matrix::new(0.0, -s, -s, 0.0, s * x1, s * y1),
            _ => {
                let _ = w;
                Matrix::new(s, 0.0, 0.0, -s, -s * x0, s * y1)
            }
        }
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
    let crop = box_from(inherited.get("CropBox").map(|o| doc.resolve(o))).unwrap_or(media);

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
        .filter(|v| *v > 0.0)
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
    match contents {
        Object::Array(items) => {
            for item in items {
                append_stream(doc, item, &mut out);
            }
        }
        other => append_stream(doc, other, &mut out),
    }
    out
}

fn append_stream(doc: &Document, obj: &Object, out: &mut Vec<u8>) {
    match doc.resolve(obj) {
        Object::Stream(Stream { .. }) => {
            if let Object::Stream(s) = doc.resolve(obj) {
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
        }
        Object::Array(items) => {
            for item in items {
                append_stream(doc, &item, out);
            }
        }
        _ => {}
    }
}
