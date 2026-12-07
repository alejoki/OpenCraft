//! Pure styled view builders for every non-Playing menu screen.
//!
//! Converts screen state, settings, and surface dimensions into [`Quad`]s and
//! [`UiLabel`]s using [`super::theme`] primitives and the hit-test geometry in
//! [`super::menu`], [`super::screens`], and [`super::packs`]. No GPU, no
//! window, no clock, no filesystem.

use crate::player::combat::DamageCause;
use crate::settings::keybind::key_to_string;
use crate::settings::{
    AntiAliasing, BloomQuality, GraphicsPreset, Resolution, Settings, ShadowQuality,
    TextureFiltering, TonemapMode, UpscalingMode, VignetteQuality, VolumetricQuality,
    WaterReflections, WeatherDetail, WindowMode,
};
use crate::ui::menu::{
    self, GraphicsSubTab, MenuRow, Rect, SettingsCategory, SettingsMenu, SettingsTarget,
    SETTINGS_HEADER_HEIGHT,
};
use crate::ui::packs::{
    self, hovered_pack_target, pack_back_rect, pack_down_rect, pack_panel_rect, pack_row_rect,
    pack_up_rect, PackRow, PackTarget, PACK_HEADER_HEIGHT,
};
use crate::ui::quad::Quad;
use crate::ui::screens::{
    death_cause_line, death_cause_rect, death_panel_rect, death_row_rect, delete_prompt_line,
    format_modified_secs, hovered_death_row, hovered_load_target_scrolled, hovered_main_menu_row,
    hovered_new_game_target, hovered_pause_row, load_back_rect, load_cancel_rect,
    load_confirm_rect, load_delete_rect, load_panel_rect, load_play_rect, load_row_rect,
    main_menu_panel_rect, main_menu_row_rect, new_game_panel_rect, new_game_row_rect,
    pause_panel_rect, pause_row_rect, DeathRow, FocusField, LoadScreen, LoadTarget, MainMenuRow,
    NewGameScreen, NewGameTarget, PauseRow, DEATH_ROWS, LOAD_MAX_VISIBLE, MAIN_MENU_ROWS,
    NEW_GAME_ROWS, PAUSE_ROWS, SCREEN_HEADER_HEIGHT,
};
use crate::ui::theme::{
    self, push_button, push_callout_banner, push_checkbox, push_cycle_pill, push_input_field,
    push_keycap, push_panel, push_quad, push_slider, push_tab, push_toggle_pill, ButtonVariant,
    PanelAccent, TextAlign, UiLabel, AMBER_BG, BTN_BG, BTN_BORDER, BTN_SECONDARY_BG, EMERALD,
    EMERALD_DIM, PANEL_BORDER_LIGHT, SCRIM_DARK, SCRIM_DEATH, SKY_CYAN_BG, TEXT_ACCENT, TEXT_AMBER,
    TEXT_CYAN, TEXT_DANGER, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::ui::LINE_HEIGHT;
use crate::world::catalog::RowStatus;

/// Hard capacity for standard-size menu labels per frame.
pub const MAX_MENU_LABELS: usize = 64;
/// Hard capacity for compact/small menu labels per frame.
pub const MAX_MENU_SMALL_LABELS: usize = 48;

const SMALL_LINE_HEIGHT: f32 = 18.0;

/// Derived visual frame for one non-Playing menu screen.
#[derive(Clone, Debug, Default)]
pub struct MenuFrame {
    pub quads: Vec<Quad>,
    pub labels: Vec<UiLabel>,
}

#[allow(clippy::too_many_arguments)]
fn push_label(
    labels: &mut Vec<UiLabel>,
    text: impl Into<String>,
    anchor_x: f32,
    top: f32,
    align: TextAlign,
    color: glyphon::Color,
    small: bool,
    shadow: bool,
) {
    labels.push(UiLabel {
        text: text.into(),
        anchor_x,
        top,
        align,
        color,
        small,
        shadow,
    });
}

fn centered_y(rect: Rect, small: bool) -> f32 {
    let lh = if small {
        SMALL_LINE_HEIGHT
    } else {
        LINE_HEIGHT
    };
    rect.1 + ((rect.3 - lh) * 0.5).max(0.0)
}

fn header_label_pos(panel: Rect, header_h: f32) -> (f32, f32) {
    (
        panel.0 + 30.0,
        panel.1 + ((header_h - LINE_HEIGHT) * 0.5).max(0.0),
    )
}

fn push_below_panel_banner(frame: &mut MenuFrame, panel: Rect, message: &str, accent: PanelAccent) {
    let banner_rect = (panel.0, panel.1 + panel.3 + 10.0, panel.2, 30.0);
    push_callout_banner(&mut frame.quads, banner_rect, accent);
    let color = match accent {
        PanelAccent::Crimson => TEXT_DANGER,
        PanelAccent::Amber => TEXT_AMBER,
        _ => TEXT_PRIMARY,
    };
    push_label(
        &mut frame.labels,
        message,
        banner_rect.0 + 14.0,
        centered_y(banner_rect, true),
        TextAlign::Left,
        color,
        true,
        true,
    );
}

fn insert_caret(value: &str, cursor: usize) -> String {
    let mut out = String::with_capacity(value.len() + 1);
    for (index, character) in value.chars().enumerate() {
        if index == cursor {
            out.push('|');
        }
        out.push(character);
    }
    if cursor >= value.chars().count() {
        out.push('|');
    }
    out
}

fn on_off(value: bool) -> &'static str {
    if value {
        "ON"
    } else {
        "OFF"
    }
}

// ---------------------------------------------------------------------------
// Main Menu
// ---------------------------------------------------------------------------

pub fn build_main_menu_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    message: Option<&str>,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    let panel = main_menu_panel_rect(surface_w, surface_h);
    push_panel(&mut frame.quads, panel, 0.0, PanelAccent::Emerald);

    let hovered = cursor.and_then(|c| hovered_main_menu_row(c, surface_w, surface_h));
    for (index, &row) in MAIN_MENU_ROWS.iter().enumerate() {
        let Some(rect) = main_menu_row_rect(surface_w, surface_h, index) else {
            continue;
        };
        let is_hovered = hovered == Some(row);
        let variant = match row {
            MainMenuRow::NewGame => ButtonVariant::Primary,
            MainMenuRow::LoadGame | MainMenuRow::Settings => ButtonVariant::Standard,
            MainMenuRow::EditBackground => ButtonVariant::Secondary,
            MainMenuRow::ExitGame => ButtonVariant::Danger,
        };
        push_button(&mut frame.quads, rect, variant, is_hovered);
        let text_color = match (row, is_hovered) {
            (MainMenuRow::ExitGame, false) => TEXT_DANGER,
            _ => TEXT_PRIMARY,
        };
        push_label(
            &mut frame.labels,
            row.label(),
            rect.0 + rect.2 * 0.5,
            centered_y(rect, false),
            TextAlign::Center,
            text_color,
            false,
            true,
        );
    }

    if let Some(msg) = message.filter(|m| !m.is_empty()) {
        push_below_panel_banner(&mut frame, panel, msg, PanelAccent::Amber);
    }
    frame
}

// ---------------------------------------------------------------------------
// Pause Screen
// ---------------------------------------------------------------------------

pub fn build_pause_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    message: Option<&str>,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DARK,
    );

    let panel = pause_panel_rect(surface_w, surface_h);
    push_panel(
        &mut frame.quads,
        panel,
        SCREEN_HEADER_HEIGHT,
        PanelAccent::Emerald,
    );
    let (hx, hy) = header_label_pos(panel, SCREEN_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "PAUSED",
        hx,
        hy,
        TextAlign::Left,
        TEXT_PRIMARY,
        false,
        true,
    );

    let hovered = cursor.and_then(|c| hovered_pause_row(c, surface_w, surface_h));
    for (index, &row) in PAUSE_ROWS.iter().enumerate() {
        let Some(rect) = pause_row_rect(surface_w, surface_h, index) else {
            continue;
        };
        let is_hovered = hovered == Some(row);
        let variant = match row {
            PauseRow::Resume => ButtonVariant::Primary,
            PauseRow::Settings => ButtonVariant::Standard,
            PauseRow::SaveAndQuit => ButtonVariant::Danger,
        };
        push_button(&mut frame.quads, rect, variant, is_hovered);
        push_label(
            &mut frame.labels,
            row.label(),
            rect.0 + rect.2 * 0.5,
            centered_y(rect, false),
            TextAlign::Center,
            if row == PauseRow::SaveAndQuit && !is_hovered {
                TEXT_DANGER
            } else {
                TEXT_PRIMARY
            },
            false,
            true,
        );
    }

    if let Some(msg) = message.filter(|m| !m.is_empty()) {
        push_below_panel_banner(&mut frame, panel, msg, PanelAccent::Amber);
    }
    frame
}

// ---------------------------------------------------------------------------
// Death Screen
// ---------------------------------------------------------------------------

pub fn build_death_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    cause: Option<DamageCause>,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DEATH,
    );

    let panel = death_panel_rect(surface_w, surface_h);
    push_panel(
        &mut frame.quads,
        panel,
        SCREEN_HEADER_HEIGHT,
        PanelAccent::Crimson,
    );
    let (hx, hy) = header_label_pos(panel, SCREEN_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "YOU DIED",
        hx,
        hy,
        TextAlign::Left,
        TEXT_DANGER,
        false,
        true,
    );

    let cause_rect = death_cause_rect(surface_w);
    push_callout_banner(&mut frame.quads, cause_rect, PanelAccent::Crimson);
    push_label(
        &mut frame.labels,
        death_cause_line(cause),
        cause_rect.0 + cause_rect.2 * 0.5,
        centered_y(cause_rect, false),
        TextAlign::Center,
        TEXT_PRIMARY,
        false,
        true,
    );

    let hovered = cursor.and_then(|c| hovered_death_row(c, surface_w, surface_h));
    for (index, &row) in DEATH_ROWS.iter().enumerate() {
        let Some(rect) = death_row_rect(surface_w, surface_h, index) else {
            continue;
        };
        let is_hovered = hovered == Some(row);
        let variant = match row {
            DeathRow::Respawn => ButtonVariant::Primary,
            DeathRow::Quit => ButtonVariant::Danger,
        };
        push_button(&mut frame.quads, rect, variant, is_hovered);
        push_label(
            &mut frame.labels,
            row.label(),
            rect.0 + rect.2 * 0.5,
            centered_y(rect, false),
            TextAlign::Center,
            if row == DeathRow::Quit && !is_hovered {
                TEXT_DANGER
            } else {
                TEXT_PRIMARY
            },
            false,
            true,
        );
    }

    frame
}

// ---------------------------------------------------------------------------
// New Game Screen
// ---------------------------------------------------------------------------

pub fn build_new_game_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    screen: &NewGameScreen,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DARK,
    );

    let panel = new_game_panel_rect(surface_w, surface_h);
    push_panel(
        &mut frame.quads,
        panel,
        SCREEN_HEADER_HEIGHT,
        PanelAccent::Emerald,
    );
    let (hx, hy) = header_label_pos(panel, SCREEN_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "NEW WORLD",
        hx,
        hy,
        TextAlign::Left,
        TEXT_PRIMARY,
        false,
        true,
    );

    let hovered = cursor.and_then(|c| hovered_new_game_target(c, surface_w, surface_h));
    for (index, &target) in NEW_GAME_ROWS.iter().enumerate() {
        let Some(rect) = new_game_row_rect(surface_w, surface_h, index) else {
            continue;
        };
        let is_hovered = hovered == Some(target);
        match target {
            NewGameTarget::NameField => {
                let focused = screen.focus() == FocusField::Name;
                push_input_field(&mut frame.quads, rect, focused, is_hovered);
                let val = if focused {
                    insert_caret(screen.name().value(), screen.name().cursor())
                } else if screen.name().value().is_empty() {
                    "(enter world name)".to_string()
                } else {
                    screen.name().value().to_string()
                };
                let color = if !focused && screen.name().value().is_empty() {
                    TEXT_MUTED
                } else {
                    TEXT_PRIMARY
                };
                push_label(
                    &mut frame.labels,
                    format!("Name: {val}"),
                    rect.0 + 14.0,
                    centered_y(rect, true),
                    TextAlign::Left,
                    color,
                    true,
                    false,
                );
            }
            NewGameTarget::SeedField => {
                let focused = screen.focus() == FocusField::Seed;
                push_input_field(&mut frame.quads, rect, focused, is_hovered);
                let raw = screen.seed().value();
                let (val, color) = if focused {
                    (insert_caret(raw, screen.seed().cursor()), TEXT_PRIMARY)
                } else if raw.trim().is_empty() {
                    ("(random)".to_string(), TEXT_MUTED)
                } else {
                    (raw.to_string(), TEXT_PRIMARY)
                };
                push_label(
                    &mut frame.labels,
                    format!("Seed: {val}"),
                    rect.0 + 14.0,
                    centered_y(rect, true),
                    TextAlign::Left,
                    color,
                    true,
                    false,
                );
            }
            NewGameTarget::Randomize => {
                push_button(&mut frame.quads, rect, ButtonVariant::Secondary, is_hovered);
                push_label(
                    &mut frame.labels,
                    target.label(),
                    rect.0 + rect.2 * 0.5,
                    centered_y(rect, false),
                    TextAlign::Center,
                    TEXT_SECONDARY,
                    false,
                    true,
                );
            }
            NewGameTarget::SeasonLength => {
                push_button(&mut frame.quads, rect, ButtonVariant::Standard, is_hovered);
                push_label(
                    &mut frame.labels,
                    target.label(),
                    rect.0 + 14.0,
                    centered_y(rect, false),
                    TextAlign::Left,
                    TEXT_PRIMARY,
                    false,
                    true,
                );
                let days = screen.season_length_days();
                let value = if days == 1 {
                    "1 day".to_string()
                } else {
                    format!("{days} days")
                };
                let pill = (rect.0 + rect.2 - 104.0, rect.1 + 7.0, 92.0, rect.3 - 14.0);
                push_quad(&mut frame.quads, pill, AMBER_BG);
                push_label(
                    &mut frame.labels,
                    value,
                    pill.0 + pill.2 * 0.5,
                    centered_y(pill, true),
                    TextAlign::Center,
                    TEXT_AMBER,
                    true,
                    false,
                );
            }
            NewGameTarget::GameMode => {
                push_button(&mut frame.quads, rect, ButtonVariant::Standard, is_hovered);
                push_label(
                    &mut frame.labels,
                    target.label(),
                    rect.0 + 14.0,
                    centered_y(rect, false),
                    TextAlign::Left,
                    TEXT_PRIMARY,
                    false,
                    true,
                );
                let mode = screen.mode();
                let is_creative = mode == crate::player::survival::GameMode::Creative;
                let pill = (rect.0 + rect.2 - 104.0, rect.1 + 7.0, 92.0, rect.3 - 14.0);
                push_quad(
                    &mut frame.quads,
                    pill,
                    if is_creative { SKY_CYAN_BG } else { AMBER_BG },
                );
                push_label(
                    &mut frame.labels,
                    mode.label(),
                    pill.0 + pill.2 * 0.5,
                    centered_y(pill, true),
                    TextAlign::Center,
                    if is_creative { TEXT_CYAN } else { TEXT_AMBER },
                    true,
                    false,
                );
            }
            NewGameTarget::Create => {
                push_button(&mut frame.quads, rect, ButtonVariant::Primary, is_hovered);
                push_label(
                    &mut frame.labels,
                    target.label(),
                    rect.0 + rect.2 * 0.5,
                    centered_y(rect, false),
                    TextAlign::Center,
                    TEXT_PRIMARY,
                    false,
                    true,
                );
            }
            NewGameTarget::Back => {
                push_button(&mut frame.quads, rect, ButtonVariant::Secondary, is_hovered);
                push_label(
                    &mut frame.labels,
                    target.label(),
                    rect.0 + rect.2 * 0.5,
                    centered_y(rect, false),
                    TextAlign::Center,
                    TEXT_SECONDARY,
                    false,
                    true,
                );
            }
        }
    }

    if let Some(msg) = screen.message() {
        push_below_panel_banner(&mut frame, panel, &msg.text, PanelAccent::Amber);
    }
    frame
}

// ---------------------------------------------------------------------------
// Load Game Screen
// ---------------------------------------------------------------------------

pub fn build_load_game_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    load: &LoadScreen,
    message: Option<&str>,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DARK,
    );

    let total = load.row_count();
    let scroll = load.scroll();
    let visible = load.visible_row_count();
    let panel = load_panel_rect(surface_w, total);
    push_panel(
        &mut frame.quads,
        panel,
        SCREEN_HEADER_HEIGHT,
        PanelAccent::Emerald,
    );

    let (hx, hy) = header_label_pos(panel, SCREEN_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "LOAD WORLD",
        hx,
        hy,
        TextAlign::Left,
        TEXT_PRIMARY,
        false,
        true,
    );
    if total > LOAD_MAX_VISIBLE {
        let start = scroll + 1;
        let end = (scroll + visible).min(total);
        push_label(
            &mut frame.labels,
            format!("{start}-{end} of {total} (scroll)"),
            panel.0 + panel.2 - 14.0,
            panel.1 + ((SCREEN_HEADER_HEIGHT - SMALL_LINE_HEIGHT) * 0.5).max(0.0),
            TextAlign::Right,
            TEXT_SECONDARY,
            true,
            false,
        );
    }

    let hovered =
        cursor.and_then(|c| hovered_load_target_scrolled(c, surface_w, surface_h, scroll, total));

    if total == 0 {
        if let Some(empty_rect) = load_row_rect(surface_w, surface_h, 0, 1) {
            push_input_field(&mut frame.quads, empty_rect, false, false);
            push_label(
                &mut frame.labels,
                "(no saved worlds)",
                empty_rect.0 + empty_rect.2 * 0.5,
                centered_y(empty_rect, true),
                TextAlign::Center,
                TEXT_MUTED,
                true,
                false,
            );
        }
    } else {
        for vis_idx in 0..visible {
            let abs_idx = scroll + vis_idx;
            let Some(row) = load.rows().get(abs_idx) else {
                continue;
            };
            let Some(rect) = load_row_rect(surface_w, surface_h, vis_idx, visible) else {
                continue;
            };
            let pending_this = load.pending_row() == Some(abs_idx);
            let row_hovered = matches!(
                hovered,
                Some(LoadTarget::Row(i) | LoadTarget::Play(i) | LoadTarget::Delete(i)) if i == abs_idx
            );
            push_quad(&mut frame.quads, rect, BTN_BORDER);
            push_quad(
                &mut frame.quads,
                (
                    rect.0 + 1.0,
                    rect.1 + 1.0,
                    (rect.2 - 2.0).max(0.0),
                    (rect.3 - 2.0).max(0.0),
                ),
                if pending_this {
                    theme::CRIMSON_DIM
                } else if row_hovered {
                    BTN_BG
                } else {
                    BTN_SECONDARY_BG
                },
            );
            if pending_this || row_hovered {
                push_quad(
                    &mut frame.quads,
                    (rect.0 + 1.0, rect.1 + 1.0, 3.0, (rect.3 - 2.0).max(0.0)),
                    if pending_this {
                        theme::CRIMSON
                    } else {
                        EMERALD
                    },
                );
            }

            let corrupt = matches!(row.status, RowStatus::Corrupt(_));
            let date = format_modified_secs(row.modified_secs);
            let name_display = if corrupt {
                format!("{} (cannot load)", row.name)
            } else {
                row.name.clone()
            };
            push_label(
                &mut frame.labels,
                name_display,
                rect.0 + 12.0,
                rect.1 + 2.0,
                TextAlign::Left,
                if corrupt { TEXT_DANGER } else { TEXT_PRIMARY },
                false,
                true,
            );
            push_label(
                &mut frame.labels,
                format!("Last saved: {date}"),
                rect.0 + 12.0,
                rect.1 + rect.3 - SMALL_LINE_HEIGHT,
                TextAlign::Left,
                TEXT_MUTED,
                true,
                false,
            );

            let play_rect = load_play_rect(surface_w, vis_idx);
            let del_rect = load_delete_rect(surface_w, vis_idx);
            push_button(
                &mut frame.quads,
                play_rect,
                ButtonVariant::Primary,
                hovered == Some(LoadTarget::Play(abs_idx)),
            );
            push_label(
                &mut frame.labels,
                "Play",
                play_rect.0 + play_rect.2 * 0.5,
                centered_y(play_rect, true),
                TextAlign::Center,
                TEXT_PRIMARY,
                true,
                true,
            );

            push_button(
                &mut frame.quads,
                del_rect,
                ButtonVariant::Danger,
                hovered == Some(LoadTarget::Delete(abs_idx)),
            );
            push_label(
                &mut frame.labels,
                "Delete",
                del_rect.0 + del_rect.2 * 0.5,
                centered_y(del_rect, true),
                TextAlign::Center,
                TEXT_PRIMARY,
                true,
                true,
            );
        }
    }

    let back_rect = load_back_rect(surface_w, total);
    push_button(
        &mut frame.quads,
        back_rect,
        ButtonVariant::Secondary,
        hovered == Some(LoadTarget::Back),
    );
    push_label(
        &mut frame.labels,
        "Back",
        back_rect.0 + back_rect.2 * 0.5,
        centered_y(back_rect, false),
        TextAlign::Center,
        TEXT_SECONDARY,
        false,
        true,
    );

    if load.is_delete_pending() {
        let confirm_rect = load_confirm_rect(surface_w, total);
        let cancel_rect = load_cancel_rect(surface_w, total);
        let prompt = load
            .pending_row()
            .and_then(|idx| load.rows().get(idx))
            .map(|row| format!("Confirm: {}", delete_prompt_line(&row.name)))
            .unwrap_or_else(|| "Confirm Delete".to_string());
        push_button(
            &mut frame.quads,
            confirm_rect,
            ButtonVariant::Danger,
            hovered == Some(LoadTarget::ConfirmDelete),
        );
        push_label(
            &mut frame.labels,
            prompt,
            confirm_rect.0 + confirm_rect.2 * 0.5,
            centered_y(confirm_rect, false),
            TextAlign::Center,
            TEXT_PRIMARY,
            false,
            true,
        );

        push_button(
            &mut frame.quads,
            cancel_rect,
            ButtonVariant::Standard,
            hovered == Some(LoadTarget::CancelDelete),
        );
        push_label(
            &mut frame.labels,
            "Cancel",
            cancel_rect.0 + cancel_rect.2 * 0.5,
            centered_y(cancel_rect, false),
            TextAlign::Center,
            TEXT_PRIMARY,
            false,
            true,
        );
    }

    if let Some(msg) = message.filter(|m| !m.is_empty()) {
        push_below_panel_banner(&mut frame, panel, msg, PanelAccent::Crimson);
    }
    frame
}

// ---------------------------------------------------------------------------
// Categorized Settings Screen
// ---------------------------------------------------------------------------

fn format_stepped_value(row: MenuRow, settings: &Settings) -> String {
    match row {
        MenuRow::Fov => format!("{:.0} deg", settings.fov_degrees),
        MenuRow::RenderDistance => format!("{} ch", settings.render_distance),
        MenuRow::MouseSensitivity => format!("{:.4}", settings.mouse_sensitivity),
        MenuRow::Volume => format!("{}%", settings.volume),
        MenuRow::RenderScale => format!("{}%", settings.render_scale_pct),
        MenuRow::Sharpness => format!("{}%", settings.sharpness_pct),
        MenuRow::Gamma => format!("{:.2}", settings.gamma),
        MenuRow::ShadowDistance => format!("{} blk", settings.shadow_distance),
        _ => String::new(),
    }
}

fn format_cycle_value(row: MenuRow, settings: &Settings) -> String {
    match row {
        MenuRow::WindowMode => match settings.window_mode {
            WindowMode::Windowed => "Windowed".to_string(),
            WindowMode::Borderless => "Borderless".to_string(),
            WindowMode::Fullscreen => "Fullscreen".to_string(),
        },
        MenuRow::Resolution => {
            if settings.window_mode == WindowMode::Borderless {
                "Native (Borderless)".to_string()
            } else {
                match settings.resolution {
                    Resolution::Native => "Native".to_string(),
                    Resolution::Custom { width, height } => format!("{width}x{height}"),
                }
            }
        }
        MenuRow::FrameLimit => {
            if settings.frame_limit == 0 {
                "Unlimited".to_string()
            } else {
                format!("{} FPS", settings.frame_limit)
            }
        }
        MenuRow::Upscaling => match settings.upscaling {
            UpscalingMode::Bilinear => "Bilinear".to_string(),
            UpscalingMode::Fsr1 => "FSR 1.0".to_string(),
        },
        MenuRow::GraphicsPreset => match settings.detected_preset() {
            GraphicsPreset::Low => "Low".to_string(),
            GraphicsPreset::Medium => "Medium".to_string(),
            GraphicsPreset::High => "High".to_string(),
            GraphicsPreset::Ultra => "Ultra".to_string(),
            GraphicsPreset::Custom => "Custom".to_string(),
        },
        MenuRow::AntiAliasing => match settings.anti_aliasing {
            AntiAliasing::Off => "Off".to_string(),
            AntiAliasing::Fxaa => "FXAA".to_string(),
            AntiAliasing::Msaa4x => "MSAA 4x".to_string(),
            AntiAliasing::Msaa4xFxaa => "MSAA 4x + FXAA".to_string(),
        },
        MenuRow::TextureFiltering => match settings.texture_filtering {
            TextureFiltering::Nearest => "Nearest".to_string(),
            TextureFiltering::Trilinear => "Trilinear".to_string(),
            TextureFiltering::Anisotropic2x => "AF 2x".to_string(),
            TextureFiltering::Anisotropic4x => "AF 4x".to_string(),
            TextureFiltering::Anisotropic8x => "AF 8x".to_string(),
            TextureFiltering::Anisotropic16x => "AF 16x".to_string(),
        },
        MenuRow::WeatherDetail => match settings.weather_detail {
            WeatherDetail::Off => "Off".to_string(),
            WeatherDetail::Low => "Low".to_string(),
            WeatherDetail::Normal => "Normal".to_string(),
            WeatherDetail::High => "High".to_string(),
        },
        MenuRow::Tonemap => match settings.tonemap {
            TonemapMode::None => "None".to_string(),
            TonemapMode::Reinhard => "Reinhard".to_string(),
            TonemapMode::Aces => "ACES".to_string(),
            TonemapMode::Agx => "AgX".to_string(),
        },
        MenuRow::Bloom => match settings.bloom {
            BloomQuality::Off => "Off".to_string(),
            BloomQuality::Low => "Low".to_string(),
            BloomQuality::Medium => "Medium".to_string(),
            BloomQuality::High => "High".to_string(),
        },
        MenuRow::Vignette => match settings.vignette {
            VignetteQuality::Off => "Off".to_string(),
            VignetteQuality::Low => "Low".to_string(),
            VignetteQuality::Medium => "Medium".to_string(),
        },
        MenuRow::Shadows => match settings.shadows {
            ShadowQuality::Off => "Off".to_string(),
            ShadowQuality::Low => "Low".to_string(),
            ShadowQuality::Medium => "Medium".to_string(),
            ShadowQuality::High => "High".to_string(),
            ShadowQuality::Ultra => "Ultra".to_string(),
        },
        MenuRow::VolumetricSunlight => match settings.volumetric_sunlight {
            VolumetricQuality::Off => "Off".to_string(),
            VolumetricQuality::Low => "Low".to_string(),
            VolumetricQuality::Medium => "Medium".to_string(),
            VolumetricQuality::High => "High".to_string(),
        },
        MenuRow::WaterReflections => match settings.water_reflections {
            WaterReflections::Off => "Off".to_string(),
            WaterReflections::Sky => "Sky".to_string(),
            WaterReflections::Ssr => "SSR".to_string(),
            WaterReflections::SsrHigh => "SSR High".to_string(),
        },
        _ => String::new(),
    }
}

fn toggle_value(row: MenuRow, settings: &Settings) -> bool {
    match row {
        MenuRow::Fullscreen => settings.fullscreen,
        MenuRow::Vsync => settings.vsync,
        MenuRow::SmoothLighting => settings.smooth_lighting,
        MenuRow::Fog => settings.fog_enabled,
        MenuRow::Hdr => settings.hdr,
        MenuRow::DynamicSunlight => settings.dynamic_sunlight,
        MenuRow::SoftShadows => settings.soft_shadows,
        MenuRow::ContactShadows => settings.contact_shadows,
        _ => false,
    }
}

fn dependent_row_hint(row: MenuRow, settings: &Settings) -> Option<&'static str> {
    match row {
        MenuRow::Upscaling if settings.render_scale_pct >= 100 => Some("(at <100%)"),
        MenuRow::Tonemap | MenuRow::Bloom if !settings.hdr => Some("(HDR Off)"),
        MenuRow::ShadowDistance if settings.shadows == ShadowQuality::Off => Some("(Off)"),
        MenuRow::SoftShadows | MenuRow::VolumetricSunlight
            if settings.shadows == ShadowQuality::Off =>
        {
            Some("(Shadows Off)")
        }
        MenuRow::ContactShadows
            if settings.shadows == ShadowQuality::Off && !settings.dynamic_sunlight =>
        {
            Some("(Lighting Off)")
        }
        _ => None,
    }
}

fn is_row_muted(row: MenuRow, settings: &Settings) -> bool {
    match row {
        MenuRow::Resolution => settings.window_mode == WindowMode::Borderless,
        MenuRow::Upscaling => settings.render_scale_pct >= 100,
        MenuRow::Tonemap | MenuRow::Bloom => !settings.hdr,
        MenuRow::ShadowDistance | MenuRow::SoftShadows | MenuRow::VolumetricSunlight => {
            settings.shadows == ShadowQuality::Off
        }
        MenuRow::ContactShadows => {
            settings.shadows == ShadowQuality::Off && !settings.dynamic_sunlight
        }
        _ => false,
    }
}

fn push_tab_item(
    frame: &mut MenuFrame,
    rect: Rect,
    label: &str,
    active: bool,
    hovered: bool,
    small: bool,
) {
    push_tab(&mut frame.quads, rect, active, hovered);
    push_label(
        &mut frame.labels,
        label,
        rect.0 + rect.2 * 0.5,
        centered_y(rect, small),
        TextAlign::Center,
        if active {
            TEXT_ACCENT
        } else if hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        small,
        true,
    );
}

fn push_step_button(frame: &mut MenuFrame, rect: Rect, glyph: &'static str, hovered: bool) {
    push_button(&mut frame.quads, rect, ButtonVariant::Standard, hovered);
    push_label(
        &mut frame.labels,
        glyph,
        rect.0 + rect.2 * 0.5,
        centered_y(rect, true),
        TextAlign::Center,
        TEXT_PRIMARY,
        true,
        false,
    );
}

pub fn build_settings_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    settings: &Settings,
    menu: &SettingsMenu,
    pack_summary: &str,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DARK,
    );

    let cat = menu.category;
    let sub_tab = menu.graphics_sub_tab;
    let panel = menu::settings_panel_rect_for(surface_w, surface_h, cat, sub_tab);
    push_panel(
        &mut frame.quads,
        panel,
        SETTINGS_HEADER_HEIGHT,
        PanelAccent::Emerald,
    );

    let (hx, hy) = header_label_pos(panel, SETTINGS_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "SETTINGS",
        hx,
        hy,
        TextAlign::Left,
        TEXT_PRIMARY,
        false,
        true,
    );
    push_label(
        &mut frame.labels,
        "Tab / Arrows: Switch",
        panel.0 + panel.2 - 14.0,
        panel.1 + ((SETTINGS_HEADER_HEIGHT - SMALL_LINE_HEIGHT) * 0.5).max(0.0),
        TextAlign::Right,
        TEXT_MUTED,
        true,
        false,
    );

    let hovered = cursor
        .and_then(|c| menu::hovered_settings_target_for(c, surface_w, surface_h, cat, sub_tab));

    // Category tabs
    for &tab in &SettingsCategory::ALL {
        let tr = menu::tab_rect(surface_w, surface_h, tab);
        push_tab_item(
            &mut frame,
            tr,
            tab.label(),
            tab == cat,
            hovered == Some(SettingsTarget::Tab(tab)),
            false,
        );
    }

    // Graphics sub-tabs
    if cat == SettingsCategory::Graphics {
        for &sub in &GraphicsSubTab::ALL {
            let sr = menu::sub_tab_rect(surface_w, surface_h, sub);
            push_tab_item(
                &mut frame,
                sr,
                sub.label(),
                sub == sub_tab,
                hovered == Some(SettingsTarget::SubTab(sub)),
                true,
            );
        }
    }

    // Category rows
    for (index, &row) in menu::category_rows_for(cat, sub_tab).iter().enumerate() {
        let Some(rect) = menu::category_row_rect_for(surface_w, surface_h, cat, sub_tab, index)
        else {
            continue;
        };
        let row_hovered = matches!(
            hovered,
            Some(SettingsTarget::Row(r) | SettingsTarget::StepDown(r) | SettingsTarget::StepUp(r)) if r == row
        );
        push_quad(
            &mut frame.quads,
            rect,
            if row_hovered {
                PANEL_BORDER_LIGHT
            } else {
                BTN_BORDER
            },
        );
        push_quad(
            &mut frame.quads,
            (
                rect.0 + 1.0,
                rect.1 + 1.0,
                (rect.2 - 2.0).max(0.0),
                (rect.3 - 2.0).max(0.0),
            ),
            if row_hovered {
                BTN_BG
            } else {
                BTN_SECONDARY_BG
            },
        );

        let muted = is_row_muted(row, settings);
        let label_text = if row == MenuRow::Packs {
            "Resource Packs"
        } else {
            row.label()
        };
        push_label(
            &mut frame.labels,
            label_text,
            rect.0 + 12.0,
            centered_y(rect, false),
            TextAlign::Left,
            if muted { TEXT_SECONDARY } else { TEXT_PRIMARY },
            false,
            true,
        );
        if let Some(hint) = dependent_row_hint(row, settings) {
            if menu::is_toggle_row(row) {
                push_label(
                    &mut frame.labels,
                    hint,
                    rect.0 + rect.2 - 68.0,
                    centered_y(rect, true),
                    TextAlign::Right,
                    TEXT_MUTED,
                    true,
                    false,
                );
            } else {
                let down_left = menu::step_down_rect(rect).0;
                // Monocraft 18px glyphs advance 12px/char; keep clear of both label and `<`.
                let label_end = rect.0 + 12.0 + (label_text.chars().count() as f32) * 12.0 + 8.0;
                let hint_w = (hint.chars().count() as f32) * 9.0 + 4.0;
                let hint_x = label_end.min(down_left - hint_w).max(label_end);
                push_label(
                    &mut frame.labels,
                    hint,
                    hint_x,
                    centered_y(rect, true),
                    TextAlign::Left,
                    TEXT_MUTED,
                    true,
                    false,
                );
            }
        }

        if menu::is_stepped_row(row) {
            let down_rect = menu::step_down_rect(rect);
            let up_rect = menu::step_up_rect(rect);
            let slider_rect = menu::slider_track_rect(rect);

            push_step_button(
                &mut frame,
                down_rect,
                "-",
                hovered == Some(SettingsTarget::StepDown(row)),
            );
            push_slider(
                &mut frame.quads,
                slider_rect,
                menu::stepped_fraction(row, settings),
                row_hovered,
            );
            push_step_button(
                &mut frame,
                up_rect,
                "+",
                hovered == Some(SettingsTarget::StepUp(row)),
            );

            push_label(
                &mut frame.labels,
                format_stepped_value(row, settings),
                rect.0 + rect.2 - 12.0,
                centered_y(rect, false),
                TextAlign::Right,
                TEXT_ACCENT,
                false,
                true,
            );
        } else if menu::is_cycle_row(row) {
            let down_rect = menu::step_down_rect(rect);
            let up_rect = menu::step_up_rect(rect);
            let value = format_cycle_value(row, settings);

            if row == MenuRow::Resolution && settings.window_mode == WindowMode::Borderless {
                let locked_rect = (
                    down_rect.0,
                    down_rect.1,
                    (up_rect.0 + up_rect.2 - down_rect.0).max(0.0),
                    down_rect.3,
                );
                push_cycle_pill(&mut frame.quads, locked_rect, false, false);
                push_label(
                    &mut frame.labels,
                    value,
                    locked_rect.0 + locked_rect.2 * 0.5,
                    centered_y(locked_rect, true),
                    TextAlign::Center,
                    TEXT_MUTED,
                    true,
                    false,
                );
            } else {
                let gap = 4.0;
                let pill_left = down_rect.0 + down_rect.2 + gap;
                let pill_right = (up_rect.0 - gap).max(pill_left);
                let pill_rect = (pill_left, down_rect.1, pill_right - pill_left, down_rect.3);

                push_step_button(
                    &mut frame,
                    down_rect,
                    "<",
                    hovered == Some(SettingsTarget::StepDown(row)),
                );
                push_cycle_pill(&mut frame.quads, pill_rect, !muted, row_hovered);
                let val_color = if muted {
                    TEXT_MUTED
                } else if row == MenuRow::GraphicsPreset {
                    if settings.detected_preset() == GraphicsPreset::Custom {
                        TEXT_AMBER
                    } else {
                        TEXT_ACCENT
                    }
                } else {
                    TEXT_PRIMARY
                };
                push_label(
                    &mut frame.labels,
                    value,
                    pill_rect.0 + pill_rect.2 * 0.5,
                    centered_y(pill_rect, true),
                    TextAlign::Center,
                    val_color,
                    true,
                    false,
                );
                push_step_button(
                    &mut frame,
                    up_rect,
                    ">",
                    hovered == Some(SettingsTarget::StepUp(row)),
                );
            }
        } else if menu::is_toggle_row(row) {
            let on = toggle_value(row, settings);
            let pill_h = (rect.3 - 14.0).max(16.0);
            let pill = (
                rect.0 + rect.2 - 58.0,
                rect.1 + (rect.3 - pill_h) * 0.5,
                46.0,
                pill_h,
            );
            push_toggle_pill(&mut frame.quads, pill, on, row_hovered);
            push_label(
                &mut frame.labels,
                on_off(on),
                pill.0 - 10.0,
                centered_y(rect, true),
                TextAlign::Right,
                if on { TEXT_ACCENT } else { TEXT_MUTED },
                true,
                false,
            );
        } else {
            match row {
                MenuRow::Bind(action) => {
                    let awaiting = menu.awaiting_action() == Some(action);
                    let key_rect = (rect.0 + rect.2 - 160.0, rect.1 + 4.0, 148.0, rect.3 - 8.0);
                    push_keycap(&mut frame.quads, key_rect, awaiting, row_hovered);
                    let key_text = if awaiting {
                        "Press a key...".to_string()
                    } else {
                        key_to_string(action.key_of(&settings.keybinds))
                            .unwrap_or("<unsupported>")
                            .to_string()
                    };
                    push_label(
                        &mut frame.labels,
                        key_text,
                        key_rect.0 + key_rect.2 * 0.5,
                        centered_y(key_rect, true),
                        TextAlign::Center,
                        if awaiting { TEXT_AMBER } else { TEXT_PRIMARY },
                        true,
                        false,
                    );
                }
                MenuRow::Packs => {
                    let badge_rect = (rect.0 + rect.2 - 220.0, rect.1 + 5.0, 114.0, rect.3 - 10.0);
                    push_quad(&mut frame.quads, badge_rect, theme::INPUT_BG);
                    push_label(
                        &mut frame.labels,
                        pack_summary,
                        badge_rect.0 + badge_rect.2 * 0.5,
                        centered_y(badge_rect, true),
                        TextAlign::Center,
                        TEXT_SECONDARY,
                        true,
                        false,
                    );
                    let manage_rect = (rect.0 + rect.2 - 98.0, rect.1 + 5.0, 86.0, rect.3 - 10.0);
                    push_quad(
                        &mut frame.quads,
                        manage_rect,
                        if row_hovered {
                            theme::EMERALD_HOVER
                        } else {
                            EMERALD_DIM
                        },
                    );
                    push_label(
                        &mut frame.labels,
                        "Manage >",
                        manage_rect.0 + manage_rect.2 * 0.5,
                        centered_y(manage_rect, true),
                        TextAlign::Center,
                        TEXT_PRIMARY,
                        true,
                        false,
                    );
                }
                _ => {}
            }
        }
    }

    // Notice / capture prompt / advisory / contextual hint
    let notice = menu::notice_rect_for(surface_w, surface_h, cat, sub_tab);
    let (notice_text, notice_accent, notice_color) = if let Some(msg) = &menu.message {
        (msg.text.clone(), PanelAccent::Amber, TEXT_AMBER)
    } else if let Some(action) = menu.awaiting_action() {
        (
            format!("Press a key for '{}' (Escape cancels)", action.name()),
            PanelAccent::Amber,
            TEXT_AMBER,
        )
    } else if cat == SettingsCategory::Graphics && settings.render_distance > 36 {
        (
            "High render distance (>36 ch) uses significantly more RAM/VRAM".to_string(),
            PanelAccent::Amber,
            TEXT_AMBER,
        )
    } else {
        (cat.hint().to_string(), PanelAccent::Slate, TEXT_SECONDARY)
    };
    push_callout_banner(&mut frame.quads, notice, notice_accent);
    push_label(
        &mut frame.labels,
        notice_text,
        notice.0 + 12.0,
        centered_y(notice, true),
        TextAlign::Left,
        notice_color,
        true,
        false,
    );

    // Close Menu footer button
    let close_rect = menu::close_button_rect_for(surface_w, surface_h, cat, sub_tab);
    let close_hovered = hovered == Some(SettingsTarget::Row(MenuRow::Close));
    push_button(
        &mut frame.quads,
        close_rect,
        ButtonVariant::Primary,
        close_hovered,
    );
    push_label(
        &mut frame.labels,
        MenuRow::Close.label(),
        close_rect.0 + close_rect.2 * 0.5,
        centered_y(close_rect, false),
        TextAlign::Center,
        TEXT_PRIMARY,
        false,
        true,
    );

    frame
}

// ---------------------------------------------------------------------------
// Resource Packs Screen
// ---------------------------------------------------------------------------

pub fn build_packs_view(
    surface_w: u32,
    surface_h: u32,
    cursor: Option<(f32, f32)>,
    rows: &[PackRow],
    message: Option<&str>,
) -> MenuFrame {
    let mut frame = MenuFrame::default();
    push_quad(
        &mut frame.quads,
        (0.0, 0.0, surface_w as f32, surface_h as f32),
        SCRIM_DARK,
    );

    let panel = pack_panel_rect(surface_w, rows.len());
    push_panel(
        &mut frame.quads,
        panel,
        PACK_HEADER_HEIGHT,
        PanelAccent::Emerald,
    );
    let (hx, hy) = header_label_pos(panel, PACK_HEADER_HEIGHT);
    push_label(
        &mut frame.labels,
        "RESOURCE PACKS",
        hx,
        hy,
        TextAlign::Left,
        TEXT_PRIMARY,
        false,
        true,
    );

    let hovered = cursor.and_then(|c| hovered_pack_target(c, surface_w, surface_h, rows));
    let enabled_total = rows.iter().filter(|r| r.enabled).count();

    if rows.is_empty() {
        let empty_rect = (
            panel.0 + menu::MENU_PAD,
            panel.1 + PACK_HEADER_HEIGHT + menu::MENU_PAD,
            panel.2 - 2.0 * menu::MENU_PAD,
            packs::PACK_ROW_HEIGHT,
        );
        push_input_field(&mut frame.quads, empty_rect, false, false);
        push_label(
            &mut frame.labels,
            "(no packs found in packs/)",
            empty_rect.0 + empty_rect.2 * 0.5,
            centered_y(empty_rect, true),
            TextAlign::Center,
            TEXT_MUTED,
            true,
            false,
        );
    } else {
        for (index, row) in rows.iter().enumerate() {
            let Some(rect) = pack_row_rect(surface_w, index, rows.len()) else {
                continue;
            };
            let row_hovered = matches!(
                hovered,
                Some(PackTarget::Row(i) | PackTarget::Up(i) | PackTarget::Down(i)) if i == index
            );
            push_quad(&mut frame.quads, rect, BTN_BORDER);
            push_quad(
                &mut frame.quads,
                (
                    rect.0 + 1.0,
                    rect.1 + 1.0,
                    (rect.2 - 2.0).max(0.0),
                    (rect.3 - 2.0).max(0.0),
                ),
                if row_hovered {
                    BTN_BG
                } else {
                    BTN_SECONDARY_BG
                },
            );

            let cb_rect = (rect.0 + 10.0, rect.1 + (rect.3 - 20.0) * 0.5, 20.0, 20.0);
            push_checkbox(&mut frame.quads, cb_rect, row.enabled, row.missing);

            let label = if row.missing {
                format!("{} (missing)", row.name)
            } else {
                row.name.clone()
            };
            push_label(
                &mut frame.labels,
                label,
                rect.0 + 38.0,
                centered_y(rect, false),
                TextAlign::Left,
                if row.missing {
                    TEXT_DANGER
                } else if row.enabled {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                false,
                true,
            );

            if row.enabled {
                if index > 0 {
                    let up_rect = pack_up_rect(surface_w, index);
                    push_button(
                        &mut frame.quads,
                        up_rect,
                        ButtonVariant::Standard,
                        hovered == Some(PackTarget::Up(index)),
                    );
                    push_label(
                        &mut frame.labels,
                        "^",
                        up_rect.0 + up_rect.2 * 0.5,
                        centered_y(up_rect, true),
                        TextAlign::Center,
                        TEXT_PRIMARY,
                        true,
                        false,
                    );
                }
                if index + 1 < enabled_total {
                    let down_rect = pack_down_rect(surface_w, index);
                    push_button(
                        &mut frame.quads,
                        down_rect,
                        ButtonVariant::Standard,
                        hovered == Some(PackTarget::Down(index)),
                    );
                    push_label(
                        &mut frame.labels,
                        "v",
                        down_rect.0 + down_rect.2 * 0.5,
                        centered_y(down_rect, true),
                        TextAlign::Center,
                        TEXT_PRIMARY,
                        true,
                        false,
                    );
                }
            }
        }
    }

    let back_rect = pack_back_rect(surface_w, rows.len());
    push_button(
        &mut frame.quads,
        back_rect,
        ButtonVariant::Secondary,
        hovered == Some(PackTarget::Back),
    );
    push_label(
        &mut frame.labels,
        "Back",
        back_rect.0 + back_rect.2 * 0.5,
        centered_y(back_rect, false),
        TextAlign::Center,
        TEXT_SECONDARY,
        false,
        true,
    );

    if let Some(msg) = message.filter(|m| !m.is_empty()) {
        push_below_panel_banner(&mut frame, panel, msg, PanelAccent::Amber);
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::menu::BindAction;
    use crate::world::catalog::{CatalogRow, RowProblem};

    const SW: u32 = 1280;
    const SH: u32 = 720;

    fn assert_frame_within_bounds(frame: &MenuFrame, name: &str) {
        assert!(!frame.quads.is_empty(), "{name} should emit quads");
        assert!(!frame.labels.is_empty(), "{name} should emit labels");
        let main_count = frame.labels.iter().filter(|l| !l.small).count();
        let small_count = frame.labels.iter().filter(|l| l.small).count();
        assert!(
            main_count <= MAX_MENU_LABELS,
            "{name} main labels {main_count} > {MAX_MENU_LABELS}"
        );
        assert!(
            small_count <= MAX_MENU_SMALL_LABELS,
            "{name} small labels {small_count} > {MAX_MENU_SMALL_LABELS}"
        );
        for q in &frame.quads {
            assert!(q.x.is_finite() && q.y.is_finite() && q.w.is_finite() && q.h.is_finite());
            assert!(q.w > 0.0 && q.h > 0.0);
        }
    }

    #[test]
    fn main_menu_pause_and_death_views_stay_bounded_and_render_labels() {
        let mm = build_main_menu_view(SW, SH, Some((640.0, 120.0)), Some("Save failed"));
        assert_frame_within_bounds(&mm, "main_menu");
        assert!(mm.labels.iter().any(|l| l.text == "New Game"));
        assert!(mm.labels.iter().any(|l| l.text == "Save failed"));

        let pause = build_pause_view(SW, SH, None, None);
        assert_frame_within_bounds(&pause, "pause");
        assert!(pause.labels.iter().any(|l| l.text == "PAUSED"));
        assert!(pause.labels.iter().any(|l| l.text == "Resume"));

        let death = build_death_view(SW, SH, None, Some(DamageCause::Zombie));
        assert_frame_within_bounds(&death, "death");
        assert!(death.labels.iter().any(|l| l.text == "YOU DIED"));
        assert!(death.labels.iter().any(|l| l.text == "Cause: Zombie"));
    }

    #[test]
    fn new_game_and_load_game_views_cover_empty_populated_and_pending_delete() {
        let mut ng = NewGameScreen::new();
        ng.set_message_for_ticks("World name cannot be empty.", 10);
        let ng_frame = build_new_game_view(SW, SH, None, &ng);
        assert_frame_within_bounds(&ng_frame, "new_game");
        assert!(ng_frame.labels.iter().any(|l| l.text == "NEW WORLD"));
        assert!(ng_frame.labels.iter().any(|l| l.text == "Survival"));

        let empty_load = LoadScreen::new();
        let empty_frame = build_load_game_view(SW, SH, None, &empty_load, None);
        assert_frame_within_bounds(&empty_frame, "load_empty");
        assert!(empty_frame
            .labels
            .iter()
            .any(|l| l.text == "(no saved worlds)"));

        let mut load = LoadScreen::new();
        let rows: Vec<CatalogRow> = (0..10)
            .map(|i| {
                if i == 1 {
                    CatalogRow::corrupt(
                        format!("bad{i}"),
                        format!("bad{i}.mcvx"),
                        None,
                        RowProblem::InvalidFormat,
                    )
                } else {
                    CatalogRow::loadable(
                        format!("world{i}"),
                        format!("world{i}.mcvx"),
                        Some(1_700_000_000),
                    )
                }
            })
            .collect();
        load.set_rows(rows);
        load.request_delete(0);
        let load_frame = build_load_game_view(SW, SH, None, &load, Some("Delete error"));
        assert_frame_within_bounds(&load_frame, "load_populated");
        assert!(load_frame
            .labels
            .iter()
            .any(|l| l.text.contains("1-8 of 10")));
        assert!(load_frame
            .labels
            .iter()
            .any(|l| l.text.contains("Confirm: Delete 'world0'?")));
        assert!(load_frame.labels.iter().any(|l| l.text == "Delete error"));
    }

    #[test]
    fn settings_views_cover_all_four_categories_and_capture_state() {
        use crate::ui::menu::GraphicsSubTab;

        let settings = Settings::default();
        let mut menu = SettingsMenu::new();
        menu.open();

        for cat in SettingsCategory::ALL {
            menu.set_category(cat);
            if cat == SettingsCategory::Graphics {
                for sub in GraphicsSubTab::ALL {
                    menu.set_graphics_sub_tab(sub);
                    let frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
                    assert_frame_within_bounds(&frame, sub.label());
                    assert!(frame.labels.iter().any(|l| l.text == "SETTINGS"));
                    assert!(frame.labels.iter().any(|l| l.text == "Close Menu"));
                    for expected_sub in GraphicsSubTab::ALL {
                        assert!(
                            frame.labels.iter().any(|l| l.text == expected_sub.label()),
                            "missing sub-tab label {} while on {:?}",
                            expected_sub.label(),
                            sub
                        );
                    }
                    for &row in sub.rows() {
                        assert!(
                            frame.labels.iter().any(|l| l.text == row.label()),
                            "missing row label {} on {:?}",
                            row.label(),
                            sub
                        );
                    }
                }
            } else {
                if cat == SettingsCategory::Controls {
                    menu.begin_rebind(BindAction::JumpOrUp);
                }
                let frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
                assert_frame_within_bounds(&frame, cat.label());
                assert!(frame.labels.iter().any(|l| l.text == "SETTINGS"));
                assert!(frame.labels.iter().any(|l| l.text == "Close Menu"));
                assert!(
                    !frame.labels.iter().any(|l| l.text == "Post-FX"),
                    "Graphics sub-tabs should not render on {:?}",
                    cat
                );
                if cat == SettingsCategory::Controls {
                    assert!(frame.labels.iter().any(|l| l.text == "Press a key..."));
                    assert!(frame
                        .labels
                        .iter()
                        .any(|l| l.text.contains("press a key for 'jump_or_up'")
                            || l.text.contains("Press a key for 'jump_or_up'")));
                }
            }
        }
    }

    #[test]
    fn graphics_sub_tabs_render_cycles_sliders_toggles_and_stay_within_label_caps() {
        use crate::settings::{
            AntiAliasing, BloomQuality, GraphicsPreset, Resolution, TextureFiltering, TonemapMode,
            UpscalingMode, VignetteQuality, WeatherDetail, WindowMode,
        };
        use crate::ui::menu::GraphicsSubTab;

        let mut settings = Settings {
            window_mode: WindowMode::Fullscreen,
            resolution: Resolution::Custom {
                width: 1920,
                height: 1080,
            },
            vsync: true,
            frame_limit: 144,
            render_scale_pct: 75,
            upscaling: UpscalingMode::Fsr1,
            fov_degrees: 90.0,
            render_distance: 24,
            anti_aliasing: AntiAliasing::Msaa4xFxaa,
            texture_filtering: TextureFiltering::Anisotropic16x,
            smooth_lighting: false,
            fog_enabled: false,
            weather_detail: WeatherDetail::High,
            hdr: true,
            tonemap: TonemapMode::Agx,
            bloom: BloomQuality::High,
            sharpness_pct: 35,
            gamma: 1.25,
            vignette: VignetteQuality::Medium,
            ..Settings::default()
        };

        let mut menu = SettingsMenu::new();
        menu.open();
        menu.set_category(SettingsCategory::Graphics);

        menu.set_graphics_sub_tab(GraphicsSubTab::Display);
        let display_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&display_frame, "display_custom");
        assert!(display_frame.labels.iter().any(|l| l.text == "Fullscreen"));
        assert!(display_frame.labels.iter().any(|l| l.text == "1920x1080"));
        assert!(display_frame.labels.iter().any(|l| l.text == "ON"));
        assert!(display_frame.labels.iter().any(|l| l.text == "144 FPS"));
        assert!(display_frame.labels.iter().any(|l| l.text == "75%"));
        assert!(display_frame.labels.iter().any(|l| l.text == "FSR 1.0"));
        assert!(display_frame.labels.iter().any(|l| l.text == "90 deg"));
        assert!(display_frame.labels.iter().any(|l| l.text == "<"));
        assert!(display_frame.labels.iter().any(|l| l.text == ">"));

        menu.set_graphics_sub_tab(GraphicsSubTab::Quality);
        let quality_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&quality_frame, "quality_custom");
        assert!(quality_frame.labels.iter().any(|l| l.text == "Custom"));
        assert!(quality_frame.labels.iter().any(|l| l.text == "24 ch"));
        assert!(quality_frame
            .labels
            .iter()
            .any(|l| l.text == "MSAA 4x + FXAA"));
        assert!(quality_frame.labels.iter().any(|l| l.text == "AF 16x"));
        assert!(quality_frame.labels.iter().any(|l| l.text == "OFF"));
        assert!(quality_frame.labels.iter().any(|l| l.text == "High"));

        settings.apply_preset(GraphicsPreset::High);
        let preset_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&preset_frame, "quality_high_preset");
        assert!(preset_frame.labels.iter().any(|l| l.text == "High"));

        menu.set_graphics_sub_tab(GraphicsSubTab::PostFx);
        let post_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&post_frame, "post_fx_custom");
        assert!(post_frame.labels.iter().any(|l| l.text == "ON"));
        assert!(post_frame.labels.iter().any(|l| l.text == "ACES"));
        assert!(post_frame.labels.iter().any(|l| l.text == "Low"));
        assert!(post_frame.labels.iter().any(|l| l.text == "10%"));
        assert!(post_frame.labels.iter().any(|l| l.text == "1.25"));

        // Verify hover states over sub-tab, cycle `<` / `>`, and row body stay bounded
        let sub_r = menu::sub_tab_rect(SW, SH, GraphicsSubTab::Display);
        let hover_sub = build_settings_view(
            SW,
            SH,
            Some((sub_r.0 + sub_r.2 * 0.5, sub_r.1 + sub_r.3 * 0.5)),
            &settings,
            &menu,
            "Default",
        );
        assert_frame_within_bounds(&hover_sub, "hover_sub_tab");

        let row0 = menu::category_row_rect_for(
            SW,
            SH,
            SettingsCategory::Graphics,
            GraphicsSubTab::PostFx,
            1,
        )
        .unwrap();
        let down = menu::step_down_rect(row0);
        let up = menu::step_up_rect(row0);
        for (tag, pos) in [
            (
                "hover_cycle_down",
                (down.0 + down.2 * 0.5, down.1 + down.3 * 0.5),
            ),
            ("hover_cycle_up", (up.0 + up.2 * 0.5, up.1 + up.3 * 0.5)),
            ("hover_row_body", (row0.0 + 12.0, row0.1 + row0.3 * 0.5)),
        ] {
            let f = build_settings_view(SW, SH, Some(pos), &settings, &menu, "Default");
            assert_frame_within_bounds(&f, tag);
        }

        // Verify all enum format_cycle_value labels across variants
        for (filtering, expected) in [
            (TextureFiltering::Nearest, "Nearest"),
            (TextureFiltering::Trilinear, "Trilinear"),
            (TextureFiltering::Anisotropic2x, "AF 2x"),
            (TextureFiltering::Anisotropic4x, "AF 4x"),
            (TextureFiltering::Anisotropic8x, "AF 8x"),
            (TextureFiltering::Anisotropic16x, "AF 16x"),
        ] {
            settings.texture_filtering = filtering;
            assert_eq!(
                format_cycle_value(MenuRow::TextureFiltering, &settings),
                expected
            );
        }
        for (aa, expected) in [
            (AntiAliasing::Off, "Off"),
            (AntiAliasing::Fxaa, "FXAA"),
            (AntiAliasing::Msaa4x, "MSAA 4x"),
            (AntiAliasing::Msaa4xFxaa, "MSAA 4x + FXAA"),
        ] {
            settings.anti_aliasing = aa;
            assert_eq!(
                format_cycle_value(MenuRow::AntiAliasing, &settings),
                expected
            );
        }
        for (tm, expected) in [
            (TonemapMode::None, "None"),
            (TonemapMode::Reinhard, "Reinhard"),
            (TonemapMode::Aces, "ACES"),
            (TonemapMode::Agx, "AgX"),
        ] {
            settings.tonemap = tm;
            assert_eq!(format_cycle_value(MenuRow::Tonemap, &settings), expected);
        }
        settings.frame_limit = 0;
        assert_eq!(
            format_cycle_value(MenuRow::FrameLimit, &settings),
            "Unlimited"
        );
    }

    #[test]
    fn dependent_settings_hints_and_high_render_distance_notice_render_accurately() {
        use crate::settings::WindowMode;
        use crate::ui::menu::GraphicsSubTab;

        let mut menu = SettingsMenu::new();
        menu.open();
        menu.set_category(SettingsCategory::Graphics);

        // Borderless resolution + Upscaling at 100%
        let mut settings = Settings {
            window_mode: WindowMode::Borderless,
            render_scale_pct: 100,
            ..Settings::default()
        };
        menu.set_graphics_sub_tab(GraphicsSubTab::Display);
        let display_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&display_frame, "display_dependent");
        assert!(
            display_frame
                .labels
                .iter()
                .any(|l| l.text == "Native (Borderless)"),
            "Borderless mode must show 'Native (Borderless)' on Resolution row"
        );
        assert!(
            display_frame
                .labels
                .iter()
                .any(|l| l.text.contains("(at <100%)")),
            "100% render scale must show '(at <100%)' hint on Upscaling row"
        );

        // Sub-native render scale + Windowed removes dependent hints
        settings.window_mode = WindowMode::Windowed;
        settings.render_scale_pct = 80;
        let active_display = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert!(!active_display
            .labels
            .iter()
            .any(|l| l.text == "Native (Borderless)"));
        assert!(!active_display
            .labels
            .iter()
            .any(|l| l.text.contains("(at <100%)")));

        // Post-FX HDR Off vs HDR On
        menu.set_graphics_sub_tab(GraphicsSubTab::PostFx);
        settings.hdr = false;
        let hdr_off_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&hdr_off_frame, "post_fx_hdr_off");
        assert_eq!(
            hdr_off_frame
                .labels
                .iter()
                .filter(|l| l.text.contains("(HDR Off)"))
                .count(),
            2,
            "HDR Off must show '(HDR Off)' on both Tonemapping and Bloom rows"
        );

        settings.hdr = true;
        let hdr_on_frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert!(!hdr_on_frame
            .labels
            .iter()
            .any(|l| l.text.contains("(HDR Off)")));

        // >36 ch RAM/VRAM notice when no warning message is active
        menu.set_graphics_sub_tab(GraphicsSubTab::Quality);
        settings.render_distance = 36;
        let at_36 = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert!(!at_36
            .labels
            .iter()
            .any(|l| l.text == "High render distance (>36 ch) uses significantly more RAM/VRAM"));

        settings.render_distance = 48;
        let at_48 = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert_frame_within_bounds(&at_48, "quality_high_rd");
        assert!(
            at_48
                .labels
                .iter()
                .any(|l| l.text == "High render distance (>36 ch) uses significantly more RAM/VRAM"),
            "render_distance == 48 must show the >36 ch RAM/VRAM notice"
        );

        // Explicit menu warning takes priority over advisory notice
        menu.set_message("Custom warning");
        let with_warning = build_settings_view(SW, SH, None, &settings, &menu, "Default");
        assert!(with_warning
            .labels
            .iter()
            .any(|l| l.text == "Custom warning"));
        assert!(!with_warning
            .labels
            .iter()
            .any(|l| l.text == "High render distance (>36 ch) uses significantly more RAM/VRAM"));
    }

    #[test]
    fn packs_view_covers_empty_and_reorderable_rows() {
        let empty = build_packs_view(SW, SH, None, &[], None);
        assert_frame_within_bounds(&empty, "packs_empty");
        assert!(empty
            .labels
            .iter()
            .any(|l| l.text.contains("no packs found")));

        let rows = vec![
            PackRow {
                name: "alpha".into(),
                enabled: true,
                missing: false,
            },
            PackRow {
                name: "beta".into(),
                enabled: true,
                missing: true,
            },
            PackRow {
                name: "gamma".into(),
                enabled: false,
                missing: false,
            },
        ];
        let populated = build_packs_view(SW, SH, None, &rows, Some("Restart required"));
        assert_frame_within_bounds(&populated, "packs_populated");
        assert!(populated.labels.iter().any(|l| l.text == "alpha"));
        assert!(populated.labels.iter().any(|l| l.text == "beta (missing)"));
        assert!(populated.labels.iter().any(|l| l.text == "^"));
        assert!(populated.labels.iter().any(|l| l.text == "v"));
        assert!(populated
            .labels
            .iter()
            .any(|l| l.text == "Restart required"));
    }

    #[test]
    fn shaders_sub_tab_renders_values_and_non_overlapping_hints() {
        use crate::settings::{ShadowQuality, VolumetricQuality, WaterReflections};
        use crate::ui::menu::GraphicsSubTab;

        let mut menu = SettingsMenu::new();
        menu.open();
        menu.set_category(SettingsCategory::Graphics);
        menu.set_graphics_sub_tab(GraphicsSubTab::Shaders);

        let default_settings = Settings::default();
        let default_frame =
            build_settings_view(SW, SH, None, &default_settings, &menu, "Default");
        assert_frame_within_bounds(&default_frame, "shaders_default");
        assert!(default_frame.labels.iter().any(|l| l.text == "128 blk"));
        assert!(default_frame.labels.iter().any(|l| l.text == "(Off)"));
        assert!(default_frame
            .labels
            .iter()
            .any(|l| l.text == "(Shadows Off)"));
        assert!(default_frame
            .labels
            .iter()
            .any(|l| l.text == "(Lighting Off)"));

        // Verify hints on Shadow Distance & Godrays do not overlap their row labels.
        let dist_label = default_frame
            .labels
            .iter()
            .find(|l| l.text == "Shadow Distance")
            .unwrap();
        let dist_hint = default_frame
            .labels
            .iter()
            .find(|l| l.text == "(Off)")
            .unwrap();
        assert!(
            dist_hint.anchor_x >= dist_label.anchor_x + 15.0 * 12.0,
            "Shadow Distance hint overlaps label"
        );

        let active_settings = Settings {
            dynamic_sunlight: true,
            shadows: ShadowQuality::Ultra,
            shadow_distance: 192,
            soft_shadows: true,
            contact_shadows: true,
            volumetric_sunlight: VolumetricQuality::High,
            water_reflections: WaterReflections::SsrHigh,
            ..Settings::default()
        };
        let active_frame =
            build_settings_view(SW, SH, None, &active_settings, &menu, "Default");
        assert_frame_within_bounds(&active_frame, "shaders_active");
        assert!(active_frame.labels.iter().any(|l| l.text == "Ultra"));
        assert!(active_frame.labels.iter().any(|l| l.text == "192 blk"));
        assert!(active_frame.labels.iter().any(|l| l.text == "High"));
        assert!(active_frame.labels.iter().any(|l| l.text == "SSR High"));
        assert!(!active_frame.labels.iter().any(|l| l.text == "(Off)"));
        assert!(!active_frame
            .labels
            .iter()
            .any(|l| l.text == "(Shadows Off)"));
        assert!(!active_frame
            .labels
            .iter()
            .any(|l| l.text == "(Lighting Off)"));
    }
}
