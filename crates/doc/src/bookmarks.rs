//! Bookmarks — the outline tree shown in the navigation panel.
//!
//! The outline is a doubly-linked tree of dictionaries hanging off
//! `/Outlines`. Reading it is a graph walk with a depth cap; writing it
//! pre-allocates one object number per item so `Prev`/`Next`/`Parent` can be
//! filled in before any dictionary is serialised.

use std::collections::HashSet;

use acroforge_cos::{
    encode_text_string, Dict, Document, Error, IncrementalWriter, Object, Ref, Result,
};

use crate::metadata::next_object_number;

/// One bookmark, with its children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    /// Zero-based page index, when the destination resolves to a page.
    pub page: Option<usize>,
    /// Whether the children are shown expanded.
    pub open: bool,
    pub children: Vec<Bookmark>,
}

impl Bookmark {
    pub fn new(title: impl Into<String>, page: Option<usize>) -> Bookmark {
        Bookmark {
            title: title.into(),
            page,
            open: true,
            children: Vec::new(),
        }
    }

    /// Depth-first list of `(depth, bookmark)` pairs, for a flat UI list.
    pub fn flatten(items: &[Bookmark]) -> Vec<(usize, &Bookmark)> {
        fn walk<'a>(items: &'a [Bookmark], depth: usize, out: &mut Vec<(usize, &'a Bookmark)>) {
            for item in items {
                out.push((depth, item));
                walk(&item.children, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(items, 0, &mut out);
        out
    }

    pub fn count(items: &[Bookmark]) -> usize {
        items
            .iter()
            .map(|b| 1 + Bookmark::count(&b.children))
            .sum()
    }
}

const MAX_DEPTH: usize = 32;

/// Read the outline tree.
pub fn read(doc: &Document, page_refs: &[Ref]) -> Vec<Bookmark> {
    let Some(catalog) = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())
    else {
        return Vec::new();
    };
    let Some(outlines) = catalog.get("Outlines").map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let Some(outlines) = outlines.as_dict() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    walk_level(doc, outlines.get("First"), page_refs, &mut seen, 0)
}

fn walk_level(
    doc: &Document,
    first: Option<&Object>,
    page_refs: &[Ref],
    seen: &mut HashSet<u32>,
    depth: usize,
) -> Vec<Bookmark> {
    let mut out = Vec::new();
    if depth >= MAX_DEPTH {
        return out;
    }
    // Identity matters here (the same object must not be visited twice), so
    // walk by reference rather than by resolved value.
    let mut next_ref = match first {
        Some(Object::Ref(r)) => Some(*r),
        _ => None,
    };
    while let Some(r) = next_ref {
        if !seen.insert(r.num) {
            break;
        }
        let Ok(obj) = doc.get_ref(r) else { break };
        let Some(item) = obj.as_dict() else { break };
        let title = item
            .get("Title")
            .and_then(|o| o.as_str_bytes())
            .map(acroforge_cos::decode_text_string)
            .unwrap_or_default();
        let open = item
            .get("Count")
            .and_then(|o| o.as_i64())
            .map(|c| c > 0)
            .unwrap_or(true);
        let children = walk_level(doc, item.get("First"), page_refs, seen, depth + 1);
        out.push(Bookmark {
            title,
            page: dest_page(doc, item, page_refs),
            open,
            children,
        });
        next_ref = match item.get("Next") {
            Some(Object::Ref(n)) => Some(*n),
            _ => None,
        };
    }
    out
}

/// Resolve an item's destination to a page index.
fn dest_page(doc: &Document, item: &Dict, page_refs: &[Ref]) -> Option<usize> {
    let dest = item
        .get("Dest")
        .map(|o| doc.resolve(o))
        .or_else(|| {
            let action = item.get("A").map(|o| doc.resolve(o))?;
            let action = action.as_dict()?;
            if action.get("S").and_then(|o| o.as_name())? != "GoTo" {
                return None;
            }
            action.get("D").map(|o| doc.resolve(o))
        })?;

    let dest = match dest {
        Object::Str(bytes) => {
            let name = acroforge_cos::decode_text_string(&bytes);
            lookup_named(doc, &name).map(|o| doc.resolve(&o))?
        }
        Object::Name(name) => lookup_named(doc, &name.0).map(|o| doc.resolve(&o))?,
        other => other,
    };

    let arr = dest.as_array()?;
    match arr.first()? {
        Object::Ref(r) if r.num != 0 => page_refs.iter().position(|p| p.num == r.num),
        Object::Int(i) => usize::try_from(*i).ok(),
        // A page object written inline: match on identity is impossible, so
        // fall back to the first page rather than dropping the bookmark.
        Object::Dict(_) => Some(0),
        _ => None,
    }
}

/// Look a name up in `/Dests` or the `/Names /Dests` tree.
fn lookup_named(doc: &Document, name: &str) -> Option<Object> {
    let catalog = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())?;

    if let Some(dests) = catalog.get("Dests").map(|o| doc.resolve(o)) {
        if let Some(d) = dests.as_dict() {
            let target = d.iter().find_map(|(k, v)| {
                if acroforge_cos::decode_text_string(k.as_bytes()) == name {
                    Some(v.clone())
                } else {
                    None
                }
            });
            if let Some(hit) = target {
                let hit = doc.resolve(&hit);
                // A named destination entry is either a destination array or a
                // dictionary holding one under `/D`.
                return Some(match hit.as_dict().and_then(|d| d.get("D")) {
                    Some(inner) => inner.clone(),
                    None => hit,
                });
            }
        }
    }

    let names = catalog.get("Names").map(|o| doc.resolve(o))?;
    let names = names.as_dict()?;
    let dests = names.get("Dests").map(|o| doc.resolve(o))?;
    let dests = dests.as_dict()?;
    let pairs = dests.get("Names").map(|o| doc.resolve(o))?;
    let pairs = pairs.as_array()?;
    for chunk in pairs.chunks(2) {
        if chunk.len() < 2 {
            break;
        }
        let key = chunk[0].as_str_bytes().map(acroforge_cos::decode_text_string);
        if key.as_deref() == Some(name) {
            let value = doc.resolve(&chunk[1]);
            return Some(match value.as_dict().and_then(|d| d.get("D")) {
                Some(inner) => inner.clone(),
                None => value,
            });
        }
    }
    None
}

/// Replace the whole outline tree.
pub fn write(doc: &Document, items: &[Bookmark], page_refs: &[Ref]) -> Result<Vec<u8>> {
    let catalog_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut catalog = doc
        .get_ref(catalog_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();

    let mut writer = IncrementalWriter::new(
        doc.raw_bytes(),
        doc.trailer(),
        next_object_number(doc),
    );

    if items.is_empty() {
        catalog.remove("Outlines");
        writer.put(catalog_ref.num, Object::Dict(catalog));
        return writer.finish();
    }

    let root = Ref::new(next_object_number(doc), 0);
    let mut next = root.num + 1;
    let (first, last, count) = emit(&mut writer, &mut next, items, root, page_refs);

    let mut root_dict = Dict::new();
    root_dict.insert("Type".into(), Object::name("Outlines"));
    if let Some(f) = first {
        root_dict.insert("First".into(), Object::Ref(f));
    }
    if let Some(l) = last {
        root_dict.insert("Last".into(), Object::Ref(l));
    }
    root_dict.insert("Count".into(), Object::Int(count as i64));
    writer.put(root.num, Object::Dict(root_dict));

    catalog.insert("Outlines".into(), Object::Ref(root));
    writer.put(catalog_ref.num, Object::Dict(catalog));
    writer.finish()
}

/// Append one bookmark at the top level.
pub fn add(
    doc: &Document,
    page_refs: &[Ref],
    title: &str,
    page: Option<usize>,
) -> Result<Vec<u8>> {
    let mut items = read(doc, page_refs);
    items.push(Bookmark::new(title, page));
    write(doc, &items, page_refs)
}

/// Serialise one sibling list and everything below it.
fn emit(
    writer: &mut IncrementalWriter<'_>,
    next: &mut u32,
    items: &[Bookmark],
    parent: Ref,
    page_refs: &[Ref],
) -> (Option<Ref>, Option<Ref>, usize) {
    let refs: Vec<Ref> = items
        .iter()
        .map(|_| {
            let r = Ref::new(*next, 0);
            *next += 1;
            r
        })
        .collect();

    let mut total = 0usize;
    for (i, item) in items.iter().enumerate() {
        let (first, last, children) = if item.children.is_empty() {
            (None, None, 0)
        } else {
            emit(writer, next, &item.children, refs[i], page_refs)
        };

        let mut d = Dict::new();
        d.insert(
            "Title".into(),
            Object::Str(encode_text_string(&item.title)),
        );
        d.insert("Parent".into(), Object::Ref(parent));
        if i > 0 {
            d.insert("Prev".into(), Object::Ref(refs[i - 1]));
        }
        if i + 1 < refs.len() {
            d.insert("Next".into(), Object::Ref(refs[i + 1]));
        }
        if let Some(f) = first {
            d.insert("First".into(), Object::Ref(f));
        }
        if let Some(l) = last {
            d.insert("Last".into(), Object::Ref(l));
        }
        if children > 0 {
            let signed = if item.open {
                children as i64
            } else {
                -(children as i64)
            };
            d.insert("Count".into(), Object::Int(signed));
        }
        if let Some(page) = item.page {
            if let Some(r) = page_refs.get(page) {
                d.insert(
                    "Dest".into(),
                    Object::Array(vec![Object::Ref(*r), Object::name("Fit")]),
                );
            }
        }
        writer.put(refs[i].num, Object::Dict(d));
        total += 1 + children;
    }

    (refs.first().copied(), refs.last().copied(), total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{blank_document, Session};

    fn page_refs(session: &Session) -> Vec<Ref> {
        acroforge_ops::collect_pages(session.document())
            .unwrap()
            .into_iter()
            .filter_map(|p| p.r)
            .collect()
    }

    #[test]
    fn round_trips_a_nested_outline() {
        let session = Session::from_bytes(blank_document(), None).unwrap();
        let doc = session.document();
        let refs = page_refs(&session);

        let tree = vec![Bookmark {
            title: "Chapter 1".into(),
            page: Some(0),
            open: true,
            children: vec![Bookmark::new("Section 1.1", Some(0))],
        }];

        let bytes = write(doc, &tree, &refs).unwrap();
        let reopened = Document::from_bytes(bytes).unwrap();
        let back = read(&reopened, &refs);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].title, "Chapter 1");
        assert_eq!(back[0].page, Some(0));
        assert_eq!(back[0].children.len(), 1);
        assert_eq!(back[0].children[0].title, "Section 1.1");
    }

    #[test]
    fn unicode_titles_survive() {
        let session = Session::from_bytes(blank_document(), None).unwrap();
        let doc = session.document();
        let refs = page_refs(&session);
        let tree = vec![Bookmark::new("അധ്യായം 1 — ആമുഖം", Some(0))];
        let bytes = write(doc, &tree, &refs).unwrap();
        let reopened = Document::from_bytes(bytes).unwrap();
        assert_eq!(read(&reopened, &refs)[0].title, "അധ്യായം 1 — ആമുഖം");
    }

    #[test]
    fn empty_outline_removes_the_entry() {
        let session = Session::from_bytes(blank_document(), None).unwrap();
        let doc = session.document();
        let refs = page_refs(&session);
        let with = write(doc, &[Bookmark::new("A", Some(0))], &refs).unwrap();
        let doc2 = Document::from_bytes(with).unwrap();
        let cleared = write(&doc2, &[], &refs).unwrap();
        let doc3 = Document::from_bytes(cleared).unwrap();
        assert!(read(&doc3, &refs).is_empty());
    }

    #[test]
    fn flatten_reports_depth() {
        let tree = vec![Bookmark {
            title: "a".into(),
            children: vec![Bookmark::new("b", None)],
            ..Default::default()
        }];
        let flat = Bookmark::flatten(&tree);
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[1].0, 1);
        assert_eq!(Bookmark::count(&tree), 2);
    }
}
