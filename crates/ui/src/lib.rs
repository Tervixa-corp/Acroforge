//! AcroForge Native Slint UI Runtime & Controller
//!
//! Connects the Adobe Acrobat Pro-inspired Slint desktop shell (`main.slint`)
//! to the pure-Rust AcroForge engine crates (`cos`, `render`, `ops`, `doc`).
//! Zero WebView, zero Electron, zero telemetry.

slint::include_modules!();

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use acroforge_cos::Document;
use acroforge_doc::{
    accessibility_check, add_attachment, add_stamp, apply_redactions, auto_tag_document,
    blank_pdf, bookmarks, compare_documents, compare_report_html, convert_to_grayscale,
    create_checkbox, create_combo_box, create_from_images, create_from_text,
    create_signature_field, create_text_field, delete_attachment, document_csv, document_docx,
    document_markdown, document_rtf, document_xml, export, export_comments_xfdf, export_form_csv,
    export_form_xfdf, export_page_svg, export_tiff, extract_attachment, forms, hairline_fix,
    import_comments_xfdf, import_form_xfdf, inspect_raw, list_attachments, list_fonts,
    list_images, list_layers, mark_redaction, measure_distance, metadata, ocr_image_to_pdf,
    optimize_pdf, output_preview_grayscale, preflight_check, prepare_print_pdf, protect,
    remove_protection, replace_text_in_pdf, reset_form, search_and_redact, set_page_labels,
    sign_document_ed25519, verify_signatures, AnnotStyle, Bookmark, ExportFormat, LabelStyle, Mark,
    MeasureUnit, Metadata, PageSize, Session, Severity,
};
use acroforge_ops::{
    add_background, add_bates_numbering, add_header_footer, add_printer_marks, add_watermark,
    crop_page, delete_pages, duplicate_page, extract_pages, insert_blank_page, merge, move_page,
    overlay_text, reverse_pages, rotate_pages, split_every, BatesOptions, HeaderFooterOptions,
    PrinterMarksOptions, WatermarkOptions,
};
use rfd::FileDialog;
use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedPrefs {
    recents: Vec<String>,
    author: String,
    dark_mode: bool,
}

impl PersistedPrefs {
    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("TervixaForge").join("AcroForge").join("prefs.json"))
    }

    fn load() -> Self {
        let Some(p) = Self::path() else {
            return Self {
                recents: Vec::new(),
                author: "Tervixa Forge".into(),
                dark_mode: true,
            };
        };
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or(Self {
                recents: Vec::new(),
                author: "Tervixa Forge".into(),
                dark_mode: true,
            })
    }

    fn save(&self) {
        if let Some(p) = Self::path() {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }

    fn push_recent(&mut self, path: &Path) {
        let s = path.to_string_lossy().to_string();
        self.recents.retain(|x| x != &s);
        self.recents.insert(0, s);
        self.recents.truncate(12);
        self.save();
    }
}

struct OpenDoc {
    id: i32,
    session: Session,
    password: Option<Vec<u8>>,
    current_page: usize,
    zoom: f32,
    view_mode: String,
    output_preview_gray: bool,
    audit: Vec<acroforge_doc::AuditFinding>,
    signatures: Vec<acroforge_doc::SignatureInfo>,
    hits: Vec<(usize, [f32; 4])>,
    active_hit: usize,
    compare_diff: Option<tiny_skia::Pixmap>,
    compare_html: String,
    compare_summary: String,
    optimize_summary: String,
}

struct CmdDef {
    id: &'static str,
    title: &'static str,
    category: &'static str,
    shortcut: &'static str,
}

const ALL_COMMANDS: &[CmdDef] = &[
    CmdDef { id: "file.open", title: "Open PDF File...", category: "File", shortcut: "Ctrl+O" },
    CmdDef { id: "file.new", title: "Create Blank PDF...", category: "File", shortcut: "Ctrl+N" },
    CmdDef { id: "create.images", title: "Create PDF from Images...", category: "Create", shortcut: "" },
    CmdDef { id: "create.text", title: "Create PDF from Text / Markdown...", category: "Create", shortcut: "" },
    CmdDef { id: "create.combine", title: "Combine Multiple PDFs...", category: "Create", shortcut: "" },
    CmdDef { id: "file.save", title: "Save", category: "File", shortcut: "Ctrl+S" },
    CmdDef { id: "file.save_as", title: "Save As...", category: "File", shortcut: "Ctrl+Shift+S" },
    CmdDef { id: "file.print", title: "Print PDF", category: "File", shortcut: "Ctrl+P" },
    CmdDef { id: "file.close", title: "Close Active Tab", category: "File", shortcut: "Ctrl+W" },
    CmdDef { id: "edit.undo", title: "Undo", category: "Edit", shortcut: "Ctrl+Z" },
    CmdDef { id: "edit.redo", title: "Redo", category: "Edit", shortcut: "Ctrl+Y" },
    CmdDef { id: "edit.find", title: "Find in Document", category: "Edit", shortcut: "Ctrl+F" },
    CmdDef { id: "view.zoom_in", title: "Zoom In", category: "View", shortcut: "Ctrl++" },
    CmdDef { id: "view.zoom_out", title: "Zoom Out", category: "View", shortcut: "Ctrl+-" },
    CmdDef { id: "view.fit_page", title: "Fit Page", category: "View", shortcut: "Ctrl+0" },
    CmdDef { id: "view.fit_width", title: "Fit Width", category: "View", shortcut: "" },
    CmdDef { id: "view.theme", title: "Toggle Dark / Light Theme", category: "View", shortcut: "" },
    CmdDef { id: "panel.edit", title: "Open Edit PDF Tools", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.organize", title: "Open Organize Pages", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.comment", title: "Open Comment & Markup", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.forms", title: "Open Fill & Sign / Forms", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.protect", title: "Open Protect & Redact", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.export", title: "Open Export PDF", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.a11y", title: "Run Accessibility Audit", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.print", title: "Open Print Production / Preflight", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.compare", title: "Compare Two PDF Files", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.optimize", title: "Optimize / Compress PDF", category: "Tools", shortcut: "" },
    CmdDef { id: "panel.measure", title: "Open Measurement Tool", category: "Tools", shortcut: "" },
    CmdDef { id: "org.reverse", title: "Reverse All Page Order", category: "Organize", shortcut: "" },
    CmdDef { id: "app.prefs", title: "Preferences...", category: "App", shortcut: "" },
    CmdDef { id: "app.about", title: "About AcroForge", category: "App", shortcut: "" },
];

struct Controller {
    next_id: i32,
    docs: Vec<OpenDoc>,
    active_idx: Option<usize>,
    prefs: PersistedPrefs,
    pending_password_path: Option<PathBuf>,
    drag_start: Option<(usize, f32, f32)>,
    ink_points: Vec<(f32, f32)>,
}

impl Controller {
    fn new() -> Self {
        Self {
            next_id: 1,
            docs: Vec::new(),
            active_idx: None,
            prefs: PersistedPrefs::load(),
            pending_password_path: None,
            drag_start: None,
            ink_points: Vec::new(),
        }
    }

    fn active_doc(&self) -> Option<&OpenDoc> {
        self.active_idx.and_then(|i| self.docs.get(i))
    }

    fn active_doc_mut(&mut self) -> Option<&mut OpenDoc> {
        self.active_idx.and_then(|i| self.docs.get_mut(i))
    }

    fn install_new_doc(&mut self, session: Session, password: Option<Vec<u8>>) {
        let id = self.next_id;
        self.next_id += 1;
        if let Some(p) = session.path() {
            self.prefs.push_recent(p);
        }
        let sigs = verify_signatures(session.document());
        self.docs.push(OpenDoc {
            id,
            session,
            password,
            current_page: 0,
            zoom: 1.0,
            view_mode: "single".to_string(),
            output_preview_gray: false,
            audit: Vec::new(),
            signatures: sigs,
            hits: Vec::new(),
            active_hit: 0,
            compare_diff: None,
            compare_html: String::new(),
            compare_summary: String::new(),
            optimize_summary: String::new(),
        });
        self.active_idx = Some(self.docs.len() - 1);
    }

    fn apply_edit<F>(&mut self, f: F) -> Result<(), String>
    where
        F: FnOnce(&Document) -> acroforge_cos::Result<Vec<u8>>,
    {
        let doc = self.active_doc_mut().ok_or("No document is open.")?;
        let new_bytes = f(doc.session.document()).map_err(|e| e.to_string())?;
        if let Some(pw) = doc.password.clone() {
            doc.session
                .install_encrypted(new_bytes, &pw)
                .map_err(|e| e.to_string())?;
        } else {
            doc.session.install(new_bytes).map_err(|e| e.to_string())?;
        }
        if doc.current_page >= doc.session.page_count() && doc.session.page_count() > 0 {
            doc.current_page = doc.session.page_count() - 1;
        }
        doc.signatures = verify_signatures(doc.session.document());
        Ok(())
    }
}

/// Convert `tiny_skia::Pixmap` (premultiplied RGBA) cleanly into a Slint `Image`.
fn pixmap_to_slint_image(pix: &tiny_skia::Pixmap) -> Image {
    let w = pix.width();
    let h = pix.height();
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let dst = buf.make_mut_slice();
    for (i, px) in pix.pixels().iter().enumerate() {
        let d = px.demultiply();
        dst[i] = Rgba8Pixel {
            r: d.red(),
            g: d.green(),
            b: d.blue(),
            a: d.alpha(),
        };
    }
    Image::from_rgba8(buf)
}

fn format_bytes(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.2} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn toast(win: &MainWindow, msg: impl Into<String>, kind: &str) {
    let s: String = msg.into();
    win.set_toast_kind(kind.into());
    win.set_toast_text(s.into());
}

fn sync_recents(win: &MainWindow, prefs: &PersistedPrefs) {
    let items: Vec<RecentItem> = prefs
        .recents
        .iter()
        .map(|p| RecentItem {
            name: Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone())
                .into(),
            path: p.clone().into(),
        })
        .collect();
    win.set_recents(ModelRc::new(VecModel::from(items)));
}

fn sync_palette(win: &MainWindow, query: &str) {
    let q = query.trim().to_ascii_lowercase();
    let items: Vec<PaletteCmd> = ALL_COMMANDS
        .iter()
        .filter(|c| {
            q.is_empty()
                || c.title.to_ascii_lowercase().contains(&q)
                || c.category.to_ascii_lowercase().contains(&q)
        })
        .map(|c| PaletteCmd {
            id: c.id.into(),
            title: c.title.into(),
            category: c.category.into(),
            shortcut: c.shortcut.into(),
        })
        .collect();
    win.set_palette_commands(ModelRc::new(VecModel::from(items)));
}

fn sync_ui(win: &MainWindow, ctrl: &Controller) {
    sync_recents(win, &ctrl.prefs);

    let tabs: Vec<TabItem> = ctrl
        .docs
        .iter()
        .enumerate()
        .map(|(i, d)| TabItem {
            id: d.id,
            title: d.session.title().into(),
            dirty: d.session.is_dirty(),
            active: ctrl.active_idx == Some(i),
        })
        .collect();
    win.set_tabs(ModelRc::new(VecModel::from(tabs)));

    let Some(doc) = ctrl.active_doc() else {
        win.set_has_document(false);
        win.set_show_home(true);
        win.set_window_title("AcroForge — Tervixa Forge".into());
        win.set_visible_pages(ModelRc::new(VecModel::from(Vec::<PageRenderItem>::new())));
        win.set_thumbnails(ModelRc::new(VecModel::from(Vec::<ThumbItem>::new())));
        return;
    };

    let s = &doc.session;
    let total = s.page_count();
    let cur = doc.current_page.min(total.saturating_sub(1));
    win.set_has_document(true);
    win.set_window_title(format!("{} — AcroForge · Tervixa Forge", s.title()).into());
    win.set_current_file(s.title().into());
    win.set_file_modified(s.is_dirty());
    win.set_can_undo(s.can_undo());
    win.set_can_redo(s.can_redo());
    win.set_current_page(cur as i32);
    win.set_total_pages(total as i32);
    win.set_page_input_text((cur + 1).to_string().into());
    win.set_zoom_level(doc.zoom);
    win.set_zoom_text(format!("{}%", (doc.zoom * 100.0).round() as i32).into());
    win.set_view_mode(doc.view_mode.clone().into());
    win.set_output_preview_gray(doc.output_preview_gray);

    // Metadata & Info
    let info = metadata::info(s.document());
    win.set_pdf_version_text(format!("PDF {}", info.version).into());
    win.set_file_size_text(format_bytes(info.size).into());
    win.set_page_dims_text(
        info.first_page
            .map(|(w, h)| format!("{:.0} × {:.0} pt", w, h))
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    win.set_meta_title(info.metadata.title.clone().into());
    win.set_meta_author(info.metadata.author.clone().into());
    win.set_meta_subject(info.metadata.subject.clone().into());
    win.set_meta_keywords(info.metadata.keywords.clone().into());
    win.set_meta_creator(info.metadata.creator.clone().into());
    win.set_meta_producer(info.metadata.producer.clone().into());
    win.set_is_encrypted(info.encryption.is_some());
    win.set_security_summary(
        info.encryption
            .clone()
            .unwrap_or_else(|| "No password restrictions applied.".into())
            .into(),
    );
    if win.get_a11y_title().is_empty() && !info.metadata.title.is_empty() {
        win.set_a11y_title(info.metadata.title.clone().into());
    }

    // Banner status
    if let Some(enc) = info.encryption {
        win.set_banner_kind("warn".into());
        win.set_banner_text(format!("Encrypted document ({enc})").into());
    } else if !doc.signatures.is_empty() {
        let all_ok = doc.signatures.iter().all(|sg| sg.valid);
        let count = doc.signatures.len();
        win.set_banner_kind(if all_ok { "ok" } else { "warn" }.into());
        win.set_banner_text(
            if all_ok {
                format!(
                    "{count} digital {} verified intact.",
                    if count == 1 { "signature" } else { "signatures" }
                )
            } else {
                "Warning: one or more digital signatures failed verification.".into()
            }
            .into(),
        );
    }

    // Render visible page(s) depending on view mode
    let scale = (doc.zoom as f64 * 1.35).clamp(0.4, 3.0);
    let page_indices: Vec<usize> = match doc.view_mode.as_str() {
        "continuous" => (0..total.min(20)).collect(),
        "two" => {
            let start = (cur / 2) * 2;
            (start..(start + 2).min(total)).collect()
        }
        _ => {
            if total > 0 {
                vec![cur]
            } else {
                Vec::new()
            }
        }
    };

    let mut visible = Vec::with_capacity(page_indices.len());
    for idx in page_indices {
        if let Ok(raw_pix) = s.render(idx, scale, 3200) {
            let pix = if doc.output_preview_gray {
                output_preview_grayscale(&raw_pix)
            } else {
                raw_pix
            };
            let (pw, ph) = s.page_size(idx).unwrap_or((612.0, 792.0));
            let rot = s.page(idx).map(|p| p.rotate).unwrap_or(0);
            visible.push(PageRenderItem {
                index: idx as i32,
                image: pixmap_to_slint_image(&pix),
                width: pw as f32,
                height: ph as f32,
                rotation: rot,
            });
        }
    }
    win.set_visible_pages(ModelRc::new(VecModel::from(visible)));

    // Render thumbnails (capped cleanly at 40 for snappy UI responsiveness)
    let mut thumbs = Vec::new();
    for idx in 0..total.min(40) {
        if let Ok(tpix) = s.render(idx, 0.24, 220) {
            thumbs.push(ThumbItem {
                page: idx as i32,
                image: pixmap_to_slint_image(&tpix),
                label: format!("Page {}", idx + 1).into(),
                active: idx == cur,
            });
        }
    }
    win.set_thumbnails(ModelRc::new(VecModel::from(thumbs)));

    // Bookmarks
    let page_refs: Vec<acroforge_cos::Ref> = acroforge_ops::collect_pages(s.document())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.r)
        .collect();
    let bm_tree = bookmarks::read(s.document(), &page_refs);
    let bm_flat: Vec<BookmarkItem> = Bookmark::flatten(&bm_tree)
        .into_iter()
        .map(|(depth, b)| BookmarkItem {
            title: b.title.clone().into(),
            page: b.page.unwrap_or(0) as i32,
            depth: depth as i32,
        })
        .collect();
    win.set_bookmarks(ModelRc::new(VecModel::from(bm_flat)));

    // Comments / Annotations
    let annots = acroforge_doc::annotate::list_annots(s.document())
        .unwrap_or_default()
        .into_iter()
        .map(|a| {
            let (r, g, b) = a.color.unwrap_or((0.95, 0.78, 0.12));
            CommentItem {
                page: a.page as i32,
                index_on_page: a.index as i32,
                subtype: a.subtype.into(),
                author: a.author.into(),
                contents: a.contents.into(),
                color: Color::from_rgb_u8(
                    (r.clamp(0.0, 1.0) * 255.0) as u8,
                    (g.clamp(0.0, 1.0) * 255.0) as u8,
                    (b.clamp(0.0, 1.0) * 255.0) as u8,
                ),
            }
        })
        .collect::<Vec<_>>();
    win.set_comments(ModelRc::new(VecModel::from(annots)));

    // Form fields
    let form_rows: Vec<FormFieldItem> = forms::read_fields(s.document())
        .unwrap_or_default()
        .into_iter()
        .map(|f| {
            let is_cb = matches!(f.kind, acroforge_doc::FieldKind::CheckBox);
            let kind = match f.kind {
                acroforge_doc::FieldKind::Text { .. } => "Text",
                acroforge_doc::FieldKind::CheckBox => "Checkbox",
                acroforge_doc::FieldKind::RadioGroup => "Radio",
                acroforge_doc::FieldKind::ComboBox { .. } => "Dropdown",
                acroforge_doc::FieldKind::ListBox { .. } => "List",
                acroforge_doc::FieldKind::PushButton => "Button",
                acroforge_doc::FieldKind::Signature => "Signature",
                acroforge_doc::FieldKind::Unknown => "Field",
            };
            let page = f.page().unwrap_or(0) as i32;
            FormFieldItem {
                checked: f.is_checked(),
                name: f.name.into(),
                kind: kind.into(),
                value: f.value.into(),
                is_checkbox: is_cb,
                read_only: f.read_only,
                page,
            }
        })
        .collect();
    win.set_form_fields(ModelRc::new(VecModel::from(form_rows)));

    // Attachments
    let atts: Vec<AttachmentRow> = list_attachments(s.document())
        .into_iter()
        .map(|a| AttachmentRow {
            name: a.name.into(),
            desc: a.description.into(),
            size_text: format_bytes(a.size).into(),
        })
        .collect();
    win.set_attachments(ModelRc::new(VecModel::from(atts)));

    // Signatures
    let sig_rows: Vec<SignatureRow> = doc
        .signatures
        .iter()
        .map(|sg| SignatureRow {
            field: sg.field_name.clone().into(),
            signer: sg.signer.clone().into(),
            reason: sg.reason.clone().into(),
            date: sg.date.clone().into(),
            valid: sg.valid,
            message: sg.message.clone().into(),
        })
        .collect();
    win.set_signatures(ModelRc::new(VecModel::from(sig_rows)));

    // Asset inventories
    let fonts_rows: Vec<InventoryRow> = list_fonts(s.document())
        .into_iter()
        .map(|f| InventoryRow {
            primary: f.name.into(),
            secondary: f.subtype.into(),
            badge: if f.embedded { "Embedded" } else { "Std" }.into(),
        })
        .collect();
    win.set_fonts_list(ModelRc::new(VecModel::from(fonts_rows)));

    let img_rows: Vec<InventoryRow> = list_images(s.document())
        .into_iter()
        .map(|im| InventoryRow {
            primary: im.name.into(),
            secondary: format!("{}×{}", im.width, im.height).into(),
            badge: format!("p.{}", im.page + 1).into(),
        })
        .collect();
    win.set_images_list(ModelRc::new(VecModel::from(img_rows)));

    let layer_rows: Vec<InventoryRow> = list_layers(s.document())
        .into_iter()
        .map(|l| InventoryRow {
            primary: l.name.into(),
            secondary: String::new().into(),
            badge: "OCG".into(),
        })
        .collect();
    win.set_layers_list(ModelRc::new(VecModel::from(layer_rows)));

    // Low-level COS inspector summary
    let raw_insp = inspect_raw(s.document());
    win.set_cos_inspector_text(
        format!(
            "Objects: {}  ·  Streams: {}\nAcroForm: {}  ·  Outlines: {}\nStructTree: {}  ·  XMP: {}\nTrailer: {}",
            raw_insp.object_count,
            raw_insp.stream_count,
            if raw_insp.has_acroform { "Yes" } else { "No" },
            if raw_insp.has_outlines { "Yes" } else { "No" },
            if raw_insp.has_struct_tree { "Yes" } else { "No" },
            if raw_insp.has_metadata_xmp { "Yes" } else { "No" },
            raw_insp.trailer_keys.join(", ")
        )
        .into(),
    );

    // Audit findings
    let audit_rows: Vec<AuditRow> = doc
        .audit
        .iter()
        .map(|a| AuditRow {
            category: a.category.clone().into(),
            rule: a.rule.clone().into(),
            detail: a.detail.clone().into(),
            severity: match a.severity {
                Severity::Pass => "pass",
                Severity::Warning => "warn",
                Severity::Error => "err",
            }
            .into(),
        })
        .collect();
    win.set_audit_findings(ModelRc::new(VecModel::from(audit_rows)));

    // Search highlight boxes (normalized 0..1)
    let hit_boxes: Vec<SearchHitBox> = doc
        .hits
        .iter()
        .enumerate()
        .map(|(i, &(pg, bb))| SearchHitBox {
            page: pg as i32,
            x: bb[0],
            y: bb[1],
            w: bb[2],
            h: bb[3],
            active: i == doc.active_hit,
        })
        .collect();
    win.set_hit_boxes(ModelRc::new(VecModel::from(hit_boxes)));

    // Compare diff & optimize summary
    win.set_compare_summary(doc.compare_summary.clone().into());
    win.set_optimize_summary(doc.optimize_summary.clone().into());
    if let Some(ref diff) = doc.compare_diff {
        win.set_compare_diff_img(pixmap_to_slint_image(diff));
        win.set_has_compare_diff(true);
    } else {
        win.set_has_compare_diff(false);
    }
}

fn compute_fit_zoom(win: &MainWindow, pw: f64, ph: f64, fit_page: bool, max_zoom: f64) -> f32 {
    let pw = pw.max(1.0);
    let ph = ph.max(1.0);
    let sz = win.window().size();
    let sf = win.window().scale_factor().max(1.0) as f64;
    let (win_w, win_h) = if sz.width > 100 && sz.height > 100 {
        (sz.width as f64 / sf, sz.height as f64 / sf)
    } else {
        (1200.0, 750.0)
    };
    let compact = win_w < 1220.0;
    let narrow = win_w < 1080.0;
    let left_open = win.get_left_panel_open();
    let right_open = win.get_right_panel_open() && !(narrow && left_open);
    let drawer_w = if compact { 244.0 } else { 276.0 };
    let rail_w = if compact { 44.0 } else { 48.0 };
    let canvas_pad = if compact { 48.0 } else { 64.0 };
    let chrome_w = 20.0
        + rail_w * 2.0
        + if left_open { drawer_w + 10.0 } else { 0.0 }
        + if right_open { drawer_w + 10.0 } else { 0.0 }
        + 20.0;
    let has_banner = !win.get_banner_text().is_empty();
    let chrome_h = 20.0
        + 48.0
        + 8.0
        + 46.0
        + 8.0
        + if has_banner { 34.0 + 8.0 } else { 0.0 }
        + 30.0
        + 8.0;

    let avail_w = (win_w - chrome_w - canvas_pad - 24.0).max(200.0);
    let avail_h = (win_h - chrome_h - canvas_pad - 16.0).max(200.0);
    let zw = avail_w / pw;
    let zh = avail_h / ph;
    let z = if fit_page { zw.min(zh) } else { zw };
    ((z.clamp(0.45, max_zoom) * 100.0).round() / 100.0) as f32
}

#[cfg(target_os = "windows")]
fn apply_windows_titlebar_theme(dark: bool) {
    use std::ffi::c_void;
    type Hwnd = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    type Lparam = isize;
    type EnumProc = extern "system" fn(Hwnd, Lparam) -> Bool;

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            dw_attribute: Dword,
            pv_attribute: *const c_void,
            cb_attribute: Dword,
        ) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(lp_enum_func: EnumProc, l_param: Lparam) -> Bool;
        fn GetWindowThreadProcessId(hwnd: Hwnd, lpdw_process_id: *mut Dword) -> Dword;
        fn IsWindowVisible(hwnd: Hwnd) -> Bool;
        fn GetWindow(hwnd: Hwnd, u_cmd: u32) -> Hwnd;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> Dword;
    }

    struct Ctx {
        pid: Dword,
        dark: Bool,
        caption: Dword,
        text: Dword,
    }

    extern "system" fn visit(hwnd: Hwnd, lparam: Lparam) -> Bool {
        unsafe {
            let ctx = &*(lparam as *const Ctx);
            let mut wpid: Dword = 0;
            GetWindowThreadProcessId(hwnd, &mut wpid);
            if wpid == ctx.pid && IsWindowVisible(hwnd) != 0 && GetWindow(hwnd, 4).is_null() {
                const DWMWA_USE_IMMERSIVE_DARK_MODE: Dword = 20;
                const DWMWA_CAPTION_COLOR: Dword = 35;
                const DWMWA_TEXT_COLOR: Dword = 36;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&ctx.dark as *const Bool).cast(),
                    std::mem::size_of::<Bool>() as Dword,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CAPTION_COLOR,
                    (&ctx.caption as *const Dword).cast(),
                    std::mem::size_of::<Dword>() as Dword,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_TEXT_COLOR,
                    (&ctx.text as *const Dword).cast(),
                    std::mem::size_of::<Dword>() as Dword,
                );
            }
        }
        1
    }

    // Win32 COLORREF byte order is 0x00BBGGRR
    let (caption, text) = if dark {
        (0x0013_1111, 0x00F5_F3F2) // #111113 caption, #F2F3F5 text
    } else {
        (0x00F6_F2F1, 0x001A_1514) // #F1F2F6 caption, #14151A text
    };

    let ctx = Ctx {
        pid: unsafe { GetCurrentProcessId() },
        dark: if dark { 1 } else { 0 },
        caption,
        text,
    };
    unsafe {
        EnumWindows(visit, (&ctx as *const Ctx) as Lparam);
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_windows_titlebar_theme(_dark: bool) {}

fn open_path(win: &MainWindow, ctrl: &mut Controller, path: PathBuf, pw: Option<&[u8]>) {
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            toast(&win, format!("Could not read file: {e}"), "err");
            return;
        }
    };
    let res = match pw {
        Some(p) => Session::from_bytes_with_password(bytes, Some(path.clone()), p),
        None => Session::from_bytes(bytes, Some(path.clone())),
    };
    match res {
        Ok(session) => {
            let page_dims = session.page_size(0).unwrap_or((612.0, 792.0));
            let has_banner = metadata::info(session.document()).encryption.is_some()
                || !verify_signatures(session.document()).is_empty();
            ctrl.install_new_doc(session, pw.map(|b| b.to_vec()));
            ctrl.pending_password_path = None;
            win.set_show_password_modal(false);
            win.set_password_error("".into());
            win.set_show_home(false);
            if has_banner {
                win.set_banner_text(" ".into());
            } else {
                win.set_banner_text("".into());
            }
            let fit = compute_fit_zoom(win, page_dims.0, page_dims.1, true, 1.0);
            if let Some(doc) = ctrl.active_doc_mut() {
                doc.zoom = fit;
            }
            win.set_status_message(format!("Opened {}", path.file_name().unwrap_or_default().to_string_lossy()).into());
            sync_ui(win, ctrl);
        }
        Err(acroforge_cos::Error::Password) | Err(acroforge_cos::Error::Encrypted) => {
            ctrl.pending_password_path = Some(path.clone());
            win.set_password_prompt_file(path.to_string_lossy().into_owned().into());
            win.set_password_error(if pw.is_some() { "Incorrect password. Try again." } else { "" }.into());
            win.set_show_password_modal(true);
        }
        Err(e) => toast(&win, format!("Failed to open PDF: {e}"), "err"),
    }
}

fn run_search(win: &MainWindow, ctrl: &mut Controller, query: &str) {
    let cs = win.get_find_case_sensitive();
    let Some(doc) = ctrl.active_doc_mut() else { return };
    doc.hits.clear();
    doc.active_hit = 0;
    let needle = query.trim();
    if needle.is_empty() {
        win.set_find_status("".into());
        sync_ui(win, ctrl);
        return;
    }

    let needle_cmp = if cs {
        needle.to_string()
    } else {
        needle.to_ascii_lowercase()
    };

    for pg in 0..doc.session.page_count() {
        let Ok(items) = doc.session.page_text(pg) else { continue };
        let (pw, ph) = doc.session.page_size(pg).unwrap_or((612.0, 792.0));
        let mut combined = String::new();
        let mut spans = Vec::new();
        let mut prev_pos: Option<(f64, f64, f64)> = None;
        for it in &items {
            if let Some((py, p_end_x, psize)) = prev_pos {
                let sz = psize.max(it.size).max(1.0);
                if (it.y - py).abs() > sz * 0.6 {
                    combined.push('\n');
                } else if it.x - p_end_x > sz * 0.18 {
                    combined.push(' ');
                }
            }
            let start = combined.len();
            combined.push_str(&it.text);
            spans.push((start, combined.len(), it.bbox()));
            prev_pos = Some((it.y, it.end_x, it.size));
        }
        let hay = if cs { combined.clone() } else { combined.to_ascii_lowercase() };
        for (idx, m) in hay.match_indices(&needle_cmp) {
            let end = idx + m.len();
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for &(ss, se, bb) in &spans {
                if se > idx && ss < end {
                    x0 = x0.min(bb[0]);
                    y0 = y0.min(bb[1]);
                    x1 = x1.max(bb[2]);
                    y1 = y1.max(bb[3]);
                }
            }
            if x0.is_finite() && pw > 0.0 && ph > 0.0 {
                doc.hits.push((
                    pg,
                    [
                        (x0 / pw) as f32,
                        (y0 / ph) as f32,
                        ((x1 - x0).max(6.0) / pw) as f32,
                        ((y1 - y0).max(8.0) / ph) as f32,
                    ],
                ));
            }
        }
    }

    if let Some(&(pg, _)) = doc.hits.first() {
        doc.current_page = pg;
        win.set_find_status(format!("1 of {}", doc.hits.len()).into());
    } else {
        win.set_find_status("No matches".into());
    }
    sync_ui(win, ctrl);
}

fn dispatch_command(win: &MainWindow, ctrl: &mut Controller, cmd: &str) {
    match cmd {
        "file.open" => {
            if let Some(path) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                open_path(win, ctrl, path, None);
            }
        }
        "file.new" => {
            win.set_show_create_modal(true);
        }
        "create.images" => {
            if let Some(paths) = FileDialog::new()
                .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "tiff", "tif", "gif"])
                .pick_files()
            {
                match create_from_images(&paths) {
                    Ok(bytes) => {
                        if let Ok(s) = Session::from_bytes(bytes, None) {
                            ctrl.install_new_doc(s, None);
                            win.set_show_home(false);
                            toast(&win, format!("Created PDF from {} image(s)", paths.len()), "ok");
                            sync_ui(win, ctrl);
                        }
                    }
                    Err(e) => toast(&win, format!("Image import failed: {e}"), "err"),
                }
            }
        }
        "create.text" => {
            if let Some(path) = FileDialog::new()
                .add_filter("Text / Markdown", &["txt", "md", "log", "csv"])
                .pick_file()
            {
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        let title = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Document".into());
                        match create_from_text(&text, &title, PageSize::A4, 11.0) {
                            Ok(bytes) => {
                                if let Ok(s) = Session::from_bytes(bytes, None) {
                                    ctrl.install_new_doc(s, None);
                                    win.set_show_home(false);
                                    toast(&win, "Converted text to PDF", "ok");
                                    sync_ui(win, ctrl);
                                }
                            }
                            Err(e) => toast(&win, format!("Conversion failed: {e}"), "err"),
                        }
                    }
                    Err(e) => toast(&win, format!("Read error: {e}"), "err"),
                }
            }
        }
        "create.combine" => {
            if let Some(paths) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() {
                if paths.len() < 2 {
                    toast(&win, "Select at least two PDFs to combine.", "warn");
                    return;
                }
                let mut loaded = Vec::new();
                for p in &paths {
                    match std::fs::read(p).ok().and_then(|b| Document::from_bytes(b).ok()) {
                        Some(d) => loaded.push(d),
                        None => {
                            toast(&win, format!("Could not read {}", p.display()), "err");
                            return;
                        }
                    }
                }
                let refs: Vec<&Document> = loaded.iter().collect();
                match merge(&refs) {
                    Ok(bytes) => {
                        if let Ok(s) = Session::from_bytes(bytes, None) {
                            ctrl.install_new_doc(s, None);
                            win.set_show_home(false);
                            toast(&win, format!("Combined {} PDFs", paths.len()), "ok");
                            sync_ui(win, ctrl);
                        }
                    }
                    Err(e) => toast(&win, format!("Combine failed: {e}"), "err"),
                }
            }
        }
        "file.save" => {
            let has_path = ctrl.active_doc().and_then(|d| d.session.path()).is_some();
            if !has_path {
                dispatch_command(win, ctrl, "file.save_as");
                return;
            }
            if let Some(doc) = ctrl.active_doc_mut() {
                match doc.session.save() {
                    Ok(p) => {
                        toast(&win, format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()), "ok");
                        sync_ui(win, ctrl);
                    }
                    Err(e) => toast(&win, format!("Save failed: {e}"), "err"),
                }
            }
        }
        "file.save_as" => {
            if let Some(path) = FileDialog::new()
                .add_filter("PDF", &["pdf"])
                .set_file_name("document.pdf")
                .save_file()
            {
                if let Some(doc) = ctrl.active_doc_mut() {
                    match doc.session.save_as(&path) {
                        Ok(_) => {
                            let saved = path.clone();
                            ctrl.prefs.push_recent(&saved);
                            toast(&win, format!("Saved as {}", saved.display()), "ok");
                            sync_ui(win, ctrl);
                        }
                        Err(e) => toast(&win, format!("Save As failed: {e}"), "err"),
                    }
                }
            }
        }
        "file.print" => {
            if ctrl.active_doc().is_none() {
                toast(win, "Open a PDF before printing.", "warn");
                return;
            }
            win.set_show_print_modal(true);
        }
        "file.close" => {
            if let Some(i) = ctrl.active_idx {
                ctrl.docs.remove(i);
                ctrl.active_idx = if ctrl.docs.is_empty() {
                    None
                } else {
                    Some(i.min(ctrl.docs.len() - 1))
                };
                sync_ui(win, ctrl);
            }
        }
        "edit.undo" => {
            if let Some(doc) = ctrl.active_doc_mut() {
                if let Ok(true) = doc.session.undo() {
                    sync_ui(win, ctrl);
                }
            }
        }
        "edit.redo" => {
            if let Some(doc) = ctrl.active_doc_mut() {
                if let Ok(true) = doc.session.redo() {
                    sync_ui(win, ctrl);
                }
            }
        }
        "edit.find" => {
            win.set_show_find_bar(!win.get_show_find_bar());
        }
        "view.zoom_in" => {
            if let Some(doc) = ctrl.active_doc_mut() {
                doc.zoom = (doc.zoom * 1.18).clamp(0.25, 4.0);
                sync_ui(win, ctrl);
            }
        }
        "view.zoom_out" => {
            if let Some(doc) = ctrl.active_doc_mut() {
                doc.zoom = (doc.zoom / 1.18).clamp(0.25, 4.0);
                sync_ui(win, ctrl);
            }
        }
        "view.fit_page" => {
            let dims = ctrl
                .active_doc()
                .and_then(|d| d.session.page_size(d.current_page))
                .unwrap_or((612.0, 792.0));
            let fit = compute_fit_zoom(win, dims.0, dims.1, true, 1.0);
            if let Some(doc) = ctrl.active_doc_mut() {
                doc.zoom = fit;
                sync_ui(win, ctrl);
            }
        }
        "view.fit_width" => {
            let dims = ctrl
                .active_doc()
                .and_then(|d| d.session.page_size(d.current_page))
                .unwrap_or((612.0, 792.0));
            let fit = compute_fit_zoom(win, dims.0, dims.1, false, 3.0);
            if let Some(doc) = ctrl.active_doc_mut() {
                doc.zoom = fit;
                sync_ui(win, ctrl);
            }
        }
        "view.theme" => {
            let next = !win.global::<Theme>().get_dark_mode();
            win.invoke_sync_color_scheme(next);
            apply_windows_titlebar_theme(next);
            ctrl.prefs.dark_mode = next;
            ctrl.prefs.save();
        }
        "org.reverse" => match ctrl.apply_edit(|d| reverse_pages(d)) {
            Ok(_) => {
                toast(&win, "Reversed page order", "ok");
                sync_ui(win, ctrl);
            }
            Err(e) => toast(&win, e, "err"),
        },
        "app.palette" => {
            let open = !win.get_show_palette();
            win.set_show_palette(open);
            if open {
                win.set_palette_query("".into());
                sync_palette(win, "");
            }
        }
        "app.prefs" => win.set_show_prefs(true),
        "app.about" => win.set_show_about(true),
        other if other.starts_with("panel.") => {
            let panel = other.trim_start_matches("panel.");
            win.set_left_panel_open(true);
            win.set_active_tool_panel(panel.into());
        }
        _ => {}
    }
}

fn unit_from_idx(idx: i32) -> MeasureUnit {
    match idx {
        0 => MeasureUnit::Pt,
        2 => MeasureUnit::Mm,
        3 => MeasureUnit::Cm,
        4 => MeasureUnit::Ft,
        5 => MeasureUnit::M,
        _ => MeasureUnit::In,
    }
}

/// Start the native cross-platform AcroForge Slint application.
pub fn run(initial_file: Option<PathBuf>) -> anyhow::Result<()> {
    let win = MainWindow::new().map_err(|e| anyhow::anyhow!("Slint init failed: {e}"))?;
    let ctrl = Rc::new(RefCell::new(Controller::new()));

    {
        let c = ctrl.borrow();
        win.invoke_sync_color_scheme(c.prefs.dark_mode);
        apply_windows_titlebar_theme(c.prefs.dark_mode);
        win.set_author_name(c.prefs.author.clone().into());
        sync_recents(&win, &c.prefs);
        sync_palette(&win, "");
    }

    if let Some(path) = initial_file {
        if path.exists() {
            open_path(&win, &mut ctrl.borrow_mut(), path, None);
        }
    }

    // Macro to keep callback registration concise and leak-free.
    macro_rules! cb {
        ($weak:ident, $ctrl:ident) => {{
            let $weak = win.as_weak();
            let $ctrl = ctrl.clone();
            ($weak, $ctrl)
        }};
    }

    // General command dispatcher
    {
        let (w, c) = cb!(w, c);
        win.on_command(move |cmd| {
            if let Some(win) = w.upgrade() {
                dispatch_command(&win, &mut c.borrow_mut(), cmd.as_str());
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_palette_cmd(move |cmd| {
            if let Some(win) = w.upgrade() {
                dispatch_command(&win, &mut c.borrow_mut(), cmd.as_str());
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_palette_filter(move |q| {
            if let Some(win) = w.upgrade() {
                sync_palette(&win, q.as_str());
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_select_tab(move |id| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(idx) = st.docs.iter().position(|d| d.id == id) {
                    st.active_idx = Some(idx);
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_close_tab(move |id| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(idx) = st.docs.iter().position(|d| d.id == id) {
                    st.docs.remove(idx);
                    st.active_idx = if st.docs.is_empty() {
                        None
                    } else {
                        Some(idx.min(st.docs.len() - 1))
                    };
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_open_recent(move |p| {
            if let Some(win) = w.upgrade() {
                open_path(&win, &mut c.borrow_mut(), PathBuf::from(p.as_str()), None);
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_submit_password(move || {
            if let Some(win) = w.upgrade() {
                let pw = win.get_pwd_input().to_string();
                let mut st = c.borrow_mut();
                if let Some(path) = st.pending_password_path.clone() {
                    open_path(&win, &mut st, path, Some(pw.as_bytes()));
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_create_blank_confirmed(move || {
            if let Some(win) = w.upgrade() {
                let size = match win.get_create_size_idx() {
                    1 => PageSize::Letter,
                    2 => PageSize::Legal,
                    3 => PageSize::A3,
                    4 => PageSize::Tabloid,
                    _ => PageSize::A4,
                };
                let pages = win.get_create_pages().parse::<usize>().unwrap_or(1).clamp(1, 500);
                let title = win.get_create_title().to_string();
                let bytes = blank_pdf(size, win.get_create_landscape(), pages, &title);
                if let Ok(s) = Session::from_bytes(bytes, None) {
                    let mut st = c.borrow_mut();
                    st.install_new_doc(s, None);
                    win.set_show_create_modal(false);
                    win.set_show_home(false);
                    toast(&win, format!("Created {pages}-page blank PDF"), "ok");
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_go_page(move |p| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    let max = doc.session.page_count().saturating_sub(1);
                    doc.current_page = (p.max(0) as usize).min(max);
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_page_input_submitted(move |txt| {
            if let Some(win) = w.upgrade() {
                if let Ok(p) = txt.trim().parse::<usize>() {
                    let mut st = c.borrow_mut();
                    if let Some(doc) = st.active_doc_mut() {
                        let max = doc.session.page_count().saturating_sub(1);
                        doc.current_page = p.saturating_sub(1).min(max);
                        sync_ui(&win, &st);
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_set_zoom(move |z| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.zoom = z.clamp(0.25, 4.0);
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_set_view_mode(move |m| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.view_mode = m.to_string();
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_set_tool(move |t| {
            if let Some(win) = w.upgrade() {
                win.set_active_tool(t.clone());
                win.set_status_message(format!("Active tool: {t}").into());
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_open_tool_panel(move |p| {
            if let Some(win) = w.upgrade() {
                win.set_left_panel_open(true);
                win.set_active_tool_panel(p);
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_set_right_tab(move |t| {
            if let Some(win) = w.upgrade() {
                win.set_right_tab(t);
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_toggle_theme(move || {
            if let Some(win) = w.upgrade() {
                dispatch_command(&win, &mut c.borrow_mut(), "view.theme");
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_dismiss_toast(move || {
            if let Some(win) = w.upgrade() {
                win.set_toast_text("".into());
            }
        });
    }

    // Search callbacks
    {
        let (w, c) = cb!(w, c);
        win.on_find_changed(move |q| {
            if let Some(win) = w.upgrade() {
                run_search(&win, &mut c.borrow_mut(), q.as_str());
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_toggle_find_case(move || {
            if let Some(win) = w.upgrade() {
                let next = !win.get_find_case_sensitive();
                win.set_find_case_sensitive(next);
                let q = win.get_find_query().to_string();
                run_search(&win, &mut c.borrow_mut(), &q);
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_find_next(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    if !doc.hits.is_empty() {
                        doc.active_hit = (doc.active_hit + 1) % doc.hits.len();
                        doc.current_page = doc.hits[doc.active_hit].0;
                        win.set_find_status(format!("{} of {}", doc.active_hit + 1, doc.hits.len()).into());
                        sync_ui(&win, &st);
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_find_prev(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    if !doc.hits.is_empty() {
                        doc.active_hit = if doc.active_hit == 0 {
                            doc.hits.len() - 1
                        } else {
                            doc.active_hit - 1
                        };
                        doc.current_page = doc.hits[doc.active_hit].0;
                        win.set_find_status(format!("{} of {}", doc.active_hit + 1, doc.hits.len()).into());
                        sync_ui(&win, &st);
                    }
                }
            }
        });
    }

    // Edit PDF actions
    {
        let (w, c) = cb!(w, c);
        win.on_apply_watermark(move || {
            if let Some(win) = w.upgrade() {
                let opts = WatermarkOptions {
                    text: win.get_wm_text().to_string(),
                    opacity: win.get_wm_opacity().parse().unwrap_or(0.25),
                    angle_deg: win.get_wm_angle().parse().unwrap_or(45.0),
                    font_size: win.get_wm_size().parse().unwrap_or(48.0),
                    ..Default::default()
                };
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_watermark(d, &opts)) {
                    Ok(_) => { toast(&win, "Watermark applied", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_header_footer(move || {
            if let Some(win) = w.upgrade() {
                let opts = HeaderFooterOptions {
                    header_left: win.get_hf_header_left().to_string(),
                    header_center: win.get_hf_header().to_string(),
                    header_right: win.get_hf_header_right().to_string(),
                    footer_left: win.get_hf_footer_left().to_string(),
                    footer_center: win.get_hf_footer().to_string(),
                    footer_right: win.get_hf_footer_right().to_string(),
                    ..Default::default()
                };
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_header_footer(d, &opts)) {
                    Ok(_) => { toast(&win, "Headers & footers applied", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_bates(move || {
            if let Some(win) = w.upgrade() {
                let opts = BatesOptions {
                    prefix: win.get_bates_prefix().to_string(),
                    start_number: win.get_bates_start().parse().unwrap_or(1),
                    ..Default::default()
                };
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_bates_numbering(d, &opts)) {
                    Ok(_) => { toast(&win, "Bates numbering applied", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_background(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_background(d, (0.97, 0.96, 0.91), 0.35, &[])) {
                    Ok(_) => { toast(&win, "Page background tint applied", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_add_image_overlay(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new()
                    .add_filter("Images", &["png", "jpg", "jpeg", "bmp", "tiff"])
                    .pick_file()
                else { return };
                let Ok(img_bytes) = std::fs::read(&path) else {
                    toast(&win, "Could not read image", "err");
                    return;
                };
                let mut st = c.borrow_mut();
                let cur = st.active_doc().map(|d| d.current_page).unwrap_or(0);
                match st.apply_edit(|d| acroforge_doc::overlay_image(d, cur, [72.0, 72.0, 272.0, 222.0], &img_bytes)) {
                    Ok(_) => { toast(&win, "Image added to page", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }

    // Organize pages callbacks
    {
        let (w, c) = cb!(w, c);
        win.on_rotate_page_at(move |pg, delta| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| rotate_pages(d, &[pg.max(0) as usize], delta)) {
                    Ok(_) => { toast(&win, format!("Rotated page {}", pg + 1), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_delete_page_at(move |pg| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| delete_pages(d, &[pg.max(0) as usize])) {
                    Ok(_) => { toast(&win, format!("Deleted page {}", pg + 1), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_move_page_at(move |from, to| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| move_page(d, from.max(0) as usize, to.max(0) as usize)) {
                    Ok(_) => { sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_duplicate_page_at(move |pg| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| duplicate_page(d, pg.max(0) as usize)) {
                    Ok(_) => { toast(&win, format!("Duplicated page {}", pg + 1), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_insert_blank_after(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let at = st.active_doc().map(|d| d.current_page + 1).unwrap_or(0);
                match st.apply_edit(|d| insert_blank_page(d, at, 595.28, 841.89)) {
                    Ok(_) => { toast(&win, "Inserted blank A4 page", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_extract_page_at(move |pg| {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new()
                    .add_filter("PDF", &["pdf"])
                    .set_file_name(format!("page-{}.pdf", pg + 1))
                    .save_file()
                else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match extract_pages(doc.session.document(), &[pg.max(0) as usize])
                        .and_then(|b| std::fs::write(&path, b).map_err(Into::into))
                    {
                        Ok(_) => toast(&win, format!("Extracted page {} to file", pg + 1), "ok"),
                        Err(e) => toast(&win, format!("Extract failed: {e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_split_every_n(move || {
            if let Some(win) = w.upgrade() {
                let n = win.get_split_every_text().parse::<usize>().unwrap_or(1).max(1);
                let Some(dir) = FileDialog::new().pick_folder() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match split_every(doc.session.document(), n) {
                        Ok(parts) => {
                            for (i, bytes) in parts.iter().enumerate() {
                                let _ = std::fs::write(dir.join(format!("split-{:03}.pdf", i + 1)), bytes);
                            }
                            toast(&win, format!("Split into {} PDF file(s)", parts.len()), "ok");
                        }
                        Err(e) => toast(&win, format!("Split failed: {e}"), "err"),
                    }
                }
            }
        });
    }

    // Export callbacks
    {
        let (w, c) = cb!(w, c);
        win.on_export_as(move |fmt| {
            if let Some(win) = w.upgrade() {
                let ext = fmt.as_str();
                let Some(path) = FileDialog::new()
                    .set_file_name(format!("export.{ext}"))
                    .save_file()
                else { return };
                let st = c.borrow();
                let Some(doc) = st.active_doc() else { return };
                let s = &doc.session;
                let pg = doc.current_page;
                let title = s.title();
                let res: Result<(), String> = match ext {
                    "png" => export::page_image(s, pg, 2.0, ExportFormat::Png, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "jpg" => export::page_image(s, pg, 2.0, ExportFormat::Jpeg, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "tiff" => export_tiff(s, pg, 2.0, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "svg" => export_page_svg(s, pg, 2.0, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "docx" => document_docx(s, &title, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "rtf" => document_rtf(s, &title).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    "html" => export::document_html(s, &title).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    "md" => document_markdown(s, &title).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    "txt" => export::document_text(s).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    "xml" => document_xml(s, &title).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    "csv" => document_csv(s).and_then(|t| std::fs::write(&path, t).map_err(Into::into)).map_err(|e| e.to_string()),
                    _ => Err("Unsupported format".into()),
                };
                match res {
                    Ok(_) => toast(&win, format!("Exported {}", path.file_name().unwrap_or_default().to_string_lossy()), "ok"),
                    Err(e) => toast(&win, format!("Export failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_all_pages(move |fmt| {
            if let Some(win) = w.upgrade() {
                let Some(dir) = FileDialog::new().pick_folder() else { return };
                let f = if fmt == "jpg" { ExportFormat::Jpeg } else { ExportFormat::Png };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match export::export_all(&doc.session, &dir, 1.8, f) {
                        Ok(list) => toast(&win, format!("Exported {} page(s)", list.len()), "ok"),
                        Err(e) => toast(&win, format!("Batch export failed: {e}"), "err"),
                    }
                }
            }
        });
    }

    // Bookmarks, comments, forms, attachments, metadata
    {
        let (w, c) = cb!(w, c);
        win.on_add_bookmark(move || {
            if let Some(win) = w.upgrade() {
                let title = win.get_bm_new_title().trim().to_string();
                let mut st = c.borrow_mut();
                let pg = st.active_doc().map(|d| d.current_page).unwrap_or(0);
                let label = if title.is_empty() { format!("Page {}", pg + 1) } else { title };
                let res = st.apply_edit(|d| {
                    let refs: Vec<_> = acroforge_ops::collect_pages(d)?.into_iter().filter_map(|p| p.r).collect();
                    bookmarks::add(d, &refs, &label, Some(pg))
                });
                match res {
                    Ok(_) => { win.set_bm_new_title("".into()); toast(&win, "Bookmark added", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_delete_bookmark(move |idx| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let res = st.apply_edit(|d| {
                    let refs: Vec<_> = acroforge_ops::collect_pages(d)?.into_iter().filter_map(|p| p.r).collect();
                    let mut items = bookmarks::read(d, &refs);
                    let target = idx.max(0) as usize;
                    if target < items.len() {
                        items.remove(target);
                    }
                    bookmarks::write(d, &items, &refs)
                });
                if res.is_ok() { sync_ui(&win, &st); }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_delete_comment(move |pg, idx| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| acroforge_doc::annotate::delete_annot(d, pg.max(0) as usize, idx.max(0) as usize)) {
                    Ok(_) => { toast(&win, "Comment removed", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_comments_xfdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("XFDF", &["xfdf"]).set_file_name("comments.xfdf").save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match export_comments_xfdf(doc.session.document()).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
                        Ok(_) => toast(&win, "Comments exported as XFDF", "ok"),
                        Err(e) => toast(&win, format!("Export failed: {e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_update_form_field(move |name, val| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| forms::set_field(d, name.as_str(), val.as_str())) {
                    Ok(_) => { toast(&win, format!("Updated field '{name}'"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_toggle_form_checkbox(move |name, checked| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let v = if checked { "Yes" } else { "" };
                match st.apply_edit(|d| forms::set_field(d, name.as_str(), v)) {
                    Ok(_) => sync_ui(&win, &st),
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_flatten_form(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| forms::flatten(d)) {
                    Ok(_) => { toast(&win, "Form flattened permanently", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_reset_form(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| reset_form(d)) {
                    Ok(_) => { toast(&win, "Form fields reset", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_form_csv(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("form-data.csv").save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match export_form_csv(doc.session.document()).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
                        Ok(_) => toast(&win, "Form data exported as CSV", "ok"),
                        Err(e) => toast(&win, format!("{e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_form_xfdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("XFDF", &["xfdf"]).set_file_name("form-data.xfdf").save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match export_form_xfdf(doc.session.document()).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
                        Ok(_) => toast(&win, "Form data exported as XFDF", "ok"),
                        Err(e) => toast(&win, format!("{e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_import_form_xfdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("XFDF", &["xfdf"]).pick_file() else { return };
                let Ok(xfdf) = std::fs::read_to_string(&path) else {
                    toast(&win, "Could not read XFDF", "err");
                    return;
                };
                let mut st = c.borrow_mut();
                let mut count = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, n) = import_form_xfdf(d, &xfdf)?;
                    count = n;
                    Ok(b)
                });
                match res {
                    Ok(_) => { toast(&win, format!("Imported {count} field value(s)"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_add_attachment(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().pick_file() else { return };
                let Ok(bytes) = std::fs::read(&path) else {
                    toast(&win, "Could not read file", "err");
                    return;
                };
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_attachment(d, &name, &bytes, "Attached via AcroForge")) {
                    Ok(_) => { toast(&win, format!("Attached {name}"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_extract_attachment(move |name| {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().set_file_name(name.as_str()).save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match extract_attachment(doc.session.document(), name.as_str())
                        .and_then(|b| std::fs::write(&path, b).map_err(Into::into))
                    {
                        Ok(_) => toast(&win, format!("Saved attachment {name}"), "ok"),
                        Err(e) => toast(&win, format!("{e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_save_metadata(move || {
            if let Some(win) = w.upgrade() {
                let meta = Metadata {
                    title: win.get_meta_title().to_string(),
                    author: win.get_meta_author().to_string(),
                    subject: win.get_meta_subject().to_string(),
                    keywords: win.get_meta_keywords().to_string(),
                    creator: win.get_meta_creator().to_string(),
                    producer: "AcroForge — Tervixa Forge".into(),
                    mod_date: acroforge_doc::metadata::now_pdf_date(),
                    ..Default::default()
                };
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| metadata::write(d, &meta)) {
                    Ok(_) => { toast(&win, "Document metadata saved", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }

    // Security, Redaction, Digital Signatures
    {
        let (w, c) = cb!(w, c);
        win.on_apply_encryption(move || {
            if let Some(win) = w.upgrade() {
                let user_pw = win.get_protect_user_pw().to_string();
                let owner_pw = win.get_protect_owner_pw().to_string();
                let strength = match win.get_protect_strength() {
                    0 => acroforge_doc::protect::Strength::Rc4_128,
                    1 => acroforge_doc::protect::Strength::Aes128,
                    _ => acroforge_doc::protect::Strength::Aes256,
                };
                let perms = acroforge_doc::protect::Permissions {
                    print: win.get_perm_print(),
                    print_high: win.get_perm_print(),
                    copy: win.get_perm_copy(),
                    modify: win.get_perm_modify(),
                    annotate: win.get_perm_annotate(),
                    fill_forms: true,
                    extract_for_access: true,
                    assemble: win.get_perm_modify(),
                };
                let mut st = c.borrow_mut();
                let reopen_pw = if !user_pw.is_empty() { user_pw.clone() } else { String::new() };
                let res = {
                    let Some(doc) = st.active_doc_mut() else { return };
                    match protect(doc.session.document(), &user_pw, &owner_pw, perms, strength) {
                        Ok(bytes) => {
                            if reopen_pw.is_empty() {
                                doc.password = None;
                                doc.session.install(bytes).map_err(|e| e.to_string())
                            } else {
                                doc.password = Some(reopen_pw.as_bytes().to_vec());
                                doc.session.install_encrypted(bytes, reopen_pw.as_bytes()).map_err(|e| e.to_string())
                            }
                        }
                        Err(e) => Err(e.to_string()),
                    }
                };
                match res {
                    Ok(_) => { toast(&win, "Document encrypted successfully", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, format!("Encrypt failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_remove_encryption(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    match remove_protection(doc.session.document()) {
                        Ok(bytes) => {
                            doc.password = None;
                            if doc.session.install(bytes).is_ok() {
                                toast(&win, "Protection removed", "ok");
                                sync_ui(&win, &st);
                            }
                        }
                        Err(e) => toast(&win, format!("{e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_redactions(move || {
            if let Some(win) = w.upgrade() {
                let scrub = win.get_redact_scrub_meta();
                let mut st = c.borrow_mut();
                let mut count = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, n) = apply_redactions(d, scrub)?;
                    count = n;
                    Ok(b)
                });
                match res {
                    Ok(_) => { toast(&win, format!("Permanently redacted {count} area(s)"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_search_redact(move || {
            if let Some(win) = w.upgrade() {
                let q = win.get_redact_query().to_string();
                let scrub = win.get_redact_scrub_meta();
                let author = win.get_author_name().to_string();
                let mut st = c.borrow_mut();
                let mut count = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, n) = search_and_redact(d, &q, false, scrub, &author)?;
                    count = n;
                    Ok(b)
                });
                match res {
                    Ok(_) => { toast(&win, format!("Redacted {count} match(es) permanently"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_sign_doc(move || {
            if let Some(win) = w.upgrade() {
                let signer = win.get_sig_signer().to_string();
                let reason = win.get_sig_reason().to_string();
                let loc = win.get_sig_location().to_string();
                let mut st = c.borrow_mut();
                let pg = st.active_doc().map(|d| d.current_page).unwrap_or(0);
                let mut key_hint = String::new();
                match st.apply_edit(|d| {
                    let (bytes, pk) = sign_document_ed25519(d, &signer, &reason, &loc, pg, [72.0, 680.0, 310.0, 742.0])?;
                    key_hint = pk.chars().take(10).collect();
                    Ok(bytes)
                }) {
                    Ok(_) => {
                        win.set_right_panel_open(true);
                        win.set_right_tab(5);
                        toast(&win, format!("Signed with Ed25519-SHA256 (key {key_hint}...)"), "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_verify_sigs(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.signatures = verify_signatures(doc.session.document());
                    let n = doc.signatures.len();
                    let ok = doc.signatures.iter().filter(|s| s.valid).count();
                    win.set_right_panel_open(true);
                    win.set_right_tab(5);
                    toast(&win, format!("Verified {ok}/{n} signature(s) valid"), if ok == n { "ok" } else { "warn" });
                    sync_ui(&win, &st);
                }
            }
        });
    }

    // Accessibility, Print Production, Compare, Optimize
    {
        let (w, c) = cb!(w, c);
        win.on_run_a11y_check(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.audit = accessibility_check(doc.session.document());
                    let errs = doc.audit.iter().filter(|f| f.severity == Severity::Error).count();
                    win.set_right_panel_open(true);
                    win.set_right_tab(7);
                    toast(&win, format!("Accessibility audit: {errs} error(s)"), if errs == 0 { "ok" } else { "warn" });
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_auto_tag(move || {
            if let Some(win) = w.upgrade() {
                let lang = win.get_a11y_lang().to_string();
                let title = win.get_a11y_title().to_string();
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| auto_tag_document(d, &lang, &title)) {
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.audit = accessibility_check(doc.session.document());
                        }
                        win.set_right_panel_open(true);
                        win.set_right_tab(7);
                        toast(&win, "Auto-tagged PDF structure & language", "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_preflight(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.audit = preflight_check(doc.session.document());
                    win.set_right_panel_open(true);
                    win.set_right_tab(7);
                    toast(&win, "Preflight check completed", "ok");
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_printer_marks(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| add_printer_marks(d, &PrinterMarksOptions::default())) {
                    Ok(_) => { toast(&win, "Added crop marks, registration, color bars & TrimBox", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_grayscale(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| convert_to_grayscale(d)) {
                    Ok(_) => { toast(&win, "Converted PDF content streams to DeviceGray", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_hairline_fix(move || {
            if let Some(win) = w.upgrade() {
                let min_w = win.get_hairline_min().parse::<f64>().unwrap_or(0.5);
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| hairline_fix(d, min_w)) {
                    Ok(_) => { toast(&win, format!("Fixed hairline strokes (< {min_w} pt)"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_toggle_output_preview(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    doc.output_preview_gray = !doc.output_preview_gray;
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_compare(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() else { return };
                let other = match Session::open(&path) {
                    Ok(s) => s,
                    Err(e) => { toast(&win, format!("Cannot open second PDF: {e}"), "err"); return; }
                };
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    let pg = doc.current_page;
                    match compare_documents(&doc.session, &other, pg) {
                        Ok(rep) => {
                            let added: usize = rep.diffs.iter().map(|d| d.added_lines.len()).sum();
                            let removed: usize = rep.diffs.iter().map(|d| d.removed_lines.len()).sum();
                            let pct = rep.diffs.get(pg).map(|d| d.pixel_diff_pct).unwrap_or(0.0);
                            doc.compare_summary = format!(
                                "A: {} pages vs B: {} pages\nText delta: +{added} / -{removed} line(s)\nPage {} pixel diff: {pct:.2}%",
                                rep.pages_a, rep.pages_b, pg + 1
                            );
                            let name_a = doc.session.title();
                            let name_b = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            doc.compare_html = compare_report_html(&rep, &name_a, &name_b);
                            doc.compare_diff = rep.diff_image;
                            doc.view_mode = "compare".into();
                            toast(&win, "Compare complete — showing redline heatmap", "ok");
                            sync_ui(&win, &st);
                        }
                        Err(e) => toast(&win, format!("Compare failed: {e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_optimize(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let mut summary = String::new();
                let res = st.apply_edit(|d| {
                    let rep = optimize_pdf(d)?;
                    let saved = rep.before_bytes as i64 - rep.after_bytes as i64;
                    let pct = if rep.before_bytes > 0 {
                        (saved as f64 / rep.before_bytes as f64) * 100.0
                    } else {
                        0.0
                    };
                    summary = format!(
                        "{} → {} ({:+.1}%)\nObjects kept: {}\nStreams compressed: {}",
                        format_bytes(rep.before_bytes),
                        format_bytes(rep.after_bytes),
                        -pct,
                        rep.objects_kept,
                        rep.streams_compressed
                    );
                    Ok(rep.bytes)
                });
                match res {
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.optimize_summary = summary;
                        }
                        toast(&win, "PDF optimized", "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }

    // Canvas interactive pointer handling (Annotations, Text, Forms, Redaction, Crop, Measure)
    {
        let (w, c) = cb!(w, c);
        win.on_canvas_pointer_down(move |pg, nx, ny| {
            if let Some(win) = w.upgrade() {
                let tool = win.get_active_tool().to_string();
                let mut st = c.borrow_mut();
                let idx = pg.max(0) as usize;
                st.drag_start = Some((idx, nx, ny));
                st.ink_points.clear();
                if tool == "ink" {
                    st.ink_points.push((nx, ny));
                }
                if !matches!(tool.as_str(), "select" | "hand") {
                    win.set_drag_active(true);
                    win.set_drag_page(pg);
                    win.set_drag_x0(nx);
                    win.set_drag_y0(ny);
                    win.set_drag_x1(nx);
                    win.set_drag_y1(ny);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_canvas_pointer_move(move |pg, nx, ny| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let cur_tool = win.get_active_tool().to_string();
                let is_dragging = st.drag_start.is_some();
                if cur_tool == "ink" && is_dragging {
                    st.ink_points.push((nx, ny));
                }
                if let Some(doc) = st.active_doc() {
                    if let Some((pw, ph)) = doc.session.page_size(pg.max(0) as usize) {
                        let px = nx as f64 * pw;
                        let py = ny as f64 * ph;
                        win.set_cursor_readout(format!("{px:.0}, {py:.0} pt").into());
                        if let Some((_, sx, sy)) = st.drag_start {
                            win.set_drag_x1(nx);
                            win.set_drag_y1(ny);
                            if cur_tool == "measure" {
                                let u = unit_from_idx(win.get_measure_unit_idx());
                                let sc = win.get_measure_scale().parse::<f64>().unwrap_or(1.0);
                                let d = measure_distance((sx as f64 * pw, sy as f64 * ph), (px, py), u, sc);
                                win.set_measure_readout(format!("Dist: {d:.2} {}", u.label()).into());
                            }
                        }
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_canvas_pointer_up(move |pg, nx, ny| {
            if let Some(win) = w.upgrade() {
                win.set_drag_active(false);
                let tool = win.get_active_tool().to_string();
                let mut st = c.borrow_mut();
                let Some((spg, sx, sy)) = st.drag_start.take() else { return };
                let idx = spg.min(pg.max(0) as usize);
                let (pw, ph) = st
                    .active_doc()
                    .and_then(|d| d.session.page_size(idx))
                    .unwrap_or((612.0, 792.0));
                let x0 = sx.min(nx) as f64 * pw;
                let y0 = sy.min(ny) as f64 * ph;
                let x1 = sx.max(nx) as f64 * pw;
                let y1 = sy.max(ny) as f64 * ph;
                let dx = (x1 - x0).max(20.0);
                let dy = (y1 - y0).max(16.0);
                let author = win.get_author_name().to_string();
                let note = win.get_note_draft().to_string();

                let res: Option<Result<&str, String>> = match tool.as_str() {
                    "highlight" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_mark(d, idx, Mark::Highlight, &[[x0, y0, x0 + dx, y0 + dy]], &AnnotStyle::highlight(), &note, &author)
                    }).map(|_| "Added highlight")),
                    "underline" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_mark(d, idx, Mark::Underline, &[[x0, y0, x0 + dx, y0 + dy]], &AnnotStyle::underline(), &note, &author)
                    }).map(|_| "Added underline")),
                    "strikeout" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_mark(d, idx, Mark::StrikeOut, &[[x0, y0, x0 + dx, y0 + dy]], &AnnotStyle::underline(), &note, &author)
                    }).map(|_| "Added strikeout")),
                    "note" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_note(d, idx, (x0, y0), &note, &author)
                    }).map(|_| "Added sticky note")),
                    "freetext" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_freetext(d, idx, [x0, y0, x0 + dx.max(120.0), y0 + dy.max(36.0)], &note, 12.0, &AnnotStyle::ink((0.1, 0.12, 0.18), 1.0), &author)
                    }).map(|_| "Added text box")),
                    "rect" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_shape(d, idx, [x0, y0, x0 + dx, y0 + dy], false, &AnnotStyle::ink((0.09, 0.34, 0.96), 2.0), &note, &author)
                    }).map(|_| "Added rectangle")),
                    "ellipse" => Some(st.apply_edit(|d| {
                        acroforge_doc::annotate::add_shape(d, idx, [x0, y0, x0 + dx, y0 + dy], true, &AnnotStyle::ink((0.09, 0.34, 0.96), 2.0), &note, &author)
                    }).map(|_| "Added ellipse")),
                    "ink" => {
                        let mut pts: Vec<(f64, f64)> = st
                            .ink_points
                            .drain(..)
                            .map(|(x, y)| (x as f64 * pw, y as f64 * ph))
                            .collect();
                        if pts.len() < 2 {
                            pts = vec![(sx as f64 * pw, sy as f64 * ph), (nx as f64 * pw, ny as f64 * ph)];
                        }
                        Some(st.apply_edit(|d| {
                            acroforge_doc::annotate::add_ink(d, idx, &[pts], &AnnotStyle::ink((0.88, 0.14, 0.18), 2.2), &note, &author)
                        }).map(|_| "Added freehand ink stroke"))
                    }
                    "field-combo" => {
                        let name = win.get_field_new_name().to_string();
                        let raw_opts = win.get_combo_options().to_string();
                        let opts: Vec<&str> = raw_opts.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
                        Some(st.apply_edit(|d| create_combo_box(d, idx, &name, [x0, y0, x0 + dx.max(120.0), y0 + dy.max(22.0)], &opts)).map(|_| "Added dropdown field"))
                    }
                    "field-sig" => {
                        let name = win.get_field_new_name().to_string();
                        Some(st.apply_edit(|d| create_signature_field(d, idx, &name, [x0, y0, x0 + dx.max(160.0), y0 + dy.max(46.0)])).map(|_| "Added signature field"))
                    }
                    "stamp" => {
                        let label = win.get_stamp_label().to_string();
                        Some(st.apply_edit(|d| add_stamp(d, idx, [x0, y0, x0 + 150.0, y0 + 38.0], &label, (0.09, 0.56, 0.24), &author)).map(|_| "Added stamp"))
                    }
                    "link" => {
                        let url = win.get_link_url().to_string();
                        Some(st.apply_edit(|d| acroforge_doc::annotate::add_link(d, idx, [x0, y0, x0 + dx.max(60.0), y0 + dy], &url)).map(|_| "Added hyperlink"))
                    }
                    "redact" => Some(st.apply_edit(|d| mark_redaction(d, idx, [x0, y0, x0 + dx, y0 + dy], "Marked for redaction", &author)).map(|_| "Marked area for redaction (click Apply)")),
                    "add-text" => {
                        let txt = win.get_add_text_content().to_string();
                        let sz = win.get_add_text_size().parse::<f64>().unwrap_or(14.0);
                        Some(st.apply_edit(|d| overlay_text(d, idx, x0, y0, &txt, sz, (0.08, 0.10, 0.16))).map(|_| "Inserted text"))
                    }
                    "field-text" => {
                        let name = win.get_field_new_name().to_string();
                        let val = win.get_field_new_default().to_string();
                        Some(st.apply_edit(|d| create_text_field(d, idx, &name, [x0, y0, x0 + dx.max(120.0), y0 + dy.max(22.0)], &val)).map(|_| "Added text form field"))
                    }
                    "field-check" => {
                        let name = win.get_field_new_name().to_string();
                        Some(st.apply_edit(|d| create_checkbox(d, idx, &name, [x0, y0, x0 + 18.0, y0 + 18.0], false)).map(|_| "Added checkbox field"))
                    }
                    "crop" => {
                        let r = [x0, (ph - y1).max(0.0), x0 + dx, (ph - y0).min(ph)];
                        Some(st.apply_edit(|d| crop_page(d, idx, r)).map(|_| "Cropped page"))
                    }
                    "measure" => {
                        let u = unit_from_idx(win.get_measure_unit_idx());
                        let sc = win.get_measure_scale().parse::<f64>().unwrap_or(1.0);
                        let d = measure_distance((sx as f64 * pw, sy as f64 * ph), (nx as f64 * pw, ny as f64 * ph), u, sc);
                        win.set_measure_readout(format!("Dist: {d:.2} {}", u.label()).into());
                        None
                    }
                    _ => None,
                };

                if let Some(outcome) = res {
                    match outcome {
                        Ok(msg) => {
                            toast(&win, msg, "ok");
                            sync_ui(&win, &st);
                        }
                        Err(e) => toast(&win, e, "err"),
                    }
                }
            }
        });
    }

    // Pro feature callbacks: Replace Text, Clipboard, Page Labels, XFDF Import, Attachment Delete, Compare HTML, Print Modal, OCR
    {
        let (w, c) = cb!(w, c);
        win.on_run_replace_text(move || {
            if let Some(win) = w.upgrade() {
                let old = win.get_replace_old().to_string();
                let new_t = win.get_replace_new().to_string();
                let mut st = c.borrow_mut();
                let mut hits = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, n) = replace_text_in_pdf(d, &old, &new_t, false)?;
                    hits = n;
                    Ok(b)
                });
                match res {
                    Ok(_) => { toast(&win, format!("Replaced {hits} occurrence(s)"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_copy_all_text(move || {
            if let Some(win) = w.upgrade() {
                let st = c.borrow();
                let Some(doc) = st.active_doc() else { return };
                match doc.session.all_text() {
                    Ok(text) => match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
                        Ok(_) => toast(&win, "Copied all PDF text to clipboard", "ok"),
                        Err(e) => toast(&win, format!("Clipboard error: {e}"), "err"),
                    },
                    Err(e) => toast(&win, format!("Extract failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_apply_page_labels(move || {
            if let Some(win) = w.upgrade() {
                let prefix = win.get_label_prefix().to_string();
                let style = match win.get_label_style_idx() {
                    1 => LabelStyle::UpperRoman,
                    2 => LabelStyle::LowerRoman,
                    3 => LabelStyle::UpperAlpha,
                    4 => LabelStyle::LowerAlpha,
                    _ => LabelStyle::Decimal,
                };
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| set_page_labels(d, &prefix, style, 1)) {
                    Ok(_) => { toast(&win, "Updated PDF page labels", "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_import_comments_xfdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("XFDF", &["xfdf", "xml"]).pick_file() else { return };
                let Ok(xfdf) = std::fs::read_to_string(&path) else {
                    toast(&win, "Could not read XFDF file", "err");
                    return;
                };
                let mut st = c.borrow_mut();
                let mut n = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, count) = import_comments_xfdf(d, &xfdf)?;
                    n = count;
                    Ok(b)
                });
                match res {
                    Ok(_) => { toast(&win, format!("Imported {n} comment(s)"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_delete_attachment(move |name| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| delete_attachment(d, name.as_str())) {
                    Ok(_) => { toast(&win, format!("Removed attachment {name}"), "ok"); sync_ui(&win, &st); }
                    Err(e) => toast(&win, e, "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_compare_html(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("HTML", &["html"]).set_file_name("compare-report.html").save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    if doc.compare_html.is_empty() {
                        toast(&win, "Run a comparison first", "warn");
                        return;
                    }
                    match std::fs::write(&path, &doc.compare_html) {
                        Ok(_) => toast(&win, "Saved HTML compare report", "ok"),
                        Err(e) => toast(&win, format!("Write failed: {e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_submit_print(move || {
            if let Some(win) = w.upgrade() {
                let range = win.get_print_range().to_string();
                let gray = win.get_print_grayscale();
                let marks = win.get_print_marks();
                let st = c.borrow();
                let Some(doc) = st.active_doc() else { return };
                match prepare_print_pdf(doc.session.document(), &range, gray, marks) {
                    Ok(bytes) => {
                        let tmp = std::env::temp_dir().join("acroforge-print-job.pdf");
                        if let Ok(()) = std::fs::write(&tmp, &bytes) {
                            #[cfg(target_os = "windows")]
                            let _ = std::process::Command::new("cmd")
                                .args(["/C", "start", "", &tmp.to_string_lossy()])
                                .spawn();
                            #[cfg(target_os = "macos")]
                            let _ = std::process::Command::new("open").arg(&tmp).spawn();
                            #[cfg(target_os = "linux")]
                            let _ = std::process::Command::new("xdg-open").arg(&tmp).spawn();
                            win.set_show_print_modal(false);
                            toast(&win, "Print-ready PDF opened in system print viewer", "ok");
                        }
                    }
                    Err(e) => toast(&win, format!("Print prep failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_ocr(move || {
            if let Some(win) = w.upgrade() {
                let Some(img) = FileDialog::new().add_filter("Scanned Image", &["png", "jpg", "jpeg", "tiff", "tif", "bmp"]).pick_file() else { return };
                let out_base = std::env::temp_dir().join("acroforge-ocr-output");
                match ocr_image_to_pdf(&img, &out_base, "eng") {
                    Ok(pdf_path) => open_path(&win, &mut c.borrow_mut(), PathBuf::from(pdf_path), None),
                    Err(e) => toast(&win, format!("{e}"), "warn"),
                }
            }
        });
    }

    {
        let w = win.as_weak();
        let c = ctrl.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
            if let Some(win) = w.upgrade() {
                apply_windows_titlebar_theme(win.global::<Theme>().get_dark_mode());
                let mut st = c.borrow_mut();
                if let Some((pw, ph)) = st
                    .active_doc()
                    .and_then(|d| d.session.page_size(d.current_page))
                {
                    let fit = compute_fit_zoom(&win, pw, ph, true, 1.0);
                    let changed = st
                        .active_doc()
                        .map(|d| (d.zoom - fit).abs() > 0.01)
                        .unwrap_or(false);
                    if changed {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.zoom = fit;
                        }
                        sync_ui(&win, &st);
                    }
                }
            }
        });
    }

    {
        let w = win.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
            if let Some(win) = w.upgrade() {
                apply_windows_titlebar_theme(win.global::<Theme>().get_dark_mode());
            }
        });
    }

    win.run().map_err(|e| anyhow::anyhow!("Slint runtime error: {e}"))
}
