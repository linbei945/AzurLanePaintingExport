//! Pure-Rust core: AssetBundle parsing, mesh rebuild, layout composition,
//! face merging, loading-background export and PNG output.

pub mod bundle;
pub mod cli;
pub mod export;
pub mod faces;
pub mod geometry;
pub mod image;
pub mod mesh;
pub mod pngio;
pub mod preview;
pub mod source;
#[cfg(test)]
pub mod testing;
pub mod texture;
pub mod typetree;

pub use geometry::{
    fit, face_layout, layer_size, FaceSlot, Fit, Part, V2, CANVAS_SNAP, ASPECT_TOLERANCE,
    FACE_SLOT_Y_BIAS, MAX_RENDER_PIXELS,
};
pub use image::RgbaImage;

pub const APP_NAME: &str = "碧蓝航线立绘导出器";
pub const APP_VERSION: &str = "2.0.1";
pub const FACE_RULE_VERSION: u32 = 2;
