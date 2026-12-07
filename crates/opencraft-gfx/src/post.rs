//! Offscreen scene render targets and WGSL post-processing pipeline.
//!
//! Renders the 3D world into scaled offscreen targets (`Rgba16Float` when HDR
//! is enabled, `Rgba8UnormSrgb` otherwise, with optional 4x MSAA), then runs a
//! modular fullscreen post-processing chain:
//!
//! `Bloom (HDR only) -> Tonemap & Grade -> Spatial Upscale (FSR 1.0 EASU / Bilinear) -> FXAA 3.11 -> FSR 1.0 RCAS`
//!
//! # Color-Space Pairing
//! - World passes write linear values into `scene_color` (`Rgba16Float` or
//!   `Rgba8UnormSrgb`, where hardware encodes sRGB on store and linearizes on
//!   sample).
//! - `TONEMAP_GRADE_WGSL` operates in linear space and writes linear values to
//!   `ldr_scene` (`Rgba8UnormSrgb`), or directly to `swapchain_view` when no
//!   downstream passes are active.
//! - `ldr_scene`, `native_temp_a`, and `native_temp_b` are allocated as
//!   `Rgba8UnormSrgb` with `view_formats: &[TextureFormat::Rgba8Unorm]` so both
//!   `srgb_view` (linear sampling/writing) and `unorm_view` (perceptual
//!   gamma-encoded sampling/writing) are valid without format/view mismatches.
//! - `UPSCALE_EASU_WGSL`, `FXAA_WGSL`, and `RCAS_WGSL` read `unorm_view` so
//!   luma/edge/contrast math runs in perceptual gamma space. Intermediates write
//!   into `unorm_view` (`Rgba8Unorm`), while final swapchain writes convert
//!   perceptual -> linear (`srgb_to_linear`) when the swapchain format is `*Srgb`.
//! - `UPSCALE_BILINEAR_WGSL` reads `ldr_scene.srgb_view` so hardware bilinear
//!   filtering runs in linear space and writes to `native_temp_a.srgb_view` or
//!   directly to `swapchain_view`.

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::config::{
    scaled_dimensions, BloomQuality, GraphicsConfig, TonemapMode, UpscalingMode, VignetteQuality,
};
use crate::context::{RenderContext, DEPTH_FORMAT};

/// Maximum mip count in the bloom downsample/upsample chain.
pub const MAX_BLOOM_MIPS: usize = 5;

/// Worst-case post-processing pass count per frame (used to size dynamic uniform slots).
/// 1 prefilter + 4 downsample + 4 upsample + 1 tonemap + 1 upscale + 1 fxaa + 1 rcas = 13.
const MAX_POST_PASS_SLOTS: usize = 13;

/// Per-pass uniform block uploaded for every fullscreen post-processing pass.
///
/// Size is 80 bytes (a multiple of 16 bytes for WebGPU uniform buffer alignment).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct PostUniform {
    /// `(1.0 / src_w, 1.0 / src_h, src_w, src_h)`.
    pub src_size_inv: [f32; 4],
    /// `(1.0 / dst_w, 1.0 / dst_h, dst_w, dst_h)`.
    pub dst_size_inv: [f32; 4],
    /// `(threshold, soft_knee, bloom_intensity, filter_radius)`.
    pub bloom_params: [f32; 4],
    /// `(tonemap_mode, gamma, vignette_strength, sharpness)`.
    pub grade_params: [f32; 4],
    /// `(bloom_active, target_is_srgb, unused, unused)`.
    pub flags: [f32; 4],
}

impl PostUniform {
    fn for_pass(
        src: (u32, u32),
        dst: (u32, u32),
        cfg: &GraphicsConfig,
        bloom_active: bool,
        target_is_srgb: bool,
    ) -> Self {
        let cfg = cfg.clamped();
        let src_w = src.0.max(1) as f32;
        let src_h = src.1.max(1) as f32;
        let dst_w = dst.0.max(1) as f32;
        let dst_h = dst.1.max(1) as f32;

        let bloom_intensity = if cfg.hdr {
            match cfg.bloom {
                BloomQuality::Off => 0.0,
                BloomQuality::Low => 0.05,
                BloomQuality::Medium => 0.07,
                BloomQuality::High => 0.09,
            }
        } else {
            0.0
        };

        let tonemap_mode = if cfg.hdr {
            match cfg.tonemap {
                TonemapMode::None => 0.0,
                TonemapMode::Reinhard => 1.0,
                TonemapMode::Aces => 2.0,
                TonemapMode::Agx => 3.0,
            }
        } else {
            0.0
        };

        let vignette_strength = match cfg.vignette {
            VignetteQuality::Off => 0.0,
            VignetteQuality::Low => 0.25,
            VignetteQuality::Medium => 0.45,
        };

        Self {
            src_size_inv: [1.0 / src_w, 1.0 / src_h, src_w, src_h],
            dst_size_inv: [1.0 / dst_w, 1.0 / dst_h, dst_w, dst_h],
            bloom_params: [0.95, 0.45, bloom_intensity, 1.0],
            grade_params: [tonemap_mode, cfg.gamma, vignette_strength, cfg.sharpness],
            flags: [
                if bloom_active { 1.0 } else { 0.0 },
                if target_is_srgb { 1.0 } else { 0.0 },
                0.0,
                0.0,
            ],
        }
    }
}

/// Active post-processing pass plan derived from [`GraphicsConfig`] and target dimensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PostPassPlan {
    pub needs_bloom: bool,
    pub bloom_mip_count: usize,
    pub needs_upscale: bool,
    pub use_fsr1_easu: bool,
    pub needs_fxaa: bool,
    pub needs_rcas: bool,
    pub tonemap_direct_to_swapchain: bool,
}

/// Computes the half-res-starting mip dimensions for the bloom pyramid, clamping all axes to `>= 1`.
pub fn compute_bloom_mips(scaled_w: u32, scaled_h: u32, max_mips: usize) -> Vec<(u32, u32)> {
    if max_mips == 0 {
        return Vec::new();
    }
    let mut mips = Vec::with_capacity(max_mips);
    let mut w = (scaled_w / 2).max(1);
    let mut h = (scaled_h / 2).max(1);
    for _ in 0..max_mips {
        mips.push((w, h));
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    mips
}

/// Resolves which post-processing passes run and where the final pass writes.
pub fn plan_post_passes(
    cfg: &GraphicsConfig,
    scaled: (u32, u32),
    surface: (u32, u32),
) -> PostPassPlan {
    let cfg = cfg.clamped();
    let scaled = (scaled.0.max(1), scaled.1.max(1));
    let surface = (surface.0.max(1), surface.1.max(1));

    let bloom_mip_count = if cfg.hdr {
        match cfg.bloom {
            BloomQuality::Off => 0,
            BloomQuality::Low => 3,
            BloomQuality::Medium => 4,
            BloomQuality::High => 5,
        }
    } else {
        0
    };
    let needs_bloom = bloom_mip_count > 0;
    let needs_upscale = scaled != surface;
    let is_subnative = scaled.0 <= surface.0 && scaled.1 <= surface.1 && scaled != surface;
    let use_fsr1_easu = needs_upscale && cfg.upscaling == UpscalingMode::Fsr1 && is_subnative;
    let needs_fxaa = cfg.fxaa_enabled();
    let needs_rcas = cfg.sharpness > 0.0;
    let tonemap_direct_to_swapchain = !(needs_upscale || needs_fxaa || needs_rcas);

    PostPassPlan {
        needs_bloom,
        bloom_mip_count,
        needs_upscale,
        use_fsr1_easu,
        needs_fxaa,
        needs_rcas,
        tonemap_direct_to_swapchain,
    }
}

/// One `Rgba16Float` bloom mip texture and its render/sample view.
pub struct BloomMip {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub size: (u32, u32),
}

/// An `Rgba8UnormSrgb` texture exposing both sRGB and linear-unorm views for perceptual post passes.
pub struct DualViewTarget {
    pub texture: wgpu::Texture,
    pub srgb_view: wgpu::TextureView,
    pub unorm_view: wgpu::TextureView,
    pub size: (u32, u32),
}

impl DualViewTarget {
    fn new(device: &wgpu::Device, label: &str, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[wgpu::TextureFormat::Rgba8Unorm],
        });
        let srgb_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some(&format!("{label}_srgb_view")),
            format: Some(wgpu::TextureFormat::Rgba8UnormSrgb),
            ..Default::default()
        });
        let unorm_view = texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some(&format!("{label}_unorm_view")),
            format: Some(wgpu::TextureFormat::Rgba8Unorm),
            ..Default::default()
        });
        Self {
            texture,
            srgb_view,
            unorm_view,
            size: (w, h),
        }
    }
}

/// Offscreen world, depth, bloom, and intermediate post-processing targets.
pub struct SceneTargets {
    pub scene_color: wgpu::Texture,
    pub scene_color_view: wgpu::TextureView,
    pub msaa_color: Option<wgpu::Texture>,
    pub msaa_color_view: Option<wgpu::TextureView>,
    pub scaled_depth: wgpu::Texture,
    pub scaled_depth_view: wgpu::TextureView,
    pub ldr_scene: DualViewTarget,
    pub native_temp_a: DualViewTarget,
    pub native_temp_b: Option<DualViewTarget>,
    pub bloom_mips: Vec<BloomMip>,
    scaled_size: (u32, u32),
    surface_size: (u32, u32),
    scene_format: wgpu::TextureFormat,
    sample_count: u32,
    hdr: bool,
}

impl SceneTargets {
    /// Allocates offscreen world, MSAA, depth, bloom, and post-processing targets for `cfg`.
    pub fn new(
        device: &wgpu::Device,
        cfg: &GraphicsConfig,
        surface_w: u32,
        surface_h: u32,
    ) -> Self {
        let cfg = cfg.clamped();
        let surface_w = surface_w.max(1);
        let surface_h = surface_h.max(1);
        let (scaled_w, scaled_h) = scaled_dimensions(surface_w, surface_h, cfg.render_scale);
        let scene_format = cfg.scene_format();
        let sample_count = cfg.sample_count();

        let scene_color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene_color"),
            size: wgpu::Extent3d {
                width: scaled_w,
                height: scaled_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: scene_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let scene_color_view = scene_color.create_view(&wgpu::TextureViewDescriptor::default());

        let (msaa_color, msaa_color_view) = if sample_count > 1 {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("scene_msaa_color"),
                size: wgpu::Extent3d {
                    width: scaled_w,
                    height: scaled_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format: scene_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (Some(tex), Some(view))
        } else {
            (None, None)
        };

        let scaled_depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scaled_depth"),
            size: wgpu::Extent3d {
                width: scaled_w,
                height: scaled_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let scaled_depth_view = scaled_depth.create_view(&wgpu::TextureViewDescriptor::default());

        // Allocated unconditionally so UniformOnly transitions (e.g. toggling FXAA/RCAS)
        // never require rebuilding SceneTargets.
        let ldr_scene = DualViewTarget::new(device, "ldr_scene", scaled_w, scaled_h);
        let native_temp_a = DualViewTarget::new(device, "native_temp_a", surface_w, surface_h);
        let native_temp_b = if (scaled_w, scaled_h) != (surface_w, surface_h) {
            Some(DualViewTarget::new(
                device,
                "native_temp_b",
                surface_w,
                surface_h,
            ))
        } else {
            None
        };

        let bloom_mips = if cfg.hdr {
            compute_bloom_mips(scaled_w, scaled_h, MAX_BLOOM_MIPS)
                .into_iter()
                .enumerate()
                .map(|(i, (w, h))| {
                    let texture = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(&format!("bloom_mip_{i}")),
                        size: wgpu::Extent3d {
                            width: w,
                            height: h,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba16Float,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    });
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    BloomMip {
                        texture,
                        view,
                        size: (w, h),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        Self {
            scene_color,
            scene_color_view,
            msaa_color,
            msaa_color_view,
            scaled_depth,
            scaled_depth_view,
            ldr_scene,
            native_temp_a,
            native_temp_b,
            bloom_mips,
            scaled_size: (scaled_w, scaled_h),
            surface_size: (surface_w, surface_h),
            scene_format,
            sample_count,
            hdr: cfg.hdr,
        }
    }

    /// Returns `(color_view, resolve_target)` for the world render pass.
    ///
    /// When 4x MSAA is enabled, `color_view` is the 4-sample target and
    /// `resolve_target` resolves into the 1-sample `scene_color_view`.
    pub fn world_color_attachment_views(&self) -> (&wgpu::TextureView, Option<&wgpu::TextureView>) {
        match self.msaa_color_view.as_ref() {
            Some(msaa_view) => (msaa_view, Some(&self.scene_color_view)),
            None => (&self.scene_color_view, None),
        }
    }

    /// Depth attachment view matching `scaled_size()` and `sample_count()`.
    pub fn scaled_depth_view(&self) -> &wgpu::TextureView {
        &self.scaled_depth_view
    }

    /// Resolved 1-sample scene color view sampled by bloom and tonemapping.
    pub fn scene_color_view(&self) -> &wgpu::TextureView {
        &self.scene_color_view
    }

    /// Resolved 1-sample scene color texture (used for opaque color snapshots).
    pub fn scene_color_texture(&self) -> &wgpu::Texture {
        &self.scene_color
    }

    /// Scaled depth texture (1x or 4x MSAA) for depth resolve passes.
    pub fn scaled_depth_texture(&self) -> &wgpu::Texture {
        &self.scaled_depth
    }

    /// Internal scaled render dimensions `(scaled_w, scaled_h)` (always `>= 1`).
    pub fn scaled_size(&self) -> (u32, u32) {
        self.scaled_size
    }

    /// Native surface dimensions `(surface_w, surface_h)` (always `>= 1`).
    pub fn surface_size(&self) -> (u32, u32) {
        self.surface_size
    }

    /// Color format of `scene_color` and `msaa_color`.
    pub fn scene_format(&self) -> wgpu::TextureFormat {
        self.scene_format
    }

    /// MSAA sample count (`1` or `4`) of the world color/depth attachments.
    pub fn sample_count(&self) -> u32 {
        self.sample_count
    }

    /// Whether `scene_color` and `bloom_mips` were allocated for HDR.
    pub fn is_hdr(&self) -> bool {
        self.hdr
    }

    /// Bloom mip pyramid (5 entries when HDR is active, empty when LDR).
    pub fn bloom_mips(&self) -> &[BloomMip] {
        &self.bloom_mips
    }
}

struct PostBindGroups {
    scene_tonemap_bg: wgpu::BindGroup,
    scene_bloom_prefilter_bg: wgpu::BindGroup,
    bloom_mip_bgs: Vec<wgpu::BindGroup>,
    ldr_srgb_bg: wgpu::BindGroup,
    ldr_unorm_bg: wgpu::BindGroup,
    temp_a_unorm_bg: wgpu::BindGroup,
    temp_b_unorm_bg: Option<wgpu::BindGroup>,
}

/// Compiles and dispatches the fullscreen WGSL post-processing pipelines.
pub struct PostProcessor {
    swapchain_format: wgpu::TextureFormat,
    linear_sampler: wgpu::Sampler,
    single_tex_bgl: wgpu::BindGroupLayout,
    dual_tex_bgl: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    slot_stride: u32,
    _fallback_bloom_tex: wgpu::Texture,
    fallback_bloom_view: wgpu::TextureView,
    bloom_prefilter_pipeline: wgpu::RenderPipeline,
    bloom_downsample_pipeline: wgpu::RenderPipeline,
    bloom_upsample_pipeline: wgpu::RenderPipeline,
    tonemap_to_ldr_pipeline: wgpu::RenderPipeline,
    tonemap_to_swapchain_pipeline: wgpu::RenderPipeline,
    easu_to_temp_pipeline: wgpu::RenderPipeline,
    easu_to_swapchain_pipeline: wgpu::RenderPipeline,
    bilinear_to_temp_pipeline: wgpu::RenderPipeline,
    bilinear_to_swapchain_pipeline: wgpu::RenderPipeline,
    fxaa_to_temp_pipeline: wgpu::RenderPipeline,
    fxaa_to_swapchain_pipeline: wgpu::RenderPipeline,
    rcas_to_swapchain_pipeline: wgpu::RenderPipeline,
    bind_groups: PostBindGroups,
}

fn uniform_slot_stride(device: &wgpu::Device) -> u32 {
    let align = device.limits().min_uniform_buffer_offset_alignment.max(16);
    let size = std::mem::size_of::<PostUniform>() as u32;
    size.div_ceil(align) * align
}

fn create_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader_source: &str,
    target_format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(&format!("{label}_shader")),
        source: wgpu::ShaderSource::Wgsl(shader_source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: "vs_main",
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: "fs_main",
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
    })
}

fn create_single_tex_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    label: &str,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn build_target_bind_groups(
    device: &wgpu::Device,
    single_tex_bgl: &wgpu::BindGroupLayout,
    dual_tex_bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    fallback_bloom_view: &wgpu::TextureView,
    targets: &SceneTargets,
) -> PostBindGroups {
    let bloom_base_view = targets
        .bloom_mips
        .first()
        .map(|m| &m.view)
        .unwrap_or(fallback_bloom_view);

    let scene_tonemap_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("post_scene_tonemap_bg"),
        layout: dual_tex_bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&targets.scene_color_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(bloom_base_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });

    let scene_bloom_prefilter_bg = create_single_tex_bind_group(
        device,
        single_tex_bgl,
        "post_bloom_prefilter_bg",
        &targets.scene_color_view,
        sampler,
    );

    let bloom_mip_bgs = targets
        .bloom_mips
        .iter()
        .enumerate()
        .map(|(i, mip)| {
            create_single_tex_bind_group(
                device,
                single_tex_bgl,
                &format!("post_bloom_mip_{i}_bg"),
                &mip.view,
                sampler,
            )
        })
        .collect();

    let ldr_srgb_bg = create_single_tex_bind_group(
        device,
        single_tex_bgl,
        "post_ldr_srgb_bg",
        &targets.ldr_scene.srgb_view,
        sampler,
    );
    let ldr_unorm_bg = create_single_tex_bind_group(
        device,
        single_tex_bgl,
        "post_ldr_unorm_bg",
        &targets.ldr_scene.unorm_view,
        sampler,
    );
    let temp_a_unorm_bg = create_single_tex_bind_group(
        device,
        single_tex_bgl,
        "post_temp_a_unorm_bg",
        &targets.native_temp_a.unorm_view,
        sampler,
    );
    let temp_b_unorm_bg = targets.native_temp_b.as_ref().map(|temp_b| {
        create_single_tex_bind_group(
            device,
            single_tex_bgl,
            "post_temp_b_unorm_bg",
            &temp_b.unorm_view,
            sampler,
        )
    });

    PostBindGroups {
        scene_tonemap_bg,
        scene_bloom_prefilter_bg,
        bloom_mip_bgs,
        ldr_srgb_bg,
        ldr_unorm_bg,
        temp_a_unorm_bg,
        temp_b_unorm_bg,
    }
}

struct PlannedDraw<'a> {
    label: &'static str,
    pipeline: &'a wgpu::RenderPipeline,
    tex_bg: &'a wgpu::BindGroup,
    target_view: &'a wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    dynamic_offset: u32,
}

fn push_uniform_slot(
    staging: &mut [u8],
    slot_stride: u32,
    slot_index: &mut usize,
    uniform: &PostUniform,
) -> u32 {
    let offset = (*slot_index as u32) * slot_stride;
    let start = offset as usize;
    let bytes = bytemuck::bytes_of(uniform);
    if start + bytes.len() <= staging.len() {
        staging[start..start + bytes.len()].copy_from_slice(bytes);
    }
    *slot_index += 1;
    offset
}

fn record_fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    uniform_bg: &wgpu::BindGroup,
    draw: PlannedDraw<'_>,
) {
    let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(draw.label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: draw.target_view,
            resolve_target: None,
            ops: wgpu::Operations {
                load: draw.load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
    });
    rpass.set_pipeline(draw.pipeline);
    rpass.set_bind_group(0, uniform_bg, &[draw.dynamic_offset]);
    rpass.set_bind_group(1, draw.tex_bg, &[]);
    rpass.draw(0..3, 0..1);
}

impl PostProcessor {
    /// Compiles all WGSL post-processing pipelines and binds `targets`.
    pub fn new(ctx: &RenderContext, targets: &SceneTargets) -> Self {
        let device = &ctx.device;
        let swapchain_format = ctx.config.format;

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post_linear_clamp_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(std::mem::size_of::<PostUniform>() as u64),
                },
                count: None,
            }],
        });

        let single_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_single_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let dual_tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_dual_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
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

        let slot_stride = uniform_slot_stride(device);
        let initial_bytes = vec![0u8; slot_stride as usize * MAX_POST_PASS_SLOTS];
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("post_uniform_buffer"),
            contents: &initial_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post_uniform_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: NonZeroU64::new(std::mem::size_of::<PostUniform>() as u64),
                }),
            }],
        });

        let fallback_bloom_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post_fallback_bloom_1x1"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let fallback_bloom_view =
            fallback_bloom_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let single_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post_single_layout"),
            bind_group_layouts: &[&uniform_bgl, &single_tex_bgl],
            push_constant_ranges: &[],
        });
        let dual_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post_dual_layout"),
            bind_group_layouts: &[&uniform_bgl, &dual_tex_bgl],
            push_constant_ranges: &[],
        });

        let additive_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };

        let bloom_prefilter_pipeline = create_fullscreen_pipeline(
            device,
            "bloom_prefilter_pipeline",
            &single_layout,
            BLOOM_PREFILTER_WGSL,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::REPLACE,
        );
        let bloom_downsample_pipeline = create_fullscreen_pipeline(
            device,
            "bloom_downsample_pipeline",
            &single_layout,
            BLOOM_DOWNSAMPLE_WGSL,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::REPLACE,
        );
        let bloom_upsample_pipeline = create_fullscreen_pipeline(
            device,
            "bloom_upsample_pipeline",
            &single_layout,
            BLOOM_UPSAMPLE_WGSL,
            wgpu::TextureFormat::Rgba16Float,
            additive_blend,
        );
        let tonemap_to_ldr_pipeline = create_fullscreen_pipeline(
            device,
            "tonemap_to_ldr_pipeline",
            &dual_layout,
            TONEMAP_GRADE_WGSL,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::BlendState::REPLACE,
        );
        let tonemap_to_swapchain_pipeline = create_fullscreen_pipeline(
            device,
            "tonemap_to_swapchain_pipeline",
            &dual_layout,
            TONEMAP_GRADE_WGSL,
            swapchain_format,
            wgpu::BlendState::REPLACE,
        );
        let easu_to_temp_pipeline = create_fullscreen_pipeline(
            device,
            "easu_to_temp_pipeline",
            &single_layout,
            UPSCALE_EASU_WGSL,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::BlendState::REPLACE,
        );
        let easu_to_swapchain_pipeline = create_fullscreen_pipeline(
            device,
            "easu_to_swapchain_pipeline",
            &single_layout,
            UPSCALE_EASU_WGSL,
            swapchain_format,
            wgpu::BlendState::REPLACE,
        );
        let bilinear_to_temp_pipeline = create_fullscreen_pipeline(
            device,
            "bilinear_to_temp_pipeline",
            &single_layout,
            UPSCALE_BILINEAR_WGSL,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::BlendState::REPLACE,
        );
        let bilinear_to_swapchain_pipeline = create_fullscreen_pipeline(
            device,
            "bilinear_to_swapchain_pipeline",
            &single_layout,
            UPSCALE_BILINEAR_WGSL,
            swapchain_format,
            wgpu::BlendState::REPLACE,
        );
        let fxaa_to_temp_pipeline = create_fullscreen_pipeline(
            device,
            "fxaa_to_temp_pipeline",
            &single_layout,
            FXAA_WGSL,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::BlendState::REPLACE,
        );
        let fxaa_to_swapchain_pipeline = create_fullscreen_pipeline(
            device,
            "fxaa_to_swapchain_pipeline",
            &single_layout,
            FXAA_WGSL,
            swapchain_format,
            wgpu::BlendState::REPLACE,
        );
        let rcas_to_swapchain_pipeline = create_fullscreen_pipeline(
            device,
            "rcas_to_swapchain_pipeline",
            &single_layout,
            RCAS_WGSL,
            swapchain_format,
            wgpu::BlendState::REPLACE,
        );

        let bind_groups = build_target_bind_groups(
            device,
            &single_tex_bgl,
            &dual_tex_bgl,
            &linear_sampler,
            &fallback_bloom_view,
            targets,
        );

        Self {
            swapchain_format,
            linear_sampler,
            single_tex_bgl,
            dual_tex_bgl,
            uniform_buffer,
            uniform_bind_group,
            slot_stride,
            _fallback_bloom_tex: fallback_bloom_tex,
            fallback_bloom_view,
            bloom_prefilter_pipeline,
            bloom_downsample_pipeline,
            bloom_upsample_pipeline,
            tonemap_to_ldr_pipeline,
            tonemap_to_swapchain_pipeline,
            easu_to_temp_pipeline,
            easu_to_swapchain_pipeline,
            bilinear_to_temp_pipeline,
            bilinear_to_swapchain_pipeline,
            fxaa_to_temp_pipeline,
            fxaa_to_swapchain_pipeline,
            rcas_to_swapchain_pipeline,
            bind_groups,
        }
    }

    /// Rebuilds texture bind groups after `targets` has been resized or reallocated.
    pub fn rebuild_bind_groups(&mut self, device: &wgpu::Device, targets: &SceneTargets) {
        self.bind_groups = build_target_bind_groups(
            device,
            &self.single_tex_bgl,
            &self.dual_tex_bgl,
            &self.linear_sampler,
            &self.fallback_bloom_view,
            targets,
        );
    }

    /// Swapchain format targeted by the final post-processing pass.
    pub fn swapchain_format(&self) -> wgpu::TextureFormat {
        self.swapchain_format
    }

    /// Encodes all active post-processing passes into `encoder`, finishing at `swapchain_view`.
    pub fn encode_post_passes(
        &self,
        ctx: &RenderContext,
        encoder: &mut wgpu::CommandEncoder,
        targets: &SceneTargets,
        swapchain_view: &wgpu::TextureView,
        cfg: &GraphicsConfig,
    ) {
        let cfg = cfg.clamped();
        let scaled = targets.scaled_size();
        let surface = targets.surface_size();
        let plan = plan_post_passes(&cfg, scaled, surface);
        let swapchain_is_srgb = self.swapchain_format.is_srgb();

        let mut staging = vec![0u8; self.slot_stride as usize * MAX_POST_PASS_SLOTS];
        let mut slot_index = 0usize;
        let mut draws: Vec<PlannedDraw<'_>> = Vec::with_capacity(MAX_POST_PASS_SLOTS);

        // 1. Bloom pyramid (HDR only).
        let active_bloom_mips = if plan.needs_bloom && targets.is_hdr() {
            plan.bloom_mip_count
                .min(targets.bloom_mips.len())
                .min(self.bind_groups.bloom_mip_bgs.len())
        } else {
            0
        };
        let bloom_active = active_bloom_mips > 0;
        if bloom_active {
            let mip0 = &targets.bloom_mips[0];
            let prefilter_u = PostUniform::for_pass(scaled, mip0.size, &cfg, false, false);
            let prefilter_off = push_uniform_slot(
                &mut staging,
                self.slot_stride,
                &mut slot_index,
                &prefilter_u,
            );
            draws.push(PlannedDraw {
                label: "post_bloom_prefilter",
                pipeline: &self.bloom_prefilter_pipeline,
                tex_bg: &self.bind_groups.scene_bloom_prefilter_bg,
                target_view: &mip0.view,
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                dynamic_offset: prefilter_off,
            });

            for i in 0..(active_bloom_mips - 1) {
                let src_mip = &targets.bloom_mips[i];
                let dst_mip = &targets.bloom_mips[i + 1];
                let down_u = PostUniform::for_pass(src_mip.size, dst_mip.size, &cfg, false, false);
                let down_off =
                    push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &down_u);
                draws.push(PlannedDraw {
                    label: "post_bloom_downsample",
                    pipeline: &self.bloom_downsample_pipeline,
                    tex_bg: &self.bind_groups.bloom_mip_bgs[i],
                    target_view: &dst_mip.view,
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    dynamic_offset: down_off,
                });
            }

            for i in (0..(active_bloom_mips - 1)).rev() {
                let src_mip = &targets.bloom_mips[i + 1];
                let dst_mip = &targets.bloom_mips[i];
                let up_u = PostUniform::for_pass(src_mip.size, dst_mip.size, &cfg, false, false);
                let up_off =
                    push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &up_u);
                draws.push(PlannedDraw {
                    label: "post_bloom_upsample",
                    pipeline: &self.bloom_upsample_pipeline,
                    tex_bg: &self.bind_groups.bloom_mip_bgs[i + 1],
                    target_view: &dst_mip.view,
                    load: wgpu::LoadOp::Load,
                    dynamic_offset: up_off,
                });
            }
        }

        // 2. Tonemap & color grading.
        if plan.tonemap_direct_to_swapchain {
            let tm_u =
                PostUniform::for_pass(scaled, surface, &cfg, bloom_active, swapchain_is_srgb);
            let tm_off = push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &tm_u);
            draws.push(PlannedDraw {
                label: "post_tonemap_swapchain",
                pipeline: &self.tonemap_to_swapchain_pipeline,
                tex_bg: &self.bind_groups.scene_tonemap_bg,
                target_view: swapchain_view,
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                dynamic_offset: tm_off,
            });
        } else {
            let tm_u = PostUniform::for_pass(scaled, scaled, &cfg, bloom_active, true);
            let tm_off = push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &tm_u);
            draws.push(PlannedDraw {
                label: "post_tonemap_ldr",
                pipeline: &self.tonemap_to_ldr_pipeline,
                tex_bg: &self.bind_groups.scene_tonemap_bg,
                target_view: &targets.ldr_scene.srgb_view,
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                dynamic_offset: tm_off,
            });

            // 3. Spatial upscale / supersample downsample.
            if plan.needs_upscale {
                let is_final = !plan.needs_fxaa && !plan.needs_rcas;
                if plan.use_fsr1_easu {
                    let target_is_srgb = is_final && swapchain_is_srgb;
                    let easu_u =
                        PostUniform::for_pass(scaled, surface, &cfg, false, target_is_srgb);
                    let easu_off =
                        push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &easu_u);
                    let (pipeline, target_view) = if is_final {
                        (&self.easu_to_swapchain_pipeline, swapchain_view)
                    } else {
                        (
                            &self.easu_to_temp_pipeline,
                            &targets.native_temp_a.unorm_view,
                        )
                    };
                    draws.push(PlannedDraw {
                        label: "post_upscale_easu",
                        pipeline,
                        tex_bg: &self.bind_groups.ldr_unorm_bg,
                        target_view,
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        dynamic_offset: easu_off,
                    });
                } else {
                    let target_is_srgb = !is_final || swapchain_is_srgb;
                    let bili_u =
                        PostUniform::for_pass(scaled, surface, &cfg, false, target_is_srgb);
                    let bili_off =
                        push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &bili_u);
                    let (pipeline, target_view) = if is_final {
                        (&self.bilinear_to_swapchain_pipeline, swapchain_view)
                    } else {
                        (
                            &self.bilinear_to_temp_pipeline,
                            &targets.native_temp_a.srgb_view,
                        )
                    };
                    draws.push(PlannedDraw {
                        label: "post_upscale_bilinear",
                        pipeline,
                        tex_bg: &self.bind_groups.ldr_srgb_bg,
                        target_view,
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        dynamic_offset: bili_off,
                    });
                }
            }

            // Track which native-res perceptual view feeds FXAA / RCAS.
            let mut next_perceptual_bg = if plan.needs_upscale {
                &self.bind_groups.temp_a_unorm_bg
            } else {
                &self.bind_groups.ldr_unorm_bg
            };

            // 4. FXAA 3.11.
            if plan.needs_fxaa {
                let is_final = !plan.needs_rcas;
                let target_is_srgb = is_final && swapchain_is_srgb;
                let fxaa_u = PostUniform::for_pass(surface, surface, &cfg, false, target_is_srgb);
                let fxaa_off =
                    push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &fxaa_u);
                let (pipeline, target_view, next_bg) = if is_final {
                    (
                        &self.fxaa_to_swapchain_pipeline,
                        swapchain_view,
                        next_perceptual_bg,
                    )
                } else if plan.needs_upscale {
                    if let (Some(temp_b), Some(temp_b_bg)) = (
                        targets.native_temp_b.as_ref(),
                        self.bind_groups.temp_b_unorm_bg.as_ref(),
                    ) {
                        (&self.fxaa_to_temp_pipeline, &temp_b.unorm_view, temp_b_bg)
                    } else {
                        (
                            &self.fxaa_to_swapchain_pipeline,
                            swapchain_view,
                            next_perceptual_bg,
                        )
                    }
                } else {
                    (
                        &self.fxaa_to_temp_pipeline,
                        &targets.native_temp_a.unorm_view,
                        &self.bind_groups.temp_a_unorm_bg,
                    )
                };
                draws.push(PlannedDraw {
                    label: "post_fxaa",
                    pipeline,
                    tex_bg: next_perceptual_bg,
                    target_view,
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    dynamic_offset: fxaa_off,
                });
                next_perceptual_bg = next_bg;
            }

            // 5. FSR 1.0 RCAS sharpening.
            if plan.needs_rcas {
                let rcas_u =
                    PostUniform::for_pass(surface, surface, &cfg, false, swapchain_is_srgb);
                let rcas_off =
                    push_uniform_slot(&mut staging, self.slot_stride, &mut slot_index, &rcas_u);
                draws.push(PlannedDraw {
                    label: "post_rcas",
                    pipeline: &self.rcas_to_swapchain_pipeline,
                    tex_bg: next_perceptual_bg,
                    target_view: swapchain_view,
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    dynamic_offset: rcas_off,
                });
            }
        }

        let used_bytes = (slot_index * self.slot_stride as usize).min(staging.len());
        if used_bytes > 0 {
            ctx.queue
                .write_buffer(&self.uniform_buffer, 0, &staging[..used_bytes]);
        }

        for draw in draws {
            record_fullscreen_pass(encoder, &self.uniform_bind_group, draw);
        }
    }
}

/// WGSL shader for HDR bloom soft-knee threshold prefiltering and 4-tap Karis downsample.
pub const BLOOM_PREFILTER_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn luma_hdr(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn soft_threshold(color: vec3<f32>, threshold: f32, knee: f32) -> vec3<f32> {
    let safe = clamp(color, vec3<f32>(0.0), vec3<f32>(64.0));
    let brightness = max(safe.r, max(safe.g, safe.b));
    let soft = clamp(brightness - threshold + knee, 0.0, 2.0 * knee);
    let soft_term = (soft * soft) / max(4.0 * knee, 1e-5);
    let contribution = max(soft_term, brightness - threshold);
    let weight = max(contribution, 0.0) / max(brightness, 1e-5);
    return safe * weight;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let half_px = post.src_size_inv.xy * 0.5;
    let threshold = post.bloom_params.x;
    let knee = post.bloom_params.y;

    let c0 = soft_threshold(textureSample(src_tex, src_sampler, in.uv + vec2<f32>(-half_px.x, -half_px.y)).rgb, threshold, knee);
    let c1 = soft_threshold(textureSample(src_tex, src_sampler, in.uv + vec2<f32>( half_px.x, -half_px.y)).rgb, threshold, knee);
    let c2 = soft_threshold(textureSample(src_tex, src_sampler, in.uv + vec2<f32>(-half_px.x,  half_px.y)).rgb, threshold, knee);
    let c3 = soft_threshold(textureSample(src_tex, src_sampler, in.uv + vec2<f32>( half_px.x,  half_px.y)).rgb, threshold, knee);

    let w0 = 1.0 / (1.0 + luma_hdr(c0));
    let w1 = 1.0 / (1.0 + luma_hdr(c1));
    let w2 = 1.0 / (1.0 + luma_hdr(c2));
    let w3 = 1.0 / (1.0 + luma_hdr(c3));
    let w_sum = max(w0 + w1 + w2 + w3, 1e-5);

    let result = (c0 * w0 + c1 * w1 + c2 * w2 + c3 * w3) / w_sum;
    return vec4<f32>(result, 1.0);
}
"#;

/// WGSL shader for Jimenez 13-tap progressive bloom downsampling.
pub const BLOOM_DOWNSAMPLE_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let e = post.src_size_inv.xy;
    let uv = in.uv;

    let a = textureSample(src_tex, src_sampler, uv + vec2<f32>(-2.0 * e.x, -2.0 * e.y)).rgb;
    let b = textureSample(src_tex, src_sampler, uv + vec2<f32>( 0.0,       -2.0 * e.y)).rgb;
    let c = textureSample(src_tex, src_sampler, uv + vec2<f32>( 2.0 * e.x, -2.0 * e.y)).rgb;

    let d = textureSample(src_tex, src_sampler, uv + vec2<f32>(-2.0 * e.x,  0.0)).rgb;
    let center = textureSample(src_tex, src_sampler, uv).rgb;
    let f = textureSample(src_tex, src_sampler, uv + vec2<f32>( 2.0 * e.x,  0.0)).rgb;

    let g = textureSample(src_tex, src_sampler, uv + vec2<f32>(-2.0 * e.x,  2.0 * e.y)).rgb;
    let h = textureSample(src_tex, src_sampler, uv + vec2<f32>( 0.0,        2.0 * e.y)).rgb;
    let i = textureSample(src_tex, src_sampler, uv + vec2<f32>( 2.0 * e.x,  2.0 * e.y)).rgb;

    let j = textureSample(src_tex, src_sampler, uv + vec2<f32>(-e.x, -e.y)).rgb;
    let k = textureSample(src_tex, src_sampler, uv + vec2<f32>( e.x, -e.y)).rgb;
    let l = textureSample(src_tex, src_sampler, uv + vec2<f32>(-e.x,  e.y)).rgb;
    let m = textureSample(src_tex, src_sampler, uv + vec2<f32>( e.x,  e.y)).rgb;

    let sum = center * 0.125
        + (j + k + l + m) * 0.125
        + (a + c + g + i) * 0.03125
        + (b + d + f + h) * 0.0625;
    return vec4<f32>(max(sum, vec3<f32>(0.0)), 1.0);
}
"#;

/// WGSL shader for 3x3 tent-filter additive bloom upsampling.
pub const BLOOM_UPSAMPLE_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let d = post.src_size_inv.xy * post.bloom_params.w;
    let uv = in.uv;

    let tl = textureSample(src_tex, src_sampler, uv + vec2<f32>(-d.x, -d.y)).rgb;
    let t  = textureSample(src_tex, src_sampler, uv + vec2<f32>( 0.0, -d.y)).rgb;
    let tr = textureSample(src_tex, src_sampler, uv + vec2<f32>( d.x, -d.y)).rgb;

    let l  = textureSample(src_tex, src_sampler, uv + vec2<f32>(-d.x,  0.0)).rgb;
    let c  = textureSample(src_tex, src_sampler, uv).rgb;
    let r  = textureSample(src_tex, src_sampler, uv + vec2<f32>( d.x,  0.0)).rgb;

    let bl = textureSample(src_tex, src_sampler, uv + vec2<f32>(-d.x,  d.y)).rgb;
    let b  = textureSample(src_tex, src_sampler, uv + vec2<f32>( 0.0,  d.y)).rgb;
    let br = textureSample(src_tex, src_sampler, uv + vec2<f32>( d.x,  d.y)).rgb;

    let tent = (tl + tr + bl + br + 2.0 * (t + l + r + b) + 4.0 * c) * (1.0 / 16.0);
    return vec4<f32>(max(tent, vec3<f32>(0.0)) * 0.85, 1.0);
}
"#;

/// WGSL shader for bloom compositing, tonemapping (None/Reinhard/ACES/AgX), gamma, and vignette.
pub const TONEMAP_GRADE_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var scene_tex: texture_2d<f32>;
@group(1) @binding(1) var bloom_tex: texture_2d<f32>;
@group(1) @binding(2) var tex_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

// Reinhard global tonemapping operator.
fn tonemap_reinhard(x: vec3<f32>) -> vec3<f32> {
    let v = max(x, vec3<f32>(0.0));
    return v / (vec3<f32>(1.0) + v);
}

// ACES fitted filmic curve (Narkowicz).
fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {
    let v = max(x, vec3<f32>(0.0));
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((v * (a * v + b)) / (v * (c * v + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

// AgX filmic tonemapping curve with inset/outset Rec.709 matrices.
fn agx_contrast_approx(x: vec3<f32>) -> vec3<f32> {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2
        - 40.14 * x4 * x
        + 31.96 * x4
        - 6.868 * x2 * x
        + 0.4298 * x2
        + 0.1191 * x
        - 0.00232;
}

fn tonemap_agx(x: vec3<f32>) -> vec3<f32> {
    let inset = mat3x3<f32>(
        vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
        vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
        vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104)
    );
    let outset = mat3x3<f32>(
        vec3<f32>(1.19687900512017, -0.0528968517574562, -0.0529716355144438),
        vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
        vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116)
    );
    let min_ev = -12.47393;
    let max_ev = 4.026069;

    var val = inset * max(x, vec3<f32>(0.0));
    val = max(val, vec3<f32>(1e-10));
    val = log2(val);
    val = (val - min_ev) / (max_ev - min_ev);
    val = clamp(val, vec3<f32>(0.0), vec3<f32>(1.0));
    val = agx_contrast_approx(val);
    val = clamp(outset * val, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(
        vec3<f32>(0.0),
        pow(max(val, vec3<f32>(1e-6)), vec3<f32>(2.2)),
        val > vec3<f32>(0.0)
    );
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let safe = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = safe * 12.92;
    let high = 1.055 * pow(max(safe, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(low, high, safe > vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var color = max(textureSample(scene_tex, tex_sampler, in.uv).rgb, vec3<f32>(0.0));
    if post.flags.x > 0.5 {
        let bloom = max(textureSampleLevel(bloom_tex, tex_sampler, in.uv, 0.0).rgb, vec3<f32>(0.0));
        color = color + bloom * post.bloom_params.z;
    }

    let tm = i32(post.grade_params.x + 0.5);
    switch tm {
        case 1: { color = tonemap_reinhard(color); }
        case 2: { color = tonemap_aces(color); }
        case 3: { color = tonemap_agx(color); }
        default: {}
    }

    let gamma = max(post.grade_params.y, 0.01);
    if abs(gamma - 1.0) > 0.0001 {
        color = select(
            vec3<f32>(0.0),
            pow(max(color, vec3<f32>(1e-6)), vec3<f32>(1.0 / gamma)),
            color > vec3<f32>(0.0)
        );
    }

    let vig_strength = post.grade_params.z;
    if vig_strength > 0.0 {
        let centered = in.uv - vec2<f32>(0.5, 0.5);
        let dist_sq = dot(centered, centered);
        let vignette = clamp(1.0 - vig_strength * smoothstep(0.12, 0.65, dist_sq * 1.4), 0.0, 1.0);
        color = color * vignette;
    }

    color = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    if post.flags.y < 0.5 {
        color = linear_to_srgb(color);
    }
    return vec4<f32>(color, 1.0);
}
"#;

/// WGSL shader implementing AMD FidelityFX FSR 1.0 EASU (12-tap edge-adaptive spatial upscaling).
pub const UPSCALE_EASU_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let safe = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = safe / 12.92;
    let high = pow(max((safe + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-6)), vec3<f32>(2.4));
    return select(low, high, safe > vec3<f32>(0.04045));
}

fn easu_luma(c: vec3<f32>) -> f32 {
    return 0.5 * c.g + 0.25 * (c.r + c.b);
}

fn fetch_texel(coord: vec2<i32>, max_i: vec2<i32>) -> vec3<f32> {
    let clamped = clamp(coord, vec2<i32>(0, 0), max_i);
    return textureLoad(src_tex, clamped, 0).rgb;
}

fn fsr1_easu_set(
    dir: ptr<function, vec2<f32>>,
    len_acc: ptr<function, f32>,
    w: f32,
    l_t: f32,
    l_l: f32,
    l_c: f32,
    l_r: f32,
    l_b: f32,
) {
    let len_x = max(abs(l_r - l_c), abs(l_c - l_l));
    let dir_x = l_r - l_l;
    let len_y = max(abs(l_b - l_c), abs(l_c - l_t));
    let dir_y = l_b - l_t;

    let gx = select(0.0, abs(dir_x) / max(len_x, 1e-5), len_x > 1e-5);
    let gy = select(0.0, abs(dir_y) / max(len_y, 1e-5), len_y > 1e-5);
    let len_xy = clamp(0.5 * (gx + gy), 0.0, 1.0);

    *dir = *dir + vec2<f32>(dir_x, dir_y) * w;
    *len_acc = *len_acc + (len_xy * len_xy) * w;
}

fn fsr1_easu_tap(
    acc_c: ptr<function, vec3<f32>>,
    acc_w: ptr<function, f32>,
    off: vec2<f32>,
    dir: vec2<f32>,
    len_s: vec2<f32>,
    lob: f32,
    clp: f32,
    c: vec3<f32>,
) {
    let v = vec2<f32>(
        off.x * dir.x + off.y * dir.y,
        off.x * (-dir.y) + off.y * dir.x
    ) * len_s;
    let d2 = min(dot(v, v), clp);
    let w_b = 0.4 * d2 - 1.0;
    let w_a = lob * d2 - 1.0;
    let w_b2 = w_b * w_b;
    let w_a2 = w_a * w_a;
    let weight = (1.5625 * w_b2 - 0.5625) * w_a2;
    *acc_c = *acc_c + c * weight;
    *acc_w = *acc_w + weight;
}

// AMD FSR 1.0 EASU 12-tap edge-adaptive spatial upscaler.
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let src_size = post.src_size_inv.zw;
    let max_i = max(vec2<i32>(src_size) - vec2<i32>(1, 1), vec2<i32>(0, 0));

    let pp = in.uv * src_size - vec2<f32>(0.5, 0.5);
    let fp = floor(pp);
    let f = pp - fp;
    let base = vec2<i32>(fp);

    let b = fetch_texel(base + vec2<i32>( 0, -1), max_i);
    let c = fetch_texel(base + vec2<i32>( 1, -1), max_i);
    let e = fetch_texel(base + vec2<i32>(-1,  0), max_i);
    let fc = fetch_texel(base + vec2<i32>( 0,  0), max_i);
    let g = fetch_texel(base + vec2<i32>( 1,  0), max_i);
    let h = fetch_texel(base + vec2<i32>( 2,  0), max_i);
    let i = fetch_texel(base + vec2<i32>(-1,  1), max_i);
    let j = fetch_texel(base + vec2<i32>( 0,  1), max_i);
    let k = fetch_texel(base + vec2<i32>( 1,  1), max_i);
    let l = fetch_texel(base + vec2<i32>( 2,  1), max_i);
    let n = fetch_texel(base + vec2<i32>( 0,  2), max_i);
    let o = fetch_texel(base + vec2<i32>( 1,  2), max_i);

    let lb = easu_luma(b);
    let lc = easu_luma(c);
    let le = easu_luma(e);
    let lf = easu_luma(fc);
    let lg = easu_luma(g);
    let lh = easu_luma(h);
    let li = easu_luma(i);
    let lj = easu_luma(j);
    let lk = easu_luma(k);
    let ll = easu_luma(l);
    let ln = easu_luma(n);
    let lo = easu_luma(o);

    var dir = vec2<f32>(0.0, 0.0);
    var len_acc = 0.0;
    let w00 = (1.0 - f.x) * (1.0 - f.y);
    let w10 = f.x * (1.0 - f.y);
    let w01 = (1.0 - f.x) * f.y;
    let w11 = f.x * f.y;

    fsr1_easu_set(&dir, &len_acc, w00, lb, le, lf, lg, lj);
    fsr1_easu_set(&dir, &len_acc, w10, lc, lf, lg, lh, lk);
    fsr1_easu_set(&dir, &len_acc, w01, lf, li, lj, lk, ln);
    fsr1_easu_set(&dir, &len_acc, w11, lg, lj, lk, ll, lo);

    let dir2 = dot(dir, dir);
    if dir2 < 1e-5 {
        dir = vec2<f32>(1.0, 0.0);
    } else {
        dir = dir * inverseSqrt(dir2);
    }

    let len2 = len_acc * len_acc;
    let stretch = 1.0 / max(abs(dir.x), abs(dir.y));
    let len_s = vec2<f32>(
        1.0 + (stretch - 1.0) * len2,
        1.0 - 0.5 * len2
    );
    let lob = 0.5 - 0.29 * len2;
    let clp = 1.0 / lob;

    var acc_c = vec3<f32>(0.0);
    var acc_w = 0.0;
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 0.0, -1.0) - f, dir, len_s, lob, clp, b);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 1.0, -1.0) - f, dir, len_s, lob, clp, c);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>(-1.0,  0.0) - f, dir, len_s, lob, clp, e);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 0.0,  0.0) - f, dir, len_s, lob, clp, fc);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 1.0,  0.0) - f, dir, len_s, lob, clp, g);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 2.0,  0.0) - f, dir, len_s, lob, clp, h);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>(-1.0,  1.0) - f, dir, len_s, lob, clp, i);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 0.0,  1.0) - f, dir, len_s, lob, clp, j);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 1.0,  1.0) - f, dir, len_s, lob, clp, k);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 2.0,  1.0) - f, dir, len_s, lob, clp, l);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 0.0,  2.0) - f, dir, len_s, lob, clp, n);
    fsr1_easu_tap(&acc_c, &acc_w, vec2<f32>( 1.0,  2.0) - f, dir, len_s, lob, clp, o);

    let min4 = min(min(fc, g), min(j, k));
    let max4 = max(max(fc, g), max(j, k));
    var result = clamp(acc_c / max(acc_w, 1e-5), min4, max4);

    if post.flags.y > 0.5 {
        result = srgb_to_linear(result);
    }
    return vec4<f32>(result, 1.0);
}
"#;

/// WGSL shader for hardware bilinear spatial upscaling or supersampled downsampling.
pub const UPSCALE_BILINEAR_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let safe = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = safe * 12.92;
    let high = 1.055 * pow(max(safe, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(low, high, safe > vec3<f32>(0.0031308));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var color = clamp(textureSample(src_tex, src_sampler, in.uv).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if post.flags.y < 0.5 {
        color = linear_to_srgb(color);
    }
    return vec4<f32>(color, 1.0);
}
"#;

/// WGSL shader implementing FXAA 3.11 Quality anti-aliasing in perceptual gamma space.
pub const FXAA_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let safe = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = safe / 12.92;
    let high = pow(max((safe + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-6)), vec3<f32>(2.4));
    return select(low, high, safe > vec3<f32>(0.04045));
}

fn fxaa_luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.299, 0.587, 0.114));
}

fn fxaa_sample(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(src_tex, src_sampler, uv, 0.0).rgb;
}

fn fxaa_step(i: u32) -> f32 {
    switch i {
        case 0u: { return 1.0; }
        case 1u: { return 1.5; }
        case 2u, 3u, 4u, 5u: { return 2.0; }
        case 6u: { return 4.0; }
        default: { return 8.0; }
    }
}

// FXAA 3.11 PC Quality anti-aliasing pass.
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let rcp = post.src_size_inv.xy;
    let uv = in.uv;

    let rgb_m = fxaa_sample(uv);
    let luma_m = fxaa_luma(rgb_m);
    let luma_n = fxaa_luma(fxaa_sample(uv + vec2<f32>( 0.0,   -rcp.y)));
    let luma_s = fxaa_luma(fxaa_sample(uv + vec2<f32>( 0.0,    rcp.y)));
    let luma_w = fxaa_luma(fxaa_sample(uv + vec2<f32>(-rcp.x,  0.0)));
    let luma_e = fxaa_luma(fxaa_sample(uv + vec2<f32>( rcp.x,  0.0)));

    let range_min = min(luma_m, min(min(luma_n, luma_s), min(luma_w, luma_e)));
    let range_max = max(luma_m, max(max(luma_n, luma_s), max(luma_w, luma_e)));
    let range = range_max - range_min;

    if range < max(0.0312, range_max * 0.125) {
        let early = select(rgb_m, srgb_to_linear(rgb_m), post.flags.y > 0.5);
        return vec4<f32>(early, 1.0);
    }

    let luma_nw = fxaa_luma(fxaa_sample(uv + vec2<f32>(-rcp.x, -rcp.y)));
    let luma_ne = fxaa_luma(fxaa_sample(uv + vec2<f32>( rcp.x, -rcp.y)));
    let luma_sw = fxaa_luma(fxaa_sample(uv + vec2<f32>(-rcp.x,  rcp.y)));
    let luma_se = fxaa_luma(fxaa_sample(uv + vec2<f32>( rcp.x,  rcp.y)));

    let luma_ns = luma_n + luma_s;
    let luma_we = luma_w + luma_e;
    let subpix_nswe = 2.0 * (luma_ns + luma_we);
    let subpix_corners = luma_nw + luma_ne + luma_sw + luma_se;
    let subpix_avg = clamp(abs((subpix_nswe + subpix_corners) * (1.0 / 12.0) - luma_m) / max(range, 1e-5), 0.0, 1.0);
    let subpix_smooth = (-2.0 * subpix_avg + 3.0) * (subpix_avg * subpix_avg);
    let subpix_blend = subpix_smooth * subpix_smooth * 0.75;

    let edge_horz = abs(-2.0 * luma_w + luma_nw + luma_sw)
        + abs(-2.0 * luma_m + luma_n + luma_s) * 2.0
        + abs(-2.0 * luma_e + luma_ne + luma_se);
    let edge_vert = abs(-2.0 * luma_n + luma_nw + luma_ne)
        + abs(-2.0 * luma_m + luma_w + luma_e) * 2.0
        + abs(-2.0 * luma_s + luma_sw + luma_se);
    let horz_span = edge_horz >= edge_vert;

    let luma1 = select(luma_w, luma_n, horz_span);
    let luma2 = select(luma_e, luma_s, horz_span);
    let grad1 = abs(luma1 - luma_m);
    let grad2 = abs(luma2 - luma_m);
    let is_1_steepest = grad1 >= grad2;

    let step_len = select(rcp.x, rcp.y, horz_span);
    let signed_step = select(step_len, -step_len, is_1_steepest);
    let luma_local_avg = 0.5 * (select(luma2, luma1, is_1_steepest) + luma_m);
    let gradient_scaled = 0.25 * max(grad1, grad2);

    var pos_b = uv;
    let offset = select(vec2<f32>(0.0, rcp.y), vec2<f32>(rcp.x, 0.0), horz_span);
    if horz_span {
        pos_b.y = pos_b.y + signed_step * 0.5;
    } else {
        pos_b.x = pos_b.x + signed_step * 0.5;
    }

    var pos_n = pos_b - offset;
    var pos_p = pos_b + offset;
    var luma_end_n = fxaa_luma(fxaa_sample(pos_n)) - luma_local_avg;
    var luma_end_p = fxaa_luma(fxaa_sample(pos_p)) - luma_local_avg;
    var done_n = abs(luma_end_n) >= gradient_scaled;
    var done_p = abs(luma_end_p) >= gradient_scaled;

    for (var i: u32 = 0u; i < 8u; i = i + 1u) {
        if done_n && done_p {
            break;
        }
        let s = fxaa_step(i);
        if !done_n {
            pos_n = pos_n - offset * s;
            luma_end_n = fxaa_luma(fxaa_sample(pos_n)) - luma_local_avg;
            done_n = abs(luma_end_n) >= gradient_scaled;
        }
        if !done_p {
            pos_p = pos_p + offset * s;
            luma_end_p = fxaa_luma(fxaa_sample(pos_p)) - luma_local_avg;
            done_p = abs(luma_end_p) >= gradient_scaled;
        }
    }

    let dist_n = select(uv.y - pos_n.y, uv.x - pos_n.x, horz_span);
    let dist_p = select(pos_p.y - uv.y, pos_p.x - uv.x, horz_span);
    let is_dir_n = dist_n < dist_p;
    let dist_min = min(dist_n, dist_p);
    let span_len = max(dist_n + dist_p, 1e-5);
    let luma_end_min = select(luma_end_p, luma_end_n, is_dir_n);
    let good_span = (luma_end_min < 0.0) != ((luma_m - luma_local_avg) < 0.0);
    let edge_blend = select(0.0, 0.5 - dist_min / span_len, good_span);
    let final_offset = max(edge_blend, subpix_blend);

    var final_uv = uv;
    if horz_span {
        final_uv.y = final_uv.y + signed_step * final_offset;
    } else {
        final_uv.x = final_uv.x + signed_step * final_offset;
    }

    var result = fxaa_sample(final_uv);
    if post.flags.y > 0.5 {
        result = srgb_to_linear(result);
    }
    return vec4<f32>(result, 1.0);
}
"#;

/// WGSL shader implementing AMD FidelityFX FSR 1.0 RCAS (robust contrast-adaptive sharpening).
pub const RCAS_WGSL: &str = r#"
struct PostUniform {
    src_size_inv: vec4<f32>,
    dst_size_inv: vec4<f32>,
    bloom_params: vec4<f32>,
    grade_params: vec4<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.clip_pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let safe = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let low = safe / 12.92;
    let high = pow(max((safe + vec3<f32>(0.055)) / 1.055, vec3<f32>(1e-6)), vec3<f32>(2.4));
    return select(low, high, safe > vec3<f32>(0.04045));
}

fn load_px(coord: vec2<i32>, max_i: vec2<i32>) -> vec3<f32> {
    return textureLoad(src_tex, clamp(coord, vec2<i32>(0, 0), max_i), 0).rgb;
}

// AMD FSR 1.0 RCAS 5-tap contrast-adaptive sharpening pass.
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let max_i = max(vec2<i32>(post.src_size_inv.zw) - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let sp = vec2<i32>(in.clip_pos.xy);

    let b = load_px(sp + vec2<i32>( 0, -1), max_i);
    let d = load_px(sp + vec2<i32>(-1,  0), max_i);
    let e = load_px(sp, max_i);
    let f = load_px(sp + vec2<i32>( 1,  0), max_i);
    let h = load_px(sp + vec2<i32>( 0,  1), max_i);

    let sharpness = clamp(post.grade_params.w, 0.0, 1.0);
    let mn4 = min(min(b, d), min(f, h));
    let mx4 = max(max(b, d), max(f, h));

    let bound_low = -min(mn4, e) / max(4.0 * mx4, vec3<f32>(1e-5));
    let bound_high = (vec3<f32>(1.0) - max(mx4, e)) / min(4.0 * mn4 - vec3<f32>(4.0), vec3<f32>(-1e-5));
    let lobe_rgb = max(bound_low, bound_high);
    // Clamp negative lobe to AMD FSR_RCAS_LIMIT (-(0.25 - 1/16) = -0.1875) so
    // `1.0 + 4.0 * lobe >= 0.25` always holds even on flat regions at sharpness = 1.0.
    let lobe = max(-0.1875, min(max(lobe_rgb.r, max(lobe_rgb.g, lobe_rgb.b)), 0.0)) * sharpness;

    let rcas = (e + (b + d + f + h) * lobe) / max(1.0 + 4.0 * lobe, 1e-5);
    var result = clamp(rcas, vec3<f32>(0.0), vec3<f32>(1.0));
    if post.flags.y > 0.5 {
        result = srgb_to_linear(result);
    }
    return vec4<f32>(result, 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AntiAliasing, BloomQuality, GraphicsConfig, UpscalingMode};

    #[test]
    fn compute_bloom_mips_never_produces_zero_dimensions() {
        let tiny = compute_bloom_mips(1, 1, 5);
        assert!(!tiny.is_empty());
        assert_eq!(tiny, vec![(1, 1); 5]);

        let zero = compute_bloom_mips(0, 0, 5);
        assert!(!zero.is_empty());
        assert!(zero.iter().all(|&(w, h)| w >= 1 && h >= 1));
    }

    #[test]
    fn compute_bloom_mips_halves_1080p_across_five_levels() {
        assert_eq!(
            compute_bloom_mips(1920, 1080, 5),
            vec![(960, 540), (480, 270), (240, 135), (120, 67), (60, 33)]
        );
    }

    #[test]
    fn plan_post_passes_handles_direct_upscale_supersample_hdr_and_fxaa() {
        let default_cfg = GraphicsConfig::default();
        let default_plan = plan_post_passes(&default_cfg, (1920, 1080), (1920, 1080));
        assert!(default_plan.tonemap_direct_to_swapchain);
        assert!(!default_plan.needs_upscale);
        assert!(!default_plan.needs_fxaa);
        assert!(!default_plan.needs_rcas);
        assert!(!default_plan.needs_bloom);
        assert_eq!(default_plan.bloom_mip_count, 0);

        let subnative_fsr = GraphicsConfig {
            render_scale: 0.75,
            upscaling: UpscalingMode::Fsr1,
            sharpness: 0.3,
            ..default_cfg
        };
        let subnative_plan = plan_post_passes(&subnative_fsr, (1440, 810), (1920, 1080));
        assert!(!subnative_plan.tonemap_direct_to_swapchain);
        assert!(subnative_plan.needs_upscale);
        assert!(subnative_plan.use_fsr1_easu);
        assert!(subnative_plan.needs_rcas);

        let supersampled = GraphicsConfig {
            render_scale: 1.5,
            upscaling: UpscalingMode::Fsr1,
            ..default_cfg
        };
        let supersample_plan = plan_post_passes(&supersampled, (2880, 1620), (1920, 1080));
        assert!(supersample_plan.needs_upscale);
        assert!(!supersample_plan.use_fsr1_easu);

        let ldr_bloom = GraphicsConfig {
            hdr: false,
            bloom: BloomQuality::High,
            ..default_cfg
        };
        let ldr_bloom_plan = plan_post_passes(&ldr_bloom, (1920, 1080), (1920, 1080));
        assert!(!ldr_bloom_plan.needs_bloom);
        assert_eq!(ldr_bloom_plan.bloom_mip_count, 0);

        let msaa_fxaa_hdr_bloom = GraphicsConfig {
            hdr: true,
            bloom: BloomQuality::High,
            anti_aliasing: AntiAliasing::Msaa4xFxaa,
            ..default_cfg
        };
        let full_plan = plan_post_passes(&msaa_fxaa_hdr_bloom, (1920, 1080), (1920, 1080));
        assert!(full_plan.needs_bloom);
        assert_eq!(full_plan.bloom_mip_count, 5);
        assert!(full_plan.needs_fxaa);
        assert!(!full_plan.tonemap_direct_to_swapchain);
    }

    #[test]
    fn post_uniform_is_16_byte_aligned() {
        assert_eq!(std::mem::size_of::<PostUniform>(), 80);
        assert_eq!(std::mem::size_of::<PostUniform>() % 16, 0);
        assert_eq!(std::mem::align_of::<PostUniform>() % 4, 0);
    }

    #[test]
    fn wgsl_post_shaders_expose_entry_points_and_key_algorithms() {
        for shader in [
            BLOOM_PREFILTER_WGSL,
            BLOOM_DOWNSAMPLE_WGSL,
            BLOOM_UPSAMPLE_WGSL,
            TONEMAP_GRADE_WGSL,
            UPSCALE_EASU_WGSL,
            UPSCALE_BILINEAR_WGSL,
            FXAA_WGSL,
            RCAS_WGSL,
        ] {
            assert!(shader.contains("fn vs_main("));
            assert!(shader.contains("fn fs_main("));
        }

        assert!(TONEMAP_GRADE_WGSL.contains("ACES"));
        assert!(TONEMAP_GRADE_WGSL.contains("AgX"));
        assert!(TONEMAP_GRADE_WGSL.contains("Reinhard"));
        assert!(UPSCALE_EASU_WGSL.contains("EASU"));
        assert!(RCAS_WGSL.contains("RCAS"));
        assert!(RCAS_WGSL.contains("-0.1875"));
        assert!(RCAS_WGSL.contains("max(1.0 + 4.0 * lobe, 1e-5)"));
        assert!(FXAA_WGSL.contains("FXAA"));
    }

    #[test]
    fn wgsl_post_shaders_parse_and_validate_with_naga() {
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        for (name, source) in [
            ("BLOOM_PREFILTER_WGSL", BLOOM_PREFILTER_WGSL),
            ("BLOOM_DOWNSAMPLE_WGSL", BLOOM_DOWNSAMPLE_WGSL),
            ("BLOOM_UPSAMPLE_WGSL", BLOOM_UPSAMPLE_WGSL),
            ("TONEMAP_GRADE_WGSL", TONEMAP_GRADE_WGSL),
            ("UPSCALE_EASU_WGSL", UPSCALE_EASU_WGSL),
            ("UPSCALE_BILINEAR_WGSL", UPSCALE_BILINEAR_WGSL),
            ("FXAA_WGSL", FXAA_WGSL),
            ("RCAS_WGSL", RCAS_WGSL),
        ] {
            let module = wgpu::naga::front::wgsl::parse_str(source).unwrap_or_else(|err| {
                panic!("{name} failed WGSL parse: {}", err.emit_to_string(source))
            });
            validator
                .validate(&module)
                .unwrap_or_else(|err| panic!("{name} failed naga validation: {err:?}"));
        }
    }

    #[test]
    fn bloom_and_upscale_edge_cases_and_uniform_encoding() {
        assert!(compute_bloom_mips(1920, 1080, 0).is_empty());

        let tiny_plan = plan_post_passes(
            &GraphicsConfig {
                render_scale: 0.5,
                upscaling: UpscalingMode::Fsr1,
                ..GraphicsConfig::default()
            },
            (1, 1),
            (1, 1),
        );
        assert!(!tiny_plan.needs_upscale);
        assert!(!tiny_plan.use_fsr1_easu);
        assert!(tiny_plan.tonemap_direct_to_swapchain);

        let bilinear_subnative = plan_post_passes(
            &GraphicsConfig {
                render_scale: 0.75,
                upscaling: UpscalingMode::Bilinear,
                ..GraphicsConfig::default()
            },
            (1440, 810),
            (1920, 1080),
        );
        assert!(bilinear_subnative.needs_upscale);
        assert!(!bilinear_subnative.use_fsr1_easu);

        for (quality, expected_mips) in [
            (BloomQuality::Low, 3),
            (BloomQuality::Medium, 4),
            (BloomQuality::High, 5),
        ] {
            let plan = plan_post_passes(
                &GraphicsConfig {
                    hdr: true,
                    bloom: quality,
                    ..GraphicsConfig::default()
                },
                (1920, 1080),
                (1920, 1080),
            );
            assert!(plan.needs_bloom);
            assert_eq!(plan.bloom_mip_count, expected_mips);
            assert!(plan.tonemap_direct_to_swapchain);
        }

        // LDR forces tonemap_mode = 0.0 and bloom_intensity = 0.0 even if configured.
        let ldr_uniform = PostUniform::for_pass(
            (1440, 810),
            (1920, 1080),
            &GraphicsConfig {
                hdr: false,
                tonemap: TonemapMode::Agx,
                bloom: BloomQuality::High,
                vignette: VignetteQuality::Medium,
                gamma: 1.25,
                sharpness: 0.4,
                ..GraphicsConfig::default()
            },
            false,
            true,
        );
        assert_eq!(ldr_uniform.grade_params[0], 0.0);
        assert_eq!(ldr_uniform.bloom_params[2], 0.0);
        assert_eq!(ldr_uniform.grade_params[1], 1.25);
        assert_eq!(ldr_uniform.grade_params[2], 0.45);
        assert_eq!(ldr_uniform.grade_params[3], 0.4);
        assert_eq!(ldr_uniform.flags[0], 0.0);
        assert_eq!(ldr_uniform.flags[1], 1.0);

        let hdr_uniform = PostUniform::for_pass(
            (1920, 1080),
            (1920, 1080),
            &GraphicsConfig {
                hdr: true,
                tonemap: TonemapMode::Agx,
                bloom: BloomQuality::High,
                vignette: VignetteQuality::Low,
                ..GraphicsConfig::default()
            },
            true,
            true,
        );
        assert_eq!(hdr_uniform.grade_params[0], 3.0);
        assert!(hdr_uniform.bloom_params[2] > 0.0);
        assert_eq!(hdr_uniform.grade_params[2], 0.25);
        assert_eq!(hdr_uniform.flags[0], 1.0);
    }

    #[test]
    fn easu_guards_zero_gradient_division_and_encode_uses_graph_swapchain_format() {
        assert!(
            UPSCALE_EASU_WGSL.contains("abs(dir_x) / max(len_x, 1e-5)"),
            "fsr1_easu_set must guard len_x denominator before dividing inside select"
        );
        assert!(
            UPSCALE_EASU_WGSL.contains("abs(dir_y) / max(len_y, 1e-5)"),
            "fsr1_easu_set must guard len_y denominator before dividing inside select"
        );

        let src = include_str!("post.rs");
        let encode_body = src
            .split("pub fn encode_post_passes(")
            .nth(1)
            .expect("post.rs must define encode_post_passes")
            .split("pub const BLOOM_PREFILTER_WGSL")
            .next()
            .expect("encode_post_passes must precede shaders");
        assert!(
            encode_body.contains("self.swapchain_format.is_srgb()"),
            "encode_post_passes must query self.swapchain_format.is_srgb()"
        );
        assert!(
            !encode_body.contains("ctx.config.format.is_srgb()"),
            "encode_post_passes must not use ctx.config.format.is_srgb()"
        );
    }
}
