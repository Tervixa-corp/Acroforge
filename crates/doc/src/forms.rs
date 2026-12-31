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

    let mut writer = crate::metadata::incremental_writer(doc);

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
                let states = widget_on_states(doc, &wdict);
                if states.iter().any(|s| s == &on_state)
                    || (states.is_empty() && widget.state == on_state)
                {
                    on_state.clone()
                } else {
                    "Off".to_string()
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

fn widget_on_states(doc: &Document, widget: &Dict) -> Vec<String> {
    let Some(ap) = widget.get("AP").map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let Some(ap_dict) = ap.as_dict() else {
        return Vec::new();
    };
    let Some(normal) = ap_dict.get("N").map(|o| doc.resolve(o)) else {
        return Vec::new();
    };
    let Some(states) = normal.as_dict() else {
        return Vec::new();
    };
    states
        .keys()
        .filter(|k| k.as_str() != "Off")
        .cloned()
        .collect()
}

fn field_font_size(widget: &Dict) -> f64 {
    if let Some(size) = widget.get("DA").and_then(|o| o.as_str_bytes()) {
        let text = String::from_utf8_lossy(size);
        let tokens: Vec<&str> = text.split_whitespace().collect();
        for (i, token) in tokens.iter().enumerate() {
            if *token == "Tf" && i >= 1 {
                if let Ok(v) = tokens[i - 1].parse::<f64>() {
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

fn toggle_appearance(checked: bool, radio: bool, rect: [f64; 4]) -> Stream {
    let width = (rect[2] - rect[0]).abs().max(4.0);
    let height = (rect[3] - rect[1]).abs().max(4.0);
    let mut content = String::from("q\n1 1 1 rg\n0 0 0 RG\n0.8 w\n");
    if radio {
        let rx = (width * 0.5 - 1.0).max(1.0);
        let ry = (height * 0.5 - 1.0).max(1.0);
        let cx = width * 0.5;
        let cy = height * 0.5;
        const K: f64 = 0.5522847498;
        let (kx, ky) = (rx * K, ry * K);
        content.push_str(&format!(
            "{:.4} {cy:.4} m {:.4} {:.4} {:.4} {:.4} {cx:.4} {:.4} c \
             {:.4} {:.4} {:.4} {:.4} {:.4} {cy:.4} c \
             {:.4} {:.4} {:.4} {:.4} {cx:.4} {:.4} c \
             {:.4} {:.4} {:.4} {:.4} {:.4} {cy:.4} c B\n",
            cx + rx, cx + rx, cy + ky, cx + kx, cy + ry, cy + ry,
            cx - kx, cy + ry, cx - rx, cy + ky, cx - rx,
            cx - rx, cy - ky, cx - kx, cy - ry, cy - ry,
            cx + kx, cy - ry, cx + rx, cy - ky, cx + rx,
        ));
        if checked {
            let (irx, iry) = ((rx * 0.45).max(0.5), (ry * 0.45).max(0.5));
            let (ikx, iky) = (irx * K, iry * K);
            content.push_str(&format!(
                "0 0 0 rg\n{:.4} {cy:.4} m {:.4} {:.4} {:.4} {:.4} {cx:.4} {:.4} c \
                 {:.4} {:.4} {:.4} {:.4} {:.4} {cy:.4} c \
                 {:.4} {:.4} {:.4} {:.4} {cx:.4} {:.4} c \
                 {:.4} {:.4} {:.4} {:.4} {:.4} {cy:.4} c f\n",
                cx + irx, cx + irx, cy + iky, cx + ikx, cy + iry, cy + iry,
                cx - ikx, cy + iry, cx - irx, cy + iky, cx - irx,
                cx - irx, cy - iky, cx - ikx, cy - iry, cy - iry,
                cx + ikx, cy - iry, cx + irx, cy - iky, cx + irx,
            ));
        }
    } else {
        content.push_str(&format!(
            "0.4 0.4 {:.4} {:.4} re B\n",
            (width - 0.8).max(1.0),
            (height - 0.8).max(1.0)
        ));
        if checked {
            content.push_str(&format!(
                "1.4 w\n{:.4} {:.4} m {:.4} {:.4} l {:.4} {:.4} l S\n",
                width * 0.22,
                height * 0.50,
                width * 0.42,
                height * 0.25,
                width * 0.78,
                height * 0.78,
            ));
        }
    }
    content.push_str("Q\n");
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
    Stream::new(dict, content.into_bytes())
}

fn resolve_widget_appearance(
    doc: &Document,
    writer: &mut IncrementalWriter<'_>,
    widget_dict: &Dict,
    field: Option<&Field>,
) -> Result<Option<(u32, [f64; 4])>> {
    let Some(rect) = widget_dict.get("Rect").and_then(rect_of) else {
        return Err(Error::Unsupported(
            "cannot flatten form widget without a valid /Rect".into(),
        ));
    };
    let state = widget_dict
        .get("AS")
        .and_then(|o| o.as_name())
        .or_else(|| widget_dict.get("V").and_then(|o| o.as_name()))
        .unwrap_or("Off");

    if let Some(ap) = widget_dict
        .get("AP")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().cloned())
    {
        if let Some(n_entry) = ap.get("N") {
            let resolved_n = doc.resolve(n_entry);
            match resolved_n {
                Object::Stream(s) => {
                    let s_num = match n_entry {
                        Object::Ref(r) => r.num,
                        _ => writer.allocate(Object::Stream(s.clone())).num,
                    };
                    let bbox = s.dict.get("BBox").and_then(rect_of).unwrap_or(rect);
                    return Ok(Some((s_num, bbox)));
                }
                Object::Dict(state_map) => {
                    if let Some(entry) = state_map.get(state) {
                        let resolved_s = doc.resolve(entry);
                        if let Object::Stream(s) = resolved_s {
                            let s_num = match entry {
                                Object::Ref(r) => r.num,
                                _ => writer.allocate(Object::Stream(s.clone())).num,
                            };
                            let bbox = s.dict.get("BBox").and_then(rect_of).unwrap_or(rect);
                            return Ok(Some((s_num, bbox)));
                        }
                        return Err(Error::Unsupported(format!(
                            "cannot flatten widget appearance state '/{state}'"
                        )));
                    }
                    // No entry for `/Off` means intentionally blank when unchecked.
                    if state == "Off" {
                        return Ok(None);
                    }
                    // Fall through to synthesize missing toggle appearance below.
                }
                _ => {
                    return Err(Error::Unsupported(
                        "cannot flatten widget with invalid /AP /N entry".into(),
                    ));
                }
            }
        }
    }

    // Generate missing appearances when possible so no visible widget value is dropped.
    if let Some(f) = field {
        match f.kind {
            FieldKind::CheckBox | FieldKind::RadioGroup => {
                let checked = state != "Off" && !state.is_empty()
                    || (widget_dict.get("AS").is_none() && f.is_checked());
                let radio = matches!(f.kind, FieldKind::RadioGroup);
                let ap_stream = toggle_appearance(checked, radio, rect);
                let bbox = ap_stream.dict.get("BBox").and_then(rect_of).unwrap_or(rect);
                let ap_ref = writer.allocate(Object::Stream(ap_stream));
                return Ok(Some((ap_ref.num, bbox)));
            }
            FieldKind::Text { .. } | FieldKind::ComboBox { .. } | FieldKind::ListBox { .. } => {
                if !f.value.is_empty() {
                    let ap_stream = widget_appearance(&f.value, widget_dict, f);
                    let bbox = ap_stream.dict.get("BBox").and_then(rect_of).unwrap_or(rect);
                    let ap_ref = writer.allocate(Object::Stream(ap_stream));
                    return Ok(Some((ap_ref.num, bbox)));
                }
                return Ok(None);
            }
            FieldKind::PushButton | FieldKind::Signature => {
                // Unsigned signature/pushbutton without an appearance stream has nothing to bake.
                return Ok(None);
            }
            FieldKind::Unknown => {
                return Err(Error::Unsupported(format!(
                    "cannot flatten unsupported widget '{}'",
                    f.name
                )));
            }
        }
    }

    Err(Error::Unsupported(
        "cannot flatten form widget without resolvable field metadata or appearance".into(),
    ))
}

/// Bake every widget appearance into page content and drop the form.
///
/// The result looks identical in any viewer (the appearances become page
/// graphics) and can no longer be edited. Annotations that are *not* form
/// widgets are left alone, so a highlight added alongside a form survives.
pub fn flatten(doc: &Document) -> Result<Vec<u8>> {
    let Some(catalog_ref) = doc.catalog_ref() else {
        return Err(Error::Unsupported("document has no catalog".into()));
    };

    // Widget object numbers -> owning field metadata, so appearances can be
    // resolved or synthesized safely before any widget is removed.
    let fields = read_fields(doc)?;
    let mut widget_fields: HashMap<u32, Field> = HashMap::new();
    for field in &fields {
        for w in &field.widgets {
            if let Some(n) = w.ref_num {
                widget_fields.insert(n, field.clone());
            }
        }
    }

    let pages = collect_pages(doc)?;
    let mut writer = crate::metadata::incremental_writer(doc);

    for page in &pages {
        let Some(page_ref) = page.r else { continue };

        // 1. Collect/synthesize drawable widget appearances. Any failure aborts
        //    before removing widgets or `/AcroForm`.
        let mut draws: Vec<(u32, [f64; 4], [f64; 4])> = Vec::new();
        for entry in page.annots() {
            let num = match entry {
                Object::Ref(r) => r.num,
                _ => continue,
            };
            let Some(field) = widget_fields.get(&num) else {
                continue;
            };
            let obj = doc.get_ref(Ref::new(num, 0))?;
            let dict = obj.as_dict().ok_or_else(|| {
                Error::Unsupported(format!("widget object {num} is not a dictionary"))
            })?;
            let rect = dict.get("Rect").and_then(rect_of).ok_or_else(|| {
                Error::Unsupported(format!("widget object {num} is missing /Rect"))
            })?;
            if let Some((stream_num, bbox)) =
                resolve_widget_appearance(doc, &mut writer, dict, Some(field))?
            {
                draws.push((stream_num, rect, bbox));
            }
        }

        let mut page_dict = page.dict.clone();
        let remaining: Vec<Object> = page
            .annots()
            .into_iter()
            .filter(|o| match o {
                Object::Ref(r) => !widget_fields.contains_key(&r.num),
                _ => true,
            })
            .collect();
        let annots_changed = remaining.len() != page.annots().len();

        if draws.is_empty() && !annots_changed {
            continue;
        }

        if !draws.is_empty() {
            // 2. Read existing XObject names first to avoid colliding on repeated flattens.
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

            let mut content = String::from("q\n");
            let mut next_name_idx = 0usize;
            for (stream_num, rect, bbox) in &draws {
                let bw = (bbox[2] - bbox[0]).abs().max(1e-6);
                let bh = (bbox[3] - bbox[1]).abs().max(1e-6);
                let sx = (rect[2] - rect[0]) / bw;
                let sy = (rect[3] - rect[1]) / bh;
                let name = loop {
                    let cand = format!("AFf{next_name_idx}");
                    next_name_idx += 1;
                    if !existing.contains_key(&cand) {
                        break cand;
                    }
                };
                content.push_str("q\n");
                content.push_str(&format!(
                    "{sx:.6} 0 0 {sy:.6} {tx:.4} {ty:.4} cm\n",
                    sx = sx,
                    sy = sy,
                    tx = rect[0] - bbox[0] * sx,
                    ty = rect[1] - bbox[1] * sy,
                ));
                content.push_str(&format!("/{name} Do\nQ\n", name = name));
                existing.insert(name, Object::Ref(Ref::new(*stream_num, 0)));
            }
            content.push_str("Q\n");
            let draw_stream =
                writer.allocate(Object::Stream(Stream::new(Dict::new(), content.into_bytes())));

            resources.insert("XObject".into(), Object::Dict(existing));
            let resources_ref = writer.allocate(Object::Dict(resources));

            // 3. Wrap original page content in balanced q/Q and resolve indirect /Contents arrays.
            let save_ref = writer.allocate(Object::Stream(Stream::new(Dict::new(), b"q\n".to_vec())));
            let restore_ref =
                writer.allocate(Object::Stream(Stream::new(Dict::new(), b"\nQ\n".to_vec())));
            let mut parts = Vec::new();
            match page.dict.get("Contents") {
                Some(Object::Array(items)) => {
                    parts.push(Object::Ref(save_ref));
                    parts.extend(items.iter().cloned());
                    parts.push(Object::Ref(restore_ref));
                }
                Some(Object::Ref(r)) => match doc.get_ref(*r) {
                    Ok(Object::Array(items)) => {
                        parts.push(Object::Ref(save_ref));
                        parts.extend(items.iter().cloned());
                        parts.push(Object::Ref(restore_ref));
                    }
                    Ok(Object::Stream(_)) => {
                        parts.push(Object::Ref(save_ref));
                        parts.push(Object::Ref(*r));
                        parts.push(Object::Ref(restore_ref));
                    }
                    _ => {}
                },
                Some(Object::Stream(s)) => {
                    let orig_ref = writer.allocate(Object::Stream(s.clone()));
                    parts.push(Object::Ref(save_ref));
                    parts.push(Object::Ref(orig_ref));
                    parts.push(Object::Ref(restore_ref));
                }
                _ => {}
            }
            parts.push(Object::Ref(draw_stream));
            page_dict.insert("Contents".into(), Object::Array(parts));
            page_dict.insert("Resources".into(), Object::Ref(resources_ref));
        }

        // 4. Drop the widgets, keeping any other annotation.
        if remaining.is_empty() {
            page_dict.remove("Annots");
        } else {
            page_dict.insert("Annots".into(), Object::Array(remaining));
        }

        writer.put(page_ref.num, Object::Dict(page_dict));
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

    #[test]
    fn field_font_size_parses_size_before_tf() {
        let mut d = Dict::new();
        d.insert("DA".into(), Object::Str(b"/Helv 10 Tf 0 g".to_vec()));
        assert!((field_font_size(&d) - 10.0).abs() < 1e-6);
    }

    #[test]
    fn radio_group_switches_other_widgets_off() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let ap_a = b.add_stream(
            Object::dict([
                ("Type", Object::name("XObject")),
                ("Subtype", Object::name("Form")),
                ("BBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(12), Object::Int(12)])),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            b"0 0 12 12 re f".to_vec(),
        );
        let ap_b = b.add_stream(
            Object::dict([
                ("Type", Object::name("XObject")),
                ("Subtype", Object::name("Form")),
                ("BBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(12), Object::Int(12)])),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            b"0 0 12 12 re f".to_vec(),
        );
        let parent_ref = b.add(Object::Null);
        let wa = b.add(Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Widget")),
            ("Parent", Object::Ref(parent_ref)),
            ("AS", Object::name("A")),
            ("Rect", Object::Array(vec![Object::Int(10), Object::Int(10), Object::Int(22), Object::Int(22)])),
            ("AP", Object::dict([("N", Object::dict([("A", Object::Ref(ap_a))]))])),
        ]));
        let wb = b.add(Object::dict([
            ("Type", Object::name("Annot")),
            ("Subtype", Object::name("Widget")),
            ("Parent", Object::Ref(parent_ref)),
            ("AS", Object::name("Off")),
            ("Rect", Object::Array(vec![Object::Int(30), Object::Int(10), Object::Int(42), Object::Int(22)])),
            ("AP", Object::dict([("N", Object::dict([("B", Object::Ref(ap_b))]))])),
        ]));
        b.set(
            parent_ref,
            Object::dict([
                ("FT", Object::name("Btn")),
                ("Ff", Object::Int(FF_RADIO)),
                ("T", Object::Str(b"choice".to_vec())),
                ("V", Object::name("A")),
                ("Kids", Object::Array(vec![Object::Ref(wa), Object::Ref(wb)])),
            ]),
        );
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(200), Object::Int(200)])),
            ("Annots", Object::Array(vec![Object::Ref(wa), Object::Ref(wb)])),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let acroform = b.add(Object::dict([(
            "Fields",
            Object::Array(vec![Object::Ref(parent_ref)]),
        )]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
            ("AcroForm", Object::Ref(acroform)),
        ]));
        b.root = Some(root);

        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let next = set_field(&doc, "choice", "B").unwrap();
        let doc2 = Document::from_bytes(next).unwrap();
        let a_as = doc2.get_ref(wa).unwrap().as_dict().unwrap().get("AS").and_then(|o| o.as_name()).map(str::to_string);
        let b_as = doc2.get_ref(wb).unwrap().as_dict().unwrap().get("AS").and_then(|o| o.as_name()).map(str::to_string);
        assert_eq!(a_as.as_deref(), Some("Off"));
        assert_eq!(b_as.as_deref(), Some("B"));

        // Flatten resolves the state dict `/AP /N << /B ... >>` and bakes `/AFf0`.
        let flat = flatten(&doc2).unwrap();
        let doc3 = Document::from_bytes(flat).unwrap();
        let pages = collect_pages(&doc3).unwrap();
        let content = String::from_utf8_lossy(&acroforge_ops::page_content_bytes(&doc3, &pages[0])).into_owned();
        assert!(content.contains("/AFf0 Do"), "expected baked radio appearance: {content}");
    }

    #[test]
    fn flatten_isolates_graphics_state_resolves_contents_array_and_avoids_xobj_collision() {
        let mut b = PdfBuilder::new();
        let pages_ref = b.add(Object::Null);
        let orig_c = b.add_stream(Dict::new(), b"2 0 0 2 0 0 cm".to_vec());
        let contents_arr = b.add(Object::Array(vec![Object::Ref(orig_c)]));
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(200), Object::Int(200)])),
            ("Contents", Object::Ref(contents_arr)),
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
        ]));
        b.root = Some(root);

        let d0 = Document::from_bytes(b.finish().unwrap()).unwrap();
        let d1_bytes = crate::advanced::create_text_field(&d0, 0, "F1", [10.0, 10.0, 80.0, 30.0], "First").unwrap();
        let f1 = flatten(&Document::from_bytes(d1_bytes).unwrap()).unwrap();
        let d2_bytes = crate::advanced::create_text_field(&Document::from_bytes(f1).unwrap(), 0, "F2", [10.0, 50.0, 80.0, 70.0], "Second").unwrap();
        let f2 = flatten(&Document::from_bytes(d2_bytes).unwrap()).unwrap();
        let final_doc = Document::from_bytes(f2).unwrap();
        let p = &collect_pages(&final_doc).unwrap()[0];
        let xobjs = p
            .effective("Resources")
            .map(|o| final_doc.resolve(o))
            .and_then(|o| o.as_dict().and_then(|d| d.get("XObject")).map(|x| final_doc.resolve(x)))
            .and_then(|o| o.as_dict().cloned())
            .unwrap();
        assert!(xobjs.contains_key("AFf0") && xobjs.contains_key("AFf1"), "keys: {:?}", xobjs.keys().collect::<Vec<_>>());
        let content = String::from_utf8_lossy(&acroforge_ops::page_content_bytes(&final_doc, p)).into_owned();
        let norm: Vec<&str> = content.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert!(norm.windows(3).any(|w| w == ["q", "2 0 0 2 0 0 cm", "Q"]), "content: {content}");
        assert!(content.contains("/AFf0 Do") && content.contains("/AFf1 Do"), "content: {content}");
    }
}
