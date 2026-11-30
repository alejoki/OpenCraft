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

        if self.render_scale != next.render_scale {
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
        {
            scope = scope.max(ReconfigScope::UniformOnly);
        }

        scope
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

        assert_eq!(cfg.scene_format(), TextureFormat::Rgba8UnormSrgb);
        assert_eq!(cfg.sample_count(), 1);
        assert!(!cfg.fxaa_enabled());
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
