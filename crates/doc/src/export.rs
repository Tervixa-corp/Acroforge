//! Exporting pages and text out of a document.
//!
//! Rasterising goes through [`Session::render`], so an exported image includes
//! annotations exactly as the canvas shows them. Text export reuses the same
//! positioned-text layer as search, so what you copy is what you can find.

use std::path::{Path, PathBuf};

use acroforge_cos::{Error, Result};

use crate::search::items_to_text;
use crate::session::Session;

/// Image format for page export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Png,
    Jpeg,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Png => "png",
            ExportFormat::Jpeg => "jpg",
        }
    }

    /// Guess the format from a path's extension.
    pub fn from_path(path: &Path) -> Option<ExportFormat> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "png" => Some(ExportFormat::Png),
            "jpg" | "jpeg" => Some(ExportFormat::Jpeg),
            _ => None,
        }
    }
}

/// Largest pixel dimension an export will produce, so a 3000 % zoom does not
/// allocate a gigabyte by accident.
const MAX_EXPORT_DIMENSION: u32 = 12_000;

/// Render one page to an image file.
pub fn page_image(
    session: &Session,
    index: usize,
    scale: f64,
    format: ExportFormat,
    path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let pixmap = session.render(index, scale.clamp(0.05, 40.0), MAX_EXPORT_DIMENSION)?;
    write_image(&pixmap, format, &path)?;
    Ok(path)
}

/// Render one page and write it, choosing the format from the extension.
pub fn export_page(
    session: &Session,
    index: usize,
    scale: f64,
    path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let format = ExportFormat::from_path(&path).unwrap_or(ExportFormat::Png);
    page_image(session, index, scale, format, path)
}

/// Render every page into `directory`, returning the files written.
///
/// Files are named `page-0001.png` so that a lexicographic sort is also the
/// document order, which is what every "export all pages" workflow expects.
pub fn export_all(
    session: &Session,
    directory: impl AsRef<Path>,
    scale: f64,
    format: ExportFormat,
) -> Result<Vec<PathBuf>> {
    let directory = directory.as_ref();
    std::fs::create_dir_all(directory)
        .map_err(|e| Error::Filter(format!("cannot create {}: {e}", directory.display())))?;

    let mut written = Vec::with_capacity(session.page_count());
    for i in 0..session.page_count() {
        let name = format!("page-{:04}.{}", i + 1, format.extension());
        let path = directory.join(name);
        page_image(session, i, scale, format, &path)?;
        written.push(path);
    }
    Ok(written)
}

fn write_image(pixmap: &tiny_skia::Pixmap, format: ExportFormat, path: &Path) -> Result<()> {
    match format {
        ExportFormat::Png => {
            let data = pixmap
                .encode_png()
                .map_err(|e| Error::Filter(format!("PNG encode failed: {e}")))?;
            std::fs::write(path, data)
                .map_err(|e| Error::Filter(format!("cannot write {}: {e}", path.display())))?;
        }
        ExportFormat::Jpeg => {
            write_jpeg(pixmap, 88, path)?;
        }
    }
    Ok(())
}

/// Write a `tiny-skia` surface as baseline JPEG.
///
/// `tiny-skia` stores *premultiplied* RGBA with an alpha channel; JPEG has
/// neither, so each pixel is un-premultiplied onto white.
fn write_jpeg(pixmap: &tiny_skia::Pixmap, quality: u8, path: &Path) -> Result<()> {
    let width = u16::try_from(pixmap.width())
        .map_err(|_| Error::Filter("page is too wide for JPEG".into()))?;
    let height = u16::try_from(pixmap.height())
        .map_err(|_| Error::Filter("page is too tall for JPEG".into()))?;

    let mut rgb = Vec::with_capacity(pixmap.width() as usize * pixmap.height() as usize * 3);
    for pixel in pixmap.pixels() {
        let d = pixel.demultiply();
        // Composite over white, matching what the viewer shows.
        let a = d.alpha() as u32;
        let blend = |c: u8| -> u8 {
            let c = c as u32;
            ((c * a + 255 * (255 - a)) / 255).min(255) as u8
        };
        rgb.push(blend(d.red()));
        rgb.push(blend(d.green()));
        rgb.push(blend(d.blue()));
    }

    let file = std::fs::File::create(path)
        .map_err(|e| Error::Filter(format!("cannot create {}: {e}", path.display())))?;
    let writer = std::io::BufWriter::new(file);
    let encoder = jpeg_encoder::Encoder::new(writer, quality.clamp(1, 100));
    encoder
        .encode(&rgb, width, height, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| Error::Filter(format!("JPEG encode failed: {e}")))?;
    Ok(())
}

/// Plain text of the whole document.
pub fn document_text(session: &Session) -> Result<String> {
    session.all_text()
}

/// Plain text of one page.
pub fn page_text(session: &Session, index: usize) -> Result<String> {
    session
        .page_text(index)
        .map(|items| items_to_text(&items))
}

/// A self-contained HTML rendering: one section per page, text preserved.
///
/// This is a text reflow, not a faithful layout — heading detection is based on
/// the font size relative to the page median, which is what makes the output
/// readable rather than a wall of identical spans.
pub fn document_html(session: &Session, title: &str) -> Result<String> {
    let mut out = String::with_capacity(4096);
    out.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str("<title>");
    out.push_str(&escape_html(title));
    out.push_str("</title>\n<style>\n");
    out.push_str(
        ":root{color-scheme:light dark}\
         body{font:16px/1.6 -apple-system,Segoe UI,Roboto,sans-serif;max-width:46rem;\
         margin:0 auto;padding:2rem 1.25rem;background:#fff;color:#111}\
         .page{border-top:1px solid #ddd;padding-top:1.5rem;margin-top:2rem}\
         .page:first-of-type{border:0;margin-top:0}\
         .meta{color:#666;font-size:.8rem;text-transform:uppercase;letter-spacing:.06em}\
         p{margin:.5rem 0}\
         h1,h2,h3{line-height:1.25;margin:.8rem 0 .4rem}\
         @media (prefers-color-scheme:dark){\
           body{background:#111;color:#eee}.page{border-color:#333}.meta{color:#999}}\n",
    );
    out.push_str("</style>\n</head>\n<body>\n<article>\n");
    out.push_str("<h1>");
    out.push_str(&escape_html(title));
    out.push_str("</h1>\n");

    for index in 0..session.page_count() {
        let items = match session.page_text(index) {
            Ok(items) => items,
            Err(e) => {
                out.push_str(&format!(
                    "<section class=\"page\"><p class=\"meta\">Page {} — could not be read: {}</p></section>\n",
                    index + 1,
                    escape_html(&e.to_string())
                ));
                continue;
            }
        };
        out.push_str("<section class=\"page\">\n");
        out.push_str(&format!(
            "<p class=\"meta\">Page {}</p>\n",
            index + 1
        ));
        for block in blocks(&items) {
            let tag = match block.level {
                1 => "h2",
                2 => "h3",
                3 => "h4",
                _ => "p",
            };
            out.push_str(&format!(
                "<{tag}>{}</{tag}>\n",
                escape_html(&block.text),
                tag = tag
            ));
        }
        out.push_str("</section>\n");
    }

    out.push_str("</article>\n</body>\n</html>\n");
    Ok(out)
}

struct Block {
    level: u8,
    text: String,
}

/// Group text items into lines, then promote large lines to headings.
fn blocks(items: &[acroforge_render::TextItem]) -> Vec<Block> {
    if items.is_empty() {
        return Vec::new();
    }
    // Median size is a robust baseline; a page of body text sits right on it.
    let mut sizes: Vec<f64> = items.iter().map(|i| i.size).filter(|s| *s > 0.0).collect();
    sizes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = sizes.get(sizes.len() / 2).copied().unwrap_or(10.0);

    // Group into lines by baseline, then into paragraphs by vertical gap.
    let mut lines: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut sorted: Vec<&acroforge_render::TextItem> = items.iter().collect();
    sorted.sort_by(|a, b| {
        a.bbox()[1]
            .partial_cmp(&b.bbox()[1])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    for item in sorted {
        let y0 = item.bbox()[1];
        match lines.last_mut() {
            Some((last_y, last_size, last_end_x, text))
                if (y0 - *last_y).abs() <= *last_size * 0.55 =>
            {
                let sz = (*last_size).max(item.size).max(1.0);
                if item.x - *last_end_x > sz * 0.18
                    && !text.ends_with(' ')
                    && !item.text.starts_with(' ')
                {
                    text.push(' ');
                }
                text.push_str(&item.text);
                *last_end_x = (*last_end_x).max(item.end_x);
            }
            _ => lines.push((y0, item.size.max(1.0), item.end_x, item.text.clone())),
        }
    }

    let mut out = Vec::with_capacity(lines.len());
    let mut previous_y: Option<f64> = None;
    for (y, size, _end_x, text) in lines {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        // A visible gap between lines starts a new paragraph.
        if let Some(prev) = previous_y {
            if (y - prev).abs() > size * 2.2 {
                out.push(Block {
                    level: 0,
                    text: String::new(),
                });
            }
        }
        previous_y = Some(y);
        let ratio = size / median;
        let level = if ratio >= 1.7 {
            1
        } else if ratio >= 1.35 {
            2
        } else if ratio >= 1.15 {
            3
        } else {
            0
        };
        out.push(Block {
            level,
            text: trimmed.to_string(),
        });
    }
    out.retain(|b: &Block| !b.text.is_empty() || b.level > 0);
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blank_document;

    fn session() -> Session {
        Session::from_bytes(blank_document(), None).unwrap()
    }

    #[test]
    fn png_round_trip() {
        let dir = std::env::temp_dir().join("acroforge-export-png-test");
        let path = dir.join("p.png");
        std::fs::create_dir_all(&dir).unwrap();
        let out = page_image(&session(), 0, 1.0, ExportFormat::Png, &path).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jpeg_round_trip() {
        let dir = std::env::temp_dir().join("acroforge-export-jpg-test");
        let path = dir.join("p.jpg");
        std::fs::create_dir_all(&dir).unwrap();
        page_image(&session(), 0, 0.5, ExportFormat::Jpeg, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a JPEG");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_all_numbers_pages() {
        let dir = std::env::temp_dir().join("acroforge-export-all");
        let files = export_all(&session(), &dir, 0.4, ExportFormat::Png).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("page-0001.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_contains_the_title_and_escapes() {
        let html = document_html(&session(), "A & B").unwrap();
        assert!(html.contains("A &amp; B"));
        assert!(html.starts_with("<!doctype html>"));
        assert!(html.contains("Page 1"));
    }

    #[test]
    fn format_from_extension() {
        assert_eq!(
            ExportFormat::from_path(Path::new("x.JPEG")),
            Some(ExportFormat::Jpeg)
        );
        assert_eq!(ExportFormat::from_path(Path::new("x.tif")), None);
    }

    #[test]
    fn html_blocks_recover_spaces_between_positioned_words() {
        let items = vec![
            acroforge_render::TextItem {
                x: 10.0,
                y: 50.0,
                end_x: 40.0,
                end_y: 50.0,
                size: 12.0,
                text: "Hello".into(),
            },
            acroforge_render::TextItem {
                x: 48.0,
                y: 50.0,
                end_x: 82.0,
                end_y: 50.0,
                size: 12.0,
                text: "world".into(),
            },
            acroforge_render::TextItem {
                x: 10.0,
                y: 70.0,
                end_x: 30.0,
                end_y: 70.0,
                size: 12.0,
                text: "Next".into(),
            },
        ];
        let b = blocks(&items);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].text, "Hello world");
        assert_eq!(b[1].text, "Next");
    }
}
