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
    /// Inherited values copied from ancestors (before this leaf page), keyed by attribute.
    pub inherited: Dict,
    /// Pre-resolved geometry and annotation attributes populated by [`collect_pages`].
    resolved_media_box: Option<Rect>,
    resolved_crop_box: Option<Rect>,
    resolved_trim_box: Option<Rect>,
    resolved_rotate: Option<i32>,
    resolved_inherited_rotate: Option<i32>,
    resolved_user_unit: Option<f64>,
    resolved_annots: Option<Vec<Object>>,
}

impl PageNode {
    /// Look a key up on the page, falling back to inherited values.
    pub fn effective(&self, key: &str) -> Option<&Object> {
        self.dict.get(key).or_else(|| self.inherited.get(key))
    }

    /// The effective media box in raw user-space units, defaulting to US Letter.
    pub fn media_box(&self) -> Rect {
        self.resolved_media_box
            .or_else(|| self.effective("MediaBox").and_then(rect_of))
            .unwrap_or([0.0, 0.0, 612.0, 792.0])
    }

    /// The effective crop box in raw user-space units, clipped to the media box.
    pub fn crop_box(&self) -> Rect {
        let media = self.media_box();
        let raw_crop = self
            .resolved_crop_box
            .or_else(|| self.effective("CropBox").and_then(rect_of));
        clip_crop_to_media(media, raw_crop)
    }

    /// The page's explicit trim box in raw user-space units, falling back to the crop box.
    pub fn trim_box(&self) -> Rect {
        self.resolved_trim_box
            .or_else(|| self.dict.get("TrimBox").and_then(rect_of))
            .unwrap_or_else(|| self.crop_box())
    }

    /// The rotation from the page itself, or the inherited value.
    pub fn rotate(&self) -> i32 {
        self.resolved_rotate
            .or_else(|| {
                self.effective("Rotate")
                    .and_then(|o| o.as_i64())
                    .map(|v| normalize_i64(v))
            })
            .unwrap_or(0)
    }

    /// Rotation contributed by ancestors only.
    pub fn inherited_rotate(&self) -> i32 {
        self.resolved_inherited_rotate
            .or_else(|| {
                self.inherited
                    .get("Rotate")
                    .and_then(|o| o.as_i64())
                    .map(|v| normalize_i64(v))
            })
            .unwrap_or(0)
    }

    /// The page's `/UserUnit` scale factor (ISO 32000-1 Table 30; NOT inherited).
    ///
    /// Defaults to `1.0` when absent, non-finite, or non-positive.
    pub fn user_unit(&self) -> f64 {
        self.resolved_user_unit
            .or_else(|| {
                self.dict
                    .get("UserUnit")
                    .and_then(|o| o.as_f64())
                    .filter(|&v| v.is_finite() && v > 0.0)
            })
            .unwrap_or(1.0)
    }

    /// Page width and height in points, after rotation and `/UserUnit` scaling.
    pub fn size(&self) -> (f64, f64) {
        let (w, h) = self.unrotated_size();
        match self.rotate() {
            90 | 270 => (h, w),
            _ => (w, h),
        }
    }

    /// Width and height in points before rotation, scaled by `/UserUnit`.
    pub fn unrotated_size(&self) -> (f64, f64) {
        let r = self.crop_box();
        let u = self.user_unit();
        ((r[2] - r[0]).abs() * u, (r[3] - r[1]).abs() * u)
    }

    /// The annotation array, if any (resolved during [`collect_pages`]).
    pub fn annots(&self) -> Vec<Object> {
        self.resolved_annots.clone().unwrap_or_else(|| {
            self.dict
                .get("Annots")
                .and_then(|o| o.as_array())
                .map(|a| a.to_vec())
                .unwrap_or_default()
        })
    }

    /// Document-aware annotation array lookup, resolving indirect `/Annots`.
    pub fn annots_of(&self, doc: &Document) -> Vec<Object> {
        self.dict
            .get("Annots")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_array().map(|a| a.to_vec()))
            .unwrap_or_default()
    }
}

fn normalize_i64(angle: i64) -> i32 {
    angle.rem_euclid(360) as i32
}

/// Convert an object to a normalised rectangle.
pub fn rect_of(obj: &Object) -> Option<Rect> {
    let arr = obj.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let v: Vec<f64> = arr.iter().take(4).filter_map(|o| o.as_f64()).collect();
    if v.len() < 4 || !v.iter().all(|x| x.is_finite()) {
        return None;
    }
    Some([
        v[0].min(v[2]),
        v[1].min(v[3]),
        v[0].max(v[2]),
        v[1].max(v[3]),
    ])
}

fn resolve_rect(doc: &Document, obj: &Object) -> Option<Rect> {
    let resolved = doc.resolve(obj);
    let arr = resolved.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let mut v = [0.0f64; 4];
    for (slot, item) in v.iter_mut().zip(arr.iter().take(4)) {
        let num = doc.resolve(item).as_f64()?;
        if !num.is_finite() {
            return None;
        }
        *slot = num;
    }
    Some([
        v[0].min(v[2]),
        v[1].min(v[3]),
        v[0].max(v[2]),
        v[1].max(v[3]),
    ])
}

fn resolve_rotate(doc: &Document, obj: &Object) -> Option<i32> {
    doc.resolve(obj).as_i64().map(normalize_i64)
}

/// Clip an optional `CropBox` strictly inside `media` (`MediaBox`).
///
/// If `crop` is `None` or completely disjoint from `media`, returns `media`
/// (ISO 32000-1 §14.11.2.1).
pub fn clip_crop_to_media(media: Rect, crop: Option<Rect>) -> Rect {
    let Some(c) = crop else {
        return media;
    };
    let x0 = c[0].max(media[0]);
    let y0 = c[1].max(media[1]);
    let x1 = c[2].min(media[2]);
    let y1 = c[3].min(media[3]);
    if x1 <= x0 || y1 <= y0 {
        media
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
    if depth > 64 {
        return Err(Error::Unsupported(
            "page tree exceeds maximum nesting depth of 64".into(),
        ));
    }
    if out.len() > 200_000 {
        return Err(Error::Unsupported(
            "page tree exceeds maximum of 200,000 pages".into(),
        ));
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

    // Keep ancestor values separate from the leaf page's own keys.
    let parent_inherited = inherited.clone();
    let mut next_inherited = inherited.clone();
    for key in INHERITABLE {
        if let Some(v) = dict.get(key) {
            next_inherited.insert(key.to_string(), v.clone());
        }
    }

    let kind = dict.get("Type").and_then(|o| o.as_name()).unwrap_or("");
    let has_kids = dict.contains_key("Kids");
    if kind == "Pages" || (has_kids && kind != "Page") {
        if let Some(kids_obj) = dict.get("Kids") {
            let resolved_kids = doc.resolve(kids_obj);
            if let Some(kids) = resolved_kids.as_array() {
                for kid in kids {
                    walk(doc, kid, &next_inherited, out, visited, depth + 1)?;
                }
            }
        }
        return Ok(());
    }

    if out.len() >= 200_000 {
        return Err(Error::Unsupported(
            "page tree exceeds maximum of 200,000 pages".into(),
        ));
    }

    // Resolve geometry, rotation, UserUnit and annotations once up front while
    // keeping `dict` and `inherited` verbatim for callers that write updates.
    let effective_media = dict.get("MediaBox").or_else(|| parent_inherited.get("MediaBox"));
    let effective_crop = dict.get("CropBox").or_else(|| parent_inherited.get("CropBox"));
    let effective_rotate = dict.get("Rotate").or_else(|| parent_inherited.get("Rotate"));
    let resolved_media_box = effective_media.and_then(|o| resolve_rect(doc, o));
    let resolved_crop_box = effective_crop.and_then(|o| resolve_rect(doc, o));
    let resolved_trim_box = dict.get("TrimBox").and_then(|o| resolve_rect(doc, o));
    let resolved_rotate = effective_rotate.and_then(|o| resolve_rotate(doc, o));
    let resolved_inherited_rotate = parent_inherited
        .get("Rotate")
        .and_then(|o| resolve_rotate(doc, o));
    let resolved_user_unit = dict
        .get("UserUnit")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_f64())
        .filter(|&v| v.is_finite() && v > 0.0);
    let resolved_annots = dict
        .get("Annots")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()));

    out.push(PageNode {
        r: node_ref,
        dict,
        inherited: parent_inherited,
        resolved_media_box,
        resolved_crop_box,
        resolved_trim_box,
        resolved_rotate,
        resolved_inherited_rotate,
        resolved_user_unit,
        resolved_annots,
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

    #[test]
    fn resolves_indirect_geometry_and_annots() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let mb = b.add(Object::Array(vec![
            Object::Int(0),
            Object::Int(0),
            Object::Int(400),
            Object::Int(600),
        ]));
        let cb = b.add(Object::Array(vec![
            Object::Int(10),
            Object::Int(20),
            Object::Int(310),
            Object::Int(520),
        ]));
        let rot = b.add(Object::Int(90));
        let annot = b.add(Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Text")),
        ]));
        let annots = b.add(Object::Array(vec![Object::Ref(annot)]));
        let pages_num = b.next_number();
        let p = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(Ref::new(pages_num, 0))),
            ("MediaBox", Object::Ref(mb)),
            ("CropBox", Object::Ref(cb)),
            ("Rotate", Object::Ref(rot)),
            ("Annots", Object::Ref(annots)),
            ("UserUnit", Object::Real(2.0)),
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
        let page = &collect_pages(&doc).unwrap()[0];
        assert_eq!(page.media_box(), [0.0, 0.0, 400.0, 600.0]);
        assert_eq!(page.crop_box(), [10.0, 20.0, 310.0, 520.0]);
        assert_eq!(page.rotate(), 90);
        assert_eq!(page.user_unit(), 2.0);
        assert_eq!(page.unrotated_size(), (600.0, 1000.0));
        assert_eq!(page.size(), (1000.0, 600.0));
        assert_eq!(page.annots().len(), 1);
        assert_eq!(page.annots_of(&doc).len(), 1);
    }

    #[test]
    fn preserves_ancestor_rotate_when_leaf_overrides() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let pages_ref = Ref::new(b.next_number(), 0);
        b.insert(pages_ref, Object::Null);
        let p = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Int(400),
                    Object::Int(600),
                ]),
            ),
            ("Rotate", Object::Int(180)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(p)])),
                ("Count", Object::Int(1)),
                ("Rotate", Object::Int(90)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let page = &collect_pages(&doc).unwrap()[0];
        assert_eq!(page.rotate(), 180);
        assert_eq!(page.inherited_rotate(), 90);
    }

    #[test]
    fn page_tree_depth_limit_returns_error() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let leaf = b.add(Object::dict([
            ("Type", Object::name("Page")),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Int(0),
                    Object::Int(0),
                    Object::Int(200),
                    Object::Int(200),
                ]),
            ),
        ]));
        let mut child = leaf;
        for _ in 0..66 {
            child = b.add(Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(child)])),
                ("Count", Object::Int(1)),
            ]));
        }
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(child)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        assert!(collect_pages(&doc).is_err());
    }
}
