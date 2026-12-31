mod profiles;
pub use profiles::ToolProfiles;

use serde::{Deserialize, Serialize};

use crate::CoreError;

pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Retained editor state is kept deliberately below the transient image budget.
/// This leaves headroom for captured pixels, presentation buffers, and export
/// intermediates while still allowing large annotation documents.
pub const MAXIMUM_RETAINED_SCENE_MEMORY_BYTES: u64 = 256 * 1_024 * 1_024;
const RETAINED_SCENE_IMAGE_MEMORY_DIVISOR: u64 = 4;

/// Canonical application configuration shared by manual and declarative installs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub capture: CaptureConfig,
    pub global_shortcuts: GlobalShortcuts,
    pub editor: EditorConfig,
    pub save: SaveConfig,
    pub pantry: PantryConfig,
    pub rolling_pin: RollingPinConfig,
    pub notifications: NotificationConfig,
    pub limits: LimitsConfig,
    pub tools: ToolDefaults,
    pub profiles: ToolProfiles,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            capture: CaptureConfig::default(),
            global_shortcuts: GlobalShortcuts::default(),
            editor: EditorConfig::default(),
            save: SaveConfig::default(),
            pantry: PantryConfig::default(),
            rolling_pin: RollingPinConfig::default(),
            notifications: NotificationConfig::default(),
            limits: LimitsConfig::default(),
            tools: ToolDefaults::default(),
            profiles: ToolProfiles::default(),
        }
    }
}

/// System-wide actions are opt-in and distinct from in-editor commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalShortcuts {
    pub capture: Vec<crate::shortcuts::KeyChord>,
}

impl Config {
    pub fn capture_hotkeys(&self) -> Vec<ovenling_hotkeys::Binding> {
        self.global_shortcuts
            .capture
            .iter()
            .enumerate()
            .map(|(i, chord)| ovenling_hotkeys::Binding {
                id: u32::try_from(i).unwrap_or(u32::MAX),
                chord: chord.clone(),
                description: "Capture a screenshot".into(),
            })
            .collect()
    }

    /// Parses TOML with defaults while rejecting every unknown key.
    pub fn from_toml(source: &str) -> Result<Self, CoreError> {
        let config: Self = toml::from_str(source)
            .map_err(|error| CoreError::invalid_config("toml", error.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn to_toml(&self) -> Result<String, CoreError> {
        self.validate()?;
        toml::to_string_pretty(self)
            .map_err(|error| CoreError::invalid_config("toml", error.to_string()))
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchema {
                found: self.schema_version,
                expected: CONFIG_SCHEMA_VERSION,
            });
        }
        self.capture.validate()?;
        ovenling_hotkeys::validate(&self.capture_hotkeys())
            .map_err(|message| CoreError::invalid_config("global_shortcuts.capture", message))?;
        self.editor.validate(self.rolling_pin.enable)?;
        self.save.validate()?;
        self.pantry.validate()?;
        self.rolling_pin.validate()?;
        self.notifications.validate()?;
        self.limits.validate()?;
        self.tools.validate()?;
        self.profiles.validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureBackendPreference {
    #[default]
    Auto,
    ExtImageCopy,
    WlrScreencopy,
    Portal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
// Independent user-facing feature switches, not mutually exclusive states.
#[allow(clippy::struct_excessive_bools)]
pub struct CaptureConfig {
    pub dim_amount: f64,
    pub include_cursor: bool,
    pub capture_timeout_ms: u32,
    pub preferred_backend: CaptureBackendPreference,
    pub include_rolling_pin: bool,
    pub select_all_screens_by_default: bool,
    pub easy_window_selection: bool,
    pub easy_window_section_selection: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            dim_amount: 0.35,
            include_cursor: false,
            capture_timeout_ms: 1_500,
            preferred_backend: CaptureBackendPreference::Auto,
            include_rolling_pin: false,
            select_all_screens_by_default: true,
            easy_window_selection: true,
            easy_window_section_selection: true,
        }
    }
}

impl CaptureConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("capture.dim_amount", self.dim_amount, 0.0, 1.0)?;
        integer_range(
            "capture.capture_timeout_ms",
            u64::from(self.capture_timeout_ms),
            100,
            30_000,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DefaultTool {
    #[default]
    Region,
    Pointer,
    Qr,
    Pencil,
    Brush,
    Rectangle,
    Ellipse,
    Arrow,
    Step,
    Text,
    Highlight,
    BlurHighlight,
    Blur,
    SmartCensor,
    Pixelate,
    StrongBlur,
    StrongPixelate,
    Eraser,
}

/// Individually optional toolbar tools. Region and Select are deliberately absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisabledTool {
    Qr,
    Pencil,
    Brush,
    Rectangle,
    Star,
    Heart,
    Polygon,
    Triangle,
    Diamond,
    Hexagon,
    Ellipse,
    Arrow,
    Step,
    Text,
    Highlight,
    BlurHighlight,
    Blur,
    SmartCensor,
    Pixelate,
    StrongBlur,
    StrongPixelate,
    Eraser,
}

impl DisabledTool {
    #[must_use]
    pub const fn for_shape(shape: ShapeKind) -> Self {
        match shape {
            ShapeKind::Rectangle => Self::Rectangle,
            ShapeKind::Star => Self::Star,
            ShapeKind::Heart => Self::Heart,
            ShapeKind::Polygon => Self::Polygon,
            ShapeKind::Triangle => Self::Triangle,
            ShapeKind::Diamond => Self::Diamond,
            ShapeKind::Hexagon => Self::Hexagon,
        }
    }
    #[must_use]
    pub const fn for_tool(tool: crate::ToolKind, shape: ShapeKind) -> Option<Self> {
        use crate::ToolKind;
        Some(match tool {
            ToolKind::Region | ToolKind::Pointer => return None,
            ToolKind::Pencil => Self::Pencil,
            ToolKind::Brush => Self::Brush,
            ToolKind::Rectangle => Self::for_shape(shape),
            ToolKind::Ellipse => Self::Ellipse,
            ToolKind::Arrow => Self::Arrow,
            ToolKind::Step => Self::Step,
            ToolKind::Text => Self::Text,
            ToolKind::Highlight => Self::Highlight,
            ToolKind::BlurHighlight => Self::BlurHighlight,
            ToolKind::Blur => Self::Blur,
            ToolKind::SmartCensor => Self::SmartCensor,
            ToolKind::Pixelate => Self::Pixelate,
            ToolKind::StrongBlur => Self::StrongBlur,
            ToolKind::StrongPixelate => Self::StrongPixelate,
            ToolKind::Eraser => Self::Eraser,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolbarLayout {
    #[default]
    Spacious,
    Compact,
}

/// Timing curve for the hover outline moving between targets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TargetTransitionEasing {
    Smoothstep,
    Linear,
    EaseIn,
    #[default]
    EaseOut,
    EaseInOut,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Independent toolbar visibility options in the public TOML schema"
)]
pub struct EditorConfig {
    #[serde(default)]
    pub shortcuts: crate::shortcuts::ShortcutBindings,
    pub handle_size: f64,
    pub hit_slop: f64,
    pub minimum_region_size: f64,
    pub undo_limit: usize,
    pub step_counter_start: i64,
    pub toolbar_layout: ToolbarLayout,
    pub default_tool: DefaultTool,
    pub disabled_tools: Vec<DisabledTool>,
    pub show_copy: bool,
    pub show_save: bool,
    pub show_save_as: bool,
    pub show_pin: bool,
    pub separate_region_actions: bool,
    pub region_colors: Vec<HexColor>,
    pub selection_colors: Vec<HexColor>,
    pub padding_outline_color: HexColor,
    pub padding_background_color: HexColor,
    /// Logical pixels per second; zero stops the marching border.
    pub selection_animation_speed: f64,
    pub target_highlight_color: HexColor,
    /// Milliseconds between hover targets; zero changes bounds immediately.
    pub target_transition_ms: u32,
    pub target_transition_easing: TargetTransitionEasing,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            shortcuts: crate::shortcuts::ShortcutBindings::default(),
            handle_size: 9.0,
            hit_slop: 6.0,
            minimum_region_size: 3.0,
            undo_limit: 500,
            step_counter_start: 1,
            toolbar_layout: ToolbarLayout::default(),
            default_tool: DefaultTool::Region,
            disabled_tools: Vec::new(),
            show_copy: true,
            show_save: true,
            show_save_as: true,
            show_pin: true,
            separate_region_actions: true,
            region_colors: vec![white(), HexColor("#000000".into())],
            selection_colors: vec![white(), HexColor("#000000".into())],
            padding_outline_color: HexColor("#00cde6".into()),
            padding_background_color: HexColor("#00bedc30".into()),
            selection_animation_speed: 24.,
            target_highlight_color: HexColor("#ffbf47".into()),
            target_transition_ms: 220,
            target_transition_easing: TargetTransitionEasing::default(),
        }
    }
}

impl EditorConfig {
    /// Separate outputs are offered only for independent, explicit region groups.
    #[must_use]
    pub fn separate_region_actions_available(&self, regions: &[crate::CaptureRegion]) -> bool {
        self.separate_region_actions
            && regions.len() > 1
            && crate::capture_region_groups(regions).len() > 1
    }

    #[must_use]
    pub fn tool_enabled(&self, tool: crate::ToolKind, shape: ShapeKind) -> bool {
        DisabledTool::for_tool(tool, shape).is_none_or(|tool| !self.disabled_tools.contains(&tool))
    }
    #[must_use]
    pub fn shape_enabled(&self, shape: ShapeKind) -> bool {
        !self
            .disabled_tools
            .contains(&DisabledTool::for_shape(shape))
    }

    fn validate(&self, pin: bool) -> Result<(), CoreError> {
        self.shortcuts
            .clone()
            .with_pin_enabled(pin)
            .validate()
            .map_err(|message| CoreError::invalid_config("editor.shortcuts", message))?;
        for color in &self.region_colors {
            color.validate("editor.region_colors")?;
        }
        for color in &self.selection_colors {
            color.validate("editor.selection_colors")?;
        }
        self.padding_outline_color
            .validate("editor.padding_outline_color")?;
        self.padding_background_color
            .validate("editor.padding_background_color")?;
        self.target_highlight_color
            .validate("editor.target_highlight_color")?;
        finite_range(
            "editor.selection_animation_speed",
            self.selection_animation_speed,
            0.,
            10000.,
        )?;
        integer_range(
            "editor.target_transition_ms",
            u64::from(self.target_transition_ms),
            0,
            60000,
        )?;
        finite_range("editor.handle_size", self.handle_size, 1.0, 128.0)?;
        finite_range("editor.hit_slop", self.hit_slop, 0.0, 128.0)?;
        finite_range(
            "editor.minimum_region_size",
            self.minimum_region_size,
            1.0,
            4_096.0,
        )?;
        integer_range(
            "editor.undo_limit",
            usize_to_u64(self.undo_limit, "editor.undo_limit")?,
            1,
            10_000,
        )?;
        if self.step_counter_start < 0 {
            return Err(CoreError::invalid_config(
                "editor.step_counter_start",
                "must be non-negative",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaveConfig {
    pub directory: String,
    pub filename: String,
    pub create_directory: bool,
    pub file_mode: String,
}

impl Default for SaveConfig {
    fn default() -> Self {
        Self {
            directory: "xdg-pictures:Screenshots/{year}/{month}/{day}".to_owned(),
            filename: "Screenshot_{date}_{time}.png".to_owned(),
            create_directory: true,
            file_mode: "0600".to_owned(),
        }
    }
}

impl SaveConfig {
    fn validate(&self) -> Result<(), CoreError> {
        validate_xdg_path(&self.directory)?;
        validate_filename_template(&self.filename)?;
        validate_file_mode(&self.file_mode)
    }
}

/// Optional integration with the Pantry desktop shelf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PantryConfig {
    pub enable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shelf: Option<String>,
    pub command: String,
}

impl Default for PantryConfig {
    fn default() -> Self {
        Self {
            enable: false,
            shelf: None,
            command: "pantry".into(),
        }
    }
}

impl PantryConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.command.trim().is_empty() || self.command.contains('\0') {
            return Err(CoreError::invalid_config(
                "pantry.command",
                "must be nonblank and contain no NUL bytes",
            ));
        }
        // Match Pantry's shelf-name contract before starting its executable.
        if let Some(name) = &self.shelf
            && (name.is_empty()
                || name.len() > 48
                || name.starts_with(' ')
                || name.ends_with(' ')
                || name.contains("  ")
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b' ')))
        {
            return Err(CoreError::invalid_config(
                "pantry.shelf",
                "must contain 1–48 ASCII letters, digits, hyphens, or underscores, separated by single spaces",
            ));
        }
        Ok(())
    }
}

/// Integration with the independent Rolling Pin image-pinning application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RollingPinConfig {
    pub enable: bool,
    /// Literal executable name or path. The integration never invokes a shell.
    pub command: String,
}

impl Default for RollingPinConfig {
    fn default() -> Self {
        Self {
            enable: false,
            command: "rolling-pin".into(),
        }
    }
}

impl RollingPinConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.command.trim().is_empty() || self.command.contains('\0') {
            return Err(CoreError::invalid_config(
                "rolling_pin.command",
                "must be nonblank and contain no NUL bytes",
            ));
        }
        Ok(())
    }
}

/// Desktop notification policy with per-action overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationConfig {
    pub enabled: bool,
    pub timeout_ms: u32,
    pub copy: NotificationActionConfig,
    pub save: NotificationActionConfig,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_ms: 3_000,
            copy: NotificationActionConfig::default(),
            save: NotificationActionConfig::default(),
        }
    }
}

impl NotificationConfig {
    fn validate(&self) -> Result<(), CoreError> {
        integer_range(
            "notifications.timeout_ms",
            u64::from(self.timeout_ms),
            0,
            60_000,
        )?;
        self.copy.validate("notifications.copy")?;
        self.save.validate("notifications.save")
    }
}

/// Optional values which override the global policy for one notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationActionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

impl NotificationActionConfig {
    fn validate(&self, field: &'static str) -> Result<(), CoreError> {
        if let Some(title) = &self.title {
            validate_notification_template(field, "title", title, 256)?;
        }
        if let Some(body) = &self.body {
            validate_notification_template(field, "body", body, 4_096)?;
        }
        if let Some(timeout_ms) = self.timeout_ms {
            integer_range(field, u64::from(timeout_ms), 0, 60_000)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    pub easy_section_selection_timeout_ms: u32,
    pub maximum_easy_section_selection_windows: usize,
    pub maximum_easy_section_selection_sections: usize,
    pub maximum_capture_megapixels: u32,
    pub maximum_export_megapixels: u32,
    pub maximum_image_dimension: u32,
    pub maximum_image_memory_mib: u32,
    pub maximum_scene_objects: usize,
    pub maximum_text_bytes: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            easy_section_selection_timeout_ms: 1_000,
            maximum_easy_section_selection_windows: 64,
            maximum_easy_section_selection_sections: 1_024,
            maximum_capture_megapixels: 128,
            maximum_export_megapixels: 128,
            maximum_image_dimension: 65_535,
            maximum_image_memory_mib: 1_024,
            maximum_scene_objects: 10_000,
            maximum_text_bytes: 65_536,
        }
    }
}

impl LimitsConfig {
    fn validate(&self) -> Result<(), CoreError> {
        integer_range(
            "limits.easy_section_selection_timeout_ms",
            u64::from(self.easy_section_selection_timeout_ms),
            1,
            30_000,
        )?;
        integer_range(
            "limits.maximum_easy_section_selection_windows",
            usize_to_u64(
                self.maximum_easy_section_selection_windows,
                "limits.maximum_easy_section_selection_windows",
            )?,
            1,
            4_096,
        )?;
        integer_range(
            "limits.maximum_easy_section_selection_sections",
            usize_to_u64(
                self.maximum_easy_section_selection_sections,
                "limits.maximum_easy_section_selection_sections",
            )?,
            1,
            16_384,
        )?;
        integer_range(
            "limits.maximum_capture_megapixels",
            u64::from(self.maximum_capture_megapixels),
            1,
            16_384,
        )?;
        integer_range(
            "limits.maximum_export_megapixels",
            u64::from(self.maximum_export_megapixels),
            1,
            16_384,
        )?;
        integer_range(
            "limits.maximum_image_dimension",
            u64::from(self.maximum_image_dimension),
            1,
            1_000_000,
        )?;
        integer_range(
            "limits.maximum_image_memory_mib",
            u64::from(self.maximum_image_memory_mib),
            1,
            1_048_576,
        )?;
        integer_range(
            "limits.maximum_scene_objects",
            usize_to_u64(self.maximum_scene_objects, "limits.maximum_scene_objects")?,
            1,
            1_000_000,
        )?;
        integer_range(
            "limits.maximum_text_bytes",
            usize_to_u64(self.maximum_text_bytes, "limits.maximum_text_bytes")?,
            1,
            16 * 1_024 * 1_024,
        )
    }

    #[must_use]
    pub fn maximum_capture_pixels(&self) -> u64 {
        u64::from(self.maximum_capture_megapixels) * 1_000_000
    }

    #[must_use]
    pub fn maximum_export_pixels(&self) -> u64 {
        u64::from(self.maximum_export_megapixels) * 1_000_000
    }

    #[must_use]
    pub fn maximum_image_memory_bytes(&self) -> u64 {
        u64::from(self.maximum_image_memory_mib) * 1_024 * 1_024
    }

    /// Derives the aggregate current-scene plus undo/redo memory policy from
    /// the existing image-memory limit. No independent configuration knob is
    /// needed, so declarative and manually-authored configurations agree.
    #[must_use]
    pub fn maximum_retained_scene_memory_bytes(&self) -> u64 {
        (self.maximum_image_memory_bytes() / RETAINED_SCENE_IMAGE_MEMORY_DIVISOR)
            .min(MAXIMUM_RETAINED_SCENE_MEMORY_BYTES)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ToolDefaults {
    pub qr: QrToolConfig,
    pub pencil: PencilToolConfig,
    pub brush: BrushToolConfig,
    pub rectangle: ShapeToolConfig,
    pub ellipse: ShapeToolConfig,
    pub arrow: ArrowToolConfig,
    pub step: StepToolConfig,
    pub text: TextToolConfig,
    pub highlight: HighlightToolConfig,
    pub blur_highlight: BlurHighlightToolConfig,
    pub blur: BlurToolConfig,
    pub pixelate: PixelateToolConfig,
    pub strong_blur: StrongBlurToolConfig,
    pub strong_pixelate: StrongPixelateToolConfig,
    pub eraser: EraserToolConfig,
}

impl ToolDefaults {
    fn validate(&self) -> Result<(), CoreError> {
        self.qr.color.validate("tools.qr.color")?;
        self.pencil.validate()?;
        self.brush.validate()?;
        self.rectangle.validate("tools.rectangle")?;
        self.ellipse.validate("tools.ellipse")?;
        self.arrow.validate()?;
        self.step.validate()?;
        self.text.validate()?;
        self.highlight.validate()?;
        self.blur_highlight.validate()?;
        self.blur.validate()?;
        self.pixelate.validate()?;
        self.strong_blur.validate()?;
        self.strong_pixelate.validate()?;
        self.eraser.validate()
    }
}

/// Appearance of editor-only scanner feedback; QR never creates annotations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QrToolConfig {
    pub color: HexColor,
}

impl Default for QrToolConfig {
    fn default() -> Self {
        Self {
            color: HexColor("#34d8ea".into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum StrokeCap {
    Square,
    #[default]
    Round,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ArrowHead {
    #[default]
    Filled,
    Open,
    None,
    Circle,
    Diamond,
    Bar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ShapeKind {
    #[default]
    Rectangle,
    Star,
    Heart,
    Polygon,
    Triangle,
    Diamond,
    Hexagon,
}
impl ShapeKind {
    pub const ALL: [Self; 7] = [
        Self::Rectangle,
        Self::Star,
        Self::Heart,
        Self::Polygon,
        Self::Triangle,
        Self::Diamond,
        Self::Hexagon,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rectangle",
            Self::Star => "Star",
            Self::Heart => "Heart",
            Self::Polygon => "N-gon",
            Self::Triangle => "Triangle",
            Self::Diamond => "Diamond",
            Self::Hexagon => "Hexagon",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum VerticalAlignment {
    #[default]
    Top,
    Middle,
    Bottom,
}
impl VerticalAlignment {
    pub fn offset(self, box_height: f64, content_height: f64) -> f64 {
        (box_height - content_height).max(0.)
            * match self {
                Self::Top => 0.,
                Self::Middle => 0.5,
                Self::Bottom => 1.,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HexColor(pub String);

impl HexColor {
    fn validate(&self, field: &'static str) -> Result<(), CoreError> {
        let valid_length = self.0.len() == 7 || self.0.len() == 9;
        let valid_digits = self
            .0
            .strip_prefix('#')
            .is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if valid_length && valid_digits {
            Ok(())
        } else {
            Err(CoreError::invalid_config(
                field,
                "must be #RRGGBB or #RRGGBBAA",
            ))
        }
    }
}

fn red() -> HexColor {
    HexColor("#ff3b30".to_owned())
}

fn white() -> HexColor {
    HexColor("#ffffff".to_owned())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PencilToolConfig {
    pub width: f64,
    pub opacity: f64,
    pub color: HexColor,
    pub smoothing: f64,
    pub cap: StrokeCap,
}

impl Default for PencilToolConfig {
    fn default() -> Self {
        Self {
            width: 3.0,
            opacity: 1.0,
            color: red(),
            smoothing: 0.25,
            cap: StrokeCap::Round,
        }
    }
}

impl PencilToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.pencil.width", self.width, 0.25, 512.0)?;
        finite_range("tools.pencil.opacity", self.opacity, 0.0, 1.0)?;
        finite_range("tools.pencil.smoothing", self.smoothing, 0.0, 1.0)?;
        self.color.validate("tools.pencil.color")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrushToolConfig {
    pub size: f64,
    pub hardness: f64,
    pub opacity: f64,
    pub color: HexColor,
}

impl Default for BrushToolConfig {
    fn default() -> Self {
        Self {
            size: 16.0,
            hardness: 0.75,
            opacity: 1.0,
            color: red(),
        }
    }
}

impl BrushToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.brush.size", self.size, 0.25, 1_024.0)?;
        finite_range("tools.brush.hardness", self.hardness, 0.0, 1.0)?;
        finite_range("tools.brush.opacity", self.opacity, 0.0, 1.0)?;
        self.color.validate("tools.brush.color")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShapeToolConfig {
    pub shape: ShapeKind,
    pub sides: f64,
    pub stroke_width: f64,
    pub stroke_opacity: f64,
    pub stroke_color: HexColor,
    pub fill_opacity: f64,
    pub fill_color: HexColor,
    pub corner_radius: f64,
}

impl Default for ShapeToolConfig {
    fn default() -> Self {
        Self {
            shape: ShapeKind::Rectangle,
            sides: 5.,
            stroke_width: 3.0,
            stroke_opacity: 1.0,
            stroke_color: red(),
            fill_opacity: 0.0,
            fill_color: red(),
            corner_radius: 0.0,
        }
    }
}

impl ShapeToolConfig {
    fn validate(&self, prefix: &'static str) -> Result<(), CoreError> {
        finite_range(prefix, self.sides, 3., 32.)?;
        finite_range(prefix, self.stroke_width, 0.0, 512.0)?;
        finite_range(prefix, self.stroke_opacity, 0.0, 1.0)?;
        finite_range(prefix, self.fill_opacity, 0.0, 1.0)?;
        finite_range(prefix, self.corner_radius, 0.0, 4_096.0)?;
        self.stroke_color.validate(prefix)?;
        self.fill_color.validate(prefix)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArrowToolConfig {
    pub end_color: Option<HexColor>,
    pub end_opacity: Option<f64>,
    pub end_head_size: Option<f64>,
    pub end_stroke_width: f64,
    pub start_head_style: ArrowHead,
    pub stroke_width: f64,
    pub opacity: f64,
    pub color: HexColor,
    pub head_style: ArrowHead,
    pub head_size: f64,
}

impl Default for ArrowToolConfig {
    fn default() -> Self {
        Self {
            end_color: None,
            end_opacity: None,
            end_head_size: None,
            end_stroke_width: 4.,
            start_head_style: ArrowHead::None,
            stroke_width: 4.0,
            opacity: 1.0,
            color: red(),
            head_style: ArrowHead::Filled,
            head_size: 14.0,
        }
    }
}

impl ArrowToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.arrow.stroke_width", self.stroke_width, 0., 512.0)?;
        finite_range(
            "tools.arrow.end_stroke_width",
            self.end_stroke_width,
            0.,
            512.0,
        )?;
        finite_range("tools.arrow.opacity", self.opacity, 0.0, 1.0)?;
        finite_range("tools.arrow.head_size", self.head_size, 1.0, 2_048.0)?;
        if let Some(color) = &self.end_color {
            color.validate("tools.arrow.end_color")?;
        }
        if let Some(opacity) = self.end_opacity {
            finite_range("tools.arrow.end_opacity", opacity, 0., 1.)?;
        }
        if let Some(size) = self.end_head_size {
            finite_range("tools.arrow.end_head_size", size, 1., 2048.)?;
        }
        self.color.validate("tools.arrow.color")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StepToolConfig {
    pub diameter: f64,
    pub fill_color: HexColor,
    pub text_color: HexColor,
}

impl Default for StepToolConfig {
    fn default() -> Self {
        Self {
            diameter: 28.0,
            fill_color: red(),
            text_color: white(),
        }
    }
}

impl StepToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.step.diameter", self.diameter, 4.0, 2_048.0)?;
        self.fill_color.validate("tools.step.fill_color")?;
        self.text_color.validate("tools.step.text_color")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextToolConfig {
    pub vertical_alignment: VerticalAlignment,
    pub font_family: String,
    pub font_size: f64,
    pub alignment: TextAlignment,
    pub weight: TextWeight,
    pub color: HexColor,
    pub opacity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlignment {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TextWeight {
    Light,
    #[default]
    Normal,
    Medium,
    Semibold,
    Bold,
    Black,
}

impl Default for TextToolConfig {
    fn default() -> Self {
        Self {
            vertical_alignment: VerticalAlignment::Top,
            font_family: "sans-serif".to_owned(),
            font_size: 24.0,
            alignment: TextAlignment::Left,
            weight: TextWeight::Normal,
            color: red(),
            opacity: 1.0,
        }
    }
}

impl TextToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        if self.font_family.trim().is_empty() || self.font_family.len() > 512 {
            return Err(CoreError::invalid_config(
                "tools.text.font_family",
                "must contain 1 to 512 bytes",
            ));
        }
        finite_range("tools.text.font_size", self.font_size, 1.0, 2_048.0)?;
        finite_range("tools.text.opacity", self.opacity, 0.0, 1.0)?;
        self.color.validate("tools.text.color")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HighlightToolConfig {
    pub opacity: f64,
    pub corner_radius: f64,
}

impl Default for HighlightToolConfig {
    fn default() -> Self {
        Self {
            opacity: 0.6,
            corner_radius: 16.0,
        }
    }
}

impl HighlightToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.highlight.opacity", self.opacity, 0.0, 1.0)?;
        finite_range(
            "tools.highlight.corner_radius",
            self.corner_radius,
            0.0,
            4_096.0,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlurHighlightToolConfig {
    pub radius: f64,
    pub corner_radius: f64,
}

impl Default for BlurHighlightToolConfig {
    fn default() -> Self {
        Self {
            radius: 12.0,
            corner_radius: 16.0,
        }
    }
}

impl BlurHighlightToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.blur_highlight.radius", self.radius, 0.5, 1_024.0)?;
        finite_range(
            "tools.blur_highlight.corner_radius",
            self.corner_radius,
            0.0,
            4_096.0,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlurToolConfig {
    pub radius: f64,
}

impl Default for BlurToolConfig {
    fn default() -> Self {
        Self { radius: 12.0 }
    }
}

impl BlurToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.blur.radius", self.radius, 0.5, 1_024.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PixelateToolConfig {
    pub block_size: f64,
}

impl Default for PixelateToolConfig {
    fn default() -> Self {
        Self { block_size: 12.0 }
    }
}

impl PixelateToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.pixelate.block_size", self.block_size, 1.0, 1_024.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrongBlurToolConfig {
    pub radius: f64,
}

impl Default for StrongBlurToolConfig {
    fn default() -> Self {
        Self { radius: 12.0 }
    }
}

impl StrongBlurToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.strong_blur.radius", self.radius, 0.5, 1_024.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrongPixelateToolConfig {
    pub block_size: f64,
}

impl Default for StrongPixelateToolConfig {
    fn default() -> Self {
        Self { block_size: 12.0 }
    }
}

impl StrongPixelateToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range(
            "tools.strong_pixelate.block_size",
            self.block_size,
            1.0,
            1_024.0,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EraserToolConfig {
    pub width: f64,
    pub hardness: f64,
}

impl Default for EraserToolConfig {
    fn default() -> Self {
        Self {
            width: 18.0,
            hardness: 1.0,
        }
    }
}

impl EraserToolConfig {
    fn validate(&self) -> Result<(), CoreError> {
        finite_range("tools.eraser.width", self.width, 0.25, 1_024.0)?;
        finite_range("tools.eraser.hardness", self.hardness, 0.0, 1.0)
    }
}

fn finite_range(
    field: &'static str,
    value: f64,
    minimum: f64,
    maximum: f64,
) -> Result<(), CoreError> {
    if !value.is_finite() {
        return Err(CoreError::invalid_config(field, "must be finite"));
    }
    if !(minimum..=maximum).contains(&value) {
        return Err(CoreError::invalid_config(
            field,
            format!("must be between {minimum} and {maximum}"),
        ));
    }
    Ok(())
}

fn integer_range(
    field: &'static str,
    value: u64,
    minimum: u64,
    maximum: u64,
) -> Result<(), CoreError> {
    if !(minimum..=maximum).contains(&value) {
        return Err(CoreError::invalid_config(
            field,
            format!("must be between {minimum} and {maximum}"),
        ));
    }
    Ok(())
}

fn usize_to_u64(value: usize, field: &'static str) -> Result<u64, CoreError> {
    u64::try_from(value).map_err(|_| CoreError::invalid_config(field, "does not fit in u64"))
}

fn validate_xdg_path(path: &str) -> Result<(), CoreError> {
    const ROOTS: &[&str] = &[
        "xdg-pictures",
        "xdg-documents",
        "xdg-download",
        "xdg-desktop",
    ];
    let Some((root, suffix)) = path.split_once(':') else {
        return Err(CoreError::invalid_config(
            "save.directory",
            "must use an explicit xdg-* root",
        ));
    };
    if !ROOTS.contains(&root) {
        return Err(CoreError::invalid_config(
            "save.directory",
            "contains an unsupported XDG root",
        ));
    }
    if suffix.is_empty()
        || suffix.starts_with('/')
        || suffix
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || suffix.contains(['\\', '\0', '$', '`', '~'])
    {
        return Err(CoreError::invalid_config(
            "save.directory",
            "contains an unsafe literal path",
        ));
    }
    Ok(())
}

fn validate_filename_template(template: &str) -> Result<(), CoreError> {
    if template.is_empty()
        || template.len() > 255
        || template.contains(['/', '\\', '\0', '$', '`'])
        || template == "."
        || template == ".."
        || !template
            .get(template.len().saturating_sub(4)..)
            .is_some_and(|extension| extension.eq_ignore_ascii_case(".png"))
    {
        return Err(CoreError::invalid_config(
            "save.filename",
            "must be a safe PNG basename",
        ));
    }
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err(CoreError::invalid_config(
                "save.filename",
                "contains an unterminated placeholder",
            ));
        };
        let name = &after_open[..close];
        if !matches!(name, "date" | "time") {
            return Err(CoreError::invalid_config(
                "save.filename",
                format!("unknown placeholder {{{name}}}"),
            ));
        }
        rest = &after_open[close + 1..];
    }
    if rest.contains('}') {
        return Err(CoreError::invalid_config(
            "save.filename",
            "contains an unmatched closing brace",
        ));
    }
    Ok(())
}

fn validate_notification_template(
    field: &'static str,
    name: &str,
    value: &str,
    maximum_bytes: usize,
) -> Result<(), CoreError> {
    if value.len() > maximum_bytes {
        return Err(CoreError::invalid_config(
            field,
            format!("{name} must be at most {maximum_bytes} bytes"),
        ));
    }
    if value.contains('\0') {
        return Err(CoreError::invalid_config(
            field,
            format!("{name} must not contain NUL"),
        ));
    }
    let without_placeholders = value.replace("{action}", "").replace("{message}", "");
    if without_placeholders.contains(['{', '}']) {
        return Err(CoreError::invalid_config(
            field,
            format!("{name} supports only {{action}} and {{message}} placeholders"),
        ));
    }
    Ok(())
}

fn validate_file_mode(mode: &str) -> Result<(), CoreError> {
    let digits = mode.as_bytes();
    if digits.len() != 4
        || digits[0] != b'0'
        || !digits[1..].iter().all(|digit| matches!(digit, b'0'..=b'7'))
    {
        return Err(CoreError::invalid_config(
            "save.file_mode",
            "must be a four-digit octal mode such as 0600",
        ));
    }
    let parsed = u16::from_str_radix(&mode[1..], 8)
        .map_err(|error| CoreError::invalid_config("save.file_mode", error.to_string()))?;
    if parsed & 0o111 != 0 {
        return Err(CoreError::invalid_config(
            "save.file_mode",
            "executable bits are not permitted for screenshots",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorCode;

    #[test]
    fn global_capture_is_opt_in_and_independent_from_the_editor() {
        assert!(Config::default().capture_hotkeys().is_empty());
        let text = "[global_shortcuts]\ncapture = ['PrintScreen', 'Ctrl+Shift+P']";
        let cfg = Config::from_toml(text).unwrap();
        assert_eq!(cfg.capture_hotkeys().len(), 2);
        assert_eq!(Config::from_toml(&cfg.to_toml().unwrap()).unwrap(), cfg);
        assert!(
            Config::from_toml("[global_shortcuts]\ncapture = ['Print', 'PrintScreen']").is_err()
        );
        assert!(Config::from_toml("[global_shortcuts]\nunknown = []").is_err());
        assert!(Config::from_toml("[global_shortcuts]\ncapture = ['Ctrl']").is_err());
    }

    #[test]
    fn disabled_pin_does_not_reserve_shortcuts_or_erase_them() {
        let source = "[editor.shortcuts]\npencil = ['Ctrl+P']\npin = ['Ctrl+P']";
        let config = Config::from_toml(source).unwrap();
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
        assert!(Config::from_toml(&format!("{source}\n[rolling_pin]\nenable = true")).is_err());
    }

    #[test]
    fn rolling_pin_defaults_and_overrides_round_trip() {
        let defaults = toml::Value::try_from(Config::default()).unwrap();
        assert_eq!(defaults["rolling_pin"]["enable"].as_bool(), Some(false));
        assert_eq!(
            defaults["rolling_pin"]["command"].as_str(),
            Some("rolling-pin")
        );
        assert_eq!(
            defaults["capture"]["include_rolling_pin"].as_bool(),
            Some(false)
        );
        assert!(!defaults.as_table().unwrap().contains_key("pin"));

        let source = "[rolling_pin]\nenable = true\ncommand = '/opt/my rolling-pin'\n[capture]\ninclude_rolling_pin = true";
        let config = Config::from_toml(source).unwrap();
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
    }

    #[test]
    fn rolling_pin_rejects_invalid_commands_and_unknown_keys() {
        for source in [
            "enable = 'yes'",
            "enabled = true",
            "command = []",
            "command = ''",
            "command = '   '",
            "enable = false\ncommand = ''",
            "command = \"rolling-pin\\u0000\"",
            "maximum_count = 20",
        ] {
            assert!(
                Config::from_toml(&format!("[rolling_pin]\n{source}")).is_err(),
                "{source}"
            );
        }
        // An executable path is a literal string, including spaces and shell punctuation.
        let config =
            Config::from_toml("[rolling_pin]\ncommand = '/opt/rolling pin;$tool'").unwrap();
        let values = toml::Value::try_from(config).unwrap();
        assert_eq!(
            values["rolling_pin"]["command"].as_str(),
            Some("/opt/rolling pin;$tool")
        );
    }

    #[test]
    fn removed_pin_configuration_is_rejected() {
        for source in [
            "[pin]\nmaximum_count = 20",
            "[pin]\ndefault_opacity = 0.5",
            "[capture]\ninclude_own_pins = false",
        ] {
            assert!(Config::from_toml(source).is_err(), "{source}");
        }
    }

    #[test]
    fn pantry_defaults_and_overrides_round_trip() {
        let defaults = Config::from_toml("").unwrap();
        assert!(!defaults.pantry.enable);
        assert_eq!(defaults.pantry.command, "pantry");
        assert_eq!(defaults.pantry.shelf, None);
        let enabled = Config::from_toml("[pantry]\nenable = true").unwrap();
        assert!(enabled.pantry.enable);
        assert_eq!(enabled.pantry.shelf, None);
        assert!(!enabled.to_toml().unwrap().contains("shelf ="));
        for config in [
            enabled,
            Config::from_toml(
                "[pantry]\nenable = true\nshelf = 'Main Shelf'\ncommand = '/opt/my pantry'",
            )
            .unwrap(),
        ] {
            assert_eq!(
                Config::from_toml(&config.to_toml().unwrap()).unwrap(),
                config
            );
        }
    }

    #[test]
    fn pantry_rejects_invalid_commands_shelves_and_keys() {
        for source in [
            "enable = 'yes'",
            "enabled = true",
            "shelf = 4",
            "command = []",
            "command = ''",
            "command = '   '",
            "shelf = ''",
            "shelf = '   '",
            "shelf = 'shelf/work'",
            "shelf = 'shelf\\work'",
            "shelf = ' shelf'",
            "shelf = 'shelf '",
            "shelf = 'shelf  work'",
            "shelf = 'shelf.work'",
            "shelf = 'полка'",
            "command = \"pantry\\u0000\"",
            "shelf = \"main\\u0000\"",
        ] {
            assert!(
                Config::from_toml(&format!("[pantry]\n{source}")).is_err(),
                "{source}"
            );
        }
    }

    #[test]
    fn pantry_shelf_names_allow_single_spaces_and_enforce_length_limit() {
        for name in [
            "shelf work".to_owned(),
            "work-2_notes".into(),
            "x".repeat(48),
        ] {
            let config = Config::from_toml(&format!("[pantry]\nshelf = '{name}'")).unwrap();
            assert_eq!(config.pantry.shelf.as_deref(), Some(name.as_str()));
        }
        assert!(Config::from_toml(&format!("[pantry]\nshelf = '{}'", "x".repeat(49))).is_err());
    }

    #[test]
    fn editor_shortcut_overrides_round_trip_without_expanding_defaults() {
        let parsed =
            Config::from_toml("[editor.shortcuts]\nsave = ['Control+F12']\npencil = []\n").unwrap();
        let values = serde_json::to_value(&parsed).unwrap();
        assert_eq!(values["editor"]["shortcuts"]["save"][0], "Ctrl+F12");
        assert_eq!(
            values["editor"]["shortcuts"]["pencil"],
            serde_json::json!([])
        );
        assert_eq!(values["editor"]["shortcuts"].as_object().unwrap().len(), 2);
        assert_eq!(
            Config::from_toml(&parsed.to_toml().unwrap()).unwrap(),
            parsed
        );
        assert_eq!(
            serde_json::to_value(Config::default()).unwrap()["editor"]["shortcuts"],
            serde_json::json!({})
        );
    }

    #[test]
    fn easy_section_selection_limits_reject_zero_and_default_when_omitted() {
        for key in [
            "easy_section_selection_timeout_ms",
            "maximum_easy_section_selection_windows",
            "maximum_easy_section_selection_sections",
        ] {
            assert!(Config::from_toml(&format!("[limits]\n{key}=0")).is_err());
        }
        let config = Config::from_toml("[limits]\nmaximum_text_bytes=4096").unwrap();
        assert_eq!(config.limits.easy_section_selection_timeout_ms, 1000);
        assert_eq!(config.limits.maximum_easy_section_selection_windows, 64);
        assert_eq!(config.limits.maximum_easy_section_selection_sections, 1024);
    }
    #[test]
    fn easy_section_selection_limits_are_configurable() {
        let config = Config::from_toml("[limits]\neasy_section_selection_timeout_ms=250\nmaximum_easy_section_selection_windows=3\nmaximum_easy_section_selection_sections=10").unwrap();
        let values = toml::Value::try_from(config).unwrap();
        assert_eq!(
            values["limits"]["easy_section_selection_timeout_ms"].as_integer(),
            Some(250)
        );
        assert_eq!(
            values["limits"]["maximum_easy_section_selection_windows"].as_integer(),
            Some(3)
        );
        assert_eq!(
            values["limits"]["maximum_easy_section_selection_sections"].as_integer(),
            Some(10)
        );
    }

    #[test]
    fn qr_scanner_defaults_and_sparse_profiles_round_trip() {
        let configured = Config::from_toml(
            "[editor]\ndefault_tool = 'qr'\n[tools.qr]\ncolor = '#12ab3480'\n[profiles.2.qr]\ncolor = '#987654'",
        )
        .unwrap();
        let values = serde_json::to_value(&configured).unwrap();
        assert_eq!(values["tools"]["qr"]["color"], "#12ab3480");
        assert_eq!(values["profiles"]["2"]["qr"]["color"], "#987654");
        assert_eq!(
            Config::from_toml(&configured.to_toml().unwrap()).unwrap(),
            configured
        );
        assert!(Config::from_toml("[tools.qr]\ncolor = 'red'").is_err());
        assert!(Config::from_toml("[tools.qr]\nwidth = 3").is_err());
    }

    #[test]
    fn highlight_tool_defaults_and_sparse_profiles_round_trip() {
        let defaults = serde_json::to_value(Config::from_toml("").unwrap()).unwrap();
        assert_eq!(
            defaults["tools"]["highlight"],
            serde_json::json!({"opacity": 0.6, "corner_radius": 16.0})
        );
        assert_eq!(
            defaults["tools"]["blur_highlight"],
            serde_json::json!({"radius": 12.0, "corner_radius": 16.0})
        );
        let configured = Config::from_toml(
            r"
            [tools.highlight]
            opacity = 0.7
            [tools.blur_highlight]
            radius = 24
            [profiles.1.highlight]
            corner_radius = 8
            [profiles.1.blur_highlight]
            corner_radius = 0
        ",
        )
        .unwrap();
        let value = serde_json::to_value(&configured).unwrap();
        assert_eq!(
            value["profiles"]["1"]["highlight"],
            serde_json::json!({"opacity": 0.6, "corner_radius": 8.0})
        );
        assert_eq!(
            value["profiles"]["1"]["blur_highlight"],
            serde_json::json!({"radius": 12.0, "corner_radius": 0.0})
        );
        assert_eq!(
            Config::from_toml(&configured.to_toml().unwrap()).unwrap(),
            configured
        );
    }

    #[test]
    fn highlight_tool_names_round_trip_and_can_be_disabled() {
        for name in ["highlight", "blur-highlight"] {
            let configured = Config::from_toml(&format!(
                "[editor]\ndefault_tool = '{name}'\ndisabled_tools = ['{name}']"
            ))
            .unwrap();
            assert_eq!(
                Config::from_toml(&configured.to_toml().unwrap()).unwrap(),
                configured
            );
        }
    }

    #[test]
    fn disabled_highlight_tools_are_unavailable_without_hiding_other_tools() {
        let configured =
            Config::from_toml("[editor]\ndisabled_tools = ['highlight', 'blur-highlight']")
                .unwrap();
        for tool in [crate::ToolKind::Highlight, crate::ToolKind::BlurHighlight] {
            assert!(!configured.editor.tool_enabled(tool, ShapeKind::Rectangle));
            assert!(
                Config::default()
                    .editor
                    .tool_enabled(tool, ShapeKind::Rectangle)
            );
        }
        assert!(
            configured
                .editor
                .tool_enabled(crate::ToolKind::Text, ShapeKind::Rectangle)
        );
        assert!(
            configured
                .editor
                .tool_enabled(crate::ToolKind::Region, ShapeKind::Rectangle)
        );
    }

    #[test]
    fn highlight_tool_ranges_apply_to_defaults_and_profiles() {
        for prefix in ["tools", "profiles.1"] {
            for (tool, valid, invalid) in [
                (
                    "highlight",
                    "opacity = 1\ncorner_radius = 4096",
                    vec![
                        "opacity = -0.1",
                        "opacity = 1.1",
                        "corner_radius = -1",
                        "corner_radius = 4097",
                        "corner_radius = nan",
                    ],
                ),
                (
                    "blur_highlight",
                    "radius = 0.5\ncorner_radius = 0",
                    vec![
                        "radius = 0.49",
                        "radius = 1025",
                        "radius = nan",
                        "corner_radius = -1",
                        "corner_radius = 4097",
                    ],
                ),
            ] {
                Config::from_toml(&format!("[{prefix}.{tool}]\n{valid}")).unwrap();
                for bad in invalid {
                    assert!(
                        Config::from_toml(&format!("[{prefix}.{tool}]\n{bad}")).is_err(),
                        "{prefix}.{tool}: {bad}"
                    );
                }
            }
        }
    }

    #[test]
    fn individual_optional_tools_can_be_disabled_but_region_and_select_cannot() {
        let config = Config::from_toml(
            "[editor]\ndisabled_tools = ['qr', 'brush', 'star', 'smart-censor']\n",
        )
        .unwrap();
        let output = config.to_toml().unwrap();
        assert!(output.contains("disabled_tools"));
        assert_eq!(Config::from_toml(&output).unwrap(), config);
        for protected in ["region", "pointer", "select"] {
            assert!(
                Config::from_toml(&format!("[editor]\ndisabled_tools = ['{protected}']\n"))
                    .is_err()
            );
        }
    }

    #[test]
    fn target_transition_easing_round_trips_and_rejects_unknown_curves() {
        assert_eq!(
            Config::from_toml("")
                .unwrap()
                .editor
                .target_transition_easing,
            TargetTransitionEasing::EaseOut
        );
        for name in ["smoothstep", "linear", "ease-in", "ease-out", "ease-in-out"] {
            let config =
                Config::from_toml(&format!("[editor]\ntarget_transition_easing = '{name}'"))
                    .unwrap();
            assert_eq!(
                Config::from_toml(&config.to_toml().unwrap()).unwrap(),
                config
            );
        }
        assert!(Config::from_toml("[editor]\ntarget_transition_easing = 'bounce'").is_err());
    }

    #[test]
    fn appearance_and_selection_options_round_trip_and_validate() {
        let mut config = Config::default();
        config.capture.select_all_screens_by_default = false;
        config.capture.easy_window_selection = false;
        config.capture.easy_window_section_selection = false;
        config.editor.region_colors = vec![];
        config.editor.selection_colors = vec![
            HexColor("#112233".into()),
            HexColor("#abcdef80".into()),
            white(),
        ];
        config.editor.selection_animation_speed = 0.;
        config.editor.target_transition_ms = 0;
        config.editor.target_highlight_color = HexColor("#0099ff".into());
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
        for bad in [
            "[editor]\nregion_colors = ['red']",
            "[editor]\nselection_colors = ['#12345g']",
            "[editor]\ntarget_highlight_color = '#123'",
            "[editor]\nselection_animation_speed = -1",
            "[editor]\nselection_animation_speed = nan",
            "[editor]\ntarget_transition_ms = 60001",
        ] {
            assert!(Config::from_toml(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn separate_region_actions_require_enabled_independent_explicit_regions() {
        let mut config = Config::default();
        let region = |x| {
            crate::CaptureRegion::new(crate::Rect::from_xywh(x, 0., 10., 10.).unwrap()).unwrap()
        };
        let left = region(0.);
        let right = region(30.);
        assert!(!config.editor.separate_region_actions_available(&[]));
        assert!(
            !config
                .editor
                .separate_region_actions_available(std::slice::from_ref(&left))
        );
        assert!(
            !config
                .editor
                .separate_region_actions_available(&[left.clone(), region(5.)])
        );
        assert!(
            config
                .editor
                .separate_region_actions_available(&[left.clone(), right.clone()])
        );
        config.editor.separate_region_actions = false;
        assert!(
            !config
                .editor
                .separate_region_actions_available(&[left, right])
        );
    }

    #[test]
    fn separate_region_actions_can_be_disabled_in_toml() {
        let config = Config::from_toml("[editor]\nseparate_region_actions = false").unwrap();
        let values = toml::Value::try_from(&config).unwrap();
        assert_eq!(
            values["editor"]["separate_region_actions"].as_bool(),
            Some(false)
        );
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
        assert!(Config::from_toml("[editor]\nseparate_region_actions = 'false'").is_err());
    }

    #[test]
    fn editor_action_visibility_and_padding_colors_round_trip() {
        let text = "[editor]\nshow_copy = false\nshow_save = false\nshow_save_as = false\nshow_pin = false\npadding_outline_color = '#12345680'\npadding_background_color = '#abcdef30'";
        let config = Config::from_toml(text).unwrap();
        let values = toml::Value::try_from(&config).unwrap();
        for key in ["show_copy", "show_save", "show_save_as", "show_pin"] {
            assert_eq!(values["editor"][key].as_bool(), Some(false));
            let defaults = toml::Value::try_from(Config::default()).unwrap();
            assert_eq!(defaults["editor"][key].as_bool(), Some(true));
        }
        assert_eq!(
            Config::from_toml(&config.to_toml().unwrap()).unwrap(),
            config
        );
        for key in ["padding_outline_color", "padding_background_color"] {
            assert!(Config::from_toml(&format!("[editor]\n{key} = '#xyz'")).is_err());
        }
    }

    #[test]
    fn empty_document_uses_canonical_defaults() {
        let parsed = Config::from_toml("").unwrap();
        assert_eq!(parsed, Config::default());
        assert_eq!(parsed.capture.capture_timeout_ms, 1_500);
        assert_eq!(parsed.limits.maximum_image_dimension, 65_535);
        assert_eq!(
            parsed.limits.maximum_retained_scene_memory_bytes(),
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES
        );
    }

    #[test]
    fn retained_scene_memory_is_a_bounded_fraction_of_existing_image_memory() {
        let mut limits = LimitsConfig {
            maximum_image_memory_mib: 64,
            ..LimitsConfig::default()
        };
        assert_eq!(
            limits.maximum_retained_scene_memory_bytes(),
            16 * 1_024 * 1_024
        );

        limits.maximum_image_memory_mib = 1_048_576;
        assert_eq!(
            limits.maximum_retained_scene_memory_bytes(),
            MAXIMUM_RETAINED_SCENE_MEMORY_BYTES
        );
    }

    #[test]
    fn representative_document_round_trips() {
        let source = r##"
            schema_version = 1

            [capture]
            dim_amount = 0.5
            preferred_backend = "ext-image-copy"

            [editor]
            default_tool = "strong-pixelate"
            undo_limit = 750

            [save]
            directory = "xdg-pictures:Screenshots/Work"
            filename = "Screenshot_{date}_{time}.png"
            file_mode = "0644"

            [tools.pencil]
            color = "#12abcdef"
        "##;
        let parsed = Config::from_toml(source).unwrap();
        assert_eq!(
            parsed.capture.preferred_backend,
            CaptureBackendPreference::ExtImageCopy
        );
        assert_eq!(parsed.editor.default_tool, DefaultTool::StrongPixelate);
        assert_eq!(
            Config::from_toml(&parsed.to_toml().unwrap()).unwrap(),
            parsed
        );
    }

    #[test]
    fn unknown_keys_are_rejected_at_every_level() {
        let top = Config::from_toml("mystery = true").unwrap_err();
        let nested = Config::from_toml("[capture]\ndim_amunt = 0.2").unwrap_err();
        assert_eq!(top.code(), ErrorCode::InvalidConfig);
        assert_eq!(nested.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn schema_and_cross_field_ranges_are_validated() {
        assert_eq!(
            Config::from_toml("schema_version = 99").unwrap_err().code(),
            ErrorCode::UnsupportedSchema
        );
        assert!(Config::from_toml("[capture]\ndim_amount = nan").is_err());
        assert!(Config::from_toml("[editor]\nundo_limit = 0").is_err());
    }

    #[test]
    fn global_notifications_are_off_with_actions_inheriting_enabled() {
        let defaults = Config::default();
        assert!(!defaults.notifications.enabled);
        assert_eq!(defaults.notifications.copy.enabled, None);
        assert_eq!(defaults.notifications.save.enabled, None);

        let parsed = Config::from_toml("[notifications]\nenabled = true\n").unwrap();
        assert!(parsed.notifications.enabled);
        assert_eq!(parsed.notifications.copy.enabled, None);
        assert_eq!(parsed.notifications.save.enabled, None);
    }

    #[test]
    fn notification_templates_and_timeout_are_validated() {
        let parsed = Config::from_toml(
            "[notifications]\nenabled = false\ntimeout_ms = 5000\n[notifications.copy]\nenabled = true\ntitle = ''\nbody = ''\ntimeout_ms = 0\n[notifications.save]\ntitle = 'Cookie Cutter: {action}'\nbody = '{message}'\n",
        )
        .unwrap();
        assert!(!parsed.notifications.enabled);
        assert_eq!(parsed.notifications.timeout_ms, 5_000);
        assert_eq!(parsed.notifications.copy.enabled, Some(true));
        assert_eq!(parsed.notifications.copy.title.as_deref(), Some(""));
        assert_eq!(parsed.notifications.copy.body.as_deref(), Some(""));
        assert_eq!(parsed.notifications.copy.timeout_ms, Some(0));
        assert_eq!(
            parsed.notifications.save.title.as_deref(),
            Some("Cookie Cutter: {action}")
        );

        assert!(Config::from_toml("[notifications.copy]\nbody = '{path}'").is_err());
        assert!(Config::from_toml("[notifications]\ntimeout_ms = 60001").is_err());
        assert!(Config::from_toml("[notifications.save]\ntimeout_ms = 60001").is_err());
    }

    #[test]
    fn screenshot_sync_is_not_a_configuration_option() {
        for value in ["true", "false"] {
            let source = format!("[save]\ndurable_writes = {value}\n");
            assert!(Config::from_toml(&source).is_err());
        }
        let serialized = Config::default().to_toml().unwrap();
        assert!(!serialized.contains("durable_writes"));
    }

    #[test]
    fn path_template_mode_and_color_are_strict() {
        assert!(Config::from_toml("[save]\ndirectory = '/tmp'").is_err());
        assert!(Config::from_toml("[save]\ndirectory = 'xdg-pictures:../secret'").is_err());
        assert!(Config::from_toml("[save]\nfilename = 'shot_{command}.png'").is_err());
        assert!(Config::from_toml("[save]\nfile_mode = '0755'").is_err());
        assert!(Config::from_toml("[tools.pencil]\ncolor = 'red'").is_err());
    }
}
