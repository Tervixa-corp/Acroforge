use std::collections::HashMap;

use fontdue::{Font, FontSettings, Metrics};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color(pub u8, pub u8, pub u8, pub u8);

impl Color {
    pub const fn rgb(red: u8, green: u8, blue: u8) -> Self {
        Self(red, green, blue, 255)
    }

    pub const fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self(red, green, blue, alpha)
    }

    fn packed(self) -> u32 {
        (u32::from(self.0) << 16) | (u32::from(self.1) << 8) | u32::from(self.2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    character: char,
    pixel_size: u16,
    bold: bool,
}

struct Glyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

pub struct Canvas {
    width: u32,
    height: u32,
    scale: f32,
    pixels: Vec<u32>,
    regular: Font,
    bold: Font,
    glyphs: HashMap<GlyphKey, Glyph>,
}

impl Canvas {
    pub fn new(width: u32, height: u32, scale: f32, background: Color) -> Self {
        let regular = Font::from_bytes(
            include_bytes!("../assets/fonts/DejaVuSans.ttf") as &[u8],
            FontSettings::default(),
        )
        .expect("bundled DejaVu Sans regular font should be valid");
        let bold = Font::from_bytes(
            include_bytes!("../assets/fonts/DejaVuSans-Bold.ttf") as &[u8],
            FontSettings::default(),
        )
        .expect("bundled DejaVu Sans bold font should be valid");
        let area = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            scale: scale.clamp(0.5, 4.0),
            pixels: vec![background.packed(); area],
            regular,
            bold,
            glyphs: HashMap::new(),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32, scale: f32, background: Color) {
        self.width = width;
        self.height = height;
        self.scale = scale.clamp(0.5, 4.0);
        let area = (width as usize).saturating_mul(height as usize);
        self.pixels.resize(area, background.packed());
        self.pixels.fill(background.packed());
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn rect(&mut self, x: f32, y: f32, width: f32, height: f32, color: Color) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let left = (x * self.scale).floor() as i32;
        let top = (y * self.scale).floor() as i32;
        let right = ((x + width) * self.scale).ceil() as i32;
        let bottom = ((y + height) * self.scale).ceil() as i32;
        let x0 = left.max(0).min(self.width as i32) as u32;
        let y0 = top.max(0).min(self.height as i32) as u32;
        let x1 = right.max(0).min(self.width as i32) as u32;
        let y1 = bottom.max(0).min(self.height as i32) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if color.3 == 255 {
            for row in y0..y1 {
                let start = (row * self.width + x0) as usize;
                let end = (row * self.width + x1) as usize;
                self.pixels[start..end].fill(color.packed());
            }
        } else {
            for row in y0..y1 {
                for column in x0..x1 {
                    self.blend_pixel(column as i32, row as i32, color, 255);
                }
            }
        }
    }

    pub fn rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: Color,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let left = (x * self.scale).floor() as i32;
        let top = (y * self.scale).floor() as i32;
        let right = ((x + width) * self.scale).ceil() as i32;
        let bottom = ((y + height) * self.scale).ceil() as i32;
        let radius = (radius * self.scale)
            .max(0.0)
            .min(((right - left).min(bottom - top) as f32) / 2.0);
        let x0 = left.max(0).min(self.width as i32);
        let y0 = top.max(0).min(self.height as i32);
        let x1 = right.max(0).min(self.width as i32);
        let y1 = bottom.max(0).min(self.height as i32);
        let radius_squared = radius * radius;
        for py in y0..y1 {
            for px in x0..x1 {
                let sample_x = px as f32 + 0.5;
                let sample_y = py as f32 + 0.5;
                let nearest_x = sample_x.clamp(left as f32 + radius, right as f32 - radius);
                let nearest_y = sample_y.clamp(top as f32 + radius, bottom as f32 - radius);
                let dx = sample_x - nearest_x;
                let dy = sample_y - nearest_y;
                let distance_squared = dx * dx + dy * dy;
                let coverage = if distance_squared <= radius_squared - radius {
                    255
                } else if distance_squared <= radius_squared + radius {
                    (255.0 * (radius + 0.5 - distance_squared.sqrt())).clamp(0.0, 255.0) as u8
                } else {
                    0
                };
                if coverage > 0 {
                    self.blend_pixel(px, py, color, coverage);
                }
            }
        }
    }

    pub fn border(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
        thickness: f32,
    ) {
        let thickness = thickness.max(0.5);
        self.rect(x, y, width, thickness, color);
        self.rect(x, y + height - thickness, width, thickness, color);
        self.rect(x, y, thickness, height, color);
        self.rect(x + width - thickness, y, thickness, height, color);
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: Color, thickness: f32) {
        let mut x0 = (x0 * self.scale).round() as i32;
        let mut y0 = (y0 * self.scale).round() as i32;
        let x1 = (x1 * self.scale).round() as i32;
        let y1 = (y1 * self.scale).round() as i32;
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        let radius = ((thickness * self.scale).ceil() as i32 - 1).max(0) / 2;
        loop {
            for py in (y0 - radius)..=(y0 + radius) {
                for px in (x0 - radius)..=(x0 + radius) {
                    self.blend_pixel(px, py, color, 255);
                }
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let double_error = 2 * error;
            if double_error >= dy {
                error += dy;
                x0 += sx;
            }
            if double_error <= dx {
                error += dx;
                y0 += sy;
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        let center_x = cx * self.scale;
        let center_y = cy * self.scale;
        let radius = radius.max(0.0) * self.scale;
        let r2 = radius * radius;
        let x0 = (center_x - radius).floor() as i32;
        let x1 = (center_x + radius).ceil() as i32;
        let y0 = (center_y - radius).floor() as i32;
        let y1 = (center_y + radius).ceil() as i32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - center_x;
                let dy = y as f32 + 0.5 - center_y;
                if dx * dx + dy * dy <= r2 {
                    self.blend_pixel(x, y, color, 255);
                }
            }
        }
    }

    pub fn circle_outline(&mut self, cx: f32, cy: f32, radius: f32, color: Color, thickness: f32) {
        let center_x = cx * self.scale;
        let center_y = cy * self.scale;
        let radius = radius.max(0.0) * self.scale;
        let half_thickness = (thickness.max(0.5) * self.scale) / 2.0;
        let outer = (radius + half_thickness).powi(2);
        let inner = (radius - half_thickness).max(0.0).powi(2);
        let x0 = (center_x - radius - half_thickness).floor() as i32;
        let x1 = (center_x + radius + half_thickness).ceil() as i32;
        let y0 = (center_y - radius - half_thickness).floor() as i32;
        let y1 = (center_y + radius + half_thickness).ceil() as i32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - center_x;
                let dy = y as f32 + 0.5 - center_y;
                let distance = dx * dx + dy * dy;
                if distance >= inner && distance <= outer {
                    self.blend_pixel(x, y, color, 255);
                }
            }
        }
    }

    pub fn text(&mut self, text: &str, x: f32, baseline: f32, size: f32, color: Color, bold: bool) {
        let pixel_size = (size * self.scale).round().clamp(5.0, 96.0) as u16;
        let mut cursor_x = x * self.scale;
        let mut cursor_y = baseline * self.scale;
        let start_x = cursor_x;
        for character in text.chars() {
            if character == '\n' {
                cursor_x = start_x;
                cursor_y += f32::from(pixel_size) * 1.35;
                continue;
            }
            let key = GlyphKey {
                character,
                pixel_size,
                bold,
            };
            if !self.glyphs.contains_key(&key) {
                let font = if bold { &self.bold } else { &self.regular };
                let (metrics, bitmap) = font.rasterize(character, f32::from(pixel_size));
                self.glyphs.insert(key, Glyph { metrics, bitmap });
            }
            if let Some(glyph) = self.glyphs.get(&key) {
                let metrics = glyph.metrics;
                let left = cursor_x.round() as i32 + metrics.xmin;
                let top = cursor_y.round() as i32 - metrics.ymin - metrics.height as i32;
                let glyph_width = metrics.width;
                let target_width = self.width;
                let target_height = self.height;
                let target_pixels = &mut self.pixels;
                for (index, coverage) in glyph.bitmap.iter().enumerate() {
                    if *coverage == 0 || glyph_width == 0 {
                        continue;
                    }
                    let gx = left + (index % glyph_width) as i32;
                    let gy = top + (index / glyph_width) as i32;
                    blend_pixel(
                        target_pixels,
                        target_width,
                        target_height,
                        gx,
                        gy,
                        color,
                        *coverage,
                    );
                }
                cursor_x += metrics.advance_width;
            }
        }
    }

    pub fn measure_text(&self, text: &str, size: f32, bold: bool) -> f32 {
        let pixel_size = (size * self.scale).round().clamp(5.0, 96.0);
        let font = if bold { &self.bold } else { &self.regular };
        let physical_width: f32 = text
            .chars()
            .map(|character| font.metrics(character, pixel_size).advance_width)
            .sum();
        physical_width / self.scale
    }

    #[allow(clippy::too_many_arguments)]
    pub fn text_ellipsis(
        &mut self,
        text: &str,
        x: f32,
        baseline: f32,
        max_width: f32,
        size: f32,
        color: Color,
        bold: bool,
    ) {
        let ellipsis = "…";
        if self.measure_text(text, size, bold) <= max_width {
            self.text(text, x, baseline, size, color, bold);
            return;
        }
        let ellipsis_width = self.measure_text(ellipsis, size, bold);
        let available = (max_width - ellipsis_width).max(0.0);
        let mut trimmed = String::new();
        for character in text.chars() {
            let candidate = format!("{trimmed}{character}");
            if self.measure_text(&candidate, size, bold) > available {
                break;
            }
            trimmed.push(character);
        }
        trimmed.push_str(ellipsis);
        self.text(&trimmed, x, baseline, size, color, bold);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn image(
        &mut self,
        pixels: &[u32],
        source_width: u32,
        source_height: u32,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) {
        if source_width == 0 || source_height == 0 || width <= 0.0 || height <= 0.0 {
            return;
        }
        let dest_x = (x * self.scale).floor() as i32;
        let dest_y = (y * self.scale).floor() as i32;
        let dest_width = ((width * self.scale).round() as i32).max(1);
        let dest_height = ((height * self.scale).round() as i32).max(1);
        let x0 = dest_x.max(0);
        let y0 = dest_y.max(0);
        let x1 = (dest_x + dest_width).min(self.width as i32);
        let y1 = (dest_y + dest_height).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for dy in y0..y1 {
            let source_y = (((dy - dest_y) as f32 / dest_height as f32) * source_height as f32)
                .floor()
                .clamp(0.0, (source_height - 1) as f32) as u32;
            for dx in x0..x1 {
                let source_x = (((dx - dest_x) as f32 / dest_width as f32) * source_width as f32)
                    .floor()
                    .clamp(0.0, (source_width - 1) as f32) as u32;
                let source_index = (source_y * source_width + source_x) as usize;
                if let Some(pixel) = pixels.get(source_index) {
                    let target_index = (dy as u32 * self.width + dx as u32) as usize;
                    self.pixels[target_index] = *pixel;
                }
            }
        }
    }

    pub fn icon(&mut self, name: &str, x: f32, y: f32, size: f32, color: Color) {
        let left = x;
        let top = y;
        let right = x + size;
        let bottom = y + size;
        let mid_x = x + size / 2.0;
        let mid_y = y + size / 2.0;
        let stroke = (size / 12.0).clamp(1.2, 2.0);
        match name {
            "search" => {
                self.circle_outline(x + size * 0.42, y + size * 0.42, size * 0.24, color, stroke);
                self.line(
                    x + size * 0.60,
                    y + size * 0.60,
                    x + size * 0.86,
                    y + size * 0.86,
                    color,
                    stroke,
                );
            }
            "home" => {
                self.line(
                    left + size * 0.12,
                    mid_y,
                    mid_x,
                    top + size * 0.13,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    top + size * 0.13,
                    right - size * 0.12,
                    mid_y,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.23,
                    mid_y - size * 0.02,
                    left + size * 0.23,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.23,
                    mid_y - size * 0.02,
                    right - size * 0.23,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.23,
                    bottom - size * 0.1,
                    right - size * 0.23,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    bottom - size * 0.35,
                    mid_x,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
            }
            "file" => {
                self.line(
                    left + size * 0.24,
                    top + size * 0.1,
                    right - size * 0.36,
                    top + size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.36,
                    top + size * 0.1,
                    right - size * 0.16,
                    top + size * 0.3,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.16,
                    top + size * 0.3,
                    right - size * 0.16,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.16,
                    bottom - size * 0.1,
                    left + size * 0.24,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.24,
                    bottom - size * 0.1,
                    left + size * 0.24,
                    top + size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.36,
                    top + size * 0.1,
                    right - size * 0.36,
                    top + size * 0.3,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.36,
                    top + size * 0.3,
                    right - size * 0.16,
                    top + size * 0.3,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.33,
                    top + size * 0.52,
                    right - size * 0.27,
                    top + size * 0.52,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.33,
                    top + size * 0.7,
                    right - size * 0.27,
                    top + size * 0.7,
                    color,
                    stroke,
                );
            }
            "copy" => {
                self.border(
                    left + size * 0.13,
                    top + size * 0.1,
                    size * 0.54,
                    size * 0.65,
                    color,
                    stroke,
                );
                self.border(
                    left + size * 0.33,
                    top + size * 0.27,
                    size * 0.54,
                    size * 0.65,
                    color,
                    stroke,
                );
            }
            "folder" => {
                self.line(
                    left + size * 0.1,
                    top + size * 0.28,
                    left + size * 0.42,
                    top + size * 0.28,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.42,
                    top + size * 0.28,
                    left + size * 0.53,
                    top + size * 0.4,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.53,
                    top + size * 0.4,
                    right - size * 0.1,
                    top + size * 0.4,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.1,
                    top + size * 0.4,
                    right - size * 0.17,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.17,
                    bottom - size * 0.16,
                    left + size * 0.1,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.1,
                    bottom - size * 0.16,
                    left + size * 0.1,
                    top + size * 0.28,
                    color,
                    stroke,
                );
            }
            "plus" => {
                self.line(
                    mid_x,
                    top + size * 0.18,
                    mid_x,
                    bottom - size * 0.18,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.18,
                    mid_y,
                    right - size * 0.18,
                    mid_y,
                    color,
                    stroke,
                );
            }
            "minus" => self.line(
                left + size * 0.18,
                mid_y,
                right - size * 0.18,
                mid_y,
                color,
                stroke,
            ),
            "chevron-left" => {
                self.line(
                    right - size * 0.3,
                    top + size * 0.16,
                    left + size * 0.3,
                    mid_y,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.3,
                    mid_y,
                    right - size * 0.3,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
            }
            "chevron-right" => {
                self.line(
                    left + size * 0.3,
                    top + size * 0.16,
                    right - size * 0.3,
                    mid_y,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.3,
                    mid_y,
                    left + size * 0.3,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
            }
            "chevron-up" => {
                self.line(
                    left + size * 0.2,
                    bottom - size * 0.36,
                    mid_x,
                    top + size * 0.32,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    top + size * 0.32,
                    right - size * 0.2,
                    bottom - size * 0.36,
                    color,
                    stroke,
                );
            }
            "chevron-down" => {
                self.line(
                    left + size * 0.2,
                    top + size * 0.36,
                    mid_x,
                    bottom - size * 0.32,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    bottom - size * 0.32,
                    right - size * 0.2,
                    top + size * 0.36,
                    color,
                    stroke,
                );
            }
            "close" => {
                self.line(
                    left + size * 0.24,
                    top + size * 0.24,
                    right - size * 0.24,
                    bottom - size * 0.24,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.24,
                    top + size * 0.24,
                    left + size * 0.24,
                    bottom - size * 0.24,
                    color,
                    stroke,
                );
            }
            "save" => {
                self.rounded_rect(
                    left + size * 0.15,
                    top + size * 0.12,
                    size * 0.7,
                    size * 0.76,
                    size * 0.08,
                    color,
                );
                self.rect(
                    left + size * 0.31,
                    top + size * 0.14,
                    size * 0.38,
                    size * 0.24,
                    Color::rgb(255, 255, 255),
                );
                self.rect(
                    left + size * 0.29,
                    top + size * 0.58,
                    size * 0.42,
                    size * 0.26,
                    Color::rgb(255, 255, 255),
                );
            }
            "rotate" => {
                self.circle_outline(mid_x, mid_y, size * 0.31, color, stroke);
                self.rect(
                    mid_x,
                    top + size * 0.08,
                    size * 0.38,
                    size * 0.25,
                    Color::rgb(255, 255, 255),
                );
                self.line(
                    mid_x + size * 0.05,
                    top + size * 0.1,
                    right - size * 0.1,
                    top + size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.1,
                    top + size * 0.1,
                    right - size * 0.1,
                    top + size * 0.35,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.1,
                    top + size * 0.1,
                    right - size * 0.29,
                    top + size * 0.12,
                    color,
                    stroke,
                );
            }
            "trash" => {
                self.line(
                    left + size * 0.18,
                    top + size * 0.27,
                    right - size * 0.18,
                    top + size * 0.27,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.32,
                    top + size * 0.17,
                    right - size * 0.32,
                    top + size * 0.17,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.3,
                    top + size * 0.27,
                    left + size * 0.34,
                    bottom - size * 0.14,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.34,
                    bottom - size * 0.14,
                    right - size * 0.34,
                    bottom - size * 0.14,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.34,
                    bottom - size * 0.14,
                    right - size * 0.3,
                    top + size * 0.27,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.46,
                    top + size * 0.4,
                    left + size * 0.46,
                    bottom - size * 0.25,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.46,
                    top + size * 0.4,
                    right - size * 0.46,
                    bottom - size * 0.25,
                    color,
                    stroke,
                );
            }
            "comment" => {
                self.rounded_rect(
                    left + size * 0.13,
                    top + size * 0.12,
                    size * 0.74,
                    size * 0.6,
                    size * 0.12,
                    color,
                );
                self.rect(
                    left + size * 0.18,
                    top + size * 0.2,
                    size * 0.64,
                    size * 0.42,
                    Color::rgb(255, 255, 255),
                );
                self.line(
                    left + size * 0.28,
                    bottom - size * 0.26,
                    left + size * 0.2,
                    bottom - size * 0.1,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.2,
                    bottom - size * 0.1,
                    left + size * 0.47,
                    bottom - size * 0.24,
                    color,
                    stroke,
                );
            }
            "highlight" => {
                self.line(
                    left + size * 0.2,
                    bottom - size * 0.22,
                    right - size * 0.18,
                    top + size * 0.18,
                    color,
                    size * 0.18,
                );
                self.line(
                    left + size * 0.13,
                    bottom - size * 0.13,
                    right - size * 0.23,
                    bottom - size * 0.13,
                    color,
                    stroke,
                );
            }
            "bookmark" => {
                self.line(
                    left + size * 0.24,
                    top + size * 0.12,
                    right - size * 0.24,
                    top + size * 0.12,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.24,
                    top + size * 0.12,
                    right - size * 0.24,
                    bottom - size * 0.12,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.24,
                    bottom - size * 0.12,
                    mid_x,
                    bottom - size * 0.31,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    bottom - size * 0.31,
                    left + size * 0.24,
                    bottom - size * 0.12,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.24,
                    bottom - size * 0.12,
                    left + size * 0.24,
                    top + size * 0.12,
                    color,
                    stroke,
                );
            }
            "star" => {
                let points = [
                    (mid_x, top + size * 0.1),
                    (mid_x + size * 0.12, mid_y - size * 0.08),
                    (right - size * 0.12, mid_y - size * 0.08),
                    (mid_x + size * 0.18, mid_y + size * 0.08),
                    (mid_x + size * 0.25, bottom - size * 0.1),
                    (mid_x, mid_y + size * 0.22),
                    (mid_x - size * 0.25, bottom - size * 0.1),
                    (mid_x - size * 0.18, mid_y + size * 0.08),
                    (left + size * 0.12, mid_y - size * 0.08),
                    (mid_x - size * 0.12, mid_y - size * 0.08),
                ];
                for index in 0..points.len() {
                    let (x0, y0) = points[index];
                    let (x1, y1) = points[(index + 1) % points.len()];
                    self.line(x0, y0, x1, y1, color, stroke);
                }
            }
            "download" => {
                self.line(
                    mid_x,
                    top + size * 0.14,
                    mid_x,
                    bottom - size * 0.3,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.3,
                    mid_y,
                    mid_x,
                    bottom - size * 0.3,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    bottom - size * 0.3,
                    right - size * 0.3,
                    mid_y,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.18,
                    bottom - size * 0.15,
                    right - size * 0.18,
                    bottom - size * 0.15,
                    color,
                    stroke,
                );
            }
            "lock" => {
                self.rounded_rect(
                    left + size * 0.18,
                    top + size * 0.42,
                    size * 0.64,
                    size * 0.46,
                    size * 0.06,
                    color,
                );
                self.circle_outline(mid_x, top + size * 0.4, size * 0.22, color, stroke);
                self.rect(
                    left + size * 0.25,
                    top + size * 0.43,
                    size * 0.5,
                    size * 0.18,
                    Color::rgb(255, 255, 255),
                );
                self.line(
                    mid_x,
                    top + size * 0.58,
                    mid_x,
                    bottom - size * 0.22,
                    Color::rgb(255, 255, 255),
                    stroke,
                );
            }
            "pen" => {
                self.line(
                    left + size * 0.22,
                    bottom - size * 0.2,
                    right - size * 0.22,
                    top + size * 0.2,
                    color,
                    size * 0.13,
                );
                self.line(
                    left + size * 0.14,
                    bottom - size * 0.13,
                    left + size * 0.34,
                    bottom - size * 0.19,
                    color,
                    stroke,
                );
            }
            "signature" => {
                self.line(
                    left + size * 0.13,
                    mid_y,
                    left + size * 0.28,
                    top + size * 0.28,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.28,
                    top + size * 0.28,
                    left + size * 0.35,
                    bottom - size * 0.24,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.35,
                    bottom - size * 0.24,
                    mid_x,
                    top + size * 0.33,
                    color,
                    stroke,
                );
                self.line(
                    mid_x,
                    top + size * 0.33,
                    right - size * 0.29,
                    bottom - size * 0.23,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.29,
                    bottom - size * 0.23,
                    right - size * 0.13,
                    mid_y,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.12,
                    bottom - size * 0.12,
                    right - size * 0.12,
                    bottom - size * 0.12,
                    color,
                    stroke,
                );
            }
            "undo" => {
                self.line(
                    left + size * 0.2,
                    top + size * 0.38,
                    left + size * 0.43,
                    top + size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.2,
                    top + size * 0.38,
                    left + size * 0.43,
                    top + size * 0.58,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.31,
                    top + size * 0.38,
                    right - size * 0.3,
                    top + size * 0.38,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.3,
                    top + size * 0.38,
                    right - size * 0.14,
                    top + size * 0.55,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.14,
                    top + size * 0.55,
                    right - size * 0.3,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.3,
                    bottom - size * 0.16,
                    left + size * 0.47,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
            }
            "redo" => {
                self.line(
                    right - size * 0.2,
                    top + size * 0.38,
                    right - size * 0.43,
                    top + size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.2,
                    top + size * 0.38,
                    right - size * 0.43,
                    top + size * 0.58,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.31,
                    top + size * 0.38,
                    left + size * 0.3,
                    top + size * 0.38,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.3,
                    top + size * 0.38,
                    left + size * 0.14,
                    top + size * 0.55,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.14,
                    top + size * 0.55,
                    left + size * 0.3,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.3,
                    bottom - size * 0.16,
                    right - size * 0.47,
                    bottom - size * 0.16,
                    color,
                    stroke,
                );
            }
            "fit" => {
                self.line(
                    left + size * 0.15,
                    top + size * 0.15,
                    left + size * 0.42,
                    top + size * 0.15,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.15,
                    top + size * 0.15,
                    left + size * 0.15,
                    top + size * 0.42,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.15,
                    top + size * 0.15,
                    right - size * 0.42,
                    top + size * 0.15,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.15,
                    top + size * 0.15,
                    right - size * 0.15,
                    top + size * 0.42,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.15,
                    bottom - size * 0.15,
                    left + size * 0.42,
                    bottom - size * 0.15,
                    color,
                    stroke,
                );
                self.line(
                    left + size * 0.15,
                    bottom - size * 0.15,
                    left + size * 0.15,
                    bottom - size * 0.42,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.15,
                    bottom - size * 0.15,
                    right - size * 0.42,
                    bottom - size * 0.15,
                    color,
                    stroke,
                );
                self.line(
                    right - size * 0.15,
                    bottom - size * 0.15,
                    right - size * 0.15,
                    bottom - size * 0.42,
                    color,
                    stroke,
                );
            }
            _ => {
                self.circle(mid_x, mid_y, size * 0.09, color);
            }
        }
    }

    fn blend_pixel(&mut self, x: i32, y: i32, color: Color, coverage: u8) {
        blend_pixel(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            color,
            coverage,
        );
    }
}

fn blend_pixel(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    color: Color,
    coverage: u8,
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let alpha = u16::from(color.3) * u16::from(coverage) / 255;
    if alpha == 255 {
        let index = (y as u32 * width + x as u32) as usize;
        pixels[index] = color.packed();
        return;
    }
    if alpha == 0 {
        return;
    }
    let index = (y as u32 * width + x as u32) as usize;
    let previous = pixels[index];
    let inverse = 255 - alpha;
    let red = (u16::from(color.0) * alpha + ((previous >> 16) as u16 & 0xff) * inverse) / 255;
    let green = (u16::from(color.1) * alpha + ((previous >> 8) as u16 & 0xff) * inverse) / 255;
    let blue = (u16::from(color.2) * alpha + (previous as u16 & 0xff) * inverse) / 255;
    pixels[index] = (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_clips_shapes_and_blends_alpha() {
        let mut canvas = Canvas::new(20, 20, 1.0, Color::rgb(255, 255, 255));
        canvas.rect(-5.0, 0.0, 10.0, 10.0, Color::rgb(0, 0, 0));
        canvas.rounded_rect(4.0, 4.0, 8.0, 8.0, 3.0, Color::rgba(255, 0, 0, 128));
        assert_eq!(canvas.pixels[0], Color::rgb(0, 0, 0).packed());
        assert_ne!(
            canvas.pixels[5 * 20 + 5],
            Color::rgb(255, 255, 255).packed()
        );
        assert_eq!(
            canvas.pixels[19 * 20 + 19],
            Color::rgb(255, 255, 255).packed()
        );
    }

    #[test]
    fn bundled_font_renders_text_and_reports_layout_width() {
        let mut canvas = Canvas::new(240, 70, 1.0, Color::rgb(255, 255, 255));
        let width = canvas.measure_text("AcroForge", 18.0, true);
        canvas.text("AcroForge", 8.0, 35.0, 18.0, Color::rgb(20, 30, 50), true);
        assert!(width > 80.0);
        assert!(canvas.pixels.iter().any(|pixel| *pixel != 0x00ff_ffff));
    }
}
