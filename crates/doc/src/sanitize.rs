//! Document sanitization: strip active, hidden, and privacy-sensitive content
//! and rebuild cleanly so removed objects cannot be recovered from prior revisions.

use std::collections::HashSet;

use acroforge_cos::{Dict, Document, Error, Object, Result};
use acroforge_ops::{assemble, collect_pages, Plan};
use serde::{Deserialize, Serialize};

use crate::advanced::optimize_pdf;
use crate::metadata::{self, incremental_writer};

/// Controls which potentially sensitive or active PDF structures are stripped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizeOptions {
    pub remove_javascript: bool,
    pub remove_actions: bool,
    pub remove_links: bool,
    pub remove_embedded_files: bool,
    pub remove_metadata: bool,
    pub remove_annotations: bool,
    pub remove_hidden_layers: bool,
    pub remove_thumbnails: bool,
}

impl Default for SanitizeOptions {
    fn default() -> Self {
        Self {
            remove_javascript: true,
            remove_actions: true,
            remove_links: true,
            remove_embedded_files: true,
            remove_metadata: true,
            remove_annotations: false,
            remove_hidden_layers: true,
            remove_thumbnails: true,
        }
    }
}

/// Summary of items removed by [`sanitize_pdf`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SanitizeReport {
    pub js_removed: usize,
    pub actions_removed: usize,
    pub links_removed: usize,
    pub attachments_removed: usize,
    pub metadata_scrubbed: bool,
    pub annotations_removed: usize,
    pub hidden_layers_removed: usize,
    pub thumbnails_removed: usize,
    pub before_bytes: usize,
    pub after_bytes: usize,
}

fn action_is_js(doc: &Document, obj: &Object) -> bool {
    let resolved = doc.resolve(obj);
    let Some(d) = resolved.as_dict() else { return false };
    d.get("S").and_then(|o| o.as_name()) == Some("JavaScript") || d.contains_key("JS")
}

fn action_is_uri(doc: &Document, obj: &Object) -> bool {
    let resolved = doc.resolve(obj);
    let Some(d) = resolved.as_dict() else { return false };
    d.get("S").and_then(|o| o.as_name()) == Some("URI") || d.contains_key("URI")
}

fn count_name_tree_entries(doc: &Document, node: &Object, seen: &mut HashSet<u32>, depth: usize) -> usize {
    if depth > 32 {
        return 0;
    }
    if let Object::Ref(r) = node {
        if !seen.insert(r.num) {
            return 0;
        }
    }
    let resolved = doc.resolve(node);
    let Some(dict) = resolved.as_dict() else { return 0 };
    let mut total = dict
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.len() / 2))
        .unwrap_or(0);
    if let Some(kids) = dict
        .get("Kids")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
    {
        for kid in kids {
            total += count_name_tree_entries(doc, &kid, seen, depth + 1);
        }
    }
    total
}

fn collect_hidden_ocg_refs(doc: &Document, catalog: &Dict) -> HashSet<u32> {
    let mut hidden = HashSet::new();
    let Some(ocp) = catalog.get("OCProperties").map(|o| doc.resolve(o)) else {
        return hidden;
    };
    let Some(d) = ocp.as_dict().and_then(|p| p.get("D")).map(|o| doc.resolve(o)) else {
        return hidden;
    };
    if let Some(off) = d.as_dict().and_then(|dd| dd.get("OFF")).map(|o| doc.resolve(o)) {
        if let Some(arr) = off.as_array() {
            for item in arr {
                if let Object::Ref(r) = item {
                    hidden.insert(r.num);
                }
            }
        }
    }
    hidden
}

/// Remove active/hidden/metadata structures according to `opts`, then perform a
/// full non-incremental rebuild and garbage collection so purged objects do not
/// linger in prior revisions.
pub fn sanitize_pdf(doc: &Document, opts: &SanitizeOptions) -> Result<(Vec<u8>, SanitizeReport)> {
    if doc.security().is_some() {
        return Err(Error::Unsupported(
            "sanitizing encrypted PDFs requires removing protection first".into(),
        ));
    }
    let before_bytes = doc.raw_bytes().len();
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut catalog = doc
        .get_ref(cat_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();
    let mut report = SanitizeReport {
        before_bytes,
        ..SanitizeReport::default()
    };

    let mut writer = incremental_writer(doc);
    let mut catalog_changed = false;

    // 1. /Names tree: JavaScript & EmbeddedFiles.
    if let Some(names_entry) = catalog.get("Names").cloned() {
        let resolved_names = doc.resolve(&names_entry);
        if let Some(mut names_dict) = resolved_names.as_dict().cloned() {
            let mut names_changed = false;
            if opts.remove_javascript {
                if let Some(js_tree) = names_dict.remove("JavaScript") {
                    let mut seen = HashSet::new();
                    report.js_removed += count_name_tree_entries(doc, &js_tree, &mut seen, 0).max(1);
                    names_changed = true;
                }
            }
            if opts.remove_embedded_files {
                if let Some(ef_tree) = names_dict.remove("EmbeddedFiles") {
                    let mut seen = HashSet::new();
                    report.attachments_removed +=
                        count_name_tree_entries(doc, &ef_tree, &mut seen, 0).max(1);
                    names_changed = true;
                }
            }
            if names_changed {
                if names_dict.is_empty() {
                    catalog.remove("Names");
                } else {
                    let nr = writer.allocate(Object::Dict(names_dict));
                    catalog.insert("Names".into(), Object::Ref(nr));
                }
                catalog_changed = true;
            }
        }
    }

    // 2. /OpenAction and /AA on Catalog.
    if let Some(oa) = catalog.get("OpenAction").cloned() {
        let is_js = action_is_js(doc, &oa);
        let is_uri = action_is_uri(doc, &oa);
        if (is_js && opts.remove_javascript)
            || (is_uri && opts.remove_links)
            || opts.remove_actions
        {
            catalog.remove("OpenAction");
            catalog_changed = true;
            if is_js {
                report.js_removed += 1;
            } else if is_uri {
                report.links_removed += 1;
            } else {
                report.actions_removed += 1;
            }
        }
    }
    if let Some(aa) = catalog.get("AA").cloned() {
        if opts.remove_actions {
            catalog.remove("AA");
            catalog_changed = true;
            report.actions_removed += 1;
        } else if opts.remove_javascript {
            if let Some(mut aa_dict) = doc.resolve(&aa).as_dict().cloned() {
                let before = aa_dict.len();
                aa_dict.retain(|_, v| !action_is_js(doc, v));
                let removed = before - aa_dict.len();
                if removed > 0 {
                    report.js_removed += removed;
                    if aa_dict.is_empty() {
                        catalog.remove("AA");
                    } else {
                        let r = writer.allocate(Object::Dict(aa_dict));
                        catalog.insert("AA".into(), Object::Ref(r));
                    }
                    catalog_changed = true;
                }
            }
        }
    }

    // 3. Catalog XMP /Metadata.
    if opts.remove_metadata && catalog.remove("Metadata").is_some() {
        catalog_changed = true;
        report.metadata_scrubbed = true;
    }

    // 4. Hidden layers (/OCProperties /D /OFF).
    let hidden_ocgs = if opts.remove_hidden_layers {
        collect_hidden_ocg_refs(doc, &catalog)
    } else {
        HashSet::new()
    };
    if !hidden_ocgs.is_empty() {
        if let Some(ocp_entry) = catalog.get("OCProperties").cloned() {
            if let Some(mut ocp_dict) = doc.resolve(&ocp_entry).as_dict().cloned() {
                if let Some(ocgs) = ocp_dict
                    .get("OCGs")
                    .map(|o| doc.resolve(o))
                    .and_then(|o| o.as_array().map(|a| a.to_vec()))
                {
                    let kept: Vec<Object> = ocgs
                        .into_iter()
                        .filter(|o| !matches!(o, Object::Ref(r) if hidden_ocgs.contains(&r.num)))
                        .collect();
                    ocp_dict.insert("OCGs".into(), Object::Array(kept));
                }
                if let Some(d_entry) = ocp_dict.get("D").cloned() {
                    if let Some(mut d_dict) = doc.resolve(&d_entry).as_dict().cloned() {
                        d_dict.remove("OFF");
                        if let Some(order) = d_dict
                            .get("Order")
                            .map(|o| doc.resolve(o))
                            .and_then(|o| o.as_array().map(|a| a.to_vec()))
                        {
                            let kept: Vec<Object> = order
                                .into_iter()
                                .filter(|o| !matches!(o, Object::Ref(r) if hidden_ocgs.contains(&r.num)))
                                .collect();
                            d_dict.insert("Order".into(), Object::Array(kept));
                        }
                        let dr = writer.allocate(Object::Dict(d_dict));
                        ocp_dict.insert("D".into(), Object::Ref(dr));
                    }
                }
                let ocpr = writer.allocate(Object::Dict(ocp_dict));
                catalog.insert("OCProperties".into(), Object::Ref(ocpr));
                catalog_changed = true;
                report.hidden_layers_removed += hidden_ocgs.len();
            }
        }
    }

    if catalog_changed {
        writer.put(cat_ref.num, Object::Dict(catalog));
    }

    // 5. Per-page scrubbing: /AA, /Thumb, /Metadata, /Annots, hidden-layer XObjects.
    let pages = collect_pages(doc)?;
    for page in &pages {
        let Some(page_ref) = page.r else { continue };
        let mut pdict = page.dict.clone();
        let mut pchanged = false;

        if opts.remove_thumbnails && pdict.remove("Thumb").is_some() {
            report.thumbnails_removed += 1;
            pchanged = true;
        }
        if opts.remove_metadata && pdict.remove("Metadata").is_some() {
            report.metadata_scrubbed = true;
            pchanged = true;
        }
        if let Some(aa) = pdict.get("AA").cloned() {
            if opts.remove_actions {
                pdict.remove("AA");
                report.actions_removed += 1;
                pchanged = true;
            } else if opts.remove_javascript {
                if let Some(mut aa_dict) = doc.resolve(&aa).as_dict().cloned() {
                    let before = aa_dict.len();
                    aa_dict.retain(|_, v| !action_is_js(doc, v));
                    if aa_dict.len() < before {
                        report.js_removed += before - aa_dict.len();
                        if aa_dict.is_empty() {
                            pdict.remove("AA");
                        } else {
                            let r = writer.allocate(Object::Dict(aa_dict));
                            pdict.insert("AA".into(), Object::Ref(r));
                        }
                        pchanged = true;
                    }
                }
            }
        }

        // Hidden-layer XObjects referenced via `/OC`.
        if !hidden_ocgs.is_empty() {
            if let Some(res_entry) = pdict.get("Resources").cloned() {
                if let Some(mut res_dict) = doc.resolve(&res_entry).as_dict().cloned() {
                    if let Some(xobj_entry) = res_dict.get("XObject").cloned() {
                        if let Some(mut xdict) = doc.resolve(&xobj_entry).as_dict().cloned() {
                            let before = xdict.len();
                            xdict.retain(|_, val| {
                                let obj = doc.resolve(val);
                                let oc_ref = obj
                                    .as_dict()
                                    .and_then(|d| d.get("OC"))
                                    .or_else(|| match &obj {
                                        Object::Stream(s) => s.dict.get("OC"),
                                        _ => None,
                                    });
                                !matches!(oc_ref, Some(Object::Ref(r)) if hidden_ocgs.contains(&r.num))
                            });
                            if xdict.len() < before {
                                res_dict.insert("XObject".into(), Object::Dict(xdict));
                                let rr = writer.allocate(Object::Dict(res_dict));
                                pdict.insert("Resources".into(), Object::Ref(rr));
                                pchanged = true;
                            }
                        }
                    }
                }
            }
        }

        // Annotations: links, file attachments, JS/actions, or all non-widget annotations.
        let annots = page.annots();
        if !annots.is_empty() {
            let mut kept = Vec::with_capacity(annots.len());
            let mut annots_changed = false;
            for entry in annots {
                let resolved = doc.resolve(&entry);
                let Some(adict) = resolved.as_dict() else {
                    kept.push(entry);
                    continue;
                };
                let subtype = adict.get("Subtype").and_then(|o| o.as_name()).unwrap_or("");
                let is_widget = subtype == "Widget";
                let is_link = subtype == "Link";
                let is_attach = subtype == "FileAttachment";

                if opts.remove_links && is_link {
                    report.links_removed += 1;
                    annots_changed = true;
                    continue;
                }
                if opts.remove_embedded_files && is_attach {
                    report.attachments_removed += 1;
                    annots_changed = true;
                    continue;
                }
                if opts.remove_annotations && !is_widget {
                    report.annotations_removed += 1;
                    annots_changed = true;
                    continue;
                }

                // Scrub `/A` and `/AA` inside kept annotations/widgets.
                let mut updated = adict.clone();
                let mut a_changed = false;
                if let Some(a_val) = updated.get("A").cloned() {
                    let js = action_is_js(doc, &a_val);
                    let uri = action_is_uri(doc, &a_val);
                    if (js && opts.remove_javascript)
                        || (uri && opts.remove_links)
                        || (opts.remove_actions && !uri)
                    {
                        updated.remove("A");
                        a_changed = true;
                        if js {
                            report.js_removed += 1;
                        } else if uri {
                            report.links_removed += 1;
                        } else {
                            report.actions_removed += 1;
                        }
                    }
                }
                if let Some(aa_val) = updated.get("AA").cloned() {
                    if opts.remove_actions {
                        updated.remove("AA");
                        a_changed = true;
                        report.actions_removed += 1;
                    } else if opts.remove_javascript {
                        if let Some(mut aa_dict) = doc.resolve(&aa_val).as_dict().cloned() {
                            let before = aa_dict.len();
                            aa_dict.retain(|_, v| !action_is_js(doc, v));
                            if aa_dict.len() < before {
                                report.js_removed += before - aa_dict.len();
                                if aa_dict.is_empty() {
                                    updated.remove("AA");
                                } else {
                                    let r = writer.allocate(Object::Dict(aa_dict));
                                    updated.insert("AA".into(), Object::Ref(r));
                                }
                                a_changed = true;
                            }
                        }
                    }
                }

                if a_changed {
                    annots_changed = true;
                    if let Object::Ref(r) = entry {
                        writer.put_ref(r, Object::Dict(updated));
                        kept.push(Object::Ref(r));
                    } else {
                        kept.push(Object::Dict(updated));
                    }
                } else {
                    kept.push(entry);
                }
            }
            if annots_changed {
                if kept.is_empty() {
                    pdict.remove("Annots");
                } else {
                    pdict.insert("Annots".into(), Object::Array(kept));
                }
                pchanged = true;
            }
        }

        if pchanged {
            writer.put(page_ref.num, Object::Dict(pdict));
        }
    }

    let staged_bytes = writer.finish()?;
    let staged = Document::from_bytes(staged_bytes)?;

    // Full non-incremental rebuild so dropped objects & old revisions are gone.
    let plan = Plan::all(&[&staged])?;
    let mut rebuilt = assemble(&[&staged], &plan)?;

    if opts.remove_metadata {
        let rd = Document::from_bytes(rebuilt)?;
        if metadata::read(&rd) != metadata::Metadata::default() {
            report.metadata_scrubbed = true;
        }
        rebuilt = metadata::write(&rd, &metadata::Metadata::default())?;
    }

    let opt_in = Document::from_bytes(rebuilt)?;
    let opt = optimize_pdf(&opt_in)?;
    let final_bytes = opt.bytes;
    report.after_bytes = final_bytes.len();
    Ok((final_bytes, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::PdfBuilder;

    #[test]
    fn sanitize_strips_js_actions_links_attachments_metadata_and_hidden_layers() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let js_action = b.add(Object::dict([
            ("S", Object::name("JavaScript")),
            ("JS", Object::Str(b"app.alert('EVIL-JS');".to_vec())),
        ]));
        let js_tree = b.add(Object::dict([(
            "Names",
            Object::Array(vec![Object::Str(b"init".to_vec()), Object::Ref(js_action)]),
        )]));
        let xmp = b.add_stream(
            Object::dict([("Type", Object::name("Metadata")), ("Subtype", Object::name("XML"))])
                .as_dict()
                .unwrap()
                .clone(),
            b"<x:xmpmeta>SECRET-XMP-AUTHOR</x:xmpmeta>".to_vec(),
        );
        let hidden_ocg = b.add(Object::dict([
            ("Type", Object::name("OCG")),
            ("Name", Object::Str(b"SecretLayer".to_vec())),
        ]));
        let hidden_img = b.add_stream(
            Object::dict([
                ("Type", Object::name("XObject")),
                ("Subtype", Object::name("Image")),
                ("Width", Object::Int(1)),
                ("Height", Object::Int(1)),
                ("ColorSpace", Object::name("DeviceGray")),
                ("BitsPerComponent", Object::Int(8)),
                ("OC", Object::Ref(hidden_ocg)),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            vec![200],
        );
        let empty_c = b.add_stream(Dict::new(), b"BT ET".to_vec());
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(595), Object::Int(842)])),
            ("Resources", Object::dict([("XObject", Object::dict([("H0", Object::Ref(hidden_img))]))])),
            ("Contents", Object::Ref(empty_c)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
            ("OpenAction", Object::Ref(js_action)),
            ("Metadata", Object::Ref(xmp)),
            ("Names", Object::dict([("JavaScript", Object::Ref(js_tree))])),
            (
                "OCProperties",
                Object::dict([
                    ("OCGs", Object::Array(vec![Object::Ref(hidden_ocg)])),
                    ("D", Object::dict([("OFF", Object::Array(vec![Object::Ref(hidden_ocg)]))])),
                ]),
            ),
        ]));
        b.root = Some(root);
        b.info = Some(b.add(Object::dict([("Author", Object::Str(b"PRIVATE-AUTHOR".to_vec()))])));

        let d0 = Document::from_bytes(b.finish().unwrap()).unwrap();
        let d1 = crate::annotate::add_link(&d0, 0, [10.0, 10.0, 100.0, 30.0], "https://evil.example").unwrap();
        let d2 = crate::advanced::add_attachment(&Document::from_bytes(d1).unwrap(), "drop.bin", b"PAYLOAD-DROP", "").unwrap();
        let src = Document::from_bytes(d2).unwrap();

        let (clean_bytes, rep) = sanitize_pdf(&src, &SanitizeOptions::default()).unwrap();
        assert!(rep.js_removed >= 2);
        assert!(rep.links_removed >= 1);
        assert!(rep.attachments_removed >= 1);
        assert!(rep.metadata_scrubbed);
        assert_eq!(rep.hidden_layers_removed, 1);

        assert!(!clean_bytes.windows(7).any(|w| w == b"EVIL-JS"));
        assert!(!clean_bytes.windows(17).any(|w| w == b"SECRET-XMP-AUTHOR"));
        assert!(!clean_bytes.windows(14).any(|w| w == b"PRIVATE-AUTHOR"));
        assert!(!clean_bytes.windows(12).any(|w| w == b"PAYLOAD-DROP"));
        let reopened = Document::from_bytes(clean_bytes).unwrap();
        assert!(crate::advanced::list_attachments(&reopened).is_empty());
        assert!(crate::annotate::list_annots(&reopened).unwrap().is_empty());
        assert!(metadata::read(&reopened).author.is_empty());
    }
}
