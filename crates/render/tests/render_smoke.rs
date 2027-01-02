//! End-to-end rasterisation tests against hand-built PDF files.

use acroforge_cos::Document;
use acroforge_render::{
    extract_page_text, pages, render_page, RenderOptions,
};

/// Assemble a minimal, valid PDF from raw object bodies.
struct PdfBuilder {
    objects: Vec<(u32, Vec<u8>)>,
}

impl PdfBuilder {
    fn new() -> Self {
        Self { objects: Vec::new() }
    }

    fn object(mut self, num: u32, body: impl Into<Vec<u8>>) -> Self {
        self.objects.push((num, body.into()));
        self
    }

    fn stream(mut self, num: u32, dict: &str, data: &[u8]) -> Self {
        let mut body = Vec::new();
        body.extend_from_slice(format!("<< {} /Length {} >>\nstream\n", dict, data.len()).as_bytes());
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.objects.push((num, body));
        self
    }

    fn build(mut self) -> Vec<u8> {
        self.objects.sort_by_key(|(n, _)| *n);
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

        let mut offsets = Vec::new();
        for (num, body) in &self.objects {
            offsets.push((*num, out.len()));
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }

        let xref_pos = out.len();
        let max = self.objects.iter().map(|(n, _)| *n).max().unwrap_or(0);
        out.extend_from_slice(format!("xref\n0 {}\n", max + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for num in 1..=max {
            match offsets.iter().find(|(n, _)| *n == num) {
                Some((_, off)) => {
                    out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
                }
                None => out.extend_from_slice(b"0000000000 65535 f \n"),
            }
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                max + 1,
                xref_pos
            )
            .as_bytes(),
        );
        out
    }
}

fn sample_pdf(rotate: i32, content: &[u8]) -> Vec<u8> {
    let src = b"Revision 1\n";
    let pdf = PdfBuilder::new()
        .object(1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec())
        .object(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec())
        .object(
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] \
                 /Rotate {rotate} /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
            )
            .into_bytes(),
        )
        .stream(4, "", content)
        .object(
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica \
              /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        )
        .stream(6, "", src)
        .build();
    pdf
}

fn count_ink(pixmap: &tiny_skia::Pixmap) -> usize {
    pixmap
        .data()
        .chunks_exact(4)
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count()
}

#[test]
fn renders_a_page_at_the_requested_size() {
    let content = b"0 0 0 rg\n10 10 180 80 re f\n";
    let bytes = sample_pdf(0, content);
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    assert_eq!(pages.len(), 1);

    let opts = RenderOptions {
        scale: 1.0,
        max_dimension: 4096,
    };
    let pixmap = render_page(&doc, &pages[0], &opts).expect("render");
    assert_eq!(pixmap.width(), 200);
    assert_eq!(pixmap.height(), 100);

    // The rectangle covers the middle of the page; the margin stays white.
    let ink = count_ink(&pixmap);
    assert!(ink > 10_000, "expected a filled rectangle, ink={ink}");
    let corner = pixmap.pixel(2, 2).unwrap();
    assert_eq!((corner.red(), corner.green(), corner.blue()), (255, 255, 255));
}

#[test]
fn rotation_swaps_display_dimensions() {
    let bytes = sample_pdf(90, b"0 0 0 rg 10 10 20 20 re f");
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    assert_eq!(pages[0].rotate, 90);
    assert_eq!(pages[0].display_width(), 100.0);
    assert_eq!(pages[0].display_height(), 200.0);

    let pixmap = render_page(&doc, &pages[0], &RenderOptions { scale: 1.0, max_dimension: 4096 })
        .expect("render");
    assert_eq!(pixmap.width(), 100);
    assert_eq!(pixmap.height(), 200);
}

#[test]
fn extracts_positioned_text() {
    let content = b"BT /F1 24 Tf 20 40 Td (Hello AcroForge) Tj ET";
    let bytes = sample_pdf(0, content);
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    let items = extract_page_text(&doc, &pages[0]).expect("text");
    let joined: String = items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(joined, "Hello AcroForge");
    assert!(items[0].size > 20.0 && items[0].size < 26.0);
}

#[test]
fn text_is_actually_painted() {
    let content = b"BT /F1 36 Tf 10 40 Td (ACROFORGE) Tj ET";
    let bytes = sample_pdf(0, content);
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    let pixmap = render_page(&doc, &pages[0], &RenderOptions { scale: 1.0, max_dimension: 4096 })
        .expect("render");
    assert!(count_ink(&pixmap) > 200, "text left no ink");
}

#[test]
fn scale_option_multiplies_pixels() {
    let bytes = sample_pdf(0, b"0 0 0 rg 0 0 200 100 re f");
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    let pixmap = render_page(&doc, &pages[0], &RenderOptions { scale: 2.0, max_dimension: 4096 })
        .expect("render");
    assert_eq!(pixmap.width(), 400);
    assert_eq!(pixmap.height(), 200);
}

#[test]
fn max_dimension_caps_the_surface() {
    let bytes = sample_pdf(0, b"0 0 0 rg 0 0 200 100 re f");
    let doc = Document::from_bytes(bytes).expect("parse");
    let pages = pages(&doc).expect("pages");
    let pixmap = render_page(&doc, &pages[0], &RenderOptions { scale: 100.0, max_dimension: 512 })
        .expect("render");
    assert!(pixmap.width() <= 512 && pixmap.height() <= 512);
}
