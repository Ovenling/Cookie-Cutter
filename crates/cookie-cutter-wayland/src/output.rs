use serde::{Deserialize, Serialize};

/// The transform advertised by `wl_output.geometry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "raw", rename_all = "snake_case")]
pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
    Unknown(u32),
}

/// Physical subpixel layout reported by the compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "kind", content = "raw", rename_all = "snake_case")]
pub enum OutputSubpixel {
    #[default]
    Unknown,
    None,
    HorizontalRgb,
    HorizontalBgr,
    VerticalRgb,
    VerticalBgr,
    Unrecognized(u32),
}

/// One mode announced by a `wl_output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputMode {
    pub width: i32,
    pub height: i32,
    /// Millihertz, as defined by the core Wayland protocol.
    pub refresh_millihz: i32,
    pub current: bool,
    pub preferred: bool,
}

/// Best-effort metadata for one registry output.
///
/// `logical_position` and `logical_size` are populated only when xdg-output is
/// available. Their absence is preserved rather than inferred from physical data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputInfo {
    pub registry_name: u32,
    pub advertised_version: u32,
    pub name: Option<String>,
    pub description: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub compositor_position: Option<(i32, i32)>,
    pub physical_size_mm: Option<(i32, i32)>,
    pub subpixel: OutputSubpixel,
    pub transform: OutputTransform,
    pub scale: i32,
    pub modes: Vec<OutputMode>,
    pub logical_position: Option<(i32, i32)>,
    pub logical_size: Option<(i32, i32)>,
    pub wl_done: bool,
    pub xdg_done: bool,
}

impl OutputInfo {
    pub(crate) fn new(registry_name: u32, advertised_version: u32) -> Self {
        Self {
            registry_name,
            advertised_version,
            name: None,
            description: None,
            make: None,
            model: None,
            compositor_position: None,
            physical_size_mm: None,
            subpixel: OutputSubpixel::Unknown,
            transform: OutputTransform::Normal,
            scale: 1,
            modes: Vec::new(),
            logical_position: None,
            logical_size: None,
            wl_done: false,
            xdg_done: false,
        }
    }

    pub(crate) fn update_mode(&mut self, mode: OutputMode) {
        if let Some(existing) = self.modes.iter_mut().find(|existing| {
            existing.width == mode.width
                && existing.height == mode.height
                && existing.refresh_millihz == mode.refresh_millihz
        }) {
            *existing = mode;
        } else {
            self.modes.push(mode);
            self.modes
                .sort_by_key(|mode| (mode.width, mode.height, mode.refresh_millihz));
        }
    }
}

/// Input capabilities announced by one `wl_seat`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeatInfo {
    pub registry_name: u32,
    pub advertised_version: u32,
    pub name: Option<String>,
    pub has_pointer: bool,
    pub has_keyboard: bool,
    pub has_touch: bool,
}

impl SeatInfo {
    pub(crate) fn new(registry_name: u32, advertised_version: u32) -> Self {
        Self {
            registry_name,
            advertised_version,
            name: None,
            has_pointer: false,
            has_keyboard: false,
            has_touch: false,
        }
    }
}
