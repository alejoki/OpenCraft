//! Pure styled view builders for every non-Playing menu screen.
//!
//! Converts screen state, settings, and surface dimensions into [`Quad`]s and
//! [`UiLabel`]s using [`super::theme`] primitives and the hit-test geometry in
//! [`super::menu`], [`super::screens`], and [`super::packs`]. No GPU, no
//! window, no clock, no filesystem.

use crate::player::combat::DamageCause;
use crate::settings::keybind::key_to_string;
use crate::settings::Settings;
use crate::ui::menu::{
    self, MenuRow, Rect, SettingsCategory, SettingsMenu, SettingsTarget, SETTINGS_HEADER_HEIGHT,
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
    self, push_button, push_callout_banner, push_checkbox, push_input_field, push_keycap,
    push_panel, push_quad, push_slider, push_tab, push_toggle_pill, ButtonVariant, PanelAccent,
    TextAlign, UiLabel, AMBER_BG, BTN_BG, BTN_BORDER, BTN_SECONDARY_BG, EMERALD, EMERALD_DIM,
    PANEL_BORDER_LIGHT, SCRIM_DARK, SCRIM_DEATH, SKY_CYAN_BG, TEXT_ACCENT, TEXT_AMBER, TEXT_CYAN,
    TEXT_DANGER, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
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
        _ => String::new(),
    }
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
    let panel = menu::settings_panel_rect(surface_w, surface_h, cat);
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

    let hovered = cursor.and_then(|c| menu::hovered_settings_target(c, surface_w, surface_h, cat));

    // Category tabs
    for &tab in &SettingsCategory::ALL {
        let tr = menu::tab_rect(surface_w, surface_h, tab);
        let active = tab == cat;
        let tab_hovered = hovered == Some(SettingsTarget::Tab(tab));
        push_tab(&mut frame.quads, tr, active, tab_hovered);
        push_label(
            &mut frame.labels,
            tab.label(),
            tr.0 + tr.2 * 0.5,
            centered_y(tr, false),
            TextAlign::Center,
            if active {
                TEXT_ACCENT
            } else if tab_hovered {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            false,
            true,
        );
    }

    // Category rows
    for (index, &row) in cat.rows().iter().enumerate() {
        let Some(rect) = menu::category_row_rect(surface_w, surface_h, cat, index) else {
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
            TEXT_PRIMARY,
            false,
            true,
        );

        if menu::is_stepped_row(row) {
            let down_rect = menu::step_down_rect(rect);
            let up_rect = menu::step_up_rect(rect);
            let slider_rect = menu::slider_track_rect(rect);

            push_button(
                &mut frame.quads,
                down_rect,
                ButtonVariant::Standard,
                hovered == Some(SettingsTarget::StepDown(row)),
            );
            push_label(
                &mut frame.labels,
                "-",
                down_rect.0 + down_rect.2 * 0.5,
                centered_y(down_rect, true),
                TextAlign::Center,
                TEXT_PRIMARY,
                true,
                false,
            );

            push_slider(
                &mut frame.quads,
                slider_rect,
                menu::stepped_fraction(row, settings),
                row_hovered,
            );

            push_button(
                &mut frame.quads,
                up_rect,
                ButtonVariant::Standard,
                hovered == Some(SettingsTarget::StepUp(row)),
            );
            push_label(
                &mut frame.labels,
                "+",
                up_rect.0 + up_rect.2 * 0.5,
                centered_y(up_rect, true),
                TextAlign::Center,
                TEXT_PRIMARY,
                true,
                false,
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
        } else {
            match row {
                MenuRow::Fullscreen | MenuRow::Vsync => {
                    let on = if row == MenuRow::Fullscreen {
                        settings.fullscreen
                    } else {
                        settings.vsync
                    };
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
                }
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

    // Notice / capture prompt / contextual hint
    let notice = menu::notice_rect(surface_w, surface_h, cat);
    let (notice_text, notice_accent, notice_color) = if let Some(msg) = &menu.message {
        (msg.text.clone(), PanelAccent::Amber, TEXT_AMBER)
    } else if let Some(action) = menu.awaiting_action() {
        (
            format!("Press a key for '{}' (Escape cancels)", action.name()),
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
    let close_rect = menu::close_button_rect(surface_w, surface_h, cat);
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
        let settings = Settings::default();
        let mut menu = SettingsMenu::new();
        menu.open();

        for cat in SettingsCategory::ALL {
            menu.set_category(cat);
            if cat == SettingsCategory::Controls {
                menu.begin_rebind(BindAction::JumpOrUp);
            }
            let frame = build_settings_view(SW, SH, None, &settings, &menu, "Default");
            assert_frame_within_bounds(&frame, cat.label());
            assert!(frame.labels.iter().any(|l| l.text == "SETTINGS"));
            assert!(frame.labels.iter().any(|l| l.text == "Close Menu"));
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
}
