//! Vectors, RectTransform walking, output frame fitting and face-slot placement.

use std::sync::Arc;

pub const CANVAS_SNAP: i32 = 2;
pub const ASPECT_TOLERANCE: f64 = 0.10;
pub const MAX_RENDER_PIXELS: f64 = 36_000_000.0;
/// 表情槽声明的 y 比实际内容低 1 个 UI 单位，贴图需要上移 1 个单位补偿。
pub const FACE_SLOT_Y_BIAS: f64 = 1.0;

/// Python `round(float)`: ties round to even.
#[inline]
pub fn py_round(x: f64) -> f64 {
    x.round_ties_even()
}

#[inline]
pub fn py_round_i(x: f64) -> i64 {
    x.round_ties_even() as i64
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V2 {
    pub x: f64,
    pub y: f64,
}

impl V2 {
    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn rounded(self) -> V2 {
        V2::new(py_round(self.x), py_round(self.y))
    }
}

impl std::ops::Add for V2 {
    type Output = V2;
    #[inline]
    fn add(self, o: V2) -> V2 {
        V2::new(self.x + o.x, self.y + o.y)
    }
}
impl std::ops::Sub for V2 {
    type Output = V2;
    #[inline]
    fn sub(self, o: V2) -> V2 {
        V2::new(self.x - o.x, self.y - o.y)
    }
}
impl std::ops::Mul for V2 {
    type Output = V2;
    #[inline]
    fn mul(self, o: V2) -> V2 {
        V2::new(self.x * o.x, self.y * o.y)
    }
}
impl std::ops::Mul<f64> for V2 {
    type Output = V2;
    #[inline]
    fn mul(self, s: f64) -> V2 {
        V2::new(self.x * s, self.y * s)
    }
}

/// A resolved PPtr: (serialized file index inside one loaded environment, path id).
pub type PPtr = (usize, i64);

/// Plain data read from a Transform / RectTransform component.
#[derive(Clone, Debug)]
pub struct TransformData {
    pub is_rect: bool,
    pub go_name: String,
    pub local_position: V2,
    pub local_scale: V2,
    pub anchor_min: V2,
    pub anchor_max: V2,
    pub anchored_position: V2,
    pub size_delta: V2,
    pub pivot: V2,
    pub children: Vec<(i32, i64)>,
}

/// A Transform linked to its parents.
#[derive(Debug)]
pub struct ExtTransform {
    pub data: TransformData,
    pub parent: Option<Arc<ExtTransform>>,
}

impl ExtTransform {
    pub fn new(data: TransformData, parent: Option<Arc<ExtTransform>>) -> Arc<Self> {
        Arc::new(Self { data, parent })
    }

    pub fn is_rect(&self) -> bool {
        self.data.is_rect
    }

    /// `local_scale` returns (1,1) for the root node (only children carry scale).
    pub fn local_scale(&self) -> V2 {
        if self.parent.is_some() {
            self.data.local_scale
        } else {
            V2::new(1.0, 1.0)
        }
    }

    /// RectTransform parent -> its cumulativeScale; plain Transform parent -> overallScale.
    pub fn cumulative_scale(&self) -> V2 {
        match &self.parent {
            Some(p) => {
                if p.is_rect() {
                    p.cumulative_scale()
                } else {
                    p.overall_scale()
                }
            }
            None => V2::new(1.0, 1.0),
        }
    }

    pub fn overall_scale(&self) -> V2 {
        self.local_scale() * self.cumulative_scale()
    }

    pub fn unscaled_size(&self) -> V2 {
        if !self.is_rect() {
            return V2::default();
        }
        let Some(p) = &self.parent else {
            return self.data.size_delta;
        };
        let anchors = self.data.anchor_max - self.data.anchor_min;
        anchors * p.size() + self.data.size_delta
    }

    pub fn size(&self) -> V2 {
        self.unscaled_size() * self.overall_scale()
    }

    pub fn pivot_position(&self) -> V2 {
        let Some(p) = &self.parent else {
            return if self.is_rect() {
                self.size() * self.data.pivot
            } else {
                V2::default()
            };
        };
        if self.is_rect() {
            if p.is_rect() {
                let anchors = self.data.anchor_max - self.data.anchor_min;
                anchors * p.size() * self.data.pivot
                    + self.data.anchor_min * p.size()
                    + p.origin()
                    + self.data.anchored_position * self.cumulative_scale()
            } else {
                p.pivot_position() + self.data.anchored_position * self.cumulative_scale()
            }
        } else {
            p.pivot_position() + self.data.local_position * self.cumulative_scale()
        }
    }

    pub fn origin(&self) -> V2 {
        if self.parent.is_none() {
            return V2::default();
        }
        if !self.is_rect() {
            return self.pivot_position();
        }
        self.pivot_position() - self.data.pivot * self.size()
    }

    /// True if this node or any ancestor GameObject has a banned name
    /// (`shop_hx` / `shadow`).
    pub fn is_banned(&self) -> bool {
        let mut node = Some(self);
        while let Some(n) = node {
            if crate::bundle::is_banned_name(&n.data.go_name) {
                return true;
            }
            node = n.parent.as_deref();
        }
        false
    }
}

/// A layer of the painting (one MeshImage part).
#[derive(Clone, Debug)]
pub struct Part {
    pub go_name: String,
    /// Sprite name (the "part name" used for parts/ export and overlay checks).
    pub name: String,
    pub raw_size: V2,
    /// `mRawSpriteSize` came from the prefab (false: fell back to texture size).
    pub raw_declared: bool,
    /// Texture size, the fallback basis when the declared raw size is unusable.
    pub tex_size: V2,
    /// `MeshImage.delta_offset_x/y`: mesh vertex offset in raw pixel space.
    pub delta: V2,
    pub transform: Arc<ExtTransform>,
    pub paste: V2,
    pub size: V2,
    /// Resolved sprite object (sf index, path id) and optional mesh.
    pub sprite: Option<PPtr>,
    pub mesh: Option<PPtr>,
    /// Texture reference resolved from the sprite when it is read.
    pub texture: Option<PPtr>,
}

impl Part {
    pub fn new(
        go_name: String,
        name: String,
        raw_size: V2,
        transform: Arc<ExtTransform>,
        sprite: Option<PPtr>,
        mesh: Option<PPtr>,
        texture: Option<PPtr>,
    ) -> Self {
        let paste = transform.origin().rounded();
        let size = transform.size();
        Self {
            go_name,
            name,
            raw_size,
            raw_declared: true,
            tex_size: raw_size,
            delta: V2::default(),
            transform,
            paste,
            size,
            sprite,
            mesh,
            texture,
        }
    }

    /// Declared raw size is plausible (rejects placeholder values like (4,4)).
    pub fn raw_usable(&self) -> bool {
        self.raw_size.x > 8.0 && self.raw_size.y > 8.0
    }
}

#[derive(Clone, Debug)]
pub struct FaceSlot {
    pub go_name: String,
    pub name: String,
    pub transform: Arc<ExtTransform>,
    pub paste: V2,
    pub size: V2,
}

impl FaceSlot {
    pub fn new(go_name: String, transform: Arc<ExtTransform>) -> Self {
        let paste = transform.origin().rounded();
        let size = transform.size();
        Self {
            go_name,
            name: "$face$".into(),
            transform,
            paste,
            size,
        }
    }
}

/// Result of analysis: everything needed to rebuild / compose / export.
#[derive(Clone, Debug)]
pub struct Analysis {
    /// bundle path like `painting/2b`
    pub name: String,
    pub root_name: String,
    pub parts: Vec<Part>,
    pub face: Option<FaceSlot>,
    /// Parts at index `>= face_order` are painted over the face slot.
    pub face_order: usize,
    /// native painting canvas (raw sprite size)
    pub canvas: (i32, i32),
}

/// Output frame: (scale, w, h, origin).
#[derive(Clone, Copy, Debug)]
pub struct Fit {
    pub scale: f64,
    pub w: i32,
    pub h: i32,
    pub origin: V2,
}

fn bounds(analysis: &Analysis) -> (f64, f64, f64, f64) {
    let mut left = f64::INFINITY;
    let mut bottom = f64::INFINITY;
    let mut right = f64::NEG_INFINITY;
    let mut top = f64::NEG_INFINITY;
    for p in &analysis.parts {
        left = left.min(p.paste.x);
        bottom = bottom.min(p.paste.y);
        right = right.max(p.paste.x + p.size.x);
        top = top.max(p.paste.y + p.size.y);
    }
    if let Some(f) = &analysis.face {
        left = left.min(f.paste.x);
        bottom = bottom.min(f.paste.y);
        right = right.max(f.paste.x + f.size.x);
        top = top.max(f.paste.y + f.size.y);
    }
    (left, bottom, right, top)
}

pub fn root_part<'a>(analysis: &'a Analysis) -> Option<&'a Part> {
    analysis.parts.iter().find(|p| p.go_name == analysis.root_name)
}

/// Output frame. `native=true`: native texture 1:1 (main layer's UI->pixel scale
/// is set by its raw texture width); `native=false`: game layout (UI units 1:1).
pub fn fit(analysis: &Analysis, native: bool) -> Fit {
    let (left, bottom, right, top) = bounds(analysis);
    let raw_w = (right - left).max(1.0);
    let raw_h = (top - bottom).max(1.0);

    if !native {
        let mut scale = 1.0_f64;
        let pixels = raw_w * raw_h;
        if pixels > MAX_RENDER_PIXELS {
            scale = (MAX_RENDER_PIXELS / pixels).sqrt();
        }
        let w = (py_round(raw_w * scale) as i32).max(1);
        let h = (py_round(raw_h * scale) as i32).max(1);
        return Fit {
            scale,
            w,
            h,
            origin: V2::new(left, bottom),
        };
    }

    let mut scale = 1.0_f64;
    if let Some(root) = root_part(analysis) {
        if root.size.x > 0.0 {
            scale = analysis.canvas.0 as f64 / root.size.x;
        }
    }
    let mut w = (py_round(raw_w * scale) as i32).max(1);
    let mut h = (py_round(raw_h * scale) as i32).max(1);
    let (cw, ch) = analysis.canvas;
    if (w - cw).abs() <= CANVAS_SNAP {
        w = cw;
    }
    if (h - ch).abs() <= CANVAS_SNAP {
        h = ch;
    }
    let pixels = (w as f64) * (h as f64);
    if pixels > MAX_RENDER_PIXELS {
        let k = (MAX_RENDER_PIXELS / pixels).sqrt();
        scale *= k;
        w = ((w as f64) * k).max(1.0) as i32;
        h = ((h as f64) * k).max(1.0) as i32;
    }
    Fit {
        scale,
        w,
        h,
        origin: V2::new(left, bottom),
    }
}

/// Pixel size of a layer: layout-scaled size snapped back to texture size when
/// within 2 px.
pub fn layer_size(part: &Part, scale: f64) -> (i32, i32) {
    let mut dw = (py_round(part.size.x * scale) as i32).max(1);
    let mut dh = (py_round(part.size.y * scale) as i32).max(1);
    let tw = (py_round(part.raw_size.x) as i32).max(1);
    let th = (py_round(part.raw_size.y) as i32).max(1);
    if (dw - tw).abs() <= CANVAS_SNAP {
        dw = tw;
    }
    if (dh - th).abs() <= CANVAS_SNAP {
        dh = th;
    }
    (dw, dh)
}

/// Face slot rect `(x, y, w, h)` in layout space (y-down).
fn layout_face_rect(analysis: &Analysis, f: &Fit) -> Option<(i64, i64, i64, i64)> {
    let slot = analysis.face.as_ref()?;
    let scale = f.scale;
    let h = f.h as f64;

    let dw_f = slot.size.x * scale;
    let dh_f = slot.size.y * scale;
    let dw = (py_round(dw_f) as i64).max(1);
    let dh = (py_round(dh_f) as i64).max(1);
    let x_f = (slot.paste.x - f.origin.x) * scale;
    let top_f = h - (slot.paste.y - f.origin.y + FACE_SLOT_Y_BIAS) * scale - dh_f;
    Some((py_round_i(x_f), py_round_i(top_f), dw, dh))
}

/// Face patch rect `(x, y, w, h, canvas_w, canvas_h)` in output pixels;
/// `offset` is (right, up). Native rects scale the layout rect with edge rounding.
pub fn face_layout(
    analysis: &Analysis,
    offset: (i32, i32),
    native: bool,
) -> Option<(i64, i64, i64, i64, i64, i64)> {
    let fl = fit(analysis, false);
    let (lx, ly, lw, lh) = layout_face_rect(analysis, &fl)?;
    let (x, y, w, h, cw, ch) = if native {
        let fn_ = fit(analysis, true);
        let kx = fn_.w as f64 / fl.w.max(1) as f64;
        let ky = fn_.h as f64 / fl.h.max(1) as f64;
        let x0 = py_round_i(lx as f64 * kx);
        let x1 = py_round_i((lx + lw) as f64 * kx);
        let y0 = py_round_i(ly as f64 * ky);
        let y1 = py_round_i((ly + lh) as f64 * ky);
        (
            x0,
            y0,
            (x1 - x0).max(1),
            (y1 - y0).max(1),
            fn_.w as i64,
            fn_.h as i64,
        )
    } else {
        (lx, ly, lw, lh, fl.w as i64, fl.h as i64)
    };
    Some((
        x + offset.0 as i64,
        y - offset.1 as i64,
        w,
        h,
        cw,
        ch,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{make_analysis, make_part, root_transform, RectSpec};

    #[test]
    fn transform_geometry() {
        let root = root_transform();
        let p = make_part("layer", "layer", RectSpec::new((100.0, 50.0), (200.0, 100.0)), root, None);
        assert_eq!((p.paste.x, p.paste.y), (100.0, 50.0));
        assert_eq!((p.size.x, p.size.y), (200.0, 100.0));
    }

    #[test]
    fn transform_with_anchors() {
        let root = root_transform();
        let tr = crate::testing::rect_transform(
            "child",
            (0.0, 0.0),
            (0.0, 0.0),
            (0.5, 0.5),
            (0.0, 0.0),
            (1.0, 1.0),
            (1.0, 1.0),
            "child",
        );
        let ext = ExtTransform::new(tr, Some(root));
        assert_eq!((ext.size().x, ext.size().y), (1920.0, 1080.0));
    }

    #[test]
    fn plain_transform_does_not_crash() {
        let root = root_transform();
        let tr = TransformData {
            is_rect: false,
            go_name: "plain".into(),
            local_position: V2::new(30.0, 40.0),
            local_scale: V2::new(1.0, 1.0),
            anchor_min: V2::default(),
            anchor_max: V2::default(),
            anchored_position: V2::default(),
            size_delta: V2::default(),
            pivot: V2::default(),
            children: vec![],
        };
        let ext = ExtTransform::new(tr, Some(root));
        assert_eq!((ext.origin().x, ext.origin().y), (30.0, 40.0));
    }

    #[test]
    fn plain_transform_parent_scale_is_inherited() {
        // root (Rect) -> plain (Transform, scale 0.5) -> rect leaf
        let root = root_transform();
        let plain = TransformData {
            is_rect: false,
            go_name: "plain".into(),
            local_position: V2::default(),
            local_scale: V2::new(0.5, 0.5),
            anchor_min: V2::default(),
            anchor_max: V2::default(),
            anchored_position: V2::default(),
            size_delta: V2::default(),
            pivot: V2::default(),
            children: vec![],
        };
        let plain_ext = ExtTransform::new(plain, Some(root));
        assert_eq!(plain_ext.overall_scale().x, 0.5);

        let leaf_data = crate::testing::rect_transform(
            "leaf",
            (10.0, 10.0),
            (100.0, 100.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (1.0, 1.0),
            "leaf",
        );
        let leaf = ExtTransform::new(leaf_data, Some(plain_ext));
        // A plain-Transform parent passes its overall scale down.
        assert_eq!(leaf.cumulative_scale().x, 0.5);
        assert_eq!(leaf.origin().x, 5.0);
        assert_eq!(leaf.size().x, 50.0);
    }

    #[test]
    fn rect_transform_parent_keeps_cumulative_scale() {
        // root (Rect) -> rect mid (local scale 0.5) -> rect leaf
        let root = root_transform();
        let mid_data = crate::testing::rect_transform(
            "mid",
            (0.0, 0.0),
            (500.0, 500.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.5, 0.5),
            "mid",
        );
        let mid = ExtTransform::new(mid_data, Some(root));
        assert_eq!(mid.overall_scale().x, 0.5);
        let leaf_data = crate::testing::rect_transform(
            "leaf",
            (10.0, 10.0),
            (100.0, 100.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (1.0, 1.0),
            "leaf",
        );
        let leaf = ExtTransform::new(leaf_data, Some(mid));
        // RectTransform parent: only its cumulative scale (1.0) carries down.
        assert_eq!(leaf.cumulative_scale().x, 1.0);
        assert_eq!(leaf.overall_scale().x, 1.0);
        assert_eq!(leaf.origin().x, 10.0);
        assert_eq!(leaf.size().x, 100.0);
    }

    #[test]
    fn fit_keeps_normal_canvas() {
        let root = root_transform();
        let part = make_part("root", "root", RectSpec::new((0.0, 0.0), (1920.0, 1080.0)), root, Some((1920.0, 1080.0)));
        let a = make_analysis(vec![part], None, (1920, 1080), "root");
        let f = fit(&a, true);
        assert_eq!((f.scale, f.w, f.h), (1.0, 1920, 1080));
        assert_eq!((f.origin.x, f.origin.y), (0.0, 0.0));
    }

    #[test]
    fn fit_is_one_to_one_with_texture() {
        let root = root_transform();
        let part = make_part("root", "root", RectSpec::new((0.0, 0.0), (1000.0, 882.0)), root, Some((500.0, 440.0)));
        let a = make_analysis(vec![part], None, (500, 440), "root");
        let f = fit(&a, true);
        assert_eq!(f.scale, 0.5);
        assert_eq!(f.w, 500);
        assert_eq!(f.h, 440); // 882*0.5=441 snapped back to 440
    }

    #[test]
    fn fit_keeps_overhang() {
        let root = root_transform();
        let rp = make_part("root", "root", RectSpec::new((0.0, 0.0), (1015.0, 1024.0)), root.clone(), Some((1015.0, 982.0)));
        let bg = make_part("bg", "bg", RectSpec::new((0.0, 0.0), (1015.0, 1024.0)), root, Some((1015.0, 982.0)));
        let a = make_analysis(vec![rp, bg], None, (1015, 982), "root");
        let f = fit(&a, true);
        assert_eq!((f.w, f.h), (1015, 1024));
    }

    #[test]
    fn fit_clamps_huge_canvas() {
        let root = root_transform();
        let p = make_part("root", "root", RectSpec::new((0.0, 0.0), (8000.0, 8000.0)), root, Some((8000.0, 8000.0)));
        let a = make_analysis(vec![p], None, (8000, 8000), "root");
        let f = fit(&a, true);
        assert!((f.w as i64) * (f.h as i64) <= MAX_RENDER_PIXELS as i64);
        assert!(f.scale < 1.0);
    }

    #[test]
    fn boundings_include_face() {
        let root = root_transform();
        let part = make_part("layer", "layer", RectSpec::new((0.0, 0.0), (100.0, 100.0)), root.clone(), Some((100.0, 100.0)));
        let ftr = crate::testing::rect_transform("face", (-50.0, 200.0), (40.0, 40.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (1.0, 1.0), "face");
        let face = FaceSlot::new("face".into(), ExtTransform::new(ftr, Some(root)));
        let a = make_analysis(vec![part], Some(face), (1920, 1080), "root");
        let f = fit(&a, true);
        assert_eq!((f.origin.x, f.origin.y), (-50.0, 0.0));
        assert_eq!((f.w, f.h), (150, 240));
    }

    #[test]
    fn fit_layout_mode() {
        let root = root_transform();
        let p = make_part("root", "root", RectSpec::new((0.0, 0.0), (1000.0, 882.0)), root, Some((500.0, 440.0)));
        let a = make_analysis(vec![p], None, (500, 440), "root");
        let f = fit(&a, false);
        assert_eq!((f.scale, f.w, f.h), (1.0, 1000, 882));
    }

    #[test]
    fn face_slot_y_bias() {
        let root = root_transform();
        let part = make_part("body", "body", RectSpec::new((0.0, 0.0), (200.0, 200.0)), root.clone(), Some((200.0, 200.0)));
        let ftr = crate::testing::rect_transform("face", (50.0, 50.0), (40.0, 40.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0), (1.0, 1.0), "face");
        let face = FaceSlot::new("face".into(), ExtTransform::new(ftr, Some(root)));
        let a = make_analysis(vec![part], Some(face), (200, 200), "root");
        assert_eq!(face_layout(&a, (0, 0), true), Some((50, 109, 40, 40, 200, 200)));
        assert_eq!(face_layout(&a, (0, 3), true).unwrap().1, 106);
        assert_eq!(face_layout(&a, (0, -2), true).unwrap().1, 111);
    }
}
