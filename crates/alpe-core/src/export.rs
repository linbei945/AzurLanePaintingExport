//! Rebuilding drawing layers, composition and the export entry point.

use crate::bundle::{drop_overlays, BundleEnv};
use crate::faces::{load_faces, slot_of};
use crate::geometry::{
    face_layout, fit, layer_size, py_round, py_round_i, Analysis, Fit, Part, V2, ASPECT_TOLERANCE,
};
use crate::image::RgbaImage;
use crate::mesh::{decode_mesh_value, MeshData};
use crate::pngio;
use crate::source::{safe_name, Source};
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Per-painting texture / rebuilt-layer caches.
#[derive(Default)]
pub struct ImageStore {
    textures: HashMap<(usize, i64), Option<Arc<RgbaImage>>>,
    rebuilt: HashMap<usize, Option<(Arc<RgbaImage>, bool)>>,
    meshes: HashMap<usize, Option<MeshData>>,
}

impl ImageStore {
    pub fn new() -> Self {
        Self::default()
    }
}

fn part_texture_ptr(env: &BundleEnv, part: &Part) -> Option<(usize, i64)> {
    if let Some(t) = part.texture {
        return Some(t);
    }
    let sp = part.sprite?;
    let sprite = env.read_pptr_resolved(sp).ok()?;
    let rd = sprite.get("m_RD")?;
    let tex = rd.get("texture")?;
    env.resolve_value_pptr(sp.0, tex)
}

fn get_texture(
    env: &BundleEnv,
    ptr: (usize, i64),
    store: &mut ImageStore,
) -> Option<Arc<RgbaImage>> {
    if let Some(v) = store.textures.get(&ptr) {
        return v.clone();
    }
    let img = crate::faces::texture_from_ptr(env, ptr).map(Arc::new);
    store.textures.insert(ptr, img.clone());
    img
}

/// Rebuild one MeshImage part as a y-down image.
pub fn rebuild_part(
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
) -> Option<Arc<RgbaImage>> {
    rebuild_part_info(env, analysis, idx, store).map(|(img, _)| img)
}

/// Rebuild one layer; the flag tells whether its image came from the mesh.
pub fn rebuild_part_info(
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
) -> Option<(Arc<RgbaImage>, bool)> {
    if let Some(cached) = store.rebuilt.get(&idx) {
        return cached.clone();
    }
    let part = &analysis.parts[idx];
    let tex = part_texture_ptr(env, part).and_then(|p| get_texture(env, p, store));
    let result: Option<(Arc<RgbaImage>, bool)> = match (part.mesh, tex.as_ref()) {
        (Some(mesh_ptr), Some(tex_img)) => match rebuild_from_mesh(env, part, mesh_ptr, tex_img) {
            Some(img) => Some((Arc::new(img), true)),
            None => Some((tex.clone().unwrap(), false)),
        },
        _ => tex.map(|t| (t, false)),
    };
    store.rebuilt.insert(idx, result.clone());
    result
}

fn decode_mesh(env: &BundleEnv, mesh_ptr: (usize, i64)) -> Option<MeshData> {
    let val = env.read_pptr_resolved(mesh_ptr).ok()?;
    let lsf = env.sfs.get(mesh_ptr.0)?;
    let version = (lsf.unity_version.major, lsf.unity_version.minor);
    decode_mesh_value(env, mesh_ptr.0, &val, version).ok()
}

fn mesh_of(env: &BundleEnv, part: &Part, idx: usize, store: &mut ImageStore) -> Option<MeshData> {
    if let Some(v) = store.meshes.get(&idx) {
        return v.clone();
    }
    let mesh = part.mesh.and_then(|p| decode_mesh(env, p));
    store.meshes.insert(idx, mesh.clone());
    mesh
}

/// Premultiplied-alpha bilinear sample (uv space, v up).
fn sample_tex(tex: &RgbaImage, u: f64, v: f64) -> [u8; 4] {
    let (w, h) = (tex.width as i32, tex.height as i32);
    if w <= 0 || h <= 0 {
        return [0, 0, 0, 0];
    }
    let fx = (u * w as f64 - 0.5).clamp(0.0, (w - 1) as f64);
    let fy = ((1.0 - v) * h as f64 - 0.5).clamp(0.0, (h - 1) as f64);
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f64;
    let ty = fy - y0 as f64;
    let p00 = tex.get_pixel(x0 as u32, y0 as u32);
    let p10 = tex.get_pixel(x1 as u32, y0 as u32);
    let p01 = tex.get_pixel(x0 as u32, y1 as u32);
    let p11 = tex.get_pixel(x1 as u32, y1 as u32);
    let mut acc = [0.0_f64; 4];
    for c in 0..4 {
        let v00 = p00[c] as f64 * if c < 3 { p00[3] as f64 / 255.0 } else { 1.0 };
        let v10 = p10[c] as f64 * if c < 3 { p10[3] as f64 / 255.0 } else { 1.0 };
        let v01 = p01[c] as f64 * if c < 3 { p01[3] as f64 / 255.0 } else { 1.0 };
        let v11 = p11[c] as f64 * if c < 3 { p11[3] as f64 / 255.0 } else { 1.0 };
        acc[c] = v00 * (1.0 - tx) * (1.0 - ty)
            + v10 * tx * (1.0 - ty)
            + v01 * (1.0 - tx) * ty
            + v11 * tx * ty;
    }
    let a = acc[3];
    if a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let inv = 255.0 / a;
    [
        (acc[0] * inv).round().clamp(0.0, 255.0) as u8,
        (acc[1] * inv).round().clamp(0.0, 255.0) as u8,
        (acc[2] * inv).round().clamp(0.0, 255.0) as u8,
        a.round().clamp(0.0, 255.0) as u8,
    ]
}

/// Rasterize mesh triangles into a y-down image using barycentric UV
/// interpolation. `verts_px` are the vertex positions in that image's pixel
/// space (0..width, 0..height).
fn rasterize_mesh(
    mesh: &MeshData,
    tex: &RgbaImage,
    verts_px: &[(f64, f64)],
    width: u32,
    height: u32,
) -> RgbaImage {
    let mut out = RgbaImage::new(width, height);
    let fw = width as f64;
    let fh = height as f64;
    let n = mesh.vertices.len();
    use rayon::prelude::*;
    let row_bytes = width as usize * 4;
    out.data
        .par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(py, row)| {
            let sy = py as f64 + 0.5;
            let pyi = py as i64;
            for tri in &mesh.triangles {
                let (a, b, c) = (tri[0], tri[1], tri[2]);
                if a >= n || b >= n || c >= n {
                    continue;
                }
                let (ax, ay) = verts_px[a];
                let (bx, by) = verts_px[b];
                let (cx, cy) = verts_px[c];
                let area = (bx - ax) * (cy - ay) - (cx - ax) * (by - ay);
                if area.abs() < 1e-9 {
                    continue;
                }
                let miny = ay.min(by).min(cy).floor().max(0.0) as i64;
                let maxy = ay.max(by).max(cy).ceil().min(fh) as i64;
                if pyi < miny || pyi >= maxy {
                    continue;
                }
                let minx = ax.min(bx).min(cx).floor().max(0.0) as i64;
                let maxx = ax.max(bx).max(cx).ceil().min(fw) as i64;
                for px in minx..maxx {
                    let sx = px as f64 + 0.5;
                    let w0 = ((bx - sx) * (cy - sy) - (cx - sx) * (by - sy)) / area;
                    let w1 = ((cx - sx) * (ay - sy) - (ax - sx) * (cy - sy)) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < -1e-6 || w1 < -1e-6 || w2 < -1e-6 {
                        continue;
                    }
                    let u = w0 * mesh.uvs[a][0] + w1 * mesh.uvs[b][0] + w2 * mesh.uvs[c][0];
                    let v = w0 * mesh.uvs[a][1] + w1 * mesh.uvs[b][1] + w2 * mesh.uvs[c][1];
                    let rgba = sample_tex(tex, u, v);
                    let o = px as usize * 4;
                    row[o..o + 4].copy_from_slice(&rgba);
                }
            }
        });
    out
}

/// Rebuild one mesh layer at raw-space 1:1 (used by parts/ export).
fn rebuild_from_mesh(
    env: &BundleEnv,
    part: &Part,
    mesh_ptr: (usize, i64),
    tex: &RgbaImage,
) -> Option<RgbaImage> {
    let mesh = decode_mesh(env, mesh_ptr)?;
    let n = mesh.vertices.len();
    if n == 0 || mesh.uvs.len() != n || mesh.triangles.is_empty() {
        return None;
    }
    let max_x = py_trunc(max_coord(mesh.vertices.iter().map(|v| v[0] + part.delta.x))) + 1;
    let max_y = py_trunc(max_coord(mesh.vertices.iter().map(|v| v[1] + part.delta.y))) + 1;
    if max_x <= 0 || max_y <= 0 {
        return None;
    }
    let (width, height) = (max_x as u32, max_y as u32);
    let h = height as f64;
    // mesh coordinates are y-up, images are y-down
    let verts_px: Vec<(f64, f64)> = mesh
        .vertices
        .iter()
        .map(|v| (v[0] + part.delta.x, h - (v[1] + part.delta.y)))
        .collect();
    Some(rasterize_mesh(&mesh, tex, &verts_px, width, height))
}

#[inline]
fn py_trunc(x: f64) -> i64 {
    x as i64
}

fn max_coord<I: Iterator<Item = f64>>(it: I) -> f64 {
    it.fold(f64::NEG_INFINITY, f64::max)
}

/// Pad the rebuilt mesh image to the sprite's declared size (bottom-anchored)
/// when it is smaller and its aspect matches the layer rect.
pub fn pad_to_raw(part: &Part, img: Arc<RgbaImage>) -> Arc<RgbaImage> {
    let tw = (py_round(part.raw_size.x) as i32).max(1);
    let th = (py_round(part.raw_size.y) as i32).max(1);
    if img.width as i32 >= tw && img.height as i32 >= th {
        return img;
    }
    let rect_aspect = if part.size.y != 0.0 {
        part.size.x / part.size.y
    } else {
        0.0
    };
    if rect_aspect > 0.0 && ((tw as f64 / th as f64) / rect_aspect - 1.0).abs() > ASPECT_TOLERANCE {
        return img;
    }
    let cw = tw.max(img.width as i32) as u32;
    let ch = th.max(img.height as i32) as u32;
    let mut canvas = RgbaImage::new(cw, ch);
    canvas.blend(&img, 0, ch as i64 - img.height as i64);
    Arc::new(canvas)
}

/// raw-space -> layout-space affine `(ox, oy, kx, ky)` for a mesh layer:
/// `x = ox + vx * kx`, `y = oy + vy * ky`, with `kx = rectW / rawW` and the
/// `delta_offset` shift. A placeholder raw size, an aspect mismatch between raw
/// and the layer rect, or an exploded mapping falls back to fitting the mesh
/// AABB into the layer rect. The last flag tells whether vertices are already
/// in raw pixel space (delta applied) or only usable as relative coordinates.
fn mesh_affine(part: &Part, mesh: &MeshData) -> (f64, f64, f64, f64, bool) {
    let o = part.transform.origin();
    let s = part.transform.size();
    let (rw, rh) = (part.raw_size.x, part.raw_size.y);
    let aspect_ok = s.x > 0.0
        && s.y > 0.0
        && rw > 0.0
        && rh > 0.0
        && ((rw / rh) / (s.x / s.y) - 1.0).abs() <= ASPECT_TOLERANCE;
    if !part.raw_usable() || !aspect_ok {
        let (ox, oy, kx, ky) = aabb_fit(mesh, o, s);
        return (ox, oy, kx, ky, false);
    }
    let kx = s.x / rw;
    let ky = s.y / rh;
    let ox = o.x + part.delta.x * kx;
    let oy = o.y + part.delta.y * ky;
    let limit = (s.x.abs().max(s.y.abs()) * 4.0).max(4096.0);
    let exploded = mesh.vertices.iter().any(|v| {
        let x = ox + v[0] * kx;
        let y = oy + v[1] * ky;
        (x - o.x).abs() > limit || (y - o.y).abs() > limit
    });
    if exploded {
        let (ox, oy, kx, ky) = aabb_fit(mesh, o, s);
        return (ox, oy, kx, ky, false);
    }
    (ox, oy, kx, ky, true)
}

fn aabb_fit(mesh: &MeshData, o: V2, s: V2) -> (f64, f64, f64, f64) {
    let (mut x0, mut y0, mut x1, mut y1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for v in &mesh.vertices {
        x0 = x0.min(v[0]);
        y0 = y0.min(v[1]);
        x1 = x1.max(v[0]);
        y1 = y1.max(v[1]);
    }
    if x1 > x0 && y1 > y0 && s.x > 0.0 && s.y > 0.0 {
        let kx = s.x / (x1 - x0);
        let ky = s.y / (y1 - y0);
        (o.x - x0 * kx, o.y - y0 * ky, kx, ky)
    } else {
        (o.x, o.y, 1.0, 1.0)
    }
}

/// Render a mesh layer: vertices are mapped from raw space through the layer
/// rect, triangles are rasterized at raw pixel density, then the layer image
/// is Lanczos-resized onto its output rect. Returns the layer image and its
/// top-left position in the output canvas.
fn render_mesh_layer(
    part: &Part,
    mesh: &MeshData,
    tex: &RgbaImage,
    fr: &LayerFrames,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(RgbaImage, i64, i64)> {
    let n = mesh.vertices.len();
    if n == 0 || mesh.uvs.len() != n || mesh.triangles.is_empty() || tex.is_empty() {
        return None;
    }
    let (ox, oy, kx, ky, raw_src) = mesh_affine(part, mesh);
    let o = part.transform.origin();
    // Source coordinates are raw pixels (delta applied) or mesh-local units;
    // the layout mapping below is `o + u * k` in the raw case and
    // `ox + v * k` in the AABB-fit case.
    let (ax, ay) = if raw_src { (o.x, o.y) } else { (ox, oy) };
    let fx = fr.fl.scale * fr.kx;
    let fy = fr.fl.scale * fr.ky;
    let fh = fr.f.h as f64;
    let mut src: Vec<(f64, f64)> = Vec::with_capacity(n);
    let (mut su0, mut sv0, mut su1, mut sv1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for v in &mesh.vertices {
        let (u, w) = if raw_src {
            (v[0] + part.delta.x, v[1] + part.delta.y)
        } else {
            (v[0], v[1])
        };
        src.push((u, w));
        su0 = su0.min(u);
        sv0 = sv0.min(w);
        su1 = su1.max(u);
        sv1 = sv1.max(w);
    }
    if !(su1 > su0 && sv1 > sv0) {
        return None;
    }
    // Source image at raw pixel density (1 unit = 1 raw pixel), aligned to the
    // integer grid so the output rect derives from the same bounds.
    let sx0 = su0.floor();
    let sy0 = sv0.floor();
    let sw = (su1.ceil() - sx0).max(1.0) as u32;
    let sh = (sv1.ceil() - sy0).max(1.0) as u32;
    if sw > 16384 || sh > 16384 {
        return None;
    }
    let out_x = |u: f64| (ax + u * kx - fr.fl.origin.x) * fx;
    let out_y = |w: f64| fh - (ay + w * ky - fr.fl.origin.y) * fy;
    let left = out_x(sx0).round() as i64;
    let right = out_x(sx0 + sw as f64).round() as i64;
    let top = out_y(sy0 + sh as f64).round() as i64;
    let bottom = out_y(sy0).round() as i64;
    let w = (right - left).max(1);
    let h = (bottom - top).max(1);
    if w > 32768 || h > 32768 {
        return None;
    }
    if right.min(canvas_w as i64) <= left.max(0) || bottom.min(canvas_h as i64) <= top.max(0) {
        return Some((RgbaImage::new(0, 0), 0, 0));
    }
    let shf = sh as f64;
    let verts_px: Vec<(f64, f64)> = src
        .iter()
        .map(|&(u, w)| (u - sx0, shf - (w - sy0)))
        .collect();
    let layer = rasterize_mesh(mesh, tex, &verts_px, sw, sh);
    let layer = if layer.width == w as u32 && layer.height == h as u32 {
        layer
    } else {
        layer.resize_lanczos(w as u32, h as u32)
    };
    Some((layer, left, top))
}

/// Frames used to place one layer.
struct LayerFrames {
    f: Fit,
    fl: Fit,
    kx: f64,
    ky: f64,
    native: bool,
}

fn layer_frames(analysis: &Analysis, native: bool) -> LayerFrames {
    let f = fit(analysis, native);
    let fl = fit(analysis, false);
    let kx = f.w as f64 / fl.w.max(1) as f64;
    let ky = f.h as f64 / fl.h.max(1) as f64;
    LayerFrames { f, fl, kx, ky, native }
}

/// Per-layer inputs resolved sequentially (texture / mesh caches live in `ImageStore`).
enum PartInput {
    Mesh { mesh: MeshData, tex: Arc<RgbaImage> },
    Sprite { img: Arc<RgbaImage> },
}

fn prepare_part(
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
) -> Option<PartInput> {
    let part = &analysis.parts[idx];
    if part.mesh.is_some() {
        if let Some(tex) = part_texture_ptr(env, part).and_then(|p| get_texture(env, p, store)) {
            if let Some(mesh) = mesh_of(env, part, idx, store) {
                return Some(PartInput::Mesh { mesh, tex });
            }
        }
    }
    let (img, _) = rebuild_part_info(env, analysis, idx, store)?;
    Some(PartInput::Sprite {
        img: pad_to_raw(part, img),
    })
}

/// Stretch a sprite image onto the layer rect (output frame coordinates).
fn stretch_part(part: &Part, img: Arc<RgbaImage>, fr: &LayerFrames) -> (Arc<RgbaImage>, i64, i64) {
    let (ldw, ldh) = layer_size(part, fr.fl.scale);
    let lx = py_round_i((part.paste.x - fr.fl.origin.x) * fr.fl.scale);
    let ly = py_round_i((part.paste.y - fr.fl.origin.y) * fr.fl.scale); // y-up, bottom edge
    let (x, y_top, dw, dh) = if fr.native {
        let x0 = py_round_i(lx as f64 * fr.kx);
        let x1 = py_round_i((lx + ldw as i64) as f64 * fr.kx);
        let b0 = py_round_i(ly as f64 * fr.ky);
        let t1 = py_round_i((ly + ldh as i64) as f64 * fr.ky);
        let dw = (x1 - x0).max(1) as i32;
        let dh = (t1 - b0).max(1) as i32;
        (x0, fr.f.h as i64 - t1, dw, dh)
    } else {
        (lx, fr.f.h as i64 - ly - ldh as i64, ldw, ldh)
    };
    let img: Arc<RgbaImage> = if img.width != dw as u32 || img.height != dh as u32 {
        Arc::new(img.resize_lanczos(dw as u32, dh as u32))
    } else {
        img
    };
    (img, x, y_top)
}

/// Render one layer (pure; safe to run in parallel). Returns the layer image
/// and its top-left position in the output canvas.
fn render_part(
    part: &Part,
    input: &PartInput,
    fr: &LayerFrames,
    canvas_w: u32,
    canvas_h: u32,
) -> Option<(Arc<RgbaImage>, i64, i64)> {
    match input {
        PartInput::Mesh { mesh, tex } => {
            if let Some((img, x, y)) = render_mesh_layer(part, mesh, tex, fr, canvas_w, canvas_h) {
                return Some((Arc::new(img), x, y));
            }
            let img = pad_to_raw(part, tex.clone());
            Some(stretch_part(part, img, fr))
        }
        PartInput::Sprite { img } => Some(stretch_part(part, img.clone(), fr)),
    }
}

/// Render every layer (in parallel), returning them in hierarchy order.
fn render_layers(
    env: &BundleEnv,
    analysis: &Analysis,
    fr: &LayerFrames,
    store: &mut ImageStore,
) -> Vec<Option<(Arc<RgbaImage>, i64, i64)>> {
    use rayon::prelude::*;
    // Decode all missing part textures in parallel; the byte reads stay sequential.
    let mut jobs = Vec::new();
    for part in &analysis.parts {
        if let Some(ptr) = part_texture_ptr(env, part) {
            if store.textures.contains_key(&ptr) {
                continue;
            }
            match env.texture_data(ptr.0, ptr.1) {
                Ok(obj) => {
                    let lsf = &env.sfs[ptr.0];
                    let ver = (lsf.unity_version.major, lsf.unity_version.minor);
                    jobs.push((ptr, obj, ver));
                }
                Err(_) => {
                    store.textures.insert(ptr, None);
                }
            }
        }
    }
    let decoded: Vec<((usize, i64), Option<Arc<RgbaImage>>)> = jobs
        .into_par_iter()
        .map(|(ptr, obj, ver)| {
            let img = crate::texture::decode_texture(
                &obj.data,
                obj.width,
                obj.height,
                obj.format,
                ver,
            )
            .ok()
            .map(Arc::new);
            (ptr, img)
        })
        .collect();
    for (ptr, img) in decoded {
        store.textures.insert(ptr, img);
    }
    let inputs: Vec<Option<PartInput>> = (0..analysis.parts.len())
        .map(|idx| prepare_part(env, analysis, idx, store))
        .collect();
    let (cw, ch) = (fr.f.w.max(1) as u32, fr.f.h.max(1) as u32);
    inputs
        .par_iter()
        .enumerate()
        .map(|(idx, input)| {
            input
                .as_ref()
                .and_then(|inp| render_part(&analysis.parts[idx], inp, fr, cw, ch))
        })
        .collect()
}

/// Blend the expression patch at its slot, resized to the slot rectangle.
fn blend_face_patch(
    canvas: &mut RgbaImage,
    analysis: &Analysis,
    face_img: &RgbaImage,
    offset: (i32, i32),
    native: bool,
) {
    let Some((x, y, dw, dh, _, _)) = face_layout(analysis, offset, native) else {
        return;
    };
    let dw = dw.max(1) as u32;
    let dh = dh.max(1) as u32;
    let img: std::borrow::Cow<'_, RgbaImage> = if face_img.width == dw && face_img.height == dh {
        std::borrow::Cow::Borrowed(face_img)
    } else {
        std::borrow::Cow::Owned(face_img.resize_lanczos(dw, dh))
    };
    canvas.blend(&img, x, y);
}

/// Compose every painting layer, without the face.
pub fn compose_base(
    env: &BundleEnv,
    analysis: &Analysis,
    native: bool,
    store: &mut ImageStore,
) -> Option<RgbaImage> {
    let fr = layer_frames(analysis, native);
    let layers = render_layers(env, analysis, &fr, store);
    let mut canvas = RgbaImage::filled(fr.f.w as u32, fr.f.h as u32, [255, 255, 255, 0]);
    let mut used = 0usize;
    for layer in layers {
        if let Some((img, x, y)) = layer {
            canvas.blend(img.as_ref(), x, y);
            used += 1;
        }
    }
    if used == 0 {
        None
    } else {
        Some(canvas)
    }
}

/// Compose the painting with the face inserted at its hierarchy position
/// (parts after the face node are painted over it).
fn compose_with_face(
    env: &BundleEnv,
    analysis: &Analysis,
    face_img: &RgbaImage,
    offset: (i32, i32),
    native: bool,
    crop: bool,
    store: &mut ImageStore,
) -> Option<RgbaImage> {
    let fr = layer_frames(analysis, native);
    let layers = render_layers(env, analysis, &fr, store);
    let mut canvas = RgbaImage::filled(fr.f.w as u32, fr.f.h as u32, [255, 255, 255, 0]);
    let n = analysis.parts.len();
    let face_at = analysis.face_order.min(n);
    let mut used = 0usize;
    for (idx, layer) in layers.into_iter().enumerate() {
        if idx == face_at {
            blend_face_patch(&mut canvas, analysis, face_img, offset, native);
        }
        if let Some((img, x, y)) = layer {
            canvas.blend(img.as_ref(), x, y);
            used += 1;
        }
    }
    if used == 0 {
        return None;
    }
    if face_at >= n {
        blend_face_patch(&mut canvas, analysis, face_img, offset, native);
    }
    if crop {
        canvas = canvas.crop_alpha();
    }
    Some(canvas)
}

/// Overlay a face image onto `base` (composing the base first when `base` is
/// `None`), optionally cropping transparent borders.
#[allow(clippy::too_many_arguments)]
pub fn compose_face(
    env: &BundleEnv,
    analysis: &Analysis,
    face_img: &RgbaImage,
    crop: bool,
    base: Option<&RgbaImage>,
    offset: (i32, i32),
    native: bool,
    store: &mut ImageStore,
) -> Option<RgbaImage> {
    if analysis.face.is_none() {
        return match base {
            Some(b) => Some(b.clone()),
            None => compose_base(env, analysis, native, store),
        };
    }
    let n = analysis.parts.len();
    let face_at = analysis.face_order.min(n);
    if face_at < n {
        // Layers sit above the face: recompose with the patch at its stack position.
        return compose_with_face(env, analysis, face_img, offset, native, crop, store);
    }
    let owned_base;
    let base = match base {
        Some(b) => b,
        None => {
            owned_base = compose_base(env, analysis, native, store)?;
            &owned_base
        }
    };
    let mut out = base.clone();
    blend_face_patch(&mut out, analysis, face_img, offset, native);
    if crop {
        out = out.crop_alpha();
    }
    Some(out)
}

/// Crop to the alpha bounding box.
pub fn crop_alpha(img: &RgbaImage) -> RgbaImage {
    img.crop_alpha()
}

/// Export options.
#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub export_faces: bool,
    pub export_parts: bool,
    pub crop: bool,
    pub png_level: u8,
    pub native: bool,
    pub face_names: Option<Vec<String>>,
    pub face_offset: (i32, i32),
    pub export_base: bool,
    pub overwrite: bool,
    pub keep_overlay: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            export_faces: true,
            export_parts: false,
            crop: false,
            png_level: 0,
            native: true,
            face_names: None,
            face_offset: (0, 0),
            export_base: false,
            overwrite: true,
            keep_overlay: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExportResult {
    pub saved: Vec<PathBuf>,
    pub skipped: usize,
}

fn write_output(
    img: &RgbaImage,
    path: &Path,
    overwrite: bool,
    level: u8,
    saved: &mut Vec<PathBuf>,
    skipped: &mut usize,
) -> Result<()> {
    if !overwrite && path.is_file() {
        *skipped += 1;
        return Ok(());
    }
    pngio::write_png(path, img, level)?;
    saved.push(path.to_path_buf());
    Ok(())
}

/// Export one painting.
pub fn export_painting(
    source: &Source,
    painting: &str,
    out_dir: &Path,
    opts: &ExportOptions,
) -> Result<ExportResult> {
    let (env, mut analysis) = source.analyze(painting)?;
    if !opts.keep_overlay {
        drop_overlays(&mut analysis);
    }
    let wanted: Option<HashSet<String>> = opts
        .face_names
        .as_ref()
        .map(|v| v.iter().map(|s| s.to_string()).collect());
    let faces = if opts.export_faces {
        load_faces(source, painting, wanted.as_ref(), slot_of(&analysis))
    } else {
        Vec::new()
    };

    let want_base = if opts.export_base || !opts.export_faces {
        true
    } else if wanted.is_none() {
        faces.is_empty()
    } else {
        let w = wanted.as_ref().unwrap();
        w.contains("0") || w.is_empty()
    };
    if !want_base && faces.is_empty() {
        return Ok(ExportResult::default());
    }

    fs::create_dir_all(out_dir).ok();
    let painting_dir = out_dir.join(painting);
    fs::create_dir_all(&painting_dir).ok();

    let mut saved: Vec<PathBuf> = Vec::new();
    let mut skipped = 0usize;
    let mut store = ImageStore::new();

    let base = compose_base(&env, &analysis, opts.native, &mut store)
        .ok_or_else(|| anyhow!("立绘为空（贴图或网格缺失）"))?;

    if want_base {
        let out_img = if opts.crop {
            crop_alpha(&base)
        } else {
            base.clone()
        };
        write_output(
            &out_img,
            &painting_dir.join(format!("{painting}.png")),
            opts.overwrite,
            opts.png_level,
            &mut saved,
            &mut skipped,
        )?;
    }

    for (name, img) in &faces {
        if let Some(out) = compose_face(
            &env,
            &analysis,
            img,
            opts.crop,
            Some(&base),
            opts.face_offset,
            opts.native,
            &mut store,
        ) {
            write_output(
                &out,
                &painting_dir.join(format!("{}_{}.png", painting, safe_name(name))),
                opts.overwrite,
                opts.png_level,
                &mut saved,
                &mut skipped,
            )?;
        }
    }

    if opts.export_parts {
        let parts_dir = painting_dir.join("parts");
        fs::create_dir_all(&parts_dir).ok();
        let mut seen: HashMap<String, u32> = HashMap::new();
        for idx in 0..analysis.parts.len() {
            let Some(img) = rebuild_part(&env, &analysis, idx, &mut store) else {
                continue;
            };
            let mut stem = safe_name(&analysis.parts[idx].name);
            if stem.is_empty() {
                stem = "part".to_string();
            }
            let count = seen.entry(stem.clone()).or_insert(0);
            *count += 1;
            if *count > 1 {
                stem = format!("{stem}_{count}");
            }
            write_output(
                &img,
                &parts_dir.join(format!("{stem}.png")),
                opts.overwrite,
                opts.png_level,
                &mut saved,
                &mut skipped,
            )?;
        }
    }

    Ok(ExportResult { saved, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{make_part, root_transform, RectSpec};

    fn quad(w: f64, h: f64) -> MeshData {
        MeshData {
            vertices: vec![[0.0, 0.0, 0.0], [w, 0.0, 0.0], [w, h, 0.0], [0.0, h, 0.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            triangles: vec![[0, 1, 2], [0, 2, 3]],
        }
    }

    fn mesh_part(raw: (f64, f64), rect: (f64, f64), delta: (f64, f64)) -> Part {
        let root = root_transform();
        let mut p = make_part(
            "layer",
            "layer",
            RectSpec::new((0.0, 0.0), rect),
            root,
            Some(raw),
        );
        p.delta = V2::new(delta.0, delta.1);
        p
    }

    #[test]
    fn mesh_affine_scales_by_raw() {
        let p = mesh_part((200.0, 100.0), (100.0, 50.0), (0.0, 0.0));
        let (ox, oy, kx, ky, raw_src) = mesh_affine(&p, &quad(200.0, 100.0));
        assert!(raw_src);
        assert_eq!((ox, oy), (0.0, 0.0));
        assert_eq!((kx, ky), (0.5, 0.5));
    }

    #[test]
    fn mesh_affine_applies_delta() {
        let p = mesh_part((200.0, 100.0), (100.0, 50.0), (10.0, -4.0));
        let (ox, oy, kx, ky, raw_src) = mesh_affine(&p, &quad(200.0, 100.0));
        assert!(raw_src);
        assert_eq!((kx, ky), (0.5, 0.5));
        assert_eq!((ox, oy), (5.0, -2.0));
    }

    #[test]
    fn mesh_affine_falls_back_on_placeholder_raw() {
        // (4,4) placeholder raw: fit the mesh AABB into the layer rect instead
        let p = mesh_part((4.0, 4.0), (200.0, 100.0), (0.0, 0.0));
        let (ox, oy, kx, ky, raw_src) = mesh_affine(&p, &quad(200.0, 100.0));
        assert!(!raw_src);
        assert_eq!((ox, oy), (0.0, 0.0));
        assert_eq!((kx, ky), (1.0, 1.0));
    }

    #[test]
    fn mesh_affine_falls_back_on_aspect_mismatch() {
        let p = mesh_part((200.0, 200.0), (200.0, 100.0), (0.0, 0.0));
        let (_, _, _, _, raw_src) = mesh_affine(&p, &quad(200.0, 200.0));
        assert!(!raw_src);
    }

    #[test]
    fn rasterize_covers_quad() {
        let mesh = quad(8.0, 8.0);
        let tex = RgbaImage::filled(4, 4, [255, 0, 0, 255]);
        let verts: Vec<(f64, f64)> = mesh
            .vertices
            .iter()
            .map(|v| (v[0], 8.0 - v[1]))
            .collect();
        let img = rasterize_mesh(&mesh, &tex, &verts, 8, 8);
        for (x, y) in [(0, 0), (7, 0), (0, 7), (7, 7), (4, 4)] {
            assert_eq!(img.get_pixel(x, y), [255, 0, 0, 255]);
        }
    }
}
