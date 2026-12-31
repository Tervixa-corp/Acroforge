//! Reading the page tree.
//!
//! PDF pages inherit `Resources`, `MediaBox`, `CropBox` and `Rotate` from their
//! `/Pages` ancestors. Structural operations must materialise those values,
//! otherwise a page moved to another document loses its resources.

use std::collections::HashSet;

use acroforge_cos::{Dict, Document, Error, Object, Ref, Result};

/// A rectangle as `[x0, y0, x1, y1]` in PDF user-space units.
pub type Rect = [f64; 4];

/// Keys that a page inherits from its ancestors (ISO 32000-1, Table 30).
const INHERITABLE: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];

/// One page in the tree.
#[derive(Clone, Debug)]
pub struct PageNode {
    /// The indirect reference, when the page is an indirect object.
    pub r: Option<Ref>,
    /// The page dictionary as stored.
    pub dict: Dict,
    /// Inherited values copied from ancestors, keyed by attribute.
    pub inherited: Dict,
}

impl PageNode {
    /// Look a key up on the page, falling back to inherited values.
    pub fn effective(&self, key: &str) -> Option<&Object> {
        self.dict.get(key).or_else(|| self.inherited.get(key))
    }

    /// The effective media box, defaulting to US Letter.
    pub fn media_box(&self) -> Rect {
        self.effective("MediaBox")
            .and_then(rect_of)
            .unwrap_or([0.0, 0.0, 612.0, 792.0])
    }

    /// The effective crop box, defaulting to the media box.
    pub fn crop_box(&self) -> Rect {
        let media = self.media_box();
        self.effective("CropBox")
            .and_then(rect_of)
            .map(|r| intersect(r, media))
            .unwrap_or(media)
    }

    /// The rotation from the page itself, or the inherited value.
    pub fn rotate(&self) -> i32 {
        self.effective("Rotate")
            .and_then(|o| o.as_i64())
            .map(|v| normalize(v as i32))
            .unwrap_or(0)
    }

    /// Rotation contributed by ancestors only.
    pub fn inherited_rotate(&self) -> i32 {
        self.inherited
            .get("Rotate")
            .and_then(|o| o.as_i64())
            .map(|v| normalize(v as i32))
            .unwrap_or(0)
    }

    /// Page width and height in points, after rotation.
    pub fn size(&self) -> (f64, f64) {
        let r = self.crop_box();
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        match self.rotate() {
            90 | 270 => (h.abs(), w.abs()),
            _ => (w.abs(), h.abs()),
        }
    }

    /// Width and height in points before rotation.
    pub fn unrotated_size(&self) -> (f64, f64) {
        let r = self.crop_box();
        ((r[2] - r[0]).abs(), (r[3] - r[1]).abs())
    }

    /// The annotation array, if any.
    pub fn annots(&self) -> Vec<Object> {
        self.dict
            .get("Annots")
            .and_then(|o| o.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default()
    }
}

fn normalize(angle: i32) -> i32 {
    let a = angle % 360;
    if a < 0 {
        a + 360
    } else {
        a
    }
}

/// Convert an object to a normalised rectangle.
pub fn rect_of(obj: &Object) -> Option<Rect> {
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

fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    if x1 <= x0 || y1 <= y0 {
        a
    } else {
        [x0, y0, x1, y1]
    }
}

/// Walk the page tree and return every page in document order.
pub fn collect_pages(doc: &Document) -> Result<Vec<PageNode>> {
    let Some(root) = doc.catalog_ref() else {
        return Err(Error::MissingObject(0));
    };
    let catalog = doc.get_ref(root)?;
    let Some(pages_obj) = catalog.get("Pages") else {
        return Err(Error::Filter("catalog has no /Pages entry".into()));
    };
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    walk(
        doc,
        pages_obj,
        &Dict::new(),
        &mut out,
        &mut visited,
        0,
    )?;
    Ok(out)
}

fn walk(
    doc: &Document,
    node_obj: &Object,
    inherited: &Dict,
    out: &mut Vec<PageNode>,
    visited: &mut HashSet<u32>,
    depth: usize,
) -> Result<()> {
    if depth > 64 || out.len() > 200_000 {
        return Ok(());
    }
    let (node_ref, dict) = match node_obj {
        Object::Ref(r) => {
            if !visited.insert(r.num) {
                return Ok(());
            }
            let obj = doc.get_ref(*r)?;
            let Some(d) = obj.as_dict() else { return Ok(()) };
            (Some(*r), d.clone())
        }
        Object::Dict(d) => (None, d.clone()),
        _ => return Ok(()),
    };

    // Accumulate inheritable attributes on the way down.
    let mut inherited = inherited.clone();
    for key in INHERITABLE {
        if let Some(v) = dict.get(key) {
            inherited.insert(key.to_string(), v.clone());
        }
    }

    let kind = dict.get("Type").and_then(|o| o.as_name()).unwrap_or("");
    let has_kids = dict.contains_key("Kids");
    if kind == "Pages" || (has_kids && kind != "Page") {
        if let Some(kids) = dict.get("Kids").and_then(|o| o.as_array()) {
            for kid in kids {
                walk(doc, kid, &inherited, out, visited, depth + 1)?;
            }
        }
        return Ok(());
    }

    // Keep the page's own keys intact (including MediaBox/Resources/CropBox/Rotate)
    // so callers that clone `node.dict` for incremental updates never drop them.
    let local = dict;
    let inherited_only = inherited
        .into_iter()
        .filter(|(k, _)| !local.contains_key(k))
        .collect();
    out.push(PageNode {
        r: node_ref,
        dict: local,
        inherited: inherited_only,
    });
    Ok(())
}

/// Size of a page in points, after rotation.
pub fn page_size(doc: &Document, index: usize) -> Option<(f64, f64)> {
    let pages = collect_pages(doc).ok()?;
    pages.get(index).map(|p| p.size())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf_with_pages() -> Vec<u8> {
        let mut b = acroforge_cos::PdfBuilder::new();
        let pages_ref = b.next_number();
        let mut kids = Vec::new();
        for i in 0..3 {
            let contents = b.add_stream(Dict::new(), format!("0 0 m {i} 0 l S").into_bytes());
            let p = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
                ("MediaBox", Object::Array(vec![
                    Object::Int(0), Object::Int(0), Object::Int(400), Object::Int(600),
                ])),
                ("Contents", Object::Ref(contents)),
            ]));
            kids.push(Object::Ref(p));
        }
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(3)),
            ("Resources", Object::dict([("ProcSet", Object::Array(vec![Object::name("PDF")]))])),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        b.finish().unwrap()
    }

    #[test]
    fn walks_three_pages_in_order() {
        let doc = Document::from_bytes(pdf_with_pages()).unwrap();
        let pages = collect_pages(&doc).unwrap();
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].size(), (400.0, 600.0));
        assert!(pages[0].effective("Resources").is_some());
    }

    #[test]
    fn rectangle_is_normalised() {
        let o = Object::Array(vec![
            Object::Int(100), Object::Int(200), Object::Int(10), Object::Int(20),
        ]);
        assert_eq!(rect_of(&o), Some([10.0, 20.0, 100.0, 200.0]));
    }

    #[test]
    fn rotation_swaps_size() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let pages_ref = b.next_number();
        let p = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
            ("MediaBox", Object::Array(vec![
                Object::Int(0), Object::Int(0), Object::Int(400), Object::Int(600),
            ])),
            ("Rotate", Object::Int(90)),
        ]));
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![Object::Ref(p)])),
            ("Count", Object::Int(1)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let pages = collect_pages(&doc).unwrap();
        assert_eq!(pages[0].size(), (600.0, 400.0));
        assert_eq!(pages[0].rotate(), 90);
    }
}
