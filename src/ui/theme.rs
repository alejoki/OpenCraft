//! Pure Modern Voxel design system: palette tokens, typography helpers, and
//! pixel-space quad builders.
//!
//! No GPU, no winit, no clock, no filesystem. Every builder appends [`Quad`]s
//! to a caller-owned `Vec<Quad>` or returns a small `Vec<Quad>` so the UI
//! stays immediate-mode and unit-testable on CPU alone.

use glyphon::Color;

use super::chest::ChestLayout;
use super::inventory::{
    hit_test as inventory_hit_test, target_rect as inventory_target_rect, InventoryLayout,
    InventoryMode,
};
use super::menu::Rect;
use super::palette::PaletteLayout;
use super::quad::Quad;

// ---------------------------------------------------------------------------
// Palette tokens (Modern Voxel: Obsidian Slate + Emerald + Amber + Crimson)
// ---------------------------------------------------------------------------

pub const SCRIM_DARK: [f32; 4] = [0.02, 0.03, 0.05, 0.48];
pub const SCRIM_DEATH: [f32; 4] = [0.16, 0.02, 0.03, 0.56];

pub const PANEL_SHADOW: [f32; 4] = [0.01, 0.015, 0.025, 0.65];
pub const PANEL_BG: [f32; 4] = [0.085, 0.105, 0.14, 0.93];
pub const PANEL_HEADER_BG: [f32; 4] = [0.115, 0.145, 0.195, 0.97];
pub const PANEL_BORDER_OUTER: [f32; 4] = [0.03, 0.04, 0.06, 0.98];
pub const PANEL_BORDER_LIGHT: [f32; 4] = [0.28, 0.34, 0.43, 0.92];
pub const PANEL_BORDER_DARK: [f32; 4] = [0.05, 0.065, 0.09, 0.95];
pub const PANEL_STUD: [f32; 4] = [0.36, 0.43, 0.54, 0.95];
pub const DIVIDER: [f32; 4] = [0.22, 0.27, 0.34, 0.85];

// Emerald (primary / active)
pub const EMERALD: [f32; 4] = [0.22, 0.82, 0.46, 1.0];
pub const EMERALD_DIM: [f32; 4] = [0.13, 0.44, 0.28, 0.96];
pub const EMERALD_HOVER: [f32; 4] = [0.17, 0.56, 0.35, 1.0];
pub const EMERALD_HIGHLIGHT: [f32; 4] = [0.42, 0.92, 0.60, 0.95];
pub const EMERALD_LEDGE: [f32; 4] = [0.06, 0.24, 0.15, 0.98];

// Amber (crafting / key capture / warnings)
pub const AMBER: [f32; 4] = [0.96, 0.72, 0.22, 1.0];
pub const AMBER_BG: [f32; 4] = [0.28, 0.22, 0.10, 0.95];
pub const AMBER_BORDER: [f32; 4] = [0.85, 0.64, 0.20, 0.95];

// Sky cyan (Creative / info badges)
pub const SKY_CYAN: [f32; 4] = [0.28, 0.76, 0.95, 1.0];
pub const SKY_CYAN_BG: [f32; 4] = [0.10, 0.24, 0.32, 0.95];

// Crimson (danger / delete / death)
pub const CRIMSON: [f32; 4] = [0.90, 0.28, 0.30, 1.0];
pub const CRIMSON_DIM: [f32; 4] = [0.28, 0.12, 0.14, 0.95];
pub const CRIMSON_HOVER: [f32; 4] = [0.46, 0.17, 0.19, 0.98];
pub const CRIMSON_HIGHLIGHT: [f32; 4] = [0.94, 0.44, 0.44, 0.90];
pub const CRIMSON_LEDGE: [f32; 4] = [0.16, 0.06, 0.07, 0.98];

// Buttons & interactive surfaces
pub const BTN_BG: [f32; 4] = [0.16, 0.19, 0.24, 0.96];
pub const BTN_HOVER: [f32; 4] = [0.22, 0.27, 0.34, 0.98];
pub const BTN_HIGHLIGHT: [f32; 4] = [0.32, 0.38, 0.47, 0.90];
pub const BTN_LEDGE: [f32; 4] = [0.09, 0.11, 0.14, 0.98];
pub const BTN_BORDER: [f32; 4] = [0.04, 0.05, 0.08, 0.98];
pub const BTN_SECONDARY_BG: [f32; 4] = [0.12, 0.145, 0.185, 0.94];
pub const BTN_SECONDARY_HOVER: [f32; 4] = [0.18, 0.215, 0.27, 0.98];

pub const INPUT_BG: [f32; 4] = [0.05, 0.065, 0.09, 0.98];
pub const INPUT_HOVER_BG: [f32; 4] = [0.07, 0.09, 0.125, 0.98];
pub const INPUT_BORDER: [f32; 4] = [0.24, 0.29, 0.37, 0.92];
pub const INPUT_INNER_SHADOW: [f32; 4] = [0.02, 0.025, 0.04, 0.95];

pub const TAB_BG: [f32; 4] = [0.11, 0.135, 0.175, 0.92];
pub const TAB_HOVER: [f32; 4] = [0.165, 0.20, 0.26, 0.96];
pub const TAB_ACTIVE_BG: [f32; 4] = [0.16, 0.22, 0.21, 0.98];

// Slots & HUD
pub const SLOT_BG: [f32; 4] = [0.14, 0.165, 0.21, 1.0];
pub const SLOT_GRID_BG: [f32; 4] = [0.12, 0.145, 0.185, 1.0];
pub const SLOT_RESULT_BG: [f32; 4] = [0.24, 0.20, 0.11, 1.0];
pub const SLOT_HOVER: [f32; 4] = [0.24, 0.30, 0.38, 1.0];
pub const SLOT_SELECTED: [f32; 4] = [0.34, 0.30, 0.14, 1.0];
pub const SLOT_BORDER_DARK: [f32; 4] = [0.05, 0.06, 0.09, 0.95];
pub const SLOT_BORDER_LIGHT: [f32; 4] = [0.28, 0.33, 0.41, 0.85];

pub const HOTBAR_BACKING_BG: [f32; 4] = [0.05, 0.065, 0.09, 0.78];
pub const HOTBAR_SLOT_BG: [f32; 4] = [0.12, 0.145, 0.185, 0.82];
pub const HOTBAR_SELECTED_BG: [f32; 4] = [0.16, 0.24, 0.22, 0.92];

pub const SLIDER_TRACK: [f32; 4] = [0.055, 0.07, 0.10, 0.98];
pub const SLIDER_FILL: [f32; 4] = [0.20, 0.72, 0.42, 0.96];
pub const SLIDER_TICK: [f32; 4] = [0.12, 0.15, 0.20, 0.75];
pub const SLIDER_THUMB: [f32; 4] = [0.85, 0.94, 0.89, 1.0];

pub const TOGGLE_OFF_BG: [f32; 4] = [0.10, 0.12, 0.16, 0.96];
pub const TOGGLE_ON_BG: [f32; 4] = [0.14, 0.46, 0.29, 0.98];
pub const TOGGLE_THUMB_OFF: [f32; 4] = [0.55, 0.61, 0.70, 1.0];
pub const TOGGLE_THUMB_ON: [f32; 4] = [0.86, 0.98, 0.90, 1.0];

pub const KEYCAP_BG: [f32; 4] = [0.15, 0.18, 0.23, 0.98];
pub const KEYCAP_HOVER_BG: [f32; 4] = [0.22, 0.27, 0.34, 1.0];
pub const KEYCAP_LEDGE: [f32; 4] = [0.07, 0.085, 0.115, 0.98];

pub const HUD_BG: [f32; 4] = [0.06, 0.075, 0.105, 0.80];
pub const TOOLTIP_BG: [f32; 4] = [0.055, 0.07, 0.10, 0.96];
pub const CALLOUT_BG: [f32; 4] = [0.075, 0.095, 0.13, 0.95];

// Typography colors
pub const TEXT_PRIMARY: Color = Color::rgba(240, 244, 248, 255);
pub const TEXT_SECONDARY: Color = Color::rgba(176, 188, 204, 255);
pub const TEXT_MUTED: Color = Color::rgba(116, 128, 146, 255);
pub const TEXT_ACCENT: Color = Color::rgba(92, 230, 142, 255);
pub const TEXT_AMBER: Color = Color::rgba(250, 198, 72, 255);
pub const TEXT_CYAN: Color = Color::rgba(102, 212, 250, 255);
pub const TEXT_DANGER: Color = Color::rgba(244, 112, 116, 255);
pub const TEXT_SHADOW: Color = Color::rgba(8, 12, 18, 220);

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Horizontal text alignment relative to [`UiLabel::anchor_x`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// One styled UI text item positioned in physical pixel space.
#[derive(Clone, Debug, PartialEq)]
pub struct UiLabel {
    pub text: String,
    pub anchor_x: f32,
    pub top: f32,
    pub align: TextAlign,
    pub color: Color,
    pub small: bool,
    pub shadow: bool,
}

/// Visual button emphasis tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Standard,
    Secondary,
    Danger,
    Active,
}

/// Accent stripe color for panels, callouts, and HUD pills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelAccent {
    Emerald,
    Amber,
    Crimson,
    Slate,
}

impl PanelAccent {
    pub const fn color(self) -> [f32; 4] {
        match self {
            PanelAccent::Emerald => EMERALD,
            PanelAccent::Amber => AMBER,
            PanelAccent::Crimson => CRIMSON,
            PanelAccent::Slate => PANEL_BORDER_LIGHT,
        }
    }
}

// ---------------------------------------------------------------------------
// Primitive helpers
// ---------------------------------------------------------------------------

fn valid_rect((x, y, w, h): Rect) -> Option<Rect> {
    if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        Some((x, y, w, h))
    } else {
        None
    }
}

pub fn push_quad(quads: &mut Vec<Quad>, rect: Rect, color: [f32; 4]) {
    if let Some((x, y, w, h)) = valid_rect(rect) {
        quads.push(Quad { x, y, w, h, color });
    }
}

/// Draws a stepped 4-edge border around `rect` (top/left use `light`,
/// bottom/right use `dark`).
pub fn push_border(
    quads: &mut Vec<Quad>,
    rect: Rect,
    thickness: f32,
    light: [f32; 4],
    dark: [f32; 4],
) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let t = thickness.max(0.0).min(w * 0.5).min(h * 0.5);
    if t <= 0.0 {
        return;
    }
    push_quad(quads, (x, y, w, t), light);
    push_quad(quads, (x, y + t, t, (h - t).max(0.0)), light);
    push_quad(quads, (x, y + h - t, w, t), dark);
    push_quad(quads, (x + w - t, y + t, t, (h - 2.0 * t).max(0.0)), dark);
}

/// Draws a Modern Voxel panel with drop shadow, 2px outer obsidian frame,
/// slate fill, optional header strip + 8x8 voxel emblem, inner bevels, and 4
/// corner voxel studs.
pub fn push_panel(quads: &mut Vec<Quad>, rect: Rect, header_h: f32, accent: PanelAccent) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };

    // Drop shadow
    push_quad(quads, (x + 5.0, y + 6.0, w, h), PANEL_SHADOW);

    // Outer 2px obsidian rim
    push_quad(
        quads,
        (x - 2.0, y - 2.0, w + 4.0, h + 4.0),
        PANEL_BORDER_OUTER,
    );

    // Main slate body
    push_quad(quads, (x, y, w, h), PANEL_BG);

    // Optional header bar
    let clamped_header = header_h.max(0.0).min(h);
    if clamped_header > 0.0 {
        push_quad(quads, (x, y, w, clamped_header), PANEL_HEADER_BG);
        push_quad(
            quads,
            (x + 2.0, y + clamped_header - 2.0, (w - 4.0).max(0.0), 2.0),
            accent.color(),
        );
        // Miniature 8x8 voxel emblem in header left
        if w > 36.0 && clamped_header >= 18.0 {
            let emblem_x = x + 14.0;
            let emblem_y = y + (clamped_header - 10.0) * 0.5;
            push_quad(quads, (emblem_x, emblem_y, 8.0, 8.0), accent.color());
            push_quad(
                quads,
                (emblem_x + 1.0, emblem_y + 1.0, 3.0, 3.0),
                [1.0, 1.0, 1.0, 0.35],
            );
        }
    }

    // Inner 2px stepped bevel
    push_border(
        quads,
        (x, y, w, h),
        2.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );

    // 4 corner 4x4 voxel studs
    if w >= 24.0 && h >= 24.0 {
        let stud = 4.0;
        let inset = 3.0;
        push_quad(quads, (x + inset, y + inset, stud, stud), PANEL_STUD);
        push_quad(
            quads,
            (x + w - inset - stud, y + inset, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            quads,
            (x + inset, y + h - inset - stud, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            quads,
            (x + w - inset - stud, y + h - inset - stud, stud, stud),
            PANEL_STUD,
        );
    }
}

/// Draws a beveled 3D voxel tile button with top highlight, bottom depth
/// ledge, and left accent bar when hovered or `Active`.
pub fn push_button(quads: &mut Vec<Quad>, rect: Rect, variant: ButtonVariant, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };

    let (fill, highlight, ledge, accent_bar) = match (variant, hovered) {
        (ButtonVariant::Primary, false) => (EMERALD_DIM, EMERALD_HIGHLIGHT, EMERALD_LEDGE, EMERALD),
        (ButtonVariant::Primary, true) => {
            (EMERALD_HOVER, EMERALD_HIGHLIGHT, EMERALD_LEDGE, EMERALD)
        }
        (ButtonVariant::Active, false) => (EMERALD_DIM, EMERALD_HIGHLIGHT, EMERALD_LEDGE, EMERALD),
        (ButtonVariant::Active, true) => (EMERALD_HOVER, EMERALD_HIGHLIGHT, EMERALD_LEDGE, EMERALD),
        (ButtonVariant::Danger, false) => (CRIMSON_DIM, CRIMSON_HIGHLIGHT, CRIMSON_LEDGE, CRIMSON),
        (ButtonVariant::Danger, true) => (CRIMSON_HOVER, CRIMSON_HIGHLIGHT, CRIMSON_LEDGE, CRIMSON),
        (ButtonVariant::Secondary, false) => (BTN_SECONDARY_BG, BTN_HIGHLIGHT, BTN_LEDGE, EMERALD),
        (ButtonVariant::Secondary, true) => {
            (BTN_SECONDARY_HOVER, BTN_HIGHLIGHT, BTN_LEDGE, EMERALD)
        }
        (ButtonVariant::Standard, false) => (BTN_BG, BTN_HIGHLIGHT, BTN_LEDGE, EMERALD),
        (ButtonVariant::Standard, true) => (BTN_HOVER, BTN_HIGHLIGHT, BTN_LEDGE, EMERALD),
    };

    // Outer 1px rim
    push_quad(quads, (x, y, w, h), BTN_BORDER);

    // Interior
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), fill);

    // 2px top highlight & 3px bottom depth ledge
    if ih > 6.0 {
        push_quad(quads, (ix, iy, iw, 2.0), highlight);
        push_quad(quads, (ix, iy + ih - 3.0, iw, 3.0), ledge);
    }

    // Side highlight when hovered or Active
    if (hovered || matches!(variant, ButtonVariant::Active)) && iw > 6.0 {
        push_quad(quads, (ix, iy, 4.0, ih), accent_bar);
    }
}

/// Draws a voxel category tab with a 3px emerald indicator along the bottom
/// when active.
pub fn push_tab(quads: &mut Vec<Quad>, rect: Rect, active: bool, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let fill = if active {
        TAB_ACTIVE_BG
    } else if hovered {
        TAB_HOVER
    } else {
        TAB_BG
    };
    push_quad(quads, (x, y, w, h), BTN_BORDER);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), fill);
    if active {
        push_quad(quads, (ix, iy, iw, 2.0), EMERALD_HIGHLIGHT);
        push_quad(quads, (ix, iy + ih - 3.0, iw, 3.0), EMERALD);
    } else if hovered {
        push_quad(quads, (ix, iy, iw, 2.0), BTN_HIGHLIGHT);
        push_quad(quads, (ix, iy + ih - 2.0, iw, 2.0), PANEL_BORDER_LIGHT);
    } else {
        push_quad(quads, (ix, iy + ih - 2.0, iw, 2.0), PANEL_BORDER_DARK);
    }
}

/// Draws a recessed voxel value pill for discrete `< Value >` cycle controls.
pub fn push_cycle_pill(quads: &mut Vec<Quad>, rect: Rect, enabled: bool, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let border = if !enabled {
        BTN_BORDER
    } else if hovered {
        PANEL_BORDER_LIGHT
    } else {
        INPUT_BORDER
    };
    push_quad(quads, (x, y, w, h), border);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    let fill = if !enabled {
        TOGGLE_OFF_BG
    } else if hovered {
        INPUT_HOVER_BG
    } else {
        INPUT_BG
    };
    push_quad(quads, (ix, iy, iw, ih), fill);
    if ih > 4.0 && iw > 4.0 {
        push_quad(quads, (ix, iy, iw, 2.0), INPUT_INNER_SHADOW);
        if enabled {
            push_quad(
                quads,
                (ix, iy + ih - 2.0, iw, 2.0),
                if hovered { EMERALD } else { EMERALD_DIM },
            );
        }
    }
}

/// Draws a recessed voxel text-input field.
pub fn push_input_field(quads: &mut Vec<Quad>, rect: Rect, focused: bool, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let border = if focused {
        EMERALD
    } else if hovered {
        PANEL_BORDER_LIGHT
    } else {
        INPUT_BORDER
    };
    push_quad(quads, (x, y, w, h), border);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(
        quads,
        (ix, iy, iw, ih),
        if hovered && !focused {
            INPUT_HOVER_BG
        } else {
            INPUT_BG
        },
    );
    // Inner top/left trough shadow
    if ih > 4.0 && iw > 4.0 {
        push_quad(quads, (ix, iy, iw, 2.0), INPUT_INNER_SHADOW);
        push_quad(quads, (ix, iy, 2.0, ih), INPUT_INNER_SHADOW);
    }
    if focused && iw > 6.0 {
        push_quad(quads, (ix, iy, 4.0, ih), EMERALD);
    }
}

/// Draws a segmented voxel slider track with fill bar and thumb.
pub fn push_slider(quads: &mut Vec<Quad>, rect: Rect, fraction: f32, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let frac = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };

    push_quad(
        quads,
        (x, y, w, h),
        if hovered {
            PANEL_BORDER_LIGHT
        } else {
            BTN_BORDER
        },
    );
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), SLIDER_TRACK);

    let fill_w = iw * frac;
    if fill_w > 0.0 {
        push_quad(
            quads,
            (ix, iy, fill_w, ih),
            if hovered { EMERALD } else { SLIDER_FILL },
        );
        if ih >= 4.0 {
            push_quad(quads, (ix, iy, fill_w, 2.0), EMERALD_HIGHLIGHT);
        }
    }

    // Subtle voxel segment dividers at 25%, 50%, 75%
    if iw >= 32.0 {
        for q in [0.25_f32, 0.5, 0.75] {
            let tick_x = ix + iw * q;
            push_quad(
                quads,
                (tick_x, iy + 2.0, 1.0, (ih - 4.0).max(0.0)),
                SLIDER_TICK,
            );
        }
    }

    // 4px voxel thumb
    let thumb_w = 5.0_f32.min(iw);
    let thumb_x = (ix + fill_w - thumb_w * 0.5).clamp(ix, (ix + iw - thumb_w).max(ix));
    push_quad(
        quads,
        (thumb_x, y - 1.0, thumb_w, h + 2.0),
        if hovered {
            [1.0, 1.0, 1.0, 1.0]
        } else {
            SLIDER_THUMB
        },
    );
}

/// Draws a voxel toggle switch pill (ON / OFF).
pub fn push_toggle_pill(quads: &mut Vec<Quad>, rect: Rect, on: bool, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let border = if hovered {
        PANEL_BORDER_LIGHT
    } else if on {
        EMERALD_HIGHLIGHT
    } else {
        BTN_BORDER
    };
    push_quad(quads, (x, y, w, h), border);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(
        quads,
        (ix, iy, iw, ih),
        if on { TOGGLE_ON_BG } else { TOGGLE_OFF_BG },
    );

    let thumb_size = (ih - 4.0).max(4.0).min(iw * 0.5);
    let thumb_y = iy + (ih - thumb_size) * 0.5;
    let thumb_x = if on {
        (ix + iw - thumb_size - 2.0).max(ix + 2.0)
    } else {
        ix + 2.0
    };
    push_quad(
        quads,
        (thumb_x, thumb_y, thumb_size, thumb_size),
        if on {
            TOGGLE_THUMB_ON
        } else {
            TOGGLE_THUMB_OFF
        },
    );
}

/// Draws a beveled voxel keycap badge for keybinds.
pub fn push_keycap(quads: &mut Vec<Quad>, rect: Rect, awaiting: bool, hovered: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let border = if awaiting {
        AMBER
    } else if hovered {
        EMERALD
    } else {
        BTN_BORDER
    };
    let fill = if awaiting {
        AMBER_BG
    } else if hovered {
        KEYCAP_HOVER_BG
    } else {
        KEYCAP_BG
    };
    push_quad(quads, (x, y, w, h), border);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), fill);
    if ih > 5.0 {
        push_quad(
            quads,
            (ix, iy, iw, 2.0),
            if awaiting { AMBER } else { BTN_HIGHLIGHT },
        );
        push_quad(quads, (ix, iy + ih - 3.0, iw, 3.0), KEYCAP_LEDGE);
    }
}

/// Draws a recessed voxel checkbox.
pub fn push_checkbox(quads: &mut Vec<Quad>, rect: Rect, checked: bool, missing: bool) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let border = if missing {
        CRIMSON
    } else if checked {
        EMERALD
    } else {
        INPUT_BORDER
    };
    push_quad(quads, (x, y, w, h), border);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), INPUT_BG);
    if checked && iw >= 6.0 && ih >= 6.0 {
        let pad = 3.0;
        push_quad(
            quads,
            (
                ix + pad,
                iy + pad,
                (iw - 2.0 * pad).max(2.0),
                (ih - 2.0 * pad).max(2.0),
            ),
            if missing { CRIMSON } else { EMERALD },
        );
    }
}

/// Draws a callout/hint/warning strip with a 3px left accent bar.
pub fn push_callout_banner(quads: &mut Vec<Quad>, rect: Rect, accent: PanelAccent) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let bg = match accent {
        PanelAccent::Crimson => CRIMSON_DIM,
        PanelAccent::Amber => AMBER_BG,
        _ => CALLOUT_BG,
    };
    push_quad(quads, (x, y, w, h), PANEL_BORDER_OUTER);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), bg);
    push_quad(quads, (ix, iy, 3.0_f32.min(iw), ih), accent.color());
}

/// Draws a sleek HUD pill (stats overlay, creator overlay, gameplay notices).
pub fn push_hud_pill(quads: &mut Vec<Quad>, rect: Rect, accent: PanelAccent) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    push_quad(quads, (x, y, w, h), PANEL_BORDER_OUTER);
    let ix = x + 1.0;
    let iy = y + 1.0;
    let iw = (w - 2.0).max(0.0);
    let ih = (h - 2.0).max(0.0);
    push_quad(quads, (ix, iy, iw, ih), HUD_BG);
    push_quad(quads, (ix, iy, 3.0_f32.min(iw), ih), accent.color());
}

/// Draws the alpha-faded bordered voxel pill behind the transient selected
/// item name above the hotbar.
pub fn push_selected_name_pill(quads: &mut Vec<Quad>, rect: Rect, alpha: f32) {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return;
    };
    let a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if a <= 0.0 {
        return;
    }
    push_quad(quads, (x, y, w, h), [0.03, 0.04, 0.06, 0.85 * a]);
    push_quad(
        quads,
        (x + 1.0, y + 1.0, (w - 2.0).max(0.0), (h - 2.0).max(0.0)),
        [0.08, 0.10, 0.14, 0.78 * a],
    );
    push_quad(
        quads,
        (x + 1.0, y + h - 2.0, (w - 2.0).max(0.0), 1.0),
        [EMERALD[0], EMERALD[1], EMERALD[2], 0.75 * a],
    );
}

/// Draws a miniature 3-voxel block cluster and stepped rule under the
/// `"OpenCraft"` vista title.
pub fn push_voxel_title_decorations(quads: &mut Vec<Quad>, center_x: f32, rule_y: f32) {
    if !center_x.is_finite() || !rule_y.is_finite() {
        return;
    }
    let rule_w = 240.0;
    push_quad(
        quads,
        (center_x - rule_w * 0.5, rule_y, rule_w, 2.0),
        [0.24, 0.30, 0.38, 0.85],
    );
    push_quad(quads, (center_x - 44.0, rule_y, 88.0, 2.0), EMERALD);
    // 3 small voxel blocks centered on the rule
    push_quad(quads, (center_x - 16.0, rule_y - 3.0, 7.0, 7.0), EMERALD);
    push_quad(quads, (center_x - 3.5, rule_y - 4.0, 8.0, 8.0), AMBER);
    push_quad(quads, (center_x + 10.0, rule_y - 3.0, 7.0, 7.0), SKY_CYAN);
}

/// Builds a framed voxel tooltip stack for `rect`.
pub fn tooltip_frame_quads(rect: Rect) -> Vec<Quad> {
    let Some((x, y, w, h)) = valid_rect(rect) else {
        return Vec::new();
    };
    let mut quads = Vec::with_capacity(8);
    push_quad(&mut quads, (x + 3.0, y + 4.0, w, h), PANEL_SHADOW);
    push_quad(
        &mut quads,
        (x - 1.0, y - 1.0, w + 2.0, h + 2.0),
        PANEL_BORDER_OUTER,
    );
    push_quad(&mut quads, (x, y, w, h), TOOLTIP_BG);
    push_border(
        &mut quads,
        (x, y, w, h),
        1.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );
    push_quad(
        &mut quads,
        (x + 1.0, y + 1.0, (w - 2.0).max(0.0), 2.0),
        EMERALD,
    );
    quads
}

/// Builds the recessed voxel backing bar and per-slot bevels for the HUD hotbar.
pub fn hotbar_backing_quads(rects: &[Rect], selected_slot: usize) -> Vec<Quad> {
    if rects.is_empty() {
        return Vec::new();
    }
    let first = rects[0];
    let last = rects[rects.len() - 1];
    let bar_x = first.0 - 6.0;
    let bar_y = first.1 - 5.0;
    let bar_w = (last.0 + last.2 - first.0) + 12.0;
    let bar_h = first.3 + 10.0;

    let mut quads = Vec::with_capacity(6 + rects.len() * 6);
    push_quad(
        &mut quads,
        (bar_x - 1.0, bar_y - 1.0, bar_w + 2.0, bar_h + 2.0),
        PANEL_BORDER_OUTER,
    );
    push_quad(&mut quads, (bar_x, bar_y, bar_w, bar_h), HOTBAR_BACKING_BG);
    push_border(
        &mut quads,
        (bar_x, bar_y, bar_w, bar_h),
        1.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );

    for (index, rect) in rects.iter().enumerate() {
        let selected = index == selected_slot;
        let fill = if selected {
            HOTBAR_SELECTED_BG
        } else {
            HOTBAR_SLOT_BG
        };
        push_quad(&mut quads, *rect, fill);
        if selected {
            push_border(&mut quads, *rect, 2.0, EMERALD_HIGHLIGHT, EMERALD);
        } else {
            push_border(&mut quads, *rect, 1.0, SLOT_BORDER_DARK, SLOT_BORDER_LIGHT);
        }
    }
    quads
}

/// Outer 1px frame behind a crosshair action progress bar.
pub fn progress_bar_frame_quad(bar: &[Quad; 2]) -> Quad {
    let bg = bar[0];
    Quad {
        x: bg.x - 1.0,
        y: bg.y - 1.0,
        w: bg.w + 2.0,
        h: bg.h + 2.0,
        color: PANEL_BORDER_OUTER,
    }
}

// ---------------------------------------------------------------------------
// Additive panel chrome for Inventory / Chest / Palette
// (keeps pure `screen_quads` counts pinned for `ui_demo`)
// ---------------------------------------------------------------------------

fn push_slot_bevel(quads: &mut Vec<Quad>, rect: Rect, is_result: bool) {
    if is_result {
        push_border(quads, rect, 1.0, AMBER_BORDER, SLOT_BORDER_DARK);
    } else {
        push_border(quads, rect, 1.0, SLOT_BORDER_DARK, SLOT_BORDER_LIGHT);
    }
}

/// Returns `(behind_panel_quads, over_slots_quads)` for the inventory screen.
pub fn inventory_chrome_quads(
    mode: InventoryMode,
    layout: &InventoryLayout,
    cursor: Option<(f32, f32)>,
) -> (Vec<Quad>, Vec<Quad>) {
    if !mode.is_open() {
        return (Vec::new(), Vec::new());
    }
    let mut behind = Vec::new();
    let (px, py, pw, ph) = layout.panel;
    push_quad(&mut behind, (px + 5.0, py + 6.0, pw, ph), PANEL_SHADOW);
    push_quad(
        &mut behind,
        (px - 2.0, py - 2.0, pw + 4.0, ph + 4.0),
        PANEL_BORDER_OUTER,
    );

    let mut over = Vec::new();
    push_border(
        &mut over,
        layout.panel,
        2.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );
    // Corner studs
    if pw >= 24.0 && ph >= 24.0 {
        let stud = 4.0;
        let inset = 3.0;
        push_quad(&mut over, (px + inset, py + inset, stud, stud), PANEL_STUD);
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + inset, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + inset, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
    }
    // Header accent rule
    let header_y = py + (38.0_f32).min(ph * 0.14);
    push_quad(
        &mut over,
        (px + 12.0, header_y, (pw - 24.0).max(0.0), 2.0),
        EMERALD,
    );

    for rect in &layout.slots {
        push_slot_bevel(&mut over, *rect, false);
    }
    for rect in &layout.player_grid {
        push_slot_bevel(&mut over, *rect, false);
    }
    push_slot_bevel(&mut over, layout.player_result, true);
    if mode == InventoryMode::Table {
        for rect in &layout.table_grid {
            push_slot_bevel(&mut over, *rect, false);
        }
        push_slot_bevel(&mut over, layout.table_result, true);
    }

    if let Some(cursor) = cursor {
        if let Some(target) = inventory_hit_test(mode, layout, cursor) {
            if let Some(rect) = inventory_target_rect(mode, layout, target) {
                push_border(&mut over, rect, 2.0, EMERALD_HIGHLIGHT, EMERALD);
            }
        }
    }

    (behind, over)
}

/// Returns `(behind_panel_quads, over_slots_quads)` for the chest screen.
pub fn chest_chrome_quads(
    layout: &ChestLayout,
    cursor: Option<(f32, f32)>,
) -> (Vec<Quad>, Vec<Quad>) {
    let mut behind = Vec::new();
    let (px, py, pw, ph) = layout.panel;
    push_quad(&mut behind, (px + 5.0, py + 6.0, pw, ph), PANEL_SHADOW);
    push_quad(
        &mut behind,
        (px - 2.0, py - 2.0, pw + 4.0, ph + 4.0),
        PANEL_BORDER_OUTER,
    );

    let mut over = Vec::new();
    push_border(
        &mut over,
        layout.panel,
        2.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );
    if pw >= 24.0 && ph >= 24.0 {
        let stud = 4.0;
        let inset = 3.0;
        push_quad(&mut over, (px + inset, py + inset, stud, stud), PANEL_STUD);
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + inset, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + inset, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
    }
    let header_y = py + (38.0_f32).min(ph * 0.14);
    push_quad(
        &mut over,
        (px + 12.0, header_y, (pw - 24.0).max(0.0), 2.0),
        AMBER,
    );

    for rect in &layout.chest_slots {
        push_slot_bevel(&mut over, *rect, false);
    }
    for rect in &layout.inventory_slots {
        push_slot_bevel(&mut over, *rect, false);
    }

    if let Some((cx, cy)) = cursor {
        let hovered = layout
            .chest_slots
            .iter()
            .chain(layout.inventory_slots.iter())
            .find(|&&(x, y, w, h)| cx >= x && cx < x + w && cy >= y && cy < y + h);
        if let Some(&rect) = hovered {
            push_border(&mut over, rect, 2.0, AMBER, AMBER_BORDER);
        }
    }

    (behind, over)
}

/// Returns `(behind_panel_quads, over_slots_quads)` for the creative palette.
pub fn palette_chrome_quads(
    layout: &PaletteLayout,
    cursor: Option<(f32, f32)>,
) -> (Vec<Quad>, Vec<Quad>) {
    let mut behind = Vec::new();
    let (px, py, pw, ph) = layout.panel;
    push_quad(&mut behind, (px + 5.0, py + 6.0, pw, ph), PANEL_SHADOW);
    push_quad(
        &mut behind,
        (px - 2.0, py - 2.0, pw + 4.0, ph + 4.0),
        PANEL_BORDER_OUTER,
    );

    let mut over = Vec::new();
    push_border(
        &mut over,
        layout.panel,
        2.0,
        PANEL_BORDER_LIGHT,
        PANEL_BORDER_DARK,
    );
    if pw >= 24.0 && ph >= 24.0 {
        let stud = 4.0;
        let inset = 3.0;
        push_quad(&mut over, (px + inset, py + inset, stud, stud), PANEL_STUD);
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + inset, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + inset, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
        push_quad(
            &mut over,
            (px + pw - inset - stud, py + ph - inset - stud, stud, stud),
            PANEL_STUD,
        );
    }
    let header_y = py + (38.0_f32).min(ph * 0.14);
    push_quad(
        &mut over,
        (px + 12.0, header_y, (pw - 24.0).max(0.0), 2.0),
        SKY_CYAN,
    );

    // Search input border + bottom focus rule
    push_border(
        &mut over,
        layout.search,
        1.0,
        INPUT_INNER_SHADOW,
        INPUT_BORDER,
    );
    push_quad(
        &mut over,
        (
            layout.search.0,
            layout.search.1 + layout.search.3 - 2.0,
            layout.search.2,
            2.0,
        ),
        SKY_CYAN,
    );

    for rect in &layout.slots {
        push_slot_bevel(&mut over, *rect, false);
    }

    if let Some((cx, cy)) = cursor {
        if let Some(&rect) = layout
            .slots
            .iter()
            .find(|&&(x, y, w, h)| cx >= x && cx < x + w && cy >= y && cy < y + h)
        {
            push_border(&mut over, rect, 2.0, SKY_CYAN, EMERALD);
        }
    }

    (behind, over)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{chest, inventory, palette};

    fn assert_quads_valid(quads: &[Quad]) {
        for (i, q) in quads.iter().enumerate() {
            assert!(
                q.x.is_finite() && q.y.is_finite() && q.w.is_finite() && q.h.is_finite(),
                "quad {i} has non-finite geometry: {q:?}"
            );
            assert!(q.w > 0.0 && q.h > 0.0, "quad {i} non-positive size: {q:?}");
            for (c_idx, ch) in q.color.iter().enumerate() {
                assert!(
                    ch.is_finite() && (0.0..=1.0).contains(ch),
                    "quad {i} channel {c_idx} out of [0,1]: {ch}"
                );
            }
        }
    }

    #[test]
    fn panel_and_controls_emit_finite_valid_quads() {
        let mut quads = Vec::new();
        push_panel(
            &mut quads,
            (100.0, 80.0, 400.0, 300.0),
            40.0,
            PanelAccent::Emerald,
        );
        push_button(
            &mut quads,
            (120.0, 140.0, 360.0, 36.0),
            ButtonVariant::Primary,
            true,
        );
        push_tab(&mut quads, (120.0, 190.0, 90.0, 30.0), true, false);
        push_cycle_pill(&mut quads, (220.0, 190.0, 138.0, 26.0), true, true);
        push_cycle_pill(&mut quads, (220.0, 220.0, 138.0, 26.0), false, false);
        push_input_field(&mut quads, (120.0, 230.0, 360.0, 34.0), true, false);
        push_slider(&mut quads, (120.0, 275.0, 160.0, 14.0), 0.5, true);
        push_toggle_pill(&mut quads, (300.0, 275.0, 44.0, 22.0), true, false);
        push_keycap(&mut quads, (360.0, 275.0, 80.0, 26.0), true, false);
        push_checkbox(&mut quads, (120.0, 310.0, 20.0, 20.0), true, false);
        push_callout_banner(&mut quads, (120.0, 340.0, 360.0, 26.0), PanelAccent::Amber);
        push_hud_pill(&mut quads, (10.0, 10.0, 220.0, 30.0), PanelAccent::Emerald);
        push_selected_name_pill(&mut quads, (400.0, 620.0, 300.0, 20.0), 0.75);
        push_voxel_title_decorations(&mut quads, 640.0, 66.0);
        assert!(!quads.is_empty());
        assert_quads_valid(&quads);
    }

    #[test]
    fn degenerate_rects_emit_nothing_or_stay_finite() {
        let mut quads = Vec::new();
        for bad in [
            (0.0, 0.0, 0.0, 0.0),
            (10.0, 10.0, -5.0, 20.0),
            (f32::NAN, 0.0, 10.0, 10.0),
        ] {
            push_panel(&mut quads, bad, 40.0, PanelAccent::Slate);
            push_button(&mut quads, bad, ButtonVariant::Standard, false);
            push_cycle_pill(&mut quads, bad, true, false);
            push_slider(&mut quads, bad, f32::NAN, false);
            push_toggle_pill(&mut quads, bad, false, false);
            push_keycap(&mut quads, bad, false, false);
            push_checkbox(&mut quads, bad, true, false);
            push_callout_banner(&mut quads, bad, PanelAccent::Crimson);
            push_hud_pill(&mut quads, bad, PanelAccent::Amber);
            assert!(tooltip_frame_quads(bad).is_empty());
        }
        assert!(quads.is_empty());
        assert!(hotbar_backing_quads(&[], 0).is_empty());
    }

    #[test]
    fn tooltip_hotbar_and_chrome_builders_produce_framed_layers() {
        let tooltip = tooltip_frame_quads((50.0, 50.0, 120.0, 40.0));
        assert!(tooltip.len() >= 5);
        assert_quads_valid(&tooltip);

        let hb_rects = super::super::hud::hotbar_slot_rects(1280, 720);
        let hb = hotbar_backing_quads(&hb_rects, 3);
        assert!(hb.len() > hb_rects.len());
        assert_quads_valid(&hb);

        let inv_layout = inventory::layout(1280, 720, InventoryMode::Table);
        let (inv_behind, inv_over) = inventory_chrome_quads(
            InventoryMode::Table,
            &inv_layout,
            Some((inv_layout.slots[0].0 + 4.0, inv_layout.slots[0].1 + 4.0)),
        );
        assert!(!inv_behind.is_empty() && !inv_over.is_empty());
        assert_quads_valid(&inv_behind);
        assert_quads_valid(&inv_over);

        let chest_layout = chest::layout(1280, 720);
        let (c_behind, c_over) = chest_chrome_quads(&chest_layout, None);
        assert!(!c_behind.is_empty() && !c_over.is_empty());
        assert_quads_valid(&c_behind);
        assert_quads_valid(&c_over);

        let pal_layout = palette::layout(1280, 720);
        let (p_behind, p_over) = palette_chrome_quads(&pal_layout, None);
        assert!(!p_behind.is_empty() && !p_over.is_empty());
        assert_quads_valid(&p_behind);
        assert_quads_valid(&p_over);
    }
}
