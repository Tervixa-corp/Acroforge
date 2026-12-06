use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::canvas::{Canvas, Color};
use crate::pdf::{DocumentInfo, PdfWorker, RenderedPage, WorkerCommand, WorkerEvent};

const BG: Color = Color::rgb(244, 246, 250);
const WHITE: Color = Color::rgb(255, 255, 255);
const INK: Color = Color::rgb(27, 38, 56);
const MUTED: Color = Color::rgb(103, 115, 133);
const BORDER: Color = Color::rgb(224, 229, 237);
const NAVY: Color = Color::rgb(25, 39, 64);
const ACCENT: Color = Color::rgb(43, 87, 231);
const ACCENT_LIGHT: Color = Color::rgb(236, 241, 255);
const CORAL: Color = Color::rgb(255, 125, 96);
const GREEN: Color = Color::rgb(38, 157, 117);
const RED: Color = Color::rgb(190, 64, 71);
const PAGE_SCALE: f32 = 96.0 / 72.0;
const STATUS_HEIGHT: f32 = 27.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Select,
    Highlight,
    Note,
    Pen,
    Signature,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Rect {
    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x <= self.x + self.width && y <= self.y + self.height
    }
}

#[derive(Clone, Debug)]
enum Action {
    OpenFile,
    OpenFileWithTool(Tool),
    OpenRecent(PathBuf),
    SwitchTab(u64),
    CloseTab(u64),
    GoHome,
    Save,
    SaveAs,
    Undo(u64),
    Redo(u64),
    FocusHomeSearch,
    FocusDocumentSearch(u64),
    FocusPageNumber(u64),
    FocusNoteDraft(u64),
    FocusSignatureDraft(u64),
    PreviousPage(u64),
    NextPage(u64),
    JumpToPage(u64, usize),
    ZoomIn(u64),
    ZoomOut(u64),
    FitPage(u64),
    ToggleSidebar(u64),
    SetSidebarMode(u64, SidebarMode),
    ToggleTool(u64, Tool),
    RotatePage(u64, i32),
    AskDeletePage(u64),
    DeletePage(u64, usize),
    MovePage(u64, usize, usize),
    InsertBlankPage(u64),
    DuplicatePage(u64),
    InsertPagesFromFile(u64),
    ExportPng(u64),
    ExportPagePdf(u64),
    ExportPageRange(u64),
    FocusExportPageRange(u64),
    ConfirmExportPageRange(u64),
    FocusPasswordInput(u64),
    ConfirmPassword(u64),
    ExtractText(u64),
    ExportDocumentText(u64),
    SaveExtractedText(u64),
    ShowAbout,
    DismissNotice,
    CancelModal,
    ConfirmSave(u64),
    ConfirmDiscard(u64),
    ConfirmQuitSave(u64),
    ConfirmQuitDiscard(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarMode {
    Pages,
    Bookmarks,
}

#[derive(Clone, Debug)]
struct Hotspot {
    rect: Rect,
    action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextTarget {
    HomeSearch,
    DocumentSearch(u64),
    PageNumber(u64),
    NoteDraft(u64),
    SignatureDraft(u64),
    ExportPageRange(u64),
    PasswordInput(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modal {
    UnsavedClose(u64),
    UnsavedQuit(u64),
    DeletePage(u64, usize),
    ExportPageRange(u64),
    PasswordEntry(u64),
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RenderKey {
    page: usize,
    scale_key: u32,
    thumbnail: bool,
}

struct DocumentTab {
    id: u64,
    path: PathBuf,
    title: String,
    info: Option<DocumentInfo>,
    error: Option<String>,
    current_page: usize,
    page_input: String,
    zoom: f32,
    layout_zoom: f32,
    scroll_y: f32,
    sidebar_scroll: f32,
    sidebar_open: bool,
    sidebar_mode: SidebarMode,
    tool: Tool,
    note_draft: String,
    signature_draft: String,
    search_query: String,
    search_hits: Vec<usize>,
    extracted_text: Option<String>,
    extracted_page: usize,
    export_page_range: String,
    password_input: String,
    password_required: bool,
    password_rejected: bool,
    password_check_pending: bool,
    rendered: HashMap<RenderKey, Arc<RenderedPage>>,
    requested: HashSet<RenderKey>,
    dirty: bool,
    page_operation_pending: bool,
    page_operation_dirty_before: Option<bool>,
}

impl DocumentTab {
    fn loading(id: u64, path: PathBuf) -> Self {
        let title = file_title(&path);
        Self {
            id,
            path,
            title,
            info: None,
            error: None,
            current_page: 0,
            page_input: "1".to_string(),
            zoom: 0.0,
            layout_zoom: 0.8,
            scroll_y: 0.0,
            sidebar_scroll: 0.0,
            sidebar_open: true,
            sidebar_mode: SidebarMode::Pages,
            tool: Tool::Select,
            note_draft: "Review this passage".to_string(),
            signature_draft: String::new(),
            search_query: String::new(),
            search_hits: Vec::new(),
            extracted_text: None,
            extracted_page: 0,
            export_page_range: String::new(),
            password_input: String::new(),
            password_required: false,
            password_rejected: false,
            password_check_pending: false,
            rendered: HashMap::new(),
            requested: HashSet::new(),
            dirty: false,
            page_operation_pending: false,
            page_operation_dirty_before: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PageRegion {
    page: usize,
    rect: Rect,
}

pub struct App {
    worker: PdfWorker,
    tabs: Vec<DocumentTab>,
    active_id: Option<u64>,
    next_id: u64,
    recent: Vec<PathBuf>,
    home_query: String,
    home_scroll: f32,
    focus: Option<TextTarget>,
    modifiers: ModifiersState,
    pointer: (f32, f32),
    pressed: bool,
    hotspots: Vec<Hotspot>,
    page_regions: Vec<PageRegion>,
    drag_start: Option<(usize, f32, f32)>,
    drag_current: Option<(f32, f32)>,
    ink_stroke: Option<(usize, Vec<(f32, f32)>)>,
    modal: Option<Modal>,
    pending_close: HashSet<u64>,
    pending_quit: bool,
    should_exit: bool,
    notice: Option<(String, bool)>,
    home_tool: Tool,
    status_message: String,
}

impl App {
    pub fn new(worker: PdfWorker, startup_paths: Vec<PathBuf>) -> Self {
        let recent = load_recent();
        let mut app = Self {
            worker,
            tabs: Vec::new(),
            active_id: None,
            next_id: 1,
            recent,
            home_query: String::new(),
            home_scroll: 0.0,
            focus: None,
            modifiers: ModifiersState::empty(),
            pointer: (0.0, 0.0),
            pressed: false,
            hotspots: Vec::new(),
            page_regions: Vec::new(),
            drag_start: None,
            drag_current: None,
            ink_stroke: None,
            modal: None,
            pending_close: HashSet::new(),
            pending_quit: false,
            should_exit: false,
            notice: None,
            home_tool: Tool::Select,
            status_message: "Private by design · files stay on this device".to_string(),
        };
        for path in startup_paths {
            app.open_path(path, Tool::Select);
        }
        app
    }

    pub fn set_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    pub fn on_worker_wake(&mut self) {
        let events: Vec<WorkerEvent> = self.worker.drain().collect();
        for event in events {
            self.handle_worker_event(event);
        }
    }

    pub fn should_exit(&self) -> bool {
        self.should_exit
    }

    pub fn draw(&mut self, canvas: &mut Canvas, window_scale: f32) {
        self.hotspots.clear();
        self.page_regions.clear();
        let (physical_width, physical_height) = canvas.size();
        let width = physical_width as f32 / window_scale;
        let height = physical_height as f32 / window_scale;
        if let Some(active_id) = self.active_id {
            if self.tabs.iter().any(|tab| tab.id == active_id) {
                self.draw_document(canvas, width, height, window_scale, active_id);
            } else {
                self.active_id = None;
                self.draw_home(canvas, width, height);
            }
        } else {
            self.draw_home(canvas, width, height);
        }
        self.draw_notice(canvas, width, height);
        self.draw_modal(canvas, width, height);
    }

    pub fn cursor_moved(&mut self, x: f32, y: f32) {
        self.pointer = (x, y);
        if let Some((page, _, _)) = self.drag_start
            && self.pressed
            && let Some(region) = self.page_regions.iter().find(|region| region.page == page)
        {
            let normalized_x = ((x - region.rect.x) / region.rect.width).clamp(0.0, 1.0);
            let normalized_y = ((y - region.rect.y) / region.rect.height).clamp(0.0, 1.0);
            self.drag_current = Some((normalized_x, normalized_y));
        }
        if self.pressed
            && let Some((page, points)) = self.ink_stroke.as_mut()
            && let Some(region) = self.page_regions.iter().find(|region| region.page == *page)
        {
            let point = (
                ((x - region.rect.x) / region.rect.width).clamp(0.0, 1.0),
                ((y - region.rect.y) / region.rect.height).clamp(0.0, 1.0),
            );
            let last = points.last().copied().unwrap_or(point);
            let distance_squared = (last.0 - point.0).powi(2) + (last.1 - point.1).powi(2);
            if distance_squared >= 0.000_01 && points.len() < 2048 {
                points.push(point);
            }
        }
    }

    pub fn mouse_input(&mut self, button: MouseButton, state: ElementState) {
        if button != MouseButton::Left {
            return;
        }
        match state {
            ElementState::Pressed => {
                self.pressed = true;
                self.mouse_down();
            }
            ElementState::Released => {
                self.pressed = false;
                self.mouse_up();
            }
        }
    }

    pub fn mouse_wheel(&mut self, delta: MouseScrollDelta) {
        let (amount, horizontal) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (y * 42.0, x * 42.0),
            MouseScrollDelta::PixelDelta(position) => (position.y as f32, position.x as f32),
        };
        if self.modifiers.control_key() || self.modifiers.super_key() {
            if let Some(id) = self.active_id {
                let zoom_delta = if amount > 0.0 { 0.08 } else { -0.08 };
                self.adjust_zoom(id, zoom_delta);
            }
            return;
        }
        if let Some(id) = self.active_id {
            let in_sidebar = self.pointer.0 < 244.0;
            if let Some(tab) = self.tab_mut(id) {
                if in_sidebar {
                    tab.sidebar_scroll = (tab.sidebar_scroll - amount - horizontal).max(0.0);
                } else {
                    tab.scroll_y = (tab.scroll_y - amount - horizontal).max(0.0);
                }
            }
            self.update_current_page(id);
        } else {
            self.home_scroll = (self.home_scroll - amount).max(0.0);
        }
    }

    pub fn key_input(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let command = self.modifiers.control_key() || self.modifiers.super_key();
        let shift = self.modifiers.shift_key();
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if self.modal.is_some() {
                    self.cancel_modal();
                } else if self.focus.is_some() {
                    self.focus = None;
                } else if let Some(id) = self.active_id
                    && let Some(tab) = self.tab_mut(id)
                {
                    tab.tool = Tool::Select;
                }
                if self.focus.is_none() {
                    self.ink_stroke = None;
                    self.drag_start = None;
                    self.drag_current = None;
                }
                return;
            }
            Key::Named(NamedKey::Enter) => {
                self.submit_focused_field();
                return;
            }
            Key::Named(NamedKey::Backspace) => {
                self.backspace_focused_field();
                return;
            }
            Key::Named(NamedKey::PageDown) | Key::Named(NamedKey::ArrowDown) if !command => {
                if let Some(id) = self.active_id {
                    self.next_page(id);
                } else {
                    self.home_scroll += 140.0;
                }
                return;
            }
            Key::Named(NamedKey::PageUp) | Key::Named(NamedKey::ArrowUp) if !command => {
                if let Some(id) = self.active_id {
                    self.previous_page(id);
                } else {
                    self.home_scroll = (self.home_scroll - 140.0).max(0.0);
                }
                return;
            }
            Key::Named(NamedKey::Home) if !command => {
                if let Some(id) = self.active_id {
                    self.go_to_page(id, 0);
                }
                return;
            }
            Key::Named(NamedKey::End) if !command => {
                if let Some(id) = self.active_id {
                    let last = self
                        .tab(id)
                        .and_then(|tab| tab.info.as_ref())
                        .map(|info| info.page_count.saturating_sub(1));
                    if let Some(last) = last {
                        self.go_to_page(id, last);
                    }
                }
                return;
            }
            Key::Character(value) if command => {
                let lower = value.to_lowercase();
                match lower.as_str() {
                    "z" if shift => {
                        if let Some(id) = self.active_id {
                            self.handle_action(Action::Redo(id));
                        }
                        return;
                    }
                    "z" => {
                        if let Some(id) = self.active_id {
                            self.handle_action(Action::Undo(id));
                        }
                        return;
                    }
                    "y" => {
                        if let Some(id) = self.active_id {
                            self.handle_action(Action::Redo(id));
                        }
                        return;
                    }
                    "o" => {
                        self.open_dialog(self.home_tool);
                        return;
                    }
                    "s" if shift => {
                        self.save_as_dialog();
                        return;
                    }
                    "s" => {
                        if let Some(id) = self.active_id {
                            self.save_document(id, None);
                        }
                        return;
                    }
                    "f" => {
                        if let Some(id) = self.active_id {
                            self.handle_action(Action::FocusDocumentSearch(id));
                            if self.focus == Some(TextTarget::DocumentSearch(id)) {
                                self.status_message =
                                    "Type a phrase, then press Enter to search this PDF"
                                        .to_string();
                            }
                        } else {
                            self.focus = Some(TextTarget::HomeSearch);
                        }
                        return;
                    }
                    "0" => {
                        if let Some(id) = self.active_id {
                            self.fit_page(id);
                        }
                        return;
                    }
                    "+" | "=" => {
                        if let Some(id) = self.active_id {
                            self.adjust_zoom(id, 0.1);
                        }
                        return;
                    }
                    "-" => {
                        if let Some(id) = self.active_id {
                            self.adjust_zoom(id, -0.1);
                        }
                        return;
                    }
                    "w" => {
                        if let Some(id) = self.active_id {
                            self.close_tab(id);
                        }
                        return;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if let Some(text) = event.text.as_ref()
            && !command
            && !self.modifiers.alt_key()
        {
            self.type_text(text);
        }
    }

    pub fn ime_commit(&mut self, text: &str) {
        self.type_text(text);
    }

    pub fn dropped_file(&mut self, path: PathBuf) {
        self.open_path(path, Tool::Select);
    }

    pub fn request_quit(&mut self) -> bool {
        if let Some(id) = self.tabs.iter().find(|tab| tab.dirty).map(|tab| tab.id) {
            self.pending_quit = true;
            self.modal = Some(Modal::UnsavedQuit(id));
            false
        } else {
            self.should_exit = true;
            true
        }
    }

    fn draw_home(&mut self, canvas: &mut Canvas, width: f32, height: f32) {
        canvas.rect(0.0, 0.0, width, height, BG);
        canvas.rect(0.0, 0.0, width, 68.0, WHITE);
        canvas.rect(0.0, 67.0, width, 1.0, BORDER);
        draw_brand(canvas, 28.0, 20.0, 1.0);
        canvas.text("ACROFORGE", 68.0, 31.0, 15.0, INK, true);
        canvas.text("by Tervixa Forge", 68.0, 48.0, 10.0, MUTED, false);
        self.draw_home_search(canvas, width);
        self.hotspots.push(Hotspot {
            rect: Rect {
                x: 24.0,
                y: 86.0,
                width: 176.0,
                height: 42.0,
            },
            action: Action::OpenFile,
        });
        draw_button(
            canvas,
            Rect {
                x: 24.0,
                y: 86.0,
                width: 176.0,
                height: 42.0,
            },
            "Open a PDF",
            Some("plus"),
            ButtonStyle::Primary,
            self.pointer,
        );

        let main_left = 224.0;
        let main_width = (width - main_left - 36.0).max(400.0);
        let scroll = self.home_scroll;
        let hero_y = 91.0 - scroll;
        if hero_y + 228.0 > 68.0 {
            self.draw_hero(canvas, main_left, hero_y, main_width);
        }

        let tasks_y = hero_y + 258.0;
        if tasks_y + 38.0 > 68.0 && tasks_y < height {
            canvas.text(
                "Start with a task",
                main_left,
                tasks_y + 21.0,
                18.0,
                INK,
                true,
            );
            canvas.text(
                "Small, focused tools for your daily PDF work",
                main_left,
                tasks_y + 43.0,
                11.0,
                MUTED,
                false,
            );
            let card_y = tasks_y + 58.0;
            let gap = 14.0;
            let card_width = ((main_width - gap * 2.0) / 3.0).min(286.0);
            let tasks = [
                (
                    "Organize pages",
                    "Rotate or remove pages",
                    "file",
                    Tool::Select,
                ),
                (
                    "Mark up a document",
                    "Add notes and highlights",
                    "highlight",
                    Tool::Highlight,
                ),
                (
                    "Find a passage",
                    "Search text in a PDF",
                    "search",
                    Tool::Select,
                ),
            ];
            for (index, (title, detail, icon, tool)) in tasks.into_iter().enumerate() {
                let x = main_left + index as f32 * (card_width + gap);
                let rect = Rect {
                    x,
                    y: card_y,
                    width: card_width,
                    height: 82.0,
                };
                canvas.rounded_rect(x, card_y, card_width, 82.0, 14.0, WHITE);
                canvas.border(x, card_y, card_width, 82.0, BORDER, 1.0);
                canvas.rounded_rect(x + 14.0, card_y + 16.0, 38.0, 38.0, 12.0, ACCENT_LIGHT);
                canvas.icon(icon, x + 24.0, card_y + 26.0, 18.0, ACCENT);
                canvas.text(title, x + 62.0, card_y + 31.0, 12.0, INK, true);
                canvas.text(detail, x + 62.0, card_y + 50.0, 10.0, MUTED, false);
                canvas.icon(
                    "chevron-right",
                    x + card_width - 28.0,
                    card_y + 33.0,
                    15.0,
                    MUTED,
                );
                self.hotspots.push(Hotspot {
                    rect,
                    action: Action::OpenFileWithTool(tool),
                });
            }
        }

        let recent_y = tasks_y + 168.0;
        if recent_y + 32.0 > 68.0 && recent_y < height {
            canvas.text("Recent files", main_left, recent_y + 18.0, 18.0, INK, true);
            canvas.text(
                "Pick up where you left off",
                main_left,
                recent_y + 39.0,
                11.0,
                MUTED,
                false,
            );
            let filtered: Vec<PathBuf> = self
                .recent
                .iter()
                .filter(|path| {
                    self.home_query.is_empty()
                        || file_title(path)
                            .to_lowercase()
                            .contains(&self.home_query.to_lowercase())
                })
                .take(6)
                .cloned()
                .collect();
            if filtered.is_empty() {
                self.draw_empty_recents(canvas, main_left, recent_y + 54.0, main_width, height);
            } else {
                let card_gap = 12.0;
                let columns = ((main_width + card_gap) / 272.0).floor().max(1.0) as usize;
                let card_width = ((main_width - (columns.saturating_sub(1) as f32 * card_gap))
                    / columns as f32)
                    .min(306.0);
                for (index, path) in filtered.iter().enumerate() {
                    let x = main_left + (index % columns) as f32 * (card_width + card_gap);
                    let row = index / columns;
                    let y = recent_y + 54.0 + row as f32 * 78.0;
                    if y + 68.0 < 68.0 || y > height {
                        continue;
                    }
                    canvas.rounded_rect(x, y, card_width, 66.0, 12.0, WHITE);
                    canvas.border(x, y, card_width, 66.0, BORDER, 1.0);
                    canvas.rounded_rect(x + 12.0, y + 12.0, 36.0, 42.0, 8.0, ACCENT_LIGHT);
                    canvas.icon("file", x + 21.0, y + 21.0, 18.0, ACCENT);
                    canvas.text_ellipsis(
                        &file_title(path),
                        x + 60.0,
                        y + 29.0,
                        card_width - 76.0,
                        11.0,
                        INK,
                        true,
                    );
                    canvas.text_ellipsis(
                        &path.display().to_string(),
                        x + 60.0,
                        y + 47.0,
                        card_width - 76.0,
                        9.0,
                        MUTED,
                        false,
                    );
                    self.hotspots.push(Hotspot {
                        rect: Rect {
                            x,
                            y,
                            width: card_width,
                            height: 66.0,
                        },
                        action: Action::OpenRecent(path.clone()),
                    });
                }
            }
        }
        self.draw_home_navigation(canvas, height);
        self.draw_status_bar(canvas, width, height);
    }

    fn draw_home_search(&mut self, canvas: &mut Canvas, width: f32) {
        let search_width = 254.0_f32.min((width - 630.0).max(190.0));
        let x = (width - search_width - 178.0).max(250.0);
        canvas.rounded_rect(x, 15.0, search_width, 38.0, 12.0, Color::rgb(246, 247, 250));
        canvas.border(x, 15.0, search_width, 38.0, BORDER, 1.0);
        canvas.icon("search", x + 11.0, 25.0, 16.0, MUTED);
        let value = if self.home_query.is_empty() {
            "Search recent files"
        } else {
            &self.home_query
        };
        canvas.text_ellipsis(
            value,
            x + 38.0,
            39.0,
            search_width - 50.0,
            11.0,
            if self.home_query.is_empty() {
                MUTED
            } else {
                INK
            },
            false,
        );
        self.hotspots.push(Hotspot {
            rect: Rect {
                x,
                y: 15.0,
                width: search_width,
                height: 38.0,
            },
            action: Action::FocusHomeSearch,
        });
        let about_rect = Rect {
            x: width - 56.0,
            y: 15.0,
            width: 38.0,
            height: 38.0,
        };
        canvas.rounded_rect(
            about_rect.x,
            about_rect.y,
            about_rect.width,
            about_rect.height,
            12.0,
            BG,
        );
        canvas.text(
            "?",
            about_rect.x + 14.0,
            about_rect.y + 25.0,
            17.0,
            INK,
            true,
        );
        self.hotspots.push(Hotspot {
            rect: about_rect,
            action: Action::ShowAbout,
        });
    }

    fn draw_home_navigation(&mut self, canvas: &mut Canvas, height: f32) {
        let rail_y = 152.0;
        canvas.text("WORKSPACE", 24.0, rail_y, 9.0, MUTED, true);
        for (index, (label, icon)) in [("Home", "home"), ("Recent", "file")]
            .into_iter()
            .enumerate()
        {
            let y = rail_y + 18.0 + index as f32 * 42.0;
            let active = index == 0;
            if active {
                canvas.rounded_rect(15.0, y - 8.0, 184.0, 38.0, 10.0, ACCENT_LIGHT);
            }
            canvas.icon(
                icon,
                29.0,
                y + 2.0,
                17.0,
                if active { ACCENT } else { MUTED },
            );
            canvas.text(
                label,
                57.0,
                y + 16.0,
                11.0,
                if active { INK } else { MUTED },
                active,
            );
            self.hotspots.push(Hotspot {
                rect: Rect {
                    x: 15.0,
                    y: y - 8.0,
                    width: 184.0,
                    height: 38.0,
                },
                action: if index == 0 {
                    Action::GoHome
                } else {
                    Action::FocusHomeSearch
                },
            });
        }
        canvas.text("TOOLS", 24.0, rail_y + 116.0, 9.0, MUTED, true);
        for (index, (label, icon, tool)) in [
            ("Comment", "comment", Tool::Note),
            ("Highlight", "highlight", Tool::Highlight),
            ("Draw", "pen", Tool::Pen),
            ("Fill & Sign", "signature", Tool::Signature),
            ("Organize", "file", Tool::Select),
        ]
        .into_iter()
        .enumerate()
        {
            let y = rail_y + 136.0 + index as f32 * 42.0;
            canvas.icon(icon, 29.0, y + 2.0, 17.0, MUTED);
            canvas.text(label, 57.0, y + 16.0, 11.0, MUTED, false);
            self.hotspots.push(Hotspot {
                rect: Rect {
                    x: 15.0,
                    y: y - 8.0,
                    width: 184.0,
                    height: 38.0,
                },
                action: Action::OpenFileWithTool(tool),
            });
        }
        let bottom_y = (height - 74.0).max(500.0);
        canvas.rounded_rect(18.0, bottom_y, 186.0, 54.0, 12.0, Color::rgb(237, 240, 246));
        canvas.circle(42.0, bottom_y + 27.0, 15.0, Color::rgb(229, 226, 255));
        canvas.text("T", 37.0, bottom_y + 32.0, 14.0, ACCENT, true);
        canvas.text("Tervixa Forge", 65.0, bottom_y + 24.0, 10.0, INK, true);
        canvas.text(
            "Local PDF workspace",
            65.0,
            bottom_y + 39.0,
            9.0,
            MUTED,
            false,
        );
    }

    fn draw_hero(&mut self, canvas: &mut Canvas, x: f32, y: f32, width: f32) {
        let hero_width = width.min(1140.0);
        let hero_height = 224.0;
        let slices = (hero_width / 4.0).ceil() as usize;
        for index in 0..slices {
            let t = index as f32 / slices.max(1) as f32;
            let color = mix_color(NAVY, Color::rgb(49, 78, 172), t);
            canvas.rect(x + index as f32 * 4.0, y, 4.1, hero_height, color);
        }
        canvas.rounded_rect(
            x,
            y,
            hero_width,
            hero_height,
            22.0,
            Color::rgba(22, 34, 57, 48),
        );
        canvas.rounded_rect(
            x + 28.0,
            y + 25.0,
            122.0,
            23.0,
            11.0,
            Color::rgba(255, 255, 255, 32),
        );
        canvas.text(
            "TERVIXA FORGE",
            x + 40.0,
            y + 40.0,
            9.0,
            Color::rgb(217, 221, 255),
            true,
        );
        canvas.text("Your PDF workspace,", x + 28.0, y + 91.0, 27.0, WHITE, true);
        canvas.text("in its element.", x + 28.0, y + 124.0, 27.0, WHITE, true);
        canvas.text(
            "Open, read, mark up and organize your files — privately, on this device.",
            x + 30.0,
            y + 153.0,
            11.0,
            Color::rgb(215, 221, 234),
            false,
        );
        let button = Rect {
            x: x + 28.0,
            y: y + 172.0,
            width: 138.0,
            height: 36.0,
        };
        draw_button(
            canvas,
            button,
            "Open a PDF",
            Some("plus"),
            ButtonStyle::Bright,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: button,
            action: Action::OpenFile,
        });

        let art_x = x + hero_width - 235.0;
        let art_y = y + 32.0;
        canvas.rounded_rect(
            art_x + 55.0,
            art_y + 6.0,
            118.0,
            150.0,
            14.0,
            Color::rgba(255, 255, 255, 24),
        );
        canvas.rounded_rect(
            art_x + 31.0,
            art_y + 16.0,
            118.0,
            150.0,
            14.0,
            Color::rgba(255, 255, 255, 55),
        );
        canvas.rounded_rect(art_x + 10.0, art_y, 118.0, 150.0, 14.0, WHITE);
        canvas.rounded_rect(art_x + 25.0, art_y + 19.0, 24.0, 24.0, 7.0, ACCENT_LIGHT);
        canvas.icon("file", art_x + 31.0, art_y + 25.0, 12.0, ACCENT);
        canvas.text("A better way", art_x + 25.0, art_y + 61.0, 10.0, INK, true);
        canvas.text("to work with", art_x + 25.0, art_y + 76.0, 10.0, INK, true);
        canvas.text("your PDFs.", art_x + 25.0, art_y + 91.0, 10.0, INK, true);
        for i in 0..4 {
            canvas.rounded_rect(
                art_x + 25.0,
                art_y + 109.0 + i as f32 * 8.0,
                73.0 - i as f32 * 8.0,
                3.0,
                2.0,
                Color::rgb(222, 227, 235),
            );
        }
        canvas.circle(
            art_x + 155.0,
            art_y + 115.0,
            22.0,
            Color::rgba(255, 126, 101, 225),
        );
        canvas.icon("highlight", art_x + 143.0, art_y + 103.0, 24.0, WHITE);
    }

    fn draw_empty_recents(&mut self, canvas: &mut Canvas, x: f32, y: f32, width: f32, height: f32) {
        let card_height = 86.0;
        if y + card_height > height {
            return;
        }
        let card_width = width.min(790.0);
        canvas.rounded_rect(x, y, card_width, card_height, 14.0, WHITE);
        canvas.border(x, y, card_width, card_height, BORDER, 1.0);
        canvas.rounded_rect(x + 16.0, y + 17.0, 46.0, 50.0, 11.0, ACCENT_LIGHT);
        canvas.icon("folder", x + 28.0, y + 31.0, 22.0, ACCENT);
        canvas.text("No recent documents", x + 78.0, y + 39.0, 12.0, INK, true);
        canvas.text(
            "Choose a PDF to make this space yours.",
            x + 78.0,
            y + 57.0,
            10.0,
            MUTED,
            false,
        );
        let rect = Rect {
            x: x + card_width - 136.0,
            y: y + 25.0,
            width: 116.0,
            height: 36.0,
        };
        draw_button(
            canvas,
            rect,
            "Browse files",
            None,
            ButtonStyle::Secondary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect,
            action: Action::OpenFile,
        });
    }

    fn draw_document(
        &mut self,
        canvas: &mut Canvas,
        width: f32,
        height: f32,
        window_scale: f32,
        id: u64,
    ) {
        canvas.rect(0.0, 0.0, width, height, BG);
        canvas.rect(0.0, 0.0, width, 58.0, WHITE);
        canvas.rect(0.0, 57.0, width, 1.0, BORDER);
        draw_brand(canvas, 18.0, 17.0, 0.82);
        let can_edit = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| info.editable);
        canvas.text("ACROFORGE", 51.0, 29.0, 12.0, INK, true);
        canvas.text("by Tervixa Forge", 51.0, 43.0, 9.0, MUTED, false);
        let home_rect = Rect {
            x: 182.0,
            y: 12.0,
            width: 44.0,
            height: 34.0,
        };
        canvas.rounded_rect(
            home_rect.x,
            home_rect.y,
            home_rect.width,
            home_rect.height,
            10.0,
            BG,
        );
        canvas.icon("home", home_rect.x + 13.0, home_rect.y + 8.0, 18.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: home_rect,
            action: Action::GoHome,
        });
        let title = self
            .tab(id)
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| "Loading PDF…".to_string());
        canvas.text_ellipsis(&title, 246.0, 31.0, 260.0, 12.0, INK, true);
        if self.tab(id).is_some_and(|tab| tab.dirty) {
            canvas.circle(510.0, 27.0, 3.0, CORAL);
        }
        if !can_edit && self.tab(id).is_some_and(|tab| tab.info.is_some()) {
            canvas.rounded_rect(520.0, 16.0, 74.0, 23.0, 8.0, Color::rgb(255, 244, 227));
            canvas.text(
                "READ ONLY",
                530.0,
                31.0,
                8.0,
                Color::rgb(153, 103, 34),
                true,
            );
        }
        let search_rect = Rect {
            x: (width - 492.0).max(520.0),
            y: 11.0,
            width: 214.0,
            height: 36.0,
        };
        canvas.rounded_rect(
            search_rect.x,
            search_rect.y,
            search_rect.width,
            search_rect.height,
            11.0,
            if can_edit {
                Color::rgb(247, 248, 251)
            } else {
                Color::rgb(250, 250, 252)
            },
        );
        canvas.border(
            search_rect.x,
            search_rect.y,
            search_rect.width,
            search_rect.height,
            BORDER,
            1.0,
        );
        canvas.icon(
            "search",
            search_rect.x + 10.0,
            search_rect.y + 9.0,
            17.0,
            if can_edit { MUTED } else { BORDER },
        );
        let search = self
            .tab(id)
            .map(|tab| tab.search_query.clone())
            .unwrap_or_default();
        let search_hint = if can_edit {
            "Find in this PDF"
        } else if self.tab(id).is_some_and(|tab| tab.info.is_some()) {
            "Text search unavailable in read-only mode"
        } else {
            "Search unavailable until PDF is ready"
        };
        canvas.text_ellipsis(
            if search.is_empty() {
                search_hint
            } else {
                &search
            },
            search_rect.x + 37.0,
            search_rect.y + 23.0,
            search_rect.width - 48.0,
            10.0,
            if can_edit && !search.is_empty() {
                INK
            } else {
                MUTED
            },
            false,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: search_rect,
                action: Action::FocusDocumentSearch(id),
            });
        }
        let save_rect = Rect {
            x: width - 224.0,
            y: 11.0,
            width: 36.0,
            height: 36.0,
        };
        canvas.rounded_rect(
            save_rect.x,
            save_rect.y,
            save_rect.width,
            save_rect.height,
            11.0,
            BG,
        );
        canvas.icon(
            "save",
            save_rect.x + 9.0,
            save_rect.y + 9.0,
            18.0,
            if can_edit { ACCENT } else { BORDER },
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: save_rect,
                action: Action::Save,
            });
        }
        let save_as_rect = Rect {
            x: width - 178.0,
            y: 11.0,
            width: 36.0,
            height: 36.0,
        };
        canvas.rounded_rect(
            save_as_rect.x,
            save_as_rect.y,
            save_as_rect.width,
            save_as_rect.height,
            11.0,
            BG,
        );
        canvas.icon(
            "download",
            save_as_rect.x + 9.0,
            save_as_rect.y + 9.0,
            18.0,
            if can_edit { MUTED } else { BORDER },
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: save_as_rect,
                action: Action::SaveAs,
            });
        }
        let open_rect = Rect {
            x: width - 132.0,
            y: 11.0,
            width: 112.0,
            height: 36.0,
        };
        draw_button(
            canvas,
            open_rect,
            "Open PDF",
            Some("plus"),
            ButtonStyle::Secondary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: open_rect,
            action: Action::OpenFile,
        });

        let fit_zoom = self.effective_zoom(id, width);
        if let Some(tab) = self.tab_mut(id)
            && tab.zoom <= 0.0
        {
            tab.layout_zoom = fit_zoom;
        }
        self.draw_tabs(canvas, width, id);
        self.draw_document_toolbar(canvas, width, id);

        let page_sidebar_width = if self.tab(id).is_some_and(|tab| tab.sidebar_open) {
            184.0
        } else {
            0.0
        };
        let left_rail_width = 62.0;
        let right_panel_width = if width < 1020.0 { 196.0 } else { 238.0 };
        let body_top = 150.0;
        let body_bottom = height - STATUS_HEIGHT;
        let body_height = (body_bottom - body_top).max(100.0);
        canvas.rect(0.0, body_top, left_rail_width, body_height, WHITE);
        canvas.rect(left_rail_width - 1.0, body_top, 1.0, body_height, BORDER);
        self.draw_tool_rail(canvas, id, body_top, body_height);

        if page_sidebar_width > 0.0 {
            let side_x = left_rail_width;
            canvas.rect(
                side_x,
                body_top,
                page_sidebar_width,
                body_height,
                Color::rgb(250, 251, 253),
            );
            canvas.rect(
                side_x + page_sidebar_width - 1.0,
                body_top,
                1.0,
                body_height,
                BORDER,
            );
            self.draw_page_sidebar(
                canvas,
                id,
                side_x,
                body_top,
                page_sidebar_width,
                body_height,
                window_scale,
            );
        }
        let center_left = left_rail_width + page_sidebar_width;
        let center_right = (width - right_panel_width).max(center_left + 300.0);
        let center_width = center_right - center_left;
        canvas.rect(
            center_right,
            body_top,
            right_panel_width,
            body_height,
            WHITE,
        );
        canvas.rect(center_right, body_top, 1.0, body_height, BORDER);
        self.draw_page_view(
            canvas,
            id,
            center_left,
            center_width,
            body_top,
            body_height,
            width,
            window_scale,
        );
        self.draw_right_panel(
            canvas,
            id,
            center_right,
            body_top,
            right_panel_width,
            body_height,
        );
        self.draw_status_bar(canvas, width, height);
    }

    fn draw_tabs(&mut self, canvas: &mut Canvas, width: f32, active_id: u64) {
        canvas.rect(0.0, 58.0, width, 33.0, Color::rgb(248, 249, 252));
        let mut x = 15.0;
        for tab in &self.tabs {
            let tab_width = 196.0;
            let active = tab.id == active_id;
            if active {
                canvas.rounded_rect(x, 61.0, tab_width, 27.0, 9.0, WHITE);
                canvas.border(x, 61.0, tab_width, 27.0, BORDER, 1.0);
            }
            canvas.icon(
                "file",
                x + 9.0,
                67.0,
                14.0,
                if active { ACCENT } else { MUTED },
            );
            canvas.text_ellipsis(
                &tab.title,
                x + 30.0,
                78.0,
                tab_width - 58.0,
                9.0,
                if active { INK } else { MUTED },
                active,
            );
            if tab.dirty {
                canvas.circle(x + tab_width - 31.0, 74.0, 2.5, CORAL);
            }
            let close = Rect {
                x: x + tab_width - 25.0,
                y: 66.0,
                width: 17.0,
                height: 17.0,
            };
            canvas.icon("close", close.x + 2.0, close.y + 2.0, 13.0, MUTED);
            self.hotspots.push(Hotspot {
                rect: Rect {
                    x,
                    y: 61.0,
                    width: tab_width - 28.0,
                    height: 27.0,
                },
                action: Action::SwitchTab(tab.id),
            });
            self.hotspots.push(Hotspot {
                rect: close,
                action: Action::CloseTab(tab.id),
            });
            x += tab_width + 6.0;
        }
        let plus = Rect {
            x,
            y: 62.0,
            width: 24.0,
            height: 24.0,
        };
        canvas.rounded_rect(plus.x, plus.y, plus.width, plus.height, 8.0, WHITE);
        canvas.icon("plus", plus.x + 5.0, plus.y + 5.0, 14.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: plus,
            action: Action::OpenFile,
        });
    }

    fn draw_document_toolbar(&mut self, canvas: &mut Canvas, width: f32, id: u64) {
        canvas.rect(0.0, 92.0, width, 58.0, WHITE);
        canvas.rect(0.0, 149.0, width, 1.0, BORDER);
        let active_tool = self.tab(id).map(|tab| tab.tool).unwrap_or(Tool::Select);
        let can_edit = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| info.editable);
        let compact = width < 1180.0;
        let mut x = 15.0;
        for (tool, label, icon) in [
            (Tool::Select, "Select", "file"),
            (Tool::Highlight, "Highlight", "highlight"),
            (Tool::Note, "Add note", "comment"),
            (Tool::Pen, "Draw", "pen"),
            (Tool::Signature, "Sign", "signature"),
        ] {
            let button_width = if compact { 48.0 } else { 106.0 };
            let rect = Rect {
                x,
                y: 101.0,
                width: button_width,
                height: 38.0,
            };
            let enabled = tool == Tool::Select || can_edit;
            let selected = enabled && tool == active_tool;
            if selected {
                canvas.rounded_rect(rect.x, rect.y, rect.width, rect.height, 11.0, ACCENT_LIGHT);
            }
            canvas.icon(
                icon,
                if compact {
                    rect.x + 15.0
                } else {
                    rect.x + 10.0
                },
                rect.y + 10.0,
                17.0,
                if selected { ACCENT } else { MUTED },
            );
            if !compact {
                canvas.text(
                    label,
                    rect.x + 34.0,
                    rect.y + 24.0,
                    10.0,
                    if selected {
                        ACCENT
                    } else if enabled {
                        INK
                    } else {
                        MUTED
                    },
                    selected,
                );
            }
            if enabled {
                self.hotspots.push(Hotspot {
                    rect,
                    action: Action::ToggleTool(id, tool),
                });
            }
            x += if compact { 54.0 } else { 111.0 };
        }
        canvas.rect(x + 1.0, 105.0, 1.0, 30.0, BORDER);
        x += 16.0;
        let page = self.tab(id).map(|tab| tab.current_page + 1).unwrap_or(1);
        let count = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .map(|info| info.page_count)
            .unwrap_or(0);
        let previous = Rect {
            x,
            y: 102.0,
            width: 32.0,
            height: 34.0,
        };
        canvas.icon(
            "chevron-left",
            previous.x + 8.0,
            previous.y + 8.0,
            18.0,
            if page > 1 { INK } else { MUTED },
        );
        self.hotspots.push(Hotspot {
            rect: previous,
            action: Action::PreviousPage(id),
        });
        let number = Rect {
            x: x + 34.0,
            y: 103.0,
            width: 50.0,
            height: 32.0,
        };
        canvas.rounded_rect(
            number.x,
            number.y,
            number.width,
            number.height,
            8.0,
            Color::rgb(247, 248, 251),
        );
        canvas.border(number.x, number.y, number.width, number.height, BORDER, 1.0);
        let page_value = self
            .tab(id)
            .map(|tab| tab.page_input.clone())
            .unwrap_or_else(|| page.to_string());
        canvas.text_ellipsis(
            &page_value,
            number.x + 10.0,
            number.y + 21.0,
            30.0,
            10.0,
            INK,
            true,
        );
        self.hotspots.push(Hotspot {
            rect: number,
            action: Action::FocusPageNumber(id),
        });
        canvas.text(
            &format!("/ {count}"),
            number.x + 56.0,
            number.y + 21.0,
            10.0,
            MUTED,
            false,
        );
        let next = Rect {
            x: number.x + 92.0,
            y: 102.0,
            width: 32.0,
            height: 34.0,
        };
        canvas.icon(
            "chevron-right",
            next.x + 8.0,
            next.y + 8.0,
            18.0,
            if page < count { INK } else { MUTED },
        );
        self.hotspots.push(Hotspot {
            rect: next,
            action: Action::NextPage(id),
        });
        let divide_x = next.x + 136.0;
        canvas.rect(divide_x, 105.0, 1.0, 30.0, BORDER);
        let zoom = self.effective_zoom(id, width);
        let zoom_x = divide_x + 14.0;
        let zoom_out = Rect {
            x: zoom_x,
            y: 102.0,
            width: 32.0,
            height: 34.0,
        };
        canvas.icon("minus", zoom_out.x + 8.0, zoom_out.y + 8.0, 16.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: zoom_out,
            action: Action::ZoomOut(id),
        });
        let zoom_label = Rect {
            x: zoom_x + 32.0,
            y: 102.0,
            width: 56.0,
            height: 34.0,
        };
        canvas.text(
            &format!("{:.0}%", zoom * 100.0),
            zoom_label.x + 6.0,
            zoom_label.y + 22.0,
            10.0,
            INK,
            true,
        );
        let zoom_in = Rect {
            x: zoom_label.x + 56.0,
            y: 102.0,
            width: 32.0,
            height: 34.0,
        };
        canvas.icon("plus", zoom_in.x + 8.0, zoom_in.y + 8.0, 16.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: zoom_in,
            action: Action::ZoomIn(id),
        });
        let fit = Rect {
            x: zoom_in.x + 38.0,
            y: 102.0,
            width: 34.0,
            height: 34.0,
        };
        canvas.rounded_rect(fit.x, fit.y, fit.width, fit.height, 9.0, BG);
        canvas.icon("fit", fit.x + 8.0, fit.y + 8.0, 18.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: fit,
            action: Action::FitPage(id),
        });
        let history_x = fit.x + 46.0;
        let can_undo = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| {
                info.can_undo && !self.tab(id).is_some_and(|tab| tab.page_operation_pending)
            });
        let can_redo = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| {
                info.can_redo && !self.tab(id).is_some_and(|tab| tab.page_operation_pending)
            });
        for (offset, label, icon, enabled, action) in [
            (0.0, "Undo", "undo", can_undo, Action::Undo(id)),
            (79.0, "Redo", "redo", can_redo, Action::Redo(id)),
        ] {
            let rect = Rect {
                x: history_x + offset,
                y: 102.0,
                width: 72.0,
                height: 34.0,
            };
            draw_button(
                canvas,
                rect,
                label,
                Some(icon),
                if enabled {
                    ButtonStyle::Secondary
                } else {
                    ButtonStyle::Tertiary
                },
                self.pointer,
            );
            if enabled {
                self.hotspots.push(Hotspot { rect, action });
            }
        }
    }

    fn draw_tool_rail(&mut self, canvas: &mut Canvas, id: u64, body_top: f32, body_height: f32) {
        let selected = self.tab(id).map(|tab| tab.tool).unwrap_or(Tool::Select);
        let can_edit = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| info.editable);
        if !self.tab(id).is_some_and(|tab| tab.sidebar_open) {
            let toggle = Rect {
                x: 9.0,
                y: body_top + 218.0,
                width: 44.0,
                height: 34.0,
            };
            canvas.icon(
                "chevron-right",
                toggle.x + 13.0,
                toggle.y + 8.0,
                18.0,
                MUTED,
            );
            self.hotspots.push(Hotspot {
                rect: toggle,
                action: Action::ToggleSidebar(id),
            });
        }
        for (index, (tool, icon, label)) in [
            (Tool::Select, "file", "View"),
            (Tool::Highlight, "highlight", "Highlight"),
            (Tool::Note, "comment", "Comment"),
            (Tool::Pen, "pen", "Draw"),
            (Tool::Signature, "signature", "Sign"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = body_top + 18.0 + index as f32 * 62.0;
            let enabled = tool == Tool::Select || can_edit;
            let active = enabled && tool == selected;
            if active {
                canvas.rounded_rect(7.0, y, 48.0, 48.0, 13.0, ACCENT_LIGHT);
            }
            canvas.icon(
                icon,
                22.0,
                y + 9.0,
                18.0,
                if active {
                    ACCENT
                } else if enabled {
                    MUTED
                } else {
                    BORDER
                },
            );
            canvas.text(
                label,
                10.0,
                y + 60.0,
                8.0,
                if active { ACCENT } else { MUTED },
                active,
            );
            if enabled {
                self.hotspots.push(Hotspot {
                    rect: Rect {
                        x: 5.0,
                        y,
                        width: 52.0,
                        height: 57.0,
                    },
                    action: Action::ToggleTool(id, tool),
                });
            }
        }
        let bottom = body_top + body_height - 57.0;
        let home = Rect {
            x: 9.0,
            y: bottom,
            width: 44.0,
            height: 40.0,
        };
        canvas.rounded_rect(home.x, home.y, home.width, home.height, 12.0, BG);
        canvas.icon("home", home.x + 13.0, home.y + 10.0, 18.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: home,
            action: Action::GoHome,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_page_sidebar(
        &mut self,
        canvas: &mut Canvas,
        id: u64,
        x: f32,
        top: f32,
        width: f32,
        height: f32,
        window_scale: f32,
    ) {
        let info = self.tab(id).and_then(|tab| tab.info.clone());
        let sidebar_mode = self
            .tab(id)
            .map(|tab| tab.sidebar_mode)
            .unwrap_or(SidebarMode::Pages);
        let can_reorder = info.as_ref().is_some_and(|info| info.editable)
            && !self.tab(id).is_some_and(|tab| tab.page_operation_pending);
        let title = info
            .as_ref()
            .map(|info| match sidebar_mode {
                SidebarMode::Pages => format!("{} pages", info.page_count),
                SidebarMode::Bookmarks => format!("{} bookmarks", info.bookmarks.len()),
            })
            .unwrap_or_else(|| match sidebar_mode {
                SidebarMode::Pages => "Pages".to_string(),
                SidebarMode::Bookmarks => "Bookmarks".to_string(),
            });
        canvas.text(
            if sidebar_mode == SidebarMode::Pages {
                "PAGES"
            } else {
                "BOOKMARKS"
            },
            x + 15.0,
            top + 24.0,
            9.0,
            MUTED,
            true,
        );
        canvas.text(&title, x + 15.0, top + 43.0, 11.0, INK, true);
        if sidebar_mode == SidebarMode::Pages && info.as_ref().is_some_and(|info| info.editable) {
            let duplicate = Rect {
                x: x + width - 97.0,
                y: top + 8.0,
                width: 26.0,
                height: 26.0,
            };
            canvas.rounded_rect(
                duplicate.x,
                duplicate.y,
                duplicate.width,
                duplicate.height,
                8.0,
                BG,
            );
            canvas.icon(
                "copy",
                duplicate.x + 5.0,
                duplicate.y + 5.0,
                16.0,
                if can_reorder { MUTED } else { BORDER },
            );
            if can_reorder {
                self.hotspots.push(Hotspot {
                    rect: duplicate,
                    action: Action::DuplicatePage(id),
                });
            }
            let insert = Rect {
                x: x + width - 67.0,
                y: top + 8.0,
                width: 26.0,
                height: 26.0,
            };
            canvas.rounded_rect(
                insert.x,
                insert.y,
                insert.width,
                insert.height,
                8.0,
                if can_reorder { ACCENT_LIGHT } else { BG },
            );
            canvas.icon(
                "plus",
                insert.x + 5.0,
                insert.y + 5.0,
                16.0,
                if can_reorder { ACCENT } else { BORDER },
            );
            if can_reorder {
                self.hotspots.push(Hotspot {
                    rect: insert,
                    action: Action::InsertBlankPage(id),
                });
            }
        }
        let toggle = Rect {
            x: x + width - 37.0,
            y: top + 8.0,
            width: 26.0,
            height: 26.0,
        };
        canvas.icon("chevron-left", toggle.x + 5.0, toggle.y + 5.0, 16.0, MUTED);
        self.hotspots.push(Hotspot {
            rect: toggle,
            action: Action::ToggleSidebar(id),
        });
        let Some(info) = info else {
            canvas.text(
                "Loading page list…",
                x + 14.0,
                top + 88.0,
                9.0,
                MUTED,
                false,
            );
            return;
        };
        let tabs_y = top + 51.0;
        let tab_width = (width - 28.0) / 2.0;
        for (index, (mode, label)) in [
            (SidebarMode::Pages, "Pages"),
            (SidebarMode::Bookmarks, "Bookmarks"),
        ]
        .into_iter()
        .enumerate()
        {
            let rect = Rect {
                x: x + 10.0 + index as f32 * (tab_width + 8.0),
                y: tabs_y,
                width: tab_width,
                height: 27.0,
            };
            let selected = sidebar_mode == mode;
            canvas.rounded_rect(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                8.0,
                if selected { WHITE } else { BG },
            );
            if selected {
                canvas.border(rect.x, rect.y, rect.width, rect.height, BORDER, 1.0);
            }
            canvas.text(
                label,
                rect.x + 8.0,
                rect.y + 18.0,
                8.5,
                if selected { ACCENT } else { MUTED },
                selected,
            );
            self.hotspots.push(Hotspot {
                rect,
                action: Action::SetSidebarMode(id, mode),
            });
        }

        if sidebar_mode == SidebarMode::Bookmarks {
            let list_top = top + 87.0;
            let row_height = 42.0;
            let total_height = info.bookmarks.len() as f32 * row_height;
            let visible_height = (height - (list_top - top) - 8.0).max(0.0);
            if let Some(tab) = self.tab_mut(id) {
                tab.sidebar_scroll = tab
                    .sidebar_scroll
                    .min((total_height - visible_height).max(0.0));
            }
            let sidebar_scroll = self.tab(id).map(|tab| tab.sidebar_scroll).unwrap_or(0.0);
            if info.bookmarks.is_empty() {
                canvas.text(
                    "No bookmarks in this PDF",
                    x + 16.0,
                    list_top + 29.0,
                    9.0,
                    MUTED,
                    false,
                );
            } else {
                for (index, bookmark) in info.bookmarks.iter().enumerate() {
                    let row_y = list_top + index as f32 * row_height - sidebar_scroll;
                    if row_y + row_height < list_top || row_y > top + height {
                        continue;
                    }
                    let indent = (bookmark.depth as f32 * 10.0).min(48.0);
                    let row_x = x + 8.0 + indent;
                    let row_width = (width - 16.0 - indent).max(28.0);
                    let selected = self
                        .tab(id)
                        .is_some_and(|tab| tab.current_page == bookmark.page);
                    if selected {
                        canvas.rounded_rect(row_x, row_y + 2.0, row_width, 35.0, 8.0, ACCENT_LIGHT);
                    }
                    canvas.icon(
                        "bookmark",
                        row_x + 7.0,
                        row_y + 10.0,
                        14.0,
                        if selected { ACCENT } else { MUTED },
                    );
                    canvas.text_ellipsis(
                        &bookmark.title,
                        row_x + 27.0,
                        row_y + 23.0,
                        (row_width - 62.0).max(20.0),
                        8.5,
                        if selected { ACCENT } else { INK },
                        selected,
                    );
                    canvas.text(
                        &format!("{}", bookmark.page + 1),
                        row_x + row_width - 29.0,
                        row_y + 23.0,
                        8.0,
                        MUTED,
                        false,
                    );
                    self.hotspots.push(Hotspot {
                        rect: Rect {
                            x: row_x,
                            y: row_y,
                            width: row_width,
                            height: row_height,
                        },
                        action: Action::JumpToPage(id, bookmark.page),
                    });
                }
            }
            return;
        }

        let scroll_top = top + 87.0;
        let card_height = 137.0;
        let total_height = info.page_count as f32 * (card_height + 9.0);
        let visible_height = (height - (scroll_top - top) - 8.0).max(0.0);
        if let Some(tab) = self.tab_mut(id) {
            tab.sidebar_scroll = tab
                .sidebar_scroll
                .min((total_height - visible_height).max(0.0));
        }
        let sidebar_scroll = self.tab(id).map(|tab| tab.sidebar_scroll).unwrap_or(0.0);
        for page in 0..info.page_count {
            let row_y = scroll_top + page as f32 * (card_height + 9.0) - sidebar_scroll;
            if row_y + card_height < top + 50.0 || row_y > top + height {
                continue;
            }
            let selected = self.tab(id).is_some_and(|tab| tab.current_page == page);
            if selected {
                canvas.rounded_rect(
                    x + 10.0,
                    row_y - 3.0,
                    width - 20.0,
                    card_height + 6.0,
                    12.0,
                    Color::rgb(242, 240, 255),
                );
            }
            let geometry = info
                .pages
                .get(page)
                .copied()
                .unwrap_or(crate::pdf::PageGeometry {
                    width: 612.0,
                    height: 792.0,
                    transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
                    rotation: 0,
                });
            let thumb_rect = Rect {
                x: x + 33.0,
                y: row_y + 8.0,
                width: width - 66.0,
                height: 103.0,
            };
            let max_width = thumb_rect.width - 10.0;
            let max_height = thumb_rect.height - 8.0;
            let aspect = geometry.width / geometry.height.max(1.0);
            let mut image_width = max_width;
            let mut image_height = image_width / aspect.max(0.1);
            if image_height > max_height {
                image_height = max_height;
                image_width = image_height * aspect;
            }
            let image_x = thumb_rect.x + (thumb_rect.width - image_width) / 2.0;
            let image_y = thumb_rect.y + (thumb_rect.height - image_height) / 2.0;
            canvas.rounded_rect(
                image_x - 2.0,
                image_y - 2.0,
                image_width + 4.0,
                image_height + 4.0,
                2.0,
                Color::rgb(218, 223, 232),
            );
            canvas.rect(image_x, image_y, image_width, image_height, WHITE);
            let target_scale =
                (image_width * window_scale / geometry.width.max(1.0)).clamp(0.05, 2.0);
            let scale_key = (target_scale * 1000.0).round() as u32;
            let key = RenderKey {
                page,
                scale_key,
                thumbnail: true,
            };
            self.request_render(id, page, target_scale, scale_key, true);
            if let Some(image) = self.tab(id).and_then(|tab| tab.rendered.get(&key).cloned()) {
                canvas.image(
                    &image.pixels,
                    image.width,
                    image.height,
                    image_x,
                    image_y,
                    image_width,
                    image_height,
                );
            } else {
                for line in 0..5 {
                    let line_y =
                        image_y + image_height * 0.42 + line as f32 * (image_height * 0.055);
                    canvas.rounded_rect(
                        image_x + image_width * 0.17,
                        line_y,
                        image_width * (0.66 - line as f32 * 0.04),
                        1.5,
                        1.0,
                        Color::rgb(230, 233, 238),
                    );
                }
            }
            let label = format!("Page {}", page + 1);
            canvas.text_ellipsis(
                &label,
                x + 20.0,
                row_y + 128.0,
                width - 84.0,
                9.0,
                if selected { ACCENT } else { MUTED },
                selected,
            );
            self.hotspots.push(Hotspot {
                rect: Rect {
                    x: x + 9.0,
                    y: row_y,
                    width: width - 18.0,
                    height: card_height,
                },
                action: Action::JumpToPage(id, page),
            });
            if info.editable {
                let move_up = Rect {
                    x: x + width - 54.0,
                    y: row_y + 111.0,
                    width: 20.0,
                    height: 20.0,
                };
                let move_down = Rect {
                    x: x + width - 31.0,
                    y: row_y + 111.0,
                    width: 20.0,
                    height: 20.0,
                };
                let can_move_up = can_reorder && page > 0;
                let can_move_down = can_reorder && page + 1 < info.page_count;
                for (rect, icon, enabled) in [
                    (move_up, "chevron-up", can_move_up),
                    (move_down, "chevron-down", can_move_down),
                ] {
                    canvas.rounded_rect(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        6.0,
                        Color::rgb(248, 249, 252),
                    );
                    canvas.border(rect.x, rect.y, rect.width, rect.height, BORDER, 1.0);
                    canvas.icon(
                        icon,
                        rect.x + 3.0,
                        rect.y + 3.0,
                        14.0,
                        if enabled { MUTED } else { BORDER },
                    );
                }
                if can_move_up {
                    self.hotspots.push(Hotspot {
                        rect: move_up,
                        action: Action::MovePage(id, page, page - 1),
                    });
                }
                if can_move_down {
                    self.hotspots.push(Hotspot {
                        rect: move_down,
                        action: Action::MovePage(id, page, page + 1),
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_page_view(
        &mut self,
        canvas: &mut Canvas,
        id: u64,
        center_left: f32,
        center_width: f32,
        body_top: f32,
        body_height: f32,
        width: f32,
        window_scale: f32,
    ) {
        canvas.rect(
            center_left,
            body_top,
            center_width,
            body_height,
            Color::rgb(235, 238, 244),
        );
        let Some(info) = self.tab(id).and_then(|tab| tab.info.clone()) else {
            let message = self.tab(id).and_then(|tab| tab.error.clone());
            let text = message.unwrap_or_else(|| "Opening your PDF locally…".to_string());
            canvas.rounded_rect(
                center_left + center_width * 0.5 - 178.0,
                body_top + body_height * 0.5 - 66.0,
                356.0,
                132.0,
                17.0,
                WHITE,
            );
            canvas.text(
                if self.tab(id).is_some_and(|tab| tab.error.is_some()) {
                    "Could not open this PDF"
                } else {
                    "Preparing your workspace"
                },
                center_left + center_width * 0.5 - 136.0,
                body_top + body_height * 0.5 - 14.0,
                14.0,
                INK,
                true,
            );
            canvas.text_ellipsis(
                &text,
                center_left + center_width * 0.5 - 136.0,
                body_top + body_height * 0.5 + 12.0,
                272.0,
                9.0,
                MUTED,
                false,
            );
            return;
        };
        let zoom = self.effective_zoom(id, width);
        let viewport_height = body_height;
        let mut scroll_y = self.tab(id).map(|tab| tab.scroll_y).unwrap_or(0.0);
        let vertical_gap = 24.0;
        let margin = 24.0;
        let scale = PAGE_SCALE * zoom;
        let content_height: f32 = info
            .pages
            .iter()
            .map(|page| page.height * scale + vertical_gap)
            .sum();
        let max_scroll = (content_height + margin * 2.0 - viewport_height).max(0.0);
        scroll_y = scroll_y.min(max_scroll);
        if let Some(tab) = self.tab_mut(id) {
            tab.scroll_y = scroll_y;
        }
        let mut offset = 0.0;
        for (page, geometry) in info.pages.iter().enumerate() {
            let page_width = geometry.width * scale;
            let page_height = geometry.height * scale;
            let page_x = center_left + (center_width - page_width) / 2.0;
            let page_y = body_top + margin + offset - scroll_y;
            offset += page_height + vertical_gap;
            if page_y + page_height < body_top - 1.0 || page_y > body_top + body_height {
                continue;
            }
            canvas.rounded_rect(
                page_x + 5.0,
                page_y + 7.0,
                page_width,
                page_height,
                2.0,
                Color::rgba(32, 42, 60, 28),
            );
            canvas.rect(page_x, page_y, page_width, page_height, WHITE);
            let scale_pixels = scale * window_scale;
            let scale_key = (scale_pixels * 1000.0).round() as u32;
            let key = RenderKey {
                page,
                scale_key,
                thumbnail: false,
            };
            self.request_render(id, page, scale_pixels, scale_key, false);
            if let Some(image) = self.tab(id).and_then(|tab| tab.rendered.get(&key).cloned()) {
                canvas.image(
                    &image.pixels,
                    image.width,
                    image.height,
                    page_x,
                    page_y,
                    page_width,
                    page_height,
                );
            } else {
                draw_page_placeholder(canvas, page_x, page_y, page_width, page_height, page + 1);
            }
            self.page_regions.push(PageRegion {
                page,
                rect: Rect {
                    x: page_x,
                    y: page_y,
                    width: page_width,
                    height: page_height,
                },
            });
            if let (Some((drag_page, start_x, start_y)), Some((end_x, end_y))) =
                (self.drag_start, self.drag_current)
                && drag_page == page
            {
                let start_x = page_x + start_x * page_width;
                let start_y = page_y + start_y * page_height;
                let end_x = page_x + end_x * page_width;
                let end_y = page_y + end_y * page_height;
                let left = start_x.min(end_x);
                let top = start_y.min(end_y);
                let selection_width = (start_x - end_x).abs();
                let selection_height = (start_y - end_y).abs();
                canvas.rounded_rect(
                    left,
                    top,
                    selection_width,
                    selection_height,
                    2.0,
                    Color::rgba(255, 210, 70, 85),
                );
                canvas.border(
                    left,
                    top,
                    selection_width,
                    selection_height,
                    Color::rgba(250, 176, 30, 220),
                    1.0,
                );
            }
            if let Some((stroke_page, points)) = self.ink_stroke.as_ref()
                && *stroke_page == page
            {
                if points.len() == 1 {
                    let (x, y) = points[0];
                    canvas.circle(
                        page_x + x * page_width,
                        page_y + y * page_height,
                        1.5,
                        ACCENT,
                    );
                } else {
                    for pair in points.windows(2) {
                        let (start_x, start_y) = pair[0];
                        let (end_x, end_y) = pair[1];
                        canvas.line(
                            page_x + start_x * page_width,
                            page_y + start_y * page_height,
                            page_x + end_x * page_width,
                            page_y + end_y * page_height,
                            ACCENT,
                            2.5,
                        );
                    }
                }
            }
        }
        self.update_current_page(id);
        if let Some(tab) = self.tab(id) {
            let status = match tab.tool {
                Tool::Select => "Select · scroll to browse pages",
                Tool::Highlight => "Highlight · drag over an area on the page",
                Tool::Note => "Note · click anywhere on the page to pin a comment",
                Tool::Pen => "Draw · drag to add a visible ink mark",
                Tool::Signature => "Fill & Sign · click the page to place a visible text signature",
            };
            canvas.rounded_rect(
                center_left + 15.0,
                body_top + body_height - 42.0,
                250.0,
                26.0,
                10.0,
                Color::rgba(27, 38, 56, 224),
            );
            canvas.text(
                status,
                center_left + 27.0,
                body_top + body_height - 25.0,
                8.5,
                WHITE,
                false,
            );
        }
    }

    fn draw_right_panel(
        &mut self,
        canvas: &mut Canvas,
        id: u64,
        x: f32,
        top: f32,
        width: f32,
        height: f32,
    ) {
        canvas.text("TOOLS", x + 16.0, top + 23.0, 9.0, MUTED, true);
        canvas.text("Quick actions", x + 16.0, top + 45.0, 14.0, INK, true);
        let search_hits = self
            .tab(id)
            .map(|tab| tab.search_hits.clone())
            .unwrap_or_default();
        let search_query = self
            .tab(id)
            .map(|tab| tab.search_query.clone())
            .unwrap_or_default();
        let extracted = self.tab(id).and_then(|tab| tab.extracted_text.clone());
        let extracted_page = self.tab(id).map(|tab| tab.extracted_page + 1).unwrap_or(1);
        let active_tool = self.tab(id).map(|tab| tab.tool).unwrap_or(Tool::Select);
        let can_edit = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| info.editable);
        let page_count = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .map(|info| info.page_count)
            .unwrap_or(0);
        let can_delete_page = can_edit && page_count > 1;
        let can_insert_pages =
            can_edit && !self.tab(id).is_some_and(|tab| tab.page_operation_pending);
        let note_draft = self
            .tab(id)
            .map(|tab| tab.note_draft.clone())
            .unwrap_or_default();
        let signature_draft = self
            .tab(id)
            .map(|tab| tab.signature_draft.clone())
            .unwrap_or_default();
        if !search_query.is_empty() && self.focus == Some(TextTarget::DocumentSearch(id)) {
            canvas.rounded_rect(
                x + 14.0,
                top + 58.0,
                width - 28.0,
                64.0,
                11.0,
                Color::rgb(248, 247, 255),
            );
            canvas.text(
                "Press Enter to search",
                x + 25.0,
                top + 82.0,
                10.0,
                ACCENT,
                true,
            );
            canvas.text_ellipsis(
                &search_query,
                x + 25.0,
                top + 102.0,
                width - 55.0,
                9.0,
                MUTED,
                false,
            );
        } else if !search_query.is_empty() && !search_hits.is_empty() {
            canvas.rounded_rect(
                x + 14.0,
                top + 58.0,
                width - 28.0,
                63.0,
                11.0,
                Color::rgb(248, 247, 255),
            );
            canvas.text(
                &format!(
                    "Found on {} page{}",
                    search_hits.len(),
                    if search_hits.len() == 1 { "" } else { "s" }
                ),
                x + 25.0,
                top + 82.0,
                10.0,
                ACCENT,
                true,
            );
            canvas.text_ellipsis(
                &search_query,
                x + 25.0,
                top + 102.0,
                width - 55.0,
                9.0,
                MUTED,
                false,
            );
            for (index, page) in search_hits.iter().enumerate().take(3) {
                let y = top + 132.0 + index as f32 * 30.0;
                canvas.text(
                    &format!("Match on page {}", page + 1),
                    x + 24.0,
                    y + 15.0,
                    9.0,
                    INK,
                    false,
                );
                self.hotspots.push(Hotspot {
                    rect: Rect {
                        x: x + 14.0,
                        y: y - 5.0,
                        width: width - 28.0,
                        height: 25.0,
                    },
                    action: Action::JumpToPage(id, *page),
                });
            }
        } else if !search_query.is_empty() {
            canvas.rounded_rect(
                x + 14.0,
                top + 58.0,
                width - 28.0,
                54.0,
                11.0,
                Color::rgb(248, 247, 255),
            );
            canvas.text("No matching pages", x + 25.0, top + 82.0, 10.0, MUTED, true);
        }

        let mut card_y = top + 62.0;
        if !search_query.is_empty() {
            card_y += if search_hits.is_empty() { 114.0 } else { 150.0 };
        }
        let card_w = width - 28.0;
        if active_tool == Tool::Note {
            let draft_rect = Rect {
                x: x + 14.0,
                y: card_y,
                width: card_w,
                height: 48.0,
            };
            canvas.rounded_rect(
                draft_rect.x,
                draft_rect.y,
                draft_rect.width,
                draft_rect.height,
                11.0,
                Color::rgb(248, 247, 255),
            );
            canvas.border(
                draft_rect.x,
                draft_rect.y,
                draft_rect.width,
                draft_rect.height,
                Color::rgb(222, 218, 255),
                1.0,
            );
            canvas.text(
                "NOTE TEXT",
                draft_rect.x + 10.0,
                draft_rect.y + 15.0,
                7.0,
                ACCENT,
                true,
            );
            let value = if note_draft.is_empty() {
                "Type a short comment"
            } else {
                &note_draft
            };
            canvas.text_ellipsis(
                value,
                draft_rect.x + 10.0,
                draft_rect.y + 34.0,
                draft_rect.width - 18.0,
                8.5,
                if note_draft.is_empty() { MUTED } else { INK },
                false,
            );
            self.hotspots.push(Hotspot {
                rect: draft_rect,
                action: Action::FocusNoteDraft(id),
            });
            card_y += 58.0;
        } else if active_tool == Tool::Signature {
            let draft_rect = Rect {
                x: x + 14.0,
                y: card_y,
                width: card_w,
                height: 48.0,
            };
            canvas.rounded_rect(
                draft_rect.x,
                draft_rect.y,
                draft_rect.width,
                draft_rect.height,
                11.0,
                Color::rgb(248, 247, 255),
            );
            canvas.border(
                draft_rect.x,
                draft_rect.y,
                draft_rect.width,
                draft_rect.height,
                Color::rgb(222, 218, 255),
                1.0,
            );
            canvas.text(
                "SIGNATURE TEXT",
                draft_rect.x + 10.0,
                draft_rect.y + 15.0,
                7.0,
                ACCENT,
                true,
            );
            let value = if signature_draft.is_empty() {
                "Type your name"
            } else {
                &signature_draft
            };
            canvas.text_ellipsis(
                value,
                draft_rect.x + 10.0,
                draft_rect.y + 34.0,
                draft_rect.width - 18.0,
                8.5,
                if signature_draft.is_empty() {
                    MUTED
                } else {
                    INK
                },
                false,
            );
            self.hotspots.push(Hotspot {
                rect: draft_rect,
                action: Action::FocusSignatureDraft(id),
            });
            canvas.text(
                "Visible text only · not a certificate signature",
                x + 16.0,
                card_y + 63.0,
                7.5,
                MUTED,
                false,
            );
            card_y += 72.0;
        }
        canvas.rounded_rect(
            x + 14.0,
            card_y,
            card_w,
            112.0,
            13.0,
            Color::rgb(250, 250, 253),
        );
        canvas.border(x + 14.0, card_y, card_w, 112.0, BORDER, 1.0);
        canvas.rounded_rect(x + 26.0, card_y + 14.0, 33.0, 33.0, 10.0, ACCENT_LIGHT);
        canvas.icon("highlight", x + 34.0, card_y + 22.0, 17.0, ACCENT);
        canvas.text("Comment", x + 70.0, card_y + 27.0, 11.0, INK, true);
        canvas.text(
            "Mark up a passage",
            x + 70.0,
            card_y + 43.0,
            9.0,
            MUTED,
            false,
        );
        let highlight_button = Rect {
            x: x + 26.0,
            y: card_y + 61.0,
            width: (card_w - 34.0) / 2.0,
            height: 34.0,
        };
        let note_button = Rect {
            x: highlight_button.x + highlight_button.width + 8.0,
            y: highlight_button.y,
            width: highlight_button.width,
            height: 34.0,
        };
        let comment_style = if can_edit {
            ButtonStyle::Secondary
        } else {
            ButtonStyle::Tertiary
        };
        draw_button(
            canvas,
            highlight_button,
            "Highlight",
            None,
            comment_style,
            self.pointer,
        );
        draw_button(
            canvas,
            note_button,
            "Add note",
            None,
            comment_style,
            self.pointer,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: highlight_button,
                action: Action::ToggleTool(id, Tool::Highlight),
            });
            self.hotspots.push(Hotspot {
                rect: note_button,
                action: Action::ToggleTool(id, Tool::Note),
            });
        }

        card_y += 124.0;
        canvas.rounded_rect(
            x + 14.0,
            card_y,
            card_w,
            126.0,
            13.0,
            Color::rgb(250, 250, 253),
        );
        canvas.border(x + 14.0, card_y, card_w, 126.0, BORDER, 1.0);
        canvas.rounded_rect(
            x + 26.0,
            card_y + 14.0,
            33.0,
            33.0,
            10.0,
            Color::rgb(232, 244, 239),
        );
        canvas.icon("file", x + 34.0, card_y + 22.0, 17.0, GREEN);
        canvas.text("Organize pages", x + 70.0, card_y + 27.0, 10.0, INK, true);
        canvas.text(
            "Rotate, move, or remove pages",
            x + 70.0,
            card_y + 43.0,
            8.5,
            MUTED,
            false,
        );
        let rotate_left = Rect {
            x: x + 26.0,
            y: card_y + 62.0,
            width: 37.0,
            height: 38.0,
        };
        let rotate_right = Rect {
            x: x + 70.0,
            y: card_y + 62.0,
            width: 37.0,
            height: 38.0,
        };
        let delete = Rect {
            x: x + 114.0,
            y: card_y + 62.0,
            width: (card_w - 100.0).max(38.0),
            height: 38.0,
        };
        canvas.rounded_rect(
            rotate_left.x,
            rotate_left.y,
            rotate_left.width,
            rotate_left.height,
            9.0,
            WHITE,
        );
        canvas.border(
            rotate_left.x,
            rotate_left.y,
            rotate_left.width,
            rotate_left.height,
            BORDER,
            1.0,
        );
        canvas.icon(
            "rotate",
            rotate_left.x + 10.0,
            rotate_left.y + 10.0,
            18.0,
            if can_edit { MUTED } else { BORDER },
        );
        canvas.rounded_rect(
            rotate_right.x,
            rotate_right.y,
            rotate_right.width,
            rotate_right.height,
            9.0,
            WHITE,
        );
        canvas.border(
            rotate_right.x,
            rotate_right.y,
            rotate_right.width,
            rotate_right.height,
            BORDER,
            1.0,
        );
        canvas.icon(
            "rotate",
            rotate_right.x + 10.0,
            rotate_right.y + 10.0,
            18.0,
            if can_edit { MUTED } else { BORDER },
        );
        canvas.rounded_rect(delete.x, delete.y, delete.width, delete.height, 9.0, WHITE);
        canvas.border(delete.x, delete.y, delete.width, delete.height, BORDER, 1.0);
        canvas.icon(
            "trash",
            delete.x + 8.0,
            delete.y + 10.0,
            17.0,
            if can_delete_page { RED } else { BORDER },
        );
        canvas.text(
            "Remove",
            delete.x + 27.0,
            delete.y + 23.0,
            8.5,
            if can_delete_page { RED } else { MUTED },
            true,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: rotate_left,
                action: Action::RotatePage(id, -90),
            });
            self.hotspots.push(Hotspot {
                rect: rotate_right,
                action: Action::RotatePage(id, 90),
            });
        }
        if can_delete_page {
            self.hotspots.push(Hotspot {
                rect: delete,
                action: Action::AskDeletePage(id),
            });
        }
        let insert_pages = Rect {
            x: x + 26.0,
            y: card_y + 103.0,
            width: card_w - 24.0,
            height: 21.0,
        };
        draw_button(
            canvas,
            insert_pages,
            "Insert pages from PDF",
            Some("file"),
            if can_insert_pages {
                ButtonStyle::Secondary
            } else {
                ButtonStyle::Tertiary
            },
            self.pointer,
        );
        if can_insert_pages {
            self.hotspots.push(Hotspot {
                rect: insert_pages,
                action: Action::InsertPagesFromFile(id),
            });
        }

        card_y += 138.0;
        canvas.rounded_rect(
            x + 14.0,
            card_y,
            card_w,
            156.0,
            13.0,
            Color::rgb(250, 250, 253),
        );
        canvas.border(x + 14.0, card_y, card_w, 156.0, BORDER, 1.0);
        canvas.rounded_rect(
            x + 26.0,
            card_y + 13.0,
            33.0,
            33.0,
            10.0,
            Color::rgb(237, 244, 251),
        );
        canvas.icon(
            "download",
            x + 34.0,
            card_y + 21.0,
            17.0,
            Color::rgb(58, 126, 187),
        );
        canvas.text("Export", x + 70.0, card_y + 27.0, 11.0, INK, true);
        canvas.text(
            "Export pages as PNG or PDF",
            x + 70.0,
            card_y + 43.0,
            8.5,
            MUTED,
            false,
        );
        let export_png = Rect {
            x: x + 26.0,
            y: card_y + 54.0,
            width: card_w - 24.0,
            height: 27.0,
        };
        draw_button(
            canvas,
            export_png,
            "Export current page as PNG",
            None,
            ButtonStyle::Secondary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: export_png,
            action: Action::ExportPng(id),
        });
        let export_pdf = Rect {
            x: x + 26.0,
            y: card_y + 86.0,
            width: card_w - 24.0,
            height: 27.0,
        };
        draw_button(
            canvas,
            export_pdf,
            "Extract current page to PDF",
            None,
            if can_edit {
                ButtonStyle::Secondary
            } else {
                ButtonStyle::Tertiary
            },
            self.pointer,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: export_pdf,
                action: Action::ExportPagePdf(id),
            });
        }
        let export_range = Rect {
            x: x + 26.0,
            y: card_y + 118.0,
            width: card_w - 24.0,
            height: 26.0,
        };
        draw_button(
            canvas,
            export_range,
            "Export page range…",
            None,
            if can_edit {
                ButtonStyle::Secondary
            } else {
                ButtonStyle::Tertiary
            },
            self.pointer,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: export_range,
                action: Action::ExportPageRange(id),
            });
        }

        card_y += 168.0;
        let text_button_gap = 6.0;
        let text_button_width = (card_w - text_button_gap) / 2.0;
        let extract = Rect {
            x: x + 14.0,
            y: card_y,
            width: text_button_width,
            height: 39.0,
        };
        let export_all_text = Rect {
            x: extract.x + text_button_width + text_button_gap,
            y: card_y,
            width: text_button_width,
            height: 39.0,
        };
        let text_button_style = if can_edit {
            ButtonStyle::Secondary
        } else {
            ButtonStyle::Tertiary
        };
        draw_button(
            canvas,
            extract,
            "Page text",
            Some("file"),
            text_button_style,
            self.pointer,
        );
        draw_button(
            canvas,
            export_all_text,
            "All text",
            Some("download"),
            text_button_style,
            self.pointer,
        );
        if can_edit {
            self.hotspots.push(Hotspot {
                rect: extract,
                action: Action::ExtractText(id),
            });
            self.hotspots.push(Hotspot {
                rect: export_all_text,
                action: Action::ExportDocumentText(id),
            });
        }
        if extracted.is_some() {
            let save_text = Rect {
                x: x + 14.0,
                y: card_y + 44.0,
                width: card_w,
                height: 30.0,
            };
            draw_button(
                canvas,
                save_text,
                "Save extracted text as TXT",
                Some("download"),
                ButtonStyle::Secondary,
                self.pointer,
            );
            self.hotspots.push(Hotspot {
                rect: save_text,
                action: Action::SaveExtractedText(id),
            });
        }
        if let Some(text) = extracted {
            let preview_y = card_y + 82.0;
            let preview_height = (height - (preview_y - top) - 12.0).clamp(40.0, 145.0);
            canvas.rounded_rect(
                x + 14.0,
                preview_y,
                card_w,
                preview_height,
                11.0,
                Color::rgb(247, 248, 251),
            );
            canvas.text(
                &format!("EXTRACTED TEXT · PAGE {extracted_page}"),
                x + 24.0,
                preview_y + 18.0,
                8.0,
                MUTED,
                true,
            );
            let preview = text
                .chars()
                .take(128)
                .collect::<String>()
                .replace('\n', " ");
            canvas.text_ellipsis(
                &preview,
                x + 24.0,
                preview_y + 40.0,
                card_w - 20.0,
                9.0,
                INK,
                false,
            );
        }
    }

    fn draw_status_bar(&mut self, canvas: &mut Canvas, width: f32, height: f32) {
        let y = height - STATUS_HEIGHT;
        canvas.rect(0.0, y, width, STATUS_HEIGHT, WHITE);
        canvas.rect(0.0, y, width, 1.0, BORDER);
        canvas.circle(18.0, y + 14.0, 3.0, GREEN);
        canvas.text(&self.status_message, 30.0, y + 18.0, 8.5, MUTED, false);
        let help = Rect {
            x: width - 78.0,
            y: y + 3.0,
            width: 64.0,
            height: 21.0,
        };
        canvas.text("About", help.x + 17.0, y + 17.0, 8.5, MUTED, false);
        self.hotspots.push(Hotspot {
            rect: help,
            action: Action::ShowAbout,
        });
    }

    fn draw_notice(&mut self, canvas: &mut Canvas, width: f32, height: f32) {
        let Some((message, error)) = self.notice.as_ref() else {
            return;
        };
        let card_width = width.min(450.0);
        let x = (width - card_width) / 2.0;
        let y = height - STATUS_HEIGHT - 60.0;
        canvas.rounded_rect(
            x,
            y,
            card_width,
            42.0,
            12.0,
            if *error {
                Color::rgb(255, 239, 239)
            } else {
                Color::rgb(236, 249, 244)
            },
        );
        canvas.border(
            x,
            y,
            card_width,
            42.0,
            if *error {
                Color::rgb(242, 206, 207)
            } else {
                Color::rgb(207, 236, 225)
            },
            1.0,
        );
        canvas.circle(x + 18.0, y + 21.0, 4.0, if *error { RED } else { GREEN });
        canvas.text_ellipsis(
            message,
            x + 32.0,
            y + 26.0,
            card_width - 60.0,
            9.0,
            if *error { RED } else { INK },
            false,
        );
        self.hotspots.push(Hotspot {
            rect: Rect {
                x,
                y,
                width: card_width,
                height: 42.0,
            },
            action: Action::DismissNotice,
        });
    }

    fn draw_page_range_modal(&mut self, canvas: &mut Canvas, width: f32, height: f32, id: u64) {
        let modal_width = 404.0_f32.min(width - 36.0);
        let modal_height = 248.0;
        let modal_x = (width - modal_width) / 2.0;
        let modal_y = (height - modal_height) / 2.0;
        let range = self
            .tab(id)
            .map(|tab| tab.export_page_range.clone())
            .unwrap_or_default();
        let page_count = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .map(|info| info.page_count)
            .unwrap_or(0);
        let target = TextTarget::ExportPageRange(id);
        canvas.rounded_rect(modal_x, modal_y, modal_width, modal_height, 18.0, WHITE);
        canvas.text(
            "Export a page range",
            modal_x + 26.0,
            modal_y + 42.0,
            17.0,
            INK,
            true,
        );
        canvas.text_ellipsis(
            &format!("Choose pages from 1 to {page_count} to save as a new PDF."),
            modal_x + 26.0,
            modal_y + 68.0,
            modal_width - 52.0,
            9.0,
            MUTED,
            false,
        );
        let field = Rect {
            x: modal_x + 26.0,
            y: modal_y + 91.0,
            width: modal_width - 52.0,
            height: 48.0,
        };
        canvas.rounded_rect(field.x, field.y, field.width, field.height, 10.0, BG);
        canvas.border(
            field.x,
            field.y,
            field.width,
            field.height,
            if self.focus == Some(target) {
                ACCENT
            } else {
                BORDER
            },
            1.0,
        );
        canvas.text("PAGES", field.x + 11.0, field.y + 15.0, 7.0, MUTED, true);
        canvas.text_ellipsis(
            if range.is_empty() { "e.g. 2-6" } else { &range },
            field.x + 11.0,
            field.y + 35.0,
            field.width - 22.0,
            9.0,
            if range.is_empty() { MUTED } else { INK },
            false,
        );
        self.hotspots.push(Hotspot {
            rect: field,
            action: Action::FocusExportPageRange(id),
        });
        canvas.text(
            "Enter one page (4) or an inclusive range (2-6).",
            modal_x + 26.0,
            modal_y + 163.0,
            8.5,
            MUTED,
            false,
        );
        let cancel = Rect {
            x: modal_x + 24.0,
            y: modal_y + 187.0,
            width: 112.0,
            height: 38.0,
        };
        let export = Rect {
            x: modal_x + modal_width - 150.0,
            y: modal_y + 187.0,
            width: 124.0,
            height: 38.0,
        };
        draw_button(
            canvas,
            cancel,
            "Cancel",
            None,
            ButtonStyle::Secondary,
            self.pointer,
        );
        draw_button(
            canvas,
            export,
            "Export PDF",
            None,
            ButtonStyle::Primary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: cancel,
            action: Action::CancelModal,
        });
        self.hotspots.push(Hotspot {
            rect: export,
            action: Action::ConfirmExportPageRange(id),
        });
    }

    fn draw_password_modal(&mut self, canvas: &mut Canvas, width: f32, height: f32, id: u64) {
        let modal_width = 420.0_f32.min(width - 36.0);
        let modal_height = 250.0;
        let modal_x = (width - modal_width) / 2.0;
        let modal_y = (height - modal_height) / 2.0;
        let (password, rejected, pending) = self
            .tab(id)
            .map(|tab| {
                (
                    tab.password_input.clone(),
                    tab.password_rejected,
                    tab.password_check_pending,
                )
            })
            .unwrap_or_default();
        let target = TextTarget::PasswordInput(id);
        canvas.rounded_rect(modal_x, modal_y, modal_width, modal_height, 18.0, WHITE);
        canvas.text(
            "Password-protected PDF",
            modal_x + 26.0,
            modal_y + 39.0,
            17.0,
            INK,
            true,
        );
        canvas.text_ellipsis(
            "Your password is checked locally and never sent anywhere.",
            modal_x + 26.0,
            modal_y + 64.0,
            modal_width - 52.0,
            9.0,
            MUTED,
            false,
        );
        let field = Rect {
            x: modal_x + 26.0,
            y: modal_y + 82.0,
            width: modal_width - 52.0,
            height: 54.0,
        };
        canvas.rounded_rect(field.x, field.y, field.width, field.height, 10.0, BG);
        canvas.border(
            field.x,
            field.y,
            field.width,
            field.height,
            if self.focus == Some(target) {
                ACCENT
            } else {
                BORDER
            },
            1.0,
        );
        canvas.text("PASSWORD", field.x + 11.0, field.y + 16.0, 7.0, MUTED, true);
        let masked = "*".repeat(password.chars().count().min(64));
        canvas.text_ellipsis(
            if masked.is_empty() {
                "Enter password"
            } else {
                &masked
            },
            field.x + 11.0,
            field.y + 39.0,
            field.width - 22.0,
            9.0,
            if masked.is_empty() { MUTED } else { INK },
            false,
        );
        self.hotspots.push(Hotspot {
            rect: field,
            action: Action::FocusPasswordInput(id),
        });
        let status = if rejected {
            "Incorrect password. Please try again."
        } else {
            "Legacy RC4 only; modern AES encryption is not supported yet."
        };
        canvas.text_ellipsis(
            status,
            modal_x + 26.0,
            modal_y + 160.0,
            modal_width - 52.0,
            8.5,
            if rejected { RED } else { MUTED },
            false,
        );
        let cancel = Rect {
            x: modal_x + 24.0,
            y: modal_y + 190.0,
            width: 112.0,
            height: 38.0,
        };
        let open = Rect {
            x: modal_x + modal_width - 150.0,
            y: modal_y + 190.0,
            width: 124.0,
            height: 38.0,
        };
        draw_button(
            canvas,
            cancel,
            "Cancel",
            None,
            ButtonStyle::Secondary,
            self.pointer,
        );
        draw_button(
            canvas,
            open,
            if pending { "Checking…" } else { "Open PDF" },
            None,
            ButtonStyle::Primary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: cancel,
            action: Action::CancelModal,
        });
        self.hotspots.push(Hotspot {
            rect: open,
            action: Action::ConfirmPassword(id),
        });
    }

    fn draw_modal(&mut self, canvas: &mut Canvas, width: f32, height: f32) {
        let Some(modal) = self.modal else {
            return;
        };
        canvas.rect(0.0, 0.0, width, height, Color::rgba(18, 27, 43, 115));
        if let Modal::ExportPageRange(id) = modal {
            self.draw_page_range_modal(canvas, width, height, id);
            return;
        }
        if let Modal::PasswordEntry(id) = modal {
            self.draw_password_modal(canvas, width, height, id);
            return;
        }
        let (title, detail, primary, primary_action, secondary, secondary_action) = match modal {
            Modal::UnsavedClose(id) => (
                "Save your changes?",
                "Your PDF has changes that have not been saved yet.",
                "Save",
                Action::ConfirmSave(id),
                "Discard",
                Action::ConfirmDiscard(id),
            ),
            Modal::UnsavedQuit(id) => (
                "Changes are not saved",
                "Choose what to do before closing AcroForge.",
                "Save and close",
                Action::ConfirmQuitSave(id),
                "Discard",
                Action::ConfirmQuitDiscard(id),
            ),
            Modal::DeletePage(id, page) => (
                "Remove this page?",
                "This change affects the open document until you save the PDF.",
                "Remove page",
                Action::DeletePage(id, page),
                "Cancel",
                Action::CancelModal,
            ),
            Modal::ExportPageRange(id) => (
                "Export a page range",
                "Choose pages to save in a new PDF.",
                "Export",
                Action::ConfirmExportPageRange(id),
                "Cancel",
                Action::CancelModal,
            ),
            Modal::PasswordEntry(_) => unreachable!("password entry has its own modal"),
            Modal::About => (
                "AcroForge",
                "A native PDF workspace by Tervixa.corp · Tervixa Forge. Files stay on your device.",
                "Done",
                Action::CancelModal,
                "",
                Action::CancelModal,
            ),
        };
        let modal_width = 404.0_f32.min(width - 36.0);
        let modal_x = (width - modal_width) / 2.0;
        let modal_y = (height - 208.0) / 2.0;
        canvas.rounded_rect(modal_x, modal_y, modal_width, 208.0, 18.0, WHITE);
        canvas.text(title, modal_x + 26.0, modal_y + 44.0, 17.0, INK, true);
        let mut detail_text = detail.to_string();
        if let Modal::DeletePage(_, page) = modal {
            detail_text = format!("Remove page {} from the open document?", page + 1);
        }
        canvas.text_ellipsis(
            &detail_text,
            modal_x + 26.0,
            modal_y + 73.0,
            modal_width - 52.0,
            10.0,
            MUTED,
            false,
        );
        let primary_rect = Rect {
            x: modal_x + modal_width - 150.0,
            y: modal_y + 144.0,
            width: 124.0,
            height: 38.0,
        };
        draw_button(
            canvas,
            primary_rect,
            primary,
            None,
            ButtonStyle::Primary,
            self.pointer,
        );
        self.hotspots.push(Hotspot {
            rect: primary_rect,
            action: primary_action,
        });
        if !secondary.is_empty() {
            let secondary_rect = Rect {
                x: modal_x + 24.0,
                y: modal_y + 144.0,
                width: 112.0,
                height: 38.0,
            };
            draw_button(
                canvas,
                secondary_rect,
                secondary,
                None,
                ButtonStyle::Secondary,
                self.pointer,
            );
            self.hotspots.push(Hotspot {
                rect: secondary_rect,
                action: secondary_action,
            });
        }
        if matches!(modal, Modal::UnsavedClose(_) | Modal::UnsavedQuit(_)) {
            let cancel_rect = Rect {
                x: modal_x + modal_width - 270.0,
                y: modal_y + 144.0,
                width: 106.0,
                height: 38.0,
            };
            draw_button(
                canvas,
                cancel_rect,
                "Cancel",
                None,
                ButtonStyle::Tertiary,
                self.pointer,
            );
            self.hotspots.push(Hotspot {
                rect: cancel_rect,
                action: Action::CancelModal,
            });
        }
    }

    fn mouse_down(&mut self) {
        if let Some(action) = self.hit_action(self.pointer.0, self.pointer.1) {
            self.handle_action(action);
            return;
        }
        if self.modal.is_some() {
            return;
        }
        self.focus = None;
        let page_hit = self
            .page_regions
            .iter()
            .find(|region| region.rect.contains(self.pointer.0, self.pointer.1))
            .copied();
        let Some(page_hit) = page_hit else {
            return;
        };
        let Some(id) = self.active_id else {
            return;
        };
        let Some(tab) = self.tab(id) else {
            return;
        };
        let tool = tab.tool;
        let normalized_x =
            ((self.pointer.0 - page_hit.rect.x) / page_hit.rect.width).clamp(0.0, 1.0);
        let normalized_y =
            ((self.pointer.1 - page_hit.rect.y) / page_hit.rect.height).clamp(0.0, 1.0);
        match tool {
            Tool::Select => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.current_page = page_hit.page;
                    tab.page_input = (page_hit.page + 1).to_string();
                }
            }
            Tool::Highlight => {
                if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
                    self.show_notice(
                        "Wait for the current PDF change to finish first".to_string(),
                        true,
                    );
                    return;
                }
                self.drag_start = Some((page_hit.page, normalized_x, normalized_y));
                self.drag_current = Some((normalized_x, normalized_y));
                self.focus = None;
            }
            Tool::Note => {
                if !self.begin_page_operation(id) {
                    self.show_notice(
                        "Wait for the current PDF change to finish first".to_string(),
                        true,
                    );
                    return;
                }
                let contents = self
                    .tab(id)
                    .map(|tab| tab.note_draft.clone())
                    .unwrap_or_else(|| "Review this passage".to_string());
                self.worker.send(WorkerCommand::AddNote {
                    id,
                    page: page_hit.page,
                    x: normalized_x,
                    y: normalized_y,
                    contents,
                });
                self.status_message = "Adding note to this page…".to_string();
            }
            Tool::Pen => {
                let can_draw = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| info.editable)
                        && !tab.page_operation_pending
                });
                if !can_draw {
                    self.show_notice(
                        "Wait for the current PDF change to finish before drawing".to_string(),
                        true,
                    );
                    return;
                }
                self.ink_stroke = Some((page_hit.page, vec![(normalized_x, normalized_y)]));
                self.focus = None;
            }
            Tool::Signature => {
                let signature = self
                    .tab(id)
                    .map(|tab| tab.signature_draft.trim().to_string())
                    .unwrap_or_default();
                if signature.is_empty() {
                    self.focus = Some(TextTarget::SignatureDraft(id));
                    self.show_notice(
                        "Type your name in the Fill & Sign panel first".to_string(),
                        true,
                    );
                    return;
                }
                if !self.begin_page_operation(id) {
                    self.show_notice(
                        "Wait for the current PDF change to finish first".to_string(),
                        true,
                    );
                    return;
                }
                self.worker.send(WorkerCommand::AddSignature {
                    id,
                    page: page_hit.page,
                    x: normalized_x,
                    y: normalized_y,
                    name: signature,
                });
                self.status_message = "Placing a visible text signature…".to_string();
            }
        }
    }

    fn mouse_up(&mut self) {
        if let Some((page, points)) = self.ink_stroke.take() {
            let Some(id) = self.active_id else {
                return;
            };
            if points.len() < 2 {
                self.show_notice(
                    "Drag on the page to draw a visible ink mark".to_string(),
                    false,
                );
                return;
            }
            if !self.begin_page_operation(id) {
                self.show_notice(
                    "Wait for the current PDF change to finish first".to_string(),
                    true,
                );
                return;
            }
            self.worker.send(WorkerCommand::AddInk { id, page, points });
            self.status_message = "Adding ink mark to this page…".to_string();
            return;
        }
        let Some((page, start_x, start_y)) = self.drag_start.take() else {
            self.drag_current = None;
            return;
        };
        let (end_x, end_y) = self.drag_current.take().unwrap_or((start_x, start_y));
        let left = start_x.min(end_x);
        let right = start_x.max(end_x);
        let top = start_y.min(end_y);
        let bottom = start_y.max(end_y);
        let Some(id) = self.active_id else {
            return;
        };
        if right - left < 0.008 || bottom - top < 0.008 {
            self.show_notice("Drag a larger area to add a highlight".to_string(), true);
            return;
        }
        if !self.begin_page_operation(id) {
            self.show_notice(
                "Wait for the current PDF change to finish first".to_string(),
                true,
            );
            return;
        }
        self.worker.send(WorkerCommand::AddHighlight {
            id,
            page,
            rect: [left, top, right, bottom],
            contents: "Highlighted in AcroForge".to_string(),
        });
        self.status_message = "Adding highlight…".to_string();
    }

    fn apply_history(&mut self, id: u64, undo: bool) {
        let available = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .is_some_and(|info| info.editable && if undo { info.can_undo } else { info.can_redo });
        if !available {
            return;
        }
        if !self.begin_page_operation(id) {
            self.show_notice(
                "Wait for the current PDF change to finish first".to_string(),
                true,
            );
            return;
        }
        self.worker.send(if undo {
            WorkerCommand::Undo { id }
        } else {
            WorkerCommand::Redo { id }
        });
        self.status_message = if undo {
            "Undoing the last PDF change…".to_string()
        } else {
            "Redoing the last PDF change…".to_string()
        };
    }

    fn begin_page_operation(&mut self, id: u64) -> bool {
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        if tab.page_operation_pending || !tab.info.as_ref().is_some_and(|info| info.editable) {
            return false;
        }
        tab.page_operation_dirty_before = Some(tab.dirty);
        tab.page_operation_pending = true;
        tab.dirty = true;
        true
    }

    fn finish_page_operation(&mut self, id: u64, succeeded: bool) {
        if let Some(tab) = self.tab_mut(id) {
            tab.page_operation_pending = false;
            if succeeded {
                tab.page_operation_dirty_before = None;
                tab.dirty = true;
            } else if let Some(dirty_before) = tab.page_operation_dirty_before.take() {
                tab.dirty = dirty_before;
            }
        }
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::OpenFile => self.open_dialog(Tool::Select),
            Action::OpenFileWithTool(tool) => self.open_dialog(tool),
            Action::OpenRecent(path) => self.open_path(path, Tool::Select),
            Action::SwitchTab(id) => {
                self.active_id = Some(id);
                self.focus = None;
                if self.tab(id).is_some_and(|tab| tab.password_required) {
                    self.modal = Some(Modal::PasswordEntry(id));
                    self.focus = Some(TextTarget::PasswordInput(id));
                } else {
                    self.modal = None;
                }
            }
            Action::CloseTab(id) => self.close_tab(id),
            Action::GoHome => {
                self.active_id = None;
                self.focus = None;
                self.modal = None;
            }
            Action::Save => {
                if let Some(id) = self.active_id {
                    self.save_document(id, None);
                }
            }
            Action::SaveAs => self.save_as_dialog(),
            Action::Undo(id) => self.apply_history(id, true),
            Action::Redo(id) => self.apply_history(id, false),
            Action::FocusHomeSearch => {
                self.focus = Some(TextTarget::HomeSearch);
            }
            Action::FocusDocumentSearch(id) => {
                if self.ensure_document_searchable(id) {
                    self.focus = Some(TextTarget::DocumentSearch(id));
                    if let Some(tab) = self.tab_mut(id) {
                        tab.extracted_text = None;
                    }
                } else {
                    self.focus = None;
                }
            }
            Action::FocusPageNumber(id) => {
                self.focus = Some(TextTarget::PageNumber(id));
                if let Some(tab) = self.tab_mut(id) {
                    tab.page_input.clear();
                }
            }
            Action::FocusNoteDraft(id) => self.focus = Some(TextTarget::NoteDraft(id)),
            Action::FocusSignatureDraft(id) => {
                self.focus = Some(TextTarget::SignatureDraft(id));
            }
            Action::FocusExportPageRange(id) => {
                self.focus = Some(TextTarget::ExportPageRange(id));
                if let Some(tab) = self.tab_mut(id) {
                    tab.export_page_range.clear();
                }
            }
            Action::FocusPasswordInput(id) => {
                if self.tab(id).is_some_and(|tab| !tab.password_check_pending) {
                    self.focus = Some(TextTarget::PasswordInput(id));
                    if let Some(tab) = self.tab_mut(id) {
                        tab.password_rejected = false;
                    }
                }
            }
            Action::ConfirmPassword(id) => self.submit_password(id),
            Action::PreviousPage(id) => self.previous_page(id),

            Action::NextPage(id) => self.next_page(id),
            Action::JumpToPage(id, page) => self.go_to_page(id, page),
            Action::ZoomIn(id) => self.adjust_zoom(id, 0.1),
            Action::ZoomOut(id) => self.adjust_zoom(id, -0.1),
            Action::FitPage(id) => self.fit_page(id),
            Action::ToggleSidebar(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.sidebar_open = !tab.sidebar_open;
                }
            }
            Action::SetSidebarMode(id, mode) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.sidebar_mode = mode;
                    tab.sidebar_scroll = 0.0;
                }
            }
            Action::ToggleTool(id, tool) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.tool = if tab.tool == tool { Tool::Select } else { tool };
                    self.focus = None;
                }
            }
            Action::RotatePage(id, degrees) => {
                let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                let can_rotate = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| {
                        info.editable && !tab.page_operation_pending && page < info.page_count
                    })
                });
                if can_rotate && self.begin_page_operation(id) {
                    self.worker
                        .send(WorkerCommand::RotatePage { id, page, degrees });
                    self.status_message = "Updating page orientation…".to_string();
                }
            }
            Action::AskDeletePage(id) => {
                let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                self.modal = Some(Modal::DeletePage(id, page));
            }
            Action::DeletePage(id, page) => {
                self.modal = None;
                let can_delete = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| {
                        info.editable
                            && !tab.page_operation_pending
                            && info.page_count > 1
                            && page < info.page_count
                    })
                });
                if can_delete && self.begin_page_operation(id) {
                    self.worker.send(WorkerCommand::DeletePage { id, page });
                    self.status_message = "Removing page…".to_string();
                }
            }
            Action::MovePage(id, from, to) => {
                let can_move = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| {
                        info.editable
                            && !tab.page_operation_pending
                            && from < info.page_count
                            && to < info.page_count
                    })
                });
                if can_move && self.begin_page_operation(id) {
                    self.worker.send(WorkerCommand::MovePage { id, from, to });
                    self.status_message = "Reordering pages…".to_string();
                }
            }
            Action::InsertBlankPage(id) => {
                let index = self
                    .tab(id)
                    .map(|tab| tab.current_page.saturating_add(1))
                    .unwrap_or(0);
                let can_insert = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| {
                        info.editable && !tab.page_operation_pending && index <= info.page_count
                    })
                });
                if can_insert && self.begin_page_operation(id) {
                    self.worker
                        .send(WorkerCommand::InsertBlankPage { id, index });
                    self.status_message = "Adding a blank page…".to_string();
                }
            }
            Action::DuplicatePage(id) => {
                let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                let can_duplicate = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| {
                        info.editable && !tab.page_operation_pending && page < info.page_count
                    })
                });
                if can_duplicate && self.begin_page_operation(id) {
                    self.worker.send(WorkerCommand::DuplicatePage { id, page });
                    self.status_message = "Duplicating page…".to_string();
                }
            }
            Action::InsertPagesFromFile(id) => self.insert_pages_dialog(id),
            Action::ExportPng(id) => self.export_png_dialog(id),
            Action::ExportPagePdf(id) => self.export_page_pdf_dialog(id),
            Action::ExportPageRange(id) => {
                let can_export = self.tab(id).is_some_and(|tab| {
                    tab.info.as_ref().is_some_and(|info| info.editable)
                        && !tab.page_operation_pending
                });
                if !can_export {
                    self.show_notice(
                        "Wait for the current PDF change to finish before exporting pages"
                            .to_string(),
                        true,
                    );
                    return;
                }
                if let Some(tab) = self.tab_mut(id) {
                    let page = tab.current_page + 1;
                    tab.export_page_range = format!("{page}-{page}");
                }
                self.focus = None;
                self.modal = Some(Modal::ExportPageRange(id));
            }
            Action::ConfirmExportPageRange(id) => self.export_page_range_dialog(id),
            Action::ExtractText(id) => {
                if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
                    self.show_notice(
                        "Wait for the current PDF change to finish first".to_string(),
                        true,
                    );
                    return;
                }
                let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                self.worker.send(WorkerCommand::ExtractText { id, page });
                self.status_message = "Extracting page text…".to_string();
            }
            Action::ExportDocumentText(id) => self.export_document_text_dialog(id),
            Action::SaveExtractedText(id) => self.export_extracted_text_dialog(id),
            Action::ShowAbout => self.modal = Some(Modal::About),
            Action::DismissNotice => self.notice = None,
            Action::CancelModal => self.cancel_modal(),
            Action::ConfirmSave(id) => {
                self.modal = None;
                self.pending_close.insert(id);
                self.save_document(id, None);
            }
            Action::ConfirmDiscard(id) => {
                self.modal = None;
                self.remove_tab(id);
            }
            Action::ConfirmQuitSave(id) => {
                self.modal = None;
                self.pending_quit = true;
                self.save_document(id, None);
            }
            Action::ConfirmQuitDiscard(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.dirty = false;
                }
                self.modal = None;
                self.continue_quit();
            }
        }
    }

    fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Opened { id, result } => match result {
                Ok(info) => {
                    let requires_save_as = info.requires_save_as;
                    if let Some(tab) = self.tab_mut(id) {
                        tab.title = info.title.clone();
                        tab.path = info.path.clone();
                        tab.current_page = 0;
                        tab.page_input = "1".to_string();
                        if !info.editable {
                            tab.tool = Tool::Select;
                        }
                        tab.info = Some(info);
                        tab.error = None;
                        tab.password_required = false;
                        tab.password_rejected = false;
                        tab.password_check_pending = false;
                        tab.password_input.clear();
                        tab.zoom = 0.0;
                        tab.scroll_y = 0.0;
                        tab.dirty = false;
                    }
                    if self.modal == Some(Modal::PasswordEntry(id)) {
                        self.modal = None;
                        self.focus = None;
                    }
                    self.remember_recent(
                        self.tab(id).map(|tab| tab.path.clone()).unwrap_or_default(),
                    );
                    self.status_message = if requires_save_as {
                        "Password accepted · decrypted locally; Save As creates an unprotected copy"
                            .to_string()
                    } else {
                        "PDF ready · processing stays on this device".to_string()
                    };
                }
                Err(error) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.error = Some(error.clone());
                        tab.password_required = false;
                        tab.password_rejected = false;
                        tab.password_check_pending = false;
                        tab.password_input.clear();
                    }
                    if self.modal == Some(Modal::PasswordEntry(id)) {
                        self.modal = None;
                        self.focus = None;
                    }
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::PasswordRequired { id } => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.password_required = true;
                    tab.password_rejected = false;
                    tab.password_check_pending = false;
                    tab.password_input.clear();
                }
                if self.active_id == Some(id) {
                    self.modal = Some(Modal::PasswordEntry(id));
                    self.focus = Some(TextTarget::PasswordInput(id));
                    self.status_message = "Enter the PDF password to continue".to_string();
                }
            }
            WorkerEvent::PasswordRejected { id } => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.password_required = true;
                    tab.password_rejected = true;
                    tab.password_check_pending = false;
                    tab.password_input.clear();
                }
                if self.active_id == Some(id) {
                    self.modal = Some(Modal::PasswordEntry(id));
                    self.focus = Some(TextTarget::PasswordInput(id));
                    self.status_message = "That password was not accepted; try again".to_string();
                }
            }
            WorkerEvent::PageRendered {
                id,
                page,
                scale_key,
                thumbnail,
                result,
            } => {
                let key = RenderKey {
                    page,
                    scale_key,
                    thumbnail,
                };
                if let Some(tab) = self.tab_mut(id) {
                    tab.requested.remove(&key);
                    match result {
                        Ok(rendered) => {
                            if !thumbnail {
                                tab.rendered.retain(|old, _| {
                                    old.thumbnail || old.page != page || old.scale_key == scale_key
                                });
                            }
                            tab.rendered.insert(key, Arc::new(rendered));
                            if tab.rendered.len() > 48 {
                                tab.rendered.retain(|old, _| {
                                    old.thumbnail && old.page < 12
                                        || !old.thumbnail
                                            && old.page.abs_diff(tab.current_page) <= 4
                                });
                            }
                        }
                        Err(error) => {
                            if self.active_id == Some(id) {
                                self.show_notice(error, true);
                            }
                        }
                    }
                }
            }
            WorkerEvent::Saved { id, path, result } => match result {
                Ok(()) => {
                    if let Some(tab) = self.tab_mut(id) {
                        tab.path = path.clone();
                        tab.title = file_title(&path);
                        if let Some(info) = tab.info.as_mut() {
                            info.path = path.clone();
                            info.title = file_title(&path);
                            info.requires_save_as = false;
                            info.dirty = false;
                        }
                        tab.dirty = false;
                    }
                    self.remember_recent(path);
                    self.show_notice("PDF saved successfully".to_string(), false);
                    if self.pending_close.remove(&id) {
                        self.remove_tab(id);
                    }
                    if self.pending_quit {
                        self.continue_quit();
                    }
                }
                Err(error) => {
                    self.pending_close.remove(&id);
                    self.pending_quit = false;
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::Edited { id, result } => {
                self.finish_page_operation(id, result.is_ok());
                match result {
                    Ok(info) => {
                        let dirty = info.dirty;
                        let search_query = if let Some(tab) = self.tab_mut(id) {
                            tab.info = Some(info);
                            tab.current_page = tab.current_page.min(
                                tab.info
                                    .as_ref()
                                    .map(|info| info.page_count.saturating_sub(1))
                                    .unwrap_or(0),
                            );
                            tab.page_input = (tab.current_page + 1).to_string();
                            tab.rendered.clear();
                            tab.requested.clear();
                            tab.search_hits.clear();
                            tab.dirty = dirty;
                            tab.extracted_text = None;
                            tab.search_query.clone()
                        } else {
                            String::new()
                        };
                        let current_page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                        self.go_to_page(id, current_page);
                        if !search_query.trim().is_empty() {
                            self.worker.send(WorkerCommand::Search {
                                id,
                                query: search_query,
                            });
                        }
                        self.show_notice(
                            if dirty {
                                "Change applied · save to keep it"
                            } else {
                                "Document matches its saved version"
                            }
                            .to_string(),
                            false,
                        );
                    }
                    Err(error) => self.show_notice(error, true),
                }
            }
            WorkerEvent::PageDeleted { id, page, result } => match result {
                Ok(info) => {
                    let dirty = info.dirty;
                    let search_query = if let Some(tab) = self.tab_mut(id) {
                        let selected_page = if tab.current_page == page {
                            page.min(info.page_count.saturating_sub(1))
                        } else if tab.current_page > page {
                            tab.current_page - 1
                        } else {
                            tab.current_page
                        }
                        .min(info.page_count.saturating_sub(1));
                        tab.info = Some(info);
                        tab.current_page = selected_page;
                        tab.page_input = (selected_page + 1).to_string();
                        tab.rendered.clear();
                        tab.requested.clear();
                        tab.dirty = dirty;
                        tab.page_operation_pending = false;
                        tab.page_operation_dirty_before = None;
                        tab.search_hits.clear();
                        tab.extracted_text = None;
                        tab.search_query.clone()
                    } else {
                        String::new()
                    };
                    let current_page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                    self.go_to_page(id, current_page);
                    if !search_query.trim().is_empty() {
                        self.worker.send(WorkerCommand::Search {
                            id,
                            query: search_query,
                        });
                    }
                    self.show_notice("Page removed · save to keep the change".to_string(), false);
                }
                Err(error) => {
                    self.finish_page_operation(id, false);
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::PageMoved {
                id,
                from,
                to,
                result,
            } => match result {
                Ok(info) => {
                    let dirty = info.dirty;
                    let search_query = if let Some(tab) = self.tab_mut(id) {
                        let selected_page = if tab.current_page == from {
                            to
                        } else if from < to && tab.current_page > from && tab.current_page <= to {
                            tab.current_page - 1
                        } else if from > to && tab.current_page >= to && tab.current_page < from {
                            tab.current_page + 1
                        } else {
                            tab.current_page
                        }
                        .min(info.page_count.saturating_sub(1));
                        tab.info = Some(info);
                        tab.current_page = selected_page;
                        tab.page_input = (selected_page + 1).to_string();
                        tab.rendered.clear();
                        tab.requested.clear();
                        tab.dirty = dirty;
                        tab.page_operation_pending = false;
                        tab.page_operation_dirty_before = None;
                        tab.search_hits.clear();
                        tab.extracted_text = None;
                        tab.search_query.clone()
                    } else {
                        String::new()
                    };
                    self.go_to_page(id, self.tab(id).map(|tab| tab.current_page).unwrap_or(0));
                    if !search_query.trim().is_empty() {
                        self.worker.send(WorkerCommand::Search {
                            id,
                            query: search_query,
                        });
                    }
                    self.show_notice(
                        "Pages reordered · save to keep the change".to_string(),
                        false,
                    );
                }
                Err(error) => {
                    self.finish_page_operation(id, false);
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::PageInserted { id, index, result } => match result {
                Ok(info) => {
                    let dirty = info.dirty;
                    let search_query = if let Some(tab) = self.tab_mut(id) {
                        let inserted_page = index.min(info.page_count.saturating_sub(1));
                        tab.info = Some(info);
                        tab.current_page = inserted_page;
                        tab.page_input = (inserted_page + 1).to_string();
                        tab.rendered.clear();
                        tab.requested.clear();
                        tab.dirty = dirty;
                        tab.page_operation_pending = false;
                        tab.page_operation_dirty_before = None;
                        tab.search_hits.clear();
                        tab.extracted_text = None;
                        tab.search_query.clone()
                    } else {
                        String::new()
                    };
                    let current_page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                    self.go_to_page(id, current_page);
                    if !search_query.trim().is_empty() {
                        self.worker.send(WorkerCommand::Search {
                            id,
                            query: search_query,
                        });
                    }
                    self.show_notice("Page inserted · save to keep the change".to_string(), false);
                }
                Err(error) => {
                    self.finish_page_operation(id, false);
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::PagesAppended {
                id,
                start_index,
                added_count,
                result,
            } => match result {
                Ok(info) => {
                    let dirty = info.dirty;
                    let search_query = if let Some(tab) = self.tab_mut(id) {
                        let first_imported_page =
                            start_index.min(info.page_count.saturating_sub(1));
                        tab.info = Some(info);
                        tab.current_page = first_imported_page;
                        tab.page_input = (first_imported_page + 1).to_string();
                        tab.rendered.clear();
                        tab.requested.clear();
                        tab.dirty = dirty;
                        tab.page_operation_pending = false;
                        tab.page_operation_dirty_before = None;
                        tab.search_hits.clear();
                        tab.extracted_text = None;
                        tab.search_query.clone()
                    } else {
                        String::new()
                    };
                    let current_page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
                    self.go_to_page(id, current_page);
                    if !search_query.trim().is_empty() {
                        self.worker.send(WorkerCommand::Search {
                            id,
                            query: search_query,
                        });
                    }
                    self.show_notice(
                        format!(
                            "Inserted {added_count} page{} · save to keep the change",
                            if added_count == 1 { "" } else { "s" }
                        ),
                        false,
                    );
                }
                Err(error) => {
                    self.finish_page_operation(id, false);
                    self.show_notice(error, true);
                }
            },
            WorkerEvent::SearchResults { id, query, pages } => {
                if let Some(tab) = self.tab_mut(id)
                    && tab.search_query == query
                {
                    tab.search_hits = pages.clone();
                }
                if let Some(page) = pages.first().copied() {
                    self.go_to_page(id, page);
                    self.status_message = format!(
                        "Search found matches on {} page{}",
                        pages.len(),
                        if pages.len() == 1 { "" } else { "s" }
                    );
                } else {
                    self.status_message = "No matching text found".to_string();
                }
            }
            WorkerEvent::TextExtracted { id, page, result } => match result {
                Ok(text) => {
                    if self.tab(id).is_some_and(|tab| tab.current_page == page) {
                        if let Some(tab) = self.tab_mut(id) {
                            tab.extracted_page = page;
                            tab.extracted_text = Some(if text.is_empty() {
                                "No extractable text was found on this page.".to_string()
                            } else {
                                text
                            });
                        }
                        self.status_message = format!("Text extracted from page {}", page + 1);
                    }
                }
                Err(error) => self.show_notice(error, true),
            },
            WorkerEvent::PngExported { path, result } => match result {
                Ok(()) => self.show_notice(format!("Page exported to {}", path.display()), false),
                Err(error) => self.show_notice(error, true),
            },
            WorkerEvent::PagePdfExported { path, result } => match result {
                Ok(()) => self.show_notice(format!("Page extracted to {}", path.display()), false),
                Err(error) => self.show_notice(error, true),
            },
            WorkerEvent::PageRangeExported { path, result } => match result {
                Ok(()) => {
                    self.show_notice(format!("Page range exported to {}", path.display()), false)
                }
                Err(error) => self.show_notice(error, true),
            },
            WorkerEvent::TextExported { path, result } => match result {
                Ok(()) => self.show_notice(format!("Text saved to {}", path.display()), false),
                Err(error) => self.show_notice(error, true),
            },
        }
    }

    fn open_dialog(&mut self, tool: Tool) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF documents", &["pdf"])
            .pick_file()
        {
            self.open_path(path, tool);
        }
    }

    fn save_as_dialog(&mut self) {
        let Some(id) = self.active_id else {
            return;
        };
        self.save_as_dialog_for(id);
    }

    fn save_as_dialog_for(&mut self, id: u64) {
        if !self.ensure_document_editable(id) {
            return;
        }
        let (name, requires_save_as) = self
            .tab(id)
            .map(|tab| {
                (
                    tab.title.clone(),
                    tab.info.as_ref().is_some_and(|info| info.requires_save_as),
                )
            })
            .unwrap_or_else(|| ("document.pdf".to_string(), false));
        if requires_save_as {
            self.show_notice(
                "Saving a copy removes the PDF's original password protection.".to_string(),
                false,
            );
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF document", &["pdf"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "pdf");
            self.save_document(id, Some(path));
        } else {
            self.pending_close.remove(&id);
            self.pending_quit = false;
        }
    }

    fn insert_pages_dialog(&mut self, id: u64) {
        if !self.ensure_document_editable(id)
            || self.tab(id).is_some_and(|tab| tab.page_operation_pending)
        {
            return;
        }
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("PDF documents", &["pdf"])
            .pick_files()
            && !paths.is_empty()
            && self.begin_page_operation(id)
        {
            self.worker
                .send(WorkerCommand::AppendPdfPages { id, paths });
            self.status_message = "Inserting pages from PDF…".to_string();
        }
    }

    fn export_png_dialog(&mut self, id: u64) {
        if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
            self.show_notice(
                "Wait for the current PDF change to finish first".to_string(),
                true,
            );
            return;
        }
        let name = self
            .tab(id)
            .map(|tab| {
                format!(
                    "{}-page-{}.png",
                    path_stem(&tab.title),
                    tab.current_page + 1
                )
            })
            .unwrap_or_else(|| "acroforge-page.png".to_string());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG image", &["png"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "png");
            let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
            let zoom = self.tab(id).map(|tab| tab.zoom.max(0.8)).unwrap_or(0.8);
            self.worker.send(WorkerCommand::ExportPng {
                id,
                page,
                scale: PAGE_SCALE * zoom * 2.0,
                path,
            });
        }
    }

    fn export_page_pdf_dialog(&mut self, id: u64) {
        if !self.ensure_document_editable(id) {
            return;
        }
        if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
            self.show_notice(
                "Wait for the current PDF change to finish first".to_string(),
                true,
            );
            return;
        }
        let page = self.tab(id).map(|tab| tab.current_page).unwrap_or(0);
        let name = self
            .tab(id)
            .map(|tab| format!("{}-page-{}.pdf", path_stem(&tab.title), page + 1))
            .unwrap_or_else(|| "acroforge-page.pdf".to_string());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF document", &["pdf"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "pdf");
            self.worker
                .send(WorkerCommand::ExportPagePdf { id, page, path });
            self.status_message = "Extracting the current page to PDF…".to_string();
        }
    }

    fn export_page_range_dialog(&mut self, id: u64) {
        let page_count = self
            .tab(id)
            .and_then(|tab| tab.info.as_ref())
            .map(|info| info.page_count)
            .unwrap_or(0);
        let range_text = self
            .tab(id)
            .map(|tab| tab.export_page_range.clone())
            .unwrap_or_default();
        let (start_page, end_page) = match parse_page_range(&range_text, page_count) {
            Ok(range) => range,
            Err(error) => {
                self.show_notice(error, true);
                return;
            }
        };
        if !self.ensure_document_editable(id) {
            self.modal = None;
            return;
        }
        if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
            self.show_notice(
                "Wait for the current PDF change to finish before exporting pages".to_string(),
                true,
            );
            return;
        }
        let name = self
            .tab(id)
            .map(|tab| {
                format!(
                    "{}-pages-{}-{}.pdf",
                    path_stem(&tab.title),
                    start_page + 1,
                    end_page + 1
                )
            })
            .unwrap_or_else(|| "acroforge-pages.pdf".to_string());
        self.modal = None;
        self.focus = None;
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF document", &["pdf"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "pdf");
            self.worker.send(WorkerCommand::ExportPageRange {
                id,
                start_page,
                end_page,
                path,
            });
            self.status_message = format!(
                "Exporting page{} {}–{}…",
                if start_page == end_page { "" } else { "s" },
                start_page + 1,
                end_page + 1
            );
        }
    }

    fn export_document_text_dialog(&mut self, id: u64) {
        let Some(tab) = self.tab(id) else {
            return;
        };
        if !tab.info.as_ref().is_some_and(|info| info.editable) {
            self.show_notice(
                "Text export is unavailable for this read-only PDF".to_string(),
                true,
            );
            return;
        }
        if tab.page_operation_pending {
            self.show_notice(
                "Wait for the current PDF change to finish before exporting text".to_string(),
                true,
            );
            return;
        }
        let name = format!("{}-text.txt", path_stem(&tab.title));
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Text file", &["txt"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "txt");
            self.worker
                .send(WorkerCommand::ExportDocumentText { id, path });
            self.status_message = "Exporting text from all PDF pages…".to_string();
        }
    }

    fn export_extracted_text_dialog(&mut self, id: u64) {
        if self.tab(id).is_some_and(|tab| tab.page_operation_pending) {
            self.show_notice(
                "Wait for the current PDF change to finish first".to_string(),
                true,
            );
            return;
        }
        let extracted = self.tab(id).and_then(|tab| {
            tab.extracted_text
                .as_ref()
                .map(|text| (text.clone(), tab.extracted_page, tab.title.clone()))
        });
        let Some((text, page, title)) = extracted else {
            self.show_notice(
                "Extract text from a page before exporting it".to_string(),
                true,
            );
            return;
        };
        let name = format!("{}-page-{}.txt", path_stem(&title), page + 1);
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Text file", &["txt"])
            .set_file_name(&name)
            .save_file()
        {
            let path = with_extension_if_missing(path, "txt");
            self.worker.send(WorkerCommand::ExportText { text, path });
            self.status_message = "Saving extracted page text…".to_string();
        }
    }

    fn open_path(&mut self, path: PathBuf, tool: Tool) {
        let existing = self
            .tabs
            .iter()
            .find(|tab| same_path(&tab.path, &path))
            .map(|tab| (tab.id, tab.password_required));
        if let Some((id, password_required)) = existing {
            self.active_id = Some(id);
            if password_required {
                self.modal = Some(Modal::PasswordEntry(id));
                self.focus = Some(TextTarget::PasswordInput(id));
            } else {
                if matches!(self.modal, Some(Modal::PasswordEntry(_))) {
                    self.modal = None;
                }
                self.focus = None;
            }
            return;
        }
        if matches!(self.modal, Some(Modal::PasswordEntry(_))) {
            self.modal = None;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut tab = DocumentTab::loading(id, path.clone());
        tab.tool = tool;
        self.tabs.push(tab);
        self.active_id = Some(id);
        self.focus = None;
        self.status_message = "Opening and rendering locally…".to_string();
        self.worker.send(WorkerCommand::Open { id, path });
    }

    fn ensure_document_searchable(&mut self, id: u64) -> bool {
        let message = match self.tab(id).and_then(|tab| tab.info.as_ref()) {
            None => Some("Search is unavailable until the PDF finishes opening."),
            Some(info) if !info.editable => {
                Some("Text search is unavailable for this read-only PDF.")
            }
            Some(_) => None,
        };
        if let Some(message) = message {
            self.show_notice(message.to_string(), true);
            return false;
        }
        true
    }

    fn ensure_document_editable(&mut self, id: u64) -> bool {
        let message = match self.tab(id).and_then(|tab| tab.info.as_ref()) {
            None => Some("Wait for the PDF to finish opening before saving."),
            Some(info) if !info.editable => {
                Some("This PDF is open in read-only mode and cannot be saved.")
            }
            Some(_) => None,
        };
        if let Some(message) = message {
            self.show_notice(message.to_string(), true);
            return false;
        }
        true
    }

    fn submit_password(&mut self, id: u64) {
        let Some((path, password, required, pending)) = self.tab(id).map(|tab| {
            (
                tab.path.clone(),
                tab.password_input.clone(),
                tab.password_required,
                tab.password_check_pending,
            )
        }) else {
            return;
        };
        if !required || pending {
            return;
        }
        if let Some(tab) = self.tab_mut(id) {
            tab.password_input.clear();
            tab.password_rejected = false;
            tab.password_check_pending = true;
        }
        self.focus = None;
        self.worker
            .send(WorkerCommand::OpenWithPassword { id, path, password });
        self.status_message = "Checking the PDF password locally…".to_string();
    }

    fn save_document(&mut self, id: u64, path: Option<PathBuf>) {
        if !self.ensure_document_editable(id) {
            return;
        }
        let Some((tab_path, requires_save_as)) = self.tab(id).map(|tab| {
            (
                tab.path.clone(),
                tab.info.as_ref().is_some_and(|info| info.requires_save_as),
            )
        }) else {
            return;
        };
        if path.is_none() && requires_save_as {
            self.save_as_dialog_for(id);
            return;
        }
        let target = path.unwrap_or(tab_path);
        if target.as_os_str().is_empty() {
            self.show_notice("Choose a destination to save this PDF".to_string(), true);
            return;
        }
        self.worker.send(WorkerCommand::Save { id, path: target });
        self.status_message = "Saving PDF…".to_string();
    }

    fn close_tab(&mut self, id: u64) {
        if self.tab(id).is_some_and(|tab| tab.dirty) {
            self.modal = Some(Modal::UnsavedClose(id));
        } else {
            self.remove_tab(id);
        }
    }

    fn remove_tab(&mut self, id: u64) {
        self.worker.send(WorkerCommand::Close { id });
        self.tabs.retain(|tab| tab.id != id);
        self.pending_close.remove(&id);
        if self.active_id == Some(id) {
            self.active_id = self.tabs.last().map(|tab| tab.id);
        }
        if self.tabs.is_empty() {
            self.active_id = None;
        }
    }

    fn submit_search(&mut self, id: u64) {
        self.focus = None;
        if !self.ensure_document_searchable(id) {
            return;
        }
        let query = self
            .tab(id)
            .map(|tab| tab.search_query.clone())
            .unwrap_or_default();
        if let Some(tab) = self.tab_mut(id) {
            tab.extracted_text = None;
            tab.search_hits.clear();
        }
        if query.trim().is_empty() {
            self.status_message = "Type a word or phrase to search".to_string();
            return;
        }
        self.worker.send(WorkerCommand::Search { id, query });
        self.status_message = "Searching document text…".to_string();
    }

    fn go_to_page(&mut self, id: u64, page: usize) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        let Some(info) = tab.info.as_ref() else {
            return;
        };
        if page >= info.page_count {
            return;
        }
        let zoom = if tab.zoom > 0.0 {
            tab.zoom
        } else {
            tab.layout_zoom
        };
        let mut offset = 0.0;
        for geometry in info.pages.iter().take(page) {
            offset += geometry.height * PAGE_SCALE * zoom + 24.0;
        }
        if tab.current_page != page {
            tab.extracted_text = None;
        }
        tab.current_page = page;
        tab.page_input = (page + 1).to_string();
        tab.scroll_y = offset;
        self.focus = None;
    }

    fn next_page(&mut self, id: u64) {
        let next = self.tab(id).map(|tab| tab.current_page + 1).unwrap_or(0);
        self.go_to_page(id, next);
    }

    fn previous_page(&mut self, id: u64) {
        let previous = self
            .tab(id)
            .map(|tab| tab.current_page.saturating_sub(1))
            .unwrap_or(0);
        self.go_to_page(id, previous);
    }

    fn adjust_zoom(&mut self, id: u64, delta: f32) {
        let current = self.tab(id).map(|tab| tab.zoom.max(0.75)).unwrap_or(0.75);
        if let Some(tab) = self.tab_mut(id) {
            tab.zoom = (current + delta).clamp(0.25, 4.0);
            tab.rendered.retain(|key, _| key.thumbnail);
            tab.requested.retain(|key| key.thumbnail);
        }
        self.status_message = format!("Zoom {:.0}%", (current + delta).clamp(0.25, 4.0) * 100.0);
    }

    fn fit_page(&mut self, id: u64) {
        if let Some(tab) = self.tab_mut(id) {
            tab.zoom = 0.0;
            tab.scroll_y = 0.0;
            tab.rendered.retain(|key, _| key.thumbnail);
            tab.requested.retain(|key| key.thumbnail);
        }
        self.status_message = "Fit page width".to_string();
    }

    fn effective_zoom(&self, id: u64, width: f32) -> f32 {
        if let Some(tab) = self.tab(id) {
            if tab.zoom > 0.0 {
                return tab.zoom;
            }
            if let Some(info) = &tab.info
                && let Some(page) = info.pages.first()
            {
                let left_sidebar = if tab.sidebar_open { 246.0 } else { 62.0 };
                let right_panel = if width < 1020.0 { 196.0 } else { 238.0 };
                return ((width - left_sidebar - right_panel - 50.0) / (page.width * PAGE_SCALE))
                    .clamp(0.35, 1.2);
            }
        }
        0.8
    }

    fn request_render(
        &mut self,
        id: u64,
        page: usize,
        scale: f32,
        scale_key: u32,
        thumbnail: bool,
    ) {
        let key = RenderKey {
            page,
            scale_key,
            thumbnail,
        };
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        if tab.rendered.contains_key(&key) || tab.requested.contains(&key) {
            return;
        }
        tab.requested.insert(key);
        self.worker.send(WorkerCommand::RenderPage {
            id,
            page,
            scale,
            scale_key,
            thumbnail,
        });
    }

    fn update_current_page(&mut self, id: u64) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        let Some(info) = tab.info.as_ref() else {
            return;
        };
        let zoom = if tab.zoom > 0.0 {
            tab.zoom
        } else {
            tab.layout_zoom
        };
        let scale = PAGE_SCALE * zoom;
        let mut offset = 24.0;
        let viewport_center = tab.scroll_y + 340.0;
        for (page, geometry) in info.pages.iter().enumerate() {
            let page_height = geometry.height * scale;
            if viewport_center >= offset && viewport_center <= offset + page_height {
                tab.current_page = page;
                tab.page_input = (page + 1).to_string();
                break;
            }
            offset += page_height + 24.0;
        }
    }

    fn hit_action(&self, x: f32, y: f32) -> Option<Action> {
        self.hotspots
            .iter()
            .rev()
            .find(|hotspot| hotspot.rect.contains(x, y))
            .map(|hotspot| hotspot.action.clone())
    }

    fn type_text(&mut self, text: &str) {
        let Some(target) = self.focus else {
            return;
        };
        let sanitized: String = text
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        if sanitized.is_empty() {
            return;
        }
        match target {
            TextTarget::HomeSearch => {
                self.home_query.push_str(&sanitized);
            }
            TextTarget::DocumentSearch(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.search_query.push_str(&sanitized);
                    tab.search_hits.clear();
                }
            }
            TextTarget::PageNumber(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    for character in sanitized.chars().filter(char::is_ascii_digit) {
                        tab.page_input.push(character);
                    }
                }
            }
            TextTarget::NoteDraft(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.note_draft.push_str(&sanitized);
                    tab.note_draft = tab.note_draft.chars().take(256).collect();
                }
            }
            TextTarget::SignatureDraft(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.signature_draft.push_str(&sanitized);
                    tab.signature_draft = tab.signature_draft.chars().take(80).collect();
                }
            }
            TextTarget::ExportPageRange(id) => {
                if let Some(tab) = self.tab_mut(id) {
                    for character in sanitized
                        .chars()
                        .filter(|character| character.is_ascii_digit() || *character == '-')
                    {
                        if tab.export_page_range.len() < 16 {
                            tab.export_page_range.push(character);
                        }
                    }
                }
            }
            TextTarget::PasswordInput(id) => {
                if let Some(tab) = self.tab_mut(id)
                    && !tab.password_check_pending
                {
                    tab.password_input.push_str(&sanitized);
                    tab.password_input = tab.password_input.chars().take(256).collect();
                    tab.password_rejected = false;
                }
            }
        }
    }

    fn backspace_focused_field(&mut self) {
        match self.focus {
            Some(TextTarget::HomeSearch) => {
                self.home_query.pop();
            }
            Some(TextTarget::DocumentSearch(id)) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.search_query.pop();
                }
            }
            Some(TextTarget::PageNumber(id)) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.page_input.pop();
                }
            }
            Some(TextTarget::NoteDraft(id)) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.note_draft.pop();
                }
            }
            Some(TextTarget::SignatureDraft(id)) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.signature_draft.pop();
                }
            }
            Some(TextTarget::ExportPageRange(id)) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.export_page_range.pop();
                }
            }
            Some(TextTarget::PasswordInput(id)) => {
                if let Some(tab) = self.tab_mut(id)
                    && !tab.password_check_pending
                {
                    tab.password_input.pop();
                    tab.password_rejected = false;
                }
            }
            None => {}
        }
    }

    fn submit_focused_field(&mut self) {
        let Some(target) = self.focus else {
            return;
        };
        match target {
            TextTarget::HomeSearch => self.focus = None,
            TextTarget::DocumentSearch(id) => self.submit_search(id),
            TextTarget::PageNumber(id) => {
                let page = self
                    .tab(id)
                    .and_then(|tab| tab.page_input.parse::<usize>().ok())
                    .unwrap_or(1);
                self.go_to_page(id, page.saturating_sub(1));
            }
            TextTarget::NoteDraft(_) | TextTarget::SignatureDraft(_) => self.focus = None,
            TextTarget::ExportPageRange(id) => self.export_page_range_dialog(id),
            TextTarget::PasswordInput(id) => self.submit_password(id),
        }
    }

    fn tab(&self, id: u64) -> Option<&DocumentTab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn tab_mut(&mut self, id: u64) -> Option<&mut DocumentTab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn show_notice(&mut self, message: String, error: bool) {
        self.notice = Some((message, error));
    }

    fn remember_recent(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() {
            return;
        }
        self.recent.retain(|existing| !same_path(existing, &path));
        self.recent.insert(0, path);
        self.recent.truncate(12);
        save_recent(&self.recent);
    }

    fn cancel_modal(&mut self) {
        let password_tab = match self.modal {
            Some(Modal::PasswordEntry(id)) => Some(id),
            _ => None,
        };
        self.modal = None;
        self.focus = None;
        if let Some(id) = password_tab {
            self.remove_tab(id);
            if let Some(active_id) = self.active_id
                && self.tab(active_id).is_some_and(|tab| tab.password_required)
            {
                self.modal = Some(Modal::PasswordEntry(active_id));
                self.focus = Some(TextTarget::PasswordInput(active_id));
            }
        }
    }

    fn continue_quit(&mut self) {
        if let Some(id) = self.tabs.iter().find(|tab| tab.dirty).map(|tab| tab.id) {
            self.modal = Some(Modal::UnsavedQuit(id));
            return;
        }
        self.pending_quit = false;
        self.should_exit = true;
    }
}

fn draw_brand(canvas: &mut Canvas, x: f32, y: f32, scale: f32) {
    let size = 30.0 * scale;
    canvas.rounded_rect(x, y, size, size, 10.0 * scale, ACCENT);
    canvas.line(
        x + size * 0.23,
        y + size * 0.77,
        x + size * 0.23,
        y + size * 0.23,
        WHITE,
        2.0 * scale,
    );
    canvas.line(
        x + size * 0.23,
        y + size * 0.23,
        x + size * 0.75,
        y + size * 0.23,
        WHITE,
        2.0 * scale,
    );
    canvas.line(
        x + size * 0.23,
        y + size * 0.49,
        x + size * 0.63,
        y + size * 0.49,
        WHITE,
        2.0 * scale,
    );
    canvas.circle(x + size * 0.7, y + size * 0.75, size * 0.08, CORAL);
}

#[derive(Clone, Copy)]
enum ButtonStyle {
    Primary,
    Bright,
    Secondary,
    Tertiary,
}

fn draw_button(
    canvas: &mut Canvas,
    rect: Rect,
    label: &str,
    icon: Option<&str>,
    style: ButtonStyle,
    pointer: (f32, f32),
) {
    let hovered = rect.contains(pointer.0, pointer.1);
    let (fill, text, border) = match style {
        ButtonStyle::Primary => (
            if hovered {
                Color::rgb(79, 64, 213)
            } else {
                ACCENT
            },
            WHITE,
            None,
        ),
        ButtonStyle::Bright => (
            if hovered {
                Color::rgb(255, 143, 111)
            } else {
                CORAL
            },
            WHITE,
            None,
        ),
        ButtonStyle::Secondary => (
            if hovered {
                Color::rgb(247, 248, 251)
            } else {
                WHITE
            },
            INK,
            Some(BORDER),
        ),
        ButtonStyle::Tertiary => (if hovered { BG } else { WHITE }, MUTED, Some(BORDER)),
    };
    canvas.rounded_rect(rect.x, rect.y, rect.width, rect.height, 10.0, fill);
    if let Some(border) = border {
        canvas.border(rect.x, rect.y, rect.width, rect.height, border, 1.0);
    }
    let icon_width = if icon.is_some() { 17.0 } else { 0.0 };
    let text_width = canvas.measure_text(label, 10.0, true);
    let total_width = icon_width + if icon.is_some() { 7.0 } else { 0.0 } + text_width;
    let start_x = rect.x + ((rect.width - total_width) / 2.0).max(8.0);
    if let Some(icon) = icon {
        canvas.icon(
            icon,
            start_x,
            rect.y + (rect.height - 17.0) / 2.0,
            17.0,
            text,
        );
    }
    canvas.text(
        label,
        start_x + icon_width + if icon.is_some() { 7.0 } else { 0.0 },
        rect.y + rect.height / 2.0 + 3.5,
        10.0,
        text,
        true,
    );
}

fn draw_page_placeholder(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    page_number: usize,
) {
    let inset_x = width * 0.13;
    let top = y + height * 0.21;
    canvas.rounded_rect(
        x + inset_x,
        top,
        width * 0.56,
        height * 0.025,
        2.0,
        Color::rgb(230, 233, 238),
    );
    canvas.rounded_rect(
        x + inset_x,
        top + height * 0.055,
        width * 0.72,
        height * 0.018,
        2.0,
        Color::rgb(235, 237, 241),
    );
    for row in 0..8 {
        let line_width = width * (0.66 - (row % 3) as f32 * 0.06);
        canvas.rounded_rect(
            x + inset_x,
            top + height * (0.11 + row as f32 * 0.045),
            line_width,
            height * 0.012,
            2.0,
            Color::rgb(238, 240, 243),
        );
    }
    canvas.text(
        &format!("Rendering page {page_number}…"),
        x + inset_x,
        y + height * 0.79,
        8.0,
        Color::rgb(151, 159, 173),
        false,
    );
}

fn mix_color(from: Color, to: Color, t: f32) -> Color {
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Color::rgb(mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

fn file_title(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Untitled.pdf")
        .to_string()
}

fn path_stem(name: &str) -> String {
    Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("document")
        .to_string()
}

fn same_path(left: &Path, right: &Path) -> bool {
    if let (Ok(left), Ok(right)) = (left.canonicalize(), right.canonicalize()) {
        return left == right;
    }
    left == right
}

fn parse_page_range(input: &str, page_count: usize) -> Result<(usize, usize), String> {
    if page_count == 0 {
        return Err("This document does not contain any pages.".to_string());
    }
    let input = input.trim();
    let (first, last) = match input.split_once('-') {
        Some((first, last)) if !last.contains('-') => (first.trim(), last.trim()),
        Some(_) => {
            return Err("Enter one page (4) or an inclusive range (2-6).".to_string());
        }
        None => (input, input),
    };
    let parse_page = |value: &str| {
        value
            .parse::<usize>()
            .ok()
            .filter(|page| *page > 0)
            .ok_or_else(|| "Page numbers must be positive whole numbers.".to_string())
    };
    let first = parse_page(first)?;
    let last = parse_page(last)?;
    if first > last {
        return Err("The first page must be before or equal to the last page.".to_string());
    }
    if last > page_count {
        return Err(format!(
            "This document has {page_count} pages; page {last} is outside the document."
        ));
    }
    Ok((first - 1, last - 1))
}

fn with_extension_if_missing(path: PathBuf, extension: &str) -> PathBuf {
    let has_expected_extension = path
        .extension()
        .and_then(|current| current.to_str())
        .is_some_and(|current| current.eq_ignore_ascii_case(extension));
    if has_expected_extension {
        path
    } else {
        path.with_extension(extension)
    }
}

fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("AcroForge");
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Library/Application Support/AcroForge");
    }
    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(config).join("acroforge");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".config/acroforge")
}

fn load_recent() -> Vec<PathBuf> {
    fs::read_to_string(config_dir().join("recent.txt"))
        .ok()
        .map(|contents| {
            contents
                .lines()
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .take(12)
                .collect()
        })
        .unwrap_or_default()
}

fn save_recent(paths: &[PathBuf]) {
    let directory = config_dir();
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let contents = paths
        .iter()
        .filter_map(|path| path.to_str())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = fs::write(directory.join("recent.txt"), contents);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_pdf_prompt_accepts_retry_and_cancel_removes_the_pending_tab() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        app.tabs
            .push(DocumentTab::loading(81, PathBuf::from("sample.pdf")));
        app.active_id = Some(81);

        app.handle_worker_event(WorkerEvent::PasswordRequired { id: 81 });
        assert_eq!(app.modal, Some(Modal::PasswordEntry(81)));
        assert_eq!(app.focus, Some(TextTarget::PasswordInput(81)));
        app.type_text("wrong password");
        assert_eq!(app.tab(81).unwrap().password_input, "wrong password");

        app.handle_action(Action::ConfirmPassword(81));
        assert!(app.tab(81).unwrap().password_check_pending);
        assert!(app.tab(81).unwrap().password_input.is_empty());
        app.handle_worker_event(WorkerEvent::PasswordRejected { id: 81 });
        assert!(app.tab(81).unwrap().password_rejected);
        assert!(!app.tab(81).unwrap().password_check_pending);
        assert_eq!(app.modal, Some(Modal::PasswordEntry(81)));

        app.cancel_modal();
        assert!(app.tab(81).is_none());
        assert_eq!(app.active_id, None);
    }

    #[test]
    fn page_input_is_clamped_to_valid_document_page() {
        let mut tab = DocumentTab::loading(8, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 3,
            pages: vec![
                crate::pdf::PageGeometry {
                    width: 612.0,
                    height: 792.0,
                    transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
                    rotation: 0,
                },
                crate::pdf::PageGeometry {
                    width: 612.0,
                    height: 792.0,
                    transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
                    rotation: 0,
                },
                crate::pdf::PageGeometry {
                    width: 612.0,
                    height: 792.0,
                    transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
                    rotation: 0,
                },
            ],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        tab.page_input = "999".to_string();
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        app.tabs.push(tab);
        app.active_id = Some(8);
        app.focus = Some(TextTarget::PageNumber(8));
        app.submit_focused_field();
        assert_eq!(app.tab(8).unwrap().current_page, 0);
        app.tab_mut(8).unwrap().page_input = "3".to_string();
        app.focus = Some(TextTarget::PageNumber(8));
        app.submit_focused_field();
        assert_eq!(app.tab(8).unwrap().current_page, 2);
    }

    #[test]
    fn page_range_input_parses_single_pages_and_inclusive_ranges() {
        assert_eq!(parse_page_range("4", 8).unwrap(), (3, 3));
        assert_eq!(parse_page_range(" 2 - 6 ", 8).unwrap(), (1, 5));
        assert!(parse_page_range("", 8).is_err());
        assert!(parse_page_range("0", 8).is_err());
        assert!(parse_page_range("5-3", 8).is_err());
        assert!(parse_page_range("1-9", 8).is_err());
        assert!(parse_page_range("1-2-3", 8).is_err());
        assert!(parse_page_range("1", 0).is_err());
    }

    #[test]
    fn export_range_modal_starts_on_the_current_page_and_accepts_input() {
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut tab = DocumentTab::loading(9, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 3,
            pages: vec![geometry; 3],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        tab.current_page = 1;
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        app.tabs.push(tab);
        app.active_id = Some(9);

        app.handle_action(Action::ExportPageRange(9));
        assert_eq!(app.modal, Some(Modal::ExportPageRange(9)));
        assert_eq!(app.tab(9).unwrap().export_page_range, "2-2");
        app.handle_action(Action::FocusExportPageRange(9));
        app.type_text("1-3");
        assert_eq!(app.tab(9).unwrap().export_page_range, "1-3");
        assert_eq!(parse_page_range("1-3", 3).unwrap(), (0, 2));
    }

    #[test]
    fn zoom_controls_keep_a_safe_range() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let tab = DocumentTab::loading(3, PathBuf::from("sample.pdf"));
        app.tabs.push(tab);
        app.active_id = Some(3);
        app.adjust_zoom(3, 100.0);
        assert_eq!(app.tab(3).unwrap().zoom, 4.0);
        app.adjust_zoom(3, -100.0);
        assert_eq!(app.tab(3).unwrap().zoom, 0.25);
    }

    #[test]
    fn undo_redo_controls_follow_document_history_state_on_compact_windows() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut tab = DocumentTab::loading(47, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 1,
            pages: vec![geometry],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: true,
            can_redo: false,
        });
        app.tabs.push(tab);
        app.active_id = Some(47);
        let mut canvas = Canvas::new(960, 940, 1.0, BG);
        app.draw(&mut canvas, 1.0);
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::Undo(47)))
        );
        assert!(
            !app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::Redo(47)))
        );
        let undo = app
            .hotspots
            .iter()
            .find(|hotspot| matches!(&hotspot.action, Action::Undo(47)))
            .unwrap();
        assert!(undo.rect.x + undo.rect.width <= 960.0);
    }

    #[test]
    fn fill_and_sign_panel_accepts_a_typed_name() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut tab = DocumentTab::loading(48, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 1,
            pages: vec![geometry],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        tab.tool = Tool::Signature;
        app.tabs.push(tab);
        app.active_id = Some(48);
        let mut canvas = Canvas::new(1440, 940, 1.0, BG);
        app.draw(&mut canvas, 1.0);
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::FocusSignatureDraft(48)))
        );
        app.handle_action(Action::FocusSignatureDraft(48));
        app.type_text("Ada Lovelace");
        assert_eq!(app.tab(48).unwrap().signature_draft, "Ada Lovelace");
    }

    #[test]
    fn home_and_document_surfaces_draw_without_a_display_server() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let mut canvas = Canvas::new(1440, 940, 1.0, BG);
        app.draw(&mut canvas, 1.0);
        assert!(canvas.pixels().iter().any(|pixel| *pixel != 0x00f4_f6fa));

        let mut tab = DocumentTab::loading(44, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 1,
            pages: vec![crate::pdf::PageGeometry {
                width: 612.0,
                height: 792.0,
                transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
                rotation: 0,
            }],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        app.tabs.push(tab);
        app.active_id = Some(44);
        app.draw(&mut canvas, 1.0);
        assert!(canvas.pixels().contains(&0x00eb_eef4));
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::ExportPagePdf(id) if *id == 44
        )));
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::ExportPageRange(id) if *id == 44
        )));
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::ExportDocumentText(id) if *id == 44
        )));
        assert!(!app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::SaveExtractedText(id) if *id == 44
        )));
        let tab = app.tab_mut(44).unwrap();
        tab.extracted_text = Some("This page has selectable text.".to_string());
        tab.extracted_page = 0;
        app.draw(&mut canvas, 1.0);
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::SaveExtractedText(id) if *id == 44
        )));
    }

    #[test]
    fn bookmark_sidebar_switches_modes_and_jumps_to_outline_destinations() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let mut tab = DocumentTab::loading(72, PathBuf::from("sample.pdf"));
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 3,
            pages: vec![geometry; 3],
            bookmarks: vec![
                crate::pdf::Bookmark {
                    title: "Introduction".to_string(),
                    page: 0,
                    depth: 0,
                },
                crate::pdf::Bookmark {
                    title: "Results".to_string(),
                    page: 2,
                    depth: 1,
                },
            ],
            editable: true,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        app.tabs.push(tab);
        app.active_id = Some(72);
        let mut canvas = Canvas::new(1440, 940, 1.0, BG);
        app.draw(&mut canvas, 1.0);
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::SetSidebarMode(72, SidebarMode::Bookmarks)
        )));

        app.handle_action(Action::SetSidebarMode(72, SidebarMode::Bookmarks));
        app.draw(&mut canvas, 1.0);
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::JumpToPage(72, 0)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::JumpToPage(72, 2)))
        );
        app.handle_action(Action::JumpToPage(72, 2));
        assert_eq!(app.tab(72).unwrap().current_page, 2);
    }

    #[test]
    fn page_structure_events_keep_the_selection_and_finish_pending_actions() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        let make_info = |page_count: usize| DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count,
            pages: vec![geometry; page_count],
            bookmarks: Vec::new(),
            editable: true,
            requires_save_as: false,
            dirty: true,
            can_undo: false,
            can_redo: false,
        };
        let mut tab = DocumentTab::loading(46, PathBuf::from("sample.pdf"));
        tab.info = Some(make_info(3));
        tab.current_page = 1;
        tab.page_operation_pending = true;
        app.tabs.push(tab);
        app.active_id = Some(46);

        app.handle_worker_event(WorkerEvent::PageMoved {
            id: 46,
            from: 0,
            to: 2,
            result: Ok(make_info(3)),
        });
        let tab = app.tab(46).unwrap();
        assert_eq!(tab.current_page, 0);
        assert_eq!(tab.page_input, "1");
        assert!(!tab.page_operation_pending);
        assert!(tab.dirty);

        app.tab_mut(46).unwrap().page_operation_pending = true;
        app.handle_worker_event(WorkerEvent::PageInserted {
            id: 46,
            index: 2,
            result: Ok(make_info(4)),
        });
        let tab = app.tab(46).unwrap();
        assert_eq!(tab.current_page, 2);
        assert_eq!(tab.page_input, "3");
        assert!(!tab.page_operation_pending);
        assert!(tab.dirty);

        app.tab_mut(46).unwrap().page_operation_pending = true;
        app.handle_worker_event(WorkerEvent::PagesAppended {
            id: 46,
            start_index: 4,
            added_count: 2,
            result: Ok(make_info(6)),
        });
        let tab = app.tab(46).unwrap();
        assert_eq!(tab.current_page, 4);
        assert_eq!(tab.page_input, "5");
        assert!(!tab.page_operation_pending);
        assert!(tab.dirty);

        app.tab_mut(46).unwrap().current_page = 4;
        app.tab_mut(46).unwrap().dirty = false;
        assert!(app.begin_page_operation(46));
        app.handle_worker_event(WorkerEvent::PageDeleted {
            id: 46,
            page: 1,
            result: Ok(make_info(5)),
        });
        let tab = app.tab(46).unwrap();
        assert_eq!(tab.current_page, 3);
        assert_eq!(tab.page_input, "4");
        assert!(!tab.page_operation_pending);
        assert!(tab.dirty);

        app.tab_mut(46).unwrap().dirty = false;
        assert!(app.begin_page_operation(46));
        app.handle_worker_event(WorkerEvent::PagesAppended {
            id: 46,
            start_index: 0,
            added_count: 0,
            result: Err("No pages were appended".to_string()),
        });
        let tab = app.tab(46).unwrap();
        assert!(!tab.page_operation_pending);
        assert!(!tab.dirty);

        assert!(app.begin_page_operation(46));
        assert!(!app.begin_page_operation(46));
        app.handle_worker_event(WorkerEvent::Edited {
            id: 46,
            result: Ok(make_info(5)),
        });
        let tab = app.tab(46).unwrap();
        assert!(!tab.page_operation_pending);
        assert!(tab.dirty);

        let mut restored_saved_state = make_info(5);
        restored_saved_state.dirty = false;
        app.begin_page_operation(46);
        app.handle_worker_event(WorkerEvent::Edited {
            id: 46,
            result: Ok(restored_saved_state),
        });
        assert!(!app.tab(46).unwrap().dirty);
        assert_eq!(
            app.notice.as_ref().map(|(message, _)| message.as_str()),
            Some("Document matches its saved version")
        );

        assert!(app.begin_page_operation(46));
        app.handle_worker_event(WorkerEvent::Edited {
            id: 46,
            result: Err("simulated annotation failure".to_string()),
        });
        let tab = app.tab(46).unwrap();
        assert!(!tab.page_operation_pending);
        assert!(!tab.dirty);

        app.handle_worker_event(WorkerEvent::TextExtracted {
            id: 46,
            page: 1,
            result: Ok("stale page text".to_string()),
        });
        assert!(app.tab(46).unwrap().extracted_text.is_none());
        app.handle_worker_event(WorkerEvent::TextExtracted {
            id: 46,
            page: 3,
            result: Ok("current page text".to_string()),
        });
        assert_eq!(
            app.tab(46).unwrap().extracted_text.as_deref(),
            Some("current page text")
        );
    }

    #[test]
    fn read_only_and_single_page_documents_only_expose_valid_actions() {
        let mut app = App::new(PdfWorker::start(|| {}), Vec::new());
        let mut tab = DocumentTab::loading(45, PathBuf::from("sample.pdf"));
        let geometry = crate::pdf::PageGeometry {
            width: 612.0,
            height: 792.0,
            transform: [1.0, 0.0, 0.0, -1.0, 0.0, 792.0],
            rotation: 0,
        };
        tab.info = Some(DocumentInfo {
            path: PathBuf::from("sample.pdf"),
            title: "sample.pdf".to_string(),
            page_count: 1,
            pages: vec![geometry],
            bookmarks: Vec::new(),
            editable: false,
            requires_save_as: false,
            dirty: false,
            can_undo: false,
            can_redo: false,
        });
        app.tabs.push(tab);
        app.active_id = Some(45);
        let mut canvas = Canvas::new(1440, 940, 1.0, BG);

        app.draw(&mut canvas, 1.0);
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::ToggleTool(id, Tool::Select) if *id == 45
        )));
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::ExportPng(id) if *id == 45
        )));
        assert!(
            !app.hotspots.iter().any(|hotspot| matches!(
                &hotspot.action,
                Action::Save
                    | Action::SaveAs
                    | Action::ToggleTool(45, Tool::Highlight | Tool::Note | Tool::Pen)
                    | Action::FocusDocumentSearch(45)
                    | Action::RotatePage(45, _)
                    | Action::AskDeletePage(45)
                    | Action::MovePage(45, _, _)
                    | Action::InsertBlankPage(45)
                    | Action::DuplicatePage(45)
                    | Action::InsertPagesFromFile(45)
                    | Action::ExportPagePdf(45)
                    | Action::ExportPageRange(45)
                    | Action::ExtractText(45)
                    | Action::ExportDocumentText(45)
                    | Action::SaveExtractedText(45)
            )),
            "unexpected edit actions: {:?}",
            app.hotspots
                .iter()
                .map(|hotspot| &hotspot.action)
                .collect::<Vec<_>>()
        );
        app.handle_action(Action::FocusDocumentSearch(45));
        assert_eq!(app.focus, None);
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(message, error)| *error && message.contains("Text search"))
        );
        assert!(!app.ensure_document_editable(45));
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(message, error)| *error && message.contains("read-only"))
        );

        let info = app.tab_mut(45).unwrap().info.as_mut().unwrap();
        info.editable = true;
        app.draw(&mut canvas, 1.0);
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::Save))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::SaveAs))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::InsertBlankPage(45)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::DuplicatePage(45)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::InsertPagesFromFile(45)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::ToggleTool(45, Tool::Pen)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::ExportPageRange(45)))
        );
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::RotatePage(45, -90)))
        );
        assert!(
            !app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::AskDeletePage(45)))
        );

        let info = app.tab_mut(45).unwrap().info.as_mut().unwrap();
        info.page_count = 2;
        info.pages.push(geometry);
        app.draw(&mut canvas, 1.0);
        assert!(
            app.hotspots
                .iter()
                .any(|hotspot| matches!(&hotspot.action, Action::AskDeletePage(45)))
        );
        assert!(app.hotspots.iter().any(|hotspot| matches!(
            &hotspot.action,
            Action::MovePage(45, 0, 1) | Action::MovePage(45, 1, 0)
        )));
    }

    #[test]
    fn extension_is_normalized_for_the_selected_export_type() {
        assert_eq!(
            with_extension_if_missing(PathBuf::from("export"), "pdf"),
            PathBuf::from("export.pdf")
        );
        assert_eq!(
            with_extension_if_missing(PathBuf::from("export.PDF"), "pdf"),
            PathBuf::from("export.PDF")
        );
        assert_eq!(
            with_extension_if_missing(PathBuf::from("export.txt"), "pdf"),
            PathBuf::from("export.pdf")
        );
    }
}
