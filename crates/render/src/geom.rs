//! Path building and colour spaces.

use crate::matrix::Matrix;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathSeg {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CurveTo(f64, f64, f64, f64, f64, f64),
    Close,
}

/// A path already transformed into device space.
#[derive(Clone, Debug, Default)]
pub struct Path {
    pub segs: Vec<PathSeg>,
    /// Axis-aligned bounds, `(x0, y0, x1, y1)`.
    pub bounds: Option<(f64, f64, f64, f64)>,
}

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }

    pub fn move_to(&mut self, x: f64, y: f64) {
        self.segs.push(PathSeg::MoveTo(x, y));
        self.include(x, y);
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        self.segs.push(PathSeg::LineTo(x, y));
        self.include(x, y);
    }

    pub fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) {
        self.segs.push(PathSeg::CurveTo(x1, y1, x2, y2, x3, y3));
        // Control-point hull bound: cheap and always containing.
        self.include(x1, y1);
        self.include(x2, y2);
        self.include(x3, y3);
    }

    pub fn close(&mut self) {
        self.segs.push(PathSeg::Close);
    }

    /// Append an axis-aligned rectangle.
    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        self.move_to(x, y);
        self.line_to(x + w, y);
        self.line_to(x + w, y + h);
        self.line_to(x, y + h);
        self.close();
    }

    fn include(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.bounds = Some(match self.bounds {
            None => (x, y, x, y),
            Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
        });
    }

    /// Apply a transform to every point.
    pub fn transform(&self, m: &Matrix) -> Path {
        let mut out = Path::new();
        for seg in &self.segs {
            match *seg {
                PathSeg::MoveTo(x, y) => {
                    let (x, y) = m.apply(x, y);
                    out.move_to(x, y);
                }
                PathSeg::LineTo(x, y) => {
                    let (x, y) = m.apply(x, y);
                    out.line_to(x, y);
                }
                PathSeg::CurveTo(x1, y1, x2, y2, x3, y3) => {
                    let (a, b) = m.apply(x1, y1);
                    let (c, d) = m.apply(x2, y2);
                    let (e, f) = m.apply(x3, y3);
                    out.curve_to(a, b, c, d, e, f);
                }
                PathSeg::Close => out.close(),
            }
        }
        out
    }

    /// Flatten to a polygon approximation (used for clipping and bounds checks).
    pub fn flatten(&self, tolerance: f64) -> Vec<(f64, f64)> {
        let mut pts = Vec::new();
        let mut cur = (0.0, 0.0);
        let mut start = (0.0, 0.0);
        for seg in &self.segs {
            match *seg {
                PathSeg::MoveTo(x, y) => {
                    pts.push((x, y));
                    cur = (x, y);
                    start = (x, y);
                }
                PathSeg::LineTo(x, y) => {
                    pts.push((x, y));
                    cur = (x, y);
                }
                PathSeg::CurveTo(x1, y1, x2, y2, x3, y3) => {
                    let steps = curve_steps(cur, (x1, y1), (x2, y2), (x3, y3), tolerance);
                    for i in 1..=steps {
                        let t = i as f64 / steps as f64;
                        pts.push(cubic_at(cur, (x1, y1), (x2, y2), (x3, y3), t));
                    }
                    cur = (x3, y3);
                }
                PathSeg::Close => {
                    cur = start;
                }
            }
        }
        pts
    }
}

fn curve_steps(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), tol: f64) -> usize {
    let d = (p0.0 - 2.0 * p1.0 + p2.0).hypot(p0.1 - 2.0 * p1.1 + p2.1)
        + (p1.0 - 2.0 * p2.0 + p3.0).hypot(p1.1 - 2.0 * p2.1 + p3.1);
    let steps = (d / (4.0 * tol.max(0.01))).sqrt().ceil();
    (steps as usize).clamp(4, 64)
}

fn cubic_at(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64), t: f64) -> (f64, f64) {
    let mt = 1.0 - t;
    let a = mt * mt * mt;
    let b = 3.0 * mt * mt * t;
    let c = 3.0 * mt * t * t;
    let d = t * t * t;
    (
        a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
        a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
    )
}

/// Straight RGBA colour, components in `0.0..=1.0` (linear-free sRGB).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
    pub const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub fn with_alpha(mut self, a: f32) -> Self {
        self.a = a.clamp(0.0, 1.0);
        self
    }

    pub fn from_gray(v: f32) -> Self {
        Self::rgb(v, v, v)
    }

    pub fn from_cmyk(c: f32, m: f32, y: f32, k: f32) -> Self {
        Self::rgb(
            ((1.0 - c) * (1.0 - k)).clamp(0.0, 1.0),
            ((1.0 - m) * (1.0 - k)).clamp(0.0, 1.0),
            ((1.0 - y) * (1.0 - k)).clamp(0.0, 1.0),
        )
    }

    pub fn to_rgba8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }

    pub fn lerp(self, other: Color, t: f32) -> Color {
        Color {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }
}

/// Colour spaces AcroForge understands.
#[derive(Clone, Debug, PartialEq)]
pub enum ColorSpace {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    /// Indexed palette: `lookup[base·i .. base·i+base]`.
    Indexed {
        base: Box<ColorSpace>,
        lookup: Vec<u8>,
        hival: usize,
    },
    /// ICCBased is treated as its declared alternate/number of components.
    Icc { components: usize },
    Separation,
    Pattern,
}

impl ColorSpace {
    pub fn components(&self) -> usize {
        match self {
            ColorSpace::DeviceGray => 1,
            ColorSpace::DeviceRgb => 3,
            ColorSpace::DeviceCmyk => 4,
            ColorSpace::Icc { components } => *components,
            ColorSpace::Indexed { .. } => 1,
            ColorSpace::Separation => 1,
            ColorSpace::Pattern => 0,
        }
    }

    /// Convert component values in `0.0..=1.0` to RGB.
    pub fn to_rgb(&self, comps: &[f32]) -> Color {
        let g = |i: usize| comps.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
        match self {
            ColorSpace::DeviceGray => Color::from_gray(g(0)),
            ColorSpace::DeviceRgb => Color::rgb(g(0), g(1), g(2)),
            ColorSpace::DeviceCmyk => Color::from_cmyk(g(0), g(1), g(2), g(3)),
            ColorSpace::Icc { components } => match components {
                1 => Color::from_gray(g(0)),
                4 => Color::from_cmyk(g(0), g(1), g(2), g(3)),
                _ => Color::rgb(g(0), g(1), g(2)),
            },
            ColorSpace::Indexed { base, lookup, hival } => {
                let raw_idx = comps.first().copied().unwrap_or(0.0);
                let idx = if raw_idx.is_finite() {
                    raw_idx.round().clamp(0.0, *hival as f32) as usize
                } else {
                    0
                };
                let n = base.components();
                if n == 0 || lookup.is_empty() {
                    return Color::BLACK;
                }
                let max_idx = (lookup.len() / n).saturating_sub(1);
                let start = idx.min(max_idx) * n;
                let mut parts = [0f32; 4];
                for (i, slot) in parts.iter_mut().enumerate().take(n) {
                    *slot = lookup.get(start + i).copied().unwrap_or(0) as f32 / 255.0;
                }
                base.to_rgb(&parts)
            }
            ColorSpace::Separation => Color::from_gray(1.0 - g(0)),
            ColorSpace::Pattern => Color::BLACK,
        }
    }
}
