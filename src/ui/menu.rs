//! Pure-logic settings menu: row model, pixel-space layout, hit-testing,
//! clamped adjustment helpers, and the rebind-capture decision function.
//!
//! No GPU, no event loop, no clock, no filesystem — every input is an
//! argument and every output is derived state, so the whole state machine
//! is unit-testable on CPU alone (the same de-risking approach S03 used
//! with `src/ui/quad.rs`). `main.rs` (S04-T02/T03) owns the frame loop and
//! calls these functions with `ctx.config.width/height` and `cursor_pos`
//! each frame (immediate mode), so a fullscreen `Resized` reflows the menu
//! automatically. All coordinates are physical pixels, top-left origin,
//! y down — the same space as `Quad`, `ctx.config`, glyphon `TextArea`,
//! and `GameApp.cursor_pos` (P003/MEM012).

use winit::keyboard::KeyCode;

use super::LINE_HEIGHT;
use crate::settings::keybind::key_to_string;
use crate::settings::{
    AntiAliasing, BloomQuality, GraphicsPreset, Keybinds, Resolution, Settings, SettingsWarning,
    ShadowQuality, TextureFiltering, TonemapMode, UpscalingMode, VignetteQuality,
    VolumetricQuality, WaterReflections, WeatherDetail, WindowMode, DEFAULT_GAMMA,
    DEFAULT_SHADOW_DISTANCE, FOV_MAX, FOV_MIN, FRAME_LIMIT_PRESETS, GAMMA_MAX, GAMMA_MIN,
    GAMMA_STEP, RENDER_DISTANCE_MAX, RENDER_DISTANCE_MIN, RENDER_SCALE_MAX, RENDER_SCALE_MIN,
    RENDER_SCALE_STEP, SENSITIVITY_MAX, SENSITIVITY_MIN, SHADOW_DISTANCE_MAX, SHADOW_DISTANCE_MIN,
    SHADOW_DISTANCE_STEP, SHARPNESS_MAX, SHARPNESS_MIN, SHARPNESS_STEP, VOLUME_MAX, VOLUME_MIN,
    VOLUME_STEP,
};

/// Panel width in px for the categorized settings menu.
pub const MENU_WIDTH: f32 = 540.0;
/// Panel top edge in px. Lowered so 3-tier Graphics sub-tab panels fit 720p.
pub const MENU_TOP: f32 = 56.0;
/// Inner padding between the panel edge and content, in px.
pub const MENU_PAD: f32 = 18.0;
/// Header bar height on modal panels in px.
pub const SETTINGS_HEADER_HEIGHT: f32 = 40.0;
/// Category tab bar height in px.
pub const TAB_BAR_HEIGHT: f32 = 32.0;
/// Graphics sub-tab bar height in px.
pub const SUB_TAB_BAR_HEIGHT: f32 = 28.0;
/// Horizontal gap between category tabs in px.
pub const TAB_GAP: f32 = 6.0;
/// Height of one settings row card in px.
pub const SETTINGS_ROW_HEIGHT: f32 = 34.0;
/// Vertical gap between settings row cards in px.
pub const SETTINGS_ROW_GAP: f32 = 6.0;
/// Height of the transient hint/warning callout strip in px.
pub const SETTINGS_NOTICE_HEIGHT: f32 = 26.0;
/// Height of the Close footer button in px.
pub const SETTINGS_CLOSE_HEIGHT: f32 = 36.0;
/// Width of the `[-]` and `[+]` stepper buttons on stepped rows.
pub const STEP_BTN_WIDTH: f32 = 28.0;
/// Minimum body height (in rows) so sparse tabs stay visually balanced.
const SETTINGS_MIN_BODY_ROWS: usize = 4;
/// One step of the sensitivity adjustment, within
/// [`SENSITIVITY_MIN`, `SENSITIVITY_MAX`].
pub const SENSITIVITY_STEP: f32 = 0.0005;
/// One step of the FOV adjustment in degrees, within
/// [`FOV_MIN`, `FOV_MAX`].
pub const FOV_STEP: f32 = 5.0;
/// One step of the render-distance adjustment in chunks, within
/// [`RENDER_DISTANCE_MIN`, `RENDER_DISTANCE_MAX`]. Matches the old
/// bracket-key step so the setting preserves the previous feel.
pub const RENDER_DISTANCE_STEP: i32 = 2;
/// Default warning-message lifetime: the caller decrements once per frame,
/// so at 60 fps this is ~10 seconds. The module never owns a clock.
pub const MESSAGE_TICKS: u32 = 600;

/// Rect in physical px: `(x, y, w, h)`, top-left origin, y down.
pub type Rect = (f32, f32, f32, f32);

/// One rebindable gameplay action. `name()` returns the exact action
/// strings used by `Settings::validate_keybinds` and the `[keybinds]` TOML
/// table, keeping the menu's messages aligned with load-time conflict data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindAction {
    Forward,
    Backward,
    Left,
    Right,
    JumpOrUp,
    CrouchOrDown,
    Sprint,
}

impl BindAction {
    /// All 7 actions in `Keybinds` declaration order.
    pub const ALL: [BindAction; 7] = [
        BindAction::Forward,
        BindAction::Backward,
        BindAction::Left,
        BindAction::Right,
        BindAction::JumpOrUp,
        BindAction::CrouchOrDown,
        BindAction::Sprint,
    ];

    /// Stable action name, identical to the strings used by
    /// `Settings::validate_keybinds` and the settings file format.
    pub const fn name(self) -> &'static str {
        match self {
            BindAction::Forward => "forward",
            BindAction::Backward => "backward",
            BindAction::Left => "left",
            BindAction::Right => "right",
            BindAction::JumpOrUp => "jump_or_up",
            BindAction::CrouchOrDown => "crouch_or_down",
            BindAction::Sprint => "sprint",
        }
    }

    /// The key currently bound to this action.
    pub fn key_of(self, binds: &Keybinds) -> KeyCode {
        match self {
            BindAction::Forward => binds.forward,
            BindAction::Backward => binds.backward,
            BindAction::Left => binds.left,
            BindAction::Right => binds.right,
            BindAction::JumpOrUp => binds.jump_or_up,
            BindAction::CrouchOrDown => binds.crouch_or_down,
            BindAction::Sprint => binds.sprint,
        }
    }

    /// Rebind this action to `code`. Pure setter on the passed-in
    /// `Keybinds`; persistence is the caller's job.
    pub fn set_key(self, binds: &mut Keybinds, code: KeyCode) {
        match self {
            BindAction::Forward => binds.forward = code,
            BindAction::Backward => binds.backward = code,
            BindAction::Left => binds.left = code,
            BindAction::Right => binds.right = code,
            BindAction::JumpOrUp => binds.jump_or_up = code,
            BindAction::CrouchOrDown => binds.crouch_or_down = code,
            BindAction::Sprint => binds.sprint = code,
        }
    }
}

/// One selectable menu line. The legacy flat [`ROWS`] list covers the 15 core
/// rows, while additional variants populate the categorized Graphics sub-tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Bind(BindAction),
    MouseSensitivity,
    Fov,
    RenderDistance,
    Fullscreen,
    Vsync,
    Volume,
    Packs,
    Close,
    WindowMode,
    Resolution,
    FrameLimit,
    RenderScale,
    Upscaling,
    GraphicsPreset,
    AntiAliasing,
    TextureFiltering,
    SmoothLighting,
    Fog,
    WeatherDetail,
    Hdr,
    Tonemap,
    Bloom,
    Sharpness,
    Gamma,
    Vignette,
    DynamicSunlight,
    Shadows,
    ShadowDistance,
    SoftShadows,
    ContactShadows,
    VolumetricSunlight,
    WaterReflections,
}

/// All legacy flat-menu rows top-to-bottom, in menu order.
pub const ROWS: [MenuRow; 15] = [
    MenuRow::Bind(BindAction::Forward),
    MenuRow::Bind(BindAction::Backward),
    MenuRow::Bind(BindAction::Left),
    MenuRow::Bind(BindAction::Right),
    MenuRow::Bind(BindAction::JumpOrUp),
    MenuRow::Bind(BindAction::CrouchOrDown),
    MenuRow::Bind(BindAction::Sprint),
    MenuRow::MouseSensitivity,
    MenuRow::Fov,
    MenuRow::RenderDistance,
    MenuRow::Fullscreen,
    MenuRow::Vsync,
    MenuRow::Volume,
    MenuRow::Packs,
    MenuRow::Close,
];

/// Total number of legacy flat-menu rows.
pub const ROW_COUNT: usize = ROWS.len();

impl MenuRow {
    /// Human-facing row label (without the current value; the caller
    /// appends the value when composing the display line).
    pub const fn label(self) -> &'static str {
        match self {
            MenuRow::Bind(BindAction::Forward) => "Move Forward",
            MenuRow::Bind(BindAction::Backward) => "Move Backward",
            MenuRow::Bind(BindAction::Left) => "Move Left",
            MenuRow::Bind(BindAction::Right) => "Move Right",
            MenuRow::Bind(BindAction::JumpOrUp) => "Jump / Up",
            MenuRow::Bind(BindAction::CrouchOrDown) => "Crouch / Down",
            MenuRow::Bind(BindAction::Sprint) => "Sprint",
            MenuRow::MouseSensitivity => "Mouse Sensitivity",
            MenuRow::Fov => "Field of View",
            MenuRow::RenderDistance => "Render Distance",
            MenuRow::Fullscreen => "Fullscreen",
            MenuRow::Vsync => "VSync",
            MenuRow::Volume => "Volume",
            MenuRow::Packs => "Packs",
            MenuRow::Close => "Close Menu",
            MenuRow::WindowMode => "Window Mode",
            MenuRow::Resolution => "Resolution",
            MenuRow::FrameLimit => "Frame Limit",
            MenuRow::RenderScale => "Render Scale",
            MenuRow::Upscaling => "Upscaling",
            MenuRow::GraphicsPreset => "Graphics Preset",
            MenuRow::AntiAliasing => "Anti-Aliasing",
            MenuRow::TextureFiltering => "Texture Filtering",
            MenuRow::SmoothLighting => "Smooth Lighting",
            MenuRow::Fog => "Fog",
            MenuRow::WeatherDetail => "Weather Detail",
            MenuRow::Hdr => "HDR Pipeline",
            MenuRow::Tonemap => "Tonemapping",
            MenuRow::Bloom => "Bloom",
            MenuRow::Sharpness => "Sharpening (RCAS)",
            MenuRow::Gamma => "Brightness / Gamma",
            MenuRow::Vignette => "Vignette",
            MenuRow::DynamicSunlight => "Dynamic Sunlight",
            MenuRow::Shadows => "Shadows",
            MenuRow::ShadowDistance => "Shadow Distance",
            MenuRow::SoftShadows => "Soft Shadows",
            MenuRow::ContactShadows => "Contact Shadows",
            MenuRow::VolumetricSunlight => "Godrays",
            MenuRow::WaterReflections => "Water Reflections",
        }
    }
}

/// The row at `index` (0-based, top-to-bottom), or `None` past the end.
pub fn row(index: usize) -> Option<MenuRow> {
    ROWS.get(index).copied()
}

/// Sub-tabs inside [`SettingsCategory::Graphics`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsSubTab {
    Display,
    Quality,
    Shaders,
    PostFx,
}

const DISPLAY_ROWS: [MenuRow; 7] = [
    MenuRow::WindowMode,
    MenuRow::Resolution,
    MenuRow::Vsync,
    MenuRow::FrameLimit,
    MenuRow::RenderScale,
    MenuRow::Upscaling,
    MenuRow::Fov,
];

const QUALITY_ROWS: [MenuRow; 7] = [
    MenuRow::GraphicsPreset,
    MenuRow::RenderDistance,
    MenuRow::AntiAliasing,
    MenuRow::TextureFiltering,
    MenuRow::SmoothLighting,
    MenuRow::Fog,
    MenuRow::WeatherDetail,
];

const SHADERS_ROWS: [MenuRow; 7] = [
    MenuRow::DynamicSunlight,
    MenuRow::Shadows,
    MenuRow::ShadowDistance,
    MenuRow::SoftShadows,
    MenuRow::ContactShadows,
    MenuRow::VolumetricSunlight,
    MenuRow::WaterReflections,
];

const POST_FX_ROWS: [MenuRow; 6] = [
    MenuRow::Hdr,
    MenuRow::Tonemap,
    MenuRow::Bloom,
    MenuRow::Sharpness,
    MenuRow::Gamma,
    MenuRow::Vignette,
];

impl GraphicsSubTab {
    /// All Graphics sub-tabs in strip order (left-to-right).
    pub const ALL: [GraphicsSubTab; 4] = [
        GraphicsSubTab::Display,
        GraphicsSubTab::Quality,
        GraphicsSubTab::Shaders,
        GraphicsSubTab::PostFx,
    ];

    /// Short display title for the sub-tab.
    pub const fn label(self) -> &'static str {
        match self {
            GraphicsSubTab::Display => "Display",
            GraphicsSubTab::Quality => "Quality",
            GraphicsSubTab::Shaders => "Shaders",
            GraphicsSubTab::PostFx => "Post-FX",
        }
    }

    /// The settings rows belonging to this Graphics sub-tab.
    pub const fn rows(self) -> &'static [MenuRow] {
        match self {
            GraphicsSubTab::Display => &DISPLAY_ROWS,
            GraphicsSubTab::Quality => &QUALITY_ROWS,
            GraphicsSubTab::Shaders => &SHADERS_ROWS,
            GraphicsSubTab::PostFx => &POST_FX_ROWS,
        }
    }

    /// Advance to the next Graphics sub-tab (wrapping around).
    pub const fn next(self) -> Self {
        match self {
            GraphicsSubTab::Display => GraphicsSubTab::Quality,
            GraphicsSubTab::Quality => GraphicsSubTab::Shaders,
            GraphicsSubTab::Shaders => GraphicsSubTab::PostFx,
            GraphicsSubTab::PostFx => GraphicsSubTab::Display,
        }
    }

    /// Move to the previous Graphics sub-tab (wrapping around).
    pub const fn prev(self) -> Self {
        match self {
            GraphicsSubTab::Display => GraphicsSubTab::PostFx,
            GraphicsSubTab::Quality => GraphicsSubTab::Display,
            GraphicsSubTab::Shaders => GraphicsSubTab::Quality,
            GraphicsSubTab::PostFx => GraphicsSubTab::Shaders,
        }
    }
}

/// Top-level categories in the reworked Settings menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsCategory {
    Graphics,
    Controls,
    Audio,
    Packs,
}

const GRAPHICS_ROWS: [MenuRow; 4] = [
    MenuRow::Fov,
    MenuRow::RenderDistance,
    MenuRow::Fullscreen,
    MenuRow::Vsync,
];

const CONTROLS_ROWS: [MenuRow; 8] = [
    MenuRow::MouseSensitivity,
    MenuRow::Bind(BindAction::Forward),
    MenuRow::Bind(BindAction::Backward),
    MenuRow::Bind(BindAction::Left),
    MenuRow::Bind(BindAction::Right),
    MenuRow::Bind(BindAction::JumpOrUp),
    MenuRow::Bind(BindAction::CrouchOrDown),
    MenuRow::Bind(BindAction::Sprint),
];

const AUDIO_ROWS: [MenuRow; 1] = [MenuRow::Volume];
const PACKS_ROWS: [MenuRow; 1] = [MenuRow::Packs];

/// Rows for `(category, sub_tab)` in the 3-sub-tab Settings layout.
pub const fn category_rows_for(
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
) -> &'static [MenuRow] {
    match category {
        SettingsCategory::Graphics => sub_tab.rows(),
        SettingsCategory::Controls => &CONTROLS_ROWS,
        SettingsCategory::Audio => &AUDIO_ROWS,
        SettingsCategory::Packs => &PACKS_ROWS,
    }
}

impl SettingsCategory {
    /// All categories in tab bar order (left-to-right).
    pub const ALL: [SettingsCategory; 4] = [
        SettingsCategory::Graphics,
        SettingsCategory::Controls,
        SettingsCategory::Audio,
        SettingsCategory::Packs,
    ];

    /// Short display title for the category tab.
    pub const fn label(self) -> &'static str {
        match self {
            SettingsCategory::Graphics => "Graphics",
            SettingsCategory::Controls => "Controls",
            SettingsCategory::Audio => "Audio",
            SettingsCategory::Packs => "Packs",
        }
    }

    /// The settings rows belonging to this category.
    pub const fn rows(self) -> &'static [MenuRow] {
        match self {
            SettingsCategory::Graphics => &GRAPHICS_ROWS,
            SettingsCategory::Controls => &CONTROLS_ROWS,
            SettingsCategory::Audio => &AUDIO_ROWS,
            SettingsCategory::Packs => &PACKS_ROWS,
        }
    }

    /// Advance to the next category tab (wrapping around).
    pub const fn next(self) -> Self {
        match self {
            SettingsCategory::Graphics => SettingsCategory::Controls,
            SettingsCategory::Controls => SettingsCategory::Audio,
            SettingsCategory::Audio => SettingsCategory::Packs,
            SettingsCategory::Packs => SettingsCategory::Graphics,
        }
    }

    /// Move to the previous category tab (wrapping around).
    pub const fn prev(self) -> Self {
        match self {
            SettingsCategory::Graphics => SettingsCategory::Packs,
            SettingsCategory::Controls => SettingsCategory::Graphics,
            SettingsCategory::Audio => SettingsCategory::Controls,
            SettingsCategory::Packs => SettingsCategory::Audio,
        }
    }

    /// Contextual hint shown in the callout banner when no capture or warning
    /// is active.
    pub const fn hint(self) -> &'static str {
        match self {
            SettingsCategory::Graphics => {
                "Click [-]/[+] or Left/Right click sliders; click switches to toggle"
            }
            SettingsCategory::Controls => {
                "Click any keybind to rebind; use [-]/[+] to tune sensitivity"
            }
            SettingsCategory::Audio => "Click [-]/[+] or Left/Right click to adjust master volume",
            SettingsCategory::Packs => "Open Resource Packs manager to toggle or reorder packs",
        }
    }
}

/// Interactive hit-test targets inside the categorized Settings menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTarget {
    /// Switch to a settings category tab.
    Tab(SettingsCategory),
    /// Switch to a Graphics sub-tab.
    SubTab(GraphicsSubTab),
    /// Decrement or cycle backward on a stepped/cycle row (`[-]` / `<`).
    StepDown(MenuRow),
    /// Increment or cycle forward on a stepped/cycle row (`[+]` / `>`).
    StepUp(MenuRow),
    /// Click a row body (or Close button).
    Row(MenuRow),
}

/// Whether `row` is a stepped numeric setting rendered with a slider and
/// `[-]` / `[+]` stepper buttons.
pub const fn is_stepped_row(row: MenuRow) -> bool {
    matches!(
        row,
        MenuRow::MouseSensitivity
            | MenuRow::Fov
            | MenuRow::RenderDistance
            | MenuRow::Volume
            | MenuRow::RenderScale
            | MenuRow::Sharpness
            | MenuRow::Gamma
            | MenuRow::ShadowDistance
    )
}

/// Whether `row` is a discrete multi-option setting rendered as a `< Value >`
/// cycle widget.
pub const fn is_cycle_row(row: MenuRow) -> bool {
    matches!(
        row,
        MenuRow::WindowMode
            | MenuRow::Resolution
            | MenuRow::FrameLimit
            | MenuRow::Upscaling
            | MenuRow::GraphicsPreset
            | MenuRow::AntiAliasing
            | MenuRow::TextureFiltering
            | MenuRow::WeatherDetail
            | MenuRow::Tonemap
            | MenuRow::Bloom
            | MenuRow::Vignette
            | MenuRow::Shadows
            | MenuRow::VolumetricSunlight
            | MenuRow::WaterReflections
    )
}

/// Whether `row` is a boolean setting rendered as an `ON / OFF` toggle pill.
pub const fn is_toggle_row(row: MenuRow) -> bool {
    matches!(
        row,
        MenuRow::Fullscreen
            | MenuRow::Vsync
            | MenuRow::SmoothLighting
            | MenuRow::Fog
            | MenuRow::Hdr
            | MenuRow::DynamicSunlight
            | MenuRow::SoftShadows
            | MenuRow::ContactShadows
    )
}

/// Normalized `0.0..=1.0` fill fraction for a stepped row's slider bar.
pub fn stepped_fraction(row: MenuRow, settings: &Settings) -> f32 {
    let frac = match row {
        MenuRow::Fov => (f64::from(settings.fov_degrees) - FOV_MIN) / (FOV_MAX - FOV_MIN),
        MenuRow::RenderDistance => {
            f64::from(settings.render_distance - RENDER_DISTANCE_MIN)
                / f64::from(RENDER_DISTANCE_MAX - RENDER_DISTANCE_MIN)
        }
        MenuRow::MouseSensitivity => {
            (f64::from(settings.mouse_sensitivity) - SENSITIVITY_MIN)
                / (SENSITIVITY_MAX - SENSITIVITY_MIN)
        }
        MenuRow::Volume => {
            f64::from(i32::from(settings.volume) - VOLUME_MIN) / f64::from(VOLUME_MAX - VOLUME_MIN)
        }
        MenuRow::RenderScale => {
            f64::from(i32::from(settings.render_scale_pct) - RENDER_SCALE_MIN)
                / f64::from(RENDER_SCALE_MAX - RENDER_SCALE_MIN)
        }
        MenuRow::Sharpness => {
            f64::from(i32::from(settings.sharpness_pct) - SHARPNESS_MIN)
                / f64::from(SHARPNESS_MAX - SHARPNESS_MIN)
        }
        MenuRow::Gamma => (f64::from(settings.gamma) - GAMMA_MIN) / (GAMMA_MAX - GAMMA_MIN),
        MenuRow::ShadowDistance => {
            f64::from(i32::from(settings.shadow_distance) - SHADOW_DISTANCE_MIN)
                / f64::from(SHADOW_DISTANCE_MAX - SHADOW_DISTANCE_MIN)
        }
        _ => 0.0,
    };
    if frac.is_finite() {
        (frac as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Which-key-capture state machine. `Closed` draws nothing and takes no
/// input; `Open` shows the rows; `AwaitingKey` is capture mode for one
/// action — the next key press is evaluated as that action's new binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuState {
    Closed,
    Open,
    AwaitingKey { action: BindAction },
}

/// A transient in-menu message (duplicate-key warning, unsupported-key
/// warning, ...). Expiry is a tick counter the caller decrements once per
/// frame via [`SettingsMenu::tick`]; the module owns no clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuMessage {
    pub text: String,
    pub ticks_left: u32,
}

/// The whole menu's mutable state. Pure data plus transition methods —
/// no rendering, no events, no clock. The caller drives it from winit
/// events and reads geometry back per frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsMenu {
    pub state: MenuState,
    pub category: SettingsCategory,
    pub graphics_sub_tab: GraphicsSubTab,
    pub message: Option<MenuMessage>,
}

impl Default for SettingsMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsMenu {
    pub fn new() -> Self {
        Self {
            state: MenuState::Closed,
            category: SettingsCategory::Graphics,
            graphics_sub_tab: GraphicsSubTab::Display,
            message: None,
        }
    }

    /// Switch the active settings category. Cancels any pending keybind capture
    /// when changing categories so capture never leaks across tabs.
    pub fn set_category(&mut self, category: SettingsCategory) {
        if self.category != category {
            self.category = category;
            self.cancel_capture();
        }
    }

    /// Switch the active Graphics sub-tab. Cancels any pending keybind capture
    /// when changing sub-tabs so capture never leaks across tabs.
    pub fn set_graphics_sub_tab(&mut self, tab: GraphicsSubTab) {
        if self.graphics_sub_tab != tab {
            self.graphics_sub_tab = tab;
            self.cancel_capture();
        }
    }

    /// Cycle forward to the next category tab.
    pub fn next_category(&mut self) {
        self.set_category(self.category.next());
    }

    /// Cycle backward to the previous category tab.
    pub fn prev_category(&mut self) {
        self.set_category(self.category.prev());
    }

    /// Whether the menu occupies the screen and consumes input
    /// (both `Open` and `AwaitingKey` are "open" from the player's view).
    pub fn is_open(&self) -> bool {
        !matches!(self.state, MenuState::Closed)
    }

    /// The action currently awaiting a key press, if any.
    pub fn awaiting_action(&self) -> Option<BindAction> {
        match self.state {
            MenuState::AwaitingKey { action } => Some(action),
            _ => None,
        }
    }

    /// Escape while closed is a no-op; otherwise the menu opens. The
    /// caller releases the cursor grab and resets `InputState` when this
    /// returns `true`.
    pub fn open(&mut self) -> bool {
        if self.is_open() {
            false
        } else {
            self.state = MenuState::Open;
            true
        }
    }

    /// Close from any state, discarding any pending capture.
    pub fn close(&mut self) {
        self.state = MenuState::Closed;
    }

    /// Enter capture mode for `action` (only sensible while `Open`;
    /// switching directly between two captures is also allowed).
    pub fn begin_rebind(&mut self, action: BindAction) {
        self.state = MenuState::AwaitingKey { action };
    }

    /// Cancel capture (e.g. Escape while `AwaitingKey`): back to `Open`.
    /// Returns `true` if a capture was actually cancelled.
    pub fn cancel_capture(&mut self) -> bool {
        match self.state {
            MenuState::AwaitingKey { .. } => {
                self.state = MenuState::Open;
                true
            }
            _ => false,
        }
    }

    /// Leave capture mode after an accepted rebind: back to `Open`.
    /// Returns `true` if a capture was active. The caller applies the new
    /// key to `Keybinds` and saves *before* calling this.
    pub fn finish_capture(&mut self) -> bool {
        self.cancel_capture()
    }

    /// Show `text` as a transient message for [`MESSAGE_TICKS`] ticks
    /// (caller decrements once per frame via `tick`). Replaces any
    /// previous message.
    pub fn set_message(&mut self, text: impl Into<String>) {
        self.set_message_for_ticks(text, MESSAGE_TICKS);
    }

    /// Show `text` for an explicit tick count (tests use small counts).
    pub fn set_message_for_ticks(&mut self, text: impl Into<String>, ticks: u32) {
        self.message = Some(MenuMessage {
            text: text.into(),
            ticks_left: ticks,
        });
    }

    /// Clear the message immediately.
    pub fn clear_message(&mut self) {
        self.message = None;
    }

    /// One frame tick: decrements the message's lifetime and drops it at
    /// zero. Returns whether a message is still showing.
    pub fn tick(&mut self) -> bool {
        match &mut self.message {
            None => false,
            Some(msg) => {
                msg.ticks_left = msg.ticks_left.saturating_sub(1);
                if msg.ticks_left == 0 {
                    self.message = None;
                    false
                } else {
                    true
                }
            }
        }
    }
}

/// Geometry of row `index` in physical px (top-left origin, y down),
/// derived from the surface size so a `Resized` reflows automatically.
/// Rows are horizontally centered and `LINE_HEIGHT` (22.0) tall.
/// Returns `None` for out-of-range indices.
pub fn row_rect(surface_w: u32, surface_h: u32, index: usize) -> Option<Rect> {
    if index >= ROW_COUNT {
        return None;
    }
    let _ = surface_h; // height not needed for a top-anchored panel
    let w = surface_w as f32;
    // Clamp x at 0: on a surface narrower than the menu, keep the panel
    // rooted to the left edge instead of drifting offscreen negatively.
    let x = ((w - MENU_WIDTH) / 2.0).max(0.0);
    let y = MENU_TOP + MENU_PAD + (index as f32) * LINE_HEIGHT;
    Some((x, y, MENU_WIDTH, LINE_HEIGHT))
}

/// The dark panel rect behind all rows (rows plus padding on every side).
pub fn panel_rect(surface_w: u32, _surface_h: u32) -> Rect {
    let w = surface_w as f32;
    let x = ((w - MENU_WIDTH) / 2.0).max(0.0) - MENU_PAD;
    let y = MENU_TOP;
    let width = MENU_WIDTH + 2.0 * MENU_PAD;
    let height = 2.0 * MENU_PAD + ROW_COUNT as f32 * LINE_HEIGHT;
    (x, y, width, height)
}

/// Pure point-in-rect test in physical px. Half-open like the pixel grid:
/// the left/top edges are inside, the right/bottom edges are outside.
pub fn hit_test(cursor: (f32, f32), rect: Rect) -> bool {
    let (cx, cy) = cursor;
    let (x, y, w, h) = rect;
    cx >= x && cx < x + w && cy >= y && cy < y + h
}

/// Which row the cursor is over, if any. Scans top to bottom; disjoint
/// rows mean at most one match.
pub fn hovered_row(cursor: (f32, f32), surface_w: u32, surface_h: u32) -> Option<MenuRow> {
    (0..ROW_COUNT)
        .find(|&index| {
            row_rect(surface_w, surface_h, index).is_some_and(|rect| hit_test(cursor, rect))
        })
        .map(|index| ROWS[index])
}

/// Inner content x edge (centered, clamped at 0 on narrow surfaces).
fn settings_content_x(surface_w: u32) -> f32 {
    ((surface_w as f32 - MENU_WIDTH) / 2.0).max(0.0)
}

/// Number of visual row slots reserved for `(category, sub_tab)` (at least
/// [`SETTINGS_MIN_BODY_ROWS`] so sparse tabs stay balanced).
fn category_body_slots_for(category: SettingsCategory, sub_tab: GraphicsSubTab) -> usize {
    category_rows_for(category, sub_tab)
        .len()
        .max(SETTINGS_MIN_BODY_ROWS)
}

/// Vertical height of the row list area for `(category, sub_tab)`.
fn category_body_height_for(category: SettingsCategory, sub_tab: GraphicsSubTab) -> f32 {
    let count = category_body_slots_for(category, sub_tab);
    count as f32 * SETTINGS_ROW_HEIGHT + count.saturating_sub(1) as f32 * SETTINGS_ROW_GAP
}

/// Top edge of the category tab bar.
fn tabs_top() -> f32 {
    MENU_TOP + SETTINGS_HEADER_HEIGHT + 10.0
}

/// Top edge of the Graphics sub-tab bar.
fn sub_tabs_top() -> f32 {
    tabs_top() + TAB_BAR_HEIGHT + 8.0
}

/// Top edge of row 0 inside `(category, sub_tab)`.
fn rows_top_for(category: SettingsCategory) -> f32 {
    if category == SettingsCategory::Graphics {
        sub_tabs_top() + SUB_TAB_BAR_HEIGHT + 10.0
    } else {
        tabs_top() + TAB_BAR_HEIGHT + 12.0
    }
}

fn tab_strip_rect(surface_w: u32, idx: usize, count: usize, top: f32, height: f32) -> Rect {
    let total_gaps = count.saturating_sub(1) as f32 * TAB_GAP;
    let tab_w = (MENU_WIDTH - total_gaps) / count.max(1) as f32;
    let x = settings_content_x(surface_w) + idx as f32 * (tab_w + TAB_GAP);
    (x, top, tab_w, height)
}

/// Outer panel rect for the categorized Settings screen with explicit Graphics sub-tab.
pub fn settings_panel_rect_for(
    surface_w: u32,
    _surface_h: u32,
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
) -> Rect {
    let x = settings_content_x(surface_w) - MENU_PAD;
    let y = MENU_TOP;
    let width = MENU_WIDTH + 2.0 * MENU_PAD;
    let body_h = category_body_height_for(category, sub_tab);
    let notice_top = rows_top_for(category) + body_h + 10.0;
    let close_top = notice_top + SETTINGS_NOTICE_HEIGHT + 10.0;
    let bottom = close_top + SETTINGS_CLOSE_HEIGHT + MENU_PAD;
    (x, y, width, bottom - y)
}

/// Outer panel rect for the categorized Settings screen (defaults Graphics to Display).
pub fn settings_panel_rect(surface_w: u32, surface_h: u32, category: SettingsCategory) -> Rect {
    settings_panel_rect_for(surface_w, surface_h, category, GraphicsSubTab::Display)
}

/// Rect for category tab `category` in the 4-tab bar.
pub fn tab_rect(surface_w: u32, _surface_h: u32, category: SettingsCategory) -> Rect {
    let idx = SettingsCategory::ALL
        .iter()
        .position(|&c| c == category)
        .unwrap_or(0);
    tab_strip_rect(
        surface_w,
        idx,
        SettingsCategory::ALL.len(),
        tabs_top(),
        TAB_BAR_HEIGHT,
    )
}

/// Rect for Graphics sub-tab `sub_tab` in the 3-tab Graphics sub-bar.
pub fn sub_tab_rect(surface_w: u32, _surface_h: u32, sub_tab: GraphicsSubTab) -> Rect {
    let idx = GraphicsSubTab::ALL
        .iter()
        .position(|&s| s == sub_tab)
        .unwrap_or(0);
    tab_strip_rect(
        surface_w,
        idx,
        GraphicsSubTab::ALL.len(),
        sub_tabs_top(),
        SUB_TAB_BAR_HEIGHT,
    )
}

/// Rect for row `index` inside `(category, sub_tab)`, or `None` if out of range.
pub fn category_row_rect_for(
    surface_w: u32,
    _surface_h: u32,
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
    index: usize,
) -> Option<Rect> {
    if index >= category_rows_for(category, sub_tab).len() {
        return None;
    }
    let x = settings_content_x(surface_w);
    let y = rows_top_for(category) + index as f32 * (SETTINGS_ROW_HEIGHT + SETTINGS_ROW_GAP);
    Some((x, y, MENU_WIDTH, SETTINGS_ROW_HEIGHT))
}

/// Rect for row `index` inside `category` (defaults Graphics to Display).
pub fn category_row_rect(
    surface_w: u32,
    surface_h: u32,
    category: SettingsCategory,
    index: usize,
) -> Option<Rect> {
    category_row_rect_for(
        surface_w,
        surface_h,
        category,
        GraphicsSubTab::Display,
        index,
    )
}

/// Rect for the `[-]` stepper button inside a stepped setting row.
pub fn step_down_rect(row_rect: Rect) -> Rect {
    let (rx, ry, rw, rh) = row_rect;
    let btn_h = (rh - 8.0).max(16.0);
    let y = ry + (rh - btn_h) * 0.5;
    let x = (rx + rw - 290.0).max(rx + 4.0);
    (x, y, STEP_BTN_WIDTH.min(rw * 0.25), btn_h)
}

/// Rect for the `[+]` stepper button inside a stepped setting row.
pub fn step_up_rect(row_rect: Rect) -> Rect {
    let (rx, ry, rw, rh) = row_rect;
    let btn_h = (rh - 8.0).max(16.0);
    let y = ry + (rh - btn_h) * 0.5;
    let x = (rx + rw - 116.0).max(rx + 4.0);
    (x, y, STEP_BTN_WIDTH.min(rw * 0.25), btn_h)
}

/// Rect for the slider track between `[-]` and `[+]` inside a stepped row.
pub fn slider_track_rect(row_rect: Rect) -> Rect {
    let down = step_down_rect(row_rect);
    let up = step_up_rect(row_rect);
    let left = down.0 + down.2 + 6.0;
    let right = (up.0 - 6.0).max(left);
    let track_h = 12.0_f32.min(row_rect.3 - 8.0).max(4.0);
    let y = row_rect.1 + (row_rect.3 - track_h) * 0.5;
    (left, y, right - left, track_h)
}

/// Rect for the transient hint/warning callout banner below the rows.
pub fn notice_rect_for(
    surface_w: u32,
    _surface_h: u32,
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
) -> Rect {
    let x = settings_content_x(surface_w);
    let y = rows_top_for(category) + category_body_height_for(category, sub_tab) + 10.0;
    (x, y, MENU_WIDTH, SETTINGS_NOTICE_HEIGHT)
}

/// Rect for the transient hint/warning callout banner (defaults Graphics to Display).
pub fn notice_rect(surface_w: u32, surface_h: u32, category: SettingsCategory) -> Rect {
    notice_rect_for(surface_w, surface_h, category, GraphicsSubTab::Display)
}

/// Rect for the pinned Close Menu footer button.
pub fn close_button_rect_for(
    surface_w: u32,
    surface_h: u32,
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
) -> Rect {
    let x = settings_content_x(surface_w);
    let (_, ny, _, nh) = notice_rect_for(surface_w, surface_h, category, sub_tab);
    (x, ny + nh + 10.0, MENU_WIDTH, SETTINGS_CLOSE_HEIGHT)
}

/// Rect for the pinned Close Menu footer button (defaults Graphics to Display).
pub fn close_button_rect(surface_w: u32, surface_h: u32, category: SettingsCategory) -> Rect {
    close_button_rect_for(surface_w, surface_h, category, GraphicsSubTab::Display)
}

/// Hit-test the categorized Settings screen: tabs, Graphics sub-tabs,
/// `[-]` / `[+]` or `<` / `>` steppers, row bodies, and the Close button.
pub fn hovered_settings_target_for(
    cursor: (f32, f32),
    surface_w: u32,
    surface_h: u32,
    category: SettingsCategory,
    sub_tab: GraphicsSubTab,
) -> Option<SettingsTarget> {
    for &tab in &SettingsCategory::ALL {
        if hit_test(cursor, tab_rect(surface_w, surface_h, tab)) {
            return Some(SettingsTarget::Tab(tab));
        }
    }
    if category == SettingsCategory::Graphics {
        for &sub in &GraphicsSubTab::ALL {
            if hit_test(cursor, sub_tab_rect(surface_w, surface_h, sub)) {
                return Some(SettingsTarget::SubTab(sub));
            }
        }
    }
    for (index, &row) in category_rows_for(category, sub_tab).iter().enumerate() {
        let Some(rect) = category_row_rect_for(surface_w, surface_h, category, sub_tab, index)
        else {
            continue;
        };
        if !hit_test(cursor, rect) {
            continue;
        }
        if is_stepped_row(row) || is_cycle_row(row) {
            if hit_test(cursor, step_down_rect(rect)) {
                return Some(SettingsTarget::StepDown(row));
            }
            if hit_test(cursor, step_up_rect(rect)) {
                return Some(SettingsTarget::StepUp(row));
            }
        }
        return Some(SettingsTarget::Row(row));
    }
    if hit_test(
        cursor,
        close_button_rect_for(surface_w, surface_h, category, sub_tab),
    ) {
        return Some(SettingsTarget::Row(MenuRow::Close));
    }
    None
}

/// Hit-test the categorized Settings screen (defaults Graphics to Display).
pub fn hovered_settings_target(
    cursor: (f32, f32),
    surface_w: u32,
    surface_h: u32,
    category: SettingsCategory,
) -> Option<SettingsTarget> {
    hovered_settings_target_for(
        cursor,
        surface_w,
        surface_h,
        category,
        GraphicsSubTab::Display,
    )
}

/// Clamp a sensitivity value to [`SENSITIVITY_MIN`, `SENSITIVITY_MAX`].
/// Clamping happens in f64 (the settings-file precision) and casts to f32,
/// matching the load path's `load_clamped_f32` exactly.
pub fn clamp_sensitivity(value: f32) -> f32 {
    ((value as f64).clamp(SENSITIVITY_MIN, SENSITIVITY_MAX)) as f32
}

/// Clamp a FOV value to [`FOV_MIN`, `FOV_MAX`] (degrees). In-memory
/// `Settings` are unclamped — only load and this helper clamp — so menu
/// adjustments MUST go through here before saving.
pub fn clamp_fov(value: f32) -> f32 {
    ((value as f64).clamp(FOV_MIN, FOV_MAX)) as f32
}

/// Clamp a render distance to [`RENDER_DISTANCE_MIN`,
/// `RENDER_DISTANCE_MAX`] in chunks. Kept in sync with `WorldManager`'s
/// own clamp so the menu can never request an out-of-range world.
pub fn clamp_render_distance(value: i32) -> i32 {
    value.clamp(RENDER_DISTANCE_MIN, RENDER_DISTANCE_MAX)
}

/// Clamp a volume to [`VOLUME_MIN`, `VOLUME_MAX`] in percent.
pub fn clamp_volume(value: i32) -> i32 {
    value.clamp(VOLUME_MIN, VOLUME_MAX)
}

/// Clamp a render scale percentage to [`RENDER_SCALE_MIN`, `RENDER_SCALE_MAX`].
pub fn clamp_render_scale(value: i32) -> u16 {
    value.clamp(RENDER_SCALE_MIN, RENDER_SCALE_MAX) as u16
}

/// Clamp a sharpening percentage to [`SHARPNESS_MIN`, `SHARPNESS_MAX`].
pub fn clamp_sharpness(value: i32) -> u8 {
    value.clamp(SHARPNESS_MIN, SHARPNESS_MAX) as u8
}

/// Clamp a gamma value to [`GAMMA_MIN`, `GAMMA_MAX`], falling back to
/// [`DEFAULT_GAMMA`] for non-finite inputs.
pub fn clamp_gamma(value: f32) -> f32 {
    if value.is_finite() {
        ((f64::from(value)).clamp(GAMMA_MIN, GAMMA_MAX)) as f32
    } else {
        DEFAULT_GAMMA
    }
}

/// Clamp a shadow distance in blocks to [`SHADOW_DISTANCE_MIN`, `SHADOW_DISTANCE_MAX`].
pub fn clamp_shadow_distance(value: i32) -> u16 {
    value.clamp(SHADOW_DISTANCE_MIN, SHADOW_DISTANCE_MAX) as u16
}

/// One-step adjustment direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdjustDirection {
    Up,
    Down,
}

/// Step the sensitivity up or down by [`SENSITIVITY_STEP`], clamped to the
/// valid range. Stepping past either bound pins at the bound.
pub fn adjust_sensitivity(current: f32, direction: AdjustDirection) -> f32 {
    let delta = match direction {
        AdjustDirection::Up => SENSITIVITY_STEP,
        AdjustDirection::Down => -SENSITIVITY_STEP,
    };
    clamp_sensitivity(current + delta)
}

/// Step the FOV up or down by [`FOV_STEP`] degrees, clamped to the valid
/// range. Stepping past either bound pins at the bound.
pub fn adjust_fov(current: f32, direction: AdjustDirection) -> f32 {
    let delta = match direction {
        AdjustDirection::Up => FOV_STEP,
        AdjustDirection::Down => -FOV_STEP,
    };
    clamp_fov(current + delta)
}

/// Step the render distance up or down adaptively: `2` chunks below/at `32`
/// (`Up` when `current < 32`, `Down` when `current <= 32`) and `4` chunks above
/// `32`, clamped to [`RENDER_DISTANCE_MIN`, `RENDER_DISTANCE_MAX`].
pub fn adjust_render_distance(current: i32, direction: AdjustDirection) -> i32 {
    let delta = match direction {
        AdjustDirection::Up => {
            if current < 32 {
                RENDER_DISTANCE_STEP
            } else {
                4
            }
        }
        AdjustDirection::Down => {
            if current <= 32 {
                -RENDER_DISTANCE_STEP
            } else {
                -4
            }
        }
    };
    clamp_render_distance(current + delta)
}

/// Step the volume up or down by [`VOLUME_STEP`] percent, clamped to the
/// valid range. Stepping past either bound pins at the bound.
pub fn adjust_volume(current: i32, direction: AdjustDirection) -> i32 {
    let delta = match direction {
        AdjustDirection::Up => VOLUME_STEP,
        AdjustDirection::Down => -VOLUME_STEP,
    };
    clamp_volume(current + delta)
}

/// Step the render scale percentage by [`RENDER_SCALE_STEP`], clamped to
/// [`RENDER_SCALE_MIN`, `RENDER_SCALE_MAX`].
pub fn adjust_render_scale(current: u16, direction: AdjustDirection) -> u16 {
    let delta = match direction {
        AdjustDirection::Up => RENDER_SCALE_STEP,
        AdjustDirection::Down => -RENDER_SCALE_STEP,
    };
    clamp_render_scale(i32::from(current) + delta)
}

/// Step the sharpening percentage by [`SHARPNESS_STEP`], clamped to
/// [`SHARPNESS_MIN`, `SHARPNESS_MAX`].
pub fn adjust_sharpness(current: u8, direction: AdjustDirection) -> u8 {
    let delta = match direction {
        AdjustDirection::Up => SHARPNESS_STEP,
        AdjustDirection::Down => -SHARPNESS_STEP,
    };
    clamp_sharpness(i32::from(current) + delta)
}

/// Step the display gamma by [`GAMMA_STEP`], clamped to [`GAMMA_MIN`, `GAMMA_MAX`].
/// Rounds intermediate `f64` values to 3 decimal places to eliminate `f32` drift.
pub fn adjust_gamma(current: f32, direction: AdjustDirection) -> f32 {
    if !current.is_finite() {
        return DEFAULT_GAMMA;
    }
    let step = (f64::from(GAMMA_STEP) * 100.0).round() / 100.0;
    let delta = match direction {
        AdjustDirection::Up => step,
        AdjustDirection::Down => -step,
    };
    let stepped = ((f64::from(current) + delta) * 1000.0).round() / 1000.0;
    clamp_gamma(stepped as f32)
}

fn cycle_in_slice<T: Copy + PartialEq>(items: &[T], current: T, direction: AdjustDirection) -> T {
    if items.is_empty() {
        return current;
    }
    match items.iter().position(|&item| item == current) {
        Some(idx) => {
            let next_idx = match direction {
                AdjustDirection::Up => (idx + 1) % items.len(),
                AdjustDirection::Down => (idx + items.len() - 1) % items.len(),
            };
            items[next_idx]
        }
        None => match direction {
            AdjustDirection::Up => items[0],
            AdjustDirection::Down => items[items.len() - 1],
        },
    }
}

/// Cycle the window mode (`Windowed <-> Borderless <-> Fullscreen`).
pub fn cycle_window_mode(current: WindowMode, direction: AdjustDirection) -> WindowMode {
    const MODES: [WindowMode; 3] = [
        WindowMode::Windowed,
        WindowMode::Borderless,
        WindowMode::Fullscreen,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the frame rate limit across [`FRAME_LIMIT_PRESETS`].
/// Arbitrary custom values step to the nearest higher/lower preset and wrap cleanly.
pub fn cycle_frame_limit(current: u32, direction: AdjustDirection) -> u32 {
    if FRAME_LIMIT_PRESETS.contains(&current) {
        return cycle_in_slice(&FRAME_LIMIT_PRESETS, current, direction);
    }
    match direction {
        AdjustDirection::Up => FRAME_LIMIT_PRESETS
            .iter()
            .copied()
            .find(|&v| v > current)
            .unwrap_or(FRAME_LIMIT_PRESETS[0]),
        AdjustDirection::Down => FRAME_LIMIT_PRESETS
            .iter()
            .copied()
            .rfind(|&v| v < current)
            .unwrap_or(FRAME_LIMIT_PRESETS[FRAME_LIMIT_PRESETS.len() - 1]),
    }
}

/// Cycle the spatial upscaling mode (`Bilinear <-> Fsr1`).
pub fn cycle_upscaling(current: UpscalingMode, direction: AdjustDirection) -> UpscalingMode {
    const MODES: [UpscalingMode; 2] = [UpscalingMode::Bilinear, UpscalingMode::Fsr1];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the graphics quality preset (`Low <-> Medium <-> High <-> Ultra`).
/// `Custom` steps into `Low` on `Up` and `Ultra` on `Down` so cycling never stalls.
pub fn cycle_preset(current: GraphicsPreset, direction: AdjustDirection) -> GraphicsPreset {
    const PRESETS: [GraphicsPreset; 4] = [
        GraphicsPreset::Low,
        GraphicsPreset::Medium,
        GraphicsPreset::High,
        GraphicsPreset::Ultra,
    ];
    cycle_in_slice(&PRESETS, current, direction)
}

/// Cycle the anti-aliasing mode (`Off <-> Fxaa <-> Msaa4x <-> Msaa4xFxaa`).
pub fn cycle_anti_aliasing(current: AntiAliasing, direction: AdjustDirection) -> AntiAliasing {
    const MODES: [AntiAliasing; 4] = [
        AntiAliasing::Off,
        AntiAliasing::Fxaa,
        AntiAliasing::Msaa4x,
        AntiAliasing::Msaa4xFxaa,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the texture filtering mode (`Nearest` through `Anisotropic16x`).
pub fn cycle_texture_filtering(
    current: TextureFiltering,
    direction: AdjustDirection,
) -> TextureFiltering {
    const MODES: [TextureFiltering; 6] = [
        TextureFiltering::Nearest,
        TextureFiltering::Trilinear,
        TextureFiltering::Anisotropic2x,
        TextureFiltering::Anisotropic4x,
        TextureFiltering::Anisotropic8x,
        TextureFiltering::Anisotropic16x,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the weather particle detail tier (`Off <-> Low <-> Normal <-> High`).
pub fn cycle_weather_detail(current: WeatherDetail, direction: AdjustDirection) -> WeatherDetail {
    const MODES: [WeatherDetail; 4] = [
        WeatherDetail::Off,
        WeatherDetail::Low,
        WeatherDetail::Normal,
        WeatherDetail::High,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the tonemapping operator (`None <-> Reinhard <-> Aces <-> Agx`).
pub fn cycle_tonemap(current: TonemapMode, direction: AdjustDirection) -> TonemapMode {
    const MODES: [TonemapMode; 4] = [
        TonemapMode::None,
        TonemapMode::Reinhard,
        TonemapMode::Aces,
        TonemapMode::Agx,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the bloom quality tier (`Off <-> Low <-> Medium <-> High`).
pub fn cycle_bloom(current: BloomQuality, direction: AdjustDirection) -> BloomQuality {
    const MODES: [BloomQuality; 4] = [
        BloomQuality::Off,
        BloomQuality::Low,
        BloomQuality::Medium,
        BloomQuality::High,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the vignette intensity preset (`Off <-> Low <-> Medium`).
pub fn cycle_vignette(current: VignetteQuality, direction: AdjustDirection) -> VignetteQuality {
    const MODES: [VignetteQuality; 3] = [
        VignetteQuality::Off,
        VignetteQuality::Low,
        VignetteQuality::Medium,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Step the shadow distance in blocks by [`SHADOW_DISTANCE_STEP`], clamped to
/// [`SHADOW_DISTANCE_MIN`, `SHADOW_DISTANCE_MAX`].
pub fn adjust_shadow_distance(current: u16, direction: AdjustDirection) -> u16 {
    let base = i32::from(current).clamp(SHADOW_DISTANCE_MIN, SHADOW_DISTANCE_MAX);
    let delta = match direction {
        AdjustDirection::Up => SHADOW_DISTANCE_STEP,
        AdjustDirection::Down => -SHADOW_DISTANCE_STEP,
    };
    let _ = DEFAULT_SHADOW_DISTANCE;
    clamp_shadow_distance(base + delta)
}

/// Cycle the shadow quality tier (`Off <-> Low <-> Medium <-> High <-> Ultra`).
pub fn cycle_shadows(current: ShadowQuality, direction: AdjustDirection) -> ShadowQuality {
    const MODES: [ShadowQuality; 5] = [
        ShadowQuality::Off,
        ShadowQuality::Low,
        ShadowQuality::Medium,
        ShadowQuality::High,
        ShadowQuality::Ultra,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the volumetric sunlight quality tier (`Off <-> Low <-> Medium <-> High`).
pub fn cycle_volumetric_sunlight(
    current: VolumetricQuality,
    direction: AdjustDirection,
) -> VolumetricQuality {
    const MODES: [VolumetricQuality; 4] = [
        VolumetricQuality::Off,
        VolumetricQuality::Low,
        VolumetricQuality::Medium,
        VolumetricQuality::High,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the water reflection mode (`Off <-> Sky <-> Ssr <-> SsrHigh`).
pub fn cycle_water_reflections(
    current: WaterReflections,
    direction: AdjustDirection,
) -> WaterReflections {
    const MODES: [WaterReflections; 4] = [
        WaterReflections::Off,
        WaterReflections::Sky,
        WaterReflections::Ssr,
        WaterReflections::SsrHigh,
    ];
    cycle_in_slice(&MODES, current, direction)
}

/// Cycle the target display resolution across `available`, falling back to
/// [`Resolution::Native`] when `available` is empty or `current` is missing.
pub fn cycle_resolution(
    current: Resolution,
    available: &[Resolution],
    direction: AdjustDirection,
) -> Resolution {
    if available.is_empty() {
        return Resolution::Native;
    }
    cycle_in_slice(available, current, direction)
}

/// Verdict on a key pressed while capturing a rebind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebindDecision {
    /// The key is supported and free: rebind `action` to it, then save.
    Accept(KeyCode),
    /// The key has no `key_to_string` mapping. `Settings::save` PANICS on
    /// unmapped keys, so this rejection is mandatory, not cosmetic.
    RejectUnsupported { key: KeyCode },
    /// Another action already holds this key; rebinding would create a
    /// duplicate. `conflicting_action` matches `KeybindConflict.actions`
    /// naming.
    RejectDuplicate { conflicting_action: BindAction },
}

/// Decide what a key press during capture means for `action`.
///
/// Duplicate semantics match `Settings::validate_keybinds`: a conflict is
/// any *other* action already holding the key (pressing the key already
/// bound to `action` itself is an idempotent accept). The unsupported-key
/// filter runs first: `Settings::save` panics on keys outside
/// `keybind::KEY_TABLE`, so those never reach an accept.
pub fn evaluate_rebind_candidate(
    current: &Keybinds,
    action: BindAction,
    pressed: KeyCode,
) -> RebindDecision {
    if key_to_string(pressed).is_none() {
        return RebindDecision::RejectUnsupported { key: pressed };
    }
    for other in BindAction::ALL {
        if other != action && other.key_of(current) == pressed {
            return RebindDecision::RejectDuplicate {
                conflicting_action: other,
            };
        }
    }
    RebindDecision::Accept(pressed)
}

/// Advance the Texture Pack choice one step through `available`.
///
/// `None` always means the built-in Default pack. Starting from Default moves
/// to the first available pack; each named pack advances to the next, and the
/// pack after the last wraps back to Default (`None`). An empty `available`
/// list means Default is the only choice. A `current` name that is no longer
/// available (its folder was deleted) deterministically lands on Default
/// instead of sticking to a stale selection.
pub fn cycle_texture_pack(current: Option<&str>, available: &[String]) -> Option<String> {
    let Some(current) = current else {
        return available.first().cloned();
    };

    match available.iter().position(|name| name == current) {
        Some(index) => available.get(index + 1).cloned(),
        None => None,
    }
}

/// Warning text for a rejected rebind, or `None` for an accept. Keeps the
/// decision data and its display wording in one place.
pub fn rebind_rejection_message(decision: &RebindDecision) -> Option<String> {
    match decision {
        RebindDecision::Accept(_) => None,
        RebindDecision::RejectUnsupported { key } => {
            Some(format!("{key:?} is not a supported key"))
        }
        RebindDecision::RejectDuplicate { conflicting_action } => Some(format!(
            "key already bound to '{}'",
            conflicting_action.name()
        )),
    }
}

/// Format load-time [`SettingsWarning`]s as menu display lines
/// (MEM009: warnings are data — surfaced, not logged; the crate is
/// log-free by convention). One line per warning: "field: reason".
pub fn format_warnings(warnings: &[SettingsWarning]) -> Vec<String> {
    warnings
        .iter()
        .map(|w| format!("{}: {}", w.field, w.reason))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SW: u32 = 1280;
    const SH: u32 = 720;

    // --- layout ---

    #[test]
    fn layout_is_deterministic_for_the_same_surface() {
        for index in 0..ROW_COUNT {
            assert_eq!(
                row_rect(SW, SH, index),
                row_rect(SW, SH, index),
                "row {index} rect must be stable across calls"
            );
        }
    }

    #[test]
    fn rows_are_centered_line_height_tall_and_stacked() {
        let (x0, y0, w0, h0) = row_rect(SW, SH, 0).unwrap();
        let expected_x = (SW as f32 - MENU_WIDTH) / 2.0;
        assert_eq!(x0, expected_x);
        assert_eq!(y0, MENU_TOP + MENU_PAD);
        assert_eq!(w0, MENU_WIDTH);
        assert_eq!(h0, LINE_HEIGHT);

        for index in 1..ROW_COUNT {
            let (x, y, w, h) = row_rect(SW, SH, index).unwrap();
            assert_eq!(x, x0, "all rows share the menu x");
            assert_eq!(w, MENU_WIDTH);
            assert_eq!(h, LINE_HEIGHT);
            assert_eq!(y, y0 + index as f32 * LINE_HEIGHT);
        }
    }

    #[test]
    fn row_rect_reflows_with_surface_width_and_clamps_at_narrow_surfaces() {
        let (x_wide, ..) = row_rect(1920, SH, 3).unwrap();
        let (x_default, ..) = row_rect(SW, SH, 3).unwrap();
        assert!(x_wide > x_default, "wider surface shifts rows right");

        // Surface narrower than the menu: panel rooted at x = 0, not negative.
        let (x_narrow, ..) = row_rect(200, SH, 3).unwrap();
        assert_eq!(x_narrow, 0.0);
    }

    #[test]
    fn row_index_out_of_range_returns_none() {
        assert_eq!(row_rect(SW, SH, ROW_COUNT), None);
        assert_eq!(row_rect(SW, SH, 999), None);
        assert_eq!(row(ROW_COUNT), None);
    }

    #[test]
    fn panel_rect_covers_every_row_plus_padding() {
        let (px, py, pw, ph) = panel_rect(SW, SH);
        for index in 0..ROW_COUNT {
            let (x, y, w, h) = row_rect(SW, SH, index).unwrap();
            assert!(
                px <= x && x + w <= px + pw,
                "row {index} inside panel horizontally"
            );
            assert!(
                py <= y && y + h <= py + ph,
                "row {index} inside panel vertically"
            );
        }
        // padding is symmetric and exactly MENU_PAD on each side
        let (x0, y0, ..) = row_rect(SW, SH, 0).unwrap();
        let (_, _, _, h_last) = row_rect(SW, SH, ROW_COUNT - 1).unwrap();
        assert_eq!(x0 - px, MENU_PAD);
        assert_eq!(y0 - py, MENU_PAD);
        let last_bottom = y0 + (ROW_COUNT - 1) as f32 * LINE_HEIGHT + h_last;
        assert_eq!(py + ph - last_bottom, MENU_PAD);
    }

    // --- hit-test ---

    #[test]
    fn hit_test_inside_is_true_and_outside_is_false() {
        let rect = (100.0, 200.0, 50.0, 22.0);
        assert!(hit_test((120.0, 210.0), rect));
        assert!(hit_test((100.0, 200.0), rect), "top-left corner is inside");
        assert!(!hit_test((99.9, 210.0), rect));
        assert!(!hit_test((120.0, 199.9), rect));
        assert!(!hit_test((300.0, 700.0), rect));
        assert!(!hit_test((-1.0, -1.0), rect));
    }

    #[test]
    fn hit_test_boundaries_are_half_open_like_the_pixel_grid() {
        let rect = (100.0, 200.0, 50.0, 22.0);
        assert!(hit_test((100.0, 200.0), rect), "left edge in");
        assert!(hit_test((100.0, 200.0), rect), "top edge in");
        assert!(!hit_test((150.0, 210.0), rect), "right edge out");
        assert!(!hit_test((120.0, 222.0), rect), "bottom edge out");
    }

    #[test]
    fn hovered_row_finds_the_row_under_the_cursor_and_none_elsewhere() {
        let (x, y0, w, h) = row_rect(SW, SH, 4).unwrap();
        let mid_y = y0 + h / 2.0;
        assert_eq!(hovered_row((x + w / 2.0, mid_y), SW, SH), Some(ROWS[4]));
        assert_eq!(hovered_row((0.0, 0.0), SW, SH), None, "above the panel");
        assert_eq!(
            hovered_row((SW as f32 - 1.0, SH as f32 - 1.0), SW, SH),
            None,
            "bottom-right corner is below the last row"
        );
    }

    // --- clamped adjustments ---

    #[test]
    fn sensitivity_steps_move_by_the_step_and_clamp_both_directions() {
        let base = 0.0022;
        assert_eq!(
            adjust_sensitivity(base, AdjustDirection::Up),
            base + SENSITIVITY_STEP
        );
        assert_eq!(
            adjust_sensitivity(base, AdjustDirection::Down),
            base - SENSITIVITY_STEP
        );

        // near the top: 0.0099 + 0.0005 would be 0.0104 -> clamps to MAX
        assert_eq!(
            adjust_sensitivity(0.0099, AdjustDirection::Up),
            SENSITIVITY_MAX as f32
        );
        // at the top: stays pinned
        assert_eq!(
            adjust_sensitivity(SENSITIVITY_MAX as f32, AdjustDirection::Up),
            SENSITIVITY_MAX as f32
        );
        // near the bottom: 0.0002 - 0.0005 would be negative -> clamps to MIN
        assert_eq!(
            adjust_sensitivity(0.0002, AdjustDirection::Down),
            SENSITIVITY_MIN as f32
        );
        assert_eq!(
            adjust_sensitivity(SENSITIVITY_MIN as f32, AdjustDirection::Down),
            SENSITIVITY_MIN as f32
        );
    }

    #[test]
    fn fov_steps_move_by_five_degrees_and_clamp_both_directions() {
        assert_eq!(adjust_fov(75.0, AdjustDirection::Up), 80.0);
        assert_eq!(adjust_fov(75.0, AdjustDirection::Down), 70.0);
        assert_eq!(adjust_fov(118.0, AdjustDirection::Up), 120.0);
        assert_eq!(
            adjust_fov(120.0, AdjustDirection::Up),
            120.0,
            "pinned at MAX"
        );
        assert_eq!(adjust_fov(33.0, AdjustDirection::Down), 30.0);
        assert_eq!(
            adjust_fov(30.0, AdjustDirection::Down),
            30.0,
            "pinned at MIN"
        );
    }

    #[test]
    fn clamping_bounds_are_inclusive_and_match_the_load_path_constants() {
        assert_eq!(
            clamp_sensitivity(SENSITIVITY_MIN as f32),
            SENSITIVITY_MIN as f32
        );
        assert_eq!(
            clamp_sensitivity(SENSITIVITY_MAX as f32),
            SENSITIVITY_MAX as f32
        );
        assert_eq!(clamp_fov(FOV_MIN as f32), FOV_MIN as f32);
        assert_eq!(clamp_fov(FOV_MAX as f32), FOV_MAX as f32);
        // boundary values are accepted unchanged, not clamped away
        assert_eq!(clamp_fov(120.0), 120.0);
        assert_eq!(clamp_sensitivity(0.0001), 0.0001);
        // out-of-range values snap to the nearest bound
        assert_eq!(clamp_fov(500.0), 120.0);
        assert_eq!(clamp_sensitivity(0.5), SENSITIVITY_MAX as f32);
    }

    // --- rebind decisions ---

    #[test]
    fn rebind_to_a_free_supported_key_is_accepted() {
        let binds = Keybinds::default();
        // a free supported key: jump_or_up -> ArrowUp
        let decision = evaluate_rebind_candidate(&binds, BindAction::JumpOrUp, KeyCode::ArrowUp);
        assert_eq!(decision, RebindDecision::Accept(KeyCode::ArrowUp));
        // sprint -> KeyQ is also free
        let decision = evaluate_rebind_candidate(&binds, BindAction::Sprint, KeyCode::KeyQ);
        assert_eq!(decision, RebindDecision::Accept(KeyCode::KeyQ));
    }

    #[test]
    fn pressing_the_key_already_bound_to_the_same_action_is_an_idempotent_accept() {
        let binds = Keybinds::default();
        let decision = evaluate_rebind_candidate(&binds, BindAction::Forward, KeyCode::KeyW);
        assert_eq!(decision, RebindDecision::Accept(KeyCode::KeyW));
    }

    #[test]
    fn rebind_to_another_actions_key_is_rejected_as_duplicate() {
        let binds = Keybinds::default();
        // jump_or_up -> KeyW collides with forward
        let decision = evaluate_rebind_candidate(&binds, BindAction::JumpOrUp, KeyCode::KeyW);
        assert_eq!(
            decision,
            RebindDecision::RejectDuplicate {
                conflicting_action: BindAction::Forward
            }
        );
        // sprint -> Space collides with jump_or_up
        let decision = evaluate_rebind_candidate(&binds, BindAction::Sprint, KeyCode::Space);
        assert_eq!(
            decision,
            RebindDecision::RejectDuplicate {
                conflicting_action: BindAction::JumpOrUp
            }
        );
        // the slice demo's press-to-rebind case: jump_or_up -> ShiftLeft
        // collides with the default crouch binding
        let decision = evaluate_rebind_candidate(&binds, BindAction::JumpOrUp, KeyCode::ShiftLeft);
        assert_eq!(
            decision,
            RebindDecision::RejectDuplicate {
                conflicting_action: BindAction::CrouchOrDown
            }
        );
    }

    #[test]
    fn unsupported_keys_are_rejected_before_any_duplicate_check() {
        let binds = Keybinds::default();
        assert_eq!(
            evaluate_rebind_candidate(&binds, BindAction::Forward, KeyCode::Semicolon),
            RebindDecision::RejectUnsupported {
                key: KeyCode::Semicolon
            }
        );
        assert_eq!(
            evaluate_rebind_candidate(&binds, BindAction::Forward, KeyCode::Minus),
            RebindDecision::RejectUnsupported {
                key: KeyCode::Minus
            }
        );
    }

    #[test]
    fn accepted_rebinds_survive_the_settings_validate_keybinds_scan() {
        // The direct duplicate scan must agree with the authoritative
        // validator: apply each Accept and expect zero conflicts.
        let mut binds = Keybinds::default();
        let decision = evaluate_rebind_candidate(&binds, BindAction::JumpOrUp, KeyCode::ArrowUp);
        match decision {
            RebindDecision::Accept(code) => {
                BindAction::JumpOrUp.set_key(&mut binds, code);
            }
            other => panic!("expected accept, got {other:?}"),
        }
        let settings = crate::settings::Settings {
            keybinds: binds,
            ..Default::default()
        };
        assert!(
            settings.validate_keybinds().is_empty(),
            "an accepted rebind must not create a conflict"
        );
    }

    #[test]
    fn rebind_rejection_messages_name_the_culprit() {
        let binds = Keybinds::default();
        let dup = evaluate_rebind_candidate(&binds, BindAction::JumpOrUp, KeyCode::KeyW);
        let text = rebind_rejection_message(&dup).unwrap();
        assert!(text.contains("forward"), "message names the action: {text}");

        let unsup = evaluate_rebind_candidate(&binds, BindAction::Forward, KeyCode::Backslash);
        let text = rebind_rejection_message(&unsup).unwrap();
        assert!(text.contains("Backslash"), "message names the key: {text}");
        assert!(text.contains("supported"), "message says why: {text}");

        let acc = evaluate_rebind_candidate(&binds, BindAction::Sprint, KeyCode::KeyQ);
        assert_eq!(rebind_rejection_message(&acc), None);
    }

    // --- state transitions ---

    #[test]
    fn menu_opens_and_closes_and_reports_openness() {
        let mut menu = SettingsMenu::new();
        assert_eq!(menu.state, MenuState::Closed);
        assert!(!menu.is_open());
        assert!(menu.open(), "first open transitions");
        assert!(!menu.open(), "re-opening an open menu is a no-op false");
        assert!(menu.is_open());
        assert_eq!(menu.state, MenuState::Open);

        menu.close();
        assert_eq!(menu.state, MenuState::Closed);
        assert!(!menu.is_open());

        // close from capture mode also lands in Closed
        menu.open();
        menu.begin_rebind(BindAction::Sprint);
        menu.close();
        assert_eq!(menu.state, MenuState::Closed);
    }

    #[test]
    fn capture_mode_transitions_accept_and_cancel() {
        let mut menu = SettingsMenu::new();
        assert_eq!(menu.awaiting_action(), None);
        assert!(!menu.cancel_capture(), "nothing to cancel while closed");

        menu.open();
        menu.begin_rebind(BindAction::JumpOrUp);
        assert_eq!(
            menu.state,
            MenuState::AwaitingKey {
                action: BindAction::JumpOrUp
            }
        );
        assert_eq!(menu.awaiting_action(), Some(BindAction::JumpOrUp));
        assert!(menu.is_open(), "capture mode is still an open menu");

        // cancel: Escape during capture -> back to Open, menu stays open
        assert!(menu.cancel_capture());
        assert_eq!(menu.state, MenuState::Open);
        assert_eq!(menu.awaiting_action(), None);
        assert!(!menu.cancel_capture(), "second cancel is a no-op");

        // finish after an accepted rebind -> back to Open
        menu.begin_rebind(BindAction::Sprint);
        assert!(menu.finish_capture());
        assert_eq!(menu.state, MenuState::Open);
    }

    #[test]
    fn messages_expire_by_tick_counter_purely() {
        let mut menu = SettingsMenu::new();
        menu.set_message_for_ticks("dup", 2);
        assert_eq!(
            menu.message
                .as_ref()
                .map(|m| (m.text.as_str(), m.ticks_left)),
            Some(("dup", 2))
        );
        assert!(menu.tick());
        assert_eq!(menu.message.as_ref().unwrap().ticks_left, 1);
        assert!(!menu.tick(), "the expiring tick returns false");
        assert_eq!(menu.message, None, "expires at zero");
        assert!(!menu.tick(), "ticking with no message stays false");

        // a new message replaces the old one
        menu.set_message("second");
        assert_eq!(menu.message.as_ref().unwrap().ticks_left, MESSAGE_TICKS);
        assert_eq!(menu.message.as_ref().unwrap().text, "second");
        menu.clear_message();
        assert_eq!(menu.message, None);
    }

    // --- warnings formatting (MEM009: warnings are data) ---

    #[test]
    fn settings_warnings_format_as_field_reason_lines() {
        let warnings = vec![
            SettingsWarning {
                field: "video.fov".to_string(),
                reason: "expected a float, found string".to_string(),
            },
            SettingsWarning {
                field: "settings".to_string(),
                reason: "could not read settings file".to_string(),
            },
        ];
        let lines = format_warnings(&warnings);
        assert_eq!(
            lines,
            vec![
                "video.fov: expected a float, found string".to_string(),
                "settings: could not read settings file".to_string(),
            ]
        );
        assert!(format_warnings(&[]).is_empty());
    }

    // --- row model ---

    #[test]
    fn rows_cover_all_seven_binds_plus_settings_and_close_in_order() {
        assert_eq!(ROW_COUNT, 15);
        for (i, action) in BindAction::ALL.iter().enumerate() {
            assert_eq!(ROWS[i], MenuRow::Bind(*action), "row {i}");
        }
        assert_eq!(ROWS[7], MenuRow::MouseSensitivity);
        assert_eq!(ROWS[8], MenuRow::Fov);
        assert_eq!(ROWS[9], MenuRow::RenderDistance);
        assert_eq!(ROWS[10], MenuRow::Fullscreen);
        assert_eq!(ROWS[11], MenuRow::Vsync);
        assert_eq!(ROWS[12], MenuRow::Volume);
        assert_eq!(ROWS[13], MenuRow::Packs);
        assert_eq!(ROWS[14], MenuRow::Close);
        // every row has a non-empty label
        for r in ROWS {
            assert!(!r.label().is_empty());
        }
    }

    #[test]
    fn render_distance_steps_by_two_chunks_and_clamps_both_directions() {
        assert_eq!(adjust_render_distance(16, AdjustDirection::Up), 18);
        assert_eq!(adjust_render_distance(16, AdjustDirection::Down), 14);
        assert_eq!(adjust_render_distance(30, AdjustDirection::Up), 32);
        assert_eq!(adjust_render_distance(32, AdjustDirection::Down), 30);
        assert_eq!(adjust_render_distance(32, AdjustDirection::Up), 36);
        assert_eq!(adjust_render_distance(36, AdjustDirection::Down), 32);
        assert_eq!(adjust_render_distance(60, AdjustDirection::Up), 64);
        assert_eq!(adjust_render_distance(64, AdjustDirection::Down), 60);
        assert_eq!(
            adjust_render_distance(RENDER_DISTANCE_MAX - 1, AdjustDirection::Up),
            RENDER_DISTANCE_MAX,
            "clamps at the ceiling"
        );
        assert_eq!(
            adjust_render_distance(RENDER_DISTANCE_MAX, AdjustDirection::Up),
            RENDER_DISTANCE_MAX,
            "pinned at MAX"
        );
        assert_eq!(
            adjust_render_distance(RENDER_DISTANCE_MIN + 1, AdjustDirection::Down),
            RENDER_DISTANCE_MIN,
            "clamps at the floor"
        );
        assert_eq!(
            adjust_render_distance(RENDER_DISTANCE_MIN, AdjustDirection::Down),
            RENDER_DISTANCE_MIN,
            "pinned at MIN"
        );
        assert_eq!(clamp_render_distance(0), RENDER_DISTANCE_MIN);
        assert_eq!(clamp_render_distance(900), RENDER_DISTANCE_MAX);
    }

    #[test]
    fn volume_steps_by_ten_percent_and_pins_at_both_bounds() {
        assert_eq!(adjust_volume(60, AdjustDirection::Up), 70);
        assert_eq!(adjust_volume(60, AdjustDirection::Down), 50);
        assert_eq!(
            adjust_volume(95, AdjustDirection::Up),
            100,
            "clamps at the ceiling"
        );
        assert_eq!(
            adjust_volume(VOLUME_MAX, AdjustDirection::Up),
            VOLUME_MAX,
            "pinned at MAX"
        );
        assert_eq!(
            adjust_volume(5, AdjustDirection::Down),
            0,
            "clamps at the floor"
        );
        assert_eq!(
            adjust_volume(VOLUME_MIN, AdjustDirection::Down),
            VOLUME_MIN,
            "pinned at MIN"
        );
        assert_eq!(clamp_volume(-20), VOLUME_MIN);
        assert_eq!(clamp_volume(250), VOLUME_MAX);
        assert_eq!(clamp_volume(37), 37, "in-range values pass through");
    }

    #[test]
    fn texture_pack_cycle_advances_and_wraps_to_default() {
        let packs = vec!["alpha".to_string(), "beta".to_string()];

        // Default -> first pack.
        assert_eq!(cycle_texture_pack(None, &packs), Some("alpha".to_string()));
        // First -> second.
        assert_eq!(
            cycle_texture_pack(Some("alpha"), &packs),
            Some("beta".to_string())
        );
        // Last -> Default (wrap).
        assert_eq!(cycle_texture_pack(Some("beta"), &packs), None);
    }

    #[test]
    fn texture_pack_cycle_with_only_default_stays_on_default() {
        let packs: Vec<String> = Vec::new();

        assert_eq!(cycle_texture_pack(None, &packs), None);
        assert_eq!(cycle_texture_pack(Some("ghost"), &packs), None);
    }

    #[test]
    fn texture_pack_cycle_from_a_deleted_pack_lands_on_default() {
        let packs = vec!["alpha".to_string()];

        assert_eq!(cycle_texture_pack(Some("deleted"), &packs), None);
    }

    #[test]
    fn bind_action_names_match_validate_keybinds_strings() {
        // the exact strings the settings file and conflict data use
        assert_eq!(BindAction::Forward.name(), "forward");
        assert_eq!(BindAction::Backward.name(), "backward");
        assert_eq!(BindAction::Left.name(), "left");
        assert_eq!(BindAction::Right.name(), "right");
        assert_eq!(BindAction::JumpOrUp.name(), "jump_or_up");
        assert_eq!(BindAction::CrouchOrDown.name(), "crouch_or_down");
        assert_eq!(BindAction::Sprint.name(), "sprint");
    }

    #[test]
    fn bind_action_get_set_round_trips_every_action() {
        let mut binds = Keybinds::default();
        for action in BindAction::ALL {
            action.set_key(&mut binds, KeyCode::KeyZ);
            assert_eq!(action.key_of(&binds), KeyCode::KeyZ);
        }
        // after binding everything to KeyZ, each action reads it back and
        // the authoritative validator reports conflicts naming them all
        let settings = crate::settings::Settings {
            keybinds: binds,
            ..Default::default()
        };
        let conflicts = settings.validate_keybinds();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].key, KeyCode::KeyZ);
        assert_eq!(conflicts[0].actions.len(), 7);
    }

    // --- categorized settings ---

    #[test]
    fn categories_partition_every_non_close_row_and_wrap() {
        let mut seen = Vec::new();
        for cat in SettingsCategory::ALL {
            assert!(!cat.label().is_empty());
            assert!(!cat.hint().is_empty());
            seen.extend_from_slice(cat.rows());
        }
        for row in ROWS {
            if row != MenuRow::Close {
                assert!(seen.contains(&row), "missing row {row:?} in categories");
            }
        }
        assert_eq!(seen.len(), ROW_COUNT - 1);

        assert_eq!(
            SettingsCategory::Graphics.next(),
            SettingsCategory::Controls
        );
        assert_eq!(SettingsCategory::Controls.next(), SettingsCategory::Audio);
        assert_eq!(SettingsCategory::Audio.next(), SettingsCategory::Packs);
        assert_eq!(SettingsCategory::Packs.next(), SettingsCategory::Graphics);
        assert_eq!(SettingsCategory::Graphics.prev(), SettingsCategory::Packs);
    }

    #[test]
    fn switching_categories_cancels_pending_capture() {
        let mut menu = SettingsMenu::new();
        menu.open();
        menu.set_category(SettingsCategory::Controls);
        menu.begin_rebind(BindAction::Forward);
        assert_eq!(menu.awaiting_action(), Some(BindAction::Forward));

        // Same category is a no-op.
        menu.set_category(SettingsCategory::Controls);
        assert_eq!(menu.awaiting_action(), Some(BindAction::Forward));

        // Switching tabs cancels capture cleanly.
        menu.next_category();
        assert_eq!(menu.category, SettingsCategory::Audio);
        assert_eq!(menu.awaiting_action(), None);
        assert!(menu.is_open());
    }

    #[test]
    fn categorized_settings_fit_inside_720p_and_hit_test_tabs_steppers_and_close() {
        for cat in SettingsCategory::ALL {
            let panel = settings_panel_rect(SW, SH, cat);
            assert!(panel.0 >= 0.0 && panel.1 >= 0.0);
            assert!(
                panel.1 + panel.3 <= SH as f32,
                "{cat:?} bottom {} exceeds 720p",
                panel.1 + panel.3
            );

            // Tab hit-test
            let t = tab_rect(SW, SH, cat);
            assert_eq!(
                hovered_settings_target(
                    (t.0 + t.2 * 0.5, t.1 + t.3 * 0.5),
                    SW,
                    SH,
                    SettingsCategory::Graphics
                ),
                Some(SettingsTarget::Tab(cat))
            );

            // Close button hit-test
            let close = close_button_rect(SW, SH, cat);
            assert_eq!(
                hovered_settings_target(
                    (close.0 + close.2 * 0.5, close.1 + close.3 * 0.5),
                    SW,
                    SH,
                    cat
                ),
                Some(SettingsTarget::Row(MenuRow::Close))
            );

            // Row & stepper hit-tests
            for (idx, &row) in category_rows_for(cat, GraphicsSubTab::Display)
                .iter()
                .enumerate()
            {
                let r = category_row_rect(SW, SH, cat, idx).unwrap();
                assert_eq!(
                    hovered_settings_target((r.0 + 12.0, r.1 + r.3 * 0.5), SW, SH, cat),
                    Some(SettingsTarget::Row(row))
                );
                if is_stepped_row(row) {
                    let down = step_down_rect(r);
                    let up = step_up_rect(r);
                    let slider = slider_track_rect(r);
                    assert!(down.0 + down.2 <= slider.0);
                    assert!(slider.0 + slider.2 <= up.0);
                    assert_eq!(
                        hovered_settings_target(
                            (down.0 + down.2 * 0.5, down.1 + down.3 * 0.5),
                            SW,
                            SH,
                            cat
                        ),
                        Some(SettingsTarget::StepDown(row))
                    );
                    assert_eq!(
                        hovered_settings_target(
                            (up.0 + up.2 * 0.5, up.1 + up.3 * 0.5),
                            SW,
                            SH,
                            cat
                        ),
                        Some(SettingsTarget::StepUp(row))
                    );
                }
            }
        }
    }

    #[test]
    fn stepped_fraction_stays_in_unit_range() {
        let defaults = Settings::default();
        for row in [
            MenuRow::Fov,
            MenuRow::RenderDistance,
            MenuRow::MouseSensitivity,
            MenuRow::Volume,
            MenuRow::RenderScale,
            MenuRow::Sharpness,
            MenuRow::Gamma,
            MenuRow::Fullscreen,
        ] {
            let f = stepped_fraction(row, &defaults);
            assert!(
                (0.0..=1.0).contains(&f),
                "{row:?} fraction out of range: {f}"
            );
        }
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        a.0 < b.0 + b.2 && a.0 + a.2 > b.0 && a.1 < b.1 + b.3 && a.1 + a.3 > b.1
    }

    #[test]
    fn graphics_sub_tabs_partition_rows_and_switch_cleanly() {
        assert_eq!(
            GraphicsSubTab::ALL,
            [
                GraphicsSubTab::Display,
                GraphicsSubTab::Quality,
                GraphicsSubTab::Shaders,
                GraphicsSubTab::PostFx
            ]
        );
        assert_eq!(GraphicsSubTab::Display.label(), "Display");
        assert_eq!(GraphicsSubTab::Quality.label(), "Quality");
        assert_eq!(GraphicsSubTab::Shaders.label(), "Shaders");
        assert_eq!(GraphicsSubTab::PostFx.label(), "Post-FX");

        assert_eq!(GraphicsSubTab::Display.next(), GraphicsSubTab::Quality);
        assert_eq!(GraphicsSubTab::Quality.next(), GraphicsSubTab::Shaders);
        assert_eq!(GraphicsSubTab::Shaders.next(), GraphicsSubTab::PostFx);
        assert_eq!(GraphicsSubTab::PostFx.next(), GraphicsSubTab::Display);
        assert_eq!(GraphicsSubTab::Display.prev(), GraphicsSubTab::PostFx);
        assert_eq!(GraphicsSubTab::Quality.prev(), GraphicsSubTab::Display);
        assert_eq!(GraphicsSubTab::Shaders.prev(), GraphicsSubTab::Quality);
        assert_eq!(GraphicsSubTab::PostFx.prev(), GraphicsSubTab::Shaders);

        assert_eq!(GraphicsSubTab::Display.rows().len(), 7);
        assert_eq!(GraphicsSubTab::Quality.rows().len(), 7);
        assert_eq!(GraphicsSubTab::Shaders.rows().len(), 7);
        assert_eq!(GraphicsSubTab::PostFx.rows().len(), 6);

        let mut menu = SettingsMenu::new();
        assert_eq!(menu.graphics_sub_tab, GraphicsSubTab::Display);
        menu.open();
        menu.begin_rebind(BindAction::Forward);
        // Same sub-tab is a no-op.
        menu.set_graphics_sub_tab(GraphicsSubTab::Display);
        assert_eq!(menu.awaiting_action(), Some(BindAction::Forward));
        // Switching sub-tabs cancels keybind capture.
        menu.set_graphics_sub_tab(GraphicsSubTab::Quality);
        assert_eq!(menu.graphics_sub_tab, GraphicsSubTab::Quality);
        assert_eq!(menu.awaiting_action(), None);
        assert!(menu.is_open());
    }

    #[test]
    fn row_classification_matches_sliders_cycles_and_toggles() {
        let stepped = [
            MenuRow::MouseSensitivity,
            MenuRow::Fov,
            MenuRow::RenderDistance,
            MenuRow::Volume,
            MenuRow::RenderScale,
            MenuRow::Sharpness,
            MenuRow::Gamma,
            MenuRow::ShadowDistance,
        ];
        let cycled = [
            MenuRow::WindowMode,
            MenuRow::Resolution,
            MenuRow::FrameLimit,
            MenuRow::Upscaling,
            MenuRow::GraphicsPreset,
            MenuRow::AntiAliasing,
            MenuRow::TextureFiltering,
            MenuRow::WeatherDetail,
            MenuRow::Tonemap,
            MenuRow::Bloom,
            MenuRow::Vignette,
            MenuRow::Shadows,
            MenuRow::VolumetricSunlight,
            MenuRow::WaterReflections,
        ];
        let toggled = [
            MenuRow::Fullscreen,
            MenuRow::Vsync,
            MenuRow::SmoothLighting,
            MenuRow::Fog,
            MenuRow::Hdr,
            MenuRow::DynamicSunlight,
            MenuRow::SoftShadows,
            MenuRow::ContactShadows,
        ];

        for row in stepped {
            assert!(is_stepped_row(row), "{row:?} should be stepped");
            assert!(!is_cycle_row(row), "{row:?} should not be cycle");
            assert!(!is_toggle_row(row), "{row:?} should not be toggle");
        }
        for row in cycled {
            assert!(!is_stepped_row(row), "{row:?} should not be stepped");
            assert!(is_cycle_row(row), "{row:?} should be cycle");
            assert!(!is_toggle_row(row), "{row:?} should not be toggle");
        }
        for row in toggled {
            assert!(!is_stepped_row(row), "{row:?} should not be stepped");
            assert!(!is_cycle_row(row), "{row:?} should not be cycle");
            assert!(is_toggle_row(row), "{row:?} should be toggle");
        }
        for row in [
            MenuRow::Bind(BindAction::Forward),
            MenuRow::Packs,
            MenuRow::Close,
        ] {
            assert!(!is_stepped_row(row));
            assert!(!is_cycle_row(row));
            assert!(!is_toggle_row(row));
        }
    }

    #[test]
    fn all_sub_tabs_and_categories_fit_inside_720p_with_disjoint_widgets_and_hit_testing() {
        let mut cases: Vec<(SettingsCategory, GraphicsSubTab)> = GraphicsSubTab::ALL
            .into_iter()
            .map(|sub| (SettingsCategory::Graphics, sub))
            .collect();
        cases.push((SettingsCategory::Controls, GraphicsSubTab::Display));
        cases.push((SettingsCategory::Audio, GraphicsSubTab::Display));
        cases.push((SettingsCategory::Packs, GraphicsSubTab::Display));

        for (cat, sub) in cases {
            let panel = settings_panel_rect_for(SW, SH, cat, sub);
            assert!(panel.0 >= 0.0 && panel.1 >= 0.0, "{cat:?}/{sub:?}");
            assert!(
                panel.1 + panel.3 <= SH as f32 && panel.1 + panel.3 < 640.0,
                "{cat:?}/{sub:?} bottom {} exceeds budget",
                panel.1 + panel.3
            );

            let mut interactive_rects: Vec<Rect> = Vec::new();
            for tab in SettingsCategory::ALL {
                let r = tab_rect(SW, SH, tab);
                assert_eq!(
                    hovered_settings_target_for(
                        (r.0 + r.2 * 0.5, r.1 + r.3 * 0.5),
                        SW,
                        SH,
                        cat,
                        sub
                    ),
                    Some(SettingsTarget::Tab(tab))
                );
                interactive_rects.push(r);
            }

            if cat == SettingsCategory::Graphics {
                for st in GraphicsSubTab::ALL {
                    let r = sub_tab_rect(SW, SH, st);
                    assert_eq!(
                        hovered_settings_target_for(
                            (r.0 + r.2 * 0.5, r.1 + r.3 * 0.5),
                            SW,
                            SH,
                            cat,
                            sub
                        ),
                        Some(SettingsTarget::SubTab(st))
                    );
                    interactive_rects.push(r);
                }
            } else {
                // Sub-tabs do not hit on non-Graphics categories.
                let r = sub_tab_rect(SW, SH, GraphicsSubTab::Display);
                assert!(!matches!(
                    hovered_settings_target_for(
                        (r.0 + r.2 * 0.5, r.1 + r.3 * 0.5),
                        SW,
                        SH,
                        cat,
                        sub
                    ),
                    Some(SettingsTarget::SubTab(_))
                ));
            }

            let rows = category_rows_for(cat, sub);
            for (idx, &row) in rows.iter().enumerate() {
                assert!(!row.label().is_empty(), "{row:?} must have label");
                let r = category_row_rect_for(SW, SH, cat, sub, idx).unwrap();
                interactive_rects.push(r);

                assert_eq!(
                    hovered_settings_target_for((r.0 + 12.0, r.1 + r.3 * 0.5), SW, SH, cat, sub),
                    Some(SettingsTarget::Row(row))
                );

                if is_stepped_row(row) || is_cycle_row(row) {
                    let down = step_down_rect(r);
                    let up = step_up_rect(r);
                    assert!(!rects_overlap(down, up));
                    assert!(down.0 >= r.0 && up.0 + up.2 <= r.0 + r.2);
                    assert_eq!(
                        hovered_settings_target_for(
                            (down.0 + down.2 * 0.5, down.1 + down.3 * 0.5),
                            SW,
                            SH,
                            cat,
                            sub
                        ),
                        Some(SettingsTarget::StepDown(row))
                    );
                    assert_eq!(
                        hovered_settings_target_for(
                            (up.0 + up.2 * 0.5, up.1 + up.3 * 0.5),
                            SW,
                            SH,
                            cat,
                            sub
                        ),
                        Some(SettingsTarget::StepUp(row))
                    );
                }
            }

            let notice = notice_rect_for(SW, SH, cat, sub);
            interactive_rects.push(notice);

            let close = close_button_rect_for(SW, SH, cat, sub);
            assert_eq!(
                hovered_settings_target_for(
                    (close.0 + close.2 * 0.5, close.1 + close.3 * 0.5),
                    SW,
                    SH,
                    cat,
                    sub
                ),
                Some(SettingsTarget::Row(MenuRow::Close))
            );
            interactive_rects.push(close);

            for (i, &a) in interactive_rects.iter().enumerate() {
                assert!(
                    panel.0 <= a.0
                        && a.0 + a.2 <= panel.0 + panel.2
                        && panel.1 <= a.1
                        && a.1 + a.3 <= panel.1 + panel.3,
                    "{cat:?}/{sub:?} widget {i} {a:?} outside panel {panel:?}"
                );
                for (j, &b) in interactive_rects.iter().enumerate().skip(i + 1) {
                    assert!(
                        !rects_overlap(a, b),
                        "{cat:?}/{sub:?} widgets {i} ({a:?}) and {j} ({b:?}) overlap"
                    );
                }
            }
        }
    }

    #[test]
    fn numeric_adjusters_step_and_clamp_accurately() {
        use crate::settings::{
            GAMMA_MAX, GAMMA_MIN, RENDER_SCALE_MAX, RENDER_SCALE_MIN, SHARPNESS_MAX, SHARPNESS_MIN,
        };

        assert_eq!(adjust_render_scale(100, AdjustDirection::Up), 105);
        assert_eq!(adjust_render_scale(100, AdjustDirection::Down), 95);
        assert_eq!(
            adjust_render_scale(RENDER_SCALE_MAX as u16, AdjustDirection::Up),
            RENDER_SCALE_MAX as u16
        );
        assert_eq!(
            adjust_render_scale(RENDER_SCALE_MIN as u16, AdjustDirection::Down),
            RENDER_SCALE_MIN as u16
        );

        assert_eq!(
            adjust_sharpness(0, AdjustDirection::Down),
            SHARPNESS_MIN as u8
        );
        assert_eq!(adjust_sharpness(0, AdjustDirection::Up), 5);
        assert_eq!(
            adjust_sharpness(100, AdjustDirection::Up),
            SHARPNESS_MAX as u8
        );
        assert_eq!(adjust_sharpness(100, AdjustDirection::Down), 95);

        assert_eq!(adjust_gamma(1.0, AdjustDirection::Up), 1.05);
        assert_eq!(adjust_gamma(1.0, AdjustDirection::Down), 0.95);
        assert_eq!(
            adjust_gamma(GAMMA_MAX as f32, AdjustDirection::Up),
            GAMMA_MAX as f32
        );
        assert_eq!(
            adjust_gamma(GAMMA_MIN as f32, AdjustDirection::Down),
            GAMMA_MIN as f32
        );

        // Multi-step walk from min to max and back should stay drift-free.
        let mut g = GAMMA_MIN as f32;
        for _ in 0..16 {
            g = adjust_gamma(g, AdjustDirection::Up);
        }
        assert!((g - GAMMA_MAX as f32).abs() < 1e-5, "ended at {g}");
        for _ in 0..16 {
            g = adjust_gamma(g, AdjustDirection::Down);
        }
        assert!((g - GAMMA_MIN as f32).abs() < 1e-5, "returned to {g}");
    }

    #[test]
    fn cycle_helpers_wrap_in_both_directions() {
        use crate::settings::{
            AntiAliasing, BloomQuality, GraphicsPreset, Resolution, TextureFiltering, TonemapMode,
            UpscalingMode, VignetteQuality, WeatherDetail, WindowMode, FRAME_LIMIT_PRESETS,
        };

        assert_eq!(
            cycle_window_mode(WindowMode::Windowed, AdjustDirection::Up),
            WindowMode::Borderless
        );
        assert_eq!(
            cycle_window_mode(WindowMode::Fullscreen, AdjustDirection::Up),
            WindowMode::Windowed
        );
        assert_eq!(
            cycle_window_mode(WindowMode::Windowed, AdjustDirection::Down),
            WindowMode::Fullscreen
        );

        assert_eq!(
            cycle_frame_limit(FRAME_LIMIT_PRESETS[0], AdjustDirection::Down),
            *FRAME_LIMIT_PRESETS.last().unwrap()
        );
        assert_eq!(
            cycle_frame_limit(*FRAME_LIMIT_PRESETS.last().unwrap(), AdjustDirection::Up),
            FRAME_LIMIT_PRESETS[0]
        );
        assert_eq!(cycle_frame_limit(60, AdjustDirection::Up), 90);
        assert_eq!(cycle_frame_limit(60, AdjustDirection::Down), 30);
        assert_eq!(cycle_frame_limit(75, AdjustDirection::Up), 90);
        assert_eq!(cycle_frame_limit(75, AdjustDirection::Down), 60);

        assert_eq!(
            cycle_upscaling(UpscalingMode::Bilinear, AdjustDirection::Up),
            UpscalingMode::Fsr1
        );
        assert_eq!(
            cycle_upscaling(UpscalingMode::Fsr1, AdjustDirection::Up),
            UpscalingMode::Bilinear
        );
        assert_eq!(
            cycle_upscaling(UpscalingMode::Bilinear, AdjustDirection::Down),
            UpscalingMode::Fsr1
        );

        assert_eq!(
            cycle_preset(GraphicsPreset::Custom, AdjustDirection::Up),
            GraphicsPreset::Low
        );
        assert_eq!(
            cycle_preset(GraphicsPreset::Custom, AdjustDirection::Down),
            GraphicsPreset::Ultra
        );
        assert_eq!(
            cycle_preset(GraphicsPreset::Ultra, AdjustDirection::Up),
            GraphicsPreset::Low
        );
        assert_eq!(
            cycle_preset(GraphicsPreset::Low, AdjustDirection::Down),
            GraphicsPreset::Ultra
        );

        assert_eq!(
            cycle_anti_aliasing(AntiAliasing::Off, AdjustDirection::Down),
            AntiAliasing::Msaa4xFxaa
        );
        assert_eq!(
            cycle_anti_aliasing(AntiAliasing::Msaa4xFxaa, AdjustDirection::Up),
            AntiAliasing::Off
        );

        assert_eq!(
            cycle_texture_filtering(TextureFiltering::Nearest, AdjustDirection::Down),
            TextureFiltering::Anisotropic16x
        );
        assert_eq!(
            cycle_texture_filtering(TextureFiltering::Anisotropic16x, AdjustDirection::Up),
            TextureFiltering::Nearest
        );

        assert_eq!(
            cycle_weather_detail(WeatherDetail::Off, AdjustDirection::Down),
            WeatherDetail::High
        );
        assert_eq!(
            cycle_weather_detail(WeatherDetail::High, AdjustDirection::Up),
            WeatherDetail::Off
        );

        assert_eq!(
            cycle_tonemap(TonemapMode::None, AdjustDirection::Down),
            TonemapMode::Agx
        );
        assert_eq!(
            cycle_tonemap(TonemapMode::Agx, AdjustDirection::Up),
            TonemapMode::None
        );

        assert_eq!(
            cycle_bloom(BloomQuality::Off, AdjustDirection::Down),
            BloomQuality::High
        );
        assert_eq!(
            cycle_bloom(BloomQuality::High, AdjustDirection::Up),
            BloomQuality::Off
        );

        assert_eq!(
            cycle_vignette(VignetteQuality::Off, AdjustDirection::Down),
            VignetteQuality::Medium
        );
        assert_eq!(
            cycle_vignette(VignetteQuality::Medium, AdjustDirection::Up),
            VignetteQuality::Off
        );

        let res_list = [
            Resolution::Native,
            Resolution::Custom {
                width: 1280,
                height: 720,
            },
            Resolution::Custom {
                width: 1920,
                height: 1080,
            },
        ];
        assert_eq!(
            cycle_resolution(Resolution::Native, &res_list, AdjustDirection::Up),
            res_list[1]
        );
        assert_eq!(
            cycle_resolution(Resolution::Native, &res_list, AdjustDirection::Down),
            res_list[2]
        );
        assert_eq!(
            cycle_resolution(res_list[2], &res_list, AdjustDirection::Up),
            Resolution::Native
        );
        assert_eq!(
            cycle_resolution(
                Resolution::Custom {
                    width: 800,
                    height: 600
                },
                &res_list,
                AdjustDirection::Up
            ),
            Resolution::Native
        );
        assert_eq!(
            cycle_resolution(Resolution::Native, &[], AdjustDirection::Up),
            Resolution::Native
        );
    }

    #[test]
    fn shaders_sub_tab_adjust_and_cycle_helpers() {
        assert_eq!(clamp_shadow_distance(10), SHADOW_DISTANCE_MIN as u16);
        assert_eq!(clamp_shadow_distance(999), SHADOW_DISTANCE_MAX as u16);
        assert_eq!(
            adjust_shadow_distance(128, AdjustDirection::Up),
            128 + SHADOW_DISTANCE_STEP as u16
        );
        assert_eq!(
            adjust_shadow_distance(64, AdjustDirection::Down),
            SHADOW_DISTANCE_MIN as u16
        );
        assert_eq!(
            adjust_shadow_distance(256, AdjustDirection::Up),
            SHADOW_DISTANCE_MAX as u16
        );

        assert_eq!(
            cycle_shadows(ShadowQuality::Off, AdjustDirection::Up),
            ShadowQuality::Low
        );
        assert_eq!(
            cycle_shadows(ShadowQuality::Ultra, AdjustDirection::Up),
            ShadowQuality::Off
        );
        assert_eq!(
            cycle_shadows(ShadowQuality::Off, AdjustDirection::Down),
            ShadowQuality::Ultra
        );

        assert_eq!(
            cycle_volumetric_sunlight(VolumetricQuality::Off, AdjustDirection::Up),
            VolumetricQuality::Low
        );
        assert_eq!(
            cycle_volumetric_sunlight(VolumetricQuality::High, AdjustDirection::Up),
            VolumetricQuality::Off
        );

        assert_eq!(
            cycle_water_reflections(WaterReflections::Off, AdjustDirection::Up),
            WaterReflections::Sky
        );
        assert_eq!(
            cycle_water_reflections(WaterReflections::SsrHigh, AdjustDirection::Up),
            WaterReflections::Off
        );
    }
}
