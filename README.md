# AcroForge

**AcroForge by Tervixa.corp / Tervixa Forge** is a native Rust PDF workspace for Windows, macOS, and Linux. It opens and renders documents locally, with no Electron shell, embedded browser, account, or upload step.

## What is here

The first application build provides a native desktop window with a home/recent screen, multi-document tabs, continuous PDF viewing, page navigation, zoom, text search, save/save-as, page rotation, removal, reordering, duplication, blank-page insertion and appending pages from other PDFs, PDF note/highlight annotations and visible freehand ink marks, PNG page export, extraction of the current page or an inclusive page range to a standalone PDF, and plain-text extraction/export for text-based PDFs. Use the up/down controls in the page sidebar to move pages, the copy control to duplicate the current page, or the plus button to insert a blank page after it. The Organize Pages panel can append pages from one or more local PDF files. The PDF viewer uses the pure-Rust Hayro renderer; lopdf handles document edits and output. All processing is local.

This is an early, deliberately scoped foundation—not an Adobe Acrobat replacement yet. Password-protected/encrypted PDFs, digital certificate signing, OCR, full existing-text editing, and print are not implemented. Pen strokes are visual page content, not cryptographic signatures. Page insertion preserves page content and annotations but does not merge document-level form fields or bookmarks; signed/certified source PDFs are rejected. Single-page PDF extraction keeps page content and annotations but drops document-level navigation/structure data; interactive forms and signed/certified PDFs are not accepted for extraction. PDF rendering follows Hayro's documented compatibility limits. A document that cannot be parsed by the editing backend opens read-only when its page tree can still be rendered; read-only PDFs can be viewed and exported as PNG, but text search/extraction, annotations, page edits, and saving are disabled.

## Run

```sh
cargo run --release
```

Open a PDF from **Open PDF**, drag a PDF onto the window, or pass a file path:

```sh
cargo run --release -- ./document.pdf
```

Build and test:

```sh
cargo test
cargo build --release
```

The Linux build uses X11 and Wayland, with Wayland portals for native file dialogs. Windows and macOS use their native window and dialog backends through winit and rfd. Package these platform builds separately; the current checkout and sandbox verification target Linux.

## Shortcuts

- `Ctrl/⌘ + O` — open a PDF
- `Ctrl/⌘ + S` — save
- `Ctrl/⌘ + Shift + S` — save as
- `Ctrl/⌘ + F` — find text
- `Ctrl/⌘ + 0` — fit page
- `Ctrl/⌘ + + / -` — zoom
- `Page Up / Page Down` — previous / next page
- `Escape` — leave a tool or close a panel

A bundled DejaVu Sans regular and bold face is used for consistent cross-platform interface text; its license is in `assets/fonts/LICENSE-DejaVu.txt`. Rust dependencies and their licenses are recorded in `Cargo.lock` and crate metadata.
