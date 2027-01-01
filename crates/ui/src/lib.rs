//! AcroForge Native Slint UI Runtime & Controller
//!
//! Connects the Adobe Acrobat Pro-inspired Slint desktop shell (`main.slint`)
//! to the pure-Rust AcroForge engine crates (`cos`, `render`, `ops`, `doc`).
//! Zero WebView, zero Electron, zero telemetry.

slint::include_modules!();

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use acroforge_cos::{repair_pdf_with_options, Document, RepairOptions};
use acroforge_doc::{
    accessibility_check, add_attachment, add_stamp, apply_redactions, auto_tag_document,
    blank_pdf, bookmarks, clean_scanned_pdf, compare_documents, compare_report_html,
    convert_to_grayscale, convert_to_pdfa2b, create_checkbox, create_combo_box,
    create_from_images, create_from_text, create_signature_field, create_text_field,
    delete_attachment, document_csv, document_docx, document_markdown, document_pptx,
    document_rtf, document_xlsx, document_xml, export, export_comments_fdf, export_comments_xfdf,
    export_form_csv, export_form_xfdf, export_page_svg, export_tiff, extract_attachment, forms,
    hairline_fix, identify_and_create_forms, import_comments_fdf, import_comments_xfdf,
    import_form_xfdf, inspect_raw, list_attachments, list_fonts, list_images, list_layers,
    mark_redaction, measure_distance, metadata, ocr_image_to_pdf, optimize_pdf,
    output_preview_grayscale, preflight_check, prepare_print_pdf, protect, redact_pii,
    remove_protection, replace_text_in_pdf, reset_form, run_pipeline_bytes,
    run_pipeline_directory, sanitize_pdf, search_and_redact, set_page_labels,
    sign_document_ed25519, validate_pdfa2b, validate_pdfx1a, validate_pdfx4, verify_signatures,
    AnnotStyle, AuditFinding, Bookmark, ExportFormat, FormDetectOptions, LabelStyle, Mark,
    MeasureUnit, PageSize, PiiPreset, PipelineRecipe, PipelineStep, SanitizeOptions,
    ScanCleanOptions, Session, Severity, SignatureStatus,
};
use acroforge_ops::{
    add_background, add_bates_numbering, add_header_footer, add_printer_marks, add_watermark,
    booklet_pdf, crop_page, delete_pages, duplicate_page, extract_pages, insert_blank_page, merge,
    move_page, n_up_pdf, overlay_text, poster_split_pdf, reverse_pages, rotate_pages,
    split_every, BatesOptions, BookletOptions, HeaderFooterOptions, NUpOptions, PosterOptions,
    PrinterMarksOptions, SheetOrientation, WatermarkOptions,
};
use rfd::FileDialog;
use serde::{Deserialize, Serialize};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel,
    SharedPixelBuffer, VecModel,
};

const CONTINUOUS_WINDOW: usize = 20;
const THUMB_WINDOW: usize = 40;
const THUMB_CACHE_LIMIT: usize = 120;
static OCR_SEQ: AtomicU64 = AtomicU64::new(0);
static PRINT_SEQ: AtomicU64 = AtomicU64::new(0);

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
    hits_generation: u64,
    active_hit: usize,
    find_status: String,
    pending_form_edits: BTreeMap<String, String>,
    compare_diff: Option<tiny_skia::Pixmap>,
    compare_html: String,
    compare_summary: String,
    optimize_summary: String,
    repair_log_text: String,
    scan_clean_summary: String,
    form_detect_summary: String,
    pdfa_summary: String,
}

impl OpenDoc {
    fn is_dirty(&self) -> bool {
        self.session.is_dirty() || !self.pending_form_edits.is_empty()
    }

    fn clamp_current_page(&mut self) {
        let count = self.session.page_count();
        if count == 0 {
            self.current_page = 0;
        } else if self.current_page >= count {
            self.current_page = count - 1;
        }
    }

    fn invalidate_search_if_stale(&mut self) -> bool {
        let cur_gen = self.session.generation();
        if self.hits_generation != cur_gen {
            self.hits.clear();
            self.active_hit = 0;
            self.find_status.clear();
            self.hits_generation = cur_gen;
            return true;
        }
        false
    }

    fn refresh_after_history_change(&mut self) {
        self.clamp_current_page();
        self.pending_form_edits.clear();
        self.signatures = verify_signatures(self.session.document());
        self.invalidate_search_if_stale();
    }
}

#[derive(Default)]
struct UiCache {
    active_doc_id: Option<i32>,
    rendered_gen: Option<u64>,
    rendered_view: String,
    rendered_window: (usize, usize),
    rendered_zoom_bits: u32,
    rendered_gray: bool,
    inspector_doc_id: Option<i32>,
    inspector_gen: Option<u64>,
    thumb_doc_id: Option<i32>,
    thumb_gen: Option<u64>,
    thumb_window: (usize, usize),
    thumb_active_page: usize,
    thumb_total: usize,
    thumb_images: HashMap<usize, Image>,
    thumb_model: Option<Rc<VecModel<ThumbItem>>>,
    force_meta_refresh: bool,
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
    CmdDef { id: "tool.impose", title: "Print Imposition (N-Up / Booklet / Poster)...", category: "Print", shortcut: "" },
    CmdDef { id: "tool.pipeline", title: "Batch Action Pipeline / Macros...", category: "Tools", shortcut: "" },
    CmdDef { id: "tool.repair", title: "Repair PDF / Rebuild XRef", category: "Tools", shortcut: "" },
    CmdDef { id: "tool.scan_clean", title: "Scan Cleanup (Deskew / Despeckle)", category: "Tools", shortcut: "" },
    CmdDef { id: "tool.detect_forms", title: "Identify Forms (Auto-Detect Fields)", category: "Forms", shortcut: "" },
    CmdDef { id: "tool.pii_redact", title: "PII Auto-Redaction & Sanitize", category: "Protect", shortcut: "" },
    CmdDef { id: "tool.pdfa", title: "PDF/A-2b & PDF/X Archive", category: "Print", shortcut: "" },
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
    clipboard: Option<arboard::Clipboard>,
    ui_cache: RefCell<UiCache>,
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
            clipboard: None,
            ui_cache: RefCell::new(UiCache::default()),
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
        let gen = session.generation();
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
            hits_generation: gen,
            active_hit: 0,
            find_status: String::new(),
            pending_form_edits: BTreeMap::new(),
            compare_diff: None,
            compare_html: String::new(),
            compare_summary: String::new(),
            optimize_summary: String::new(),
            repair_log_text: String::new(),
            scan_clean_summary: String::new(),
            form_detect_summary: String::new(),
            pdfa_summary: String::new(),
        });
        self.active_idx = Some(self.docs.len() - 1);
    }

    fn apply_edit<F>(&mut self, f: F) -> Result<(), String>
    where
        F: FnOnce(&Document) -> acroforge_cos::Result<Vec<u8>>,
    {
        let doc = self.active_doc_mut().ok_or("No document is open.")?;
        let was_encrypted = doc.session.is_encrypted();
        let pw_opt = doc.password.clone();
        let new_bytes = f(doc.session.document()).map_err(|e| e.to_string())?;
        if was_encrypted {
            let pw = pw_opt.as_deref().unwrap_or(b"");
            let check = Document::from_bytes_with_password(new_bytes.clone(), pw)
                .map_err(|e| e.to_string())?;
            if check.security().is_none() {
                return Err(
                    "Edit blocked: this operation would remove encryption from a password-protected document. Remove protection explicitly first."
                        .into(),
                );
            }
            doc.session
                .install_encrypted(new_bytes, pw)
                .map_err(|e| e.to_string())?;
        } else {
            doc.session.install(new_bytes).map_err(|e| e.to_string())?;
        }
        doc.clamp_current_page();
        doc.signatures = verify_signatures(doc.session.document());
        doc.invalidate_search_if_stale();
        Ok(())
    }
}

fn window_bounds(total: usize, cur: usize, window: usize) -> (usize, usize) {
    if total <= window {
        return (0, total);
    }
    let half = window / 2;
    let start = cur.saturating_sub(half).min(total - window);
    (start, start + window)
}

fn placeholder_thumb_image() -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(2, 2);
    for px in buf.make_mut_slice() {
        *px = Rgba8Pixel {
            r: 245,
            g: 245,
            b: 247,
            a: 255,
        };
    }
    Image::from_rgba8(buf)
}

fn remove_flattened_bookmark(items: &mut Vec<Bookmark>, target: usize, cur: &mut usize) -> bool {
    for i in 0..items.len() {
        if *cur == target {
            items.remove(i);
            return true;
        }
        *cur += 1;
        if remove_flattened_bookmark(&mut items[i].children, target, cur) {
            return true;
        }
    }
    false
}

enum DirtyChoice {
    Save,
    Discard,
    Cancel,
}

fn prompt_unsaved_changes(title: &str) -> DirtyChoice {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let res = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title("Unsaved Changes")
        .set_description(format!(
            "Save changes to \"{title}\" before closing?\n\nYes: Save   No: Discard changes   Cancel: Keep open"
        ))
        .set_buttons(MessageButtons::YesNoCancel)
        .show();
    match res {
        MessageDialogResult::Yes => DirtyChoice::Save,
        MessageDialogResult::No => DirtyChoice::Discard,
        _ => DirtyChoice::Cancel,
    }
}

fn flush_pending_form_edits_for_id(ctrl: &mut Controller, doc_id: i32) -> Result<usize, String> {
    let (edits, was_encrypted, pw_opt) = {
        let Some(doc) = ctrl.docs.iter().find(|d| d.id == doc_id) else {
            return Ok(0);
        };
        if doc.pending_form_edits.is_empty() {
            return Ok(0);
        }
        (
            doc.pending_form_edits
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<Vec<_>>(),
            doc.session.is_encrypted(),
            doc.password.clone(),
        )
    };
    let pw = pw_opt.as_deref().unwrap_or(b"");
    let count = edits.len();
    let doc = ctrl.docs.iter_mut().find(|d| d.id == doc_id).unwrap();
    let mut cur_bytes: Option<Vec<u8>> = None;
    for (name, val) in &edits {
        let next = match cur_bytes {
            None => {
                forms::set_field(doc.session.document(), name, val).map_err(|e| e.to_string())?
            }
            Some(prev) => {
                let parsed =
                    Document::from_bytes_with_password(prev, pw).map_err(|e| e.to_string())?;
                forms::set_field(&parsed, name, val).map_err(|e| e.to_string())?
            }
        };
        cur_bytes = Some(next);
    }
    if let Some(new_bytes) = cur_bytes {
        if was_encrypted {
            let check = Document::from_bytes_with_password(new_bytes.clone(), pw)
                .map_err(|e| e.to_string())?;
            if check.security().is_none() {
                return Err(
                    "Edit blocked: saving form edits would remove encryption from a password-protected document."
                        .into(),
                );
            }
            doc.session
                .install_encrypted(new_bytes, pw)
                .map_err(|e| e.to_string())?;
        } else {
            doc.session.install(new_bytes).map_err(|e| e.to_string())?;
        }
        doc.pending_form_edits.clear();
        doc.clamp_current_page();
        doc.signatures = verify_signatures(doc.session.document());
        doc.invalidate_search_if_stale();
    }
    Ok(count)
}

fn resolve_dirty_doc_by_id(
    win: &MainWindow,
    ctrl: &Rc<RefCell<Controller>>,
    doc_id: i32,
) -> bool {
    let (title, is_dirty, has_path) = {
        let st = ctrl.borrow();
        let Some(doc) = st.docs.iter().find(|d| d.id == doc_id) else {
            return true;
        };
        (
            doc.session.title(),
            doc.is_dirty(),
            doc.session.path().is_some(),
        )
    };
    if !is_dirty {
        return true;
    }
    match prompt_unsaved_changes(&title) {
        DirtyChoice::Discard => true,
        DirtyChoice::Cancel => false,
        DirtyChoice::Save => {
            let save_as_path = if has_path {
                None
            } else {
                let Some(path) = FileDialog::new()
                    .add_filter("PDF", &["pdf"])
                    .set_file_name(&title)
                    .save_file()
                else {
                    return false;
                };
                Some(path)
            };
            let mut st = ctrl.borrow_mut();
            if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                toast(win, format!("Failed to save pending form edits: {e}"), "err");
                return false;
            }
            let Some(doc) = st.docs.iter_mut().find(|d| d.id == doc_id) else {
                return true;
            };
            let res = match save_as_path {
                Some(ref p) => doc.session.save_as(p),
                None => doc.session.save(),
            };
            match res {
                Ok(saved_path) => {
                    if save_as_path.is_some() {
                        st.prefs.push_recent(&saved_path);
                    }
                    toast(
                        win,
                        format!(
                            "Saved {}",
                            saved_path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        "ok",
                    );
                    true
                }
                Err(e) => {
                    toast(win, format!("Save failed: {e}"), "err");
                    false
                }
            }
        }
    }
}

fn close_tab_by_id(win: &MainWindow, ctrl: &Rc<RefCell<Controller>>, doc_id: i32) -> bool {
    if !resolve_dirty_doc_by_id(win, ctrl, doc_id) {
        return false;
    }
    let mut st = ctrl.borrow_mut();
    let Some(idx) = st.docs.iter().position(|d| d.id == doc_id) else {
        return false;
    };
    let was_active = st.active_idx == Some(idx);
    st.docs.remove(idx);
    st.active_idx = if st.docs.is_empty() {
        None
    } else if was_active {
        Some(idx.min(st.docs.len() - 1))
    } else {
        st.active_idx.map(|a| if a > idx { a - 1 } else { a })
    };
    if was_active {
        st.drag_start = None;
        st.ink_points.clear();
        win.set_drag_active(false);
    }
    sync_ui(win, &st);
    true
}

fn open_in_system_viewer(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let status = std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("Failed to invoke viewer launcher: {e}"))?;
        if !status.success() {
            return Err(format!("Viewer launcher exited with status {status}"));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg(path)
            .status()
            .map_err(|e| format!("Failed to invoke `open`: {e}"))?;
        if !status.success() {
            return Err(format!("`open` exited with status {status}"));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::process::Command::new("xdg-open")
            .arg(path)
            .status()
            .map_err(|e| format!("Failed to invoke `xdg-open`: {e}"))?;
        if !status.success() {
            return Err(format!("`xdg-open` exited with status {status}"));
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        Err("Opening external viewer is not supported on this platform.".into())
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

fn sync_tabs(win: &MainWindow, ctrl: &Controller) {
    let tabs: Vec<TabItem> = ctrl
        .docs
        .iter()
        .enumerate()
        .map(|(i, d)| TabItem {
            id: d.id,
            title: d.session.title().into(),
            dirty: d.is_dirty(),
            active: ctrl.active_idx == Some(i),
        })
        .collect();
    win.set_tabs(ModelRc::new(VecModel::from(tabs)));
}

fn sync_ui(win: &MainWindow, ctrl: &Controller) {
    sync_recents(win, &ctrl.prefs);
    sync_tabs(win, ctrl);

    let Some(doc) = ctrl.active_doc() else {
        *ctrl.ui_cache.borrow_mut() = UiCache::default();
        win.set_has_document(false);
        win.set_show_home(true);
        win.set_window_title("AcroForge — Tervixa Forge".into());
        win.set_file_modified(false);
        win.set_banner_kind("info".into());
        win.set_banner_text("".into());
        win.set_find_status("".into());
        win.set_a11y_title("".into());
        win.set_meta_title("".into());
        win.set_meta_author("".into());
        win.set_meta_subject("".into());
        win.set_meta_keywords("".into());
        win.set_meta_creator("".into());
        win.set_meta_producer("".into());
        win.set_visible_pages(ModelRc::new(VecModel::from(Vec::<PageRenderItem>::new())));
        win.set_thumbnails(ModelRc::new(VecModel::from(Vec::<ThumbItem>::new())));
        win.set_hit_boxes(ModelRc::new(VecModel::from(Vec::<SearchHitBox>::new())));
        win.set_repair_log_text("".into());
        win.set_scan_clean_summary("".into());
        win.set_form_detect_summary("".into());
        win.set_pdfa_summary("".into());
        return;
    };

    let s = &doc.session;
    let gen = s.generation();
    let total = s.page_count();
    let cur = doc.current_page.min(total.saturating_sub(1));
    let mut cache = ctrl.ui_cache.borrow_mut();
    let doc_changed = cache.active_doc_id != Some(doc.id);
    let refresh_meta = doc_changed || cache.force_meta_refresh;
    let inspector_dirty =
        cache.inspector_doc_id != Some(doc.id) || cache.inspector_gen != Some(gen);

    win.set_has_document(true);
    win.set_window_title(format!("{} — AcroForge · Tervixa Forge", s.title()).into());
    win.set_current_file(s.title().into());
    win.set_file_modified(doc.is_dirty());
    win.set_can_undo(s.can_undo());
    win.set_can_redo(s.can_redo());
    win.set_current_page(cur as i32);
    win.set_total_pages(total as i32);
    win.set_page_input_text((cur + 1).to_string().into());
    win.set_zoom_level(doc.zoom);
    win.set_zoom_text(format!("{}%", (doc.zoom * 100.0).round() as i32).into());
    win.set_view_mode(doc.view_mode.clone().into());
    win.set_output_preview_gray(doc.output_preview_gray);

    // Metadata & Info (preserve unsaved metadata & a11y drafts across routine zoom/page syncs)
    let info = metadata::info(s.document());
    win.set_pdf_version_text(format!("PDF {}", info.version).into());
    win.set_file_size_text(format_bytes(info.size).into());
    win.set_page_dims_text(
        info.first_page
            .map(|(w, h)| format!("{:.0} × {:.0} pt", w, h))
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    if refresh_meta {
        win.set_meta_title(info.metadata.title.clone().into());
        win.set_meta_author(info.metadata.author.clone().into());
        win.set_meta_subject(info.metadata.subject.clone().into());
        win.set_meta_keywords(info.metadata.keywords.clone().into());
        win.set_a11y_title(info.metadata.title.clone().into());
        cache.force_meta_refresh = false;
    }
    win.set_meta_creator(info.metadata.creator.clone().into());
    win.set_meta_producer(info.metadata.producer.clone().into());
    win.set_is_encrypted(info.encryption.is_some());
    win.set_security_summary(
        info.encryption
            .clone()
            .unwrap_or_else(|| "No password restrictions applied.".into())
            .into(),
    );

    // Banner status (always clear when neither encrypted nor signed)
    if let Some(enc) = info.encryption {
        win.set_banner_kind("warn".into());
        win.set_banner_text(format!("Encrypted document ({enc})").into());
    } else if !doc.signatures.is_empty() {
        let has_invalid = doc.signatures.iter().any(|sg| {
            matches!(
                sg.status,
                SignatureStatus::Invalid | SignatureStatus::Unsigned
            )
        });
        let has_partial = doc.signatures.iter().any(|sg| !sg.covers_full_file);
        let all_trusted = doc
            .signatures
            .iter()
            .all(|sg| sg.status == SignatureStatus::Trusted);
        let has_seal = doc
            .signatures
            .iter()
            .any(|sg| sg.status == SignatureStatus::UnkeyedIntegritySeal);
        let count = doc.signatures.len();
        let noun = if count == 1 { "signature" } else { "signatures" };
        if has_invalid {
            win.set_banner_kind("warn".into());
            win.set_banner_text(
                "Warning: one or more digital signatures failed verification.".into(),
            );
        } else if all_trusted && !has_partial {
            win.set_banner_kind("ok".into());
            win.set_banner_text(format!("{count} trusted digital {noun} verified intact.").into());
        } else if has_seal {
            win.set_banner_kind("warn".into());
            win.set_banner_text(
                format!("{count} unkeyed SHA-256 integrity seal(s) — NOT authenticated signatures.")
                    .into(),
            );
        } else if has_partial {
            win.set_banner_kind("warn".into());
            win.set_banner_text(
                format!("{count} digital {noun}: incremental changes follow the signed revision.")
                    .into(),
            );
        } else {
            win.set_banner_kind("warn".into());
            win.set_banner_text(
                format!("{count} self-asserted digital {noun} (integrity intact, signer untrusted).")
                    .into(),
            );
        }
    } else if !s.document().repair_log().is_empty() || !s.document().unreadable_objects().is_empty() {
        let count = s.document().repair_log().len();
        let bad = s.document().unreadable_objects().len();
        win.set_banner_kind("warn".into());
        win.set_banner_text(
            format!(
                "PDF loaded with {count} repair note(s){}. Open Repair Log to inspect.",
                if bad > 0 { format!(" ({bad} unreadable obj)") } else { String::new() }
            )
            .into(),
        );
    } else {
        win.set_banner_kind("info".into());
        win.set_banner_text("".into());
    }

    // Render visible page(s) using sliding-window virtualization in continuous mode and caching
    let zoom_bits = doc.zoom.to_bits();
    let vis_window: (usize, usize) = match doc.view_mode.as_str() {
        "continuous" => {
            if !doc_changed
                && cache.rendered_gen == Some(gen)
                && cache.rendered_view == "continuous"
                && cur >= cache.rendered_window.0
                && cur < cache.rendered_window.1
                && cache.rendered_window.1 <= total
            {
                cache.rendered_window
            } else {
                window_bounds(total, cur, CONTINUOUS_WINDOW)
            }
        }
        "two" => {
            let start = (cur / 2) * 2;
            (start, (start + 2).min(total))
        }
        _ => {
            if total > 0 {
                (cur, cur + 1)
            } else {
                (0, 0)
            }
        }
    };

    let need_render = doc_changed
        || cache.rendered_gen != Some(gen)
        || cache.rendered_view != doc.view_mode
        || cache.rendered_window != vis_window
        || cache.rendered_zoom_bits != zoom_bits
        || cache.rendered_gray != doc.output_preview_gray;

    if need_render {
        let scale = (doc.zoom as f64 * 1.35).clamp(0.4, 3.0);
        let mut visible = Vec::with_capacity(vis_window.1.saturating_sub(vis_window.0));
        for idx in vis_window.0..vis_window.1 {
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
        cache.rendered_gen = Some(gen);
        cache.rendered_view = doc.view_mode.clone();
        cache.rendered_window = vis_window;
        cache.rendered_zoom_bits = zoom_bits;
        cache.rendered_gray = doc.output_preview_gray;
    }

    // Keep ALL pages (0..total) in `thumbnails` for Organizer controls; lazily rasterize a sliding window.
    let same_thumb_doc = cache.thumb_doc_id == Some(doc.id)
        && cache.thumb_gen == Some(gen)
        && cache.thumb_total == total
        && cache.thumb_model.is_some();

    if total == 0 {
        cache.thumb_images.clear();
        cache.thumb_model = None;
        cache.thumb_doc_id = Some(doc.id);
        cache.thumb_gen = Some(gen);
        cache.thumb_total = 0;
        cache.thumb_window = (0, 0);
        cache.thumb_active_page = 0;
        win.set_thumbnails(ModelRc::new(VecModel::from(Vec::<ThumbItem>::new())));
    } else if same_thumb_doc {
        let model = cache.thumb_model.clone().unwrap();
        let old_active = cache.thumb_active_page;
        let need_slide = cur < cache.thumb_window.0 || cur >= cache.thumb_window.1;
        if need_slide {
            let new_win = window_bounds(total, cur, THUMB_WINDOW);
            for idx in new_win.0..new_win.1 {
                if !cache.thumb_images.contains_key(&idx) {
                    if let Ok(tpix) = s.render(idx, 0.24, 220) {
                        let img = pixmap_to_slint_image(&tpix);
                        cache.thumb_images.insert(idx, img.clone());
                        model.set_row_data(
                            idx,
                            ThumbItem {
                                page: idx as i32,
                                image: img,
                                label: format!("Page {}", idx + 1).into(),
                                active: idx == cur,
                            },
                        );
                    }
                }
            }
            if cache.thumb_images.len() > THUMB_CACHE_LIMIT {
                let mut keys: Vec<usize> = cache.thumb_images.keys().copied().collect();
                keys.sort_by_key(|&k| k.abs_diff(cur));
                for k in keys.into_iter().skip(THUMB_CACHE_LIMIT) {
                    cache.thumb_images.remove(&k);
                    model.set_row_data(
                        k,
                        ThumbItem {
                            page: k as i32,
                            image: placeholder_thumb_image(),
                            label: format!("Page {}", k + 1).into(),
                            active: k == cur,
                        },
                    );
                }
            }
            cache.thumb_window = new_win;
        }
        if old_active != cur {
            if let Some(mut row) = model.row_data(old_active) {
                row.active = false;
                model.set_row_data(old_active, row);
            }
            if let Some(mut row) = model.row_data(cur) {
                row.active = true;
                model.set_row_data(cur, row);
            }
            cache.thumb_active_page = cur;
        }
    } else {
        if cache.thumb_doc_id != Some(doc.id) || cache.thumb_gen != Some(gen) {
            cache.thumb_images.clear();
        }
        let thumb_win = window_bounds(total, cur, THUMB_WINDOW);
        let placeholder = placeholder_thumb_image();
        let mut thumbs = Vec::with_capacity(total);
        for idx in 0..total {
            let img = if idx >= thumb_win.0 && idx < thumb_win.1 {
                if let Some(existing) = cache.thumb_images.get(&idx) {
                    existing.clone()
                } else if let Ok(tpix) = s.render(idx, 0.24, 220) {
                    let rendered = pixmap_to_slint_image(&tpix);
                    cache.thumb_images.insert(idx, rendered.clone());
                    rendered
                } else {
                    placeholder.clone()
                }
            } else {
                cache
                    .thumb_images
                    .get(&idx)
                    .cloned()
                    .unwrap_or_else(|| placeholder.clone())
            };
            thumbs.push(ThumbItem {
                page: idx as i32,
                image: img,
                label: format!("Page {}", idx + 1).into(),
                active: idx == cur,
            });
        }
        let model = Rc::new(VecModel::from(thumbs));
        win.set_thumbnails(ModelRc::from(model.clone()));
        cache.thumb_model = Some(model);
        cache.thumb_doc_id = Some(doc.id);
        cache.thumb_gen = Some(gen);
        cache.thumb_total = total;
        cache.thumb_window = thumb_win;
        cache.thumb_active_page = cur;
    }

    cache.active_doc_id = Some(doc.id);

    // Rebuild inspector collections only when the active document or its generation changes
    if inspector_dirty {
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

        // Form fields (overlay pending unsaved text drafts)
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
                let checked = f.is_checked();
                let page = f.page().unwrap_or(0) as i32;
                let value = doc
                    .pending_form_edits
                    .get(&f.name)
                    .cloned()
                    .unwrap_or(f.value);
                FormFieldItem {
                    checked,
                    name: f.name.into(),
                    kind: kind.into(),
                    value: value.into(),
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

        cache.inspector_doc_id = Some(doc.id);
        cache.inspector_gen = Some(gen);
    }

    drop(cache);

    // Signatures (surface status, trust, and partial-range honestly)
    let sig_rows: Vec<SignatureRow> = doc
        .signatures
        .iter()
        .map(|sg| {
            let status_label = match sg.status {
                SignatureStatus::Trusted => {
                    if sg.covers_full_file {
                        "Trusted"
                    } else {
                        "Trusted (modified after signing)"
                    }
                }
                SignatureStatus::IntegrityOnlyUntrusted => {
                    if sg.covers_full_file {
                        "Self-asserted / untrusted"
                    } else {
                        "Untrusted (modified after signing)"
                    }
                }
                SignatureStatus::UnkeyedIntegritySeal => {
                    if sg.covers_full_file {
                        "Unkeyed SHA-256 seal (not authenticated)"
                    } else {
                        "Unkeyed SHA-256 seal (modified after signing)"
                    }
                }
                SignatureStatus::Unsigned => "Unsigned",
                SignatureStatus::Invalid => "Invalid",
            };
            let fp_suffix = sg
                .key_fingerprint
                .as_deref()
                .map(|fp| {
                    let short: String = fp.chars().take(12).collect();
                    format!(" · fp:{short}…")
                })
                .unwrap_or_default();
            let detail = if sg.message.is_empty() {
                format!("[{status_label}]{fp_suffix}")
            } else {
                format!("[{status_label}] {}{fp_suffix}", sg.message)
            };
            SignatureRow {
                field: sg.field_name.clone().into(),
                signer: sg.signer.clone().into(),
                reason: sg.reason.clone().into(),
                date: sg.date.clone().into(),
                valid: sg.status == SignatureStatus::Trusted && sg.covers_full_file,
                message: detail.into(),
            }
        })
        .collect();
    win.set_signatures(ModelRc::new(VecModel::from(sig_rows)));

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

    // Search highlight boxes (normalized 0..1; guarded against stale generation)
    let hits_fresh = doc.hits_generation == gen;
    win.set_find_status(if hits_fresh { doc.find_status.clone() } else { String::new() }.into());
    let hit_boxes: Vec<SearchHitBox> = if hits_fresh {
        doc.hits
            .iter()
            .enumerate()
            .filter(|&(_, &(pg, _))| pg < total)
            .map(|(i, &(pg, bb))| SearchHitBox {
                page: pg as i32,
                x: bb[0],
                y: bb[1],
                w: bb[2],
                h: bb[3],
                active: i == doc.active_hit,
            })
            .collect()
    } else {
        Vec::new()
    };
    win.set_hit_boxes(ModelRc::new(VecModel::from(hit_boxes)));

    // Compare diff, optimize summary & Phase 2 tool readouts
    win.set_compare_summary(doc.compare_summary.clone().into());
    win.set_optimize_summary(doc.optimize_summary.clone().into());
    let repair_text = if !doc.repair_log_text.is_empty() {
        doc.repair_log_text.clone()
    } else {
        let mut lines = s.document().repair_log().to_vec();
        let bad = s.document().unreadable_objects();
        if !bad.is_empty() {
            lines.push(format!("Unreadable objects: {:?}", bad));
        }
        lines.join("\n")
    };
    win.set_repair_log_text(repair_text.into());
    win.set_scan_clean_summary(doc.scan_clean_summary.clone().into());
    win.set_form_detect_summary(doc.form_detect_summary.clone().into());
    win.set_pdfa_summary(doc.pdfa_summary.clone().into());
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
    doc.hits_generation = doc.session.generation();
    let needle = query.trim();
    if needle.is_empty() {
        doc.find_status.clear();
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
        doc.find_status = format!("1 of {}", doc.hits.len());
    } else {
        doc.find_status = "No matches".into();
    }
    win.set_find_status(doc.find_status.clone().into());
    sync_ui(win, ctrl);
}

fn dispatch_command(win: &MainWindow, ctrl: &Rc<RefCell<Controller>>, cmd: &str) {
    match cmd {
        "file.open" => {
            if let Some(path) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                open_path(win, &mut ctrl.borrow_mut(), path, None);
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
                            let mut st = ctrl.borrow_mut();
                            st.install_new_doc(s, None);
                            win.set_show_home(false);
                            toast(win, format!("Created PDF from {} image(s)", paths.len()), "ok");
                            sync_ui(win, &st);
                        }
                    }
                    Err(e) => toast(win, format!("Image import failed: {e}"), "err"),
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
                                    let mut st = ctrl.borrow_mut();
                                    st.install_new_doc(s, None);
                                    win.set_show_home(false);
                                    toast(win, "Converted text to PDF", "ok");
                                    sync_ui(win, &st);
                                }
                            }
                            Err(e) => toast(win, format!("Conversion failed: {e}"), "err"),
                        }
                    }
                    Err(e) => toast(win, format!("Read error: {e}"), "err"),
                }
            }
        }
        "create.combine" => {
            if let Some(paths) = FileDialog::new().add_filter("PDF", &["pdf"]).pick_files() {
                if paths.len() < 2 {
                    toast(win, "Select at least two PDFs to combine.", "warn");
                    return;
                }
                let mut loaded = Vec::new();
                for p in &paths {
                    match std::fs::read(p).ok().and_then(|b| Document::from_bytes(b).ok()) {
                        Some(d) => loaded.push(d),
                        None => {
                            toast(win, format!("Could not read {}", p.display()), "err");
                            return;
                        }
                    }
                }
                let refs: Vec<&Document> = loaded.iter().collect();
                match merge(&refs) {
                    Ok(bytes) => {
                        if let Ok(s) = Session::from_bytes(bytes, None) {
                            let mut st = ctrl.borrow_mut();
                            st.install_new_doc(s, None);
                            win.set_show_home(false);
                            toast(win, format!("Combined {} PDFs", paths.len()), "ok");
                            sync_ui(win, &st);
                        }
                    }
                    Err(e) => toast(win, format!("Combine failed: {e}"), "err"),
                }
            }
        }
        "file.save" => {
            let doc_info = ctrl
                .borrow()
                .active_doc()
                .map(|d| (d.id, d.session.path().is_some()));
            let Some((doc_id, has_path)) = doc_info else { return };
            if !has_path {
                dispatch_command(win, ctrl, "file.save_as");
                return;
            }
            let mut st = ctrl.borrow_mut();
            if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                toast(win, format!("Failed to flush form edits: {e}"), "err");
                return;
            }
            if let Some(doc) = st.active_doc_mut() {
                match doc.session.save() {
                    Ok(p) => {
                        toast(win, format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()), "ok");
                        sync_ui(win, &st);
                    }
                    Err(e) => toast(win, format!("Save failed: {e}"), "err"),
                }
            }
        }
        "file.save_as" => {
            let doc_id = ctrl.borrow().active_doc().map(|d| d.id);
            let Some(doc_id) = doc_id else { return };
            if let Some(path) = FileDialog::new()
                .add_filter("PDF", &["pdf"])
                .set_file_name("document.pdf")
                .save_file()
            {
                let mut st = ctrl.borrow_mut();
                if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                    toast(win, format!("Failed to flush form edits: {e}"), "err");
                    return;
                }
                if let Some(doc) = st.active_doc_mut() {
                    match doc.session.save_as(&path) {
                        Ok(_) => {
                            let saved = path.clone();
                            st.prefs.push_recent(&saved);
                            toast(win, format!("Saved as {}", saved.display()), "ok");
                            sync_ui(win, &st);
                        }
                        Err(e) => toast(win, format!("Save As failed: {e}"), "err"),
                    }
                }
            }
        }
        "file.print" => {
            if ctrl.borrow().active_doc().is_none() {
                toast(win, "Open a PDF before printing.", "warn");
                return;
            }
            win.set_show_print_modal(true);
        }
        "file.close" => {
            let active_id = ctrl.borrow().active_doc().map(|d| d.id);
            if let Some(id) = active_id {
                close_tab_by_id(win, ctrl, id);
            }
        }
        "edit.undo" => {
            let mut st = ctrl.borrow_mut();
            let res = st.active_doc_mut().map(|doc| {
                let r = doc.session.undo();
                if matches!(r, Ok(true)) {
                    doc.refresh_after_history_change();
                }
                r
            });
            match res {
                Some(Ok(true)) => sync_ui(win, &st),
                Some(Ok(false)) | None => {}
                Some(Err(e)) => toast(win, format!("Undo failed: {e}"), "err"),
            }
        }
        "edit.redo" => {
            let mut st = ctrl.borrow_mut();
            let res = st.active_doc_mut().map(|doc| {
                let r = doc.session.redo();
                if matches!(r, Ok(true)) {
                    doc.refresh_after_history_change();
                }
                r
            });
            match res {
                Some(Ok(true)) => sync_ui(win, &st),
                Some(Ok(false)) | None => {}
                Some(Err(e)) => toast(win, format!("Redo failed: {e}"), "err"),
            }
        }
        "edit.find" => {
            win.set_show_find_bar(!win.get_show_find_bar());
        }
        "view.zoom_in" => {
            let mut st = ctrl.borrow_mut();
            if let Some(doc) = st.active_doc_mut() {
                doc.zoom = (doc.zoom * 1.18).clamp(0.25, 4.0);
                sync_ui(win, &st);
            }
        }
        "view.zoom_out" => {
            let mut st = ctrl.borrow_mut();
            if let Some(doc) = st.active_doc_mut() {
                doc.zoom = (doc.zoom / 1.18).clamp(0.25, 4.0);
                sync_ui(win, &st);
            }
        }
        "view.fit_page" => {
            let dims = ctrl
                .borrow()
                .active_doc()
                .and_then(|d| d.session.page_size(d.current_page))
                .unwrap_or((612.0, 792.0));
            let fit = compute_fit_zoom(win, dims.0, dims.1, true, 1.0);
            let mut st = ctrl.borrow_mut();
            if let Some(doc) = st.active_doc_mut() {
                doc.zoom = fit;
                sync_ui(win, &st);
            }
        }
        "view.fit_width" => {
            let dims = ctrl
                .borrow()
                .active_doc()
                .and_then(|d| d.session.page_size(d.current_page))
                .unwrap_or((612.0, 792.0));
            let fit = compute_fit_zoom(win, dims.0, dims.1, false, 3.0);
            let mut st = ctrl.borrow_mut();
            if let Some(doc) = st.active_doc_mut() {
                doc.zoom = fit;
                sync_ui(win, &st);
            }
        }
        "view.theme" => {
            let next = !win.global::<Theme>().get_dark_mode();
            win.invoke_sync_color_scheme(next);
            apply_windows_titlebar_theme(next);
            let mut st = ctrl.borrow_mut();
            st.prefs.dark_mode = next;
            st.prefs.save();
        }
        "org.reverse" => {
            let mut st = ctrl.borrow_mut();
            match st.apply_edit(|d| reverse_pages(d)) {
                Ok(_) => {
                    toast(win, "Reversed page order", "ok");
                    sync_ui(win, &st);
                }
                Err(e) => toast(win, e, "err"),
            }
        }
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
        "tool.impose" => win.set_show_impose_modal(true),
        "tool.pipeline" => win.set_show_pipeline_modal(true),
        "tool.repair" => {
            win.set_left_panel_open(true);
            win.set_active_tool_panel("optimize".into());
        }
        "tool.scan_clean" => {
            win.set_left_panel_open(true);
            win.set_active_tool_panel("a11y".into());
        }
        "tool.detect_forms" => {
            win.set_left_panel_open(true);
            win.set_active_tool_panel("forms".into());
        }
        "tool.pii_redact" => {
            win.set_left_panel_open(true);
            win.set_active_tool_panel("protect".into());
        }
        "tool.pdfa" => {
            win.set_left_panel_open(true);
            win.set_active_tool_panel("print".into());
        }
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
                dispatch_command(&win, &c, cmd.as_str());
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_palette_cmd(move |cmd| {
            if let Some(win) = w.upgrade() {
                dispatch_command(&win, &c, cmd.as_str());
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
                    if st.active_idx != Some(idx) {
                        st.drag_start = None;
                        st.ink_points.clear();
                        win.set_drag_active(false);
                    }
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
                close_tab_by_id(&win, &c, id);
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
                dispatch_command(&win, &c, "view.theme");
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
                    if doc.invalidate_search_if_stale() {
                        win.set_find_status("".into());
                        sync_ui(&win, &st);
                        return;
                    }
                    let total = doc.session.page_count();
                    if !doc.hits.is_empty() && total > 0 {
                        doc.active_hit = (doc.active_hit + 1) % doc.hits.len();
                        doc.current_page = doc.hits[doc.active_hit].0.min(total - 1);
                        doc.find_status = format!("{} of {}", doc.active_hit + 1, doc.hits.len());
                        win.set_find_status(doc.find_status.clone().into());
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
                    if doc.invalidate_search_if_stale() {
                        win.set_find_status("".into());
                        sync_ui(&win, &st);
                        return;
                    }
                    let total = doc.session.page_count();
                    if !doc.hits.is_empty() && total > 0 {
                        doc.active_hit = if doc.active_hit == 0 {
                            doc.hits.len() - 1
                        } else {
                            doc.active_hit - 1
                        };
                        doc.current_page = doc.hits[doc.active_hit].0.min(total - 1);
                        doc.find_status = format!("{} of {}", doc.active_hit + 1, doc.hits.len());
                        win.set_find_status(doc.find_status.clone().into());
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
                            let mut written = 0usize;
                            let mut failures = Vec::new();
                            for (i, bytes) in parts.iter().enumerate() {
                                let out_path = dir.join(format!("split-{:03}.pdf", i + 1));
                                match std::fs::write(&out_path, bytes) {
                                    Ok(()) => written += 1,
                                    Err(e) => failures.push(format!(
                                        "{} ({e})",
                                        out_path.file_name().unwrap_or_default().to_string_lossy()
                                    )),
                                }
                            }
                            if failures.is_empty() {
                                toast(&win, format!("Split into {written} PDF file(s)"), "ok");
                            } else {
                                toast(
                                    &win,
                                    format!(
                                        "Split wrote {written}/{} PDF(s); failed: {}",
                                        parts.len(),
                                        failures.join(", ")
                                    ),
                                    "err",
                                );
                            }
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
                    "xlsx" => document_xlsx(s, &title, &path).map(|_| ()).map_err(|e| e.to_string()),
                    "pptx" => document_pptx(s, &title, &path).map(|_| ()).map_err(|e| e.to_string()),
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
                if idx < 0 {
                    return;
                }
                let target = idx as usize;
                let mut st = c.borrow_mut();
                let res = st.apply_edit(|d| {
                    let refs: Vec<_> = acroforge_ops::collect_pages(d)?
                        .into_iter()
                        .filter_map(|p| p.r)
                        .collect();
                    let mut items = bookmarks::read(d, &refs);
                    let mut cur = 0usize;
                    if !remove_flattened_bookmark(&mut items, target, &mut cur) {
                        return Err(acroforge_cos::Error::Unsupported(
                            "Selected bookmark no longer exists.".into(),
                        ));
                    }
                    bookmarks::write(d, &items, &refs)
                });
                match res {
                    Ok(_) => sync_ui(&win, &st),
                    Err(e) => toast(&win, e, "err"),
                }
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
        win.on_form_field_draft_changed(move |name, val| {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let mut mark_dirty = false;
                if let Some(doc) = st.active_doc_mut() {
                    let was_dirty = doc.is_dirty();
                    doc.pending_form_edits
                        .insert(name.to_string(), val.to_string());
                    mark_dirty = !was_dirty && doc.is_dirty();
                }
                if mark_dirty {
                    win.set_file_modified(true);
                    sync_tabs(&win, &st);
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
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.pending_form_edits.remove(name.as_str());
                        }
                        toast(&win, format!("Updated field '{name}'"), "ok");
                        sync_ui(&win, &st);
                    }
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
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.pending_form_edits.remove(name.as_str());
                        }
                        sync_ui(&win, &st);
                    }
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
                if let Some(doc_id) = st.active_doc().map(|d| d.id) {
                    if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                        toast(&win, format!("Failed to flush form edits: {e}"), "err");
                        return;
                    }
                }
                match st.apply_edit(|d| forms::flatten(d)) {
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.pending_form_edits.clear();
                        }
                        toast(&win, "Form flattened permanently", "ok");
                        sync_ui(&win, &st);
                    }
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
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.pending_form_edits.clear();
                        }
                        toast(&win, "Form fields reset", "ok");
                        sync_ui(&win, &st);
                    }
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
                let mut st = c.borrow_mut();
                if let Some(doc_id) = st.active_doc().map(|d| d.id) {
                    if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                        toast(&win, format!("Failed to flush form edits: {e}"), "err");
                        return;
                    }
                }
                if let Some(doc) = st.active_doc() {
                    match export_form_csv(doc.session.document()).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
                        Ok(_) => {
                            toast(&win, "Form data exported as CSV", "ok");
                            sync_ui(&win, &st);
                        }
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
                let mut st = c.borrow_mut();
                if let Some(doc_id) = st.active_doc().map(|d| d.id) {
                    if let Err(e) = flush_pending_form_edits_for_id(&mut st, doc_id) {
                        toast(&win, format!("Failed to flush form edits: {e}"), "err");
                        return;
                    }
                }
                if let Some(doc) = st.active_doc() {
                    match export_form_xfdf(doc.session.document()).and_then(|s| std::fs::write(&path, s).map_err(Into::into)) {
                        Ok(_) => {
                            toast(&win, "Form data exported as XFDF", "ok");
                            sync_ui(&win, &st);
                        }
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
                    Ok(_) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.pending_form_edits.clear();
                        }
                        toast(&win, format!("Imported {count} field value(s)"), "ok");
                        sync_ui(&win, &st);
                    }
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
                let title = win.get_meta_title().to_string();
                let author = win.get_meta_author().to_string();
                let subject = win.get_meta_subject().to_string();
                let keywords = win.get_meta_keywords().to_string();
                let mut st = c.borrow_mut();
                match st.apply_edit(|d| {
                    let mut meta = metadata::read(d);
                    meta.title = title;
                    meta.author = author;
                    meta.subject = subject;
                    meta.keywords = keywords;
                    meta.mod_date = acroforge_doc::metadata::now_pdf_date();
                    metadata::write(d, &meta)
                }) {
                    Ok(_) => {
                        st.ui_cache.borrow_mut().force_meta_refresh = true;
                        toast(&win, "Document metadata saved", "ok");
                        sync_ui(&win, &st);
                    }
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
                            let r = if reopen_pw.is_empty() {
                                doc.password = None;
                                doc.session.install(bytes).map_err(|e| e.to_string())
                            } else {
                                doc.password = Some(reopen_pw.as_bytes().to_vec());
                                doc.session.install_encrypted(bytes, reopen_pw.as_bytes()).map_err(|e| e.to_string())
                            };
                            if r.is_ok() {
                                doc.clamp_current_page();
                                doc.signatures = verify_signatures(doc.session.document());
                                doc.invalidate_search_if_stale();
                            }
                            r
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
                        Ok(bytes) => match doc.session.install(bytes) {
                            Ok(()) => {
                                doc.password = None;
                                doc.clamp_current_page();
                                doc.signatures = verify_signatures(doc.session.document());
                                doc.invalidate_search_if_stale();
                                toast(&win, "Protection removed", "ok");
                                sync_ui(&win, &st);
                            }
                            Err(e) => toast(&win, format!("Remove protection failed: {e}"), "err"),
                        },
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
                    Ok(_) => {
                        if scrub {
                            st.ui_cache.borrow_mut().force_meta_refresh = true;
                        }
                        toast(&win, format!("Permanently redacted {count} area(s)"), "ok");
                        sync_ui(&win, &st);
                    }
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
                    Ok(_) => {
                        if scrub {
                            st.ui_cache.borrow_mut().force_meta_refresh = true;
                        }
                        toast(&win, format!("Redacted {count} match(es) permanently"), "ok");
                        sync_ui(&win, &st);
                    }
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
                    let trusted = doc
                        .signatures
                        .iter()
                        .filter(|s| s.status == SignatureStatus::Trusted && s.covers_full_file)
                        .count();
                    let untrusted = doc
                        .signatures
                        .iter()
                        .filter(|s| s.status == SignatureStatus::IntegrityOnlyUntrusted)
                        .count();
                    let seals = doc
                        .signatures
                        .iter()
                        .filter(|s| s.status == SignatureStatus::UnkeyedIntegritySeal)
                        .count();
                    let invalid = doc
                        .signatures
                        .iter()
                        .filter(|s| {
                            matches!(s.status, SignatureStatus::Invalid | SignatureStatus::Unsigned)
                        })
                        .count();
                    let partial = doc
                        .signatures
                        .iter()
                        .filter(|s| !s.covers_full_file)
                        .count();
                    let mut msg = format!(
                        "Signatures: {trusted} trusted, {untrusted} untrusted, {seals} SHA-256 seal(s), {invalid} invalid"
                    );
                    if partial > 0 {
                        msg.push_str(&format!(", {partial} partial-range"));
                    }
                    let kind = if invalid > 0 {
                        "err"
                    } else if untrusted == 0 && seals == 0 && partial == 0 && trusted > 0 {
                        "ok"
                    } else {
                        "warn"
                    };
                    win.set_right_panel_open(true);
                    win.set_right_tab(5);
                    toast(&win, msg, kind);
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
                        st.ui_cache.borrow_mut().force_meta_refresh = true;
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
                        let d0 = (sx as f64 * pw, sy as f64 * ph);
                        let d1 = (nx as f64 * pw, ny as f64 * ph);
                        Some(st.apply_edit(|d| {
                            let nodes = acroforge_ops::collect_pages(d)?;
                            let node = nodes.get(idx).ok_or_else(|| {
                                acroforge_cos::Error::Unsupported(format!(
                                    "page {idx} is out of range"
                                ))
                            })?;
                            let (ux0, uy0) = acroforge_ops::display_to_user(node, d0.0, d0.1);
                            let (ux1, uy1) = acroforge_ops::display_to_user(node, d1.0, d1.1);
                            let cb = node.crop_box();
                            let x_lo = ux0.min(ux1).clamp(cb[0], cb[2]);
                            let x_hi = ux0.max(ux1).clamp(cb[0], cb[2]);
                            let y_lo = uy0.min(uy1).clamp(cb[1], cb[3]);
                            let y_hi = uy0.max(uy1).clamp(cb[1], cb[3]);
                            if (x_hi - x_lo) < 1.0 || (y_hi - y_lo) < 1.0 {
                                return Err(acroforge_cos::Error::Unsupported(
                                    "Crop area is too small.".into(),
                                ));
                            }
                            crop_page(d, idx, [x_lo, y_lo, x_hi, y_hi])
                        }).map(|_| "Cropped page"))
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
                let mut st = c.borrow_mut();
                let text = match st.active_doc() {
                    Some(doc) => match doc.session.all_text() {
                        Ok(t) => t,
                        Err(e) => {
                            toast(&win, format!("Extract failed: {e}"), "err");
                            return;
                        }
                    },
                    None => return,
                };
                if st.clipboard.is_none() {
                    match arboard::Clipboard::new() {
                        Ok(cb) => st.clipboard = Some(cb),
                        Err(e) => {
                            toast(&win, format!("Clipboard error: {e}"), "err");
                            return;
                        }
                    }
                }
                match st.clipboard.as_mut().unwrap().set_text(text) {
                    Ok(_) => toast(&win, "Copied all PDF text to clipboard", "ok"),
                    Err(e) => {
                        st.clipboard = None;
                        toast(&win, format!("Clipboard error: {e}"), "err");
                    }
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
                let prepared = {
                    let st = c.borrow();
                    let Some(doc) = st.active_doc() else { return };
                    prepare_print_pdf(doc.session.document(), &range, gray, marks)
                };
                match prepared {
                    Ok(bytes) => {
                        let seq = PRINT_SEQ.fetch_add(1, Ordering::Relaxed);
                        let stamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        let pid = std::process::id();
                        let tmp = std::env::temp_dir()
                            .join(format!("acroforge-print-job-{pid}-{stamp}-{seq}.pdf"));
                        if let Err(e) = std::fs::write(&tmp, &bytes) {
                            toast(&win, format!("Could not write print PDF: {e}"), "err");
                            return;
                        }
                        if let Err(e) = open_in_system_viewer(&tmp) {
                            toast(&win, format!("Could not open print viewer: {e}"), "err");
                            return;
                        }
                        win.set_show_print_modal(false);
                        toast(&win, "Print-ready PDF opened in system print viewer", "ok");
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
                let seq = OCR_SEQ.fetch_add(1, Ordering::Relaxed);
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let pid = std::process::id();
                let out_base = std::env::temp_dir()
                    .join(format!("acroforge-ocr-output-{pid}-{stamp}-{seq}"));
                match ocr_image_to_pdf(&img, &out_base, "eng") {
                    Ok(pdf_path) => open_path(&win, &mut c.borrow_mut(), PathBuf::from(pdf_path), None),
                    Err(e) => toast(&win, format!("{e}"), "warn"),
                }
            }
        });
    }

    // Phase 2 Tools: Repair, Imposition, PII Redact, Sanitize, Scan Clean, Identify Forms, Pipelines, FDF, PDF/A-2b/PDF-X
    {
        let (w, c) = cb!(w, c);
        win.on_run_repair(move || {
            if let Some(win) = w.upgrade() {
                let force = win.get_repair_force();
                let mut st = c.borrow_mut();
                let Some(doc) = st.active_doc_mut() else { return };
                let was_encrypted = doc.session.is_encrypted();
                let pw_opt = doc.password.clone();
                let opts = RepairOptions {
                    force,
                    password: pw_opt.clone(),
                };
                match repair_pdf_with_options(doc.session.bytes(), &opts) {
                    Ok((repaired, rep)) => {
                        let pw = pw_opt.as_deref().unwrap_or(b"");
                        let install_res = if was_encrypted {
                            Document::from_bytes_with_password(repaired.clone(), pw)
                                .map_err(|e| e.to_string())
                                .and_then(|check| {
                                    if check.security().is_none() {
                                        Err("Repair blocked: output dropped encryption on a password-protected document.".into())
                                    } else {
                                        doc.session
                                            .install_encrypted(repaired, pw)
                                            .map_err(|e| e.to_string())
                                    }
                                })
                        } else {
                            doc.session.install(repaired).map_err(|e| e.to_string())
                        };
                        match install_res {
                            Ok(()) => {
                                let mut lines = vec![format!(
                                    "Recovered {} obj(s) · Gen fixes: {} · XRef rebuilt: {}",
                                    rep.recovered_objects,
                                    rep.generation_fixes,
                                    if rep.rebuilt_xref { "yes" } else { "no" }
                                )];
                                if !rep.unreadable_objects.is_empty() {
                                    lines.push(format!(
                                        "Unreadable objects: {:?}",
                                        rep.unreadable_objects
                                    ));
                                }
                                if rep.forced_signed_rewrite {
                                    lines.push("Warning: forced rewrite invalidated existing signatures.".into());
                                }
                                lines.extend(rep.repair_log);
                                doc.repair_log_text = lines.join("\n");
                                doc.clamp_current_page();
                                doc.signatures = verify_signatures(doc.session.document());
                                doc.invalidate_search_if_stale();
                                toast(&win, format!("PDF repaired ({} obj recovered)", rep.recovered_objects), "ok");
                                sync_ui(&win, &st);
                            }
                            Err(e) => toast(&win, e, "err"),
                        }
                    }
                    Err(e) => toast(&win, format!("Repair refused/failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_impose(move || {
            if let Some(win) = w.upgrade() {
                let mode = win.get_impose_mode_idx();
                let nup = match win.get_impose_nup_idx() {
                    0 => 2,
                    2 => 9,
                    3 => 16,
                    _ => 4,
                };
                let margin = win.get_impose_margin().parse::<f64>().unwrap_or(18.0).max(0.0);
                let gutter = win.get_impose_gutter().parse::<f64>().unwrap_or(12.0).max(0.0);
                let border = win.get_impose_border();
                let landscape = win.get_impose_landscape();
                let rows = win.get_impose_tile_rows().parse::<usize>().unwrap_or(2).clamp(1, 12);
                let cols = win.get_impose_tile_cols().parse::<usize>().unwrap_or(2).clamp(1, 12);
                let overlap = win.get_impose_overlap().parse::<f64>().unwrap_or(18.0).max(0.0);
                let cut_marks = win.get_impose_cut_marks();

                let mut st = c.borrow_mut();
                let (label, res) = match mode {
                    1 => {
                        let opts = BookletOptions {
                            margin_pts: margin,
                            gutter_pts: gutter,
                            draw_border: border,
                            ..Default::default()
                        };
                        ("Booklet imposition applied", st.apply_edit(|d| booklet_pdf(d, &opts)))
                    }
                    2 => {
                        let opts = PosterOptions {
                            cols,
                            rows,
                            overlap_pts: overlap,
                            margin_pts: margin,
                            cut_marks,
                            tile_labels: true,
                        };
                        ("Poster tile split applied", st.apply_edit(|d| poster_split_pdf(d, &opts)))
                    }
                    _ => {
                        let opts = NUpOptions {
                            per_sheet: nup,
                            margin_pts: margin,
                            gutter_pts: gutter,
                            draw_border: border,
                            orientation: if landscape {
                                SheetOrientation::Landscape
                            } else {
                                SheetOrientation::Auto
                            },
                            ..Default::default()
                        };
                        ("N-Up imposition applied", st.apply_edit(|d| n_up_pdf(d, &opts)))
                    }
                };
                match res {
                    Ok(()) => {
                        win.set_show_impose_modal(false);
                        toast(&win, label, "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("Imposition failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_pii_redact(move || {
            if let Some(win) = w.upgrade() {
                let mut presets = Vec::new();
                if win.get_pii_credit_card() { presets.push(PiiPreset::CreditCard); }
                if win.get_pii_iban() { presets.push(PiiPreset::Iban); }
                if win.get_pii_ssn() { presets.push(PiiPreset::Ssn); }
                if win.get_pii_email() { presets.push(PiiPreset::Email); }
                if win.get_pii_phone() { presets.push(PiiPreset::Phone); }
                if win.get_pii_ipv4() { presets.push(PiiPreset::Ipv4); }
                let custom_raw = win.get_pii_custom_pattern().to_string();
                let custom = (!custom_raw.trim().is_empty()).then_some(custom_raw.trim().to_string());
                if presets.is_empty() && custom.is_none() {
                    toast(&win, "Select at least one PII preset or enter a pattern.", "warn");
                    return;
                }
                let scrub = win.get_redact_scrub_meta();
                let author = win.get_author_name().to_string();
                let mut st = c.borrow_mut();
                let mut count = 0usize;
                let mut summary = String::new();
                let res = st.apply_edit(|d| {
                    let (bytes, rep) = redact_pii(d, &presets, custom.as_deref(), scrub, &author)?;
                    count = rep.redacted_count;
                    if !rep.by_preset.is_empty() {
                        summary = rep
                            .by_preset
                            .iter()
                            .map(|(k, v)| format!("{k}:{v}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                    }
                    Ok(bytes)
                });
                match res {
                    Ok(()) => {
                        if scrub {
                            st.ui_cache.borrow_mut().force_meta_refresh = true;
                        }
                        let msg = if summary.is_empty() {
                            format!("Redacted {count} PII match(es)")
                        } else {
                            format!("Redacted {count} PII match(es) ({summary})")
                        };
                        toast(&win, msg, if count > 0 { "ok" } else { "warn" });
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("PII redaction failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_sanitize(move || {
            if let Some(win) = w.upgrade() {
                let opts = SanitizeOptions {
                    remove_javascript: win.get_san_js(),
                    remove_actions: win.get_san_actions(),
                    remove_links: win.get_san_links(),
                    remove_embedded_files: win.get_san_attachments(),
                    remove_metadata: win.get_san_metadata(),
                    remove_annotations: win.get_san_annots(),
                    remove_hidden_layers: win.get_san_hidden_layers(),
                    remove_thumbnails: true,
                };
                let mut st = c.borrow_mut();
                let mut msg = String::new();
                let res = st.apply_edit(|d| {
                    let (bytes, rep) = sanitize_pdf(d, &opts)?;
                    msg = format!(
                        "Sanitized: JS -{}, actions -{}, links -{}, files -{}, annots -{}, layers -{}",
                        rep.js_removed,
                        rep.actions_removed,
                        rep.links_removed,
                        rep.attachments_removed,
                        rep.annotations_removed,
                        rep.hidden_layers_removed
                    );
                    Ok(bytes)
                });
                match res {
                    Ok(()) => {
                        if opts.remove_metadata {
                            st.ui_cache.borrow_mut().force_meta_refresh = true;
                        }
                        toast(&win, msg, "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("Sanitize failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_scan_clean(move || {
            if let Some(win) = w.upgrade() {
                let opts = ScanCleanOptions {
                    deskew: win.get_scan_deskew(),
                    despeckle: win.get_scan_despeckle(),
                    background_whiten: win.get_scan_bg_whiten(),
                    shadow_remove: win.get_scan_shadow_remove(),
                    ..Default::default()
                };
                let mut st = c.borrow_mut();
                let mut summary = String::new();
                let res = st.apply_edit(|d| {
                    let (bytes, rep) = clean_scanned_pdf(d, &opts)?;
                    summary = format!(
                        "Pages: {} · Images cleaned: {}\nMax skew: {:.2}° · Speckles removed: {}",
                        rep.pages_processed,
                        rep.images_cleaned,
                        rep.max_skew_deg_corrected,
                        rep.total_speckles_removed
                    );
                    Ok(bytes)
                });
                match res {
                    Ok(()) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.scan_clean_summary = summary;
                        }
                        toast(&win, "Scan cleanup complete", "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("Scan cleanup failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_detect_forms(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                let mut summary = String::new();
                let mut added = 0usize;
                let res = st.apply_edit(|d| {
                    let (bytes, rep) = identify_and_create_forms(d, &FormDetectOptions::default())?;
                    added = rep.text_fields_added + rep.checkboxes_added;
                    summary = format!(
                        "Scanned {} page(s)\nAdded {} text, {} checkbox ({} overlap skipped)",
                        rep.pages_scanned,
                        rep.text_fields_added,
                        rep.checkboxes_added,
                        rep.skipped_overlaps
                    );
                    Ok(bytes)
                });
                match res {
                    Ok(()) => {
                        if let Some(doc) = st.active_doc_mut() {
                            doc.form_detect_summary = summary;
                        }
                        if added > 0 {
                            win.set_right_panel_open(true);
                            win.set_right_tab(3);
                        }
                        toast(
                            &win,
                            format!("Identified and added {added} form field(s)"),
                            if added > 0 { "ok" } else { "warn" },
                        );
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("Form detection failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_pipeline_current(move || {
            if let Some(win) = w.upgrade() {
                let recipe = build_pipeline_recipe_from_ui(&win);
                if recipe.steps.is_empty() {
                    toast(&win, "Select at least one pipeline step.", "warn");
                    return;
                }
                let mut st = c.borrow_mut();
                let (bytes, title, was_encrypted, pw_opt) = {
                    let Some(doc) = st.active_doc() else {
                        toast(&win, "Open a PDF first.", "warn");
                        return;
                    };
                    (
                        doc.session.bytes().to_vec(),
                        doc.session.title(),
                        doc.session.is_encrypted(),
                        doc.password.clone(),
                    )
                };
                match run_pipeline_bytes(&bytes, &title, &recipe) {
                    Ok((out_bytes, rep)) => {
                        let summary = format_pipeline_file_report(&rep);
                        win.set_pipe_summary(summary.into());
                        if !rep.succeeded {
                            toast(&win, rep.error.unwrap_or_else(|| "Pipeline failed".into()), "err");
                            return;
                        }
                        if !recipe.dry_run {
                            let protect_pw = recipe.steps.iter().rev().find_map(|s| match s {
                                PipelineStep::Protect { user_password, .. } => {
                                    Some(user_password.clone())
                                }
                                _ => None,
                            });
                            let pw_after = protect_pw
                                .as_deref()
                                .filter(|p| !p.is_empty())
                                .map(str::as_bytes)
                                .or(pw_opt.as_deref())
                                .unwrap_or(b"");
                            let has_protect = protect_pw.is_some();
                            let install_res = Document::from_bytes_with_password(out_bytes.clone(), pw_after)
                                .map_err(|e| e.to_string())
                                .and_then(|check| {
                                    if was_encrypted && !has_protect && check.security().is_none() {
                                        return Err("Pipeline blocked: output removed encryption from a protected PDF.".into());
                                    }
                                    let doc = st.active_doc_mut().unwrap();
                                    if check.security().is_some() {
                                        if let Some(ref npw) = protect_pw {
                                            doc.password = (!npw.is_empty()).then(|| npw.as_bytes().to_vec());
                                        }
                                        doc.session.install_encrypted(out_bytes, pw_after).map_err(|e| e.to_string())
                                    } else {
                                        doc.session.install(out_bytes).map_err(|e| e.to_string())
                                    }
                                });
                            match install_res {
                                Ok(()) => {
                                    if let Some(doc) = st.active_doc_mut() {
                                        doc.clamp_current_page();
                                        doc.signatures = verify_signatures(doc.session.document());
                                        doc.invalidate_search_if_stale();
                                    }
                                    st.ui_cache.borrow_mut().force_meta_refresh = true;
                                    toast(&win, format!("Pipeline '{}' complete", recipe.name), "ok");
                                    sync_ui(&win, &st);
                                }
                                Err(e) => toast(&win, e, "err"),
                            }
                        } else {
                            toast(&win, format!("Dry-run '{}' complete (no bytes modified)", recipe.name), "ok");
                        }
                    }
                    Err(e) => toast(&win, format!("Pipeline failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_run_pipeline_folder(move || {
            if let Some(win) = w.upgrade() {
                let recipe = build_pipeline_recipe_from_ui(&win);
                if recipe.steps.is_empty() {
                    toast(&win, "Select at least one pipeline step.", "warn");
                    return;
                }
                let Some(in_dir) = FileDialog::new().set_title("Select Input PDF Folder").pick_folder() else { return };
                let Some(out_dir) = FileDialog::new().set_title("Select Output Folder").pick_folder() else { return };
                match run_pipeline_directory(&in_dir, &out_dir, &recipe) {
                    Ok(rep) => {
                        let mut lines = vec![format!(
                            "{}{} · {}/{} succeeded ({} failed)",
                            if rep.dry_run { "[DRY-RUN] " } else { "" },
                            rep.recipe_name,
                            rep.files_succeeded,
                            rep.files_total,
                            rep.files_failed
                        )];
                        for f in &rep.files {
                            if let Some(ref e) = f.error {
                                lines.push(format!("✗ {}: {e}", f.input));
                            } else {
                                lines.push(format!(
                                    "✓ {}: {} → {}",
                                    f.input,
                                    format_bytes(f.before_bytes),
                                    format_bytes(f.after_bytes)
                                ));
                            }
                        }
                        win.set_pipe_summary(lines.join("\n").into());
                        toast(
                            &win,
                            format!("Batch pipeline: {}/{} succeeded", rep.files_succeeded, rep.files_total),
                            if rep.files_failed == 0 { "ok" } else { "warn" },
                        );
                    }
                    Err(e) => toast(&win, format!("Folder pipeline failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_pipeline_json(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("JSON Recipe", &["json"]).pick_file() else { return };
                let Ok(json) = std::fs::read_to_string(&path) else {
                    toast(&win, "Could not read pipeline JSON file.", "err");
                    return;
                };
                let recipe = match PipelineRecipe::from_json(&json) {
                    Ok(r) => r,
                    Err(e) => {
                        toast(&win, format!("{e}"), "err");
                        return;
                    }
                };
                let mut st = c.borrow_mut();
                let (bytes, title, was_encrypted, pw_opt) = {
                    let Some(doc) = st.active_doc() else {
                        toast(&win, "Open a PDF before running a JSON recipe.", "warn");
                        return;
                    };
                    (
                        doc.session.bytes().to_vec(),
                        doc.session.title(),
                        doc.session.is_encrypted(),
                        doc.password.clone(),
                    )
                };
                match run_pipeline_bytes(&bytes, &title, &recipe) {
                    Ok((out_bytes, rep)) => {
                        win.set_pipe_summary(format_pipeline_file_report(&rep).into());
                        if !rep.succeeded {
                            toast(&win, rep.error.unwrap_or_else(|| "JSON pipeline failed".into()), "err");
                            return;
                        }
                        if !recipe.dry_run {
                            let protect_pw = recipe.steps.iter().rev().find_map(|s| match s {
                                PipelineStep::Protect { user_password, .. } => {
                                    Some(user_password.clone())
                                }
                                _ => None,
                            });
                            let pw_after = protect_pw
                                .as_deref()
                                .filter(|p| !p.is_empty())
                                .map(str::as_bytes)
                                .or(pw_opt.as_deref())
                                .unwrap_or(b"");
                            let has_protect = protect_pw.is_some();
                            let install_res = Document::from_bytes_with_password(out_bytes.clone(), pw_after)
                                .map_err(|e| e.to_string())
                                .and_then(|check| {
                                    if was_encrypted && !has_protect && check.security().is_none() {
                                        return Err("Pipeline blocked: output removed encryption from a protected PDF.".into());
                                    }
                                    let doc = st.active_doc_mut().unwrap();
                                    if check.security().is_some() {
                                        if let Some(ref npw) = protect_pw {
                                            doc.password = (!npw.is_empty()).then(|| npw.as_bytes().to_vec());
                                        }
                                        doc.session.install_encrypted(out_bytes, pw_after).map_err(|e| e.to_string())
                                    } else {
                                        doc.session.install(out_bytes).map_err(|e| e.to_string())
                                    }
                                });
                            match install_res {
                                Ok(()) => {
                                    if let Some(doc) = st.active_doc_mut() {
                                        doc.clamp_current_page();
                                        doc.signatures = verify_signatures(doc.session.document());
                                        doc.invalidate_search_if_stale();
                                    }
                                    st.ui_cache.borrow_mut().force_meta_refresh = true;
                                    toast(&win, format!("JSON pipeline '{}' applied", recipe.name), "ok");
                                    sync_ui(&win, &st);
                                }
                                Err(e) => toast(&win, e, "err"),
                            }
                        } else {
                            toast(&win, format!("JSON dry-run '{}' complete", recipe.name), "ok");
                        }
                    }
                    Err(e) => toast(&win, format!("JSON pipeline failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_export_comments_fdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("FDF", &["fdf"]).set_file_name("comments.fdf").save_file() else { return };
                let st = c.borrow();
                if let Some(doc) = st.active_doc() {
                    match export_comments_fdf(doc.session.document()).and_then(|b| std::fs::write(&path, b).map_err(Into::into)) {
                        Ok(_) => toast(&win, "Comments exported as FDF", "ok"),
                        Err(e) => toast(&win, format!("FDF export failed: {e}"), "err"),
                    }
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_import_comments_fdf(move || {
            if let Some(win) = w.upgrade() {
                let Some(path) = FileDialog::new().add_filter("FDF", &["fdf"]).pick_file() else { return };
                let Ok(bytes) = std::fs::read(&path) else {
                    toast(&win, "Could not read FDF file", "err");
                    return;
                };
                let mut st = c.borrow_mut();
                let mut count = 0usize;
                let res = st.apply_edit(|d| {
                    let (b, n) = import_comments_fdf(d, &bytes)?;
                    count = n;
                    Ok(b)
                });
                match res {
                    Ok(()) => {
                        toast(&win, format!("Imported {count} comment(s) from FDF"), "ok");
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("FDF import failed: {e}"), "err"),
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_pdfa_check(move || {
            if let Some(win) = w.upgrade() {
                let mut st = c.borrow_mut();
                if let Some(doc) = st.active_doc_mut() {
                    let r_a2b = validate_pdfa2b(doc.session.document());
                    let r_x1a = validate_pdfx1a(doc.session.document());
                    let r_x4 = validate_pdfx4(doc.session.document());
                    doc.pdfa_summary = format!(
                        "PDF/A-2b: {}  ·  XMP: {}  ·  ICC OI: {}\nPDF/X-1a: {}  ·  PDF/X-4: {}\nNon-embedded fonts: {}/{}",
                        if r_a2b.compliant { "PASS" } else { "FAIL" },
                        if r_a2b.xmp_present { "yes" } else { "no" },
                        if r_a2b.icc_profile_present { "yes" } else { "no" },
                        if r_x1a.compliant { "PASS" } else { "FAIL" },
                        if r_x4.compliant { "PASS" } else { "FAIL" },
                        r_a2b.fonts_non_embedded,
                        r_a2b.fonts_total
                    );
                    doc.audit = r_a2b
                        .checks
                        .into_iter()
                        .map(|ci| AuditFinding {
                            category: r_a2b.standard.clone(),
                            rule: ci.rule,
                            severity: ci.severity,
                            detail: ci.detail,
                        })
                        .collect();
                    win.set_right_panel_open(true);
                    win.set_right_tab(7);
                    toast(
                        &win,
                        format!(
                            "PDF/A-2b check: {}",
                            if r_a2b.compliant { "COMPLIANT" } else { "issues found" }
                        ),
                        if r_a2b.compliant { "ok" } else { "warn" },
                    );
                    sync_ui(&win, &st);
                }
            }
        });
    }
    {
        let (w, c) = cb!(w, c);
        win.on_run_pdfa_convert(move || {
            if let Some(win) = w.upgrade() {
                let title = win.get_a11y_title().to_string();
                let mut st = c.borrow_mut();
                let mut rep_opt = None;
                let res = st.apply_edit(|d| {
                    let (bytes, rep) = convert_to_pdfa2b(d, &title)?;
                    rep_opt = Some(rep);
                    Ok(bytes)
                });
                match res {
                    Ok(()) => {
                        if let (Some(doc), Some(rep)) = (st.active_doc_mut(), rep_opt) {
                            doc.pdfa_summary = format!(
                                "Converted → PDF/A-2b: {}\nXMP: {} · OutputIntent ICC: {}\nNon-embedded fonts: {}/{}",
                                if rep.compliant { "PASS" } else { "partial (see Audit)" },
                                if rep.xmp_present { "yes" } else { "no" },
                                if rep.icc_profile_present { "yes" } else { "no" },
                                rep.fonts_non_embedded,
                                rep.fonts_total
                            );
                            let compliant = rep.compliant;
                            let std_label = rep.standard;
                            doc.audit = rep
                                .checks
                                .into_iter()
                                .map(|ci| AuditFinding {
                                    category: std_label.clone(),
                                    rule: ci.rule,
                                    severity: ci.severity,
                                    detail: ci.detail,
                                })
                                .collect();
                            st.ui_cache.borrow_mut().force_meta_refresh = true;
                            win.set_right_panel_open(true);
                            win.set_right_tab(7);
                            toast(
                                &win,
                                if compliant {
                                    "Converted to PDF/A-2b (compliant)"
                                } else {
                                    "Embedded PDF/A-2b XMP + sRGB ICC (check Audit)"
                                },
                                if compliant { "ok" } else { "warn" },
                            );
                        }
                        sync_ui(&win, &st);
                    }
                    Err(e) => toast(&win, format!("PDF/A-2b convert failed: {e}"), "err"),
                }
            }
        });
    }

    {
        let (w, c) = cb!(w, c);
        win.window().on_close_requested(move || {
            let Some(win) = w.upgrade() else {
                return CloseRequestResponse::HideWindow;
            };
            let dirty_ids: Vec<i32> = c
                .borrow()
                .docs
                .iter()
                .filter(|d| d.is_dirty())
                .map(|d| d.id)
                .collect();
            for doc_id in dirty_ids {
                if !resolve_dirty_doc_by_id(&win, &c, doc_id) {
                    sync_ui(&win, &c.borrow());
                    return CloseRequestResponse::KeepWindowShown;
                }
            }
            CloseRequestResponse::HideWindow
        });
    }

    {
        let w = win.as_weak();
        let c = ctrl.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
            if let Some(win) = w.upgrade() {
                apply_windows_titlebar_theme(win.global::<Theme>().get_dark_mode());
                let Ok(mut st) = c.try_borrow_mut() else { return };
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

fn build_pipeline_recipe_from_ui(win: &MainWindow) -> PipelineRecipe {
    let mut steps = Vec::new();
    if win.get_pipe_repair() {
        steps.push(PipelineStep::Repair {
            force: win.get_repair_force(),
        });
    }
    if win.get_pipe_scan_clean() {
        steps.push(PipelineStep::ScanClean {
            deskew: win.get_scan_deskew(),
            despeckle: win.get_scan_despeckle(),
            background_whiten: win.get_scan_bg_whiten(),
            shadow_remove: win.get_scan_shadow_remove(),
            max_skew_deg: 12.0,
            speckle_size: 3,
        });
    }
    if win.get_pipe_watermark() {
        steps.push(PipelineStep::Watermark {
            text: win.get_wm_text().to_string(),
            font_size: win.get_wm_size().parse().unwrap_or(48.0),
            opacity: win.get_wm_opacity().parse().unwrap_or(0.25),
            angle_deg: win.get_wm_angle().parse().unwrap_or(45.0),
            behind: false,
        });
    }
    if win.get_pipe_header_footer() {
        steps.push(PipelineStep::HeaderFooter {
            header_left: win.get_hf_header_left().to_string(),
            header_center: win.get_hf_header().to_string(),
            header_right: win.get_hf_header_right().to_string(),
            footer_left: win.get_hf_footer_left().to_string(),
            footer_center: win.get_hf_footer().to_string(),
            footer_right: win.get_hf_footer_right().to_string(),
            font_size: 9.0,
        });
    }
    if win.get_pipe_bates() {
        steps.push(PipelineStep::Bates {
            prefix: win.get_bates_prefix().to_string(),
            suffix: String::new(),
            start_number: win.get_bates_start().parse().unwrap_or(1),
            digits: 6,
            position: 0,
        });
    }
    if win.get_pipe_redact_pii() {
        let mut presets = Vec::new();
        if win.get_pii_credit_card() { presets.push("credit_card".into()); }
        if win.get_pii_iban() { presets.push("iban".into()); }
        if win.get_pii_ssn() { presets.push("ssn".into()); }
        if win.get_pii_email() { presets.push("email".into()); }
        if win.get_pii_phone() { presets.push("phone".into()); }
        if win.get_pii_ipv4() { presets.push("ipv4".into()); }
        let custom = win.get_pii_custom_pattern().to_string();
        steps.push(PipelineStep::RedactPii {
            presets,
            custom_pattern: (!custom.trim().is_empty()).then_some(custom.trim().to_string()),
            scrub_metadata: win.get_redact_scrub_meta(),
            author: win.get_author_name().to_string(),
        });
    }
    if win.get_pipe_sanitize() {
        steps.push(PipelineStep::Sanitize {
            remove_javascript: win.get_san_js(),
            remove_actions: win.get_san_actions(),
            remove_links: win.get_san_links(),
            remove_embedded_files: win.get_san_attachments(),
            remove_metadata: win.get_san_metadata(),
            remove_annotations: win.get_san_annots(),
            remove_hidden_layers: win.get_san_hidden_layers(),
            remove_thumbnails: true,
        });
    }
    if win.get_pipe_detect_forms() {
        steps.push(PipelineStep::DetectForms {
            detect_lines: true,
            detect_boxes: true,
            detect_checkboxes: true,
        });
    }
    if win.get_pipe_nup() {
        let per_sheet = match win.get_impose_nup_idx() {
            0 => 2,
            2 => 9,
            3 => 16,
            _ => 4,
        };
        steps.push(PipelineStep::NUp {
            per_sheet,
            margin_pts: win.get_impose_margin().parse().unwrap_or(18.0),
            gutter_pts: win.get_impose_gutter().parse().unwrap_or(12.0),
            draw_border: win.get_impose_border(),
        });
    }
    if win.get_pipe_booklet() {
        steps.push(PipelineStep::Booklet {
            margin_pts: win.get_impose_margin().parse().unwrap_or(18.0),
            gutter_pts: win.get_impose_gutter().parse().unwrap_or(12.0),
            draw_fold_line: true,
            right_to_left: false,
        });
    }
    if win.get_pipe_optimize() {
        steps.push(PipelineStep::Optimize);
    }
    if win.get_pipe_pdfa() {
        steps.push(PipelineStep::PdfaConvert {
            title: win.get_a11y_title().to_string(),
        });
    }
    if win.get_pipe_protect() {
        let strength = match win.get_protect_strength() {
            0 => "rc4_128",
            1 => "aes128",
            _ => "aes256",
        };
        steps.push(PipelineStep::Protect {
            user_password: win.get_protect_user_pw().to_string(),
            owner_password: win.get_protect_owner_pw().to_string(),
            read_only: !win.get_perm_modify(),
            strength: strength.into(),
        });
    }
    PipelineRecipe {
        name: "AcroForge Batch Pipeline".into(),
        description: "Configured via AcroForge UI".into(),
        dry_run: win.get_pipe_dry_run(),
        steps,
    }
}

fn format_pipeline_file_report(rep: &acroforge_doc::PipelineFileReport) -> String {
    let mut lines = vec![format!(
        "{}{} · {} → {}",
        if rep.dry_run { "[DRY-RUN] " } else { "" },
        rep.input,
        format_bytes(rep.before_bytes),
        format_bytes(rep.after_bytes)
    )];
    for st in &rep.steps {
        lines.push(format!("[{}] {}: {}", st.status, st.step, st.detail));
    }
    if let Some(ref e) = rep.error {
        lines.push(format!("Error: {e}"));
    }
    lines.join("\n")
}
