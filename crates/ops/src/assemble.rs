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
///
/// If a source document contributing pages (or the first source document) is
/// encrypted, its security handler is preserved so ordinary page edits never
/// silently strip protection. Call [`assemble_unencrypted`] explicitly to
/// remove protection.
pub fn assemble(docs: &[&Document], plan: &Plan) -> Result<Vec<u8>> {
    let sec_source = select_security_source(docs, plan);
    let security = sec_source.and_then(|i| docs[i].security());
    assemble_with(docs, plan, security, sec_source)
}

/// Build an unencrypted PDF file from `plan`, explicitly stripping protection.
///
/// Intended only for explicit decryption paths such as `remove_protection`.
pub fn assemble_unencrypted(docs: &[&Document], plan: &Plan) -> Result<Vec<u8>> {
    assemble_with(docs, plan, None, None)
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
    assemble_with(docs, plan, Some(security), None)
}

fn select_security_source(docs: &[&Document], plan: &Plan) -> Option<usize> {
    if docs.first().and_then(|d| d.security()).is_some() {
        return Some(0);
    }
    plan.items.iter().find_map(|item| {
        docs.get(item.source)
            .and_then(|d| d.security().map(|_| item.source))
    })
}

const MAX_TREE_NODES: usize = 50_000;
const MAX_TREE_DEPTH: usize = 64;

const EXCLUDED_CATALOG_KEYS: &[&str] = &[
    "Type",
    "Pages",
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
    "Threads",
];

fn assemble_with(
    docs: &[&Document],
    plan: &Plan,
    security: Option<&acroforge_cos::SecurityHandler>,
    id_source: Option<usize>,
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

    // Validate every plan entry before allocating output page objects.
    for (idx, item) in plan.items.iter().enumerate() {
        let Some(pages) = page_lists.get(item.source) else {
            return Err(Error::Unsupported(format!(
                "plan item {idx} references missing source document {}",
                item.source
            )));
        };
        if item.page >= pages.len() {
            return Err(Error::Unsupported(format!(
                "plan item {idx} references missing page {} in source {} (has {} pages)",
                item.page,
                item.source,
                pages.len()
            )));
        }
    }

    let mut b = PdfBuilder::new();
    // Reserve the /Pages node first so pages can point at it.
    let pages_root = b.add(Object::Null);

    // One shared reference map per source document for immutable resources:
    // the same font used by ten pages is imported once.
    let mut maps: Vec<HashMap<Ref, Ref>> =
        docs.iter().map(|_| HashMap::new()).collect();

    // Old page reference -> new page reference, per source document.
    let mut page_map: HashMap<(usize, u32), Ref> = HashMap::new();
    // Old page index -> new page reference, used for integer destinations.
    let mut index_map: HashMap<(usize, usize), Ref> = HashMap::new();
    // (source, old_widget_obj_num) -> occurrence-local new widget refs.
    let mut widget_map: HashMap<(usize, u32), Vec<Ref>> = HashMap::new();

    // Pass 1: allocate a reference for every output page, so that annotations,
    // outline entries and link targets can be resolved while the bodies are
    // still being written.
    let mut new_pages: Vec<Ref> = Vec::with_capacity(plan.len());
    for item in &plan.items {
        let r = b.add(Object::Null);
        new_pages.push(r);
        index_map.entry((item.source, item.page)).or_insert(r);
        let node = &page_lists[item.source][item.page];
        if let Some(old) = node.r {
            page_map.entry((item.source, old.num)).or_insert(r);
        }
    }

    let secrets = Secrets {
        page_map: &page_map,
        index_map: &index_map,
    };

    // Pass 2: copy each page body.
    for (i, item) in plan.items.iter().enumerate() {
        let new_ref = new_pages[i];
        let node = &page_lists[item.source][item.page];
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

        // Rotation: add the requested delta to the page's resolved effective value.
        let rotate = normalize(node.rotate() + item.rotate);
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
        // ISO 32000-1 Table 30 requires every page to link back to its /Pages node.
        dict.insert("Parent".into(), Object::Ref(pages_root));

        // Annotations keep their appearance streams (shared via `maps`), while
        // annotation objects themselves are mapped per page occurrence so
        // duplicated pages own independent annotations and cross-links.
        if item.keep_annotations {
            let list = node.annots_of(src);
            if !list.is_empty() {
                let mut annot_map: HashMap<Ref, Ref> = HashMap::new();
                let mut already_imported: HashSet<Ref> = HashSet::new();
                for entry in &list {
                    if let Object::Ref(r) = entry {
                        annot_map.entry(*r).or_insert_with(|| {
                            let fresh = Ref::new(b.next_number(), 0);
                            b.insert(fresh, Object::Null);
                            fresh
                        });
                    }
                }
                let mut kept: Vec<Object> = Vec::new();
                for entry in &list {
                    if let Ok(Some(o)) = import_annotation(
                        &mut b,
                        src,
                        item.source,
                        entry,
                        new_ref,
                        &mut maps[item.source],
                        &mut annot_map,
                        &mut already_imported,
                        &mut widget_map,
                        &secrets,
                    ) {
                        kept.push(o);
                    }
                }
                if !kept.is_empty() {
                    let arr = b.add(Object::Array(kept));
                    dict.insert("Annots".into(), Object::Ref(arr));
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

    // The catalog: built cleanly from the first source, importing every
    // retained entry through `import_object` so no raw source refs leak.
    let first = docs[0];
    let old_catalog = first
        .catalog_ref()
        .and_then(|r| first.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned());
    let mut catalog = Dict::new();
    if let Some(old) = &old_catalog {
        for (key, value) in old {
            if EXCLUDED_CATALOG_KEYS.contains(&key.as_str()) {
                continue;
            }
            let imported = import_object(&mut b, first, value, &mut maps[0])?;
            catalog.insert(key.clone(), imported);
        }
        if let Some(md) = old.get("Metadata") {
            let imported = import_object(&mut b, first, md, &mut maps[0])?;
            catalog.insert("Metadata".into(), imported);
        }
        if let Some(open_action) = old.get("OpenAction") {
            let resolved_oa = first.resolve(open_action);
            let remapped = match &resolved_oa {
                Object::Array(_) => remap_dest(first, open_action, &secrets, 0),
                Object::Dict(_) => {
                    remap_action(&mut b, first, open_action, &secrets, 0, &mut maps[0])?
                }
                _ => None,
            };
            if let Some(oa) = remapped {
                catalog.insert("OpenAction".into(), oa);
            }
        }
        if let Some(dests_obj) = old.get("Dests") {
            let resolved_dests = first.resolve(dests_obj);
            if let Some(dests_dict) = resolved_dests.as_dict() {
                let mut kept_dests = Dict::new();
                for (k, v) in dests_dict {
                    let rv = first.resolve(v);
                    let rw = match &rv {
                        Object::Array(_) => remap_dest(first, v, &secrets, 0),
                        Object::Dict(vd) => {
                            if let Some(dd) = vd.get("D") {
                                if let Some(nd) = remap_dest(first, dd, &secrets, 0) {
                                    let mut copy = Dict::new();
                                    for (dk, dv) in vd {
                                        if dk == "D" {
                                            copy.insert("D".into(), nd.clone());
                                        } else {
                                            copy.insert(
                                                dk.clone(),
                                                import_object(&mut b, first, dv, &mut maps[0])?,
                                            );
                                        }
                                    }
                                    Some(Object::Dict(copy))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(val) = rw {
                        kept_dests.insert(k.clone(), val);
                    }
                }
                if !kept_dests.is_empty() {
                    catalog.insert("Dests".into(), Object::Dict(kept_dests));
                }
            }
        }
    }
    catalog.insert("Type".into(), Object::name("Catalog"));
    catalog.insert("Pages".into(), Object::Ref(pages_root));

    // Outline: keep entries whose destinations or actions still apply.
    if let Some(old) = &old_catalog {
        if let Some(outlines) = old.get("Outlines") {
            let mut ctx = OutlineCtx {
                b: &mut b,
                src: first,
                source: 0,
                secrets: &secrets,
                map: &mut maps[0],
                visited: HashSet::new(),
                budget: MAX_TREE_NODES,
            };
            if let Some(root) = import_outline_root(&mut ctx, outlines)? {
                catalog.insert("Outlines".into(), Object::Ref(root));
            }
        }
    }

    // Named destinations (resolving indirect /Names dictionaries).
    if let Some(old) = &old_catalog {
        if let Some(names_obj) = old.get("Names") {
            let resolved_names = first.resolve(names_obj);
            if let Some(names) = resolved_names.as_dict() {
                let mut new_names = Dict::new();
                if let Some(dests) = names.get("Dests") {
                    let mut visited = HashSet::new();
                    let mut budget = MAX_TREE_NODES;
                    if let Some(kept) = import_name_tree(
                        &mut b,
                        first,
                        dests,
                        &secrets,
                        &mut maps[0],
                        &mut visited,
                        &mut budget,
                        0,
                    )? {
                        new_names.insert("Dests".into(), kept);
                    }
                }
                if let Some(files) = names.get("EmbeddedFiles") {
                    let imported = import_object(&mut b, first, files, &mut maps[0])?;
                    new_names.insert("EmbeddedFiles".into(), imported);
                }
                if !new_names.is_empty() {
                    catalog.insert("Names".into(), Object::Dict(new_names));
                }
            }
        }
    }

    // AcroForm: rebuild surviving field trees from EVERY contributing source.
    let mut contributing_sources: Vec<usize> = Vec::new();
    let mut seen_sources: HashSet<usize> = HashSet::new();
    for item in &plan.items {
        if seen_sources.insert(item.source) {
            contributing_sources.push(item.source);
        }
    }
    if let Some(new_form) = import_acroforms(
        &mut b,
        docs,
        &contributing_sources,
        &mut maps,
        &widget_map,
        &secrets,
    )? {
        catalog.insert("AcroForm".into(), Object::Dict(new_form));
    }

    let root = b.add(Object::Dict(catalog));
    b.root = Some(root);

    // Document information dictionary.
    if let Some(info) = first.trailer().get("Info") {
        let imported = import_object(&mut b, first, info, &mut maps[0])?;
        if let Object::Ref(r) = imported {
            b.info = Some(r);
        } else if let Object::Dict(d) = imported {
            b.info = Some(b.add(Object::Dict(d)));
        }
    }

    // File identifier: match the active security handler's ID when encrypted so
    // key derivation stays consistent across re-saves.
    let id = if let Some(sec) = security {
        if !sec.id0.is_empty() {
            sec.id0.clone()
        } else if let Some(idx) = id_source {
            docs[idx].file_id().to_vec()
        } else {
            first.file_id().to_vec()
        }
    } else {
        first.file_id().to_vec()
    };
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

/// Import one annotation, patching links back to pages and sibling annotations.
///
/// Immutable resources (appearance streams, fonts, images) use `map` (shared
/// per source document), while annotation objects use occurrence-local
/// `annot_map` so duplicated pages own independent annotation dictionaries.
#[allow(clippy::too_many_arguments)]
fn import_annotation(
    b: &mut PdfBuilder,
    src: &Document,
    source: usize,
    entry: &Object,
    page: Ref,
    map: &mut HashMap<Ref, Ref>,
    annot_map: &mut HashMap<Ref, Ref>,
    already_imported: &mut HashSet<Ref>,
    widget_map: &mut HashMap<(usize, u32), Vec<Ref>>,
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

    // Guard against repeated references or Popup <-> Markup cycles inside one page.
    let new_ref = if let Some(r) = old_ref {
        let mapped = *annot_map.entry(r).or_insert_with(|| {
            let fresh = Ref::new(b.next_number(), 0);
            b.insert(fresh, Object::Null);
            fresh
        });
        if !already_imported.insert(r) {
            return Ok(Some(Object::Ref(mapped)));
        }
        Some(mapped)
    } else {
        None
    };

    let subtype = dict.get("Subtype").and_then(|o| o.as_name()).unwrap_or("");
    if let (Some(old_r), Some(new_r)) = (old_ref, new_ref) {
        if subtype == "Widget" {
            widget_map.entry((source, old_r.num)).or_default().push(new_r);
        }
    }

    let mut out = Dict::new();
    for (key, value) in &dict {
        match key.as_str() {
            "P" => {
                out.insert("P".into(), Object::Ref(page));
            }
            "Parent" => {
                if subtype == "Popup" {
                    // For Popup annotations, /Parent points to the owning markup annotation.
                    if let Object::Ref(pr) = value {
                        if let Some(&mapped) = annot_map.get(pr) {
                            out.insert("Parent".into(), Object::Ref(mapped));
                        }
                    }
                }
                // For Widget annotations, /Parent is reconnected by `import_acroforms`.
            }
            "Popup" => match value {
                Object::Ref(pr) => {
                    if let Some(&mapped) = annot_map.get(pr) {
                        out.insert("Popup".into(), Object::Ref(mapped));
                    } else if let Ok(Some(imported)) = import_annotation(
                        b,
                        src,
                        source,
                        value,
                        page,
                        map,
                        annot_map,
                        already_imported,
                        widget_map,
                        secrets,
                    ) {
                        out.insert("Popup".into(), imported);
                    }
                }
                Object::Dict(_) => {
                    if let Ok(Some(imported)) = import_annotation(
                        b,
                        src,
                        source,
                        value,
                        page,
                        map,
                        annot_map,
                        already_imported,
                        widget_map,
                        secrets,
                    ) {
                        out.insert("Popup".into(), imported);
                    }
                }
                _ => {}
            },
            "IRT" => {
                if let Object::Ref(pr) = value {
                    if let Some(&mapped) = annot_map.get(pr) {
                        out.insert("IRT".into(), Object::Ref(mapped));
                    }
                }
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
    map: &'a mut HashMap<Ref, Ref>,
    visited: HashSet<u32>,
    budget: usize,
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
    let built = build_outline_chain(ctx, first, root, 0)?;
    let Some((first_ref, last_ref, total)) = built else {
        // Nothing survived: leave the placeholder as null.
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
    /// `/Title`, `/C` and `/F`, imported through the source reference map.
    attrs: Dict,
    /// Destination rewritten to the new page, when the item points at a page.
    dest: Option<Object>,
    /// Non-local action (e.g. `URI` or `GoToR`) preserved verbatim.
    action: Option<Object>,
    /// Original `/First`, still pointing into the source document.
    child_src: Option<Object>,
    /// Original `/Count` sign: non-negative means the item was expanded.
    expanded: bool,
}

/// Build one chain of siblings, returning `(first, last, visible count)`.
fn build_outline_chain(
    ctx: &mut OutlineCtx,
    first: &Object,
    parent: Ref,
    depth: usize,
) -> Result<Option<(Ref, Ref, i32)>> {
    if depth > MAX_TREE_DEPTH {
        return Err(Error::Unsupported(
            "outline tree exceeds maximum nesting depth".into(),
        ));
    }

    // Collect the source chain first: the /Next links cannot be followed after
    // the objects are reparented.
    let mut source_items: Vec<Object> = Vec::new();
    let mut cursor = first.clone();
    loop {
        if ctx.budget == 0 {
            return Err(Error::Unsupported(
                "outline tree exceeds maximum traversal budget".into(),
            ));
        }
        if let Object::Ref(r) = &cursor {
            if !ctx.visited.insert(r.num) {
                return Err(Error::Unsupported(format!(
                    "cycle detected in outline tree at object {}",
                    r.num
                )));
            }
        }
        ctx.budget -= 1;

        let resolved = ctx.src.resolve(&cursor);
        let Some(d) = resolved.as_dict() else { break };
        let next = d.get("Next").cloned();
        source_items.push(cursor.clone());
        match next {
            Some(n) => cursor = n,
            None => break,
        }
    }

    // Decide which items survive, and reserve a reference for each of them so
    // that /Prev and /Next can be filled in on the second pass.
    let mut kept: Vec<OutlineItem> = Vec::new();
    for item in &source_items {
        let resolved = ctx.src.resolve(item);
        let Some(d) = resolved.as_dict() else { continue };

        let mut dest = d
            .get("Dest")
            .and_then(|v| remap_dest(ctx.src, v, ctx.secrets, ctx.source));
        let mut action = None;
        if dest.is_none() {
            if let Some(a_obj) = d.get("A") {
                let resolved_a = ctx.src.resolve(a_obj);
                if let Some(ad) = resolved_a.as_dict() {
                    if ad.get("S").and_then(|o| o.as_name()) == Some("GoTo") {
                        dest = ad
                            .get("D")
                            .and_then(|dv| remap_dest(ctx.src, dv, ctx.secrets, ctx.source));
                    } else {
                        // Preserve URI, GoToR, and other non-local actions.
                        action = remap_action(
                            ctx.b,
                            ctx.src,
                            a_obj,
                            ctx.secrets,
                            ctx.source,
                            ctx.map,
                        )?;
                    }
                }
            }
        }
        let child_src = d.get("First").cloned();
        // Keep an item when it points at a surviving page, carries a non-local
        // action, or can hold children that might.
        if dest.is_none() && action.is_none() && child_src.is_none() {
            continue;
        }

        let mut attrs = Dict::new();
        for key in ["Title", "C", "F"] {
            if let Some(v) = d.get(key) {
                let imported = import_object(ctx.b, ctx.src, v, ctx.map)?;
                attrs.insert(key.to_string(), imported);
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
            action,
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
        if let Some(action) = &kept[i].action {
            dict.insert("A".into(), action.clone());
        }
        dict.insert("Parent".into(), Object::Ref(parent));
        if let Some(p) = prev {
            dict.insert("Prev".into(), Object::Ref(p));
        }
        if let Some(n) = next {
            dict.insert("Next".into(), Object::Ref(n));
        }

        if let Some(child_first) = kept[i].child_src.clone() {
            if let Some((cf, cl, count)) =
                build_outline_chain(ctx, &child_first, this_ref, depth + 1)?
            {
                dict.insert("First".into(), Object::Ref(cf));
                dict.insert("Last".into(), Object::Ref(cl));
                // A closed item carries a negative count; exclude its descendants from visible count.
                let signed = if kept[i].expanded { count } else { -count };
                dict.insert("Count".into(), Object::Int(signed as i64));
                if kept[i].expanded {
                    total_visible += count;
                }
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
/// Guards against cycles and excessive nesting/node counts.
#[allow(clippy::too_many_arguments)]
fn import_name_tree(
    b: &mut PdfBuilder,
    src: &Document,
    node: &Object,
    secrets: &Secrets,
    map: &mut HashMap<Ref, Ref>,
    visited: &mut HashSet<u32>,
    budget: &mut usize,
    depth: usize,
) -> Result<Option<Object>> {
    if depth > MAX_TREE_DEPTH {
        return Err(Error::Unsupported(
            "name tree exceeds maximum nesting depth".into(),
        ));
    }
    if *budget == 0 {
        return Err(Error::Unsupported(
            "name tree exceeds maximum traversal budget".into(),
        ));
    }
    *budget -= 1;

    let obj_ref = match node {
        Object::Ref(r) => Some(*r),
        _ => None,
    };
    if let Some(r) = obj_ref {
        if !visited.insert(r.num) {
            return Err(Error::Unsupported(format!(
                "cycle detected in name tree at object {}",
                r.num
            )));
        }
    }

    let result = (|| -> Result<Option<Object>> {
        let resolved = src.resolve(node);
        let Some(d) = resolved.as_dict() else {
            return Ok(None);
        };
        if let Some(names_obj) = d.get("Names") {
            let resolved_names = src.resolve(names_obj);
            if let Some(names) = resolved_names.as_array() {
                let mut out: Vec<Object> = Vec::new();
                let mut i = 0;
                while i + 1 < names.len() {
                    let key = import_object(b, src, &names[i], map)?;
                    let value = src.resolve(&names[i + 1]);
                    // A destination entry is either an array, or a dictionary whose
                    // `/D` holds the array.
                    let rewritten = match &value {
                        Object::Array(_) => remap_dest(src, &value, secrets, 0),
                        Object::Dict(vd) => {
                            if let Some(dd) = vd.get("D") {
                                if let Some(nd) = remap_dest(src, dd, secrets, 0) {
                                    let mut copy = Dict::new();
                                    for (dk, dv) in vd {
                                        if dk == "D" {
                                            copy.insert("D".into(), nd.clone());
                                        } else {
                                            copy.insert(
                                                dk.clone(),
                                                import_object(b, src, dv, map)?,
                                            );
                                        }
                                    }
                                    Some(Object::Dict(copy))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(rw) = rewritten {
                        out.push(key);
                        out.push(rw);
                    }
                    i += 2;
                }
                if out.is_empty() {
                    return Ok(None);
                }
                let first_key = out.first().cloned().unwrap();
                let last_key = out.get(out.len() - 2).cloned().unwrap();
                return Ok(Some(Object::dict([
                    ("Names", Object::Array(out)),
                    ("Limits", Object::Array(vec![first_key, last_key])),
                ])));
            }
        }
        if let Some(kids_obj) = d.get("Kids") {
            let resolved_kids = src.resolve(kids_obj);
            if let Some(kids) = resolved_kids.as_array() {
                let mut kept = Vec::new();
                for kid in kids {
                    if let Some(k) = import_name_tree(
                        b,
                        src,
                        kid,
                        secrets,
                        map,
                        visited,
                        budget,
                        depth + 1,
                    )? {
                        kept.push(k);
                    }
                }
                if kept.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(Object::dict([("Kids", Object::Array(kept))])));
            }
        }
        Ok(None)
    })();

    if let Some(r) = obj_ref {
        visited.remove(&r.num);
    }
    result
}

// ------------------------------------------------------------------- forms

fn read_field_name(b: &PdfBuilder, r: Ref) -> Option<String> {
    let dict = match b.get(r)? {
        Object::Dict(d) => d,
        _ => return None,
    };
    let t = dict.get("T")?;
    let bytes = match t {
        Object::Str(s) => s.clone(),
        Object::Ref(sr) => match b.get(*sr)? {
            Object::Str(s) => s,
            _ => return None,
        },
        _ => return None,
    };
    Some(acroforge_cos::decode_text_string(&bytes))
}

fn set_field_name(b: &mut PdfBuilder, r: Ref, name: &str) {
    if let Some(Object::Dict(mut d)) = b.get(r) {
        d.insert(
            "T".into(),
            Object::Str(acroforge_cos::encode_text_string(name)),
        );
        b.set(r, Object::Dict(d));
    }
}

fn merge_dr(
    b: &mut PdfBuilder,
    src: &Document,
    dr_obj: &Object,
    map: &mut HashMap<Ref, Ref>,
    merged_dr: &mut Dict,
) -> Result<()> {
    let resolved = src.resolve(dr_obj);
    let Some(dr_dict) = resolved.as_dict() else {
        return Ok(());
    };
    for (cat, val) in dr_dict {
        let rv = src.resolve(val);
        if let Some(sub) = rv.as_dict() {
            let entry = merged_dr
                .entry(cat.clone())
                .or_insert_with(|| Object::Dict(Dict::new()));
            if let Object::Dict(existing_sub) = entry {
                for (name, res_val) in sub {
                    if !existing_sub.contains_key(name) {
                        let imported = import_object(b, src, res_val, map)?;
                        existing_sub.insert(name.clone(), imported);
                    }
                }
            }
        } else if !merged_dr.contains_key(cat) {
            let imported = import_object(b, src, val, map)?;
            merged_dr.insert(cat.clone(), imported);
        }
    }
    Ok(())
}

/// Rebuild `/AcroForm` by importing surviving field trees from every source
/// that contributed pages, resolving root field-name collisions explicitly.
fn import_acroforms(
    b: &mut PdfBuilder,
    docs: &[&Document],
    contributing_sources: &[usize],
    maps: &mut [HashMap<Ref, Ref>],
    widget_map: &HashMap<(usize, u32), Vec<Ref>>,
    secrets: &Secrets,
) -> Result<Option<Dict>> {
    let mut fields: Vec<Object> = Vec::new();
    let mut prior_source_names: HashSet<String> = HashSet::new();
    let mut merged_dr = Dict::new();
    let mut merged_co: Vec<Object> = Vec::new();
    let mut need_appearances = false;
    let mut sig_flags: i64 = 0;
    let mut has_sig_flags = false;
    let mut out = Dict::new();

    for &src_idx in contributing_sources {
        let src = docs[src_idx];
        let Some(old_cat) = src
            .catalog_ref()
            .and_then(|r| src.get_ref(r).ok())
            .and_then(|o| o.as_dict().cloned())
        else {
            continue;
        };
        let Some(form_obj) = old_cat.get("AcroForm") else {
            continue;
        };
        // Resolve indirect /AcroForm dictionaries.
        let resolved_form = src.resolve(form_obj);
        let Some(form) = resolved_form.as_dict() else {
            continue;
        };

        let mut this_source_names: HashSet<String> = HashSet::new();
        let mut src_fields_added = false;
        if let Some(fields_obj) = form.get("Fields") {
            // Resolve indirect /Fields arrays.
            let resolved_fields = src.resolve(fields_obj);
            if let Some(list) = resolved_fields.as_array() {
                let mut visited = HashSet::new();
                let mut budget = MAX_TREE_NODES;
                for field in list {
                    let kept_refs = import_field(
                        b,
                        src,
                        src_idx,
                        field,
                        None,
                        &mut maps[src_idx],
                        widget_map,
                        secrets,
                        &mut visited,
                        &mut budget,
                        0,
                    )?;
                    if kept_refs.is_empty() {
                        continue;
                    }
                    src_fields_added = true;
                    // Resolve root field-name collisions across distinct source documents.
                    if let Some(Object::Ref(first_r)) = kept_refs.first() {
                        if let Some(name) = read_field_name(b, *first_r) {
                            let final_name = if prior_source_names.contains(&name) {
                                let mut suffix = 1usize;
                                loop {
                                    let candidate = format!("{name}_{suffix}");
                                    if !prior_source_names.contains(&candidate)
                                        && !this_source_names.contains(&candidate)
                                    {
                                        break candidate;
                                    }
                                    suffix += 1;
                                }
                            } else {
                                name.clone()
                            };
                            if final_name != name {
                                for kr in &kept_refs {
                                    if let Object::Ref(rr) = kr {
                                        set_field_name(b, *rr, &final_name);
                                    }
                                }
                            }
                            this_source_names.insert(final_name);
                        }
                    }
                    fields.extend(kept_refs);
                }
            }
        }
        prior_source_names.extend(this_source_names);

        if !src_fields_added {
            continue;
        }
        if let Some(dr) = form.get("DR") {
            merge_dr(b, src, dr, &mut maps[src_idx], &mut merged_dr)?;
        }
        if let Some(na) = form.get("NeedAppearances").and_then(|o| src.resolve(o).as_bool()) {
            need_appearances |= na;
        }
        if let Some(sf) = form.get("SigFlags").and_then(|o| src.resolve(o).as_i64()) {
            sig_flags |= sf;
            has_sig_flags = true;
        }
        if let Some(co_obj) = form.get("CO") {
            let resolved_co = src.resolve(co_obj);
            if let Some(co_arr) = resolved_co.as_array() {
                for entry in co_arr {
                    if let Object::Ref(r) = entry {
                        if let Some(occs) = widget_map.get(&(src_idx, r.num)) {
                            if let Some(&first_occ) = occs.first() {
                                merged_co.push(Object::Ref(first_occ));
                                continue;
                            }
                        }
                        if let Some(&mapped) = maps[src_idx].get(r) {
                            merged_co.push(Object::Ref(mapped));
                        }
                    }
                }
            }
        }
        for key in ["DA", "Q", "XFA"] {
            if !out.contains_key(key) {
                if let Some(v) = form.get(key) {
                    let imported = import_object(b, src, v, &mut maps[src_idx])?;
                    out.insert(key.to_string(), imported);
                }
            }
        }
    }

    if fields.is_empty() {
        return Ok(None);
    }
    out.insert("Fields".into(), Object::Array(fields));
    if !merged_dr.is_empty() {
        out.insert("DR".into(), Object::Dict(merged_dr));
    }
    if need_appearances {
        out.insert("NeedAppearances".into(), Object::Bool(true));
    }
    if has_sig_flags {
        out.insert("SigFlags".into(), Object::Int(sig_flags));
    }
    if !merged_co.is_empty() {
        out.insert("CO".into(), Object::Array(merged_co));
    }
    Ok(Some(out))
}

#[allow(clippy::too_many_arguments)]
fn import_field(
    b: &mut PdfBuilder,
    src: &Document,
    source: usize,
    field: &Object,
    parent: Option<Ref>,
    map: &mut HashMap<Ref, Ref>,
    widget_map: &HashMap<(usize, u32), Vec<Ref>>,
    secrets: &Secrets,
    visited: &mut HashSet<u32>,
    budget: &mut usize,
    depth: usize,
) -> Result<Vec<Object>> {
    if depth > MAX_TREE_DEPTH {
        return Err(Error::Unsupported(
            "form field tree exceeds maximum nesting depth".into(),
        ));
    }
    if *budget == 0 {
        return Err(Error::Unsupported(
            "form field tree exceeds maximum traversal budget".into(),
        ));
    }
    *budget -= 1;

    let obj_ref = match field {
        Object::Ref(r) => Some(*r),
        _ => None,
    };
    if let Some(r) = obj_ref {
        if !visited.insert(r.num) {
            return Err(Error::Unsupported(format!(
                "cycle detected in form field tree at object {}",
                r.num
            )));
        }
    }

    let result = (|| -> Result<Vec<Object>> {
        let resolved = src.resolve(field);
        let Some(d) = resolved.as_dict() else {
            return Ok(Vec::new());
        };

        // A widget on a deleted page takes its field with it.
        if let Some(page) = d.get("P") {
            if secrets.resolve_page(source, page).is_none() {
                return Ok(Vec::new());
            }
        }

        let has_kids = d.contains_key("Kids");
        // Reuse occurrence-local widget objects imported during Pass 2 so
        // /AcroForm and page /Annots reference the exact same objects.
        if !has_kids {
            if let Some(r) = obj_ref {
                if let Some(occ_refs) = widget_map.get(&(source, r.num)) {
                    if !occ_refs.is_empty() {
                        if let Some(p) = parent {
                            for &occ in occ_refs {
                                if let Some(Object::Dict(mut wdict)) = b.get(occ) {
                                    wdict.insert("Parent".into(), Object::Ref(p));
                                    b.set(occ, Object::Dict(wdict));
                                }
                            }
                            return Ok(occ_refs.iter().copied().map(Object::Ref).collect());
                        }
                        return Ok(vec![Object::Ref(occ_refs[0])]);
                    }
                }
            }
        }

        // Reserve the parent reference BEFORE importing children so every child
        // can receive its /Parent link.
        let mut inserted_into_map = false;
        let new_ref = match obj_ref {
            Some(r) => {
                if let Some(occ_refs) = widget_map.get(&(source, r.num)).filter(|v| !v.is_empty()) {
                    occ_refs[0]
                } else if let Some(m) = map.get(&r) {
                    *m
                } else {
                    let fresh = Ref::new(b.next_number(), 0);
                    b.insert(fresh, Object::Null);
                    map.insert(r, fresh);
                    inserted_into_map = true;
                    fresh
                }
            }
            None => b.add(Object::Null),
        };

        let mut kept_kids: Vec<Object> = Vec::new();
        if let Some(kids_obj) = d.get("Kids") {
            let resolved_kids = src.resolve(kids_obj);
            if let Some(kids) = resolved_kids.as_array() {
                for kid in kids {
                    let child_refs = import_field(
                        b,
                        src,
                        source,
                        kid,
                        Some(new_ref),
                        map,
                        widget_map,
                        secrets,
                        visited,
                        budget,
                        depth + 1,
                    )?;
                    kept_kids.extend(child_refs);
                }
            }
        }

        if kept_kids.is_empty() && has_kids && d.get("P").is_none() {
            // Non-terminal field whose kids all disappeared.
            if inserted_into_map {
                if let Some(r) = obj_ref {
                    map.remove(&r);
                }
            }
            b.set(new_ref, Object::Null);
            return Ok(Vec::new());
        }

        let mut out = Dict::new();
        for (key, value) in d {
            match key.as_str() {
                "Kids" | "Parent" => {}
                "P" => {
                    if let Some(page) = secrets.resolve_page(source, value) {
                        out.insert("P".into(), Object::Ref(page));
                    }
                }
                _ => {
                    out.insert(key.clone(), import_object(b, src, value, map)?);
                }
            }
        }
        if let Some(p) = parent {
            out.insert("Parent".into(), Object::Ref(p));
        }
        if !kept_kids.is_empty() {
            out.insert("Kids".into(), Object::Array(kept_kids));
        }

        b.set(new_ref, Object::Dict(out));
        Ok(vec![Object::Ref(new_ref)])
    })();

    if let Some(r) = obj_ref {
        visited.remove(&r.num);
    }
    result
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

    #[test]
    fn invalid_plan_entry_is_rejected() {
        let doc = doc_with_pages(&[(400, 600)]);
        let docs = [&doc];
        let mut plan = Plan::new();
        plan.push(PlacedPage::page(0, 5));
        assert!(assemble(&docs, &plan).is_err());
        let mut bad_src = Plan::new();
        bad_src.push(PlacedPage::page(2, 0));
        assert!(assemble(&docs, &bad_src).is_err());
    }

    fn obj_ref(o: &Object) -> Option<Ref> {
        match o {
            Object::Ref(r) => Some(*r),
            _ => None,
        }
    }

    #[test]
    fn copied_pages_set_parent_and_preserve_encryption() {
        let plain = doc_with_pages(&[(400, 600), (400, 600)]);
        let docs = [&plain];
        let plan = Plan::all(&docs).unwrap();
        let sec = acroforge_cos::SecurityHandler::new_aes128("pw", "ow", 0xFFFF_FFFC, b"0123456789abcdef");
        let enc_bytes = assemble_encrypted(&docs, &plan, &sec).unwrap();
        let enc = Document::from_bytes_with_password(enc_bytes, b"pw").unwrap();

        let del_plan = Plan::all_but(&enc, &[1]).unwrap();
        let edited = assemble(&[&enc], &del_plan).unwrap();
        assert!(Document::from_bytes(edited.clone()).is_err());
        let reopened = Document::from_bytes_with_password(edited, b"pw").unwrap();
        assert!(reopened.security().is_some());
        let pages = collect_pages(&reopened).unwrap();
        assert_eq!(pages.len(), 1);
        assert!(pages[0].dict.get("Parent").and_then(obj_ref).is_some());

        let unenc = assemble_unencrypted(&[&enc], &del_plan).unwrap();
        let plain_out = Document::from_bytes(unenc).unwrap();
        assert!(plain_out.security().is_none());
    }

    #[test]
    fn outline_preserves_uri_excludes_closed_descendants_and_rejects_cycles() {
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
                    Object::Int(400),
                    Object::Int(600),
                ]),
            ),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(p)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let child = b.add(Object::dict([
            ("Title", Object::Str(b"Leaf".to_vec())),
            ("Dest", Object::Array(vec![Object::Ref(p), Object::name("Fit")])),
        ]));
        let heading = b.add(Object::dict([
            ("Title", Object::Str(b"Closed".to_vec())),
            ("Count", Object::Int(-1)),
            ("First", Object::Ref(child)),
            ("Last", Object::Ref(child)),
        ]));
        let uri_item = b.add(Object::dict([
            ("Title", Object::Str(b"Web".to_vec())),
            (
                "A",
                Object::dict([
                    ("S", Object::name("URI")),
                    ("URI", Object::Str(b"https://tervixa.in".to_vec())),
                ]),
            ),
        ]));
        b.set(
            heading,
            Object::dict([
                ("Title", Object::Str(b"Closed".to_vec())),
                ("Count", Object::Int(-1)),
                ("First", Object::Ref(child)),
                ("Last", Object::Ref(child)),
                ("Next", Object::Ref(uri_item)),
            ]),
        );
        let outlines = b.add(Object::dict([
            ("Type", Object::name("Outlines")),
            ("First", Object::Ref(heading)),
            ("Last", Object::Ref(uri_item)),
            ("Count", Object::Int(2)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
            ("Outlines", Object::Ref(outlines)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let out = Document::from_bytes(assemble(&[&doc], &Plan::all(&[&doc]).unwrap()).unwrap())
            .unwrap();
        let cat = out.get_ref(out.catalog_ref().unwrap()).unwrap();
        let out_root = out.resolve(cat.get("Outlines").unwrap());
        // Heading is closed, so only heading + URI sibling are visible (Count = 2).
        assert_eq!(out_root.get("Count").and_then(|o| o.as_i64()), Some(2));

        // Self-referencing /First cycle must return an error instead of overflowing stack.
        let mut cb = PdfBuilder::new();
        let cpages = cb.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![])),
            ("Count", Object::Int(0)),
        ]));
        let cp = cb.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(cpages)),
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
        cb.set(
            cpages,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(cp)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let cyc = Ref::new(cb.next_number(), 0);
        cb.insert(
            cyc,
            Object::dict([
                ("Title", Object::Str(b"Loop".to_vec())),
                ("First", Object::Ref(cyc)),
            ]),
        );
        let co = cb.add(Object::dict([
            ("Type", Object::name("Outlines")),
            ("First", Object::Ref(cyc)),
        ]));
        let croot = cb.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(cpages)),
            ("Outlines", Object::Ref(co)),
        ]));
        cb.root = Some(croot);
        let cdoc = Document::from_bytes(cb.finish().unwrap()).unwrap();
        assert!(assemble(&[&cdoc], &Plan::all(&[&cdoc]).unwrap()).is_err());
    }

    #[test]
    fn duplicate_page_owns_distinct_annotations_and_popup_parent() {
        let mut b = PdfBuilder::new();
        let pages_ref = Ref::new(b.next_number(), 0);
        b.insert(pages_ref, Object::Null);
        let page_ref = Ref::new(b.next_number(), 0);
        b.insert(page_ref, Object::Null);
        let markup_ref = Ref::new(b.next_number(), 0);
        let popup_ref = Ref::new(b.next_number(), 0);
        b.insert(
            markup_ref,
            Object::dict([
                ("Type", Object::name("Annot")),
                ("Subtype", Object::name("Text")),
                ("P", Object::Ref(page_ref)),
                ("Popup", Object::Ref(popup_ref)),
            ]),
        );
        b.insert(
            popup_ref,
            Object::dict([
                ("Type", Object::name("Annot")),
                ("Subtype", Object::name("Popup")),
                ("P", Object::Ref(page_ref)),
                ("Parent", Object::Ref(markup_ref)),
            ]),
        );
        b.set(
            page_ref,
            Object::dict([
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
                (
                    "Annots",
                    Object::Array(vec![Object::Ref(markup_ref), Object::Ref(popup_ref)]),
                ),
            ]),
        );
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page_ref)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let mut plan = Plan::new();
        plan.push(PlacedPage::page(0, 0));
        plan.push(PlacedPage::page(0, 0));
        let out = Document::from_bytes(assemble(&[&doc], &plan).unwrap()).unwrap();
        let pages = collect_pages(&out).unwrap();
        let a0 = pages[0].annots_of(&out);
        let a1 = pages[1].annots_of(&out);
        assert_eq!(a0.len(), 2);
        assert_eq!(a1.len(), 2);
        let m0 = obj_ref(&a0[0]).unwrap();
        let p0 = obj_ref(&a0[1]).unwrap();
        let m1 = obj_ref(&a1[0]).unwrap();
        let p1 = obj_ref(&a1[1]).unwrap();
        assert_ne!(m0, m1);
        assert_ne!(p0, p1);
        assert_eq!(out.get_ref(m0).unwrap().get("P").and_then(obj_ref), pages[0].r);
        assert_eq!(out.get_ref(m1).unwrap().get("P").and_then(obj_ref), pages[1].r);
        assert_eq!(out.get_ref(p0).unwrap().get("Parent").and_then(obj_ref), Some(m0));
        assert_eq!(out.get_ref(p1).unwrap().get("Parent").and_then(obj_ref), Some(m1));
    }

    #[test]
    fn merges_indirect_acroforms_and_reconnects_field_parents() {
        let make_form_doc = |field_name: &[u8]| -> Document {
            let mut b = PdfBuilder::new();
            let pages_ref = Ref::new(b.next_number(), 0);
            b.insert(pages_ref, Object::Null);
            let page_ref = Ref::new(b.next_number(), 0);
            b.insert(page_ref, Object::Null);
            let parent_field = Ref::new(b.next_number(), 0);
            b.insert(parent_field, Object::Null);
            let widget = b.add(Object::dict([
                ("Type", Object::name("Annot")),
                ("Subtype", Object::name("Widget")),
                ("P", Object::Ref(page_ref)),
                ("Parent", Object::Ref(parent_field)),
            ]));
            b.set(
                parent_field,
                Object::dict([
                    ("FT", Object::name("Tx")),
                    ("T", Object::Str(field_name.to_vec())),
                    ("Kids", Object::Array(vec![Object::Ref(widget)])),
                ]),
            );
            b.set(
                page_ref,
                Object::dict([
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
                    ("Annots", Object::Array(vec![Object::Ref(widget)])),
                ]),
            );
            b.set(
                pages_ref,
                Object::dict([
                    ("Type", Object::name("Pages")),
                    ("Kids", Object::Array(vec![Object::Ref(page_ref)])),
                    ("Count", Object::Int(1)),
                ]),
            );
            let fields_arr = b.add(Object::Array(vec![Object::Ref(parent_field)]));
            let acro = b.add(Object::dict([("Fields", Object::Ref(fields_arr))]));
            let root = b.add(Object::dict([
                ("Type", Object::name("Catalog")),
                ("Pages", Object::Ref(pages_ref)),
                ("AcroForm", Object::Ref(acro)),
            ]));
            b.root = Some(root);
            Document::from_bytes(b.finish().unwrap()).unwrap()
        };
        let a = make_form_doc(b"Name");
        let b_doc = make_form_doc(b"Name");
        let out = Document::from_bytes(assemble(&[&a, &b_doc], &Plan::all(&[&a, &b_doc]).unwrap()).unwrap()).unwrap();
        let cat = out.get_ref(out.catalog_ref().unwrap()).unwrap();
        let form = out.resolve(cat.get("AcroForm").unwrap());
        let fields = form.get("Fields").and_then(|o| o.as_array()).unwrap();
        assert_eq!(fields.len(), 2);
        let f0 = out.resolve(&fields[0]);
        let f1 = out.resolve(&fields[1]);
        assert_eq!(f0.get("T").and_then(|o| o.as_str_bytes()), Some(&b"Name"[..]));
        assert_eq!(f1.get("T").and_then(|o| o.as_str_bytes()), Some(&b"Name_1"[..]));
        let w0 = out.resolve(&f0.get("Kids").unwrap().as_array().unwrap()[0]);
        let w1 = out.resolve(&f1.get("Kids").unwrap().as_array().unwrap()[0]);
        assert_eq!(w0.get("Parent").and_then(obj_ref), obj_ref(&fields[0]));
        assert_eq!(w1.get("Parent").and_then(obj_ref), obj_ref(&fields[1]));
    }
}
