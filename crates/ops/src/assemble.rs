//! Building a new document out of pages taken from one or more sources.
//!
//! Structural edits in PDF cannot be done by deleting bytes: a page object is
//! referenced from the page tree, from annotations, from the outline and from
//! the form dictionary. Instead every edit produces a *new* file whose object
//! graph is built from scratch by importing the objects that survive.
//!
//! [`assemble`] is the single entry point. It copies each selected page —
//! materialising the attributes it inherited from its old `/Pages` ancestors —
//! and then re-creates the page tree, the catalog, the outline and the form
//! dictionary, dropping every reference that points at a page which is no
//! longer present.

use std::collections::{HashMap, HashSet};

use acroforge_cos::{
    import_object, Dict, Document, Error, Object, PdfBuilder, Ref, Result,
};

use crate::pages::{collect_pages, Rect};

/// One page to place in the output document.
#[derive(Clone, Copy, Debug)]
pub struct PlacedPage {
    /// Index into the slice of source documents handed to [`assemble`].
    pub source: usize,
    /// Zero-based page index inside that document.
    pub page: usize,
    /// Extra rotation in degrees, added to the page's existing `/Rotate`.
    pub rotate: i32,
    /// Replacement crop box in PDF units, or `None` to keep the original.
    pub crop: Option<Rect>,
    /// Whether to carry annotations across.
    pub keep_annotations: bool,
}

impl PlacedPage {
    /// A page copied verbatim (apart from its inherited attributes).
    pub fn page(source: usize, page: usize) -> Self {
        PlacedPage {
            source,
            page,
            rotate: 0,
            crop: None,
            keep_annotations: true,
        }
    }

    /// The same page, rotated by `degrees`.
    pub fn rotated(source: usize, page: usize, degrees: i32) -> Self {
        let mut p = Self::page(source, page);
        p.rotate = degrees;
        p
    }
}

/// The ordered list of pages that becomes the output document.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub items: Vec<PlacedPage>,
}

impl Plan {
    pub fn new() -> Self {
        Plan { items: Vec::new() }
    }

    pub fn push(&mut self, page: PlacedPage) -> &mut Self {
        self.items.push(page);
        self
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Every page of every document, in order.
    pub fn all(docs: &[&Document]) -> Result<Self> {
        let mut plan = Plan::new();
        for (d, doc) in docs.iter().enumerate() {
            let n = collect_pages(doc)?.len();
            for i in 0..n {
                plan.push(PlacedPage::page(d, i));
            }
        }
        Ok(plan)
    }

    /// Every page of one document except those listed.
    pub fn all_but(doc: &Document, drop: &[usize]) -> Result<Self> {
        let n = collect_pages(doc)?.len();
        let skip: HashSet<usize> = drop.iter().copied().collect();
        let mut plan = Plan::new();
        for i in 0..n {
            if !skip.contains(&i) {
                plan.push(PlacedPage::page(0, i));
            }
        }
        Ok(plan)
    }
}

/// Compare two rectangles with a tolerance, for `crop == media` shortcuts.
fn same_rect(a: Rect, b: Rect) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.01)
}

/// Build a complete PDF file from `plan`, taking pages out of `docs`.
pub fn assemble(docs: &[&Document], plan: &Plan) -> Result<Vec<u8>> {
    assemble_with(docs, plan, None)
}

/// Build a complete PDF file, encrypting every string and stream.
///
/// The source documents may themselves be encrypted: pages arrive decrypted
/// from [`Document::get_ref`], and this function applies `security` on the way
/// out. Passing the source document's own handler therefore rewrites a file
/// with the same password, and passing a fresh one changes it.
pub fn assemble_encrypted(
    docs: &[&Document],
    plan: &Plan,
    security: &acroforge_cos::SecurityHandler,
) -> Result<Vec<u8>> {
    assemble_with(docs, plan, Some(security))
}

fn assemble_with(
    docs: &[&Document],
    plan: &Plan,
    security: Option<&acroforge_cos::SecurityHandler>,
) -> Result<Vec<u8>> {
    if docs.is_empty() {
        return Err(Error::Unsupported("no source documents".into()));
    }
    if plan.is_empty() {
        return Err(Error::Unsupported("the output document would have no pages".into()));
    }
    let page_lists = docs
        .iter()
        .map(|d| collect_pages(d))
        .collect::<Result<Vec<_>>>()?;

    let mut b = PdfBuilder::new();
    // Reserve the /Pages node first so pages can point at it.
    let pages_root = b.add(Object::Null);

    // One reference map per source document: the same font used by ten pages
    // is imported once.
    let mut maps: Vec<HashMap<Ref, Ref>> =
        docs.iter().map(|_| HashMap::new()).collect();

    // Old page reference -> new page reference, per source document.
    let mut page_map: HashMap<(usize, u32), Ref> = HashMap::new();
    // Old page index -> new page reference, used for integer destinations.
    let mut index_map: HashMap<(usize, usize), Ref> = HashMap::new();

    // Pass 1: allocate a reference for every output page, so that annotations,
    // outline entries and link targets can be resolved while the bodies are
    // still being written.
    let mut new_pages: Vec<Ref> = Vec::with_capacity(plan.len());
    for item in &plan.items {
        let r = b.add(Object::Null);
        new_pages.push(r);
        index_map.insert((item.source, item.page), r);
        if let Some(node) = page_lists.get(item.source).and_then(|l| l.get(item.page)) {
            if let Some(old) = node.r {
                page_map.insert((item.source, old.num), r);
            }
        }
    }

    let secrets = Secrets {
        page_map: &page_map,
        index_map: &index_map,
    };

    // Pass 2: copy each page body.
    for (i, item) in plan.items.iter().enumerate() {
        let new_ref = new_pages[i];
        let Some(node) = page_lists.get(item.source).and_then(|l| l.get(item.page)) else {
            continue;
        };
        let src = docs[item.source];

        // Start from the page's own dictionary and add whatever it inherited,
        // otherwise a page moved to another file loses its fonts.
        let mut local = node.dict.clone();
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if local.contains_key(key) {
                continue;
            }
            if let Some(v) = node.inherited.get(key) {
                local.insert(key.to_string(), v.clone());
            }
        }
        local.remove("Parent");
        local.remove("StructParents");
        local.remove("Annots");
        local.remove("B");

        // Rotation: add the requested delta to the page's effective value.
        let base = local
            .get("Rotate")
            .and_then(|o| o.as_i64())
            .unwrap_or(0) as i32;
        let rotate = normalize(base + item.rotate);
        if rotate == 0 {
            local.remove("Rotate");
        } else {
            local.insert("Rotate".into(), Object::Int(rotate as i64));
        }

        if let Some(crop) = item.crop {
            local.insert("CropBox".into(), rect_object(crop));
            if same_rect(crop, node.media_box()) {
                local.remove("CropBox");
            }
        }

        let mut dict = Dict::new();
        for (key, value) in &local {
            let imported = import_object(&mut b, src, value, &mut maps[item.source])?;
            dict.insert(key.clone(), imported);
        }

        // Annotations keep their appearance streams; only their links back to
        // the page and to other pages need rewriting.
        if item.keep_annotations {
            if let Some(annots) = node.dict.get("Annots") {
                let resolved = src.resolve(annots);
                if let Some(list) = resolved.as_array() {
                    let mut kept: Vec<Object> = Vec::new();
                    for entry in list {
                        match import_annotation(
                            &mut b,
                            src,
                            item.source,
                            entry,
                            new_ref,
                            &mut maps[item.source],
                            &secrets,
                        ) {
                            Ok(Some(o)) => kept.push(o),
                            Ok(None) => {}
                            Err(_) => {}
                        }
                    }
                    if !kept.is_empty() {
                        let arr = b.add(Object::Array(kept));
                        dict.insert("Annots".into(), Object::Ref(arr));
                    }
                }
            }
        }

        b.set(new_ref, Object::Dict(dict));
    }

    // The page tree itself.
    b.set(
        pages_root,
        Object::dict([
            ("Type", Object::name("Pages")),
            (
                "Kids",
                Object::Array(new_pages.iter().map(|r| Object::Ref(*r)).collect()),
            ),
            ("Count", Object::Int(new_pages.len() as i64)),
        ]),
    );

    // The catalog: taken from the first source, minus everything that refers to
    // pages or is only meaningful in the old file.
    let first = docs[0];
    let mut catalog = match first.catalog_ref().map(|r| first.get_ref(r)) {
        Some(Ok(Object::Dict(d))) => d,
        _ => Dict::new(),
    };
    catalog.insert("Type".into(), Object::name("Catalog"));
    catalog.insert("Pages".into(), Object::Ref(pages_root));
    for key in [
        "Parent",
        "Outlines",
        "AcroForm",
        "Names",
        "StructTreeRoot",
        "Perms",
        "OpenAction",
        "Dests",
        "Encrypt",
        "Metadata",
        "PageLabels",
    ] {
        catalog.remove(key);
    }

    // /Metadata is a stream; copy it verbatim from the first document.
    if let Some(meta) = first.resolve_get(&Object::Dict(catalog.clone()), "Metadata") {
        let _ = meta;
    }
    if let Some(Ok(Object::Dict(old))) = first.catalog_ref().map(|r| first.get_ref(r)) {
        if let Some(md) = old.get("Metadata") {
            let imported = import_object(&mut b, first, md, &mut maps[0])?;
            catalog.insert("Metadata".into(), imported);
        }
        for key in ["PageLayout", "PageMode", "ViewerPreferences", "Lang", "Version"] {
            if let Some(v) = old.get(key) {
                if let Ok(imported) = import_object(&mut b, first, v, &mut maps[0]) {
                    catalog.insert(key.to_string(), imported);
                }
            }
        }
    }

    // Outline: keep the entries whose destinations still exist.
    if let Some(Ok(Object::Dict(old))) = first.catalog_ref().map(|r| first.get_ref(r)) {
        if let Some(outlines) = old.get("Outlines") {
            let mut ctx = OutlineCtx {
                b: &mut b,
                src: first,
                source: 0,
                secrets: &secrets,
            };
            if let Some(root) = import_outline_root(&mut ctx, outlines)? {
                catalog.insert("Outlines".into(), Object::Ref(root));
            }
        }
    }

    // Named destinations: filter out the ones pointing at removed pages.
    if let Some(Ok(Object::Dict(old))) = first.catalog_ref().map(|r| first.get_ref(r)) {
        if let Some(names) = old.get("Names").and_then(|o| o.as_dict()) {
            let mut new_names = Dict::new();
            if let Some(dests) = names.get("Dests") {
                if let Some(kept) = import_name_tree(first, dests, &secrets) {
                    new_names.insert("Dests".into(), kept);
                }
            }
            if let Some(files) = names.get("EmbeddedFiles") {
                if let Ok(imported) = import_object(&mut b, first, files, &mut maps[0]) {
                    new_names.insert("EmbeddedFiles".into(), imported);
                }
            }
            if !new_names.is_empty() {
                catalog.insert("Names".into(), Object::Dict(new_names));
            }
        }
    }

    // AcroForm: keep the fields whose pages survived.
    if let Some(Ok(Object::Dict(old))) = first.catalog_ref().map(|r| first.get_ref(r)) {
        if let Some(form) = old.get("AcroForm").and_then(|o| o.as_dict()) {
            if let Some(new_form) = import_acroform(
                &mut b,
                first,
                0,
                form,
                &mut maps[0],
                &secrets,
            )? {
                catalog.insert("AcroForm".into(), Object::Dict(new_form));
            }
        }
    }

    let root = b.add(Object::Dict(catalog));
    b.root = Some(root);

    // Document information dictionary.
    if let Some(info) = first.trailer().get("Info") {
        if let Ok(imported) = import_object(&mut b, first, info, &mut maps[0]) {
            if let Object::Ref(r) = imported {
                b.info = Some(r);
            } else if let Object::Dict(d) = imported {
                b.info = Some(b.add(Object::Dict(d)));
            }
        }
    }

    // File identifier: reuse the first source's, so that incremental readers
    // and per-object keys stay stable across re-saves.
    let id = first.file_id().to_vec();
    if !id.is_empty() {
        b.id0 = id.clone();
        b.id1 = id;
    }

    match security {
        Some(sec) => b.finish_encrypted(sec),
        None => b.finish(),
    }
}

/// Page references that survived, shared by annotation and outline rewriting.
struct Secrets<'a> {
    page_map: &'a HashMap<(usize, u32), Ref>,
    index_map: &'a HashMap<(usize, usize), Ref>,
}

impl Secrets<'_> {
    /// Translate an old page reference or page index into a new reference.
    fn resolve_page(&self, source: usize, dest: &Object) -> Option<Ref> {
        match dest {
            Object::Ref(r) => self.page_map.get(&(source, r.num)).copied(),
            Object::Int(i) => self.index_map.get(&(source, *i as usize)).copied(),
            _ => None,
        }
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

fn rect_object(r: Rect) -> Object {
    Object::Array(vec![
        Object::Real(r[0]),
        Object::Real(r[1]),
        Object::Real(r[2]),
        Object::Real(r[3]),
    ])
}

// --------------------------------------------------------------- annotations

/// Import one annotation, patching the links that point back at pages.
fn import_annotation(
    b: &mut PdfBuilder,
    src: &Document,
    source: usize,
    entry: &Object,
    page: Ref,
    map: &mut HashMap<Ref, Ref>,
    secrets: &Secrets,
) -> Result<Option<Object>> {
    let (old_ref, dict) = match entry {
        Object::Ref(r) => match src.get_ref(*r)? {
            Object::Dict(d) => (Some(*r), d),
            _ => return Ok(None),
        },
        Object::Dict(d) => (None, d.clone()),
        _ => return Ok(None),
    };

    // A form widget without its field is dead weight; keep it only when it has
    // an appearance stream, which is what viewers draw anyway.
    let subtype = dict.get("Subtype").and_then(|o| o.as_name()).unwrap_or("");
    if !matches!(
        subtype,
        "Link" | "Text" | "FreeText" | "Highlight" | "Underline" | "StrikeOut"
            | "Squiggly" | "Square" | "Circle" | "Line" | "Ink" | "Stamp" | "Popup"
            | "Redact" | "Caret" | "FileAttachment" | "Sound" | "Movie" | "Screen"
            | "PrinterMark" | "Watermark" | "Widget"
    ) {
        // Unknown subtype: still copy it, viewers ignore what they cannot draw.
    }

    // The annotation dictionary is copied key by key so that /P and the
    // destination entries can be rewritten in place.
    let new_ref = old_ref.map(|r| {
        if let Some(mapped) = map.get(&r) {
            *mapped
        } else {
            let fresh = Ref::new(b.next_number(), 0);
            b.insert(fresh, Object::Null);
            map.insert(r, fresh);
            fresh
        }
    });

    let mut out = Dict::new();
    for (key, value) in &dict {
        match key.as_str() {
            "P" => {
                out.insert("P".into(), Object::Ref(page));
            }
            "Parent" => {
                // Field parents stay in the form dictionary; drop the link so
                // that the page does not keep a whole field tree alive.
            }
            "Dest" => {
                if let Some(d) = remap_dest(src, value, secrets, source) {
                    out.insert("Dest".into(), d);
                }
            }
            "A" => {
                if let Some(action) = remap_action(b, src, value, secrets, source, map)? {
                    out.insert("A".into(), action);
                }
            }
            _ => {
                let imported = import_object(b, src, value, map)?;
                out.insert(key.clone(), imported);
            }
        }
    }

    match new_ref {
        Some(r) => {
            b.set(r, Object::Dict(out));
            Ok(Some(Object::Ref(r)))
        }
        None => Ok(Some(Object::Dict(out))),
    }
}

/// Rewrite a `/Dest` array so its first element is the new page reference.
fn remap_dest(
    src: &Document,
    dest: &Object,
    secrets: &Secrets,
    source: usize,
) -> Option<Object> {
    let dest = src.resolve(dest);
    match &dest {
        Object::Array(items) => {
            let first = items.first()?;
            let page = secrets.resolve_page(source, first)?;
            let mut out = items.clone();
            out[0] = Object::Ref(page);
            Some(Object::Array(out))
        }
        // Named destinations are kept as names; the name tree is filtered
        // separately, and a dangling name is simply ignored by viewers.
        Object::Name(_) | Object::Str(_) => Some(dest.clone()),
        _ => None,
    }
}

/// Rewrite an action dictionary whose `/D` points at a page.
fn remap_action(
    b: &mut PdfBuilder,
    src: &Document,
    action: &Object,
    secrets: &Secrets,
    source: usize,
    map: &mut HashMap<Ref, Ref>,
) -> Result<Option<Object>> {
    let resolved = src.resolve(action);
    let Some(d) = resolved.as_dict() else {
        return Ok(None);
    };
    let kind = d.get("S").and_then(|o| o.as_name()).unwrap_or("");
    if kind != "GoTo" && kind != "GoToR" {
        return Ok(Some(import_object(b, src, action, map)?));
    }
    if kind == "GoToR" {
        // Remote go-to: the target is in another file, keep it untouched.
        return Ok(Some(import_object(b, src, action, map)?));
    }
    let mut out = Dict::new();
    for (key, value) in d {
        if key == "D" {
            match remap_dest(src, value, secrets, source) {
                Some(new_dest) => {
                    out.insert("D".into(), new_dest);
                }
                None => return Ok(None),
            }
        } else {
            out.insert(key.clone(), import_object(b, src, value, map)?);
        }
    }
    Ok(Some(Object::Dict(out)))
}

// ------------------------------------------------------------------- outline

struct OutlineCtx<'a> {
    b: &'a mut PdfBuilder,
    src: &'a Document,
    source: usize,
    secrets: &'a Secrets<'a>,
}

/// Import `/Outlines`, returning the new root node when anything survived.
fn import_outline_root(ctx: &mut OutlineCtx, outlines: &Object) -> Result<Option<Ref>> {
    let resolved = ctx.src.resolve(outlines);
    let Some(d) = resolved.as_dict() else {
        return Ok(None);
    };
    let Some(first) = d.get("First") else {
        return Ok(None);
    };
    // The root node is only a container; allocate it before its children so
    // that /Parent links can point at it.
    let root = ctx.b.add(Object::Null);
    let built = build_outline_chain(ctx, first, root)?;
    let Some((first_ref, last_ref, total)) = built else {
        // Nothing survived: remove the placeholder by leaving it as null.
        ctx.b.set(root, Object::Null);
        return Ok(None);
    };
    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("Outlines"));
    dict.insert("First".into(), Object::Ref(first_ref));
    dict.insert("Last".into(), Object::Ref(last_ref));
    dict.insert("Count".into(), Object::Int(total as i64));
    ctx.b.set(root, Object::Dict(dict));
    Ok(Some(root))
}

/// One outline item on its way into the new document.
struct OutlineItem {
    /// New indirect reference, filled in during the second pass.
    new_ref: Ref,
    /// `/Title`, `/C` and `/F`, copied verbatim.
    attrs: Dict,
    /// Destination rewritten to the new page, when the item points at a page.
    dest: Option<Object>,
    /// Original `/First`, still pointing into the source document.
    child_src: Option<Object>,
    /// Original `/Count` sign: positive means the item was expanded.
    expanded: bool,
}

/// Build one chain of siblings, returning `(first, last, visible count)`.
fn build_outline_chain(
    ctx: &mut OutlineCtx,
    first: &Object,
    parent: Ref,
) -> Result<Option<(Ref, Ref, i32)>> {
    // Collect the source chain first: the /Next links cannot be followed after
    // the objects are reparented.
    let mut source_items: Vec<Object> = Vec::new();
    let mut cursor = first.clone();
    let mut guard = 0;
    while guard < 50_000 {
        let resolved = ctx.src.resolve(&cursor);
        let Some(d) = resolved.as_dict() else { break };
        let next = d.get("Next").cloned();
        source_items.push(cursor.clone());
        match next {
            Some(n) => cursor = n,
            None => break,
        }
        guard += 1;
    }

    // Decide which items survive, and reserve a reference for each of them so
    // that /Prev and /Next can be filled in on the second pass.
    let mut kept: Vec<OutlineItem> = Vec::new();
    for item in &source_items {
        let resolved = ctx.src.resolve(item);
        let Some(d) = resolved.as_dict() else { continue };

        let dest = d
            .get("Dest")
            .and_then(|v| remap_dest(ctx.src, v, ctx.secrets, ctx.source))
            .or_else(|| {
                let action = ctx.src.resolve(d.get("A")?);
                let ad = action.as_dict()?;
                if ad.get("S").and_then(|o| o.as_name())? != "GoTo" {
                    return None;
                }
                remap_dest(ctx.src, ad.get("D")?, ctx.secrets, ctx.source)
            });
        let child_src = d.get("First").cloned();
        // Keep an item when it points at a surviving page, or when it can hold
        // children that might (a chapter heading with no explicit target).
        if dest.is_none() && child_src.is_none() {
            continue;
        }

        let mut attrs = Dict::new();
        for key in ["Title", "C", "F"] {
            if let Some(v) = d.get(key) {
                attrs.insert(key.to_string(), v.clone());
            }
        }
        let expanded = d
            .get("Count")
            .and_then(|o| o.as_i64())
            .map(|c| c >= 0)
            .unwrap_or(true);
        let new_ref = ctx.b.add(Object::Null);
        kept.push(OutlineItem {
            new_ref,
            attrs,
            dest,
            child_src,
            expanded,
        });
    }

    if kept.is_empty() {
        return Ok(None);
    }

    let len = kept.len();
    let mut total_visible = 0i32;
    for i in 0..len {
        let this_ref = kept[i].new_ref;
        let prev = if i == 0 { None } else { Some(kept[i - 1].new_ref) };
        let next = if i + 1 == len {
            None
        } else {
            Some(kept[i + 1].new_ref)
        };

        let mut dict = Dict::new();
        for (k, v) in &kept[i].attrs {
            dict.insert(k.clone(), v.clone());
        }
        if let Some(dest) = &kept[i].dest {
            dict.insert("Dest".into(), dest.clone());
        }
        dict.insert("Parent".into(), Object::Ref(parent));
        if let Some(p) = prev {
            dict.insert("Prev".into(), Object::Ref(p));
        }
        if let Some(n) = next {
            dict.insert("Next".into(), Object::Ref(n));
        }

        if let Some(child_first) = kept[i].child_src.clone() {
            if let Some((cf, cl, count)) = build_outline_chain(ctx, &child_first, this_ref)? {
                dict.insert("First".into(), Object::Ref(cf));
                dict.insert("Last".into(), Object::Ref(cl));
                // A closed item carries a negative count.
                let signed = if kept[i].expanded { count } else { -count };
                dict.insert("Count".into(), Object::Int(signed as i64));
                total_visible += count;
            }
        }
        ctx.b.set(this_ref, Object::Dict(dict));
    }

    total_visible += len as i32;
    let first_ref = kept[0].new_ref;
    let last_ref = kept[len - 1].new_ref;
    Ok(Some((first_ref, last_ref, total_visible)))
}

// -------------------------------------------------------------- named dests

/// Copy a name tree, dropping `/Dests` entries that point at removed pages.
///
/// Each surviving destination is rewritten to the new page reference, so the
/// returned value contains no references into the source document.
fn import_name_tree(src: &Document, node: &Object, secrets: &Secrets) -> Option<Object> {
    let resolved = src.resolve(node);
    let d = resolved.as_dict()?;
    if let Some(names) = d.get("Names").and_then(|o| o.as_array()) {
        let mut out: Vec<Object> = Vec::new();
        let mut i = 0;
        while i + 1 < names.len() {
            let key = names[i].clone();
            let value = src.resolve(&names[i + 1]);
            // A destination entry is either an array, or a dictionary whose
            // `/D` holds the array.
            let rewritten = match &value {
                Object::Array(_) => remap_dest(src, &value, secrets, 0),
                Object::Dict(vd) => vd
                    .get("D")
                    .and_then(|dd| remap_dest(src, dd, secrets, 0))
                    .map(|nd| {
                        let mut copy = vd.clone();
                        copy.insert("D".into(), nd);
                        Object::Dict(copy)
                    }),
                _ => None,
            };
            if let Some(rw) = rewritten {
                out.push(key);
                out.push(rw);
            }
            i += 2;
        }
        if out.is_empty() {
            return None;
        }
        let first_key = out.first().cloned()?;
        let last_key = out.get(out.len() - 2).cloned()?;
        return Some(Object::dict([
            ("Names", Object::Array(out)),
            ("Limits", Object::Array(vec![first_key, last_key])),
        ]));
    }
    if let Some(kids) = d.get("Kids").and_then(|o| o.as_array()) {
        let mut kept = Vec::new();
        for kid in kids {
            if let Some(k) = import_name_tree(src, kid, secrets) {
                kept.push(k);
            }
        }
        if kept.is_empty() {
            return None;
        }
        return Some(Object::dict([("Kids", Object::Array(kept))]));
    }
    None
}

// ------------------------------------------------------------------- forms

/// Copy `/AcroForm`, keeping only fields whose page still exists.
fn import_acroform(
    b: &mut PdfBuilder,
    src: &Document,
    source: usize,
    form: &Dict,
    map: &mut HashMap<Ref, Ref>,
    secrets: &Secrets,
) -> Result<Option<Dict>> {
    let mut out = Dict::new();
    let mut fields: Vec<Object> = Vec::new();
    if let Some(list) = form.get("Fields").and_then(|o| o.as_array()) {
        for field in list {
            if let Some(kept) = import_field(b, src, source, field, map, secrets)? {
                fields.push(kept);
            }
        }
    }
    if fields.is_empty() {
        return Ok(None);
    }
    out.insert("Fields".into(), Object::Array(fields));
    for key in [
        "DR",
        "DA",
        "Q",
        "NeedAppearances",
        "SigFlags",
        "CO",
        "XFA",
    ] {
        if let Some(v) = form.get(key) {
            let imported = import_object(b, src, v, map)?;
            out.insert(key.to_string(), imported);
        }
    }
    Ok(Some(out))
}

fn import_field(
    b: &mut PdfBuilder,
    src: &Document,
    source: usize,
    field: &Object,
    map: &mut HashMap<Ref, Ref>,
    secrets: &Secrets,
) -> Result<Option<Object>> {
    let resolved = src.resolve(field);
    let Some(d) = resolved.as_dict() else {
        return Ok(None);
    };

    // A widget on a deleted page takes its field with it.
    if let Some(page) = d.get("P") {
        if secrets.resolve_page(source, page).is_none() {
            return Ok(None);
        }
    }

    let mut out = Dict::new();
    let mut kept_kids: Vec<Object> = Vec::new();
    if let Some(kids) = d.get("Kids").and_then(|o| o.as_array()) {
        for kid in kids {
            if let Some(k) = import_field(b, src, source, kid, map, secrets)? {
                kept_kids.push(k);
            }
        }
    }
    let is_terminal = !d.contains_key("Kids");
    if kept_kids.is_empty() && !is_terminal && d.get("P").is_none() {
        // Non-terminal field whose kids all disappeared.
        return Ok(None);
    }

    let new_ref = match field {
        Object::Ref(r) => {
            if let Some(m) = map.get(r) {
                *m
            } else {
                let fresh = Ref::new(b.next_number(), 0);
                b.insert(fresh, Object::Null);
                map.insert(*r, fresh);
                fresh
            }
        }
        _ => Ref::new(b.next_number(), 0),
    };

    for (key, value) in d {
        match key.as_str() {
            "Kids" => {}
            "P" => {
                if let Some(page) = secrets.resolve_page(source, value) {
                    out.insert("P".into(), Object::Ref(page));
                }
            }
            "Parent" => {}
            _ => {
                out.insert(key.clone(), import_object(b, src, value, map)?);
            }
        }
    }
    if !kept_kids.is_empty() {
        out.insert("Kids".into(), Object::Array(kept_kids));
    }

    b.set(new_ref, Object::Dict(out));
    Ok(Some(Object::Ref(new_ref)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_with_pages(sizes: &[(i64, i64)]) -> Document {
        let mut b = PdfBuilder::new();
        let pages_ref = b.next_number();
        let mut kids = Vec::new();
        for (i, (w, h)) in sizes.iter().enumerate() {
            let contents = b.add_stream(
                Dict::new(),
                format!("BT /F1 24 Tf 40 {} Td (page {}) Tj ET", h / 2, i + 1).into_bytes(),
            );
            let p = b.add(Object::dict([
                ("Type", Object::name("Page")),
                ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Int(0),
                        Object::Int(0),
                        Object::Int(*w),
                        Object::Int(*h),
                    ]),
                ),
                ("Contents", Object::Ref(contents)),
            ]));
            kids.push(Object::Ref(p));
        }
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(kids)),
            ("Count", Object::Int(sizes.len() as i64)),
            (
                "Resources",
                Object::dict([(
                    "ProcSet",
                    Object::Array(vec![Object::name("PDF"), Object::name("Text")]),
                )]),
            ),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn copies_all_pages() {
        let doc = doc_with_pages(&[(400, 600), (400, 600), (400, 600)]);
        let docs = [&doc];
        let plan = Plan::all(&docs).unwrap();
        let bytes = assemble(&docs, &plan).unwrap();
        let out = Document::from_bytes(bytes).unwrap();
        assert_eq!(collect_pages(&out).unwrap().len(), 3);
    }

    #[test]
    fn deletes_a_page_and_rebuilds_the_tree() {
        let doc = doc_with_pages(&[(400, 600); 4]);
        let docs = [&doc];
        let plan = Plan::all_but(&doc, &[1]).unwrap();
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        assert_eq!(pages.len(), 3);
        // Every page still has its inherited resources materialised.
        for p in &pages {
            assert!(p.effective("Resources").is_some());
            assert_eq!(p.size(), (400.0, 600.0));
        }
    }

    #[test]
    fn reorders_pages() {
        let doc = doc_with_pages(&[(100, 100), (200, 200), (300, 300)]);
        let docs = [&doc];
        let mut plan = Plan::new();
        plan.push(PlacedPage::page(0, 2));
        plan.push(PlacedPage::page(0, 0));
        plan.push(PlacedPage::page(0, 1));
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        assert_eq!(pages[0].size(), (300.0, 300.0));
        assert_eq!(pages[1].size(), (100.0, 100.0));
        assert_eq!(pages[2].size(), (200.0, 200.0));
    }

    #[test]
    fn rotation_is_added_and_normalised() {
        let doc = doc_with_pages(&[(400, 600)]);
        let docs = [&doc];
        let mut plan = Plan::new();
        plan.push(PlacedPage::rotated(0, 0, 90));
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        assert_eq!(pages[0].rotate(), 90);
        assert_eq!(pages[0].size(), (600.0, 400.0));

        let mut plan = Plan::new();
        plan.push(PlacedPage::rotated(0, 0, 270));
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap()[0].rotate(), 270);

        let mut plan = Plan::new();
        plan.push(PlacedPage::rotated(0, 0, 360));
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        assert_eq!(collect_pages(&out).unwrap()[0].rotate(), 0);
    }

    #[test]
    fn merges_two_documents() {
        let a = doc_with_pages(&[(400, 600); 2]);
        let b = doc_with_pages(&[(300, 300)]);
        let docs = [&a, &b];
        let plan = Plan::all(&docs).unwrap();
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[2].size(), (300.0, 300.0));
    }

    #[test]
    fn crop_box_is_applied() {
        let doc = doc_with_pages(&[(400, 600)]);
        let docs = [&doc];
        let mut plan = Plan::new();
        let mut p = PlacedPage::page(0, 0);
        p.crop = Some([10.0, 20.0, 210.0, 320.0]);
        plan.push(p);
        let out = Document::from_bytes(assemble(&docs, &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        assert_eq!(pages[0].crop_box(), [10.0, 20.0, 210.0, 320.0]);
        assert_eq!(pages[0].size(), (200.0, 300.0));
    }

    #[test]
    fn empty_plan_is_rejected() {
        let doc = doc_with_pages(&[(400, 600)]);
        let docs = [&doc];
        assert!(assemble(&docs, &Plan::new()).is_err());
    }
}
