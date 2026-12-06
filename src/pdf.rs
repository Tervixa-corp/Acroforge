use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use encoding_rs::WINDOWS_1252;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{RenderCache, RenderSettings, render};
use image::ImageEncoder;
use lopdf::content::{Content, Operation};
use lopdf::encryption::DecryptionError;
use lopdf::{Dictionary, Document as LopdfDocument, Object};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const MAX_HISTORY_STEPS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageGeometry {
    pub width: f32,
    pub height: f32,
    pub transform: [f64; 6],
    pub rotation: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    pub page: usize,
    pub depth: usize,
}

#[derive(Clone, Debug)]
pub struct DocumentInfo {
    pub path: PathBuf,
    pub title: String,
    pub page_count: usize,
    pub pages: Vec<PageGeometry>,
    pub bookmarks: Vec<Bookmark>,
    pub editable: bool,
    pub requires_save_as: bool,
    pub dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
}

#[derive(Clone, Debug)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    /// Packed 0x00RRGGBB pixels, in row-major order.
    pub pixels: Vec<u32>,
}

#[derive(Clone, Copy, Debug)]
pub struct Wake;

#[derive(Debug)]
pub enum WorkerEvent {
    Opened {
        id: u64,
        result: Result<DocumentInfo, String>,
    },
    PasswordRequired {
        id: u64,
    },
    PasswordRejected {
        id: u64,
    },
    PageRendered {
        id: u64,
        page: usize,
        scale_key: u32,
        thumbnail: bool,
        result: Result<RenderedPage, String>,
    },
    Saved {
        id: u64,
        path: PathBuf,
        result: Result<(), String>,
    },
    Edited {
        id: u64,
        result: Result<DocumentInfo, String>,
    },
    PageDeleted {
        id: u64,
        page: usize,
        result: Result<DocumentInfo, String>,
    },
    PageMoved {
        id: u64,
        from: usize,
        to: usize,
        result: Result<DocumentInfo, String>,
    },
    PageInserted {
        id: u64,
        index: usize,
        result: Result<DocumentInfo, String>,
    },
    PagesAppended {
        id: u64,
        start_index: usize,
        added_count: usize,
        result: Result<DocumentInfo, String>,
    },
    SearchResults {
        id: u64,
        query: String,
        pages: Vec<usize>,
    },
    TextExtracted {
        id: u64,
        page: usize,
        result: Result<String, String>,
    },
    PngExported {
        path: PathBuf,
        result: Result<(), String>,
    },
    PagePdfExported {
        path: PathBuf,
        result: Result<(), String>,
    },
    PageRangeExported {
        path: PathBuf,
        result: Result<(), String>,
    },
    TextExported {
        path: PathBuf,
        result: Result<(), String>,
    },
}

pub enum WorkerCommand {
    Open {
        id: u64,
        path: PathBuf,
    },
    OpenWithPassword {
        id: u64,
        path: PathBuf,
        password: String,
    },
    Close {
        id: u64,
    },
    RenderPage {
        id: u64,
        page: usize,
        scale: f32,
        scale_key: u32,
        thumbnail: bool,
    },
    Save {
        id: u64,
        path: PathBuf,
    },
    Undo {
        id: u64,
    },
    Redo {
        id: u64,
    },
    RotatePage {
        id: u64,
        page: usize,
        degrees: i32,
    },
    DeletePage {
        id: u64,
        page: usize,
    },
    MovePage {
        id: u64,
        from: usize,
        to: usize,
    },
    InsertBlankPage {
        id: u64,
        index: usize,
    },
    DuplicatePage {
        id: u64,
        page: usize,
    },
    AppendPdfPages {
        id: u64,
        paths: Vec<PathBuf>,
    },
    AddNote {
        id: u64,
        page: usize,
        x: f32,
        y: f32,
        contents: String,
    },
    AddHighlight {
        id: u64,
        page: usize,
        rect: [f32; 4],
        contents: String,
    },
    AddInk {
        id: u64,
        page: usize,
        points: Vec<(f32, f32)>,
    },
    AddSignature {
        id: u64,
        page: usize,
        x: f32,
        y: f32,
        name: String,
    },
    Search {
        id: u64,
        query: String,
    },
    ExtractText {
        id: u64,
        page: usize,
    },
    ExportPng {
        id: u64,
        page: usize,
        scale: f32,
        path: PathBuf,
    },
    ExportPagePdf {
        id: u64,
        page: usize,
        path: PathBuf,
    },
    ExportPageRange {
        id: u64,
        start_page: usize,
        end_page: usize,
        path: PathBuf,
    },
    ExportText {
        text: String,
        path: PathBuf,
    },
    ExportDocumentText {
        id: u64,
        path: PathBuf,
    },
}

pub struct PdfWorker {
    commands: Sender<WorkerCommand>,
    events: Receiver<WorkerEvent>,
    _thread: JoinHandle<()>,
}

impl PdfWorker {
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let (command_tx, command_rx) = mpsc::channel::<WorkerCommand>();
        let (event_tx, event_rx) = mpsc::channel::<WorkerEvent>();
        let thread = thread::Builder::new()
            .name("acroforge-pdf".to_string())
            .spawn(move || {
                let mut documents = HashMap::<u64, RuntimeDocument>::new();
                while let Ok(command) = command_rx.recv() {
                    let event = handle_command(command, &mut documents);
                    if let Some(event) = event {
                        if event_tx.send(event).is_err() {
                            break;
                        }
                        wake();
                    }
                }
            })
            .expect("failed to start AcroForge PDF worker");
        Self {
            commands: command_tx,
            events: event_rx,
            _thread: thread,
        }
    }

    pub fn send(&self, command: WorkerCommand) {
        let _ = self.commands.send(command);
    }

    pub fn drain(&self) -> impl Iterator<Item = WorkerEvent> + '_ {
        self.events.try_iter()
    }
}

struct EditSnapshot {
    document: LopdfDocument,
    revision: u64,
}

#[derive(Debug)]
enum OpenDocumentError {
    PasswordRequired,
    PasswordRejected,
    Failed(String),
}

struct RuntimeDocument {
    path: PathBuf,
    title: String,
    pdf: Pdf,
    editable: Option<LopdfDocument>,
    requires_save_as: bool,
    pages: Vec<PageGeometry>,
    bookmarks: Vec<Bookmark>,
    undo_stack: Vec<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
    revision: u64,
    saved_revision: u64,
    revision_clock: u64,
}

impl RuntimeDocument {
    fn info(&self) -> DocumentInfo {
        DocumentInfo {
            path: self.path.clone(),
            title: self.title.clone(),
            page_count: self.pages.len(),
            pages: self.pages.clone(),
            bookmarks: self.bookmarks.clone(),
            editable: self.editable.is_some(),
            requires_save_as: self.requires_save_as,
            dirty: self.revision != self.saved_revision,
            can_undo: !self.undo_stack.is_empty(),
            can_redo: !self.redo_stack.is_empty(),
        }
    }

    fn edit_transaction<T>(
        &mut self,
        operation: impl FnOnce(&mut LopdfDocument) -> Result<T, String>,
    ) -> Result<(T, DocumentInfo), String> {
        let original = self
            .editable
            .as_ref()
            .cloned()
            .ok_or_else(|| "This document is open in read-only mode.".to_string())?;
        let mut candidate = original.clone();
        let value = operation(&mut candidate)?;
        let (pdf, pages, bookmarks) = parse_editable_pdf(&mut candidate)?;
        push_history(
            &mut self.undo_stack,
            EditSnapshot {
                document: original,
                revision: self.revision,
            },
        );
        self.redo_stack.clear();
        self.revision_clock = self.revision_clock.wrapping_add(1);
        self.revision = self.revision_clock;
        self.editable = Some(candidate);
        self.pdf = pdf;
        self.pages = pages;
        self.bookmarks = bookmarks;
        Ok((value, self.info()))
    }

    fn undo(&mut self) -> Result<DocumentInfo, String> {
        self.restore_history(true)
    }

    fn redo(&mut self) -> Result<DocumentInfo, String> {
        self.restore_history(false)
    }

    fn restore_history(&mut self, undo: bool) -> Result<DocumentInfo, String> {
        let snapshot = if undo {
            self.undo_stack.pop()
        } else {
            self.redo_stack.pop()
        }
        .ok_or_else(|| {
            if undo {
                "There is no PDF change to undo.".to_string()
            } else {
                "There is no PDF change to redo.".to_string()
            }
        })?;
        let Some(current) = self.editable.take() else {
            if undo {
                self.undo_stack.push(snapshot);
            } else {
                self.redo_stack.push(snapshot);
            }
            return Err("This document is open in read-only mode.".to_string());
        };
        let current_revision = self.revision;
        let EditSnapshot {
            document: mut restored,
            revision: restored_revision,
        } = snapshot;
        let (pdf, pages, bookmarks) = match parse_editable_pdf(&mut restored) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.editable = Some(current);
                let snapshot = EditSnapshot {
                    document: restored,
                    revision: restored_revision,
                };
                if undo {
                    self.undo_stack.push(snapshot);
                } else {
                    self.redo_stack.push(snapshot);
                }
                return Err(error);
            }
        };
        let current = EditSnapshot {
            document: current,
            revision: current_revision,
        };
        if undo {
            push_history(&mut self.redo_stack, current);
        } else {
            push_history(&mut self.undo_stack, current);
        }
        self.editable = Some(restored);
        self.pdf = pdf;
        self.pages = pages;
        self.bookmarks = bookmarks;
        self.revision = restored_revision;
        Ok(self.info())
    }

    fn render_page(&self, page_index: usize, requested_scale: f32) -> Result<RenderedPage, String> {
        let page = self
            .pdf
            .pages()
            .get(page_index)
            .ok_or_else(|| "That page is no longer in the document.".to_string())?;
        let (page_width, page_height) = page.render_dimensions();
        let max_dimension = page_width.max(page_height).max(1.0);
        let scale = requested_scale
            .clamp(0.04, 12.0)
            .min(4096.0 / max_dimension);
        let render_settings = RenderSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            ..RenderSettings::default()
        };
        let pixmap = render(
            page,
            &RenderCache::new(),
            &InterpreterSettings::default(),
            &render_settings,
        );
        let width = u32::from(pixmap.width());
        let height = u32::from(pixmap.height());
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for rgba in pixmap.data_as_u8_slice().as_chunks::<4>().0 {
            pixels
                .push((u32::from(rgba[0]) << 16) | (u32::from(rgba[1]) << 8) | u32::from(rgba[2]));
        }
        Ok(RenderedPage {
            width,
            height,
            pixels,
        })
    }
}

fn push_history(stack: &mut Vec<EditSnapshot>, snapshot: EditSnapshot) {
    if stack.len() == MAX_HISTORY_STEPS {
        stack.remove(0);
    }
    stack.push(snapshot);
}

fn parse_editable_pdf(
    document: &mut LopdfDocument,
) -> Result<(Pdf, Vec<PageGeometry>, Vec<Bookmark>), String> {
    let mut bytes = Vec::new();
    document
        .save_to(&mut bytes)
        .map_err(|error| format!("Could not prepare the edited PDF: {error}"))?;
    let pdf = Pdf::new(bytes).map_err(|error| {
        format!("The updated PDF could not be reopened by the renderer: {error:?}")
    })?;
    let pages = page_geometry(&pdf);
    if pages.is_empty() {
        return Err("A PDF must keep at least one page.".to_string());
    }
    let bookmarks = extract_bookmarks(document);
    Ok((pdf, pages, bookmarks))
}

fn page_geometry(pdf: &Pdf) -> Vec<PageGeometry> {
    pdf.pages()
        .iter()
        .map(|page| {
            let (width, height) = page.render_dimensions();
            let rotation = match page.rotation() {
                hayro::hayro_syntax::page::Rotation::None => 0,
                hayro::hayro_syntax::page::Rotation::Horizontal => 90,
                hayro::hayro_syntax::page::Rotation::Flipped => 180,
                hayro::hayro_syntax::page::Rotation::FlippedHorizontal => 270,
            };
            PageGeometry {
                width,
                height,
                transform: page.initial_transform(true).as_coeffs(),
                rotation,
            }
        })
        .collect()
}

const MAX_BOOKMARKS: usize = 2_000;
const MAX_BOOKMARK_DEPTH: usize = 64;
const MAX_DESTINATION_TREE_NODES: usize = 512;

fn extract_bookmarks(document: &LopdfDocument) -> Vec<Bookmark> {
    let page_positions = document
        .get_pages()
        .values()
        .copied()
        .enumerate()
        .map(|(page, id)| (id, page))
        .collect::<HashMap<_, _>>();
    let Some(outline_root) = document
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"Outlines").ok())
        .and_then(|object| document.dereference(object).ok().map(|(_, object)| object))
        .and_then(|object| object.as_dict().ok())
        .and_then(|dictionary| dictionary.get(b"First").ok())
    else {
        return Vec::new();
    };

    let mut bookmarks = Vec::new();
    let mut visited = HashSet::new();
    let mut destination_references = HashSet::new();
    let mut destination_names = HashSet::new();
    let mut remaining = MAX_BOOKMARKS;
    collect_outline_items(
        document,
        outline_root,
        0,
        &page_positions,
        &mut visited,
        &mut destination_references,
        &mut destination_names,
        &mut remaining,
        &mut bookmarks,
    );
    bookmarks
}

#[allow(clippy::too_many_arguments)]
fn collect_outline_items(
    document: &LopdfDocument,
    first: &Object,
    depth: usize,
    page_positions: &HashMap<lopdf::ObjectId, usize>,
    visited: &mut HashSet<lopdf::ObjectId>,
    destination_references: &mut HashSet<lopdf::ObjectId>,
    destination_names: &mut HashSet<Vec<u8>>,
    remaining: &mut usize,
    bookmarks: &mut Vec<Bookmark>,
) {
    if depth > MAX_BOOKMARK_DEPTH {
        return;
    }
    let mut current = Some(first.clone());
    while let Some(object) = current {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        let Ok((object_id, object)) = document.dereference(&object) else {
            break;
        };
        if object_id.is_some_and(|id| !visited.insert(id)) {
            break;
        }
        let Ok(item) = object.as_dict() else {
            break;
        };
        let child = item.get(b"First").ok().cloned();
        let next = item.get(b"Next").ok().cloned();
        if let Some(title) = item
            .get(b"Title")
            .ok()
            .and_then(|title| document.dereference(title).ok().map(|(_, title)| title))
            .and_then(|title| title.as_str().ok())
        {
            let title = decode_pdf_text(title);
            destination_references.clear();
            destination_names.clear();
            if !title.trim().is_empty()
                && let Some(destination) = outline_destination(document, item)
                && let Some(page) = destination_page(
                    document,
                    &destination,
                    page_positions,
                    destination_references,
                    destination_names,
                    0,
                )
            {
                bookmarks.push(Bookmark { title, page, depth });
            }
        }
        if let Some(child) = child {
            collect_outline_items(
                document,
                &child,
                depth + 1,
                page_positions,
                visited,
                destination_references,
                destination_names,
                remaining,
                bookmarks,
            );
        }
        current = next;
    }
}

fn outline_destination(document: &LopdfDocument, item: &Dictionary) -> Option<Object> {
    if let Ok(destination) = item.get(b"Dest") {
        return Some(destination.clone());
    }
    let action = item.get(b"A").ok()?;
    let action = document.dereference(action).ok()?.1.as_dict().ok()?;
    if action.get(b"S").and_then(Object::as_name).ok()? != b"GoTo" {
        return None;
    }
    action.get(b"D").ok().cloned()
}

fn destination_page(
    document: &LopdfDocument,
    destination: &Object,
    page_positions: &HashMap<lopdf::ObjectId, usize>,
    visited_references: &mut HashSet<lopdf::ObjectId>,
    visited_names: &mut HashSet<Vec<u8>>,
    depth: usize,
) -> Option<usize> {
    if depth > 16 {
        return None;
    }
    match destination {
        Object::Reference(id) => {
            if let Some(page) = page_positions.get(id) {
                return Some(*page);
            }
            if !visited_references.insert(*id) {
                return None;
            }
            let object = document.get_object(*id).ok()?;
            destination_page(
                document,
                object,
                page_positions,
                visited_references,
                visited_names,
                depth + 1,
            )
        }
        Object::Array(destination) => destination.first().and_then(|page| {
            destination_page(
                document,
                page,
                page_positions,
                visited_references,
                visited_names,
                depth + 1,
            )
        }),
        Object::Integer(page) => usize::try_from(*page)
            .ok()
            .filter(|page| *page < page_positions.len()),
        Object::Name(name) | Object::String(name, _) => {
            if !visited_names.insert(name.to_vec()) {
                return None;
            }
            let named_destination = lookup_named_destination(document, name)?;
            destination_page(
                document,
                &named_destination,
                page_positions,
                visited_references,
                visited_names,
                depth + 1,
            )
        }
        Object::Dictionary(dictionary) => dictionary.get(b"D").ok().and_then(|destination| {
            destination_page(
                document,
                destination,
                page_positions,
                visited_references,
                visited_names,
                depth + 1,
            )
        }),
        _ => None,
    }
}

fn lookup_named_destination(document: &LopdfDocument, name: &[u8]) -> Option<Object> {
    let catalog = document.catalog().ok()?;
    if let Some(destination) = catalog
        .get(b"Dests")
        .ok()
        .and_then(|object| document.dereference(object).ok().map(|(_, object)| object))
        .and_then(|object| object.as_dict().ok())
        .and_then(|dictionary| dictionary.get(name).ok())
    {
        return Some(destination.clone());
    }

    let names = catalog
        .get(b"Names")
        .ok()
        .and_then(|object| document.dereference(object).ok().map(|(_, object)| object))?
        .as_dict()
        .ok()?;
    let destinations = names.get(b"Dests").ok()?;
    let mut visited = HashSet::new();
    let mut remaining = MAX_DESTINATION_TREE_NODES;
    find_named_destination_in_tree(document, destinations, name, &mut visited, &mut remaining)
}

fn find_named_destination_in_tree(
    document: &LopdfDocument,
    node: &Object,
    name: &[u8],
    visited: &mut HashSet<lopdf::ObjectId>,
    remaining: &mut usize,
) -> Option<Object> {
    if *remaining == 0 {
        return None;
    }
    *remaining -= 1;
    let (object_id, node) = document.dereference(node).ok()?;
    if object_id.is_some_and(|id| !visited.insert(id)) {
        return None;
    }
    let dictionary = node.as_dict().ok()?;
    if let Ok(entries) = dictionary.get(b"Names").and_then(Object::as_array) {
        for pair in entries.chunks_exact(2) {
            let matches = match &pair[0] {
                Object::Name(key) | Object::String(key, _) => key.as_slice() == name,
                _ => false,
            };
            if matches {
                return Some(pair[1].clone());
            }
        }
    }
    if let Ok(children) = dictionary.get(b"Kids").and_then(Object::as_array) {
        for child in children {
            if let Some(destination) =
                find_named_destination_in_tree(document, child, name, visited, remaining)
            {
                return Some(destination);
            }
        }
    }
    None
}

fn validate_legacy_encryption(document: &LopdfDocument) -> Result<(), String> {
    let encryption = document.get_encrypted().map_err(|_| {
        "The PDF has a malformed encryption dictionary that AcroForge cannot open safely."
            .to_string()
    })?;
    let filter = encryption
        .get(b"Filter")
        .and_then(Object::as_name)
        .map_err(|_| "The PDF uses an unsupported encryption handler.".to_string())?;
    let version = encryption
        .get(b"V")
        .and_then(Object::as_i64)
        .map_err(|_| "The PDF uses an unsupported encryption version.".to_string())?;
    let revision = encryption
        .get(b"R")
        .and_then(Object::as_i64)
        .map_err(|_| "The PDF uses an unsupported encryption revision.".to_string())?;
    if filter != b"Standard" || !(1..=2).contains(&version) || !(2..=3).contains(&revision) {
        return Err(
            "AcroForge supports only legacy RC4-protected PDFs; AES and other encryption methods are not supported."
                .to_string(),
        );
    }
    let key_length_bits = match encryption.get(b"Length") {
        Ok(value) => value
            .as_i64()
            .map_err(|_| "The PDF has an invalid encryption key length.".to_string())?,
        Err(_) => 40,
    };
    if !(40..=128).contains(&key_length_bits) || key_length_bits % 8 != 0 {
        return Err("The PDF has an unsupported encryption key length.".to_string());
    }
    for (key, label) in [(b"O", "owner"), (b"U", "user")] {
        let bytes = encryption
            .get(key)
            .and_then(Object::as_str)
            .map_err(|_| format!("The PDF has an invalid {label} password entry."))?;
        if bytes.len() != 32 {
            return Err(format!(
                "The PDF has an invalid {label} password entry and cannot be decrypted safely."
            ));
        }
    }
    if let Ok(info_id) = document.trailer.get(b"Info").and_then(Object::as_reference)
        && let Ok(info) = document.get_dictionary(info_id)
        && info
            .iter()
            .any(|(_, value)| matches!(value, Object::Stream(_)))
    {
        return Err("The PDF contains malformed encrypted metadata.".to_string());
    }
    Ok(())
}

fn legacy_password_bytes(password: &str) -> Result<Vec<u8>, String> {
    let (bytes, _, had_errors) = WINDOWS_1252.encode(password);
    if had_errors {
        return Err("Legacy PDF passwords must use ASCII or Windows-1252 characters.".to_string());
    }
    Ok(bytes.into_owned())
}

fn decode_pdf_text(bytes: &[u8]) -> String {
    if let Some(encoded) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let code_units = encoded
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
        return char::decode_utf16(code_units)
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
    }
    if let Some(encoded) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let code_units = encoded
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        return char::decode_utf16(code_units)
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
    }
    WINDOWS_1252.decode(bytes).0.into_owned()
}

fn open_document(
    path: PathBuf,
    password: Option<&str>,
) -> Result<RuntimeDocument, OpenDocumentError> {
    if !path.is_file() {
        return Err(OpenDocumentError::Failed(format!(
            "The file does not exist: {}",
            path.display()
        )));
    }
    let bytes = fs::read(&path)
        .map_err(|error| OpenDocumentError::Failed(format!("Could not read the PDF: {error}")))?;
    let mut editable = LopdfDocument::load_mem(&bytes).ok();
    let parsed_as_encrypted = editable
        .as_ref()
        .is_some_and(|document| document.trailer.get(b"Encrypt").is_ok());
    let encryption_marker_without_parse = editable.is_none() && contains_encrypt_marker(&bytes);
    let encrypted = parsed_as_encrypted || encryption_marker_without_parse;

    if encrypted {
        let Some(password) = password else {
            return Err(OpenDocumentError::PasswordRequired);
        };
        let Some(mut document) = editable.take() else {
            return Err(OpenDocumentError::Failed(
                "This encrypted PDF uses structures AcroForge cannot parse yet. Modern AES encryption and encrypted object streams are not supported.".to_string(),
            ));
        };
        validate_legacy_encryption(&document).map_err(OpenDocumentError::Failed)?;
        let password_bytes = legacy_password_bytes(password).map_err(OpenDocumentError::Failed)?;
        match document.decrypt(&password_bytes) {
            Ok(()) => {}
            Err(lopdf::Error::Decryption(DecryptionError::IncorrectPassword)) => {
                return Err(OpenDocumentError::PasswordRejected);
            }
            Err(error) => {
                return Err(OpenDocumentError::Failed(format!(
                    "AcroForge could not decrypt this PDF: {error}. It currently supports legacy RC4-protected PDFs only; AES-protected PDFs are not supported."
                )));
            }
        }
        let (pdf, pages, bookmarks) =
            parse_editable_pdf(&mut document).map_err(OpenDocumentError::Failed)?;
        let title = document_title(&path);
        return Ok(RuntimeDocument {
            path,
            title,
            pdf,
            editable: Some(document),
            requires_save_as: true,
            pages,
            bookmarks,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            revision: 0,
            saved_revision: 0,
            revision_clock: 0,
        });
    }

    let pdf = Pdf::new(bytes).map_err(|_| {
        OpenDocumentError::Failed(
            "This PDF could not be opened. It may be invalid or use an unsupported encryption method."
                .to_string(),
        )
    })?;
    if pdf.pages().is_empty() {
        return Err(OpenDocumentError::Failed(
            "This PDF does not contain any pages.".to_string(),
        ));
    }
    let title = document_title(&path);
    let pages = page_geometry(&pdf);
    let bookmarks = editable.as_ref().map(extract_bookmarks).unwrap_or_default();
    Ok(RuntimeDocument {
        path,
        title,
        pdf,
        editable,
        requires_save_as: false,
        pages,
        bookmarks,
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
        revision: 0,
        saved_revision: 0,
        revision_clock: 0,
    })
}

fn document_title(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.pdf")
        .to_string()
}

fn contains_encrypt_marker(bytes: &[u8]) -> bool {
    let trailer_region = &bytes[bytes.len().saturating_sub(1024 * 1024)..];
    trailer_region
        .windows(b"/Encrypt".len())
        .any(|window| window == b"/Encrypt")
}

fn open_document_for_worker(
    id: u64,
    path: PathBuf,
    password: Option<&str>,
    documents: &mut HashMap<u64, RuntimeDocument>,
) -> WorkerEvent {
    match open_document(path, password) {
        Ok(document) => {
            let info = document.info();
            documents.insert(id, document);
            WorkerEvent::Opened {
                id,
                result: Ok(info),
            }
        }
        Err(OpenDocumentError::PasswordRequired) => WorkerEvent::PasswordRequired { id },
        Err(OpenDocumentError::PasswordRejected) => WorkerEvent::PasswordRejected { id },
        Err(OpenDocumentError::Failed(error)) => WorkerEvent::Opened {
            id,
            result: Err(error),
        },
    }
}

fn handle_command(
    command: WorkerCommand,
    documents: &mut HashMap<u64, RuntimeDocument>,
) -> Option<WorkerEvent> {
    match command {
        WorkerCommand::Open { id, path } => {
            Some(open_document_for_worker(id, path, None, documents))
        }
        WorkerCommand::OpenWithPassword { id, path, password } => Some(open_document_for_worker(
            id,
            path,
            Some(&password),
            documents,
        )),
        WorkerCommand::Close { id } => {
            documents.remove(&id);
            None
        }
        WorkerCommand::RenderPage {
            id,
            page,
            scale,
            scale_key,
            thumbnail,
        } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document was closed before the page rendered.".to_string())
                .and_then(|document| document.render_page(page, scale));
            Some(WorkerEvent::PageRendered {
                id,
                page,
                scale_key,
                thumbnail,
                result,
            })
        }
        WorkerCommand::Save { id, path } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if document.requires_save_as && same_file_path(&document.path, &path) {
                        return Err("To preserve the original password-protected PDF, save its decrypted copy to a different path. The copy will not retain password protection.".to_string());
                    }
                    let Some(editable) = document.editable.as_mut() else {
                        return Err("This document is open in read-only mode.".to_string());
                    };
                    save_pdf_atomically(editable, &path)?;
                    document.requires_save_as = false;
                    document.path = path.clone();
                    document.title = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("Untitled.pdf")
                        .to_string();
                    document.saved_revision = document.revision;
                    Ok(())
                });
            Some(WorkerEvent::Saved { id, path, result })
        }
        WorkerCommand::Undo { id } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(RuntimeDocument::undo);
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::Redo { id } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(RuntimeDocument::redo);
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::RotatePage { id, page, degrees } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let effective_rotation = document
                        .pages
                        .get(page)
                        .map(|geometry| geometry.rotation)
                        .ok_or_else(|| "That page could not be found.".to_string())?;
                    let next_rotation = (effective_rotation + degrees).rem_euclid(360);
                    let (_, info) = document.edit_transaction(|editable| {
                        let page_id = *editable
                            .get_pages()
                            .get(&((page + 1) as u32))
                            .ok_or_else(|| "That page could not be found.".to_string())?;
                        let dictionary = editable
                            .get_object_mut(page_id)
                            .and_then(Object::as_dict_mut)
                            .map_err(|error| format!("Could not rotate page: {error}"))?;
                        if next_rotation == 0 {
                            dictionary.remove(b"Rotate");
                        } else {
                            dictionary.set("Rotate", next_rotation);
                        }
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::DeletePage { id, page } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if document.pages.len() <= 1 {
                        return Err("A PDF must keep at least one page.".to_string());
                    }
                    if page >= document.pages.len() {
                        return Err("That page could not be found.".to_string());
                    }
                    let (_, info) = document.edit_transaction(|editable| {
                        editable.delete_pages(&[(page + 1) as u32]);
                        editable.prune_objects();
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::PageDeleted { id, page, result })
        }
        WorkerCommand::MovePage { id, from, to } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if from >= document.pages.len() || to >= document.pages.len() {
                        return Err("That page position is outside the document.".to_string());
                    }
                    let (_, info) = document.edit_transaction(|editable| {
                        if from != to {
                            reorder_pages(editable, from, to)?;
                        }
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::PageMoved {
                id,
                from,
                to,
                result,
            })
        }
        WorkerCommand::InsertBlankPage { id, index } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if index > document.pages.len() {
                        return Err("That insertion position is outside the document.".to_string());
                    }
                    let (_, info) = document.edit_transaction(|editable| {
                        insert_blank_page(editable, index)?;
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::PageInserted { id, index, result })
        }
        WorkerCommand::DuplicatePage { id, page } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if page >= document.pages.len() {
                        return Err("That page could not be found.".to_string());
                    }
                    document.edit_transaction(|editable| duplicate_page(editable, page))
                });
            Some(WorkerEvent::PageInserted {
                id,
                index: result.as_ref().map(|(index, _)| *index).unwrap_or(page + 1),
                result: result.map(|(_, info)| info),
            })
        }
        WorkerCommand::AppendPdfPages { id, paths } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    if paths.is_empty() {
                        return Err("Choose at least one PDF to insert.".to_string());
                    }
                    if document.editable.is_none() {
                        return Err("This document is open in read-only mode.".to_string());
                    }
                    let start_index = document.pages.len();
                    let mut imported_documents = Vec::with_capacity(paths.len());
                    let mut added_count = 0usize;
                    for path in &paths {
                        let bytes = fs::read(path).map_err(|error| {
                            format!("Could not read {}: {error}", path.display())
                        })?;
                        let mut imported = LopdfDocument::load_mem(&bytes).map_err(|error| {
                            format!("Could not read PDF {}: {error}", path.display())
                        })?;
                        if imported.is_encrypted() {
                            return Err(format!(
                                "Password-protected PDFs cannot be inserted yet: {}",
                                path.display()
                            ));
                        }
                        added_count = added_count
                            .checked_add(prepare_imported_pages(&mut imported)?)
                            .ok_or_else(|| {
                                "The selected PDFs contain too many pages.".to_string()
                            })?;
                        imported_documents.push(imported);
                    }
                    let ((start_index, added_count), info) =
                        document.edit_transaction(|editable| {
                            for imported in &mut imported_documents {
                                append_pdf_pages(editable, imported)?;
                            }
                            editable.prune_objects();
                            Ok((start_index, added_count))
                        })?;
                    Ok((start_index, added_count, info))
                });
            let (start_index, added_count) = result
                .as_ref()
                .map(|(start, count, _)| (*start, *count))
                .unwrap_or((0, 0));
            Some(WorkerEvent::PagesAppended {
                id,
                start_index,
                added_count,
                result: result.map(|(_, _, info)| info),
            })
        }
        WorkerCommand::AddNote {
            id,
            page,
            x,
            y,
            contents,
        } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let geometry = *document
                        .pages
                        .get(page)
                        .ok_or_else(|| "That page could not be found.".to_string())?;
                    let (_, info) = document.edit_transaction(|editable| {
                        add_note(editable, page, geometry, x, y, &contents)?;
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::AddHighlight {
            id,
            page,
            rect,
            contents,
        } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let geometry = *document
                        .pages
                        .get(page)
                        .ok_or_else(|| "That page could not be found.".to_string())?;
                    let (_, info) = document.edit_transaction(|editable| {
                        add_highlight(editable, page, geometry, rect, &contents)?;
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::AddInk { id, page, points } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let geometry = *document
                        .pages
                        .get(page)
                        .ok_or_else(|| "That page could not be found.".to_string())?;
                    let (_, info) = document.edit_transaction(|editable| {
                        add_ink(editable, page, geometry, &points)?;
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::AddSignature {
            id,
            page,
            x,
            y,
            name,
        } => {
            let result = documents
                .get_mut(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let geometry = *document
                        .pages
                        .get(page)
                        .ok_or_else(|| "That page could not be found.".to_string())?;
                    let (_, info) = document.edit_transaction(|editable| {
                        add_signature(editable, page, geometry, x, y, &name)?;
                        Ok(())
                    })?;
                    Ok(info)
                });
            Some(WorkerEvent::Edited { id, result })
        }
        WorkerCommand::Search { id, query } => {
            let pages = if query.trim().is_empty() {
                Vec::new()
            } else if let Some(document) = documents.get(&id) {
                let query = query.to_lowercase();
                (0..document.pages.len())
                    .filter(|page| {
                        document
                            .editable
                            .as_ref()
                            .and_then(|pdf| pdf.extract_text(&[(*page + 1) as u32]).ok())
                            .is_some_and(|text| text.to_lowercase().contains(&query))
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Some(WorkerEvent::SearchResults { id, query, pages })
        }
        WorkerCommand::ExtractText { id, page } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let Some(editable) = document.editable.as_ref() else {
                        return Err(
                            "Text extraction is unavailable for this read-only PDF.".to_string()
                        );
                    };
                    editable
                        .extract_text(&[(page + 1) as u32])
                        .map_err(|error| format!("Could not extract page text: {error}"))
                });
            Some(WorkerEvent::TextExtracted { id, page, result })
        }
        WorkerCommand::ExportPng {
            id,
            page,
            scale,
            path,
        } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| document.render_page(page, scale))
                .and_then(|rendered| save_png(&rendered, &path));
            Some(WorkerEvent::PngExported { path, result })
        }
        WorkerCommand::ExportPagePdf { id, page, path } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let Some(editable) = document.editable.as_ref() else {
                        return Err(
                            "PDF page extraction is unavailable for this read-only document."
                                .to_string(),
                        );
                    };
                    if same_file_path(&document.path, &path) {
                        return Err(
                            "Choose a different destination so the original PDF is not replaced."
                                .to_string(),
                        );
                    }
                    export_page_pdf(editable, page, &path)
                });
            Some(WorkerEvent::PagePdfExported { path, result })
        }
        WorkerCommand::ExportPageRange {
            id,
            start_page,
            end_page,
            path,
        } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let Some(editable) = document.editable.as_ref() else {
                        return Err(
                            "PDF page extraction is unavailable for this read-only document."
                                .to_string(),
                        );
                    };
                    if same_file_path(&document.path, &path) {
                        return Err(
                            "Choose a different destination so the original PDF is not replaced."
                                .to_string(),
                        );
                    }
                    export_page_range_pdf(editable, start_page, end_page, &path)
                });
            Some(WorkerEvent::PageRangeExported { path, result })
        }
        WorkerCommand::ExportText { text, path } => {
            let result = atomic_write_bytes(&path, text.as_bytes());
            Some(WorkerEvent::TextExported { path, result })
        }
        WorkerCommand::ExportDocumentText { id, path } => {
            let result = documents
                .get(&id)
                .ok_or_else(|| "The document is no longer open.".to_string())
                .and_then(|document| {
                    let Some(editable) = document.editable.as_ref() else {
                        return Err(
                            "Text export is unavailable for this read-only document.".to_string()
                        );
                    };
                    if same_file_path(&document.path, &path) {
                        return Err(
                            "Choose a text-file destination so the source PDF is not replaced."
                                .to_string(),
                        );
                    }
                    export_document_text(editable, &path)
                });
            Some(WorkerEvent::TextExported { path, result })
        }
    }
}

#[derive(Clone, Copy)]
struct PageSlot {
    parent_id: lopdf::ObjectId,
    kid_index: usize,
    page_id: lopdf::ObjectId,
}

fn page_slots(document: &LopdfDocument) -> Result<Vec<PageSlot>, String> {
    let root_id = document
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|error| format!("Could not find the page tree: {error}"))?;
    let mut slots = Vec::new();
    collect_page_slots(document, root_id, &mut slots, &mut HashSet::new(), 0)?;
    let page_ids = document.get_pages().into_values().collect::<Vec<_>>();
    let mut unique_pages = HashSet::new();
    if slots.iter().any(|slot| !unique_pages.insert(slot.page_id)) {
        return Err("The PDF page tree contains duplicate pages.".to_string());
    }
    if slots.len() != page_ids.len()
        || slots
            .iter()
            .map(|slot| slot.page_id)
            .ne(page_ids.iter().copied())
    {
        return Err("The PDF page tree could not be safely reordered.".to_string());
    }
    Ok(slots)
}

fn collect_page_slots(
    document: &LopdfDocument,
    parent_id: lopdf::ObjectId,
    slots: &mut Vec<PageSlot>,
    visited: &mut HashSet<lopdf::ObjectId>,
    depth: usize,
) -> Result<(), String> {
    if depth > 256 || !visited.insert(parent_id) {
        return Err("The PDF page tree is cyclic or too deeply nested.".to_string());
    }
    let kids = document
        .get_dictionary(parent_id)
        .and_then(|dictionary| dictionary.get(b"Kids"))
        .and_then(Object::as_array)
        .map_err(|error| format!("Could not read a page-tree node: {error}"))?
        .clone();
    for (kid_index, kid) in kids.iter().enumerate() {
        let page_id = kid
            .as_reference()
            .map_err(|error| format!("Could not read a page-tree entry: {error}"))?;
        let kind = document
            .get_dictionary(page_id)
            .and_then(Dictionary::type_name)
            .map_err(|error| format!("Could not inspect a page-tree entry: {error}"))?;
        match kind {
            "Page" => slots.push(PageSlot {
                parent_id,
                kid_index,
                page_id,
            }),
            "Pages" => collect_page_slots(document, page_id, slots, visited, depth + 1)?,
            _ => return Err("The PDF page tree contains an unsupported node.".to_string()),
        }
    }
    Ok(())
}

fn effective_page_attributes(
    document: &LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<Vec<(Vec<u8>, Object)>, String> {
    const INHERITABLE_KEYS: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];
    let page = document
        .get_dictionary(page_id)
        .map_err(|error| format!("Could not inspect page settings: {error}"))?
        .clone();
    let mut attributes = INHERITABLE_KEYS
        .iter()
        .filter_map(|key| {
            page.get(key)
                .ok()
                .map(|value| (key.to_vec(), value.clone()))
        })
        .collect::<Vec<_>>();
    let mut ancestor_id = page.get(b"Parent").and_then(Object::as_reference).ok();
    let mut visited = HashSet::new();
    while let Some(id) = ancestor_id {
        if !visited.insert(id) {
            return Err("The PDF page ancestry contains a cycle.".to_string());
        }
        let ancestor = document
            .get_dictionary(id)
            .map_err(|error| format!("Could not inspect inherited page settings: {error}"))?;
        for key in INHERITABLE_KEYS {
            if attributes
                .iter()
                .any(|(existing, _)| existing.as_slice() == key)
            {
                continue;
            }
            if let Ok(value) = ancestor.get(key) {
                attributes.push((key.to_vec(), value.clone()));
            }
        }
        ancestor_id = ancestor.get(b"Parent").and_then(Object::as_reference).ok();
    }
    Ok(attributes)
}

fn validate_page_ancestry(
    document: &LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<(), String> {
    let page = document
        .get_dictionary(page_id)
        .map_err(|error| format!("Could not inspect a page before moving it: {error}"))?;
    let mut ancestor_id = page.get(b"Parent").and_then(Object::as_reference).ok();
    let mut visited = HashSet::new();
    while let Some(id) = ancestor_id {
        if !visited.insert(id) {
            return Err("The PDF page ancestry contains a cycle.".to_string());
        }
        ancestor_id = document
            .get_dictionary(id)
            .map_err(|error| format!("Could not inspect inherited page settings: {error}"))?
            .get(b"Parent")
            .and_then(Object::as_reference)
            .ok();
    }
    Ok(())
}

fn preserve_inherited_page_attributes(
    document: &mut LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<(), String> {
    let attributes = effective_page_attributes(document, page_id)?;
    let page = document
        .get_dictionary_mut(page_id)
        .map_err(|error| format!("Could not prepare a page for moving: {error}"))?;
    for (key, value) in attributes {
        if !page.has(&key) {
            page.set(key, value);
        }
    }
    Ok(())
}

fn recount_page_tree(
    document: &mut LopdfDocument,
    parent_id: lopdf::ObjectId,
    visited: &mut HashSet<lopdf::ObjectId>,
    depth: usize,
) -> Result<usize, String> {
    if depth > 256 || !visited.insert(parent_id) {
        return Err("The PDF page tree is cyclic or too deeply nested.".to_string());
    }
    let kids = document
        .get_dictionary(parent_id)
        .and_then(|dictionary| dictionary.get(b"Kids"))
        .and_then(Object::as_array)
        .map_err(|error| format!("Could not update page counts: {error}"))?
        .clone();
    let mut count = 0usize;
    for kid in kids {
        let kid_id = kid
            .as_reference()
            .map_err(|error| format!("Could not update a page-tree entry: {error}"))?;
        let kind = document
            .get_dictionary(kid_id)
            .and_then(Dictionary::type_name)
            .map_err(|error| format!("Could not inspect a page-tree entry: {error}"))?;
        let child_count = match kind {
            "Page" => 1,
            "Pages" => recount_page_tree(document, kid_id, visited, depth + 1)?,
            _ => return Err("The PDF page tree contains an unsupported node.".to_string()),
        };
        count = count
            .checked_add(child_count)
            .ok_or_else(|| "The PDF has too many pages to update.".to_string())?;
    }
    let count_value =
        i64::try_from(count).map_err(|_| "The PDF has too many pages to update.".to_string())?;
    document
        .get_dictionary_mut(parent_id)
        .map_err(|error| format!("Could not update page counts: {error}"))?
        .set("Count", count_value);
    Ok(count)
}

fn insert_blank_page(document: &mut LopdfDocument, index: usize) -> Result<(), String> {
    let slots = page_slots(document)?;
    if index > slots.len() {
        return Err("That insertion position is outside the document.".to_string());
    }
    let Some(source) = slots
        .get(index.saturating_sub(1))
        .or_else(|| slots.first())
        .map(|slot| slot.page_id)
    else {
        return Err("A blank page needs an existing page size to copy.".to_string());
    };
    let attributes = effective_page_attributes(document, source)?;
    if !attributes
        .iter()
        .any(|(key, _)| key.as_slice() == b"MediaBox")
    {
        return Err("The source page has no usable page size.".to_string());
    }
    let root_id = document
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|error| format!("Could not find the page tree: {error}"))?;
    let (parent_id, kid_index) = if let Some(slot) = slots.get(index) {
        (slot.parent_id, slot.kid_index)
    } else {
        let last = slots
            .last()
            .ok_or_else(|| "A blank page needs an existing page to copy.".to_string())?;
        (last.parent_id, last.kid_index + 1)
    };
    let content_id = document.add_object(lopdf::Stream::new(Dictionary::new(), Vec::new()));
    let mut page = Dictionary::new();
    page.set("Type", "Page");
    page.set("Parent", Object::Reference(parent_id));
    page.set("Contents", Object::Reference(content_id));
    for (key, value) in attributes {
        page.set(key, value);
    }
    if !page.has(b"Resources") {
        page.set("Resources", Dictionary::new());
    }
    let page_id = document.add_object(Object::Dictionary(page));
    {
        let parent = document
            .get_dictionary_mut(parent_id)
            .map_err(|error| format!("Could not update the page tree: {error}"))?;
        let kids = parent
            .get_mut(b"Kids")
            .and_then(Object::as_array_mut)
            .map_err(|error| format!("Could not update the page tree: {error}"))?;
        if kid_index > kids.len() {
            return Err("The page-tree insertion position changed unexpectedly.".to_string());
        }
        kids.insert(kid_index, Object::Reference(page_id));
    }
    recount_page_tree(document, root_id, &mut HashSet::new(), 0)?;
    Ok(())
}

fn page_annotation_dictionaries(
    document: &LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<Vec<Dictionary>, String> {
    let page = document
        .get_dictionary(page_id)
        .map_err(|error| format!("Could not inspect page annotations: {error}"))?;
    let Some(annots) = page.get(b"Annots").ok() else {
        return Ok(Vec::new());
    };
    let entries = match annots {
        Object::Array(entries) => entries.clone(),
        Object::Reference(id) => document
            .get_object(*id)
            .and_then(Object::as_array)
            .map_err(|error| format!("Could not read page annotations: {error}"))?
            .clone(),
        _ => return Ok(Vec::new()),
    };
    Ok(entries
        .iter()
        .filter_map(|entry| match entry {
            Object::Reference(id) => document
                .get_object(*id)
                .and_then(Object::as_dict)
                .ok()
                .cloned(),
            Object::Dictionary(dictionary) => Some(dictionary.clone()),
            _ => None,
        })
        .filter(|dictionary| {
            dictionary.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Popup")
        })
        .collect())
}

fn duplicate_page(document: &mut LopdfDocument, index: usize) -> Result<usize, String> {
    let slots = page_slots(document)?;
    let slot = slots
        .get(index)
        .copied()
        .ok_or_else(|| "That page could not be found.".to_string())?;
    let root_id = document
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|error| format!("Could not find the page tree: {error}"))?;
    let source_annotations = page_annotation_dictionaries(document, slot.page_id)?;
    let mut duplicate = document
        .get_dictionary(slot.page_id)
        .map_err(|error| format!("Could not read the page to duplicate: {error}"))?
        .clone();
    duplicate.set("Parent", Object::Reference(slot.parent_id));
    duplicate.remove(b"Annots");
    duplicate.remove(b"StructParents");
    let duplicate_id = document.add_object(Object::Dictionary(duplicate));
    {
        let parent = document
            .get_dictionary_mut(slot.parent_id)
            .map_err(|error| format!("Could not update the page tree: {error}"))?;
        let kids = parent
            .get_mut(b"Kids")
            .and_then(Object::as_array_mut)
            .map_err(|error| format!("Could not update the page tree: {error}"))?;
        let insertion_index = slot.kid_index + 1;
        if insertion_index > kids.len() {
            return Err("The page-tree insertion position changed unexpectedly.".to_string());
        }
        kids.insert(insertion_index, Object::Reference(duplicate_id));
    }
    let mut cloned_annotations = Vec::with_capacity(source_annotations.len());
    for mut annotation in source_annotations {
        annotation.set("P", Object::Reference(duplicate_id));
        annotation.remove(b"StructParent");
        annotation.remove(b"NM");
        annotation.remove(b"Popup");
        annotation.remove(b"IRT");
        let annotation_id = document.add_object(Object::Dictionary(annotation));
        cloned_annotations.push(Object::Reference(annotation_id));
    }
    if !cloned_annotations.is_empty() {
        let annots_id = document.add_object(Object::Array(cloned_annotations));
        document
            .get_dictionary_mut(duplicate_id)
            .map_err(|error| format!("Could not attach annotations to the duplicate: {error}"))?
            .set("Annots", Object::Reference(annots_id));
    }
    recount_page_tree(document, root_id, &mut HashSet::new(), 0)?;
    Ok(index + 1)
}

fn reorder_pages(document: &mut LopdfDocument, from: usize, to: usize) -> Result<(), String> {
    let slots = page_slots(document)?;
    if from >= slots.len() || to >= slots.len() {
        return Err("That page position is outside the document.".to_string());
    }
    if from == to {
        return Ok(());
    }
    let mut page_ids = slots.iter().map(|slot| slot.page_id).collect::<Vec<_>>();
    let moved_page = page_ids.remove(from);
    page_ids.insert(to, moved_page);

    for page_id in page_ids.iter().copied() {
        validate_page_ancestry(document, page_id)?;
    }
    for page_id in page_ids.iter().copied() {
        preserve_inherited_page_attributes(document, page_id)?;
    }
    for (slot, page_id) in slots.iter().zip(page_ids) {
        let parent = document
            .get_dictionary_mut(slot.parent_id)
            .map_err(|error| format!("Could not update a page-tree node: {error}"))?;
        let kids = parent
            .get_mut(b"Kids")
            .and_then(Object::as_array_mut)
            .map_err(|error| format!("Could not update a page-tree node: {error}"))?;
        let entry = kids
            .get_mut(slot.kid_index)
            .ok_or_else(|| "The page-tree structure changed unexpectedly.".to_string())?;
        *entry = Object::Reference(page_id);
        document
            .get_dictionary_mut(page_id)
            .map_err(|error| format!("Could not update the moved page: {error}"))?
            .set("Parent", Object::Reference(slot.parent_id));
    }
    Ok(())
}

fn prepare_imported_pages(document: &mut LopdfDocument) -> Result<usize, String> {
    let catalog = document
        .catalog()
        .map_err(|error| format!("Could not read the imported PDF catalog: {error}"))?;
    if catalog.has(b"AcroForm") {
        return Err("PDFs with interactive forms cannot be combined yet.".to_string());
    }
    if catalog.has(b"Perms") {
        return Err(
            "Certified or signed PDFs cannot be combined without invalidating their signatures."
                .to_string(),
        );
    }
    let slots = page_slots(document)?;
    if slots.is_empty() {
        return Err("One of the selected PDFs has no pages.".to_string());
    }
    let page_ids = slots.iter().map(|slot| slot.page_id).collect::<Vec<_>>();
    for page_id in page_ids.iter().copied() {
        validate_page_ancestry(document, page_id)?;
    }
    for page_id in page_ids.iter().copied() {
        preserve_inherited_page_attributes(document, page_id)?;
        strip_page_structure_tags(document, page_id)?;
    }
    Ok(page_ids.len())
}

fn strip_page_structure_tags(
    document: &mut LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<(), String> {
    let indirect_annots_id = document
        .get_dictionary(page_id)
        .map_err(|error| format!("Could not inspect imported page: {error}"))?
        .get(b"Annots")
        .and_then(Object::as_reference)
        .ok();
    let mut annotation_ids = Vec::new();
    {
        let page = document
            .get_dictionary_mut(page_id)
            .map_err(|error| format!("Could not prepare an imported page: {error}"))?;
        page.remove(b"StructParents");
        if let Ok(Object::Array(annotations)) = page.get_mut(b"Annots") {
            for annotation in annotations {
                match annotation {
                    Object::Dictionary(dictionary) => {
                        dictionary.remove(b"StructParent");
                    }
                    Object::Reference(id) => annotation_ids.push(*id),
                    _ => {}
                }
            }
        }
    }
    if let Some(annots_id) = indirect_annots_id
        && let Ok(Object::Array(annotations)) = document.get_object_mut(annots_id)
    {
        for annotation in annotations {
            match annotation {
                Object::Dictionary(dictionary) => {
                    dictionary.remove(b"StructParent");
                }
                Object::Reference(id) => annotation_ids.push(*id),
                _ => {}
            }
        }
    }
    for annotation_id in annotation_ids {
        if let Ok(annotation) = document.get_dictionary_mut(annotation_id) {
            annotation.remove(b"StructParent");
        }
    }
    Ok(())
}

fn set_page_annotation_owners(
    document: &mut LopdfDocument,
    page_id: lopdf::ObjectId,
) -> Result<(), String> {
    let indirect_annots_id = document
        .get_dictionary(page_id)
        .map_err(|error| format!("Could not inspect page annotations: {error}"))?
        .get(b"Annots")
        .and_then(Object::as_reference)
        .ok();
    let mut annotation_ids = Vec::new();
    {
        let page = document
            .get_dictionary_mut(page_id)
            .map_err(|error| format!("Could not update page annotations: {error}"))?;
        if let Ok(Object::Array(annotations)) = page.get_mut(b"Annots") {
            for annotation in annotations {
                match annotation {
                    Object::Dictionary(dictionary) => {
                        dictionary.set("P", Object::Reference(page_id));
                    }
                    Object::Reference(id) => annotation_ids.push(*id),
                    _ => {}
                }
            }
        }
    }
    if let Some(annots_id) = indirect_annots_id
        && let Ok(Object::Array(annotations)) = document.get_object_mut(annots_id)
    {
        for annotation in annotations {
            match annotation {
                Object::Dictionary(dictionary) => {
                    dictionary.set("P", Object::Reference(page_id));
                }
                Object::Reference(id) => annotation_ids.push(*id),
                _ => {}
            }
        }
    }
    for annotation_id in annotation_ids {
        if let Ok(annotation) = document.get_dictionary_mut(annotation_id) {
            annotation.set("P", Object::Reference(page_id));
        }
    }
    Ok(())
}

fn append_pdf_pages(
    destination: &mut LopdfDocument,
    imported: &mut LopdfDocument,
) -> Result<usize, String> {
    let imported_page_count = page_slots(imported)?.len();
    if imported_page_count == 0 {
        return Err("The selected PDF has no pages.".to_string());
    }
    let destination_root = destination
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|error| format!("Could not find the destination page tree: {error}"))?;
    destination
        .get_dictionary(destination_root)
        .and_then(|dictionary| dictionary.get(b"Kids"))
        .and_then(Object::as_array)
        .map_err(|error| format!("Could not append to the destination page tree: {error}"))?;

    let last_id = destination
        .objects
        .keys()
        .map(|(object_id, _)| *object_id)
        .max()
        .unwrap_or(0);
    let starting_id = last_id
        .checked_add(1)
        .ok_or_else(|| "The destination PDF has no available object IDs.".to_string())?;
    imported.renumber_objects_with(starting_id);
    let imported_page_ids = imported.get_pages().into_values().collect::<Vec<_>>();
    if imported_page_ids.len() != imported_page_count {
        return Err("The imported PDF page tree changed unexpectedly.".to_string());
    }
    if imported
        .objects
        .keys()
        .any(|object_id| destination.objects.contains_key(object_id))
    {
        return Err("PDF object IDs conflicted while combining documents.".to_string());
    }
    destination
        .objects
        .extend(std::mem::take(&mut imported.objects));
    destination.max_id = destination
        .objects
        .keys()
        .map(|(object_id, _)| *object_id)
        .max()
        .unwrap_or(0);
    for page_id in imported_page_ids.iter().copied() {
        {
            let page = destination
                .get_dictionary_mut(page_id)
                .map_err(|error| format!("Could not attach an imported page: {error}"))?;
            page.set("Parent", Object::Reference(destination_root));
            page.remove(b"StructParents");
        }
        set_page_annotation_owners(destination, page_id)?;
    }
    {
        let root = destination
            .get_dictionary_mut(destination_root)
            .map_err(|error| format!("Could not update the destination page tree: {error}"))?;
        let kids = root
            .get_mut(b"Kids")
            .and_then(Object::as_array_mut)
            .map_err(|error| format!("Could not update the destination page tree: {error}"))?;
        kids.extend(imported_page_ids.into_iter().map(Object::Reference));
    }
    recount_page_tree(destination, destination_root, &mut HashSet::new(), 0)?;
    Ok(imported_page_count)
}

fn save_pdf_atomically(document: &mut LopdfDocument, path: &Path) -> Result<(), String> {
    let mut candidate = document.clone();
    atomic_replace_with(path, |writer| {
        candidate
            .save_to(writer)
            .map_err(|error| format!("Could not serialize the PDF: {error}"))
    })?;
    *document = candidate;
    Ok(())
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_replace_with(path, |writer| {
        writer
            .write_all(bytes)
            .map_err(|error| format!("Could not write {}: {error}", path.display()))
    })
}

fn export_document_text(document: &LopdfDocument, path: &Path) -> Result<(), String> {
    let page_count = document.get_pages().len();
    if page_count == 0 {
        return Err("This PDF does not contain any pages.".to_string());
    }
    atomic_replace_with(path, |writer| {
        for page in 1..=page_count {
            let page_number = u32::try_from(page)
                .map_err(|_| "This PDF has too many pages to export as text.".to_string())?;
            let text = document
                .extract_text(&[page_number])
                .map_err(|error| format!("Could not extract text from page {page}: {error}"))?;
            if page > 1 {
                writer
                    .write_all(b"\n\n")
                    .map_err(|error| format!("Could not write the page separator: {error}"))?;
            }
            writeln!(writer, "--- Page {page} ---")
                .map_err(|error| format!("Could not write the page heading: {error}"))?;
            writer
                .write_all(text.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .map_err(|error| format!("Could not write extracted page text: {error}"))?;
        }
        Ok(())
    })
}

fn atomic_replace_with(
    path: &Path,
    write_content: impl FnOnce(&mut BufWriter<File>) -> Result<(), String>,
) -> Result<(), String> {
    if path.is_dir() {
        return Err(format!(
            "The output path is a directory: {}",
            path.display()
        ));
    }
    let (temporary_path, file) = loop {
        let temporary_path = unique_sidecar_path(path, "tmp")?;
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)
        {
            Ok(file) => break (temporary_path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Could not create a temporary output beside {}: {error}",
                    path.display()
                ));
            }
        }
    };
    let write_result = {
        let mut writer = BufWriter::new(file);
        write_content(&mut writer)
            .and_then(|()| {
                writer
                    .flush()
                    .map_err(|error| format!("Could not flush the output file: {error}"))
            })
            .and_then(|()| {
                writer
                    .get_ref()
                    .sync_all()
                    .map_err(|error| format!("Could not sync the output file: {error}"))
            })
    };
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    if let Err(error) = replace_file(&temporary_path, path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

fn unique_sidecar_path(path: &Path, suffix: &str) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("The output path has no file name: {}", path.display()))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..128 {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut sidecar_name = file_name.to_os_string();
        sidecar_name.push(format!(
            ".acroforge-{}-{sequence}.{suffix}",
            std::process::id()
        ));
        let candidate = parent.join(sidecar_name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "Could not reserve a temporary output beside {}",
        path.display()
    ))
}

#[cfg(not(windows))]
fn replace_file(temporary_path: &Path, path: &Path) -> Result<(), String> {
    fs::rename(temporary_path, path)
        .map_err(|error| format!("Could not replace {}: {error}", path.display()))
}

#[cfg(windows)]
fn replace_file(temporary_path: &Path, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return fs::rename(temporary_path, path)
            .map_err(|error| format!("Could not move the saved PDF into place: {error}"));
    }
    let backup_path = unique_sidecar_path(path, "bak")?;
    fs::rename(path, &backup_path).map_err(|error| {
        format!(
            "Could not safely replace {}; the existing file was left untouched: {error}",
            path.display()
        )
    })?;
    match fs::rename(temporary_path, path) {
        Ok(()) => {
            let _ = fs::remove_file(backup_path);
            Ok(())
        }
        Err(error) => match fs::rename(&backup_path, path) {
            Ok(()) => Err(format!(
                "Could not install the saved PDF; the original file was restored: {error}"
            )),
            Err(restore_error) => Err(format!(
                "Could not install the saved PDF ({error}), and the original could not be restored ({restore_error}). Its backup is at {}",
                backup_path.display()
            )),
        },
    }
}

fn same_file_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    fs::canonicalize(left)
        .ok()
        .zip(fs::canonicalize(right).ok())
        .is_some_and(|(left, right)| left == right)
}

fn save_png(rendered: &RenderedPage, path: &Path) -> Result<(), String> {
    let mut rgba = Vec::with_capacity(rendered.pixels.len() * 4);
    for pixel in &rendered.pixels {
        rgba.push(((pixel >> 16) & 0xff) as u8);
        rgba.push(((pixel >> 8) & 0xff) as u8);
        rgba.push((pixel & 0xff) as u8);
        rgba.push(255);
    }
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(
            &rgba,
            rendered.width,
            rendered.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| format!("Could not encode the page image: {error}"))?;
    atomic_write_bytes(path, &encoded)
}

fn export_page_pdf(source: &LopdfDocument, page_index: usize, path: &Path) -> Result<(), String> {
    export_page_range_pdf(source, page_index, page_index, path)
}

fn export_page_range_pdf(
    source: &LopdfDocument,
    start_page: usize,
    end_page: usize,
    path: &Path,
) -> Result<(), String> {
    if source.is_encrypted() {
        return Err("Password-protected PDFs cannot be exported page by page yet.".to_string());
    }
    let catalog = source
        .catalog()
        .map_err(|error| format!("Could not read the PDF catalog: {error}"))?;
    if catalog.has(b"AcroForm") {
        return Err(
            "PDFs with interactive forms cannot be extracted page by page yet.".to_string(),
        );
    }
    if catalog.has(b"Perms") {
        return Err(
            "Certified or signed PDFs cannot be extracted without invalidating their signatures."
                .to_string(),
        );
    }
    let source_pages = source.get_pages();
    if start_page > end_page {
        return Err("The first page must be before or equal to the last page.".to_string());
    }
    if end_page >= source_pages.len() {
        return Err("The selected page range is outside the document.".to_string());
    }
    let first_page_number = (start_page + 1) as u32;
    let last_page_number = (end_page + 1) as u32;
    let selected_count = end_page - start_page + 1;
    let is_entire_document = selected_count == source_pages.len();
    let mut extracted = source.clone();
    let mut pages_to_remove = source_pages
        .keys()
        .copied()
        .filter(|page_number| *page_number < first_page_number || *page_number > last_page_number)
        .collect::<Vec<_>>();
    pages_to_remove.sort_unstable_by(|left, right| right.cmp(left));
    for page_number in pages_to_remove {
        extracted.delete_pages(&[page_number]);
    }
    if !is_entire_document {
        let catalog_id = extracted
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|error| format!("Could not find the PDF catalog: {error}"))?;
        let catalog = extracted
            .get_dictionary_mut(catalog_id)
            .map_err(|error| format!("Could not update the PDF catalog: {error}"))?;
        for key in [
            b"AA".as_slice(),
            b"Dests",
            b"Names",
            b"OpenAction",
            b"Outlines",
            b"PageLabels",
            b"StructTreeRoot",
            b"MarkInfo",
            b"Threads",
        ] {
            catalog.remove(key);
        }
    }
    for page_index in 0..selected_count {
        let extracted_page_id = page_id(&extracted, page_index)?;
        set_page_annotation_owners(&mut extracted, extracted_page_id)?;
    }
    extracted.prune_objects();
    if extracted.get_pages().len() != selected_count {
        return Err("The selected pages could not be isolated safely.".to_string());
    }
    parse_editable_pdf(&mut extracted)?;
    save_pdf_atomically(&mut extracted, path)
}

fn add_note(
    document: &mut LopdfDocument,
    page: usize,
    geometry: PageGeometry,
    x: f32,
    y: f32,
    contents: &str,
) -> Result<(), String> {
    let page_id = page_id(document, page)?;
    let anchor = inverse_transform(geometry.transform, x * geometry.width, y * geometry.height)?;
    let corner = inverse_transform(
        geometry.transform,
        (x + 0.045).min(1.0) * geometry.width,
        (y + 0.045).min(1.0) * geometry.height,
    )?;
    let rect = bounding_rect([anchor, corner, anchor, corner]);
    let mut annotation = base_annotation("Text", rect, contents);
    annotation.set("Name", "Comment");
    annotation.set("C", vec![1.into(), 0.78.into(), 0.26.into()]);
    annotation.set("Open", false);
    attach_annotation(document, page_id, annotation)
}

fn add_highlight(
    document: &mut LopdfDocument,
    page: usize,
    geometry: PageGeometry,
    rect: [f32; 4],
    contents: &str,
) -> Result<(), String> {
    let page_id = page_id(document, page)?;
    let [x0, y0, x1, y1] = rect;
    let points = [
        inverse_transform(
            geometry.transform,
            x0 * geometry.width,
            y0 * geometry.height,
        )?,
        inverse_transform(
            geometry.transform,
            x1 * geometry.width,
            y0 * geometry.height,
        )?,
        inverse_transform(
            geometry.transform,
            x0 * geometry.width,
            y1 * geometry.height,
        )?,
        inverse_transform(
            geometry.transform,
            x1 * geometry.width,
            y1 * geometry.height,
        )?,
    ];
    let mut annotation = base_annotation("Highlight", bounding_rect(points), contents);
    annotation.set(
        "QuadPoints",
        points
            .into_iter()
            .flat_map(|point| [Object::Real(point.0 as f32), Object::Real(point.1 as f32)])
            .collect::<Vec<_>>(),
    );
    annotation.set("C", vec![1.into(), 0.86.into(), 0.22.into()]);
    annotation.set("CA", 0.38);
    attach_annotation(document, page_id, annotation)
}

fn add_ink(
    document: &mut LopdfDocument,
    page: usize,
    geometry: PageGeometry,
    normalized_points: &[(f32, f32)],
) -> Result<(), String> {
    if normalized_points.len() < 2 {
        return Err("Draw a short stroke on the page before saving it.".to_string());
    }
    if normalized_points.len() > 4096 {
        return Err("That ink stroke contains too many points.".to_string());
    }
    if normalized_points.iter().any(|(x, y)| {
        !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(x) || !(0.0..=1.0).contains(y)
    }) {
        return Err("The ink stroke contains an invalid page position.".to_string());
    }
    let page_id = page_id(document, page)?;
    let points = normalized_points
        .iter()
        .map(|(x, y)| {
            inverse_transform(
                geometry.transform,
                *x * geometry.width,
                *y * geometry.height,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (start_x, start_y) = points[0];
    let mut operations = vec![
        Operation::new("q", vec![]),
        Operation::new(
            "RG",
            vec![Object::Real(0.16), Object::Real(0.32), Object::Real(0.9)],
        ),
        Operation::new("w", vec![Object::Real(2.4)]),
        Operation::new("J", vec![1.into()]),
        Operation::new("j", vec![1.into()]),
        Operation::new(
            "m",
            vec![Object::Real(start_x as f32), Object::Real(start_y as f32)],
        ),
    ];
    for (x, y) in points.into_iter().skip(1) {
        operations.push(Operation::new(
            "l",
            vec![Object::Real(x as f32), Object::Real(y as f32)],
        ));
    }
    operations.push(Operation::new("S", vec![]));
    operations.push(Operation::new("Q", vec![]));
    let content = Content { operations }
        .encode()
        .map_err(|error| format!("Could not encode the ink stroke: {error}"))?;
    document
        .add_page_contents(page_id, content)
        .map_err(|error| format!("Could not add the ink stroke to the page: {error}"))
}

fn add_signature(
    document: &mut LopdfDocument,
    page: usize,
    geometry: PageGeometry,
    x: f32,
    y: f32,
    name: &str,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Type a name before placing a signature.".to_string());
    }
    if name.chars().count() > 80 {
        return Err("A typed signature can contain at most 80 characters.".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err("A typed signature must fit on one line.".to_string());
    }
    if !x.is_finite()
        || !y.is_finite()
        || !geometry.width.is_finite()
        || !geometry.height.is_finite()
        || geometry.width <= 0.0
        || geometry.height <= 0.0
    {
        return Err("The page position is invalid.".to_string());
    }
    let (encoded_name, _, had_encoding_errors) = WINDOWS_1252.encode(name);
    if had_encoding_errors {
        return Err(
            "Typed signatures currently support Windows-1252 characters only. Use the pen tool for other scripts."
                .to_string(),
        );
    }
    let encoded_name = encoded_name.into_owned();
    let font_size = 26.0f32;
    let estimated_width = encoded_name.len() as f32 * font_size * 0.56;
    let available_width = (geometry.width - 24.0).max(12.0);
    let font_size =
        (font_size * (available_width / estimated_width.max(1.0)).min(1.0)).clamp(9.0, 26.0);
    let signature_width = (encoded_name.len() as f32 * font_size * 0.56).min(available_width);
    let visual_x =
        (x * geometry.width).clamp(12.0, (geometry.width - signature_width - 12.0).max(12.0));
    let visual_y = (y * geometry.height + font_size * 1.1).clamp(
        font_size * 1.1,
        (geometry.height - 10.0).max(font_size * 1.1),
    );
    let (pdf_x, pdf_y) = inverse_transform(geometry.transform, visual_x, visual_y)?;
    let [a, b, c, d, _, _] = geometry.transform;
    let determinant = a * d - b * c;
    if determinant.abs() < f64::EPSILON {
        return Err("The page has an invalid display transform.".to_string());
    }

    let page_id = page_id(document, page)?;
    let inherited_resources = effective_page_attributes(document, page_id)?
        .into_iter()
        .find(|(key, _)| key.as_slice() == b"Resources")
        .map(|(_, value)| value);
    let mut resources = match inherited_resources {
        Some(Object::Dictionary(dictionary)) => dictionary,
        Some(Object::Reference(id)) => document
            .get_dictionary(id)
            .map_err(|error| format!("Could not read page fonts: {error}"))?
            .clone(),
        Some(_) => return Err("The page contains unsupported resource data.".to_string()),
        None => Dictionary::new(),
    };
    let font_resources = resources.get(b"Font").ok().cloned();
    let mut fonts = match font_resources {
        Some(Object::Dictionary(dictionary)) => dictionary,
        Some(Object::Reference(id)) => document
            .get_dictionary(id)
            .map_err(|error| format!("Could not read page fonts: {error}"))?
            .clone(),
        Some(_) => return Err("The page contains unsupported font resources.".to_string()),
        None => Dictionary::new(),
    };
    let mut font_name = b"AFSig".to_vec();
    let mut suffix = 1usize;
    while fonts.has(&font_name) {
        font_name = format!("AFSig{suffix}").into_bytes();
        suffix += 1;
    }
    let mut font = Dictionary::new();
    font.set("Type", "Font");
    font.set("Subtype", "Type1");
    font.set("BaseFont", "Helvetica");
    font.set("Encoding", "WinAnsiEncoding");
    let font_id = document.add_object(Object::Dictionary(font));
    fonts.set(font_name.clone(), Object::Reference(font_id));
    resources.set("Font", Object::Dictionary(fonts));
    document
        .get_dictionary_mut(page_id)
        .map_err(|error| format!("Could not prepare the signature page: {error}"))?
        .set("Resources", Object::Dictionary(resources));

    let inverse_scale = 1.0 / determinant;
    let content = Content {
        operations: vec![
            Operation::new("q", vec![]),
            Operation::new("BT", vec![]),
            Operation::new(
                "rg",
                vec![Object::Real(0.16), Object::Real(0.32), Object::Real(0.9)],
            ),
            Operation::new("Tf", vec![Object::Name(font_name), Object::Real(font_size)]),
            Operation::new(
                "Tm",
                vec![
                    Object::Real((d * inverse_scale) as f32),
                    Object::Real((-b * inverse_scale) as f32),
                    Object::Real((c * inverse_scale) as f32),
                    Object::Real((-a * inverse_scale) as f32),
                    Object::Real(pdf_x as f32),
                    Object::Real(pdf_y as f32),
                ],
            ),
            Operation::new("Tj", vec![Object::string_literal(encoded_name)]),
            Operation::new("ET", vec![]),
            Operation::new("Q", vec![]),
        ],
    }
    .encode()
    .map_err(|error| format!("Could not encode the typed signature: {error}"))?;
    document
        .add_page_contents(page_id, content)
        .map_err(|error| format!("Could not place the typed signature: {error}"))
}

fn base_annotation(subtype: &str, rect: [f64; 4], contents: &str) -> Dictionary {
    let mut annotation = Dictionary::new();
    annotation.set("Type", "Annot");
    annotation.set("Subtype", subtype);
    annotation.set(
        "Rect",
        rect.into_iter()
            .map(|value| Object::Real(value as f32))
            .collect::<Vec<_>>(),
    );
    annotation.set("Contents", Object::string_literal(contents));
    annotation.set("T", Object::string_literal("Tervixa Forge"));
    annotation.set("F", 4);
    annotation
}

fn attach_annotation(
    document: &mut LopdfDocument,
    page_id: lopdf::ObjectId,
    annotation: Dictionary,
) -> Result<(), String> {
    let mut annotation = annotation;
    annotation.set("P", Object::Reference(page_id));
    let annotation_id = document.add_object(Object::Dictionary(annotation));
    let indirect_annots = {
        let page = document
            .get_object_mut(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|error| format!("Could not attach annotation: {error}"))?;
        match page.get_mut(b"Annots") {
            Ok(Object::Array(annotations)) => {
                annotations.push(Object::Reference(annotation_id));
                return Ok(());
            }
            Ok(Object::Reference(array_id)) => Some(*array_id),
            _ => None,
        }
    };
    if let Some(array_id) = indirect_annots
        && let Ok(Object::Array(annotations)) = document.get_object_mut(array_id)
    {
        annotations.push(Object::Reference(annotation_id));
        return Ok(());
    }
    let page = document
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|error| format!("Could not attach annotation: {error}"))?;
    page.set("Annots", vec![Object::Reference(annotation_id)]);
    Ok(())
}

fn page_id(document: &LopdfDocument, page: usize) -> Result<lopdf::ObjectId, String> {
    document
        .get_pages()
        .get(&((page + 1) as u32))
        .copied()
        .ok_or_else(|| "That page could not be found.".to_string())
}

fn inverse_transform(transform: [f64; 6], x: f32, y: f32) -> Result<(f64, f64), String> {
    let [a, b, c, d, e, f] = transform;
    let determinant = a * d - b * c;
    if determinant.abs() < f64::EPSILON {
        return Err("The page has an invalid display transform.".to_string());
    }
    let px = f64::from(x) - e;
    let py = f64::from(y) - f;
    Ok((
        (d * px - c * py) / determinant,
        (-b * px + a * py) / determinant,
    ))
}

fn bounding_rect(points: [(f64, f64); 4]) -> [f64; 4] {
    let mut x_min = f64::INFINITY;
    let mut y_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for (x, y) in points {
        x_min = x_min.min(x);
        y_min = y_min.min(y);
        x_max = x_max.max(x);
        y_max = y_max.max(y);
    }
    [x_min, y_min, x_max, y_max]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Object, Stream, dictionary};

    fn fixture_pdf() -> LopdfDocument {
        fixture_pdf_with_pages(1)
    }

    fn fixture_pdf_with_pages(page_count: usize) -> LopdfDocument {
        let mut document = LopdfDocument::with_version("1.5");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = document.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut page_ids = Vec::new();
        for page_number in 1..=page_count {
            let content = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 20.into()]),
                    Operation::new("Td", vec![72.into(), 700.into()]),
                    Operation::new(
                        "Tj",
                        vec![Object::string_literal(format!(
                            "AcroForge sample document page {page_number}"
                        ))],
                    ),
                    Operation::new("ET", vec![]),
                ],
            };
            let content_id = document.add_object(Stream::new(
                Dictionary::new(),
                content.encode().expect("sample page content should encode"),
            ));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "Contents" => content_id,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            page_ids.push(Object::Reference(page_id));
        }
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids,
                "Count" => page_count as i64,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        document
    }

    fn fixture_pdf_with_nested_pages() -> LopdfDocument {
        let mut document = fixture_pdf_with_pages(3);
        let root_id = document
            .catalog()
            .and_then(|catalog| catalog.get(b"Pages"))
            .and_then(Object::as_reference)
            .expect("fixture should have a page-tree root");
        let page_ids = document.get_pages().into_values().collect::<Vec<_>>();
        let (resources, media_box) = {
            let first_page = document.get_dictionary(page_ids[0]).unwrap();
            (
                first_page.get(b"Resources").unwrap().clone(),
                first_page.get(b"MediaBox").unwrap().clone(),
            )
        };
        let nested_id = document.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => root_id,
            "Kids" => vec![Object::Reference(page_ids[0]), Object::Reference(page_ids[1])],
            "Count" => 2,
        });
        {
            let root = document.get_dictionary_mut(root_id).unwrap();
            root.set(
                "Kids",
                vec![Object::Reference(nested_id), Object::Reference(page_ids[2])],
            );
            root.set("Count", 3);
            root.set("Resources", resources);
            root.set("MediaBox", media_box);
        }
        for (index, page_id) in page_ids.into_iter().enumerate() {
            let page = document.get_dictionary_mut(page_id).unwrap();
            page.remove(b"Resources");
            page.remove(b"MediaBox");
            page.set(
                "Parent",
                Object::Reference(if index < 2 { nested_id } else { root_id }),
            );
        }
        document
    }

    fn fixture_pdf_with_rotation(rotation: i64) -> LopdfDocument {
        let mut document = fixture_pdf();
        let page_id = document.get_pages().get(&1).copied().unwrap();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", rotation);
        document
    }

    fn fixture_pdf_with_bookmarks() -> LopdfDocument {
        let mut document = fixture_pdf_with_pages(3);
        let page_ids = document.get_pages().values().copied().collect::<Vec<_>>();
        let chapter_id = document.new_object_id();
        let section_id = document.new_object_id();
        let chapter_two_id = document.new_object_id();
        let appendix_id = document.new_object_id();

        document.objects.insert(
            chapter_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal("Chapter 1".to_string()),
                "Dest" => vec![Object::Reference(page_ids[0]), Object::Name(b"Fit".to_vec())],
                "First" => Object::Reference(section_id),
                "Next" => Object::Reference(chapter_two_id),
            }),
        );
        document.objects.insert(
            section_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal("Overview".to_string()),
                "Dest" => vec![Object::Reference(page_ids[1]), Object::Name(b"Fit".to_vec())],
            }),
        );
        document.objects.insert(
            chapter_two_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal("Chapter 2".to_string()),
                "A" => dictionary! {
                    "S" => "GoTo",
                    "D" => Object::Name(b"chapter-two".to_vec()),
                },
                "Next" => Object::Reference(appendix_id),
            }),
        );
        let mut unicode_title = vec![0xfe, 0xff];
        unicode_title.extend("Appendix Ω".encode_utf16().flat_map(u16::to_be_bytes));
        document.objects.insert(
            appendix_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::String(unicode_title, lopdf::StringFormat::Hexadecimal),
                "A" => dictionary! {
                    "S" => "GoTo",
                    "D" => Object::Name(b"appendix".to_vec()),
                },
            }),
        );
        let outline_root_id = document.add_object(dictionary! {
            "Type" => "Outlines",
            "First" => Object::Reference(chapter_id),
            "Last" => Object::Reference(appendix_id),
            "Count" => 4,
        });
        let named_destinations_id = document.add_object(dictionary! {
            "chapter-two" => vec![Object::Reference(page_ids[1]), Object::Name(b"Fit".to_vec())],
        });
        let name_tree_id = document.add_object(dictionary! {
            "Names" => vec![
                Object::string_literal("appendix".to_string()),
                Object::Array(vec![
                    Object::Reference(page_ids[2]),
                    Object::Name(b"Fit".to_vec()),
                ]),
            ],
        });
        document
            .catalog_mut()
            .unwrap()
            .set("Outlines", outline_root_id);
        document
            .catalog_mut()
            .unwrap()
            .set("Dests", named_destinations_id);
        document
            .catalog_mut()
            .unwrap()
            .set("Names", dictionary! { "Dests" => name_tree_id });
        document
    }

    fn runtime_from_document(mut editable: LopdfDocument) -> RuntimeDocument {
        let mut bytes = Vec::new();
        editable
            .save_to(&mut bytes)
            .expect("fixture PDF should save");
        let pdf = Pdf::new(bytes).expect("Hayro should parse the fixture");
        let pages = page_geometry(&pdf);
        let bookmarks = extract_bookmarks(&editable);
        RuntimeDocument {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            pages,
            pdf,
            editable: Some(editable),
            requires_save_as: false,
            bookmarks,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            revision: 0,
            saved_revision: 0,
            revision_clock: 0,
        }
    }

    fn open_fixture() -> RuntimeDocument {
        runtime_from_document(fixture_pdf())
    }

    fn rc4(key: &[u8], input: &[u8]) -> Vec<u8> {
        let mut state: Vec<u8> = (0..=u8::MAX).collect();
        let mut j = 0usize;
        for i in 0..state.len() {
            j = (j + usize::from(state[i]) + usize::from(key[i % key.len()])) & 0xff;
            state.swap(i, j);
        }
        let (mut i, mut j) = (0usize, 0usize);
        input
            .iter()
            .map(|byte| {
                i = (i + 1) & 0xff;
                j = (j + usize::from(state[i])) & 0xff;
                state.swap(i, j);
                let key_byte = state[(usize::from(state[i]) + usize::from(state[j])) & 0xff];
                *byte ^ key_byte
            })
            .collect()
    }

    fn encrypted_fixture_pdf(password: &str) -> Vec<u8> {
        const PASSWORD_PADDING: [u8; 32] = [
            0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA,
            0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE,
            0x64, 0x53, 0x69, 0x7A,
        ];
        let mut document = fixture_pdf();
        let encryption_id = document.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
            "O" => Object::String(vec![0; 32], lopdf::StringFormat::Hexadecimal),
            "U" => Object::String(vec![0; 32], lopdf::StringFormat::Hexadecimal),
            "P" => -4,
        });
        let file_id = b"acroforge-test-id".to_vec();
        document.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String(file_id.clone(), lopdf::StringFormat::Hexadecimal),
                Object::String(file_id, lopdf::StringFormat::Hexadecimal),
            ]),
        );
        document.trailer.set("Encrypt", encryption_id);
        let key = lopdf::encryption::get_encryption_key(&document, password, false)
            .expect("fixture encryption key should be derivable");
        if let Object::Dictionary(dictionary) = document.objects.get_mut(&encryption_id).unwrap() {
            dictionary.set(
                "U",
                Object::String(
                    rc4(&key, &PASSWORD_PADDING),
                    lopdf::StringFormat::Hexadecimal,
                ),
            );
        }
        for (object_id, object) in &mut document.objects {
            if *object_id == encryption_id
                || !matches!(object, Object::String(..) | Object::Stream(..))
            {
                continue;
            }
            let ciphertext = lopdf::encryption::decrypt_object(&key, *object_id, object)
                .expect("fixture string or stream should encrypt");
            match object {
                Object::String(content, _) => *content = ciphertext,
                Object::Stream(stream) => stream.set_content(ciphertext),
                _ => unreachable!(),
            }
        }
        let mut bytes = Vec::new();
        document
            .save_to(&mut bytes)
            .expect("encrypted fixture should save");
        bytes
    }

    #[test]
    fn legacy_encrypted_pdfs_prompt_for_password_and_open_after_decryption() {
        let path = std::env::temp_dir().join(format!(
            "acroforge-encrypted-open-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, encrypted_fixture_pdf("secret"))
            .expect("encrypted fixture should be written");

        assert!(matches!(
            open_document(path.clone(), None),
            Err(OpenDocumentError::PasswordRequired)
        ));
        assert!(matches!(
            open_document(path.clone(), Some("wrong")),
            Err(OpenDocumentError::PasswordRejected)
        ));
        let opened = open_document(path.clone(), Some("secret"))
            .expect("the correct password should open the fixture");
        assert_eq!(opened.pages.len(), 1);
        assert!(
            opened
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap()
                .contains("AcroForge sample document page 1")
        );
        assert!(opened.requires_save_as);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_passwords_use_windows_1252_and_reject_unrepresentable_characters() {
        assert_eq!(legacy_password_bytes("café").unwrap(), b"caf\xe9");
        assert!(legacy_password_bytes("🔒").is_err());
    }

    #[test]
    fn extracts_nested_bookmarks_and_resolves_named_destinations() {
        let bookmarks = extract_bookmarks(&fixture_pdf_with_bookmarks());
        assert_eq!(
            bookmarks,
            vec![
                Bookmark {
                    title: "Chapter 1".to_string(),
                    page: 0,
                    depth: 0,
                },
                Bookmark {
                    title: "Overview".to_string(),
                    page: 1,
                    depth: 1,
                },
                Bookmark {
                    title: "Chapter 2".to_string(),
                    page: 1,
                    depth: 0,
                },
                Bookmark {
                    title: "Appendix Ω".to_string(),
                    page: 2,
                    depth: 0,
                },
            ]
        );
    }

    #[test]
    fn cyclic_bookmark_chains_are_bounded_and_do_not_duplicate_entries() {
        let mut document = fixture_pdf();
        let page_id = document.get_pages().get(&1).copied().unwrap();
        let item_id = document.new_object_id();
        document.objects.insert(
            item_id,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal("Safe entry".to_string()),
                "Dest" => vec![Object::Reference(page_id), Object::Name(b"Fit".to_vec())],
                "First" => Object::Reference(item_id),
                "Next" => Object::Reference(item_id),
            }),
        );
        let root_id = document.add_object(dictionary! {
            "Type" => "Outlines",
            "First" => Object::Reference(item_id),
        });
        document.catalog_mut().unwrap().set("Outlines", root_id);

        assert_eq!(
            extract_bookmarks(&document),
            vec![Bookmark {
                title: "Safe entry".to_string(),
                page: 0,
                depth: 0,
            }]
        );
    }

    #[test]
    fn bookmarks_follow_page_reordering_and_undo() {
        let mut documents = HashMap::new();
        documents.insert(73, runtime_from_document(fixture_pdf_with_bookmarks()));

        let event = handle_command(
            WorkerCommand::MovePage {
                id: 73,
                from: 0,
                to: 2,
            },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::PageMoved {
            result: Ok(info), ..
        } = event
        else {
            panic!("expected the page move and updated bookmark state");
        };
        assert_eq!(
            info.bookmarks
                .iter()
                .map(|bookmark| bookmark.page)
                .collect::<Vec<_>>(),
            vec![2, 0, 0, 1]
        );

        let event = handle_command(WorkerCommand::Undo { id: 73 }, &mut documents).unwrap();
        let WorkerEvent::Edited {
            result: Ok(info), ..
        } = event
        else {
            panic!("expected undo to restore the bookmark destinations");
        };
        assert_eq!(
            info.bookmarks
                .iter()
                .map(|bookmark| bookmark.page)
                .collect::<Vec<_>>(),
            vec![0, 1, 1, 2]
        );
    }

    #[test]
    fn failed_edit_transactions_leave_the_open_document_unchanged() {
        let mut document = runtime_from_document(fixture_pdf_with_pages(2));
        let original_text = document
            .editable
            .as_ref()
            .unwrap()
            .extract_text(&[1])
            .unwrap();

        let operation_error = document.edit_transaction(|editable| {
            insert_blank_page(editable, 1)?;
            Err::<(), _>("simulated failure after a partial mutation".to_string())
        });
        assert!(operation_error.is_err());
        assert_eq!(document.pages.len(), 2);
        assert_eq!(
            document
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap(),
            original_text
        );

        let refresh_error = document.edit_transaction(|editable| {
            let root_id = editable
                .catalog()
                .and_then(|catalog| catalog.get(b"Pages"))
                .and_then(Object::as_reference)
                .map_err(|error| format!("Could not find page tree: {error}"))?;
            let root = editable
                .get_dictionary_mut(root_id)
                .map_err(|error| format!("Could not update page tree: {error}"))?;
            root.set("Kids", Vec::<Object>::new());
            root.set("Count", 0);
            Ok(())
        });
        assert!(refresh_error.is_err());
        assert_eq!(document.pages.len(), 2);
        assert_eq!(
            document
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap(),
            original_text
        );
    }

    #[test]
    fn edit_history_restores_changes_and_discards_stale_redo_steps() {
        let mut document = runtime_from_document(fixture_pdf_with_pages(2));
        assert!(!document.info().can_undo);
        assert!(!document.info().can_redo);
        assert!(!document.info().dirty);

        let (_, info) = document
            .edit_transaction(|editable| {
                insert_blank_page(editable, 1)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(info.page_count, 3);
        assert!(info.can_undo);
        assert!(!info.can_redo);
        assert!(info.dirty);

        let info = document.undo().unwrap();
        assert_eq!(info.page_count, 2);
        assert!(!info.can_undo);
        assert!(info.can_redo);
        assert!(!info.dirty);

        let info = document.redo().unwrap();
        assert_eq!(info.page_count, 3);
        assert!(info.can_undo);
        assert!(!info.can_redo);
        assert!(info.dirty);

        let info = document.undo().unwrap();
        assert_eq!(info.page_count, 2);
        assert!(!info.dirty);
        let geometry = document.pages[0];
        let (_, info) = document
            .edit_transaction(|editable| {
                add_note(editable, 0, geometry, 0.25, 0.25, "A fresh change")?;
                Ok(())
            })
            .unwrap();
        assert!(info.can_undo);
        assert!(!info.can_redo);
    }

    #[test]
    fn saving_and_redoing_track_the_saved_revision() {
        let mut documents = HashMap::new();
        documents.insert(59, open_fixture());
        let edit = handle_command(
            WorkerCommand::AddNote {
                id: 59,
                page: 0,
                x: 0.25,
                y: 0.3,
                contents: "Saved state".to_string(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(edit, WorkerEvent::Edited { result: Ok(_), .. }));
        assert!(documents.get(&59).unwrap().info().dirty);

        let path = std::env::temp_dir().join(format!(
            "acroforge-history-save-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let saved = handle_command(
            WorkerCommand::Save {
                id: 59,
                path: path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(saved, WorkerEvent::Saved { result: Ok(()), .. }));
        assert!(!documents.get(&59).unwrap().info().dirty);

        let undone = handle_command(WorkerCommand::Undo { id: 59 }, &mut documents).unwrap();
        let WorkerEvent::Edited {
            result: Ok(info), ..
        } = undone
        else {
            panic!("undo should return the restored document state");
        };
        assert!(info.dirty);
        let redone = handle_command(WorkerCommand::Redo { id: 59 }, &mut documents).unwrap();
        let WorkerEvent::Edited {
            result: Ok(info), ..
        } = redone
        else {
            panic!("redo should return the restored document state");
        };
        assert!(!info.dirty);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn edit_history_is_bounded_to_ten_snapshots() {
        let mut document = open_fixture();
        let geometry = document.pages[0];
        for revision in 0..=MAX_HISTORY_STEPS {
            document
                .edit_transaction(|editable| {
                    add_note(
                        editable,
                        0,
                        geometry,
                        0.2,
                        0.2,
                        &format!("Revision {revision}"),
                    )?;
                    Ok(())
                })
                .unwrap();
        }

        assert_eq!(document.undo_stack.len(), MAX_HISTORY_STEPS);
        for _ in 0..MAX_HISTORY_STEPS {
            document.undo().unwrap();
        }
        assert!(!document.info().can_undo);
        let page_id = page_id(document.editable.as_ref().unwrap(), 0).unwrap();
        let annotations = document
            .editable
            .as_ref()
            .unwrap()
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(annotations.len(), 1);
    }

    #[test]
    fn typed_signature_stays_horizontal_on_rotated_pages() {
        for rotation in [90, 180, 270] {
            let mut document = runtime_from_document(fixture_pdf_with_rotation(rotation));
            let geometry = document.pages[0];
            assert_eq!(geometry.rotation, rotation as i32);
            let before = document.render_page(0, 0.45).unwrap();
            let (_, info) = document
                .edit_transaction(|editable| {
                    add_signature(editable, 0, geometry, 0.3, 0.58, "Ada Lovelace")?;
                    Ok(())
                })
                .unwrap();
            assert!(info.can_undo);
            let after = document.render_page(0, 0.45).unwrap();
            assert_eq!((before.width, before.height), (after.width, after.height));

            let mut min_x = after.width;
            let mut max_x = 0;
            let mut min_y = after.height;
            let mut max_y = 0;
            let mut changed_pixels = 0;
            for (index, (old, new)) in before.pixels.iter().zip(&after.pixels).enumerate() {
                if old != new {
                    let x = index as u32 % after.width;
                    let y = index as u32 / after.width;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    changed_pixels += 1;
                }
            }
            let changed_width = max_x.saturating_sub(min_x) + 1;
            let changed_height = max_y.saturating_sub(min_y) + 1;
            assert!(changed_pixels > 20, "no visible signature at {rotation}°");
            assert!(
                changed_width > changed_height * 2,
                "signature should remain horizontal at {rotation}°; changed bounds: {changed_width}×{changed_height}"
            );
            let text = document
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap();
            assert!(text.contains("Ada Lovelace"));
        }
    }

    #[test]
    fn typed_signature_is_visible_and_preserves_inherited_page_resources() {
        let mut document = runtime_from_document(fixture_pdf_with_nested_pages());
        let before = document.render_page(0, 0.5).unwrap();
        let geometry = document.pages[0];
        let (_, info) = document
            .edit_transaction(|editable| {
                add_signature(editable, 0, geometry, 0.24, 0.52, "Zoë Brontë")?;
                Ok(())
            })
            .unwrap();
        assert!(info.can_undo);
        let after = document.render_page(0, 0.5).unwrap();
        assert_ne!(before.pixels, after.pixels);
        let text = document
            .editable
            .as_ref()
            .unwrap()
            .extract_text(&[1])
            .unwrap();
        assert!(
            text.contains("Zoë Brontë"),
            "unexpected extracted text: {text:?}"
        );

        let page_id = page_id(document.editable.as_ref().unwrap(), 0).unwrap();
        let resources = document
            .editable
            .as_ref()
            .unwrap()
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap();
        let fonts = resources.get(b"Font").unwrap().as_dict().unwrap();
        assert!(fonts.has(b"F1"));
        assert!(fonts.has(b"AFSig"));
    }

    #[test]
    fn unsupported_signature_characters_fail_without_mutating_the_document() {
        let mut document = open_fixture();
        let original_text = document
            .editable
            .as_ref()
            .unwrap()
            .extract_text(&[1])
            .unwrap();
        let geometry = document.pages[0];
        let result = document.edit_transaction(|editable| {
            add_signature(editable, 0, geometry, 0.2, 0.5, "AcroForge \u{1f680}")?;
            Ok(())
        });
        assert!(result.is_err());
        assert!(!document.info().can_undo);
        assert_eq!(
            document
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap(),
            original_text
        );
    }

    #[test]
    fn parses_and_renders_a_real_pdf_page() {
        let document = open_fixture();
        assert_eq!(document.pages.len(), 1);
        let rendered = document.render_page(0, 0.5).unwrap();
        assert!(rendered.width > 250);
        assert!(rendered.height > 350);
        assert_eq!(
            rendered.pixels.len(),
            (rendered.width * rendered.height) as usize
        );
        assert!(rendered.pixels.iter().any(|pixel| *pixel != 0x00ff_ffff));
    }

    #[test]
    fn document_edits_rotate_delete_and_refresh_render_geometry() {
        let mut documents = HashMap::new();
        documents.insert(7, runtime_from_document(fixture_pdf_with_pages(2)));
        let rotated = handle_command(
            WorkerCommand::RotatePage {
                id: 7,
                page: 0,
                degrees: 90,
            },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::Edited {
            result: Ok(info), ..
        } = rotated
        else {
            panic!("rotating a page should produce updated document metadata");
        };
        assert_eq!(info.pages[0].rotation, 90);
        assert_eq!((info.pages[0].width, info.pages[0].height), (792.0, 612.0));

        let deleted =
            handle_command(WorkerCommand::DeletePage { id: 7, page: 1 }, &mut documents).unwrap();
        let WorkerEvent::PageDeleted {
            page: 1,
            result: Ok(info),
            ..
        } = deleted
        else {
            panic!("deleting a page should produce updated document metadata");
        };
        assert_eq!(info.page_count, 1);
        let remaining = documents.get(&7).unwrap();
        assert_eq!(remaining.pdf.pages().len(), 1);
        let text = remaining
            .editable
            .as_ref()
            .unwrap()
            .extract_text(&[1])
            .unwrap();
        assert!(text.contains("page 1"));
    }

    #[test]
    fn page_reordering_preserves_nested_tree_inheritance_and_content() {
        let mut documents = HashMap::new();
        documents.insert(17, runtime_from_document(fixture_pdf_with_nested_pages()));

        let invalid = handle_command(
            WorkerCommand::MovePage {
                id: 17,
                from: 0,
                to: 3,
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            invalid,
            WorkerEvent::PageMoved { result: Err(_), .. }
        ));

        let moved = handle_command(
            WorkerCommand::MovePage {
                id: 17,
                from: 0,
                to: 2,
            },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::PageMoved {
            from: 0,
            to: 2,
            result: Ok(info),
            ..
        } = moved
        else {
            panic!("moving a page should return refreshed document metadata");
        };
        assert_eq!(info.page_count, 3);
        assert_eq!(info.pages.len(), 3);
        let document = documents.get(&17).unwrap();
        let editable = document.editable.as_ref().unwrap();
        assert!(editable.extract_text(&[1]).unwrap().contains("page 2"));
        assert!(editable.extract_text(&[2]).unwrap().contains("page 3"));
        assert!(editable.extract_text(&[3]).unwrap().contains("page 1"));
        assert!(document.render_page(0, 0.5).is_ok());
    }

    #[test]
    fn blank_page_insertion_uses_inherited_settings_and_updates_page_tree_counts() {
        let mut documents = HashMap::new();
        documents.insert(18, runtime_from_document(fixture_pdf_with_nested_pages()));

        let invalid = handle_command(
            WorkerCommand::InsertBlankPage { id: 18, index: 4 },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            invalid,
            WorkerEvent::PageInserted { result: Err(_), .. }
        ));
        assert_eq!(documents.get(&18).unwrap().pages.len(), 3);

        let inserted = handle_command(
            WorkerCommand::InsertBlankPage { id: 18, index: 1 },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::PageInserted {
            index: 1,
            result: Ok(info),
            ..
        } = inserted
        else {
            panic!("inserting a page should return refreshed document metadata");
        };
        assert_eq!(info.page_count, 4);
        assert_eq!((info.pages[1].width, info.pages[1].height), (612.0, 792.0));
        let document = documents.get(&18).unwrap();
        let editable = document.editable.as_ref().unwrap();
        assert!(editable.extract_text(&[1]).unwrap().contains("page 1"));
        assert!(editable.extract_text(&[2]).unwrap().trim().is_empty());
        assert!(editable.extract_text(&[3]).unwrap().contains("page 2"));
        assert!(editable.extract_text(&[4]).unwrap().contains("page 3"));
        assert_eq!(editable.get_pages().len(), 4);
        assert!(document.render_page(1, 0.5).is_ok());
    }

    #[test]
    fn duplicate_page_copies_content_without_sharing_annotations() {
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut editable = fixture_pdf_with_nested_pages();
        add_note(&mut editable, 0, geometry, 0.2, 0.2, "Original comment").unwrap();
        let mut documents = HashMap::new();
        documents.insert(19, runtime_from_document(editable));

        let event = handle_command(
            WorkerCommand::DuplicatePage { id: 19, page: 0 },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::PageInserted {
            index: 1,
            result: Ok(info),
            ..
        } = event
        else {
            panic!("duplicating a page should return refreshed document metadata");
        };
        assert_eq!(info.page_count, 4);
        let document = documents.get(&19).unwrap();
        let editable = document.editable.as_ref().unwrap();
        assert!(editable.extract_text(&[1]).unwrap().contains("page 1"));
        assert!(editable.extract_text(&[2]).unwrap().contains("page 1"));
        assert!(editable.extract_text(&[3]).unwrap().contains("page 2"));
        let duplicate_id = page_id(editable, 1).unwrap();
        let duplicate = editable
            .get_object(duplicate_id)
            .unwrap()
            .as_dict()
            .unwrap();
        let cloned_annots_id = duplicate.get(b"Annots").unwrap().as_reference().unwrap();
        let cloned_annots = editable
            .get_object(cloned_annots_id)
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(cloned_annots.len(), 1);
        let cloned_annotation_id = cloned_annots[0].as_reference().unwrap();
        let cloned_annotation = editable
            .get_object(cloned_annotation_id)
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            cloned_annotation.get(b"P").unwrap().as_reference().unwrap(),
            duplicate_id
        );
        assert!(document.render_page(1, 0.5).is_ok());
    }

    #[test]
    fn exporting_a_single_page_keeps_its_content_and_annotations() {
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut source = fixture_pdf_with_nested_pages();
        add_note(&mut source, 1, geometry, 0.2, 0.25, "Page two note").unwrap();
        let path = std::env::temp_dir().join(format!(
            "acroforge-export-page-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        export_page_pdf(&source, 1, &path).unwrap();

        let exported = LopdfDocument::load(&path).unwrap();
        assert_eq!(exported.get_pages().len(), 1);
        let text = exported.extract_text(&[1]).unwrap();
        assert!(text.contains("page 2"));
        assert!(!text.contains("page 1"));
        let page_id = page_id(&exported, 0).unwrap();
        let annotations = exported
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(annotations.len(), 1);
        let annotation = exported
            .get_object(annotations[0].as_reference().unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            annotation.get(b"P").unwrap().as_reference().unwrap(),
            page_id
        );
        let parsed = Pdf::new(fs::read(&path).unwrap()).unwrap();
        assert_eq!(parsed.pages().len(), 1);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn exporting_a_page_range_preserves_order_content_and_annotation_owners() {
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut source = fixture_pdf_with_nested_pages();
        add_note(&mut source, 1, geometry, 0.2, 0.25, "Page two note").unwrap();
        let path = std::env::temp_dir().join(format!(
            "acroforge-export-range-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        export_page_range_pdf(&source, 1, 2, &path).unwrap();

        let exported = LopdfDocument::load(&path).unwrap();
        assert_eq!(exported.get_pages().len(), 2);
        assert!(exported.extract_text(&[1]).unwrap().contains("page 2"));
        assert!(exported.extract_text(&[2]).unwrap().contains("page 3"));
        let retained_page_id = page_id(&exported, 0).unwrap();
        let annotations = exported
            .get_dictionary(retained_page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let annotation = exported
            .get_object(annotations[0].as_reference().unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            annotation.get(b"P").unwrap().as_reference().unwrap(),
            retained_page_id
        );
        assert!(Pdf::new(fs::read(&path).unwrap()).unwrap().pages().len() == 2);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn page_range_export_rejects_reversed_and_out_of_bounds_ranges() {
        let source = fixture_pdf_with_pages(3);
        let path = std::env::temp_dir().join("acroforge-invalid-range.pdf");
        assert!(export_page_range_pdf(&source, 2, 1, &path).is_err());
        assert!(export_page_range_pdf(&source, 0, 3, &path).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn atomic_exports_preserve_existing_files_when_writing_fails() {
        let path = std::env::temp_dir().join(format!(
            "acroforge-atomic-write-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, b"original content").unwrap();
        let result = atomic_replace_with(&path, |_| Err("simulated write error".to_string()));
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original content");

        atomic_write_bytes(&path, b"replacement content").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement content");
        let event = handle_command(
            WorkerCommand::ExportText {
                text: "Extracted PDF text".to_string(),
                path: path.clone(),
            },
            &mut HashMap::new(),
        )
        .unwrap();
        assert!(matches!(
            event,
            WorkerEvent::TextExported { result: Ok(()), .. }
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), "Extracted PDF text");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn all_page_text_export_preserves_page_order_and_protects_the_source() {
        let path = std::env::temp_dir().join(format!(
            "acroforge-all-text-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut documents = HashMap::new();
        documents.insert(74, runtime_from_document(fixture_pdf_with_pages(2)));

        let event = handle_command(
            WorkerCommand::ExportDocumentText {
                id: 74,
                path: path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            event,
            WorkerEvent::TextExported { result: Ok(()), .. }
        ));
        let text = fs::read_to_string(&path).unwrap();
        let first_page = text.find("--- Page 1 ---").unwrap();
        let second_page = text.find("--- Page 2 ---").unwrap();
        assert!(first_page < second_page);
        assert!(text.contains("page 1"));
        assert!(text.contains("page 2"));

        let refused = handle_command(
            WorkerCommand::ExportDocumentText {
                id: 74,
                path: PathBuf::from("sample.pdf"),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            refused,
            WorkerEvent::TextExported { result: Err(_), .. }
        ));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn decrypted_protected_pdf_requires_a_new_path_until_saved_as() {
        let mut protected = open_fixture();
        protected.requires_save_as = true;
        let original_path = protected.path.clone();
        let mut documents = HashMap::new();
        documents.insert(99, protected);

        let refused = handle_command(
            WorkerCommand::Save {
                id: 99,
                path: original_path,
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(refused, WorkerEvent::Saved { result: Err(_), .. }));
        assert!(documents.get(&99).unwrap().info().requires_save_as);

        let copy_path = std::env::temp_dir().join(format!(
            "acroforge-decrypted-copy-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let saved = handle_command(
            WorkerCommand::Save {
                id: 99,
                path: copy_path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(saved, WorkerEvent::Saved { result: Ok(()), .. }));
        assert!(!documents.get(&99).unwrap().info().requires_save_as);
        assert!(!LopdfDocument::load(&copy_path).unwrap().is_encrypted());
        fs::remove_file(copy_path).unwrap();
    }

    #[test]
    fn saving_a_pdf_atomically_replaces_an_existing_output() {
        let path = std::env::temp_dir().join(format!(
            "acroforge-save-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, b"previous target content").unwrap();
        let mut documents = HashMap::new();
        documents.insert(22, runtime_from_document(fixture_pdf_with_pages(2)));

        let event = handle_command(
            WorkerCommand::Save {
                id: 22,
                path: path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(event, WorkerEvent::Saved { result: Ok(()), .. }));
        let saved = LopdfDocument::load(&path).unwrap();
        assert_eq!(saved.get_pages().len(), 2);
        assert!(saved.extract_text(&[2]).unwrap().contains("page 2"));
        assert_eq!(documents.get(&22).unwrap().path, path);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn page_export_refuses_to_overwrite_the_open_document() {
        let path = std::env::temp_dir().join(format!(
            "acroforge-export-self-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut source = fixture_pdf_with_pages(2);
        let mut bytes = Vec::new();
        source.save_to(&mut bytes).unwrap();
        fs::write(&path, &bytes).unwrap();
        let mut documents = HashMap::new();
        documents.insert(21, open_document(path.clone(), None).unwrap());

        let event = handle_command(
            WorkerCommand::ExportPagePdf {
                id: 21,
                page: 0,
                path: path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            event,
            WorkerEvent::PagePdfExported { result: Err(_), .. }
        ));
        let range_event = handle_command(
            WorkerCommand::ExportPageRange {
                id: 21,
                start_page: 0,
                end_page: 1,
                path: path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            range_event,
            WorkerEvent::PageRangeExported { result: Err(_), .. }
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn page_range_export_worker_writes_a_new_pdf_without_touching_the_source() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let source_path = std::env::temp_dir().join(format!(
            "acroforge-range-worker-source-{}-{unique}.pdf",
            std::process::id()
        ));
        let output_path = std::env::temp_dir().join(format!(
            "acroforge-range-worker-output-{}-{unique}.pdf",
            std::process::id()
        ));
        let mut source = fixture_pdf_with_pages(3);
        let mut source_bytes = Vec::new();
        source.save_to(&mut source_bytes).unwrap();
        fs::write(&source_path, &source_bytes).unwrap();
        let mut documents = HashMap::new();
        documents.insert(23, open_document(source_path.clone(), None).unwrap());

        let event = handle_command(
            WorkerCommand::ExportPageRange {
                id: 23,
                start_page: 1,
                end_page: 2,
                path: output_path.clone(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            event,
            WorkerEvent::PageRangeExported { result: Ok(()), .. }
        ));
        let exported = LopdfDocument::load(&output_path).unwrap();
        assert_eq!(exported.get_pages().len(), 2);
        assert!(exported.extract_text(&[1]).unwrap().contains("page 2"));
        assert!(exported.extract_text(&[2]).unwrap().contains("page 3"));
        assert_eq!(fs::read(&source_path).unwrap(), source_bytes);
        fs::remove_file(source_path).unwrap();
        fs::remove_file(output_path).unwrap();
    }

    #[test]
    fn appending_pdf_pages_remaps_objects_and_preserves_source_page_order() {
        let mut source = fixture_pdf_with_nested_pages();
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        add_note(&mut source, 0, geometry, 0.2, 0.25, "Imported note").unwrap();
        let mut source_bytes = Vec::new();
        source.save_to(&mut source_bytes).unwrap();
        let source_path = std::env::temp_dir().join(format!(
            "acroforge-append-{}-{}.pdf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&source_path, source_bytes).unwrap();
        let mut documents = HashMap::new();
        documents.insert(20, runtime_from_document(fixture_pdf_with_pages(1)));

        let event = handle_command(
            WorkerCommand::AppendPdfPages {
                id: 20,
                paths: vec![source_path.clone()],
            },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::PagesAppended {
            start_index: 1,
            added_count: 3,
            result: Ok(info),
            ..
        } = event
        else {
            panic!("appending pages should produce refreshed document metadata");
        };
        assert_eq!(info.page_count, 4);
        let document = documents.get(&20).unwrap();
        let editable = document.editable.as_ref().unwrap();
        assert!(editable.extract_text(&[1]).unwrap().contains("page 1"));
        assert!(editable.extract_text(&[2]).unwrap().contains("page 1"));
        assert!(editable.extract_text(&[3]).unwrap().contains("page 2"));
        assert!(editable.extract_text(&[4]).unwrap().contains("page 3"));
        let imported_page_id = page_id(editable, 1).unwrap();
        let imported_page = editable.get_dictionary(imported_page_id).unwrap();
        let annotations = imported_page.get(b"Annots").unwrap().as_array().unwrap();
        assert_eq!(annotations.len(), 1);
        let annotation = editable
            .get_object(annotations[0].as_reference().unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(
            annotation.get(b"P").unwrap().as_reference().unwrap(),
            imported_page_id
        );
        assert!(document.render_page(3, 0.5).is_ok());
        fs::remove_file(source_path).unwrap();
    }

    #[test]
    fn search_finds_text_and_page_export_is_a_png() {
        let mut documents = HashMap::new();
        documents.insert(9, runtime_from_document(fixture_pdf_with_pages(2)));
        let event = handle_command(
            WorkerCommand::Search {
                id: 9,
                query: "ACROFORGE SAMPLE".to_string(),
            },
            &mut documents,
        )
        .unwrap();
        let WorkerEvent::SearchResults { pages, .. } = event else {
            panic!("search should return page matches");
        };
        assert_eq!(pages, vec![0, 1]);

        let destination = std::env::temp_dir().join(format!(
            "acroforge-page-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let rendered = documents.get(&9).unwrap().render_page(0, 0.4).unwrap();
        save_png(&rendered, &destination).unwrap();
        let png = fs::read(&destination).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn annotations_are_written_to_pdf_objects() {
        let mut document = fixture_pdf();
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        add_note(
            &mut document,
            0,
            geometry,
            0.2,
            0.2,
            "Review this paragraph",
        )
        .unwrap();
        add_highlight(
            &mut document,
            0,
            geometry,
            [0.12, 0.2, 0.5, 0.24],
            "Marked for review",
        )
        .unwrap();
        let page = document
            .get_object(page_id(&document, 0).unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        let annotations = page.get(b"Annots").unwrap().as_array().unwrap();
        assert_eq!(annotations.len(), 2);
        let kinds = annotations
            .iter()
            .filter_map(|reference| reference.as_reference().ok())
            .map(|id| {
                document
                    .get_object(id)
                    .unwrap()
                    .as_dict()
                    .unwrap()
                    .get(b"Subtype")
                    .unwrap()
                    .as_name()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(kinds.contains(&b"Text".as_slice()));
        assert!(kinds.contains(&b"Highlight".as_slice()));
    }

    #[test]
    fn ink_strokes_are_saved_as_visible_pdf_page_content() {
        let geometry = PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let before = runtime_from_document(fixture_pdf())
            .render_page(0, 0.5)
            .unwrap();
        let mut document = fixture_pdf();
        add_ink(
            &mut document,
            0,
            geometry,
            &[(0.2, 0.35), (0.5, 0.5), (0.8, 0.35)],
        )
        .unwrap();
        let page_id = page_id(&document, 0).unwrap();
        let content = document.get_page_content(page_id).unwrap();
        assert!(content.windows(2).any(|window| window == b"RG"));
        assert!(content.windows(1).any(|window| window == b"S"));
        let after = runtime_from_document(document).render_page(0, 0.5).unwrap();
        assert_eq!((before.width, before.height), (after.width, after.height));
        assert_ne!(before.pixels, after.pixels);
    }

    #[test]
    fn worker_annotation_commands_refresh_the_open_pdf() {
        let mut documents = HashMap::new();
        documents.insert(11, open_fixture());
        let note = handle_command(
            WorkerCommand::AddNote {
                id: 11,
                page: 0,
                x: 0.25,
                y: 0.3,
                contents: "Check this paragraph".to_string(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(note, WorkerEvent::Edited { result: Ok(_), .. }));
        let highlight = handle_command(
            WorkerCommand::AddHighlight {
                id: 11,
                page: 0,
                rect: [0.1, 0.2, 0.7, 0.24],
                contents: "Review selection".to_string(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            highlight,
            WorkerEvent::Edited { result: Ok(_), .. }
        ));
        let ink = handle_command(
            WorkerCommand::AddInk {
                id: 11,
                page: 0,
                points: vec![(0.2, 0.5), (0.4, 0.55), (0.7, 0.5)],
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(ink, WorkerEvent::Edited { result: Ok(_), .. }));
        let signature = handle_command(
            WorkerCommand::AddSignature {
                id: 11,
                page: 0,
                x: 0.2,
                y: 0.7,
                name: "Grace Hopper".to_string(),
            },
            &mut documents,
        )
        .unwrap();
        assert!(matches!(
            signature,
            WorkerEvent::Edited { result: Ok(_), .. }
        ));
        let undone = handle_command(WorkerCommand::Undo { id: 11 }, &mut documents).unwrap();
        assert!(matches!(
            undone,
            WorkerEvent::Edited {
                result: Ok(DocumentInfo { can_redo: true, .. }),
                ..
            }
        ));
        assert!(
            !documents
                .get(&11)
                .unwrap()
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap()
                .contains("Grace Hopper")
        );
        let redone = handle_command(WorkerCommand::Redo { id: 11 }, &mut documents).unwrap();
        assert!(matches!(
            redone,
            WorkerEvent::Edited {
                result: Ok(DocumentInfo {
                    can_redo: false,
                    ..
                }),
                ..
            }
        ));
        let document = documents.get(&11).unwrap();
        assert!(
            document
                .editable
                .as_ref()
                .unwrap()
                .extract_text(&[1])
                .unwrap()
                .contains("Grace Hopper")
        );
        let id = page_id(document.editable.as_ref().unwrap(), 0).unwrap();
        let page = document
            .editable
            .as_ref()
            .unwrap()
            .get_object(id)
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(page.get(b"Annots").unwrap().as_array().unwrap().len(), 2);
        assert!(document.render_page(0, 0.45).is_ok());
    }

    #[test]
    fn inverse_transform_handles_rotated_and_offset_pages() {
        // A 90 degree page view maps PDF x/y coordinates to the display in a rotated frame.
        let forward = [0.0, 1.0, 1.0, 0.0, -50.0, -20.0];
        let original = (125.0, 160.0);
        let display_x = (forward[0] * original.0) + (forward[2] * original.1) + forward[4];
        let display_y = (forward[1] * original.0) + (forward[3] * original.1) + forward[5];
        let restored = inverse_transform(forward, display_x as f32, display_y as f32).unwrap();
        assert!((restored.0 - original.0).abs() < 0.01);
        assert!((restored.1 - original.1).abs() < 0.01);
    }
}
