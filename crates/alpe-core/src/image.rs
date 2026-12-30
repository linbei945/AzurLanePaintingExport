//! RGBA image buffer with Pillow-compatible alpha compositing, Lanczos resize,
//! crop and alpha bounding box.

use rayon::prelude::*;

/// Tightly packed RGBA8 image, rows top to bottom (the orientation used by PIL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[inline]
fn shift_for_div255(a: u32) -> u32 {
    ((a >> 8) + a) >> 8
}

impl RgbaImage {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            data: vec![0u8; width as usize * height as usize * 4],
        }
    }

    pub fn filled(width: u32, height: u32, color: [u8; 4]) -> Self {
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width as usize * height as usize {
            data.extend_from_slice(&color);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Self {
        debug_assert_eq!(data.len(), width as usize * height as usize * 4);
        Self {
            width,
            height,
            data,
        }
    }

    #[inline]
    pub fn pixel_offset(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let o = self.pixel_offset(x, y);
        [
            self.data[o],
            self.data[o + 1],
            self.data[o + 2],
            self.data[o + 3],
        ]
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Crop `(x0, y0, x1, y1)`. Like PIL `crop`, areas outside the source are
    /// filled with transparent black.
    pub fn crop(&self, x0: i64, y0: i64, x1: i64, y1: i64) -> RgbaImage {
        let w = (x1 - x0).max(0) as u32;
        let h = (y1 - y0).max(0) as u32;
        let mut out = RgbaImage::new(w, h);
        if w == 0 || h == 0 {
            return out;
        }
        let sw = self.width as i64;
        let sh = self.height as i64;
        // Source region that overlaps.
        let sx0 = x0.max(0);
        let sy0 = y0.max(0);
        let sx1 = x1.min(sw);
        let sy1 = y1.min(sh);
        if sx1 <= sx0 || sy1 <= sy0 {
            return out;
        }
        for sy in sy0..sy1 {
            let dy = (sy - y0) as usize;
            let dx0 = (sx0 - x0) as usize;
            let n = (sx1 - sx0) as usize;
            let src = ((sy as usize) * self.width as usize + sx0 as usize) * 4;
            let dst = (dy * w as usize + dx0) * 4;
            out.data[dst..dst + n * 4].copy_from_slice(&self.data[src..src + n * 4]);
        }
        out
    }

    /// Bounding box of pixels with non-zero alpha (as Pillow `getbbox()` on RGBA).
    pub fn alpha_bbox(&self) -> Option<(u32, u32, u32, u32)> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for y in 0..h {
            let row = &self.data[y * w * 4..(y + 1) * w * 4];
            let mut any = false;
            for x in 0..w {
                if row[x * 4 + 3] != 0 {
                    any = true;
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                }
            }
            if any {
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
        if min_x == usize::MAX {
            None
        } else {
            Some((min_x as u32, min_y as u32, (max_x + 1) as u32, (max_y + 1) as u32))
        }
    }

    /// Same as `core.crop_alpha`: crop to the alpha bbox, or keep the image when
    /// it is fully transparent.
    pub fn crop_alpha(&self) -> RgbaImage {
        match self.alpha_bbox() {
            Some((x0, y0, x1, y1)) => self.crop(x0 as i64, y0 as i64, x1 as i64, y1 as i64),
            None => self.clone(),
        }
    }

    /// Alpha-composite `src` over `self` at `(x, y)` (in-place), clipping parts
    /// that fall outside. Mirrors `core.blend` + Pillow's `alpha_composite`.
    pub fn blend(&mut self, src: &RgbaImage, x: i64, y: i64) {
        if self.width == 0 || self.height == 0 || src.width == 0 || src.height == 0 {
            return;
        }
        // `core.blend`: drop the part of src that starts left of / above the canvas.
        let cx = (-x).max(0);
        let cy = (-y).max(0);
        if cx >= src.width as i64 || cy >= src.height as i64 {
            return;
        }
        let sx0 = cx;
        let sy0 = cy;
        let dx0 = x + cx;
        let dy0 = y + cy;
        // Intersect with destination bounds (right / bottom clipping).
        let dw = self.width as i64;
        let dh = self.height as i64;
        let dx1 = (dx0 + (src.width as i64 - sx0)).min(dw);
        let dy1 = (dy0 + (src.height as i64 - sy0)).min(dh);
        if dx1 <= dx0 || dy1 <= dy0 {
            return;
        }
        let copy_w = (dx1 - dx0) as usize;
        let copy_h = (dy1 - dy0) as usize;
        let src_w = src.width as usize;
        let dst_w = self.width as usize;
        let src_row = src_w * 4;
        let sx = sx0 as usize;
        let dx_byte = dx0 as usize * 4;
        let copy_w4 = copy_w * 4;
        self.data
            .par_chunks_mut(dst_w * 4)
            .enumerate()
            .skip(dy0 as usize)
            .take(copy_h)
            .for_each(|(dy, drow)| {
                let sy = sy0 as usize + (dy - dy0 as usize);
                let sbase = sy * src_row + sx * 4;
                let srow = &src.data[sbase..sbase + copy_w4];
                for col in 0..copy_w {
                    let so = col * 4;
                    let dof = dx_byte + so;
                    let sa = srow[so + 3] as u32;
                    if sa == 0 {
                        continue;
                    }
                    let da = drow[dof + 3] as u32;
                    let blend = da * (255 - sa);
                    let outa255 = sa * 255 + blend;
                    let coef1 = sa * 255 * 255 * (1 << 7) / outa255;
                    let coef2 = 255 * (1 << 7) - coef1;
                    for c in 0..3 {
                        let sc = srow[so + c] as u32;
                        let dc = drow[dof + c] as u32;
                        let tmp = sc * coef1 + dc * coef2;
                        let v = (shift_for_div255(tmp + (0x80 << 7)) >> 7) as u8;
                        drow[dof + c] = v;
                    }
                    drow[dof + 3] = shift_for_div255(outa255 + 0x80) as u8;
                }
            });
    }

    /// Resize with the Lanczos-3 kernel, replicating Pillow's `resize(..., LANCZOS)`
    /// for RGBA images: premultiply alpha (`RGBa`), two-pass fixed point
    /// resampling, then un-premultiply.
    pub fn resize_lanczos(&self, new_w: u32, new_h: u32) -> RgbaImage {
        if new_w == 0 || new_h == 0 {
            return RgbaImage::new(new_w, new_h);
        }
        if new_w == self.width && new_h == self.height {
            return self.clone();
        }
        // Pillow: `self.convert("RGBa")` (rgba2rgbA in Convert.c).
        let mut pre = self.clone();
        pre.data.par_chunks_exact_mut(4).for_each(|px| {
            let a = px[3] as u32;
            for c in 0..3 {
                let tmp = px[c] as u32 * a + 128;
                px[c] = (((tmp >> 8) + tmp) >> 8) as u8;
            }
        });
        // Horizontal pass (into an 8-bit intermediate, as Pillow does).
        let temp = if new_w != pre.width {
            let coeffs = Coeffs::new(pre.width as usize, new_w as usize);
            let mut tmp = RgbaImage::new(new_w, pre.height);
            let in_w = pre.width as usize;
            let out_w = new_w as usize;
            tmp.data
                .par_chunks_mut(out_w * 4)
                .enumerate()
                .for_each(|(y, out_row)| {
                    let row = &pre.data[y * in_w * 4..(y + 1) * in_w * 4];
                    for (xx, cf) in coeffs.items.iter().enumerate() {
                        let mut acc = [1i32 << 21; 4];
                        for (k, &w) in cf.weights.iter().enumerate() {
                            let px = (cf.xmin + k) * 4;
                            for c in 0..4 {
                                acc[c] += row[px + c] as i32 * w;
                            }
                        }
                        let o = xx * 4;
                        for c in 0..4 {
                            out_row[o + c] = clip8(acc[c]);
                        }
                    }
                });
            tmp
        } else {
            pre.clone()
        };
        let mut out = if new_h == pre.height {
            temp
        } else {
            // Vertical pass.
            let coeffs = Coeffs::new(pre.height as usize, new_h as usize);
            let mut out = RgbaImage::new(new_w, new_h);
            let w = new_w as usize;
            out.data
                .par_chunks_mut(w * 4)
                .enumerate()
                .for_each(|(yy, out_row)| {
                    let cf = &coeffs.items[yy];
                    for xx in 0..w {
                        let mut acc = [1i32 << 21; 4];
                        for (k, &wt) in cf.weights.iter().enumerate() {
                            let sy = cf.xmin + k;
                            let o = (sy * w + xx) * 4;
                            for c in 0..4 {
                                acc[c] += temp.data[o + c] as i32 * wt;
                            }
                        }
                        let o = xx * 4;
                        for c in 0..4 {
                            out_row[o + c] = clip8(acc[c]);
                        }
                    }
                });
            out
        };
        // Pillow: `im.convert("RGBA")` (rgbA2rgba in Convert.c).
        out.data.par_chunks_exact_mut(4).for_each(|px| {
            let a = px[3] as u32;
            if a != 0 && a != 255 {
                for c in 0..3 {
                    let v = (255 * px[c] as u32) / a;
                    px[c] = v.min(255) as u8;
                }
            }
        });
        out
    }
}

#[inline]
fn clip8(v: i32) -> u8 {
    // Pillow: clip8_lookups[v >> 22] where the table is 0 below 0 and 255 above.
    let x = v >> 22;
    x.clamp(0, 255) as u8
}

struct CoeffItem {
    xmin: usize,
    weights: Vec<i32>,
}

struct Coeffs {
    items: Vec<CoeffItem>,
}

impl Coeffs {
    fn new(in_size: usize, out_size: usize) -> Self {
        // Port of Pillow precompute_coeffs (box = whole image).
        let scale = in_size as f64 / out_size as f64;
        let filterscale = if scale < 1.0 { 1.0 } else { scale };
        let support = 3.0 * filterscale;
        let ksize = (support.ceil() as usize) * 2 + 1;
        let inv_fs = 1.0 / filterscale;
        let mut items = Vec::with_capacity(out_size);
        for xx in 0..out_size {
            let center = (xx as f64 + 0.5) * scale;
            let mut xmin = (center - support + 0.5) as i64;
            if xmin < 0 {
                xmin = 0;
            }
            let mut xmax = (center + support + 0.5) as i64;
            if xmax > in_size as i64 {
                xmax = in_size as i64;
            }
            xmax -= xmin;
            let mut kk = vec![0.0f64; ksize];
            let mut ww = 0.0f64;
            for x in 0..xmax {
                let t = x as f64 + xmin as f64 - center + 0.5;
                let w = lanczos_filter(t * inv_fs);
                kk[x as usize] = w;
                ww += w;
            }
            if ww != 0.0 {
                for x in 0..xmax as usize {
                    kk[x] /= ww;
                }
            }
            let mut weights = Vec::with_capacity(xmax as usize);
            for &w in kk.iter().take(xmax as usize) {
                let v = if w < 0.0 {
                    (w * (1i64 << 22) as f64 - 0.5) as i32
                } else {
                    (w * (1i64 << 22) as f64 + 0.5) as i32
                };
                weights.push(v);
            }
            items.push(CoeffItem {
                xmin: xmin as usize,
                weights,
            });
        }
        Self { items }
    }
}

#[inline]
fn sinc_filter(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let x = x * std::f64::consts::PI;
        x.sin() / x
    }
}

#[inline]
fn lanczos_filter(x: f64) -> f64 {
    if (-3.0..3.0).contains(&x) {
        sinc_filter(x) * sinc_filter(x / 3.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_negative_is_clipped() {
        let mut dst = RgbaImage::filled(100, 100, [0, 0, 0, 255]);
        let src = RgbaImage::filled(20, 20, [255, 0, 0, 255]);
        dst.blend(&src, -5, -5);
        assert_eq!(&dst.get_pixel(0, 0)[..3], &[255, 0, 0]);
        assert_eq!(&dst.get_pixel(14, 14)[..3], &[255, 0, 0]);
        assert_eq!(&dst.get_pixel(15, 15)[..3], &[0, 0, 0]);
    }

    #[test]
    fn blend_fully_outside() {
        let mut dst = RgbaImage::filled(10, 10, [0, 0, 0, 255]);
        let src = RgbaImage::filled(5, 5, [255, 0, 0, 255]);
        dst.blend(&src, -50, 0);
        dst.blend(&src, 0, -50);
        assert_eq!(&dst.get_pixel(0, 0)[..3], &[0, 0, 0]);
        assert_eq!(dst.get_pixel(0, 0)[3], 255);
    }

    #[test]
    fn crop_alpha_keeps_fully_transparent() {
        let img = RgbaImage::new(10, 10);
        assert_eq!(img.crop_alpha(), img);
        let mut img = RgbaImage::new(10, 10);
        let o = img.pixel_offset(3, 4);
        img.data[o + 3] = 9;
        let c = img.crop_alpha();
        assert_eq!((c.width, c.height), (1, 1));
    }
}
