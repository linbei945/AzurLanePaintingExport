//! Expression ("差分表情") support: locating `paintingface` bundles, reading
//! their sprites and sorting names.

use crate::bundle::{BundleEnv, CLASS_SPRITE};
use crate::geometry::{py_round_i, Analysis};
use crate::image::RgbaImage;
use crate::source::{cached_source, Source};
use crate::texture::decode_texture;
use crate::typetree::Value;
use once_cell::sync::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Suffixes that denote a variant sharing the same face set.
pub const FACE_MARKERS: [&str; 2] = ["_n", "_hx"];

/// Split trailing `_n` / `_hx` markers: `a_n_hx` -> `("a", ["_n", "_hx"])`.
pub fn split_face_markers(painting: &str) -> (String, Vec<String>) {
    let mut base = painting.to_string();
    let mut tokens: Vec<String> = Vec::new();
    loop {
        let mut matched = false;
        for marker in FACE_MARKERS {
            if base.ends_with(marker) {
                let new_len = base.len() - marker.len();
                base.truncate(new_len);
                tokens.insert(0, marker.to_string());
                matched = true;
                break;
            }
        }
        if !matched {
            break;
        }
    }
    (base, tokens)
}

/// Possible `paintingface` bundle names, from most specific to most general.
pub fn face_bundle_candidates(painting: &str) -> Vec<String> {
    let (base, tokens) = split_face_markers(painting);
    let mut names: Vec<String> = vec![painting.to_string()];
    if tokens.iter().any(|t| t == "_n") {
        let joined: String = tokens.iter().filter(|t| *t != "_n").cloned().collect();
        names.push(format!("{base}{joined}"));
    }
    names.push(base.clone());
    let mut tail = base;
    while let Some(pos) = tail.rfind('_') {
        tail.truncate(pos);
        names.push(tail.clone());
    }
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Natural order: numbers numerically (`2b_1, 2b_2, …, 2b_10`).
pub fn face_sort_key(name: &str) -> (u8, i64, String) {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
        return (0, name.parse::<i64>().unwrap_or(0), name.to_string());
    }
    let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        return (1, digits.parse::<i64>().unwrap_or(0), name.to_string());
    }
    (2, 0, name.to_string())
}

/// Face slot size of an analyzed painting in UI units.
pub fn slot_of(analysis: &Analysis) -> Option<(i32, i32)> {
    let face = analysis.face.as_ref()?;
    Some((
        py_round_i(face.size.x) as i32,
        py_round_i(face.size.y) as i32,
    ))
}

/// Two face slots are considered the same face when every side differs by at
/// most `max(1, round(y * 0.03))`.
pub fn same_slot(a: (i32, i32), b: (i32, i32)) -> bool {
    let pairs = [(a.0, b.0), (a.1, b.1)];
    pairs
        .iter()
        .all(|&(x, y)| (x - y).abs() <= 1.max(py_round_i(y as f64 * 0.03) as i32))
}

type SlotCache = Mutex<HashMap<(String, String), Option<(i32, i32)>>>;

fn slot_cache() -> &'static SlotCache {
    static C: OnceCell<SlotCache> = OnceCell::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn clear_face_slot_cache() {
    if let Ok(mut m) = slot_cache().lock() {
        m.clear();
    }
}

/// Cached `(root, painting) -> slot size` lookup (the original `_FACE_SLOT_CACHE`).
pub fn face_slot_size(root: &Path, painting: &str) -> Option<(i32, i32)> {
    let key = (root.to_string_lossy().to_string(), painting.to_string());
    if let Some(v) = slot_cache().lock().ok().and_then(|m| m.get(&key).copied()) {
        return v;
    }
    let size = cached_source(root)
        .analyze(painting)
        .ok()
        .and_then(|(_, a)| slot_of(&a));
    if let Ok(mut m) = slot_cache().lock() {
        m.insert(key, size);
    }
    size
}

/// Fast check used when filling the painting list: does any candidate bundle
/// file exist in `paintingface`? (no prefab analysis)
pub fn face_bundle_exists(root: &Path, painting: &str) -> bool {
    let folder = root.join("paintingface");
    face_bundle_candidates(painting)
        .iter()
        .any(|c| folder.join(c).is_file())
}

/// Path of the `paintingface` bundle matching this painting, if any.
///
/// Direct candidates (same name, or `_n` removed) are accepted without slot
/// checks; broader fallbacks must have a compatible face slot.
pub fn face_bundle_path(root: &Path, painting: &str, slot: Option<(i32, i32)>) -> Option<PathBuf> {
    let (base, tokens) = split_face_markers(painting);
    let mut direct: HashSet<String> = HashSet::new();
    direct.insert(painting.to_string());
    if tokens.iter().any(|t| t == "_n") {
        let joined: String = tokens.iter().filter(|t| *t != "_n").cloned().collect();
        direct.insert(format!("{base}{joined}"));
    }
    let mut mine = slot;
    for candidate in face_bundle_candidates(painting) {
        let path = root.join("paintingface").join(&candidate);
        if !path.is_file() {
            continue;
        }
        if direct.contains(&candidate) {
            return Some(path);
        }
        if mine.is_none() {
            mine = face_slot_size(root, painting);
        }
        let theirs = face_slot_size(root, &candidate);
        if mine.is_none() || theirs.is_none() || same_slot(mine.unwrap(), theirs.unwrap()) {
            return Some(path);
        }
    }
    None
}

/// Decode the texture referenced by a Sprite (`m_RD.texture`).
pub fn texture_image(env: &BundleEnv, sf_idx: usize, sprite: &Value) -> Option<RgbaImage> {
    let rd = sprite.get("m_RD")?;
    let tex = rd.get("texture")?;
    let resolved = env.resolve_value_pptr(sf_idx, tex)?;
    texture_from_ptr(env, resolved)
}

/// Decode a Texture2D object to RGBA (with UnityPy's default vertical flip).
pub fn texture_from_ptr(env: &BundleEnv, tex: (usize, i64)) -> Option<RgbaImage> {
    let (tsf, tpid) = tex;
    let lsf = env.sfs.get(tsf)?;
    let version = (lsf.unity_version.major, lsf.unity_version.minor);
    let obj = env.texture_data(tsf, tpid).ok()?;
    decode_texture(&obj.data, obj.width, obj.height, obj.format, version).ok()
}

/// Image of one Sprite, cropped to its `textureRect` unless the atlas offset
/// marks it as a full-texture sprite.
pub fn sprite_image(env: &BundleEnv, sf_idx: usize, sprite: &Value) -> Option<RgbaImage> {
    let attempt = || -> Option<RgbaImage> {
        let rd = sprite.get("m_RD")?;
        let full = rd
            .get("atlasRectOffset")
            .and_then(|o| o.vec2())
            .map(|(x, y)| x == -1.0 && y == -1.0)
            .unwrap_or(false);
        if full {
            return texture_image(env, sf_idx, sprite);
        }
        let img = texture_image(env, sf_idx, sprite)?;
        let rect = rd.get("textureRect")?;
        let x = rect.get("x")?.as_f64()? as i64;
        let y = rect.get("y")?.as_f64()? as i64;
        let w = rect.get("width")?.as_f64()? as i64;
        let h = rect.get("height")?.as_f64()? as i64;
        let th = img.height as i64;
        Some(img.crop(x, th - (y + h), x + w, th - y))
    };
    attempt().or_else(|| texture_image(env, sf_idx, sprite))
}

fn load_bundle_env(path: &Path) -> Option<BundleEnv> {
    let mut env = BundleEnv::new();
    let rel = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    env.load_bundle_file(&rel, path).ok()?;
    Some(env)
}

/// Expression sprites of a painting, sorted by expression number.
///
/// `wanted` skips decoding sprites that are not going to be written.
pub fn load_faces(
    source: &Source,
    painting: &str,
    wanted: Option<&HashSet<String>>,
    slot: Option<(i32, i32)>,
) -> Vec<(String, RgbaImage)> {
    let Some(path) = face_bundle_path(&source.root, painting, slot) else {
        return Vec::new();
    };
    let Some(env) = load_bundle_env(&path) else {
        return Vec::new();
    };
    let mut out: Vec<(String, RgbaImage)> = Vec::new();
    for sf_idx in 0..env.sfs.len() {
        let sprites: Vec<i64> = env.sfs[sf_idx]
            .sf
            .objects()
            .filter(|o| o.m_ClassID.0 == CLASS_SPRITE)
            .map(|o| o.m_PathID)
            .collect();
        for pid in sprites {
            let Ok(val) = env.read_object(sf_idx, pid) else { continue };
            let name = val
                .get("m_Name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(w) = wanted {
                if !w.contains(&name) {
                    continue;
                }
            }
            if let Some(img) = sprite_image(&env, sf_idx, &val) {
                out.push((name, img));
            }
        }
    }
    out.sort_by(|a, b| face_sort_key(&a.0).cmp(&face_sort_key(&b.0)));
    out
}

/// Sprite names inside the matching paintingface bundle (sorted), without
/// decoding their textures.
pub fn face_names_in_bundle(source: &Source, painting: &str) -> Vec<String> {
    let Some(path) = face_bundle_path(&source.root, painting, None) else {
        return Vec::new();
    };
    let Some(env) = load_bundle_env(&path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    for sf_idx in 0..env.sfs.len() {
        let sprites: Vec<i64> = env.sfs[sf_idx]
            .sf
            .objects()
            .filter(|o| o.m_ClassID.0 == CLASS_SPRITE)
            .map(|o| o.m_PathID)
            .collect();
        for pid in sprites {
            if let Ok(val) = env.read_object(sf_idx, pid) {
                if let Some(n) = val.get("m_Name").and_then(|v| v.as_str()) {
                    names.push(n.to_string());
                }
            }
        }
    }
    names.sort_by(|a, b| face_sort_key(a).cmp(&face_sort_key(b)));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_examples() {
        assert_eq!(
            face_bundle_candidates("tiancheng_cv_2"),
            vec!["tiancheng_cv_2", "tiancheng_cv", "tiancheng"]
        );
        assert_eq!(face_bundle_candidates("2b_n"), vec!["2b_n", "2b"]);
        assert_eq!(
            face_bundle_candidates("2b_n_hx"),
            vec!["2b_n_hx", "2b_hx", "2b"]
        );
        assert_eq!(
            face_bundle_candidates("x_n_hx_ex"),
            vec!["x_n_hx_ex", "x_n_hx", "x_n", "x"]
        );
    }

    #[test]
    fn markers() {
        assert_eq!(
            split_face_markers("a_n_hx"),
            ("a".to_string(), vec!["_n".to_string(), "_hx".to_string()])
        );
        assert_eq!(
            split_face_markers("2b"),
            ("2b".to_string(), Vec::<String>::new())
        );
    }

    #[test]
    fn sort_keys() {
        let mut names = vec!["2b_10", "2b_2", "2b", "a1", "2b_1", "1"];
        names.sort_by(|a, b| face_sort_key(a).cmp(&face_sort_key(b)));
        // pure numbers first (0,1..), then prefix numbers, then names
        assert_eq!(names, vec!["1", "2b", "2b_1", "2b_10", "2b_2", "a1"]);
    }

    #[test]
    fn slots() {
        assert!(same_slot((100, 100), (103, 97)));
        assert!(!same_slot((100, 100), (110, 100)));
        assert!(same_slot((10, 10), (11, 9)));
    }
}
