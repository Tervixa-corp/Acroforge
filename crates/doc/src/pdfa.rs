//! PDF/A-2b and PDF/X-1a/4 validation plus PDF/A-2b remediation.
//!
//! [`convert_to_pdfa2b`] embeds an uncompressed ISO 19005-2 XMP packet declaring
//! `pdfaid:part=2` / `pdfaid:conformance=B` alongside a minimal spec-valid sRGB
//! ICC v2.1 `/OutputIntents` profile constructed purely in Rust (no external
//! `.icc` assets required).

use std::io::Write;

use acroforge_cos::{decode_stream, Dict, Document, Error, Object, Result, Stream};
use acroforge_ops::collect_pages;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::advanced::{list_fonts, list_images, Severity};
use crate::export_extra::xml_escape;
use crate::metadata::{self, incremental_writer, now_pdf_date};

/// Supported archival and print-exchange PDF standards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfStandard {
    PdfA2b,
    PdfX1a,
    PdfX4,
}

impl PdfStandard {
    pub fn label(self) -> &'static str {
        match self {
            PdfStandard::PdfA2b => "PDF/A-2b",
            PdfStandard::PdfX1a => "PDF/X-1a:2003",
            PdfStandard::PdfX4 => "PDF/X-4",
        }
    }
}

/// One compliance check entry inside [`PdfAReport`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdfACheckItem {
    pub rule: String,
    pub severity: Severity,
    pub detail: String,
}

/// Structured result from PDF/A-2b, PDF/X-1a, or PDF/X-4 validation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdfAReport {
    pub standard: String,
    pub compliant: bool,
    pub xmp_present: bool,
    pub pdfaid_part: Option<i32>,
    pub pdfaid_conformance: Option<String>,
    pub output_intent_present: bool,
    pub icc_profile_present: bool,
    pub fonts_total: usize,
    pub fonts_non_embedded: usize,
    pub checks: Vec<PdfACheckItem>,
}

/// Validate a document against PDF/A-2b (ISO 19005-2).
pub fn validate_pdfa2b(doc: &Document) -> PdfAReport {
    validate_standard(doc, PdfStandard::PdfA2b)
}

/// Validate a document against PDF/X-1a (ISO 15930-4).
pub fn validate_pdfx1a(doc: &Document) -> PdfAReport {
    validate_standard(doc, PdfStandard::PdfX1a)
}

/// Validate a document against PDF/X-4 (ISO 15930-7).
pub fn validate_pdfx4(doc: &Document) -> PdfAReport {
    validate_standard(doc, PdfStandard::PdfX4)
}

/// Validate a document against the selected PDF/A or PDF/X standard.
pub fn validate_standard(doc: &Document, standard: PdfStandard) -> PdfAReport {
    let mut checks = Vec::new();
    let info = metadata::info(doc);
    let pages = collect_pages(doc).unwrap_or_default();
    let cat = doc
        .catalog_ref()
        .and_then(|r| doc.get_ref(r).ok())
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();

    // 1. Encryption forbidden across PDF/A and PDF/X.
    let encrypted = doc.security().is_some();
    checks.push(PdfACheckItem {
        rule: "No Encryption".into(),
        severity: if encrypted { Severity::Error } else { Severity::Pass },
        detail: if encrypted {
            format!("{} forbids encrypted PDFs.", standard.label())
        } else {
            "Document is unencrypted.".into()
        },
    });

    // 2. Trailer /ID present.
    let has_id = doc.trailer().contains_key("ID");
    checks.push(PdfACheckItem {
        rule: "File Identifier (/ID)".into(),
        severity: if has_id { Severity::Pass } else { Severity::Warning },
        detail: if has_id {
            "Trailer /ID array present.".into()
        } else {
            "Trailer /ID array is missing.".into()
        },
    });

    // 3. XMP Metadata stream inspection.
    let mut xmp_present = false;
    let mut xmp_uncompressed = true;
    let mut pdfaid_part: Option<i32> = None;
    let mut pdfaid_conformance: Option<String> = None;
    if let Some(meta_obj) = cat.get("Metadata").map(|o| doc.resolve(o)) {
        if let Object::Stream(s) = meta_obj {
            xmp_present = true;
            xmp_uncompressed = !s.dict.contains_key("Filter");
            let raw_bytes = decode_stream(&s).unwrap_or_else(|_| s.raw.clone());
            let xml = String::from_utf8_lossy(&raw_bytes);
            pdfaid_part = extract_xml_tag_or_attr(&xml, "pdfaid:part")
                .and_then(|v| v.trim().parse::<i32>().ok());
            pdfaid_conformance =
                extract_xml_tag_or_attr(&xml, "pdfaid:conformance").map(|v| v.trim().to_string());
        }
    }

    if standard == PdfStandard::PdfA2b {
        let part_ok = pdfaid_part == Some(2);
        let conf_ok = matches!(pdfaid_conformance.as_deref(), Some("B" | "U" | "A"));
        checks.push(PdfACheckItem {
            rule: "XMP Metadata Stream".into(),
            severity: if xmp_present && xmp_uncompressed {
                Severity::Pass
            } else {
                Severity::Error
            },
            detail: if !xmp_present {
                "Catalog /Metadata XMP stream is missing.".into()
            } else if !xmp_uncompressed {
                "Catalog /Metadata XMP stream must be uncompressed for PDF/A-2b.".into()
            } else {
                "Uncompressed Catalog /Metadata XMP stream present.".into()
            },
        });
        checks.push(PdfACheckItem {
            rule: "PDF/A-2b Identification (pdfaid)".into(),
            severity: if part_ok && conf_ok {
                Severity::Pass
            } else {
                Severity::Error
            },
            detail: match (pdfaid_part, pdfaid_conformance.as_deref()) {
                (Some(p), Some(c)) => format!("Declared pdfaid:part={p}, conformance={c}."),
                _ => "Missing pdfaid:part=2 and pdfaid:conformance=B in XMP.".into(),
            },
        });
    } else {
        checks.push(PdfACheckItem {
            rule: "XMP Metadata Stream".into(),
            severity: if xmp_present {
                Severity::Pass
            } else {
                Severity::Warning
            },
            detail: if xmp_present {
                "Catalog /Metadata XMP stream present.".into()
            } else {
                "XMP /Metadata stream recommended for PDF/X workflows.".into()
            },
        });
    }

    // 4. OutputIntents & ICC profile validation.
    let expected_intent = if standard == PdfStandard::PdfA2b {
        "GTS_PDFA1"
    } else {
        "GTS_PDFX"
    };
    let mut output_intent_present = false;
    let mut icc_profile_present = false;
    if let Some(oi_arr) = cat
        .get("OutputIntents")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_array().map(|a| a.to_vec()))
    {
        for entry in oi_arr {
            let resolved = doc.resolve(&entry);
            let Some(dict) = resolved.as_dict() else { continue };
            let subtype = dict.get("S").and_then(|o| o.as_name()).unwrap_or("");
            if subtype == expected_intent || !subtype.is_empty() {
                if subtype == expected_intent {
                    output_intent_present = true;
                }
                if let Some(Object::Stream(prof)) = dict.get("DestOutputProfile").map(|o| doc.resolve(o)) {
                    let bytes = decode_stream(&prof).unwrap_or_else(|_| prof.raw.clone());
                    if bytes.len() >= 128 && &bytes[36..40] == b"acsp" {
                        icc_profile_present = true;
                    }
                }
            }
        }
    }
    checks.push(PdfACheckItem {
        rule: format!("OutputIntent (/S /{expected_intent})"),
        severity: if output_intent_present && icc_profile_present {
            Severity::Pass
        } else {
            Severity::Error
        },
        detail: match (output_intent_present, icc_profile_present) {
            (true, true) => format!("Valid /{expected_intent} OutputIntent with ICC profile ('acsp')."),
            (true, false) => "OutputIntent present, but /DestOutputProfile ICC stream is missing or invalid.".into(),
            _ => format!("Missing /OutputIntents entry with /S /{expected_intent}."),
        },
    });

    // 5. Font embedding check.
    let fonts = list_fonts(doc);
    let fonts_non_embedded = fonts.iter().filter(|f| !f.embedded).count();
    checks.push(PdfACheckItem {
        rule: "All Fonts Embedded".into(),
        severity: if fonts_non_embedded > 0 {
            Severity::Error
        } else {
            Severity::Pass
        },
        detail: format!("{} font(s) total, {} not embedded.", fonts.len(), fonts_non_embedded),
    });

    // 6. Standard-specific rules.
    let has_js = has_javascript(doc, &cat);
    if standard == PdfStandard::PdfA2b {
        checks.push(PdfACheckItem {
            rule: "No JavaScript Actions".into(),
            severity: if has_js { Severity::Error } else { Severity::Pass },
            detail: if has_js {
                "PDF/A-2b forbids JavaScript actions.".into()
            } else {
                "No JavaScript actions found.".into()
            },
        });
    } else {
        // PDF/X requires TrimBox or ArtBox on every page.
        let missing_trim = pages
            .iter()
            .filter(|p| !p.dict.contains_key("TrimBox") && !p.dict.contains_key("ArtBox"))
            .count();
        checks.push(PdfACheckItem {
            rule: "TrimBox / ArtBox Present".into(),
            severity: if missing_trim > 0 {
                Severity::Error
            } else {
                Severity::Pass
            },
            detail: format!("{} of {} page(s) missing TrimBox/ArtBox.", missing_trim, pages.len()),
        });

        let has_pdfx_ver = doc
            .trailer()
            .get("Info")
            .map(|o| doc.resolve(o))
            .and_then(|o| o.as_dict().and_then(|d| d.get("GTS_PDFXVersion")).cloned())
            .is_some();
        checks.push(PdfACheckItem {
            rule: "GTS_PDFXVersion in /Info".into(),
            severity: if has_pdfx_ver {
                Severity::Pass
            } else {
                Severity::Error
            },
            detail: if has_pdfx_ver {
                "GTS_PDFXVersion identifier is present in /Info.".into()
            } else {
                "Missing /GTS_PDFXVersion key in /Info dictionary.".into()
            },
        });

        if standard == PdfStandard::PdfX1a {
            let rgb_images = list_images(doc)
                .iter()
                .filter(|im| im.color_space.contains("RGB"))
                .count();
            checks.push(PdfACheckItem {
                rule: "CMYK / Gray Color Only (PDF/X-1a)".into(),
                severity: if rgb_images > 0 {
                    Severity::Error
                } else {
                    Severity::Pass
                },
                detail: if rgb_images > 0 {
                    format!("{rgb_images} RGB image(s) detected; PDF/X-1a requires CMYK or DeviceGray.")
                } else {
                    "No RGB images detected.".into()
                },
            });

            let has_transp = has_transparency(doc, &pages);
            checks.push(PdfACheckItem {
                rule: "No Live Transparency (PDF/X-1a)".into(),
                severity: if has_transp {
                    Severity::Error
                } else {
                    Severity::Pass
                },
                detail: if has_transp {
                    "Page uses ExtGState transparency (ca/CA < 1.0) or /Group /Transparency.".into()
                } else {
                    "No live transparency detected.".into()
                },
            });

            let has_ef = cat
                .get("Names")
                .map(|o| doc.resolve(o))
                .and_then(|o| o.as_dict().and_then(|d| d.get("EmbeddedFiles")).cloned())
                .is_some();
            checks.push(PdfACheckItem {
                rule: "No Embedded Files (PDF/X-1a)".into(),
                severity: if has_ef { Severity::Error } else { Severity::Pass },
                detail: if has_ef {
                    "PDF/X-1a forbids /EmbeddedFiles.".into()
                } else {
                    "No embedded files found.".into()
                },
            });
        }
        if has_js {
            checks.push(PdfACheckItem {
                rule: "No JavaScript Actions".into(),
                severity: Severity::Error,
                detail: "PDF/X forbids executable JavaScript actions.".into(),
            });
        }
    }

    // Check PDF version header note.
    let ver_ok = match standard {
        PdfStandard::PdfA2b => info.version.starts_with("1.") || info.version.starts_with("2."),
        PdfStandard::PdfX1a => matches!(info.version.as_str(), "1.3" | "1.4" | "1.5" | "1.6"),
        PdfStandard::PdfX4 => matches!(info.version.as_str(), "1.6" | "1.7" | "2.0"),
    };
    checks.push(PdfACheckItem {
        rule: "PDF Header Version".into(),
        severity: if ver_ok {
            Severity::Pass
        } else {
            Severity::Warning
        },
        detail: format!("File header reports PDF {}.", info.version),
    });

    let compliant = !checks.iter().any(|c| c.severity == Severity::Error);
    PdfAReport {
        standard: standard.label().to_string(),
        compliant,
        xmp_present,
        pdfaid_part,
        pdfaid_conformance,
        output_intent_present,
        icc_profile_present,
        fonts_total: fonts.len(),
        fonts_non_embedded,
        checks,
    }
}

/// Convert `doc` toward PDF/A-2b compliance by embedding:
/// 1. Uncompressed XMP metadata declaring `pdfaid:part=2`, `pdfaid:conformance=B`,
/// 2. A minimal spec-valid sRGB ICC v2.1 `/DestOutputProfile` stream inside `/OutputIntents`,
/// 3. Synchronized `/Info` title/producer/mod-date metadata.
///
/// Returns `(pdf_bytes, post_conversion_report)`. Remaining issues (such as
/// unembedded base-14 fonts already referenced by the source content stream) are
/// reported honestly in `PdfAReport.checks`.
pub fn convert_to_pdfa2b(doc: &Document, title: &str) -> Result<(Vec<u8>, PdfAReport)> {
    if doc.security().is_some() {
        return Err(Error::Unsupported(
            "cannot convert encrypted PDF to PDF/A-2b; remove protection first".into(),
        ));
    }
    let cat_ref = doc
        .catalog_ref()
        .ok_or_else(|| Error::Unsupported("document has no catalog".into()))?;
    let mut cat = doc
        .get_ref(cat_ref)?
        .as_dict()
        .cloned()
        .unwrap_or_default();

    let mut meta = metadata::read(doc);
    let now_pdf = now_pdf_date();
    let now_iso = acroforge_cos::PdfDate::parse(&now_pdf)
        .map(|d| d.to_iso())
        .unwrap_or_else(|| "2026-01-01T00:00:00Z".into());
    if !title.trim().is_empty() {
        meta.title = title.trim().to_string();
    }
    if meta.producer.trim().is_empty() {
        meta.producer = format!("AcroForge {}", env!("CARGO_PKG_VERSION"));
    }
    if meta.creator.trim().is_empty() {
        meta.creator = "AcroForge".into();
    }
    if meta.creation_date.trim().is_empty() {
        meta.creation_date = now_pdf.clone();
    }
    meta.mod_date = now_pdf;

    // Build uncompressed XMP packet (ISO 19005-2 §6.6.2.1 requires no Filter).
    let xmp_bytes = build_pdfa2b_xmp(&meta, &now_iso);
    let icc_raw = build_minimal_srgb_icc();
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&icc_raw)
        .map_err(|e| Error::Filter(format!("ICC Flate encode failed: {e}")))?;
    let icc_comp = enc
        .finish()
        .map_err(|e| Error::Filter(format!("ICC Flate finish failed: {e}")))?;

    let mut writer = incremental_writer(doc);

    let mut xmp_dict = Dict::new();
    xmp_dict.insert("Type".into(), Object::name("Metadata"));
    xmp_dict.insert("Subtype".into(), Object::name("XML"));
    let xmp_ref = writer.allocate(Object::Stream(Stream::new(xmp_dict, xmp_bytes)));

    let mut icc_dict = Dict::new();
    icc_dict.insert("N".into(), Object::Int(3));
    icc_dict.insert("Alternate".into(), Object::name("DeviceRGB"));
    icc_dict.insert("Filter".into(), Object::name("FlateDecode"));
    let icc_ref = writer.allocate(Object::Stream(Stream::new(icc_dict, icc_comp)));

    let mut oi = Dict::new();
    oi.insert("Type".into(), Object::name("OutputIntent"));
    oi.insert("S".into(), Object::name("GTS_PDFA1"));
    oi.insert(
        "OutputConditionIdentifier".into(),
        Object::Str(b"sRGB IEC61966-2.1".to_vec()),
    );
    oi.insert("OutputCondition".into(), Object::Str(b"sRGB IEC61966-2.1".to_vec()));
    oi.insert("Info".into(), Object::Str(b"sRGB IEC61966-2.1".to_vec()));
    oi.insert("RegistryName".into(), Object::Str(b"http://www.color.org".to_vec()));
    oi.insert("DestOutputProfile".into(), Object::Ref(icc_ref));
    let oi_ref = writer.allocate(Object::Dict(oi));

    cat.insert("Metadata".into(), Object::Ref(xmp_ref));
    cat.insert("OutputIntents".into(), Object::Array(vec![Object::Ref(oi_ref)]));
    writer.put_ref(cat_ref, Object::Dict(cat));

    let staged = writer.finish()?;
    let d2 = Document::from_bytes(staged)?;
    let final_bytes = metadata::write(&d2, &meta)?;
    let final_doc = Document::from_bytes(final_bytes.clone())?;
    let report = validate_pdfa2b(&final_doc);
    Ok((final_bytes, report))
}

fn build_pdfa2b_xmp(meta: &metadata::Metadata, fallback_iso: &str) -> Vec<u8> {
    let create_iso = meta.creation_iso().unwrap_or_else(|| fallback_iso.to_string());
    let mod_iso = meta.mod_iso().unwrap_or_else(|| fallback_iso.to_string());
    let xml = format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
      xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
      xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
      xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
      xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n\
      <pdfaid:part>2</pdfaid:part>\n\
      <pdfaid:conformance>B</pdfaid:conformance>\n\
      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title>\n\
      <dc:creator><rdf:Seq><rdf:li>{author}</rdf:li></rdf:Seq></dc:creator>\n\
      <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{subject}</rdf:li></rdf:Alt></dc:description>\n\
      <pdf:Keywords>{keywords}</pdf:Keywords>\n\
      <pdf:Producer>{producer}</pdf:Producer>\n\
      <xmp:CreatorTool>{creator}</xmp:CreatorTool>\n\
      <xmp:CreateDate>{create_iso}</xmp:CreateDate>\n\
      <xmp:ModifyDate>{mod_iso}</xmp:ModifyDate>\n\
    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n",
        title = xml_escape(&meta.title),
        author = xml_escape(&meta.author),
        subject = xml_escape(&meta.subject),
        keywords = xml_escape(&meta.keywords),
        producer = xml_escape(&meta.producer),
        creator = xml_escape(&meta.creator),
    );
    xml.into_bytes()
}

/// Build a minimal, spec-valid sRGB ICC v2.1 display profile purely in Rust
/// (ICC.1:2001-04 header + 10 required tags: `desc`, `cprt`, `wtpt`, `bkpt`,
/// `rXYZ`, `gXYZ`, `bXYZ`, `rTRC`, `gTRC`, `bTRC`).
pub fn build_minimal_srgb_icc() -> Vec<u8> {
    let s15_16 = |v: f64| -> [u8; 4] { ((v * 65536.0).round() as i32).to_be_bytes() };

    let mk_xyz = |x: f64, y: f64, z: f64| -> Vec<u8> {
        let mut b = Vec::with_capacity(20);
        b.extend_from_slice(b"XYZ ");
        b.extend_from_slice(&[0u8; 4]);
        b.extend_from_slice(&s15_16(x));
        b.extend_from_slice(&s15_16(y));
        b.extend_from_slice(&s15_16(z));
        b
    };

    let mk_desc = |label: &str| -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"desc");
        b.extend_from_slice(&[0u8; 4]);
        let ascii_len = (label.len() + 1) as u32;
        b.extend_from_slice(&ascii_len.to_be_bytes());
        b.extend_from_slice(label.as_bytes());
        b.push(0);
        // Unicode language code (4) + count (4) + ScriptCode code (2) + count (1) + 67-byte buffer.
        b.extend_from_slice(&[0u8; 78]);
        b
    };

    let mk_text = |text: &str| -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"text");
        b.extend_from_slice(&[0u8; 4]);
        b.extend_from_slice(text.as_bytes());
        b.push(0);
        b
    };

    // Single-entry gamma curve (2.2 encoded as ICC u8Fixed8Number = round(2.2 * 256) = 0x0233).
    let mut trc = Vec::with_capacity(14);
    trc.extend_from_slice(b"curv");
    trc.extend_from_slice(&[0u8; 4]);
    trc.extend_from_slice(&1u32.to_be_bytes());
    trc.extend_from_slice(&((2.2f64 * 256.0).round() as u16).to_be_bytes());

    let unique_tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"desc", mk_desc("sRGB IEC61966-2.1")),
        (b"cprt", mk_text("Public Domain / AcroForge")),
        (b"wtpt", mk_xyz(0.9642, 1.0000, 0.8249)),
        (b"bkpt", mk_xyz(0.0, 0.0, 0.0)),
        // D50-adapted sRGB primary columns (standard ICC v2 matrix).
        (b"rXYZ", mk_xyz(0.43607, 0.22250, 0.01393)),
        (b"gXYZ", mk_xyz(0.38506, 0.71687, 0.09710)),
        (b"bXYZ", mk_xyz(0.14307, 0.06062, 0.71417)),
        (b"rTRC", trc),
    ];

    // Tag directory contains 10 entries (`gTRC` and `bTRC` share `rTRC`).
    let tag_count = 10u32;
    let header_and_table = 128usize + 4 + (tag_count as usize * 12);
    let mut data = Vec::with_capacity(header_and_table + 512);
    data.resize(header_and_table, 0);

    let mut directory: Vec<(&[u8; 4], u32, u32)> = Vec::with_capacity(10);
    let mut trc_loc = (0u32, 0u32);
    for (sig, payload) in unique_tags {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let off = data.len() as u32;
        let len = payload.len() as u32;
        data.extend_from_slice(&payload);
        if sig == b"rTRC" {
            trc_loc = (off, len);
        }
        directory.push((sig, off, len));
    }
    directory.push((b"gTRC", trc_loc.0, trc_loc.1));
    directory.push((b"bTRC", trc_loc.0, trc_loc.1));

    while data.len() % 4 != 0 {
        data.push(0);
    }

    let total_size = data.len() as u32;
    // ICC v2.1 header (128 bytes, big-endian).
    data[0..4].copy_from_slice(&total_size.to_be_bytes());
    data[8..12].copy_from_slice(&0x0210_0000u32.to_be_bytes()); // v2.1.0
    data[12..16].copy_from_slice(b"mntr"); // display class
    data[16..20].copy_from_slice(b"RGB "); // color space
    data[20..24].copy_from_slice(b"XYZ "); // PCS
    data[24..26].copy_from_slice(&2026u16.to_be_bytes());
    data[26..28].copy_from_slice(&1u16.to_be_bytes());
    data[28..30].copy_from_slice(&1u16.to_be_bytes());
    data[36..40].copy_from_slice(b"acsp"); // required ICC signature
    data[40..44].copy_from_slice(b"MSFT");
    // PCS illuminant D50 (0.9642, 1.0, 0.8249)
    data[68..72].copy_from_slice(&0x0000_F6D6u32.to_be_bytes());
    data[72..76].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    data[76..80].copy_from_slice(&0x0000_D32Du32.to_be_bytes());
    data[80..84].copy_from_slice(b"TRVX");

    // Tag table
    data[128..132].copy_from_slice(&tag_count.to_be_bytes());
    for (i, (sig, off, len)) in directory.iter().enumerate() {
        let p = 132 + i * 12;
        data[p..p + 4].copy_from_slice(*sig);
        data[p + 4..p + 8].copy_from_slice(&off.to_be_bytes());
        data[p + 8..p + 12].copy_from_slice(&len.to_be_bytes());
    }
    data
}

fn has_javascript(doc: &Document, cat: &Dict) -> bool {
    if cat
        .get("Names")
        .map(|o| doc.resolve(o))
        .and_then(|o| o.as_dict().and_then(|d| d.get("JavaScript")).cloned())
        .is_some()
    {
        return true;
    }
    if let Some(oa) = cat.get("OpenAction").map(|o| doc.resolve(o)) {
        if let Some(d) = oa.as_dict() {
            if d.get("S").and_then(|o| o.as_name()) == Some("JavaScript") {
                return true;
            }
        }
    }
    false
}

fn has_transparency(doc: &Document, pages: &[acroforge_ops::PageNode]) -> bool {
    for p in pages {
        if let Some(grp) = p.dict.get("Group").map(|o| doc.resolve(o)) {
            if grp.as_dict().and_then(|d| d.get("S")).and_then(|o| o.as_name()) == Some("Transparency") {
                return true;
            }
        }
        if let Some(res) = p.effective("Resources").map(|o| doc.resolve(o)) {
            if let Some(gs) = res.as_dict().and_then(|d| d.get("ExtGState")).map(|o| doc.resolve(o)) {
                if let Some(gs_dict) = gs.as_dict() {
                    for val in gs_dict.values() {
                        let d = doc.resolve(val);
                        if let Some(dict) = d.as_dict() {
                            let ca = dict.get("ca").and_then(|o| o.as_f64()).unwrap_or(1.0);
                            let big_ca = dict.get("CA").and_then(|o| o.as_f64()).unwrap_or(1.0);
                            if ca < 0.999 || big_ca < 0.999 {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

fn extract_xml_tag_or_attr(xml: &str, key: &str) -> Option<String> {
    let open = format!("<{key}>");
    let close = format!("</{key}>");
    if let Some(s) = xml.find(&open) {
        let rest = &xml[s + open.len()..];
        if let Some(e) = rest.find(&close) {
            return Some(rest[..e].to_string());
        }
    }
    let attr = format!("{key}=\"");
    if let Some(s) = xml.find(&attr) {
        let rest = &xml[s + attr.len()..];
        if let Some(e) = rest.find('"') {
            return Some(rest[..e].to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_srgb_icc_profile_has_valid_header_and_tags() {
        let icc = build_minimal_srgb_icc();
        assert!(icc.len() >= 132 + 10 * 12);
        let declared = u32::from_be_bytes([icc[0], icc[1], icc[2], icc[3]]) as usize;
        assert_eq!(declared, icc.len());
        assert_eq!(&icc[12..16], b"mntr");
        assert_eq!(&icc[16..20], b"RGB ");
        assert_eq!(&icc[20..24], b"XYZ ");
        assert_eq!(&icc[36..40], b"acsp");
        assert_eq!(u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]), 10);
    }

    #[test]
    fn convert_to_pdfa2b_embeds_xmp_and_icc_output_intent() {
        let base = Document::from_bytes(crate::blank_document()).unwrap();
        let before = validate_pdfa2b(&base);
        assert!(!before.xmp_present);
        assert!(!before.output_intent_present);
        assert!(!before.compliant);

        let (pdfa_bytes, after) = convert_to_pdfa2b(&base, "Archival Report").unwrap();
        assert!(after.xmp_present, "XMP missing after convert");
        assert_eq!(after.pdfaid_part, Some(2));
        assert_eq!(after.pdfaid_conformance.as_deref(), Some("B"));
        assert!(after.output_intent_present, "OutputIntent missing after convert");
        assert!(after.icc_profile_present, "ICC profile invalid after convert");
        assert!(
            after.checks.iter().any(|c| c.rule == "XMP Metadata Stream" && c.severity == Severity::Pass),
            "XMP check should pass: {:?}",
            after.checks
        );
        // Blank doc uses unembedded base-14 Helvetica, so font check must honestly flag it.
        assert_eq!(after.fonts_non_embedded, 1);
        assert!(!after.compliant);

        let reopened = Document::from_bytes(pdfa_bytes).unwrap();
        let pdfx1a = validate_pdfx1a(&reopened);
        assert!(!pdfx1a.compliant);
        let pdfx4 = validate_pdfx4(&reopened);
        assert!(!pdfx4.compliant);
    }

    #[test]
    fn pdfa_flags_encrypted_documents() {
        let base = Document::from_bytes(crate::blank_document()).unwrap();
        let enc = crate::protect::protect(
            &base,
            "pw",
            "owner",
            crate::protect::Permissions::read_only(),
            crate::protect::Strength::Aes128,
        )
        .unwrap();
        let enc_doc = Document::from_bytes_with_password(enc, b"pw").unwrap();
        assert!(convert_to_pdfa2b(&enc_doc, "Test").is_err());
        let rep = validate_pdfa2b(&enc_doc);
        assert!(!rep.compliant);
        assert!(rep.checks.iter().any(|c| c.rule == "No Encryption" && c.severity == Severity::Error));
    }
}
