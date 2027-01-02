# AcroForge

**Pure native cross-platform PDF studio** engineered from scratch in **Rust + Slint (`.slint`)** — zero WebView, zero Electron, zero telemetry, 100% offline-first.

Built by **Tervixa Forge**, the software & AI discipline of **Tervixa.corp** (`Build. Innovate. Learn.`).

- Parent Company: [https://tervixa.in](https://tervixa.in)
- Tervixa Forge: [https://forge.tervixa.in](https://forge.tervixa.in)
- Repository: [https://github.com/Tervixa-corp/Acroforge](https://github.com/Tervixa-corp/Acroforge)
- Clean-room architectural reference: [PdfCraft](https://github.com/storytold/pdfcraft) (ArtCraft / `storytold`)

---

## Architecture

| Crate / App | Role |
|---|---|
| `crates/cos` | Core PDF object model, lexer, tolerant parser, xref tables/streams, hardened repair/xref rebuild (`repair_pdf`), signed-save guard, object streams, stream filters, `PdfBuilder`, `IncrementalWriter`, and Standard Security Handler (RC4-128, AES-128, AES-256). |
| `crates/render` | Page tree resolution, inherited attributes, `/Rotate` geometry, content-stream interpreter (`tiny-skia`), text glyph extraction, and annotation rendering. |
| `crates/ops` | Lossless structural page operations (merge, split, rotate, reorder, move, delete, extract, insert, replace, duplicate, reverse, crop, page boxes), print imposition (N-Up 2/4/9/16-up, saddle-stitch booklet, poster/tile split), CropBox-clipped PDF-page stamps & watermarks, headers & footers, Bates numbering, printer marks, backgrounds, and text overlays. |
| `crates/doc` | Editing session with 40-step undo/redo & atomic saves; annotations & upright stamps on rotated pages; rich XFDF 3.0 & FDF comment exchange; AcroForm reading, creation, auto-detection ("Identify Forms"), filling, reset, CSV/XFDF, flattening; bookmarks; metadata & font/image/layer inventory; embedded attachments; create PDF (blank, images, text/Markdown); image overlays; exports (PNG, JPEG, TIFF, SVG, TXT, HTML, Markdown, RTF, DOCX, XLSX, PPTX, XML, CSV); password protection; permanent literal & PII regex redaction (Luhn/IBAN Mod-97/SSN/email/phone/IPv4 + metadata scrub) & document sanitization; SHA-256/Ed25519 `/ByteRange` digital signing & tamper verification; accessibility audit & auto-tagging; scan cleanup (deskew, despeckle, background & shadow removal); PDF/A-2b & PDF/X-1a/4 validation + PDF/A-2b conversion; JSON batch action pipelines; print-production preflight, grayscale conversion, hairline fix & output preview; document comparison (text diff + pixel heatmap); PDF optimizer (reachability GC + Flate compression); calibrated measurement tools. |
| `crates/ui` | Native **Slint 1.19** (`theme.slint`, `widgets.slint`, `main.slint`) desktop interface styled with AcroForge Design System v2.0 (flat matte tonal surfaces, floating islands, zero gradients), Tervixa Forge branding, dark/light themes, vector SVG icons, multi-tab strip, Home dashboard, collapsible All Tools drawer with live sub-panels, quick-action tool rail, Organize grid view, Imposition & Batch Pipeline modals, Compare redline view, Find bar (`Ctrl+F`), Command Palette (`Ctrl+K`), right inspector panels, modals, toast feedback, and persisted preferences/recent files. Pure Rust `femtovg` OpenGL renderer with automatic CPU software fallback. |
| `apps/acroforge` | Native desktop application binary (`acroforge.exe`). Accepts an optional PDF file path argument. |
| `apps/acroforge-cli` | Headless CLI (`acroforge-cli.exe`) exposing 63 PDF commands for automation and scripting. |

> **Note:** Legacy crates under `crates/engine/` and `crates/ui-egui/` remain on disk for reference and are not part of the active Slint workspace in `Cargo.toml`.

---

## Building & Testing

```bash
# Run all workspace unit, integration, and doc tests
cargo test --workspace

# Build native desktop app & CLI (dev)
cargo build --workspace

# Build optimized release binaries
cargo build --release --workspace
```

On Windows, `apps/acroforge/build.rs` embeds the application icon and `VERSIONINFO` automatically for the active target toolchain:
- **MSVC toolchain:** uses `rc.exe` (checked via the `RC` environment variable, `PATH`, and installed Windows Kits 10 SDK directories).
- **GNU toolchain:** (`cargo +stable-x86_64-pc-windows-gnu ...`) uses `windres` (checked via the `WINDRES` environment variable, `<arch>-w64-mingw32-windres`, and `PATH` — for example, add your MinGW / w64devkit `bin` directory to `PATH`).
- Non-Windows targets skip resource compilation automatically. If no resource compiler is available on a Windows build host or CI runner, the build emits a Cargo warning and continues without embedded icon/version resources.

### Quick CLI Examples

```bash
acroforge-cli info
acroforge-cli create-blank report.pdf a4 3 "Quarterly Report"
acroforge-cli watermark report.pdf "CONFIDENTIAL" report_wm.pdf
acroforge-cli sign report_wm.pdf "Hritvik" "Approval" signed.pdf
acroforge-cli verify signed.pdf
acroforge-cli protect signed.pdf userpw ownerpw locked.pdf
acroforge-cli redact-search report.pdf "Quarterly" redacted.pdf
acroforge-cli compare report.pdf redacted.pdf diff.png
acroforge-cli optimize redacted.pdf optimized.pdf
acroforge-cli export report.pdf docx report.docx
acroforge-cli export report.pdf xlsx report.xlsx
acroforge-cli export report.pdf pptx report.pptx
acroforge-cli n-up report.pdf 4 report_4up.pdf
acroforge-cli booklet report.pdf report_booklet.pdf
acroforge-cli poster report.pdf 2 2 report_poster.pdf
acroforge-cli redact-pii report.pdf all report_pii_clean.pdf
acroforge-cli sanitize report.pdf report_sanitized.pdf
acroforge-cli repair report.pdf report_repaired.pdf
acroforge-cli scan-clean report.pdf report_clean.pdf
acroforge-cli detect-forms report.pdf report_forms.pdf
acroforge-cli pdfa-check report.pdf a2b
acroforge-cli pdfa-convert report.pdf report_pdfa.pdf "Quarterly Report"
acroforge-cli comments-fdf report.pdf comments.fdf
acroforge-cli pipeline recipe.json report.pdf report_macro.pdf --dry-run
acroforge-cli a11y report.pdf --fix tagged.pdf "Quarterly Report"
acroforge-cli inspect signed.pdf --json
```

---

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.
