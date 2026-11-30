pub mod keybind;

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub use opencraft_gfx::config::{
    AntiAliasing, BloomQuality, GraphicsConfig, ShadowQuality, TextureFiltering, TonemapMode,
    UpscalingMode, VignetteQuality, VolumetricQuality, WaterReflections, WeatherDetail,
};
use winit::keyboard::KeyCode;

/// Default settings file path, for S04's wiring to use.
pub const DEFAULT_SETTINGS_PATH: &str = "settings.toml";

/// Inclusive lower bound for `mouse.sensitivity` (f64): values below this
/// clamp up on load and on menu adjustment. Public so the S04 settings menu
/// clamps its live adjustments through the same single source of truth.
pub const SENSITIVITY_MIN: f64 = 0.0001;
/// Inclusive upper bound for `mouse.sensitivity` (f64); see `SENSITIVITY_MIN`.
pub const SENSITIVITY_MAX: f64 = 0.01;
/// Inclusive lower bound for `video.fov` in degrees (f64): values below this
/// clamp up on load and on menu adjustment. Public so the S04 settings menu
/// clamps its live FOV adjustments through the same single source of truth.
pub const FOV_MIN: f64 = 30.0;
/// Inclusive upper bound for `video.fov` in degrees (f64); see `FOV_MIN`.
pub const FOV_MAX: f64 = 120.0;
/// Inclusive lower bound for `video.render_distance` in chunks. Matches
/// `WorldManager`'s own clamp so settings and streaming agree exactly.
pub const RENDER_DISTANCE_MIN: i32 = 4;
/// Inclusive upper bound for `video.render_distance` in chunks.
pub const RENDER_DISTANCE_MAX: i32 = 64;
/// The default render distance in chunks: the fresh-world value.
pub const DEFAULT_RENDER_DISTANCE: i32 = 16;
/// Inclusive lower bound for `audio.volume` in percent: values below this
/// clamp up on load. Public so the settings menu clamps its live
/// adjustments through the same single source of truth.
pub const VOLUME_MIN: i32 = 0;
/// Inclusive upper bound for `audio.volume` in percent; see `VOLUME_MIN`.
pub const VOLUME_MAX: i32 = 100;
/// Menu adjustment granularity for `audio.volume` in percent. Load-time
/// values are not required to be a multiple of this.
pub const VOLUME_STEP: i32 = 10;
/// The default volume in percent: a default save omits the `[audio]` section.
pub const DEFAULT_VOLUME: u8 = 100;
/// Inclusive lower bound for `video.render_scale` in percent.
pub const RENDER_SCALE_MIN: i32 = 50;
/// Inclusive upper bound for `video.render_scale` in percent.
pub const RENDER_SCALE_MAX: i32 = 200;
/// Menu adjustment granularity for `video.render_scale` in percent.
pub const RENDER_SCALE_STEP: i32 = 5;
/// Default render scale in percent: 100% (native scaled resolution).
pub const DEFAULT_RENDER_SCALE_PCT: u16 = 100;
/// Inclusive lower bound for `post_processing.sharpness` in percent.
pub const SHARPNESS_MIN: i32 = 0;
/// Inclusive upper bound for `post_processing.sharpness` in percent.
pub const SHARPNESS_MAX: i32 = 100;
/// Menu adjustment granularity for `post_processing.sharpness` in percent.
pub const SHARPNESS_STEP: i32 = 5;
/// Default sharpening strength in percent (RCAS off).
pub const DEFAULT_SHARPNESS_PCT: u8 = 0;
/// Inclusive lower bound for `post_processing.gamma`.
pub const GAMMA_MIN: f64 = 0.70;
/// Inclusive upper bound for `post_processing.gamma`.
pub const GAMMA_MAX: f64 = 1.50;
/// Menu adjustment granularity for `post_processing.gamma`.
pub const GAMMA_STEP: f32 = 0.05;
/// Default display gamma adjustment (`1.0`).
pub const DEFAULT_GAMMA: f32 = 1.0;
/// Inclusive lower bound for `shaders.shadow_distance` in blocks.
pub const SHADOW_DISTANCE_MIN: i32 = 64;
/// Inclusive upper bound for `shaders.shadow_distance` in blocks.
pub const SHADOW_DISTANCE_MAX: i32 = 256;
/// Menu adjustment granularity for `shaders.shadow_distance` in blocks.
pub const SHADOW_DISTANCE_STEP: i32 = 16;
/// Default shadow distance in blocks (`128`).
pub const DEFAULT_SHADOW_DISTANCE: u16 = 128;
/// Frame rate limit presets in FPS (`0` means Unlimited).
pub const FRAME_LIMIT_PRESETS: [u32; 8] = [0, 30, 60, 90, 120, 144, 165, 240];
/// Standard 16:9 display resolution presets.
pub const STANDARD_RESOLUTIONS: [(u32, u32); 5] = [
    (1280, 720),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];

const FRAME_LIMIT_MIN: i32 = 0;
const FRAME_LIMIT_MAX: i32 = 1000;
const RESOLUTION_MIN: i32 = 1;
const RESOLUTION_MAX: i32 = 16_384;

/// Presentation mode for the application window.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Windowed,
    Borderless,
    Fullscreen,
}

/// Target display resolution for `Windowed` and `Fullscreen` modes.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Resolution {
    #[default]
    Native,
    Custom {
        width: u32,
        height: u32,
    },
}

/// Quality preset tiers for graphics and post-processing settings.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum GraphicsPreset {
    Low,
    Medium,
    High,
    Ultra,
    #[default]
    Custom,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct PresetSpec {
    render_distance: i32,
    render_scale_pct: u16,
    upscaling: UpscalingMode,
    sharpness_pct: u8,
    anti_aliasing: AntiAliasing,
    texture_filtering: TextureFiltering,
    hdr: bool,
    tonemap: TonemapMode,
    bloom: BloomQuality,
    vignette: VignetteQuality,
    smooth_lighting: bool,
    fog_enabled: bool,
    weather_detail: WeatherDetail,
    dynamic_sunlight: bool,
    shadows: ShadowQuality,
    shadow_distance: u16,
    soft_shadows: bool,
    contact_shadows: bool,
    volumetric_sunlight: VolumetricQuality,
    water_reflections: WaterReflections,
}

impl GraphicsPreset {
    fn spec(self) -> Option<PresetSpec> {
        match self {
            Self::Low => Some(PresetSpec {
                render_distance: 8,
                render_scale_pct: 75,
                upscaling: UpscalingMode::Fsr1,
                sharpness_pct: 30,
                anti_aliasing: AntiAliasing::Off,
                texture_filtering: TextureFiltering::Nearest,
                hdr: false,
                tonemap: TonemapMode::None,
                bloom: BloomQuality::Off,
                vignette: VignetteQuality::Off,
                smooth_lighting: false,
                fog_enabled: true,
                weather_detail: WeatherDetail::Low,
                dynamic_sunlight: false,
                shadows: ShadowQuality::Off,
                shadow_distance: 64,
                soft_shadows: false,
                contact_shadows: false,
                volumetric_sunlight: VolumetricQuality::Off,
                water_reflections: WaterReflections::Off,
            }),
            Self::Medium => Some(PresetSpec {
                render_distance: 16,
                render_scale_pct: 100,
                upscaling: UpscalingMode::Fsr1,
                sharpness_pct: 0,
                anti_aliasing: AntiAliasing::Fxaa,
                texture_filtering: TextureFiltering::Trilinear,
                hdr: false,
                tonemap: TonemapMode::None,
                bloom: BloomQuality::Off,
                vignette: VignetteQuality::Off,
                smooth_lighting: true,
                fog_enabled: true,
                weather_detail: WeatherDetail::Normal,
                dynamic_sunlight: true,
                shadows: ShadowQuality::Low,
                shadow_distance: 96,
                soft_shadows: true,
                contact_shadows: false,
                volumetric_sunlight: VolumetricQuality::Off,
                water_reflections: WaterReflections::Sky,
            }),
            Self::High => Some(PresetSpec {
                render_distance: 24,
                render_scale_pct: 100,
                upscaling: UpscalingMode::Fsr1,
                sharpness_pct: 10,
                anti_aliasing: AntiAliasing::Msaa4x,
                texture_filtering: TextureFiltering::Anisotropic8x,
                hdr: true,
                tonemap: TonemapMode::Aces,
                bloom: BloomQuality::Low,
                vignette: VignetteQuality::Low,
                smooth_lighting: true,
                fog_enabled: true,
                weather_detail: WeatherDetail::Normal,
                dynamic_sunlight: true,
                shadows: ShadowQuality::High,
                shadow_distance: 128,
                soft_shadows: true,
                contact_shadows: true,
                volumetric_sunlight: VolumetricQuality::Medium,
                water_reflections: WaterReflections::Ssr,
            }),
            Self::Ultra => Some(PresetSpec {
                render_distance: 36,
                render_scale_pct: 100,
                upscaling: UpscalingMode::Fsr1,
                sharpness_pct: 15,
                anti_aliasing: AntiAliasing::Msaa4xFxaa,
                texture_filtering: TextureFiltering::Anisotropic16x,
                hdr: true,
                tonemap: TonemapMode::Agx,
                bloom: BloomQuality::Medium,
                vignette: VignetteQuality::Low,
                smooth_lighting: true,
                fog_enabled: true,
                weather_detail: WeatherDetail::High,
                dynamic_sunlight: true,
                shadows: ShadowQuality::Ultra,
                shadow_distance: 192,
                soft_shadows: true,
                contact_shadows: true,
                volumetric_sunlight: VolumetricQuality::High,
                water_reflections: WaterReflections::SsrHigh,
            }),
            Self::Custom => None,
        }
    }
}

/// Player keybind preferences, mirroring `InputState` in
/// `src/player/physics.rs`: exactly one physical key per action.
///
/// NOTE: today `src/main.rs` treats `ShiftLeft | ShiftRight` as an equivalent
/// pair for crouch and `ControlLeft | ControlRight` for sprint. The settings
/// model binds exactly one `KeyCode` per action; once S04 wires this in, the
/// un-bound twin stops working. Intentional narrowing, documented here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keybinds {
    pub forward: KeyCode,
    pub backward: KeyCode,
    pub left: KeyCode,
    pub right: KeyCode,
    pub jump_or_up: KeyCode,
    pub crouch_or_down: KeyCode,
    pub sprint: KeyCode,
}

impl Default for Keybinds {
    /// Matches today's hardcoded bindings in `src/main.rs`.
    fn default() -> Self {
        Self {
            forward: KeyCode::KeyW,
            backward: KeyCode::KeyS,
            left: KeyCode::KeyA,
            right: KeyCode::KeyD,
            jump_or_up: KeyCode::Space,
            crouch_or_down: KeyCode::ShiftLeft,
            sprint: KeyCode::ControlLeft,
        }
    }
}

/// Full player preferences. Defaults equal today's hardcoded values so the
/// S04 wiring swap is behavior-neutral: sensitivity 0.0022
/// (`src/main.rs` device_event), FOV 75.0 (`src/player/camera.rs`
/// `Camera::new`), render distance 16 (`WorldSession::new_session`),
/// fullscreen false, vsync false (`opencraft-gfx` prefers
/// Immediate -> no vsync).
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub keybinds: Keybinds,
    pub mouse_sensitivity: f32,
    pub fov_degrees: f32,
    pub render_distance: i32,
    pub fullscreen: bool,
    pub vsync: bool,
    /// Ordered, enabled texture pack folder names under `packs/`. Empty
    /// means the built-in Default textures only, so a default save contains
    /// no `[packs]` section at all (byte-identical to the pre-S03 format).
    /// Later entries apply later in the stack; until the Packs screen lands
    /// (T07), the first entry is the legacy single-pack selection.
    pub pack_stack: Vec<String>,
    /// Master volume in percent (0..=100). 100 is the default, so a default
    /// save contains no `[audio]` section at all. Clamped on load; the menu
    /// clamps live adjustments against `VOLUME_MIN`/`VOLUME_MAX`.
    pub volume: u8,
    pub window_mode: WindowMode,
    pub resolution: Resolution,
    pub frame_limit: u32,
    pub render_scale_pct: u16,
    pub upscaling: UpscalingMode,
    pub anti_aliasing: AntiAliasing,
    pub texture_filtering: TextureFiltering,
    pub smooth_lighting: bool,
    pub fog_enabled: bool,
    pub weather_detail: WeatherDetail,
    pub hdr: bool,
    pub tonemap: TonemapMode,
    pub bloom: BloomQuality,
    pub sharpness_pct: u8,
    pub gamma: f32,
    pub vignette: VignetteQuality,
    pub dynamic_sunlight: bool,
    pub shadows: ShadowQuality,
    pub shadow_distance: u16,
    pub soft_shadows: bool,
    pub contact_shadows: bool,
    pub volumetric_sunlight: VolumetricQuality,
    pub water_reflections: WaterReflections,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            keybinds: Keybinds::default(),
            mouse_sensitivity: 0.0022,
            fov_degrees: 75.0,
            render_distance: DEFAULT_RENDER_DISTANCE,
            fullscreen: false,
            vsync: false,
            pack_stack: Vec::new(),
            volume: DEFAULT_VOLUME,
            window_mode: WindowMode::Windowed,
            resolution: Resolution::Native,
            frame_limit: 0,
            render_scale_pct: DEFAULT_RENDER_SCALE_PCT,
            upscaling: UpscalingMode::Fsr1,
            anti_aliasing: AntiAliasing::Off,
            texture_filtering: TextureFiltering::Nearest,
            smooth_lighting: true,
            fog_enabled: true,
            weather_detail: WeatherDetail::Normal,
            hdr: false,
            tonemap: TonemapMode::None,
            bloom: BloomQuality::Off,
            sharpness_pct: DEFAULT_SHARPNESS_PCT,
            gamma: DEFAULT_GAMMA,
            vignette: VignetteQuality::Off,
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

/// Structured load-time fallback data: which field fell back and why.
/// Returned by value (no logging framework in this slice) so S04 can
/// display which field fell back and the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsWarning {
    pub field: String,
    pub reason: String,
}

/// One duplicate-keybind conflict: the colliding action names and the
/// shared `KeyCode`. Returned as data (not logged) so the loader can warn
/// without blocking launch and S04's rebind flow can reject duplicate
/// assignments from the same one function.
#[derive(Clone, Debug, PartialEq)]
pub struct KeybindConflict {
    pub actions: Vec<&'static str>,
    pub key: KeyCode,
}

/// Append `.bak` to the full file name (`settings.toml` ->
/// `settings.toml.bak`), unlike `with_extension` which would turn `foo.cfg`
/// into `foo.bak`.
fn backup_path(path: &Path) -> PathBuf {
    let mut raw = path.as_os_str().to_owned();
    raw.push(".bak");
    PathBuf::from(raw)
}

/// True when `bytes` are not valid UTF-8 TOML. Mirrors the loader's validity
/// oracle so invalid-UTF-8 files (which `read_to_string` rejects) count as
/// unparseable too.
fn is_unparseable(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Err(_) => true,
        Ok(text) => toml::from_str::<toml::Value>(text).is_err(),
    }
}

/// Copy an existing unparseable settings file to `<path>.bak` exactly once.
///
/// A missing target is fine (no backup is created); a failed read or copy is
/// returned so the caller can abort before the atomic rename destroys the
/// original. `fs::copy` (not `rename`) keeps the original in place until the
/// rename replaces it, so a crash between copy and rename loses nothing.
fn preserve_unparseable_settings(path: &Path) -> std::io::Result<()> {
    if backup_path(path).exists() {
        return Ok(());
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_unparseable(&bytes) {
        fs::copy(path, backup_path(path))?;
    }
    Ok(())
}

impl Settings {
    /// Convert display, quality, and post-processing preferences into a
    /// game-agnostic [`GraphicsConfig`] clamped to valid bounds.
    pub fn to_graphics_config(&self) -> GraphicsConfig {
        GraphicsConfig {
            render_scale: f32::from(self.render_scale_pct) / 100.0,
            upscaling: self.upscaling,
            anti_aliasing: self.anti_aliasing,
            texture_filtering: self.texture_filtering,
            hdr: self.hdr,
            tonemap: self.tonemap,
            bloom: self.bloom,
            sharpness: f32::from(self.sharpness_pct) / 100.0,
            gamma: self.gamma,
            vignette: self.vignette,
            smooth_lighting: self.smooth_lighting,
            fog_enabled: self.fog_enabled,
            weather_detail: self.weather_detail,
            dynamic_sunlight: self.dynamic_sunlight,
            shadows: self.shadows,
            shadow_distance: self.shadow_distance,
            soft_shadows: self.soft_shadows,
            contact_shadows: self.contact_shadows,
            volumetric_sunlight: self.volumetric_sunlight,
            water_reflections: self.water_reflections,
        }
        .clamped()
    }

    fn preset_spec(&self) -> PresetSpec {
        PresetSpec {
            render_distance: self.render_distance,
            render_scale_pct: self.render_scale_pct,
            upscaling: self.upscaling,
            sharpness_pct: self.sharpness_pct,
            anti_aliasing: self.anti_aliasing,
            texture_filtering: self.texture_filtering,
            hdr: self.hdr,
            tonemap: self.tonemap,
            bloom: self.bloom,
            vignette: self.vignette,
            smooth_lighting: self.smooth_lighting,
            fog_enabled: self.fog_enabled,
            weather_detail: self.weather_detail,
            dynamic_sunlight: self.dynamic_sunlight,
            shadows: self.shadows,
            shadow_distance: self.shadow_distance,
            soft_shadows: self.soft_shadows,
            contact_shadows: self.contact_shadows,
            volumetric_sunlight: self.volumetric_sunlight,
            water_reflections: self.water_reflections,
        }
    }

    /// Apply a quality preset, leaving display preferences (`window_mode`,
    /// `resolution`, `fullscreen`, `vsync`, `frame_limit`, `fov_degrees`),
    /// `gamma`, and player preferences untouched. `GraphicsPreset::Custom` is
    /// a no-op.
    pub fn apply_preset(&mut self, preset: GraphicsPreset) {
        let Some(spec) = preset.spec() else {
            return;
        };
        self.render_distance = spec.render_distance;
        self.render_scale_pct = spec.render_scale_pct;
        self.upscaling = spec.upscaling;
        self.sharpness_pct = spec.sharpness_pct;
        self.anti_aliasing = spec.anti_aliasing;
        self.texture_filtering = spec.texture_filtering;
        self.hdr = spec.hdr;
        self.tonemap = spec.tonemap;
        self.bloom = spec.bloom;
        self.vignette = spec.vignette;
        self.smooth_lighting = spec.smooth_lighting;
        self.fog_enabled = spec.fog_enabled;
        self.weather_detail = spec.weather_detail;
        self.dynamic_sunlight = spec.dynamic_sunlight;
        self.shadows = spec.shadows;
        self.shadow_distance = spec.shadow_distance;
        self.soft_shadows = spec.soft_shadows;
        self.contact_shadows = spec.contact_shadows;
        self.volumetric_sunlight = spec.volumetric_sunlight;
        self.water_reflections = spec.water_reflections;
    }

    /// Detect whether all preset-controlled fields match `Low`, `Medium`,
    /// `High`, or `Ultra`, returning `GraphicsPreset::Custom` otherwise.
    pub fn detected_preset(&self) -> GraphicsPreset {
        let current = self.preset_spec();
        [
            GraphicsPreset::Low,
            GraphicsPreset::Medium,
            GraphicsPreset::High,
            GraphicsPreset::Ultra,
        ]
        .into_iter()
        .find(|preset| preset.spec() == Some(current))
        .unwrap_or(GraphicsPreset::Custom)
    }

    /// Scan the 7 keybind actions and report one conflict per duplicated
    /// `KeyCode`, listing the actions sharing it. Empty for the defaults.
    pub fn validate_keybinds(&self) -> Vec<KeybindConflict> {
        let Keybinds {
            forward,
            backward,
            left,
            right,
            jump_or_up,
            crouch_or_down,
            sprint,
        } = self.keybinds;
        let actions: [(&'static str, KeyCode); 7] = [
            ("forward", forward),
            ("backward", backward),
            ("left", left),
            ("right", right),
            ("jump_or_up", jump_or_up),
            ("crouch_or_down", crouch_or_down),
            ("sprint", sprint),
        ];

        // Group action names by shared KeyCode, preserving declaration
        // order; any group larger than one is a conflict.
        let mut groups: Vec<(KeyCode, Vec<&'static str>)> = Vec::new();
        for (name, code) in actions {
            match groups.iter_mut().find(|(key, _)| *key == code) {
                Some((_, names)) => names.push(name),
                None => groups.push((code, vec![name])),
            }
        }

        groups
            .into_iter()
            .filter(|(_, names)| names.len() > 1)
            .map(|(key, names)| KeybindConflict {
                actions: names,
                key,
            })
            .collect()
    }

    /// Atomically save settings to `path` as TOML in the documented format.
    ///
    /// Serialized through a private Serialize-only mirror (never
    /// Deserialize: loading goes through the two-phase per-field-fallback
    /// parser so a bad field can never abort its siblings). Writes to a
    /// `.toml.tmp` sibling, syncs, then renames over the target (the
    /// pattern from `src/world/persistence.rs save_world_to_path`), so a
    /// crash mid-save cannot corrupt the previous file. Before the atomic
    /// write, an existing target that is not valid UTF-8 TOML is copied once
    /// to `<path>.bak` (skipped when that backup already exists); a missing
    /// target creates no backup, and a failed read/copy aborts the save so a
    /// hand-edited typo is never destroyed. IO failures bubble as
    /// `std::io::Result`.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let defaults = Settings::default();
        let (res_w, res_h) = match self.resolution {
            Resolution::Native => (None, None),
            Resolution::Custom { width, height } => (Some(width), Some(height)),
        };
        let graphics = GraphicsToml {
            anti_aliasing: (self.anti_aliasing != defaults.anti_aliasing)
                .then(|| enum_to_str(ANTI_ALIASING_STRINGS, &self.anti_aliasing)),
            texture_filtering: (self.texture_filtering != defaults.texture_filtering)
                .then(|| enum_to_str(TEXTURE_FILTERING_STRINGS, &self.texture_filtering)),
            smooth_lighting: (self.smooth_lighting != defaults.smooth_lighting)
                .then_some(self.smooth_lighting),
            fog: (self.fog_enabled != defaults.fog_enabled).then_some(self.fog_enabled),
            weather_detail: (self.weather_detail != defaults.weather_detail)
                .then(|| enum_to_str(WEATHER_DETAIL_STRINGS, &self.weather_detail)),
        };
        let post_processing = PostProcessingToml {
            hdr: (self.hdr != defaults.hdr).then_some(self.hdr),
            tonemap: (self.tonemap != defaults.tonemap)
                .then(|| enum_to_str(TONEMAP_STRINGS, &self.tonemap)),
            bloom: (self.bloom != defaults.bloom).then(|| enum_to_str(BLOOM_STRINGS, &self.bloom)),
            sharpness: (self.sharpness_pct != defaults.sharpness_pct).then_some(self.sharpness_pct),
            gamma: (self.gamma != defaults.gamma).then(|| f64::from(self.gamma)),
            vignette: (self.vignette != defaults.vignette)
                .then(|| enum_to_str(VIGNETTE_STRINGS, &self.vignette)),
        };
        let shaders = ShadersToml {
            dynamic_sunlight: (self.dynamic_sunlight != defaults.dynamic_sunlight)
                .then_some(self.dynamic_sunlight),
            shadows: (self.shadows != defaults.shadows)
                .then(|| enum_to_str(SHADOW_QUALITY_STRINGS, &self.shadows)),
            shadow_distance: (self.shadow_distance != defaults.shadow_distance)
                .then_some(self.shadow_distance),
            soft_shadows: (self.soft_shadows != defaults.soft_shadows)
                .then_some(self.soft_shadows),
            contact_shadows: (self.contact_shadows != defaults.contact_shadows)
                .then_some(self.contact_shadows),
            volumetric_sunlight: (self.volumetric_sunlight != defaults.volumetric_sunlight)
                .then(|| enum_to_str(VOLUMETRIC_STRINGS, &self.volumetric_sunlight)),
            water_reflections: (self.water_reflections != defaults.water_reflections)
                .then(|| enum_to_str(WATER_REFLECTIONS_STRINGS, &self.water_reflections)),
        };

        let mirror = SettingsToml {
            keybinds: KeybindsToml {
                forward: keybind_string(self.keybinds.forward, "forward"),
                backward: keybind_string(self.keybinds.backward, "backward"),
                left: keybind_string(self.keybinds.left, "left"),
                right: keybind_string(self.keybinds.right, "right"),
                jump_or_up: keybind_string(self.keybinds.jump_or_up, "jump_or_up"),
                crouch_or_down: keybind_string(self.keybinds.crouch_or_down, "crouch_or_down"),
                sprint: keybind_string(self.keybinds.sprint, "sprint"),
            },
            mouse: MouseToml {
                sensitivity: f64::from(self.mouse_sensitivity),
            },
            video: VideoToml {
                fov: f64::from(self.fov_degrees),
                render_distance: self.render_distance,
                fullscreen: self.window_mode != WindowMode::Windowed,
                vsync: self.vsync,
                window_mode: (self.window_mode != defaults.window_mode)
                    .then(|| enum_to_str(WINDOW_MODE_STRINGS, &self.window_mode)),
                resolution_width: res_w,
                resolution_height: res_h,
                frame_limit: (self.frame_limit != defaults.frame_limit).then_some(self.frame_limit),
                render_scale: (self.render_scale_pct != defaults.render_scale_pct)
                    .then_some(self.render_scale_pct),
                upscaling: (self.upscaling != defaults.upscaling)
                    .then(|| enum_to_str(UPSCALING_STRINGS, &self.upscaling)),
            },
            graphics: (!graphics.is_empty()).then_some(graphics),
            post_processing: (!post_processing.is_empty()).then_some(post_processing),
            shaders: (!shaders.is_empty()).then_some(shaders),
            packs: (!self.pack_stack.is_empty()).then(|| PacksToml {
                stack: self.pack_stack.clone(),
            }),
            audio: (self.volume != DEFAULT_VOLUME).then(|| AudioToml {
                volume: u32::from(self.volume),
            }),
        };

        let contents = toml::to_string(&mirror)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        preserve_unparseable_settings(path)?;

        let tmp_path = path.with_extension("toml.tmp");
        {
            let file = File::create(&tmp_path)?;
            let mut writer = BufWriter::new(file);
            writer.write_all(contents.as_bytes())?;
            writer.flush()?;
            writer.get_ref().sync_all()?;
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

/// Map a keybind to its stable settings string. A key outside the table is
/// a bug at save time (every default is mapped, and the round-trip and
/// format tests guard the mapping), so panic with a precise message.
fn keybind_string(code: KeyCode, action: &'static str) -> String {
    keybind::key_to_string(code)
        .unwrap_or_else(|| panic!("no settings string mapping for {action}'s key {code:?}"))
        .to_owned()
}

/// Serialize-only mirror of `Settings` matching the documented TOML format
/// exactly. Never derive Deserialize here: loading uses the two-phase
/// per-field-fallback parser, not serde (see pattern P001 in KNOWLEDGE.md).
#[derive(serde::Serialize)]
struct SettingsToml {
    keybinds: KeybindsToml,
    mouse: MouseToml,
    video: VideoToml,
    #[serde(skip_serializing_if = "Option::is_none")]
    graphics: Option<GraphicsToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_processing: Option<PostProcessingToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shaders: Option<ShadersToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    packs: Option<PacksToml>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio: Option<AudioToml>,
}

#[derive(serde::Serialize)]
struct KeybindsToml {
    forward: String,
    backward: String,
    left: String,
    right: String,
    jump_or_up: String,
    crouch_or_down: String,
    sprint: String,
}

#[derive(serde::Serialize)]
struct MouseToml {
    sensitivity: f64,
}

#[derive(serde::Serialize)]
struct VideoToml {
    fov: f64,
    render_distance: i32,
    fullscreen: bool,
    vsync: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution_height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    render_scale: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upscaling: Option<&'static str>,
}

#[derive(serde::Serialize)]
struct GraphicsToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    anti_aliasing: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    texture_filtering: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    smooth_lighting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fog: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weather_detail: Option<&'static str>,
}

impl GraphicsToml {
    fn is_empty(&self) -> bool {
        self.anti_aliasing.is_none()
            && self.texture_filtering.is_none()
            && self.smooth_lighting.is_none()
            && self.fog.is_none()
            && self.weather_detail.is_none()
    }
}

#[derive(serde::Serialize)]
struct PostProcessingToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    hdr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tonemap: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bloom: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sharpness: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gamma: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vignette: Option<&'static str>,
}

impl PostProcessingToml {
    fn is_empty(&self) -> bool {
        self.hdr.is_none()
            && self.tonemap.is_none()
            && self.bloom.is_none()
            && self.sharpness.is_none()
            && self.gamma.is_none()
            && self.vignette.is_none()
    }
}

#[derive(serde::Serialize)]
struct ShadersToml {
    #[serde(skip_serializing_if = "Option::is_none")]
    dynamic_sunlight: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shadows: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shadow_distance: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    soft_shadows: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact_shadows: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    volumetric_sunlight: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    water_reflections: Option<&'static str>,
}

impl ShadersToml {
    fn is_empty(&self) -> bool {
        self.dynamic_sunlight.is_none()
            && self.shadows.is_none()
            && self.shadow_distance.is_none()
            && self.soft_shadows.is_none()
            && self.contact_shadows.is_none()
            && self.volumetric_sunlight.is_none()
            && self.water_reflections.is_none()
    }
}

const WINDOW_MODE_STRINGS: &[(WindowMode, &str)] = &[
    (WindowMode::Windowed, "windowed"),
    (WindowMode::Borderless, "borderless"),
    (WindowMode::Fullscreen, "fullscreen"),
];

const UPSCALING_STRINGS: &[(UpscalingMode, &str)] = &[
    (UpscalingMode::Bilinear, "bilinear"),
    (UpscalingMode::Fsr1, "fsr1"),
];

const ANTI_ALIASING_STRINGS: &[(AntiAliasing, &str)] = &[
    (AntiAliasing::Off, "off"),
    (AntiAliasing::Fxaa, "fxaa"),
    (AntiAliasing::Msaa4x, "msaa4x"),
    (AntiAliasing::Msaa4xFxaa, "msaa4x_fxaa"),
];

const TEXTURE_FILTERING_STRINGS: &[(TextureFiltering, &str)] = &[
    (TextureFiltering::Nearest, "nearest"),
    (TextureFiltering::Trilinear, "trilinear"),
    (TextureFiltering::Anisotropic2x, "anisotropic2x"),
    (TextureFiltering::Anisotropic4x, "anisotropic4x"),
    (TextureFiltering::Anisotropic8x, "anisotropic8x"),
    (TextureFiltering::Anisotropic16x, "anisotropic16x"),
];

const WEATHER_DETAIL_STRINGS: &[(WeatherDetail, &str)] = &[
    (WeatherDetail::Off, "off"),
    (WeatherDetail::Low, "low"),
    (WeatherDetail::Normal, "normal"),
    (WeatherDetail::High, "high"),
];

const TONEMAP_STRINGS: &[(TonemapMode, &str)] = &[
    (TonemapMode::None, "none"),
    (TonemapMode::Reinhard, "reinhard"),
    (TonemapMode::Aces, "aces"),
    (TonemapMode::Agx, "agx"),
];

const BLOOM_STRINGS: &[(BloomQuality, &str)] = &[
    (BloomQuality::Off, "off"),
    (BloomQuality::Low, "low"),
    (BloomQuality::Medium, "medium"),
    (BloomQuality::High, "high"),
];

const VIGNETTE_STRINGS: &[(VignetteQuality, &str)] = &[
    (VignetteQuality::Off, "off"),
    (VignetteQuality::Low, "low"),
    (VignetteQuality::Medium, "medium"),
];

const SHADOW_QUALITY_STRINGS: &[(ShadowQuality, &str)] = &[
    (ShadowQuality::Off, "off"),
    (ShadowQuality::Low, "low"),
    (ShadowQuality::Medium, "medium"),
    (ShadowQuality::High, "high"),
    (ShadowQuality::Ultra, "ultra"),
];

const VOLUMETRIC_STRINGS: &[(VolumetricQuality, &str)] = &[
    (VolumetricQuality::Off, "off"),
    (VolumetricQuality::Low, "low"),
    (VolumetricQuality::Medium, "medium"),
    (VolumetricQuality::High, "high"),
];

const WATER_REFLECTIONS_STRINGS: &[(WaterReflections, &str)] = &[
    (WaterReflections::Off, "off"),
    (WaterReflections::Sky, "sky"),
    (WaterReflections::Ssr, "ssr"),
    (WaterReflections::SsrHigh, "ssr_high"),
];

fn enum_to_str<T: PartialEq>(table: &[(T, &'static str)], value: &T) -> &'static str {
    table
        .iter()
        .find(|(variant, _)| variant == value)
        .map(|(_, name)| *name)
        .unwrap_or("")
}

fn parse_enum<T: Copy>(table: &[(T, &'static str)], raw: &str) -> Option<T> {
    let normalized = raw.trim();
    table
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(normalized))
        .map(|(variant, _)| *variant)
}

#[derive(serde::Serialize)]
struct PacksToml {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stack: Vec<String>,
}

#[derive(serde::Serialize)]
struct AudioToml {
    volume: u32,
}

/// Load settings from `path`, discarding warnings. Thin wrapper over
/// `load_with_warnings` for callers that don't need fallback details.
pub fn load(path: &Path) -> Settings {
    load_with_warnings(path).0
}

/// Two-phase TOML load with per-field fallback so a bad or missing
/// settings.toml never blocks launch.
///
/// Phase 0 reads the file; phase 1 parses it into a generic `toml::Value`;
/// phase 2 extracts each field independently with type/range checks. Plain
/// `#[serde(default)]` derive would abort the whole struct on any field
/// type error; the generic tree is what makes per-field fallback possible
/// (a valid field survives an invalid sibling). Phase 0 reports a missing
/// file distinctly from an unreadable one ("settings file is missing" vs
/// "could not read settings file"), and phase 1 reports syntactic TOML
/// failures as "invalid TOML".
pub fn load_with_warnings(path: &Path) -> (Settings, Vec<SettingsWarning>) {
    let mut settings = Settings::default();
    let mut warnings = Vec::new();

    // Phase 0: read the file. Missing/unreadable -> defaults + one warning,
    // no panic. Never blocks launch. Missing and unreadable stay distinct so
    // the warning names the actual problem.
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) => {
            let reason = if err.kind() == std::io::ErrorKind::NotFound {
                "settings file is missing; using defaults".to_string()
            } else {
                format!("could not read settings file: {err}")
            };
            warnings.push(SettingsWarning {
                field: "settings".to_string(),
                reason,
            });
            return (settings, warnings);
        }
    };

    // Phase 1: parse into a generic toml::Value. Syntactically invalid TOML
    // -> all defaults + one warning.
    let root: toml::Value = match toml::from_str(&contents) {
        Ok(value) => value,
        Err(err) => {
            warnings.push(SettingsWarning {
                field: "settings".to_string(),
                reason: format!("invalid TOML: {err}"),
            });
            return (settings, warnings);
        }
    };

    // Phase 2: per-field extraction with type/range checks, independent per
    // field so one bad field cannot abort the others. Unknown keys, unknown
    // sections, and unknown keybind actions are silently ignored (forward
    // compatibility): we only look up known fields.

    if let Some(keybinds_value) = root.get("keybinds") {
        match keybinds_value.as_table() {
            Some(table) => {
                let Keybinds {
                    forward,
                    backward,
                    left,
                    right,
                    jump_or_up,
                    crouch_or_down,
                    sprint,
                } = &mut settings.keybinds;
                for (action, slot) in [
                    ("forward", forward),
                    ("backward", backward),
                    ("left", left),
                    ("right", right),
                    ("jump_or_up", jump_or_up),
                    ("crouch_or_down", crouch_or_down),
                    ("sprint", sprint),
                ] {
                    load_keybind_action(table, action, slot, &mut warnings);
                }
            }
            None => warnings.push(SettingsWarning {
                field: "keybinds".to_string(),
                reason: format!("expected a table, found {}", keybinds_value.type_str()),
            }),
        }
    }

    // Duplicate keybinds surface as data: one warning per conflict (never
    // blocking launch), with both values kept for S04's rebind flow to
    // resolve.
    for conflict in settings.validate_keybinds() {
        warnings.push(SettingsWarning {
            field: "keybinds".to_string(),
            reason: format!(
                "duplicate keybind: {:?} is bound to multiple actions: {}",
                conflict.key,
                conflict.actions.join(", ")
            ),
        });
    }

    if let Some(mouse_value) = root.get("mouse") {
        match mouse_value.as_table() {
            Some(table) => {
                settings.mouse_sensitivity = load_clamped_f32(
                    table,
                    "sensitivity",
                    SENSITIVITY_MIN,
                    SENSITIVITY_MAX,
                    settings.mouse_sensitivity,
                    "mouse.sensitivity",
                    &mut warnings,
                );
            }
            None => warnings.push(SettingsWarning {
                field: "mouse".to_string(),
                reason: format!("expected a table, found {}", mouse_value.type_str()),
            }),
        }
    }

    if let Some(video_value) = root.get("video") {
        match video_value.as_table() {
            Some(table) => load_video_section(table, &mut settings, &mut warnings),
            None => warnings.push(SettingsWarning {
                field: "video".to_string(),
                reason: format!("expected a table, found {}", video_value.type_str()),
            }),
        }
    }

    if let Some(graphics_value) = root.get("graphics") {
        match graphics_value.as_table() {
            Some(table) => load_graphics_section(table, &mut settings, &mut warnings),
            None => warnings.push(SettingsWarning {
                field: "graphics".to_string(),
                reason: format!("expected a table, found {}", graphics_value.type_str()),
            }),
        }
    }

    if let Some(post_value) = root.get("post_processing") {
        match post_value.as_table() {
            Some(table) => load_post_processing_section(table, &mut settings, &mut warnings),
            None => warnings.push(SettingsWarning {
                field: "post_processing".to_string(),
                reason: format!("expected a table, found {}", post_value.type_str()),
            }),
        }
    }

    if let Some(shaders_value) = root.get("shaders") {
        match shaders_value.as_table() {
            Some(table) => load_shaders_section(table, &mut settings, &mut warnings),
            None => warnings.push(SettingsWarning {
                field: "shaders".to_string(),
                reason: format!("expected a table, found {}", shaders_value.type_str()),
            }),
        }
    }

    // Optional section: missing `[packs]` keeps the empty stack silently.
    // The v2 ordered `stack` array wins over the legacy single
    // `texture_pack` key, which is still read so pre-S02 settings files
    // migrate to a one-entry stack (the compatibility contract for this
    // milestone). An empty string is accepted as-is (runtime pack resolution
    // simply won't find a folder named "").
    if let Some(packs_value) = root.get("packs") {
        match packs_value.as_table() {
            Some(table) => {
                let mut stack_loaded = false;
                if let Some(stack_value) = table.get("stack") {
                    match stack_value.as_array() {
                        Some(items) => {
                            let mut stack = Vec::with_capacity(items.len());
                            for (index, item) in items.iter().enumerate() {
                                match item.as_str() {
                                    Some(name) => {
                                        // Duplicates keep the first occurrence
                                        // (a later duplicate cannot change the
                                        // effective stack order).
                                        if !stack.iter().any(|existing: &String| existing == name) {
                                            stack.push(name.to_string());
                                        }
                                    }
                                    None => warnings.push(SettingsWarning {
                                        field: "packs.stack".to_string(),
                                        reason: format!(
                                            "expected a string at index {index}, found {}",
                                            item.type_str()
                                        ),
                                    }),
                                }
                            }
                            settings.pack_stack = stack;
                            stack_loaded = true;
                        }
                        None => warnings.push(SettingsWarning {
                            field: "packs.stack".to_string(),
                            reason: format!("expected an array, found {}", stack_value.type_str()),
                        }),
                    }
                }
                // A valid `stack` suppresses the legacy key entirely (no
                // warning): the file is already in the v2 format.
                if !stack_loaded {
                    if let Some(name) = load_optional_string(
                        table,
                        "texture_pack",
                        None,
                        "packs.texture_pack",
                        &mut warnings,
                    ) {
                        settings.pack_stack = vec![name];
                    }
                }
            }
            None => warnings.push(SettingsWarning {
                field: "packs".to_string(),
                reason: format!("expected a table, found {}", packs_value.type_str()),
            }),
        }
    }

    // Optional section: missing `[audio]` or missing `volume` keeps the
    // default (100) silently. Values are clamped to `[VOLUME_MIN,
    // VOLUME_MAX]` on load; any in-range value is accepted (the 10-step is
    // menu granularity only, not a file invariant).
    if let Some(audio_value) = root.get("audio") {
        match audio_value.as_table() {
            Some(table) => {
                settings.volume = load_clamped_i32(
                    table,
                    "volume",
                    VOLUME_MIN,
                    VOLUME_MAX,
                    i32::from(settings.volume),
                    "audio.volume",
                    &mut warnings,
                ) as u8;
            }
            None => warnings.push(SettingsWarning {
                field: "audio".to_string(),
                reason: format!("expected a table, found {}", audio_value.type_str()),
            }),
        }
    }

    (settings, warnings)
}

/// Extract `[video]` fields, migrating legacy `fullscreen` when `window_mode`
/// is absent and validating custom `resolution_width`/`resolution_height` pairs.
fn load_video_section(
    table: &toml::value::Table,
    settings: &mut Settings,
    warnings: &mut Vec<SettingsWarning>,
) {
    settings.fov_degrees = load_clamped_f32(
        table,
        "fov",
        FOV_MIN,
        FOV_MAX,
        settings.fov_degrees,
        "video.fov",
        warnings,
    );
    settings.render_distance = load_clamped_i32(
        table,
        "render_distance",
        RENDER_DISTANCE_MIN,
        RENDER_DISTANCE_MAX,
        settings.render_distance,
        "video.render_distance",
        warnings,
    );
    settings.fullscreen = load_bool(
        table,
        "fullscreen",
        settings.fullscreen,
        "video.fullscreen",
        warnings,
    );
    if table.contains_key("window_mode") {
        if let Some(mode) = load_optional_enum(
            table,
            "window_mode",
            WINDOW_MODE_STRINGS,
            "video.window_mode",
            warnings,
        ) {
            settings.window_mode = mode;
            settings.fullscreen = mode != WindowMode::Windowed;
        }
    } else if settings.fullscreen {
        settings.window_mode = WindowMode::Borderless;
    }

    let res_w = load_resolution_dim(
        table,
        "resolution_width",
        "video.resolution_width",
        warnings,
    );
    let res_h = load_resolution_dim(
        table,
        "resolution_height",
        "video.resolution_height",
        warnings,
    );
    let has_res_w = table.contains_key("resolution_width");
    let has_res_h = table.contains_key("resolution_height");
    if has_res_w && !has_res_h {
        warnings.push(SettingsWarning {
            field: "video.resolution_height".to_string(),
            reason: "missing paired resolution_height for resolution_width".to_string(),
        });
    } else if !has_res_w && has_res_h {
        warnings.push(SettingsWarning {
            field: "video.resolution_width".to_string(),
            reason: "missing paired resolution_width for resolution_height".to_string(),
        });
    }
    if let (Some(width), Some(height)) = (res_w, res_h) {
        settings.resolution = Resolution::Custom { width, height };
    }

    settings.vsync = load_bool(table, "vsync", settings.vsync, "video.vsync", warnings);
    settings.frame_limit = load_clamped_i32(
        table,
        "frame_limit",
        FRAME_LIMIT_MIN,
        FRAME_LIMIT_MAX,
        settings.frame_limit as i32,
        "video.frame_limit",
        warnings,
    ) as u32;
    settings.render_scale_pct = load_clamped_i32(
        table,
        "render_scale",
        RENDER_SCALE_MIN,
        RENDER_SCALE_MAX,
        i32::from(settings.render_scale_pct),
        "video.render_scale",
        warnings,
    ) as u16;
    settings.upscaling = load_enum(
        table,
        "upscaling",
        UPSCALING_STRINGS,
        settings.upscaling,
        "video.upscaling",
        warnings,
    );
}

/// Extract optional `[graphics]` fields with per-field fallback.
fn load_graphics_section(
    table: &toml::value::Table,
    settings: &mut Settings,
    warnings: &mut Vec<SettingsWarning>,
) {
    settings.anti_aliasing = load_enum(
        table,
        "anti_aliasing",
        ANTI_ALIASING_STRINGS,
        settings.anti_aliasing,
        "graphics.anti_aliasing",
        warnings,
    );
    settings.texture_filtering = load_enum(
        table,
        "texture_filtering",
        TEXTURE_FILTERING_STRINGS,
        settings.texture_filtering,
        "graphics.texture_filtering",
        warnings,
    );
    settings.smooth_lighting = load_bool(
        table,
        "smooth_lighting",
        settings.smooth_lighting,
        "graphics.smooth_lighting",
        warnings,
    );
    settings.fog_enabled = load_bool(table, "fog", settings.fog_enabled, "graphics.fog", warnings);
    settings.weather_detail = load_enum(
        table,
        "weather_detail",
        WEATHER_DETAIL_STRINGS,
        settings.weather_detail,
        "graphics.weather_detail",
        warnings,
    );
}

/// Extract optional `[post_processing]` fields with per-field fallback.
fn load_post_processing_section(
    table: &toml::value::Table,
    settings: &mut Settings,
    warnings: &mut Vec<SettingsWarning>,
) {
    settings.hdr = load_bool(table, "hdr", settings.hdr, "post_processing.hdr", warnings);
    settings.tonemap = load_enum(
        table,
        "tonemap",
        TONEMAP_STRINGS,
        settings.tonemap,
        "post_processing.tonemap",
        warnings,
    );
    settings.bloom = load_enum(
        table,
        "bloom",
        BLOOM_STRINGS,
        settings.bloom,
        "post_processing.bloom",
        warnings,
    );
    settings.sharpness_pct = load_clamped_i32(
        table,
        "sharpness",
        SHARPNESS_MIN,
        SHARPNESS_MAX,
        i32::from(settings.sharpness_pct),
        "post_processing.sharpness",
        warnings,
    ) as u8;
    settings.gamma = load_clamped_f32(
        table,
        "gamma",
        GAMMA_MIN,
        GAMMA_MAX,
        settings.gamma,
        "post_processing.gamma",
        warnings,
    );
    settings.vignette = load_enum(
        table,
        "vignette",
        VIGNETTE_STRINGS,
        settings.vignette,
        "post_processing.vignette",
        warnings,
    );
}

/// Extract optional `[shaders]` fields with per-field fallback.
fn load_shaders_section(
    table: &toml::value::Table,
    settings: &mut Settings,
    warnings: &mut Vec<SettingsWarning>,
) {
    settings.dynamic_sunlight = load_bool(
        table,
        "dynamic_sunlight",
        settings.dynamic_sunlight,
        "shaders.dynamic_sunlight",
        warnings,
    );
    settings.shadows = load_enum(
        table,
        "shadows",
        SHADOW_QUALITY_STRINGS,
        settings.shadows,
        "shaders.shadows",
        warnings,
    );
    settings.shadow_distance = load_clamped_i32(
        table,
        "shadow_distance",
        SHADOW_DISTANCE_MIN,
        SHADOW_DISTANCE_MAX,
        i32::from(settings.shadow_distance),
        "shaders.shadow_distance",
        warnings,
    ) as u16;
    settings.soft_shadows = load_bool(
        table,
        "soft_shadows",
        settings.soft_shadows,
        "shaders.soft_shadows",
        warnings,
    );
    settings.contact_shadows = load_bool(
        table,
        "contact_shadows",
        settings.contact_shadows,
        "shaders.contact_shadows",
        warnings,
    );
    settings.volumetric_sunlight = load_enum(
        table,
        "volumetric_sunlight",
        VOLUMETRIC_STRINGS,
        settings.volumetric_sunlight,
        "shaders.volumetric_sunlight",
        warnings,
    );
    settings.water_reflections = load_enum(
        table,
        "water_reflections",
        WATER_REFLECTIONS_STRINGS,
        settings.water_reflections,
        "shaders.water_reflections",
        warnings,
    );
}

fn load_optional_enum<T: Copy>(
    table: &toml::value::Table,
    key: &str,
    mapping: &[(T, &'static str)],
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> Option<T> {
    match table.get(key) {
        None => None,
        Some(toml::Value::String(s)) => match parse_enum(mapping, s) {
            Some(v) => Some(v),
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("unrecognized value '{s}'"),
                });
                None
            }
        },
        Some(other) => {
            warnings.push(SettingsWarning {
                field: field.to_string(),
                reason: format!("expected a string, found {}", other.type_str()),
            });
            None
        }
    }
}

fn load_enum<T: Copy>(
    table: &toml::value::Table,
    key: &str,
    mapping: &[(T, &'static str)],
    current: T,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> T {
    load_optional_enum(table, key, mapping, field, warnings).unwrap_or(current)
}

fn load_resolution_dim(
    table: &toml::value::Table,
    key: &str,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> Option<u32> {
    match table.get(key) {
        None => None,
        Some(value) => match value.as_integer() {
            Some(n) if (i64::from(RESOLUTION_MIN)..=i64::from(RESOLUTION_MAX)).contains(&n) => {
                Some(n as u32)
            }
            Some(n) => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("{n} outside valid range {RESOLUTION_MIN}..={RESOLUTION_MAX}"),
                });
                None
            }
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("expected an integer, found {}", value.type_str()),
                });
                None
            }
        },
    }
}

/// Extract one keybind action from the `[keybinds]` table into `slot`.
/// Missing action -> keep default, no warning (partial files are fine).
/// Unparsable string or wrong type -> that field's default + warning.
fn load_keybind_action(
    table: &toml::value::Table,
    action: &str,
    slot: &mut KeyCode,
    warnings: &mut Vec<SettingsWarning>,
) {
    match table.get(action) {
        None => {}
        Some(toml::Value::String(s)) => match keybind::parse_key(s) {
            Some(code) => *slot = code,
            None => warnings.push(SettingsWarning {
                field: format!("keybinds.{action}"),
                reason: format!("unrecognized key '{s}'"),
            }),
        },
        Some(other) => warnings.push(SettingsWarning {
            field: format!("keybinds.{action}"),
            reason: format!("expected a keybind string, found {}", other.type_str()),
        }),
    }
}

/// Extract a float field from a table and clamp to `[min, max]` with a
/// warning (never reject). Wrong type -> current (default) + warning.
/// TOML floats are f64; cast to f32 on the way out.
fn load_clamped_f32(
    table: &toml::value::Table,
    key: &str,
    min: f64,
    max: f64,
    current: f32,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> f32 {
    match table.get(key) {
        None => current,
        Some(value) => match value.as_float() {
            Some(f) => {
                if !f.is_finite() {
                    warnings.push(SettingsWarning {
                        field: field.to_string(),
                        reason: format!("expected a finite float, found {f}"),
                    });
                    current
                } else if f < min {
                    warnings.push(SettingsWarning {
                        field: field.to_string(),
                        reason: format!("{f} below minimum {min}, clamped to {min}"),
                    });
                    min as f32
                } else if f > max {
                    warnings.push(SettingsWarning {
                        field: field.to_string(),
                        reason: format!("{f} above maximum {max}, clamped to {max}"),
                    });
                    max as f32
                } else {
                    f as f32
                }
            }
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("expected a float, found {}", value.type_str()),
                });
                current
            }
        },
    }
}

/// Extract an integer field from a table and clamp to `[min, max]` with a
/// warning (never reject). Wrong type -> current (default) + warning.
fn load_clamped_i32(
    table: &toml::value::Table,
    key: &str,
    min: i32,
    max: i32,
    current: i32,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> i32 {
    match table.get(key) {
        None => current,
        Some(value) => match value.as_integer() {
            Some(n) => {
                let (min, max) = (i64::from(min), i64::from(max));
                if n < min {
                    warnings.push(SettingsWarning {
                        field: field.to_string(),
                        reason: format!("{n} below minimum {min}, clamped to {min}"),
                    });
                    min as i32
                } else if n > max {
                    warnings.push(SettingsWarning {
                        field: field.to_string(),
                        reason: format!("{n} above maximum {max}, clamped to {max}"),
                    });
                    max as i32
                } else {
                    n as i32
                }
            }
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("expected an integer, found {}", value.type_str()),
                });
                current
            }
        },
    }
}

/// Extract an optional string field from a table. Missing key -> current
/// (Default `None`), no warning. Wrong type -> current + warning naming the
/// full field path.
fn load_optional_string(
    table: &toml::value::Table,
    key: &str,
    current: Option<String>,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> Option<String> {
    match table.get(key) {
        None => current,
        Some(value) => match value.as_str() {
            Some(s) => Some(s.to_string()),
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("expected a string, found {}", value.type_str()),
                });
                current
            }
        },
    }
}

/// Extract a boolean field from a table. Wrong type -> current + warning.
fn load_bool(
    table: &toml::value::Table,
    key: &str,
    current: bool,
    field: &str,
    warnings: &mut Vec<SettingsWarning>,
) -> bool {
    match table.get(key) {
        None => current,
        Some(value) => match value.as_bool() {
            Some(b) => b,
            None => {
                warnings.push(SettingsWarning {
                    field: field.to_string(),
                    reason: format!("expected a boolean, found {}", value.type_str()),
                });
                current
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_settings_file(dir: &tempfile::TempDir, contents: &str) -> PathBuf {
        let path = dir.path().join("settings.toml");
        fs::write(&path, contents).unwrap();
        path
    }

    fn warning_fields(warnings: &[SettingsWarning]) -> Vec<&str> {
        warnings.iter().map(|w| w.field.as_str()).collect()
    }

    #[test]
    fn keybinds_defaults_match_todays_hardcoded_bindings() {
        let d = Keybinds::default();
        assert_eq!(d.forward, KeyCode::KeyW);
        assert_eq!(d.backward, KeyCode::KeyS);
        assert_eq!(d.left, KeyCode::KeyA);
        assert_eq!(d.right, KeyCode::KeyD);
        assert_eq!(d.jump_or_up, KeyCode::Space);
        assert_eq!(d.crouch_or_down, KeyCode::ShiftLeft);
        assert_eq!(d.sprint, KeyCode::ControlLeft);
    }

    #[test]
    fn settings_defaults_match_todays_hardcoded_values() {
        let d = Settings::default();
        assert_eq!(d.mouse_sensitivity, 0.0022);
        assert_eq!(d.fov_degrees, 75.0);
        assert_eq!(d.render_distance, DEFAULT_RENDER_DISTANCE);
        assert_eq!(d.render_distance, 16);
        assert!(!d.fullscreen);
        assert!(!d.vsync);
        assert_eq!(d.volume, DEFAULT_VOLUME);
        assert_eq!(d.volume, 100);
        assert_eq!(d.keybinds, Keybinds::default());
    }

    #[test]
    fn missing_file_yields_defaults_with_exactly_one_warning() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml"); // never written
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].field, "settings");
    }

    #[test]
    fn syntactically_invalid_toml_yields_all_defaults_with_one_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "not [valid");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].field, "settings");
    }

    #[test]
    fn bad_fov_type_falls_back_while_valid_fields_survive() {
        let dir = tempdir().unwrap();
        let contents = r#"
[keybinds]
forward = "KeyZ"
jump_or_up = "Enter"

[mouse]
sensitivity = 0.005

[video]
fov = "wide"
fullscreen = true
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.keybinds.forward, KeyCode::KeyZ);
        assert_eq!(settings.keybinds.jump_or_up, KeyCode::Enter);
        assert_eq!(settings.mouse_sensitivity, 0.005f64 as f32);
        assert_eq!(settings.fov_degrees, Settings::default().fov_degrees);
        assert!(settings.fullscreen);
        assert_eq!(warning_fields(&warnings), vec!["video.fov"]);
    }

    #[test]
    fn render_distance_loads_and_out_of_range_values_clamp_with_warnings() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[video]\nrender_distance = 24\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.render_distance, 24);
        assert!(warnings.is_empty());

        let low = write_settings_file(&dir, "[video]\nrender_distance = 0\n");
        let (settings, warnings) = load_with_warnings(&low);
        assert_eq!(settings.render_distance, RENDER_DISTANCE_MIN);
        assert_eq!(warning_fields(&warnings), vec!["video.render_distance"]);

        let high = write_settings_file(&dir, "[video]\nrender_distance = 900\n");
        let (settings, warnings) = load_with_warnings(&high);
        assert_eq!(settings.render_distance, RENDER_DISTANCE_MAX);
        assert_eq!(warning_fields(&warnings), vec!["video.render_distance"]);
    }

    #[test]
    fn wrong_type_render_distance_falls_back_with_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[video]\nrender_distance = \"far\"\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.render_distance, DEFAULT_RENDER_DISTANCE);
        assert_eq!(warning_fields(&warnings), vec!["video.render_distance"]);
    }

    #[test]
    fn unknown_keys_sections_and_actions_are_silently_ignored() {
        let dir = tempdir().unwrap();
        let contents = r#"
unknown_top_level = 7

[keybinds]
forward = "KeyZ"
unknown_action = "KeyX"

[network]
ping = 7

[mouse]
sensitivity = 0.005

[video]
vsync = true
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.keybinds.forward, KeyCode::KeyZ);
        assert_eq!(settings.keybinds.backward, KeyCode::KeyS); // untouched default
        assert_eq!(settings.mouse_sensitivity, 0.005f64 as f32);
        assert!(settings.vsync);
        assert!(warnings.is_empty());
    }

    #[test]
    fn out_of_range_values_above_maximum_are_clamped_with_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[video]
fov = 500.0

[mouse]
sensitivity = 0.5
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.fov_degrees, 120.0);
        assert_eq!(settings.mouse_sensitivity, 0.01f64 as f32);
        let fields = warning_fields(&warnings);
        assert!(fields.contains(&"video.fov"));
        assert!(fields.contains(&"mouse.sensitivity"));
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn out_of_range_values_below_minimum_are_clamped_with_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[video]
fov = 10.0

[mouse]
sensitivity = 0.000001
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.fov_degrees, 30.0);
        assert_eq!(settings.mouse_sensitivity, 0.0001f64 as f32);
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn boundary_values_are_accepted_without_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[mouse]
sensitivity = 0.0001

[video]
fov = 120.0
vsync = true
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.mouse_sensitivity, 0.0001f64 as f32);
        assert_eq!(settings.fov_degrees, 120.0);
        assert!(settings.vsync);
        assert!(warnings.is_empty());
    }

    #[test]
    fn wrong_type_mouse_and_video_fields_fall_back_with_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[mouse]
sensitivity = "fast"

[video]
fullscreen = 1
vsync = "yes"
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.mouse_sensitivity, 0.0022);
        assert!(!settings.fullscreen);
        assert!(!settings.vsync);
        let fields = warning_fields(&warnings);
        assert!(fields.contains(&"mouse.sensitivity"));
        assert!(fields.contains(&"video.fullscreen"));
        assert!(fields.contains(&"video.vsync"));
    }

    #[test]
    fn unparsable_keybind_string_falls_back_with_warning() {
        let dir = tempdir().unwrap();
        let contents = r#"
[keybinds]
forward = "NotAKey"
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.keybinds.forward, KeyCode::KeyW); // default
        assert_eq!(warning_fields(&warnings), vec!["keybinds.forward"]);
    }

    #[test]
    fn wrong_type_keybind_falls_back_with_warning() {
        let dir = tempdir().unwrap();
        let contents = r#"
[keybinds]
sprint = 3
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.keybinds.sprint, KeyCode::ControlLeft); // default
        assert_eq!(warning_fields(&warnings), vec!["keybinds.sprint"]);
    }

    #[test]
    fn missing_keybind_actions_keep_defaults_without_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[keybinds]
forward = "KeyZ"
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.keybinds.forward, KeyCode::KeyZ);
        assert_eq!(settings.keybinds.jump_or_up, KeyCode::Space); // default
        assert!(warnings.is_empty());
    }

    #[test]
    fn valid_minimal_file_parses_with_zero_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[mouse]
sensitivity = 0.0022

[video]
fov = 75.0
fullscreen = false
vsync = false
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn load_discards_warnings_and_never_panics() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("settings.toml");
        assert_eq!(load(&missing), Settings::default());

        let bad = write_settings_file(&dir, "]]garbage[[");
        assert_eq!(load(&bad), Settings::default());
    }

    // --- T03: save, duplicate-keybind validation, round-trip ---

    #[test]
    fn round_trip_preserves_non_default_settings_with_zero_warnings() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let original = Settings {
            keybinds: Keybinds {
                jump_or_up: KeyCode::ArrowUp,
                ..Keybinds::default()
            },
            mouse_sensitivity: 0.005,
            fov_degrees: 90.0,
            render_distance: 24,
            fullscreen: true,
            window_mode: WindowMode::Borderless,
            vsync: true,
            pack_stack: Vec::new(),
            volume: 60,
            ..Settings::default()
        };
        original.save(&path).unwrap();
        let (loaded, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, original);
    }

    #[test]
    fn defaults_round_trip_exactly_with_zero_warnings() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        Settings::default().save(&path).unwrap();
        let (loaded, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, Settings::default());
    }

    #[test]
    fn saved_file_matches_the_documented_format() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        Settings::default().save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[keybinds]"));
        assert!(text.contains("forward = \"KeyW\""));
        assert!(text.contains("jump_or_up = \"Space\""));
        assert!(text.contains("crouch_or_down = \"ShiftLeft\""));
        assert!(text.contains("[mouse]"));
        assert!(text.contains("[video]"));
        assert!(text.contains("render_distance = 16"));
        assert!(text.contains("fullscreen = false"));
        assert!(text.contains("vsync = false"));
        // Default pack means no [packs] section at all: byte-identical to
        // the pre-S03 format (settings_smoke.sh unchanged-file invariant).
        assert!(
            !text.contains("[packs]"),
            "default save must omit [packs]:\n{text}"
        );
        assert!(!text.contains("texture_pack"));
        assert!(!text.contains("stack ="));
        // Default volume means no [audio] section at all, keeping the default
        // save byte-identical to the pre-audio format.
        assert!(
            !text.contains("[audio]"),
            "default save must omit [audio]:\n{text}"
        );
        assert!(!text.contains("volume"));

        let with_pack = Settings {
            pack_stack: vec!["dungeon".to_string()],
            ..Settings::default()
        };
        with_pack.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("[packs]"),
            "named pack must emit [packs]:\n{text}"
        );
        assert!(
            text.contains("stack = [\"dungeon\"]"),
            "a one-entry stack uses the v2 array form:\n{text}"
        );
        assert!(!text.contains("texture_pack"));

        let with_volume = Settings {
            volume: 60,
            ..Settings::default()
        };
        with_volume.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("[audio]"),
            "non-default volume must emit [audio]:\n{text}"
        );
        assert!(text.contains("volume = 60"));
    }

    #[test]
    fn pack_stack_round_trips_in_order() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let original = Settings {
            pack_stack: vec!["alpha".to_string(), "beta".to_string()],
            ..Settings::default()
        };
        original.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("stack = ["),
            "a non-empty stack emits the v2 array key:\n{text}"
        );
        let (loaded, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, original);
        assert_eq!(loaded.pack_stack, vec!["alpha", "beta"]);
    }

    #[test]
    fn legacy_texture_pack_migrates_to_a_one_entry_stack() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\ntexture_pack = \"dungeon\"\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(settings.pack_stack, vec!["dungeon"]);

        // Re-saving a migrated file emits the v2 array form, never the legacy
        // key again.
        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("stack = [\"dungeon\"]"), "{text}");
        assert!(!text.contains("texture_pack"), "{text}");
    }

    #[test]
    fn stack_wins_over_legacy_texture_pack() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(
            &dir,
            "[packs]\nstack = [\"alpha\", \"beta\"]\ntexture_pack = \"legacy\"\n",
        );
        let (settings, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(settings.pack_stack, vec!["alpha", "beta"]);
    }

    #[test]
    fn wrong_type_stack_warns_and_falls_back_to_legacy_texture_pack() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(
            &dir,
            "[packs]\nstack = \"alpha\"\ntexture_pack = \"legacy\"\n",
        );
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.pack_stack, vec!["legacy"]);
        assert_eq!(warning_fields(&warnings), vec!["packs.stack"]);
        assert!(warnings[0].reason.contains("expected an array"));
        assert!(warnings[0].reason.contains("string"));
    }

    #[test]
    fn non_string_stack_members_are_skipped_with_warnings() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\nstack = [\"alpha\", 7, \"beta\"]\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.pack_stack, vec!["alpha", "beta"]);
        assert_eq!(warning_fields(&warnings), vec!["packs.stack"]);
        assert!(
            warnings[0].reason.contains("index 1"),
            "reason names the bad index: {}",
            warnings[0].reason
        );
        assert!(warnings[0].reason.contains("integer"));
    }

    #[test]
    fn empty_stack_array_is_accepted_and_omits_packs_on_save() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\nstack = []\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert!(settings.pack_stack.is_empty());

        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("[packs]"),
            "an empty stack must omit the section: {text}"
        );
    }

    #[test]
    fn duplicate_stack_names_keep_the_first_occurrence() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\nstack = [\"alpha\", \"beta\", \"alpha\"]\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "duplicates are silent: {warnings:?}");
        assert_eq!(settings.pack_stack, vec!["alpha", "beta"]);
    }

    #[test]
    fn wrong_type_texture_pack_falls_back_to_default_with_one_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\ntexture_pack = 7\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert!(settings.pack_stack.is_empty());
        assert_eq!(warning_fields(&warnings), vec!["packs.texture_pack"]);
        assert!(warnings[0].reason.contains("expected a string"));
        assert!(warnings[0].reason.contains("integer"));
    }

    #[test]
    fn missing_packs_section_or_key_keeps_default_pack_without_warnings() {
        let dir = tempdir().unwrap();

        let no_section = write_settings_file(&dir, "[video]\nvsync = false\n");
        let (settings, warnings) = load_with_warnings(&no_section);
        assert!(settings.pack_stack.is_empty());
        assert!(warnings.is_empty());

        let empty_section = write_settings_file(&dir, "[packs]\nunknown = 1\n");
        let (settings, warnings) = load_with_warnings(&empty_section);
        assert!(settings.pack_stack.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn empty_texture_pack_string_is_accepted_without_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[packs]\ntexture_pack = \"\"\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.pack_stack, vec![""]);
        assert!(warnings.is_empty());
    }

    #[test]
    fn wrong_type_packs_section_falls_back_with_one_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "packs = 3\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert!(settings.pack_stack.is_empty());
        assert_eq!(warning_fields(&warnings), vec!["packs"]);
    }

    #[test]
    fn volume_round_trips_through_save_and_load() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        for volume in [0u8, 60, 100] {
            let original = Settings {
                volume,
                ..Settings::default()
            };
            original.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "volume {volume}: {warnings:?}");
            assert_eq!(loaded, original, "volume {volume}");
        }
    }

    #[test]
    fn volume_clamps_out_of_range_values_with_warnings() {
        let dir = tempdir().unwrap();

        let low = write_settings_file(&dir, "[audio]\nvolume = -5\n");
        let (settings, warnings) = load_with_warnings(&low);
        assert_eq!(settings.volume, 0);
        assert_eq!(warning_fields(&warnings), vec!["audio.volume"]);

        let high = write_settings_file(&dir, "[audio]\nvolume = 250\n");
        let (settings, warnings) = load_with_warnings(&high);
        assert_eq!(settings.volume, 100);
        assert_eq!(warning_fields(&warnings), vec!["audio.volume"]);
    }

    #[test]
    fn volume_boundaries_and_arbitrary_in_range_values_load_silently() {
        let dir = tempdir().unwrap();
        for volume in [0u8, 1, 37, 99, 100] {
            let path = write_settings_file(&dir, &format!("[audio]\nvolume = {volume}\n"));
            let (settings, warnings) = load_with_warnings(&path);
            assert_eq!(settings.volume, volume);
            assert!(warnings.is_empty(), "volume {volume}: {warnings:?}");
        }
    }

    #[test]
    fn wrong_type_volume_falls_back_to_default_with_one_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[audio]\nvolume = \"loud\"\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.volume, DEFAULT_VOLUME);
        assert_eq!(warning_fields(&warnings), vec!["audio.volume"]);
        assert!(warnings[0].reason.contains("expected an integer"));
    }

    #[test]
    fn missing_audio_section_or_key_keeps_default_volume_without_warnings() {
        let dir = tempdir().unwrap();

        let no_section = write_settings_file(&dir, "[video]\nvsync = false\n");
        let (settings, warnings) = load_with_warnings(&no_section);
        assert_eq!(settings.volume, DEFAULT_VOLUME);
        assert!(warnings.is_empty());

        let empty_section = write_settings_file(&dir, "[audio]\nunknown = 1\n");
        let (settings, warnings) = load_with_warnings(&empty_section);
        assert_eq!(settings.volume, DEFAULT_VOLUME);
        assert!(warnings.is_empty());
    }

    #[test]
    fn wrong_type_audio_section_falls_back_with_one_warning() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "audio = 3\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings.volume, DEFAULT_VOLUME);
        assert_eq!(warning_fields(&warnings), vec!["audio"]);
    }

    #[test]
    fn duplicate_keybinds_load_with_conflict_warning_and_both_values_kept() {
        let dir = tempdir().unwrap();
        let contents = r#"
[keybinds]
forward = "KeyW"
jump_or_up = "KeyW"
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);
        // never blocks launch: both values load and are kept
        assert_eq!(settings.keybinds.forward, KeyCode::KeyW);
        assert_eq!(settings.keybinds.jump_or_up, KeyCode::KeyW);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].field, "keybinds");
        assert!(warnings[0].reason.contains("forward"));
        assert!(warnings[0].reason.contains("jump_or_up"));
        assert!(warnings[0].reason.contains("KeyW"));
        // the same validate function reports the conflict for S04's rebind flow
        let conflicts = settings.validate_keybinds();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].key, KeyCode::KeyW);
        assert!(conflicts[0].actions.contains(&"forward"));
        assert!(conflicts[0].actions.contains(&"jump_or_up"));
    }

    #[test]
    fn validate_keybinds_on_defaults_reports_no_conflicts() {
        assert!(Settings::default().validate_keybinds().is_empty());
    }

    #[test]
    fn triple_duplicate_reports_one_conflict_listing_all_actions() {
        let keybinds = Keybinds {
            left: KeyCode::KeyW,
            jump_or_up: KeyCode::KeyW,
            ..Keybinds::default()
        };
        let settings = Settings {
            keybinds,
            ..Settings::default()
        };
        let conflicts = settings.validate_keybinds();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].key, KeyCode::KeyW);
        assert_eq!(conflicts[0].actions, vec!["forward", "left", "jump_or_up"]);
    }

    #[test]
    fn save_creates_missing_parent_directories_and_overwrites_existing_file() {
        let dir = tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("deeper")
            .join("settings.toml");
        Settings::default().save(&path).unwrap();
        assert!(path.is_file());
        assert_eq!(load(&path), Settings::default());

        let changed = Settings {
            mouse_sensitivity: 0.005,
            fov_degrees: 90.0,
            render_distance: 20,
            vsync: true,
            ..Settings::default()
        };
        changed.save(&path).unwrap();
        assert_eq!(load(&path), changed);
    }

    #[test]
    fn save_leaves_no_tmp_file_behind_on_success() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        Settings::default().save(&path).unwrap();
        assert!(path.is_file());
        assert!(!path.with_extension("toml.tmp").exists());
        assert!(dir.path().read_dir().unwrap().count() == 1);
    }

    #[test]
    fn backup_path_appends_bak_to_the_full_file_name() {
        assert_eq!(
            backup_path(Path::new("dir/foo.cfg")),
            PathBuf::from("dir/foo.cfg.bak")
        );
        assert_eq!(
            backup_path(Path::new("settings.toml")),
            PathBuf::from("settings.toml.bak")
        );
    }

    #[test]
    fn saving_defaults_over_a_typoed_file_preserves_the_original_bytes() {
        let dir = tempdir().unwrap();
        let typo = "not [valid\n";
        let path = write_settings_file(&dir, typo);

        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].reason.contains("invalid TOML"));

        Settings::default().save(&path).unwrap();

        let backup = dir.path().join("settings.toml.bak");
        assert_eq!(fs::read(&backup).unwrap(), typo.as_bytes());
        let (reloaded, warnings) = load_with_warnings(&path);
        assert_eq!(reloaded, Settings::default());
        assert!(warnings.is_empty());
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn saving_defaults_for_a_missing_file_creates_no_bak() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");

        Settings::default().save(&path).unwrap();

        assert!(path.is_file());
        assert!(!dir.path().join("settings.toml.bak").exists());
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn saving_over_a_valid_file_creates_no_bak() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[video]\nfov = 95.0\n");
        let (loaded, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty());

        let changed = Settings {
            fov_degrees: 80.0,
            ..loaded
        };
        changed.save(&path).unwrap();

        assert!(!dir.path().join("settings.toml.bak").exists());
        assert_eq!(load(&path), changed);
    }

    #[test]
    fn bak_is_written_once_and_survives_later_typoed_saves() {
        let dir = tempdir().unwrap();
        let typo_a = "first [typo\n";
        let typo_b = "second [typo\n";
        let path = write_settings_file(&dir, typo_a);
        Settings::default().save(&path).unwrap();

        let backup = dir.path().join("settings.toml.bak");
        assert_eq!(fs::read(&backup).unwrap(), typo_a.as_bytes());

        fs::write(&path, typo_b).unwrap();
        Settings::default().save(&path).unwrap();

        assert_eq!(fs::read(&backup).unwrap(), typo_a.as_bytes());
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn invalid_utf8_settings_file_is_preserved_before_save() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let seeded = [0xff, 0xfe, b'[', b'v', b'i', b'd'];
        fs::write(&path, seeded).unwrap();

        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].field, "settings");

        Settings::default().save(&path).unwrap();

        let backup = dir.path().join("settings.toml.bak");
        assert_eq!(fs::read(&backup).unwrap(), seeded);
        let (reloaded, warnings) = load_with_warnings(&path);
        assert_eq!(reloaded, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn per_field_failure_does_not_create_a_bak() {
        let dir = tempdir().unwrap();
        let path = write_settings_file(&dir, "[video]\nfov = \"wide\"\n");
        let (settings, warnings) = load_with_warnings(&path);
        assert_eq!(settings, Settings::default());
        assert_eq!(warning_fields(&warnings), vec!["video.fov"]);

        Settings::default().save(&path).unwrap();

        assert!(!dir.path().join("settings.toml.bak").exists());
        let (reloaded, warnings) = load_with_warnings(&path);
        assert_eq!(reloaded, Settings::default());
        assert!(warnings.is_empty());
    }

    #[test]
    fn missing_and_parse_failures_report_distinct_readable_reasons() {
        let dir = tempdir().unwrap();
        let missing_path = dir.path().join("never-written.toml");
        let (_, missing_warnings) = load_with_warnings(&missing_path);
        assert_eq!(missing_warnings.len(), 1);
        assert_eq!(missing_warnings[0].field, "settings");
        assert!(missing_warnings[0].reason.contains("missing"));

        let typo_path = write_settings_file(&dir, "not [valid\n");
        let (_, typo_warnings) = load_with_warnings(&typo_path);
        assert_eq!(typo_warnings.len(), 1);
        assert_eq!(typo_warnings[0].field, "settings");
        assert!(typo_warnings[0].reason.contains("invalid TOML"));

        assert_ne!(missing_warnings[0].reason, typo_warnings[0].reason);
    }

    #[test]
    fn unreadable_target_aborts_the_save_before_the_rename() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::create_dir(&path).unwrap();

        assert!(Settings::default().save(&path).is_err());
        assert!(path.is_dir());
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn default_save_omits_new_sections_and_optional_video_keys() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        Settings::default().save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();

        for absent in [
            "[graphics]",
            "[post_processing]",
            "window_mode",
            "resolution_width",
            "resolution_height",
            "frame_limit",
            "render_scale",
            "upscaling",
            "anti_aliasing",
            "texture_filtering",
            "smooth_lighting",
            "fog",
            "weather_detail",
            "hdr",
            "tonemap",
            "bloom",
            "sharpness",
            "gamma",
            "vignette",
        ] {
            assert!(
                !text.contains(absent),
                "default save must omit `{absent}`:\n{text}"
            );
        }
    }

    #[test]
    fn non_default_graphics_display_and_post_processing_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let original = Settings {
            keybinds: Keybinds {
                jump_or_up: KeyCode::ArrowUp,
                ..Keybinds::default()
            },
            mouse_sensitivity: 0.0045,
            fov_degrees: 95.0,
            render_distance: 48,
            fullscreen: true,
            vsync: true,
            pack_stack: vec!["custom-pack".to_string()],
            volume: 70,
            window_mode: WindowMode::Fullscreen,
            resolution: Resolution::Custom {
                width: 2560,
                height: 1440,
            },
            frame_limit: 144,
            render_scale_pct: 125,
            upscaling: UpscalingMode::Bilinear,
            anti_aliasing: AntiAliasing::Msaa4xFxaa,
            texture_filtering: TextureFiltering::Anisotropic16x,
            smooth_lighting: false,
            fog_enabled: false,
            weather_detail: WeatherDetail::High,
            hdr: true,
            tonemap: TonemapMode::Agx,
            bloom: BloomQuality::High,
            sharpness_pct: 45,
            gamma: 1.25,
            vignette: VignetteQuality::Medium,
            ..Settings::default()
        };
        original.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[graphics]"), "{text}");
        assert!(text.contains("[post_processing]"), "{text}");
        assert!(text.contains("fullscreen = true"), "{text}");
        assert!(text.contains("window_mode = \"fullscreen\""), "{text}");

        let (loaded, warnings) = load_with_warnings(&path);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded, original);
    }

    #[test]
    fn all_enum_variants_round_trip_through_save_and_load() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.toml");

        for mode in [
            WindowMode::Windowed,
            WindowMode::Borderless,
            WindowMode::Fullscreen,
        ] {
            let s = Settings {
                window_mode: mode,
                fullscreen: mode != WindowMode::Windowed,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{mode:?}: {warnings:?}");
            assert_eq!(loaded.window_mode, mode);
            assert_eq!(loaded.fullscreen, mode != WindowMode::Windowed);
        }

        for upscaling in [UpscalingMode::Bilinear, UpscalingMode::Fsr1] {
            let s = Settings {
                upscaling,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{upscaling:?}: {warnings:?}");
            assert_eq!(loaded.upscaling, upscaling);
        }

        for aa in [
            AntiAliasing::Off,
            AntiAliasing::Fxaa,
            AntiAliasing::Msaa4x,
            AntiAliasing::Msaa4xFxaa,
        ] {
            let s = Settings {
                anti_aliasing: aa,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{aa:?}: {warnings:?}");
            assert_eq!(loaded.anti_aliasing, aa);
        }

        for filtering in [
            TextureFiltering::Nearest,
            TextureFiltering::Trilinear,
            TextureFiltering::Anisotropic2x,
            TextureFiltering::Anisotropic4x,
            TextureFiltering::Anisotropic8x,
            TextureFiltering::Anisotropic16x,
        ] {
            let s = Settings {
                texture_filtering: filtering,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{filtering:?}: {warnings:?}");
            assert_eq!(loaded.texture_filtering, filtering);
        }

        for weather in [
            WeatherDetail::Off,
            WeatherDetail::Low,
            WeatherDetail::Normal,
            WeatherDetail::High,
        ] {
            let s = Settings {
                weather_detail: weather,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{weather:?}: {warnings:?}");
            assert_eq!(loaded.weather_detail, weather);
        }

        for tonemap in [
            TonemapMode::None,
            TonemapMode::Reinhard,
            TonemapMode::Aces,
            TonemapMode::Agx,
        ] {
            let s = Settings {
                tonemap,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{tonemap:?}: {warnings:?}");
            assert_eq!(loaded.tonemap, tonemap);
        }

        for bloom in [
            BloomQuality::Off,
            BloomQuality::Low,
            BloomQuality::Medium,
            BloomQuality::High,
        ] {
            let s = Settings {
                bloom,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{bloom:?}: {warnings:?}");
            assert_eq!(loaded.bloom, bloom);
        }

        for vignette in [
            VignetteQuality::Off,
            VignetteQuality::Low,
            VignetteQuality::Medium,
        ] {
            let s = Settings {
                vignette,
                ..Settings::default()
            };
            s.save(&path).unwrap();
            let (loaded, warnings) = load_with_warnings(&path);
            assert!(warnings.is_empty(), "{vignette:?}: {warnings:?}");
            assert_eq!(loaded.vignette, vignette);
        }
    }

    #[test]
    fn legacy_fullscreen_migrates_to_borderless_and_save_syncs_fullscreen() {
        let dir = tempdir().unwrap();

        let legacy_true = write_settings_file(&dir, "[video]\nfullscreen = true\n");
        let (loaded, warnings) = load_with_warnings(&legacy_true);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded.window_mode, WindowMode::Borderless);
        assert!(loaded.fullscreen);

        let legacy_false = write_settings_file(&dir, "[video]\nfullscreen = false\n");
        let (loaded_false, warnings) = load_with_warnings(&legacy_false);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(loaded_false.window_mode, WindowMode::Windowed);
        assert!(!loaded_false.fullscreen);

        // Saving keeps fullscreen = (window_mode != WindowMode::Windowed) even if
        // legacy field disagreed in memory.
        let save_path = dir.path().join("synced.toml");
        let borderless = Settings {
            window_mode: WindowMode::Borderless,
            fullscreen: false,
            ..Settings::default()
        };
        borderless.save(&save_path).unwrap();
        let text = fs::read_to_string(&save_path).unwrap();
        assert!(text.contains("fullscreen = true"), "{text}");
        assert!(text.contains("window_mode = \"borderless\""), "{text}");

        let windowed = Settings {
            window_mode: WindowMode::Windowed,
            fullscreen: true,
            ..Settings::default()
        };
        windowed.save(&save_path).unwrap();
        let text = fs::read_to_string(&save_path).unwrap();
        assert!(text.contains("fullscreen = false"), "{text}");
        assert!(!text.contains("window_mode"), "{text}");
    }

    #[test]
    fn malformed_and_out_of_range_new_fields_fall_back_per_field_with_warnings() {
        let dir = tempdir().unwrap();
        let contents = r#"
[video]
window_mode = "invalid_mode"
resolution_width = 0
resolution_height = "tall"
frame_limit = -10
render_scale = 500
upscaling = "dlss"
vsync = true

[graphics]
anti_aliasing = "taa"
texture_filtering = 16
smooth_lighting = "yes"
fog = false
weather_detail = "monsoon"

[post_processing]
hdr = 1
tonemap = "filmic"
bloom = "ultra"
sharpness = -5
gamma = 3.0
vignette = "extreme"
"#;
        let path = write_settings_file(&dir, contents);
        let (settings, warnings) = load_with_warnings(&path);

        // Invalid fields fall back (or clamp for numeric fields).
        let d = Settings::default();
        assert_eq!(settings.window_mode, d.window_mode);
        assert_eq!(settings.resolution, Resolution::Native);
        assert_eq!(settings.frame_limit, 0);
        assert_eq!(settings.render_scale_pct, RENDER_SCALE_MAX as u16);
        assert_eq!(settings.upscaling, d.upscaling);
        assert_eq!(settings.anti_aliasing, d.anti_aliasing);
        assert_eq!(settings.texture_filtering, d.texture_filtering);
        assert_eq!(settings.smooth_lighting, d.smooth_lighting);
        assert_eq!(settings.weather_detail, d.weather_detail);
        assert_eq!(settings.hdr, d.hdr);
        assert_eq!(settings.tonemap, d.tonemap);
        assert_eq!(settings.bloom, d.bloom);
        assert_eq!(settings.sharpness_pct, SHARPNESS_MIN as u8);
        assert_eq!(settings.gamma, GAMMA_MAX as f32);
        assert_eq!(settings.vignette, d.vignette);

        // Valid sibling fields survive.
        assert!(settings.vsync);
        assert!(!settings.fog_enabled);

        let fields = warning_fields(&warnings);
        for expected in [
            "video.window_mode",
            "video.resolution_width",
            "video.resolution_height",
            "video.frame_limit",
            "video.render_scale",
            "video.upscaling",
            "graphics.anti_aliasing",
            "graphics.texture_filtering",
            "graphics.smooth_lighting",
            "graphics.weather_detail",
            "post_processing.hdr",
            "post_processing.tonemap",
            "post_processing.bloom",
            "post_processing.sharpness",
            "post_processing.gamma",
            "post_processing.vignette",
        ] {
            assert!(
                fields.contains(&expected),
                "missing warning for `{expected}` in {fields:?}"
            );
        }
    }

    #[test]
    fn wrong_type_sections_and_unpaired_resolution_warn_gracefully() {
        let dir = tempdir().unwrap();

        let bad_sections = write_settings_file(
            &dir,
            "graphics = 42\npost_processing = \"none\"\n[video]\nresolution_width = 1920\n",
        );
        let (settings, warnings) = load_with_warnings(&bad_sections);
        assert_eq!(settings.resolution, Resolution::Native);
        let fields = warning_fields(&warnings);
        assert!(fields.contains(&"graphics"));
        assert!(fields.contains(&"post_processing"));
        assert!(fields.contains(&"video.resolution_height"));
    }

    #[test]
    fn presets_apply_exact_spec_values_and_preserve_display_and_user_prefs() {
        let mut settings = Settings {
            window_mode: WindowMode::Borderless,
            fullscreen: true,
            resolution: Resolution::Custom {
                width: 1920,
                height: 1080,
            },
            vsync: true,
            frame_limit: 120,
            fov_degrees: 95.0,
            gamma: 1.15,
            mouse_sensitivity: 0.004,
            volume: 55,
            pack_stack: vec!["my-pack".to_string()],
            keybinds: Keybinds {
                forward: KeyCode::KeyE,
                ..Keybinds::default()
            },
            ..Settings::default()
        };

        assert_eq!(
            Settings::default().detected_preset(),
            GraphicsPreset::Custom
        );

        settings.apply_preset(GraphicsPreset::Low);
        assert_eq!(settings.render_distance, 8);
        assert_eq!(settings.render_scale_pct, 75);
        assert_eq!(settings.upscaling, UpscalingMode::Fsr1);
        assert_eq!(settings.sharpness_pct, 30);
        assert_eq!(settings.anti_aliasing, AntiAliasing::Off);
        assert_eq!(settings.texture_filtering, TextureFiltering::Nearest);
        assert!(!settings.hdr);
        assert_eq!(settings.tonemap, TonemapMode::None);
        assert_eq!(settings.bloom, BloomQuality::Off);
        assert_eq!(settings.vignette, VignetteQuality::Off);
        assert!(!settings.smooth_lighting);
        assert!(settings.fog_enabled);
        assert_eq!(settings.weather_detail, WeatherDetail::Low);
        assert!(!settings.dynamic_sunlight);
        assert_eq!(settings.shadows, ShadowQuality::Off);
        assert_eq!(settings.shadow_distance, 64);
        assert!(!settings.soft_shadows);
        assert!(!settings.contact_shadows);
        assert_eq!(settings.volumetric_sunlight, VolumetricQuality::Off);
        assert_eq!(settings.water_reflections, WaterReflections::Off);
        assert_eq!(settings.detected_preset(), GraphicsPreset::Low);

        settings.apply_preset(GraphicsPreset::Medium);
        assert_eq!(settings.render_distance, 16);
        assert_eq!(settings.render_scale_pct, 100);
        assert_eq!(settings.upscaling, UpscalingMode::Fsr1);
        assert_eq!(settings.sharpness_pct, 0);
        assert_eq!(settings.anti_aliasing, AntiAliasing::Fxaa);
        assert_eq!(settings.texture_filtering, TextureFiltering::Trilinear);
        assert!(!settings.hdr);
        assert_eq!(settings.tonemap, TonemapMode::None);
        assert_eq!(settings.bloom, BloomQuality::Off);
        assert_eq!(settings.vignette, VignetteQuality::Off);
        assert!(settings.smooth_lighting);
        assert!(settings.fog_enabled);
        assert_eq!(settings.weather_detail, WeatherDetail::Normal);
        assert!(settings.dynamic_sunlight);
        assert_eq!(settings.shadows, ShadowQuality::Low);
        assert_eq!(settings.shadow_distance, 96);
        assert!(settings.soft_shadows);
        assert!(!settings.contact_shadows);
        assert_eq!(settings.volumetric_sunlight, VolumetricQuality::Off);
        assert_eq!(settings.water_reflections, WaterReflections::Sky);
        assert_eq!(settings.detected_preset(), GraphicsPreset::Medium);

        settings.apply_preset(GraphicsPreset::High);
        assert_eq!(settings.render_distance, 24);
        assert_eq!(settings.render_scale_pct, 100);
        assert_eq!(settings.upscaling, UpscalingMode::Fsr1);
        assert_eq!(settings.sharpness_pct, 10);
        assert_eq!(settings.anti_aliasing, AntiAliasing::Msaa4x);
        assert_eq!(settings.texture_filtering, TextureFiltering::Anisotropic8x);
        assert!(settings.hdr);
        assert_eq!(settings.tonemap, TonemapMode::Aces);
        assert_eq!(settings.bloom, BloomQuality::Low);
        assert_eq!(settings.vignette, VignetteQuality::Low);
        assert!(settings.smooth_lighting);
        assert!(settings.fog_enabled);
        assert_eq!(settings.weather_detail, WeatherDetail::Normal);
        assert!(settings.dynamic_sunlight);
        assert_eq!(settings.shadows, ShadowQuality::High);
        assert_eq!(settings.shadow_distance, 128);
        assert!(settings.soft_shadows);
        assert!(settings.contact_shadows);
        assert_eq!(settings.volumetric_sunlight, VolumetricQuality::Medium);
        assert_eq!(settings.water_reflections, WaterReflections::Ssr);
        assert_eq!(settings.detected_preset(), GraphicsPreset::High);

        settings.apply_preset(GraphicsPreset::Ultra);
        assert_eq!(settings.render_distance, 36);
        assert_eq!(settings.render_scale_pct, 100);
        assert_eq!(settings.upscaling, UpscalingMode::Fsr1);
        assert_eq!(settings.sharpness_pct, 15);
        assert_eq!(settings.anti_aliasing, AntiAliasing::Msaa4xFxaa);
        assert_eq!(settings.texture_filtering, TextureFiltering::Anisotropic16x);
        assert!(settings.hdr);
        assert_eq!(settings.tonemap, TonemapMode::Agx);
        assert_eq!(settings.bloom, BloomQuality::Medium);
        assert_eq!(settings.vignette, VignetteQuality::Low);
        assert!(settings.smooth_lighting);
        assert!(settings.fog_enabled);
        assert_eq!(settings.weather_detail, WeatherDetail::High);
        assert!(settings.dynamic_sunlight);
        assert_eq!(settings.shadows, ShadowQuality::Ultra);
        assert_eq!(settings.shadow_distance, 192);
        assert!(settings.soft_shadows);
        assert!(settings.contact_shadows);
        assert_eq!(settings.volumetric_sunlight, VolumetricQuality::High);
        assert_eq!(settings.water_reflections, WaterReflections::SsrHigh);
        assert_eq!(settings.detected_preset(), GraphicsPreset::Ultra);

        // Untouched display & player preferences stay intact.
        assert_eq!(settings.window_mode, WindowMode::Borderless);
        assert!(settings.fullscreen);
        assert_eq!(
            settings.resolution,
            Resolution::Custom {
                width: 1920,
                height: 1080
            }
        );
        assert!(settings.vsync);
        assert_eq!(settings.frame_limit, 120);
        assert_eq!(settings.fov_degrees, 95.0);
        assert_eq!(settings.gamma, 1.15);
        assert_eq!(settings.mouse_sensitivity, 0.004);
        assert_eq!(settings.volume, 55);
        assert_eq!(settings.pack_stack, vec!["my-pack"]);
        assert_eq!(settings.keybinds.forward, KeyCode::KeyE);

        // Custom preset is a no-op.
        let before = settings.clone();
        settings.apply_preset(GraphicsPreset::Custom);
        assert_eq!(settings, before);

        // Mutating one preset-controlled field triggers Custom detection.
        settings.fog_enabled = false;
        assert_eq!(settings.detected_preset(), GraphicsPreset::Custom);
    }

    #[test]
    fn to_graphics_config_maps_and_clamps_all_fields() {
        assert_eq!(
            Settings::default().to_graphics_config(),
            GraphicsConfig::default()
        );

        let settings = Settings {
            render_scale_pct: 75,
            upscaling: UpscalingMode::Bilinear,
            anti_aliasing: AntiAliasing::Msaa4xFxaa,
            texture_filtering: TextureFiltering::Anisotropic8x,
            hdr: true,
            tonemap: TonemapMode::Aces,
            bloom: BloomQuality::Medium,
            sharpness_pct: 35,
            gamma: 1.2,
            vignette: VignetteQuality::Low,
            smooth_lighting: false,
            fog_enabled: false,
            weather_detail: WeatherDetail::High,
            ..Settings::default()
        };

        assert_eq!(
            settings.to_graphics_config(),
            GraphicsConfig {
                render_scale: 0.75,
                upscaling: UpscalingMode::Bilinear,
                anti_aliasing: AntiAliasing::Msaa4xFxaa,
                texture_filtering: TextureFiltering::Anisotropic8x,
                hdr: true,
                tonemap: TonemapMode::Aces,
                bloom: BloomQuality::Medium,
                sharpness: 0.35,
                gamma: 1.2,
                vignette: VignetteQuality::Low,
                smooth_lighting: false,
                fog_enabled: false,
                weather_detail: WeatherDetail::High,
                ..GraphicsConfig::default()
            }
        );

        let out_of_bounds = Settings {
            render_scale_pct: 999,
            sharpness_pct: 250,
            gamma: 5.0,
            ..Settings::default()
        };
        let clamped = out_of_bounds.to_graphics_config();
        assert_eq!(clamped.render_scale, 2.0);
        assert_eq!(clamped.sharpness, 1.0);
        assert_eq!(clamped.gamma, 1.5);
    }

    #[test]
    fn settings_constants_and_non_finite_gamma_and_single_section_omission() {
        assert_eq!(RENDER_SCALE_MIN, 50);
        assert_eq!(RENDER_SCALE_MAX, 200);
        assert_eq!(RENDER_SCALE_STEP, 5);
        assert_eq!(DEFAULT_RENDER_SCALE_PCT, 100);
        assert_eq!(SHARPNESS_MIN, 0);
        assert_eq!(SHARPNESS_MAX, 100);
        assert_eq!(SHARPNESS_STEP, 5);
        assert_eq!(DEFAULT_SHARPNESS_PCT, 0);
        assert_eq!(GAMMA_MIN, 0.70);
        assert_eq!(GAMMA_MAX, 1.50);
        assert_eq!(GAMMA_STEP, 0.05);
        assert_eq!(DEFAULT_GAMMA, 1.0);
        assert_eq!(FRAME_LIMIT_PRESETS, [0, 30, 60, 90, 120, 144, 165, 240]);
        assert_eq!(
            STANDARD_RESOLUTIONS,
            [
                (1280, 720),
                (1600, 900),
                (1920, 1080),
                (2560, 1440),
                (3840, 2160),
            ]
        );

        let dir = tempdir().unwrap();

        // Explicit window_mode overrides legacy fullscreen, and non-finite gamma warns & falls back.
        let path = write_settings_file(
            &dir,
            "[video]\nwindow_mode = \"windowed\"\nfullscreen = true\nframe_limit = 5000\nresolution_width = 99999\nresolution_height = 1080\n[post_processing]\ngamma = nan\n",
        );
        let (loaded, warnings) = load_with_warnings(&path);
        assert_eq!(loaded.window_mode, WindowMode::Windowed);
        assert!(!loaded.fullscreen);
        assert_eq!(loaded.frame_limit, 1000);
        assert_eq!(loaded.resolution, Resolution::Native);
        assert_eq!(loaded.gamma, DEFAULT_GAMMA);
        let fields = warning_fields(&warnings);
        assert!(fields.contains(&"video.frame_limit"));
        assert!(fields.contains(&"video.resolution_width"));
        assert!(fields.contains(&"post_processing.gamma"));

        // Single non-default [graphics] setting omits [post_processing] and default keys.
        let save_path = dir.path().join("partial.toml");
        let only_graphics = Settings {
            smooth_lighting: false,
            ..Settings::default()
        };
        only_graphics.save(&save_path).unwrap();
        let text = fs::read_to_string(&save_path).unwrap();
        assert!(text.contains("[graphics]"), "{text}");
        assert!(text.contains("smooth_lighting = false"), "{text}");
        assert!(!text.contains("[post_processing]"), "{text}");
        assert!(!text.contains("anti_aliasing"), "{text}");

        // Non-preset fields do not invalidate detected_preset, while any preset field mutation does.
        let mut preset = Settings::default();
        preset.apply_preset(GraphicsPreset::High);
        preset.fov_degrees = 100.0;
        preset.gamma = 1.3;
        preset.window_mode = WindowMode::Borderless;
        assert_eq!(preset.detected_preset(), GraphicsPreset::High);

        let mutations: [fn(&mut Settings); 20] = [
            |s| s.render_distance = 12,
            |s| s.render_scale_pct = 90,
            |s| s.upscaling = UpscalingMode::Bilinear,
            |s| s.sharpness_pct = 50,
            |s| s.anti_aliasing = AntiAliasing::Off,
            |s| s.texture_filtering = TextureFiltering::Nearest,
            |s| s.hdr = false,
            |s| s.tonemap = TonemapMode::Reinhard,
            |s| s.bloom = BloomQuality::High,
            |s| s.vignette = VignetteQuality::Medium,
            |s| s.smooth_lighting = false,
            |s| s.fog_enabled = false,
            |s| s.weather_detail = WeatherDetail::Off,
            |s| s.dynamic_sunlight = false,
            |s| s.shadows = ShadowQuality::Low,
            |s| s.shadow_distance = 160,
            |s| s.soft_shadows = false,
            |s| s.contact_shadows = false,
            |s| s.volumetric_sunlight = VolumetricQuality::Off,
            |s| s.water_reflections = WaterReflections::Off,
        ];
        for (idx, mutate) in mutations.into_iter().enumerate() {
            let mut mutated = preset.clone();
            mutate(&mut mutated);
            assert_eq!(
                mutated.detected_preset(),
                GraphicsPreset::Custom,
                "mutation {idx} should detect Custom"
            );
        }
    }

    #[test]
    fn shaders_section_omits_defaults_round_trips_and_warns_per_field() {
        let dir = tempdir().unwrap();

        let default_path = dir.path().join("default_shaders.toml");
        Settings::default().save(&default_path).unwrap();
        let default_toml = fs::read_to_string(&default_path).unwrap();
        assert!(!default_toml.contains("[shaders]"), "{default_toml}");

        let custom = Settings {
            dynamic_sunlight: true,
            shadows: ShadowQuality::High,
            shadow_distance: 192,
            soft_shadows: false,
            contact_shadows: true,
            volumetric_sunlight: VolumetricQuality::Medium,
            water_reflections: WaterReflections::SsrHigh,
            ..Settings::default()
        };
        let custom_path = dir.path().join("custom_shaders.toml");
        custom.save(&custom_path).unwrap();
        let custom_toml = fs::read_to_string(&custom_path).unwrap();
        assert!(custom_toml.contains("[shaders]"), "{custom_toml}");

        let (loaded, warnings) = load_with_warnings(&custom_path);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(loaded, custom);

        let bad_path = write_settings_file(
            &dir,
            "[shaders]\ndynamic_sunlight = \"yes\"\nshadows = \"raytraced\"\nshadow_distance = 999\nsoft_shadows = 123\ncontact_shadows = true\nvolumetric_sunlight = \"ultra\"\nwater_reflections = \"planar\"\n",
        );
        let (fallback, bad_warnings) = load_with_warnings(&bad_path);
        assert!(!fallback.dynamic_sunlight);
        assert_eq!(fallback.shadows, ShadowQuality::Off);
        assert_eq!(fallback.shadow_distance, SHADOW_DISTANCE_MAX as u16);
        assert!(fallback.soft_shadows);
        assert!(fallback.contact_shadows);
        assert_eq!(fallback.volumetric_sunlight, VolumetricQuality::Off);
        assert_eq!(fallback.water_reflections, WaterReflections::Off);

        let fields = warning_fields(&bad_warnings);
        assert!(fields.contains(&"shaders.dynamic_sunlight"));
        assert!(fields.contains(&"shaders.shadows"));
        assert!(fields.contains(&"shaders.shadow_distance"));
        assert!(fields.contains(&"shaders.soft_shadows"));
        assert!(fields.contains(&"shaders.volumetric_sunlight"));
        assert!(fields.contains(&"shaders.water_reflections"));
    }
}
