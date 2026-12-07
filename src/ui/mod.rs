pub mod capture;
pub mod chest;
pub mod demo;
pub mod hud;
pub mod inventory;
pub mod item_icon;
pub mod lifecycle;
pub mod logo;
pub mod menu;
pub mod menu_view;
pub mod packs;
pub mod palette;
pub mod quad;
pub mod screens;
pub mod selection;
pub mod text;
pub mod text_input;
pub mod theme;

pub use inventory::{
    hit_test as hit_test_inventory, item_color, layout as inventory_layout, screen_labels,
    screen_quads, target_rect as inventory_target_rect, InventoryLabel, InventoryLayout,
    InventoryMode, InventoryScreen, InventoryTarget, MAX_LABELS,
};
pub use lifecycle::{
    decide as decide_lifecycle, DeathIntent, LifecycleDecision, LifecycleError, LifecycleIntent,
    LifecycleResult, LifecycleScreen, LifecycleState, LoadGameIntent, MainMenuIntent,
    NewGameIntent, PacksIntent, PauseIntent, Screen, SettingsCaller, SettingsIntent,
};
pub use packs::{
    compose_pack_lines, enabled_count, hovered_pack_target, move_pack, pack_back_rect,
    pack_down_rect, pack_panel_rect, pack_row_rect, pack_up_rect, packs_rows, summary_label,
    toggle_pack, MoveDirection, PackRow, PackTarget, PACK_ACTION_WIDTH, PACK_SCREEN_WIDTH,
};
pub use palette::{PaletteEntry, PaletteLayout, PaletteScreen, MAX_PALETTE_LABELS};
pub use screens::{
    death_panel_rect, death_row_rect, delete_prompt_line, format_modified_secs, format_row_line,
    hovered_death_row, hovered_load_target, hovered_load_target_scrolled, hovered_main_menu_row,
    hovered_new_game_target, hovered_pause_row, load_back_rect, load_cancel_rect,
    load_confirm_rect, load_delete_rect, load_panel_rect, load_play_rect, load_row_rect,
    main_menu_panel_rect, main_menu_row_rect, new_game_panel_rect, new_game_row_lines,
    new_game_row_rect, pause_panel_rect, pause_row_rect, screen_key_action, validate_create,
    DeathRow, FocusField, LoadScreen, LoadTarget, MainMenuRow, NewGameFormError, NewGameScreen,
    NewGameTarget, PauseRow, ScreenKeyAction, DEATH_ROWS, DEATH_TITLE, LOAD_MAX_VISIBLE,
    LOAD_SCREEN_WIDTH, MAIN_MENU_ROWS, NEW_GAME_ROWS, PAUSE_ROWS, SCREEN_WIDTH, SEED_MAX_CHARS,
};
pub use text_input::{TextInput, TextInputAction, TextInputOutcome};

use crate::pack::PackLogo;
use opencraft_gfx::context::RenderContext;
use opencraft_gfx::pipeline::UiPass;

pub use quad::{Quad, QuadRenderer};
pub use text::{default_font_system, StatsOverlay, DEFAULT_FONT_FAMILY, FONT_SIZE, LINE_HEIGHT};

use item_icon::{IconRenderer, IconVertex};

/// Owns the UI rendering stack for the color-only pass: filled quads
/// (tint/panels/buttons), the optional pack logo, plus the glyphon text
/// renderer.
///
/// Created once at startup: [`default_font_system`] scans system fallback
/// fonts and registers the bundled voxel default font (`Monocraft`), which is
/// too expensive to do per frame.
pub struct UiRenderer {
    pub font_system: glyphon::FontSystem,
    pub swash_cache: glyphon::SwashCache,
    pub atlas: glyphon::TextAtlas,
    pub text_renderer: glyphon::TextRenderer,
    quad_renderer: QuadRenderer,
    logo_renderer: logo::LogoRenderer,
    icon_renderer: IconRenderer,
    /// Single-quad overlay drawn after icons and before text. The hover
    /// tooltip needs to sit above slot art and below its own text, so it uses
    /// its own tiny buffer instead of joining the main panel quad batch.
    tooltip_quad_renderer: QuadRenderer,
}

impl UiRenderer {
    /// Construct the native-resolution UI stack.
    ///
    /// `block_texture_sampler` must remain the dedicated Nearest-filtered
    /// sampler from `VoxelRenderer` (separate from the world's
    /// `TextureFiltering` sampler) so block item icons stay crisp regardless of
    /// world trilinear or anisotropic filtering, matching `item_icon`'s own
    /// Nearest sprite sampler.
    pub fn new(
        ctx: &RenderContext,
        block_texture_view: &wgpu::TextureView,
        block_texture_sampler: &wgpu::Sampler,
        sprite_layers: &[Vec<u8>],
    ) -> Self {
        // ColorMode::Accurate: proper sRGB texture, matching our sRGB surface format.
        // (glyphon 0.5.0 has no `Color` variant; Accurate/Web are the only modes.)
        let mut atlas = glyphon::TextAtlas::with_color_mode(
            &ctx.device,
            &ctx.queue,
            ctx.config.format,
            glyphon::ColorMode::Accurate,
        );
        // depth_stencil is None: the UI pass is color-only (no depth attachment),
        // and a mismatched depth-stencil pipeline would fail render-pass validation.
        let text_renderer = glyphon::TextRenderer::new(
            &mut atlas,
            &ctx.device,
            wgpu::MultisampleState::default(),
            None,
        );
        Self {
            font_system: text::default_font_system(),
            swash_cache: glyphon::SwashCache::new(),
            atlas,
            text_renderer,
            quad_renderer: QuadRenderer::new(ctx),
            logo_renderer: logo::LogoRenderer::new(ctx),
            icon_renderer: IconRenderer::new_with_sprite_layers(
                ctx,
                block_texture_view,
                block_texture_sampler,
                sprite_layers,
            ),
            tooltip_quad_renderer: QuadRenderer::new(ctx),
        }
    }

    /// Rebuild the per-frame quad vertex buffer (panels/buttons). Pure CPU;
    /// call once per frame before the render pass opens. An empty list
    /// clears the buffer so nothing is drawn.
    pub fn set_quads(
        &mut self,
        device: &wgpu::Device,
        quads: &[Quad],
        surface_w: u32,
        surface_h: u32,
    ) {
        self.quad_renderer
            .set_quads(device, quads, surface_w, surface_h);
    }

    /// Replace the pack logo texture. Call on pack load/switch only, never
    /// per frame: the upload is the expensive part of the logo pipeline.
    pub fn set_logo(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        logo: Option<&PackLogo>,
    ) {
        self.logo_renderer.set_logo(device, queue, logo);
    }

    /// Replace the UI-only item sprite atlas after a session install or a
    /// live built-in icon override edit.
    ///
    /// The built-in Default atlas is the procedural set; a loaded world whose
    /// frozen registry carries pack item icons installs its composed atlas
    /// here, and the dev-only pack watcher re-uploads the atlas when a
    /// `[builtin_icons]` PNG settles. The block texture array is re-uploaded
    /// separately through `VoxelRenderer::write_block_layers`.
    pub fn set_item_sprite_layers(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sprite_layers: &[Vec<u8>],
    ) {
        self.icon_renderer
            .set_sprite_layers(device, queue, sprite_layers);
    }

    /// Rebuild the per-frame item-icon vertex buffers (block cubes and
    /// procedural material/tool sprites). Pure CPU work; call once per frame
    /// before the render pass opens. An empty batch clears that buffer so
    /// nothing is drawn for it.
    pub fn set_icons(
        &mut self,
        device: &wgpu::Device,
        block_icons: &[IconVertex],
        sprite_icons: &[IconVertex],
        surface_w: u32,
        surface_h: u32,
    ) {
        self.icon_renderer
            .set_icons(device, block_icons, sprite_icons, surface_w, surface_h);
    }

    /// Set the one hover-tooltip background quad for this frame.
    ///
    /// `None` clears the buffer. The quad is drawn after icons so it covers
    /// slot art, and before text so the tooltip's own text (plus any label
    /// that survives culling) renders on top.
    pub fn set_tooltip_quad(
        &mut self,
        device: &wgpu::Device,
        quad: Option<Quad>,
        surface_w: u32,
        surface_h: u32,
    ) {
        match quad {
            Some(quad) => {
                let frame = theme::tooltip_frame_quads((quad.x, quad.y, quad.w, quad.h));
                self.tooltip_quad_renderer
                    .set_quads(device, &frame, surface_w, surface_h);
            }
            None => self
                .tooltip_quad_renderer
                .set_quads(device, &[], surface_w, surface_h),
        }
    }

    /// Rebuild the per-frame logo quad. `None` clears it, which also keeps a
    /// logo from drawing on non-vista screens.
    pub fn set_logo_frame(
        &mut self,
        device: &wgpu::Device,
        rect: Option<(f32, f32, f32, f32)>,
        surface_w: u32,
        surface_h: u32,
    ) {
        self.logo_renderer
            .set_logo_frame(device, rect, surface_w, surface_h);
    }
}

impl UiPass for UiRenderer {
    fn draw_ui<'pass>(&'pass self, pass: &mut wgpu::RenderPass<'pass>) {
        // Quads first (panorama tint/panels), then the pack logo, then item
        // icons (block cubes, then material/tool sprites), then text on top.
        self.quad_renderer.draw(pass);
        self.logo_renderer.draw(pass);
        self.icon_renderer.draw(pass);
        // Tooltip background sits above icons/panels but below the text pass;
        // the frame loop culls labels under it and pushes the tooltip text last.
        self.tooltip_quad_renderer.draw(pass);
        let _ = self.text_renderer.render(&self.atlas, pass);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ui_icon_samplers_stay_nearest_and_independent_of_world_filtering() {
        let mod_src = include_str!("mod.rs");
        let new_start = mod_src.find("pub fn new(").expect("UiRenderer::new exists");
        let new_body = &mod_src[new_start..];
        assert!(
            new_body.contains("IconRenderer::new_with_sprite_layers(\n                ctx,\n                block_texture_view,\n                block_texture_sampler,\n                sprite_layers,\n            )"),
            "UiRenderer::new must forward the dedicated Nearest block_texture_sampler"
        );

        let icon_src = include_str!("item_icon.rs");
        let sprite_sampler_at = icon_src
            .find("label: Some(\"ui_item_sprite_sampler\")")
            .expect("ui_item_sprite_sampler exists");
        let sampler_block = &icon_src[sprite_sampler_at..sprite_sampler_at + 400];
        assert!(sampler_block.contains("mag_filter: wgpu::FilterMode::Nearest"));
        assert!(sampler_block.contains("min_filter: wgpu::FilterMode::Nearest"));
        assert!(sampler_block.contains("mipmap_filter: wgpu::FilterMode::Nearest"));
    }
}
