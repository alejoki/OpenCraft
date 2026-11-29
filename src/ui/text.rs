use glyphon::{Attrs, Buffer, Color, Family, Metrics, Shaping, TextArea};

/// Bundled default UI font: Monocraft (SIL Open Font License 1.1).
pub const DEFAULT_FONT_BYTES: &[u8] = include_bytes!("../../assets/fonts/Monocraft.otf");

/// Family name of the bundled voxel default font.
pub const DEFAULT_FONT_FAMILY: &str = "Monocraft";

/// Build a [`glyphon::FontSystem`] preloaded with the bundled voxel default
/// font while keeping system fallback fonts for rare Unicode glyphs.
pub fn default_font_system() -> glyphon::FontSystem {
    let mut font_system = glyphon::FontSystem::new();
    font_system
        .db_mut()
        .load_font_data(DEFAULT_FONT_BYTES.to_vec());
    font_system
        .db_mut()
        .set_monospace_family(DEFAULT_FONT_FAMILY);
    font_system
}

/// Reusable text buffer for the live stats overlay.
///
/// `update` is driven at the stats cadence (0.25 s), not per frame:
/// `set_text` costs roughly 0.1-1.3 ms per call, so text is only re-shaped
/// when the stats string or the buffer size actually changed.
pub struct StatsOverlay {
    buffer: Buffer,
    last_text: String,
    last_width: f32,
    last_height: f32,
}

// Text metrics for a compact one-line stats readout. Public so the frame
// loop can size the backing panel quad from the same metrics.
pub const FONT_SIZE: f32 = 18.0;
pub const LINE_HEIGHT: f32 = 22.0;

impl StatsOverlay {
    pub fn new(font_system: &mut glyphon::FontSystem) -> Self {
        Self::with_metrics(font_system, FONT_SIZE, LINE_HEIGHT)
    }

    /// Builds an overlay with explicit text metrics, so HUD elements with a
    /// different visual weight (e.g. per-slot hotbar counts) reuse the same
    /// change-gated buffer without duplicating its logic.
    pub fn with_metrics(
        font_system: &mut glyphon::FontSystem,
        font_size: f32,
        line_height: f32,
    ) -> Self {
        Self {
            buffer: Buffer::new(font_system, Metrics::new(font_size, line_height)),
            last_text: String::new(),
            last_width: 0.0,
            last_height: 0.0,
        }
    }

    /// Update the overlay text if anything changed. `width`/`height` are the
    /// surface size in physical pixels (same space as the glyphon `Resolution`).
    pub fn update(
        &mut self,
        font_system: &mut glyphon::FontSystem,
        width: f32,
        height: f32,
        text: &str,
    ) {
        let size_changed = self.last_width != width || self.last_height != height;
        let text_changed = self.last_text != text;
        if !size_changed && !text_changed {
            return;
        }

        self.buffer.set_size(font_system, width, height);
        if text_changed {
            self.buffer.set_text(
                font_system,
                text,
                Attrs::new().family(Family::Name(DEFAULT_FONT_FAMILY)),
                Shaping::Advanced,
            );
            self.last_text = text.to_string();
        }
        self.last_width = width;
        self.last_height = height;
        self.buffer.shape_until_scroll(font_system);
    }

    /// Shaped width of the widest laid-out line, in physical pixels.
    ///
    /// cosmic-text 0.10 exposes no alignment API, so horizontally centered
    /// text (the vista title) measures the shaped runs and positions the
    /// text area manually. Returns 0.0 for an empty buffer.
    pub fn measured_width(&self) -> f32 {
        self.buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0, f32::max)
    }

    /// Build the glyphon text area for this overlay with the historical
    /// opaque-white default color. `left`/`top` are physical pixels from the
    /// surface's top-left corner.
    pub fn text_area(&self, left: f32, top: f32) -> TextArea<'_> {
        self.text_area_with_color(left, top, Color::rgba(255, 255, 255, 255))
    }

    /// Build the glyphon text area with an explicit default color.
    ///
    /// Alpha rides in [`glyphon::Color`], so the transient selected-item name
    /// can fade through the existing UI text pass without a second pipeline.
    /// Every existing caller keeps [`StatsOverlay::text_area`] and therefore
    /// keeps the opaque-white default unchanged.
    pub fn text_area_with_color(&self, left: f32, top: f32, default_color: Color) -> TextArea<'_> {
        TextArea {
            buffer: &self.buffer,
            left,
            top,
            scale: 1.0,
            bounds: glyphon::TextBounds::default(),
            default_color,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_area_with_color_preserves_the_white_default_and_carries_alpha() {
        let mut font_system = glyphon::FontSystem::new();
        let overlay = StatsOverlay::new(&mut font_system);

        // The historical constructor is unchanged: opaque white.
        let white = overlay.text_area(4.0, 6.0);
        assert_eq!(white.default_color, Color::rgba(255, 255, 255, 255));
        assert_eq!((white.left, white.top, white.scale), (4.0, 6.0, 1.0));
        assert!(
            std::ptr::eq(white.buffer, &overlay.buffer),
            "the area borrows the same buffer"
        );

        // The colored variant carries both tint and alpha through glyphon.
        let tinted = overlay.text_area_with_color(10.0, 12.0, Color::rgba(200, 100, 50, 128));
        assert_eq!(tinted.default_color, Color::rgba(200, 100, 50, 128));
        assert_eq!(tinted.default_color.as_rgba(), [200, 100, 50, 128]);
        assert_eq!((tinted.left, tinted.top), (10.0, 12.0));
        assert_eq!(tinted.bounds, glyphon::TextBounds::default());
    }

    #[test]
    fn default_font_system_registers_monocraft_and_shapes_ui_strings() {
        let mut font_system = default_font_system();
        let has_monocraft = font_system.db().faces().any(|face| {
            face.families
                .iter()
                .any(|(name, _)| name == DEFAULT_FONT_FAMILY)
        });
        assert!(
            has_monocraft,
            "bundled {DEFAULT_FONT_FAMILY} font must be registered in fontdb"
        );

        let mut overlay = StatsOverlay::new(&mut font_system);
        for sample in [
            "OpenCraft",
            "FPS: 120 | Pos: (12, 64, -8)",
            "Field of View: 75 deg",
            "alpha — 2026-11-29",
        ] {
            overlay.update(&mut font_system, 1280.0, 720.0, sample);
            let width = overlay.measured_width();
            assert!(
                width.is_finite() && width > 0.0,
                "sample {sample:?} produced invalid width {width}"
            );
        }
    }
}
