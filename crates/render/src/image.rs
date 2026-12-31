//! Image XObject decoding: DCT (JPEG), raw samples with any bit depth, image
//! masks, soft masks and indexed palettes.

use acroforge_cos::object::{Dict, Object, Stream};
use acroforge_cos::{decode_stream, Document};

use crate::error::{Error, Result};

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
    let mut cur = obj.clone();
    for _ in 0..8 {
        match &cur {
            Object::Ref(_) => cur = doc.resolve(&cur),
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
                        let base_res = resolve_space(doc, &base);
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

    let mut img = match last_image_codec.map(|s| s.as_str()) {
        Some("DCTDecode") | Some("DCT") => {
            let jpeg = decode_stream(stream)?;
            decode_jpeg(&jpeg, interpolate)?
        }
        Some(other) => {
            let _ = other;
            return Err(Error::UnsupportedImage(format!(
                "image codec {other} is not supported"
            )));
        }
        _ => decode_raw(doc, stream)?,
    };

    // Apply a soft mask, which carries per-pixel alpha.
    if let Some(smask) = dict.get("SMask") {
        if let Object::Stream(mask_stream) = doc.resolve(smask) {
            if let Ok(mask) = decode_image(doc, &mask_stream) {
                apply_soft_mask(&mut img, &mask, dict.get("SMaskInData").is_some());
            }
        }
    } else if let Some(mask_obj) = dict.get("Mask") {
        // Explicit 1-bit stencil mask given as a stream.
        if let Object::Stream(mask_stream) = doc.resolve(mask_obj) {
            if let Ok(mask) = decode_image(doc, &mask_stream) {
                apply_soft_mask(&mut img, &mask, false);
            }
        }
    }

    img.interpolate = interpolate;
    Ok(img)
}

fn decode_jpeg(data: &[u8], interpolate: bool) -> Result<DecodedImage> {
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
                // Adobe CMYK JPEGs are stored inverted.
                let c = 255 - px[0];
                let m = 255 - px[1];
                let y = 255 - px[2];
                let k = 255 - px[3];
                let c = c as u32 * k as u32 / 255;
                let m = m as u32 * k as u32 / 255;
                let y = y as u32 * k as u32 / 255;
                out.extend_from_slice(&[(255 - c) as u8, (255 - m) as u8, (255 - y) as u8, 0xFF]);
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
    let dict = &stream.dict;
    let width = num(dict, "Width").clamp(0, 200_000) as u32;
    let height = num(dict, "Height").clamp(0, 200_000) as u32;
    if width == 0 || height == 0 {
        return Err(Error::UnsupportedImage("image has zero dimensions".into()));
    }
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

    let comps = if is_mask {
        1
    } else {
        space.space.components()
    };
    let row_bits = comps * bpc * width as usize;
    let row_bytes = (row_bits + 7) / 8;
    let needed = row_bytes * height as usize;
    if data.len() < needed {
        // Truncated streams still render the rows that arrived.
    }

    let max_val = ((1u32 << bpc.min(16)) - 1) as f64;
    let dec = if is_mask {
        vec![0.0, 1.0]
    } else {
        decode_map(dict)
    };
    let map = |raw: u32, i: usize| -> f64 {
        let mut v = raw as f64 / max_val;
        if !dec.is_empty() {
            let lo = dec.get(i * 2).copied().unwrap_or(0.0);
            let hi = dec.get(i * 2 + 1).copied().unwrap_or(1.0);
            v = lo + v * (hi - lo);
        }
        v.clamp(0.0, 1.0)
    };

    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height as usize {
        let row_start = y * row_bytes;
        for x in 0..width as usize {
            let mut raw = [0u32; 4];
            for (ci, slot) in raw.iter_mut().enumerate().take(comps) {
                let bit = row_start * 8 + (x * comps + ci) * bpc;
                *slot = read_component(&data, bit, bpc);
            }

            if is_mask {
                // /Decode [0 1] means sample 1 paints; [1 0] inverts. Emit a
                // white pixel where paint occurs and transparent elsewhere.
                let v = map(raw[0], 0);
                let a = (v * 255.0) as u8;
                rgba.extend_from_slice(&[255, 255, 255, a]);
                continue;
            }

            if let Some((pal, pal_comps)) = &space.palette {
                let idx = raw[0] as usize;
                let start = (idx * pal_comps).min(pal.len().saturating_sub(1));
                let mut parts = [0f64; 4];
                for i in 0..*pal_comps {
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
            let k = p[3];
            let c = p[0] * k;
            let m = p[1] * k;
            let y = p[2] * k;
            [to8(1.0 - c), to8(1.0 - m), to8(1.0 - y), 0xFF]
        }
    }
}

/// Multiply the destination alpha by the mask's luminance.
fn apply_soft_mask(dest: &mut DecodedImage, mask: &DecodedImage, _in_data: bool) {
    if mask.width == 0 || mask.height == 0 {
        return;
    }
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
            let m = mask.rgba[mi] as u32;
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
    }

    #[test]
    fn placeholder_is_opaque() {
        let img = DecodedImage::placeholder(4, 4);
        assert_eq!(img.rgba.len(), 64);
        assert!(img.rgba.chunks_exact(4).all(|p| p[3] == 255));
    }
}
