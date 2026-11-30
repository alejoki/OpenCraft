//! Neutral graphics configuration, sampler specification, and reconfiguration diffing.
//!
//! This module provides a game-agnostic configuration model (`GraphicsConfig`)
//! for `opencraft-gfx` consumers, along with target-sizing helpers, WebGPU-valid
//! sampler parameters, world shader flag packing, and change classification via
//! [`ReconfigScope`].

use wgpu::{FilterMode, TextureFormat};

/// Upscaling filter applied when `render_scale` differs from `1.0`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UpscalingMode {
    /// Hardware bilinear upscaling/downscaling.
    Bilinear,
    /// AMD FidelityFX Super Resolution 1.0 (EASU + RCAS) upscaling.
    Fsr1,
}

/// Anti-aliasing strategy for the world and post-processing passes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AntiAliasing {
    /// No anti-aliasing (`sample_count = 1`, FXAA disabled).
    Off,
    /// Fast approximate anti-aliasing post pass (`sample_count = 1`).
    Fxaa,
    /// 4x multisample anti-aliasing (`sample_count = 4`, FXAA disabled).
    Msaa4x,
    /// 4x MSAA combined with an FXAA post pass (`sample_count = 4`).
    Msaa4xFxaa,
}

/// Block atlas sampling and anisotropic filtering mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextureFiltering {
    /// Nearest-neighbor texel sampling with linear mip blending (anisotropy 1).
    Nearest,
    /// Trilinear filtering across texels and mip levels (anisotropy 1).
    Trilinear,
    /// Trilinear filtering with 2x anisotropic clamping.
    Anisotropic2x,
    /// Trilinear filtering with 4x anisotropic clamping.
    Anisotropic4x,
    /// Trilinear filtering with 8x anisotropic clamping.
    Anisotropic8x,
    /// Trilinear filtering with 16x anisotropic clamping.
    Anisotropic16x,
}

impl TextureFiltering {
    /// Returns `(mag_filter, min_filter, mipmap_filter, anisotropy_clamp)` for a `wgpu::SamplerDescriptor`.
    ///
    /// WebGPU requires all three filter modes to be [`FilterMode::Linear`] whenever
    /// `anisotropy_clamp > 1`.
    pub fn sampler_params(self) -> (FilterMode, FilterMode, FilterMode, u16) {
        match self {
            Self::Nearest => (
                FilterMode::Nearest,
                FilterMode::Nearest,
                FilterMode::Linear,
                1,
            ),
            Self::Trilinear => (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                1,
            ),
            Self::Anisotropic2x => (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                2,
            ),
            Self::Anisotropic4x => (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                4,
            ),
            Self::Anisotropic8x => (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                8,
            ),
            Self::Anisotropic16x => (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                16,
            ),
        }
    }
}

/// Tone-mapping operator applied during final composition.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TonemapMode {
    /// Bypass tone mapping (linear clamp / pass-through).
    None,
    /// Reinhard global tone mapping.
    Reinhard,
    /// ACES fitted filmic tone mapping.
    Aces,
    /// AgX filmic tone mapping.
    Agx,
}

/// Bloom pass quality tier.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BloomQuality {
    /// Bloom disabled.
    Off,
    /// Low-cost bloom downsample chain.
    Low,
    /// Balanced bloom downsample/upsample chain.
    Medium,
    /// Full-quality bloom mip chain.
    High,
}

/// Screen-space vignette intensity preset.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VignetteQuality {
    /// Vignette disabled.
    Off,
    /// Subtle edge darkening.
    Low,
    /// Pronounced edge darkening.
    Medium,
}

/// Precipitation and weather particle detail level.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WeatherDetail {
    /// Weather particles disabled.
    Off,
    /// Reduced weather particle density.
    Low,
    /// Baseline weather particle density.
    Normal,
    /// Increased weather particle density.
    High,
}

/// Real-time cascaded shadow map quality tier.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShadowQuality {
    /// Real-time shadows disabled.
    Off,
    /// 2 cascades at 1024x1024 with 4-tap PCF.
    Low,
    /// 2 cascades at 2048x2048 with 8-tap PCF.
    Medium,
    /// 3 cascades at 2048x2048 with 12-tap PCF.
    High,
    /// 3 cascades at 4096x4096 with 16-tap PCF.
    Ultra,
}

impl ShadowQuality {
    /// Per-cascade shadow texture resolution in pixels (`1` when disabled).
    pub const fn resolution(self) -> u32 {
        match self {
            Self::Off => 1,
            Self::Low => 1024,
            Self::Medium => 2048,
            Self::High => 2048,
            Self::Ultra => 4096,
        }
    }

    /// Number of active shadow cascades (`0` when disabled).
    pub const fn cascade_count(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Low => 2,
            Self::Medium => 2,
            Self::High => 3,
            Self::Ultra => 3,
        }
    }

    /// Rotated Poisson-disk PCF tap count when soft shadows are enabled.
    pub const fn pcf_taps(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Low => 4,
            Self::Medium => 8,
            Self::High => 12,
            Self::Ultra => 16,
        }
    }

    /// Whether real-time shadow mapping is enabled.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Half-resolution raymarched volumetric sunlight (godrays) quality tier.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VolumetricQuality {
    /// Volumetric sunlight disabled.
    Off,
    /// 16 jittered raymarch steps.
    Low,
    /// 24 jittered raymarch steps.
    Medium,
    /// 36 jittered raymarch steps.
    High,
}

impl VolumetricQuality {
    /// Raymarch sample count per half-resolution pixel (`0` when disabled).
    pub const fn ray_steps(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Low => 16,
            Self::Medium => 24,
            Self::High => 36,
        }
    }

    /// Whether volumetric sunlight is requested.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Water surface shader & reflection mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WaterReflections {
    /// Classic procedural translucent water.
    Off,
    /// Animated ripples, Fresnel, underwater depth absorption, and sky/sun reflection.
    Sky,
    /// Sky reflection plus 24-step screen-space raymarched terrain reflections.
    Ssr,
    /// Sky reflection plus 48-step screen-space raymarched reflections with binary refinement.
    SsrHigh,
}

impl WaterReflections {
    /// Screen-space raymarch step count (`0` when SSR is not active).
    pub const fn ssr_steps(self) -> u32 {
        match self {
            Self::Off | Self::Sky => 0,
            Self::Ssr => 24,
            Self::SsrHigh => 48,
        }
    }

    /// Whether screen-space reflections are enabled (requires opaque color + depth snapshot).
    pub const fn uses_ssr(self) -> bool {
        matches!(self, Self::Ssr | Self::SsrHigh)
    }

    /// Whether shader-pack water shading (waves, depth absorption, Fresnel, reflections) is active.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Minimum real-time shadow distance in blocks.
pub const SHADOW_DISTANCE_MIN: u16 = 64;
/// Maximum real-time shadow distance in blocks.
pub const SHADOW_DISTANCE_MAX: u16 = 256;
/// Default real-time shadow distance in blocks.
pub const DEFAULT_SHADOW_DISTANCE: u16 = 128;

/// Minimum GPU resource scope that must be rebuilt for a [`GraphicsConfig`] transition.
///
/// Ordered from least invasive to most invasive so combined diffs can take the maximum.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReconfigScope {
    /// Configurations are identical; no GPU work is needed.
    None,
    /// Only uniform buffer parameters changed.
    UniformOnly,
    /// Block texture sampler (and its bind group) must be recreated.
    Sampler,
    /// Scaled offscreen render targets must be recreated.
    Targets,
    /// Offscreen render targets and sample-count/format-dependent pipelines must be rebuilt.
    PipelinesAndTargets,
}

/// Game-agnostic graphics and post-processing configuration.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GraphicsConfig {
    /// Internal render resolution multiplier relative to the surface (`0.50..=2.00`).
    pub render_scale: f32,
    /// Spatial upscaling filter when `render_scale != 1.0`.
    pub upscaling: UpscalingMode,
    /// Anti-aliasing mode.
    pub anti_aliasing: AntiAliasing,
    /// Block texture sampling and anisotropy mode.
    pub texture_filtering: TextureFiltering,
    /// Enables `Rgba16Float` HDR scene rendering when `true`.
    pub hdr: bool,
    /// Tone-mapping curve applied during composite.
    pub tonemap: TonemapMode,
    /// Bloom post-processing quality.
    pub bloom: BloomQuality,
    /// Post-process sharpening strength (`0.0..=1.0`).
    pub sharpness: f32,
    /// Display gamma adjustment (`0.70..=1.50`).
    pub gamma: f32,
    /// Screen-edge vignette preset.
    pub vignette: VignetteQuality,
    /// Enables smooth vertex ambient occlusion / lighting interpolation.
    pub smooth_lighting: bool,
    /// Enables distance fog in world shaders.
    pub fog_enabled: bool,
    /// Weather precipitation particle density tier.
    pub weather_detail: WeatherDetail,
    /// Enables dynamic directional sun/moon lighting and sky hemisphere ambient.
    pub dynamic_sunlight: bool,
    /// Real-time cascaded shadow map quality tier.
    pub shadows: ShadowQuality,
    /// Real-time shadow distance in blocks (`64..=256`).
    pub shadow_distance: u16,
    /// Enables rotated Poisson-disk PCF soft shadow filtering.
    pub soft_shadows: bool,
    /// Enables screen-space raycast contact shadows.
    pub contact_shadows: bool,
    /// Half-resolution raymarched volumetric sunlight (godrays) quality tier.
    pub volumetric_sunlight: VolumetricQuality,
    /// Water surface shader & reflection mode.
    pub water_reflections: WaterReflections,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self {
            render_scale: 1.0,
            upscaling: UpscalingMode::Fsr1,
            anti_aliasing: AntiAliasing::Off,
            texture_filtering: TextureFiltering::Nearest,
            hdr: false,
            tonemap: TonemapMode::None,
            bloom: BloomQuality::Off,
            sharpness: 0.0,
            gamma: 1.0,
            vignette: VignetteQuality::Off,
            smooth_lighting: true,
            fog_enabled: true,
            weather_detail: WeatherDetail::Normal,
            dynamic_sunlight: false,
            shadows: ShadowQuality::Off,
            shadow_distance: DEFAULT_SHADOW_DISTANCE,
            soft_shadows: true,
            contact_shadows: false,
            volumetric_sunlight: VolumetricQuality::Off,
            water_reflections: WaterReflections::Off,
        }
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

impl GraphicsConfig {
    /// Returns a copy with numeric parameters clamped to valid bounds.
    ///
    /// Non-finite floats (`NaN`, `±inf`) fall back to [`Self::default`] values.
    pub fn clamped(self) -> Self {
        let defaults = Self::default();
        Self {
            render_scale: clamp_finite(self.render_scale, 0.50, 2.00, defaults.render_scale),
            sharpness: clamp_finite(self.sharpness, 0.0, 1.0, defaults.sharpness),
            gamma: clamp_finite(self.gamma, 0.70, 1.50, defaults.gamma),
            shadow_distance: self
                .shadow_distance
                .clamp(SHADOW_DISTANCE_MIN, SHADOW_DISTANCE_MAX),
            ..self
        }
    }

    /// Classifies the GPU reconfiguration scope required to transition from `self` to `next`.
    pub fn diff(self, next: Self) -> ReconfigScope {
        if self == next {
            return ReconfigScope::None;
        }

        if self.hdr != next.hdr || self.sample_count() != next.sample_count() {
            return ReconfigScope::PipelinesAndTargets;
        }

        let mut scope = ReconfigScope::None;

        if self.render_scale != next.render_scale
            || self.shadows != next.shadows
            || self.needs_opaque_depth() != next.needs_opaque_depth()
            || self.needs_opaque_color_copy() != next.needs_opaque_color_copy()
            || self.volumetrics_active() != next.volumetrics_active()
        {
            scope = scope.max(ReconfigScope::Targets);
        }
        if self.texture_filtering != next.texture_filtering {
            scope = scope.max(ReconfigScope::Sampler);
        }
        if self.upscaling != next.upscaling
            || self.anti_aliasing != next.anti_aliasing
            || self.tonemap != next.tonemap
            || self.bloom != next.bloom
            || self.sharpness != next.sharpness
            || self.gamma != next.gamma
            || self.vignette != next.vignette
            || self.smooth_lighting != next.smooth_lighting
            || self.fog_enabled != next.fog_enabled
            || self.weather_detail != next.weather_detail
            || self.dynamic_sunlight != next.dynamic_sunlight
            || self.shadow_distance != next.shadow_distance
            || self.soft_shadows != next.soft_shadows
            || self.contact_shadows != next.contact_shadows
            || self.volumetric_sunlight != next.volumetric_sunlight
            || self.water_reflections != next.water_reflections
        {
            scope = scope.max(ReconfigScope::UniformOnly);
        }

        scope
    }

    /// Whether cascaded shadow maps are active.
    pub fn shadows_enabled(&self) -> bool {
        self.shadows.is_enabled()
    }

    /// Whether screen-space raycast contact shadows are active at runtime.
    pub fn contact_shadows_active(&self) -> bool {
        self.contact_shadows && (self.shadows.is_enabled() || self.dynamic_sunlight)
    }

    /// Whether half-res raymarched volumetric sunlight is active at runtime.
    pub fn volumetrics_active(&self) -> bool {
        self.volumetric_sunlight.is_enabled() && self.shadows.is_enabled()
    }

    /// Whether the post-opaque `R32Float` depth resolve texture is required.
    pub fn needs_opaque_depth(&self) -> bool {
        self.water_reflections.is_enabled()
            || self.contact_shadows_active()
            || self.volumetrics_active()
    }

    /// Whether an opaque color snapshot copy is required for screen-space water reflections.
    pub fn needs_opaque_color_copy(&self) -> bool {
        self.water_reflections.uses_ssr()
    }

    /// Whether any shader-pack lighting/shadow/reflection feature is active.
    pub fn shader_lighting_active(&self) -> bool {
        self.dynamic_sunlight || self.shadows.is_enabled() || self.water_reflections.is_enabled()
    }

    /// Offscreen scene color attachment format (`Rgba16Float` for HDR, `Rgba8UnormSrgb` for LDR).
    pub fn scene_format(&self) -> TextureFormat {
        if self.hdr {
            TextureFormat::Rgba16Float
        } else {
            TextureFormat::Rgba8UnormSrgb
        }
    }

    /// MSAA sample count for the scene color and depth targets (`4` or `1`).
    pub fn sample_count(&self) -> u32 {
        match self.anti_aliasing {
            AntiAliasing::Msaa4x | AntiAliasing::Msaa4xFxaa => 4,
            AntiAliasing::Off | AntiAliasing::Fxaa => 1,
        }
    }

    /// Whether the FXAA post-processing pass is enabled.
    pub fn fxaa_enabled(&self) -> bool {
        matches!(
            self.anti_aliasing,
            AntiAliasing::Fxaa | AntiAliasing::Msaa4xFxaa
        )
    }
}

/// Computes scaled offscreen render dimensions, clamping both axes to at least `1`.
///
/// `render_scale` is sanitized to `0.50..=2.00` (falling back to `1.0` if non-finite)
/// before scaling so zero-sized surfaces or extreme inputs never produce zero or overflowed targets.
pub fn scaled_dimensions(surface_w: u32, surface_h: u32, render_scale: f32) -> (u32, u32) {
    let scale = f64::from(clamp_finite(
        render_scale,
        0.50,
        2.00,
        GraphicsConfig::default().render_scale,
    ));
    let scale_axis = |dim: u32| -> u32 {
        (f64::from(dim) * scale)
            .round()
            .clamp(1.0, f64::from(u32::MAX)) as u32
    };
    (scale_axis(surface_w), scale_axis(surface_h))
}

/// Packs `smooth_lighting` (bit 0) and `hdr` (bit 1) as an exact integer `0.0..=3.0` for uniform transport.
pub fn pack_world_flags(smooth_lighting: bool, hdr: bool) -> f32 {
    let bits = u8::from(smooth_lighting) | (u8::from(hdr) << 1);
    f32::from(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::{FilterMode, TextureFormat};

    #[test]
    fn default_matches_behavior_neutral_baseline() {
        let cfg = GraphicsConfig::default();
        assert_eq!(cfg.render_scale, 1.0);
        assert_eq!(cfg.upscaling, UpscalingMode::Fsr1);
        assert_eq!(cfg.anti_aliasing, AntiAliasing::Off);
        assert_eq!(cfg.texture_filtering, TextureFiltering::Nearest);
        assert!(!cfg.hdr);
        assert_eq!(cfg.tonemap, TonemapMode::None);
        assert_eq!(cfg.bloom, BloomQuality::Off);
        assert_eq!(cfg.sharpness, 0.0);
        assert_eq!(cfg.gamma, 1.0);
        assert_eq!(cfg.vignette, VignetteQuality::Off);
        assert!(cfg.smooth_lighting);
        assert!(cfg.fog_enabled);
        assert_eq!(cfg.weather_detail, WeatherDetail::Normal);
        assert!(!cfg.dynamic_sunlight);
        assert_eq!(cfg.shadows, ShadowQuality::Off);
        assert_eq!(cfg.shadow_distance, DEFAULT_SHADOW_DISTANCE);
        assert!(cfg.soft_shadows);
        assert!(!cfg.contact_shadows);
        assert_eq!(cfg.volumetric_sunlight, VolumetricQuality::Off);
        assert_eq!(cfg.water_reflections, WaterReflections::Off);

        assert_eq!(cfg.scene_format(), TextureFormat::Rgba8UnormSrgb);
        assert_eq!(cfg.sample_count(), 1);
        assert!(!cfg.fxaa_enabled());
        assert!(!cfg.shadows_enabled());
        assert!(!cfg.contact_shadows_active());
        assert!(!cfg.volumetrics_active());
        assert!(!cfg.needs_opaque_depth());
        assert!(!cfg.needs_opaque_color_copy());
        assert!(!cfg.shader_lighting_active());
    }

    #[test]
    fn shader_enums_and_gating_helpers_match_design_tiers() {
        assert_eq!(ShadowQuality::Off.resolution(), 1);
        assert_eq!(ShadowQuality::Off.cascade_count(), 0);
        assert_eq!(ShadowQuality::Off.pcf_taps(), 0);
        assert_eq!(ShadowQuality::Low.resolution(), 1024);
        assert_eq!(ShadowQuality::Low.cascade_count(), 2);
        assert_eq!(ShadowQuality::Low.pcf_taps(), 4);
        assert_eq!(ShadowQuality::Medium.resolution(), 2048);
        assert_eq!(ShadowQuality::Medium.cascade_count(), 2);
        assert_eq!(ShadowQuality::Medium.pcf_taps(), 8);
        assert_eq!(ShadowQuality::High.resolution(), 2048);
        assert_eq!(ShadowQuality::High.cascade_count(), 3);
        assert_eq!(ShadowQuality::High.pcf_taps(), 12);
        assert_eq!(ShadowQuality::Ultra.resolution(), 4096);
        assert_eq!(ShadowQuality::Ultra.cascade_count(), 3);
        assert_eq!(ShadowQuality::Ultra.pcf_taps(), 16);

        assert_eq!(VolumetricQuality::Off.ray_steps(), 0);
        assert_eq!(VolumetricQuality::Low.ray_steps(), 16);
        assert_eq!(VolumetricQuality::Medium.ray_steps(), 24);
        assert_eq!(VolumetricQuality::High.ray_steps(), 36);

        assert_eq!(WaterReflections::Off.ssr_steps(), 0);
        assert_eq!(WaterReflections::Sky.ssr_steps(), 0);
        assert_eq!(WaterReflections::Ssr.ssr_steps(), 24);
        assert_eq!(WaterReflections::SsrHigh.ssr_steps(), 48);
        assert!(!WaterReflections::Sky.uses_ssr());
        assert!(WaterReflections::Ssr.uses_ssr());
        assert!(WaterReflections::SsrHigh.uses_ssr());

        // Volumetrics require shadows; contact shadows require shadows or dynamic sunlight.
        let orphan = GraphicsConfig {
            volumetric_sunlight: VolumetricQuality::High,
            contact_shadows: true,
            ..Default::default()
        };
        assert!(!orphan.volumetrics_active());
        assert!(!orphan.contact_shadows_active());
        assert!(!orphan.needs_opaque_depth());

        let with_sun = GraphicsConfig {
            dynamic_sunlight: true,
            contact_shadows: true,
            ..Default::default()
        };
        assert!(with_sun.contact_shadows_active());
        assert!(with_sun.needs_opaque_depth());
        assert!(!with_sun.needs_opaque_color_copy());

        let with_shadows = GraphicsConfig {
            shadows: ShadowQuality::Medium,
            volumetric_sunlight: VolumetricQuality::Low,
            water_reflections: WaterReflections::Ssr,
            ..Default::default()
        };
        assert!(with_shadows.volumetrics_active());
        assert!(with_shadows.needs_opaque_depth());
        assert!(with_shadows.needs_opaque_color_copy());
    }

    #[test]
    fn shader_config_clamping_and_reconfig_scopes() {
        let low = GraphicsConfig {
            shadow_distance: 10,
            ..Default::default()
        }
        .clamped();
        assert_eq!(low.shadow_distance, SHADOW_DISTANCE_MIN);

        let high = GraphicsConfig {
            shadow_distance: 1024,
            ..Default::default()
        }
        .clamped();
        assert_eq!(high.shadow_distance, SHADOW_DISTANCE_MAX);

        let base = GraphicsConfig::default();
        assert_eq!(
            base.diff(GraphicsConfig {
                dynamic_sunlight: true,
                ..base
            }),
            ReconfigScope::UniformOnly
        );

        let with_shadows = GraphicsConfig {
            shadows: ShadowQuality::Medium,
            ..base
        };
        assert_eq!(base.diff(with_shadows), ReconfigScope::Targets);
        assert_eq!(
            with_shadows.diff(GraphicsConfig {
                shadow_distance: 192,
                soft_shadows: false,
                ..with_shadows
            }),
            ReconfigScope::UniformOnly
        );
        assert_eq!(
            with_shadows.diff(GraphicsConfig {
                volumetric_sunlight: VolumetricQuality::Low,
                ..with_shadows
            }),
            ReconfigScope::Targets
        );
        let with_vol = GraphicsConfig {
            volumetric_sunlight: VolumetricQuality::Low,
            ..with_shadows
        };
        assert_eq!(
            with_vol.diff(GraphicsConfig {
                volumetric_sunlight: VolumetricQuality::High,
                ..with_shadows
            }),
            ReconfigScope::UniformOnly
        );
        assert_eq!(
            base.diff(GraphicsConfig {
                water_reflections: WaterReflections::Sky,
                ..base
            }),
            ReconfigScope::Targets
        );
        let with_sky = GraphicsConfig {
            water_reflections: WaterReflections::Sky,
            ..base
        };
        assert_eq!(
            with_sky.diff(GraphicsConfig {
                water_reflections: WaterReflections::Ssr,
                ..base
            }),
            ReconfigScope::Targets
        );
        let with_ssr = GraphicsConfig {
            water_reflections: WaterReflections::Ssr,
            ..base
        };
        assert_eq!(
            with_ssr.diff(GraphicsConfig {
                water_reflections: WaterReflections::SsrHigh,
                ..base
            }),
            ReconfigScope::UniformOnly
        );
    }

    #[test]
    fn helpers_report_hdr_msaa_and_fxaa_correctly() {
        let mut cfg = GraphicsConfig {
            hdr: true,
            ..Default::default()
        };
        assert_eq!(cfg.scene_format(), TextureFormat::Rgba16Float);

        cfg.anti_aliasing = AntiAliasing::Off;
        assert_eq!(cfg.sample_count(), 1);
        assert!(!cfg.fxaa_enabled());

        cfg.anti_aliasing = AntiAliasing::Fxaa;
        assert_eq!(cfg.sample_count(), 1);
        assert!(cfg.fxaa_enabled());

        cfg.anti_aliasing = AntiAliasing::Msaa4x;
        assert_eq!(cfg.sample_count(), 4);
        assert!(!cfg.fxaa_enabled());

        cfg.anti_aliasing = AntiAliasing::Msaa4xFxaa;
        assert_eq!(cfg.sample_count(), 4);
        assert!(cfg.fxaa_enabled());
    }

    #[test]
    fn clamped_handles_out_of_range_and_non_finite_inputs() {
        let low = GraphicsConfig {
            render_scale: 0.1,
            sharpness: -0.5,
            gamma: 0.2,
            ..Default::default()
        }
        .clamped();
        assert_eq!(low.render_scale, 0.50);
        assert_eq!(low.sharpness, 0.0);
        assert_eq!(low.gamma, 0.70);

        let high = GraphicsConfig {
            render_scale: 4.0,
            sharpness: 2.5,
            gamma: 3.0,
            ..Default::default()
        }
        .clamped();
        assert_eq!(high.render_scale, 2.00);
        assert_eq!(high.sharpness, 1.0);
        assert_eq!(high.gamma, 1.50);

        let valid = GraphicsConfig {
            render_scale: 0.75,
            sharpness: 0.45,
            gamma: 1.15,
            hdr: true,
            ..Default::default()
        }
        .clamped();
        assert_eq!(valid.render_scale, 0.75);
        assert_eq!(valid.sharpness, 0.45);
        assert_eq!(valid.gamma, 1.15);
        assert!(valid.hdr);

        let nan = GraphicsConfig {
            render_scale: f32::NAN,
            sharpness: f32::NAN,
            gamma: f32::NAN,
            ..Default::default()
        }
        .clamped();
        assert_eq!(nan.render_scale, 1.0);
        assert_eq!(nan.sharpness, 0.0);
        assert_eq!(nan.gamma, 1.0);

        let inf = GraphicsConfig {
            render_scale: f32::INFINITY,
            sharpness: f32::NEG_INFINITY,
            gamma: f32::INFINITY,
            ..Default::default()
        }
        .clamped();
        assert_eq!(inf.render_scale, 1.0);
        assert_eq!(inf.sharpness, 0.0);
        assert_eq!(inf.gamma, 1.0);
    }

    #[test]
    fn scaled_dimensions_clamps_output_and_handles_extreme_scales() {
        assert_eq!(scaled_dimensions(0, 0, 0.5), (1, 1));
        assert_eq!(scaled_dimensions(1920, 1080, 0.75), (1440, 810));
        assert_eq!(scaled_dimensions(1, 1, 0.5), (1, 1));
        assert_eq!(scaled_dimensions(0, 1080, 1.0), (1, 1080));
        assert_eq!(scaled_dimensions(1920, 0, 1.0), (1920, 1));
        assert_eq!(scaled_dimensions(100, 200, f32::NAN), (100, 200));
        assert_eq!(scaled_dimensions(100, 200, f32::INFINITY), (100, 200));
        assert_eq!(scaled_dimensions(100, 200, -10.0), (50, 100));
        assert_eq!(scaled_dimensions(100, 200, 100.0), (200, 400));
        assert_eq!(
            scaled_dimensions(u32::MAX, u32::MAX, 2.0),
            (u32::MAX, u32::MAX)
        );
    }

    #[test]
    fn texture_filtering_sampler_params_satisfies_webgpu_validation() {
        let all = [
            TextureFiltering::Nearest,
            TextureFiltering::Trilinear,
            TextureFiltering::Anisotropic2x,
            TextureFiltering::Anisotropic4x,
            TextureFiltering::Anisotropic8x,
            TextureFiltering::Anisotropic16x,
        ];

        assert_eq!(
            TextureFiltering::Nearest.sampler_params(),
            (
                FilterMode::Nearest,
                FilterMode::Nearest,
                FilterMode::Linear,
                1
            )
        );
        assert_eq!(
            TextureFiltering::Trilinear.sampler_params(),
            (
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                1
            )
        );
        assert_eq!(TextureFiltering::Anisotropic2x.sampler_params().3, 2);
        assert_eq!(TextureFiltering::Anisotropic4x.sampler_params().3, 4);
        assert_eq!(TextureFiltering::Anisotropic8x.sampler_params().3, 8);
        assert_eq!(TextureFiltering::Anisotropic16x.sampler_params().3, 16);

        for mode in all {
            let (mag, min, mip, anisotropy) = mode.sampler_params();
            assert!(anisotropy >= 1);
            if anisotropy > 1 {
                assert_eq!(mag, FilterMode::Linear);
                assert_eq!(min, FilterMode::Linear);
                assert_eq!(mip, FilterMode::Linear);
            }
        }
    }

    #[test]
    fn diff_classifies_all_reconfig_scopes() {
        let base = GraphicsConfig::default();
        assert_eq!(base.diff(base), ReconfigScope::None);

        let uniform_changes = [
            GraphicsConfig {
                tonemap: TonemapMode::Aces,
                ..base
            },
            GraphicsConfig { gamma: 1.2, ..base },
            GraphicsConfig {
                vignette: VignetteQuality::Medium,
                ..base
            },
            GraphicsConfig {
                sharpness: 0.5,
                ..base
            },
            GraphicsConfig {
                smooth_lighting: false,
                ..base
            },
            GraphicsConfig {
                fog_enabled: false,
                ..base
            },
            GraphicsConfig {
                weather_detail: WeatherDetail::High,
                ..base
            },
            GraphicsConfig {
                upscaling: UpscalingMode::Bilinear,
                ..base
            },
            GraphicsConfig {
                bloom: BloomQuality::Low,
                ..base
            },
            GraphicsConfig {
                anti_aliasing: AntiAliasing::Fxaa,
                ..base
            },
        ];
        for changed in uniform_changes {
            assert_eq!(base.diff(changed), ReconfigScope::UniformOnly);
            assert_eq!(changed.diff(base), ReconfigScope::UniformOnly);
        }

        let msaa = GraphicsConfig {
            anti_aliasing: AntiAliasing::Msaa4x,
            ..base
        };
        let msaa_fxaa = GraphicsConfig {
            anti_aliasing: AntiAliasing::Msaa4xFxaa,
            ..base
        };
        assert_eq!(msaa.diff(msaa_fxaa), ReconfigScope::UniformOnly);
        assert_eq!(msaa_fxaa.diff(msaa), ReconfigScope::UniformOnly);

        let sampler_changed = GraphicsConfig {
            texture_filtering: TextureFiltering::Anisotropic8x,
            ..base
        };
        assert_eq!(base.diff(sampler_changed), ReconfigScope::Sampler);

        let targets_changed = GraphicsConfig {
            render_scale: 0.75,
            ..base
        };
        assert_eq!(base.diff(targets_changed), ReconfigScope::Targets);

        let hdr_changed = GraphicsConfig { hdr: true, ..base };
        assert_eq!(base.diff(hdr_changed), ReconfigScope::PipelinesAndTargets);

        let fxaa = GraphicsConfig {
            anti_aliasing: AntiAliasing::Fxaa,
            ..base
        };
        for a in [base, fxaa] {
            for b in [msaa, msaa_fxaa] {
                assert_eq!(a.diff(b), ReconfigScope::PipelinesAndTargets);
                assert_eq!(b.diff(a), ReconfigScope::PipelinesAndTargets);
            }
        }

        // Combined changes take the heaviest scope.
        let sampler_and_gamma = GraphicsConfig {
            gamma: 1.1,
            texture_filtering: TextureFiltering::Trilinear,
            ..base
        };
        assert_eq!(base.diff(sampler_and_gamma), ReconfigScope::Sampler);

        let targets_and_sampler = GraphicsConfig {
            render_scale: 1.5,
            texture_filtering: TextureFiltering::Trilinear,
            ..base
        };
        assert_eq!(base.diff(targets_and_sampler), ReconfigScope::Targets);

        let hdr_and_scale = GraphicsConfig {
            hdr: true,
            render_scale: 0.5,
            ..base
        };
        assert_eq!(base.diff(hdr_and_scale), ReconfigScope::PipelinesAndTargets);
    }

    #[test]
    fn pack_world_flags_covers_all_four_pairs_distinctly() {
        let cases = [
            (false, false, 0.0_f32),
            (true, false, 1.0_f32),
            (false, true, 2.0_f32),
            (true, true, 3.0_f32),
        ];

        let mut values = Vec::new();
        for (smooth_lighting, hdr, expected) in cases {
            let packed = pack_world_flags(smooth_lighting, hdr);
            assert_eq!(packed, expected);
            assert_eq!(packed.fract(), 0.0);
            assert!(!values.contains(&packed));
            values.push(packed);
        }
    }
}
