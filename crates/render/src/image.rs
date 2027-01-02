//! Image XObject decoding: DCT (JPEG), raw samples with any bit depth, image
//! masks, soft masks and indexed palettes.

use std::collections::HashSet;

use acroforge_cos::object::{Dict, Object, Ref, Stream};
use acroforge_cos::{decode_stream, Document};

use crate::error::{Error, Result};
use crate::geom::Color;

const MAX_SPACE_DEPTH: usize = 8;
const MAX_MASK_DEPTH: usize = 4;
const MAX_RAW_PIXELS: usize = 33_554_432;

/// A decoded raster in straight (non-premultiplied) RGBA8.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub interpolate: bool,
}

impl DecodedImage {
    /// A flat colour rectangle used when an image cannot be decoded, so the
    /// page still lays out correctly instead of losing content.
    pub fn placeholder(width: u32, height: u32) -> Self {
        let w = width.clamp(1, 64);
        let h = height.clamp(1, 64);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&[0xDD, 0xDD, 0xDD, 0xFF]);
        }
        Self {
            width: w,
            height: h,
            rgba,
            interpolate: false,
        }
    }
}

/// Which family a colour space belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleSpace {
    Gray,
    Rgb,
    Cmyk,
}

impl SampleSpace {
    pub fn components(self) -> usize {
        match self {
            SampleSpace::Gray => 1,
            SampleSpace::Rgb => 3,
            SampleSpace::Cmyk => 4,
        }
    }
}

fn num(dict: &Dict, key: &str) -> i64 {
    dict.get(key).and_then(|o| o.as_i64()).unwrap_or(0)
}

/// Resolve `/ColorSpace`, expanding ICCBased to its alternate space and
/// Indexed to its base plus palette.
pub struct ResolvedSpace {
    pub space: SampleSpace,
    /// `(palette bytes, components per entry)` for Indexed spaces.
    pub palette: Option<(Vec<u8>, usize)>,
    pub hival: usize,
}

pub fn resolve_space(doc: &Document, obj: &Object) -> ResolvedSpace {
    let mut visited = HashSet::new();
    resolve_space_inner(doc, obj, 0, &mut visited)
}

fn resolve_space_inner(
    doc: &Document,
    obj: &Object,
    mut depth: usize,
    visited: &mut HashSet<Ref>,
) -> ResolvedSpace {
    let mut cur = obj.clone();
    while depth < MAX_SPACE_DEPTH {
        match &cur {
            Object::Ref(r) => {
                if !visited.insert(*r) {
                    break;
                }
                cur = doc.resolve(&cur);
                depth += 1;
            }
            Object::Name(n) => {
                return ResolvedSpace {
                    space: match n.0.as_str() {
                        "DeviceGray" | "G" | "CalGray" => SampleSpace::Gray,
                        "DeviceCMYK" | "CMYK" | "CalCMYK" => SampleSpace::Cmyk,
                        _ => SampleSpace::Rgb,
                    },
                    palette: None,
                    hival: 255,
                }
            }
            Object::Array(items) => {
                let head = items.first().and_then(|v| v.as_name()).unwrap_or("");
                match head {
                    "ICCBased" => {
                        let alt = items.get(1).map(|o| doc.resolve(o)).unwrap_or(Object::Null);
                        let n = alt
                            .get("N")
                            .and_then(|o| o.as_i64())
                            .unwrap_or(3)
                            .clamp(1, 4);
                        let space = match n {
                            1 => SampleSpace::Gray,
                            4 => SampleSpace::Cmyk,
                            _ => SampleSpace::Rgb,
                        };
                        let alt_space = alt.get("Alternate").cloned();
                        if let Some(a) = alt_space {
                            cur = a;
                            depth += 1;
                            continue;
                        }
                        return ResolvedSpace {
                            space,
                            palette: None,
                            hival: 255,
                        };
                    }
                    "Indexed" | "I" => {
                        let base = items.get(1).cloned().unwrap_or(Object::Null);
                        let hival = items
                            .get(2)
                            .map(|o| doc.resolve(o))
                            .and_then(|o| o.as_i64())
                            .unwrap_or(255)
                            .clamp(0, 65535) as usize;
                        let lookup = match items.get(3).map(|o| doc.resolve(o)) {
                            Some(Object::Str(s)) => s,
                            Some(Object::Stream(s)) => decode_stream(&s).unwrap_or_default(),
                            _ => Vec::new(),
                        };
                        let base_res = resolve_space_inner(doc, &base, depth + 1, visited);
                        return ResolvedSpace {
                            space: base_res.space,
                            palette: Some((lookup, base_res.space.components())),
                            hival,
                        };
                    }
                    "CalRGB" | "Lab" => {
                        return ResolvedSpace {
                            space: SampleSpace::Rgb,
                            palette: None,
                            hival: 255,
                        }
                    }
                    "CalGray" => {
                        return ResolvedSpace {
                            space: SampleSpace::Gray,
                            palette: None,
                            hival: 255,
                        }
                    }
                    "Separation" | "DeviceN" => {
                        return ResolvedSpace {
                            space: SampleSpace::Gray,
                            palette: None,
                            hival: 255,
                        }
                    }
                    _ => {
                        return ResolvedSpace {
                            space: SampleSpace::Rgb,
                            palette: None,
                            hival: 255,
                        }
                    }
                }
            }
            _ => break,
        }
    }
    ResolvedSpace {
        space: SampleSpace::Rgb,
        palette: None,
        hival: 255,
    }
}

fn normalize_image_stream(stream: &Stream) -> Option<Stream> {
    const ALIASES: [(&str, &str); 9] = [
        ("W", "Width"),
        ("H", "Height"),
        ("BPC", "BitsPerComponent"),
        ("CS", "ColorSpace"),
        ("F", "Filter"),
        ("DP", "DecodeParms"),
        ("IM", "ImageMask"),
        ("D", "Decode"),
        ("I", "Interpolate"),
    ];
    if !ALIASES
        .iter()
        .any(|(short, long)| stream.dict.contains_key(*short) && !stream.dict.contains_key(*long))
    {
        return None;
    }
    let mut dict = stream.dict.clone();
    for (short, long) in ALIASES {
        if !dict.contains_key(long) {
            if let Some(val) = dict.get(short).cloned() {
                dict.insert(long.to_string(), val);
            }
        }
    }
    Some(Stream::new(dict, stream.raw.clone()))
}

fn decode_map(dict: &Dict) -> Vec<f64> {
    dict.get("Decode")
        .and_then(|o| o.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_f64()).collect())
        .unwrap_or_default()
}

fn read_component(data: &[u8], bit: usize, bpc: usize) -> u32 {
    match bpc {
        8 => data.get(bit / 8).copied().unwrap_or(0) as u32,
        16 => {
            let i = bit / 8;
            ((data.get(i).copied().unwrap_or(0) as u32) << 8)
                | data.get(i + 1).copied().unwrap_or(0) as u32
        }
        _ => {
            let byte = data.get(bit / 8).copied().unwrap_or(0);
            let shift = 8 - bpc - (bit % 8);
            ((byte >> shift) & ((1u16 << bpc) - 1) as u8) as u32
        }
    }
}

/// Decode an image XObject into RGBA.
pub fn decode_image(doc: &Document, stream: &Stream) -> Result<DecodedImage> {
    let mut active = HashSet::new();
    decode_image_inner(doc, stream, 0, &mut active)
}

fn decode_mask_obj(
    doc: &Document,
    mask_obj: &Object,
    depth: usize,
    active: &mut HashSet<Ref>,
) -> Option<DecodedImage> {
    if depth >= MAX_MASK_DEPTH {
        return None;
    }
    let inserted = match mask_obj {
        Object::Ref(r) => {
            if !active.insert(*r) {
                return None;
            }
            Some(*r)
        }
        _ => None,
    };
    let res = match doc.resolve(mask_obj) {
        Object::Stream(mask_stream) => decode_image_inner(doc, &mask_stream, depth + 1, active).ok(),
        _ => None,
    };
    if let Some(r) = inserted {
        active.remove(&r);
    }
    res
}

fn decode_image_inner(
    doc: &Document,
    stream: &Stream,
    depth: usize,
    active: &mut HashSet<Ref>,
) -> Result<DecodedImage> {
    let normalized = normalize_image_stream(stream);
    let stream = normalized.as_ref().unwrap_or(stream);
    let dict = &stream.dict;
    let filters: Vec<String> = acroforge_cos::stream_filters(dict);
    let last_image_codec = filters.iter().rev().find(|f| {
        let n = acroforge_cos::filter::normalize_filter(f);
        matches!(n, "DCTDecode" | "JPXDecode" | "CCITTFaxDecode" | "JBIG2Decode")
    });

    let interpolate = dict
        .get("Interpolate")
        .and_then(|o| o.as_bool())
        .unwrap_or(false);

    let mut img = match last_image_codec.map(|s| acroforge_cos::filter::normalize_filter(s)) {
        Some("DCTDecode") => {
            let jpeg = decode_stream(stream)?;
            decode_jpeg(&jpeg, interpolate)?
        }
        Some(other) => {
            return Err(Error::UnsupportedImage(format!(
                "image codec {other} is not supported"
            )));
        }
        _ => decode_raw(doc, stream)?,
    };

    // Apply a soft mask (luminance) or an explicit stencil mask (coverage alpha).
    if let Some(smask) = dict.get("SMask") {
        if let Some(mask) = decode_mask_obj(doc, smask, depth, active) {
            apply_mask(&mut img, &mask, false);
        }
    } else if let Some(mask_obj) = dict.get("Mask") {
        if let Some(mask) = decode_mask_obj(doc, mask_obj, depth, active) {
            apply_mask(&mut img, &mask, true);
        }
    }

    img.interpolate = interpolate;
    Ok(img)
}

/// Read the Adobe APP14 color transform byte (`0` = CMYK, `1` = YCbCr, `2` = YCCK).
fn adobe_app14_transform(data: &[u8]) -> Option<u8> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos < data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        let Some(&marker) = data.get(pos) else { break };
        pos += 1;
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if pos + 2 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if len < 2 || pos + len > data.len() {
            break;
        }
        if marker == 0xEE && len >= 14 && &data[pos + 2..pos + 7] == b"Adobe" {
            return Some(data[pos + 13]);
        }
        pos += len;
    }
    None
}

fn decode_jpeg(data: &[u8], interpolate: bool) -> Result<DecodedImage> {
    let adobe_transform = adobe_app14_transform(data);
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
    let pixels = decoder
        .decode()
        .map_err(|e| Error::UnsupportedImage(format!("JPEG: {e}")))?;
    let info = decoder
        .info()
        .ok_or_else(|| Error::UnsupportedImage("JPEG: no frame info".into()))?;
    let w = info.width as u32;
    let h = info.height as u32;
    let rgba = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let mut out = Vec::with_capacity(pixels.len() / 3 * 4);
            for px in pixels.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 0xFF]);
            }
            out
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut out = Vec::with_capacity(pixels.len());
            for px in pixels.chunks_exact(4) {
                // Match jpeg-decoder 0.3 output per APP14 transform:
                // - None (non-Adobe CMYK): decoder inverts raw ink -> [255-C, 255-M, 255-Y, 255-K].
                // - Some(0) (Adobe CMYK, stored inverted): decoder outputs ink [C, M, Y, K].
                // - Some(2) (Adobe YCCK): decoder outputs [255-C, 255-M, 255-Y, K].
                let (c, m, y, k) = match adobe_transform {
                    Some(0) => (px[0], px[1], px[2], px[3]),
                    Some(2) => (255 - px[0], 255 - px[1], 255 - px[2], px[3]),
                    _ => (255 - px[0], 255 - px[1], 255 - px[2], 255 - px[3]),
                };
                let color = Color::from_cmyk(
                    c as f32 / 255.0,
                    m as f32 / 255.0,
                    y as f32 / 255.0,
                    k as f32 / 255.0,
                );
                out.extend_from_slice(&color.to_rgba8());
            }
            out
        }
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity(pixels.len() * 4);
            for &g in &pixels {
                out.extend_from_slice(&[g, g, g, 0xFF]);
            }
            out
        }
        jpeg_decoder::PixelFormat::L16 => {
            let mut out = Vec::with_capacity(pixels.len() * 2);
            for px in pixels.chunks_exact(2) {
                let g = px[0];
                out.extend_from_slice(&[g, g, g, 0xFF]);
            }
            out
        }
    };
    Ok(DecodedImage {
        width: w,
        height: h,
        rgba,
        interpolate,
    })
}

fn decode_raw(doc: &Document, stream: &Stream) -> Result<DecodedImage> {
    let normalized = normalize_image_stream(stream);
    let stream = normalized.as_ref().unwrap_or(stream);
    let dict = &stream.dict;
    let width = num(dict, "Width").clamp(0, 200_000) as u32;
    let height = num(dict, "Height").clamp(0, 200_000) as u32;
    if width == 0 || height == 0 {
        return Err(Error::UnsupportedImage("image has zero dimensions".into()));
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| Error::UnsupportedImage("image dimensions overflow".into()))?;
    if pixel_count > MAX_RAW_PIXELS {
        return Err(Error::UnsupportedImage(format!(
            "image dimensions {width}x{height} exceed pixel limit"
        )));
    }
    let rgba_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| Error::UnsupportedImage("image buffer size overflow".into()))?;
    let data = decode_stream(stream)?;

    // A stencil mask paints with the current fill colour; expose it as an
    // opaque white/transparent raster and let the caller tint it.
    let is_mask = dict
        .get("ImageMask")
        .and_then(|o| o.as_bool())
        .unwrap_or(false);
    let mut bpc = if is_mask {
        1
    } else {
        num(dict, "BitsPerComponent").clamp(1, 16) as usize
    };
    if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        bpc = 8;
    }

    let space = if is_mask {
        ResolvedSpace {
            space: SampleSpace::Gray,
            palette: None,
            hival: 255,
        }
    } else {
        match dict.get("ColorSpace") {
            Some(o) => resolve_space(doc, o),
            None => ResolvedSpace {
                space: SampleSpace::Gray,
                palette: None,
                hival: 255,
            },
        }
    };

    let comps = if is_mask || space.palette.is_some() {
        1
    } else {
        space.space.components()
    };
    let row_bits = comps
        .checked_mul(bpc)
        .and_then(|v| v.checked_mul(width as usize))
        .ok_or_else(|| Error::UnsupportedImage("image row stride overflow".into()))?;
    let row_bytes = row_bits
        .checked_add(7)
        .map(|v| v / 8)
        .ok_or_else(|| Error::UnsupportedImage("image row stride overflow".into()))?;
    let _needed = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| Error::UnsupportedImage("image byte size overflow".into()))?;

    let max_val = ((1u32 << bpc.min(16)) - 1) as f64;
    let dec = decode_map(dict);
    let map = |raw: u32, i: usize| -> f64 {
        let mut v = raw as f64 / max_val;
        if !dec.is_empty() {
            let lo = dec.get(i * 2).copied().unwrap_or(0.0);
            let hi = dec.get(i * 2 + 1).copied().unwrap_or(1.0);
            v = lo + v * (hi - lo);
        }
        v.clamp(0.0, 1.0)
    };

    let mut rgba = Vec::with_capacity(rgba_len);
    for y in 0..height as usize {
        let row_start = y * row_bytes;
        for x in 0..width as usize {
            let mut raw = [0u32; 4];
            for (ci, slot) in raw.iter_mut().enumerate().take(comps) {
                let bit = row_start * 8 + (x * comps + ci) * bpc;
                *slot = read_component(&data, bit, bpc);
            }

            if is_mask {
                // ISO 32000-1 §8.9.6.2: with default /Decode [0 1], sample 0
                // paints and sample 1 is transparent; /Decode [1 0] inverts.
                let v = map(raw[0], 0);
                let a = ((1.0 - v) * 255.0).round() as u8;
                rgba.extend_from_slice(&[255, 255, 255, a]);
                continue;
            }

            if let Some((pal, pal_comps)) = &space.palette {
                let idx = (raw[0] as usize).min(space.hival);
                let start = if *pal_comps > 0 && !pal.is_empty() {
                    idx.min((pal.len() / *pal_comps).saturating_sub(1)) * *pal_comps
                } else {
                    0
                };
                let mut parts = [0f64; 4];
                for i in 0..(*pal_comps).min(4) {
                    parts[i] = pal.get(start + i).copied().unwrap_or(0) as f64 / 255.0;
                }
                rgba.extend_from_slice(&space_to_rgba(space.space, &parts));
                continue;
            }

            let parts = [
                map(raw[0], 0),
                map(raw[1], 1),
                map(raw[2], 2),
                map(raw[3], 3),
            ];
            rgba.extend_from_slice(&space_to_rgba(space.space, &parts));
        }
    }

    Ok(DecodedImage {
        width,
        height,
        rgba,
        interpolate: false,
    })
}

fn space_to_rgba(space: SampleSpace, p: &[f64; 4]) -> [u8; 4] {
    let to8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    match space {
        SampleSpace::Gray => [to8(p[0]), to8(p[0]), to8(p[0]), 0xFF],
        SampleSpace::Rgb => [to8(p[0]), to8(p[1]), to8(p[2]), 0xFF],
        SampleSpace::Cmyk => {
            Color::from_cmyk(p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32).to_rgba8()
        }
    }
}

/// Multiply the destination alpha by either the mask's luminance (`/SMask`)
/// or its stencil coverage alpha (`/Mask`).
fn apply_mask(dest: &mut DecodedImage, mask: &DecodedImage, use_alpha: bool) {
    if mask.width == 0 || mask.height == 0 {
        return;
    }
    let ch = if use_alpha { 3 } else { 0 };
    for y in 0..dest.height as usize {
        // Nearest-neighbour scaling keeps mismatched mask sizes sane.
        let my = (y * mask.height as usize / dest.height.max(1) as usize)
            .min(mask.height as usize - 1);
        for x in 0..dest.width as usize {
            let mx = (x * mask.width as usize / dest.width.max(1) as usize)
                .min(mask.width as usize - 1);
            let mi = (my * mask.width as usize + mx) * 4;
            let di = (y * dest.width as usize + x) * 4;
            if mi + 3 >= mask.rgba.len() || di + 3 >= dest.rgba.len() {
                continue;
            }
            let m = mask.rgba[mi + ch] as u32;
            let a = dest.rgba[di + 3] as u32;
            dest.rgba[di + 3] = ((a * m) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_bit_depths() {
        // 1-bit: 0b10100000 -> samples 1,0,1
        let data = [0b1010_0000u8];
        assert_eq!(read_component(&data, 0, 1), 1);
        assert_eq!(read_component(&data, 1, 1), 0);
        assert_eq!(read_component(&data, 2, 1), 1);
        // 4-bit
        let data = [0xAB];
        assert_eq!(read_component(&data, 0, 4), 0xA);
        assert_eq!(read_component(&data, 4, 4), 0xB);
        // 8-bit and 16-bit
        assert_eq!(read_component(&[0x7F], 0, 8), 0x7F);
        assert_eq!(read_component(&[0x12, 0x34], 0, 16), 0x1234);
    }

    #[test]
    fn cmyk_conversion_is_black_safe() {
        let px = space_to_rgba(SampleSpace::Cmyk, &[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(px, [255, 255, 255, 255]);
        let px = space_to_rgba(SampleSpace::Cmyk, &[1.0, 1.0, 1.0, 1.0]);
        assert_eq!(px, [0, 0, 0, 255]);
        let px = space_to_rgba(SampleSpace::Cmyk, &[0.0, 0.0, 0.0, 1.0]);
        assert_eq!(px, [0, 0, 0, 255]);
        let px = space_to_rgba(SampleSpace::Cmyk, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(px, [0, 255, 255, 255]);
    }

    #[test]
    fn placeholder_is_opaque() {
        let img = DecodedImage::placeholder(4, 4);
        assert_eq!(img.rgba.len(), 64);
        assert!(img.rgba.chunks_exact(4).all(|p| p[3] == 255));
    }

    fn empty_doc() -> Document {
        let mut b = acroforge_cos::PdfBuilder::new();
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(Vec::new())),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        Document::from_bytes(b.finish().unwrap()).unwrap()
    }

    #[test]
    fn indexed_raw_and_inline_keys_decode_one_byte_per_pixel() {
        let doc = empty_doc();
        let mut d = Dict::new();
        d.insert("W".into(), Object::Int(2));
        d.insert("H".into(), Object::Int(1));
        d.insert("BPC".into(), Object::Int(8));
        d.insert(
            "CS".into(),
            Object::Array(vec![
                Object::name("I"),
                Object::name("RGB"),
                Object::Int(1),
                Object::Str(vec![255, 0, 0, 0, 0, 255]),
            ]),
        );
        let stream = Stream::new(d, vec![0, 1]);
        let img = decode_image(&doc, &stream).unwrap();
        assert_eq!(&img.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&img.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn image_mask_decode_arrays_invert_alpha_and_mask_uses_alpha() {
        let doc = empty_doc();
        let make_mask = |dec: [i64; 2]| {
            let mut d = Dict::new();
            d.insert("Width".into(), Object::Int(2));
            d.insert("Height".into(), Object::Int(1));
            d.insert("ImageMask".into(), Object::Bool(true));
            d.insert(
                "Decode".into(),
                Object::Array(vec![Object::Int(dec[0]), Object::Int(dec[1])]),
            );
            Stream::new(d, vec![0b0100_0000])
        };
        let m01 = decode_image(&doc, &make_mask([0, 1])).unwrap();
        let m10 = decode_image(&doc, &make_mask([1, 0])).unwrap();
        // Default /Decode [0 1]: sample 0 paints (255), sample 1 is transparent (0).
        assert_eq!(m01.rgba[3], 255);
        assert_eq!(m01.rgba[7], 0);
        // Inverted /Decode [1 0]: sample 0 is transparent (0), sample 1 paints (255).
        assert_eq!(m10.rgba[3], 0);
        assert_eq!(m10.rgba[7], 255);

        let mut base = Dict::new();
        base.insert("Width".into(), Object::Int(2));
        base.insert("Height".into(), Object::Int(1));
        base.insert("BitsPerComponent".into(), Object::Int(8));
        base.insert("ColorSpace".into(), Object::name("DeviceGray"));
        base.insert("Mask".into(), Object::Stream(make_mask([0, 1])));
        let masked = decode_image(&doc, &Stream::new(base, vec![128, 128])).unwrap();
        assert_eq!(masked.rgba[3], 255);
        assert_eq!(masked.rgba[7], 0);
    }

    #[test]
    fn guards_cyclic_space_masks_and_huge_raw_images() {
        let mut b = acroforge_cos::PdfBuilder::new();
        let cyc_cs = b.add(Object::Array(Vec::new()));
        b.set(
            cyc_cs,
            Object::Array(vec![
                Object::name("Indexed"),
                Object::Ref(cyc_cs),
                Object::Int(0),
                Object::Str(vec![0, 0, 0]),
            ]),
        );
        let cyc_img = b.add(Object::Null);
        let mut idict = Dict::new();
        idict.insert("Width".into(), Object::Int(1));
        idict.insert("Height".into(), Object::Int(1));
        idict.insert("BitsPerComponent".into(), Object::Int(8));
        idict.insert("ColorSpace".into(), Object::name("DeviceGray"));
        idict.insert("SMask".into(), Object::Ref(cyc_img));
        b.set(cyc_img, Object::Stream(Stream::new(idict, vec![200])));
        let pages = b.add(Object::dict([
            ("Type", Object::name("Pages")),
            ("Kids", Object::Array(Vec::new())),
            ("Count", Object::Int(0)),
        ]));
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages)),
        ]));
        b.root = Some(root);
        let doc = Document::from_bytes(b.finish().unwrap()).unwrap();
        let _ = resolve_space(&doc, &Object::Ref(cyc_cs));
        let Object::Stream(s) = doc.get_ref(cyc_img).unwrap() else {
            panic!("expected stream");
        };
        assert!(decode_image(&doc, &s).is_ok());

        let mut huge = Dict::new();
        huge.insert("Width".into(), Object::Int(200_000));
        huge.insert("Height".into(), Object::Int(200_000));
        huge.insert("BitsPerComponent".into(), Object::Int(8));
        huge.insert("ColorSpace".into(), Object::name("DeviceGray"));
        assert!(decode_image(&doc, &Stream::new(huge, Vec::new())).is_err());
    }

    fn make_cmyk_jpeg(samples: [u8; 4], adobe_transform: Option<u8>) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(t) = adobe_transform {
            out.extend_from_slice(&[0xFF, 0xEE, 0x00, 0x0E]);
            out.extend_from_slice(b"Adobe");
            out.extend_from_slice(&[0x00, 0x64, 0x00, 0x00, 0x00, 0x00, t]);
        }
        // Quant table 0: DC=8 cancels the 8x8 DCT factor of 8 for constant blocks.
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00, 8]);
        out.extend(std::iter::repeat_n(1u8, 63));
        // SOF0: 1x1, 4 components (8-bit, 1x1 sampling, quant table 0).
        out.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x14, 0x08, 0x00, 0x01, 0x00, 0x01, 0x04,
            0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0x04, 0x11, 0x00,
        ]);
        // DC Huffman table 0: len1->cat0 (0), len2->cat7 (10), len3->cat8 (110).
        out.extend_from_slice(&[
            0xFF, 0xC4, 0x00, 0x16, 0x00,
            1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x00, 0x07, 0x08,
        ]);
        // AC Huffman table 0: len1->EOB (0).
        out.extend_from_slice(&[
            0xFF, 0xC4, 0x00, 0x14, 0x10,
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x00,
        ]);
        // SOS: 4 components, DC/AC table 0.
        out.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x0E, 0x04,
            0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x04, 0x00,
            0x00, 0x3F, 0x00,
        ]);
        let mut bits = Vec::new();
        for s in samples {
            match s {
                0 => {
                    // d = -128 -> cat 8 (110), bits = 01111111, EOB (0).
                    bits.extend_from_slice(&[1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 0]);
                }
                255 => {
                    // d = +127 -> cat 7 (10), bits = 1111111, EOB (0).
                    bits.extend_from_slice(&[1, 0, 1, 1, 1, 1, 1, 1, 1, 0]);
                }
                128 => {
                    // d = 0 -> cat 0 (0), EOB (0).
                    bits.extend_from_slice(&[0, 0]);
                }
                other => panic!("unsupported test sample {other}"),
            }
        }
        while bits.len() % 8 != 0 {
            bits.push(1);
        }
        for chunk in bits.chunks_exact(8) {
            let mut b = 0u8;
            for (idx, bit) in chunk.iter().enumerate() {
                b |= bit << (7 - idx);
            }
            out.push(b);
            if b == 0xFF {
                out.push(0x00);
            }
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn decode_jpeg_handles_cmyk_white_black_and_cyan() {
        // Non-Adobe CMYK (no APP14): samples are raw ink [C, M, Y, K].
        let white = decode_jpeg(&make_cmyk_jpeg([0, 0, 0, 0], None), false).unwrap();
        let black = decode_jpeg(&make_cmyk_jpeg([0, 0, 0, 255], None), false).unwrap();
        let cyan = decode_jpeg(&make_cmyk_jpeg([255, 0, 0, 0], None), false).unwrap();
        assert_eq!(&white.rgba[0..4], &[255, 255, 255, 255]);
        assert_eq!(&black.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&cyan.rgba[0..4], &[0, 255, 255, 255]);

        // Adobe CMYK (APP14 transform=0): samples are stored inverted [255-C, 255-M, 255-Y, 255-K].
        let a_white = decode_jpeg(&make_cmyk_jpeg([255, 255, 255, 255], Some(0)), false).unwrap();
        let a_black = decode_jpeg(&make_cmyk_jpeg([255, 255, 255, 0], Some(0)), false).unwrap();
        let a_cyan = decode_jpeg(&make_cmyk_jpeg([0, 255, 255, 255], Some(0)), false).unwrap();
        assert_eq!(&a_white.rgba[0..4], &[255, 255, 255, 255]);
        assert_eq!(&a_black.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&a_cyan.rgba[0..4], &[0, 255, 255, 255]);

        // Adobe YCCK (APP14 transform=2) white: Y=255, Cb=128, Cr=128, K_inv=255; black: K_inv=0.
        let y_white = decode_jpeg(&make_cmyk_jpeg([255, 128, 128, 255], Some(2)), false).unwrap();
        let y_black = decode_jpeg(&make_cmyk_jpeg([255, 128, 128, 0], Some(2)), false).unwrap();
        assert_eq!(&y_white.rgba[0..4], &[255, 255, 255, 255]);
        assert_eq!(&y_black.rgba[0..4], &[0, 0, 0, 255]);
    }
}
