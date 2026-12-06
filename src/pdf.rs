use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{RenderCache, RenderSettings, render};
use image::ImageEncoder;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document as LopdfDocument, Object};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageGeometry {
    pub width: f32,
    pub height: f32,
    pub transform: [f64; 6],
    pub rotation: i32,
}

#[derive(Clone, Debug)]
pub struct DocumentInfo {
    pub path: PathBuf,
    pub title: String,
    pub page_count: usize,
    pub pages: Vec<PageGeometry>,
    pub editable: bool,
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

#[derive(Debug)]
pub enum WorkerCommand {
    Open {
        id: u64,
        path: PathBuf,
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

struct RuntimeDocument {
    path: PathBuf,
    title: String,
    pdf: Pdf,
    editable: Option<LopdfDocument>,
    pages: Vec<PageGeometry>,
}

impl RuntimeDocument {
    fn info(&self) -> DocumentInfo {
        DocumentInfo {
            path: self.path.clone(),
            title: self.title.clone(),
            page_count: self.pages.len(),
            pages: self.pages.clone(),
            editable: self.editable.is_some(),
        }
    }

    fn edit_transaction<T>(
        &mut self,
        operation: impl FnOnce(&mut LopdfDocument) -> Result<T, String>,
    ) -> Result<(T, DocumentInfo), String> {
        let mut candidate = self
            .editable
            .as_ref()
            .cloned()
            .ok_or_else(|| "This document is open in read-only mode.".to_string())?;
        let value = operation(&mut candidate)?;
        let (pdf, pages) = parse_editable_pdf(&mut candidate)?;
        self.editable = Some(candidate);
        self.pdf = pdf;
        self.pages = pages;
        Ok((value, self.info()))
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

fn parse_editable_pdf(document: &mut LopdfDocument) -> Result<(Pdf, Vec<PageGeometry>), String> {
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
    Ok((pdf, pages))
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

fn open_document(path: PathBuf) -> Result<RuntimeDocument, String> {
    if !path.is_file() {
        return Err(format!("The file does not exist: {}", path.display()));
    }
    let bytes = fs::read(&path).map_err(|error| format!("Could not read the PDF: {error}"))?;
    let pdf = Pdf::new(bytes.clone()).map_err(|_| {
        "This PDF could not be opened. It may be invalid, encrypted, or password protected."
            .to_string()
    })?;
    if pdf.pages().is_empty() {
        return Err("This PDF does not contain any pages.".to_string());
    }
    let title = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.pdf")
        .to_string();
    let pages = page_geometry(&pdf);
    let editable = LopdfDocument::load_mem(&bytes).ok();
    Ok(RuntimeDocument {
        path,
        title,
        pdf,
        editable,
        pages,
    })
}

fn handle_command(
    command: WorkerCommand,
    documents: &mut HashMap<u64, RuntimeDocument>,
) -> Option<WorkerEvent> {
    match command {
        WorkerCommand::Open { id, path } => {
            let result = open_document(path).map(|document| {
                let info = document.info();
                documents.insert(id, document);
                info
            });
            Some(WorkerEvent::Opened { id, result })
        }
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
                    let Some(editable) = document.editable.as_mut() else {
                        return Err("This document is open in read-only mode.".to_string());
                    };
                    save_pdf_atomically(editable, &path)?;
                    document.path = path.clone();
                    document.title = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("Untitled.pdf")
                        .to_string();
                    Ok(())
                });
            Some(WorkerEvent::Saved { id, path, result })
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

    fn runtime_from_document(mut editable: LopdfDocument) -> RuntimeDocument {
        let mut bytes = Vec::new();
        editable
            .save_to(&mut bytes)
            .expect("fixture PDF should save");
        let pdf = Pdf::new(bytes).expect("Hayro should parse the fixture");
        RuntimeDocument {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            pages: page_geometry(&pdf),
            pdf,
            editable: Some(editable),
        }
    }

    fn open_fixture() -> RuntimeDocument {
        runtime_from_document(fixture_pdf())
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
        documents.insert(21, open_document(path.clone()).unwrap());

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
        documents.insert(23, open_document(source_path.clone()).unwrap());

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
        let document = documents.get(&11).unwrap();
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
