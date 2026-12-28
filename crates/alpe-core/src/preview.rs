//! Preview payload generation.

use crate::bundle::drop_overlays;
use crate::export::{compose_base, ImageStore};
use crate::faces::{load_faces, slot_of};
use crate::geometry::face_layout;
use crate::image::RgbaImage;
use crate::pngio::encode_png;
use crate::source::Source;
use anyhow::{bail, Result};

pub const THUMB_SIZE: u32 = 72;

/// Aspect-preserving thumbnail (no upscaling).
pub fn thumbnail(img: &RgbaImage, size: u32) -> RgbaImage {
    if size >= img.width && size >= img.height {
        return img.clone();
    }
    let (mut x, mut y) = (size, size);
    let aspect = img.width as f64 / img.height as f64;
    if x as f64 / y as f64 >= aspect {
        // limited by height
        let number = y as f64 * aspect;
        let floor = number.floor();
        let ceil = number.ceil();
        let key_floor = (aspect - floor / y as f64).abs();
        let key_ceil = (aspect - ceil / y as f64).abs();
        let chosen = if key_floor <= key_ceil { floor } else { ceil };
        x = chosen.max(1.0) as u32;
    } else {
        // limited by width
        let number = x as f64 / aspect;
        let floor = number.floor();
        let ceil = number.ceil();
        let key = |n: f64| {
            if n == 0.0 {
                0.0
            } else {
                (aspect - x as f64 / n).abs()
            }
        };
        let chosen = if key(floor) <= key(ceil) { floor } else { ceil };
        y = chosen.max(1.0) as u32;
    }
    img.resize_lanczos(x, y)
}

fn png_level1(img: &RgbaImage) -> Vec<u8> {
    encode_png(img, 1).unwrap_or_default()
}

fn thumb_bytes(img: &RgbaImage) -> Vec<u8> {
    png_level1(&thumbnail(img, THUMB_SIZE))
}

#[derive(Clone, Debug, Default)]
pub struct PreviewOptions {
    pub overlay: bool,
    pub native: bool,
}

#[derive(Clone, Debug)]
pub struct PreviewFace {
    pub name: String,
    pub png: Vec<u8>,
    pub thumb: Vec<u8>,
    /// Face slot rectangle `[x, y, w, h]` in the base image.
    pub rect: [i64; 4],
}

#[derive(Clone, Debug)]
pub struct Preview {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    pub parts: Vec<String>,
    pub faces: Vec<PreviewFace>,
    pub face_rect: Option<[i64; 4]>,
    /// Thumbnail of the base image cropped to the face slot (PNG).
    pub base_thumb: Vec<u8>,
}

/// Build the full preview payload for one painting.
pub fn build_preview(source: &Source, name: &str, opts: &PreviewOptions) -> Result<Preview> {
    let (env, mut analysis) = source.analyze(name)?;
    if !opts.overlay {
        drop_overlays(&mut analysis);
    }
    let native = opts.native;
    let mut store = ImageStore::new();
    let img = compose_base(&env, &analysis, native, &mut store);
    let Some(img) = img else {
        bail!("empty painting");
    };

    let mut faces_payload: Vec<PreviewFace> = Vec::new();
    let mut face_rect: Option<[i64; 4]> = None;
    let mut base_thumb: Vec<u8> = Vec::new();
    let rect = face_layout(&analysis, (0, 0), native);
    let slot = slot_of(&analysis);
    if let Some(rect) = rect {
        let (x, y, w, h) = (rect.0, rect.1, rect.2, rect.3);
        face_rect = Some([x, y, w, h]);
        let patch = img.crop(x.max(0), y.max(0), (x + w).max(0), (y + h).max(0));
        if patch.width > 0 && patch.height > 0 {
            base_thumb = thumb_bytes(&patch);
        }
        for (face_name, face_img) in load_faces(source, name, None, slot) {
            let placed = if face_img.width as i64 == w && face_img.height as i64 == h {
                face_img
            } else {
                face_img.resize_lanczos(w as u32, h as u32)
            };
            faces_payload.push(PreviewFace {
                name: face_name,
                png: png_level1(&placed),
                thumb: thumb_bytes(&placed),
                rect: [x, y, w, h],
            });
        }
    }

    Ok(Preview {
        name: name.to_string(),
        width: img.width,
        height: img.height,
        png: png_level1(&img),
        parts: analysis.parts.iter().map(|p| p.name.clone()).collect(),
        faces: faces_payload,
        face_rect,
        base_thumb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_keeps_aspect_and_does_not_upscale() {
        let img = RgbaImage::new(200, 100);
        let t = thumbnail(&img, 72);
        assert_eq!((t.width, t.height), (72, 36));
        let small = RgbaImage::new(30, 20);
        let t = thumbnail(&small, 72);
        assert_eq!((t.width, t.height), (30, 20));
        let tall = RgbaImage::new(50, 300);
        let t = thumbnail(&tall, 72);
        assert_eq!((t.width, t.height), (12, 72));
    }
}
