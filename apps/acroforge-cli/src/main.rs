//! AcroForge Headless CLI — Complete PDF Workbench & Automation Tool
//! Tervixa Forge (Tervixa.corp) · https://forge.tervixa.in

use std::path::PathBuf;

use acroforge_cos::{repair_pdf_with_options, Document, RepairOptions};
use acroforge_doc::{
    accessibility_check, add_attachment, add_stamp, auto_tag_document, blank_pdf, bookmarks,
    clean_scanned_pdf, compare_documents, compare_report_html, convert_to_grayscale,
    convert_to_pdfa2b, create_combo_box, create_from_images, create_from_text,
    create_signature_field, delete_attachment, document_csv, document_docx, document_markdown,
    document_pptx, document_rtf, document_xlsx, document_xml, export, export_comments_fdf,
    export_comments_xfdf, export_form_csv, export_form_xfdf, export_page_svg, export_tiff, forms,
    hairline_fix, identify_and_create_forms, import_comments_fdf, import_comments_xfdf,
    inspect_raw, list_attachments, list_fonts, list_images, list_layers, metadata,
    ocr_image_to_pdf, optimize_pdf, preflight_check, prepare_print_pdf, protect, redact_pii,
    remove_protection, replace_text_in_pdf, run_pipeline_bytes, run_pipeline_directory,
    sanitize_pdf, search, search_and_redact, set_page_labels, sign_document_ed25519,
    validate_standard, verify_signatures, AnnotStyle, ExportFormat, FormDetectOptions, LabelStyle,
    Mark, PageSize, PdfStandard, PiiPreset, PipelineRecipe, SanitizeOptions, ScanCleanOptions,
    Session, SignatureStatus,
};
use acroforge_ops::{
    add_bates_numbering, add_header_footer, add_printer_marks, add_watermark, booklet_pdf,
    crop_page, delete_pages, duplicate_page, extract_pages, merge, n_up_pdf, poster_split_pdf,
    reorder_pages, reverse_pages, rotate_pages, split_every, BatesOptions, BookletOptions,
    HeaderFooterOptions, NUpOptions, PosterOptions, PrinterMarksOptions, WatermarkOptions,
};
use anyhow::{anyhow, Context, Result};

fn print_help() {
    println!(
        "AcroForge CLI v{} — Tervixa Forge (Tervixa.corp)\n\
         https://tervixa.in  ·  https://forge.tervixa.in  ·  https://github.com/Tervixa-corp/Acroforge\n\n\
         COMMANDS:\n\
         \x20 info                                      Show AcroForge specs & capabilities\n\
         \x20 inspect <in.pdf> [--json]                 Inspect metadata, pages, fonts, images, security\n\
         \x20 render <in.pdf> <page1> <scale> <out.png> Render a page to PNG\n\
         \x20 text <in.pdf> [out.txt]                   Extract document text\n\
         \x20 search <in.pdf> <query> [--case]          Search document text\n\
         \x20 export <in.pdf> <fmt> <out>               Export png|jpg|tiff|svg|txt|html|md|rtf|docx|xlsx|pptx|xml|csv\n\
         \x20 create-blank <out.pdf> [size] [pages]     Create blank PDF (a4|letter|legal|a3|tabloid)\n\
         \x20 create-images <out.pdf> <img1> [img2...]  Convert images to PDF\n\
         \x20 create-text <in.txt> <out.pdf> [title]    Convert text/Markdown to PDF\n\
         \x20 combine <out.pdf> <a.pdf> <b.pdf> [...]   Merge multiple PDFs losslessly\n\
         \x20 split <in.pdf> <every_n> <out_dir>        Split PDF every N pages\n\
         \x20 rotate <in.pdf> <pages_csv> <deg> <out>   Rotate pages (1-based csv, e.g. 1,2)\n\
         \x20 delete <in.pdf> <pages_csv> <out.pdf>     Delete pages\n\
         \x20 extract <in.pdf> <pages_csv> <out.pdf>    Extract pages\n\
         \x20 reorder <in.pdf> <order_csv> <out.pdf>    Reorder pages\n\
         \x20 duplicate <in.pdf> <page1> <out.pdf>      Duplicate a page\n\
         \x20 reverse <in.pdf> <out.pdf>                Reverse page order\n\
         \x20 crop <in.pdf> <page1> <x0,y0,x1,y1> <out> Crop a page\n\
         \x20 watermark <in.pdf> <text> <out.pdf>       Stamp diagonal watermark\n\
         \x20 header-footer <in.pdf> <hdr> <ftr> <out>  Add header & footer ({{page}}/{{total}}/{{date}})\n\
         \x20 bates <in.pdf> <prefix> <start> <out.pdf> Add Bates numbering\n\
         \x20 protect <in.pdf> <user_pw> <owner> <out>  Encrypt with AES-256\n\
         \x20 unprotect <in.pdf> <pw> <out.pdf>         Remove password protection\n\
         \x20 redact-search <in.pdf> <term> <out.pdf>   Search & permanently redact (+ scrub metadata)\n\
         \x20 annotate <in.pdf> <kind> <p1> <txt> <out> Add note|highlight|stamp\n\
         \x20 comments-xfdf <in.pdf> <out.xfdf>         Export comments as XFDF\n\
         \x20 forms-csv <in.pdf> <out.csv>              Export form fields as CSV\n\
         \x20 forms-xfdf <in.pdf> <out.xfdf>            Export form fields as XFDF\n\
         \x20 forms-flatten <in.pdf> <out.pdf>          Flatten form fields permanently\n\
         \x20 bookmark-add <in.pdf> <title> <p1> <out>  Add bookmark\n\
         \x20 attach <in.pdf> <file> <out.pdf>          Embed file attachment\n\
         \x20 sign <in.pdf> <signer> <reason> <out.pdf> Apply Ed25519 asymmetric digital signature\n\
         \x20 verify <in.pdf>                           Verify Ed25519 & SHA-256 digital signatures\n\
         \x20 replace-text <in> <old> <new> <out.pdf>   Replace text inside PDF content streams\n\
         \x20 comments-import <in> <in.xfdf> <out.pdf>  Import XFDF comments into PDF\n\
         \x20 attach-delete <in> <name> <out.pdf>       Remove an embedded attachment\n\
         \x20 page-labels <in> <prefix> <D|R|r|A|a> <o> Set logical /PageLabels numbering\n\
         \x20 combo-add <in> <name> <opts_csv> <out>    Add dropdown ComboBox field\n\
         \x20 sig-field-add <in> <name> <out.pdf>       Add empty signature field\n\
         \x20 print-prep <in> <range> <gray> <mrk> <o>  Prepare print-ready PDF\n\
         \x20 compare-html <a.pdf> <b.pdf> <out.html>   Export HTML compare report\n\
         \x20 inspect-raw <in.pdf>                      Deep COS objects/streams/trailer dump\n\
         \x20 ocr <image> <out_base> [lang]             Run local Tesseract OCR if installed\n\
         \x20 a11y <in.pdf> [--fix <out.pdf> <title>]   Accessibility audit (optional auto-tag fix)\n\
         \x20 preflight <in.pdf>                        Print-production preflight check\n\
         \x20 print-marks <in.pdf> <out.pdf>            Add crop/registration marks & color bars\n\
         \x20 grayscale <in.pdf> <out.pdf>              Convert colors to DeviceGray\n\
         \x20 hairline-fix <in.pdf> <min_pt> <out.pdf>  Fix hairline strokes\n\
         \x20 compare <a.pdf> <b.pdf> [diff.png]        Compare text & pixel diff heatmap\n\
         \x20 optimize <in.pdf> <out.pdf>               GC unused objects & Flate-compress streams\n\
         \x20 n-up <in.pdf> <2|4|9|16> <out.pdf>        Impose N pages per sheet [--margin PT] [--gutter PT] [--no-border]\n\
         \x20 booklet <in.pdf> <out.pdf>                Saddle-stitch booklet imposition [--rtl] [--no-fold]\n\
         \x20 poster <in.pdf> <cols> <rows> <out.pdf>   Poster/tile split [--overlap PT] [--no-marks]\n\
         \x20 redact-pii <in.pdf> <presets|all> <out>   Redact PII (card,iban,ssn,email,phone,ipv4) [--custom PAT] [--no-meta]\n\
         \x20 sanitize <in.pdf> <out.pdf>               Strip JS/actions/links/attachments/metadata/hidden layers\n\
         \x20 repair <in.pdf> <out.pdf> [--force]       Hardened xref rebuild & recovery (signed-save guarded)\n\
         \x20 scan-clean <in.pdf> <out.pdf>             Deskew, despeckle, background & shadow cleanup\n\
         \x20 detect-forms <in.pdf> <out.pdf>           Auto-detect & create AcroForm text/checkbox fields\n\
         \x20 pipeline <recipe.json> <in> <out>         Run JSON batch macro on file or directory [--dry-run]\n\
         \x20 pdfa-check <in.pdf> [a2b|x1a|x4]          Validate PDF/A-2b, PDF/X-1a, or PDF/X-4 compliance\n\
         \x20 pdfa-convert <in.pdf> <out.pdf> [title]   Convert to PDF/A-2b with XMP & sRGB ICC OutputIntent\n\
         \x20 comments-fdf <in.pdf> <out.fdf>           Export annotations as FDF\n\
         \x20 comments-fdf-import <in> <in.fdf> <out>   Import FDF annotations into PDF",
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_page_1based(s: &str) -> Result<usize> {
    s.trim()
        .parse::<usize>()
        .context("invalid page number")
        .and_then(|n| n.checked_sub(1).ok_or_else(|| anyhow!("pages are 1-based")))
}

fn parse_pages_1based(csv: &str) -> Result<Vec<usize>> {
    csv.split(',').map(parse_page_1based).collect()
}

fn read_doc(path: &str) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("failed to read {path}"))?;
    Document::from_bytes(bytes).map_err(|e| anyhow!("{e}"))
}

fn write_out(path: &str, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("failed to write {path}"))?;
    println!("Wrote {} ({} bytes)", path, bytes.len());
    Ok(())
}

fn arg<'a>(args: &'a [String], idx: usize, name: &str) -> Result<&'a str> {
    args.get(idx)
        .map(String::as_str)
        .ok_or_else(|| anyhow!("missing argument <{name}>"))
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_help();
        return Ok(());
    };

    match cmd {
        "help" | "--help" | "-h" => print_help(),
        "info" => {
            println!("AcroForge v{} (Pure Rust + Slint Native)", env!("CARGO_PKG_VERSION"));
            println!("Company: Tervixa.corp | Subbrand: Tervixa Forge");
            println!("Web: https://tervixa.in | https://forge.tervixa.in");
            println!("Repo: https://github.com/Tervixa-corp/Acroforge");
            println!("Engine: acroforge-cos, acroforge-render, acroforge-ops, acroforge-doc");
            println!("Capabilities: PDF 1.0-1.7, RC4/AES-128/AES-256, Annotations, AcroForms,");
            println!("  Watermarks, Headers/Footers, Bates, Printer Marks, Redaction, SHA-256 Signing,");
            println!("  DOCX/RTF/HTML/MD/XML/CSV/PNG/JPEG/TIFF/SVG Export, Compare, Optimize, A11y, Preflight");
        }
        "inspect" => {
            let path = arg(&args, 1, "in.pdf")?;
            let doc = read_doc(path)?;
            let info = metadata::info(&doc);
            let fonts = list_fonts(&doc);
            let images = list_images(&doc);
            let layers = list_layers(&doc);
            let atts = list_attachments(&doc);
            let fields = forms::read_fields(&doc).unwrap_or_default();
            let annots = acroforge_doc::annotate::list_annots(&doc).unwrap_or_default();
            let sigs = verify_signatures(&doc);
            if args.iter().any(|a| a == "--json") {
                let json = serde_json::json!({
                    "version": info.version,
                    "pages": info.pages,
                    "size_bytes": info.size,
                    "first_page_pts": info.first_page,
                    "encrypted": info.encryption,
                    "linearized": info.linearized,
                    "title": info.metadata.title,
                    "author": info.metadata.author,
                    "fonts": fonts,
                    "images": images,
                    "layers": layers,
                    "attachments": atts,
                    "form_fields": fields.len(),
                    "annotations": annots.len(),
                    "signatures": sigs,
                });
                println!("{}", serde_json::to_string_pretty(&json)?);
            } else {
                println!("File: {path}");
                println!("PDF Version: {} | Pages: {} | Size: {} bytes", info.version, info.pages, info.size);
                println!("Title: {} | Author: {}", info.metadata.title, info.metadata.author);
                println!("Encryption: {}", info.encryption.unwrap_or_else(|| "None".into()));
                println!(
                    "Fonts: {} | Images: {} | Layers: {} | Attachments: {} | Fields: {} | Annots: {} | Sigs: {}",
                    fonts.len(), images.len(), layers.len(), atts.len(), fields.len(), annots.len(), sigs.len()
                );
                for s in &sigs {
                    let status = match s.status {
                        SignatureStatus::Trusted => "VALID/TRUSTED",
                        SignatureStatus::IntegrityOnlyUntrusted => "VALID/UNTRUSTED",
                        SignatureStatus::UnkeyedIntegritySeal => "INTEGRITY-SEAL",
                        SignatureStatus::Unsigned => "UNSIGNED",
                        SignatureStatus::Invalid => "INVALID",
                    };
                    let scope = if s.covers_full_file {
                        "full file"
                    } else {
                        "partial ByteRange"
                    };
                    println!("  Sig [{}] {} ({})", status, s.signer, scope);
                }
            }
        }
        "render" => {
            let s = Session::open(arg(&args, 1, "in.pdf")?)?;
            let page = parse_page_1based(arg(&args, 2, "page1")?)?;
            let scale = arg(&args, 3, "scale")?.parse::<f64>()?;
            let out = arg(&args, 4, "out.png")?;
            export::page_image(&s, page, scale, ExportFormat::Png, out)?;
            println!("Rendered page {} to {out}", page + 1);
        }
        "text" => {
            let s = Session::open(arg(&args, 1, "in.pdf")?)?;
            let text = export::document_text(&s)?;
            if let Some(out) = args.get(2) {
                std::fs::write(out, &text)?;
                println!("Extracted {} chars to {out}", text.len());
            } else {
                println!("{text}");
            }
        }
        "search" => {
            let s = Session::open(arg(&args, 1, "in.pdf")?)?;
            let q = arg(&args, 2, "query")?;
            let cs = args.iter().any(|a| a == "--case");
            let hits = search(&s, q, cs)?;
            println!("Found {} match(es):", hits.len());
            for h in hits {
                println!("  [p.{}] {}", h.page + 1, h.line);
            }
        }
        "export" => {
            let s = Session::open(arg(&args, 1, "in.pdf")?)?;
            let fmt = arg(&args, 2, "fmt")?.to_ascii_lowercase();
            let out = arg(&args, 3, "out")?;
            let title = s.title();
            match fmt.as_str() {
                "png" => { export::page_image(&s, 0, 2.0, ExportFormat::Png, out)?; }
                "jpg" | "jpeg" => { export::page_image(&s, 0, 2.0, ExportFormat::Jpeg, out)?; }
                "tiff" | "tif" => { export_tiff(&s, 0, 2.0, out)?; }
                "svg" => { export_page_svg(&s, 0, 2.0, out)?; }
                "docx" => { document_docx(&s, &title, out)?; }
                "xlsx" => { document_xlsx(&s, &title, out)?; }
                "pptx" => { document_pptx(&s, &title, out)?; }
                "rtf" => std::fs::write(out, document_rtf(&s, &title)?)?,
                "html" => std::fs::write(out, export::document_html(&s, &title)?)?,
                "md" => std::fs::write(out, document_markdown(&s, &title)?)?,
                "txt" => std::fs::write(out, export::document_text(&s)?)?,
                "xml" => std::fs::write(out, document_xml(&s, &title)?)?,
                "csv" => std::fs::write(out, document_csv(&s)?)?,
                other => return Err(anyhow!("unsupported format: {other}")),
            }
            println!("Exported ({fmt}) to {out}");
        }
        "create-blank" => {
            let out = arg(&args, 1, "out.pdf")?;
            let size = PageSize::from_name(args.get(2).map(String::as_str).unwrap_or("a4"));
            let pages = match args.get(3) {
                Some(s) => {
                    let n = s.trim().parse::<usize>().context("invalid page count")?;
                    if n == 0 {
                        return Err(anyhow!("page count must be at least 1"));
                    }
                    n
                }
                None => 1,
            };
            let title = args.get(4).map(String::as_str).unwrap_or("AcroForge Document");
            write_out(out, &blank_pdf(size, false, pages, title))?;
        }
        "create-images" => {
            let out = arg(&args, 1, "out.pdf")?;
            let imgs: Vec<PathBuf> = args.iter().skip(2).map(PathBuf::from).collect();
            write_out(out, &create_from_images(&imgs)?)?;
        }
        "create-text" => {
            let text = std::fs::read_to_string(arg(&args, 1, "in.txt")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let title = args.get(3).map(String::as_str).unwrap_or("Converted Document");
            write_out(out, &create_from_text(&text, title, PageSize::A4, 11.0)?)?;
        }
        "combine" => {
            let out = arg(&args, 1, "out.pdf")?;
            let mut docs = Vec::new();
            for p in args.iter().skip(2) {
                docs.push(read_doc(p)?);
            }
            let refs: Vec<&Document> = docs.iter().collect();
            write_out(out, &merge(&refs)?)?;
        }
        "split" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let every = arg(&args, 2, "every_n")?.parse::<usize>()?.max(1);
            let dir = PathBuf::from(arg(&args, 3, "out_dir")?);
            std::fs::create_dir_all(&dir)?;
            let parts = split_every(&doc, every)?;
            for (i, bytes) in parts.iter().enumerate() {
                let p = dir.join(format!("split-{:03}.pdf", i + 1));
                std::fs::write(&p, bytes)?;
                println!("Wrote {}", p.display());
            }
        }
        "rotate" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let pages = parse_pages_1based(arg(&args, 2, "pages_csv")?)?;
            let deg = arg(&args, 3, "deg")?.parse::<i32>()?;
            write_out(arg(&args, 4, "out.pdf")?, &rotate_pages(&doc, &pages, deg)?)?;
        }
        "delete" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let pages = parse_pages_1based(arg(&args, 2, "pages_csv")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &delete_pages(&doc, &pages)?)?;
        }
        "extract" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let pages = parse_pages_1based(arg(&args, 2, "pages_csv")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &extract_pages(&doc, &pages)?)?;
        }
        "reorder" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let order = parse_pages_1based(arg(&args, 2, "order_csv")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &reorder_pages(&doc, &order)?)?;
        }
        "duplicate" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let pg = parse_page_1based(arg(&args, 2, "page1")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &duplicate_page(&doc, pg)?)?;
        }
        "reverse" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 2, "out.pdf")?, &reverse_pages(&doc)?)?;
        }
        "crop" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let pg = parse_page_1based(arg(&args, 2, "page1")?)?;
            let coords: Vec<f64> = arg(&args, 3, "x0,y0,x1,y1")?
                .split(',')
                .map(|s| s.trim().parse::<f64>().context("invalid crop coordinate"))
                .collect::<Result<Vec<_>>>()?;
            if coords.len() != 4 || coords.iter().any(|c| !c.is_finite()) {
                return Err(anyhow!("crop rect requires 4 finite comma-separated floats"));
            }
            write_out(arg(&args, 4, "out.pdf")?, &crop_page(&doc, pg, [coords[0], coords[1], coords[2], coords[3]])?)?;
        }
        "watermark" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let opts = WatermarkOptions { text: arg(&args, 2, "text")?.to_string(), ..Default::default() };
            write_out(arg(&args, 3, "out.pdf")?, &add_watermark(&doc, &opts)?)?;
        }
        "header-footer" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let opts = HeaderFooterOptions {
                header_center: arg(&args, 2, "header")?.to_string(),
                footer_center: arg(&args, 3, "footer")?.to_string(),
                ..Default::default()
            };
            write_out(arg(&args, 4, "out.pdf")?, &add_header_footer(&doc, &opts)?)?;
        }
        "bates" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let opts = BatesOptions {
                prefix: arg(&args, 2, "prefix")?.to_string(),
                start_number: arg(&args, 3, "start")?.parse()?,
                ..Default::default()
            };
            write_out(arg(&args, 4, "out.pdf")?, &add_bates_numbering(&doc, &opts)?)?;
        }
        "protect" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = protect(
                &doc,
                arg(&args, 2, "user_pw")?,
                arg(&args, 3, "owner_pw")?,
                acroforge_doc::protect::Permissions::read_only(),
                acroforge_doc::protect::Strength::Aes256,
            )?;
            write_out(arg(&args, 4, "out.pdf")?, &out)?;
        }
        "unprotect" => {
            let bytes = std::fs::read(arg(&args, 1, "in.pdf")?)?;
            let doc = Document::from_bytes_with_password(bytes, arg(&args, 2, "pw")?.as_bytes())?;
            write_out(arg(&args, 3, "out.pdf")?, &remove_protection(&doc)?)?;
        }
        "redact-search" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let (out, n) = search_and_redact(&doc, arg(&args, 2, "term")?, false, true, "AcroForge CLI")?;
            if n == 0 {
                return Err(anyhow!("redaction removed 0 matches"));
            }
            write_out(arg(&args, 3, "out.pdf")?, &out)?;
            println!("Redacted {n} match(es) permanently.");
        }
        "annotate" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let kind = arg(&args, 2, "kind")?;
            let pg = parse_page_1based(arg(&args, 3, "page1")?)?;
            let txt = arg(&args, 4, "text")?;
            let bytes = match kind {
                "note" => acroforge_doc::annotate::add_note(&doc, pg, (72.0, 120.0), txt, "AcroForge CLI")?,
                "highlight" => acroforge_doc::annotate::add_mark(&doc, pg, Mark::Highlight, &[[72.0, 100.0, 280.0, 122.0]], &AnnotStyle::highlight(), txt, "AcroForge CLI")?,
                "stamp" => add_stamp(&doc, pg, [72.0, 160.0, 220.0, 200.0], txt, (0.09, 0.56, 0.24), "AcroForge CLI")?,
                _ => return Err(anyhow!("kind must be note|highlight|stamp")),
            };
            write_out(arg(&args, 5, "out.pdf")?, &bytes)?;
        }
        "comments-xfdf" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let xml = export_comments_xfdf(&doc)?;
            std::fs::write(arg(&args, 2, "out.xfdf")?, xml)?;
        }
        "forms-csv" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            std::fs::write(arg(&args, 2, "out.csv")?, export_form_csv(&doc)?)?;
        }
        "forms-xfdf" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            std::fs::write(arg(&args, 2, "out.xfdf")?, export_form_xfdf(&doc)?)?;
        }
        "forms-flatten" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 2, "out.pdf")?, &forms::flatten(&doc)?)?;
        }
        "bookmark-add" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let refs: Vec<_> = acroforge_ops::collect_pages(&doc)?.into_iter().filter_map(|p| p.r).collect();
            let pg = parse_page_1based(arg(&args, 3, "page1")?)?;
            write_out(arg(&args, 4, "out.pdf")?, &bookmarks::add(&doc, &refs, arg(&args, 2, "title")?, Some(pg))?)?;
        }
        "attach" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let fpath = PathBuf::from(arg(&args, 2, "file")?);
            let data = std::fs::read(&fpath)?;
            let name = fpath.file_name().unwrap_or_default().to_string_lossy().into_owned();
            write_out(arg(&args, 3, "out.pdf")?, &add_attachment(&doc, &name, &data, "CLI attachment")?)?;
        }
        "sign" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let (bytes, pk) = sign_document_ed25519(
                &doc,
                arg(&args, 2, "signer")?,
                arg(&args, 3, "reason")?,
                "Tervixa Forge",
                0,
                [72.0, 680.0, 310.0, 742.0],
            )?;
            write_out(arg(&args, 4, "out.pdf")?, &bytes)?;
            println!("Ed25519 Public Key (base64): {pk}");
        }
        "replace-text" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let (bytes, hits) = replace_text_in_pdf(&doc, arg(&args, 2, "old")?, arg(&args, 3, "new")?, false)?;
            write_out(arg(&args, 4, "out.pdf")?, &bytes)?;
            println!("Replaced {hits} occurrence(s).");
        }
        "comments-import" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let xfdf = std::fs::read_to_string(arg(&args, 2, "in.xfdf")?)?;
            let (bytes, n) = import_comments_xfdf(&doc, &xfdf)?;
            write_out(arg(&args, 3, "out.pdf")?, &bytes)?;
            println!("Imported {n} comment(s).");
        }
        "attach-delete" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &delete_attachment(&doc, arg(&args, 2, "name")?)?)?;
        }
        "page-labels" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let prefix = arg(&args, 2, "prefix")?;
            let style = match arg(&args, 3, "style")? {
                "R" => LabelStyle::UpperRoman,
                "r" => LabelStyle::LowerRoman,
                "A" => LabelStyle::UpperAlpha,
                "a" => LabelStyle::LowerAlpha,
                _ => LabelStyle::Decimal,
            };
            write_out(arg(&args, 4, "out.pdf")?, &set_page_labels(&doc, prefix, style, 1)?)?;
        }
        "combo-add" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let opts: Vec<&str> = arg(&args, 3, "opts_csv")?.split(',').map(str::trim).collect();
            write_out(arg(&args, 4, "out.pdf")?, &create_combo_box(&doc, 0, arg(&args, 2, "name")?, [72.0, 200.0, 240.0, 224.0], &opts)?)?;
        }
        "sig-field-add" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 3, "out.pdf")?, &create_signature_field(&doc, 0, arg(&args, 2, "name")?, [72.0, 260.0, 270.0, 316.0])?)?;
        }
        "print-prep" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let gray = arg(&args, 3, "gray")?.eq_ignore_ascii_case("true");
            let marks = arg(&args, 4, "marks")?.eq_ignore_ascii_case("true");
            write_out(arg(&args, 5, "out.pdf")?, &prepare_print_pdf(&doc, arg(&args, 2, "range")?, gray, marks)?)?;
        }
        "compare-html" => {
            let a = Session::open(arg(&args, 1, "a.pdf")?)?;
            let b = Session::open(arg(&args, 2, "b.pdf")?)?;
            let rep = compare_documents(&a, &b, 0)?;
            let html = compare_report_html(&rep, arg(&args, 1, "a.pdf")?, arg(&args, 2, "b.pdf")?);
            let out = arg(&args, 3, "out.html")?;
            std::fs::write(out, html)?;
            println!("Saved compare HTML report to {out}");
        }
        "inspect-raw" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            println!("{}", serde_json::to_string_pretty(&inspect_raw(&doc))?);
        }
        "ocr" => {
            let lang = args.get(3).map(String::as_str).unwrap_or("eng");
            let pdf_out = ocr_image_to_pdf(&PathBuf::from(arg(&args, 1, "image")?), &PathBuf::from(arg(&args, 2, "out_base")?), lang)?;
            println!("OCR created searchable PDF: {pdf_out}");
        }
        "verify" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let sigs = verify_signatures(&doc);
            if sigs.is_empty() {
                println!("No digital signatures present.");
            } else {
                let mut failed = false;
                for s in sigs {
                    let tag = match s.status {
                        SignatureStatus::Trusted => "VALID/TRUSTED",
                        SignatureStatus::IntegrityOnlyUntrusted => "VALID/UNTRUSTED",
                        SignatureStatus::UnkeyedIntegritySeal => "INTEGRITY-SEAL",
                        SignatureStatus::Unsigned => {
                            failed = true;
                            "UNSIGNED"
                        }
                        SignatureStatus::Invalid => {
                            failed = true;
                            "INVALID"
                        }
                    };
                    let scope = if s.covers_full_file {
                        "full file"
                    } else {
                        "partial ByteRange — modified after signing"
                    };
                    let fp = s
                        .key_fingerprint
                        .as_deref()
                        .map(|f| format!("; sha256={f}"))
                        .unwrap_or_default();
                    println!("[{tag}] {} — {} ({scope}{fp}; {})", s.signer, s.reason, s.message);
                }
                if failed {
                    return Err(anyhow!(
                        "one or more digital signatures are invalid or unsigned"
                    ));
                }
            }
        }
        "a11y" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            if args.get(2).map(String::as_str) == Some("--fix") {
                let out = arg(&args, 3, "out.pdf")?;
                let title = args.get(4).map(String::as_str).unwrap_or("Accessible Document");
                let fixed = auto_tag_document(&doc, "en-US", title)?;
                write_out(out, &fixed)?;
                for f in accessibility_check(&Document::from_bytes(fixed)?) {
                    println!("[{:?}] {}: {} — {}", f.severity, f.category, f.rule, f.detail);
                }
            } else {
                for f in accessibility_check(&doc) {
                    println!("[{:?}] {}: {} — {}", f.severity, f.category, f.rule, f.detail);
                }
            }
        }
        "preflight" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            for f in preflight_check(&doc) {
                println!("[{:?}] {}: {} — {}", f.severity, f.category, f.rule, f.detail);
            }
        }
        "print-marks" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 2, "out.pdf")?, &add_printer_marks(&doc, &PrinterMarksOptions::default())?)?;
        }
        "grayscale" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            write_out(arg(&args, 2, "out.pdf")?, &convert_to_grayscale(&doc)?)?;
        }
        "hairline-fix" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let min_w = arg(&args, 2, "min_pt")?.parse::<f64>()?;
            write_out(arg(&args, 3, "out.pdf")?, &hairline_fix(&doc, min_w)?)?;
        }
        "compare" => {
            let a = Session::open(arg(&args, 1, "a.pdf")?)?;
            let b = Session::open(arg(&args, 2, "b.pdf")?)?;
            let rep = compare_documents(&a, &b, 0)?;
            println!("Pages: A={} vs B={}", rep.pages_a, rep.pages_b);
            for d in &rep.diffs {
                println!(
                    "  Page {}: +{} / -{} lines | pixel diff {:.2}%",
                    d.page + 1,
                    d.added_lines.len(),
                    d.removed_lines.len(),
                    d.pixel_diff_pct
                );
            }
            if let (Some(img_path), Some(diff)) = (args.get(3), rep.diff_image) {
                diff.save_png(img_path).map_err(|e| anyhow!("{e}"))?;
                println!("Saved diff heatmap to {img_path}");
            }
        }
        "optimize" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let rep = optimize_pdf(&doc)?;
            write_out(arg(&args, 2, "out.pdf")?, &rep.bytes)?;
            println!(
                "Optimized: {} -> {} bytes ({} objects kept, {} streams compressed)",
                rep.before_bytes, rep.after_bytes, rep.objects_kept, rep.streams_compressed
            );
        }
        "n-up" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let per_sheet = arg(&args, 2, "2|4|9|16")?.parse::<usize>().context("invalid N-up count")?;
            let out = arg(&args, 3, "out.pdf")?;
            let mut opts = NUpOptions {
                per_sheet,
                ..Default::default()
            };
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--margin" => {
                        i += 1;
                        opts.margin_pts = arg(&args, i, "margin_pt")?.parse::<f64>().context("invalid margin")?;
                    }
                    "--gutter" => {
                        i += 1;
                        opts.gutter_pts = arg(&args, i, "gutter_pt")?.parse::<f64>().context("invalid gutter")?;
                    }
                    "--no-border" => opts.draw_border = false,
                    other => return Err(anyhow!("unknown flag for n-up: {other}")),
                }
                i += 1;
            }
            write_out(out, &n_up_pdf(&doc, &opts)?)?;
        }
        "booklet" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let mut opts = BookletOptions::default();
            for flag in args.iter().skip(3) {
                match flag.as_str() {
                    "--rtl" => opts.right_to_left = true,
                    "--no-fold" => opts.draw_fold_line = false,
                    "--no-border" => opts.draw_border = false,
                    other => return Err(anyhow!("unknown flag for booklet: {other}")),
                }
            }
            write_out(out, &booklet_pdf(&doc, &opts)?)?;
        }
        "poster" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let cols = arg(&args, 2, "cols")?.parse::<usize>().context("invalid cols")?;
            let rows = arg(&args, 3, "rows")?.parse::<usize>().context("invalid rows")?;
            let out = arg(&args, 4, "out.pdf")?;
            let mut opts = PosterOptions {
                cols,
                rows,
                ..Default::default()
            };
            let mut i = 5;
            while i < args.len() {
                match args[i].as_str() {
                    "--overlap" => {
                        i += 1;
                        opts.overlap_pts = arg(&args, i, "overlap_pt")?.parse::<f64>().context("invalid overlap")?;
                    }
                    "--no-marks" => opts.cut_marks = false,
                    "--no-labels" => opts.tile_labels = false,
                    other => return Err(anyhow!("unknown flag for poster: {other}")),
                }
                i += 1;
            }
            write_out(out, &poster_split_pdf(&doc, &opts)?)?;
        }
        "redact-pii" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let preset_arg = arg(&args, 2, "presets|all")?;
            let out = arg(&args, 3, "out.pdf")?;
            let presets: Vec<PiiPreset> = if preset_arg.eq_ignore_ascii_case("all") {
                PiiPreset::all().to_vec()
            } else {
                let mut list = Vec::new();
                for token in preset_arg.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let p = PiiPreset::from_name(token)
                        .ok_or_else(|| anyhow!("unknown PII preset '{token}' (expected credit_card|iban|ssn|email|phone|ipv4|all)"))?;
                    list.push(p);
                }
                list
            };
            let mut custom_pattern: Option<String> = None;
            let mut scrub_meta = true;
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--custom" => {
                        i += 1;
                        custom_pattern = Some(arg(&args, i, "pattern")?.to_string());
                    }
                    "--no-meta" => scrub_meta = false,
                    other => return Err(anyhow!("unknown flag for redact-pii: {other}")),
                }
                i += 1;
            }
            let (bytes, rep) = redact_pii(
                &doc,
                &presets,
                custom_pattern.as_deref(),
                scrub_meta,
                "AcroForge CLI",
            )?;
            write_out(out, &bytes)?;
            println!(
                "Redacted {} PII match(es): {:?}",
                rep.redacted_count, rep.by_preset
            );
        }
        "sanitize" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let mut opts = SanitizeOptions::default();
            for flag in args.iter().skip(3) {
                match flag.as_str() {
                    "--keep-links" => opts.remove_links = false,
                    "--keep-annots" => opts.remove_annotations = false,
                    "--keep-metadata" => opts.remove_metadata = false,
                    "--keep-attachments" => opts.remove_embedded_files = false,
                    other => return Err(anyhow!("unknown flag for sanitize: {other}")),
                }
            }
            let (bytes, rep) = sanitize_pdf(&doc, &opts)?;
            write_out(out, &bytes)?;
            println!(
                "Sanitized ({} -> {} bytes): js={} actions={} links={} attachments={} metadata={} annots={} hidden_layers={} thumbnails={}",
                rep.before_bytes,
                rep.after_bytes,
                rep.js_removed,
                rep.actions_removed,
                rep.links_removed,
                rep.attachments_removed,
                rep.metadata_scrubbed,
                rep.annotations_removed,
                rep.hidden_layers_removed,
                rep.thumbnails_removed
            );
        }
        "repair" => {
            let in_path = arg(&args, 1, "in.pdf")?;
            let out = arg(&args, 2, "out.pdf")?;
            let force = args.iter().skip(3).any(|a| a == "--force");
            let raw = std::fs::read(in_path).with_context(|| format!("failed to read {in_path}"))?;
            let opts = RepairOptions {
                force,
                password: None,
            };
            let (bytes, rep) = repair_pdf_with_options(&raw, &opts)?;
            write_out(out, &bytes)?;
            println!(
                "Repaired: recovered={} gen_fixes={} rebuilt_xref={} had_sigs={} forced={} unreadable={:?}",
                rep.recovered_objects,
                rep.generation_fixes,
                rep.rebuilt_xref,
                rep.had_signatures,
                rep.forced_signed_rewrite,
                rep.unreadable_objects
            );
            for line in &rep.repair_log {
                println!("  - {line}");
            }
        }
        "scan-clean" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let mut opts = ScanCleanOptions::default();
            for flag in args.iter().skip(3) {
                match flag.as_str() {
                    "--no-deskew" => opts.deskew = false,
                    "--no-despeckle" => opts.despeckle = false,
                    "--no-bg" => opts.background_whiten = false,
                    "--no-shadow" => opts.shadow_remove = false,
                    other => return Err(anyhow!("unknown flag for scan-clean: {other}")),
                }
            }
            let (bytes, rep) = clean_scanned_pdf(&doc, &opts)?;
            write_out(out, &bytes)?;
            println!(
                "Scan cleaned: pages={} images={} max_skew={:.2}deg speckles_removed={}",
                rep.pages_processed,
                rep.images_cleaned,
                rep.max_skew_deg_corrected,
                rep.total_speckles_removed
            );
        }
        "detect-forms" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let (bytes, rep) = identify_and_create_forms(&doc, &FormDetectOptions::default())?;
            write_out(out, &bytes)?;
            println!(
                "Detected forms: pages={} text_fields={} checkboxes={} skipped_overlaps={}",
                rep.pages_scanned, rep.text_fields_added, rep.checkboxes_added, rep.skipped_overlaps
            );
        }
        "pipeline" => {
            let recipe_path = arg(&args, 1, "recipe.json")?;
            let input_path = PathBuf::from(arg(&args, 2, "input")?);
            let output_path = PathBuf::from(arg(&args, 3, "output")?);
            let recipe_json = std::fs::read_to_string(recipe_path)
                .with_context(|| format!("failed to read {recipe_path}"))?;
            let mut recipe = PipelineRecipe::from_json(&recipe_json)?;
            if args.iter().skip(4).any(|a| a == "--dry-run") {
                recipe.dry_run = true;
            }
            if input_path.is_dir() {
                let rep = run_pipeline_directory(&input_path, &output_path, &recipe)?;
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                let raw = std::fs::read(&input_path)
                    .with_context(|| format!("failed to read {}", input_path.display()))?;
                let fname = input_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let (out_bytes, rep) = run_pipeline_bytes(&raw, &fname, &recipe)?;
                if !recipe.dry_run {
                    std::fs::write(&output_path, &out_bytes)
                        .with_context(|| format!("failed to write {}", output_path.display()))?;
                    println!(
                        "Wrote {} ({} bytes)",
                        output_path.display(),
                        out_bytes.len()
                    );
                }
                println!("{}", serde_json::to_string_pretty(&rep)?);
            }
        }
        "pdfa-check" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let std_kind = match args.get(2).map(|s| s.to_ascii_lowercase()).as_deref() {
                None | Some("a2b") | Some("pdfa") | Some("pdfa-2b") => PdfStandard::PdfA2b,
                Some("x1a") | Some("pdfx-1a") => PdfStandard::PdfX1a,
                Some("x4") | Some("pdfx-4") => PdfStandard::PdfX4,
                Some(other) => return Err(anyhow!("unknown standard '{other}' (expected a2b|x1a|x4)")),
            };
            let rep = validate_standard(&doc, std_kind);
            println!(
                "[{}] {} | XMP={} (part={:?} conf={:?}) | OutputIntent={} ICC={} | Fonts={}/{} embedded",
                if rep.compliant { "COMPLIANT" } else { "NON-COMPLIANT" },
                rep.standard,
                rep.xmp_present,
                rep.pdfaid_part,
                rep.pdfaid_conformance,
                rep.output_intent_present,
                rep.icc_profile_present,
                rep.fonts_total.saturating_sub(rep.fonts_non_embedded),
                rep.fonts_total
            );
            for c in &rep.checks {
                println!("  [{:?}] {} — {}", c.severity, c.rule, c.detail);
            }
        }
        "pdfa-convert" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let out = arg(&args, 2, "out.pdf")?;
            let title = args.get(3).map(String::as_str).unwrap_or("PDF/A-2b Document");
            let (bytes, rep) = convert_to_pdfa2b(&doc, title)?;
            write_out(out, &bytes)?;
            println!(
                "PDF/A-2b: compliant={} xmp={} output_intent={} icc={}",
                rep.compliant, rep.xmp_present, rep.output_intent_present, rep.icc_profile_present
            );
        }
        "comments-fdf" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let fdf = export_comments_fdf(&doc)?;
            write_out(arg(&args, 2, "out.fdf")?, &fdf)?;
        }
        "comments-fdf-import" => {
            let doc = read_doc(arg(&args, 1, "in.pdf")?)?;
            let fdf_path = arg(&args, 2, "in.fdf")?;
            let fdf_bytes = std::fs::read(fdf_path).with_context(|| format!("failed to read {fdf_path}"))?;
            let (bytes, n) = import_comments_fdf(&doc, &fdf_bytes)?;
            write_out(arg(&args, 3, "out.pdf")?, &bytes)?;
            println!("Imported {n} FDF comment(s).");
        }
        other => {
            eprintln!("Unknown command: {other}");
            print_help();
            std::process::exit(1);
        }
    }

    Ok(())
}
