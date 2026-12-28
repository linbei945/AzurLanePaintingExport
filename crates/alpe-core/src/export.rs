//! Rebuilding drawing layers, composition and the export entry point.

use crate::bundle::{drop_overlays, BundleEnv};
use crate::faces::{load_faces, slot_of};
use crate::geometry::{
    face_layout, fit, layer_size, py_round, py_round_i, Analysis, Fit, Part, ASPECT_TOLERANCE,
    CANVAS_SNAP,
};
use crate::image::RgbaImage;
use crate::mesh::decode_mesh_value;
use crate::pngio;
use crate::source::{safe_name, Source};
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Per-painting texture / rebuilt-layer caches.
#[derive(Default)]
pub struct ImageStore {
    textures: HashMap<(usize, i64), Option<Rc<RgbaImage>>>,
    rebuilt: HashMap<usize, Option<(Rc<RgbaImage>, bool)>>,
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
) -> Option<Rc<RgbaImage>> {
    if let Some(v) = store.textures.get(&ptr) {
        return v.clone();
    }
    let img = crate::faces::texture_from_ptr(env, ptr).map(Rc::new);
    store.textures.insert(ptr, img.clone());
    img
}

/// Rebuild one MeshImage part as a y-down image.
pub fn rebuild_part(
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
) -> Option<Rc<RgbaImage>> {
    rebuild_part_info(env, analysis, idx, store).map(|(img, _)| img)
}

/// Rebuild one layer; the flag tells whether its image came from the mesh.
pub fn rebuild_part_info(
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
) -> Option<(Rc<RgbaImage>, bool)> {
    if let Some(cached) = store.rebuilt.get(&idx) {
        return cached.clone();
    }
    let part = &analysis.parts[idx];
    let tex = part_texture_ptr(env, part).and_then(|p| get_texture(env, p, store));
    let result: Option<(Rc<RgbaImage>, bool)> = match (part.mesh, tex.as_ref()) {
        (Some(mesh_ptr), Some(tex_img)) => match rebuild_from_mesh(env, mesh_ptr, tex_img) {
            Some(img) => Some((Rc::new(img), true)),
            None => Some((tex.clone().unwrap(), false)),
        },
        _ => tex.map(|t| (t, false)),
    };
    store.rebuilt.insert(idx, result.clone());
    result
}

fn rebuild_from_mesh(
    env: &BundleEnv,
    mesh_ptr: (usize, i64),
    tex: &RgbaImage,
) -> Option<RgbaImage> {
    let val = env.read_pptr_resolved(mesh_ptr).ok()?;
    let lsf = env.sfs.get(mesh_ptr.0)?;
    let version = (lsf.unity_version.major, lsf.unity_version.minor);
    let mesh = decode_mesh_value(env, mesh_ptr.0, &val, version).ok()?;
    let verts = &mesh.vertices;
    let uvs = &mesh.uvs;
    if verts.is_empty() || uvs.is_empty() || verts.len() != uvs.len() {
        return None;
    }
    if mesh.triangles.is_empty() {
        return None;
    }
    let max_x = py_trunc(max_coord(verts.iter().map(|v| v[0]))) + 1;
    let max_y = py_trunc(max_coord(verts.iter().map(|v| v[1]))) + 1;
    let (width, height) = (max_x, max_y);
    if width <= 0 || height <= 0 {
        return None;
    }
    let width = width as u32;
    let height = height as u32;
    let tw = tex.width as f64;
    let th = tex.height as f64;

    let mut out = RgbaImage::new(width, height);
    for tri in &mesh.triangles {
        let (a, b, c) = (tri[0], tri[1], tri[2]);
        if a >= verts.len() || b >= verts.len() || c >= verts.len() {
            continue;
        }
        if a >= uvs.len() || b >= uvs.len() || c >= uvs.len() {
            continue;
        }
        let vx = [verts[a], verts[b], verts[c]];
        let uv = [uvs[a], uvs[b], uvs[c]];
        let x0 = py_trunc(vx.iter().map(|v| v[0]).fold(f64::INFINITY, f64::min));
        let x1 = py_trunc(vx.iter().map(|v| v[0]).fold(f64::NEG_INFINITY, f64::max));
        let y0 = py_trunc(vx.iter().map(|v| v[1]).fold(f64::INFINITY, f64::min));
        let y1 = py_trunc(vx.iter().map(|v| v[1]).fold(f64::NEG_INFINITY, f64::max));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let dw = (x1 - x0) as u32;
        let dh = (y1 - y0) as u32;
        let u0 = uv.iter().map(|u| u[0]).fold(f64::INFINITY, f64::min);
        let u1 = uv.iter().map(|u| u[0]).fold(f64::NEG_INFINITY, f64::max);
        let v0 = uv.iter().map(|u| u[1]).fold(f64::INFINITY, f64::min);
        let v1 = uv.iter().map(|u| u[1]).fold(f64::NEG_INFINITY, f64::max);
        let sx0 = py_round_i(u0 * tw).clamp(0, tex.width as i64);
        let sx1 = py_round_i(u1 * tw).clamp(0, tex.width as i64);
        let sy0 = py_round_i((1.0 - v1) * th).clamp(0, tex.height as i64);
        let sy1 = py_round_i((1.0 - v0) * th).clamp(0, tex.height as i64);
        if sx1 <= sx0 || sy1 <= sy0 {
            continue;
        }
        let mut crop = tex.crop(sx0, sy0, sx1, sy1);
        if crop.width != dw || crop.height != dh {
            crop = crop.resize_lanczos(dw, dh);
        }
        // mesh coordinates are y-up, images are y-down
        out.blend(&crop, x0, height as i64 - 1 - y1);
    }
    Some(out)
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
pub fn pad_to_raw(part: &Part, img: Rc<RgbaImage>) -> Rc<RgbaImage> {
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
    Rc::new(canvas)
}

/// Display size of a mesh layer: mesh images live in the mesh's own pixel space
/// (which can exceed the declared raw size), so scale them by `rect / raw`.
fn mesh_layer_size(part: &Part, img_w: u32, img_h: u32, scale: f64) -> (i32, i32) {
    let (rw, rh) = (part.raw_size.x, part.raw_size.y);
    if rw <= 0.0 || rh <= 0.0 || part.size.x <= 0.0 || part.size.y <= 0.0 {
        return layer_size(part, scale);
    }
    let rect_aspect = part.size.x / part.size.y;
    let raw_aspect = rw / rh;
    if (raw_aspect / rect_aspect - 1.0).abs() > ASPECT_TOLERANCE {
        // Untrustworthy declared size (the i404 class): keep the old behaviour.
        return layer_size(part, scale);
    }
    let kx = part.size.x / rw;
    let ky = part.size.y / rh;
    let mut dw = (img_w as f64 * kx * scale).round().max(1.0) as i32;
    let mut dh = (img_h as f64 * ky * scale).round().max(1.0) as i32;
    let tw = py_round(rw).max(1.0) as i64;
    let th = py_round(rh).max(1.0) as i64;
    if img_w as i64 == tw && (dw as i64 - tw).abs() <= CANVAS_SNAP as i64 {
        dw = tw as i32;
    }
    if img_h as i64 == th && (dh as i64 - th).abs() <= CANVAS_SNAP as i64 {
        dh = th as i32;
    }
    (dw, dh)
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

/// Draw one layer onto `canvas`. Returns false when the layer has no usable image.
/// Native mode maps the layout rect to the output frame with edge rounding, so
/// every layer (and the face patch) lands on the same pixel grid.
fn draw_part(
    canvas: &mut RgbaImage,
    env: &BundleEnv,
    analysis: &Analysis,
    idx: usize,
    store: &mut ImageStore,
    fr: &LayerFrames,
) -> bool {
    let part = &analysis.parts[idx];
    let Some((img, from_mesh)) = rebuild_part_info(env, analysis, idx, store) else {
        return false;
    };
    let img = pad_to_raw(part, img);
    // Layer rect in the layout frame (UI units 1:1).
    let (ldw, ldh) = if from_mesh {
        mesh_layer_size(part, img.width, img.height, fr.fl.scale)
    } else {
        layer_size(part, fr.fl.scale)
    };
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
    let img: Rc<RgbaImage> = if img.width != dw as u32 || img.height != dh as u32 {
        Rc::new(img.resize_lanczos(dw as u32, dh as u32))
    } else {
        img
    };
    canvas.blend(&img, x, y_top);
    true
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
    let mut canvas = RgbaImage::filled(fr.f.w as u32, fr.f.h as u32, [255, 255, 255, 0]);
    let mut used = 0usize;
    for idx in 0..analysis.parts.len() {
        if draw_part(&mut canvas, env, analysis, idx, store, &fr) {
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
    let mut canvas = RgbaImage::filled(fr.f.w as u32, fr.f.h as u32, [255, 255, 255, 0]);
    let n = analysis.parts.len();
    let face_at = analysis.face_order.min(n);
    let mut used = 0usize;
    for idx in 0..n {
        if idx == face_at {
            blend_face_patch(&mut canvas, analysis, face_img, offset, native);
        }
        if draw_part(&mut canvas, env, analysis, idx, store, &fr) {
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
