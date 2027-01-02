//! Batch Action Pipelines / JSON Macro Runner.
//!
//! Chains AcroForge document operations (`repair`, `scan_clean`, `watermark`,
//! `header_footer`, `bates`, `redact_pii`, `sanitize`, `detect_forms`, `n_up`,
//! `booklet`, `optimize`, `pdfa_convert`, `protect`) declared via a JSON
//! [`PipelineRecipe`] over either in-memory PDF bytes or an entire directory of
//! PDFs, with full `dry_run` preview and structured per-file reports.

use std::path::Path;

use acroforge_cos::{repair_pdf_with_options, Document, Error, RepairOptions, Result};
use acroforge_ops::{
    add_bates_numbering, add_header_footer, add_watermark, booklet_pdf, n_up_pdf, BatesOptions,
    BookletOptions, HeaderFooterOptions, NUpOptions, WatermarkOptions,
};
use serde::{Deserialize, Serialize};

use crate::advanced::optimize_pdf;
use crate::form_detect::{detect_form_fields, identify_and_create_forms, FormDetectOptions};
use crate::pdfa::{convert_to_pdfa2b, validate_pdfa2b};
use crate::pii_redact::{redact_pii, scan_pii, PiiPreset};
use crate::protect::{protect, Permissions, Strength};
use crate::sanitize::{sanitize_pdf, SanitizeOptions};
use crate::scan_clean::{clean_scanned_pdf, ScanCleanOptions};

fn default_true() -> bool {
    true
}
fn default_max_skew() -> f64 {
    12.0
}
fn default_speckle() -> usize {
    3
}
fn default_watermark() -> String {
    "CONFIDENTIAL".into()
}
fn default_wm_size() -> f64 {
    48.0
}
fn default_wm_opacity() -> f32 {
    0.25
}
fn default_wm_angle() -> f64 {
    45.0
}
fn default_footer_center() -> String {
    "Page {page} of {total}".into()
}
fn default_hf_size() -> f64 {
    9.0
}
fn default_bates_prefix() -> String {
    "TF-".into()
}
fn default_bates_start() -> u64 {
    1
}
fn default_bates_digits() -> usize {
    6
}
fn default_author() -> String {
    "AcroForge Pipeline".into()
}
fn default_pii_presets() -> Vec<String> {
    vec![
        "credit_card".into(),
        "iban".into(),
        "ssn".into(),
        "email".into(),
        "phone".into(),
    ]
}
fn default_nup() -> usize {
    4
}
fn default_margin() -> f64 {
    18.0
}
fn default_gutter() -> f64 {
    12.0
}
fn default_strength() -> String {
    "aes256".into()
}

/// One action step inside a [`PipelineRecipe`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PipelineStep {
    Repair {
        #[serde(default)]
        force: bool,
    },
    ScanClean {
        #[serde(default = "default_true")]
        deskew: bool,
        #[serde(default = "default_true")]
        despeckle: bool,
        #[serde(default = "default_true")]
        background_whiten: bool,
        #[serde(default = "default_true")]
        shadow_remove: bool,
        #[serde(default = "default_max_skew")]
        max_skew_deg: f64,
        #[serde(default = "default_speckle")]
        speckle_size: usize,
    },
    Watermark {
        #[serde(default = "default_watermark")]
        text: String,
        #[serde(default = "default_wm_size")]
        font_size: f64,
        #[serde(default = "default_wm_opacity")]
        opacity: f32,
        #[serde(default = "default_wm_angle")]
        angle_deg: f64,
        #[serde(default)]
        behind: bool,
    },
    HeaderFooter {
        #[serde(default)]
        header_left: String,
        #[serde(default)]
        header_center: String,
        #[serde(default)]
        header_right: String,
        #[serde(default)]
        footer_left: String,
        #[serde(default = "default_footer_center")]
        footer_center: String,
        #[serde(default)]
        footer_right: String,
        #[serde(default = "default_hf_size")]
        font_size: f64,
    },
    Bates {
        #[serde(default = "default_bates_prefix")]
        prefix: String,
        #[serde(default)]
        suffix: String,
        #[serde(default = "default_bates_start")]
        start_number: u64,
        #[serde(default = "default_bates_digits")]
        digits: usize,
        #[serde(default)]
        position: u8,
    },
    RedactPii {
        #[serde(default = "default_pii_presets")]
        presets: Vec<String>,
        #[serde(default)]
        custom_pattern: Option<String>,
        #[serde(default = "default_true")]
        scrub_metadata: bool,
        #[serde(default = "default_author")]
        author: String,
    },
    Sanitize {
        #[serde(default = "default_true")]
        remove_javascript: bool,
        #[serde(default = "default_true")]
        remove_actions: bool,
        #[serde(default)]
        remove_links: bool,
        #[serde(default = "default_true")]
        remove_embedded_files: bool,
        #[serde(default = "default_true")]
        remove_metadata: bool,
        #[serde(default)]
        remove_annotations: bool,
        #[serde(default = "default_true")]
        remove_hidden_layers: bool,
        #[serde(default = "default_true")]
        remove_thumbnails: bool,
    },
    DetectForms {
        #[serde(default = "default_true")]
        detect_lines: bool,
        #[serde(default = "default_true")]
        detect_boxes: bool,
        #[serde(default = "default_true")]
        detect_checkboxes: bool,
    },
    NUp {
        #[serde(default = "default_nup")]
        per_sheet: usize,
        #[serde(default = "default_margin")]
        margin_pts: f64,
        #[serde(default = "default_gutter")]
        gutter_pts: f64,
        #[serde(default = "default_true")]
        draw_border: bool,
    },
    Booklet {
        #[serde(default = "default_margin")]
        margin_pts: f64,
        #[serde(default = "default_gutter")]
        gutter_pts: f64,
        #[serde(default = "default_true")]
        draw_fold_line: bool,
        #[serde(default)]
        right_to_left: bool,
    },
    Optimize,
    PdfaConvert {
        #[serde(default)]
        title: String,
    },
    Protect {
        #[serde(default)]
        user_password: String,
        #[serde(default)]
        owner_password: String,
        #[serde(default)]
        read_only: bool,
        #[serde(default = "default_strength")]
        strength: String,
    },
}

impl PipelineStep {
    pub fn op_name(&self) -> &'static str {
        match self {
            PipelineStep::Repair { .. } => "repair",
            PipelineStep::ScanClean { .. } => "scan_clean",
            PipelineStep::Watermark { .. } => "watermark",
            PipelineStep::HeaderFooter { .. } => "header_footer",
            PipelineStep::Bates { .. } => "bates",
            PipelineStep::RedactPii { .. } => "redact_pii",
            PipelineStep::Sanitize { .. } => "sanitize",
            PipelineStep::DetectForms { .. } => "detect_forms",
            PipelineStep::NUp { .. } => "n_up",
            PipelineStep::Booklet { .. } => "booklet",
            PipelineStep::Optimize => "optimize",
            PipelineStep::PdfaConvert { .. } => "pdfa_convert",
            PipelineStep::Protect { .. } => "protect",
        }
    }
}

/// JSON-serializable batch automation recipe.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipelineRecipe {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub dry_run: bool,
    pub steps: Vec<PipelineStep>,
}

impl Default for PipelineRecipe {
    fn default() -> Self {
        Self {
            name: "Default Cleanup".into(),
            description: "Sanitize active content and optimize PDF size.".into(),
            dry_run: false,
            steps: vec![
                PipelineStep::Sanitize {
                    remove_javascript: true,
                    remove_actions: true,
                    remove_links: false,
                    remove_embedded_files: true,
                    remove_metadata: true,
                    remove_annotations: false,
                    remove_hidden_layers: true,
                    remove_thumbnails: true,
                },
                PipelineStep::Optimize,
            ],
        }
    }
}

impl PipelineRecipe {
    /// Parse a recipe from JSON text.
    pub fn from_json(json: &str) -> Result<Self> {
        serde_json::from_str(json)
            .map_err(|e| Error::Unsupported(format!("invalid pipeline JSON recipe: {e}")))
    }

    /// Serialize this recipe to formatted JSON.
    pub fn to_json_pretty(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| Error::Filter(format!("pipeline JSON serialize failed: {e}")))
    }
}

/// Log entry for one executed (or simulated) step.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipelineStepLog {
    pub step: String,
    pub status: String,
    pub detail: String,
}

/// Per-file outcome inside a [`PipelineReport`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipelineFileReport {
    pub input: String,
    pub output: Option<String>,
    pub dry_run: bool,
    pub succeeded: bool,
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub steps: Vec<PipelineStepLog>,
    pub error: Option<String>,
}

/// Aggregate report returned by directory batch runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PipelineReport {
    pub recipe_name: String,
    pub dry_run: bool,
    pub files_total: usize,
    pub files_succeeded: usize,
    pub files_failed: usize,
    pub files: Vec<PipelineFileReport>,
}

/// Run `recipe` on in-memory PDF bytes, returning `(output_bytes, file_report)`.
///
/// When `recipe.dry_run` is `true`, no mutating step modifies the bytes; read-only
/// probes (`scan_pii`, `detect_form_fields`, `validate_pdfa2b`, repair diagnostics)
/// run and report exact counts while returning the original bytes verbatim.
pub fn run_pipeline_bytes(
    bytes: &[u8],
    name: &str,
    recipe: &PipelineRecipe,
) -> Result<(Vec<u8>, PipelineFileReport)> {
    let before_bytes = bytes.len();
    let mut current = bytes.to_vec();
    let mut logs = Vec::with_capacity(recipe.steps.len());

    // Ensure the input parses up front unless the very first step is `repair`.
    let first_is_repair = matches!(recipe.steps.first(), Some(PipelineStep::Repair { .. }));
    if !first_is_repair {
        if let Err(e) = Document::from_bytes(current.clone()) {
            return Ok((
                current,
                PipelineFileReport {
                    input: name.to_string(),
                    output: None,
                    dry_run: recipe.dry_run,
                    succeeded: false,
                    before_bytes,
                    after_bytes: before_bytes,
                    steps: logs,
                    error: Some(format!("failed to open PDF: {e}")),
                },
            ));
        }
    }

    let mut failed_err: Option<String> = None;

    for step in &recipe.steps {
        if recipe.dry_run {
            let log = preview_step(&current, step);
            logs.push(log);
            continue;
        }
        match apply_step(current.clone(), step) {
            Ok((next_bytes, log)) => {
                current = next_bytes;
                logs.push(log);
            }
            Err(e) => {
                let msg = e.to_string();
                logs.push(PipelineStepLog {
                    step: step.op_name().to_string(),
                    status: "error".into(),
                    detail: msg.clone(),
                });
                failed_err = Some(format!("step '{}' failed: {msg}", step.op_name()));
                break;
            }
        }
    }

    let after_bytes = current.len();
    let succeeded = failed_err.is_none();
    Ok((
        current,
        PipelineFileReport {
            input: name.to_string(),
            output: None,
            dry_run: recipe.dry_run,
            succeeded,
            before_bytes,
            after_bytes,
            steps: logs,
            error: failed_err,
        },
    ))
}

/// Parse a JSON recipe and execute it over in-memory PDF bytes.
pub fn run_pipeline_json_bytes(
    bytes: &[u8],
    name: &str,
    recipe_json: &str,
) -> Result<(Vec<u8>, PipelineFileReport)> {
    let recipe = PipelineRecipe::from_json(recipe_json)?;
    run_pipeline_bytes(bytes, name, &recipe)
}

/// Run `recipe` across every `.pdf` file directly inside `input_dir`, writing
/// outputs into `output_dir` (skipped when `recipe.dry_run` is `true`).
pub fn run_pipeline_directory(
    input_dir: impl AsRef<Path>,
    output_dir: impl AsRef<Path>,
    recipe: &PipelineRecipe,
) -> Result<PipelineReport> {
    let in_dir = input_dir.as_ref();
    let out_dir = output_dir.as_ref();
    if !in_dir.is_dir() {
        return Err(Error::Unsupported(format!(
            "input path is not a directory: {}",
            in_dir.display()
        )));
    }
    if !recipe.dry_run {
        std::fs::create_dir_all(out_dir)?;
    }

    let mut pdf_paths = Vec::new();
    for entry in std::fs::read_dir(in_dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("pdf"))
                .unwrap_or(false)
        {
            pdf_paths.push(p);
        }
    }
    pdf_paths.sort();

    let mut report = PipelineReport {
        recipe_name: recipe.name.clone(),
        dry_run: recipe.dry_run,
        files_total: pdf_paths.len(),
        files_succeeded: 0,
        files_failed: 0,
        files: Vec::with_capacity(pdf_paths.len()),
    };

    for path in pdf_paths {
        let fname = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.pdf".into());
        let input_bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                report.files_failed += 1;
                report.files.push(PipelineFileReport {
                    input: path.display().to_string(),
                    output: None,
                    dry_run: recipe.dry_run,
                    succeeded: false,
                    before_bytes: 0,
                    after_bytes: 0,
                    steps: Vec::new(),
                    error: Some(format!("read failed: {e}")),
                });
                continue;
            }
        };

        match run_pipeline_bytes(&input_bytes, &path.display().to_string(), recipe) {
            Ok((out_bytes, mut frep)) => {
                if frep.succeeded && !recipe.dry_run {
                    let out_path = out_dir.join(&fname);
                    match write_file_atomic(&out_path, &out_bytes) {
                        Ok(()) => {
                            frep.output = Some(out_path.display().to_string());
                            report.files_succeeded += 1;
                        }
                        Err(e) => {
                            frep.succeeded = false;
                            frep.error = Some(format!("write failed: {e}"));
                            report.files_failed += 1;
                        }
                    }
                } else if frep.succeeded {
                    report.files_succeeded += 1;
                } else {
                    report.files_failed += 1;
                }
                report.files.push(frep);
            }
            Err(e) => {
                report.files_failed += 1;
                report.files.push(PipelineFileReport {
                    input: path.display().to_string(),
                    output: None,
                    dry_run: recipe.dry_run,
                    succeeded: false,
                    before_bytes: input_bytes.len(),
                    after_bytes: input_bytes.len(),
                    steps: Vec::new(),
                    error: Some(e.to_string()),
                });
            }
        }
    }

    Ok(report)
}

/// Parse a JSON recipe and run it over every `.pdf` file in `input_dir`.
pub fn run_pipeline_json_dir(
    input_dir: impl AsRef<Path>,
    output_dir: impl AsRef<Path>,
    recipe_json: &str,
) -> Result<PipelineReport> {
    let recipe = PipelineRecipe::from_json(recipe_json)?;
    run_pipeline_directory(input_dir, output_dir, &recipe)
}

fn write_file_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out.pdf".into());
    let mut seed = [0u8; 8];
    let _ = getrandom::getrandom(&mut seed);
    let token = u64::from_le_bytes(seed);
    let tmp = parent.join(format!(".{stem}.{token:016x}.afpipe-tmp"));
    let res = (|| -> std::io::Result<()> {
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn resolve_pii_presets(names: &[String], has_custom: bool) -> Result<Vec<PiiPreset>> {
    if names.is_empty() {
        return Ok(if has_custom {
            Vec::new()
        } else {
            PiiPreset::all().to_vec()
        });
    }
    let mut out = Vec::with_capacity(names.len());
    for raw in names {
        let Some(p) = PiiPreset::from_name(raw) else {
            return Err(Error::Unsupported(format!("unknown PII preset '{raw}'")));
        };
        out.push(p);
    }
    Ok(out)
}

fn parse_strength(s: &str) -> Strength {
    match s.trim().to_ascii_lowercase().as_str() {
        "rc4" | "rc4_128" | "rc4-128" => Strength::Rc4_128,
        "aes128" | "aes-128" | "aes_128" => Strength::Aes128,
        _ => Strength::Aes256,
    }
}

fn preview_step(bytes: &[u8], step: &PipelineStep) -> PipelineStepLog {
    let op = step.op_name().to_string();
    let doc_opt = Document::from_bytes(bytes.to_vec()).ok();
    match step {
        PipelineStep::Repair { force } => {
            if let Some(doc) = doc_opt {
                PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: format!(
                        "would repair (force={force}, repair_log={}, signed={})",
                        doc.repair_log().len(),
                        doc.has_signatures()
                    ),
                }
            } else {
                PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: format!("would attempt XRef rebuild (force={force})"),
                }
            }
        }
        PipelineStep::RedactPii {
            presets,
            custom_pattern,
            ..
        } => {
            let Some(doc) = doc_opt else {
                return PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: "would scan and redact PII".into(),
                };
            };
            let custom = custom_pattern.as_deref().filter(|s| !s.trim().is_empty());
            match resolve_pii_presets(presets, custom.is_some())
                .and_then(|ps| scan_pii(&doc, &ps, custom))
            {
                Ok(matches) => PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: format!("would redact {} PII match(es)", matches.len()),
                },
                Err(e) => PipelineStepLog {
                    step: op,
                    status: "warning".into(),
                    detail: e.to_string(),
                },
            }
        }
        PipelineStep::DetectForms {
            detect_lines,
            detect_boxes,
            detect_checkboxes,
        } => {
            let Some(doc) = doc_opt else {
                return PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: "would detect form fields".into(),
                };
            };
            let opts = FormDetectOptions {
                detect_lines: *detect_lines,
                detect_boxes: *detect_boxes,
                detect_checkboxes: *detect_checkboxes,
                ..FormDetectOptions::default()
            };
            match detect_form_fields(&doc, &opts) {
                Ok(fields) => PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: format!("would add {} detected form field(s)", fields.len()),
                },
                Err(e) => PipelineStepLog {
                    step: op,
                    status: "warning".into(),
                    detail: e.to_string(),
                },
            }
        }
        PipelineStep::PdfaConvert { .. } => {
            if let Some(doc) = doc_opt {
                let rep = validate_pdfa2b(&doc);
                PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: format!(
                        "would convert to PDF/A-2b (currently compliant={}, non_embedded_fonts={})",
                        rep.compliant, rep.fonts_non_embedded
                    ),
                }
            } else {
                PipelineStepLog {
                    step: op,
                    status: "dry_run".into(),
                    detail: "would convert to PDF/A-2b".into(),
                }
            }
        }
        _ => PipelineStepLog {
            step: op.clone(),
            status: "dry_run".into(),
            detail: format!("would execute '{op}'"),
        },
    }
}

fn apply_step(current: Vec<u8>, step: &PipelineStep) -> Result<(Vec<u8>, PipelineStepLog)> {
    let op = step.op_name().to_string();
    match step {
        PipelineStep::Repair { force } => {
            let (out, rep) = repair_pdf_with_options(
                &current,
                &RepairOptions {
                    force: *force,
                    password: None,
                },
            )?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "rebuilt={} recovered={} gen_fixes={} log={}",
                        rep.rebuilt_xref,
                        rep.recovered_objects,
                        rep.generation_fixes,
                        rep.repair_log.len()
                    ),
                },
            ))
        }
        PipelineStep::ScanClean {
            deskew,
            despeckle,
            background_whiten,
            shadow_remove,
            max_skew_deg,
            speckle_size,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = ScanCleanOptions {
                deskew: *deskew,
                despeckle: *despeckle,
                background_whiten: *background_whiten,
                shadow_remove: *shadow_remove,
                max_skew_deg: *max_skew_deg,
                speckle_size: *speckle_size,
                pages: Vec::new(),
            };
            let (out, rep) = clean_scanned_pdf(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "images={} speckles={} max_skew={:.1}deg",
                        rep.images_cleaned, rep.total_speckles_removed, rep.max_skew_deg_corrected
                    ),
                },
            ))
        }
        PipelineStep::Watermark {
            text,
            font_size,
            opacity,
            angle_deg,
            behind,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = WatermarkOptions {
                text: text.clone(),
                font_size: *font_size,
                opacity: *opacity,
                angle_deg: *angle_deg,
                behind: *behind,
                ..WatermarkOptions::default()
            };
            let out = add_watermark(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!("stamped watermark '{text}'"),
                },
            ))
        }
        PipelineStep::HeaderFooter {
            header_left,
            header_center,
            header_right,
            footer_left,
            footer_center,
            footer_right,
            font_size,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = HeaderFooterOptions {
                header_left: header_left.clone(),
                header_center: header_center.clone(),
                header_right: header_right.clone(),
                footer_left: footer_left.clone(),
                footer_center: footer_center.clone(),
                footer_right: footer_right.clone(),
                font_size: *font_size,
                ..HeaderFooterOptions::default()
            };
            let out = add_header_footer(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: "applied header/footer".into(),
                },
            ))
        }
        PipelineStep::Bates {
            prefix,
            suffix,
            start_number,
            digits,
            position,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = BatesOptions {
                prefix: prefix.clone(),
                suffix: suffix.clone(),
                start_number: *start_number,
                digits: *digits,
                position: *position,
                ..BatesOptions::default()
            };
            let out = add_bates_numbering(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!("applied Bates numbering from {prefix}{start_number:0width$}{suffix}", width = *digits),
                },
            ))
        }
        PipelineStep::RedactPii {
            presets,
            custom_pattern,
            scrub_metadata,
            author,
        } => {
            let doc = Document::from_bytes(current.clone())?;
            let custom = custom_pattern.as_deref().filter(|s| !s.trim().is_empty());
            let preset_list = resolve_pii_presets(presets, custom.is_some())?;
            let matches = scan_pii(&doc, &preset_list, custom)?;
            if matches.is_empty() {
                return Ok((
                    current,
                    PipelineStepLog {
                        step: op,
                        status: "skipped".into(),
                        detail: "0 PII matches found".into(),
                    },
                ));
            }
            let (out, rep) = redact_pii(&doc, &preset_list, custom, *scrub_metadata, author)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!("redacted {} PII match(es)", rep.redacted_count),
                },
            ))
        }
        PipelineStep::Sanitize {
            remove_javascript,
            remove_actions,
            remove_links,
            remove_embedded_files,
            remove_metadata,
            remove_annotations,
            remove_hidden_layers,
            remove_thumbnails,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = SanitizeOptions {
                remove_javascript: *remove_javascript,
                remove_actions: *remove_actions,
                remove_links: *remove_links,
                remove_embedded_files: *remove_embedded_files,
                remove_metadata: *remove_metadata,
                remove_annotations: *remove_annotations,
                remove_hidden_layers: *remove_hidden_layers,
                remove_thumbnails: *remove_thumbnails,
            };
            let (out, rep) = sanitize_pdf(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "js={} actions={} links={} att={} hidden_layers={} meta={}",
                        rep.js_removed,
                        rep.actions_removed,
                        rep.links_removed,
                        rep.attachments_removed,
                        rep.hidden_layers_removed,
                        rep.metadata_scrubbed
                    ),
                },
            ))
        }
        PipelineStep::DetectForms {
            detect_lines,
            detect_boxes,
            detect_checkboxes,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = FormDetectOptions {
                detect_lines: *detect_lines,
                detect_boxes: *detect_boxes,
                detect_checkboxes: *detect_checkboxes,
                ..FormDetectOptions::default()
            };
            let (out, rep) = identify_and_create_forms(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "added {} text + {} checkbox field(s)",
                        rep.text_fields_added, rep.checkboxes_added
                    ),
                },
            ))
        }
        PipelineStep::NUp {
            per_sheet,
            margin_pts,
            gutter_pts,
            draw_border,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = NUpOptions {
                per_sheet: *per_sheet,
                margin_pts: *margin_pts,
                gutter_pts: *gutter_pts,
                draw_border: *draw_border,
                ..NUpOptions::default()
            };
            let out = n_up_pdf(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!("imposed {per_sheet}-up sheets"),
                },
            ))
        }
        PipelineStep::Booklet {
            margin_pts,
            gutter_pts,
            draw_fold_line,
            right_to_left,
        } => {
            let doc = Document::from_bytes(current)?;
            let opts = BookletOptions {
                margin_pts: *margin_pts,
                gutter_pts: *gutter_pts,
                draw_fold_line: *draw_fold_line,
                right_to_left: *right_to_left,
                ..BookletOptions::default()
            };
            let out = booklet_pdf(&doc, &opts)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: "imposed saddle-stitch booklet".into(),
                },
            ))
        }
        PipelineStep::Optimize => {
            let doc = Document::from_bytes(current)?;
            let rep = optimize_pdf(&doc)?;
            Ok((
                rep.bytes,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "{}B -> {}B (kept {} objs, compressed {} streams)",
                        rep.before_bytes,
                        rep.after_bytes,
                        rep.objects_kept,
                        rep.streams_compressed
                    ),
                },
            ))
        }
        PipelineStep::PdfaConvert { title } => {
            let doc = Document::from_bytes(current)?;
            let (out, rep) = convert_to_pdfa2b(&doc, title)?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!(
                        "xmp={} icc={} non_embedded_fonts={} compliant={}",
                        rep.xmp_present,
                        rep.icc_profile_present,
                        rep.fonts_non_embedded,
                        rep.compliant
                    ),
                },
            ))
        }
        PipelineStep::Protect {
            user_password,
            owner_password,
            read_only,
            strength,
        } => {
            let doc = Document::from_bytes(current)?;
            let perms = if *read_only {
                Permissions::read_only()
            } else {
                Permissions::default()
            };
            let out = protect(
                &doc,
                user_password,
                owner_password,
                perms,
                parse_strength(strength),
            )?;
            Ok((
                out,
                PipelineStepLog {
                    step: op,
                    status: "ok".into(),
                    detail: format!("encrypted with {strength} (read_only={read_only})"),
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_json_round_trips_all_ops() {
        let json = r#"{
            "name": "Full Press Batch",
            "description": "Chain core AcroForge tools",
            "dry_run": true,
            "steps": [
                { "op": "repair", "force": false },
                { "op": "scan_clean" },
                { "op": "watermark", "text": "DRAFT" },
                { "op": "header_footer", "footer_center": "Page {page}/{total}" },
                { "op": "bates", "prefix": "EX-", "start_number": 100 },
                { "op": "redact_pii", "presets": ["email", "ssn"] },
                { "op": "sanitize", "remove_links": true },
                { "op": "detect_forms" },
                { "op": "n_up", "per_sheet": 2 },
                { "op": "booklet" },
                { "op": "optimize" },
                { "op": "pdfa_convert", "title": "Archive" },
                { "op": "protect", "user_password": "pw", "read_only": true, "strength": "aes128" }
            ]
        }"#;
        let recipe = PipelineRecipe::from_json(json).unwrap();
        assert_eq!(recipe.steps.len(), 13);
        let serialized = recipe.to_json_pretty().unwrap();
        let reparsed = PipelineRecipe::from_json(&serialized).unwrap();
        assert_eq!(reparsed.name, "Full Press Batch");
        assert!(reparsed.dry_run);
    }

    #[test]
    fn runs_chained_pipeline_and_dry_run_over_bytes() {
        let base = crate::create::create_from_text(
            "Contact: alice@example.com\nDocument body line.",
            "Batch Memo",
            crate::PageSize::A4,
            11.0,
        )
        .unwrap();

        let dry_recipe = PipelineRecipe {
            name: "Dry Run".into(),
            description: String::new(),
            dry_run: true,
            steps: vec![
                PipelineStep::RedactPii {
                    presets: vec!["email".into()],
                    custom_pattern: None,
                    scrub_metadata: true,
                    author: "QA".into(),
                },
                PipelineStep::Optimize,
            ],
        };
        let (dry_out, dry_rep) = run_pipeline_bytes(&base, "memo.pdf", &dry_recipe).unwrap();
        assert!(dry_rep.succeeded);
        assert_eq!(dry_out, base, "dry_run must leave bytes untouched");
        assert!(dry_rep.steps[0].detail.contains("1 PII match"));

        let live_recipe = PipelineRecipe {
            name: "Live Run".into(),
            description: String::new(),
            dry_run: false,
            steps: vec![
                PipelineStep::Watermark {
                    text: "INTERNAL".into(),
                    font_size: 40.0,
                    opacity: 0.2,
                    angle_deg: 45.0,
                    behind: false,
                },
                PipelineStep::Bates {
                    prefix: "QA-".into(),
                    suffix: String::new(),
                    start_number: 1,
                    digits: 4,
                    position: 0,
                },
                PipelineStep::RedactPii {
                    presets: vec!["email".into()],
                    custom_pattern: None,
                    scrub_metadata: true,
                    author: "QA".into(),
                },
                PipelineStep::Sanitize {
                    remove_javascript: true,
                    remove_actions: true,
                    remove_links: true,
                    remove_embedded_files: true,
                    remove_metadata: true,
                    remove_annotations: false,
                    remove_hidden_layers: true,
                    remove_thumbnails: true,
                },
                PipelineStep::PdfaConvert {
                    title: "Batch Archive".into(),
                },
                PipelineStep::Optimize,
            ],
        };
        let (out, rep) = run_pipeline_bytes(&base, "memo.pdf", &live_recipe).unwrap();
        assert!(rep.succeeded, "pipeline error: {:?}", rep.error);
        let text = crate::session::Session::from_bytes(out.clone(), None)
            .unwrap()
            .all_text()
            .unwrap();
        assert!(!text.contains("alice@example.com"), "PII leaked: {text}");
        assert!(text.contains("QA-0001"), "Bates missing: {text}");
        let doc = Document::from_bytes(out).unwrap();
        let pdfa_rep = validate_pdfa2b(&doc);
        assert!(pdfa_rep.xmp_present && pdfa_rep.icc_profile_present);
    }

    #[test]
    fn runs_pipeline_over_directory() {
        let dir = std::env::temp_dir().join("acroforge-pipeline-dir-test");
        let in_dir = dir.join("in");
        let out_dir = dir.join("out");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&in_dir).unwrap();

        std::fs::write(in_dir.join("a.pdf"), crate::blank_document()).unwrap();
        std::fs::write(in_dir.join("b.pdf"), crate::blank_document()).unwrap();
        std::fs::write(in_dir.join("ignore.txt"), b"not a pdf").unwrap();

        let recipe = PipelineRecipe {
            name: "Watermark + Protect".into(),
            description: String::new(),
            dry_run: false,
            steps: vec![
                PipelineStep::Watermark {
                    text: "COPY".into(),
                    font_size: 36.0,
                    opacity: 0.25,
                    angle_deg: 30.0,
                    behind: false,
                },
                PipelineStep::Optimize,
            ],
        };
        let rep = run_pipeline_directory(&in_dir, &out_dir, &recipe).unwrap();
        assert_eq!(rep.files_total, 2);
        assert_eq!(rep.files_succeeded, 2);
        assert_eq!(rep.files_failed, 0);
        assert!(out_dir.join("a.pdf").exists());
        assert!(out_dir.join("b.pdf").exists());
        assert!(!out_dir.join("ignore.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
