//! # acroforge-ops
//!
//! Structural page operations: read the page tree, then write a new document
//! whose object graph is consistent.
//!
//! Every operation here is *lossless at the object level*: pages are imported
//! with their resources, content streams and annotations, and shared resources
//! are deduplicated through a reference map, so a 500-page merge does not copy
//! a shared font 500 times.
//!
//! ```no_run
//! use acroforge_cos::Document;
//! use acroforge_ops::{assemble, Plan};
//!
//! let a = Document::open("a.pdf").unwrap();
//! let b = Document::open("b.pdf").unwrap();
//! let docs = [&a, &b];
//! let plan = Plan::all(&docs).unwrap();
//! std::fs::write("merged.pdf", assemble(&docs, &plan).unwrap()).unwrap();
//! ```

pub mod assemble;
pub mod enhance;
pub mod impose;
pub mod pages;

pub use assemble::{assemble, assemble_encrypted, assemble_unencrypted, Plan, PlacedPage};
pub use enhance::{
    add_background, add_bates_numbering, add_header_footer, add_printer_marks, add_watermark,
    apply_content_overlay, build_page_form_xobject, clip_rect_to_media, display_to_user,
    duplicate_page, insert_blank_page, next_obj_num, overlay_text, page_content_bytes,
    pdf_escape_ascii, reverse_pages, set_page_box, stamp_pdf_page, BatesOptions,
    HeaderFooterOptions, PageBox, PrinterMarksOptions, WatermarkOptions,
};
pub use impose::{
    booklet_pdf, n_up_pdf, poster_split_pdf, BookletOptions, NUpOptions, PosterOptions,
    SheetOrientation,
};
pub use pages::{clip_crop_to_media, collect_pages, page_size, rect_of, PageNode, Rect};

use acroforge_cos::{Document, Error, Object, Result};

/// Add `delta` degrees of rotation to one or more pages.
///
/// Unlike the other operations this one is *in place*: it emits an incremental
/// revision that rewrites only the affected page dictionaries, so the rest of
/// the file — including signatures and any object we do not understand — is
/// preserved byte for byte.
pub fn rotate_pages(doc: &Document, pages: &[usize], delta: i32) -> Result<Vec<u8>> {
    let nodes = collect_pages(doc)?;
    let mut w = enhance::incremental_writer_for(doc);
    let mut touched = 0;
    for &idx in pages {
        let Some(node) = nodes.get(idx) else { continue };
        let Some(r) = node.r else { continue };
        let mut dict = node.dict.clone();
        let current = node.rotate();
        let next = normalize_rotate(current + delta);
        if next == 0 {
            if node.inherited_rotate() != 0 {
                dict.insert("Rotate".into(), Object::Int(0));
            } else {
                dict.remove("Rotate");
            }
        } else {
            dict.insert("Rotate".into(), Object::Int(next as i64));
        }
        w.put(r.num, Object::Dict(dict));
        touched += 1;
    }
    if touched == 0 {
        return Err(Error::Unsupported("no pages to rotate".into()));
    }
    w.finish()
}

fn normalize_rotate(angle: i32) -> i32 {
    let a = angle % 360;
    if a < 0 {
        a + 360
    } else {
        a
    }
}

/// Delete the given page indices, rebuilding the page tree.
pub fn delete_pages(doc: &Document, pages: &[usize]) -> Result<Vec<u8>> {
    let plan = Plan::all_but(doc, pages)?;
    assemble(&[doc], &plan)
}

/// Keep only the given page indices, in the order supplied.
pub fn extract_pages(doc: &Document, pages: &[usize]) -> Result<Vec<u8>> {
    let n = collect_pages(doc)?.len();
    let mut plan = Plan::new();
    for &i in pages {
        if i < n {
            plan.push(PlacedPage::page(0, i));
        }
    }
    assemble(&[doc], &plan)
}

/// Reorder pages: `order` lists source indices in their new positions.
pub fn reorder_pages(doc: &Document, order: &[usize]) -> Result<Vec<u8>> {
    extract_pages(doc, order)
}

/// Move one page to a new position (0-based): the drag-and-drop gesture.
pub fn move_page(doc: &Document, from: usize, to: usize) -> Result<Vec<u8>> {
    let n = collect_pages(doc)?.len();
    if from >= n {
        return Err(Error::Unsupported(format!(
            "page {from} is out of range (document has {n} pages)"
        )));
    }
    let mut order: Vec<usize> = (0..n).collect();
    let page = order.remove(from);
    let to = to.min(order.len());
    order.insert(to, page);
    extract_pages(doc, &order)
}

/// Insert copies of pages from `insert` into `base` at position `at`.
pub fn insert_pages(
    base: &Document,
    at: usize,
    insert: &Document,
    insert_pages: &[usize],
) -> Result<Vec<u8>> {
    let base_count = collect_pages(base)?.len();
    let insert_count = collect_pages(insert)?.len();
    let at = at.min(base_count);
    let mut plan = Plan::new();
    for i in 0..base_count {
        if i == at {
            for &j in insert_pages {
                if j < insert_count {
                    plan.push(PlacedPage::page(1, j));
                }
            }
        }
        plan.push(PlacedPage::page(0, i));
    }
    // `at == base_count` appends after the last page.
    if at == base_count {
        for &j in insert_pages {
            if j < insert_count {
                plan.push(PlacedPage::page(1, j));
            }
        }
    }
    assemble(&[base, insert], &plan)
}

/// Replace one page with the pages of another document.
pub fn replace_page(
    base: &Document,
    page: usize,
    other: &Document,
    other_pages: &[usize],
) -> Result<Vec<u8>> {
    let base_count = collect_pages(base)?.len();
    if page >= base_count {
        return Err(Error::Unsupported(format!(
            "page {page} is out of range (document has {base_count} pages)"
        )));
    }
    let other_count = collect_pages(other)?.len();
    let mut plan = Plan::new();
    for i in 0..base_count {
        if i == page {
            for &j in other_pages {
                if j < other_count {
                    plan.push(PlacedPage::page(1, j));
                }
            }
        } else {
            plan.push(PlacedPage::page(0, i));
        }
    }
    assemble(&[base, other], &plan)
}

/// Append every page of one document to another.
pub fn append(base: &Document, other: &Document) -> Result<Vec<u8>> {
    let base_count = collect_pages(base)?.len();
    insert_pages(base, base_count, other, &(0..collect_pages(other)?.len()).collect::<Vec<_>>())
}

/// Set the crop box on one page. PDF units are 1/72 inch.
pub fn crop_page(doc: &Document, page: usize, rect: Rect) -> Result<Vec<u8>> {
    let n = collect_pages(doc)?.len();
    if page >= n {
        return Err(Error::Unsupported(format!("page {page} is out of range")));
    }
    let mut plan = Plan::new();
    for i in 0..n {
        let mut placed = PlacedPage::page(0, i);
        if i == page {
            placed.crop = Some(rect);
        }
        plan.push(placed);
    }
    assemble(&[doc], &plan)
}

/// Every page of every document, in order.
pub fn merge(many: &[&Document]) -> Result<Vec<u8>> {
    let plan = Plan::all(many)?;
    assemble(many, &plan)
}

/// Split into one document per page range: `(start, count)` pairs.
pub fn split_ranges(doc: &Document, ranges: &[(usize, usize)]) -> Result<Vec<Vec<u8>>> {
    let n = collect_pages(doc)?.len();
    let mut out = Vec::new();
    for &(start, count) in ranges {
        if start >= n || count == 0 {
            continue;
        }
        let mut plan = Plan::new();
        let end = start + count.min(n - start);
        for i in start..end {
            plan.push(PlacedPage::page(0, i));
        }
        out.push(assemble(&[doc], &plan)?);
    }
    Ok(out)
}

/// Split into documents of `every` pages each (Acrobat's "split by size" mode).
pub fn split_every(doc: &Document, every: usize) -> Result<Vec<Vec<u8>>> {
    let n = collect_pages(doc)?.len();
    let every = every.max(1);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < n {
        let count = every.min(n - start);
        ranges.push((start, count));
        start += count;
    }
    split_ranges(doc, &ranges)
}

/// Split at explicit break points: page indices that start a new file.
pub fn split_at(doc: &Document, starts: &[usize]) -> Result<Vec<Vec<u8>>> {
    let n = collect_pages(doc)?.len();
    let mut points: Vec<usize> = starts.iter().copied().filter(|&s| s < n).collect();
    points.sort_unstable();
    points.dedup();
    let mut ranges = Vec::new();
    let mut prev = 0usize;
    for &p in &points {
        if p > prev {
            ranges.push((prev, p - prev));
        }
        prev = p;
    }
    if prev < n {
        ranges.push((prev, n - prev));
    }
    split_ranges(doc, &ranges)
}

/// Page size in points after rotation, plus the rotation.
pub fn page_geometry(doc: &Document, index: usize) -> Option<(f64, f64, i32)> {
    let pages = collect_pages(doc).ok()?;
    let node = pages.get(index)?;
    let (w, h) = node.size();
    Some((w, h, node.rotate()))
}

#[cfg(test)]
mod tests {
    use acroforge_cos::{Dict, PdfBuilder, Ref};

    use super::*;

    fn three_page_doc() -> Document {
        let mut b = PdfBuilder::new();
        let pages_ref = b.next_number();
        let mut kids = Vec::new();
        for i in 0..3 {
            let contents = b.add_stream(Dict::new(), format!("BT (p{i}) Tj ET").into_bytes());
            let p = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Int(612),
                        Object::Int(792),
                    ]),
                ),
                ("Contents", Object::Ref(contents)),
            ]));
            kids.push(Object::Ref(p));
        }
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(3)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn rotate_preserves_the_original_bytes() {
        let doc = three_page_doc();
        let original = doc.raw_bytes().to_vec();
        let out = rotate_pages(&doc, &[0], 90).unwrap();
        // Incremental update: the original prefix is untouched.
        assert_eq!(&out[..original.len()], &original[..]);
        let again = Document::from_bytes(out).unwrap();
        assert_eq!(collect_pages(&again).unwrap()[0].rotate(), 90);
    }

    #[test]
    fn rotate_is_cumulative() {
        let doc = three_page_doc();
        let once = Document::from_bytes(rotate_pages(&doc, &[1], 90).unwrap()).unwrap();
        let twice = Document::from_bytes(rotate_pages(&once, &[1], 90).unwrap()).unwrap();
        assert_eq!(collect_pages(&twice).unwrap()[1].rotate(), 180);
        let thrice = Document::from_bytes(rotate_pages(&twice, &[1], 180).unwrap()).unwrap();
        assert_eq!(collect_pages(&thrice).unwrap()[1].rotate(), 0);
        assert_eq!(page_geometry(&thrice, 1).unwrap().2, 0);
    }

    #[test]
    fn move_page_reorders() {
        let doc = three_page_doc();
        let out = Document::from_bytes(move_page(&doc, 0, 2).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 3);
        // The first page's content stream now belongs to the last page.
        assert_eq!(page_geometry(&out, 2).unwrap().0, 612.0);
    }

    #[test]
    fn delete_and_extract() {
        let doc = three_page_doc();
        let out = Document::from_bytes(delete_pages(&doc, &[0, 2]).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 1);
        let out = Document::from_bytes(extract_pages(&doc, &[2, 0]).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 2);
    }

    #[test]
    fn insert_and_append() {
        let base = three_page_doc();
        let other = three_page_doc();
        let out = Document::from_bytes(insert_pages(&base, 1, &other, &[0]).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 4);
        let out = Document::from_bytes(append(&base, &other).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 6);
    }

    #[test]
    fn split_every_two() {
        let doc = three_page_doc();
        let parts = split_every(&doc, 2).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(collect_pages(&Document::from_bytes(parts[0].clone()).unwrap()).unwrap().len(), 2);
        assert_eq!(collect_pages(&Document::from_bytes(parts[1].clone()).unwrap()).unwrap().len(), 1);
    }

    #[test]
    fn split_at_break_points() {
        let doc = three_page_doc();
        let parts = split_at(&doc, &[1]).unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn out_of_range_page_is_an_error() {
        let doc = three_page_doc();
        assert!(move_page(&doc, 9, 0).is_err());
        assert!(crop_page(&doc, 9, [0.0, 0.0, 10.0, 10.0]).is_err());
    }

    #[test]
    fn rotate_keeps_explicit_zero_under_rotated_ancestor() {
        let mut b = PdfBuilder::new();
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
                    Object::Int(612),
                    Object::Int(792),
                ]),
            ),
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
        let rotated = Document::from_bytes(rotate_pages(&doc, &[0], 270).unwrap()).unwrap();
        let page = &collect_pages(&rotated).unwrap()[0];
        assert_eq!(page.rotate(), 0);
        assert_eq!(page.dict.get("Rotate").and_then(|o| o.as_i64()), Some(0));
    }

    #[test]
    fn split_ranges_clamps_huge_count_without_overflow() {
        let doc = three_page_doc();
        let parts = split_ranges(&doc, &[(1, usize::MAX)]).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(
            collect_pages(&Document::from_bytes(parts[0].clone()).unwrap())
                .unwrap()
                .len(),
            2
        );
    }
}
