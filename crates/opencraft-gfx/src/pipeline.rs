use bytemuck::{Pod, Zeroable};
use glam::{IVec3, Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::buffer::{ChunkRenderStore, QUAD_VERTICES};
use crate::config::{pack_world_flags, GraphicsConfig, ReconfigScope, TextureFiltering};
use crate::context::{RenderContext, DEPTH_FORMAT};
use crate::mesh::quad::PackedQuad;
use crate::model::ModelVertex;
use crate::post::{PostProcessor, SceneTargets};
use crate::shadow::ShadowStage;
use crate::sky::{self, SkyGeometry, SkyUniform};
use crate::texture::TextureArraySpec;
use crate::weather::{self, Precipitation};
use opencraft_core::camera::{visible_face_mask, Camera, Frustum};
use opencraft_core::chunk::{ChunkPos, CHUNK_SIZE};

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct CameraUniform {
    pub view_proj: [[f32; 4]; 4],
    pub camera_pos: [f32; 4],
    pub fog_color: [f32; 4],
    pub fog_start_end: [f32; 4],
}

/// Per-frame sky inputs for the world pass, supplied by the host.
///
/// Grouped into one type so `render_frame`'s long signature grows by a single
/// parameter rather than four. The day factor rides in the otherwise unused
/// `CameraUniform::fog_start_end.z` slot, so the 112-byte uniform layout and the
/// WGSL struct stay untouched; the celestial inputs (sun/moon direction,
/// brightness fades, star visibility and rotation) travel as the host-supplied
/// 48-byte [`SkyUniform`] in [`SkyParams::celestial`].
#[derive(Copy, Clone, Debug)]
pub struct SkyParams {
    /// Multiplier applied to terrain light: 1.0 at noon down to the moonlit
    /// floor at midnight.
    pub day_factor: f32,
    /// Linear RGBA fog color the terrain fades into.
    pub fog_color: [f32; 4],
    /// Background clear color for the sky pass (and thus the horizon).
    pub clear_color: wgpu::Color,
    /// Precomputed 48-byte celestial state for this frame. The host's pure
    /// day-cycle math fills it; `render_frame` only uploads it verbatim.
    pub celestial: SkyUniform,
    /// True when the camera's eye is inside a liquid block. The world pass
    /// then swaps the palette fog for the fixed deep-water shift below. This
    /// is a plain flag so `SkyParams` stays `Copy` and `render_frame`'s
    /// signature does not grow.
    pub underwater: bool,
    /// The precipitation state the host resolved for this frame. It selects
    /// the pattern in [`weather::WeatherUniform`] and gates the precip *draw*
    /// (never a pass). `Clear` disables that draw and is the identity
    /// everywhere else. It is a neutral crate enum so `SkyParams` carries no
    /// game type.
    pub weather: Precipitation,
    /// Host-side multiplier applied to the fog start/end range. Exactly `1.0`
    /// for Clear, so the dry path stays byte-identical; precipitation pulls fog
    /// closer. Submersion takes precedence and ignores this factor entirely.
    pub fog_range_factor: f32,
    /// Host-supplied continuous day-cycle phase (game time, never wall clock)
    /// that drives the fall animation.
    pub weather_phase: f32,
}

/// Deep-water fog color while the camera's eye is submerged. Uses the same
/// sRGB-value convention as the host's palette fog (plain 0..1 channel values
/// written straight into the camera uniform), just darker and bluer than any
/// palette keyframe.
pub const UNDERWATER_FOG_COLOR: [f32; 4] = [0.05, 0.18, 0.32, 1.0];
/// Fog start distance (blocks) while submerged: visibility collapses fast.
pub const UNDERWATER_FOG_START: f32 = 8.0;
/// Fog end distance (blocks) while submerged.
pub const UNDERWATER_FOG_END: f32 = 48.0;

/// Effective world-pass fog as `(color, start, end)`.
///
/// Submersion swaps the palette fog color and the render-distance-derived
/// range for the fixed deep-water shift; above water the caller's values pass
/// through untouched, so the dry path stays byte-identical. Pure so headless
/// tests can pin both branches without a `wgpu::Device`.
pub fn effective_fog(
    underwater: bool,
    fog_color: [f32; 4],
    fog_start: f32,
    fog_end: f32,
    fog_range_factor: f32,
) -> ([f32; 4], f32, f32) {
    if underwater {
        // Submersion is a fixed deep-water shift and takes precedence: the
        // weather factor never overrides it.
        (
            UNDERWATER_FOG_COLOR,
            UNDERWATER_FOG_START,
            UNDERWATER_FOG_END,
        )
    } else {
        // Precipitation only compresses the range, so the factor is clamped to
        // `0.0..=1.0`; a non-finite input falls back to the identity. A factor
        // of exactly `1.0` returns the caller's values bit-for-bit
        // (`x * 1.0 == x`), keeping Clear weather byte-identical.
        let factor = if fog_range_factor.is_finite() {
            fog_range_factor.clamp(0.0, 1.0)
        } else {
            1.0
        };
        (fog_color, fog_start * factor, fog_end * factor)
    }
}

/// Effective world-pass fog as `(color, start, end)` respecting `fog_enabled`.
///
/// Submersion (`underwater == true`) always takes precedence and preserves the
/// fixed [`UNDERWATER_FOG_COLOR`] / [`UNDERWATER_FOG_START`] / [`UNDERWATER_FOG_END`]
/// shift even if air fog is toggled off. When above water and `fog_enabled` is
/// `false`, `fog_start` is pushed beyond `1e8` so all world shaders evaluate
/// zero fog while keeping uniform layout unchanged.
pub fn effective_fog_with_toggle(
    underwater: bool,
    fog_enabled: bool,
    fog_color: [f32; 4],
    fog_start: f32,
    fog_end: f32,
    fog_range_factor: f32,
) -> ([f32; 4], f32, f32) {
    if underwater {
        effective_fog(true, fog_color, fog_start, fog_end, fog_range_factor)
    } else if !fog_enabled {
        (fog_color, 1.0e9, 2.0e9)
    } else {
        effective_fog(false, fog_color, fog_start, fog_end, fog_range_factor)
    }
}

/// True when the precipitation *draw* should be recorded for this frame.
///
/// The precipitation stage is fail-soft by construction: an absent stage
/// (`None`, e.g. a future headless/limited renderer) or Clear weather skips
/// the draw, leaving the opaque world, water and overlay rendering exactly as
/// before. Skipping this draw is the only weather-conditional path in
/// `render_frame` — no render pass is ever conditional on weather.
///
/// `stage_present` is passed explicitly (rather than `&self`) so the decision
/// stays pure and testable without a `wgpu::Device`.
pub fn weather_draw_visible(precipitation: Precipitation, stage_present: bool) -> bool {
    stage_present && !matches!(precipitation, Precipitation::Clear)
}

/// One chunk candidate for the sorted translucent stage.
///
/// Water and blend geometry share the stage but have separate buffers and
/// pipelines; this value records only what the pure ordering helper needs,
/// i.e. which kinds of translucent geometry the chunk actually carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranslucentChunk {
    pub pos: ChunkPos,
    pub has_water: bool,
    pub has_blend: bool,
}

/// Deterministic back-to-front draw order for translucent chunks.
///
/// Filters chunks carrying neither water nor blend geometry, then sorts the
/// rest farthest-first by squared distance from the camera to the chunk
/// center, breaking exact ties by `(x, y, z)`. Farthest-first is the standard
/// painter's order for alpha blending: translucency writes no depth, so the
/// nearest surface must be composited last.
///
/// This sorts whole chunks, not individual quads: intra-chunk order stays the
/// mesher's deterministic emission order. Per-quad sorting would require
/// rewriting a vertex buffer every frame and is deliberately out of scope.
/// Pure so headless tests can pin determinism without a `wgpu::Device`.
pub fn translucent_draw_order(camera_pos: [f32; 3], chunks: &[TranslucentChunk]) -> Vec<ChunkPos> {
    let cs = CHUNK_SIZE as f32;
    let half = cs * 0.5;
    let mut ordered: Vec<(ChunkPos, f32)> = chunks
        .iter()
        .filter(|chunk| chunk.has_water || chunk.has_blend)
        .map(|chunk| {
            let cx = chunk.pos.x as f32 * cs + half - camera_pos[0];
            let cy = chunk.pos.y as f32 * cs + half - camera_pos[1];
            let cz = chunk.pos.z as f32 * cs + half - camera_pos[2];
            (chunk.pos, cx * cx + cy * cy + cz * cz)
        })
        .collect();

    ordered.sort_by(|(a_pos, a_dist), (b_pos, b_dist)| {
        b_dist
            .total_cmp(a_dist)
            .then_with(|| a_pos.x.cmp(&b_pos.x))
            .then_with(|| a_pos.y.cmp(&b_pos.y))
            .then_with(|| a_pos.z.cmp(&b_pos.z))
    });

    ordered.into_iter().map(|(pos, _)| pos).collect()
}

/// GPU resources for the precipitation stage, built once at renderer
/// construction.
///
/// The precipitation stage owns a static fixed-seed vertex buffer (both the
/// rain and snowfall segments), one 32-byte per-frame uniform, and an
/// alpha-blended, depth-write-disabled pipeline. Holding the whole stage in
/// one `Option` makes the fail-soft contract explicit: no stage means no draw.
struct WeatherStage {
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
    vertex_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct OverlayVertex {
    pub clip_pos: [f32; 4],
    pub color: [f32; 4],
}

/// Vertex layout shared by the opaque voxel and translucent water pipelines:
/// one [`PackedQuad`] (two `u32` words) per instance. Keeping it in one place
/// makes it impossible for the water pass to drift from the opaque decode.
const PACKED_QUAD_ATTRIBUTES: [wgpu::VertexAttribute; 1] = [wgpu::VertexAttribute {
    offset: 0,
    shader_location: 0,
    format: wgpu::VertexFormat::Uint32x2,
}];

fn packed_quad_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<PackedQuad>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &PACKED_QUAD_ATTRIBUTES,
    }
}

const VOXEL_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct ChunkUniform {
    origin: vec4<f32>,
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
@group(0) @binding(1) var block_tex: texture_2d_array<f32>;
@group(0) @binding(2) var block_sampler: sampler;

@group(1) @binding(0) var<uniform> chunk: ChunkUniform;

@group(2) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(2) @binding(1) var shadow_map: texture_depth_2d_array;
@group(2) @binding(2) var shadow_sampler: sampler_comparison;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) tex_layer: u32,
    @location(2) light: f32,
    @location(3) cam_dist: f32,
    @location(4) world_pos: vec3<f32>,
    @location(5) world_normal: vec3<f32>,
    @location(6) ao_sky: vec2<f32>,
    @location(7) is_cross_f: f32,
};

fn sample_cascade_pcf(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, plane_slope_scale: f32, cascade_idx: i32, soft: bool, taps: i32) -> f32 {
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

    // Receiver-plane depth bias avoids PCF self-shadowing across angled ground/wall faces.
    let nr = dot(normal, r0 / len0);
    let nu = dot(normal, r1 / len1);
    let nl = dot(normal, r2 / len2);
    let denom = select(min(nl, -0.18), max(nl, 0.18), nl >= 0.0);
    let dz_du = (-(nr * 2.0 * len2) / (len0 * denom)) * plane_slope_scale;
    let dz_dv = ((nu * 2.0 * len2) / (len1 * denom)) * plane_slope_scale;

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

fn eval_csm_shadow(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, plane_slope_scale: f32, cam_dist: f32, soft: bool, taps: i32) -> f32 {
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
    var vis = sample_cascade_pcf(world_pos, normal, ndotl, plane_slope_scale, cascade_idx, soft, taps);
    if cascade_idx < 2 {
        let blend_start = split_end * 0.85;
        let next_exists = (cascade_idx == 0 && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5)
            || (cascade_idx == 1 && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5);
        if next_exists && cam_dist > blend_start {
            let next_vis = sample_cascade_pcf(world_pos, normal, ndotl, plane_slope_scale, cascade_idx + 1, soft, taps);
            let t = clamp((cam_dist - blend_start) / max(split_end - blend_start, 0.01), 0.0, 1.0);
            vis = mix(vis, next_vis, t);
        }
    }
    let edge_fade = smoothstep(max_dist * 0.85, max_dist, cam_dist);
    return mix(vis, 1.0, edge_fade);
}

fn face_normal(face_dir: u32) -> vec3<f32> {
    switch face_dir {
        case 0u: { return vec3<f32>(1.0, 0.0, 0.0); }
        case 1u: { return vec3<f32>(-1.0, 0.0, 0.0); }
        case 2u: { return vec3<f32>(0.0, 1.0, 0.0); }
        case 3u: { return vec3<f32>(0.0, -1.0, 0.0); }
        case 4u: { return vec3<f32>(0.0, 0.0, 1.0); }
        default: { return vec3<f32>(0.0, 0.0, -1.0); }
    }
}

fn face_sun_factor(face_dir: u32) -> f32 {
    switch face_dir {
        case 2u: { return 1.0; }
        case 0u, 1u: { return 0.82; }
        case 4u, 5u: { return 0.70; }
        default: { return 0.50; }
    }
}

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @location(0) quad_words: vec2<u32>,
) -> VertexOutput {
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
    let light_packed = (w1 >> 16u) & 0xFFFFu;

    let ao00 = ao_packed & 3u;
    let ao10 = (ao_packed >> 2u) & 3u;
    let ao01 = (ao_packed >> 4u) & 3u;
    let ao11 = (ao_packed >> 6u) & 3u;

    let l00 = light_packed & 15u;
    let l10 = (light_packed >> 4u) & 15u;
    let l01 = (light_packed >> 8u) & 15u;
    let l11 = (light_packed >> 12u) & 15u;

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

    // `face_dir` 6/7 are the two crossed planes of a plant
    // (model = cross|crop). They share the PackedQuad wire format but are not
    // cube faces: the four corners sit on the vanilla inset diagonal (0.146
    // inset) and span the full cell height, UVs are 0..1, and the analytic
    // backface cull below is skipped because both planes are double-sided.
    let is_cross = face_dir >= 6u;

    var local_pos: vec3<f32>;
    var uv: vec2<f32>;
    if is_cross {
        let inset = 0.146;
        let span = 1.0 - 2.0 * inset;
        // Plane A runs inset -> inset+span on both X and Z; plane B mirrors X.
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

    var out: VertexOutput;
    // Exact planar backface check for cube faces only: cull if the camera is
    // on or behind the quad plane. Crossed plants are double-sided.
    if !is_cross {
        let normal = face_normal(face_dir);
        if dot(world_pos - camera.camera_pos.xyz, normal) >= 0.0 {
            out.clip_pos = vec4<f32>(2.0, 2.0, 2.0, 0.0);
            out.uv = vec2<f32>(0.0, 0.0);
            out.tex_layer = 0u;
            out.light = 0.0;
            out.cam_dist = 0.0;
            out.world_pos = vec3<f32>(0.0);
            out.world_normal = vec3<f32>(0.0, 1.0, 0.0);
            out.ao_sky = vec2<f32>(1.0, 0.0);
            out.is_cross_f = 0.0;
            return out;
        }
    }

    var ao_val: u32 = ao00;
    var light_val: u32 = l00;
    if corner == 1u {
        ao_val = ao10;
        light_val = l10;
    } else if corner == 2u {
        ao_val = ao01;
        light_val = l01;
    } else if corner == 3u {
        ao_val = ao11;
        light_val = l11;
    }
    let world_flags = u32(max(camera.fog_start_end.w, 0.0) + 0.5);
    let smooth_lighting = (world_flags & 1u) != 0u;
    let ao_factor = select(1.0, 0.45 + (f32(ao_val) / 3.0) * 0.55, smooth_lighting);
    let light_factor = f32(light_val) / 15.0;

    out.clip_pos = camera.view_proj * vec4<f32>(world_pos, 1.0);
    out.uv = uv;
    out.tex_layer = tex_layer;
    // Day factor rides in the unused fog_start_end.z slot: keeps CameraUniform
    // at seven vec4s while still dimming lit terrain at night. Cave vertices
    // stay dark regardless because their light_factor is already ~0. Cross
    // plant planes are unshaded by face direction (sun factor 1.0).
    let day_factor = camera.fog_start_end.z;
    let sun_factor = select(face_sun_factor(face_dir), 1.0, is_cross);
    out.light = sun_factor * ao_factor * light_factor * day_factor;
    out.cam_dist = distance(world_pos, camera.camera_pos.xyz);
    out.world_pos = world_pos;
    out.world_normal = select(face_normal(face_dir), vec3<f32>(0.0, 1.0, 0.0), is_cross);
    out.ao_sky = vec2<f32>(ao_factor, light_factor);
    out.is_cross_f = select(0.0, 1.0, is_cross);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let tex_color = textureSample(block_tex, block_sampler, in.uv, i32(in.tex_layer));
    // Cutout belongs to the opaque draw: a sampled alpha below 0.5 is a hole
    // (leaves, wheat blades) and must reveal whatever was drawn behind it.
    if tex_color.a < 0.5 {
        discard;
    }

    let flags = u32(max(lighting.sky_ambient_flags.w, 0.0) + 0.5);
    let dyn_sun = (flags & 1u) != 0u;
    let shadows_on = (flags & 2u) != 0u;
    let soft_on = (flags & 4u) != 0u;

    var lit_rgb = tex_color.rgb * in.light;
    if dyn_sun || shadows_on {
        let n = normalize(in.world_normal);
        let l_dir = normalize(lighting.light_dir_strength.xyz);
        let l_str = lighting.light_dir_strength.w;
        let ndotl_raw = dot(n, l_dir);
        var ndotl = max(ndotl_raw, 0.0);
        if in.is_cross_f > 0.5 {
            let v_dir = normalize(camera.camera_pos.xyz - in.world_pos);
            let backlit = pow(clamp(dot(-v_dir, l_dir), 0.0, 1.0), 3.0) * 0.45;
            ndotl = max(0.55, ndotl) + backlit;
        }
        var shadow_vis = 1.0;
        if shadows_on && (ndotl_raw > 0.0 || in.is_cross_f > 0.5) {
            let taps = i32(lighting.shadow_params.w + 0.5);
            let slope_scale = select(1.0, 0.0, in.is_cross_f > 0.5);
            shadow_vis = eval_csm_shadow(in.world_pos, n, ndotl, slope_scale, in.cam_dist, soft_on, taps);
        }

        if dyn_sun {
            let sky_light = in.ao_sky.y;
            let ao = in.ao_sky.x;
            let sky_exp = smoothstep(0.10, 0.85, sky_light);
            let direct = lighting.sun_color_ambient_floor.rgb * (ndotl * l_str * shadow_vis * sky_exp);
            let hemi = mix(0.68, 1.0, n.y * 0.5 + 0.5);
            let amb = lighting.sky_ambient_flags.rgb * (hemi * ao * max(sky_light, 0.06) * lighting.sun_color_ambient_floor.w);
            lit_rgb = tex_color.rgb * (direct + amb);
        } else {
            let sun_facing = select(smoothstep(0.0, 0.20, ndotl_raw), 1.0, in.is_cross_f > 0.5);
            let shadow_tint = mix(vec3<f32>(0.54, 0.57, 0.64), vec3<f32>(1.0), mix(1.0, shadow_vis, sun_facing));
            lit_rgb = lit_rgb * shadow_tint;
        }
    }

    let fog_start = camera.fog_start_end.x;
    let fog_end = camera.fog_start_end.y;
    let fog_t = clamp((in.cam_dist - fog_start) / max(fog_end - fog_start, 1.0), 0.0, 1.0);
    let final_rgb = mix(lit_rgb, camera.fog_color.rgb, fog_t * fog_t);
    return vec4<f32>(final_rgb, 1.0);
}
"#;

/// Translucent water shader.
///
/// The vertex stage is a copy of the voxel `vs_main` PackedQuad decode (same
/// bitfields, same analytic planar backface cull, same day factor carried in
/// `fog_start_end.z`) so water geometry lands exactly where the opaque mesher
/// put it. The fragment stage is deliberately texture-free: it outputs a
/// procedural deep-blue RGBA and never samples the block texture array
/// (MEM230 shader-colored water; MEM232 the block texture array is fully
/// consumed by the opaque pass, so the water pass never samples it). The water quads carry placeholder tex layer 0 (Grass Top) purely
/// because the packed format requires a byte — it must never be sampled.
///
/// Only `group(0) binding(0)` (camera) and `group(1) binding(0)` (chunk
/// origin) are declared. The pipeline layout still carries the camera bind
/// group's texture/sampler entries, which is legal for undeclared bindings
/// (same precedent as `sky::create_sky_pipeline`).
const WATER_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct ChunkUniform {
    origin: vec4<f32>,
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
@group(1) @binding(0) var<uniform> chunk: ChunkUniform;

@group(2) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(2) @binding(1) var shadow_map: texture_depth_2d_array;
@group(2) @binding(2) var shadow_sampler: sampler_comparison;
@group(2) @binding(3) var opaque_color_tex: texture_2d<f32>;
@group(2) @binding(4) var opaque_depth_tex: texture_2d<f32>;
@group(2) @binding(5) var linear_clamp_sampler: sampler;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) light: f32,
    @location(1) cam_dist: f32,
    @location(2) world_pos: vec3<f32>,
    @location(3) world_normal: vec3<f32>,
    @location(4) sky_light: f32,
};

fn face_normal(face_dir: u32) -> vec3<f32> {
    switch face_dir {
        case 0u: { return vec3<f32>(1.0, 0.0, 0.0); }
        case 1u: { return vec3<f32>(-1.0, 0.0, 0.0); }
        case 2u: { return vec3<f32>(0.0, 1.0, 0.0); }
        case 3u: { return vec3<f32>(0.0, -1.0, 0.0); }
        case 4u: { return vec3<f32>(0.0, 0.0, 1.0); }
        default: { return vec3<f32>(0.0, 0.0, -1.0); }
    }
}

fn face_sun_factor(face_dir: u32) -> f32 {
    switch face_dir {
        case 2u: { return 1.0; }
        case 0u, 1u: { return 0.82; }
        case 4u, 5u: { return 0.70; }
        default: { return 0.50; }
    }
}

fn world_pos_from_uv_depth(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec3<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth);
    let world_h = lighting.camera_inv_view_proj * vec4<f32>(ndc, 1.0);
    return world_h.xyz / max(abs(world_h.w), 1e-5);
}

fn water_wave_normal(base_n: vec3<f32>, world_pos: vec3<f32>, t: f32, foot: f32, cam_dist: f32) -> vec3<f32> {
    if abs(base_n.y) < 0.5 {
        return base_n;
    }
    let p = world_pos.xz;
    let dist_atten = 1.0 - smoothstep(60.0, 160.0, cam_dist);
    if dist_atten <= 0.001 {
        return base_n;
    }

    // 5 non-orthogonal wave octaves with irrational direction/frequency ratios +
    // Nyquist band-limiting per pixel footprint to prevent distant Moire/grid artifacts.
    var grad = vec2<f32>(0.0, 0.0);

    let d1 = vec2<f32>(0.860, 0.510);
    let k1 = 0.75;
    let ph1 = dot(d1, p) * k1 + t * 1.45;
    let a1 = 0.022 * (1.0 - smoothstep(0.18, 0.55, foot * k1 * 0.5));
    grad = grad + d1 * (a1 * k1 * cos(ph1));

    let d2 = vec2<f32>(-0.370, 0.929);
    let k2 = 1.35;
    let ph2 = dot(d2, p) * k2 - t * 1.95;
    let a2 = 0.014 * (1.0 - smoothstep(0.18, 0.55, foot * k2 * 0.5));
    grad = grad + d2 * (a2 * k2 * cos(ph2));

    let warp = vec2<f32>(sin(ph1), cos(ph2)) * 0.14;

    let d3 = vec2<f32>(0.971, -0.240);
    let k3 = 2.30;
    let ph3 = dot(d3, p) * k3 + dot(d3, warp) + t * 2.55;
    let a3 = 0.009 * (1.0 - smoothstep(0.18, 0.55, foot * k3 * 0.5));
    grad = grad + d3 * (a3 * k3 * cos(ph3));

    let d4 = vec2<f32>(-0.782, -0.623);
    let k4 = 3.90;
    let ph4 = dot(d4, p) * k4 + dot(d4, warp) - t * 3.25;
    let a4 = 0.0055 * (1.0 - smoothstep(0.18, 0.55, foot * k4 * 0.5));
    grad = grad + d4 * (a4 * k4 * cos(ph4));

    let d5 = vec2<f32>(0.210, -0.978);
    let k5 = 6.40;
    let ph5 = dot(d5, p) * k5 - dot(d5, warp) + t * 4.05;
    let a5 = 0.003 * (1.0 - smoothstep(0.18, 0.55, foot * k5 * 0.5));
    grad = grad + d5 * (a5 * k5 * cos(ph5));

    grad = grad * dist_atten;
    return normalize(vec3<f32>(-grad.x, 1.0, -grad.y));
}

fn sample_water_shadow(world_pos: vec3<f32>, normal: vec3<f32>, cam_dist: f32, soft: bool) -> f32 {
    let max_dist = lighting.cascade_splits.w;
    if cam_dist >= max_dist {
        return 1.0;
    }
    var vp = lighting.cascade_vp_0;
    var c_idx = 0;
    if cam_dist > lighting.cascade_splits.y && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5 {
        vp = lighting.cascade_vp_2;
        c_idx = 2;
    } else if cam_dist > lighting.cascade_splits.x && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5 {
        vp = lighting.cascade_vp_1;
        c_idx = 1;
    }
    let r0 = vec3<f32>(vp[0].x, vp[1].x, vp[2].x);
    let r1 = vec3<f32>(vp[0].y, vp[1].y, vp[2].y);
    let r2 = vec3<f32>(vp[0].z, vp[1].z, vp[2].z);
    let len0 = max(length(r0), 1e-5);
    let len1 = max(length(r1), 1e-5);
    let len2 = max(length(r2), 1e-5);
    let texel = lighting.shadow_params.x;
    let texel_world = (2.0 * texel) / len0;
    let biased_pos = world_pos + normal * (texel_world * 0.75);
    let sc = vp * vec4<f32>(biased_pos, 1.0);
    let ndc = sc.xyz / max(sc.w, 1e-5);
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if uv.x <= 0.002 || uv.x >= 0.998 || uv.y <= 0.002 || uv.y >= 0.998 || ndc.z <= 0.0 || ndc.z >= 1.0 {
        return 1.0;
    }
    let cmp_z = clamp(ndc.z - lighting.shadow_params.z, 0.0, 1.0);
    var vis = 0.0;
    if soft {
        let nr = dot(normal, r0 / len0);
        let nu = dot(normal, r1 / len1);
        let nl = dot(normal, r2 / len2);
        let denom = select(min(nl, -0.18), max(nl, 0.18), nl >= 0.0);
        let dz_du = -(nr * 2.0 * len2) / (len0 * denom);
        let dz_dv = (nu * 2.0 * len2) / (len1 * denom);
        let step = texel * 1.15;
        for (var iy = 0; iy < 2; iy = iy + 1) {
            for (var ix = 0; ix < 2; ix = ix + 1) {
                let duv = vec2<f32>(f32(ix) - 0.5, f32(iy) - 0.5) * step;
                let tap_z = clamp(cmp_z + clamp(duv.x * dz_du + duv.y * dz_dv, -0.004, 0.004), 0.0, 1.0);
                vis = vis + textureSampleCompareLevel(shadow_map, shadow_sampler, uv + duv, c_idx, tap_z);
            }
        }
        vis = vis * 0.25;
    } else {
        vis = textureSampleCompareLevel(shadow_map, shadow_sampler, uv, c_idx, cmp_z);
    }
    return mix(vis, 1.0, smoothstep(max_dist * 0.85, max_dist, cam_dist));
}

fn sky_reflection_color(refl_dir: vec3<f32>, l_dir: vec3<f32>, l_str: f32) -> vec3<f32> {
    let up_t = clamp(refl_dir.y, 0.0, 1.0);
    let horizon = camera.fog_color.rgb;
    let zenith = mix(horizon * 0.65, vec3<f32>(0.18, 0.42, 0.86) * max(lighting.sun_color_ambient_floor.w, 0.25), 0.65);
    var sky = mix(horizon, zenith, pow(up_t, 0.55));
    let sun_dot = max(dot(normalize(refl_dir), l_dir), 0.0);
    let sun_glow = pow(sun_dot, 160.0) * 1.4 + pow(sun_dot, 16.0) * 0.16;
    sky = sky + lighting.sun_color_ambient_floor.rgb * (sun_glow * l_str);
    return sky;
}

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @location(0) quad_words: vec2<u32>,
) -> VertexOutput {
    let w0 = quad_words.x;
    let w1 = quad_words.y;

    let qx = f32(w0 & 31u);
    let qy = f32((w0 >> 5u) & 31u);
    let qz = f32((w0 >> 10u) & 31u);
    let qw = f32(((w0 >> 15u) & 31u) + 1u);
    let qh = f32(((w0 >> 20u) & 31u) + 1u);
    let face_dir = (w0 >> 25u) & 7u;

    // `w1`'s low byte is the placeholder layer; water never reads it.
    let ao_packed = (w1 >> 8u) & 255u;
    let light_packed = (w1 >> 16u) & 0xFFFFu;

    let ao00 = ao_packed & 3u;
    let ao10 = (ao_packed >> 2u) & 3u;
    let ao01 = (ao_packed >> 4u) & 3u;
    let ao11 = (ao_packed >> 6u) & 3u;

    let l00 = light_packed & 15u;
    let l10 = (light_packed >> 4u) & 15u;
    let l01 = (light_packed >> 8u) & 15u;
    let l11 = (light_packed >> 12u) & 15u;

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
    let u_off = u_bit * qw;
    let v_off = v_bit * qh;
    let d_off = select(0.0, 1.0, (face_dir & 1u) == 0u);

    var local_pos: vec3<f32>;
    let axis = face_dir >> 1u;
    if axis == 0u {
        local_pos = vec3<f32>(qx + d_off, qy + v_off, qz + u_off);
    } else if axis == 1u {
        local_pos = vec3<f32>(qx + u_off, qy + d_off, qz + v_off);
    } else {
        local_pos = vec3<f32>(qx + u_off, qy + v_off, qz + d_off);
    }

    let world_pos = chunk.origin.xyz + local_pos;
    let normal = face_normal(face_dir);

    var out: VertexOutput;
    // Same exact planar backface check as the opaque shader: hardware culling
    // stays off and a quad is rejected when the camera is on/behind its plane.
    if dot(world_pos - camera.camera_pos.xyz, normal) >= 0.0 {
        out.clip_pos = vec4<f32>(2.0, 2.0, 2.0, 0.0);
        out.light = 0.0;
        out.cam_dist = 0.0;
        out.world_pos = vec3<f32>(0.0);
        out.world_normal = vec3<f32>(0.0, 1.0, 0.0);
        out.sky_light = 0.0;
        return out;
    }

    var ao_val: u32 = ao00;
    var light_val: u32 = l00;
    if corner == 1u {
        ao_val = ao10;
        light_val = l10;
    } else if corner == 2u {
        ao_val = ao01;
        light_val = l01;
    } else if corner == 3u {
        ao_val = ao11;
        light_val = l11;
    }
    let world_flags = u32(max(camera.fog_start_end.w, 0.0) + 0.5);
    let smooth_lighting = (world_flags & 1u) != 0u;
    let ao_factor = select(1.0, 0.45 + (f32(ao_val) / 3.0) * 0.55, smooth_lighting);
    let light_factor = f32(light_val) / 15.0;

    // Day factor rides in the unused fog_start_end.z slot (see the opaque
    // shader); water dims at night with the rest of the world.
    let day_factor = camera.fog_start_end.z;
    out.clip_pos = camera.view_proj * vec4<f32>(world_pos, 1.0);
    out.light = face_sun_factor(face_dir) * ao_factor * light_factor * day_factor;
    out.cam_dist = distance(world_pos, camera.camera_pos.xyz);
    out.world_pos = world_pos;
    out.world_normal = normal;
    out.sky_light = light_factor;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Screen-space pixel footprint must be evaluated unconditionally before any branch.
    let water_foot = max(length(dpdx(in.world_pos.xz)), length(dpdy(in.world_pos.xz)));

    let flags = u32(max(lighting.sky_ambient_flags.w, 0.0) + 0.5);
    let dyn_sun = (flags & 1u) != 0u;
    let shadows_on = (flags & 2u) != 0u;
    let soft_on = (flags & 4u) != 0u;
    let refl_on = (flags & 128u) != 0u;
    let ssr_on = (flags & 256u) != 0u;

    let fog_start = camera.fog_start_end.x;
    let fog_end = camera.fog_start_end.y;
    let fog_t = clamp((in.cam_dist - fog_start) / max(fog_end - fog_start, 1.0), 0.0, 1.0);
    let fog = fog_t * fog_t;

    if !refl_on && !dyn_sun && !shadows_on {
        // Procedural deep-blue water (MEM230/MEM232).
        let base = vec4<f32>(0.15, 0.35, 0.70, 0.65);
        let water_rgb = base.rgb * in.light;
        let final_rgb = mix(water_rgb, camera.fog_color.rgb, fog);
        let final_alpha = base.a * (1.0 - fog);
        return vec4<f32>(final_rgb, final_alpha);
    }

    let base_n = normalize(in.world_normal);
    var shadow_vis = 1.0;
    if shadows_on {
        shadow_vis = sample_water_shadow(in.world_pos, base_n, in.cam_dist, soft_on);
    }

    if !refl_on {
        let base = vec4<f32>(0.15, 0.35, 0.70, 0.65);
        let shadow_tint = mix(vec3<f32>(0.54, 0.57, 0.64), vec3<f32>(1.0), shadow_vis);
        let water_rgb = base.rgb * in.light * shadow_tint;
        let final_rgb = mix(water_rgb, camera.fog_color.rgb, fog);
        let final_alpha = base.a * (1.0 - fog);
        return vec4<f32>(final_rgb, final_alpha);
    }

    let full_dims = vec2<i32>(i32(lighting.screen_params.x), i32(lighting.screen_params.y));
    let pixel_coord = clamp(vec2<i32>(in.clip_pos.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
    let bg_depth = textureLoad(opaque_depth_tex, pixel_coord, 0).r;
    let pixel_uv = in.clip_pos.xy * lighting.screen_params.zw;
    let bg_world = world_pos_from_uv_depth(pixel_uv, min(bg_depth, 0.99995));
    let thickness = clamp(distance(bg_world, camera.camera_pos.xyz) - in.cam_dist, 0.0, 24.0);

    let wave_n = water_wave_normal(base_n, in.world_pos, lighting.water_params.x, water_foot, in.cam_dist);
    let view_dir = normalize(camera.camera_pos.xyz - in.world_pos);
    let refl_n = normalize(mix(base_n, wave_n, 0.65));
    let refl_dir = reflect(-view_dir, refl_n);
    let l_dir = normalize(lighting.light_dir_strength.xyz);
    let l_str = lighting.light_dir_strength.w;
    let sky_exp = smoothstep(0.10, 0.85, in.sky_light);

    let shallow_col = vec3<f32>(0.10, 0.44, 0.56);
    let deep_col = vec3<f32>(0.02, 0.12, 0.28);
    let depth_t = 1.0 - exp(-thickness * 0.26);
    let body_base = mix(shallow_col, deep_col, depth_t);
    let body_lit = body_base * (lighting.sky_ambient_flags.rgb * lighting.sun_color_ambient_floor.w + lighting.sun_color_ambient_floor.rgb * (max(dot(wave_n, l_dir), 0.0) * l_str * shadow_vis * sky_exp * 0.55));

    var refl_rgb = sky_reflection_color(refl_dir, l_dir, l_str * sky_exp);
    if ssr_on && refl_dir.y > -0.25 && in.cam_dist < 130.0 && water_foot < 1.0 {
        let steps = max(i32(lighting.water_params.w + 0.5), 16);
        let base_step = select(0.55, 0.35, steps > 32);
        let ign = fract(52.9829189 * fract(dot(in.clip_pos.xy, vec2<f32>(0.06711056, 0.00583715))));
        var ray_t = 0.12 + ign * base_step * 0.6;
        var prev_pos = in.world_pos + refl_dir * ray_t;
        var hit_uv = vec2<f32>(-1.0, -1.0);
        var hit_frac = 1.0;
        var hit_found = false;
        for (var i = 1; i <= steps; i = i + 1) {
            let step_len = base_step * (1.0 + f32(i) * 0.10);
            ray_t = ray_t + step_len;
            let march_pos = in.world_pos + refl_dir * ray_t;
            let sc = camera.view_proj * vec4<f32>(march_pos, 1.0);
            if sc.w <= 0.01 {
                break;
            }
            let s_ndc = sc.xyz / sc.w;
            let s_uv = vec2<f32>(s_ndc.x * 0.5 + 0.5, 0.5 - s_ndc.y * 0.5);
            if s_uv.x < 0.0 || s_uv.x >= 1.0 || s_uv.y < 0.0 || s_uv.y >= 1.0 || s_ndc.z <= 0.0 || s_ndc.z >= 1.0 {
                break;
            }
            let s_coord = clamp(vec2<i32>(s_uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
            let scene_z = textureLoad(opaque_depth_tex, s_coord, 0).r;
            if scene_z < 0.99995 && s_ndc.z > scene_z {
                let scene_world = world_pos_from_uv_depth(s_uv, scene_z);
                let ray_dist = distance(march_pos, camera.camera_pos.xyz);
                let scene_dist = distance(scene_world, camera.camera_pos.xyz);
                let depth_diff = ray_dist - scene_dist;
                let max_thick = clamp(step_len * 1.8 + ray_dist * 0.015, 0.45, 3.5);
                if depth_diff > 0.0 && depth_diff < max_thick && scene_world.y >= in.world_pos.y - 0.15 {
                    var lo = prev_pos;
                    var hi = march_pos;
                    let bin_iters = select(3, 5, steps > 32);
                    var cand_uv = s_uv;
                    for (var b = 0; b < bin_iters; b = b + 1) {
                        let mid = (lo + hi) * 0.5;
                        let mc = camera.view_proj * vec4<f32>(mid, 1.0);
                        let m_ndc = mc.xyz / max(mc.w, 1e-4);
                        let m_uv = vec2<f32>(m_ndc.x * 0.5 + 0.5, 0.5 - m_ndc.y * 0.5);
                        if m_uv.x < 0.0 || m_uv.x >= 1.0 || m_uv.y < 0.0 || m_uv.y >= 1.0 {
                            hi = mid;
                            continue;
                        }
                        let m_coord = clamp(vec2<i32>(m_uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
                        let m_z = textureLoad(opaque_depth_tex, m_coord, 0).r;
                        if m_ndc.z > m_z {
                            hi = mid;
                            cand_uv = m_uv;
                        } else {
                            lo = mid;
                        }
                    }
                    if cand_uv.x >= 0.0 && cand_uv.x < 1.0 && cand_uv.y >= 0.0 && cand_uv.y < 1.0 {
                        let ref_coord = clamp(vec2<i32>(cand_uv * lighting.screen_params.xy), vec2<i32>(0), full_dims - vec2<i32>(1));
                        let ref_z = textureLoad(opaque_depth_tex, ref_coord, 0).r;
                        if ref_z < 0.99995 {
                            let ref_world = world_pos_from_uv_depth(cand_uv, ref_z);
                            let ref_ray_dist = distance(hi, camera.camera_pos.xyz);
                            let ref_scene_dist = distance(ref_world, camera.camera_pos.xyz);
                            if ref_world.y >= in.world_pos.y - 0.15 && abs(ref_ray_dist - ref_scene_dist) < max_thick {
                                hit_uv = cand_uv;
                                hit_frac = f32(i) / f32(steps);
                                hit_found = true;
                            }
                        }
                    }
                    break;
                }
            }
            prev_pos = march_pos;
        }
        if hit_found && hit_uv.x >= 0.0 && hit_uv.x <= 1.0 && hit_uv.y >= 0.0 && hit_uv.y <= 1.0 {
            let edge = min(min(hit_uv.x, 1.0 - hit_uv.x), min(hit_uv.y, 1.0 - hit_uv.y));
            let edge_fade = smoothstep(0.0, 0.14, edge);
            let dist_fade = 1.0 - smoothstep(45.0, 130.0, in.cam_dist);
            let foot_fade = 1.0 - smoothstep(0.25, 1.0, water_foot);
            let march_fade = 1.0 - smoothstep(0.75, 1.0, hit_frac);
            let ssr_sample = textureSampleLevel(opaque_color_tex, linear_clamp_sampler, hit_uv, 0.0).rgb;
            refl_rgb = mix(refl_rgb, ssr_sample, edge_fade * dist_fade * foot_fade * march_fade * 0.88);
        }
    }

    let ndotv = max(dot(wave_n, view_dir), 0.0);
    let fresnel = 0.03 + 0.97 * pow(1.0 - ndotv, 5.0);
    let h_dir = normalize(l_dir + view_dir);
    let ndoth = max(dot(wave_n, h_dir), 0.0);
    let spec_rough = clamp(0.05 + water_foot * 0.45 + smoothstep(24.0, 140.0, in.cam_dist) * 0.25, 0.05, 0.55);
    let spec_exp = mix(180.0, 18.0, spec_rough);
    let spec_norm = (spec_exp + 2.0) / 182.0;
    let spec = pow(ndoth, spec_exp) * 1.35 * spec_norm * shadow_vis * l_str * sky_exp;

    let water_rgb = mix(body_lit, refl_rgb, clamp(fresnel * 1.15, 0.04, 0.95)) + lighting.sun_color_ambient_floor.rgb * spec;
    let water_alpha = clamp(mix(0.42, 0.88, depth_t) + fresnel * 0.30, 0.42, 0.94);
    let final_rgb = mix(water_rgb, camera.fog_color.rgb, fog);
    let final_alpha = water_alpha * (1.0 - fog);
    return vec4<f32>(final_rgb, final_alpha);
}
"#;

/// Alpha-blended cube-face shader (glass).
///
/// The vertex stage is the same PackedQuad decode as the voxel shader,
/// including the `face_dir >= 6` cross branch, so blend geometry can never
/// drift from the opaque decode. The fragment stage samples the block texture
/// array, applies the same light and fog math, and returns the **sampled
/// alpha** instead of a constant 1.0 so glass art controls its own
/// translucency. No discard: blend is not cutout.
const BLEND_SHADER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    fog_color: vec4<f32>,
    fog_start_end: vec4<f32>,
};

struct ChunkUniform {
    origin: vec4<f32>,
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
@group(0) @binding(1) var block_tex: texture_2d_array<f32>;
@group(0) @binding(2) var block_sampler: sampler;

@group(1) @binding(0) var<uniform> chunk: ChunkUniform;

@group(2) @binding(0) var<uniform> lighting: LightingShadowUniform;
@group(2) @binding(1) var shadow_map: texture_depth_2d_array;
@group(2) @binding(2) var shadow_sampler: sampler_comparison;

struct VertexOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) tex_layer: u32,
    @location(2) light: f32,
    @location(3) cam_dist: f32,
    @location(4) world_pos: vec3<f32>,
    @location(5) world_normal: vec3<f32>,
    @location(6) ao_sky: vec2<f32>,
    @location(7) is_cross_f: f32,
};

fn sample_cascade_pcf(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, plane_slope_scale: f32, cascade_idx: i32, soft: bool, taps: i32) -> f32 {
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

    // Receiver-plane depth bias avoids PCF self-shadowing across angled ground/wall faces.
    let nr = dot(normal, r0 / len0);
    let nu = dot(normal, r1 / len1);
    let nl = dot(normal, r2 / len2);
    let denom = select(min(nl, -0.18), max(nl, 0.18), nl >= 0.0);
    let dz_du = (-(nr * 2.0 * len2) / (len0 * denom)) * plane_slope_scale;
    let dz_dv = ((nu * 2.0 * len2) / (len1 * denom)) * plane_slope_scale;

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

fn eval_csm_shadow(world_pos: vec3<f32>, normal: vec3<f32>, ndotl: f32, plane_slope_scale: f32, cam_dist: f32, soft: bool, taps: i32) -> f32 {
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
    var vis = sample_cascade_pcf(world_pos, normal, ndotl, plane_slope_scale, cascade_idx, soft, taps);
    if cascade_idx < 2 {
        let blend_start = split_end * 0.85;
        let next_exists = (cascade_idx == 0 && lighting.cascade_splits.y > lighting.cascade_splits.x + 0.5)
            || (cascade_idx == 1 && lighting.cascade_splits.z > lighting.cascade_splits.y + 0.5);
        if next_exists && cam_dist > blend_start {
            let next_vis = sample_cascade_pcf(world_pos, normal, ndotl, plane_slope_scale, cascade_idx + 1, soft, taps);
            let t = clamp((cam_dist - blend_start) / max(split_end - blend_start, 0.01), 0.0, 1.0);
            vis = mix(vis, next_vis, t);
        }
    }
    let edge_fade = smoothstep(max_dist * 0.85, max_dist, cam_dist);
    return mix(vis, 1.0, edge_fade);
}

fn face_normal(face_dir: u32) -> vec3<f32> {
    switch face_dir {
        case 0u: { return vec3<f32>(1.0, 0.0, 0.0); }
        case 1u: { return vec3<f32>(-1.0, 0.0, 0.0); }
        case 2u: { return vec3<f32>(0.0, 1.0, 0.0); }
        case 3u: { return vec3<f32>(0.0, -1.0, 0.0); }
        case 4u: { return vec3<f32>(0.0, 0.0, 1.0); }
        default: { return vec3<f32>(0.0, 0.0, -1.0); }
    }
}

fn face_sun_factor(face_dir: u32) -> f32 {
    switch face_dir {
        case 2u: { return 1.0; }
        case 0u, 1u: { return 0.82; }
        case 4u, 5u: { return 0.70; }
        default: { return 0.50; }
    }
}

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @location(0) quad_words: vec2<u32>,
) -> VertexOutput {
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
    let light_packed = (w1 >> 16u) & 0xFFFFu;

    let ao00 = ao_packed & 3u;
    let ao10 = (ao_packed >> 2u) & 3u;
    let ao01 = (ao_packed >> 4u) & 3u;
    let ao11 = (ao_packed >> 6u) & 3u;

    let l00 = light_packed & 15u;
    let l10 = (light_packed >> 4u) & 15u;
    let l01 = (light_packed >> 8u) & 15u;
    let l11 = (light_packed >> 12u) & 15u;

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

    var out: VertexOutput;
    if !is_cross {
        let normal = face_normal(face_dir);
        if dot(world_pos - camera.camera_pos.xyz, normal) >= 0.0 {
            out.clip_pos = vec4<f32>(2.0, 2.0, 2.0, 0.0);
            out.uv = vec2<f32>(0.0, 0.0);
            out.tex_layer = 0u;
            out.light = 0.0;
            out.cam_dist = 0.0;
            out.world_pos = vec3<f32>(0.0);
            out.world_normal = vec3<f32>(0.0, 1.0, 0.0);
            out.ao_sky = vec2<f32>(1.0, 0.0);
            out.is_cross_f = 0.0;
            return out;
        }
    }

    var ao_val: u32 = ao00;
    var light_val: u32 = l00;
    if corner == 1u {
        ao_val = ao10;
        light_val = l10;
    } else if corner == 2u {
        ao_val = ao01;
        light_val = l01;
    } else if corner == 3u {
        ao_val = ao11;
        light_val = l11;
    }
    let world_flags = u32(max(camera.fog_start_end.w, 0.0) + 0.5);
    let smooth_lighting = (world_flags & 1u) != 0u;
    let ao_factor = select(1.0, 0.45 + (f32(ao_val) / 3.0) * 0.55, smooth_lighting);
    let light_factor = f32(light_val) / 15.0;

    let day_factor = camera.fog_start_end.z;
    let sun_factor = select(face_sun_factor(face_dir), 1.0, is_cross);
    out.clip_pos = camera.view_proj * vec4<f32>(world_pos, 1.0);
    out.uv = uv;
    out.tex_layer = tex_layer;
    out.light = sun_factor * ao_factor * light_factor * day_factor;
    out.cam_dist = distance(world_pos, camera.camera_pos.xyz);
    out.world_pos = world_pos;
    out.world_normal = select(face_normal(face_dir), vec3<f32>(0.0, 1.0, 0.0), is_cross);
    out.ao_sky = vec2<f32>(ao_factor, light_factor);
    out.is_cross_f = select(0.0, 1.0, is_cross);
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let tex_color = textureSample(block_tex, block_sampler, in.uv, i32(in.tex_layer));
    let flags = u32(max(lighting.sky_ambient_flags.w, 0.0) + 0.5);
    let dyn_sun = (flags & 1u) != 0u;
    let shadows_on = (flags & 2u) != 0u;
    let soft_on = (flags & 4u) != 0u;
    let refl_on = (flags & 128u) != 0u;

    var lit_rgb = tex_color.rgb * in.light;
    if dyn_sun || shadows_on || refl_on {
        let n = normalize(in.world_normal);
        let l_dir = normalize(lighting.light_dir_strength.xyz);
        let l_str = lighting.light_dir_strength.w;
        let ndotl_raw = dot(n, l_dir);
        let ndotl = max(ndotl_raw, 0.0);
        var shadow_vis = 1.0;
        if shadows_on && ndotl_raw > 0.0 {
            let taps = i32(lighting.shadow_params.w + 0.5);
            let slope_scale = select(1.0, 0.0, in.is_cross_f > 0.5);
            shadow_vis = eval_csm_shadow(in.world_pos, n, ndotl, slope_scale, in.cam_dist, soft_on, taps);
        }
        if dyn_sun {
            let sky_light = in.ao_sky.y;
            let ao = in.ao_sky.x;
            let sky_exp = smoothstep(0.10, 0.85, sky_light);
            let direct = lighting.sun_color_ambient_floor.rgb * (ndotl * l_str * shadow_vis * sky_exp);
            let hemi = mix(0.68, 1.0, n.y * 0.5 + 0.5);
            let amb = lighting.sky_ambient_flags.rgb * (hemi * ao * max(sky_light, 0.06) * lighting.sun_color_ambient_floor.w);
            lit_rgb = tex_color.rgb * (direct + amb);
        } else if shadows_on {
            let sun_facing = smoothstep(0.0, 0.20, ndotl_raw);
            let shadow_tint = mix(vec3<f32>(0.54, 0.57, 0.64), vec3<f32>(1.0), mix(1.0, shadow_vis, sun_facing));
            lit_rgb = lit_rgb * shadow_tint;
        }
        if refl_on || dyn_sun {
            let v_dir = normalize(camera.camera_pos.xyz - in.world_pos);
            let fresnel = 0.04 + 0.96 * pow(1.0 - max(dot(n, v_dir), 0.0), 5.0);
            let h_dir = normalize(l_dir + v_dir);
            let spec = pow(max(dot(n, h_dir), 0.0), 48.0) * shadow_vis * l_str * 0.45;
            lit_rgb = lit_rgb + camera.fog_color.rgb * (fresnel * 0.35) + lighting.sun_color_ambient_floor.rgb * spec;
        }
    }

    let fog_start = camera.fog_start_end.x;
    let fog_end = camera.fog_start_end.y;
    let fog_t = clamp((in.cam_dist - fog_start) / max(fog_end - fog_start, 1.0), 0.0, 1.0);
    let final_rgb = mix(lit_rgb, camera.fog_color.rgb, fog_t * fog_t);
    // Blend owns its alpha: glass art decides translucency (no discard, since
    // blend is not cutout).
    return vec4<f32>(final_rgb, tex_color.a);
}
"#;

const OVERLAY_SHADER_WGSL: &str = r#"
struct OverlayOutput {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(
    @location(0) clip_pos: vec4<f32>,
    @location(1) color: vec4<f32>,
) -> OverlayOutput {
    var out: OverlayOutput;
    out.clip_pos = clip_pos;
    out.color = color;
    return out;
}

@fragment
fn fs_main(in: OverlayOutput) -> @location(0) vec4<f32> {
    return in.color;
}
"#;

/// Push the 12 edges (24 vertices) of an axis-aligned world-space box.
///
/// Shared by the opaque-block target wireframe and the capture selection
/// cage so both use the same edge order and clipping math.
pub fn push_box_edges(
    verts: &mut Vec<OverlayVertex>,
    view_proj: &Mat4,
    min: Vec3,
    max: Vec3,
    color: [f32; 4],
) {
    let corners = [
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ];
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in edges {
        let ca = *view_proj * corners[a].extend(1.0);
        let cb = *view_proj * corners[b].extend(1.0);
        verts.push(OverlayVertex {
            clip_pos: ca.to_array(),
            color,
        });
        verts.push(OverlayVertex {
            clip_pos: cb.to_array(),
            color,
        });
    }
}

/// Normalize a two-corner selection into an inclusive world-space AABB.
///
/// Corners may arrive in any order; the returned `(min, max)` is component
/// wise ordered and the drawn box covers every block in the inclusive range.
pub fn normalized_selection_bounds(a: IVec3, b: IVec3) -> (Vec3, Vec3) {
    let min = Vec3::new(
        a.x.min(b.x) as f32,
        a.y.min(b.y) as f32,
        a.z.min(b.z) as f32,
    );
    let max = Vec3::new(
        (a.x.max(b.x) + 1) as f32,
        (a.y.max(b.y) + 1) as f32,
        (a.z.max(b.z) + 1) as f32,
    );
    (min, max)
}

/// Build 3D world-space overlay lines (targeted-block wireframe and prefab
/// capture selection cage) drawn inside `main_pass` against the scaled depth buffer.
pub fn build_world_overlay_vertices(
    view_proj: &Mat4,
    target_block: Option<IVec3>,
    selection_box: Option<(IVec3, IVec3)>,
    show_overlays: bool,
) -> Vec<OverlayVertex> {
    if !show_overlays {
        return Vec::new();
    }

    let mut verts = Vec::with_capacity(48);

    // 1. 3D Wireframe around targeted block (12 edges = 24 vertices)
    if let Some(bpos) = target_block {
        let pad = 0.003;
        let min = Vec3::new(
            bpos.x as f32 - pad,
            bpos.y as f32 - pad,
            bpos.z as f32 - pad,
        );
        let max = Vec3::new(
            (bpos.x + 1) as f32 + pad,
            (bpos.y + 1) as f32 + pad,
            (bpos.z + 1) as f32 + pad,
        );
        push_box_edges(&mut verts, view_proj, min, max, [0.05, 0.05, 0.05, 1.0]);
    }

    // 1b. Capture selection cage (12 edges = 24 vertices). The caller keeps
    // the pair alive while naming, so the cage stays visible through the
    // prompt. One corner draws a one-block box.
    if let Some((a, b)) = selection_box {
        let (min, max) = normalized_selection_bounds(a, b);
        push_box_edges(&mut verts, view_proj, min, max, [0.10, 0.85, 0.95, 1.0]);
    }

    verts
}

/// Build 2D native-resolution HUD overlay lines (center crosshair and hotbar
/// slot outlines) drawn directly on the swapchain after post-processing.
pub fn build_hud_overlay_vertices(
    aspect: f32,
    hotbar_rects: &[[f32; 4]],
    selected_slot: usize,
    show_overlays: bool,
) -> Vec<OverlayVertex> {
    if !show_overlays {
        return Vec::new();
    }

    let mut verts = Vec::with_capacity(4 + hotbar_rects.len() * 8);

    // Center 2D Crosshair
    let ch_x = 0.018 / aspect.max(0.5);
    let ch_y = 0.018;
    let white = [0.95, 0.95, 0.95, 1.0];
    verts.push(OverlayVertex {
        clip_pos: [-ch_x, 0.0, 0.0, 1.0],
        color: white,
    });
    verts.push(OverlayVertex {
        clip_pos: [ch_x, 0.0, 0.0, 1.0],
        color: white,
    });
    verts.push(OverlayVertex {
        clip_pos: [0.0, -ch_y, 0.0, 1.0],
        color: white,
    });
    verts.push(OverlayVertex {
        clip_pos: [0.0, ch_y, 0.0, 1.0],
        color: white,
    });

    // Hotbar outlines, in NDC, precomputed by the host from its own layout.
    for (i, rect) in hotbar_rects.iter().enumerate() {
        let (x0, y0, x1, y1) = (rect[0], rect[1], rect[2], rect[3]);
        let is_sel = i == selected_slot;
        let color = if is_sel {
            [1.0, 0.92, 0.25, 1.0]
        } else {
            [0.65, 0.65, 0.65, 1.0]
        };
        for (p0, p1) in [
            ([x0, y0], [x1, y0]),
            ([x1, y0], [x1, y1]),
            ([x1, y1], [x0, y1]),
            ([x0, y1], [x0, y0]),
        ] {
            verts.push(OverlayVertex {
                clip_pos: [p0[0], p0[1], 0.0, 1.0],
                color,
            });
            verts.push(OverlayVertex {
                clip_pos: [p1[0], p1[1], 0.0, 1.0],
                color,
            });
        }
    }

    verts
}

pub fn build_overlay_line_vertices(
    view_proj: &Mat4,
    aspect: f32,
    target_block: Option<IVec3>,
    selection_box: Option<(IVec3, IVec3)>,
    hotbar_rects: &[[f32; 4]],
    selected_slot: usize,
    show_overlays: bool,
) -> Vec<OverlayVertex> {
    // Single gate for every gameplay overlay (3D targeted-block wireframe,
    // capture selection cage, center crosshair, hotbar outlines). Menus draw
    // through UiPass instead.
    let mut verts =
        build_world_overlay_vertices(view_proj, target_block, selection_box, show_overlays);
    verts.extend(build_hud_overlay_vertices(
        aspect,
        hotbar_rects,
        selected_slot,
        show_overlays,
    ));
    verts
}

/// Hook for drawing UI content in the color-only pass that `render_frame`
/// opens after the world pass.
///
/// The `&'pass self` receiver matches glyphon's `render<'pass>(&'pass self,
/// atlas: &'pass TextAtlas, pass: &mut RenderPass<'pass>)` tie: with wgpu
/// 0.19's lifetime-carrying `RenderPass`, a higher-ranked closure hook would
/// force the captured atlas/renderer borrows to be `'static`.
pub trait UiPass {
    fn draw_ui<'pass>(&'pass self, pass: &mut wgpu::RenderPass<'pass>);
}

pub struct VoxelRenderer {
    /// The 256-layer block texture array retained so live pack changes can
    /// re-upload layer data into the existing texture (MEM111). Layers 0..=47
    /// are the authored/procedural base, 48..=207 are pack-authored faces and
    /// 208..=255 are reserved checker placeholders. The view and bind group
    /// above stay valid because only the contents change.
    pub block_texture: wgpu::Texture,
    /// D2Array view over [`Self::block_texture`], exposed so the UI icon
    /// pipeline can sample the same pack layers the world uses. The view
    /// points at the texture object, so `write_block_layers` re-uploads keep
    /// it valid without recreating either handle.
    pub block_texture_view: wgpu::TextureView,
    /// Nearest-filtered sampler matching the block array; shared with the
    /// icon pipeline so icons stay crisp regardless of world filtering.
    pub block_texture_sampler: wgpu::Sampler,
    /// Host-supplied shape of the retained texture array. Every upload and
    /// shape check goes through it so the content identity stays host-side.
    block_array_spec: TextureArraySpec,
    pub voxel_pipeline: wgpu::RenderPipeline,
    /// Opaque, depth-writing pipeline for the batched box-model mob batch.
    /// Drawn inside the main pass strictly between the opaque chunk loop and
    /// the translucent water draw, reusing the camera bind group only (D136).
    pub mob_pipeline: wgpu::RenderPipeline,
    /// Alpha-blended, depth-write-disabled pipeline for `ChunkMesh::water_quads`.
    /// Drawn inside the main pass strictly after the opaque chunk loop.
    pub water_pipeline: wgpu::RenderPipeline,
    /// Alpha-blended, depth-write-disabled pipeline for `ChunkMesh::blend_quads`
    /// (glass), sampled-alpha rather than procedural. Drawn in the sorted
    /// translucent stage together with water.
    pub blend_pipeline: wgpu::RenderPipeline,
    pub overlay_pipeline: wgpu::RenderPipeline,
    hud_overlay_pipeline: wgpu::RenderPipeline,
    /// Color-only sky pass pipeline (sun/moon/star billboards).
    pub sky_pipeline: wgpu::RenderPipeline,
    pub camera_buffer: wgpu::Buffer,
    pub camera_bind_group: wgpu::BindGroup,
    camera_bind_group_layout: wgpu::BindGroupLayout,
    pub chunk_bind_group_layout: wgpu::BindGroupLayout,
    /// Per-frame 48-byte sky state (directions, fades, star angle).
    pub sky_uniform_buffer: wgpu::Buffer,
    pub sky_bind_group: wgpu::BindGroup,
    sky_bind_group_layout: wgpu::BindGroupLayout,
    /// Static sun/moon/star billboard vertices, uploaded once at construction.
    pub sky_vertex_buffer: wgpu::Buffer,
    pub sky_vertex_count: u32,
    weather_bind_group_layout: wgpu::BindGroupLayout,
    /// Precipitation stage (static fixed-seed billboard buffer, 32-byte
    /// per-frame uniform, alpha-blended pipeline). `Option` makes the
    /// fail-soft contract explicit: `None` simply skips the precip draw.
    weather_stage: Option<WeatherStage>,
    world_sampler: wgpu::Sampler,
    graphics_config: GraphicsConfig,
    scene_targets: SceneTargets,
    post_processor: PostProcessor,
    shadow_stage: ShadowStage,
}

/// Camera framing for one [`Renderer::render_frame`] invocation.
///
/// Groups the view state that changes per frame (camera, distance, selection)
/// so the frame entry point reads as data in, pixels out.
pub struct FrameView<'a> {
    /// Camera providing this frame's view-projection.
    pub camera: &'a Camera,
    /// Horizontal render distance in chunks.
    pub render_distance: i32,
    /// Block-face highlight target, if any.
    pub target_block: Option<IVec3>,
    /// Two-corner prefab capture selection, if any. Drawn as a cyan cage in
    /// addition to the target wireframe and kept visible while naming.
    pub selection_box: Option<(IVec3, IVec3)>,
    /// Selected hotbar slot, drawn as the selection outline.
    pub selected_slot: usize,
    /// Hotbar slot outlines in NDC, precomputed by the host from its own
    /// layout; may be empty.
    pub hotbar_rects: &'a [[f32; 4]],
}

/// Presentation switches for one [`Renderer::render_frame`] invocation.
///
/// The overlay gate, the resolved sky palette, and the optional UI pass are
/// independent of the world geometry, so they travel together.
pub struct FramePresentation<'a> {
    /// Draw the target/selection overlay lines.
    pub show_overlays: bool,
    /// Resolved sky/fog/weather palette for this frame.
    pub sky: SkyParams,
    /// Deferred UI pass, drawn after the overlay and before presentation.
    pub ui_pass: Option<&'a dyn UiPass>,
}

fn create_world_sampler(device: &wgpu::Device, filtering: TextureFiltering) -> wgpu::Sampler {
    let (mag_filter, min_filter, mipmap_filter, anisotropy_clamp) = filtering.sampler_params();
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("world_block_sampler"),
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::Repeat,
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter,
        min_filter,
        mipmap_filter,
        anisotropy_clamp,
        ..Default::default()
    })
}

fn create_camera_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    camera_buffer: &wgpu::Buffer,
    tex_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("camera_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(tex_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

struct WorldPipelines {
    voxel_pipeline: wgpu::RenderPipeline,
    mob_pipeline: wgpu::RenderPipeline,
    water_pipeline: wgpu::RenderPipeline,
    blend_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    weather_pipeline: wgpu::RenderPipeline,
}

fn create_world_pipelines(
    ctx: &RenderContext,
    camera_bgl: &wgpu::BindGroupLayout,
    chunk_bgl: &wgpu::BindGroupLayout,
    sky_bgl: &wgpu::BindGroupLayout,
    weather_bgl: &wgpu::BindGroupLayout,
    shadow_stage: &ShadowStage,
    target_format: wgpu::TextureFormat,
    sample_count: u32,
) -> WorldPipelines {
    let multisample = wgpu::MultisampleState {
        count: sample_count,
        mask: !0,
        alpha_to_coverage_enabled: false,
    };

    let mob_pipeline = shadow_stage.create_mob_receiver_pipeline(
        &ctx.device,
        camera_bgl,
        target_format,
        sample_count,
    );
    let sky_pipeline =
        sky::create_sky_pipeline_for(ctx, camera_bgl, sky_bgl, target_format, sample_count);
    let weather_pipeline = weather::create_weather_pipeline_for(
        ctx,
        camera_bgl,
        weather_bgl,
        target_format,
        sample_count,
    );

    let voxel_shader = ctx
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("voxel_shader"),
            source: wgpu::ShaderSource::Wgsl(VOXEL_SHADER_WGSL.into()),
        });

    let voxel_layout = ctx
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("voxel_pipeline_layout"),
            bind_group_layouts: &[camera_bgl, chunk_bgl, &shadow_stage.lighting_shadow_bgl],
            push_constant_ranges: &[],
        });

    let voxel_pipeline = ctx
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("voxel_pipeline"),
            layout: Some(&voxel_layout),
            vertex: wgpu::VertexState {
                module: &voxel_shader,
                entry_point: "vs_main",
                buffers: &[packed_quad_vertex_layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &voxel_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None, // Planar backface culling is performed analytically in vs_main
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample,
            multiview: None,
        });

    // Water pass: same PackedQuad vertex layout as the opaque pipeline but
    // alpha-blended with depth writes disabled, so translucent water is
    // occluded by opaque geometry (shared depth buffer, LessEqual) without
    // ever occluding what is drawn after it. The pipeline layout is the
    // voxel layout: the shader declares only group 0 binding 0 and group 1
    // binding 0, while the layout may carry the camera bind group's
    // texture/sampler entries it never uses (sky.rs precedent).
    let water_shader = ctx
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("water_shader"),
            source: wgpu::ShaderSource::Wgsl(WATER_SHADER_WGSL.into()),
        });

    let water_pipeline = ctx
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("water_pipeline"),
            layout: Some(&voxel_layout),
            vertex: wgpu::VertexState {
                module: &water_shader,
                entry_point: "vs_main",
                buffers: &[packed_quad_vertex_layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &water_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None, // analytic planar backface cull in vs_main
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample,
            multiview: None,
        });

    // Blend pass (glass): the water pipeline descriptor shape — alpha
    // blending, no depth write, LessEqual against the opaque depth buffer,
    // no hardware culling — but sampling the block texture array and
    // returning its alpha. Same PackedQuad vertex layout and shader module
    // group declarations as voxel/water, so it shares the voxel layout.
    let blend_shader = ctx
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blend_shader"),
            source: wgpu::ShaderSource::Wgsl(BLEND_SHADER_WGSL.into()),
        });

    let blend_pipeline = ctx
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("blend_pipeline"),
            layout: Some(&voxel_layout),
            vertex: wgpu::VertexState {
                module: &blend_shader,
                entry_point: "vs_main",
                buffers: &[packed_quad_vertex_layout()],
            },
            fragment: Some(wgpu::FragmentState {
                module: &blend_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None, // analytic planar backface cull in vs_main
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample,
            multiview: None,
        });

    let overlay_pipeline =
        create_overlay_pipeline(ctx, "overlay_pipeline", target_format, sample_count, true);

    WorldPipelines {
        voxel_pipeline,
        mob_pipeline,
        water_pipeline,
        blend_pipeline,
        overlay_pipeline,
        sky_pipeline,
        weather_pipeline,
    }
}

fn create_overlay_pipeline(
    ctx: &RenderContext,
    label: &str,
    target_format: wgpu::TextureFormat,
    sample_count: u32,
    depth_tested: bool,
) -> wgpu::RenderPipeline {
    let overlay_shader = ctx
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay_shader"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SHADER_WGSL.into()),
        });

    let overlay_layout = ctx
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay_pipeline_layout"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });

    ctx.device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&overlay_layout),
            vertex: wgpu::VertexState {
                module: &overlay_shader,
                entry_point: "vs_main",
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<OverlayVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            offset: 0,
                            shader_location: 0,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                        wgpu::VertexAttribute {
                            offset: 16,
                            shader_location: 1,
                            format: wgpu::VertexFormat::Float32x4,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &overlay_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                ..Default::default()
            },
            depth_stencil: depth_tested.then_some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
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

impl VoxelRenderer {
    pub fn new(
        ctx: &RenderContext,
        block_array_spec: TextureArraySpec,
        sky_geometry: SkyGeometry,
    ) -> Self {
        let graphics_config = GraphicsConfig::default();
        let block_texture = block_array_spec.create_texture(&ctx.device);
        let tex_view = block_array_spec.create_view(&block_texture);
        let sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("block_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let world_sampler = create_world_sampler(&ctx.device, graphics_config.texture_filtering);

        let camera_uniform = CameraUniform {
            view_proj: Mat4::IDENTITY.to_cols_array_2d(),
            camera_pos: [0.0; 4],
            fog_color: [0.53, 0.76, 0.96, 1.0],
            // z is the day factor: full brightness before the first frame.
            fog_start_end: [300.0, 512.0, 1.0, 0.0],
        };

        let camera_buffer = ctx
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("camera_uniform_buffer"),
                contents: bytemuck::bytes_of(&camera_uniform),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });

        let camera_bgl = ctx
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("camera_bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2Array,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let camera_bind_group = create_camera_bind_group(
            &ctx.device,
            &camera_bgl,
            &camera_buffer,
            &tex_view,
            &world_sampler,
        );

        let chunk_bind_group_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("chunk_bgl"),
                    entries: &[wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    }],
                });

        // Sky pass resources: the pipeline reuses the camera bind group for
        // group 0 and a small dedicated 48-byte uniform for group 1. The
        // billboard geometry (sun, moon, star field) is static and
        // host-seeded.
        let sky_bind_group_layout = sky::create_sky_bind_group_layout(&ctx.device);
        let sky_uniform_buffer = sky::create_sky_uniform_buffer(&ctx.device);
        let sky_bind_group =
            sky::create_sky_bind_group(&ctx.device, &sky_bind_group_layout, &sky_uniform_buffer);
        // The static vertex count is derived from the same expansion the
        // buffer factory runs, so the draw can never drift from the ABI.
        let sky_vertex_count = sky::build_sky_vertices(&sky_geometry).len() as u32;
        let sky_vertex_buffer = sky::create_sky_vertex_buffer(&ctx.device, &sky_geometry);

        // Precipitation stage (M007/S06): static camera-relative rain and
        // snowfall billboards plus one 32-byte per-frame uniform. Built from
        // the weather.rs factories, exactly like the sky stage above; the
        // stage is drawn inside the existing main pass, so no new pass and no
        // CameraUniform layout change.
        let weather_bgl = weather::create_weather_bind_group_layout(&ctx.device);
        let weather_uniform_buffer = weather::create_weather_uniform_buffer(&ctx.device);
        let weather_bind_group =
            weather::create_weather_bind_group(&ctx.device, &weather_bgl, &weather_uniform_buffer);
        let (weather_vertex_buffer, weather_vertex_count) =
            weather::create_weather_vertex_buffer(&ctx.device);

        let scene_targets = SceneTargets::new(
            &ctx.device,
            &graphics_config,
            ctx.config.width,
            ctx.config.height,
        );
        let shadow_stage = ShadowStage::new(
            ctx,
            &camera_bgl,
            &chunk_bind_group_layout,
            &graphics_config,
            &scene_targets,
        );

        let world_pipelines = create_world_pipelines(
            ctx,
            &camera_bgl,
            &chunk_bind_group_layout,
            &sky_bind_group_layout,
            &weather_bgl,
            &shadow_stage,
            graphics_config.scene_format(),
            graphics_config.sample_count(),
        );
        let weather_stage = Some(WeatherStage {
            pipeline: world_pipelines.weather_pipeline,
            uniform_buffer: weather_uniform_buffer,
            bind_group: weather_bind_group,
            vertex_buffer: weather_vertex_buffer,
            vertex_count: weather_vertex_count,
        });

        let hud_overlay_pipeline = create_overlay_pipeline(
            ctx,
            "hud_overlay_pipeline",
            ctx.config.format,
            1,
            false,
        );

        let post_processor = PostProcessor::new(ctx, &scene_targets);

        Self {
            block_texture,
            block_texture_view: tex_view,
            block_texture_sampler: sampler,
            block_array_spec,
            voxel_pipeline: world_pipelines.voxel_pipeline,
            mob_pipeline: world_pipelines.mob_pipeline,
            water_pipeline: world_pipelines.water_pipeline,
            blend_pipeline: world_pipelines.blend_pipeline,
            overlay_pipeline: world_pipelines.overlay_pipeline,
            hud_overlay_pipeline,
            sky_pipeline: world_pipelines.sky_pipeline,
            camera_buffer,
            camera_bind_group,
            camera_bind_group_layout: camera_bgl,
            chunk_bind_group_layout,
            sky_uniform_buffer,
            sky_bind_group,
            sky_bind_group_layout,
            sky_vertex_buffer,
            sky_vertex_count,
            weather_bind_group_layout: weather_bgl,
            weather_stage,
            world_sampler,
            graphics_config,
            scene_targets,
            post_processor,
            shadow_stage,
        }
    }

    /// Re-upload all texture-array layers (base mip plus mip chain) into
    /// the existing texture array. Never recreates the texture, its view, or
    /// the camera bind group (MEM111).
    pub fn write_block_layers(&self, queue: &wgpu::Queue, layers: &[Vec<u8>]) {
        debug_assert!(
            self.block_array_spec.matches_shape(layers),
            "texture array must match the host-supplied spec's layer count and layer size"
        );
        self.block_array_spec
            .upload_layers(&self.block_texture, queue, layers);
    }

    /// Re-upload exactly one texture-array layer (base mip plus mip chain)
    /// into the retained texture array.
    ///
    /// The dev-only live pack watcher feeds decoded PNGs here so an edited
    /// block or mob texture touches only its own layer. Never recreates the
    /// texture, its view, or the camera bind group (MEM111).
    pub fn write_block_layer(&self, queue: &wgpu::Queue, layer: u32, rgba: &[u8]) {
        self.block_array_spec
            .upload_layer(&self.block_texture, queue, layer, rgba);
    }

    /// Returns the currently active [`GraphicsConfig`].
    pub fn graphics_config(&self) -> GraphicsConfig {
        self.graphics_config
    }

    /// Diffs `next` against the current [`GraphicsConfig`] and rebuilds only the
    /// affected sampler, offscreen targets, and/or world pipelines.
    pub fn apply_graphics_config(&mut self, ctx: &RenderContext, next: GraphicsConfig) {
        let prev = self.graphics_config;
        let next = next.clamped();
        let scope = prev.diff(next);
        self.graphics_config = next;

        if scope == ReconfigScope::None {
            return;
        }

        if prev.texture_filtering != next.texture_filtering {
            self.world_sampler = create_world_sampler(&ctx.device, next.texture_filtering);
            self.camera_bind_group = create_camera_bind_group(
                &ctx.device,
                &self.camera_bind_group_layout,
                &self.camera_buffer,
                &self.block_texture_view,
                &self.world_sampler,
            );
        }

        if scope >= ReconfigScope::Targets {
            self.scene_targets = SceneTargets::new(
                &ctx.device,
                &next,
                ctx.config.width,
                ctx.config.height,
            );
            self.post_processor
                .rebuild_bind_groups(&ctx.device, &self.scene_targets);
            self.shadow_stage
                .rebuild_targets(&ctx.device, &next, &self.scene_targets);
        }

        if scope == ReconfigScope::PipelinesAndTargets {
            self.shadow_stage.rebuild_pipelines(
                &ctx.device,
                &self.camera_bind_group_layout,
                &self.scene_targets,
            );
            let world_pipelines = create_world_pipelines(
                ctx,
                &self.camera_bind_group_layout,
                &self.chunk_bind_group_layout,
                &self.sky_bind_group_layout,
                &self.weather_bind_group_layout,
                &self.shadow_stage,
                next.scene_format(),
                next.sample_count(),
            );
            self.voxel_pipeline = world_pipelines.voxel_pipeline;
            self.mob_pipeline = world_pipelines.mob_pipeline;
            self.water_pipeline = world_pipelines.water_pipeline;
            self.blend_pipeline = world_pipelines.blend_pipeline;
            self.overlay_pipeline = world_pipelines.overlay_pipeline;
            self.sky_pipeline = world_pipelines.sky_pipeline;
            if let Some(stage) = self.weather_stage.as_mut() {
                stage.pipeline = world_pipelines.weather_pipeline;
            }
        }
    }

    /// Reallocates offscreen scene targets and post-processing bind groups for
    /// a new surface size; ignores zero dimensions (minimized window).
    pub fn resize(&mut self, ctx: &RenderContext, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.scene_targets.surface_size() == (width, height) {
            return;
        }
        self.scene_targets = SceneTargets::new(&ctx.device, &self.graphics_config, width, height);
        self.post_processor
            .rebuild_bind_groups(&ctx.device, &self.scene_targets);
        self.shadow_stage
            .rebuild_targets(&ctx.device, &self.graphics_config, &self.scene_targets);
    }

    /// Draw one frame: sky, world, post-processing chain, native HUD overlays,
    /// then the optional UI pass.
    // Pass order on the encoder: sky (clears offscreen color) -> world (loads
    // color, clears scaled depth: opaque -> mobs -> cross -> sorted
    // translucent (water + blend) -> weather -> 3D world overlays; MSAA resolves
    // to scene_color) -> PostProcessor (bloom -> tonemap/grade -> upscale ->
    // fxaa -> rcas into swapchain) -> native 2D HUD overlays -> optional UI
    // (loads swapchain color).
    pub fn render_frame(
        &self,
        ctx: &RenderContext,
        store: &ChunkRenderStore,
        mob_vertices: &[ModelVertex],
        view: FrameView<'_>,
        presentation: FramePresentation<'_>,
    ) -> Result<usize, wgpu::SurfaceError> {
        let FrameView {
            camera,
            render_distance,
            target_block,
            selection_box,
            selected_slot,
            hotbar_rects,
        } = view;
        let FramePresentation {
            show_overlays,
            sky,
            ui_pass,
        } = presentation;
        let output = ctx.surface.get_current_texture()?;
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let aspect = ctx.config.width as f32 / ctx.config.height.max(1) as f32;
        let effective_cam = camera.with_effective_z_far(render_distance);
        let vp = effective_cam.view_proj(aspect);
        let frustum = Frustum::from_view_proj(&vp);

        let max_dist = (render_distance * CHUNK_SIZE as i32) as f32;
        // Submersion swaps the palette fog color and the render-distance range
        // for the fixed deep-water shift. Only values change; the 112-byte
        // CameraUniform layout (day_factor in .z, world flags in .w) stays intact.
        let (fog_color, fog_start, fog_end) = effective_fog_with_toggle(
            sky.underwater,
            self.graphics_config.fog_enabled,
            sky.fog_color,
            max_dist * 0.65,
            max_dist,
            sky.fog_range_factor,
        );
        let world_flags =
            pack_world_flags(self.graphics_config.smooth_lighting, self.graphics_config.hdr);
        let cam_uniform = CameraUniform {
            view_proj: vp.to_cols_array_2d(),
            camera_pos: [
                effective_cam.position.x,
                effective_cam.position.y,
                effective_cam.position.z,
                1.0,
            ],
            fog_color,
            fog_start_end: [fog_start, fog_end, sky.day_factor, world_flags],
        };
        ctx.queue
            .write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&cam_uniform));

        // Per-frame celestial state: the host precomputed the three vec4s
        // (directions, brightness fades, star visibility and rotation) with
        // its pure day-cycle helpers. One 48-byte write per frame; all sky
        // geometry itself is static.
        ctx.queue.write_buffer(
            &self.sky_uniform_buffer,
            0,
            bytemuck::bytes_of(&sky.celestial),
        );

        let world_overlay_verts = build_world_overlay_vertices(
            &vp,
            target_block,
            selection_box,
            show_overlays,
        );
        let world_overlay_buf = if world_overlay_verts.is_empty() {
            None
        } else {
            Some(
                ctx.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("world_overlay_vbuf"),
                        contents: bytemuck::cast_slice(&world_overlay_verts),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
            )
        };

        let hud_overlay_verts = build_hud_overlay_vertices(
            aspect,
            hotbar_rects,
            selected_slot,
            show_overlays,
        );
        let hud_overlay_buf = if hud_overlay_verts.is_empty() {
            None
        } else {
            Some(
                ctx.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("hud_overlay_vbuf"),
                        contents: bytemuck::cast_slice(&hud_overlay_verts),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
            )
        };

        // Box-model batch upload (D136): one buffer for the whole visible
        // scene, or no buffer at all when nothing is visible. The overlay
        // precedent: an empty scene allocates nothing and the draw below is
        // skipped.
        let mob_vertex_buffer = if mob_vertices.is_empty() {
            None
        } else {
            Some(
                ctx.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("mob_vbuf"),
                        contents: bytemuck::cast_slice(mob_vertices),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
            )
        };

        let (world_color_view, world_resolve_target) =
            self.scene_targets.world_color_attachment_views();

        let cascade_vps = self.shadow_stage.update_frame_uniforms(
            ctx,
            &effective_cam,
            aspect,
            &sky.celestial,
            sky.day_factor,
            sky.weather,
            sky.weather_phase,
            &self.graphics_config,
            &self.scene_targets,
        );

        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame_encoder"),
            });

        self.shadow_stage.encode_shadow_passes(
            &mut encoder,
            &self.camera_bind_group,
            store,
            mob_vertex_buffer.as_ref(),
            mob_vertices.len() as u32,
            &cascade_vps,
            &self.graphics_config,
        );

        let mut visible_chunks = 0usize;

        // Sky pass: FIRST pass on the encoder, before the world pass. It is
        // color-only (no depth attachment) and clears the offscreen world color
        // target to the palette sky color, then draws the camera-relative
        // sun/moon/star billboards. It is deliberately UNCONDITIONAL: the world
        // pass below loads (not clears) the color attachment, so skipping this
        // pass would leave stale or undefined content. Terrain then overwrites
        // sky pixels wherever geometry lands (occlusion by draw order).
        {
            let mut sky_rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sky_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: world_color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(sky.clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            sky_rpass.set_pipeline(&self.sky_pipeline);
            // Group 0 is the shared camera bind group; the sky shader declares
            // only the view_proj/camera_pos members it reads.
            sky_rpass.set_bind_group(0, &self.camera_bind_group, &[]);
            sky_rpass.set_bind_group(1, &self.sky_bind_group, &[]);
            sky_rpass.set_vertex_buffer(0, self.sky_vertex_buffer.slice(..));
            sky_rpass.draw(0..self.sky_vertex_count, 0..1);
        }

        // Precipitation is the only weather-conditional path, and it is a
        // *draw*, never a pass. Derive the draw range and write the 32-byte
        // per-frame uniform only when something will actually be drawn: an
        // absent stage, an empty static buffer, WeatherDetail::Off, or Clear
        // weather all skip both. Queue writes are ordered ahead of submit.
        let weather_draw = self.weather_stage.as_ref().and_then(|stage| {
            if stage.vertex_count == 0 {
                return None;
            }
            weather::weather_vertex_range_for_detail(
                sky.weather,
                self.graphics_config.weather_detail,
            )
            .map(|range| (stage, range))
        });
        if let Some((stage, _)) = weather_draw {
            let uniform =
                weather::WeatherUniform::from_precipitation(sky.weather, sky.weather_phase);
            ctx.queue
                .write_buffer(&stage.uniform_buffer, 0, bytemuck::bytes_of(&uniform));
        }

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: world_color_view,
                    resolve_target: world_resolve_target,
                    ops: wgpu::Operations {
                        // Load: the sky pass already cleared and painted the
                        // color target above. Depth is cleared here as before.
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.scene_targets.scaled_depth_view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            rpass.set_pipeline(&self.voxel_pipeline);
            rpass.set_bind_group(0, &self.camera_bind_group, &[]);
            rpass.set_bind_group(2, self.shadow_stage.lighting_shadow_bind_group(), &[]);

            let cs = CHUNK_SIZE as f32;
            for gpu_chunk in store.chunks.values() {
                let min = Vec3::new(
                    gpu_chunk.pos.x as f32 * cs,
                    gpu_chunk.pos.y as f32 * cs,
                    gpu_chunk.pos.z as f32 * cs,
                );
                let max = min + Vec3::splat(cs);

                if !frustum.intersects_aabb(min, max) {
                    continue;
                }

                let face_mask = visible_face_mask(effective_cam.position, min, max);
                if face_mask == 0 {
                    continue;
                }

                visible_chunks += 1;
                rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                rpass.set_vertex_buffer(0, gpu_chunk.vertex_buffer.slice(..));

                for dir in 0..6 {
                    if (face_mask & (1 << dir)) != 0 {
                        let range = &gpu_chunk.bucket_ranges[dir];
                        if range.start < range.end {
                            rpass.draw(0..6, range.clone());
                        }
                    }
                }
            }

            // Box-model stage: strictly AFTER the opaque chunk loop (so
            // terrain wrote depth and occludes the models) and BEFORE the
            // water draw (so the opaque model depth write occludes water
            // behind a model, while water still draws over models in front of
            // it). One pipeline and ONE draw call for the whole batch; no
            // per-instance state. The buffer is `None` for an empty scene, so
            // nothing is recorded.
            if let Some(mob_vertex_buffer) = mob_vertex_buffer.as_ref() {
                rpass.set_pipeline(&self.mob_pipeline);
                rpass.set_bind_group(0, &self.camera_bind_group, &[]);
                rpass.set_bind_group(1, self.shadow_stage.lighting_shadow_bind_group(), &[]);
                rpass.set_vertex_buffer(0, mob_vertex_buffer.slice(..));
                rpass.draw(0..mob_vertices.len() as u32, 0..1);
            }

            // Crossed-plant stage: strictly AFTER the opaque chunk loop and
            // the mob batch (so terrain and mobs occlude plants) and BEFORE
            // the translucent stage (so glass can never overdraw a plant in
            // front of it). Cross quads reuse the voxel pipeline but have
            // their own buffer. The opaque face mask is deliberately NOT
            // reused: a plant inside a chunk can be visible even when none of
            // the chunk's outer cube faces are, so only the frustum gates the
            // draw. Direct statements, no closures: wgpu 0.19 RenderPass
            // lifetimes (MEM032).
            rpass.set_pipeline(&self.voxel_pipeline);
            rpass.set_bind_group(0, &self.camera_bind_group, &[]);
            rpass.set_bind_group(2, self.shadow_stage.lighting_shadow_bind_group(), &[]);
            for gpu_chunk in store.chunks.values() {
                let Some(cross_buffer) = gpu_chunk.cross_vertex_buffer.as_ref() else {
                    continue;
                };
                if gpu_chunk.cross_quad_count == 0 {
                    continue;
                }

                let min = Vec3::new(
                    gpu_chunk.pos.x as f32 * cs,
                    gpu_chunk.pos.y as f32 * cs,
                    gpu_chunk.pos.z as f32 * cs,
                );
                let max = min + Vec3::splat(cs);

                if !frustum.intersects_aabb(min, max) {
                    continue;
                }

                rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                rpass.set_vertex_buffer(0, cross_buffer.slice(..));
                rpass.draw(0..QUAD_VERTICES, 0..gpu_chunk.cross_quad_count as u32);
            }
        }

        // Depth resolve (R32Float), MSAA-safe screen-space contact shadows, and
        // opaque color snapshot copy for water SSR.
        self.shadow_stage.encode_post_opaque_passes(
            &mut encoder,
            &self.camera_bind_group,
            &self.scene_targets,
            &self.graphics_config,
        );

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("translucent_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: world_color_view,
                    resolve_target: world_resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.scene_targets.scaled_depth_view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            let cs = CHUNK_SIZE as f32;
            // Sorted translucent stage (water + blend): strictly AFTER cross
            // (plants are in front) and BEFORE weather/overlay. Build one
            // TranslucentChunk per chunk and draw back-to-front with the pure
            // deterministic helper, so alpha blending composites the farthest
            // surface first. Within one chunk water draws before blend; that
            // intra-chunk order is fixed and per-quad sorting is out of scope
            // (it would rewrite a vertex buffer every frame). Neither pipeline
            // writes depth, so translucency never occludes later draws.
            let translucent_chunks: Vec<TranslucentChunk> = store
                .chunks
                .values()
                .map(|gpu_chunk| TranslucentChunk {
                    pos: gpu_chunk.pos,
                    has_water: gpu_chunk.water_vertex_buffer.is_some()
                        && gpu_chunk.water_quad_count > 0,
                    has_blend: gpu_chunk.blend_vertex_buffer.is_some()
                        && gpu_chunk.blend_quad_count > 0,
                })
                .collect();
            let camera_pos = [
                effective_cam.position.x,
                effective_cam.position.y,
                effective_cam.position.z,
            ];
            rpass.set_bind_group(0, &self.camera_bind_group, &[]);
            rpass.set_bind_group(2, self.shadow_stage.lighting_shadow_bind_group(), &[]);
            for pos in translucent_draw_order(camera_pos, &translucent_chunks) {
                let Some(gpu_chunk) = store.chunks.get(&pos) else {
                    continue;
                };

                let min = Vec3::new(
                    gpu_chunk.pos.x as f32 * cs,
                    gpu_chunk.pos.y as f32 * cs,
                    gpu_chunk.pos.z as f32 * cs,
                );
                let max = min + Vec3::splat(cs);
                if !frustum.intersects_aabb(min, max) {
                    continue;
                }

                if let Some(water_buffer) = gpu_chunk.water_vertex_buffer.as_ref() {
                    if gpu_chunk.water_quad_count > 0 {
                        rpass.set_pipeline(&self.water_pipeline);
                        rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                        rpass.set_vertex_buffer(0, water_buffer.slice(..));
                        // Six vertices per instance (PackedQuad step mode).
                        rpass.draw(0..QUAD_VERTICES, 0..gpu_chunk.water_quad_count as u32);
                    }
                }

                if let Some(blend_buffer) = gpu_chunk.blend_vertex_buffer.as_ref() {
                    if gpu_chunk.blend_quad_count > 0 {
                        rpass.set_pipeline(&self.blend_pipeline);
                        rpass.set_bind_group(1, &gpu_chunk.bind_group, &[]);
                        rpass.set_vertex_buffer(0, blend_buffer.slice(..));
                        rpass.draw(0..QUAD_VERTICES, 0..gpu_chunk.blend_quad_count as u32);
                    }
                }
            }

            // Precipitation stage: strictly AFTER the water loop (rain and
            // snowfall render over the liquid surface, and the box never reads
            // blocks) and BEFORE the world overlay (the selection wireframe
            // stays crisp on top). The pipeline writes no depth, so drops never
            // occlude later draws. `weather_draw` is `None` for Clear weather,
            // `WeatherDetail::Off`, or an absent/empty stage.
            if let Some((stage, range)) = weather_draw {
                rpass.set_pipeline(&stage.pipeline);
                rpass.set_bind_group(0, &self.camera_bind_group, &[]);
                rpass.set_bind_group(1, &stage.bind_group, &[]);
                rpass.set_vertex_buffer(0, stage.vertex_buffer.slice(..));
                let instances =
                    weather::weather_instance_count(self.graphics_config.weather_detail);
                if instances <= 1 {
                    rpass.draw(range, 0..1);
                } else {
                    rpass.draw(range, 0..instances);
                }
            }

            if let Some(world_overlay_buf) = world_overlay_buf.as_ref() {
                rpass.set_pipeline(&self.overlay_pipeline);
                rpass.set_vertex_buffer(0, world_overlay_buf.slice(..));
                rpass.draw(0..world_overlay_verts.len() as u32, 0..1);
            }
        }

        // Half-res raymarched volumetric sunlight (godrays) composited onto
        // resolved scene_color before HDR bloom & tonemapping.
        self.shadow_stage.encode_volumetric_passes(
            &mut encoder,
            &self.camera_bind_group,
            &self.scene_targets,
            &self.graphics_config,
        );

        // Post-processing chain: Bloom (HDR only) -> Tonemap/Grade -> Spatial
        // Upscale (FSR 1.0 EASU / Bilinear) -> FXAA -> FSR 1.0 RCAS into `view`.
        self.post_processor.encode_post_passes(
            ctx,
            &mut encoder,
            &self.scene_targets,
            &view,
            &self.graphics_config,
        );

        // Native-resolution 2D HUD overlays (crosshair + hotbar outlines).
        if let Some(hud_overlay_buf) = hud_overlay_buf.as_ref() {
            let mut hud_rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hud_overlay_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            hud_rpass.set_pipeline(&self.hud_overlay_pipeline);
            hud_rpass.set_vertex_buffer(0, hud_overlay_buf.slice(..));
            hud_rpass.draw(0..hud_overlay_verts.len() as u32, 0..1);
        }

        // UI pass: native-resolution glyphon text, HUD icons, and menus,
        // drawn after post-processing and HUD overlays and before submit/present.
        if let Some(ui) = ui_pass {
            let mut ui_rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ui_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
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
            ui.draw_ui(&mut ui_rpass);
        }

        ctx.queue.submit(std::iter::once(encoder.finish()));
        output.present();

        Ok(visible_chunks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Host-side fog-range expectations for each precipitation state. The
    /// production factor is computed by the game and passed into `SkyParams`;
    /// these literals pin the values the renderer must reproduce.
    fn expected_fog_range_factor(precipitation: Precipitation) -> f32 {
        match precipitation {
            Precipitation::Clear => 1.0,
            Precipitation::Rain => 0.75,
            Precipitation::Snowfall => 0.85,
        }
    }

    /// Nine synthetic hotbar NDC rects so the overlay vertex-count pins hold
    /// without the crate knowing the host's layout.
    fn synthetic_hotbar_rects() -> [[f32; 4]; 9] {
        std::array::from_fn(|i| {
            let x0 = -0.4 + i as f32 * 0.09;
            [x0, -0.92, x0 + 0.08, -0.835]
        })
    }

    #[test]
    fn camera_uniform_stays_seven_vec4s() {
        // WGSL uniform members must be 16-byte aligned, and the day factor
        // rides in the unused `fog_start_end.z` slot precisely so this stays
        // true. The struct is one mat4x4 (4 vec4s) plus camera_pos, fog_color
        // and fog_start_end (3 vec4s) = 7 vec4s = 112 bytes. Any new field
        // here would change the CPU/GPU layout contract.
        assert_eq!(std::mem::size_of::<CameraUniform>(), 112);
        assert_eq!(
            std::mem::size_of::<CameraUniform>(),
            crate::model::MODEL_CAMERA_UNIFORM_BYTES,
            "the crate and the camera uniform must agree on the 112-byte contract"
        );
        assert_eq!(std::mem::size_of::<CameraUniform>() % 16, 0);
        assert_eq!(
            std::mem::size_of::<CameraUniform>(),
            7 * std::mem::size_of::<[f32; 4]>()
        );
        assert_eq!(std::mem::offset_of!(CameraUniform, fog_start_end), 96);
    }

    #[test]
    fn voxel_shader_applies_day_factor_from_fog_start_end_z() {
        assert!(
            VOXEL_SHADER_WGSL.contains("let day_factor = camera.fog_start_end.z;"),
            "vs_main must read the day factor from the unused fog_start_end.z slot"
        );
        assert!(
            VOXEL_SHADER_WGSL.contains("ao_factor * light_factor * day_factor"),
            "terrain vertex light must be scaled by the day factor"
        );
    }

    #[test]
    fn test_overlay_vertices_include_wireframe_crosshair_and_hotbar() {
        let verts = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            Some(IVec3::new(1, 2, 3)),
            None,
            &synthetic_hotbar_rects(),
            0,
            true,
        );
        // 24 (wireframe) + 4 (crosshair) + 9 * 8 (hotbar) = 100 vertices
        assert_eq!(verts.len(), 100);
    }

    #[test]
    fn test_overlay_selection_cage_adds_24_vertices() {
        let base = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            Some(IVec3::new(1, 2, 3)),
            None,
            &synthetic_hotbar_rects(),
            0,
            true,
        );
        let with_cage = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            Some(IVec3::new(1, 2, 3)),
            Some((IVec3::new(-2, 0, -2), IVec3::new(2, 4, 2))),
            &synthetic_hotbar_rects(),
            0,
            true,
        );
        assert_eq!(base.len(), 100);
        assert_eq!(with_cage.len(), 124);
        // The cage is appended after the target wireframe and keeps the
        // existing crosshair/hotbar tail in the same order.
        let same = |a: &[OverlayVertex], b: &[OverlayVertex]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| x.clip_pos == y.clip_pos && x.color == y.color)
        };
        assert!(same(&with_cage[..24], &base[..24]));
        // Cage vertices are appended in the distinct cyan color.
        for v in &with_cage[24..48] {
            assert_eq!(v.color, [0.10, 0.85, 0.95, 1.0]);
        }
        assert!(same(&with_cage[48..], &base[24..]));
    }

    #[test]
    fn test_overlay_selection_box_normalizes_reversed_corners() {
        let a = IVec3::new(-2, 3, -7);
        let b = IVec3::new(4, 8, 1);
        let forward = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            None,
            Some((a, b)),
            &synthetic_hotbar_rects(),
            0,
            true,
        );
        let reversed = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            None,
            Some((b, a)),
            &synthetic_hotbar_rects(),
            0,
            true,
        );
        assert_eq!(forward.len(), reversed.len());
        for (f, r) in forward.iter().zip(reversed.iter()) {
            assert_eq!(f.clip_pos, r.clip_pos);
            assert_eq!(f.color, r.color);
        }
        assert_eq!(
            normalized_selection_bounds(a, b),
            normalized_selection_bounds(b, a)
        );
    }

    #[test]
    fn test_overlay_selection_one_corner_is_one_block() {
        let (min, max) = normalized_selection_bounds(IVec3::new(5, 40, -3), IVec3::new(5, 40, -3));
        assert_eq!(min, Vec3::new(5.0, 40.0, -3.0));
        assert_eq!(max, Vec3::new(6.0, 41.0, -2.0));
    }

    #[test]
    fn test_overlay_vertices_empty_when_overlays_hidden() {
        // Non-Playing screens must suppress the wireframe, selection cage,
        // crosshair, AND hotbar even when the inputs still carry a target,
        // a selection and a selected slot — the flag alone gates all four.
        let verts = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            Some(IVec3::new(1, 2, 3)),
            Some((IVec3::ZERO, IVec3::new(2, 2, 2))),
            &synthetic_hotbar_rects(),
            4,
            false,
        );
        assert!(verts.is_empty(), "hidden overlays must emit no vertices");
    }

    #[test]
    fn sky_params_carries_celestial_state_into_the_sky_uniform() {
        // The same grouped struct that carries the palette also carries the
        // host-precomputed celestial state, so render_frame's 10-arg signature
        // did not grow and the sky pass only uploads bytes. Midnight: moon up,
        // stars out, sun below the horizon.
        let celestial = SkyUniform {
            sun_dir: [0.0, -1.0, 0.0, 0.0],
            moon_dir: [0.0, 1.0, 0.0, 0.0],
            params: [0.0, 1.0, 1.0, std::f32::consts::FRAC_PI_2],
        };
        let params = SkyParams {
            day_factor: 0.35,
            fog_color: [0.1, 0.12, 0.2, 1.0],
            clear_color: wgpu::Color {
                r: 0.1,
                g: 0.12,
                b: 0.2,
                a: 1.0,
            },
            celestial,
            underwater: false,
            weather: Precipitation::Rain,
            fog_range_factor: 0.75,
            weather_phase: 12_000.0,
        };
        assert_eq!(params.celestial.sun_dir, [0.0, -1.0, 0.0, 0.0]);
        assert_eq!(params.celestial.moon_dir, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(
            params.celestial.params,
            [0.0, 1.0, 1.0, std::f32::consts::FRAC_PI_2]
        );
        assert_eq!(params.day_factor, 0.35);
        assert!(!params.underwater);
        assert_eq!(params.weather, Precipitation::Rain);
        assert_eq!(params.fog_range_factor, 0.75);
        assert_eq!(params.weather_phase, 12_000.0);
        assert!(
            params.celestial.sun_dir[1] < 0.0,
            "sun is below the horizon"
        );
        assert!(
            params.celestial.moon_dir[1] > 0.0,
            "moon is above the horizon"
        );
        assert!(
            params.celestial.params[1] > 0.0,
            "moon brightness is non-zero"
        );
        assert!(
            params.celestial.params[2] > 0.0,
            "stars are visible at midnight"
        );

        // Source pin: render_frame uploads the host-supplied uniform verbatim
        // and keeps the celestial math out of the renderer.
        let src = include_str!("pipeline.rs");
        let production = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        assert!(
            production.contains("bytemuck::bytes_of(&sky.celestial)"),
            "render_frame must write the precomputed celestial uniform"
        );
        assert!(
            !production.contains("from_time"),
            "the renderer must not own the celestial math"
        );
    }

    #[test]
    fn underwater_fog_shift_round_trips_and_keeps_the_dry_path_identical() {
        let palette_fog = [0.53, 0.76, 0.96, 1.0];
        let dry = effective_fog(false, palette_fog, 300.0, 512.0, 1.0);
        assert_eq!(dry.0, palette_fog, "dry fog color passes through");
        assert_eq!((dry.1, dry.2), (300.0, 512.0), "dry range is untouched");

        let wet = effective_fog(true, palette_fog, 300.0, 512.0, 0.75);
        assert_eq!(wet.0, UNDERWATER_FOG_COLOR);
        assert_eq!((wet.1, wet.2), (UNDERWATER_FOG_START, UNDERWATER_FOG_END));
        assert!(
            wet.1 < wet.2 && UNDERWATER_FOG_START < 300.0,
            "submersion pulls fog in much closer than the render distance"
        );
        // Same sRGB-value convention as palette.fog_color: plain 0..1 channel
        // values, blue-dominant and darker than daytime air fog.
        assert!(wet.0[2] > wet.0[0] && wet.0[2] > wet.0[1]);
        assert!(wet.0[0] >= 0.0 && wet.0[2] <= 1.0 && wet.0[3] == 1.0);

        // SkyParams stays Copy so render_frame keeps its flat 10-arg signature.
        fn assert_copy<T: Copy>() {}
        assert_copy::<SkyParams>();
        let params = SkyParams {
            day_factor: 1.0,
            fog_color: palette_fog,
            clear_color: wgpu::Color::BLACK,
            celestial: SkyUniform::default(),
            underwater: true,
            weather: Precipitation::Clear,
            fog_range_factor: 1.0,
            weather_phase: 0.0,
        };
        assert!(params.underwater);
    }

    #[test]
    fn clear_weather_fog_factor_is_the_identity() {
        // Clear is pinned to exactly 1.0 in the game's calendar rules, and
        // `x * 1.0 == x`, so the dry path must remain bit-identical.
        assert_eq!(expected_fog_range_factor(Precipitation::Clear), 1.0);
        let palette_fog = [0.53, 0.76, 0.96, 1.0];
        let (color, start, end) = effective_fog(false, palette_fog, 300.0, 512.0, 1.0);
        assert_eq!(color, palette_fog);
        assert_eq!((start, end), (300.0, 512.0));
    }

    #[test]
    fn rain_and_snow_fog_factors_shrink_the_range() {
        let palette_fog = [0.53, 0.76, 0.96, 1.0];
        for weather in [Precipitation::Rain, Precipitation::Snowfall] {
            let factor = expected_fog_range_factor(weather);
            let (color, start, end) = effective_fog(false, palette_fog, 300.0, 512.0, factor);
            assert_eq!(color, palette_fog, "weather never recolors fog here");
            assert_eq!(start, 300.0 * factor);
            assert_eq!(end, 512.0 * factor);
            assert!(
                start < 300.0 && end < 512.0,
                "{weather:?} must compress the fog range"
            );
            assert!(start < end, "compressed range must stay ordered");
        }
        assert!(
            expected_fog_range_factor(Precipitation::Rain)
                < expected_fog_range_factor(Precipitation::Snowfall),
            "rain is the more enclosing state"
        );
    }

    #[test]
    fn underwater_fog_precedence_ignores_the_weather_factor() {
        // Submersion is a fixed deep-water shift: it wins over any weather
        // factor, including a malformed one.
        for factor in [0.0, 0.75, 1.0, f32::NAN, -3.0] {
            let (color, start, end) =
                effective_fog(true, [0.53, 0.76, 0.96, 1.0], 300.0, 512.0, factor);
            assert_eq!(color, UNDERWATER_FOG_COLOR);
            assert_eq!((start, end), (UNDERWATER_FOG_START, UNDERWATER_FOG_END));
        }
    }

    #[test]
    fn malformed_fog_factors_cannot_invert_or_explode_the_range() {
        // Non-finite falls back to the identity; out-of-range values are
        // clamped to compression only (fog may get closer, never further).
        let palette_fog = [0.53, 0.76, 0.96, 1.0];
        assert_eq!(
            effective_fog(false, palette_fog, 300.0, 512.0, f32::NAN),
            (palette_fog, 300.0, 512.0)
        );
        assert_eq!(
            effective_fog(false, palette_fog, 300.0, 512.0, f32::INFINITY),
            (palette_fog, 300.0, 512.0)
        );
        let (_, start, end) = effective_fog(false, palette_fog, 300.0, 512.0, 4.0);
        assert_eq!((start, end), (300.0, 512.0), "factor > 1 cannot expand");
        let (_, start, end) = effective_fog(false, palette_fog, 300.0, 512.0, -2.0);
        assert_eq!((start, end), (0.0, 0.0), "negative clamps to zero");
    }

    #[test]
    fn weather_draw_gating_table() {
        // Clear never draws; both precip states draw only with a stage.
        assert!(!weather_draw_visible(Precipitation::Clear, false));
        assert!(!weather_draw_visible(Precipitation::Clear, true));
        for weather in [Precipitation::Rain, Precipitation::Snowfall] {
            assert!(
                weather_draw_visible(weather, true),
                "{weather:?} with a stage must draw"
            );
            assert!(
                !weather_draw_visible(weather, false),
                "{weather:?} without a stage must skip the draw"
            );
        }
        // The stage's static buffer is authoritative about which segment to
        // draw; Clear yields no range at all.
        assert_eq!(weather::weather_vertex_range(Precipitation::Clear), None);
    }

    #[test]
    fn weather_draw_sits_between_the_water_loop_and_the_overlay() {
        // Source pin on main_pass stage order: opaque -> water -> precip ->
        // overlay. The precip block must draw the selected segment range,
        // bind the stage uniform, and be guarded by `weather_draw` (which is
        // None for Clear or an absent/empty stage) rather than conditioning a
        // pass.
        let src = include_str!("pipeline.rs");
        let water_at = src
            .find("set_pipeline(&self.water_pipeline)")
            .expect("water draw exists");
        let weather_at = src
            .find("set_pipeline(&stage.pipeline)")
            .expect("weather draw exists");
        let overlay_at = src
            .find("set_pipeline(&self.overlay_pipeline)")
            .expect("overlay draw exists");
        assert!(
            water_at < weather_at && weather_at < overlay_at,
            "stage order must be water draw -> precip draw -> overlay"
        );

        let weather_block = &src[weather_at..overlay_at];
        assert!(weather_block.contains("rpass.draw(range, 0..1)"));
        assert!(weather_block.contains("stage.bind_group"));
        assert!(weather_block.contains("stage.vertex_buffer"));
        assert!(
            src[..weather_at].contains("if stage.vertex_count == 0"),
            "an empty static buffer must skip the draw, not record an empty one"
        );
        assert!(
            src[..weather_at].contains("if let Some((stage, range)) = weather_draw"),
            "the precip draw must be guarded by the pure weather gating decision"
        );

        // The per-frame uniform write is guarded too: no write for Clear or an
        // absent/empty stage. It lands once per frame, before the main pass.
        let write_at = src
            .find("write_buffer(&stage.uniform_buffer")
            .expect("weather uniform write exists");
        assert!(write_at < weather_at, "write the uniform before the draw");
        let main_at = src
            .find("label: Some(\"main_pass\")")
            .expect("main pass exists");
        assert!(
            write_at < main_at,
            "the uniform write belongs before the main pass opens"
        );
        assert!(src[..write_at].contains("weather_draw"));
    }

    #[test]
    fn water_shader_ignores_the_block_texture_and_tex_layer() {
        // MEM230/MEM232: water is shader-colored. The packed quads carry a
        // placeholder layer 0 (Grass Top) only because the format has a byte
        // for it, so the water shader must never sample the block array or
        // bind group 0's texture/sampler entries.
        assert!(
            WATER_SHADER_WGSL.contains("vec4<f32>(0.15, 0.35, 0.70, 0.65)"),
            "water fragment fallback output must preserve the procedural deep-blue RGBA"
        );
        assert!(
            !WATER_SHADER_WGSL.contains("block_tex")
                && !WATER_SHADER_WGSL.contains("tex_layer")
                && !WATER_SHADER_WGSL.contains("@group(0) @binding(1)")
                && !WATER_SHADER_WGSL.contains("@group(0) @binding(2)"),
            "water must not sample the block texture array or read a layer"
        );

        // The vertex stage is the voxel decode: same day factor source, same
        // analytic planar backface cull, same fog formula in the fragment.
        assert!(WATER_SHADER_WGSL.contains("let day_factor = camera.fog_start_end.z;"));
        assert!(WATER_SHADER_WGSL.contains("dot(world_pos - camera.camera_pos.xyz, normal) >= 0.0"));
        assert!(WATER_SHADER_WGSL.contains("let fog_start = camera.fog_start_end.x;"));
        assert!(WATER_SHADER_WGSL.contains("let fog_end = camera.fog_start_end.y;"));
    }

    #[test]
    fn water_pipeline_is_alpha_blended_and_does_not_write_depth() {
        // Source pin on the water pipeline descriptor: translucent blending,
        // no depth writes (water never occludes later draws), and LessEqual
        // against the opaque depth buffer (terrain occludes water).
        let src = include_str!("pipeline.rs");
        let water_at = src
            .find("label: Some(\"water_pipeline\")")
            .expect("water pipeline exists");
        let overlay_shader_at = src
            .find("label: Some(\"overlay_shader\")")
            .expect("overlay shader follows the water pipeline");
        assert!(water_at < overlay_shader_at);
        let water_block = &src[water_at..overlay_shader_at];
        assert!(
            water_block.contains("blend: Some(wgpu::BlendState::ALPHA_BLENDING)"),
            "water must blend translucently"
        );
        assert!(
            water_block.contains("depth_write_enabled: false"),
            "water must not write depth"
        );
        assert!(water_block.contains("depth_compare: wgpu::CompareFunction::LessEqual"));
        assert!(
            water_block.contains("packed_quad_vertex_layout()"),
            "water must share the opaque PackedQuad vertex layout"
        );
    }

    #[test]
    fn water_draw_sits_in_the_sorted_translucent_stage_before_the_overlay() {
        // Source pin on main_pass stage order: the opaque chunk loop writes the
        // depth buffer first, the sorted translucent stage consumes it, and
        // the overlay lines draw last. Water is no longer gated by the opaque
        // face mask (translucent geometry inside a chunk can be visible even
        // when its outer faces are not); the frustum and absent/empty buffers
        // are still skipped.
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        let opaque_loop_at = code
            .find("for gpu_chunk in store.chunks.values()")
            .expect("opaque chunk loop exists");
        let transparent_at = code
            .find("let translucent_chunks: Vec<TranslucentChunk>")
            .expect("sorted translucent stage exists");
        let water_draw_at = code
            .find("set_pipeline(&self.water_pipeline)")
            .expect("water draw exists");
        let overlay_draw_at = code
            .find("set_pipeline(&self.overlay_pipeline)")
            .expect("overlay draw exists");
        assert!(
            opaque_loop_at < transparent_at
                && transparent_at < water_draw_at
                && water_draw_at < overlay_draw_at,
            "stage order must be opaque loop -> translucent stage -> overlay"
        );

        let water_block = &code[transparent_at..overlay_draw_at];
        assert!(water_block.contains("water_vertex_buffer"));
        assert!(water_block.contains("water_quad_count"));
        assert!(water_block.contains("frustum.intersects_aabb"));
        assert!(water_block.contains("QUAD_VERTICES"));
        assert!(
            water_block.contains("translucent_draw_order(camera_pos"),
            "the translucent stage must draw through the deterministic helper"
        );
        assert!(
            water_block.contains("continue"),
            "absent or empty water buffers must be skipped, not drawn"
        );
    }

    #[test]
    fn translucent_draw_order_is_empty_for_empty_or_opaque_only_input() {
        assert!(translucent_draw_order([0.0; 3], &[]).is_empty());
        let opaque_only = [TranslucentChunk {
            pos: ChunkPos::new(0, 0, 0),
            has_water: false,
            has_blend: false,
        }];
        assert!(
            translucent_draw_order([0.0; 3], &opaque_only).is_empty(),
            "a chunk with neither water nor blend must not enter the stage"
        );
    }

    #[test]
    fn translucent_draw_order_sorts_farthest_first_and_is_deterministic() {
        // Camera inside chunk (0,0,0): the +X distance grows per chunk, so
        // farthest-first is (2,0,0), (1,0,0), (0,0,0). Water-only and
        // blend-only chunks are both candidates.
        let camera = [8.0, 8.0, 8.0];
        let chunks = [
            TranslucentChunk {
                pos: ChunkPos::new(0, 0, 0),
                has_water: true,
                has_blend: false,
            },
            TranslucentChunk {
                pos: ChunkPos::new(2, 0, 0),
                has_water: false,
                has_blend: true,
            },
            TranslucentChunk {
                pos: ChunkPos::new(1, 0, 0),
                has_water: true,
                has_blend: true,
            },
        ];
        let expected = vec![
            ChunkPos::new(2, 0, 0),
            ChunkPos::new(1, 0, 0),
            ChunkPos::new(0, 0, 0),
        ];
        assert_eq!(translucent_draw_order(camera, &chunks), expected);
        assert_eq!(
            translucent_draw_order(camera, &chunks),
            translucent_draw_order(camera, &chunks),
            "the draw order must be stable across repeated frames"
        );
    }

    #[test]
    fn translucent_draw_order_ties_break_by_position_lexicographically() {
        // (+1,0,0) and (-1,0,0) are equidistant from the camera on the center
        // line of chunk (0,0,0). The tie-break is ascending (x, y, z), so -1
        // wins.
        let camera = [16.0, 16.0, 16.0];
        let chunks = [
            TranslucentChunk {
                pos: ChunkPos::new(1, 0, 0),
                has_water: false,
                has_blend: true,
            },
            TranslucentChunk {
                pos: ChunkPos::new(-1, 0, 0),
                has_water: false,
                has_blend: true,
            },
        ];
        assert_eq!(
            translucent_draw_order(camera, &chunks),
            vec![ChunkPos::new(-1, 0, 0), ChunkPos::new(1, 0, 0)]
        );
    }

    #[test]
    fn main_pass_still_loads_color_and_the_water_stage_never_clears() {
        let src = include_str!("pipeline.rs");
        let main_at = src
            .find("label: Some(\"main_pass\")")
            .expect("main pass exists");
        let ui_at = src
            .find("label: Some(\"ui_pass\")")
            .expect("ui pass exists");
        let main_block = &src[main_at..ui_at];
        assert!(
            main_block.contains("load: wgpu::LoadOp::Load,"),
            "the world pass must keep loading the sky pass output"
        );
        assert!(
            !main_block.contains("LoadOp::Clear(sky.clear_color)"),
            "no stage inside main_pass may clear the color target"
        );
    }

    #[test]
    fn sky_pass_is_first_and_world_pass_loads_its_color() {
        // Static source pin on render_frame's pass order. The sky pass clears
        // the target and must run before the world pass; the world pass then
        // Loads (never Clears) color so the sky survives behind terrain. The
        // sky pass is unconditional: no guard may sit between the encoder and
        // the pass that clears the target.
        let src = include_str!("pipeline.rs");
        let encoder_at = src
            .find("label: Some(\"frame_encoder\")")
            .expect("encoder exists");
        let sky_at = src
            .find("label: Some(\"sky_pass\")")
            .expect("sky pass exists");
        let main_at = src
            .find("label: Some(\"main_pass\")")
            .expect("main pass exists");
        assert!(
            encoder_at < sky_at && sky_at < main_at,
            "pass order must be encoder -> sky_pass -> main_pass"
        );

        let before_sky = &src[encoder_at..sky_at];
        assert!(
            !before_sky.contains("return") && !before_sky.contains("if "),
            "the sky pass must be unconditional (it owns the color clear)"
        );

        let sky_block = &src[sky_at..main_at];
        assert!(
            sky_block.contains("load: wgpu::LoadOp::Clear(sky.clear_color)"),
            "the sky pass must clear the color target"
        );
        assert!(
            sky_block.contains("depth_stencil_attachment: None"),
            "the sky pass is color-only"
        );
        assert!(sky_block.contains("set_pipeline(&self.sky_pipeline)"));
        assert!(
            sky_block.contains("draw(0..self.sky_vertex_count, 0..1)"),
            "the sky pass must draw the static billboard buffer"
        );

        let main_block = &src[main_at..src.len().min(main_at + 700)];
        assert!(
            main_block.contains("load: wgpu::LoadOp::Load,"),
            "the world pass must load the sky pass output"
        );
        assert!(
            !main_block.contains("LoadOp::Clear(sky.clear_color)"),
            "the world pass must not clear the color the sky pass wrote"
        );
    }

    #[test]
    fn mob_draw_sits_between_the_opaque_loop_and_the_cross_draw() {
        // Source pin on main_pass stage order: opaque chunks -> mobs -> cross
        // -> translucent. Terrain depth must occlude mobs, and the opaque mob
        // depth write must occlude the crossed plants drawn after it (D136).
        // Slice off the test module so the literals below cannot satisfy
        // their own pin.
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        let opaque_loop_at = code
            .find("for gpu_chunk in store.chunks.values()")
            .expect("opaque chunk loop exists");
        let mob_draw_at = code
            .find("set_pipeline(&self.mob_pipeline)")
            .expect("mob draw exists");
        let cross_draw_at = code
            .find("// Crossed-plant stage:")
            .expect("cross draw exists");
        let water_draw_at = code
            .find("set_pipeline(&self.water_pipeline)")
            .expect("water draw exists");
        assert!(
            opaque_loop_at < mob_draw_at
                && mob_draw_at < cross_draw_at
                && cross_draw_at < water_draw_at,
            "stage order must be opaque loop -> mob draw -> cross draw -> water"
        );

        let mob_block = &code[mob_draw_at..cross_draw_at];
        assert!(mob_block.contains("mob_vertex_buffer"));
        assert!(mob_block.contains("camera_bind_group"));
        assert!(
            mob_block.contains("rpass.draw(0..mob_vertices.len()"),
            "one draw call must cover the whole mob batch"
        );
        assert!(
            !mob_block.contains("for ") && !mob_block.contains(".iter()"),
            "the mob stage must not loop per mob"
        );
    }

    #[test]
    fn voxel_fragment_discards_cutout_alpha() {
        // Cutout is an alpha-test state of the opaque draw, not a second
        // pipeline: the fragment stage must discard sub-half samples so
        // leaves and wheat blades reveal what is behind them.
        assert!(
            VOXEL_SHADER_WGSL.contains("if tex_color.a < 0.5 {"),
            "the voxel fragment stage must alpha-test at 0.5"
        );
        assert!(
            VOXEL_SHADER_WGSL.contains("discard;"),
            "a sub-half alpha pixel must be discarded, not blended"
        );
    }

    #[test]
    fn voxel_vertex_branch_places_cross_quads_on_the_inset_diagonal() {
        // face_dir 6/7 are plant planes: inset diagonal, full height, UV 0..1,
        // no analytic backface cull, and sun factor 1.0.
        assert!(VOXEL_SHADER_WGSL.contains("let is_cross = face_dir >= 6u;"));
        assert!(
            VOXEL_SHADER_WGSL.contains("let inset = 0.146;"),
            "plants use the vanilla 0.146 inset"
        );
        assert!(VOXEL_SHADER_WGSL.contains("if face_dir == 7u {"));
        assert!(VOXEL_SHADER_WGSL.contains("uv = vec2<f32>(u_bit, v_bit);"));
        assert!(
            VOXEL_SHADER_WGSL.contains("if !is_cross {"),
            "the planar backface cull must be skipped for crossed plants"
        );
        assert!(
            VOXEL_SHADER_WGSL.contains("select(face_sun_factor(face_dir), 1.0, is_cross)"),
            "cross planes are unshaded by face direction"
        );
    }

    #[test]
    fn blend_shader_samples_alpha_and_shares_the_voxel_decode() {
        // Blend samples the block array (unlike procedural water), returns the
        // sampled alpha, and carries the same cross branch as the voxel shader
        // so the decode can never drift.
        assert!(BLEND_SHADER_WGSL.contains("textureSample(block_tex"));
        assert!(
            BLEND_SHADER_WGSL.contains("return vec4<f32>(final_rgb, tex_color.a);"),
            "blend must return the sampled alpha"
        );
        assert!(BLEND_SHADER_WGSL.contains("let is_cross = face_dir >= 6u;"));
        assert!(BLEND_SHADER_WGSL.contains("let day_factor = camera.fog_start_end.z;"));
        assert!(
            !BLEND_SHADER_WGSL.contains("discard;"),
            "blend is not cutout: glass alpha must survive to the blender"
        );
    }

    #[test]
    fn blend_pipeline_is_alpha_blended_and_does_not_write_depth() {
        // The blend pipeline is the water descriptor shape: translucent,
        // no depth write, LessEqual against opaque depth, no hardware culling,
        // and the shared PackedQuad vertex layout.
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        let blend_at = code
            .find("let blend_shader = ctx")
            .expect("blend pipeline exists");
        let overlay_shader_at = code
            .find("label: Some(\"overlay_shader\")")
            .expect("overlay shader follows the blend pipeline");
        assert!(blend_at < overlay_shader_at);
        let blend_block = &code[blend_at..overlay_shader_at];
        assert!(blend_block.contains("BLEND_SHADER_WGSL"));
        assert!(blend_block.contains("label: Some(\"blend_pipeline\")"));
        assert!(blend_block.contains("blend: Some(wgpu::BlendState::ALPHA_BLENDING)"));
        assert!(blend_block.contains("depth_write_enabled: false"));
        assert!(blend_block.contains("depth_compare: wgpu::CompareFunction::LessEqual"));
        assert!(blend_block.contains("cull_mode: None"));
        assert!(
            blend_block.contains("packed_quad_vertex_layout()"),
            "blend must share the PackedQuad vertex layout"
        );
    }

    #[test]
    fn main_pass_draws_cross_before_sorted_translucent_before_overlay() {
        // Source pin on main_pass stage order: cross draw -> deterministic
        // translucent loop -> overlay. Cross must precede translucency so glass
        // never overdraws a plant in front of it; the translucent loop must go
        // through the pure ordering helper rather than raw map iteration.
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        let cross_at = code
            .find("// Crossed-plant stage:")
            .expect("cross draw exists");
        let transparent_at = code
            .find("let translucent_chunks: Vec<TranslucentChunk>")
            .expect("sorted translucent draw exists");
        let overlay_at = code
            .find("set_pipeline(&self.overlay_pipeline)")
            .expect("overlay draw exists");
        assert!(
            cross_at < transparent_at && transparent_at < overlay_at,
            "stage order must be cross -> sorted translucent -> overlay"
        );

        let cross_block = &code[cross_at..transparent_at];
        assert!(cross_block.contains("cross_quad_count"));
        assert!(cross_block.contains("set_pipeline(&self.voxel_pipeline)"));
        assert!(cross_block.contains("frustum.intersects_aabb"));
        assert!(
            !cross_block.contains("visible_face_mask"),
            "the opaque face mask must not gate the cross stage"
        );

        let transparent_block = &code[transparent_at..overlay_at];
        assert!(transparent_block.contains("water_vertex_buffer"));
        assert!(transparent_block.contains("blend_vertex_buffer"));
        assert!(transparent_block.contains("translucent_draw_order(camera_pos"));
        assert!(transparent_block.contains("set_pipeline(&self.water_pipeline)"));
        assert!(transparent_block.contains("set_pipeline(&self.blend_pipeline)"));
    }

    #[test]
    fn mob_draw_skips_an_empty_batch() {
        // The overlay precedent: no mob buffer is created for an empty scene,
        // and the draw is guarded on `Some(buffer)`, so an empty batch records
        // nothing at all (no pipeline/bind-group churn, no zero-vertex draw).
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];
        assert!(
            code.contains("if mob_vertices.is_empty()"),
            "an empty batch must skip buffer creation"
        );
        let guard_at = code
            .find("if let Some(mob_vertex_buffer) = mob_vertex_buffer.as_ref()")
            .expect("the mob draw is guarded on the optional buffer");
        let draw_at = code
            .find("rpass.draw(0..mob_vertices.len()")
            .expect("mob draw exists");
        assert!(guard_at < draw_at, "the draw must sit inside the guard");
        let guard_block = &code[guard_at..draw_at];
        assert!(guard_block.contains("set_pipeline(&self.mob_pipeline)"));
        assert!(guard_block.contains("mob_vertex_buffer.slice(..)"));
    }

    #[test]
    fn write_block_layer_targets_the_retained_texture_array() {
        let src = include_str!("pipeline.rs");
        let tests_at = src.find("#[cfg(test)]").expect("tests module exists");
        let production = &src[..tests_at];
        let at = production
            .find("pub fn write_block_layer(")
            .expect("write_block_layer exists");
        let body = &production[at..];
        let body = &body[..body.find("\n    }\n").expect("function body ends") + 6];

        assert!(
            body.contains("self.block_array_spec")
                && body.contains(".upload_layer(&self.block_texture, queue, layer, rgba)"),
            "single-layer uploads must write into the retained texture array"
        );
        assert!(
            !body.contains("create_texture"),
            "live uploads must never recreate the texture, view, or bind group"
        );
    }

    #[test]
    fn block_texture_view_and_sampler_are_exposed_for_ui_icons() {
        // Source pin: the UI icon pipeline samples the same texture array the
        // world uses, created from the host-supplied spec. The texture itself
        // stays the retained upload target, so pack changes re-upload contents
        // without recreating the view/sampler.
        let src = include_str!("pipeline.rs");
        assert!(src.contains("block_array_spec: TextureArraySpec"));
        assert!(src.contains("pub block_texture_view: wgpu::TextureView"));
        assert!(src.contains("pub block_texture_sampler: wgpu::Sampler"));
        assert!(src.contains("block_texture_view: tex_view,"));
        assert!(src.contains("block_texture_sampler: sampler,"));

        let new_at = src.find("pub fn new(").expect("VoxelRenderer::new exists");
        let constructor_end = src[new_at..]
            .find("\n    pub fn write_block_layers")
            .map(|off| new_at + off)
            .expect("the constructor body ends before write_block_layers");
        let new_block = &src[new_at..constructor_end];
        assert!(new_block.contains("block_array_spec: TextureArraySpec,"));
        assert!(new_block.contains("sky_geometry: SkyGeometry,"));
        assert!(new_block.contains("block_array_spec.create_texture(&ctx.device)"));
        assert!(new_block.contains("block_array_spec.create_view(&block_texture)"));
        // The sampler descriptor is unchanged from the game-side factory.
        assert!(new_block.contains("label: Some(\"block_sampler\")"));
        assert!(new_block.contains("address_mode_u: wgpu::AddressMode::Repeat"));
        assert!(new_block.contains("address_mode_v: wgpu::AddressMode::Repeat"));
        assert!(new_block.contains("address_mode_w: wgpu::AddressMode::Repeat"));
        assert!(new_block.contains("mag_filter: wgpu::FilterMode::Nearest"));
        assert!(new_block.contains("min_filter: wgpu::FilterMode::Nearest"));
        assert!(new_block.contains("mipmap_filter: wgpu::FilterMode::Linear"));
        assert!(
            !new_block.contains("upload_layers"),
            "the host's write_block_layers right after `new` is the one startup upload"
        );

        let write_at = src
            .find("pub fn write_block_layers")
            .expect("write_block_layers exists");
        assert!(
            src[write_at..].contains("self.block_array_spec")
                && src[write_at..].contains(".upload_layers(&self.block_texture, queue, layers)"),
            "pack re-uploads must write into the same retained texture"
        );
        assert!(
            src[write_at..].contains("self.block_array_spec.matches_shape(layers)"),
            "the host-supplied spec is the shape guard"
        );
    }

    #[test]
    fn overlay_split_partitions_world_and_hud_vertices_and_respects_show_flag() {
        let hotbar = synthetic_hotbar_rects();
        let target = Some(IVec3::new(1, 2, 3));
        let cage = Some((IVec3::new(-1, 0, -1), IVec3::new(1, 2, 1)));

        let world = build_world_overlay_vertices(&Mat4::IDENTITY, target, cage, true);
        let hud = build_hud_overlay_vertices(1.77, &hotbar, 2, true);
        let combined = build_overlay_line_vertices(
            &Mat4::IDENTITY,
            1.77,
            target,
            cage,
            &hotbar,
            2,
            true,
        );

        assert_eq!(world.len(), 24 + 24);
        assert_eq!(hud.len(), 4 + 72);
        assert_eq!(combined.len(), world.len() + hud.len());

        let all_combined: Vec<_> = world.iter().chain(hud.iter()).collect();
        for (a, b) in combined.iter().zip(all_combined) {
            assert_eq!(a.clip_pos, b.clip_pos);
            assert_eq!(a.color, b.color);
        }

        assert!(build_world_overlay_vertices(&Mat4::IDENTITY, target, cage, false).is_empty());
        assert!(build_hud_overlay_vertices(1.77, &hotbar, 2, false).is_empty());
        assert!(build_overlay_line_vertices(&Mat4::IDENTITY, 1.77, target, cage, &hotbar, 2, false).is_empty());
    }

    #[test]
    fn effective_fog_with_toggle_disables_air_fog_and_preserves_underwater() {
        let palette_fog = [0.53, 0.76, 0.96, 1.0];

        let enabled = effective_fog_with_toggle(false, true, palette_fog, 300.0, 512.0, 0.75);
        assert_eq!(
            enabled,
            effective_fog(false, palette_fog, 300.0, 512.0, 0.75)
        );

        let disabled = effective_fog_with_toggle(false, false, palette_fog, 300.0, 512.0, 0.75);
        assert_eq!(disabled.0, palette_fog);
        assert!(
            disabled.1 >= 1.0e8 && disabled.2 > disabled.1,
            "disabled air fog must push fog_start >= 1e8, got ({}, {})",
            disabled.1,
            disabled.2
        );

        let underwater_disabled =
            effective_fog_with_toggle(true, false, palette_fog, 300.0, 512.0, 0.75);
        assert_eq!(
            underwater_disabled,
            (
                UNDERWATER_FOG_COLOR,
                UNDERWATER_FOG_START,
                UNDERWATER_FOG_END
            )
        );
    }

    #[test]
    fn world_shaders_decode_smooth_lighting_flag_and_validate_with_naga() {
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );

        for (name, shader) in [
            ("VOXEL_SHADER_WGSL", VOXEL_SHADER_WGSL),
            ("WATER_SHADER_WGSL", WATER_SHADER_WGSL),
            ("BLEND_SHADER_WGSL", BLEND_SHADER_WGSL),
        ] {
            assert!(
                shader.contains("camera.fog_start_end.w"),
                "{name} must decode world flags from camera.fog_start_end.w"
            );
            assert!(
                shader.contains("smooth_lighting"),
                "{name} must compute smooth_lighting toggle"
            );
            assert!(
                shader.contains("select(1.0, 0.45 + (f32(ao_val) / 3.0) * 0.55, smooth_lighting)"),
                "{name} must bypass AO when smooth_lighting is false"
            );

            let module = wgpu::naga::front::wgsl::parse_str(shader)
                .unwrap_or_else(|err| panic!("{name} failed parse: {}", err.emit_to_string(shader)));
            validator
                .validate(&module)
                .unwrap_or_else(|err| panic!("{name} failed naga validation: {err:?}"));
        }

        let overlay_mod = wgpu::naga::front::wgsl::parse_str(OVERLAY_SHADER_WGSL)
            .expect("OVERLAY_SHADER_WGSL parses");
        validator
            .validate(&overlay_mod)
            .expect("OVERLAY_SHADER_WGSL validates");

        assert!(
            WATER_SHADER_WGSL.contains("dpdx(in.world_pos.xz)")
                && WATER_SHADER_WGSL.contains("dpdy(in.world_pos.xz)"),
            "WATER_SHADER_WGSL must compute pixel footprint in uniform control flow for wave & specular AA"
        );
    }

    #[test]
    fn renderer_wires_offscreen_scene_targets_post_chain_and_native_hud() {
        let src = include_str!("pipeline.rs");
        let code = &src[..src.find("#[cfg(test)]").expect("test module marker")];

        assert!(code.contains("pub fn graphics_config(&self) -> GraphicsConfig"));
        assert!(code.contains("pub fn apply_graphics_config(&mut self, ctx: &RenderContext, next: GraphicsConfig)"));
        assert!(code.contains("pub fn resize(&mut self, ctx: &RenderContext, width: u32, height: u32)"));
        assert!(code.contains("camera.with_effective_z_far(render_distance)"));
        assert!(code.contains("pack_world_flags("));
        assert!(code.contains("effective_fog_with_toggle("));
        assert!(code.contains("world_sampler"));
        assert!(code.contains("hud_overlay_pipeline"));
        assert!(code.contains("encode_post_passes("));
        assert!(code.contains("label: Some(\"hud_overlay_pass\")"));

        let main_at = code.find("label: Some(\"main_pass\")").expect("main_pass");
        let post_at = code.find("encode_post_passes(").expect("encode_post_passes");
        let hud_at = code.find("label: Some(\"hud_overlay_pass\")").expect("hud_overlay_pass");
        let ui_at = code.find("label: Some(\"ui_pass\")").expect("ui_pass");
        assert!(
            main_at < post_at && post_at < hud_at && hud_at < ui_at,
            "order must be main_pass -> encode_post_passes -> hud_overlay_pass -> ui_pass"
        );
    }
}
