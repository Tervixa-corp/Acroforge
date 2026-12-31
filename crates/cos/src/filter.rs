//! Stream filters: Flate, LZW, ASCIIHex, ASCII85, RunLength, plus PNG/TIFF
//! predictors. Implemented against ISO 32000-1 §7.4.

use flate2::read::ZlibDecoder;
use std::io::Read;

use crate::error::{Error, Result};

/// Names of the standard filters, with abbreviations normalised.
pub fn normalize_filter(name: &str) -> &str {
    match name {
        "Fl" => "FlateDecode",
        "LZW" => "LZWDecode",
        "AHx" => "ASCIIHexDecode",
        "A85" => "ASCII85Decode",
        "RL" => "RunLengthDecode",
        "CCF" => "CCITTFaxDecode",
        "DCT" => "DCTDecode",
        "JPX" => "JPXDecode",
        other => other,
    }
}

/// Filters that produce raster image samples rather than PDF data. These are
/// passed through untouched for the image decoder to handle.
pub fn is_image_codec(name: &str) -> bool {
    matches!(
        normalize_filter(name),
        "DCTDecode" | "JPXDecode" | "CCITTFaxDecode" | "JBIG2Decode"
    )
}

/// Apply a single filter to `data`.
///
/// `parms` carries the /DecodeParms dictionary for this filter.
pub fn apply_filter(name: &str, data: &[u8], parms: Option<&DecodeParms>) -> Result<Vec<u8>> {
    let name = normalize_filter(name);
    match name {
        "FlateDecode" => {
            let out = inflate(data)?;
            Ok(unpredict(out, parms)?)
        }
        "LZWDecode" => {
            let early = parms.and_then(|p| p.early_change).unwrap_or(1) as u8;
            let out = lzw_decode(data, early)?;
            Ok(unpredict(out, parms)?)
        }
        "ASCIIHexDecode" => ascii_hex_decode(data),
        "ASCII85Decode" => ascii85_decode(data),
        "RunLengthDecode" => run_length_decode(data),
        "Crypt" => Ok(data.to_vec()),
        other => Err(Error::UnsupportedFilter(other.to_string())),
    }
}

/// Decoding parameters relevant to predictors.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeParms {
    pub predictor: i64,
    pub colors: i64,
    pub bits_per_component: i64,
    pub columns: i64,
    pub early_change: Option<i64>,
}

impl DecodeParms {
    fn normalized(&self) -> (usize, usize, usize) {
        let colors = if self.colors > 0 { self.colors as usize } else { 1 };
        let bpc = if self.bits_per_component > 0 {
            self.bits_per_component as usize
        } else {
            8
        };
        let columns = if self.columns > 0 { self.columns as usize } else { 1 };
        (colors, bpc, columns)
    }
}

fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    // Tolerate trailing garbage and truncated streams, which are common in the
    // wild. A short read is still useful output.
    let mut out = Vec::new();
    let mut decoder = ZlibDecoder::new(data);
    match decoder.read_to_end(&mut out) {
        Ok(_) => Ok(out),
        Err(_) if !out.is_empty() => Ok(out),
        Err(e) => Err(Error::Filter(format!("flate: {e}"))),
    }
}

fn unpredictable_len(bpp: usize, columns: usize) -> usize {
    (bpp * columns + 7) / 8
}

/// Reverse PNG and TIFF predictors.
fn unpredict(data: Vec<u8>, parms: Option<&DecodeParms>) -> Result<Vec<u8>> {
    let Some(p) = parms else {
        return Ok(data);
    };
    if p.predictor <= 1 {
        return Ok(data);
    }
    let (colors, bpc, columns) = p.normalized();
    let bpp_bits = colors * bpc;
    let bpp = ((bpp_bits + 7) / 8).max(1);
    let row_len = unpredictable_len(bpp_bits, columns);

    if p.predictor == 2 {
        // TIFF predictor: horizontal differencing, only defined for 8-bit
        // samples in practice.
        if bpc != 8 {
            return Ok(data);
        }
        let mut out = data;
        let stride = bpp;
        let mut i = 0;
        while i + row_len <= out.len() {
            for x in stride..row_len {
                out[i + x] = out[i + x].wrapping_add(out[i + x - stride]);
            }
            i += row_len;
        }
        return Ok(out);
    }

    // PNG predictors: each row is prefixed by a filter-type byte.
    let stride = row_len + 1;
    let rows = data.len() / stride;
    let mut out = Vec::with_capacity(rows * row_len);
    let mut prev: Vec<u8> = vec![0; row_len];
    for r in 0..rows {
        let base = r * stride;
        let ft = data[base];
        let line = &data[base + 1..base + 1 + row_len];
        let mut cur = line.to_vec();
        match ft {
            0 => {}
            1 => {
                for x in bpp..row_len {
                    cur[x] = cur[x].wrapping_add(cur[x - bpp]);
                }
            }
            2 => {
                for x in 0..row_len {
                    cur[x] = cur[x].wrapping_add(prev[x]);
                }
            }
            3 => {
                for x in 0..row_len {
                    let left = if x >= bpp { cur[x - bpp] as u16 } else { 0 };
                    let up = prev[x] as u16;
                    cur[x] = cur[x].wrapping_add(((left + up) / 2) as u8);
                }
            }
            4 => {
                for x in 0..row_len {
                    let a = if x >= bpp { cur[x - bpp] as i32 } else { 0 };
                    let b = prev[x] as i32;
                    let c = if x >= bpp { prev[x - bpp] as i32 } else { 0 };
                    let p = a + b - c;
                    let pa = (p - a).abs();
                    let pb = (p - b).abs();
                    let pc = (p - c).abs();
                    let pred = if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    };
                    cur[x] = cur[x].wrapping_add(pred as u8);
                }
            }
            _ => return Err(Error::Filter(format!("bad PNG predictor {ft}"))),
        }
        out.extend_from_slice(&cur);
        prev = cur;
    }
    Ok(out)
}

fn ascii_hex_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut hi: Option<u8> = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        let v = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            b' ' | b'\n' | b'\r' | b'\t' | 0x0c | 0x00 => continue,
            _ => return Err(Error::Filter(format!("bad hex digit {b:#x}"))),
        };
        match hi.take() {
            None => hi = Some(v),
            Some(h) => out.push((h << 4) | v),
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    Ok(out)
}

fn ascii85_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut group = [0u8; 5];
    let mut n = 0usize;
    let mut iter = data.iter().copied().peekable();
    // Optional `<~` prefix.
    if data.starts_with(b"<~") {
        iter.next();
        iter.next();
    }
    for b in iter {
        match b {
            b'~' => break,
            b'z' if n == 0 => {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            b' ' | b'\n' | b'\r' | b'\t' | 0x0c | 0x00 => continue,
            b'!'..=b'u' => {
                group[n] = b - b'!';
                n += 1;
                if n == 5 {
                    let mut v: u32 = 0;
                    for g in group {
                        v = v.wrapping_mul(85).wrapping_add(g as u32);
                    }
                    out.extend_from_slice(&v.to_be_bytes());
                    n = 0;
                }
            }
            _ => return Err(Error::Filter(format!("bad ASCII85 byte {b:#x}"))),
        }
    }
    if n > 0 {
        if n == 1 {
            return Err(Error::Filter("dangling ASCII85 group".into()));
        }
        for slot in group.iter_mut().skip(n) {
            *slot = 84;
        }
        let mut v: u32 = 0;
        for g in group {
            v = v.wrapping_mul(85).wrapping_add(g as u32);
        }
        let bytes = v.to_be_bytes();
        out.extend_from_slice(&bytes[..n - 1]);
    }
    Ok(out)
}

fn run_length_decode(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 2);
    let mut i = 0;
    while i < data.len() {
        let len = data[i];
        i += 1;
        if len == 128 {
            break;
        }
        if len < 128 {
            let count = len as usize + 1;
            let end = (i + count).min(data.len());
            out.extend_from_slice(&data[i..end]);
            i = end;
        } else {
            if i >= data.len() {
                break;
            }
            let count = 257 - len as usize;
            out.extend(std::iter::repeat(data[i]).take(count));
            i += 1;
        }
    }
    Ok(out)
}

/// LZW as specified in ISO 32000-1 §7.4.4 (variable code width, 258 clear code).
fn lzw_decode(data: &[u8], early_change: u8) -> Result<Vec<u8>> {
    const CLEAR: u32 = 256;
    const EOD: u32 = 257;

    let mut out: Vec<u8> = Vec::with_capacity(data.len() * 3);
    let mut table: Vec<Vec<u8>> = Vec::with_capacity(4096);
    let reset = |t: &mut Vec<Vec<u8>>| {
        t.clear();
        for b in 0..256u32 {
            t.push(vec![b as u8]);
        }
        t.push(Vec::new()); // 256 clear
        t.push(Vec::new()); // 257 eod
    };
    reset(&mut table);

    let mut width = 9u32;
    let mut prev: Option<Vec<u8>> = None;
    let mut bitbuf: u64 = 0;
    let mut bits: u32 = 0;
    let mut pos = 0usize;

    loop {
        while bits < width {
            if pos >= data.len() {
                return Ok(out);
            }
            bitbuf = (bitbuf << 8) | data[pos] as u64;
            bits += 8;
            pos += 1;
        }
        let code = ((bitbuf >> (bits - width)) & ((1u64 << width) - 1)) as u32;
        bits -= width;

        if code == CLEAR {
            reset(&mut table);
            width = 9;
            prev = None;
            continue;
        }
        if code == EOD {
            break;
        }

        let entry = if (code as usize) < table.len() {
            table[code as usize].clone()
        } else if let Some(p) = &prev {
            if code as usize == table.len() {
                let mut e = p.clone();
                e.push(p[0]);
                e
            } else {
                return Err(Error::Filter("LZW code out of range".into()));
            }
        } else {
            return Err(Error::Filter("LZW code out of range".into()));
        };

        out.extend_from_slice(&entry);
        if let Some(p) = prev.take() {
            if table.len() < 4096 {
                let mut e = p;
                e.push(entry[0]);
                table.push(e);
            }
        }
        prev = Some(entry);

        let limit = table.len() as u32 + early_change as u32;
        if limit >= (1 << width) && width < 12 {
            width += 1;
        }
        let _ = (1u64 << width) - 1;
    }
    Ok(out)
}
