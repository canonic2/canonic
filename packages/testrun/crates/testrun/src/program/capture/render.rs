//! Fixed-cell rendering. Fonts are embedded so CI needs no display or host fonts.
use super::{Frame, Rgb};
use crate::error::{Error, Result};
use fontdue::{Font, Metrics};
use image::{ImageFormat, RgbImage};
use std::{collections::HashMap, io::Cursor, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

fn font(data: &'static [u8]) -> Font {
    Font::from_bytes(data, Default::default()).expect("bundled DejaVu font")
}

static REGULAR: LazyLock<Font> = LazyLock::new(|| font(dejavu::sans_mono::regular()));
static BOLD: LazyLock<Font> = LazyLock::new(|| font(dejavu::sans_mono::bold()));
static ITALIC: LazyLock<Font> = LazyLock::new(|| font(dejavu::sans_mono::oblique()));
static BOTH: LazyLock<Font> = LazyLock::new(|| font(dejavu::sans_mono::bold_oblique()));
static FALLBACK: LazyLock<Font> = LazyLock::new(|| font(dejavu::sans::regular()));

fn mix(bg: Rgb, fg: Rgb, a: u8) -> Rgb {
    let a = u32::from(a);
    std::array::from_fn(|i| {
        ((u32::from(bg[i]) * (255 - a) + u32::from(fg[i]) * a + 127) / 255) as u8
    })
}

fn glyph(c: char, bold: bool, italic: bool, size: f32) -> (Metrics, Vec<u8>, bool) {
    let face = match (bold, italic) {
        (false, false) => &REGULAR,
        (true, false) => &BOLD,
        (false, true) => &ITALIC,
        (true, true) => &BOTH,
    };
    let face = if face.has_glyph(c) { face } else { &FALLBACK };
    let (metrics, bitmap) = face.rasterize(c, size);
    (metrics, bitmap, !face.has_glyph(c))
}

pub(super) fn png(frame: &Frame) -> Result<(Vec<u8>, usize)> {
    let mut missing = 0;
    let p = frame.profile;
    let (w, h) = (u32::from(p.cell_width), u32::from(p.cell_height));
    let (width, height) = p.pixel_size(frame.cols, frame.rows);
    let mut image = RgbImage::from_pixel(width, height, image::Rgb(p.background));
    let size = f32::from(p.font_size);
    let line = REGULAR
        .horizontal_line_metrics(size)
        .expect("bundled font metrics");
    let baseline = ((h as f32 + line.ascent + line.descent) / 2.0).round() as i32;
    let mut cache = HashMap::new();
    for cell in &frame.cells {
        let (x, y) = (u32::from(cell.x) * w, u32::from(cell.y) * h);
        let width = (w * u32::from(cell.width)).min(image.width() - x);
        let (mut fg, bg) = if cell.m.contains('r') {
            (cell.bg, cell.fg)
        } else {
            (cell.fg, cell.bg)
        };
        if cell.m.contains('d') {
            fg = mix(bg, fg, 128);
        }
        let underline = cell.m.contains('u');
        if bg != p.background || underline {
            for dy in 0..h {
                let color = if underline && dy == h - 2 { fg } else { bg };
                for dx in 0..width {
                    image.put_pixel(x + dx, y + dy, image::Rgb(color));
                }
            }
        }
        for c in cell.text.nfc().filter(|c| !c.is_whitespace()) {
            let key = (c, cell.m.contains('b'), cell.m.contains('i'));
            if cache.len() >= 2048 {
                cache.clear();
            }
            let (m, pixels, unavailable) = cache
                .entry(key)
                .or_insert_with(|| glyph(c, key.1, key.2, size));
            missing += usize::from(*unavailable);
            let left = ((width as f32 - m.advance_width) / 2.0).round() as i32 + m.xmin;
            let top = baseline - m.height as i32 - m.ymin;
            for (i, &alpha) in pixels.iter().enumerate() {
                if alpha == 0 {
                    continue;
                }
                let dx = left + (i % m.width) as i32;
                let dy = top + (i / m.width) as i32;
                if (0..width as i32).contains(&dx) && (0..h as i32).contains(&dy) {
                    let pixel = image.get_pixel_mut(x + dx as u32, y + dy as u32);
                    pixel.0 = mix(pixel.0, fg, alpha);
                }
            }
        }
    }
    if let Some([col, row]) = frame.cursor {
        for dx in 0..w {
            for dy in h - 2..h {
                image.put_pixel(
                    u32::from(col) * w + dx,
                    u32::from(row) * h + dy,
                    image::Rgb(p.foreground),
                );
            }
        }
    }
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).map_err(|_| {
        Error::new(
            "CAPTURE_ENCODING_FAILED",
            "Cannot encode terminal screenshot",
        )
    })?;
    Ok((bytes.into_inner(), missing))
}
