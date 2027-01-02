//! A drawing surface backed by `tiny-skia`, plus the device-space transform
//! conventions the interpreter relies on.

use std::sync::Arc;

use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Mask, Paint, PathBuilder, Pattern, Pixmap,
    SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::geom::{Color, Path, PathSeg};
use crate::matrix::Matrix;

/// Convert a PDF-space matrix to `tiny-skia`'s identical convention.
pub fn to_ts(m: &Matrix) -> Transform {
    Transform::from_row(
        m.a as f32,
        m.b as f32,
        m.c as f32,
        m.d as f32,
        m.e as f32,
        m.f as f32,
    )
}

/// Build a `tiny-skia` path from an already-device-space path.
pub fn build_path(path: &Path) -> Option<tiny_skia::Path> {
    if path.segs.is_empty() {
        return None;
    }
    let mut b = PathBuilder::new();
    for seg in &path.segs {
        match *seg {
            PathSeg::MoveTo(x, y) => b.move_to(x as f32, y as f32),
            PathSeg::LineTo(x, y) => b.line_to(x as f32, y as f32),
            PathSeg::CurveTo(x1, y1, x2, y2, x3, y3) => {
                b.cubic_to(x1 as f32, y1 as f32, x2 as f32, y2 as f32, x3 as f32, y3 as f32)
            }
            PathSeg::Close => b.close(),
        }
    }
    b.finish()
}

fn fill_rule(even_odd: bool) -> FillRule {
    if even_odd {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

/// Stroke style carried on the graphics state.
#[derive(Clone, Debug)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter: f32,
    pub dash: Option<(Vec<f32>, f32)>,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter: 10.0,
            dash: None,
        }
    }
}

impl StrokeStyle {
    fn to_ts(&self) -> Stroke {
        Stroke {
            width: if self.width == 0.0 {
                0.0
            } else {
                self.width.max(0.01)
            },
            miter_limit: self.miter.max(1.0),
            line_cap: self.cap,
            line_join: self.join,
            dash: self
                .dash
                .as_ref()
                .and_then(|(arr, phase)| StrokeDash::new(arr.clone(), *phase)),
        }
    }
}

/// A raster target with an optional clip mask.
pub struct Canvas {
    pub pixmap: Pixmap,
    clip: Option<Arc<Mask>>,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let pixmap = Pixmap::new(width.max(1), height.max(1))?;
        Some(Self { pixmap, clip: None })
    }

    /// Wrap a surface that already holds pixels, to draw on top of it.
    pub fn from_pixmap(pixmap: Pixmap) -> Self {
        Self { pixmap, clip: None }
    }

    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }

    /// Fill the whole surface, used for the page background.
    pub fn fill_background(&mut self, color: Color) {
        self.pixmap.fill(to_ts_color(color));
    }

    pub fn fill(&mut self, path: &Path, color: Color, even_odd: bool) {
        if path.segs.is_empty() || color.a <= 0.0 {
            return;
        }
        let Some(p) = build_path(path) else { return };
        let mut paint = Paint::default();
        paint.set_color(to_ts_color(color));
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &p,
            &paint,
            fill_rule(even_odd),
            Transform::identity(),
            self.clip.as_deref(),
        );
    }

    pub fn stroke(&mut self, path: &Path, color: Color, style: &StrokeStyle) {
        if path.segs.is_empty()
            || color.a <= 0.0
            || !style.width.is_finite()
            || style.width < 0.0
        {
            return;
        }
        let Some(p) = build_path(path) else { return };
        let mut paint = Paint::default();
        paint.set_color(to_ts_color(color));
        paint.anti_alias = true;
        self.pixmap.stroke_path(
            &p,
            &paint,
            &style.to_ts(),
            Transform::identity(),
            self.clip.as_deref(),
        );
    }

    /// Paint one glyph outline (already in device space).
    pub fn fill_glyph(&mut self, path: &Path, color: Color) {
        self.fill(path, color, false);
    }

    /// Intersect the current clip with `path`.
    pub fn intersect_clip(&mut self, path: &Path, even_odd: bool) {
        let (w, h) = (self.width(), self.height());
        let Some(p) = build_path(path) else {
            // Intersecting with an empty path produces an empty clip region.
            if let Some(arc) = self.clip.as_mut() {
                if let Some(mask) = Arc::get_mut(arc) {
                    mask.data_mut().fill(0);
                    return;
                }
            }
            self.clip = Mask::new(w, h).map(Arc::new);
            return;
        };
        let Some(mut region) = Mask::new(w, h) else {
            return;
        };
        region.fill_path(&p, fill_rule(even_odd), true, Transform::identity());
        if let Some(existing) = self.clip.as_ref() {
            // Combine into the fresh mask so shared snapshots stay immutable.
            let dst = region.data_mut();
            let base = existing.data();
            for (a, b) in dst.iter_mut().zip(base.iter()) {
                *a = ((*a as u16 * *b as u16) / 255) as u8;
            }
        }
        self.clip = Some(Arc::new(region));
    }

    pub fn clip_snapshot(&self) -> Option<Arc<Mask>> {
        self.clip.clone()
    }

    pub fn set_clip(&mut self, clip: Option<Arc<Mask>>) {
        self.clip = clip;
    }

    /// Draw a decoded image into the parallelogram that the unit square maps to
    /// under `ctm`.
    pub fn draw_image(
        &mut self,
        rgba: &[u8],
        img_w: u32,
        img_h: u32,
        ctm: &Matrix,
        alpha: f32,
        interpolate: bool,
    ) {
        if img_w == 0 || img_h == 0 || rgba.len() < (img_w * img_h * 4) as usize {
            return;
        }
        // tiny-skia requires premultiplied alpha.
        let mut premul = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            let a = px[3] as u32;
            premul.push(((px[0] as u32 * a) / 255) as u8);
            premul.push(((px[1] as u32 * a) / 255) as u8);
            premul.push(((px[2] as u32 * a) / 255) as u8);
            premul.push(px[3]);
        }
        let size = tiny_skia::IntSize::from_wh(img_w, img_h).unwrap();
        let Some(src) = Pixmap::from_vec(premul, size) else {
            return;
        };

        // Pixmap pixel space -> image space -> user space -> device space.
        let pixel_to_device = Matrix::scale(1.0 / img_w as f64, -1.0 / img_h as f64)
            .then(&Matrix::translate(0.0, 1.0))
            .then(ctm);

        let mut quad = Path::new();
        for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let (dx, dy) = ctm.apply(x, y);
            if quad.segs.is_empty() {
                quad.move_to(dx, dy);
            } else {
                quad.line_to(dx, dy);
            }
        }
        quad.close();

        let Some(p) = build_path(&quad) else { return };
        let quality = if interpolate {
            FilterQuality::Bilinear
        } else {
            FilterQuality::Nearest
        };
        let mut paint = Paint::default();
        paint.shader = Pattern::new(
            src.as_ref(),
            SpreadMode::Pad,
            quality,
            alpha.clamp(0.0, 1.0),
            to_ts(&pixel_to_device),
        );
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &p,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.clip.as_deref(),
        );
    }

    /// Nearest-neighbour sample of the finished surface, for affine image
    /// masks (`/SMask` on images is handled at decode time, but patterns and
    /// soft masks use this path).
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let data = self.pixmap.data();
        let w = self.width() as usize;
        let idx = (y as usize * w + x as usize) * 4;
        if idx + 3 < data.len() {
            [data[idx], data[idx + 1], data[idx + 2], data[idx + 3]]
        } else {
            [0, 0, 0, 0]
        }
    }
}

pub fn to_ts_color(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba(
        c.r.clamp(0.0, 1.0),
        c.g.clamp(0.0, 1.0),
        c.b.clamp(0.0, 1.0),
        c.a.clamp(0.0, 1.0),
    )
    .unwrap_or(tiny_skia::Color::BLACK)
}
