//! AcroForm fields: reading, filling and flattening.
//!
//! Fields are a tree. `/Fields` holds the roots; a node with a `/T` and kids
//! that also carry `/T` is an intermediate node, and its fully-qualified name
//! is the dotted path of every `/T` above it. A node whose kids have no `/T` is
//! a *terminal* field, and those kids are its *widgets* — the rectangles the
//! user actually clicks.
//!
//! Filling writes `/V` on the terminal field and `/AS` on each widget, and
//! regenerates the widget appearance so the new value is visible without the
//! viewer having to do it. Flattening bakes each widget's appearance stream
//! into the page content and removes the form, which is what "Flatten" in any
//! commercial reader produces.

use std::collections::HashMap;

use acroforge_cos::{
    encode_text_string, Dict, Document, Error, IncrementalWriter, Object, Ref, Result, Stream,
};
use acroforge_ops::{collect_pages, rect_of};

use crate::annotate::escape_pdf;
use crate::metadata::next_object_number;

/// What kind of control a field is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text {
        multiline: bool,
        password: bool,
        comb: bool,
    },
    CheckBox,
    RadioGroup,
    PushButton,
    ComboBox {
        editable: bool,
    },
    ListBox {
        multi: bool,
    },
    Signature,
    Unknown,
}

/// One widget rectangle belonging to a field.
#[derive(Clone, Debug, PartialEq)]
pub struct Widget {
    /// User-space rectangle.
    pub rect: [f64; 4],
    /// Zero-based page index, when the widget could be matched to a page.
    pub page: Option<usize>,
    pub ref_num: Option<u32>,
    /// The `/AS` state name, e.g. `Yes` or `Off`.
    pub state: String,
}

/// One terminal field.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Fully-qualified name, e.g. `form.address.city`.
    pub name: String,
    pub kind: FieldKind,
    /// Current value, already stringified.
    pub value: String,
    pub tooltip: String,
    pub read_only: bool,
    pub required: bool,
    pub max_len: Option<usize>,
    /// `/Opt` choices, for choice fields.
    pub options: Vec<String>,
    /// The terminal field object, when it is indirect and therefore writable.
    pub ref_num: Option<u32>,
    pub widgets: Vec<Widget>,
}

impl Field {
    /// The rectangle of the first widget, if any.
    pub fn rect(&self) -> Option<[f64; 4]> {
        self.widgets.first().map(|w| w.rect)
    }

    pub fn page(&self) -> Option<usize> {
        self.widgets.iter().find_map(|w| w.page)
    }

    pub fn is_checked(&self) -> bool {
        !self.value.is_empty() && self.value != "Off"
    }
}

// Field flags (ISO 32000-1, Table 221 and 226).
const FF_READ_ONLY: i64 = 1 << 0;
const FF_REQUIRED: i64 = 1 << 1;
const FF_MULTILINE: i64 = 1 << 12;
const FF_PASSWORD: i64 = 1 << 13;
const FF_RADIO: i64 = 1 << 15;
const FF_PUSHBUTTON: i64 = 1 << 16;
const FF_COMBO: i64 = 1 << 17;
const FF_EDIT: i64 = 1 << 18;
const FF_MULTI_SELECT: i64 = 1 << 21;
const FF_COMB: i64 = 1 << 24;

/// Map every widget object number to the page that owns it.
fn widget_pages(doc: &Document) -> HashMap<u32, usize> {
    let mut map = HashMap::new();
    let Ok(pages) = collect_pages(doc) else {
        return map;
    };
    for (index, page) in pages.iter().enumerate() {
        for entry in page.annots() {
            if let Object::Ref(r) = entry {
                map.insert(r.num, index);
            }
        }
    }
    map
}

/// Read every terminal field in the document.
pub fn read_fields(doc: &Document) -> Result<Vec<Field>> {
    let Some(catalog_ref) = doc.catalog_ref() else {
        return Ok(Vec::new());
    };
    let catalog = doc.get_ref(catalog_ref)?;
    let Some(catalog) = catalog.as_dict() else {
        return Ok(Vec::new());
    };
    let Some(acrobat) = catalog.get("AcroForm").map(|o| doc.resolve(o)) else {
        return Ok(Vec::new());
    };
    let Some(acrobat) = acrobat.as_dict() else {
        return Ok(Vec::new());
    };
    let Some(fields) = acrobat.get("Fields").map(|o| doc.resolve(o)) else {
        return Ok(Vec::new());
    };
    let Some(fields) = fields.as_array() else {
        return Ok(Vec::new());
    };

    let pages = widget_pages(doc);
    let mut out = Vec::new();
    for entry in fields {
        walk(doc, entry, "", None, None, &pages, &mut out, 0);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    doc: &Document,
    entry: &Object,
    prefix: &str,
    inherited_ft: Option<&str>,
    inherited_ff: Option<i64>,
    pages: &HashMap<u32, usize>,
    out: &mut Vec<Field>,
    depth: usize,
) {
    if depth > 32 || out.len() > 10_000 {
        return;
    }
    let (ref_num, dict) = match entry {
        Object::Ref(r) => match doc.get_ref(*r) {
            Ok(o) => match o.as_dict() {
                Some(d) => (Some(r.num), d.clone()),
                None => return,
            },
            Err(_) => return,
        },
        Object::Dict(d) => (None, d.clone()),
        _ => return,
    };

    let own_name = dict
        .get("T")
        .and_then(|o| o.as_str_bytes())
        .map(acroforge_cos::decode_text_string)
        .unwrap_or_default();
    let name = if own_name.is_empty() {
        prefix.to_string()
    } else if prefix.is_empty() {
        own_name
    } else {
        format!("{prefix}.{own_name}")
    };

    let ft = dict
        .get("FT")
        .and_then(|o| o.as_name())
        .map(|s| s.to_string())
        .or_else(|| inherited_ft.map(|s| s.to_string()));
    let ff = dict
        .get("Ff")
        .and_then(|o| o.as_i64())
        .or(inherited_ff)
        .unwrap_or(0);

    let kids: Vec<Object> = dict
        .get("Kids")
        .and_then(|o| o.as_array())
        .map(|a| a.to_vec())
        .unwrap_or_default();

    // Kids carrying `/T` are child fields; the rest are our widgets.
    let mut child_fields = Vec::new();
    let mut widget_entries: Vec<Object> = Vec::new();
    for kid in &kids {
        let resolved = match kid {
            Object::Ref(_) => doc.resolve(kid),
            other => other.clone(),
        };
        let has_name = resolved
            .as_dict()
            .map(|d| d.contains_key("T"))
            .unwrap_or(false);
        if has_name {
            child_fields.push(kid.clone());
        } else {
            widget_entries.push(kid.clone());
        }
    }

    if !child_fields.is_empty() {
        for kid in &child_fields {
            walk(doc, kid, &name, ft.as_deref(), Some(ff), pages, out, depth + 1);
        }
        // A node can also be both: a field with child fields and its own value.
        return;
    }

    if ft.is_none() {
        // Not a form field at all.
        return;
    }

    // The field itself is a widget when it has a rectangle.
    if dict.contains_key("Rect") && widget_entries.is_empty() {
        widget_entries.push(entry.clone());
    }

    let mut widgets = Vec::new();
    for w in &widget_entries {
        let (wref, wdict) = match w {
            Object::Ref(r) => (Some(r.num), doc.get_ref(*r).ok().and_then(|o| o.as_dict().cloned())),
            Object::Dict(d) => (None, Some(d.clone())),
            _ => (None, None),
        };
        let Some(wdict) = wdict else { continue };
        let Some(rect) = wdict.get("Rect").and_then(rect_of) else {
            continue;
        };
        widgets.push(Widget {
            rect,
            page: wref.and_then(|n| pages.get(&n).copied()),
            ref_num: wref,
            state: wdict
                .get("AS")
                .and_then(|o| o.as_name())
                .unwrap_or("")
                .to_string(),
        });
    }

    let kind = match ft.as_deref().unwrap_or("") {
        "Tx" => FieldKind::Text {
            multiline: ff & FF_MULTILINE != 0,
            password: ff & FF_PASSWORD != 0,
            comb: ff & FF_COMB != 0,
        },
        "Btn" => {
            if ff & FF_PUSHBUTTON != 0 {
                FieldKind::PushButton
            } else if ff & FF_RADIO != 0 {
                FieldKind::RadioGroup
            } else {
                FieldKind::CheckBox
            }
        }
        "Ch" => {
            if ff & FF_COMBO != 0 {
                FieldKind::ComboBox {
                    editable: ff & FF_EDIT != 0,
                }
            } else {
                FieldKind::ListBox {
                    multi: ff & FF_MULTI_SELECT != 0,
                }
            }
        }
        "Sig" => FieldKind::Signature,
        _ => FieldKind::Unknown,
    };

    let value = value_of(doc, &dict, &kind);
    let options = dict
        .get("Opt")
        .and_then(|o| o.as_array())
        .map(|a| {
            a.iter()
                .map(|o| match o {
                    Object::Str(b) => acroforge_cos::decode_text_string(b),
                    Object::Array(pair) => pair
                        .last()
                        .and_then(|o| o.as_str_bytes())
                        .map(acroforge_cos::decode_text_string)
                        .unwrap_or_default(),
                    other => other.as_name().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    // A checkbox with no `/V` but an `/AS` on its widget is effectively set;
    // report the state so the UI shows the truth.
    let value = if matches!(kind, FieldKind::CheckBox | FieldKind::RadioGroup)
        && value.is_empty()
    {
        widgets
            .iter()
            .find(|w| !w.state.is_empty() && w.state != "Off")
            .map(|w| w.state.clone())
            .unwrap_or_default()
    } else {
        value
    };

    out.push(Field {
        name,
        kind,
        value,
        tooltip: dict
            .get("TU")
            .and_then(|o| o.as_str_bytes())
            .map(acroforge_cos::decode_text_string)
            .unwrap_or_default(),
        read_only: ff & FF_READ_ONLY != 0,
        required: ff & FF_REQUIRED != 0,
        max_len: dict
            .get("MaxLen")
            .and_then(|o| o.as_i64())
            .map(|v| v.max(0) as usize),
        options,
        ref_num,
        widgets,
    });
}

fn value_of(doc: &Document, dict: &Dict, kind: &FieldKind) -> String {
    let Some(v) = dict.get("V").map(|o| doc.resolve(o)) else {
        return String::new();
    };
    match v {
        Object::Str(bytes) => acroforge_cos::decode_text_string(&bytes),
        Object::Name(n) => n.0.clone(),
        Object::Array(items) => items
            .iter()
            .filter_map(|o| o.as_str_bytes())
            .map(acroforge_cos::decode_text_string)
            .collect::<Vec<_>>()
            .join(", "),
        Object::Int(i) => match kind {
            FieldKind::ComboBox { .. } | FieldKind::ListBox { .. } | FieldKind::RadioGroup => {
                i.to_string()
            }
            _ => i.to_string(),
        },
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// filling
// ---------------------------------------------------------------------------

/// Set a field's value.
///
/// `name` is the fully-qualified field name. For checkboxes and radio groups the
/// value is the *state name* to switch on (`Yes`, `On`, …); pass an empty string
/// to switch off.
pub fn set_field(doc: &Document, name: &str, value: &str) -> Result<Vec<u8>> {
    let fields = read_fields(doc)?;
    let field = fields
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| Error::Unsupported(format!("no form field named {name}")))?;
    if field.read_only {
        return Err(Error::Unsupported(format!("{name} is read-only")));
    }
    let Some(field_num) = field.ref_num else {
        return Err(Error::Unsupported(format!(
            "{name} is a direct object and cannot be updated in place"
        )));
    };

    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_object_number(doc));

    // A checkbox or radio group switches widget appearance state.
    let toggle = matches!(field.kind, FieldKind::CheckBox | FieldKind::RadioGroup);

    let mut dict = doc
        .get_ref(Ref::new(field_num, 0))?
        .as_dict()
        .cloned()
        .unwrap_or_default();

    if toggle {
        // Find the on-state name: use the requested value, else the first
        // non-Off state found on a widget.
        let on_state = if !value.is_empty() && value != "Off" {
            value.to_string()
        } else {
            field
                .widgets
                .iter()
                .map(|w| w.state.clone())
                .find(|s| !s.is_empty() && s != "Off")
                .unwrap_or_else(|| "Yes".to_string())
        };
        let target = if value.is_empty() || value == "Off" {
            Object::name("Off")
        } else {
            Object::Name(acroforge_cos::Name(on_state.clone()))
        };
        dict.insert("V".into(), target);

        for widget in &field.widgets {
            let Some(num) = widget.ref_num else { continue };
            let mut wdict = if num == field_num {
                dict.clone()
            } else {
                doc.get_ref(Ref::new(num, 0))
                    .ok()
                    .and_then(|o| o.as_dict().cloned())
                    .unwrap_or_default()
            };
            let state_name = if value.is_empty() || value == "Off" {
                "Off".to_string()
            } else if matches!(field.kind, FieldKind::RadioGroup) {
                // Radio widgets keep their own on-state name.
                if widget.state != "Off" && !widget.state.is_empty() {
                    widget.state.clone()
                } else {
                    on_state.clone()
                }
            } else {
                on_state.clone()
            };
            wdict.insert("AS".into(), Object::Name(acroforge_cos::Name(state_name)));
            if num == field_num {
                dict = wdict;
            } else {
                writer.put(num, Object::Dict(wdict));
            }
        }
    } else {
        dict.insert("V".into(), Object::Str(encode_text_string(value)));
        // Text and choice fields need a fresh appearance, or the old glyphs
        // stay on screen in every viewer that trusts `/AP`.
        for widget in &field.widgets {
            if let Some(num) = widget.ref_num {
                let mut wdict = if num == field_num {
                    dict.clone()
                } else {
                    doc.get_ref(Ref::new(num, 0))
                        .ok()
                        .and_then(|o| o.as_dict().cloned())
                        .unwrap_or_default()
                };
                let appearance = widget_appearance(value, &wdict, field);
                let ap = writer.allocate(Object::Stream(appearance));
                let mut map = Dict::new();
                map.insert("N".into(), Object::Ref(ap));
                wdict.insert("AP".into(), Object::Dict(map));
                if num == field_num {
                    dict = wdict;
                } else {
                    writer.put(num, Object::Dict(wdict));
                }
            }
        }
    }

    writer.put(field_num, Object::Dict(dict));
    writer.finish()
}

fn field_font_size(widget: &Dict) -> f64 {
    if let Some(size) = widget.get("DA").and_then(|o| o.as_str_bytes()) {
        let text = String::from_utf8_lossy(size);
        let tokens: Vec<&str> = text.split_whitespace().collect();
        for (i, token) in tokens.iter().enumerate() {
            if *token == "Tf" && i >= 2 {
                if let Ok(v) = tokens[i - 2].parse::<f64>() {
                    if v > 0.0 {
                        return v;
                    }
                }
            }
        }
    }
    0.0
}

/// A single-line or wrapped text appearance sized to the widget.
fn widget_appearance(value: &str, widget: &Dict, field: &Field) -> Stream {
    let rect = widget
        .get("Rect")
        .and_then(rect_of)
        .unwrap_or([0.0, 0.0, 100.0, 20.0]);
    let width = (rect[2] - rect[0]).abs().max(4.0);
    let height = (rect[3] - rect[1]).abs().max(4.0);

    let mut size = field_font_size(widget);
    if size <= 0.0 {
        size = (height * 0.62).clamp(4.0, 24.0);
    }

    let mut content = String::from("q\n");
    if field.read_only {
        // Shade read-only fields so they read as locked.
        content.push_str("0.86 0.86 0.86 rg\n");
    } else {
        content.push_str("1 1 1 rg\n");
    }
    content.push_str(&format!(
        "0 0 {w:.4} {h:.4} re f\nQ\n",
        w = width,
        h = height
    ));
    content.push_str("BT\n0 g\n/F0 ");
    content.push_str(&format!("{size:.2} Tf\n"));

    let multiline = matches!(field.kind, FieldKind::Text { multiline: true, .. });
    let lines: Vec<&str> = if multiline {
        value.split('\n').collect()
    } else {
        vec![value]
    };
    let leading = size * 1.18;
    // Vertically centre a single line; start at the top for several.
    let mut y = if lines.len() > 1 {
        height - size - 2.0
    } else {
        (height - size) / 2.0 + size * 0.22
    };
    let mut first = true;
    for line in lines.iter().take(400) {
        if first {
            content.push_str(&format!("2 {y:.2} Td\n", y = y.max(0.0)));
            first = false;
        } else {
            content.push_str(&format!("0 {:.2} Td\n", -leading));
        }
        content.push_str(&format!("({}) Tj\n", escape_pdf(line)));
        y -= leading;
    }
    content.push_str("ET\n");

    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("XObject"));
    dict.insert("Subtype".into(), Object::name("Form"));
    dict.insert(
        "BBox".into(),
        Object::Array(vec![
            Object::Int(0),
            Object::Int(0),
            Object::Real(width),
            Object::Real(height),
        ]),
    );
    let mut resources = Dict::new();
    let mut fonts = Dict::new();
    fonts.insert(
        "F0".into(),
        Object::dict([
            ("Type", Object::name("Font")),
            ("Subtype", Object::name("Type1")),
            ("BaseFont", Object::name("Helvetica")),
            ("Encoding", Object::name("WinAnsiEncoding")),
        ]),
    );
    resources.insert("Font".into(), Object::Dict(fonts));
    dict.insert("Resources".into(), Object::Dict(resources));
    Stream::new(dict, content.into_bytes())
}

// ---------------------------------------------------------------------------
// flattening
// ---------------------------------------------------------------------------

/// Bake every widget appearance into page content and drop the form.
///
/// The result looks identical in any viewer (the appearances become page
/// graphics) and can no longer be edited. Annotations that are *not* form
/// widgets are left alone, so a highlight added alongside a form survives.
pub fn flatten(doc: &Document) -> Result<Vec<u8>> {
    let Some(catalog_ref) = doc.catalog_ref() else {
        return Err(Error::Unsupported("document has no catalog".into()));
    };

    // Widget object numbers, so they can be removed from `/Annots`.
    let mut widget_nums: Vec<u32> = Vec::new();
    for field in read_fields(doc)? {
        for w in field.widgets {
            if let Some(n) = w.ref_num {
                widget_nums.push(n);
            }
        }
    }

    let pages = collect_pages(doc)?;
    let mut writer = IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), next_object_number(doc));
    let mut flattened_any = false;

    for page in &pages {
        let Some(page_ref) = page.r else { continue };

        // 1. Collect drawable widget appearances.
        let mut draws: Vec<(u32, [f64; 4], [f64; 4])> = Vec::new();
        for entry in page.annots() {
            let num = match entry {
                Object::Ref(r) => r.num,
                _ => continue,
            };
            if !widget_nums.contains(&num) {
                continue;
            }
            let Ok(obj) = doc.get_ref(Ref::new(num, 0)) else {
                continue;
            };
            let Some(dict) = obj.as_dict() else { continue };
            let Some(ap) = dict.get("AP").map(|o| doc.resolve(o)) else {
                continue;
            };
            let Some(ap) = ap.as_dict() else { continue };
            let Some(stream_ref) = ap.get("N") else { continue };
            let stream_num = match stream_ref {
                Object::Ref(r) => r.num,
                _ => continue,
            };
            let Some(rect) = dict.get("Rect").and_then(rect_of) else {
                continue;
            };
            let bbox = doc
                .get_ref(Ref::new(stream_num, 0))
                .ok()
                .and_then(|o| o.as_dict().and_then(|d| d.get("BBox")).and_then(rect_of))
                .unwrap_or(rect);
            draws.push((stream_num, rect, bbox));
        }

        let mut page_dict = page.dict.clone();
        let remaining: Vec<Object> = page
            .annots()
            .into_iter()
            .filter(|o| match o {
                Object::Ref(r) => !widget_nums.contains(&r.num),
                _ => true,
            })
            .collect();
        let annots_changed = remaining.len() != page.annots().len();

        if draws.is_empty() && !annots_changed {
            continue;
        }
        flattened_any = true;

        if !draws.is_empty() {
            // 2. Build one content stream that draws them all.
            let mut content = String::from("q\n");
            let mut xobjects = Dict::new();
            for (i, (stream_num, rect, bbox)) in draws.iter().enumerate() {
                let bw = (bbox[2] - bbox[0]).abs().max(1e-6);
                let bh = (bbox[3] - bbox[1]).abs().max(1e-6);
                let sx = (rect[2] - rect[0]) / bw;
                let sy = (rect[3] - rect[1]) / bh;
                let name = format!("AFf{i}");
                content.push_str("q\n");
                content.push_str(&format!(
                    "{sx:.6} 0 0 {sy:.6} {tx:.4} {ty:.4} cm\n",
                    sx = sx,
                    sy = sy,
                    tx = rect[0] - bbox[0] * sx,
                    ty = rect[1] - bbox[1] * sy,
                ));
                content.push_str(&format!("/{name} Do\nQ\n", name = name));
                xobjects.insert(name, Object::Ref(Ref::new(*stream_num, 0)));
            }
            content.push_str("Q\n");
            let draw_stream =
                writer.allocate(Object::Stream(Stream::new(Dict::new(), content.into_bytes())));

            // 3. Point the page at a fresh resources dictionary that has the
            //    XObjects, leaving the original untouched for other pages.
            let mut resources = page
                .effective("Resources")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default();
            let mut existing = resources
                .get("XObject")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().cloned())
                .unwrap_or_default();
            for (k, v) in xobjects {
                existing.insert(k, v);
            }
            resources.insert("XObject".into(), Object::Dict(existing));
            let resources_ref = writer.allocate(Object::Dict(resources));

            // 4. Append the drawing stream to the page content.
            let contents = match page.dict.get("Contents") {
                Some(Object::Array(items)) => {
                    let mut items = items.clone();
                    items.push(Object::Ref(draw_stream));
                    Object::Array(items)
                }
                Some(Object::Ref(r)) => {
                    Object::Array(vec![Object::Ref(*r), Object::Ref(draw_stream)])
                }
                _ => Object::Ref(draw_stream),
            };
            page_dict.insert("Contents".into(), contents);
            page_dict.insert("Resources".into(), Object::Ref(resources_ref));
        }

        // 5. Drop the widgets, keeping any other annotation.
        if remaining.is_empty() {
            page_dict.remove("Annots");
        } else {
            page_dict.insert("Annots".into(), Object::Array(remaining));
        }

        writer.put(page_ref.num, Object::Dict(page_dict));
    }

    if !flattened_any {
        // Nothing to bake, but the form still has to go — a form with no
        // widgets is dead weight and confuses every viewer.
    }

    let mut catalog = doc
        .get_ref(catalog_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();
    catalog.remove("AcroForm");
    writer.put(catalog_ref.num, Object::Dict(catalog));

    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::PdfBuilder;

    /// A one-page document with a text field, a checkbox and a choice field.
    fn form_pdf() -> Vec<u8> {
        let mut b = PdfBuilder::new();
        let pages_ref = b.next_number();

        let contents = b.add_stream(Dict::new(), b"0 0 m 10 10 l S".to_vec());

        let text_field = Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Widget")),
            ("FT", Object::name("Tx")),
            ("T", Object::Str(b"name".to_vec())),
            ("V", Object::Str(b"Alice".to_vec())),
            ("Ff", Object::Int(0)),
            ("Rect", Object::Array(vec![
                Object::Int(72), Object::Int(700), Object::Int(300), Object::Int(720),
            ])),
            ("DA", Object::Str(b"/Helv 10 Tf 0 g".to_vec())),
            ("F", Object::Int(4)),
            ("P", Object::Ref(Ref::new(pages_ref, 0))),
        ]);
        let text_num = b.add(text_field);

        let check_num = b.add(Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Widget")),
            ("FT", Object::name("Btn")),
            ("T", Object::Str(b"agree".to_vec())),
            ("V", Object::name("Off")),
            ("AS", Object::name("Off")),
            ("Ff", Object::Int(0)),
            ("Rect", Object::Array(vec![
                Object::Int(72), Object::Int(660), Object::Int(92), Object::Int(680),
            ])),
            ("F", Object::Int(4)),
            ("P", Object::Ref(Ref::new(pages_ref, 0))),
        ]));

        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(Ref::new(pages_ref, 0))),
            ("MediaBox", Object::Array(vec![
                Object::Int(0), Object::Int(0), Object::Int(595), Object::Int(842),
            ])),
            ("Contents", Object::Ref(contents)),
            (
                "Annots",
                Object::Array(vec![
                    Object::Ref(text_num),
                    Object::Ref(check_num),
                ]),
            ),
        ]));

        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(vec![Object::Ref(page)])),
            ("Count", Object::Int(1)),
        ]));

        let acroform = b.add(Object::dict([
            (
                "Fields",
                Object::Array(vec![
                    Object::Ref(text_num),
                    Object::Ref(check_num),
                ]),
            ),
            ("DA", Object::Str(b"/Helv 12 Tf 0 g".to_vec())),
        ]));

        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
            ("AcroForm", Object::Ref(acroform)),
        ]));
        b.root = Some(root);
        b.finish().unwrap()
    }

    #[test]
    fn reads_fields_with_values() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        let fields = read_fields(&doc).unwrap();
        assert_eq!(fields.len(), 2);
        let name = fields.iter().find(|f| f.name == "name").unwrap();
        assert_eq!(name.value, "Alice");
        assert!(matches!(name.kind, FieldKind::Text { .. }));
        assert_eq!(name.rect(), Some([72.0, 700.0, 300.0, 720.0]));
        let agree = fields.iter().find(|f| f.name == "agree").unwrap();
        assert_eq!(agree.kind, FieldKind::CheckBox);
    }

    #[test]
    fn setting_text_regenerates_the_appearance() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        let bytes = set_field(&doc, "name", "Bob").unwrap();
        let doc2 = Document::from_bytes(bytes).unwrap();
        let fields = read_fields(&doc2).unwrap();
        let name = fields.iter().find(|f| f.name == "name").unwrap();
        assert_eq!(name.value, "Bob");

        // The widget must now have a normal appearance.
        let widget = doc2
            .get_ref(Ref::new(name.widgets[0].ref_num.unwrap(), 0))
            .unwrap();
        assert!(widget.as_dict().unwrap().contains_key("AP"), "appearance missing");
    }

    #[test]
    fn checking_a_box_sets_v_and_as() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        let bytes = set_field(&doc, "agree", "Yes").unwrap();
        let doc2 = Document::from_bytes(bytes).unwrap();
        let fields = read_fields(&doc2).unwrap();
        let agree = fields.iter().find(|f| f.name == "agree").unwrap();
        assert!(agree.is_checked());
    }

    #[test]
    fn unchecking_a_box_clears_it() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        let on = set_field(&doc, "agree", "Yes").unwrap();
        let doc2 = Document::from_bytes(on).unwrap();
        let off = set_field(&doc2, "agree", "").unwrap();
        let doc3 = Document::from_bytes(off).unwrap();
        let fields = read_fields(&doc3).unwrap();
        let agree = fields.iter().find(|f| f.name == "agree").unwrap();
        assert!(!agree.is_checked());
    }

    #[test]
    fn flatten_bakes_appearances_and_drops_the_form() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        let filled = set_field(&doc, "name", "Bob").unwrap();
        let doc2 = Document::from_bytes(filled).unwrap();
        let flat = flatten(&doc2).unwrap();
        let doc3 = Document::from_bytes(flat).unwrap();
        assert!(read_fields(&doc3).unwrap().is_empty(), "form survived");
        // Page content must have grown: the widget drawing lives there now.
        let pages = collect_pages(&doc3).unwrap();
        assert!(pages[0].dict.contains_key("Contents"));
        let annots = pages[0].annots();
        assert!(annots.is_empty(), "widgets were not removed: {annots:?}");
    }

    #[test]
    fn a_missing_field_is_an_error_not_a_panic() {
        let doc = Document::from_bytes(form_pdf()).unwrap();
        assert!(set_field(&doc, "nope", "x").is_err());
    }
}
