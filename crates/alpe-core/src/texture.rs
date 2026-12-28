//! Texture2D decoding, mirroring UnityPy's `Texture2DConverter.parse_image_data`.
//!
//! Block codecs (BCn / ETC / EAC / ATC / PVRTC / ASTC / Crunch) are delegated to
//! `texture2ddecoder`; raw pixel formats are converted here. The result is an
//! RGBA image with the same orientation UnityPy produces by default
//! (`flip=True` → the decoded rows are flipped top-to-bottom).

use crate::image::RgbaImage;
use anyhow::{anyhow, bail, Result};

// Unity TextureFormat values (UnityPy.enums.TextureFormat).
pub const TF_ALPHA8: i32 = 1;
pub const TF_ARGB4444: i32 = 2;
pub const TF_RGB24: i32 = 3;
pub const TF_RGBA32: i32 = 4;
pub const TF_ARGB32: i32 = 5;
pub const TF_ARGBFLOAT: i32 = 6;
pub const TF_RGB565: i32 = 7;
pub const TF_BGR24: i32 = 8;
pub const TF_R16: i32 = 9;
pub const TF_DXT1: i32 = 10;
pub const TF_DXT3: i32 = 11;
pub const TF_DXT5: i32 = 12;
pub const TF_RGBA4444: i32 = 13;
pub const TF_BGRA32: i32 = 14;
pub const TF_RHALF: i32 = 15;
pub const TF_RGHALF: i32 = 16;
pub const TF_RGBAHALF: i32 = 17;
pub const TF_RFLOAT: i32 = 18;
pub const TF_RGFLOAT: i32 = 19;
pub const TF_RGBAFLOAT: i32 = 20;
pub const TF_RGB9E5FLOAT: i32 = 22;
pub const TF_BC6H: i32 = 24;
pub const TF_BC7: i32 = 25;
pub const TF_BC4: i32 = 26;
pub const TF_BC5: i32 = 27;
pub const TF_DXT1_CRUNCHED: i32 = 28;
pub const TF_DXT5_CRUNCHED: i32 = 29;
pub const TF_PVRTC_RGB2: i32 = 30;
pub const TF_PVRTC_RGBA2: i32 = 31;
pub const TF_PVRTC_RGB4: i32 = 32;
pub const TF_PVRTC_RGBA4: i32 = 33;
pub const TF_ETC_RGB4: i32 = 34;
pub const TF_ATC_RGB4: i32 = 35;
pub const TF_ATC_RGBA8: i32 = 36;
pub const TF_EAC_R: i32 = 41;
pub const TF_EAC_R_SIGNED: i32 = 42;
pub const TF_EAC_RG: i32 = 43;
pub const TF_EAC_RG_SIGNED: i32 = 44;
pub const TF_ETC2_RGB: i32 = 45;
pub const TF_ETC2_RGBA1: i32 = 46;
pub const TF_ETC2_RGBA8: i32 = 47;
pub const TF_ASTC_RGB_4X4: i32 = 48;
pub const TF_ASTC_RGBA_4X4: i32 = 54;
pub const TF_ETC_RGB4_3DS: i32 = 60;
pub const TF_ETC_RGBA8_3DS: i32 = 61;
pub const TF_RG16: i32 = 62;
pub const TF_R8: i32 = 63;
pub const TF_ETC_RGB4_CRUNCHED: i32 = 64;
pub const TF_ETC2_RGBA8_CRUNCHED: i32 = 65;
pub const TF_ASTC_HDR_4X4: i32 = 66;
pub const TF_ASTC_HDR_12X12: i32 = 71;
pub const TF_RG32: i32 = 72;
pub const TF_RGB48: i32 = 73;
pub const TF_RGBA64: i32 = 74;
pub const TF_R8_SIGNED: i32 = 75;
pub const TF_RG16_SIGNED: i32 = 76;
pub const TF_RGB24_SIGNED: i32 = 77;
pub const TF_RGBA32_SIGNED: i32 = 78;
pub const TF_R16_SIGNED: i32 = 79;
pub const TF_RG32_SIGNED: i32 = 80;
pub const TF_RGB48_SIGNED: i32 = 81;
pub const TF_RGBA64_SIGNED: i32 = 82;

fn astc_block_size(format: i32) -> Option<(u32, u32)> {
    let idx = match format {
        48..=53 => (format - 48) as usize,
        54..=59 => (format - 54) as usize,
        66..=71 => (format - 66) as usize,
        _ => return None,
    };
    const SIZES: [(u32, u32); 6] = [(4, 4), (5, 5), (6, 6), (8, 8), (10, 10), (12, 12)];
    Some(SIZES[idx])
}

/// Block size used for padding / sizing (UnityPy `TEXTURE_FORMAT_BLOCK_SIZE_TABLE`).
pub fn block_size(format: i32) -> Option<(u32, u32)> {
    if let Some(b) = astc_block_size(format) {
        return Some(b);
    }
    match format {
        TF_DXT1 | TF_DXT3 | TF_DXT5 | TF_BC6H | TF_BC7 | TF_BC4 | TF_BC5 | TF_DXT1_CRUNCHED
        | TF_DXT5_CRUNCHED | TF_ETC_RGB4 | TF_EAC_R | TF_EAC_R_SIGNED
        | TF_EAC_RG | TF_EAC_RG_SIGNED | TF_ETC2_RGB | TF_ETC2_RGBA1 | TF_ETC2_RGBA8
        | TF_ETC_RGB4_3DS | TF_ETC_RGBA8_3DS | TF_ETC_RGB4_CRUNCHED | TF_ETC2_RGBA8_CRUNCHED => {
            Some((4, 4))
        }
        // ATC is not in UnityPy's block-size table: no padding (decoder clips).

        TF_PVRTC_RGB2 | TF_PVRTC_RGBA2 => Some((8, 4)),
        TF_PVRTC_RGB4 | TF_PVRTC_RGBA4 => Some((4, 4)),
        _ => None,
    }
}

fn pad_dim(value: u32, pad_by: u32) -> u32 {
    let rem = value % pad_by;
    if rem != 0 {
        value + pad_by - rem
    } else {
        value
    }
}

/// `get_compressed_image_size`: padded (block-aligned) dimensions.
pub fn padded_size(width: u32, height: u32, format: i32) -> (u32, u32) {
    match block_size(format) {
        Some((bw, bh)) => (pad_dim(width, bw), pad_dim(height, bh)),
        None => (width, height),
    }
}

fn is_crunched(format: i32) -> bool {
    matches!(
        format,
        TF_DXT1_CRUNCHED | TF_DXT5_CRUNCHED | TF_ETC_RGB4_CRUNCHED | TF_ETC2_RGBA8_CRUNCHED
    )
}

/// Decode texture bytes to RGBA, flipping vertically like UnityPy's default
/// `Texture2D.image`.
pub fn decode_texture(
    data: &[u8],
    width: u32,
    height: u32,
    format: i32,
    version: (u16, u16),
) -> Result<RgbaImage> {
    decode_texture_flip(data, width, height, format, version, true)
}

pub fn decode_texture_flip(
    data: &[u8],
    width: u32,
    height: u32,
    format: i32,
    version: (u16, u16),
    flip: bool,
) -> Result<RgbaImage> {
    if width == 0 || height == 0 {
        return Ok(RgbaImage::new(0, 0));
    }
    if data.is_empty() {
        bail!("Texture2D has no image data");
    }
    let (pw, ph) = padded_size(width, height, format);
    // Third-party block decoders (BC6H / ASTC / crunched) may panic on
    // malformed or truncated data; never let that take down a worker thread.
    let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        decode_raw(data, pw, ph, format, version)
    }));
    let mut img = match decoded {
        Ok(r) => r?,
        Err(_) => bail!("texture decode failed: decoder panicked (format {format})"),
    };
    if pw != width || ph != height {
        img = img.crop(0, 0, width as i64, height as i64);
    }
    if flip {
        flip_vertical(&mut img);
    }
    Ok(img)
}

pub fn flip_vertical(img: &mut RgbaImage) {
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 || h == 0 {
        return;
    }
    let row = w * 4;
    for y in 0..h / 2 {
        let a = y * row;
        let b = (h - 1 - y) * row;
        for i in 0..row {
            img.data.swap(a + i, b + i);
        }
    }
}

fn u32_rgba(buf: &[u32], w: u32, h: u32) -> RgbaImage {
    let n = (w as usize) * (h as usize);
    let mut out = vec![0u8; n * 4];
    for i in 0..n {
        let p = buf[i];
        // texture2ddecoder stores pixels as u32::from_le_bytes([b, g, r, a]).
        out[i * 4] = ((p >> 16) & 0xff) as u8;
        out[i * 4 + 1] = ((p >> 8) & 0xff) as u8;
        out[i * 4 + 2] = (p & 0xff) as u8;
        out[i * 4 + 3] = ((p >> 24) & 0xff) as u8;
    }
    RgbaImage::from_rgba(w, h, out)
}

fn make_buf(w: u32, h: u32) -> Vec<u32> {
    vec![0u32; (w as usize) * (h as usize)]
}

fn run_decoder<F>(w: u32, h: u32, f: F) -> Result<RgbaImage>
where
    F: FnOnce(&mut Vec<u32>) -> std::result::Result<(), &'static str>,
{
    let mut buf = make_buf(w, h);
    f(&mut buf).map_err(|e| anyhow!("texture decode failed: {e}"))?;
    Ok(u32_rgba(&buf, w, h))
}

fn bcn4_gray(buf: &[u32], w: u32, h: u32) -> RgbaImage {
    let n = (w as usize) * (h as usize);
    let mut out = vec![0u8; n * 4];
    for i in 0..n {
        // BC4 writes the decoded value into the R channel; UnityPy decodes it
        // as an "L" image and converts to RGBA (gray, opaque).
        let v = ((buf[i] >> 16) & 0xff) as u8;
        out[i * 4] = v;
        out[i * 4 + 1] = v;
        out[i * 4 + 2] = v;
        out[i * 4 + 3] = 255;
    }
    RgbaImage::from_rgba(w, h, out)
}

/// EAC alpha modifier table (ETC2_ALPHA_MOD_TABLE).
const EAC_MOD_TABLE: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];
const EAC_WRITE_ORDER: [usize; 16] = [15, 11, 7, 3, 14, 10, 6, 2, 13, 9, 5, 1, 12, 8, 4, 0];

fn eac_block(data: &[u8], signed: bool, out: &mut [u8; 16]) {
    let base: i32 = if signed {
        (data[0] as i8) as i32
    } else {
        data[0] as i32
    };
    let mut mult: i32 = ((data[1] >> 1) & 0x78) as i32;
    if mult == 0 {
        mult = 1;
    }
    let table = &EAC_MOD_TABLE[(data[1] & 0x0f) as usize];
    // The C++ reference reads the 8-byte block big-endian (`bton64`), which
    // leaves the header bits at the top of the word; keep that exact order.
    let word = u64::from_be_bytes(data[0..8].try_into().unwrap());
    let bias = if signed { 1023 } else { 4 };
    for i in 0..16 {
        let m = table[((word >> (3 * i)) & 7) as usize];
        let val = base * 8 + mult * m + bias;
        out[EAC_WRITE_ORDER[i]] = if val < 0 {
            0
        } else if val >= 2048 {
            255
        } else {
            (val >> 3) as u8
        };
    }
}

/// EAC_R / EAC_RG. UnityPy feeds decoder output (BGRA) into an RGBA image:
/// the first sub-block of a block becomes the R channel, the second the G
/// channel.
fn decode_eac_py(data: &[u8], w: u32, h: u32, signed: bool, two: bool) -> Result<RgbaImage> {
    let bw = (w as usize + 3) / 4;
    let bh = (h as usize + 3) / 4;
    let stride = if two { 16 } else { 8 };
    let need_len = bw * bh * stride;
    if data.len() < need_len {
        bail!(
            "texture data too short: need {need_len} bytes, got {}",
            data.len()
        );
    }
    let wu = w as usize;
    let hu = h as usize;
    let mut out = vec![0u8; wu * hu * 4];
    for i in 3..out.len() {
        if i % 4 == 3 {
            out[i] = 255;
        }
    }
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * stride;
            let mut r = [0u8; 16];
            eac_block(&data[off..off + 8], signed, &mut r);
            let mut g = [0u8; 16];
            if two {
                eac_block(&data[off + 8..off + 16], signed, &mut g);
            }
            for py in 0..4 {
                let y = by * 4 + py;
                if y >= hu {
                    continue;
                }
                for px in 0..4 {
                    let x = bx * 4 + px;
                    if x >= wu {
                        continue;
                    }
                    let o = (y * wu + x) * 4;
                    out[o] = r[py * 4 + px];
                    out[o + 1] = g[py * 4 + px];
                }
            }
        }
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

fn atc_expand5(v: u32) -> u32 {
    (v << 3) | (v >> 2)
}

fn atc_expand6(v: u32) -> u32 {
    (v << 2) | (v >> 4)
}

/// Decode one ATC color block (8 bytes) into 16 RGBA pixels (raster order).
fn atc_color_block(data: &[u8], out: &mut [u8]) {
    let c0 = u16::from_le_bytes([data[0], data[1]]) as u32;
    let c1 = u16::from_le_bytes([data[2], data[3]]) as u32;
    let idx = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    // c0 is RGB555 (bit 15 = mode), c1 is RGB565 (bit 15 = R's top bit).
    let c0c = [
        atc_expand5((c0 >> 10) & 0x1f),
        atc_expand5((c0 >> 5) & 0x1f),
        atc_expand5(c0 & 0x1f),
    ];
    let c1c = [
        atc_expand5((c1 >> 11) & 0x1f),
        atc_expand6((c1 >> 5) & 0x3f),
        atc_expand5(c1 & 0x1f),
    ];
    let colors: [[u32; 3]; 4] = if c0 & 0x8000 == 0 {
        [
            c0c,
            [
                (5 * c0c[0] + 3 * c1c[0]) / 8,
                (5 * c0c[1] + 3 * c1c[1]) / 8,
                (5 * c0c[2] + 3 * c1c[2]) / 8,
            ],
            [
                (3 * c0c[0] + 5 * c1c[0]) / 8,
                (3 * c0c[1] + 5 * c1c[1]) / 8,
                (3 * c0c[2] + 5 * c1c[2]) / 8,
            ],
            c1c,
        ]
    } else {
        [
            [0, 0, 0],
            [
                c0c[0].saturating_sub(c1c[0] / 4),
                c0c[1].saturating_sub(c1c[1] / 4),
                c0c[2].saturating_sub(c1c[2] / 4),
            ],
            c0c,
            c1c,
        ]
    };
    for i in 0..16 {
        let c = colors[((idx >> (2 * i)) & 3) as usize];
        out[i * 4] = c[0] as u8;
        out[i * 4 + 1] = c[1] as u8;
        out[i * 4 + 2] = c[2] as u8;
        out[i * 4 + 3] = 255;
    }
}

fn bc3_alpha_block(data: &[u8]) -> [u8; 16] {
    let mut a = [data[0] as u16, data[1] as u16, 0, 0, 0, 0, 0, 0];
    if a[0] > a[1] {
        a[2] = (a[0] * 6 + a[1]) / 7;
        a[3] = (a[0] * 5 + a[1] * 2) / 7;
        a[4] = (a[0] * 4 + a[1] * 3) / 7;
        a[5] = (a[0] * 3 + a[1] * 4) / 7;
        a[6] = (a[0] * 2 + a[1] * 5) / 7;
        a[7] = (a[0] + a[1] * 6) / 7;
    } else {
        a[2] = (a[0] * 4 + a[1]) / 5;
        a[3] = (a[0] * 3 + a[1] * 2) / 5;
        a[4] = (a[0] * 2 + a[1] * 3) / 5;
        a[5] = (a[0] + a[1] * 4) / 5;
        a[6] = 0;
        a[7] = 255;
    }
    let d = u64::from_le_bytes(data[0..8].try_into().unwrap()) >> 16;
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = a[((d >> (3 * i)) & 7) as usize] as u8;
    }
    out
}

fn decode_atc_py(data: &[u8], w: u32, h: u32, alpha: bool) -> Result<RgbaImage> {
    let bw = (w as usize + 3) / 4;
    let bh = (h as usize + 3) / 4;
    let stride = if alpha { 16 } else { 8 };
    let need_len = bw * bh * stride;
    if data.len() < need_len {
        bail!(
            "texture data too short: need {need_len} bytes, got {}",
            data.len()
        );
    }
    let wu = w as usize;
    let hu = h as usize;
    let mut out = vec![0u8; wu * hu * 4];
    let mut color = [0u8; 64];
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * stride;
            // ATC_RGBA8 stores the BC3 alpha block first, then the color block.
            let (color_slice, alpha_slice) = if alpha {
                (&data[off + 8..off + 16], Some(&data[off..off + 8]))
            } else {
                (&data[off..off + 8], None)
            };
            atc_color_block(color_slice, &mut color);
            let al = match alpha_slice {
                Some(s) => bc3_alpha_block(s),
                None => [255u8; 16],
            };
            for py in 0..4 {
                let y = by * 4 + py;
                if y >= hu {
                    continue;
                }
                for px in 0..4 {
                    let x = bx * 4 + px;
                    if x >= wu {
                        continue;
                    }
                    let i = py * 4 + px;
                    let o = (y * wu + x) * 4;
                    out[o..o + 3].copy_from_slice(&color[i * 4..i * 4 + 3]);
                    out[o + 3] = al[i];
                }
            }
        }
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

/// Raw 8-bit channels picked from each pixel. `offsets` are byte positions in
/// the source pixel (or `None` for a constant), plus optional channel swap.
fn decode_raw(data: &[u8], w: u32, h: u32, format: i32, version: (u16, u16)) -> Result<RgbaImage> {
    let n = (w as usize) * (h as usize);
    match format {
        // ---- crunched: handled by the decoders directly
        f if is_crunched(f) => {
            let use_unity = version.0 > 2017
                || (version.0 == 2017 && version.1 >= 3)
                || f == TF_ETC_RGB4_CRUNCHED
                || f == TF_ETC2_RGBA8_CRUNCHED;
            run_decoder(w, h, |buf| {
                if use_unity {
                    texture2ddecoder::decode_unity_crunch(data, w as usize, h as usize, buf)
                } else {
                    texture2ddecoder::decode_crunch(data, w as usize, h as usize, buf)
                }
            })
        }
        // ---- BCn
        TF_DXT1 => run_decoder(w, h, |b| texture2ddecoder::decode_bc1a(data, w as usize, h as usize, b)),
        TF_DXT3 => decode_bc2_pillow(data, w, h),
        TF_DXT5 => decode_bc3_pillow(data, w, h),
        TF_BC4 => {
            let mut buf = make_buf(w, h);
            texture2ddecoder::decode_bc4(data, w as usize, h as usize, &mut buf)
                .map_err(|e| anyhow!("texture decode failed: {e}"))?;
            Ok(bcn4_gray(&buf, w, h))
        }
        TF_BC5 => run_decoder(w, h, |b| texture2ddecoder::decode_bc5(data, w as usize, h as usize, b)),
        TF_BC6H => run_decoder(w, h, |b| {
            texture2ddecoder::decode_bc6_unsigned(data, w as usize, h as usize, b)
        }),
        TF_BC7 => run_decoder(w, h, |b| texture2ddecoder::decode_bc7(data, w as usize, h as usize, b)),
        // ---- ETC / EAC
        TF_ETC_RGB4 | TF_ETC_RGB4_3DS | TF_ETC_RGBA8_3DS => {
            run_decoder(w, h, |b| texture2ddecoder::decode_etc1(data, w as usize, h as usize, b))
        }
        TF_ETC2_RGB => {
            run_decoder(w, h, |b| texture2ddecoder::decode_etc2_rgb(data, w as usize, h as usize, b))
        }
        TF_ETC2_RGBA1 => {
            run_decoder(w, h, |b| texture2ddecoder::decode_etc2_rgba1(data, w as usize, h as usize, b))
        }
        TF_ETC2_RGBA8 => {
            run_decoder(w, h, |b| texture2ddecoder::decode_etc2_rgba8(data, w as usize, h as usize, b))
        }
        // EAC: ported from texture2ddecoder's C++ reference with the index
        // word shifted right by 16 bits (the 48-bit pixel-index stream starts
        // after the two header bytes).
        TF_EAC_R => decode_eac_py(data, w, h, false, false),
        TF_EAC_R_SIGNED => decode_eac_py(data, w, h, true, false),
        TF_EAC_RG => decode_eac_py(data, w, h, false, true),
        TF_EAC_RG_SIGNED => decode_eac_py(data, w, h, true, true),
        // ---- ATC
        TF_ATC_RGB4 => decode_atc_py(data, w, h, false),
        TF_ATC_RGBA8 => decode_atc_py(data, w, h, true),
        // ---- PVRTC
        TF_PVRTC_RGB2 | TF_PVRTC_RGBA2 | TF_PVRTC_RGB4 | TF_PVRTC_RGBA4 => {
            let is2bpp = format == TF_PVRTC_RGB2 || format == TF_PVRTC_RGBA2;
            run_decoder(w, h, |b| {
                texture2ddecoder::decode_pvrtc(data, w as usize, h as usize, b, is2bpp)
            })
        }
        // ---- ASTC (HDR formats reuse the LDR decoder; they are not used by
        //      the game's PC bundles)
        f if astc_block_size(f).is_some() => {
            let (bw, bh) = astc_block_size(f).unwrap();
            run_decoder(w, h, |b| {
                texture2ddecoder::decode_astc(
                    data,
                    w as usize,
                    h as usize,
                    bw as usize,
                    bh as usize,
                    b,
                )
            })
        }
        // ---- raw pixel formats
        TF_ALPHA8 => {
            need(data, n, format)?;
            let mut out = vec![0u8; n * 4];
            for i in 0..n {
                out[i * 4 + 3] = data[i];
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBA32 => {
            need(data, n * 4, format)?;
            Ok(RgbaImage::from_rgba(w, h, data[..n * 4].to_vec()))
        }
        TF_BGRA32 => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_ARGB32 => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                out.extend_from_slice(&[px[1], px[2], px[3], px[0]]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB24 => {
            need(data, n * 3, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 3].chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_BGR24 => {
            need(data, n * 3, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 3].chunks_exact(3) {
                out.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB565 => {
            need(data, n * 2, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([px[0], px[1]]);
                let r5 = ((v >> 11) & 0x1f) as u8;
                let g6 = ((v >> 5) & 0x3f) as u8;
                let b5 = (v & 0x1f) as u8;
                out.extend_from_slice(&[
                    (r5 as u32 * 255 / 31) as u8,
                    (g6 as u32 * 255 / 63) as u8,
                    (b5 as u32 * 255 / 31) as u8,
                    255,
                ]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_ARGB4444 => {
            need(data, n * 2, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([px[0], px[1]]);
                let a = ((v >> 12) & 0xf) as u8;
                let r = ((v >> 8) & 0xf) as u8;
                let g = ((v >> 4) & 0xf) as u8;
                let b = (v & 0xf) as u8;
                out.extend_from_slice(&[r * 17, g * 17, b * 17, a * 17]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBA4444 => {
            need(data, n * 2, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 2].chunks_exact(2) {
                let v = u16::from_le_bytes([px[0], px[1]]);
                let r = ((v >> 12) & 0xf) as u8;
                let g = ((v >> 8) & 0xf) as u8;
                let b = ((v >> 4) & 0xf) as u8;
                let a = (v & 0xf) as u8;
                out.extend_from_slice(&[r * 17, g * 17, b * 17, a * 17]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_R8 => {
            need(data, n, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for &v in &data[..n] {
                out.extend_from_slice(&[v, 0, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_R8_SIGNED => signed_luma8(data, n, w, h, 0),
        TF_R16 => {
            need(data, n * 2, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 2].chunks_exact(2) {
                let v = (u16::from_le_bytes([px[0], px[1]]) >> 8) as u8;
                out.extend_from_slice(&[v, 0, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_R16_SIGNED => {
            need(data, n * 2, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 2].chunks_exact(2) {
                let s = i16::from_le_bytes([px[0], px[1]]);
                let v = (s >> 8).clamp(0, 255) as u8;
                out.extend_from_slice(&[v, 0, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RG16 => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                let r = (u16::from_le_bytes([px[0], px[1]]) >> 8) as u8;
                let g = (u16::from_le_bytes([px[2], px[3]]) >> 8) as u8;
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RG16_SIGNED => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                let r = (i16::from_le_bytes([px[0], px[1]]) >> 8).clamp(0, 255) as u8;
                let g = (i16::from_le_bytes([px[2], px[3]]) >> 8).clamp(0, 255) as u8;
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RG32 => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                let r = (f32::from_le_bytes(px[0..4].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let g = (f32::from_le_bytes(px[4..8].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RG32_SIGNED => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                let r = (f32::from_le_bytes(px[0..4].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                let g = (f32::from_le_bytes(px[4..8].try_into().unwrap()).clamp(0.0, 1.0) * 255.0) as u8;
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB48 => {
            need(data, n * 6, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 6].chunks_exact(6) {
                out.extend_from_slice(&[px[1], px[3], px[5], 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBA64 => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                out.extend_from_slice(&[px[1], px[3], px[5], px[7]]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB48_SIGNED => {
            need(data, n * 6, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 6].chunks_exact(6) {
                let r = (i16::from_le_bytes([px[0], px[1]]) >> 8).clamp(0, 255) as u8;
                let g = (i16::from_le_bytes([px[2], px[3]]) >> 8).clamp(0, 255) as u8;
                let b = (i16::from_le_bytes([px[4], px[5]]) >> 8).clamp(0, 255) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBA64_SIGNED => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                let r = (i16::from_le_bytes([px[0], px[1]]) >> 8).clamp(0, 255) as u8;
                let g = (i16::from_le_bytes([px[2], px[3]]) >> 8).clamp(0, 255) as u8;
                let b = (i16::from_le_bytes([px[4], px[5]]) >> 8).clamp(0, 255) as u8;
                let a = (i16::from_le_bytes([px[6], px[7]]) >> 8).clamp(0, 255) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB24_SIGNED => signed_rgb8(data, n, w, h),
        TF_RGBA32_SIGNED => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                for &b in px {
                    out.push((b as i8).max(0) as u8);
                }
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        // ---- half / float formats
        TF_RHALF => half_channel(data, n, w, h, 1),
        TF_RGHALF => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                let r = half_to_u8(u16::from_le_bytes([px[0], px[1]]));
                let g = half_to_u8(u16::from_le_bytes([px[2], px[3]]));
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBAHALF => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                let r = half_to_u8(u16::from_le_bytes([px[0], px[1]]));
                let g = half_to_u8(u16::from_le_bytes([px[2], px[3]]));
                let b = half_to_u8(u16::from_le_bytes([px[4], px[5]]));
                out.extend_from_slice(&[r, g, b, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RFLOAT => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                let v = float_to_u8(f32::from_le_bytes(px.try_into().unwrap()));
                out.extend_from_slice(&[v, 0, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGFLOAT => {
            need(data, n * 8, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 8].chunks_exact(8) {
                let r = float_to_u8(f32::from_le_bytes(px[0..4].try_into().unwrap()));
                let g = float_to_u8(f32::from_le_bytes(px[4..8].try_into().unwrap()));
                out.extend_from_slice(&[r, g, 0, 255]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_ARGBFLOAT => {
            // UnityPy: raw "RGBAF" then swap (2,1,0,3).
            need(data, n * 16, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 16].chunks_exact(16) {
                let ch: Vec<u8> = (0..4)
                    .map(|i| float_to_u8(f32::from_le_bytes(px[i * 4..i * 4 + 4].try_into().unwrap())))
                    .collect();
                out.extend_from_slice(&[ch[2], ch[1], ch[0], ch[3]]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGBAFLOAT => {
            need(data, n * 16, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 16].chunks_exact(16) {
                for i in 0..4 {
                    out.push(float_to_u8(f32::from_le_bytes(
                        px[i * 4..i * 4 + 4].try_into().unwrap(),
                    )));
                }
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        TF_RGB9E5FLOAT => {
            need(data, n * 4, format)?;
            let mut out = Vec::with_capacity(n * 4);
            for px in data[..n * 4].chunks_exact(4) {
                let v = u32::from_le_bytes(px.try_into().unwrap());
                let scale = ((v >> 27) & 0x1f) as i32;
                let scaleb = 2.0f64.powi(scale - 24) * 255.0;
                let b = ((v >> 18) & 0x1ff) as f64 * scaleb;
                let g = ((v >> 9) & 0x1ff) as f64 * scaleb;
                let r = (v & 0x1ff) as f64 * scaleb;
                out.extend_from_slice(&[
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                    255,
                ]);
            }
            Ok(RgbaImage::from_rgba(w, h, out))
        }
        other => bail!("Not implemented texture format: {other}"),
    }
}

/// Pillow `decode_565` (bit replication, not floor(x*255/max)).
fn expand565(x: u16) -> [u8; 3] {
    let mut r = ((x & 0xf800) >> 8) as u32;
    r |= r >> 5;
    let mut g = ((x & 0x07e0) >> 3) as u32;
    g |= g >> 6;
    let mut b = ((x & 0x001f) << 3) as u32;
    b |= b >> 5;
    [r as u8, g as u8, b as u8]
}

/// Pillow `decode_bc1_color(..., separate_alpha=1)`: BC2/BC3 always use the
/// four-color interpolation mode.
fn bc_color_pixels(block: &[u8]) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let p0 = expand565(c0);
    let p1 = expand565(c1);
    let mut pal = [[0u8; 4]; 4];
    pal[0] = [p0[0], p0[1], p0[2], 255];
    pal[1] = [p1[0], p1[1], p1[2], 255];
    for c in 0..3 {
        pal[2][c] = ((2 * p0[c] as u32 + p1[c] as u32) / 3) as u8;
        pal[3][c] = ((p0[c] as u32 + 2 * p1[c] as u32) / 3) as u8;
    }
    pal[2][3] = 255;
    pal[3][3] = 255;
    let mut out = [[0u8; 4]; 16];
    for n in 0..4 {
        let row = block[4 + n];
        for o in 0..4 {
            let cw = ((row >> (2 * o)) & 3) as usize;
            out[n * 4 + o] = pal[cw];
        }
    }
    out
}

fn blit_block(out: &mut RgbaImage, bx: usize, by: usize, px: &[[u8; 4]; 16]) {
    for (i, p) in px.iter().enumerate() {
        let x = (bx * 4 + (i % 4)) as u32;
        let y = (by * 4 + (i / 4)) as u32;
        if x < out.width && y < out.height {
            let o = out.pixel_offset(x, y);
            out.data[o..o + 4].copy_from_slice(p);
        }
    }
}

fn block_grid(data: &[u8], w: u32, h: u32, block_bytes: usize) -> Result<(usize, usize)> {
    let bx = (w as usize).div_ceil(4);
    let by = (h as usize).div_ceil(4);
    if data.len() < bx * by * block_bytes {
        bail!("texture decode failed: Not enough data to decode image!");
    }
    Ok((bx, by))
}

/// DXT3 / BC2 exactly like Pillow's `bcn 2` (RGBA).
fn decode_bc2_pillow(data: &[u8], w: u32, h: u32) -> Result<RgbaImage> {
    let (bx_n, by_n) = block_grid(data, w, h, 16)?;
    let mut out = RgbaImage::new(w, h);
    for by in 0..by_n {
        for bx in 0..bx_n {
            let off = (by * bx_n + bx) * 16;
            let block = &data[off..off + 16];
            let mut px = bc_color_pixels(&block[8..16]);
            for (n, p) in px.iter_mut().enumerate() {
                let byte = block[n / 2];
                let av = if n % 2 == 0 { byte & 0x0f } else { byte >> 4 };
                p[3] = (av << 4) | av;
            }
            blit_block(&mut out, bx, by, &px);
        }
    }
    Ok(out)
}

/// DXT5 / BC3 exactly like Pillow's `bcn 3` (RGBA).
fn decode_bc3_pillow(data: &[u8], w: u32, h: u32) -> Result<RgbaImage> {
    let (bx_n, by_n) = block_grid(data, w, h, 16)?;
    let mut out = RgbaImage::new(w, h);
    for by in 0..by_n {
        for bx in 0..bx_n {
            let off = (by * bx_n + bx) * 16;
            let block = &data[off..off + 16];
            let mut px = bc_color_pixels(&block[8..16]);
            let a0 = block[0] as u16;
            let a1 = block[1] as u16;
            let mut a = [0u16; 8];
            a[0] = a0;
            a[1] = a1;
            if a0 > a1 {
                a[2] = (6 * a0 + a1) / 7;
                a[3] = (5 * a0 + 2 * a1) / 7;
                a[4] = (4 * a0 + 3 * a1) / 7;
                a[5] = (3 * a0 + 4 * a1) / 7;
                a[6] = (2 * a0 + 5 * a1) / 7;
                a[7] = (a0 + 6 * a1) / 7;
            } else {
                a[2] = (4 * a0 + a1) / 5;
                a[3] = (3 * a0 + 2 * a1) / 5;
                a[4] = (2 * a0 + 3 * a1) / 5;
                a[5] = (a0 + 4 * a1) / 5;
                a[6] = 0;
                a[7] = 255;
            }
            let lut = u64::from_le_bytes([
                block[2], block[3], block[4], block[5], block[6], block[7], 0, 0,
            ]);
            for (n, p) in px.iter_mut().enumerate() {
                let aw = ((lut >> (3 * n)) & 7) as usize;
                p[3] = a[aw] as u8;
            }
            blit_block(&mut out, bx, by, &px);
        }
    }
    Ok(out)
}

fn need(data: &[u8], len: usize, format: i32) -> Result<()> {
    if data.len() < len {
        bail!(
            "texture data too short for format {format}: {} < {}",
            data.len(),
            len
        );
    }
    Ok(())
}

fn signed_luma8(data: &[u8], n: usize, w: u32, h: u32, _: u8) -> Result<RgbaImage> {
    need(data, n, TF_R8_SIGNED)?;
    let mut out = Vec::with_capacity(n * 4);
    for &b in &data[..n] {
        let v = (b as i8).max(0) as u8;
        out.extend_from_slice(&[v, 0, 0, 255]);
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

fn signed_rgb8(data: &[u8], n: usize, w: u32, h: u32) -> Result<RgbaImage> {
    need(data, n * 3, TF_RGB24_SIGNED)?;
    let mut out = Vec::with_capacity(n * 4);
    for px in data[..n * 3].chunks_exact(3) {
        out.extend_from_slice(&[
            (px[0] as i8).max(0) as u8,
            (px[1] as i8).max(0) as u8,
            (px[2] as i8).max(0) as u8,
            255,
        ]);
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

fn half_channel(data: &[u8], n: usize, w: u32, h: u32, channels: usize) -> Result<RgbaImage> {
    need(data, n * 2 * channels, TF_RHALF)?;
    let mut out = Vec::with_capacity(n * 4);
    for i in 0..n {
        let v = half_to_u8(u16::from_le_bytes([data[i * 2], data[i * 2 + 1]]));
        out.extend_from_slice(&[v, 0, 0, 255]);
    }
    Ok(RgbaImage::from_rgba(w, h, out))
}

/// `half()` in UnityPy: `int(half * 256)` stored into a byte (0..255).
fn half_to_u8(h: u16) -> u8 {
    let f = half_to_f32(h) * 256.0;
    if f.is_nan() {
        return 0;
    }
    f.clamp(0.0, 255.0) as u8
}

fn float_to_u8(f: f32) -> u8 {
    if f.is_nan() {
        return 0;
    }
    (f.clamp(0.0, 1.0) * 255.0) as u8
}

/// IEEE 754 binary16 -> f32.
pub fn half_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            // subnormal: normalize
            let mut e = -1i32;
            let mut m = frac;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3ff;
            let exp32 = (127 - 15 + e + 1) as u32;
            (sign << 31) | (exp32 << 23) | (m << 13)
        }
    } else if exp == 0x1f {
        (sign << 31) | (0xff << 23) | (frac << 13)
    } else {
        (sign << 31) | ((exp + 127 - 15) << 23) | (frac << 13)
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba32_roundtrip_and_flip() {
        let data = vec![
            1, 2, 3, 4, // top-left
            5, 6, 7, 8, // top-right
            9, 10, 11, 12, // bottom-left
            13, 14, 15, 16, // bottom-right
        ];
        let img = decode_texture(&data, 2, 2, TF_RGBA32, (2021, 3)).unwrap();
        // flipped: bottom row first
        assert_eq!(img.get_pixel(0, 0), [9, 10, 11, 12]);
        assert_eq!(img.get_pixel(1, 0), [13, 14, 15, 16]);
        assert_eq!(img.get_pixel(0, 1), [1, 2, 3, 4]);
    }

    #[test]
    fn bgra_and_argb_and_bgr() {
        let img = decode_texture_flip(&[1, 2, 3, 4], 1, 1, TF_BGRA32, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [3, 2, 1, 4]);
        let img = decode_texture_flip(&[1, 2, 3, 4], 1, 1, TF_ARGB32, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [2, 3, 4, 1]);
        let img = decode_texture_flip(&[1, 2, 3], 1, 1, TF_BGR24, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [3, 2, 1, 255]);
    }

    #[test]
    fn rgb565_and_4444() {
        // 0xF800 = pure red
        let img = decode_texture_flip(&[0x00, 0xF8], 1, 1, TF_RGB565, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [255, 0, 0, 255]);
        // ARGB4444: a=f r=0 g=0 b=0 -> 0xF000 (little endian: 0x00, 0xF0)
        let img =
            decode_texture_flip(&[0x00, 0xF0], 1, 1, TF_ARGB4444, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 255]);
        // ARGB4444 red: a=f r=f g=0 b=0 -> 0xFF00 (little endian: 0x00, 0xFF)
        let img =
            decode_texture_flip(&[0x00, 0xFF], 1, 1, TF_ARGB4444, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn bc1_solid_color_block() {
        // BC1 block: color0=0x0000 (black), color1=0xFFFF (white), indices 0 -> color0
        let mut block = vec![0u8; 8];
        block[0] = 0x00;
        block[1] = 0x00;
        block[2] = 0xff;
        block[3] = 0xff;
        let img = decode_texture_flip(&block, 4, 4, TF_DXT1, (2020, 1), false).unwrap();
        // BC1 with color0 <= color1 uses 2-color mode; index 0 = color0 = black.
        assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 255]);
        // all indices = 3 -> transparent black (punch-through alpha, as Pillow bcn1 RGBA)
        let block = [0x00u8, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        let img = decode_texture_flip(&block, 4, 4, TF_DXT1, (2020, 1), false).unwrap();
        assert_eq!(img.get_pixel(0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn padded_size_astc() {
        assert_eq!(padded_size(100, 51, TF_ASTC_RGBA_4X4), (100, 52));
        assert_eq!(padded_size(100, 51, TF_RGBA32), (100, 51));
        assert_eq!(padded_size(100, 51, TF_PVRTC_RGBA2), (104, 52));
    }

    #[test]
    fn half_float_conversion() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_u8(0x3c00), 255); // 1.0*256 clamped to 255
    }
}
