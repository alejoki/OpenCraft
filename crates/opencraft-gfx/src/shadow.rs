//! Real-time cascaded shadow maps, dynamic sunlight, contact shadows, and volumetric godrays.
//!
//! All pipelines use core `wgpu 0.19` (`Features::empty()`, `Limits::default()`):
//! - Cascaded shadow map array (`Depth32Float`, `D2Array`, up to 3 texel-snapped cascades).
//! - Opaque depth resolve (`R32Float` unfilterable/unblendable, read everywhere via `textureLoad`).
//! - Screen-space raycast contact shadows (multiplicative pass onto `world_color_view`).
//! - Half-resolution raymarched volumetric sunlight + 2-pass depth-aware bilateral blur +
//!   additive composite before HDR bloom & tonemapping.
//! - Shadow-receiving boxed mob pipeline sharing [`crate::model::model_vertex_layout`].

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::buffer::{ChunkRenderStore, QUAD_VERTICES};
use crate::config::GraphicsConfig;
use crate::context::{RenderContext, DEPTH_FORMAT};
use crate::mesh::quad::PackedQuad;
use crate::model::model_vertex_layout;
use crate::post::SceneTargets;
use crate::sky::SkyUniform;
use crate::weather::Precipitation;
use opencraft_core::camera::{Camera, Frustum};
use opencraft_core::chunk::CHUNK_SIZE;

/// Maximum number of directional shadow cascades supported by [`ShadowStage`].
pub const MAX_SHADOW_CASCADES: usize = 3;

/// Per-cascade uniform uploaded via dynamic offsets for shadow depth passes.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct CascadeUniform {
    pub view_proj: [[f32; 4]; 4],
}

/// Shared lighting, CSM shadow, water reflection, and volumetric uniform block (384 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct LightingShadowUniform {
    /// Light-space view-projection matrices for cascades 0..3.
    pub cascade_view_proj: [[[f32; 4]; 4]; MAX_SHADOW_CASCADES],
    /// `(split0, split1, split2, max_shadow_dist)` in world blocks.
    pub cascade_splits: [f32; 4],
    /// `(light_dir.x, light_dir.y, light_dir.z, light_strength)`.
    pub light_dir_strength: [f32; 4],
    /// `(sun_r, sun_g, sun_b, ambient_floor)`.
    pub sun_color_ambient_floor: [f32; 4],
    /// `(amb_r, amb_g, amb_b, packed_flags)`.
    pub sky_ambient_flags: [f32; 4],
    /// `(inv_shadow_res, normal_bias, depth_bias, pcf_taps)`.
    pub shadow_params: [f32; 4],
    /// Inverse of the camera's effective `view_proj` for NDC-to-world reconstruction.
    pub camera_inv_view_proj: [[f32; 4]; 4],
    /// `(time_secs, wave_strength, reflection_mode, ssr_steps)`.
    pub water_params: [f32; 4],
    /// `(density, scatter_g, intensity, ray_steps)`.
    pub volumetric_params: [f32; 4],
    /// `(scaled_w, scaled_h, 1.0 / scaled_w, 1.0 / scaled_h)`.
    pub screen_params: [f32; 4],
}

impl Default for LightingShadowUniform {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Active directional celestial light resolved for the current frame.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ActiveLight {
    /// Unit vector pointing FROM the scene TOWARD the light source (elevation clamped >= 0.15).
    pub dir: Vec3,
    /// Linear RGB color of direct sunlight/moonlight.
    pub color: [f32; 3],
    /// Linear RGB color of sky-hemisphere ambient light inside shadows.
    pub ambient: [f32; 3],
    /// Overall intensity multiplier (`0.0..=1.0`, incorporating horizon fade & weather attenuation).
    pub strength: f32,
    /// `true` when the moon is the active shadow/light caster.
    pub is_night: bool,
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Computes monotonic cascade far split distances in world blocks for `shadow_distance`.
pub fn compute_cascade_splits(shadow_distance: u16, cascade_count: u32) -> [f32; 3] {
    let max_d = shadow_distance.max(16) as f32;
    match cascade_count {
        0 => [max_d, max_d, max_d],
        1 => [max_d, max_d, max_d],
        2 => [(max_d * 0.28).max(16.0), max_d, max_d],
        _ => [(max_d * 0.16).max(12.0), (max_d * 0.44).max(28.0), max_d],
    }
}

/// Resolves active directional sun/moon light, horizon fade, twilight tint, and weather attenuation.
pub fn compute_active_light(
    celestial: &SkyUniform,
    _day_factor: f32,
    weather: Precipitation,
) -> ActiveLight {
    let sun_dir = Vec3::from_array([
        celestial.sun_dir[0],
        celestial.sun_dir[1],
        celestial.sun_dir[2],
    ])
    .normalize_or_zero();
    let moon_dir = Vec3::from_array([
        celestial.moon_dir[0],
        celestial.moon_dir[1],
        celestial.moon_dir[2],
    ])
    .normalize_or_zero();

    let is_night = sun_dir.y < 0.0;
    let raw_dir = if is_night {
        if moon_dir.length_squared() > 1e-4 {
            moon_dir
        } else {
            Vec3::Y
        }
    } else if sun_dir.length_squared() > 1e-4 {
        sun_dir
    } else {
        Vec3::Y
    };

    let horizon_fade = smoothstep(0.0, 0.12, raw_dir.y);
    let weather_scale = match weather {
        Precipitation::Clear => 1.0,
        Precipitation::Rain => 0.25,
        Precipitation::Snowfall => 0.35,
    };
    let strength = (horizon_fade * weather_scale).clamp(0.0, 1.0);

    // Clamp shadow caster elevation to >= 0.15 so near-horizon rays never stretch
    // shadow frustums across kilometers of terrain.
    let clamped_y = raw_dir.y.max(0.15);
    let horiz = Vec3::new(raw_dir.x, 0.0, raw_dir.z);
    let horiz_len = horiz.length();
    let dir = if horiz_len > 1e-5 {
        let target_horiz = (1.0 - clamped_y * clamped_y).max(0.0).sqrt();
        Vec3::new(
            (horiz.x / horiz_len) * target_horiz,
            clamped_y,
            (horiz.z / horiz_len) * target_horiz,
        )
        .normalize()
    } else {
        Vec3::Y
    };

    let (color, ambient) = if is_night {
        ([0.38, 0.50, 0.74], [0.12, 0.16, 0.26])
    } else {
        let noon_t = smoothstep(0.05, 0.38, raw_dir.y);
        let dawn_sun = [1.18, 0.66, 0.36];
        let noon_sun = [0.96, 0.92, 0.84];
        let dawn_amb = [0.30, 0.28, 0.38];
        let noon_amb = [0.40, 0.47, 0.58];
        (
            lerp3(dawn_sun, noon_sun, noon_t),
            lerp3(dawn_amb, noon_amb, noon_t),
        )
    };

    ActiveLight {
        dir,
        color,
        ambient,
        strength,
        is_night,
    }
}

/// Computes a texel-snapped orthographic light `view_proj` covering the camera sub-frustum `[near, far]`.
pub fn compute_cascade_view_proj(
    camera: &Camera,
    aspect: f32,
    near: f32,
    far: f32,
    light_dir: Vec3,
    resolution: u32,
) -> Mat4 {
    let near = near.max(0.1);
    let far = far.max(near + 1.0);
    let light_dir = if light_dir.length_squared() > 1e-6 {
        light_dir.normalize()
    } else {
        Vec3::Y
    };

    // Analytic sub-frustum bounding sphere is 100% invariant to camera rotation,
    // preventing cascade scale breathing / shadow edge shimmer when looking around.
    let half_h = far * (camera.fov_y_radians * 0.5).tan();
    let half_w = half_h * aspect.max(0.1);
    let half_len = 0.5 * (far - near);
    let radius = (half_w * half_w + half_h * half_h + half_len * half_len)
        .sqrt()
        .ceil()
        .max(1.0);
    let center = camera.position + camera.forward() * (0.5 * (near + far));

    // Sun orbits in the XY plane (z == 0), so using +Z (falling back to +X only
    // when looking along Z) prevents gimbal flips as the sun passes zenith at noon.
    let light_up = if light_dir.z.abs() < 0.99 {
        Vec3::Z
    } else {
        Vec3::X
    };
    let light_rot = Mat4::look_to_rh(Vec3::ZERO, -light_dir, light_up);
    // Anchor texel snapping to a local 32-block cell so rotational angle changes
    // scale by local cell offset (<= 27 blocks) instead of distance from world origin.
    let anchor = (center / 32.0).round() * 32.0;
    let rel_ls = light_rot.transform_point3(center - anchor);
    let texel_size = (2.0 * radius) / resolution.max(1) as f32;
    let snapped_x = (rel_ls.x / texel_size).round() * texel_size;
    let snapped_y = (rel_ls.y / texel_size).round() * texel_size;
    let z_snap = texel_size.max(0.25);
    let snapped_z = (rel_ls.z / z_snap).round() * z_snap;
    let snapped_center = anchor
        + light_rot
            .inverse()
            .transform_point3(Vec3::new(snapped_x, snapped_y, snapped_z));

    let pullback = radius + 128.0;
    let push_far = radius + 64.0;
    let light_eye = snapped_center + light_dir * pullback;
    let light_view = Mat4::look_to_rh(light_eye, -light_dir, light_up);
    let light_proj =
        Mat4::orthographic_rh(-radius, radius, -radius, radius, 0.1, pullback + push_far);
    light_proj * light_view
}

/// Packs active shader-pack runtime booleans into exact integer bits `0..=8` for uniform transport.
pub fn pack_shader_flags(cfg: &GraphicsConfig, is_night: bool, hdr: bool) -> f32 {
    let mut bits: u32 = 0;
    if cfg.dynamic_sunlight {
        bits |= 1 << 0;
    }
    if cfg.shadows_enabled() {
        bits |= 1 << 1;
        if cfg.soft_shadows {
            bits |= 1 << 2;
        }
    }
    if cfg.contact_shadows_active() {
        bits |= 1 << 3;
    }
    if cfg.volumetrics_active() {
        bits |= 1 << 4;
    }
    if is_night {
        bits |= 1 << 5;
    }
    if hdr {
        bits |= 1 << 6;
    }
    if cfg.water_reflections.is_enabled() {
        bits |= 1 << 7;
    }
    if cfg.water_reflections.uses_ssr() {
        bits |= 1 << 8;
    }
    bits as f32
}

/// Shared WGSL snippet declaring [`LightingShadowUniform`] and CSM sampling helpers.
pub const LIGHTING_SHADOW_WGSL_COMMON: &str = r#"
struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};
"#;

/// Depth-only voxel shadow caster shader (supports cutout alpha discard for leaves & crops).
pub const SHADOW_VOXEL_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct ChunkUniform {
    origin: vec4<f32>,
};

struct CascadeUniform {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> camera: CameraUniform;
@group(0) @binding(1) var block_tex: texture_2d_array<f32>;
@group(0) @binding(2) var block_sampler: sampler;
@group(1) @binding(0) var<uniform> chunk: ChunkUniform;
@group(2) @binding(0) var<uniform> cascade: CascadeUniform;

struct ShadowVertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) tex_layer: u32,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @location(0) quad_words: vec2<u32>,
) -> ShadowVertexOut {
    let w0 = quad_words.x;
    let w1 = quad_words.y;

    let qx = f32(w0 & 31u);
    let qy = f32((w0 >> 5u) & 31u);
    let qz = f32((w0 >> 10u) & 31u);
    let qw = f32(((w0 >> 15u) & 31u) + 1u);
    let qh = f32(((w0 >> 20u) & 31u) + 1u);
    let face_dir = (w0 >> 25u) & 7u;
    let tex_layer = w1 & 255u;
    let ao_packed = (w1 >> 8u) & 255u;

    let ao00 = ao_packed & 3u;
    let ao10 = (ao_packed >> 2u) & 3u;
    let ao01 = (ao_packed >> 4u) & 3u;
    let ao11 = (ao_packed >> 6u) & 3u;
    let flip_diag = (ao00 + ao11) > (ao10 + ao01);

    var corner: u32 = 0u;
    if !flip_diag {
        switch vid {
            case 0u: { corner = 0u; }
            case 1u: { corner = 1u; }
            case 2u: { corner = 2u; }
            case 3u: { corner = 2u; }
            case 4u: { corner = 1u; }
            default: { corner = 3u; }
        }
    } else {
        switch vid {
            case 0u: { corner = 0u; }
            case 1u: { corner = 1u; }
            case 2u: { corner = 3u; }
            case 3u: { corner = 0u; }
            case 4u: { corner = 3u; }
            default: { corner = 2u; }
        }
    }

    let u_bit = f32(corner & 1u);
    let v_bit = f32((corner >> 1u) & 1u);
    let is_cross = face_dir >= 6u;

    var local_pos: vec3<f32>;
    var uv: vec2<f32>;
    if is_cross {
        let inset = 0.146;
        let span = 1.0 - 2.0 * inset;
        var base = vec3<f32>(qx + inset, qy, qz + inset);
        var step_u = vec3<f32>(span, 0.0, span);
        if face_dir == 7u {
            base = vec3<f32>(qx + inset + span, qy, qz + inset);
            step_u = vec3<f32>(-span, 0.0, span);
        }
        local_pos = base + step_u * u_bit + vec3<f32>(0.0, v_bit, 0.0);
        uv = vec2<f32>(u_bit, v_bit);
    } else {
        let u_off = u_bit * qw;
        let v_off = v_bit * qh;
        let d_off = select(0.0, 1.0, (face_dir & 1u) == 0u);
        let axis = face_dir >> 1u;
        if axis == 0u {
            local_pos = vec3<f32>(qx + d_off, qy + v_off, qz + u_off);
            uv = vec2<f32>(u_off, qh - v_off);
        } else if axis == 1u {
            local_pos = vec3<f32>(qx + u_off, qy + d_off, qz + v_off);
            uv = vec2<f32>(u_off, v_off);
        } else {
            local_pos = vec3<f32>(qx + u_off, qy + v_off, qz + d_off);
            uv = vec2<f32>(u_off, qh - v_off);
        }
    }

    let world_pos = chunk.origin.xyz + local_pos;
    var out: ShadowVertexOut;
    out.clip_pos = cascade.view_proj * vec4<f32>(world_pos, 1.0);
    out.uv = uv;
    out.tex_layer = tex_layer;
    return out;
}

@fragment
fn fs_main(in: ShadowVertexOut) {
    let tex_color = textureSampleLevel(block_tex, block_sampler, in.uv, i32(in.tex_layer), 0.0);
    if tex_color.a < 0.5 {
        discard;
    }
}
"#;

/// Depth-only mob shadow caster shader consuming [`crate::model::ModelVertex`].
pub const SHADOW_MOB_SHADER_WGSL: &str = r#"
struct CascadeUniform {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> cascade: CascadeUniform;

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) tex_layer: u32,
    @location(3) shade: f32,
    @location(4) flash: f32,
) -> @builtin(position) vec4<f32> {
    return cascade.view_proj * vec4<f32>(position, 1.0);
}
"#;

/// Shadow-receiving and dynamically lit mob shader using the untouched 32-byte `ModelVertex`.
pub const SHADOWED_MODEL_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: CameraUniform;
@group(0) @binding(1) var block_texture: texture_2d_array<f32>;
@group(0) @binding(2) var block_sampler: sampler;

@group(1) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(1) @binding(1) var shadow_map: texture_depth_2d_array;
@group(1) @binding(2) var shadow_sampler: sampler_comparison;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) tex_layer: u32,
    @location(2) shade: f32,
    @location(3) flash: f32,
    @location(4) fog: f32,
    @location(5) world_pos: vec3<f32>,
    @location(6) cam_dist: f32,
};

fn sample_cascade_pcf(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, cascade_idx: i32, soft: bool, taps: i32) -> f32 {
    var vp = lighting.cascade_vp_0;
    if cascade_idx == 1 {
        vp = lighting.cascade_vp_1;
    } else if cascade_idx == 2 {
        vp = lighting.cascade_vp_2;
    }
    let r0 = vec3<f32>(vp[0].x, vp[1].x, vp[2].x);
    let r1 = vec3<f32>(vp[0].y, vp[1].y, vp[2].y);
    let r2 = vec3<f32>(vp[0].z, vp[1].z, vp[2].z);
    let len0 = max(length(r0), 1e-5);
    let len1 = max(length(r1), 1e-5);
    let len2 = max(length(r2), 1e-5);
    let texel = lighting.shadow_params.x;
    let texel_world = (2.0 * texel) / len0;
    let normal_bias = texel_world * (0.75 + 0.9 * (1.0 - ndotl));
    let biased_pos = world_pos + normal * normal_bias;
    let sc = vp * vec4<f32>(biased_pos, 1.0);
    let ndc = sc.xyz / max(sc.w, 1e-5);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if uv.x <= 0.002 || uv.x >= 0.998 || uv.y <= 0.002 || uv.y >= 0.998 || ndc.z <= 0.0 || ndc.z >= 1.0 {
        return 1.0;
    }
    let cmp_z = clamp(ndc.z - lighting.shadow_params.z, 0.0, 1.0);
    if !soft || taps <= 1 {
        return textureSampleCompareLevel(shadow_map, shadow_sampler, uv, cascade_idx, cmp_z);
    }

    // Receiver-plane depth bias removes self-shadow acne when PCF offsets sample across angled surfaces.
    let nr = dot(normal, r0 / len0);
    let nu = dot(normal, r1 / len1);
    let nl = dot(normal, r2 / len2);
    let denom = select(min(nl, -0.18), max(nl, 0.18), nl >= 0.0);
    let dz_du = -(nr * 2.0 * len2) / (len0 * denom);
    let dz_dv = (nu * 2.0 * len2) / (len1 * denom);

    var sum = 0.0;
    var wsum = 0.0;
    if taps <= 4 {
        let step = texel * 1.15;
        for (var iy = 0; iy < 2; iy = iy + 1) {
            for (var ix = 0; ix < 2; ix = ix + 1) {
                let duv = vec2<f32>(f32(ix) - 0.5, f32(iy) - 0.5) * step;
                let tap_z = clamp(cmp_z + clamp(duv.x * dz_du + duv.y * dz_dv, -0.004, 0.004), 0.0, 1.0);
                sum = sum + textureSampleCompareLevel(shadow_map, shadow_sampler, uv + duv, cascade_idx, tap_z);
                wsum = wsum + 1.0;
            }
        }
    } else if taps <= 12 {
        let step = texel * 1.10;
        for (var iy = -1; iy <= 1; iy = iy + 1) {
            let wy = select(1.0, 2.0, iy == 0);
            for (var ix = -1; ix <= 1; ix = ix + 1) {
                let wx = select(1.0, 2.0, ix == 0);
                let w = wx * wy;
                let duv = vec2<f32>(f32(ix), f32(iy)) * step;
                let tap_z = clamp(cmp_z + clamp(duv.x * dz_du + duv.y * dz_dv, -0.004, 0.004), 0.0, 1.0);
                sum = sum + textureSampleCompareLevel(shadow_map, shadow_sampler, uv + duv, cascade_idx, tap_z) * w;
                wsum = wsum + w;
            }
        }
    } else {
        let step = texel * 1.05;
        for (var iy = 0; iy < 4; iy = iy + 1) {
            let wy = select(1.0, 2.0, iy == 1 || iy == 2);
            let oy = f32(iy) - 1.5;
            for (var ix = 0; ix < 4; ix = ix + 1) {
                let wx = select(1.0, 2.0, ix == 1 || ix == 2);
                let ox = f32(ix) - 1.5;
                let w = wx * wy;
                let duv = vec2<f32>(ox, oy) * step;
                let tap_z = clamp(cmp_z + clamp(duv.x * dz_du + duv.y * dz_dv, -0.004, 0.004), 0.0, 1.0);
                sum = sum + textureSampleCompareLevel(shadow_map, shadow_sampler, uv + duv, cascade_idx, tap_z) * w;
                wsum = wsum + w;
            }
        }
    }
    return sum / max(wsum, 1.0);
}

fn eval_csm_shadow(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, cam_dist: f32, soft: bool, taps: i32) -> f32 {
    let max_dist = lighting.cascade_splits.w;
    if cam_dist >= max_dist {
        return 1.0;
    }
    var cascade_idx = 0;
    var split_end = lighting.cascade_splits.x;
    if cam_dist > lighting.cascade_splits.y && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5 {
        cascade_idx = 2;
        split_end = lighting.cascade_splits.z;
    } else if cam_dist > lighting.cascade_splits.x && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5 {
        cascade_idx = 1;
        split_end = lighting.cascade_splits.y;
    }
    var vis = sample_cascade_pcf(world_pos, normal, ndotl, cascade_idx, soft, taps);
    if cascade_idx < 2 {
        let blend_start = split_end * 0.85;
        let next_exists = (cascade_idx == 0 && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5)
            || (cascade_idx == 1 && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5);
        if next_exists && cam_dist > blend_start {
            let next_vis = sample_cascade_pcf(world_pos, normal, ndotl, cascade_idx + 1, soft, taps);
            let t = clamp((cam_dist - blend_start) / max(split_end - blend_start, 0.01), 0.0, 1.0);
            vis = mix(vis, next_vis, t);
        }
    }
    let edge_fade = smoothstep(max_dist * 0.85, max_dist, cam_dist);
    return mix(vis, 1.0, edge_fade);
}

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) tex_layer: u32,
    @location(3) shade: f32,
    @location(4) flash: f32,
) -> VertexOutput {
    let cam_dist = distance(position, camera.camera_pos.xyz);
    let fog_start = camera.fog_start_end.x;
    let fog_end = camera.fog_start_end.y;
    let fog_t = clamp((cam_dist - fog_start) / max(fog_end - fog_start, 1.0), 0.0, 1.0);

    var out: VertexOutput;
    out.clip_pos = camera.view_proj * vec4<f32>(position, 1.0);
    out.uv = uv;
    out.tex_layer = tex_layer;
    out.shade = shade;
    out.flash = flash;
    out.fog = fog_t * fog_t;
    out.world_pos = position;
    out.cam_dist = cam_dist;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let raw_n = cross(dpdy(in.world_pos), dpdx(in.world_pos));
    let n_unit = select(vec3<f32>(0.0, 1.0, 0.0), normalize(raw_n), dot(raw_n, raw_n) > 1e-10);
    let n = select(n_unit, -n_unit, dot(n_unit, camera.camera_pos.xyz - in.world_pos) < 0.0);
    let texel = textureSampleLevel(block_texture, block_sampler, in.uv, i32(in.tex_layer), 0.0);

    let flags = u32(max(lighting.sky_ambient_flags.w, 0.0) + 0.5);
    let dyn_sun = (flags & 1u) != 0u;
    let shadows_on = (flags & 2u) != 0u;
    let soft_on = (flags & 4u) != 0u;

    var rgb = texel.rgb * in.shade;
    if dyn_sun || shadows_on {
        let l_dir = normalize(lighting.light_dir_strength.xyz);
        let l_str = lighting.light_dir_strength.w;
        let ndotl_raw = dot(n, l_dir);
        let ndotl = max(ndotl_raw, 0.0);
        var shadow_vis = 1.0;
        if shadows_on && ndotl_raw > 0.0 {
            let taps = i32(lighting.shadow_params.w + 0.5);
            shadow_vis = eval_csm_shadow(in.world_pos, n, ndotl, in.cam_dist, soft_on, taps);
        }
        if dyn_sun {
            let sky_exp = smoothstep(0.08, 0.85, in.shade);
            let direct = lighting.sun_color_ambient_floor.rgb * (ndotl * l_str * shadow_vis * sky_exp);
            let hemi = mix(0.68, 1.0, n.y * 0.5 + 0.5);
            let amb = lighting.sky_ambient_flags.rgb * (hemi * max(in.shade, 0.08) * lighting.sun_color_ambient_floor.w);
            rgb = texel.rgb * (direct + amb);
        } else {
            let sun_facing = smoothstep(0.0, 0.20, ndotl_raw);
            let shadow_tint = mix(vec3<f32>(0.54, 0.57, 0.64), vec3<f32>(1.0), mix(1.0, shadow_vis, sun_facing));
            rgb = rgb * shadow_tint;
        }
    }

    rgb = mix(rgb, vec3<f32>(1.0, 0.15, 0.1), in.flash);
    let final_rgb = mix(rgb, camera.fog_color.rgb, in.fog);
    return vec4<f32>(final_rgb, 1.0);
}
"#;

/// Fullscreen 1x depth resolve (`Depth32Float` -> `R32Float`, `blend: None`).
pub const DEPTH_RESOLVE_1X_WGSL: &str = r#"
@group(0) @binding(0) var depth_tex: texture_depth_2d;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) f32 {
    return textureLoad(depth_tex, vec2<i32>(pos.xy), 0);
}
"#;

/// Fullscreen 4x MSAA depth resolve taking the closest (`min`) sample (`Depth32Float` -> `R32Float`).
pub const DEPTH_RESOLVE_4X_WGSL: &str = r#"
@group(0) @binding(0) var depth_tex: texture_depth_multisampled_2d;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) f32 {
    let coord = vec2<i32>(pos.xy);
    let d0 = textureLoad(depth_tex, coord, 0);
    let d1 = textureLoad(depth_tex, coord, 1);
    let d2 = textureLoad(depth_tex, coord, 2);
    let d3 = textureLoad(depth_tex, coord, 3);
    return min(min(d0, d1), min(d2, d3));
}
"#;

/// Screen-space raycast contact shadows (multiplicative pass onto `world_color_view`).
pub const CONTACT_SHADOW_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: CameraUniform;
@group(1) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(1) @binding(4) var opaque_depth_tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn load_depth(coord: vec2<i32>, dims: vec2<i32>) -> f32 {
    return textureLoad(opaque_depth_tex, clamp(coord, vec2<i32>(0), dims - vec2<i32>(1)), 0).r;
}

fn world_from_uv_depth(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec3<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth);
    let world_h = lighting.camera_inv_view_proj * vec4<f32>(ndc, 1.0);
    return world_h.xyz / max(abs(world_h.w), 1e-5);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let dims = vec2<i32>(i32(lighting.screen_params.x), i32(lighting.screen_params.y));
    let depth = load_depth(coord, dims);
    if depth >= 0.99998 {
        return vec4<f32>(1.0, 1.0, 1.0, 1.0);
    }

    let uv = pos.xy * lighting.screen_params.zw;
    let world_pos = world_from_uv_depth(uv, depth);
    let dist = distance(world_pos, camera.camera_pos.xyz);
    if dist > 28.0 {
        return vec4<f32>(1.0, 1.0, 1.0, 1.0);
    }

    // Edge-preserving normal reconstruction avoids silhouette edge haloing.
    let d_l = load_depth(coord + vec2<i32>(-1, 0), dims);
    let d_r = load_depth(coord + vec2<i32>(1, 0), dims);
    let d_u = load_depth(coord + vec2<i32>(0, -1), dims);
    let d_d = load_depth(coord + vec2<i32>(0, 1), dims);

    let px = lighting.screen_params.z;
    let py = lighting.screen_params.w;
    let p_dx = select(
        world_pos - world_from_uv_depth(uv + vec2<f32>(-px, 0.0), d_l),
        world_from_uv_depth(uv + vec2<f32>(px, 0.0), d_r) - world_pos,
        abs(d_r - depth) < abs(d_l - depth)
    );
    let p_dy = select(
        world_pos - world_from_uv_depth(uv + vec2<f32>(0.0, -py), d_u),
        world_from_uv_depth(uv + vec2<f32>(0.0, py), d_d) - world_pos,
        abs(d_d - depth) < abs(d_u - depth)
    );

    let raw_n = cross(p_dy, p_dx);
    let n_unit = select(vec3<f32>(0.0, 1.0, 0.0), normalize(raw_n), dot(raw_n, raw_n) > 1e-10);
    let view_vec = camera.camera_pos.xyz - world_pos;
    let n = select(n_unit, -n_unit, dot(n_unit, view_vec) < 0.0);

    let l_dir = normalize(lighting.light_dir_strength.xyz);
    let l_str = lighting.light_dir_strength.w;
    let ndotl = dot(n, l_dir);
    if ndotl <= 0.08 {
        return vec4<f32>(1.0, 1.0, 1.0, 1.0);
    }

    let ign = fract(52.9829189 * fract(dot(pos.xy, vec2<f32>(0.06711056, 0.00583715))));
    let ray_origin = world_pos + n * (0.03 + dist * 0.002) + l_dir * 0.025;
    let min_thick = 0.025 + dist * 0.0015;
    let max_thick = 0.28 + dist * 0.008;
    var occluded = 0.0;
    let step_len = 0.068;
    for (var i = 1; i <= 8; i = i + 1) {
        let t = (f32(i) - 0.5 + ign * 0.5) * step_len;
        let sample_world = ray_origin + l_dir * t;
        let sc = camera.view_proj * vec4<f32>(sample_world, 1.0);
        if sc.w <= 0.001 {
            continue;
        }
        let s_ndc = sc.xyz / sc.w;
        let s_uv = vec2<f32>(s_ndc.x * 0.5 + 0.5, 0.5 - s_ndc.y * 0.5);
        if s_uv.x < 0.0 || s_uv.x >= 1.0 || s_uv.y < 0.0 || s_uv.y >= 1.0 || s_ndc.z <= 0.0 || s_ndc.z >= 1.0 {
            continue;
        }
        let s_coord = clamp(vec2<i32>(s_uv * lighting.screen_params.xy), vec2<i32>(0), dims - vec2<i32>(1));
        let scene_z = textureLoad(opaque_depth_tex, s_coord, 0).r;
        if scene_z < 0.99998 && s_ndc.z > scene_z {
            let scene_world = world_from_uv_depth(s_uv, scene_z);
            let ray_dist = distance(sample_world, camera.camera_pos.xyz);
            let scene_dist = distance(scene_world, camera.camera_pos.xyz);
            let depth_diff = ray_dist - scene_dist;
            if depth_diff > min_thick && depth_diff < max_thick {
                occluded = max(occluded, 1.0 - f32(i) / 9.0);
                break;
            }
        }
    }

    let ndotl_fade = smoothstep(0.08, 0.28, ndotl);
    let dist_fade = 1.0 - smoothstep(14.0, 28.0, dist);
    let shadow_factor = 1.0 - occluded * 0.26 * l_str * dist_fade * ndotl_fade;
    return vec4<f32>(shadow_factor, shadow_factor, shadow_factor, 1.0);
}
"#;

/// Half-resolution raymarched volumetric sunlight (godrays) through CSM cascades.
pub const VOLUMETRIC_RAYMARCH_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: CameraUniform;
@group(1) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(1) @binding(1) var shadow_map: texture_depth_2d_array;
@group(1) @binding(2) var shadow_sampler: sampler_comparison;
@group(1) @binding(4) var opaque_depth_tex: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    var out: VertexOutput;
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return out;
}

fn sample_vol_shadow(world_pos: vec3<f32>, dist: f32) -> f32 {
    var vp = lighting.cascade_vp_0;
    var c_idx = 0;
    if dist > lighting.cascade_splits.y && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5 {
        vp = lighting.cascade_vp_2;
        c_idx = 2;
    } else if dist > lighting.cascade_splits.x && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5 {
        vp = lighting.cascade_vp_1;
        c_idx = 1;
    }
    let sc = vp * vec4<f32>(world_pos, 1.0);
    let ndc = sc.xyz / max(sc.w, 1e-5);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if uv.x <= 0.0 || uv.x >= 1.0 || uv.y <= 0.0 || uv.y >= 1.0 || ndc.z <= 0.0 || ndc.z >= 1.0 {
        return 1.0;
    }
    return textureSampleCompareLevel(shadow_map, shadow_sampler, uv, c_idx, clamp(ndc.z - 0.001, 0.0, 1.0));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let full_dims = vec2<i32>(i32(lighting.screen_params.x), i32(lighting.screen_params.y));
    let full_coord = clamp(vec2<i32>(in.uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
    let depth = textureLoad(opaque_depth_tex, full_coord, 0).r;

    let ndc = vec3<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0, min(depth, 0.99995));
    let world_h = lighting.camera_inv_view_proj * vec4<f32>(ndc, 1.0);
    let hit_world = world_h.xyz / world_h.w;

    let ray_vec = hit_world - camera.camera_pos.xyz;
    let ray_len_raw = length(ray_vec);
    let ray_dir = ray_vec / max(ray_len_raw, 1e-4);
    let max_dist = min(ray_len_raw, lighting.cascade_splits.w);
    let steps = max(i32(lighting.volumetric_params.w + 0.5), 1);

    let l_dir = normalize(lighting.light_dir_strength.xyz);
    let cos_theta = dot(ray_dir, l_dir);
    let sun_align = smoothstep(0.05, 0.70, cos_theta);
    let g = lighting.volumetric_params.y;
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_theta, 0.05);
    let mie = (1.0 - g2) / (4.0 * 3.14159265 * pow(denom, 1.5));
    let phase = min(mie, 2.2) * sun_align;
    if phase < 0.001 {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }

    let ign = fract(52.9829189 * fract(dot(in.clip_pos.xy, vec2<f32>(0.06711056, 0.00583715))));
    let step_len = max_dist / f32(steps);
    var accum = 0.0;
    for (var i = 0; i < steps; i = i + 1) {
        let t = (f32(i) + ign) * step_len;
        let near_fade = smoothstep(3.0, 14.0, t);
        let sample_pos = camera.camera_pos.xyz + ray_dir * t;
        accum = accum + sample_vol_shadow(sample_pos, t) * step_len * near_fade;
    }

    let density = lighting.volumetric_params.x;
    let intensity = lighting.volumetric_params.z * lighting.light_dir_strength.w;
    let scatter = (1.0 - exp(-accum * density)) * phase * intensity;
    let godray_rgb = lighting.sun_color_ambient_floor.rgb * scatter;
    return vec4<f32>(godray_rgb, 1.0);
}
"#;

/// Depth-aware separable bilateral blur for half-res volumetric buffer (horizontal).
pub const VOLUMETRIC_BLUR_H_WGSL: &str = r#"
struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(0) @binding(4) var opaque_depth_tex: texture_2d<f32>;
@group(0) @binding(5) var linear_sampler: sampler;
@group(1) @binding(0) var vol_tex: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    var out: VertexOutput;
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let vol_dims = vec2<f32>(textureDimensions(vol_tex, 0));
    let full_dims = vec2<i32>(i32(lighting.screen_params.x), i32(lighting.screen_params.y));
    let center_d = textureLoad(opaque_depth_tex, clamp(vec2<i32>(in.uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1)), 0).r;

    var sum = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var i = -2; i <= 2; i = i + 1) {
        let uv = clamp(in.uv + vec2<f32>(f32(i) / max(vol_dims.x, 1.0), 0.0), vec2<f32>(0.0), vec2<f32>(1.0));
        let tap_d = textureLoad(opaque_depth_tex, clamp(vec2<i32>(uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1)), 0).r;
        let depth_w = exp(-abs(tap_d - center_d) * 180.0);
        let spatial_w = exp(-f32(i * i) * 0.35);
        let w = spatial_w * depth_w;
        sum = sum + textureSampleLevel(vol_tex, linear_sampler, uv, 0.0).rgb * w;
        wsum = wsum + w;
    }
    return vec4<f32>(sum / max(wsum, 1e-4), 1.0);
}
"#;

/// Depth-aware separable bilateral blur for half-res volumetric buffer (vertical).
pub const VOLUMETRIC_BLUR_V_WGSL: &str = r#"
struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(0) @binding(4) var opaque_depth_tex: texture_2d<f32>;
@group(0) @binding(5) var linear_sampler: sampler;
@group(1) @binding(0) var vol_tex: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    var out: VertexOutput;
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let vol_dims = vec2<f32>(textureDimensions(vol_tex, 0));
    let full_dims = vec2<i32>(i32(lighting.screen_params.x), i32(lighting.screen_params.y));
    let center_d = textureLoad(opaque_depth_tex, clamp(vec2<i32>(in.uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1)), 0).r;

    var sum = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var i = -2; i <= 2; i = i + 1) {
        let uv = clamp(in.uv + vec2<f32>(0.0, f32(i) / max(vol_dims.y, 1.0)), vec2<f32>(0.0), vec2<f32>(1.0));
        let tap_d = textureLoad(opaque_depth_tex, clamp(vec2<i32>(uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1)), 0).r;
        let depth_w = exp(-abs(tap_d - center_d) * 180.0);
        let spatial_w = exp(-f32(i * i) * 0.35);
        let w = spatial_w * depth_w;
        sum = sum + textureSampleLevel(vol_tex, linear_sampler, uv, 0.0).rgb * w;
        wsum = wsum + w;
    }
    return vec4<f32>(sum / max(wsum, 1e-4), 1.0);
}
"#;

/// Additive composite of blurred half-res volumetric sunlight onto `scene_color`.
pub const VOLUMETRIC_COMPOSITE_WGSL: &str = r#"
struct LightingShadowUniform {
    cascade_vp_0: mat4x4<f32>,
    cascade_vp_1: mat4x4<f32>,
    cascade_vp_2: mat4x4<f32>,
    cascade_splits: vec4<f32>,
    light_dir_strength: vec4<f32>,
    sun_color_ambient_floor: vec4<f32>,
    sky_ambient_flags: vec4<f32>,
    shadow_params: vec4<f32>,
    camera_inv_view_proj: mat4x4<f32>,
    water_params: vec4<f32>,
    volumetric_params: vec4<f32>,
    screen_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(0) @binding(5) var linear_sampler: sampler;
@group(1) @binding(0) var vol_tex: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    var out: VertexOutput;
    out.clip_pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    var rgb = textureSampleLevel(vol_tex, linear_sampler, in.uv, 0.0).rgb;
    let flags = u32(max(lighting.sky_ambient_flags.w, 0.0) + 0.5);
    let hdr_on = (flags & 64u) != 0u;
    if !hdr_on {
        rgb = rgb / (vec3<f32>(1.0) + rgb);
    }
    return vec4<f32>(rgb, 0.0);
}
"#;

struct ShadowTargets {
    _shadow_tex: wgpu::Texture,
    shadow_array_view: wgpu::TextureView,
    cascade_views: [wgpu::TextureView; MAX_SHADOW_CASCADES],
    opaque_color_copy: wgpu::Texture,
    opaque_color_view: wgpu::TextureView,
    _opaque_depth_tex: wgpu::Texture,
    opaque_depth_view: wgpu::TextureView,
    _vol_a_tex: wgpu::Texture,
    vol_a_view: wgpu::TextureView,
    _vol_b_tex: wgpu::Texture,
    vol_b_view: wgpu::TextureView,
}

/// GPU resources and pass encoders for CSM shadows, depth resolve, contact shadows, and volumetrics.
pub struct ShadowStage {
    pub lighting_shadow_bgl: wgpu::BindGroupLayout,
    lighting_shadow_uniform_buffer: wgpu::Buffer,
    lighting_shadow_bind_group: wgpu::BindGroup,
    shadow_sampler: wgpu::Sampler,
    linear_clamp_sampler: wgpu::Sampler,

    _cascade_bgl: wgpu::BindGroupLayout,
    cascade_uniform_buffer: wgpu::Buffer,
    cascade_bind_group: wgpu::BindGroup,
    cascade_stride: u32,

    shadow_voxel_pipeline: wgpu::RenderPipeline,
    shadow_mob_pipeline: wgpu::RenderPipeline,

    depth_resolve_bgl: wgpu::BindGroupLayout,
    depth_resolve_msaa_bgl: wgpu::BindGroupLayout,
    depth_resolve_1x_pipeline: wgpu::RenderPipeline,
    depth_resolve_4x_pipeline: wgpu::RenderPipeline,
    depth_resolve_bg: wgpu::BindGroup,

    contact_shadow_pipeline: wgpu::RenderPipeline,

    vol_tex_bgl: wgpu::BindGroupLayout,
    vol_raymarch_pipeline: wgpu::RenderPipeline,
    vol_blur_h_pipeline: wgpu::RenderPipeline,
    vol_blur_v_pipeline: wgpu::RenderPipeline,
    vol_composite_pipeline: wgpu::RenderPipeline,
    vol_a_bg: wgpu::BindGroup,
    vol_b_bg: wgpu::BindGroup,

    targets: ShadowTargets,
}

fn cascade_slot_stride(device: &wgpu::Device) -> u32 {
    let align = device.limits().min_uniform_buffer_offset_alignment.max(16);
    let size = std::mem::size_of::<CascadeUniform>() as u32;
    size.div_ceil(align) * align
}

fn create_shadow_targets(
    device: &wgpu::Device,
    cfg: &GraphicsConfig,
    scene: &SceneTargets,
) -> ShadowTargets {
    let shadow_res = if cfg.shadows_enabled() {
        cfg.shadows.resolution().max(1)
    } else {
        1
    };
    let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("csm_shadow_map"),
        size: wgpu::Extent3d {
            width: shadow_res,
            height: shadow_res,
            depth_or_array_layers: MAX_SHADOW_CASCADES as u32,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let shadow_array_view = shadow_tex.create_view(&wgpu::TextureViewDescriptor {
        label: Some("csm_shadow_array_view"),
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        base_array_layer: 0,
        array_layer_count: Some(MAX_SHADOW_CASCADES as u32),
        ..Default::default()
    });
    let cascade_views = std::array::from_fn(|i| {
        shadow_tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some(&format!("csm_cascade_view_{i}")),
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: i as u32,
            array_layer_count: Some(1),
            ..Default::default()
        })
    });

    let (scaled_w, scaled_h) = scene.scaled_size();
    let (copy_w, copy_h) = if cfg.needs_opaque_color_copy() {
        (scaled_w, scaled_h)
    } else {
        (1, 1)
    };
    let opaque_color_copy = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("opaque_color_copy"),
        size: wgpu::Extent3d {
            width: copy_w,
            height: copy_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: scene.scene_format(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let opaque_color_view = opaque_color_copy.create_view(&wgpu::TextureViewDescriptor::default());

    let (depth_w, depth_h) = if cfg.needs_opaque_depth() {
        (scaled_w, scaled_h)
    } else {
        (1, 1)
    };
    let opaque_depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("opaque_depth_r32f"),
        size: wgpu::Extent3d {
            width: depth_w,
            height: depth_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let opaque_depth_view = opaque_depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let (vol_w, vol_h) = if cfg.volumetrics_active() {
        ((scaled_w / 2).max(1), (scaled_h / 2).max(1))
    } else {
        (1, 1)
    };
    let make_vol = |label: &str| {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: vol_w,
                height: vol_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    };
    let (vol_a_tex, vol_a_view) = make_vol("volumetric_a");
    let (vol_b_tex, vol_b_view) = make_vol("volumetric_b");

    ShadowTargets {
        _shadow_tex: shadow_tex,
        shadow_array_view,
        cascade_views,
        opaque_color_copy,
        opaque_color_view,
        _opaque_depth_tex: opaque_depth_tex,
        opaque_depth_view,
        _vol_a_tex: vol_a_tex,
        vol_a_view,
        _vol_b_tex: vol_b_tex,
        vol_b_view,
    }
}

fn create_depth_resolve_bind_group(
    device: &wgpu::Device,
    layout_1x: &wgpu::BindGroupLayout,
    layout_4x: &wgpu::BindGroupLayout,
    scene: &SceneTargets,
) -> wgpu::BindGroup {
    let layout = if scene.sample_count() > 1 {
        layout_4x
    } else {
        layout_1x
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("depth_resolve_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(scene.scaled_depth_view()),
        }],
    })
}

fn create_lighting_shadow_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform_buffer: &wgpu::Buffer,
    targets: &ShadowTargets,
    shadow_sampler: &wgpu::Sampler,
    linear_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lighting_shadow_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&targets.shadow_array_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&targets.opaque_color_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&targets.opaque_depth_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::Sampler(linear_sampler),
            },
        ],
    })
}

fn create_vol_tex_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(view),
        }],
    })
}

fn create_contact_and_composite_pipelines(
    device: &wgpu::Device,
    camera_bgl: &wgpu::BindGroupLayout,
    lighting_bgl: &wgpu::BindGroupLayout,
    vol_tex_bgl: &wgpu::BindGroupLayout,
    scene_format: wgpu::TextureFormat,
    sample_count: u32,
) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
    let contact_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("contact_shadow_shader"),
        source: wgpu::ShaderSource::Wgsl(CONTACT_SHADOW_SHADER_WGSL.into()),
    });
    let contact_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("contact_shadow_layout"),
        bind_group_layouts: &[camera_bgl, lighting_bgl],
        push_constant_ranges: &[],
    });
    let mult_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::Src,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let contact_shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("contact_shadow_pipeline"),
        layout: Some(&contact_layout),
        vertex: wgpu::VertexState {
            module: &contact_shader,
            entry_point: "vs_main",
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &contact_shader,
            entry_point: "fs_main",
            targets: &[Some(wgpu::ColorTargetState {
                format: scene_format,
                blend: Some(mult_blend),
                write_mask: wgpu::ColorWrites::COLOR,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState {
            count: sample_count,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview: None,
    });

    let comp_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("vol_composite_shader"),
        source: wgpu::ShaderSource::Wgsl(VOLUMETRIC_COMPOSITE_WGSL.into()),
    });
    let comp_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("vol_composite_layout"),
        bind_group_layouts: &[lighting_bgl, vol_tex_bgl],
        push_constant_ranges: &[],
    });
    let add_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let vol_composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vol_composite_pipeline"),
        layout: Some(&comp_layout),
        vertex: wgpu::VertexState {
            module: &comp_shader,
            entry_point: "vs_main",
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &comp_shader,
            entry_point: "fs_main",
            targets: &[Some(wgpu::ColorTargetState {
                format: scene_format,
                blend: Some(add_blend),
                write_mask: wgpu::ColorWrites::COLOR,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
    });

    (contact_shadow_pipeline, vol_composite_pipeline)
}

impl ShadowStage {
    pub fn new(
        ctx: &RenderContext,
        camera_bgl: &wgpu::BindGroupLayout,
        chunk_bgl: &wgpu::BindGroupLayout,
        cfg: &GraphicsConfig,
        scene: &SceneTargets,
    ) -> Self {
        let device = &ctx.device;

        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("csm_shadow_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let linear_clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow_linear_clamp_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let lighting_shadow_bgl =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("lighting_shadow_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(std::mem::size_of::<
                                LightingShadowUniform,
                            >()
                                as u64),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Depth,
                            view_dimension: wgpu::TextureViewDimension::D2Array,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let lighting_shadow_uniform_buffer =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lighting_shadow_uniform_buffer"),
                contents: bytemuck::bytes_of(&LightingShadowUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });

        let cascade_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("csm_cascade_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<CascadeUniform>() as u64),
                },
                count: None,
            }],
        });
        let cascade_stride = cascade_slot_stride(device);
        let cascade_uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("csm_cascade_uniform_buffer"),
            contents: &vec![0u8; cascade_stride as usize * MAX_SHADOW_CASCADES],
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let cascade_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("csm_cascade_bg"),
            layout: &cascade_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &cascade_uniform_buffer,
                    offset: 0,
                    size: NonZeroU64::new(std::mem::size_of::<CascadeUniform>() as u64),
                }),
            }],
        });

        let packed_quad_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<PackedQuad>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Uint32x2,
            }],
        };

        let shadow_voxel_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadow_voxel_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADOW_VOXEL_SHADER_WGSL.into()),
        });
        let shadow_voxel_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow_voxel_layout"),
            bind_group_layouts: &[camera_bgl, chunk_bgl, &cascade_bgl],
            push_constant_ranges: &[],
        });
        let shadow_voxel_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("shadow_voxel_pipeline"),
                layout: Some(&shadow_voxel_layout),
                vertex: wgpu::VertexState {
                    module: &shadow_voxel_shader,
                    entry_point: "vs_main",
                    buffers: &[packed_quad_layout],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shadow_voxel_shader,
                    entry_point: "fs_main",
                    targets: &[],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: true,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState {
                        constant: 1,
                        slope_scale: 1.0,
                        clamp: 0.0,
                    },
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
            });

        let shadow_mob_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadow_mob_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADOW_MOB_SHADER_WGSL.into()),
        });
        let shadow_mob_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow_mob_layout"),
            bind_group_layouts: &[&cascade_bgl],
            push_constant_ranges: &[],
        });
        let shadow_mob_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow_mob_pipeline"),
            layout: Some(&shadow_mob_layout),
            vertex: wgpu::VertexState {
                module: &shadow_mob_shader,
                entry_point: "vs_main",
                buffers: &[model_vertex_layout()],
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState {
                    constant: 1,
                    slope_scale: 1.0,
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
        });

        let depth_resolve_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("depth_resolve_1x_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let depth_resolve_msaa_bgl =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("depth_resolve_4x_bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: true,
                    },
                    count: None,
                }],
            });

        let make_depth_resolve_pipeline = |label: &str, wgsl: &str, bgl: &wgpu::BindGroupLayout| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&format!("{label}_shader")),
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("{label}_layout")),
                bind_group_layouts: &[bgl],
                push_constant_ranges: &[],
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R32Float,
                        // R32Float is unblendable in WebGPU core; blend MUST be None.
                        blend: None,
                        write_mask: wgpu::ColorWrites::RED,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
            })
        };

        let depth_resolve_1x_pipeline = make_depth_resolve_pipeline(
            "depth_resolve_1x_pipeline",
            DEPTH_RESOLVE_1X_WGSL,
            &depth_resolve_bgl,
        );
        let depth_resolve_4x_pipeline = make_depth_resolve_pipeline(
            "depth_resolve_4x_pipeline",
            DEPTH_RESOLVE_4X_WGSL,
            &depth_resolve_msaa_bgl,
        );

        let vol_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vol_tex_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let vol_ray_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vol_raymarch_shader"),
            source: wgpu::ShaderSource::Wgsl(VOLUMETRIC_RAYMARCH_WGSL.into()),
        });
        let vol_ray_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vol_raymarch_layout"),
            bind_group_layouts: &[camera_bgl, &lighting_shadow_bgl],
            push_constant_ranges: &[],
        });
        let vol_raymarch_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vol_raymarch_pipeline"),
                layout: Some(&vol_ray_layout),
                vertex: wgpu::VertexState {
                    module: &vol_ray_shader,
                    entry_point: "vs_main",
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &vol_ray_shader,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba16Float,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
            });

        let vol_blur_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("vol_blur_layout"),
            bind_group_layouts: &[&lighting_shadow_bgl, &vol_tex_bgl],
            push_constant_ranges: &[],
        });
        let make_blur_pipeline = |label: &str, wgsl: &str| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(&format!("{label}_shader")),
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&vol_blur_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba16Float,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
            })
        };
        let vol_blur_h_pipeline = make_blur_pipeline("vol_blur_h_pipeline", VOLUMETRIC_BLUR_H_WGSL);
        let vol_blur_v_pipeline = make_blur_pipeline("vol_blur_v_pipeline", VOLUMETRIC_BLUR_V_WGSL);

        let (contact_shadow_pipeline, vol_composite_pipeline) =
            create_contact_and_composite_pipelines(
                device,
                camera_bgl,
                &lighting_shadow_bgl,
                &vol_tex_bgl,
                scene.scene_format(),
                scene.sample_count(),
            );

        let targets = create_shadow_targets(device, cfg, scene);
        let lighting_shadow_bind_group = create_lighting_shadow_bind_group(
            device,
            &lighting_shadow_bgl,
            &lighting_shadow_uniform_buffer,
            &targets,
            &shadow_sampler,
            &linear_clamp_sampler,
        );
        let depth_resolve_bg = create_depth_resolve_bind_group(
            device,
            &depth_resolve_bgl,
            &depth_resolve_msaa_bgl,
            scene,
        );
        let vol_a_bg = create_vol_tex_bg(device, &vol_tex_bgl, "vol_a_bg", &targets.vol_a_view);
        let vol_b_bg = create_vol_tex_bg(device, &vol_tex_bgl, "vol_b_bg", &targets.vol_b_view);

        Self {
            lighting_shadow_bgl,
            lighting_shadow_uniform_buffer,
            lighting_shadow_bind_group,
            shadow_sampler,
            linear_clamp_sampler,
            _cascade_bgl: cascade_bgl,
            cascade_uniform_buffer,
            cascade_bind_group,
            cascade_stride,
            shadow_voxel_pipeline,
            shadow_mob_pipeline,
            depth_resolve_bgl,
            depth_resolve_msaa_bgl,
            depth_resolve_1x_pipeline,
            depth_resolve_4x_pipeline,
            depth_resolve_bg,
            contact_shadow_pipeline,
            vol_tex_bgl,
            vol_raymarch_pipeline,
            vol_blur_h_pipeline,
            vol_blur_v_pipeline,
            vol_composite_pipeline,
            vol_a_bg,
            vol_b_bg,
            targets,
        }
    }

    /// Returns the shared `@group(2)` bind group carrying lighting, CSM shadow map, and opaque snapshots.
    pub fn lighting_shadow_bind_group(&self) -> &wgpu::BindGroup {
        &self.lighting_shadow_bind_group
    }

    /// Creates the shadow-receiving mob pipeline (`@group(0)` camera + `@group(1)` lighting_shadow_bgl).
    pub fn create_mob_receiver_pipeline(
        &self,
        device: &wgpu::Device,
        camera_bgl: &wgpu::BindGroupLayout,
        target_format: wgpu::TextureFormat,
        sample_count: u32,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadowed_model_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADOWED_MODEL_SHADER_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadowed_model_layout"),
            bind_group_layouts: &[camera_bgl, &self.lighting_shadow_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mob_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                buffers: &[model_vertex_layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: sample_count,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
        })
    }

    /// Rebuilds lazily allocated shadow/snapshot/volumetric textures and bind groups.
    pub fn rebuild_targets(
        &mut self,
        device: &wgpu::Device,
        cfg: &GraphicsConfig,
        scene: &SceneTargets,
    ) {
        self.targets = create_shadow_targets(device, cfg, scene);
        self.lighting_shadow_bind_group = create_lighting_shadow_bind_group(
            device,
            &self.lighting_shadow_bgl,
            &self.lighting_shadow_uniform_buffer,
            &self.targets,
            &self.shadow_sampler,
            &self.linear_clamp_sampler,
        );
        self.depth_resolve_bg = create_depth_resolve_bind_group(
            device,
            &self.depth_resolve_bgl,
            &self.depth_resolve_msaa_bgl,
            scene,
        );
        self.vol_a_bg = create_vol_tex_bg(
            device,
            &self.vol_tex_bgl,
            "vol_a_bg",
            &self.targets.vol_a_view,
        );
        self.vol_b_bg = create_vol_tex_bg(
            device,
            &self.vol_tex_bgl,
            "vol_b_bg",
            &self.targets.vol_b_view,
        );
    }

    /// Rebuilds scene-format / sample-count dependent fullscreen pipelines.
    pub fn rebuild_pipelines(
        &mut self,
        device: &wgpu::Device,
        camera_bgl: &wgpu::BindGroupLayout,
        scene: &SceneTargets,
    ) {
        let (contact, comp) = create_contact_and_composite_pipelines(
            device,
            camera_bgl,
            &self.lighting_shadow_bgl,
            &self.vol_tex_bgl,
            scene.scene_format(),
            scene.sample_count(),
        );
        self.contact_shadow_pipeline = contact;
        self.vol_composite_pipeline = comp;
    }

    /// Computes per-frame lighting & CSM matrices, uploading both [`LightingShadowUniform`] and cascade uniforms.
    #[allow(clippy::too_many_arguments)]
    pub fn update_frame_uniforms(
        &self,
        ctx: &RenderContext,
        effective_cam: &Camera,
        aspect: f32,
        celestial: &SkyUniform,
        day_factor: f32,
        weather: Precipitation,
        weather_phase: f32,
        cfg: &GraphicsConfig,
        scene: &SceneTargets,
    ) -> [Mat4; MAX_SHADOW_CASCADES] {
        let cfg = cfg.clamped();
        let active = compute_active_light(celestial, day_factor, weather);
        let cascade_count = cfg.shadows.cascade_count();
        let splits = compute_cascade_splits(cfg.shadow_distance, cascade_count);
        let res = cfg.shadows.resolution();

        let mut cascade_vps = [Mat4::IDENTITY; MAX_SHADOW_CASCADES];
        if cfg.shadows_enabled() {
            let mut prev_split = effective_cam.z_near;
            for i in 0..cascade_count as usize {
                let far_split = splits[i];
                cascade_vps[i] = compute_cascade_view_proj(
                    effective_cam,
                    aspect,
                    prev_split,
                    far_split,
                    active.dir,
                    res,
                );
                prev_split = far_split;
            }
        }

        let mut cascade_staging = vec![0u8; self.cascade_stride as usize * MAX_SHADOW_CASCADES];
        for (i, vp) in cascade_vps.iter().enumerate() {
            let u = CascadeUniform {
                view_proj: vp.to_cols_array_2d(),
            };
            let start = i * self.cascade_stride as usize;
            let bytes = bytemuck::bytes_of(&u);
            cascade_staging[start..start + bytes.len()].copy_from_slice(bytes);
        }
        ctx.queue
            .write_buffer(&self.cascade_uniform_buffer, 0, &cascade_staging);

        let inv_vp = effective_cam.view_proj(aspect).inverse();
        let (scaled_w, scaled_h) = scene.scaled_size();
        let sw = scaled_w.max(1) as f32;
        let sh = scaled_h.max(1) as f32;
        let pcf_taps = if cfg.soft_shadows {
            cfg.shadows.pcf_taps() as f32
        } else {
            1.0
        };
        let refl_mode = match cfg.water_reflections {
            crate::config::WaterReflections::Off => 0.0,
            crate::config::WaterReflections::Sky => 1.0,
            crate::config::WaterReflections::Ssr => 2.0,
            crate::config::WaterReflections::SsrHigh => 3.0,
        };
        let vol_intensity = match cfg.volumetric_sunlight {
            crate::config::VolumetricQuality::Off => 0.0,
            crate::config::VolumetricQuality::Low => 0.16,
            crate::config::VolumetricQuality::Medium => 0.22,
            crate::config::VolumetricQuality::High => 0.28,
        };

        let uniform = LightingShadowUniform {
            cascade_view_proj: [
                cascade_vps[0].to_cols_array_2d(),
                cascade_vps[1].to_cols_array_2d(),
                cascade_vps[2].to_cols_array_2d(),
            ],
            cascade_splits: [splits[0], splits[1], splits[2], cfg.shadow_distance as f32],
            light_dir_strength: [active.dir.x, active.dir.y, active.dir.z, active.strength],
            sun_color_ambient_floor: [
                active.color[0],
                active.color[1],
                active.color[2],
                day_factor.clamp(0.20, 1.0),
            ],
            sky_ambient_flags: [
                active.ambient[0],
                active.ambient[1],
                active.ambient[2],
                pack_shader_flags(&cfg, active.is_night, cfg.hdr),
            ],
            shadow_params: [1.0 / res.max(1) as f32, 0.03, 0.00022, pcf_taps],
            camera_inv_view_proj: inv_vp.to_cols_array_2d(),
            water_params: [
                weather_phase * 0.05,
                if cfg.water_reflections.is_enabled() {
                    1.0
                } else {
                    0.0
                },
                refl_mode,
                cfg.water_reflections.ssr_steps() as f32,
            ],
            volumetric_params: [
                0.012,
                0.78,
                vol_intensity,
                cfg.volumetric_sunlight.ray_steps() as f32,
            ],
            screen_params: [sw, sh, 1.0 / sw, 1.0 / sh],
        };
        ctx.queue.write_buffer(
            &self.lighting_shadow_uniform_buffer,
            0,
            bytemuck::bytes_of(&uniform),
        );

        cascade_vps
    }

    /// Records the CSM depth passes (`0..cascade_count`) onto `encoder` when shadows are enabled.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_shadow_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        camera_bind_group: &wgpu::BindGroup,
        store: &ChunkRenderStore,
        mob_vertex_buffer: Option<&wgpu::Buffer>,
        mob_vertex_count: u32,
        cascade_vps: &[Mat4; MAX_SHADOW_CASCADES],
        cfg: &GraphicsConfig,
    ) {
        if !cfg.shadows_enabled() {
            return;
        }
        let cascade_count = (cfg.shadows.cascade_count() as usize).min(MAX_SHADOW_CASCADES);
        let cs = CHUNK_SIZE as f32;

        for (c, cascade_vp) in cascade_vps.iter().enumerate().take(cascade_count) {
            let c_frustum = Frustum::from_view_proj(cascade_vp);
            let offset = (c as u32) * self.cascade_stride;
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("csm_shadow_pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.cascade_views[c],
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            rpass.set_pipeline(&self.shadow_voxel_pipeline);
            rpass.set_bind_group(0, camera_bind_group, &[]);
            rpass.set_bind_group(2, &self.cascade_bind_group, &[offset]);

            for gpu_chunk in store.chunks.values() {
                let min = Vec3::new(
                    gpu_chunk.pos.x as f32 * cs,
                    gpu_chunk.pos.y as f32 * cs,
                    gpu_chunk.pos.z as f32 * cs,
                );
                let max = min + Vec3::splat(cs);
                if !c_frustum.intersects_aabb(min, max) {
                    continue;
                }
                if gpu_chunk.quad_count > 0 {
                    rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                    rpass.set_vertex_buffer(0, gpu_chunk.vertex_buffer.slice(..));
                    for range in &gpu_chunk.bucket_ranges {
                        if range.start < range.end {
                            rpass.draw(0..QUAD_VERTICES, range.clone());
                        }
                    }
                }
                if c <= 1 {
                    if let Some(cross_buf) = gpu_chunk.cross_vertex_buffer.as_ref() {
                        if gpu_chunk.cross_quad_count > 0 {
                            rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                            rpass.set_vertex_buffer(0, cross_buf.slice(..));
                            rpass.draw(0..QUAD_VERTICES, 0..gpu_chunk.cross_quad_count as u32);
                        }
                    }
                }
            }

            if c <= 1 {
                if let Some(mob_buf) = mob_vertex_buffer {
                    if mob_vertex_count > 0 {
                        rpass.set_pipeline(&self.shadow_mob_pipeline);
                        rpass.set_bind_group(0, &self.cascade_bind_group, &[offset]);
                        rpass.set_vertex_buffer(0, mob_buf.slice(..));
                        rpass.draw(0..mob_vertex_count, 0..1);
                    }
                }
            }
        }
    }

    /// Resolves `scaled_depth` -> `opaque_depth`, applies MSAA-safe contact shadows, and copies `scene_color` -> `opaque_color_copy`.
    pub fn encode_post_opaque_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        camera_bind_group: &wgpu::BindGroup,
        scene: &SceneTargets,
        cfg: &GraphicsConfig,
    ) {
        if cfg.needs_opaque_depth() {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("depth_resolve_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.opaque_depth_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let pipeline = if scene.sample_count() > 1 {
                &self.depth_resolve_4x_pipeline
            } else {
                &self.depth_resolve_1x_pipeline
            };
            rpass.set_pipeline(pipeline);
            rpass.set_bind_group(0, &self.depth_resolve_bg, &[]);
            rpass.draw(0..3, 0..1);
        }

        if cfg.contact_shadows_active() {
            let (world_color_view, world_resolve_target) = scene.world_color_attachment_views();
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("contact_shadow_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: world_color_view,
                    resolve_target: world_resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.contact_shadow_pipeline);
            rpass.set_bind_group(0, camera_bind_group, &[]);
            rpass.set_bind_group(1, &self.lighting_shadow_bind_group, &[]);
            rpass.draw(0..3, 0..1);
        }

        if cfg.needs_opaque_color_copy() {
            let (scaled_w, scaled_h) = scene.scaled_size();
            encoder.copy_texture_to_texture(
                wgpu::ImageCopyTexture {
                    texture: scene.scene_color_texture(),
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::ImageCopyTexture {
                    texture: &self.targets.opaque_color_copy,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: scaled_w,
                    height: scaled_h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// Runs half-res volumetric raymarch -> H/V bilateral blur -> additive composite onto `scene_color`.
    pub fn encode_volumetric_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        camera_bind_group: &wgpu::BindGroup,
        scene: &SceneTargets,
        cfg: &GraphicsConfig,
    ) {
        if !cfg.volumetrics_active() {
            return;
        }

        // 1. Raymarch half-res -> vol_a
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("volumetric_raymarch_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.vol_a_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.vol_raymarch_pipeline);
            rpass.set_bind_group(0, camera_bind_group, &[]);
            rpass.set_bind_group(1, &self.lighting_shadow_bind_group, &[]);
            rpass.draw(0..3, 0..1);
        }

        // 2. Bilateral Blur H (vol_a -> vol_b)
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("volumetric_blur_h_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.vol_b_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.vol_blur_h_pipeline);
            rpass.set_bind_group(0, &self.lighting_shadow_bind_group, &[]);
            rpass.set_bind_group(1, &self.vol_a_bg, &[]);
            rpass.draw(0..3, 0..1);
        }

        // 3. Bilateral Blur V (vol_b -> vol_a)
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("volumetric_blur_v_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.vol_a_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.vol_blur_v_pipeline);
            rpass.set_bind_group(0, &self.lighting_shadow_bind_group, &[]);
            rpass.set_bind_group(1, &self.vol_b_bg, &[]);
            rpass.draw(0..3, 0..1);
        }

        // 4. Additive composite onto resolved 1-sample scene_color (before PostProcessor)
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("volumetric_composite_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: scene.scene_color_view(),
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            rpass.set_pipeline(&self.vol_composite_pipeline);
            rpass.set_bind_group(0, &self.lighting_shadow_bind_group, &[]);
            rpass.set_bind_group(1, &self.vol_a_bg, &[]);
            rpass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ShadowQuality;

    #[test]
    fn lighting_shadow_uniform_size_and_alignment() {
        assert_eq!(std::mem::size_of::<LightingShadowUniform>(), 384);
        assert_eq!(std::mem::size_of::<LightingShadowUniform>() % 16, 0);
        assert_eq!(std::mem::size_of::<CascadeUniform>(), 64);
    }

    #[test]
    fn cascade_splits_are_monotonic_and_bounded() {
        let s2 = compute_cascade_splits(128, 2);
        assert!(s2[0] > 0.0 && s2[0] < s2[1]);
        assert_eq!(s2[1], 128.0);

        let s3 = compute_cascade_splits(192, 3);
        assert!(s3[0] > 0.0 && s3[0] < s3[1] && s3[1] < s3[2]);
        assert_eq!(s3[2], 192.0);
    }

    #[test]
    fn active_light_handles_day_dusk_night_and_weather_attenuation() {
        let noon = SkyUniform {
            sun_dir: [0.0, 1.0, 0.0, 0.0],
            moon_dir: [0.0, -1.0, 0.0, 0.0],
            params: [1.0, 0.0, 0.0, 0.0],
        };
        let l_noon = compute_active_light(&noon, 1.0, Precipitation::Clear);
        assert!(!l_noon.is_night);
        assert!((l_noon.strength - 1.0).abs() < 1e-5);
        assert!(l_noon.dir.y >= 0.15);

        let l_rain = compute_active_light(&noon, 0.78, Precipitation::Rain);
        assert!((l_rain.strength - 0.25).abs() < 1e-5);
        let l_snow = compute_active_light(&noon, 0.92, Precipitation::Snowfall);
        assert!((l_snow.strength - 0.35).abs() < 1e-5);

        let horizon = SkyUniform {
            sun_dir: [1.0, 0.0, 0.0, 0.0],
            moon_dir: [-1.0, 0.0, 0.0, 0.0],
            params: [0.5, 0.5, 0.0, 0.0],
        };
        let l_hor = compute_active_light(&horizon, 0.55, Precipitation::Clear);
        assert_eq!(l_hor.strength, 0.0);
        assert!(
            l_hor.dir.y >= 0.1499,
            "shadow direction must clamp elevation >= 0.15"
        );

        let midnight = SkyUniform {
            sun_dir: [0.0, -1.0, 0.0, 0.0],
            moon_dir: [0.0, 1.0, 0.0, 0.0],
            params: [0.0, 1.0, 1.0, 0.0],
        };
        let l_night = compute_active_light(&midnight, 0.34, Precipitation::Clear);
        assert!(l_night.is_night);
        assert!((l_night.strength - 1.0).abs() < 1e-5);
        assert!(
            l_night.color[2] > l_night.color[0],
            "moonlight is cool blue"
        );
    }

    #[test]
    fn cascade_view_proj_snaps_to_texels_and_stays_finite_near_poles() {
        let cam = Camera::new(Vec3::new(10.0, 70.0, -25.0));
        for dir in [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.4, 0.6, 0.7).normalize(),
            Vec3::new(-0.98, 0.15, 0.12).normalize(),
        ] {
            let vp = compute_cascade_view_proj(&cam, 16.0 / 9.0, 0.1, 32.0, dir, 2048);
            for col in vp.to_cols_array_2d() {
                for v in col {
                    assert!(v.is_finite(), "cascade matrix must be finite");
                }
            }
        }
    }

    #[test]
    fn pack_shader_flags_bits_are_distinct_and_exact() {
        let off = pack_shader_flags(&GraphicsConfig::default(), false, false);
        assert_eq!(off, 0.0);

        let full = GraphicsConfig {
            dynamic_sunlight: true,
            shadows: ShadowQuality::High,
            soft_shadows: true,
            contact_shadows: true,
            volumetric_sunlight: crate::config::VolumetricQuality::Medium,
            water_reflections: crate::config::WaterReflections::Ssr,
            hdr: true,
            ..Default::default()
        };
        let packed = pack_shader_flags(&full, true, true);
        assert_eq!(packed, 511.0);
    }

    #[test]
    fn all_shadow_and_volumetric_wgsl_shaders_validate_with_naga() {
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );

        for (name, wgsl) in [
            ("SHADOW_VOXEL_SHADER_WGSL", SHADOW_VOXEL_SHADER_WGSL),
            ("SHADOW_MOB_SHADER_WGSL", SHADOW_MOB_SHADER_WGSL),
            ("SHADOWED_MODEL_SHADER_WGSL", SHADOWED_MODEL_SHADER_WGSL),
            ("DEPTH_RESOLVE_1X_WGSL", DEPTH_RESOLVE_1X_WGSL),
            ("DEPTH_RESOLVE_4X_WGSL", DEPTH_RESOLVE_4X_WGSL),
            ("CONTACT_SHADOW_SHADER_WGSL", CONTACT_SHADOW_SHADER_WGSL),
            ("VOLUMETRIC_RAYMARCH_WGSL", VOLUMETRIC_RAYMARCH_WGSL),
            ("VOLUMETRIC_BLUR_H_WGSL", VOLUMETRIC_BLUR_H_WGSL),
            ("VOLUMETRIC_BLUR_V_WGSL", VOLUMETRIC_BLUR_V_WGSL),
            ("VOLUMETRIC_COMPOSITE_WGSL", VOLUMETRIC_COMPOSITE_WGSL),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(wgsl)
                .unwrap_or_else(|e| panic!("{name} failed parse: {}", e.emit_to_string(wgsl)));
            validator
                .validate(&module)
                .unwrap_or_else(|e| panic!("{name} failed naga validation: {e:?}"));
        }

        assert!(DEPTH_RESOLVE_4X_WGSL.contains("min(min(d0, d1), min(d2, d3))"));
        assert!(SHADOWED_MODEL_SHADER_WGSL.contains("textureSampleCompareLevel"));
        assert!(VOLUMETRIC_RAYMARCH_WGSL.contains("textureSampleCompareLevel"));
    }

    #[test]
    fn cascade_scale_is_rotation_invariant_and_smooth_across_noon() {
        let mut base_cam = Camera::new(Vec3::new(12.3, 68.5, -40.7));
        let dir = Vec3::new(0.25, 0.94, 0.0).normalize();
        let row0_len = |vp: Mat4| {
            let cols = vp.to_cols_array_2d();
            Vec3::new(cols[0][0], cols[1][0], cols[2][0]).length()
        };

        let ref_scale = row0_len(compute_cascade_view_proj(
            &base_cam,
            16.0 / 9.0,
            0.1,
            40.0,
            dir,
            2048,
        ));
        for &(yaw, pitch) in &[(0.4, -0.3), (1.7, 0.25), (3.9, 0.6), (-1.2, -0.75)] {
            base_cam.yaw = yaw;
            base_cam.pitch = pitch;
            let s = row0_len(compute_cascade_view_proj(
                &base_cam,
                16.0 / 9.0,
                0.1,
                40.0,
                dir,
                2048,
            ));
            assert!(
                (s - ref_scale).abs() < 1e-6,
                "cascade scale must be rotation-invariant: expected {ref_scale}, got {s}"
            );
        }

        // Passing smoothly across noon in the XY plane (y -> 1.0) must keep row0 smooth without a 90° flip.
        let mut prev_row0: Option<Vec3> = None;
        for step in 0..=10 {
            let x = -0.3 + (step as f32) * 0.06;
            let y = (1.0 - x * x).sqrt();
            let sun = Vec3::new(x, y, 0.0);
            let vp = compute_cascade_view_proj(&base_cam, 16.0 / 9.0, 0.1, 40.0, sun, 2048);
            let cols = vp.to_cols_array_2d();
            let row0 = Vec3::new(cols[0][0], cols[1][0], cols[2][0]).normalize();
            if let Some(prev) = prev_row0 {
                assert!(
                    row0.dot(prev) > 0.95,
                    "cascade orientation flipped across noon: prev={prev:?} row0={row0:?}"
                );
            }
            prev_row0 = Some(row0);
        }
    }

    #[test]
    fn receiver_plane_depth_gradient_matches_cascade_projection() {
        let cam = Camera::new(Vec3::new(150.0, 68.0, -320.0));
        let sun = Vec3::new(0.94, 0.34, 0.0).normalize();
        let vp = compute_cascade_view_proj(&cam, 16.0 / 9.0, 0.1, 40.0, sun, 2048);
        let cols = vp.to_cols_array_2d();
        let r0 = Vec3::new(cols[0][0], cols[1][0], cols[2][0]);
        let r1 = Vec3::new(cols[0][1], cols[1][1], cols[2][1]);
        let r2 = Vec3::new(cols[0][2], cols[1][2], cols[2][2]);
        let len0 = r0.length();
        let len1 = r1.length();
        let len2 = r2.length();
        let project = |p: Vec3| -> (f32, f32, f32) {
            let h = vp * p.extend(1.0);
            let ndc = h.truncate() / h.w;
            (ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5, ndc.z)
        };

        for &(normal, p0, p1) in &[
            (
                Vec3::Y,
                Vec3::new(152.0, 64.0, -318.0),
                Vec3::new(152.5, 64.0, -317.6),
            ),
            (
                Vec3::X,
                Vec3::new(155.0, 65.0, -315.0),
                Vec3::new(155.0, 65.4, -314.7),
            ),
        ] {
            let nr = normal.dot(r0 / len0);
            let nu = normal.dot(r1 / len1);
            let nl = normal.dot(r2 / len2);
            let denom = if nl >= 0.0 {
                nl.max(0.18)
            } else {
                nl.min(-0.18)
            };
            let dz_du = -(nr * 2.0 * len2) / (len0 * denom);
            let dz_dv = (nu * 2.0 * len2) / (len1 * denom);

            let (u0, v0, z0) = project(p0);
            let (u1, v1, z1) = project(p1);
            let pred_z1 = z0 + dz_du * (u1 - u0) + dz_dv * (v1 - v0);
            assert!(
                (pred_z1 - z1).abs() < 1e-5,
                "receiver-plane depth gradient mismatch for normal={normal:?}: pred={pred_z1} actual={z1}"
            );
        }
    }
}
