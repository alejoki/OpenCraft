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
    Keybinds, Settings, SettingsWarning, FOV_MAX, FOV_MIN, RENDER_DISTANCE_MAX,
    RENDER_DISTANCE_MIN, SENSITIVITY_MAX, SENSITIVITY_MIN, VOLUME_MAX, VOLUME_MIN, VOLUME_STEP,
};

/// Panel width in px for the categorized settings menu.
pub const MENU_WIDTH: f32 = 540.0;
/// Panel top edge in px. Leaves room for the title strip and stats pill.
pub const MENU_TOP: f32 = 92.0;
/// Inner padding between the panel edge and content, in px.
pub const MENU_PAD: f32 = 18.0;
/// Header bar height on modal panels in px.
pub const SETTINGS_HEADER_HEIGHT: f32 = 40.0;
/// Category tab bar height in px.
pub const TAB_BAR_HEIGHT: f32 = 32.0;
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

/// One selectable menu line. The full list is 7 keybind rows plus
/// sensitivity, FOV, render distance, fullscreen, vsync, volume, the Packs
/// screen entry, and a close row.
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
}

/// All rows top-to-bottom, in menu order.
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

/// Total number of menu rows.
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
        }
    }
}

/// The row at `index` (0-based, top-to-bottom), or `None` past the end.
pub fn row(index: usize) -> Option<MenuRow> {
    ROWS.get(index).copied()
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
    /// Decrement a stepped value row (`[-]`).
    StepDown(MenuRow),
    /// Increment a stepped value row (`[+]`).
    StepUp(MenuRow),
    /// Click a row body (or Close button).
    Row(MenuRow),
}

/// Whether `row` is a stepped numeric setting rendered with a slider and
/// `[-]` / `[+]` stepper buttons.
pub const fn is_stepped_row(row: MenuRow) -> bool {
    matches!(
        row,
        MenuRow::MouseSensitivity | MenuRow::Fov | MenuRow::RenderDistance | MenuRow::Volume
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

/// Number of visual row slots reserved for `category` (at least
/// [`SETTINGS_MIN_BODY_ROWS`] so sparse tabs stay balanced).
fn category_body_slots(category: SettingsCategory) -> usize {
    category.rows().len().max(SETTINGS_MIN_BODY_ROWS)
}

/// Vertical height of the row list area for `category`.
fn category_body_height(category: SettingsCategory) -> f32 {
    let count = category_body_slots(category);
    count as f32 * SETTINGS_ROW_HEIGHT + count.saturating_sub(1) as f32 * SETTINGS_ROW_GAP
}

/// Top edge of the category tab bar.
fn tabs_top() -> f32 {
    MENU_TOP + SETTINGS_HEADER_HEIGHT + 10.0
}

/// Top edge of row 0 inside the active category.
fn rows_top() -> f32 {
    tabs_top() + TAB_BAR_HEIGHT + 12.0
}

/// Outer panel rect for the categorized Settings screen.
pub fn settings_panel_rect(surface_w: u32, _surface_h: u32, category: SettingsCategory) -> Rect {
    let x = settings_content_x(surface_w) - MENU_PAD;
    let y = MENU_TOP;
    let width = MENU_WIDTH + 2.0 * MENU_PAD;
    let body_h = category_body_height(category);
    let notice_top = rows_top() + body_h + 10.0;
    let close_top = notice_top + SETTINGS_NOTICE_HEIGHT + 10.0;
    let bottom = close_top + SETTINGS_CLOSE_HEIGHT + MENU_PAD;
    (x, y, width, bottom - y)
}

/// Rect for category tab `category` in the 4-tab bar.
pub fn tab_rect(surface_w: u32, _surface_h: u32, category: SettingsCategory) -> Rect {
    let idx = SettingsCategory::ALL
        .iter()
        .position(|&c| c == category)
        .unwrap_or(0);
    let count = SettingsCategory::ALL.len() as f32;
    let total_gaps = (SettingsCategory::ALL.len() - 1) as f32 * TAB_GAP;
    let tab_w = (MENU_WIDTH - total_gaps) / count;
    let x = settings_content_x(surface_w) + idx as f32 * (tab_w + TAB_GAP);
    (x, tabs_top(), tab_w, TAB_BAR_HEIGHT)
}

/// Rect for row `index` inside `category`, or `None` if out of range.
pub fn category_row_rect(
    surface_w: u32,
    _surface_h: u32,
    category: SettingsCategory,
    index: usize,
) -> Option<Rect> {
    if index >= category.rows().len() {
        return None;
    }
    let x = settings_content_x(surface_w);
    let y = rows_top() + index as f32 * (SETTINGS_ROW_HEIGHT + SETTINGS_ROW_GAP);
    Some((x, y, MENU_WIDTH, SETTINGS_ROW_HEIGHT))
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
pub fn notice_rect(surface_w: u32, _surface_h: u32, category: SettingsCategory) -> Rect {
    let x = settings_content_x(surface_w);
    let y = rows_top() + category_body_height(category) + 10.0;
    (x, y, MENU_WIDTH, SETTINGS_NOTICE_HEIGHT)
}

/// Rect for the pinned Close Menu footer button.
pub fn close_button_rect(surface_w: u32, surface_h: u32, category: SettingsCategory) -> Rect {
    let x = settings_content_x(surface_w);
    let (_, ny, _, nh) = notice_rect(surface_w, surface_h, category);
    (x, ny + nh + 10.0, MENU_WIDTH, SETTINGS_CLOSE_HEIGHT)
}

/// Hit-test the categorized Settings screen: tabs, `[-]` / `[+]` steppers,
/// row bodies, and the Close button.
pub fn hovered_settings_target(
    cursor: (f32, f32),
    surface_w: u32,
    surface_h: u32,
    category: SettingsCategory,
) -> Option<SettingsTarget> {
    for &tab in &SettingsCategory::ALL {
        if hit_test(cursor, tab_rect(surface_w, surface_h, tab)) {
            return Some(SettingsTarget::Tab(tab));
        }
    }
    for (index, &row) in category.rows().iter().enumerate() {
        let Some(rect) = category_row_rect(surface_w, surface_h, category, index) else {
            continue;
        };
        if !hit_test(cursor, rect) {
            continue;
        }
        if is_stepped_row(row) {
            if hit_test(cursor, step_down_rect(rect)) {
                return Some(SettingsTarget::StepDown(row));
            }
            if hit_test(cursor, step_up_rect(rect)) {
                return Some(SettingsTarget::StepUp(row));
            }
        }
        return Some(SettingsTarget::Row(row));
    }
    if hit_test(cursor, close_button_rect(surface_w, surface_h, category)) {
        return Some(SettingsTarget::Row(MenuRow::Close));
    }
    None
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

/// Step the render distance up or down by [`RENDER_DISTANCE_STEP`] chunks,
/// clamped to the valid range. Stepping past either bound pins at the bound.
pub fn adjust_render_distance(current: i32, direction: AdjustDirection) -> i32 {
    let delta = match direction {
        AdjustDirection::Up => RENDER_DISTANCE_STEP,
        AdjustDirection::Down => -RENDER_DISTANCE_STEP,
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
            for (idx, &row) in cat.rows().iter().enumerate() {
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
            MenuRow::Fullscreen,
        ] {
            let f = stepped_fraction(row, &defaults);
            assert!(
                (0.0..=1.0).contains(&f),
                "{row:?} fraction out of range: {f}"
            );
        }
    }
}
