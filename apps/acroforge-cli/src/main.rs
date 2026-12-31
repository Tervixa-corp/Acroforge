//! AcroForge Headless CLI — Complete PDF Workbench & Automation Tool
//! Tervixa Forge (Tervixa.corp) · https://forge.tervixa.in

use std::path::PathBuf;

use acroforge_cos::Document;
use acroforge_doc::{
    accessibility_check, add_attachment, add_stamp, auto_tag_document, blank_pdf, bookmarks,
    compare_documents, compare_report_html, convert_to_grayscale, create_combo_box,
    create_from_images, create_from_text, create_signature_field, delete_attachment, document_csv,
    document_docx, document_markdown, document_rtf, document_xml, export, export_comments_xfdf,
    export_form_csv, export_form_xfdf, export_page_svg, export_tiff, forms, hairline_fix,
    import_comments_xfdf, inspect_raw, list_attachments, list_fonts, list_images, list_layers,
    metadata, ocr_image_to_pdf, optimize_pdf, preflight_check, prepare_print_pdf, protect,
    remove_protection, replace_text_in_pdf, search, search_and_redact, set_page_labels,
    sign_document_ed25519, verify_signatures, AnnotStyle, ExportFormat, LabelStyle, Mark, PageSize,
    Session, SignatureStatus,
};
use acroforge_ops::{
    add_bates_numbering, add_header_footer, add_printer_marks, add_watermark, crop_page,
    delete_pages, duplicate_page, extract_pages, merge, reorder_pages, reverse_pages, rotate_pages,
    split_every, BatesOptions, HeaderFooterOptions, PrinterMarksOptions, WatermarkOptions,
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
         \x20 export <in.pdf> <fmt> <out>               Export png|jpg|tiff|svg|txt|html|md|rtf|docx|xml|csv\n\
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
         \x20 optimize <in.pdf> <out.pdf>               GC unused objects & Flate-compress streams",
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
        other => {
            eprintln!("Unknown command: {other}");
            print_help();
            std::process::exit(1);
        }
    }

    Ok(())
}
