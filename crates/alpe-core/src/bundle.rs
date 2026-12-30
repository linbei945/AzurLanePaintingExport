//! Loading Unity AssetBundles and reading their objects (parsing via `rabex`).

use crate::geometry::{py_round, Analysis, ExtTransform, FaceSlot, Part, TransformData, V2};
use crate::typetree::{self, Endian, Value};
use anyhow::{anyhow, bail, Context, Result};
use once_cell::sync::OnceCell;
use rabex::files::bundlefile::{BundleFile, ExtractionConfig};
use rabex::files::serializedfile::Endianness;
use rabex::files::SerializedFile;
use rabex::objects::ClassId;
use rabex::tpk::TpkTypeTreeBlob;
use rabex::UnityVersion;
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;

pub const FALLBACK_UNITY_VERSION: &str = "2022.3.51f1";

pub const CLASS_GAME_OBJECT: i32 = 1;
pub const CLASS_TRANSFORM: i32 = 4;
pub const CLASS_TEXTURE_2D: i32 = 28;
pub const CLASS_MESH: i32 = 43;
pub const CLASS_MONO_BEHAVIOUR: i32 = 114;
pub const CLASS_ASSET_BUNDLE: i32 = 142;
pub const CLASS_SPRITE: i32 = 213;
pub const CLASS_RECT_TRANSFORM: i32 = 224;

pub const BANNED_NAMES: [&str; 2] = ["shop_hx", "shadow"];
pub const BUILTIN_UI_SPRITE: &str = "UISprite";
pub const FACE_GO_NAME: &str = "face";
pub const OVERLAY_SUFFIXES: [&str; 2] = ["_buildhx", "_shophx"];

pub fn is_banned_name(name: &str) -> bool {
    BANNED_NAMES.contains(&name)
}

pub fn is_overlay_part(part: &Part) -> bool {
    for name in [part.go_name.as_str(), part.name.as_str()] {
        if name.is_empty() {
            continue;
        }
        let low = name.to_lowercase();
        if OVERLAY_SUFFIXES.iter().any(|s| low.ends_with(s)) {
            return true;
        }
    }
    false
}

/// Put the overlay ("和谐遮挡层") parts away.
pub fn drop_overlays(analysis: &mut Analysis) {
    analysis.parts.retain(|p| !is_overlay_part(p));
}

pub fn tpk() -> &'static TpkTypeTreeBlob {
    static TPK: OnceCell<TpkTypeTreeBlob> = OnceCell::new();
    TPK.get_or_init(TpkTypeTreeBlob::embedded)
}

fn fallback_version() -> &'static UnityVersion {
    static V: OnceCell<UnityVersion> = OnceCell::new();
    V.get_or_init(|| {
        FALLBACK_UNITY_VERSION
            .parse::<UnityVersion>()
            .expect("valid fallback unity version")
    })
}

/// One serialized file loaded into an environment.
pub struct LoadedSf {
    pub bundle_idx: usize,
    /// Entry name inside the bundle, usually `CAB-xxxxxxxx`.
    pub name: String,
    pub bytes: Vec<u8>,
    pub sf: SerializedFile,
    pub endian: Endian,
    pub unity_version: UnityVersion,
}

impl LoadedSf {
    pub fn endianness(&self) -> Endian {
        match self.sf.m_Header.m_Endianess {
            Endianness::Little => Endian::Little,
            Endianness::Big => Endian::Big,
        }
    }
}

pub struct LoadedBundle {
    /// Path relative to AssetBundles root, e.g. `painting/2b`.
    pub rel: String,
    pub sfs: Vec<usize>,
    pub streams: HashMap<String, Vec<u8>>,
}

/// Everything loaded for one painting: the main bundle plus its dependencies.
pub struct BundleEnv {
    pub bundles: Vec<LoadedBundle>,
    pub sfs: Vec<LoadedSf>,
    /// lowercase serialized-file entry name ("cab-...") -> sf index
    pub cab_index: HashMap<String, usize>,
    /// lowercase bundle basename -> sf indices (fallback when PPtr paths use bundle names)
    pub bundle_index: HashMap<String, Vec<usize>>,
}

impl Default for BundleEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl BundleEnv {
    pub fn new() -> Self {
        Self {
            bundles: Vec::new(),
            sfs: Vec::new(),
            cab_index: HashMap::new(),
            bundle_index: HashMap::new(),
        }
    }

    /// Parse one bundle file and all serialized files inside it. Returns the
    /// bundle index. Does not follow dependencies.
    pub fn load_bundle_file(&mut self, rel: &str, path: &Path) -> Result<usize> {
        let bytes = fs::read(path).with_context(|| format!("读取 bundle 失败: {}", path.display()))?;
        let cfg = ExtractionConfig::default().with_fallback_unity_version(fallback_version().clone());
        let mut cursor = Cursor::new(&bytes[..]);
        let bf = BundleFile::from_reader(&mut cursor, &cfg)
            .with_context(|| format!("解析 bundle 失败: {}", path.display()))?;
        let unity_version = bf
            .m_Header
            .unity_revision
            .clone()
            .unwrap_or_else(|| fallback_version().clone());
        let data = &bf.m_BlockData;

        let bundle_idx = self.bundles.len();
        let mut sfs = Vec::new();
        let mut streams = HashMap::new();
        for entry in &bf.m_DirectoryInfo {
            let start = entry.offset as usize;
            let end = start.saturating_add(entry.size as usize);
            if start > data.len() || end > data.len() {
                continue;
            }
            let slice = &data[start..end];
            let lower = entry.path.to_lowercase();
            let is_stream = lower.ends_with(".ress")
                || lower.ends_with(".resource")
                || lower.ends_with(".config")
                || lower.ends_with(".xml")
                || lower.ends_with(".dat");
            let mut loaded = false;
            if !is_stream {
                let mut c = Cursor::new(slice);
                if let Ok(sf) = SerializedFile::from_reader_with_version(&mut c, &unity_version) {
                    let sf_idx = self.sfs.len();
                    let uv = sf
                        .m_UnityVersion
                        .clone()
                        .unwrap_or_else(|| unity_version.clone());
                    self.sfs.push(LoadedSf {
                        bundle_idx,
                        name: entry.path.clone(),
                        bytes: slice.to_vec(),
                        sf,
                        endian: Endian::Little,
                        unity_version: uv,
                    });
                    let endian = self.sfs[sf_idx].endianness();
                    self.sfs[sf_idx].endian = endian;
                    self.cab_index
                        .insert(entry.path.to_lowercase(), sf_idx);
                    sfs.push(sf_idx);
                    loaded = true;
                }
            }
            if !loaded {
                streams.insert(entry.path.clone(), slice.to_vec());
            }
        }
        self.bundles.push(LoadedBundle {
            rel: rel.to_string(),
            sfs: sfs.clone(),
            streams,
        });
        if let Some(base) = rel.rsplit('/').next() {
            self.bundle_index
                .entry(base.to_lowercase())
                .or_default()
                .extend(sfs);
        }
        Ok(bundle_idx)
    }

    /// Resolve an external PPtr file id (1-based index into the SF's externals).
    fn resolve_external_sf(&self, sf_idx: usize, file_id: i32) -> Option<usize> {
        let sf = &self.sfs[sf_idx];
        let idx = (file_id - 1) as usize;
        let path = &sf.sf.m_Externals.get(idx)?.pathName;
        let mut p = path.as_str();
        if let Some(rest) = p.strip_prefix("archive:/") {
            p = rest;
        }
        if let Some(rest) = p.strip_prefix("assets/") {
            p = rest;
        }
        let base = p.rsplit('/').next().unwrap_or(p).to_lowercase();
        if let Some(&i) = self.cab_index.get(&base) {
            return Some(i);
        }
        // Fallback: match a loaded bundle by its file name and take its main file.
        if let Some(list) = self.bundle_index.get(&base) {
            if let Some(&i) = list.first() {
                return Some(i);
            }
        }
        None
    }

    /// Resolve a raw PPtr `(file_id, path_id)` that lives in `sf_idx`.
    pub fn resolve_pptr(&self, sf_idx: usize, file_id: i32, path_id: i64) -> Option<(usize, i64)> {
        if path_id == 0 {
            return None;
        }
        if file_id == 0 {
            // Local PPtr: must exist in this file.
            if self.sfs[sf_idx].sf.get_object_info(path_id).is_some() {
                Some((sf_idx, path_id))
            } else {
                None
            }
        } else {
            let target = self.resolve_external_sf(sf_idx, file_id)?;
            if self.sfs[target].sf.get_object_info(path_id).is_some() {
                Some((target, path_id))
            } else {
                None
            }
        }
    }

    /// Resolve a `Value::Map` PPtr.
    pub fn resolve_value_pptr(&self, sf_idx: usize, v: &Value) -> Option<(usize, i64)> {
        let (fid, pid) = v.pptr()?;
        self.resolve_pptr(sf_idx, fid, pid)
    }

    pub fn object_class_id(&self, sf_idx: usize, path_id: i64) -> Option<i32> {
        let info = self.sfs[sf_idx].sf.get_object_info(path_id)?;
        Some(info.m_ClassID.0)
    }

    /// Read an object's type tree into a dynamic [`Value`].
    pub fn read_object(&self, sf_idx: usize, path_id: i64) -> Result<Value> {
        let lsf = self.sfs.get(sf_idx).ok_or_else(|| anyhow!("bad sf index"))?;
        let info = lsf
            .sf
            .get_object_info(path_id)
            .ok_or_else(|| anyhow!("object {path_id} not found in {}", lsf.name))?;
        let tt = match lsf.sf.get_typetree_for(info, tpk()) {
            Ok(tt) => tt,
            Err(_) => {
                // Fall back to the embedded TPK by class id.
                let class_id = ClassId(info.m_ClassID.0);
                let uv = &lsf.unity_version;
                let node = tpk()
                    .get_typetree_node(class_id, uv)
                    .ok_or_else(|| anyhow!("no typetree for class {} in {}", info.m_ClassID.0, lsf.name))?;
                std::borrow::Cow::Owned(node)
            }
        };
        let start = info.m_Offset as usize;
        let end = start
            .checked_add(info.m_Size as usize)
            .ok_or_else(|| anyhow!("object offset overflow"))?;
        let slice = lsf
            .bytes
            .get(start..end)
            .ok_or_else(|| anyhow!("object data out of range"))?;
        typetree::read_typetree(&tt, slice, lsf.endian)
            .with_context(|| format!("typetree read failed for object {path_id} in {}", lsf.name))
    }

    pub fn read_pptr_value(&self, sf_idx: usize, pptr: &Value) -> Result<(usize, Value)> {
        let (tgt_sf, pid) = self
            .resolve_value_pptr(sf_idx, pptr)
            .ok_or_else(|| anyhow!("无法解析 PPtr"))?;
        let val = self.read_object(tgt_sf, pid)?;
        Ok((tgt_sf, val))
    }

    pub fn read_pptr_resolved(&self, target: (usize, i64)) -> Result<Value> {
        self.read_object(target.0, target.1)
    }

    /// Read a Texture2D object's image data bytes, following streamed data
    /// inside the bundle that owns the texture.
    pub fn texture_data(&self, sf_idx: usize, path_id: i64) -> Result<TextureObj> {
        let val = self.read_object(sf_idx, path_id)?;
        let width = val
            .get("m_Width")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("Texture2D missing m_Width"))? as u32;
        let height = val
            .get("m_Height")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| anyhow!("Texture2D missing m_Height"))? as u32;
        let format = val
            .get("m_TextureFormat")
            .and_then(|v| v.as_i64())
            .unwrap_or(4) as i32;
        let name = val
            .get("m_Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let inline = val
            .get("m_ImageData")
            .and_then(|v| v.to_byte_vec())
            .filter(|b| !b.is_empty());
        let data = match inline {
            Some(b) => b,
            None => {
                let stream = val
                    .get("m_StreamData")
                    .ok_or_else(|| anyhow!("Texture2D has neither image data nor stream data"))?;
                let offset = stream
                    .get("offset")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let size = stream
                    .get("size")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let path = stream
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if path.is_empty() && size == 0 {
                    bail!("Texture2D {name} has empty image data");
                }
                let base = path.rsplit('/').next().unwrap_or(path);
                let bundle = &self.bundles[self.sfs[sf_idx].bundle_idx];
                let stream_bytes = bundle
                    .streams
                    .get(base)
                    .or_else(|| {
                        bundle
                            .streams
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(base))
                            .map(|(_, v)| v)
                    })
                    .ok_or_else(|| anyhow!("resource stream {base} not found in bundle"))?;
                let start = offset.max(0) as usize;
                let end = start
                    .checked_add(size.max(0) as usize)
                    .unwrap_or(stream_bytes.len())
                    .min(stream_bytes.len());
                if start > stream_bytes.len() {
                    bail!("stream offset out of range");
                }
                stream_bytes[start..end].to_vec()
            }
        };
        Ok(TextureObj {
            name,
            width,
            height,
            format,
            data,
        })
    }
}

pub struct TextureObj {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: i32,
    pub data: Vec<u8>,
}

fn get_vec2(v: &Value, key: &str) -> V2 {
    v.get(key)
        .and_then(|x| x.vec2())
        .map(|(x, y)| V2::new(x, y))
        .unwrap_or_default()
}

impl BundleEnv {
    /// Read a Transform / RectTransform object into plain data.
    fn read_transform(&self, sf_idx: usize, path_id: i64) -> Result<TransformData> {
        let val = self.read_object(sf_idx, path_id)?;
        let class_id = self.object_class_id(sf_idx, path_id).unwrap_or(CLASS_TRANSFORM);
        let is_rect = class_id == CLASS_RECT_TRANSFORM;
        let go_pptr = val
            .get("m_GameObject")
            .and_then(|v| self.resolve_value_pptr(sf_idx, v));
        let go_name = go_pptr
            .and_then(|(gsf, gpid)| self.read_object(gsf, gpid).ok())
            .and_then(|g| g.get("m_Name").and_then(|n| n.as_str()).map(str::to_string))
            .unwrap_or_default();
        let local_position = get_vec2(&val, "m_LocalPosition");
        let local_scale = {
            let v = get_vec2(&val, "m_LocalScale");
            if v.x == 0.0 && v.y == 0.0 {
                V2::new(1.0, 1.0)
            } else {
                v
            }
        };
        let (anchor_min, anchor_max, anchored_position, size_delta, pivot) = if is_rect {
            (
                get_vec2(&val, "m_AnchorMin"),
                get_vec2(&val, "m_AnchorMax"),
                get_vec2(&val, "m_AnchoredPosition"),
                get_vec2(&val, "m_SizeDelta"),
                get_vec2(&val, "m_Pivot"),
            )
        } else {
            (
                V2::default(),
                V2::default(),
                V2::default(),
                V2::default(),
                V2::default(),
            )
        };
        let mut children = Vec::new();
        if let Some(arr) = val.get("m_Children").and_then(|v| v.as_array()) {
            for c in arr {
                if let Some((fid, pid)) = c.pptr() {
                    children.push((fid, pid));
                }
            }
        }
        Ok(TransformData {
            is_rect,
            go_name,
            local_position,
            local_scale,
            anchor_min,
            anchor_max,
            anchored_position,
            size_delta,
            pivot,
            children,
        })
    }

    /// Find the Transform / RectTransform component of a GameObject value.
    fn transform_of(&self, sf_idx: usize, go: &Value) -> Option<(usize, i64, TransformData)> {
        for (csf, cval) in self.components(sf_idx, go) {
            let _ = &cval;
            let _ = csf;
        }
        let comps = go.get("m_Component").and_then(|v| v.as_array())?;
        for comp in comps {
            let ptr = comp.get("component")?;
            let (tsf, tpid) = self.resolve_value_pptr(sf_idx, ptr)?;
            let cid = self.object_class_id(tsf, tpid)?;
            if cid == CLASS_TRANSFORM || cid == CLASS_RECT_TRANSFORM {
                let data = self.read_transform(tsf, tpid).ok()?;
                return Some((tsf, tpid, data));
            }
        }
        None
    }

    /// Iterate the components of a GameObject.
    fn components(&self, sf_idx: usize, go: &Value) -> Vec<(usize, Value)> {
        let mut out = Vec::new();
        if let Some(comps) = go.get("m_Component").and_then(|v| v.as_array()) {
            for comp in comps {
                if let Some(ptr) = comp.get("component") {
                    if let Some(resolved) = self.resolve_value_pptr(sf_idx, ptr) {
                        if let Ok(val) = self.read_object(resolved.0, resolved.1) {
                            out.push((resolved.0, val));
                        }
                    }
                }
            }
        }
        out
    }

    /// First MonoBehaviour component of a GameObject: (its value, its type id).
    fn mono_of(&self, sf_idx: usize, go: &Value) -> Option<Value> {
        if let Some(comps) = go.get("m_Component").and_then(|v| v.as_array()) {
            for comp in comps {
                let Some(ptr) = comp.get("component") else { continue };
                let Some((tsf, tpid)) = self.resolve_value_pptr(sf_idx, ptr) else { continue };
                if self.object_class_id(tsf, tpid) == Some(CLASS_MONO_BEHAVIOUR) {
                    if let Ok(v) = self.read_object(tsf, tpid) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    fn sprite_texture(&self, sf_idx: usize, sprite: &Value) -> Option<(usize, i64)> {
        let rd = sprite.get("m_RD")?;
        let tex = rd.get("texture")?;
        self.resolve_value_pptr(sf_idx, tex)
    }

    fn sprite_name(sprite: &Value) -> String {
        sprite
            .get("m_Name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    /// Returns `(raw, declared, texture_size)`.
    fn compute_raw_size(&self, mono: &Value, sf_idx: usize, sprite: &Value) -> (V2, bool, V2) {
        let tex_size = self
            .sprite_texture(sf_idx, sprite)
            .and_then(|(tsf, tpid)| self.read_object(tsf, tpid).ok())
            .map(|tex| {
                let w = tex.get("m_Width").and_then(|v| v.as_f64()).unwrap_or(1.0);
                let h = tex.get("m_Height").and_then(|v| v.as_f64()).unwrap_or(1.0);
                V2::new(w, h)
            })
            .unwrap_or(V2::new(1.0, 1.0));
        if let Some(raw) = mono.get("mRawSpriteSize") {
            if let Some((x, y)) = raw.vec2() {
                if x > 0.0 && y > 0.0 {
                    return (V2::new(x, y), true, tex_size);
                }
            }
        }
        (tex_size, false, tex_size)
    }
}

/// Locate the prefab root GameObject exposed by the main bundle.
fn bundle_root(env: &BundleEnv) -> Option<(usize, i64, Value)> {
    // Preferred: an AssetBundle object whose m_Container holds a GameObject.
    for sf_idx in 0..env.sfs.len() {
        let objects: Vec<(i64, i32)> = env.sfs[sf_idx]
            .sf
            .objects()
            .map(|o| (o.m_PathID, o.m_ClassID.0))
            .collect();
        for (pid, cid) in objects {
            if cid != CLASS_ASSET_BUNDLE {
                continue;
            }
            let Ok(ab) = env.read_object(sf_idx, pid) else { continue };
            let Some(container) = ab.get("m_Container") else { continue };
            let entries: Vec<&Value> = match container {
                Value::Array(a) => a.iter().collect(),
                Value::Map(m) => m.values().collect(),
                _ => Vec::new(),
            };
            for entry in entries {
                // pair {first, second}; second is AssetInfo {asset: PPtr}
                let asset = entry
                    .get("second")
                    .and_then(|s| s.get("asset"))
                    .or_else(|| entry.get("asset"));
                let Some(asset) = asset else { continue };
                let Some((gsf, gpid)) = env.resolve_value_pptr(sf_idx, asset) else { continue };
                if env.object_class_id(gsf, gpid) != Some(CLASS_GAME_OBJECT) {
                    continue;
                }
                if let Ok(go) = env.read_object(gsf, gpid) {
                    return Some((gsf, gpid, go));
                }
            }
        }
    }
    // Fallback: a plain serialized file with a GameObject.
    for sf_idx in 0..env.sfs.len() {
        let objects: Vec<i64> = env.sfs[sf_idx]
            .sf
            .objects()
            .filter(|o| o.m_ClassID.0 == CLASS_GAME_OBJECT)
            .map(|o| o.m_PathID)
            .collect();
        for pid in objects {
            if let Ok(go) = env.read_object(sf_idx, pid) {
                return Some((sf_idx, pid, go));
            }
        }
    }
    None
}

struct Walker<'a> {
    env: &'a BundleEnv,
    parts: Vec<Part>,
    face: Option<FaceSlot>,
    /// Number of parts already accepted when the face node was met (its
    /// position in paint order).
    face_order: Option<usize>,
}

impl<'a> Walker<'a> {
    fn walk(&mut self, sf_idx: usize, path_id: i64, parent: Option<std::sync::Arc<ExtTransform>>, depth: u32) {
        if depth > 256 {
            return;
        }
        let data = match self.env.read_transform(sf_idx, path_id) {
            Ok(d) => d,
            Err(_) => return,
        };
        let go_name = data.go_name.clone();
        let children: Vec<(i32, i64)> = data.children.clone();
        let ext = ExtTransform::new(data, parent.clone());

        if go_name == FACE_GO_NAME && self.face.is_none() {
            self.face = Some(FaceSlot::new(go_name.clone(), ext.clone()));
            self.face_order = Some(self.parts.len());
        } else if !ext.is_banned() {
            if let Some(go_ptr) = self.transform_go_ptr(sf_idx, path_id) {
                if let Ok(go) = self.env.read_object(go_ptr.0, go_ptr.1) {
                    if let Some(mono) = self.env.mono_of(go_ptr.0, &go) {
                        let sprite_ptr = mono.get("m_Sprite").and_then(|v| v.pptr());
                        let mesh_ptr = mono.get("mMesh").and_then(|v| v.pptr());
                        let mesh_path_id = mesh_ptr.map(|(_, pid)| pid).unwrap_or(0);
                        let has_sprite = sprite_ptr.map(|(_, pid)| pid != 0).unwrap_or(false);
                        if has_sprite {
                            let sprite_res = sprite_ptr.and_then(|(fid, pid)| {
                                self.env.resolve_pptr(go_ptr.0, fid, pid)
                            });
                            let sprite = sprite_res.and_then(|(ssf, spid)| {
                                self.env.read_object(ssf, spid).ok().map(|v| (ssf, v))
                            });
                            if let Some((ssf, sprite_val)) = sprite {
                                let name = BundleEnv::sprite_name(&sprite_val);
                                let is_ui_sprite = name == BUILTIN_UI_SPRITE;
                                if mesh_path_id != 0 || !is_ui_sprite {
                                    let mesh_res = if mesh_path_id != 0 {
                                        mesh_ptr.and_then(|(fid, pid)| {
                                            self.env.resolve_pptr(go_ptr.0, fid, pid)
                                        })
                                    } else {
                                        None
                                    };
                                    let (raw, raw_declared, tex_size) = self
                                        .env
                                        .compute_raw_size(&mono, go_ptr.0, &sprite_val);
                                    let tex = self.env.sprite_texture(ssf, &sprite_val);
                                    let delta = V2::new(
                                        mono.get("delta_offset_x")
                                            .and_then(|v| v.as_f64())
                                            .unwrap_or(0.0),
                                        mono.get("delta_offset_y")
                                            .and_then(|v| v.as_f64())
                                            .unwrap_or(0.0),
                                    );
                                    let mut part = Part::new(
                                        go_name.clone(),
                                        name,
                                        raw,
                                        ext.clone(),
                                        sprite_res,
                                        mesh_res,
                                        tex,
                                    );
                                    part.raw_declared = raw_declared;
                                    part.tex_size = tex_size;
                                    part.delta = delta;
                                    self.parts.push(part);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Children are stored as raw (m_FileID, m_PathID) PPtrs.
        for (i, (fid, pid)) in children.iter().enumerate() {
            let resolved = if *fid == 0 {
                Some((sf_idx, *pid))
            } else {
                self.env.resolve_pptr(sf_idx, *fid, *pid)
            };
            if let Some((csf, cpid)) = resolved {
                // `children` may be truncated if a value was ambiguous; guard.
                let _ = i;
                self.walk(csf, cpid, Some(ext.clone()), depth + 1);
            }
        }
    }

    /// Resolve the GameObject PPtr of a Transform object (re-read cheaply).
    fn transform_go_ptr(&self, sf_idx: usize, path_id: i64) -> Option<(usize, i64)> {
        let val = self.env.read_object(sf_idx, path_id).ok()?;
        self.env.resolve_value_pptr(sf_idx, val.get("m_GameObject")?)
    }
}

/// Analyze one painting prefab from an already loaded environment.
pub fn analyze(env: &BundleEnv, bundle_name: &str) -> Result<Analysis> {
    let (root_sf, root_pid, root_go) =
        bundle_root(env).ok_or_else(|| anyhow!("该文件不是立绘 prefab（没有 GameObject），可跳过"))?;
    let root_name = root_go
        .get("m_Name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let (tr_sf, tr_pid, tr_data) = env
        .transform_of(root_sf, &root_go)
        .ok_or_else(|| anyhow!("根节点没有 Transform"))?;
    let _ = (root_pid, tr_data);
    let mut walker = Walker {
        env,
        parts: Vec::new(),
        face: None,
        face_order: None,
    };
    // Visit the root transform exactly once.
    walker.walk(tr_sf, tr_pid, None, 0);

    if walker.parts.is_empty() {
        bail!("没有找到可还原的立绘部件");
    }

    // native canvas: coordinate space shared by the painting meshes.
    // Skip placeholder raw sizes so a (4,4) root layer cannot shrink the canvas.
    let root_part = walker
        .parts
        .iter()
        .find(|p| p.go_name == root_name && p.raw_usable());
    let largest = |skip_unusable: bool| {
        walker
            .parts
            .iter()
            .filter(|p| !skip_unusable || p.raw_usable())
            .max_by(|a, b| {
                let aa = a.raw_size.x * a.raw_size.y;
                let bb = b.raw_size.x * b.raw_size.y;
                aa.partial_cmp(&bb).unwrap_or(std::cmp::Ordering::Equal)
            })
    };
    let primary = root_part
        .or_else(|| largest(true))
        .or_else(|| largest(false))
        .unwrap();
    let canvas = (
        py_round(primary.raw_size.x) as i32,
        py_round(primary.raw_size.y) as i32,
    );
    if canvas.0 <= 0 || canvas.1 <= 0 {
        bail!("画布尺寸无效");
    }

    Ok(Analysis {
        name: bundle_name.to_string(),
        root_name,
        face_order: walker.face_order.unwrap_or(walker.parts.len()),
        parts: walker.parts,
        face: walker.face,
        canvas,
    })
}
