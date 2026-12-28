//! PNG reading/writing helpers around the `png` crate.

use crate::image::RgbaImage;
use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

fn compression_for(level: u8) -> png::Compression {
    match level {
        0 => png::Compression::NoCompression,
        1..=3 => png::Compression::Fastest,
        4..=6 => png::Compression::Balanced,
        _ => png::Compression::High,
    }
}

/// Encode an RGBA image as PNG. `level` is Pillow's `compress_level` (0-9).
pub fn encode_png(img: &RgbaImage, level: u8) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.width.max(1), img.height.max(1));
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(compression_for(level.min(9)));
        let mut writer = enc
            .write_header()
            .context("PNG header write failed")?;
        writer
            .write_image_data(&img.data)
            .context("PNG data write failed")?;
        writer.finish().context("PNG finish failed")?;
    }
    Ok(out)
}

/// Write an RGBA image to `path` atomically enough for the exporter (creates
/// parent directories).
pub fn write_png(path: &Path, img: &RgbaImage, level: u8) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let file = File::create(path)
        .with_context(|| format!("创建 PNG 失败: {}", path.display()))?;
    let mut w = BufWriter::new(file);
    {
        let mut enc = png::Encoder::new(&mut w, img.width.max(1), img.height.max(1));
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(compression_for(level.min(9)));
        let mut writer = enc.write_header().context("PNG header write failed")?;
        writer
            .write_image_data(&img.data)
            .context("PNG data write failed")?;
        writer.finish().context("PNG finish failed")?;
    }
    w.flush().context("PNG flush failed")?;
    Ok(())
}

/// Read a PNG (or any image supported by the png crate: RGBA/RGB/gray/palette)
/// into 8-bit RGBA. Useful for tests.
pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().context("PNG read_info failed")?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).context("PNG frame read failed")?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    match info.color_type {
        png::ColorType::Rgba => out.copy_from_slice(raw),
        png::ColorType::Rgb => {
            for (i, px) in raw.chunks_exact(3).enumerate() {
                out[i * 4..i * 4 + 3].copy_from_slice(px);
                out[i * 4 + 3] = 255;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (i, px) in raw.chunks_exact(2).enumerate() {
                out[i * 4] = px[0];
                out[i * 4 + 1] = px[0];
                out[i * 4 + 2] = px[0];
                out[i * 4 + 3] = px[1];
            }
        }
        png::ColorType::Grayscale => {
            for (i, &g) in raw.iter().enumerate() {
                out[i * 4] = g;
                out[i * 4 + 1] = g;
                out[i * 4 + 2] = g;
                out[i * 4 + 3] = 255;
            }
        }
        other => anyhow::bail!("unsupported PNG color type {other:?}"),
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip() {
        let mut img = RgbaImage::new(3, 2);
        for y in 0..2 {
            for x in 0..3 {
                let o = img.pixel_offset(x, y);
                img.data[o] = (x * 50) as u8;
                img.data[o + 1] = (y * 100) as u8;
                img.data[o + 2] = 7;
                img.data[o + 3] = (x * 40 + y * 10) as u8;
            }
        }
        for level in [0u8, 1, 6, 9] {
            let bytes = encode_png(&img, level).unwrap();
            let back = decode_png(&bytes).unwrap();
            assert_eq!(back, img, "level {level}");
        }
    }
}
