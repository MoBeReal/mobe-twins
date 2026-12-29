//! MoBe Twins: finds duplicate files in one or more folders, by exact content, similar names,
//! similar photos and similar videos.

pub mod app;
pub mod clips;
pub mod content;
#[cfg(windows)]
pub mod context_menu;
pub mod documents;
pub mod export;
pub mod look;
pub mod names;
pub mod photos;
pub mod preview;
pub mod remove;
pub mod scan;
pub mod single_instance;
pub mod skip;
pub mod system;
pub mod theme;
#[cfg(windows)]
pub mod tray;
pub mod update;
pub mod video;
pub mod widgets;

pub const APP_NAME: &str = "MoBe Twins";
pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon256.png");
pub const TRAY_ICON_PNG: &[u8] = include_bytes!("../assets/icon32.png");

/// Decodes one of the built-in icons to RGBA pixels, width and height.
pub fn decode_png(png: &[u8]) -> (Vec<u8>, u32, u32) {
    let image = image::load_from_memory(png).expect("the icon is a valid PNG").to_rgba8();
    let (width, height) = image.dimensions();
    (image.into_raw(), width, height)
}

/// What the background work is doing, for the progress bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub stage: &'static str,
    pub done: u64,
    /// 0 when the total isn't known yet.
    pub total: u64,
    /// `done` and `total` are bytes rather than files.
    pub bytes: bool,
    /// The file or folder that is being read. `None` if it's still the last one, or none.
    pub file: Option<std::path::PathBuf>,
    /// Files that don't have to be read, because they were read in an earlier scan.
    pub remembered: u64,
}
