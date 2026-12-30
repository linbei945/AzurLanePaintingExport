//! Test helpers shared by unit tests (builds synthetic analyses).

use crate::geometry::{Analysis, ExtTransform, FaceSlot, Part, TransformData, V2};
use std::sync::Arc;

/// RectTransform description used by the tests.
#[derive(Clone, Debug)]
pub struct RectSpec {
    pub anchored_position: (f64, f64),
    pub size_delta: (f64, f64),
    pub pivot: (f64, f64),
    pub anchor_min: (f64, f64),
    pub anchor_max: (f64, f64),
    pub local_scale: (f64, f64),
}

impl RectSpec {
    /// Child anchored at `pos` with `size` (zero anchors, top-left pivot).
    pub fn new(pos: (f64, f64), size: (f64, f64)) -> Self {
        Self {
            anchored_position: pos,
            size_delta: size,
            pivot: (0.0, 0.0),
            anchor_min: (0.0, 0.0),
            anchor_max: (0.0, 0.0),
            local_scale: (1.0, 1.0),
        }
    }
}

/// Root canvas transform (1920x1080).
pub fn root_transform() -> Arc<ExtTransform> {
    let data = TransformData {
        is_rect: true,
        go_name: "root".into(),
        local_position: V2::default(),
        local_scale: V2::new(1.0, 1.0),
        anchor_min: V2::default(),
        anchor_max: V2::default(),
        anchored_position: V2::default(),
        size_delta: V2::new(1920.0, 1080.0),
        pivot: V2::default(),
        children: vec![],
    };
    ExtTransform::new(data, None)
}

#[allow(clippy::too_many_arguments)]
pub fn rect_transform(
    go_name: &str,
    anchored_position: (f64, f64),
    size_delta: (f64, f64),
    pivot: (f64, f64),
    anchor_min: (f64, f64),
    anchor_max: (f64, f64),
    local_scale: (f64, f64),
    _name: &str,
) -> TransformData {
    TransformData {
        is_rect: true,
        go_name: go_name.to_string(),
        local_position: V2::default(),
        local_scale: V2::new(local_scale.0, local_scale.1),
        anchor_min: V2::new(anchor_min.0, anchor_min.1),
        anchor_max: V2::new(anchor_max.0, anchor_max.1),
        anchored_position: V2::new(anchored_position.0, anchored_position.1),
        size_delta: V2::new(size_delta.0, size_delta.1),
        pivot: V2::new(pivot.0, pivot.1),
        children: vec![],
    }
}

pub fn make_part(
    go_name: &str,
    name: &str,
    spec: RectSpec,
    parent: Arc<ExtTransform>,
    raw_size: Option<(f64, f64)>,
) -> Part {
    let data = TransformData {
        is_rect: true,
        go_name: go_name.to_string(),
        local_position: V2::default(),
        local_scale: V2::new(spec.local_scale.0, spec.local_scale.1),
        anchor_min: V2::new(spec.anchor_min.0, spec.anchor_min.1),
        anchor_max: V2::new(spec.anchor_max.0, spec.anchor_max.1),
        anchored_position: V2::new(spec.anchored_position.0, spec.anchored_position.1),
        size_delta: V2::new(spec.size_delta.0, spec.size_delta.1),
        pivot: V2::new(spec.pivot.0, spec.pivot.1),
        children: vec![],
    };
    let ext = ExtTransform::new(data, Some(parent));
    let size = ext.size();
    let raw = match raw_size {
        Some((w, h)) => V2::new(w, h),
        None => size,
    };
    Part::new(go_name.to_string(), name.to_string(), raw, ext, None, None, None)
}

pub fn make_analysis(
    parts: Vec<Part>,
    face: Option<FaceSlot>,
    canvas: (i32, i32),
    root_name: &str,
) -> Analysis {
    let face_order = parts.len();
    Analysis {
        name: "painting/test".into(),
        root_name: root_name.to_string(),
        parts,
        face,
        face_order,
        canvas,
    }
}
