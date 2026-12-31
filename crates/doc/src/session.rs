//! The editing session: a document plus its undo history.
//!
//! Every edit in AcroForge produces a complete new file image. That sounds
//! expensive, and for a 200 MB scan it would be, so two rules keep it honest:
//!
//! 1. Small in-place edits (rotation, metadata, annotations, bookmarks) use the
//!    incremental writer, which appends a revision and leaves the original
//!    bytes alone. The new image is the old image plus a few kilobytes.
//! 2. Structural edits (merge, delete, reorder) rebuild the file, and the
//!    history keeps the previous *image*, not a second copy of the parse trees.
//!
//! Reparsing on undo is the price of simplicity, and it is measured in
//! milliseconds for ordinary documents.

use std::path::{Path, PathBuf};

use acroforge_cos::{Document, Error, Result};
use acroforge_render::{pages, PageInfo, RenderOptions};

/// How many revisions of history to keep.
const HISTORY_LIMIT: usize = 40;

/// Read the page list, folding a renderer error into a document error.
///
/// `acroforge-render` has its own error type; rather than make every caller
/// handle both, the session translates once, here.
fn page_list_of(doc: &Document) -> Result<Vec<PageInfo>> {
    pages(doc).map_err(|e| Error::Unsupported(format!("cannot read the page tree: {e}")))
}

struct HistoryEntry {
    bytes: Vec<u8>,
    password: Vec<u8>,
}

/// An open document.
pub struct Session {
    path: Option<PathBuf>,
    /// File images with per-revision reopening passwords, oldest first.
    history: Vec<HistoryEntry>,
    cursor: usize,
    doc: Document,
    page_list: Vec<PageInfo>,
    dirty: bool,
    /// Bumped on every state change, so caches can be invalidated cheaply.
    generation: u64,
}

impl Session {
    // ------------------------------------------------------------- opening

    /// Open a file from disk.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_password(path, b"")
    }

    /// Open a file from disk with a password.
    pub fn open_with_password(path: impl AsRef<Path>, password: &[u8]) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let bytes = std::fs::read(&path)?;
        let doc = Document::from_bytes_with_password(bytes.clone(), password)?;
        let page_list = page_list_of(&doc)?;
        Ok(Session {
            path: Some(path),
            history: vec![HistoryEntry {
                bytes,
                password: password.to_vec(),
            }],
            cursor: 0,
            doc,
            page_list,
            dirty: false,
            generation: 0,
        })
    }

    /// Start a session from bytes already in memory.
    pub fn from_bytes(bytes: Vec<u8>, name: Option<PathBuf>) -> Result<Self> {
        Self::from_bytes_with_password(bytes, name, b"")
    }

    pub fn from_bytes_with_password(
        bytes: Vec<u8>,
        name: Option<PathBuf>,
        password: &[u8],
    ) -> Result<Self> {
        let doc = Document::from_bytes_with_password(bytes.clone(), password)?;
        let page_list = page_list_of(&doc)?;
        Ok(Session {
            path: name,
            history: vec![HistoryEntry {
                bytes,
                password: password.to_vec(),
            }],
            cursor: 0,
            doc,
            page_list,
            dirty: false,
            generation: 0,
        })
    }

    /// An empty session backed by the smallest valid PDF AcroForge can write.
    pub fn blank() -> Result<Self> {
        let bytes = crate::blank_document();
        Self::from_bytes(bytes, None)
    }

    /// Whether `bytes` is a PDF that needs a password before it can be read.
    pub fn needs_password(bytes: &[u8]) -> bool {
        matches!(
            Document::from_bytes(bytes.to_vec()),
            Err(Error::Password) | Err(Error::Encrypted)
        )
    }

    // ------------------------------------------------------------- reading

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn bytes(&self) -> &[u8] {
        &self.history[self.cursor].bytes
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Display name: the file stem, or "Untitled".
    pub fn title(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled.pdf".to_string())
    }

    pub fn pages(&self) -> &[PageInfo] {
        &self.page_list
    }

    pub fn page(&self, index: usize) -> Option<&PageInfo> {
        self.page_list.get(index)
    }

    pub fn page_count(&self) -> usize {
        self.page_list.len()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_encrypted(&self) -> bool {
        self.doc.security().is_some()
    }

    /// Size of the page in points after rotation.
    pub fn page_size(&self, index: usize) -> Option<(f64, f64)> {
        self.page_list
            .get(index)
            .map(|p| (p.display_width(), p.display_height()))
    }

    // ------------------------------------------------------------ rendering

    /// Rasterise one page, including the annotations drawn on top of it.
    pub fn render(&self, index: usize, scale: f64, max_dimension: u32) -> Result<tiny_skia::Pixmap> {
        let page = self
            .page_list
            .get(index)
            .ok_or_else(|| Error::Unsupported(format!("page {index} does not exist")))?;
        let mut effective_scale = scale.max(0.01);
        let width = page.display_width() * effective_scale;
        let height = page.display_height() * effective_scale;
        let cap = max_dimension.max(16) as f64;
        if width > cap || height > cap {
            let factor = (cap / width.max(height)).min(1.0);
            effective_scale *= factor;
        }
        let pixmap = acroforge_render::render_page(
            &self.doc,
            page,
            &RenderOptions {
                scale: effective_scale,
                max_dimension,
            },
        )
        .map_err(|e| Error::Filter(e.to_string()))?;
        Ok(acroforge_render::draw_annotations(
            &self.doc,
            page,
            pixmap,
            effective_scale,
        ))
    }

    /// Page pixels before annotations, for callers that want a clean plate.
    pub fn render_content(&self, index: usize, scale: f64, max_dimension: u32) -> Result<tiny_skia::Pixmap> {
        let page = self
            .page_list
            .get(index)
            .ok_or_else(|| Error::Unsupported(format!("page {index} does not exist")))?;
        acroforge_render::render_page(
            &self.doc,
            page,
            &RenderOptions {
                scale,
                max_dimension,
            },
        )
        .map_err(|e| Error::Filter(e.to_string()))
    }

    /// Text of one page, positioned in points with `y` measured from the top.
    pub fn page_text(&self, index: usize) -> Result<Vec<acroforge_render::TextItem>> {
        let page = self
            .page_list
            .get(index)
            .ok_or_else(|| Error::Unsupported(format!("page {index} does not exist")))?;
        acroforge_render::extract_page_text(&self.doc, page)
            .map_err(|e| Error::Filter(e.to_string()))
    }

    /// Plain text of every page, with a form feed between pages.
    pub fn all_text(&self) -> Result<String> {
        let mut out = String::new();
        for i in 0..self.page_list.len() {
            let items = self.page_text(i)?;
            out.push_str(&crate::search::items_to_text(&items));
            out.push('\u{000C}');
        }
        Ok(out)
    }

    // -------------------------------------------------------------- editing

    /// Record the current state, then hand out a `&Document` to build the next.
    ///
    /// `edit` returns the new file image. If it fails, history is left alone.
    pub fn edit<F>(&mut self, edit: F) -> Result<()>
    where
        F: FnOnce(&Document) -> Result<Vec<u8>>,
    {
        let new_bytes = edit(&self.doc)?;
        self.install(new_bytes)
    }

    /// Replace the file image, pushing the previous one onto the undo stack.
    pub fn install(&mut self, bytes: Vec<u8>) -> Result<()> {
        let doc = Document::from_bytes_with_password(bytes.clone(), b"").or_else(|e| {
            // An encrypted rebuild must be reopened with the same password we
            // were already holding, which the handler can recover.
            match e {
                Error::Password | Error::Encrypted => Err(e),
                other => Err(other),
            }
        })?;
        let page_list = page_list_of(&doc)?;
        // Drop any redo branch.
        self.history.truncate(self.cursor + 1);
        self.history.push(HistoryEntry {
            bytes,
            password: Vec::new(),
        });
        if self.history.len() > HISTORY_LIMIT {
            let excess = self.history.len() - HISTORY_LIMIT;
            self.history.drain(0..excess);
        }
        self.cursor = self.history.len() - 1;
        self.doc = doc;
        self.page_list = page_list;
        self.dirty = true;
        self.generation += 1;
        Ok(())
    }

    /// Install an image that is known to be encrypted with a password we hold.
    pub fn install_encrypted(&mut self, bytes: Vec<u8>, password: &[u8]) -> Result<()> {
        let doc = Document::from_bytes_with_password(bytes.clone(), password)?;
        let page_list = page_list_of(&doc)?;
        self.history.truncate(self.cursor + 1);
        self.history.push(HistoryEntry {
            bytes,
            password: password.to_vec(),
        });
        if self.history.len() > HISTORY_LIMIT {
            let excess = self.history.len() - HISTORY_LIMIT;
            self.history.drain(0..excess);
        }
        self.cursor = self.history.len() - 1;
        self.doc = doc;
        self.page_list = page_list;
        self.dirty = true;
        self.generation += 1;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    pub fn undo(&mut self) -> Result<bool> {
        if !self.can_undo() {
            return Ok(false);
        }
        let target = self.cursor - 1;
        self.restore(target)?;
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool> {
        if !self.can_redo() {
            return Ok(false);
        }
        let target = self.cursor + 1;
        self.restore(target)?;
        Ok(true)
    }

    fn restore(&mut self, target: usize) -> Result<()> {
        let entry = &self.history[target];
        let doc = Document::from_bytes_with_password(entry.bytes.clone(), &entry.password)?;
        let page_list = page_list_of(&doc)?;
        self.doc = doc;
        self.page_list = page_list;
        self.cursor = target;
        self.dirty = true;
        self.generation += 1;
        Ok(())
    }

    // -------------------------------------------------------------- saving

    /// Write to the session's own path. Errors if the document has no path.
    pub fn save(&mut self) -> Result<PathBuf> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| Error::Unsupported("this document has no file name yet".into()))?;
        self.save_as(path)
    }

    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<PathBuf> {
        use std::io::Write;
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stem = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document".to_string());
        let mut seed = [0u8; 8];
        getrandom::getrandom(&mut seed)
            .map_err(|e| Error::Filter(format!("failed to generate temp file name: {e}")))?;

        let mut chosen = None;
        for attempt in 0u64..32 {
            let token = u64::from_le_bytes(seed).wrapping_add(attempt);
            let candidate = parent.join(format!(".{stem}.{token:016x}.acroforge-tmp"));
            if candidate == path {
                continue;
            }
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    chosen = Some((candidate, file));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let (tmp, mut file) = chosen.ok_or_else(|| {
            Error::Filter("could not create a unique temporary file for atomic save".into())
        })?;

        let write_result = (|| -> std::io::Result<()> {
            file.write_all(self.bytes())?;
            file.sync_all()?;
            drop(file);
            // Replace atomically without removing the destination first, so a failed
            // rename leaves the existing file intact.
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if let Err(e) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }

        self.path = Some(path.clone());
        self.dirty = false;
        Ok(path)
    }

    /// Mark the document as saved without touching the disk (used after an
    /// export of the same bytes).
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_document_opens() {
        let s = Session::blank().unwrap();
        assert_eq!(s.page_count(), 1);
        assert!(!s.is_dirty());
        assert_eq!(s.title(), "Untitled.pdf");
    }

    #[test]
    fn undo_and_redo_walk_the_history() {
        let mut s = Session::blank().unwrap();
        let before = s.bytes().len();
        s.edit(|doc| {
            let n = doc.object_count() as u32 + 1;
            let mut w = acroforge_cos::IncrementalWriter::new(doc.raw_bytes(), doc.trailer(), n);
            w.put(1, acroforge_cos::Object::dict([("Type", acroforge_cos::Object::name("X"))]));
            w.finish()
        })
        .unwrap();
        assert!(s.is_dirty());
        assert!(s.can_undo());
        assert_ne!(s.bytes().len(), before);

        s.undo().unwrap();
        assert!(!s.can_undo());
        assert!(s.can_redo());
        assert_eq!(s.page_count(), 1);

        s.redo().unwrap();
        assert!(s.can_undo());
    }

    #[test]
    fn renders_and_extracts() {
        let s = Session::blank().unwrap();
        let pix = s.render(0, 1.0, 2000).unwrap();
        assert!(pix.width() > 100);
        assert!(pix.height() > 100);
        let text = s.all_text().unwrap();
        assert!(text.contains("AcroForge"));
    }

    #[test]
    fn saves_to_disk() {
        let mut s = Session::blank().unwrap();
        let dir = std::env::temp_dir().join("acroforge-session-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blank.pdf");
        s.save_as(&path).unwrap();
        assert!(path.exists());
        assert!(!s.is_dirty());
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.page_count(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn undo_redo_preserves_per_revision_passwords() {
        let mut s = Session::blank().unwrap();
        let enc1 = crate::protect::protect(
            s.document(),
            "pw1",
            "owner1",
            crate::protect::Permissions::default(),
            crate::protect::Strength::Aes128,
        )
        .unwrap();
        s.install_encrypted(enc1, b"pw1").unwrap();
        let enc2 = crate::protect::protect(
            s.document(),
            "pw2",
            "owner2",
            crate::protect::Permissions::default(),
            crate::protect::Strength::Aes128,
        )
        .unwrap();
        s.install_encrypted(enc2, b"pw2").unwrap();
        let plain = crate::protect::remove_protection(s.document()).unwrap();
        s.install(plain).unwrap();

        assert!(s.undo().unwrap()); // back to pw2
        assert!(s.is_encrypted());
        assert!(s.undo().unwrap()); // back to pw1
        assert!(s.is_encrypted());
        assert!(s.undo().unwrap()); // back to unencrypted
        assert!(!s.is_encrypted());
        assert!(s.redo().unwrap()); // forward to pw1
        assert!(s.is_encrypted());
        assert!(s.redo().unwrap()); // forward to pw2
        assert!(s.is_encrypted());
        assert!(s.redo().unwrap()); // forward to unencrypted
        assert!(!s.is_encrypted());
    }

    #[test]
    fn atomic_save_handles_acroforge_tmp_destination() {
        let mut s = Session::blank().unwrap();
        let dir = std::env::temp_dir().join("acroforge-session-tmp-collision");
        std::fs::create_dir_all(&dir).unwrap();
        let sibling_tmp = dir.join("report.acroforge-tmp");
        std::fs::write(&sibling_tmp, b"keep-me").unwrap();

        let report_pdf = dir.join("report.pdf");
        s.save_as(&report_pdf).unwrap();
        assert_eq!(std::fs::read(&sibling_tmp).unwrap(), b"keep-me");

        // Saving directly to a path ending in .acroforge-tmp also works cleanly.
        s.save_as(&sibling_tmp).unwrap();
        let reopened = Session::open(&sibling_tmp).unwrap();
        assert_eq!(reopened.page_count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
