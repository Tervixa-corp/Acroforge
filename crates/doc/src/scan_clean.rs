//! Offline pure-Rust scan cleanup pipeline for image XObjects inside PDFs.
//!
//! Performs deskew angle estimation & rotation, connected-component despeckle,
//! coarse illumination edge-shadow removal, and adaptive background whitening
//! on greyscale, RGB, and 1-bit scanned page images with zero external crates.

use std::collections::{HashSet, VecDeque};
use std::io::Write;

use acroforge_cos::{Dict, Document, Error, Object, Result, Stream};
use acroforge_ops::collect_pages;
use acroforge_render::image::decode_image;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::metadata::incremental_writer;

/// Configuration for [`clean_scanned_pdf`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanCleanOptions {
    pub deskew: bool,
    pub despeckle: bool,
    pub background_whiten: bool,
    pub shadow_remove: bool,
    /// Maximum tilt angle (degrees) searched during deskew estimation.
    pub max_skew_deg: f64,
    /// Isolated dark connected components up to this many pixels are removed.
    pub speckle_size: usize,
    /// Zero-based page indices to process (`empty` = all pages).
    pub pages: Vec<usize>,
}

impl Default for ScanCleanOptions {
    fn default() -> Self {
        Self {
            deskew: true,
            despeckle: true,
            background_whiten: true,
            shadow_remove: true,
            max_skew_deg: 12.0,
            speckle_size: 3,
            pages: Vec::new(),
        }
    }
}

/// Summary of cleanup applied to a single image XObject.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanImageReport {
    pub page: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub original_color_space: String,
    pub skew_angle_deg: f64,
    pub speckles_removed: usize,
    pub bg_whitened: bool,
    pub shadow_removed: bool,
}

/// Summary of an entire [`clean_scanned_pdf`] run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanCleanReport {
    pub pages_processed: usize,
    pub images_cleaned: usize,
    pub max_skew_deg_corrected: f64,
    pub total_speckles_removed: usize,
    pub images: Vec<ScanImageReport>,
}

/// Clean scanned page image XObjects in `doc` and return `(updated_pdf_bytes, report)`.
pub fn clean_scanned_pdf(
    doc: &Document,
    opts: &ScanCleanOptions,
) -> Result<(Vec<u8>, ScanCleanReport)> {
    let nodes = collect_pages(doc)?;
    let target_set: HashSet<usize> = if opts.pages.is_empty() {
        (0..nodes.len()).collect()
    } else {
        opts.pages.iter().copied().filter(|&i| i < nodes.len()).collect()
    };

    let mut writer = incremental_writer(doc);
    let mut processed_refs: HashSet<u32> = HashSet::new();
    let mut report = ScanCleanReport {
        pages_processed: target_set.len(),
        images_cleaned: 0,
        max_skew_deg_corrected: 0.0,
        total_speckles_removed: 0,
        images: Vec::new(),
    };

    for (page_idx, node) in nodes.iter().enumerate() {
        if !target_set.contains(&page_idx) {
            continue;
        }
        let Some(page_ref) = node.r else { continue };
        let Some(res_obj) = node.effective("Resources") else { continue };
        let resolved_res = doc.resolve(res_obj);
        let Some(res_dict) = resolved_res.as_dict() else { continue };
        let Some(xobj_entry) = res_dict.get("XObject") else { continue };
        let resolved_xobjs = doc.resolve(xobj_entry);
        let Some(xobj_dict) = resolved_xobjs.as_dict() else { continue };

        let mut updated_direct_xobjs: Option<Dict> = None;

        for (name, val) in xobj_dict {
            let (img_ref, stream) = match val {
                Object::Ref(r) => {
                    if !processed_refs.insert(r.num) {
                        continue;
                    }
                    match doc.get_ref(*r) {
                        Ok(Object::Stream(s)) => (Some(*r), s),
                        _ => continue,
                    }
                }
                Object::Stream(s) => (None, s.clone()),
                _ => continue,
            };

            if stream.dict.get("Subtype").and_then(|o| o.as_name()) != Some("Image") {
                continue;
            }
            if stream.dict.get("ImageMask").and_then(|o| o.as_bool()) == Some(true) {
                continue;
            }

            let decoded = match decode_image(doc, &stream) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if decoded.width < 16 || decoded.height < 16 {
                continue;
            }

            let orig_cs = color_space_label(&stream.dict);
            let keep_gray = is_gray_source(&stream.dict) || is_buffer_gray(&decoded.rgba);
            let (cleaned_rgba, stats) =
                clean_rgba_buffer(&decoded.rgba, decoded.width, decoded.height, opts);

            let new_stream = encode_clean_stream(
                &stream.dict,
                &cleaned_rgba,
                decoded.width,
                decoded.height,
                keep_gray,
            )?;

            match img_ref {
                Some(r) => writer.put_ref(r, Object::Stream(new_stream)),
                None => {
                    let new_ref = writer.allocate(Object::Stream(new_stream));
                    let map = updated_direct_xobjs.get_or_insert_with(|| xobj_dict.clone());
                    map.insert(name.clone(), Object::Ref(new_ref));
                }
            }

            report.images_cleaned += 1;
            report.total_speckles_removed += stats.speckles_removed;
            if stats.skew_angle_deg.abs() > report.max_skew_deg_corrected.abs() {
                report.max_skew_deg_corrected = stats.skew_angle_deg;
            }
            report.images.push(ScanImageReport {
                page: page_idx,
                name: name.clone(),
                width: decoded.width,
                height: decoded.height,
                original_color_space: orig_cs,
                skew_angle_deg: stats.skew_angle_deg,
                speckles_removed: stats.speckles_removed,
                bg_whitened: stats.bg_whitened,
                shadow_removed: stats.shadow_removed,
            });
        }

        if let Some(new_xobj_dict) = updated_direct_xobjs {
            let mut new_res = res_dict.clone();
            let xobj_ref = writer.allocate(Object::Dict(new_xobj_dict));
            new_res.insert("XObject".into(), Object::Ref(xobj_ref));
            let res_ref = writer.allocate(Object::Dict(new_res));
            let mut pdict = node.dict.clone();
            pdict.insert("Resources".into(), Object::Ref(res_ref));
            writer.put_ref(page_ref, Object::Dict(pdict));
        }
    }

    if report.images_cleaned == 0 {
        return Ok((doc.raw_bytes().to_vec(), report));
    }
    Ok((writer.finish()?, report))
}

struct CleanStats {
    skew_angle_deg: f64,
    speckles_removed: usize,
    bg_whitened: bool,
    shadow_removed: bool,
}

fn color_space_label(dict: &Dict) -> String {
    match dict.get("ColorSpace") {
        Some(Object::Name(n)) => n.0.clone(),
        Some(Object::Array(a)) => a
            .first()
            .and_then(|o| o.as_name())
            .unwrap_or("Array")
            .to_string(),
        _ => "Unknown".to_string(),
    }
}

fn is_gray_source(dict: &Dict) -> bool {
    if dict.get("BitsPerComponent").and_then(|o| o.as_i64()) == Some(1) {
        return true;
    }
    matches!(
        dict.get("ColorSpace").and_then(|o| o.as_name()),
        Some("DeviceGray" | "G" | "CalGray")
    )
}

fn is_buffer_gray(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).all(|px| {
        let dr = (px[0] as i32 - px[1] as i32).abs();
        let db = (px[1] as i32 - px[2] as i32).abs();
        dr <= 2 && db <= 2
    })
}

fn encode_clean_stream(
    orig: &Dict,
    rgba: &[u8],
    width: u32,
    height: u32,
    as_gray: bool,
) -> Result<Stream> {
    let px_count = (width as usize) * (height as usize);
    let raw = if as_gray {
        let mut g = Vec::with_capacity(px_count);
        for px in rgba.chunks_exact(4) {
            g.push(luma_u8(px[0], px[1], px[2]));
        }
        g
    } else {
        let mut rgb = Vec::with_capacity(px_count * 3);
        for px in rgba.chunks_exact(4) {
            rgb.extend_from_slice(&px[..3]);
        }
        rgb
    };

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&raw)
        .map_err(|e| Error::Filter(format!("scan image Flate encode failed: {e}")))?;
    let comp = enc
        .finish()
        .map_err(|e| Error::Filter(format!("scan image Flate finish failed: {e}")))?;

    let mut dict = Dict::new();
    dict.insert("Type".into(), Object::name("XObject"));
    dict.insert("Subtype".into(), Object::name("Image"));
    dict.insert("Width".into(), Object::Int(width as i64));
    dict.insert("Height".into(), Object::Int(height as i64));
    dict.insert("BitsPerComponent".into(), Object::Int(8));
    dict.insert(
        "ColorSpace".into(),
        Object::name(if as_gray { "DeviceGray" } else { "DeviceRGB" }),
    );
    dict.insert("Filter".into(), Object::name("FlateDecode"));
    if let Some(sm) = orig.get("SMask") {
        dict.insert("SMask".into(), sm.clone());
    }
    if let Some(interp) = orig.get("Interpolate") {
        dict.insert("Interpolate".into(), interp.clone());
    }
    Ok(Stream::new(dict, comp))
}

#[inline]
fn luma_u8(r: u8, g: u8, b: u8) -> u8 {
    ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8).min(255) as u8
}

/// Apply the full scan-cleanup pipeline to an RGBA8 raster buffer.
pub fn clean_rgba_buffer(
    rgba: &[u8],
    width: u32,
    height: u32,
    opts: &ScanCleanOptions,
) -> (Vec<u8>, ScanCleanStats) {
    let (out, stats) = clean_rgba_internal(rgba, width, height, opts);
    (
        out,
        ScanCleanStats {
            skew_angle_deg: stats.skew_angle_deg,
            speckles_removed: stats.speckles_removed,
            bg_whitened: stats.bg_whitened,
            shadow_removed: stats.shadow_removed,
        },
    )
}

/// Metrics returned by [`clean_rgba_buffer`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScanCleanStats {
    pub skew_angle_deg: f64,
    pub speckles_removed: usize,
    pub bg_whitened: bool,
    pub shadow_removed: bool,
}

fn clean_rgba_internal(
    rgba: &[u8],
    width: u32,
    height: u32,
    opts: &ScanCleanOptions,
) -> (Vec<u8>, CleanStats) {
    let mut buf = rgba.to_vec();
    let w = width as usize;
    let h = height as usize;
    let mut stats = CleanStats {
        skew_angle_deg: 0.0,
        speckles_removed: 0,
        bg_whitened: false,
        shadow_removed: false,
    };
    if buf.len() < w * h * 4 || w == 0 || h == 0 {
        return (buf, stats);
    }

    if opts.shadow_remove {
        stats.shadow_removed = remove_edge_shadows(&mut buf, w, h);
    }
    if opts.background_whiten {
        stats.bg_whitened = whiten_background(&mut buf, w, h);
    }
    if opts.despeckle && opts.speckle_size > 0 {
        stats.speckles_removed = despeckle_rgba(&mut buf, w, h, opts.speckle_size.clamp(1, 25));
    }
    if opts.deskew {
        let gray: Vec<u8> = buf.chunks_exact(4).map(|p| luma_u8(p[0], p[1], p[2])).collect();
        let angle = estimate_skew_angle(&gray, width, height, opts.max_skew_deg.clamp(1.0, 25.0));
        if angle.abs() >= 0.25 {
            buf = rotate_rgba_bilinear(&buf, w, h, -angle);
            stats.skew_angle_deg = angle;
        }
    }

    (buf, stats)
}

/// Remove uneven lighting and scanner edge shadows using a smoothed coarse
/// 90th-percentile illumination surface.
fn remove_edge_shadows(rgba: &mut [u8], w: usize, h: usize) -> bool {
    let tile = (w.max(h) / 24).clamp(8, 64);
    let gw = w.div_ceil(tile);
    let gh = h.div_ceil(tile);
    if gw < 2 && gh < 2 {
        return false;
    }

    let mut grid = vec![255.0f32; gw * gh];
    let mut hist = [0u32; 256];
    for gy in 0..gh {
        let y0 = gy * tile;
        let y1 = (y0 + tile).min(h);
        for gx in 0..gw {
            let x0 = gx * tile;
            let x1 = (x0 + tile).min(w);
            hist.fill(0);
            let mut count = 0u32;
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    let i = (row + x) * 4;
                    let l = luma_u8(rgba[i], rgba[i + 1], rgba[i + 2]);
                    hist[l as usize] += 1;
                    count += 1;
                }
            }
            let target = (count as f32 * 0.90).ceil() as u32;
            let mut acc = 0u32;
            let mut p90 = 255u8;
            for (val, &c) in hist.iter().enumerate() {
                acc += c;
                if acc >= target {
                    p90 = val as u8;
                    break;
                }
            }
            grid[gy * gw + gx] = (p90 as f32).max(48.0);
        }
    }

    let min_bg = grid.iter().copied().fold(f32::INFINITY, f32::min);
    let max_bg = grid.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max_bg - min_bg < 10.0 && min_bg > 240.0 {
        return false;
    }

    // Smooth coarse illumination map with two 3x3 box passes.
    for _ in 0..2 {
        let prev = grid.clone();
        for gy in 0..gh {
            for gx in 0..gw {
                let mut sum = 0.0f32;
                let mut n = 0.0f32;
                for dy in -1isize..=1 {
                    let ny = gy as isize + dy;
                    if ny < 0 || ny >= gh as isize {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        let nx = gx as isize + dx;
                        if nx < 0 || nx >= gw as isize {
                            continue;
                        }
                        sum += prev[ny as usize * gw + nx as usize];
                        n += 1.0;
                    }
                }
                grid[gy * gw + gx] = sum / n.max(1.0);
            }
        }
    }

    let tile_f = tile as f32;
    for y in 0..h {
        let fy = ((y as f32 + 0.5) / tile_f - 0.5).clamp(0.0, (gh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(gh - 1);
        let ty = fy - y0 as f32;
        let row = y * w;
        for x in 0..w {
            let fx = ((x as f32 + 0.5) / tile_f - 0.5).clamp(0.0, (gw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(gw - 1);
            let tx = fx - x0 as f32;

            let top = grid[y0 * gw + x0] * (1.0 - tx) + grid[y0 * gw + x1] * tx;
            let bot = grid[y1 * gw + x0] * (1.0 - tx) + grid[y1 * gw + x1] * tx;
            let bg = (top * (1.0 - ty) + bot * ty).max(48.0);
            let gain = (255.0 / bg).min(3.5);

            let i = (row + x) * 4;
            rgba[i] = (rgba[i] as f32 * gain).round().clamp(0.0, 255.0) as u8;
            rgba[i + 1] = (rgba[i + 1] as f32 * gain).round().clamp(0.0, 255.0) as u8;
            rgba[i + 2] = (rgba[i + 2] as f32 * gain).round().clamp(0.0, 255.0) as u8;
        }
    }
    true
}

/// Push off-white paper tones cleanly to pure white while preserving ink density.
fn whiten_background(rgba: &mut [u8], w: usize, h: usize) -> bool {
    let mut hist = [0u32; 256];
    let total = (w * h) as u32;
    for px in rgba.chunks_exact(4) {
        hist[luma_u8(px[0], px[1], px[2]) as usize] += 1;
    }

    // Locate paper peak in bright half [140..=255].
    let mut paper_peak = 255u8;
    let mut best_count = 0u32;
    for l in 140..=255usize {
        if hist[l] >= best_count {
            best_count = hist[l];
            paper_peak = l as u8;
        }
    }
    let white_pt = (paper_peak as f32 - 16.0).clamp(155.0, 244.0);
    let black_pt = {
        let target = (total as f32 * 0.03).ceil() as u32;
        let mut acc = 0u32;
        let mut p = 0u8;
        for (l, &c) in hist.iter().enumerate() {
            acc += c;
            if acc >= target {
                p = l as u8;
                break;
            }
        }
        (p as f32).min(white_pt - 30.0).max(0.0)
    };
    if white_pt <= black_pt + 20.0 {
        return false;
    }

    let range = white_pt - black_pt;
    let mut changed = false;
    for px in rgba.chunks_exact_mut(4) {
        let l = luma_u8(px[0], px[1], px[2]) as f32;
        if l >= white_pt {
            if px[0] < 255 || px[1] < 255 || px[2] < 255 {
                px[0] = 255;
                px[1] = 255;
                px[2] = 255;
                changed = true;
            }
        } else if l <= black_pt {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            changed = true;
        } else {
            let mapped = ((l - black_pt) / range * 255.0).clamp(0.0, 255.0);
            if l > 1.0 {
                let scale = mapped / l;
                px[0] = (px[0] as f32 * scale).round().clamp(0.0, 255.0) as u8;
                px[1] = (px[1] as f32 * scale).round().clamp(0.0, 255.0) as u8;
                px[2] = (px[2] as f32 * scale).round().clamp(0.0, 255.0) as u8;
                changed = true;
            }
        }
    }
    changed
}

fn otsu_threshold(gray: &[u8]) -> u8 {
    let mut hist = [0u64; 256];
    for &g in gray {
        hist[g as usize] += 1;
    }
    let total = gray.len() as f64;
    if total <= 0.0 {
        return 128;
    }
    let sum_total: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let mut w_bg = 0.0f64;
    let mut sum_bg = 0.0f64;
    let mut best_var = -1.0f64;
    let mut threshold = 160u8;
    for (t, &c) in hist.iter().enumerate() {
        w_bg += c as f64;
        if w_bg == 0.0 {
            continue;
        }
        let w_fg = total - w_bg;
        if w_fg == 0.0 {
            break;
        }
        sum_bg += t as f64 * c as f64;
        let m_bg = sum_bg / w_bg;
        let m_fg = (sum_total - sum_bg) / w_fg;
        let var = w_bg * w_fg * (m_bg - m_fg) * (m_bg - m_fg);
        if var > best_var {
            best_var = var;
            threshold = t as u8;
        }
    }
    threshold.clamp(40, 220)
}

/// Remove isolated dark dust speckles (8-connected components with area <= `max_area`).
fn despeckle_rgba(rgba: &mut [u8], w: usize, h: usize, max_area: usize) -> usize {
    let gray: Vec<u8> = rgba.chunks_exact(4).map(|p| luma_u8(p[0], p[1], p[2])).collect();
    let thresh = otsu_threshold(&gray);
    let dark_count = gray.iter().filter(|&&g| g < thresh).count();
    // Skip despeckle on inverted or predominantly dark images.
    if dark_count == 0 || dark_count * 100 > gray.len() * 65 {
        return 0;
    }

    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut component = Vec::new();
    let mut removed = 0usize;

    for sy in 0..h {
        for sx in 0..w {
            let start = sy * w + sx;
            if visited[start] || gray[start] >= thresh {
                continue;
            }
            visited[start] = true;
            component.clear();
            queue.clear();
            queue.push_back((sx, sy));
            let mut too_big = false;

            while let Some((x, y)) = queue.pop_front() {
                let idx = y * w + x;
                if component.len() <= max_area {
                    component.push(idx);
                } else {
                    too_big = true;
                }
                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(h - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let ni = ny * w + nx;
                        if !visited[ni] && gray[ni] < thresh {
                            visited[ni] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            if !too_big && component.len() <= max_area {
                for &idx in &component {
                    let o = idx * 4;
                    rgba[o] = 255;
                    rgba[o + 1] = 255;
                    rgba[o + 2] = 255;
                }
                removed += 1;
            }
        }
    }
    removed
}

/// Estimate page skew angle (degrees) using horizontal projection-profile variance.
///
/// A positive returned angle means the text baselines slope upward to the right
/// (counter-clockwise in standard Y-up coordinates, so deskew rotates by `-angle`).
pub fn estimate_skew_angle(gray: &[u8], width: u32, height: u32, max_deg: f64) -> f64 {
    let w = width as usize;
    let h = height as usize;
    if w < 16 || h < 16 || gray.len() < w * h {
        return 0.0;
    }

    // Downsample to at most 420px wide for fast projection sweeps.
    let step = (w.max(h) / 420).max(1);
    let sw = (w / step).max(1);
    let sh = (h / step).max(1);
    let thresh = otsu_threshold(gray);

    let mut ink: Vec<(f32, f32)> = Vec::new();
    let cx = sw as f32 * 0.5;
    let cy = sh as f32 * 0.5;
    for y in 0..sh {
        let sy = y * step;
        for x in 0..sw {
            let sx = x * step;
            if gray[sy * w + sx] < thresh {
                ink.push((x as f32 - cx, y as f32 - cy));
            }
        }
    }
    if ink.len() < 20 || ink.len() * 100 > sw * sh * 70 {
        return 0.0;
    }

    let diag = ((sw * sw + sh * sh) as f32).sqrt().ceil() as usize + 4;
    let half = (diag / 2) as i32;
    let mut bins = vec![0u32; diag];

    let score_angle = |deg: f64, bins: &mut [u32]| -> f64 {
        bins.fill(0);
        let rad = deg.to_radians() as f32;
        let sin = rad.sin();
        let cos = rad.cos();
        for &(x, y) in &ink {
            let proj = (y * cos - x * sin).round() as i32 + half;
            if proj >= 0 && (proj as usize) < bins.len() {
                bins[proj as usize] += 1;
            }
        }
        // Sum of squared row densities peaks sharply when lines align horizontally.
        bins.iter().map(|&c| (c as f64) * (c as f64)).sum()
    };

    let zero_score = score_angle(0.0, &mut bins);
    let max_d = max_deg.abs().clamp(1.0, 25.0);

    let mut best_deg = 0.0;
    let mut best_score = zero_score;
    let mut a = -max_d;
    while a <= max_d + 1e-6 {
        let sc = score_angle(a, &mut bins);
        if sc > best_score {
            best_score = sc;
            best_deg = a;
        }
        a += 0.5;
    }

    // Refine around the best coarse angle in 0.1 degree steps.
    let fine_start = (best_deg - 0.6).max(-max_d);
    let fine_end = (best_deg + 0.6).min(max_d);
    let mut f = fine_start;
    while f <= fine_end + 1e-6 {
        let sc = score_angle(f, &mut bins);
        if sc > best_score {
            best_score = sc;
            best_deg = f;
        }
        f += 0.1;
    }

    // Ignore noise on already-straight or featureless pages.
    if best_score < zero_score * 1.03 {
        return 0.0;
    }
    (best_deg * 10.0).round() / 10.0
}

fn rotate_rgba_bilinear(src: &[u8], w: usize, h: usize, deg: f64) -> Vec<u8> {
    let mut dst = vec![255u8; w * h * 4];
    let rad = deg.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();
    let cx = (w as f64 - 1.0) * 0.5;
    let cy = (h as f64 - 1.0) * 0.5;

    for y in 0..h {
        let dy = y as f64 - cy;
        for x in 0..w {
            let dx = x as f64 - cx;
            // Inverse mapping from destination pixel to source pixel.
            let sx = dx * cos + dy * sin + cx;
            let sy = -dx * sin + dy * cos + cy;
            if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f64 || sy >= (h - 1) as f64 {
                continue;
            }
            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let fx = sx - x0 as f64;
            let fy = sy - y0 as f64;
            let i00 = (y0 * w + x0) * 4;
            let i10 = i00 + 4;
            let i01 = i00 + w * 4;
            let i11 = i01 + 4;
            let out_i = (y * w + x) * 4;
            for ch in 0..3 {
                let top = src[i00 + ch] as f64 * (1.0 - fx) + src[i10 + ch] as f64 * fx;
                let bot = src[i01 + ch] as f64 * (1.0 - fx) + src[i11 + ch] as f64 * fx;
                dst[out_i + ch] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            dst[out_i + 3] = 255;
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::{Object, PdfBuilder};

    fn make_synthetic_scan_rgba(w: usize, h: usize, skew_deg: f64, with_shadow: bool, with_specks: bool) -> Vec<u8> {
        let mut buf = vec![255u8; w * h * 4];
        let cx = w as f64 * 0.5;
        let cy = h as f64 * 0.5;
        let rad = skew_deg.to_radians();
        let cos = rad.cos();
        let sin = rad.sin();

        // Background with subtle gray tint + optional edge shadow gradient.
        for y in 0..h {
            for x in 0..w {
                let base = if with_shadow && x < w / 5 {
                    185.0 + (x as f64 / (w as f64 / 5.0)) * 55.0
                } else {
                    238.0
                };
                let v = base.clamp(0.0, 255.0) as u8;
                let i = (y * w + x) * 4;
                buf[i] = v;
                buf[i + 1] = v;
                buf[i + 2] = v;
                buf[i + 3] = 255;
            }
        }

        // Draw crisp synthetic horizontal text-line bars rotated by skew_deg.
        for row in 0..6 {
            let line_y = -60.0 + row as f64 * 24.0;
            let mut u = -80.0;
            while u <= 80.0 {
                for v in -2i32..=2 {
                    let rx = cx + u * cos - (line_y + v as f64) * sin;
                    let ry = cy + u * sin + (line_y + v as f64) * cos;
                    let ix = rx.round() as isize;
                    let iy = ry.round() as isize;
                    if ix >= 0 && iy >= 0 && (ix as usize) < w && (iy as usize) < h {
                        let i = (iy as usize * w + ix as usize) * 4;
                        buf[i] = 25;
                        buf[i + 1] = 25;
                        buf[i + 2] = 25;
                    }
                }
                u += 1.0;
            }
        }

        if with_specks {
            for (sx, sy) in [(12, 12), (24, 18), (w - 15, 20), (w - 20, h - 18), (18, h - 15)] {
                let i = (sy * w + sx) * 4;
                buf[i] = 0;
                buf[i + 1] = 0;
                buf[i + 2] = 0;
            }
        }
        buf
    }

    fn pdf_with_scan_image(w: usize, h: usize, rgba: &[u8]) -> Vec<u8> {
        let mut gray = Vec::with_capacity(w * h);
        for px in rgba.chunks_exact(4) {
            gray.push(luma_u8(px[0], px[1], px[2]));
        }
        let mut b = PdfBuilder::new();
        let img = b.add_stream(
            Object::dict([
                ("Type", Object::name("XObject")),
                ("Subtype", Object::name("Image")),
                ("Width", Object::Int(w as i64)),
                ("Height", Object::Int(h as i64)),
                ("ColorSpace", Object::name("DeviceGray")),
                ("BitsPerComponent", Object::Int(8)),
            ])
            .as_dict()
            .unwrap()
            .clone(),
            gray,
        );
        let content = b.add_stream(Dict::new(), b"q 500 0 0 500 50 150 cm /Scan0 Do Q".to_vec());
        let pages_ref = b.add(Object::Null);
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(600), Object::Int(800)])),
            ("Resources", Object::dict([("XObject", Object::dict([("Scan0", Object::Ref(img))]))])),
            ("Contents", Object::Ref(content)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        b.finish().unwrap()
    }

    #[test]
    fn estimates_skew_removes_specks_and_whitens_shadows() {
        let w = 240;
        let h = 200;
        let rgba = make_synthetic_scan_rgba(w, h, 3.5, true, true);
        let gray: Vec<u8> = rgba.chunks_exact(4).map(|p| luma_u8(p[0], p[1], p[2])).collect();
        let angle = estimate_skew_angle(&gray, w as u32, h as u32, 10.0);
        assert!(
            (angle - 3.5).abs() <= 0.8,
            "expected skew ~3.5 deg, got {angle}"
        );

        let opts = ScanCleanOptions::default();
        let (cleaned, stats) = clean_rgba_buffer(&rgba, w as u32, h as u32, &opts);
        assert!(stats.shadow_removed);
        assert!(stats.bg_whitened);
        assert!(stats.speckles_removed >= 5, "speckles removed: {}", stats.speckles_removed);
        assert!(stats.skew_angle_deg.abs() >= 2.5, "skew corrected: {}", stats.skew_angle_deg);

        // Edge pixel where shadow originally sat must now be pure paper white.
        let edge_idx = (10 * w + 5) * 4;
        assert_eq!(cleaned[edge_idx], 255);
    }

    #[test]
    fn cleans_scan_image_xobject_inside_pdf() {
        let w = 240;
        let h = 200;
        let rgba = make_synthetic_scan_rgba(w, h, 0.0, true, true);
        let doc = Document::from_bytes(pdf_with_scan_image(w, h, &rgba)).unwrap();
        let (cleaned_bytes, report) = clean_scanned_pdf(&doc, &ScanCleanOptions::default()).unwrap();
        assert_eq!(report.images_cleaned, 1);
        assert!(report.total_speckles_removed >= 5);
        let reopened = Document::from_bytes(cleaned_bytes).unwrap();
        assert_eq!(collect_pages(&reopened).unwrap().len(), 1);
    }
}
