use std::ffi::CStr;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use half::f16;
use smithay_liquid_glass::{
    builtin_shaders, bytes_to_spv_words, BackdropMipPyramid, GlassInstance, GlassRendererConfig,
    GlassRuntimeConfig, HardwareCapabilities, LiquidGlassRenderer, PhysicalRect,
    ResolvedRuntimeConfig, SweepWaveParams, VulkanPipelineCache, WaveSweepRenderer,
};

use crate::dmabuf::{
    import_dmabuf_to_vulkan_with_options, DmaBufBufferData, ImportedDmaBufImage,
};

const OVERLAY_VERT_SPV_BYTES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/spv/surface_overlay.vert.spv"));
const OVERLAY_FRAG_SPV_BYTES: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/spv/surface_overlay.frag.spv"));

/// 局部脏矩形面积占全屏比例默认阈值（低于阈值启用子矩形纹理上传 + Tile-Scoped 13-Tap Compute Mip）
pub const PARTIAL_DAMAGE_AREA_THRESHOLD: f32 =
    smithay_liquid_glass::DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD;

/// 将 Wayland `wl_surface.damage_buffer` 列表合并为对齐后的单个有效脏矩形（使用默认阈值）。
pub fn merge_damage_rect(
    rects: &[PhysicalRect],
    width: u32,
    height: u32,
    align_even: bool,
) -> Option<vk::Rect2D> {
    merge_damage_rect_with_threshold(
        rects,
        width,
        height,
        align_even,
        PARTIAL_DAMAGE_AREA_THRESHOLD,
    )
}

/// 使用显式 `threshold`（`0.0..=1.05`）合并 Wayland 脏矩形；
/// 若覆盖面积比例 `>= threshold`，返回 `None` 自动切换为全屏连续上传与全屏 Mip。
pub fn merge_damage_rect_with_threshold(
    rects: &[PhysicalRect],
    width: u32,
    height: u32,
    align_even: bool,
    threshold: f32,
) -> Option<vk::Rect2D> {
    if rects.is_empty() || width == 0 || height == 0 || threshold <= 0.0 {
        return None;
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    let wi = width as i32;
    let hi = height as i32;

    for r in rects {
        if r.width <= 0 || r.height <= 0 {
            continue;
        }
        let x0 = r.x.clamp(0, wi);
        let y0 = r.y.clamp(0, hi);
        let x1 = r.x.saturating_add(r.width).clamp(0, wi);
        let y1 = r.y.saturating_add(r.height).clamp(0, hi);
        if x1 > x0 && y1 > y0 {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
    }
    if min_x >= max_x || min_y >= max_y {
        return None;
    }
    if align_even {
        min_x &= !1;
        min_y &= !1;
        max_x = (max_x + 1) & !1;
        max_y = (max_y + 1) & !1;
        max_x = max_x.min(wi);
        max_y = max_y.min(hi);
    }
    let rw = (max_x - min_x) as u32;
    let rh = (max_y - min_y) as u32;
    let area_ratio = (rw as f64 * rh as f64) / (width as f64 * height as f64);
    if area_ratio >= threshold as f64 {
        return None;
    }
    Some(vk::Rect2D {
        offset: vk::Offset2D { x: min_x, y: min_y },
        extent: vk::Extent2D {
            width: rw,
            height: rh,
        },
    })
}

fn build_u8_to_f16_lut() -> [u16; 256] {
    let mut lut = [0u16; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = f16::from_f32(i as f32 / 255.0).to_bits();
    }
    lut
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Atmosphere {
    Glacier,
    Alabaster,
    Obsidian,
    ShowcaseStudio,
    GalleryLight,
    GalleryDark,
}

impl Atmosphere {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "alabaster" | "light" => Self::Alabaster,
            "obsidian" | "dark" | "night" => Self::Obsidian,
            "studio" | "showcase" | "buttons" => Self::ShowcaseStudio,
            "gallery" | "gallery-light" | "kit" => Self::GalleryLight,
            "gallery-dark" | "kit-dark" => Self::GalleryDark,
            _ => Self::Glacier,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct OverlayPush {
    screen_size: [f32; 2],
    origin: [f32; 2],
    size: [f32; 2],
    uv_scale: [f32; 2],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CompositePassReport {
    pub ran_downsample: bool,
    pub used_partial_mip: bool,
    pub used_partial_overlay: bool,
    pub used_underlay_dmabuf: bool,
    pub mip_dirty_area_pct: f32,
}

/// 「玻璃夹层」内嵌图标纹理输入（`z_glass_shell_v1` v4 `uInnerContent`）：
/// 不进入 13-Tap 模糊金字塔，在 `liquid_glass.frag` 中按深度系数 `k ∈ (0.3, 0.7)` 独立清晰折射并位于菲涅尔高光之下。
#[derive(Clone, Copy, Default)]
pub struct InnerContentInput<'a> {
    pub seq: u64,
    pub bgra: Option<&'a [u8]>,
    pub extent: Option<(u32, u32)>,
    pub dmabuf: Option<&'a DmaBufBufferData>,
    pub damage: &'a [PhysicalRect],
}

#[derive(Debug, Clone)]
pub struct FrameRenderStats {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub mip_extent: (u32, u32),
    pub mip_levels: u32,
    pub glass_panels: usize,
    pub ssbo_bytes: usize,
    pub glass_draw_calls: u32,
    pub overlay_draw_calls: u32,
    pub wave_draw_calls: u32,
    pub ran_downsample_pass: bool,
    pub used_partial_mip: bool,
    pub used_partial_overlay: bool,
    pub used_dmabuf: bool,
    pub used_underlay_dmabuf: bool,
    pub mip_dirty_area_pct: f32,
    pub gpu_ms: f64,
}

/// 单个 Wayland 表面单次 Instanced Draw 支持的最大液态玻璃面板容量
pub const MAX_GLASS_INSTANCES: usize = 512;

pub fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_filter: u32,
    flags: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..props.memory_type_count).find(|&i| {
        (type_filter & (1 << i)) != 0
            && props.memory_types[i as usize].property_flags.contains(flags)
    })
}

unsafe fn try_create_host_buffer(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    size: vk::DeviceSize,
    usage: vk::BufferUsageFlags,
) -> Result<(vk::Buffer, vk::DeviceMemory), vk::Result> {
    if size == 0 {
        return Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
    }
    let info = vk::BufferCreateInfo::default()
        .size(size)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let buffer = device.create_buffer(&info, None)?;
    let reqs = device.get_buffer_memory_requirements(buffer);
    let mem_props = instance.get_physical_device_memory_properties(phys_dev);
    let Some(mem_type) = find_memory_type(
        &mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    ) else {
        device.destroy_buffer(buffer, None);
        return Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
    };
    let alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    let memory = match device.allocate_memory(&alloc, None) {
        Ok(m) => m,
        Err(e) => {
            device.destroy_buffer(buffer, None);
            return Err(e);
        }
    };
    if let Err(e) = device.bind_buffer_memory(buffer, memory, 0) {
        device.destroy_buffer(buffer, None);
        device.free_memory(memory, None);
        return Err(e);
    }
    Ok((buffer, memory))
}

unsafe fn try_create_2d_image(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    width: u32,
    height: u32,
    format: vk::Format,
    usage: vk::ImageUsageFlags,
) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView), vk::Result> {
    if width == 0 || height == 0 {
        return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
    }
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    let image = device.create_image(&info, None)?;
    let reqs = device.get_image_memory_requirements(image);
    let mem_props = instance.get_physical_device_memory_properties(phys_dev);
    let Some(mem_type) = find_memory_type(
        &mem_props,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    ) else {
        device.destroy_image(image, None);
        return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
    };
    let memory = match device.allocate_memory(
        &vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type),
        None,
    ) {
        Ok(m) => m,
        Err(e) => {
            device.destroy_image(image, None);
            return Err(e);
        }
    };
    if let Err(e) = device.bind_image_memory(image, memory, 0) {
        device.destroy_image(image, None);
        device.free_memory(memory, None);
        return Err(e);
    }
    let view = match device.create_image_view(
        &vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            }),
        None,
    ) {
        Ok(v) => v,
        Err(e) => {
            device.destroy_image(image, None);
            device.free_memory(memory, None);
            return Err(e);
        }
    };
    Ok((image, memory, view))
}

/// 生成高动态光学环境光场（专为液态玻璃边缘曲率折射调校）
pub fn generate_atmosphere_backdrop(
    width: u32,
    height: u32,
    atmosphere: Atmosphere,
    phase: f32,
) -> (Vec<u8>, Vec<u8>) {
    let pixel_count = (width * height) as usize;
    let mut bgra8 = vec![0u8; pixel_count * 4];
    let mut rgba16f = vec![0u8; pixel_count * 8];
    let wf = width as f32;
    let hf = height as f32;

    for y in 0..height {
        let v = (y as f32 + 0.5) / hf;
        for x in 0..width {
            let u = (x as f32 + 0.5) / wf;

            let wave1 = (u * 6.8 + (v * 4.2 + phase).sin() * 0.85 + v * 2.1).sin();
            let ribbon1 = (1.0 - wave1.abs()).powf(4.6);
            let wave2 = (u * 10.6 - (v * 5.8 - phase * 0.7).cos() * 0.72 - v * 3.4).cos();
            let ribbon2 = (1.0 - wave2.abs()).powf(6.2);

            let d1 = ((u - 0.18).powi(2) * 1.45 + (v - 0.24).powi(2)).sqrt();
            let orb1 = (-d1 * d1 * 5.4).exp();

            let d2 = ((u - 0.82).powi(2) * 1.35 + (v - 0.30).powi(2)).sqrt();
            let orb2 = (-d2 * d2 * 4.6).exp();

            let d3 = ((u - 0.52).powi(2) * 1.15 + (v - 0.82).powi(2)).sqrt();
            let orb3 = (-d3 * d3 * 4.5).exp();

            let (r, g, b) = match atmosphere {
                Atmosphere::Alabaster => {
                    let br = 0.84 + 0.11 * (1.0 - v) + 0.03 * u;
                    let bg = 0.89 + 0.08 * (1.0 - v);
                    let bb = 0.94 + 0.05 * u;
                    (
                        (br + orb1 * 0.16 - orb2 * 0.12 + orb3 * 0.12 - ribbon1 * 0.14 + ribbon2 * 0.12)
                            .clamp(0.0, 1.0),
                        (bg + orb1 * 0.06 + orb2 * 0.03 + orb3 * 0.05 + ribbon1 * 0.02 + ribbon2 * 0.05)
                            .clamp(0.0, 1.0),
                        (bb - orb1 * 0.05 + orb2 * 0.08 - orb3 * 0.03 + ribbon1 * 0.10 - ribbon2 * 0.04)
                            .clamp(0.0, 1.0),
                    )
                }
                Atmosphere::Obsidian => {
                    let br = 0.02 + 0.04 * (1.0 - v);
                    let bg = 0.06 + 0.09 * (1.0 - v);
                    let bb = 0.09 + 0.12 * (1.0 - v);
                    (
                        (br + orb1 * 0.45 + orb2 * 0.06 + orb3 * 0.18 + ribbon1 * 0.16 + ribbon2 * 0.34)
                            .clamp(0.0, 1.0),
                        (bg + orb1 * 0.25 + orb2 * 0.34 + orb3 * 0.26 + ribbon1 * 0.38 + ribbon2 * 0.22)
                            .clamp(0.0, 1.0),
                        (bb + orb1 * 0.12 + orb2 * 0.40 + orb3 * 0.30 + ribbon1 * 0.42 + ribbon2 * 0.12)
                            .clamp(0.0, 1.0),
                    )
                }
                Atmosphere::ShowcaseStudio => {
                    // 对齐 liquidglass.onemorethink.dev/docs/button 评测舞台：
                    // 浅灰画布 + 顶部柔淡 32px 标尺网格（供 Play 按钮弯曲折射）+ 5 枚 #FF6B35 珊瑚橙测试圆盘
                    let mut r = 0.922f32;
                    let mut g = 0.926f32;
                    let mut b = 0.932f32;

                    let xf = x as f32;
                    let yf = y as f32;

                    // 1. 顶部两个 Play 按钮背后的径向渐隐 32px 精细网格
                    for &(gx, gy) in &[(490.0f32, 198.0f32), (950.0f32, 198.0f32)] {
                        let dx = (xf - gx) / 210.0;
                        let dy = (yf - gy) / 115.0;
                        let rad = (dx * dx + dy * dy).sqrt();
                        if rad < 1.0 {
                            let fade = (1.0 - rad).powf(1.4);
                            let line_x = (xf % 32.0).abs() < 1.0;
                            let line_y = (yf % 32.0).abs() < 1.0;
                            if line_x || line_y {
                                let k = 0.14 * fade;
                                r *= 1.0 - k;
                                g *= 1.0 - k;
                                b *= 1.0 - k;
                            }
                        }
                    }

                    // 2. tint 0 / 0.25 / 0.5 / 0.75 / 1 按钮背后的 #FF6B35 珊瑚橙参考圆盘
                    let disc_y = 534.0f32;
                    let disc_r = 38.0f32;
                    for &cx in &[376.0f32, 534.0, 692.0, 850.0, 1008.0] {
                        let d = ((xf - cx).powi(2) + (yf - disc_y).powi(2)).sqrt();
                        let cov = (disc_r + 0.75 - d).clamp(0.0, 1.0);
                        if cov > 0.0 {
                            r = r * (1.0 - cov) + 1.00 * cov;
                            g = g * (1.0 - cov) + 0.42 * cov;
                            b = b * (1.0 - cov) + 0.21 * cov;
                        }
                    }
                    (r, g, b)
                }
                Atmosphere::GalleryLight => {
                    // 洁净明亮的组件画廊舞台：#EEF0F4 柔和渐变 + 极淡 32px 光学标尺微网格（无固定干扰斑点，确保每个组件曲率折射清晰可见）
                    let mut r = 0.935 + 0.025 * (1.0 - v) - 0.01 * u;
                    let mut g = 0.942 + 0.022 * (1.0 - v);
                    let mut b = 0.955 + 0.015 * u;
                    let line_x = (x % 32) == 0;
                    let line_y = (y % 32) == 0;
                    if line_x || line_y {
                        r -= 0.032;
                        g -= 0.032;
                        b -= 0.028;
                    }
                    (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0))
                }
                Atmosphere::GalleryDark => {
                    let mut r = 0.055 + 0.035 * (1.0 - v) + orb1 * 0.08;
                    let mut g = 0.075 + 0.045 * (1.0 - v) + orb2 * 0.10;
                    let mut b = 0.115 + 0.065 * (1.0 - v) + orb2 * 0.14;
                    let line_x = (x % 32) == 0;
                    let line_y = (y % 32) == 0;
                    if line_x || line_y {
                        r += 0.028;
                        g += 0.034;
                        b += 0.045;
                    }
                    (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0))
                }
                Atmosphere::Glacier => {
                    let br = 0.04 + 0.11 * (1.0 - v) + 0.05 * u;
                    let bg = 0.10 + 0.19 * (1.0 - v) + 0.05 * (1.0 - u);
                    let bb = 0.17 + 0.24 * (1.0 - v) + 0.09 * u;
                    (
                        (br + orb1 * 0.66 + orb2 * 0.12 + orb3 * 0.38 + ribbon1 * 0.26 + ribbon2 * 0.46)
                            .clamp(0.0, 1.0),
                        (bg + orb1 * 0.42 + orb2 * 0.50 + orb3 * 0.32 + ribbon1 * 0.54 + ribbon2 * 0.40)
                            .clamp(0.0, 1.0),
                        (bb + orb1 * 0.24 + orb2 * 0.66 + orb3 * 0.22 + ribbon1 * 0.68 + ribbon2 * 0.26)
                            .clamp(0.0, 1.0),
                    )
                }
            };

            let idx4 = ((y * width + x) * 4) as usize;
            bgra8[idx4] = (b * 255.0).round() as u8;
            bgra8[idx4 + 1] = (g * 255.0).round() as u8;
            bgra8[idx4 + 2] = (r * 255.0).round() as u8;
            bgra8[idx4 + 3] = 255;

            let idx8 = ((y * width + x) * 8) as usize;
            rgba16f[idx8..idx8 + 2].copy_from_slice(&f16::from_f32(r).to_le_bytes());
            rgba16f[idx8 + 2..idx8 + 4].copy_from_slice(&f16::from_f32(g).to_le_bytes());
            rgba16f[idx8 + 4..idx8 + 6].copy_from_slice(&f16::from_f32(b).to_le_bytes());
            rgba16f[idx8 + 6..idx8 + 8].copy_from_slice(&f16::from_f32(1.0).to_le_bytes());
        }
    }

    (bgra8, rgba16f)
}

/// 2D 表面纹理合成管线：
/// - `blend_enable = false`：用于 Pass 1 VRAM 背景直绘（配合 `LOAD_OP_DONT_CARE`，零 PCIe 冗余传输 & ARM TBDR 零 Tile DRAM 读取）
/// - `blend_enable = true`：用于 Pass 4 Wayland `wl_surface` 透明前景 UI 层 Premultiplied Alpha 合成
///
/// 支持多帧并发环形暂存槽（`staging_slots = 1..=3`）与局部脏矩形子区上传（`vkCmdCopyBufferToImage` sub-rect）。
struct SurfaceOverlayPipeline {
    device: ash::Device,
    descriptor_set_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: Vec<vk::DescriptorSet>,
    sampler: vk::Sampler,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    vert_module: vk::ShaderModule,
    frag_module: vk::ShaderModule,

    surface_image: vk::Image,
    surface_memory: vk::DeviceMemory,
    surface_view: vk::ImageView,
    img_usage: vk::ImageUsageFlags,
    staging_buffer: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    staging_ptr: *mut u8,
    staging_size: usize,
    staging_slots: usize,
    width: u32,
    height: u32,
    /// 当前有效内容宽高（`<= width/height`），支持复用更大后备纹理与 UV 裁剪，防交替尺寸每帧 `device_wait_idle` 停顿
    active_width: u32,
    active_height: u32,
    /// 连续缩容防抖帧计数器（仅在后备面积长期远超实际内容面积时触发缩容回收显存）
    shrink_streak: u32,
    uploaded_seq: u64,
    image_initialized: bool,
    /// 按 `frame_slot` 独立持有的外部零拷贝 DMA-BUF 引用（仅在该 slot 的 `in_flight` Fence 完成后被覆写释放，彻底消除热路径 `device_wait_idle`！）
    slot_dmabufs: Vec<Option<Arc<ImportedDmaBufImage>>>,
    slot_using_external: Vec<bool>,
    /// 最近一次导入的 `(commit_seq, ImportedDmaBufImage)` 缓存：同一 seq 多帧重绘零重复导入
    cached_dmabuf_seq: u64,
    cached_dmabuf: Option<Arc<ImportedDmaBufImage>>,
}

impl SurfaceOverlayPipeline {
    #[allow(clippy::too_many_arguments)]
    unsafe fn try_new_with_blend(
        instance: &ash::Instance,
        phys_dev: vk::PhysicalDevice,
        device: ash::Device,
        color_format: vk::Format,
        width: u32,
        height: u32,
        blend_enable: bool,
        staging_slots: usize,
        pipeline_cache: vk::PipelineCache,
    ) -> Result<Self, String> {
        struct OverlayInitCleanup {
            device: ash::Device,
            surface_image: Option<vk::Image>,
            surface_memory: Option<vk::DeviceMemory>,
            surface_view: Option<vk::ImageView>,
            staging_buffer: Option<vk::Buffer>,
            staging_memory: Option<vk::DeviceMemory>,
            staging_mapped: bool,
            sampler: Option<vk::Sampler>,
            descriptor_set_layout: Option<vk::DescriptorSetLayout>,
            descriptor_pool: Option<vk::DescriptorPool>,
            pipeline_layout: Option<vk::PipelineLayout>,
            vert_module: Option<vk::ShaderModule>,
            frag_module: Option<vk::ShaderModule>,
            pipeline: Option<vk::Pipeline>,
        }
        impl Drop for OverlayInitCleanup {
            fn drop(&mut self) {
                unsafe {
                    if let Some(p) = self.pipeline {
                        self.device.destroy_pipeline(p, None);
                    }
                    if let Some(m) = self.frag_module {
                        self.device.destroy_shader_module(m, None);
                    }
                    if let Some(m) = self.vert_module {
                        self.device.destroy_shader_module(m, None);
                    }
                    if let Some(pl) = self.pipeline_layout {
                        self.device.destroy_pipeline_layout(pl, None);
                    }
                    if let Some(dp) = self.descriptor_pool {
                        self.device.destroy_descriptor_pool(dp, None);
                    }
                    if let Some(dsl) = self.descriptor_set_layout {
                        self.device.destroy_descriptor_set_layout(dsl, None);
                    }
                    if let Some(s) = self.sampler {
                        self.device.destroy_sampler(s, None);
                    }
                    if let Some(mem) = self.staging_memory {
                        if self.staging_mapped {
                            self.device.unmap_memory(mem);
                        }
                        if let Some(buf) = self.staging_buffer {
                            self.device.destroy_buffer(buf, None);
                        }
                        self.device.free_memory(mem, None);
                    } else if let Some(buf) = self.staging_buffer {
                        self.device.destroy_buffer(buf, None);
                    }
                    if let Some(v) = self.surface_view {
                        self.device.destroy_image_view(v, None);
                    }
                    if let Some(img) = self.surface_image {
                        self.device.destroy_image(img, None);
                    }
                    if let Some(mem) = self.surface_memory {
                        self.device.free_memory(mem, None);
                    }
                }
            }
        }

        let staging_slots = staging_slots.clamp(1, 3);
        let mut cleanup = OverlayInitCleanup {
            device: device.clone(),
            surface_image: None,
            surface_memory: None,
            surface_view: None,
            staging_buffer: None,
            staging_memory: None,
            staging_mapped: false,
            sampler: None,
            descriptor_set_layout: None,
            descriptor_pool: None,
            pipeline_layout: None,
            vert_module: None,
            frag_module: None,
            pipeline: None,
        };

        let mut img_usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        if !blend_enable {
            // backdrop_blit 既支持 TRANSFER_SRC（软渲快速拷贝 & Blit 至 Mip 0），也支持 COLOR_ATTACHMENT（GPU 直绘零拷贝 underlay_dmabuf）
            img_usage |= vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::COLOR_ATTACHMENT;
        }
        let (surface_image, surface_memory, surface_view) = try_create_2d_image(
            instance,
            phys_dev,
            &device,
            width,
            height,
            vk::Format::B8G8R8A8_UNORM,
            img_usage,
        )
        .map_err(|e| format!("create overlay 2D image ({width}x{height}): {e:?}"))?;
        cleanup.surface_image = Some(surface_image);
        cleanup.surface_memory = Some(surface_memory);
        cleanup.surface_view = Some(surface_view);

        let frame_bytes = (width as vk::DeviceSize)
            .checked_mul(height as vk::DeviceSize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("overlay frame byte size overflow ({width}x{height})"))?;
        let stage_size = frame_bytes
            .checked_mul(staging_slots as vk::DeviceSize)
            .ok_or_else(|| format!("overlay staging size overflow ({width}x{height})"))?;
        let stage_size_usize = usize::try_from(stage_size)
            .map_err(|_| format!("overlay staging size exceeds usize ({stage_size})"))?;
        let (staging_buffer, staging_memory) = try_create_host_buffer(
            instance,
            phys_dev,
            &device,
            stage_size,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .map_err(|e| format!("create overlay staging buffer ({stage_size} bytes): {e:?}"))?;
        cleanup.staging_buffer = Some(staging_buffer);
        cleanup.staging_memory = Some(staging_memory);

        let staging_ptr = device
            .map_memory(staging_memory, 0, stage_size, vk::MemoryMapFlags::empty())
            .map_err(|e| format!("map overlay staging memory: {e:?}"))?
            as *mut u8;
        cleanup.staging_mapped = true;
        std::ptr::write_bytes(staging_ptr, 0, stage_size_usize);

        let sampler = device
            .create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
            .map_err(|e| format!("create overlay sampler: {e:?}"))?;
        cleanup.sampler = Some(sampler);

        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let descriptor_set_layout = device
            .create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )
            .map_err(|e| format!("create overlay descriptor set layout: {e:?}"))?;
        cleanup.descriptor_set_layout = Some(descriptor_set_layout);

        let pool_sizes = [vk::DescriptorPoolSize {
            ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: staging_slots as u32,
        }];
        let descriptor_pool = device
            .create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .pool_sizes(&pool_sizes)
                    .max_sets(staging_slots as u32),
                None,
            )
            .map_err(|e| format!("create overlay descriptor pool: {e:?}"))?;
        cleanup.descriptor_pool = Some(descriptor_pool);

        let layouts = vec![descriptor_set_layout; staging_slots];
        let descriptor_sets = device
            .allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(descriptor_pool)
                    .set_layouts(&layouts),
            )
            .map_err(|e| format!("allocate overlay descriptor sets: {e:?}"))?;

        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(surface_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        for &ds in &descriptor_sets {
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info)],
                &[],
            );
        }

        let push_range = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX)
            .offset(0)
            .size(std::mem::size_of::<OverlayPush>() as u32)];
        let pipeline_layout = device
            .create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(std::slice::from_ref(&descriptor_set_layout))
                    .push_constant_ranges(&push_range),
                None,
            )
            .map_err(|e| format!("create overlay pipeline layout: {e:?}"))?;
        cleanup.pipeline_layout = Some(pipeline_layout);

        let vert_words = bytes_to_spv_words(OVERLAY_VERT_SPV_BYTES)
            .map_err(|e| format!("decode overlay vertex SPIR-V: {e}"))?;
        let frag_words = bytes_to_spv_words(OVERLAY_FRAG_SPV_BYTES)
            .map_err(|e| format!("decode overlay fragment SPIR-V: {e}"))?;
        let vert_module = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vert_words), None)
            .map_err(|e| format!("create overlay vertex shader module: {e:?}"))?;
        cleanup.vert_module = Some(vert_module);
        let frag_module = device
            .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&frag_words), None)
            .map_err(|e| format!("create overlay fragment shader module: {e:?}"))?;
        cleanup.frag_module = Some(frag_module);

        let entry = c"main";
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vert_module)
                .name(entry),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(frag_module)
                .name(entry),
        ];

        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterizer = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);

        let blend_attachment = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(blend_enable)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachment);
        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);

        let color_formats = [color_format];
        let mut rendering_info =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color_formats);

        let gp_info = vk::GraphicsPipelineCreateInfo::default()
            .push_next(&mut rendering_info)
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterizer)
            .multisample_state(&multisample)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(pipeline_layout);

        let pipelines = device
            .create_graphics_pipelines(pipeline_cache, &[gp_info], None)
            .map_err(|(_, e)| format!("create overlay graphics pipeline: {e:?}"))?;
        let pipeline = pipelines
            .into_iter()
            .next()
            .ok_or_else(|| "overlay graphics pipeline creation returned empty list".to_string())?;
        cleanup.pipeline = Some(pipeline);

        std::mem::forget(cleanup);
        Ok(Self {
            device,
            descriptor_set_layout,
            descriptor_pool,
            descriptor_sets,
            sampler,
            pipeline_layout,
            pipeline,
            vert_module,
            frag_module,
            surface_image,
            surface_memory,
            surface_view,
            img_usage,
            staging_buffer,
            staging_memory,
            staging_ptr,
            staging_size: stage_size_usize,
            staging_slots,
            width,
            height,
            active_width: width,
            active_height: height,
            shrink_streak: 0,
            uploaded_seq: 0,
            image_initialized: false,
            slot_dmabufs: (0..staging_slots).map(|_| None).collect(),
            slot_using_external: vec![false; staging_slots],
            cached_dmabuf_seq: 0,
            cached_dmabuf: None,
        })
    }

    unsafe fn update_slot_descriptor_view(&self, slot: usize, view: vk::ImageView) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(self.sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        self.device.update_descriptor_sets(
            &[vk::WriteDescriptorSet::default()
                .dst_set(self.descriptor_sets[slot])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)],
            &[],
        );
    }

    fn slot_uses_external(&self, slot_idx: usize) -> bool {
        self.slot_using_external[slot_idx % self.staging_slots]
    }

    fn is_renderable(&self, slot_idx: usize) -> bool {
        self.slot_uses_external(slot_idx) || self.image_initialized
    }
}

/// 两阶段后备纹理缩放的预构建载体：未提交前 `Drop` 自动释放全部新建 Vulkan 句柄，绝不破坏旧后备纹理。
struct StagedOverlayBacking {
    device: ash::Device,
    surface_image: Option<vk::Image>,
    surface_memory: Option<vk::DeviceMemory>,
    surface_view: Option<vk::ImageView>,
    staging_buffer: Option<vk::Buffer>,
    staging_memory: Option<vk::DeviceMemory>,
    staging_ptr: *mut u8,
    staging_mapped: bool,
    staging_size: usize,
    width: u32,
    height: u32,
}

impl Drop for StagedOverlayBacking {
    fn drop(&mut self) {
        unsafe {
            if let Some(sm) = self.staging_memory.take() {
                if self.staging_mapped {
                    self.device.unmap_memory(sm);
                }
                if let Some(sb) = self.staging_buffer.take() {
                    self.device.destroy_buffer(sb, None);
                }
                self.device.free_memory(sm, None);
            } else if let Some(sb) = self.staging_buffer.take() {
                self.device.destroy_buffer(sb, None);
            }
            if let Some(v) = self.surface_view.take() {
                self.device.destroy_image_view(v, None);
            }
            if let Some(img) = self.surface_image.take() {
                self.device.destroy_image(img, None);
            }
            if let Some(mem) = self.surface_memory.take() {
                self.device.free_memory(mem, None);
            }
        }
    }
}

impl SurfaceOverlayPipeline {
    /// 两阶段缩放阶段一（可失败预构建）：不修改 `self`，失败时自动释放全部新分配句柄。
    unsafe fn prepare_resize_backing(
        &self,
        instance: &ash::Instance,
        phys_dev: vk::PhysicalDevice,
        new_w: u32,
        new_h: u32,
        max_dim: u32,
    ) -> Result<Option<StagedOverlayBacking>, vk::Result> {
        if new_w == 0 || new_h == 0 || new_w > max_dim || new_h > max_dim {
            return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        }
        if self.width == new_w && self.height == new_h {
            return Ok(None);
        }
        let frame_bytes = (new_w as usize)
            .checked_mul(new_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        let stage_size_usize = frame_bytes
            .checked_mul(self.staging_slots)
            .ok_or(vk::Result::ERROR_OUT_OF_HOST_MEMORY)?;
        let stage_size = stage_size_usize as vk::DeviceSize;

        let (new_image, new_memory, new_view) = try_create_2d_image(
            instance,
            phys_dev,
            &self.device,
            new_w,
            new_h,
            vk::Format::B8G8R8A8_UNORM,
            self.img_usage,
        )?;
        let mut staged = StagedOverlayBacking {
            device: self.device.clone(),
            surface_image: Some(new_image),
            surface_memory: Some(new_memory),
            surface_view: Some(new_view),
            staging_buffer: None,
            staging_memory: None,
            staging_ptr: std::ptr::null_mut(),
            staging_mapped: false,
            staging_size: stage_size_usize,
            width: new_w,
            height: new_h,
        };
        let (new_stage_buf, new_stage_mem) = try_create_host_buffer(
            instance,
            phys_dev,
            &self.device,
            stage_size,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )?;
        staged.staging_buffer = Some(new_stage_buf);
        staged.staging_memory = Some(new_stage_mem);
        let new_stage_ptr = self.device.map_memory(
            new_stage_mem,
            0,
            stage_size,
            vk::MemoryMapFlags::empty(),
        )? as *mut u8;
        staged.staging_ptr = new_stage_ptr;
        staged.staging_mapped = true;
        std::ptr::write_bytes(new_stage_ptr, 0, stage_size_usize);
        Ok(Some(staged))
    }

    /// 两阶段缩放阶段二（不可失败原子提交）：将预构建资源换入 `self` 并销毁旧句柄。
    unsafe fn commit_resize_backing(&mut self, mut staged: StagedOverlayBacking) {
        let (
            Some(new_image),
            Some(new_memory),
            Some(new_view),
            Some(new_stage_buf),
            Some(new_stage_mem),
        ) = (
            staged.surface_image.take(),
            staged.surface_memory.take(),
            staged.surface_view.take(),
            staged.staging_buffer.take(),
            staged.staging_memory.take(),
        )
        else {
            return;
        };
        let new_stage_ptr = staged.staging_ptr;
        let stage_size_usize = staged.staging_size;
        let new_w = staged.width;
        let new_h = staged.height;
        staged.staging_mapped = false;

        // 先将全部槽位描述符切换至新视图，再安全释放旧外部 DMA-BUF 与旧图像/暂存缓冲
        for slot in 0..self.staging_slots {
            self.update_slot_descriptor_view(slot, new_view);
            self.slot_dmabufs[slot] = None;
            self.slot_using_external[slot] = false;
        }
        self.cached_dmabuf = None;
        self.cached_dmabuf_seq = 0;

        let old_stage_mem = std::mem::replace(&mut self.staging_memory, new_stage_mem);
        let old_stage_buf = std::mem::replace(&mut self.staging_buffer, new_stage_buf);
        self.staging_ptr = new_stage_ptr;
        self.staging_size = stage_size_usize;
        let old_view = std::mem::replace(&mut self.surface_view, new_view);
        let old_image = std::mem::replace(&mut self.surface_image, new_image);
        let old_mem = std::mem::replace(&mut self.surface_memory, new_memory);

        self.device.unmap_memory(old_stage_mem);
        self.device.destroy_buffer(old_stage_buf, None);
        self.device.free_memory(old_stage_mem, None);
        self.device.destroy_image_view(old_view, None);
        self.device.destroy_image(old_image, None);
        self.device.free_memory(old_mem, None);

        self.width = new_w;
        self.height = new_h;
        self.active_width = new_w;
        self.active_height = new_h;
        self.shrink_streak = 0;
        self.uploaded_seq = 0;
        self.image_initialized = false;
    }

    /// 当命令缓冲录制完毕但 `end_command_buffer` / `reset_fences` / `queue_submit` 失败时调用：
    /// 清空 `cached_dmabuf_seq` / `cached_dmabuf`，确保下帧不会错误认为 `PREINITIALIZED -> SHADER_READ_ONLY_OPTIMAL` 屏障已执行。
    fn invalidate_dmabuf_cache(&mut self) {
        self.cached_dmabuf = None;
        self.cached_dmabuf_seq = 0;
    }

    /// 零管线重编可恢复重建后备纹理与多槽 Staging 缓冲（调用方必须先确保 GPU 队列空闲）。
    /// 若新尺寸超限或显存/主机内存不足，自动清理中间对象并保留旧后备资源完好无损，永不 Panic。
    unsafe fn resize_backing(
        &mut self,
        instance: &ash::Instance,
        phys_dev: vk::PhysicalDevice,
        new_w: u32,
        new_h: u32,
        max_dim: u32,
    ) -> Result<(), vk::Result> {
        if let Some(staged) =
            self.prepare_resize_backing(instance, phys_dev, new_w, new_h, max_dim)?
        {
            self.commit_resize_backing(staged);
        }
        Ok(())
    }

    /// 绑定零拷贝导入的 `zwp_linux_dmabuf_v1` `vk::ImageView` 至指定 `frame_slot`：
    /// - 仅更新该槽位专属 `descriptor_sets[slot]` 并按槽位延迟回收旧 `Arc<ImportedDmaBufImage>`；
    /// - 调用方已等待该槽位 `in_flight` Fence，**彻底移除热路径 `device_wait_idle()`**，保障多帧并发吞吐！
    unsafe fn record_bind_external_dmabuf_slot(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        imported: Arc<ImportedDmaBufImage>,
        is_new_image: bool,
        commit_seq: u64,
    ) {
        let slot = slot_idx % self.staging_slots;
        if is_new_image {
            let barrier = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .old_layout(vk::ImageLayout::PREINITIALIZED)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(imported.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barrier,
            );
        }

        let already_bound = self.slot_using_external[slot]
            && self.slot_dmabufs[slot]
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, &imported));
        if !already_bound {
            self.update_slot_descriptor_view(slot, imported.view);
            self.slot_dmabufs[slot] = Some(Arc::clone(&imported));
            self.slot_using_external[slot] = true;
        }
        self.cached_dmabuf = Some(imported);
        self.cached_dmabuf_seq = commit_seq;
        self.uploaded_seq = commit_seq;
    }

    /// 按需上传整帧或仅上传脏矩形子区（返回是否命中了局部子矩形加速上传）。
    /// 当 `damage` 为 `Some(rect)` 且图像已初始化时，仅紧凑拷贝脏矩形像素并通过子区 `vkCmdCopyBufferToImage` 增量更新 VRAM。
    unsafe fn record_upload_region(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        commit_seq: u64,
        force_upload: bool,
        bgra_pixels: &[u8],
        damage: Option<vk::Rect2D>,
    ) -> bool {
        self.record_upload_region_sized(
            cmd,
            slot_idx,
            commit_seq,
            force_upload,
            self.width,
            self.height,
            bgra_pixels,
            damage,
        )
    }

    /// 支持按容量复用后备纹理的上传接口（`content_w <= self.width && content_h <= self.height`）：
    /// 客户端尺寸微调或来回震荡时直接写入后备图像左上角子区并更新 `active_width/active_height`，
    /// 由 `OverlayPush::uv_scale` 精确裁剪采样区域，**零 `device_wait_idle()`、零重复显存重建**！
    #[allow(clippy::too_many_arguments)]
    unsafe fn record_upload_region_sized(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        commit_seq: u64,
        force_upload: bool,
        content_w: u32,
        content_h: u32,
        bgra_pixels: &[u8],
        damage: Option<vk::Rect2D>,
    ) -> bool {
        let slot = slot_idx % self.staging_slots;
        if self.slot_using_external[slot] {
            self.update_slot_descriptor_view(slot, self.surface_view);
            self.slot_dmabufs[slot] = None;
            self.slot_using_external[slot] = false;
            self.cached_dmabuf = None;
            self.cached_dmabuf_seq = 0;
        }
        if content_w == 0 || content_h == 0 || content_w > self.width || content_h > self.height {
            return false;
        }
        let Some(expected) = (content_w as usize)
            .checked_mul(content_h as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return false;
        };
        let Some(slot_stride) = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return false;
        };
        let content_dim_changed =
            content_w != self.active_width || content_h != self.active_height;
        if !force_upload
            && !content_dim_changed
            && commit_seq == self.uploaded_seq
            && commit_seq != 0
            && self.image_initialized
        {
            return false;
        }
        if bgra_pixels.len() != expected {
            return false;
        }
        let Some(slot_base) = slot.checked_mul(slot_stride) else {
            return false;
        };
        if slot_base
            .checked_add(expected)
            .is_none_or(|end| end > self.staging_size)
        {
            return false;
        }

        let partial = if self.image_initialized && !content_dim_changed {
            damage.filter(|r| {
                r.extent.width > 0
                    && r.extent.height > 0
                    && r.offset.x >= 0
                    && r.offset.y >= 0
                    && (r.offset.x as u32)
                        .checked_add(r.extent.width)
                        .is_some_and(|end| end <= content_w)
                    && (r.offset.y as u32)
                        .checked_add(r.extent.height)
                        .is_some_and(|end| end <= content_h)
            })
        } else {
            None
        };

        let (old_layout, region, used_partial) = if let Some(rect) = partial {
            let x0 = rect.offset.x as usize;
            let y0 = rect.offset.y as usize;
            let rw = rect.extent.width as usize;
            let rh = rect.extent.height as usize;
            let row_bytes = rw * 4;
            let src_stride = (content_w as usize) * 4;
            if slot_base
                .checked_add(rh * row_bytes)
                .is_none_or(|end| end > self.staging_size)
            {
                return false;
            }

            for row in 0..rh {
                let src_off = (y0 + row) * src_stride + x0 * 4;
                let dst_off = slot_base + row * row_bytes;
                std::ptr::copy_nonoverlapping(
                    bgra_pixels.as_ptr().add(src_off),
                    self.staging_ptr.add(dst_off),
                    row_bytes,
                );
            }
            (
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::BufferImageCopy::default()
                    .buffer_offset(slot_base as vk::DeviceSize)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_offset(vk::Offset3D {
                        x: rect.offset.x,
                        y: rect.offset.y,
                        z: 0,
                    })
                    .image_extent(vk::Extent3D {
                        width: rect.extent.width,
                        height: rect.extent.height,
                        depth: 1,
                    }),
                true,
            )
        } else {
            std::ptr::copy_nonoverlapping(
                bgra_pixels.as_ptr(),
                self.staging_ptr.add(slot_base),
                expected,
            );
            let old_l = if self.image_initialized {
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            } else {
                vk::ImageLayout::UNDEFINED
            };
            (
                old_l,
                vk::BufferImageCopy::default()
                    .buffer_offset(slot_base as vk::DeviceSize)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: content_w,
                        height: content_h,
                        depth: 1,
                    }),
                false,
            )
        };

        let (src_access, src_stage) = if old_layout == vk::ImageLayout::UNDEFINED {
            (vk::AccessFlags::empty(), vk::PipelineStageFlags::TOP_OF_PIPE)
        } else {
            (
                vk::AccessFlags::SHADER_READ,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            )
        };
        let to_dst = [vk::ImageMemoryBarrier::default()
            .src_access_mask(src_access)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(old_layout)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .image(self.surface_image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        self.device.cmd_pipeline_barrier(
            cmd,
            src_stage,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_dst,
        );

        let regions = [region];
        self.device.cmd_copy_buffer_to_image(
            cmd,
            self.staging_buffer,
            self.surface_image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
        );

        let to_read = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.surface_image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        self.device.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_read,
        );
        self.active_width = content_w;
        self.active_height = content_h;
        self.uploaded_seq = commit_seq;
        self.image_initialized = true;
        used_partial
    }

    fn active_view_for_slot(&self, slot_idx: usize) -> Option<vk::ImageView> {
        let slot = slot_idx % self.staging_slots;
        if self.slot_using_external[slot] {
            self.slot_dmabufs[slot].as_ref().map(|d| d.view)
        } else if self.image_initialized {
            Some(self.surface_view)
        } else {
            None
        }
    }

    fn uv_scale_for_slot(&self, slot_idx: usize) -> [f32; 2] {
        let slot = slot_idx % self.staging_slots;
        if self.slot_using_external[slot] {
            [1.0, 1.0]
        } else {
            [
                (self.active_width as f32 / self.width.max(1) as f32).clamp(0.0001, 1.0),
                (self.active_height as f32 / self.height.max(1) as f32).clamp(0.0001, 1.0),
            ]
        }
    }

    unsafe fn record_draw_slot(
        &self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        screen_w: f32,
        screen_h: f32,
    ) {
        let slot = slot_idx % self.staging_slots;
        self.device
            .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
        self.device.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::GRAPHICS,
            self.pipeline_layout,
            0,
            &[self.descriptor_sets[slot]],
            &[],
        );
        let uv_scale = self.uv_scale_for_slot(slot);
        let pc = OverlayPush {
            screen_size: [screen_w, screen_h],
            origin: [0.0, 0.0],
            size: [screen_w, screen_h],
            uv_scale,
        };
        self.device.cmd_push_constants(
            cmd,
            self.pipeline_layout,
            vk::ShaderStageFlags::VERTEX,
            0,
            bytemuck::bytes_of(&pc),
        );
        self.device.cmd_draw(cmd, 4, 1, 0, 0);
    }
}

impl Drop for SurfaceOverlayPipeline {
    fn drop(&mut self) {
        self.slot_dmabufs.clear();
        self.cached_dmabuf = None;
        unsafe {
            self.device.unmap_memory(self.staging_memory);
            self.device.destroy_buffer(self.staging_buffer, None);
            self.device.free_memory(self.staging_memory, None);
            self.device.destroy_image_view(self.surface_view, None);
            self.device.destroy_image(self.surface_image, None);
            self.device.free_memory(self.surface_memory, None);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.destroy_shader_module(self.vert_module, None);
            self.device.destroy_shader_module(self.frag_module, None);
            self.device.destroy_descriptor_pool(self.descriptor_pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            self.device.destroy_sampler(self.sampler, None);
        }
    }
}

/// 完整的 Vulkan 1.3 五阶段液态玻璃合成引擎：
///  1. 共享 HDR 背景 + 可选 Wayland Underlay 底层可折射内容写入 mip 0（静态背景仅一次）
///  2. 13-Tap Compute Mip 金字塔降采样（静态背景日常帧成本 = 0）
///  3. 单次 Instanced Draw 渲染全部 Wayland `z_glass_shell_v1` v3 液态玻璃面板（含水滴/颈部/透镜放大/磨砂）
///  4. 单次 Overlay Draw 叠加 Wayland `wl_surface` 透明原生前景 UI 纹理
///  5. 可选全屏 `WaveSweepRenderer` 四色液态折射色波与页面引力 Gather+Ripple 后处理（Pass 5 Mode 0..5）
pub struct VulkanGlassEngine {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub phys_dev: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue_family_idx: u32,
    pub queue: vk::Queue,
    pub device_name: String,
    pub hw_caps: HardwareCapabilities,
    pub runtime_cfg: GlassRuntimeConfig,
    pub resolved_cfg: ResolvedRuntimeConfig,
    pub pipeline_build_ms: f64,
    pub pipeline_cache_loaded_bytes: usize,
    pub pipeline_cache_saved_bytes: usize,
    pub width: u32,
    pub height: u32,
    pub max_image_dim_2d: u32,
    pub color_format: vk::Format,
    /// F-03：默认严格拒绝非内核 DMA-BUF FD；仅在显式测试/开发开关（`LIQUID_GLASS_ALLOW_SW_OPAQUE_FD=1` 或测试配置）
    /// 且确认物理设备为软件 CPU 光栅化器时允许 `OPAQUE_FD` 回退
    pub allow_sw_opaque_fd: bool,

    pipeline_cache: std::mem::ManuallyDrop<VulkanPipelineCache>,
    mip_pyramid: std::mem::ManuallyDrop<BackdropMipPyramid>,
    glass_renderer: std::mem::ManuallyDrop<LiquidGlassRenderer>,
    backdrop_blit: std::mem::ManuallyDrop<SurfaceOverlayPipeline>,
    underlay_dmabuf_pipe: std::mem::ManuallyDrop<SurfaceOverlayPipeline>,
    inner_content: std::mem::ManuallyDrop<SurfaceOverlayPipeline>,
    overlay: std::mem::ManuallyDrop<SurfaceOverlayPipeline>,
    wave_renderer: std::mem::ManuallyDrop<WaveSweepRenderer>,
    /// 记录各帧槽位当前绑定到 `glass_renderer` binding=3 的 `VkImageView` 原始句柄（0=未绑定自定义夹层），避免稳态帧重复 `vkUpdateDescriptorSets`
    inner_bound_view_raw: Vec<u64>,
    /// 记录各帧槽位当前绑定到 `wave_renderer` binding=1 的旧帧快照 `VkImageView` 原始句柄（0=回退到 mip_pyramid），消除首帧 `device_wait_idle`
    prev_frame_bound_view_raw: Vec<u64>,

    base_bgra8: Vec<u8>,
    composited_bgra8: Vec<u8>,
    u8_to_f16_lut: [u16; 256],
    uploaded_underlay_seq: u64,
    backdrop_upload_seq: u64,
    staging_slots: usize,

    mip_stage_buf: vk::Buffer,
    mip_stage_mem: vk::DeviceMemory,
    mip_stage_ptr: *mut u16,
    mip_stage_u16_len: usize,

    offscreen_image: vk::Image,
    offscreen_mem: vk::DeviceMemory,
    offscreen_view: vk::ImageView,
    readback_buf: vk::Buffer,
    readback_mem: vk::DeviceMemory,

    cmd_pool: vk::CommandPool,
    cmd_buf: vk::CommandBuffer,
    fence: vk::Fence,
    backdrop_dirty: bool,
    pyramid_initialized: bool,
    /// 懒分配旧帧快照（仅当客户端发起双内容 Theme Turn `SWEEP_FLAG_CAPTURE_PREV` 时才分配；默认关闭波浪时 0 字节 VRAM）
    prev_frame_snapshot: Option<PrevFrameSnapshot>,
    prev_frame_valid: bool,
}

struct PrevFrameSnapshot {
    image: vk::Image,
    mem: vk::DeviceMemory,
    view: vk::ImageView,
    sampler: vk::Sampler,
}

impl VulkanGlassEngine {
    /// 创建 Vulkan 1.3 Entry 与 Instance（可恢复错误返回，供交互式窗口先创建 `VkSurfaceKHR` 并查询真实 Swapchain 格式）
    ///
    /// # Safety
    /// `extra_instance_exts` 中的每个 C 字符串指针在创建 Vulkan Instance 期间必须有效且以 `\0` 结尾。
    pub unsafe fn try_create_vulkan_instance(
        extra_instance_exts: &[*const std::ffi::c_char],
    ) -> Result<(ash::Entry, ash::Instance), String> {
        let entry = ash::Entry::load().map_err(|e| format!("load libvulkan.so.1: {e}"))?;
        let app_name = c"LiquidGlassKit-Compositor";
        let app_info = vk::ApplicationInfo::default()
            .application_name(app_name)
            .api_version(vk::API_VERSION_1_3);
        let inst_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(extra_instance_exts);
        let instance = entry
            .create_instance(&inst_info, None)
            .map_err(|e| format!("create Vulkan 1.3 instance: {e:?}"))?;
        Ok((entry, instance))
    }

    /// 枚举并选择支持 Vulkan 1.3 Graphics+Compute 的物理设备及队列族索引（可恢复错误返回）。
    ///
    /// # Safety
    /// `instance` 必须为有效 Vulkan 1.3 实例。
    pub unsafe fn try_pick_vulkan_13_physical_device(
        instance: &ash::Instance,
    ) -> Result<(vk::PhysicalDevice, u32, vk::PhysicalDeviceProperties), String> {
        let phys_devices = instance
            .enumerate_physical_devices()
            .map_err(|e| format!("enumerate_physical_devices: {e:?}"))?;
        phys_devices
            .into_iter()
            .find_map(|pd| {
                let props = instance.get_physical_device_properties(pd);
                if props.api_version < vk::API_VERSION_1_3 {
                    return None;
                }
                let qfs = instance.get_physical_device_queue_family_properties(pd);
                let q_idx = qfs.iter().position(|q| {
                    q.queue_flags
                        .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                })?;
                Some((pd, q_idx as u32, props))
            })
            .ok_or_else(|| "no Vulkan 1.3 Graphics+Compute physical device available".to_string())
    }

    /// 创建并初始化 Vulkan 1.3 五阶段液态玻璃合成引擎（仅测试便捷封装）。
    ///
    /// # Safety
    /// `extra_instance_exts` 中的每个 C 字符串指针在创建 Vulkan Instance 期间必须有效且以 `\0` 结尾。
    #[cfg(test)]
    pub unsafe fn new(
        width: u32,
        height: u32,
        atmosphere: Atmosphere,
        extra_instance_exts: &[*const std::ffi::c_char],
        enable_swapchain_ext: bool,
    ) -> Self {
        let cfg = GlassRuntimeConfig::from_env();
        Self::new_with_config(
            width,
            height,
            atmosphere,
            extra_instance_exts,
            enable_swapchain_ext,
            &cfg,
        )
    }

    /// 使用显式 `GlassRuntimeConfig` 初始化 Vulkan 1.3 合成引擎（仅测试便捷封装）。
    ///
    /// # Safety
    /// `extra_instance_exts` 中的每个 C 字符串指针在创建 Vulkan Instance 期间必须有效且以 `\0` 结尾。
    #[cfg(test)]
    pub unsafe fn new_with_config(
        width: u32,
        height: u32,
        atmosphere: Atmosphere,
        extra_instance_exts: &[*const std::ffi::c_char],
        enable_swapchain_ext: bool,
        runtime_cfg: &GlassRuntimeConfig,
    ) -> Self {
        Self::try_new_with_config(
            width,
            height,
            atmosphere,
            extra_instance_exts,
            enable_swapchain_ext,
            runtime_cfg,
        )
        .expect("VulkanGlassEngine::try_new_with_config")
    }

    /// 使用显式 `GlassRuntimeConfig` 可恢复地初始化 Vulkan 1.3 合成引擎（失败时零泄漏并自动销毁 Instance）。
    ///
    /// # Safety
    /// `extra_instance_exts` 中的每个 C 字符串指针在创建 Vulkan Instance 期间必须有效且以 `\0` 结尾。
    pub unsafe fn try_new_with_config(
        width: u32,
        height: u32,
        atmosphere: Atmosphere,
        extra_instance_exts: &[*const std::ffi::c_char],
        enable_swapchain_ext: bool,
        runtime_cfg: &GlassRuntimeConfig,
    ) -> Result<Self, String> {
        let (entry, instance) = Self::try_create_vulkan_instance(extra_instance_exts)?;
        let (phys_dev, queue_family_idx, props) =
            match Self::try_pick_vulkan_13_physical_device(&instance) {
                Ok(picked) => picked,
                Err(err) => {
                    instance.destroy_instance(None);
                    return Err(err);
                }
            };
        match Self::try_new_with_instance_and_format(
            entry,
            instance.clone(),
            phys_dev,
            queue_family_idx,
            props,
            width,
            height,
            atmosphere,
            enable_swapchain_ext,
            vk::Format::B8G8R8A8_UNORM,
            runtime_cfg,
        ) {
            Ok(engine) => Ok(engine),
            Err(err) => {
                instance.destroy_instance(None);
                Err(err)
            }
        }
    }

    /// 使用预先选定的 `Instance`、`PhysicalDevice` 与 `VkSurfaceKHR` 支持的真实 `color_format` 可恢复地初始化五阶段管线，
    /// 保证 Dynamic Rendering 管线色彩格式与 Swapchain 100% 一致；失败时自动释放已创建的全部 Device 级资源
    /// （不销毁 `instance`，由调用方在销毁 `VkSurfaceKHR` 后统一释放 `instance`）。
    ///
    /// # Safety
    /// `entry`、`instance`、`phys_dev` 与 `queue_family_idx` 必须配套且有效。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn try_new_with_instance_and_format(
        entry: ash::Entry,
        instance: ash::Instance,
        phys_dev: vk::PhysicalDevice,
        queue_family_idx: u32,
        props: vk::PhysicalDeviceProperties,
        width: u32,
        height: u32,
        atmosphere: Atmosphere,
        enable_swapchain_ext: bool,
        color_format: vk::Format,
        runtime_cfg: &GlassRuntimeConfig,
    ) -> Result<Self, String> {
        struct EngineInitCleanup {
            device: Option<ash::Device>,
            pipeline_cache: Option<VulkanPipelineCache>,
            mip_pyramid: Option<BackdropMipPyramid>,
            glass_renderer: Option<LiquidGlassRenderer>,
            backdrop_blit: Option<SurfaceOverlayPipeline>,
            underlay_dmabuf_pipe: Option<SurfaceOverlayPipeline>,
            inner_content: Option<SurfaceOverlayPipeline>,
            overlay: Option<SurfaceOverlayPipeline>,
            wave_renderer: Option<WaveSweepRenderer>,
            mip_stage_buf: Option<vk::Buffer>,
            mip_stage_mem: Option<vk::DeviceMemory>,
            mip_stage_mapped: bool,
            offscreen_view: Option<vk::ImageView>,
            offscreen_image: Option<vk::Image>,
            offscreen_mem: Option<vk::DeviceMemory>,
            readback_buf: Option<vk::Buffer>,
            readback_mem: Option<vk::DeviceMemory>,
            cmd_pool: Option<vk::CommandPool>,
            fence: Option<vk::Fence>,
        }
        impl Drop for EngineInitCleanup {
            fn drop(&mut self) {
                if let Some(ref dev) = self.device {
                    unsafe {
                        let _ = dev.device_wait_idle();
                        if let Some(f) = self.fence.take() {
                            dev.destroy_fence(f, None);
                        }
                        if let Some(cp) = self.cmd_pool.take() {
                            dev.destroy_command_pool(cp, None);
                        }
                        if let Some(b) = self.readback_buf.take() {
                            dev.destroy_buffer(b, None);
                        }
                        if let Some(m) = self.readback_mem.take() {
                            dev.free_memory(m, None);
                        }
                        if let Some(v) = self.offscreen_view.take() {
                            dev.destroy_image_view(v, None);
                        }
                        if let Some(img) = self.offscreen_image.take() {
                            dev.destroy_image(img, None);
                        }
                        if let Some(m) = self.offscreen_mem.take() {
                            dev.free_memory(m, None);
                        }
                        if let Some(m) = self.mip_stage_mem.take() {
                            if self.mip_stage_mapped {
                                dev.unmap_memory(m);
                            }
                            if let Some(b) = self.mip_stage_buf.take() {
                                dev.destroy_buffer(b, None);
                            }
                            dev.free_memory(m, None);
                        } else if let Some(b) = self.mip_stage_buf.take() {
                            dev.destroy_buffer(b, None);
                        }
                        drop(self.wave_renderer.take());
                        drop(self.overlay.take());
                        drop(self.inner_content.take());
                        drop(self.underlay_dmabuf_pipe.take());
                        drop(self.backdrop_blit.take());
                        drop(self.glass_renderer.take());
                        drop(self.mip_pyramid.take());
                        drop(self.pipeline_cache.take());
                        dev.destroy_device(None);
                    }
                }
            }
        }

        let mut cleanup = EngineInitCleanup {
            device: None,
            pipeline_cache: None,
            mip_pyramid: None,
            glass_renderer: None,
            backdrop_blit: None,
            underlay_dmabuf_pipe: None,
            inner_content: None,
            overlay: None,
            wave_renderer: None,
            mip_stage_buf: None,
            mip_stage_mem: None,
            mip_stage_mapped: false,
            offscreen_view: None,
            offscreen_image: None,
            offscreen_mem: None,
            readback_buf: None,
            readback_mem: None,
            cmd_pool: None,
            fence: None,
        };

        let width = width.max(1);
        let height = height.max(1);
        let shaders = builtin_shaders()
            .ok_or_else(|| "smithay-liquid-glass builtin SPIR-V shaders unavailable".to_string())?;

        // 探测设备级 DMA-BUF 与 DRM Format Modifier 支持，完成跨平台硬件自适配
        let avail_exts = instance
            .enumerate_device_extension_properties(phys_dev)
            .unwrap_or_default();
        let has_ext = |target: &CStr| -> bool {
            avail_exts
                .iter()
                .any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == target)
        };
        let has_ext_mem_fd = has_ext(ash::khr::external_memory_fd::NAME);
        let has_dmabuf = has_ext_mem_fd && has_ext(ash::ext::external_memory_dma_buf::NAME);
        let has_drm_modifiers = has_ext(ash::ext::image_drm_format_modifier::NAME);

        let hw_caps = HardwareCapabilities::detect(
            &props,
            has_dmabuf,
            has_drm_modifiers,
            runtime_cfg.cache_dir.as_deref(),
        );
        let device_name = hw_caps.device_name.clone();
        let resolved_cfg = runtime_cfg.resolve(&hw_caps, vk::Extent2D { width, height });
        let staging_slots = resolved_cfg.frames_in_flight.clamp(1, 3);

        let queue_priorities = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_idx)
            .queue_priorities(&queue_priorities)];

        let mut dev_exts: Vec<*const std::ffi::c_char> = Vec::new();
        if enable_swapchain_ext {
            dev_exts.push(ash::khr::swapchain::NAME.as_ptr());
        }
        if resolved_cfg.use_dmabuf {
            dev_exts.push(ash::khr::external_memory_fd::NAME.as_ptr());
            dev_exts.push(ash::ext::external_memory_dma_buf::NAME.as_ptr());
            if has_drm_modifiers {
                dev_exts.push(ash::ext::image_drm_format_modifier::NAME.as_ptr());
            }
        }

        let mut vk13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true);
        let dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&dev_exts)
            .push_next(&mut vk13);
        let device = instance
            .create_device(phys_dev, &dev_info, None)
            .map_err(|e| format!("create Vulkan 1.3 device: {e:?}"))?;
        cleanup.device = Some(device.clone());
        let queue = device.get_device_queue(queue_family_idx, 0);

        // 加载跨架构/多 GPU 隔离持久化 VkPipelineCache（Live 只读环境自动降级至 tmpfs/内存）
        let t_pipe = Instant::now();
        let pipeline_cache = VulkanPipelineCache::load_or_create(
            device.clone(),
            resolved_cfg.pipeline_cache_file.clone(),
        )
        .map_err(|e| format!("create VkPipelineCache: {e:?}"))?;
        let pipeline_cache_loaded_bytes = pipeline_cache.loaded_bytes;
        let cache_handle = pipeline_cache.handle;
        cleanup.pipeline_cache = Some(pipeline_cache);

        // MipScale::Half 时将 Mip 0 降为 1/2 宽高（4x 更少上传字节 + 4x 更少 13-Tap Compute 计算），
        // 并同步向 Glass/Wave 着色器注入 lod_bias = -1.0 以保持物理模糊半径 100% 一致！
        let (mip_w, mip_h, mip_levels, mip_lod_bias) = if resolved_cfg.use_half_mip {
            (width.div_ceil(2).max(2), height.div_ceil(2).max(2), 5u32, -1.0f32)
        } else {
            (width, height, 6u32, 0.0f32)
        };

        let mip_pyramid = BackdropMipPyramid::new_with_cache(
            &instance,
            phys_dev,
            device.clone(),
            mip_w,
            mip_h,
            mip_levels,
            &shaders.downsample_13tap_comp,
            cache_handle,
        )
        .map_err(|e| format!("create BackdropMipPyramid: {e}"))?;
        cleanup.mip_pyramid = Some(mip_pyramid);

        // 多帧并发时为每帧槽位预留独立 SSBO 切片（MAX_GLASS_INSTANCES * frames_in_flight）
        let total_ssbo_instances = MAX_GLASS_INSTANCES * staging_slots;
        let mut glass_renderer = LiquidGlassRenderer::new_with_cache(
            &instance,
            phys_dev,
            device.clone(),
            GlassRendererConfig {
                color_format,
                max_instances: total_ssbo_instances,
                descriptor_slots: staging_slots,
            },
            cleanup
                .mip_pyramid
                .as_ref()
                .ok_or_else(|| "internal error: missing mip_pyramid".to_string())?,
            &shaders.liquid_glass_vert,
            &shaders.liquid_glass_frag,
            cache_handle,
        )
        .map_err(|e| format!("create LiquidGlassRenderer: {e}"))?;
        glass_renderer.set_mip_lod_bias(mip_lod_bias);
        glass_renderer.set_sharp_bicubic(resolved_cfg.use_sharp_bicubic);
        cleanup.glass_renderer = Some(glass_renderer);

        // Pass 1 不透明 VRAM 背景直绘管线：配合 Dynamic Rendering LOAD_OP_DONT_CARE，
        // 静态背景帧 0 字节经 PCIe 复制，ARM TBDR 零 Tile-DRAM 加载开销！
        let backdrop_blit = SurfaceOverlayPipeline::try_new_with_blend(
            &instance,
            phys_dev,
            device.clone(),
            color_format,
            width,
            height,
            false,
            staging_slots,
            cache_handle,
        )?;
        // 绑定原生全分辨率背景纹理供 Half-Mip 模式下清澈透镜（Tabs/Badge/DateReel/Checkbox）无损锐利折射采样
        if let Some(ref gr) = cleanup.glass_renderer {
            gr.bind_sharp_backdrop(backdrop_blit.sampler, backdrop_blit.surface_view);
        }
        cleanup.backdrop_blit = Some(backdrop_blit);

        // 零拷贝 Underlay DMA-BUF 合成管线：渲染目标为 backdrop_blit.surface_view（固定 B8G8R8A8_UNORM），
        // 在 GPU 侧直接将透明 underlay_dmabuf 混合进背景后再硬件 Blit 至 Mip 0，全程零 CPU 回读！
        let underlay_dmabuf_pipe = SurfaceOverlayPipeline::try_new_with_blend(
            &instance,
            phys_dev,
            device.clone(),
            vk::Format::B8G8R8A8_UNORM,
            width,
            height,
            true,
            staging_slots,
            cache_handle,
        )?;
        cleanup.underlay_dmabuf_pipe = Some(underlay_dmabuf_pipe);

        // 玻璃夹层清晰内嵌图标纹理载体（z_glass_shell_v1 v4 uInnerContent，仅由 liquid_glass.frag 深度采样，不进模糊金字塔）
        let inner_content = SurfaceOverlayPipeline::try_new_with_blend(
            &instance,
            phys_dev,
            device.clone(),
            vk::Format::B8G8R8A8_UNORM,
            width,
            height,
            true,
            staging_slots,
            cache_handle,
        )?;
        cleanup.inner_content = Some(inner_content);

        let overlay = SurfaceOverlayPipeline::try_new_with_blend(
            &instance,
            phys_dev,
            device.clone(),
            color_format,
            width,
            height,
            true,
            staging_slots,
            cache_handle,
        )?;
        cleanup.overlay = Some(overlay);

        // F-08：为 WaveSweepRenderer 分配每帧独立槽位描述符集，消除首次绑定旧帧快照时的 device_wait_idle 停顿
        let mut wave_renderer = WaveSweepRenderer::new_with_slots_and_cache(
            device.clone(),
            color_format,
            cleanup
                .mip_pyramid
                .as_ref()
                .ok_or_else(|| "internal error: missing mip_pyramid".to_string())?,
            &shaders.wave_sweep_vert,
            &shaders.wave_sweep_frag,
            Some((&shaders.wave_particles_vert, &shaders.wave_particles_frag)),
            staging_slots,
            cache_handle,
        )
        .map_err(|e| format!("create WaveSweepRenderer: {e}"))?;
        wave_renderer.set_mip_lod_bias(mip_lod_bias);
        cleanup.wave_renderer = Some(wave_renderer);

        let pipeline_build_ms = t_pipe.elapsed().as_secs_f64() * 1000.0;
        let pipeline_cache_saved_bytes = cleanup
            .pipeline_cache
            .as_ref()
            .map_or(0, |pc| pc.save());

        let mip_frame_bytes = (mip_w as vk::DeviceSize)
            .checked_mul(mip_h as vk::DeviceSize)
            .and_then(|px| px.checked_mul(8))
            .ok_or_else(|| format!("mip staging frame size overflow ({mip_w}x{mip_h})"))?;
        let mip_stage_bytes = mip_frame_bytes
            .checked_mul(staging_slots as vk::DeviceSize)
            .ok_or_else(|| format!("mip staging total size overflow ({mip_w}x{mip_h})"))?;
        let mip_stage_u16_len = usize::try_from(mip_stage_bytes / 2)
            .map_err(|_| format!("mip staging u16 count exceeds usize ({mip_stage_bytes})"))?;
        let (mip_stage_buf, mip_stage_mem) = try_create_host_buffer(
            &instance,
            phys_dev,
            &device,
            mip_stage_bytes,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .map_err(|e| format!("create mip staging buffer ({mip_stage_bytes} bytes): {e:?}"))?;
        cleanup.mip_stage_buf = Some(mip_stage_buf);
        cleanup.mip_stage_mem = Some(mip_stage_mem);
        let mip_stage_ptr = device
            .map_memory(mip_stage_mem, 0, mip_stage_bytes, vk::MemoryMapFlags::empty())
            .map_err(|e| format!("persistently map mip staging memory: {e:?}"))?
            as *mut u16;
        cleanup.mip_stage_mapped = true;

        let (offscreen_image, offscreen_mem, offscreen_view) = try_create_2d_image(
            &instance,
            phys_dev,
            &device,
            width,
            height,
            color_format,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::TRANSFER_SRC,
        )
        .map_err(|e| format!("create offscreen target image ({width}x{height}): {e:?}"))?;
        cleanup.offscreen_image = Some(offscreen_image);
        cleanup.offscreen_mem = Some(offscreen_mem);
        cleanup.offscreen_view = Some(offscreen_view);

        let readback_bytes = (width as vk::DeviceSize)
            .checked_mul(height as vk::DeviceSize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("readback buffer size overflow ({width}x{height})"))?;
        let (readback_buf, readback_mem) = try_create_host_buffer(
            &instance,
            phys_dev,
            &device,
            readback_bytes,
            vk::BufferUsageFlags::TRANSFER_DST,
        )
        .map_err(|e| format!("create readback buffer ({readback_bytes} bytes): {e:?}"))?;
        cleanup.readback_buf = Some(readback_buf);
        cleanup.readback_mem = Some(readback_mem);

        let cmd_pool = device
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(queue_family_idx),
                None,
            )
            .map_err(|e| format!("create engine command pool: {e:?}"))?;
        cleanup.cmd_pool = Some(cmd_pool);
        let cmd_bufs = device
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .map_err(|e| format!("allocate engine command buffer: {e:?}"))?;
        let cmd_buf = cmd_bufs
            .into_iter()
            .next()
            .ok_or_else(|| "engine command buffer allocation returned empty list".to_string())?;
        let fence = device
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .map_err(|e| format!("create engine fence: {e:?}"))?;
        cleanup.fence = Some(fence);

        let composited_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("composited CPU buffer size overflow ({width}x{height})"))?;
        let mut composited_bgra8 = Vec::new();
        composited_bgra8
            .try_reserve_exact(composited_len)
            .map_err(|_| format!("host OOM allocating composited CPU buffer ({composited_len} bytes)"))?;
        composited_bgra8.resize(composited_len, 0);

        let allow_sw_opaque_fd = std::env::var("LIQUID_GLASS_ALLOW_SW_OPAQUE_FD")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        let max_image_dim_2d = props
            .limits
            .max_image_dimension2_d
            .min(crate::wayland_server::MAX_BUFFER_DIM as u32)
            .max(64);

        let (
            Some(pipeline_cache),
            Some(mip_pyramid),
            Some(glass_renderer),
            Some(backdrop_blit),
            Some(underlay_dmabuf_pipe),
            Some(inner_content),
            Some(overlay),
            Some(wave_renderer),
        ) = (
            cleanup.pipeline_cache.take(),
            cleanup.mip_pyramid.take(),
            cleanup.glass_renderer.take(),
            cleanup.backdrop_blit.take(),
            cleanup.underlay_dmabuf_pipe.take(),
            cleanup.inner_content.take(),
            cleanup.overlay.take(),
            cleanup.wave_renderer.take(),
        )
        else {
            return Err("internal error: incomplete engine initialization state".to_string());
        };
        cleanup.device = None;
        cleanup.mip_stage_mapped = false;
        std::mem::forget(cleanup);

        let mut engine = Self {
            entry,
            instance,
            phys_dev,
            device,
            queue_family_idx,
            queue,
            device_name,
            hw_caps,
            runtime_cfg: runtime_cfg.clone(),
            resolved_cfg,
            pipeline_build_ms,
            pipeline_cache_loaded_bytes,
            pipeline_cache_saved_bytes,
            width,
            height,
            max_image_dim_2d,
            color_format,
            allow_sw_opaque_fd,
            pipeline_cache: std::mem::ManuallyDrop::new(pipeline_cache),
            mip_pyramid: std::mem::ManuallyDrop::new(mip_pyramid),
            glass_renderer: std::mem::ManuallyDrop::new(glass_renderer),
            backdrop_blit: std::mem::ManuallyDrop::new(backdrop_blit),
            underlay_dmabuf_pipe: std::mem::ManuallyDrop::new(underlay_dmabuf_pipe),
            inner_content: std::mem::ManuallyDrop::new(inner_content),
            overlay: std::mem::ManuallyDrop::new(overlay),
            wave_renderer: std::mem::ManuallyDrop::new(wave_renderer),
            inner_bound_view_raw: vec![0; staging_slots],
            prev_frame_bound_view_raw: vec![0; staging_slots],
            base_bgra8: Vec::new(),
            composited_bgra8,
            u8_to_f16_lut: build_u8_to_f16_lut(),
            uploaded_underlay_seq: 0,
            backdrop_upload_seq: 0,
            staging_slots,
            mip_stage_buf,
            mip_stage_mem,
            mip_stage_ptr,
            mip_stage_u16_len,
            offscreen_image,
            offscreen_mem,
            offscreen_view,
            readback_buf,
            readback_mem,
            cmd_pool,
            cmd_buf,
            fence,
            backdrop_dirty: true,
            pyramid_initialized: false,
            prev_frame_snapshot: None,
            prev_frame_valid: false,
        };
        engine.update_backdrop(atmosphere, 0.0);
        Ok(engine)
    }

    /// 按需懒分配双内容 Theme Turn 旧帧快照（`COLOR_ATTACHMENT | SAMPLED`）；
    /// 波浪特效默认关闭时永不触发分配（0 字节 VRAM 开销），且借助每帧槽位描述符实现零 `device_wait_idle` 懒绑定！
    unsafe fn ensure_prev_frame_snapshot(&mut self) -> Result<(), vk::Result> {
        if self.prev_frame_snapshot.is_some() {
            return Ok(());
        }
        let (image, mem, view) = try_create_2d_image(
            &self.instance,
            self.phys_dev,
            &self.device,
            self.width,
            self.height,
            self.color_format,
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
        )?;
        let sampler = match self.device.create_sampler(
            &vk::SamplerCreateInfo::default()
                .mag_filter(vk::Filter::LINEAR)
                .min_filter(vk::Filter::LINEAR)
                .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                .max_lod(0.0),
            None,
        ) {
            Ok(s) => s,
            Err(e) => {
                self.device.destroy_image_view(view, None);
                self.device.destroy_image(image, None);
                self.device.free_memory(mem, None);
                return Err(e);
            }
        };
        self.prev_frame_bound_view_raw.fill(0);
        self.prev_frame_snapshot = Some(PrevFrameSnapshot {
            image,
            mem,
            view,
            sampler,
        });
        self.prev_frame_valid = false;
        Ok(())
    }

    /// 销毁旧帧快照并将 `wave_renderer` `binding=1` 安全回退至 `mip_pyramid`（调用前须确保 GPU 空闲）
    unsafe fn destroy_prev_frame_snapshot(&mut self) {
        self.prev_frame_valid = false;
        self.prev_frame_bound_view_raw.fill(0);
        if let Some(snap) = self.prev_frame_snapshot.take() {
            self.wave_renderer
                .reset_prev_frame_to_backdrop(&self.mip_pyramid);
            self.device.destroy_sampler(snap.sampler, None);
            self.device.destroy_image_view(snap.view, None);
            self.device.destroy_image(snap.image, None);
            self.device.free_memory(snap.mem, None);
        }
    }

    /// 零管线重编可恢复动态缩放引擎至新物理分辨率（严格两阶段提交：全部资源预分配成功后才原子替换旧句柄）：
    /// - 保留全部已编译 Graphics/Compute Pipeline、ShaderModule、SSBO 与 `VkPipelineCache`；
    /// - 保持 `staging_slots`（`frames_in_flight`）与 Swapchain 槽位数严格一致；
    /// - 阶段一仅构建独立的暂存/离屏/回读缓冲、`StagedMipPyramidResize` 与各 `StagedOverlayBacking`，完全不修改 `self`；
    ///   任何一步显存或主机内存不足失败时，RAII 守卫自动释放全部临时句柄，`self.mip_pyramid` 与 `self.mip_stage_ptr`
    ///   严格保持原尺寸一致，杜绝半失败导致的越界写；
    /// - 阶段二在不可失败路径上原子替换句柄、更新描述符并销毁旧资源。
    ///
    /// # Safety
    /// 调用方必须确保 GPU 队列当前无未完成命令缓冲引用本引擎旧资源（内部亦会调用 `device_wait_idle`）。
    pub unsafe fn resize(
        &mut self,
        new_width: u32,
        new_height: u32,
        atmosphere: Atmosphere,
    ) -> Result<(), String> {
        struct StagedEngineBuffers {
            device: ash::Device,
            mip_buf: Option<vk::Buffer>,
            mip_mem: Option<vk::DeviceMemory>,
            mip_mapped: bool,
            off_img: Option<vk::Image>,
            off_mem: Option<vk::DeviceMemory>,
            off_view: Option<vk::ImageView>,
            rb_buf: Option<vk::Buffer>,
            rb_mem: Option<vk::DeviceMemory>,
        }
        impl Drop for StagedEngineBuffers {
            fn drop(&mut self) {
                unsafe {
                    if let Some(rb_buf) = self.rb_buf.take() {
                        self.device.destroy_buffer(rb_buf, None);
                    }
                    if let Some(rb_mem) = self.rb_mem.take() {
                        self.device.free_memory(rb_mem, None);
                    }
                    if let Some(v) = self.off_view.take() {
                        self.device.destroy_image_view(v, None);
                    }
                    if let Some(img) = self.off_img.take() {
                        self.device.destroy_image(img, None);
                    }
                    if let Some(mem) = self.off_mem.take() {
                        self.device.free_memory(mem, None);
                    }
                    if let Some(mm) = self.mip_mem.take() {
                        if self.mip_mapped {
                            self.device.unmap_memory(mm);
                        }
                        if let Some(mb) = self.mip_buf.take() {
                            self.device.destroy_buffer(mb, None);
                        }
                        self.device.free_memory(mm, None);
                    } else if let Some(mb) = self.mip_buf.take() {
                        self.device.destroy_buffer(mb, None);
                    }
                }
            }
        }

        let new_width = new_width.clamp(64, self.max_image_dim_2d);
        let new_height = new_height.clamp(64, self.max_image_dim_2d);
        if new_width == self.width && new_height == self.height {
            return Ok(());
        }

        let _ = self.device.device_wait_idle();

        // 依据新分辨率重新求解自适应画质/半分辨率 Mip 策略，但锁定 staging_slots 与 Swapchain 一致
        let mut next_resolved = self.runtime_cfg.resolve(
            &self.hw_caps,
            vk::Extent2D {
                width: new_width,
                height: new_height,
            },
        );
        next_resolved.frames_in_flight = self.staging_slots;

        let (mip_w, mip_h, mip_levels, mip_lod_bias) = if next_resolved.use_half_mip {
            (
                new_width.div_ceil(2).max(2),
                new_height.div_ceil(2).max(2),
                5u32,
                -1.0f32,
            )
        } else {
            (new_width, new_height, 6u32, 0.0f32)
        };

        // ========== 阶段一：全量可失败预构建（绝对不修改 self 的任何状态或描述符） ==========
        let mip_frame_bytes = (mip_w as vk::DeviceSize)
            .checked_mul(mip_h as vk::DeviceSize)
            .and_then(|v| v.checked_mul(8))
            .ok_or_else(|| "mip stage size overflow".to_string())?;
        let mip_stage_bytes = mip_frame_bytes
            .checked_mul(self.staging_slots as vk::DeviceSize)
            .ok_or_else(|| "mip stage ring size overflow".to_string())?;
        let new_mip_u16_len = usize::try_from(mip_stage_bytes / 2)
            .map_err(|_| "mip stage u16 length overflow".to_string())?;
        let composited_bytes = (new_width as usize)
            .checked_mul(new_height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| "composited backdrop buffer size overflow".to_string())?;
        let rb_bytes = (new_width as vk::DeviceSize)
            .checked_mul(new_height as vk::DeviceSize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| "readback buffer size overflow".to_string())?;

        let mut new_composited = Vec::new();
        new_composited
            .try_reserve_exact(composited_bytes)
            .map_err(|e| format!("allocate composited backdrop host buffer failed: {e}"))?;
        new_composited.resize(composited_bytes, 0);

        let mut staged_bufs = StagedEngineBuffers {
            device: self.device.clone(),
            mip_buf: None,
            mip_mem: None,
            mip_mapped: false,
            off_img: None,
            off_mem: None,
            off_view: None,
            rb_buf: None,
            rb_mem: None,
        };

        let (new_mip_buf, new_mip_mem) = try_create_host_buffer(
            &self.instance,
            self.phys_dev,
            &self.device,
            mip_stage_bytes,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .map_err(|e| format!("allocate resized mip staging buffer failed: {e:?}"))?;
        staged_bufs.mip_buf = Some(new_mip_buf);
        staged_bufs.mip_mem = Some(new_mip_mem);
        let new_mip_ptr = self
            .device
            .map_memory(
                new_mip_mem,
                0,
                mip_stage_bytes,
                vk::MemoryMapFlags::empty(),
            )
            .map_err(|e| format!("map resized mip staging buffer failed: {e:?}"))?
            as *mut u16;
        staged_bufs.mip_mapped = true;

        let (new_off_img, new_off_mem, new_off_view) = try_create_2d_image(
            &self.instance,
            self.phys_dev,
            &self.device,
            new_width,
            new_height,
            self.color_format,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::TRANSFER_SRC,
        )
        .map_err(|e| format!("allocate resized offscreen image failed: {e:?}"))?;
        staged_bufs.off_img = Some(new_off_img);
        staged_bufs.off_mem = Some(new_off_mem);
        staged_bufs.off_view = Some(new_off_view);

        let (new_rb_buf, new_rb_mem) = try_create_host_buffer(
            &self.instance,
            self.phys_dev,
            &self.device,
            rb_bytes,
            vk::BufferUsageFlags::TRANSFER_DST,
        )
        .map_err(|e| format!("allocate resized readback buffer failed: {e:?}"))?;
        staged_bufs.rb_buf = Some(new_rb_buf);
        staged_bufs.rb_mem = Some(new_rb_mem);

        // 预构建 Mip 金字塔与各后备管线图像：任意一步失败均由各自 RAII Drop 完整回收，self 原封不动
        let staged_mip = self
            .mip_pyramid
            .prepare_resize(&self.instance, self.phys_dev, mip_w, mip_h, mip_levels)
            .map_err(|e| format!("prepare BackdropMipPyramid resize failed: {e}"))?;
        let staged_backdrop = self
            .backdrop_blit
            .prepare_resize_backing(
                &self.instance,
                self.phys_dev,
                new_width,
                new_height,
                self.max_image_dim_2d,
            )
            .map_err(|e| format!("prepare backdrop_blit resize failed: {e:?}"))?;
        let staged_underlay = self
            .underlay_dmabuf_pipe
            .prepare_resize_backing(
                &self.instance,
                self.phys_dev,
                new_width,
                new_height,
                self.max_image_dim_2d,
            )
            .map_err(|e| format!("prepare underlay_dmabuf_pipe resize failed: {e:?}"))?;
        // 仅当 inner_content / overlay 尚无有效画面时尝试同步预构建其后备纹理；已有有效帧时留待客户端新帧到达再替换，防缩放闪空
        let staged_inner = if !self.inner_content.image_initialized
            && !self.inner_content.slot_using_external.iter().any(|&v| v)
        {
            self.inner_content
                .prepare_resize_backing(
                    &self.instance,
                    self.phys_dev,
                    new_width,
                    new_height,
                    self.max_image_dim_2d,
                )
                .ok()
                .flatten()
        } else {
            None
        };
        let staged_overlay =
            if !self.overlay.image_initialized && !self.overlay.slot_using_external.iter().any(|&v| v) {
                self.overlay
                    .prepare_resize_backing(
                        &self.instance,
                        self.phys_dev,
                        new_width,
                        new_height,
                        self.max_image_dim_2d,
                    )
                    .ok()
                    .flatten()
            } else {
                None
            };

        // 校验并取出所有权（放在阶段二不可失败替换之前，零 .unwrap()）
        let (
            Some(new_mip_buf),
            Some(new_mip_mem),
            Some(new_off_img),
            Some(new_off_mem),
            Some(new_off_view),
            Some(new_rb_buf),
            Some(new_rb_mem),
        ) = (
            staged_bufs.mip_buf.take(),
            staged_bufs.mip_mem.take(),
            staged_bufs.off_img.take(),
            staged_bufs.off_mem.take(),
            staged_bufs.off_view.take(),
            staged_bufs.rb_buf.take(),
            staged_bufs.rb_mem.take(),
        )
        else {
            return Err("internal error: incomplete staged resize buffers".to_string());
        };
        staged_bufs.mip_mapped = false;

        // ========== 阶段二：不可失败原子提交并释放旧句柄 ==========
        if let Some(sm) = staged_mip {
            self.mip_pyramid.commit_resize(sm);
            self.glass_renderer.rebind_backdrop(&self.mip_pyramid);
            self.wave_renderer.rebind_backdrop(&self.mip_pyramid);
        }
        // 分辨率变更后安全释放懒分配的旧帧快照，并将 wave_renderer binding=1 回退至新 mip_pyramid
        self.destroy_prev_frame_snapshot();
        if let Some(sb) = staged_backdrop {
            self.backdrop_blit.commit_resize_backing(sb);
            self.glass_renderer
                .bind_sharp_backdrop(self.backdrop_blit.sampler, self.backdrop_blit.surface_view);
        }
        if let Some(su) = staged_underlay {
            self.underlay_dmabuf_pipe.commit_resize_backing(su);
        }
        if let Some(si) = staged_inner {
            self.glass_renderer
                .reset_inner_content_to_backdrop(&self.mip_pyramid);
            self.inner_bound_view_raw.fill(0);
            self.inner_content.commit_resize_backing(si);
        }
        if let Some(so) = staged_overlay {
            self.overlay.commit_resize_backing(so);
        }

        self.resolved_cfg = next_resolved;
        self.glass_renderer.set_mip_lod_bias(mip_lod_bias);
        self.glass_renderer
            .set_sharp_bicubic(self.resolved_cfg.use_sharp_bicubic);
        self.wave_renderer.set_mip_lod_bias(mip_lod_bias);

        let old_mip_mem = std::mem::replace(&mut self.mip_stage_mem, new_mip_mem);
        let old_mip_buf = std::mem::replace(&mut self.mip_stage_buf, new_mip_buf);
        self.mip_stage_ptr = new_mip_ptr;
        self.mip_stage_u16_len = new_mip_u16_len;
        self.device.unmap_memory(old_mip_mem);
        self.device.destroy_buffer(old_mip_buf, None);
        self.device.free_memory(old_mip_mem, None);

        let old_off_view = std::mem::replace(&mut self.offscreen_view, new_off_view);
        let old_off_img = std::mem::replace(&mut self.offscreen_image, new_off_img);
        let old_off_mem = std::mem::replace(&mut self.offscreen_mem, new_off_mem);
        let old_rb_buf = std::mem::replace(&mut self.readback_buf, new_rb_buf);
        let old_rb_mem = std::mem::replace(&mut self.readback_mem, new_rb_mem);

        self.device.destroy_image_view(old_off_view, None);
        self.device.destroy_image(old_off_img, None);
        self.device.free_memory(old_off_mem, None);
        self.device.destroy_buffer(old_rb_buf, None);
        self.device.free_memory(old_rb_mem, None);

        self.width = new_width;
        self.height = new_height;
        self.composited_bgra8 = new_composited;
        self.backdrop_upload_seq = 0;
        self.update_backdrop(atmosphere, 0.0);
        Ok(())
    }

    /// 更新共享环境光场背景并标记下帧重建完整 Mip 金字塔与 VRAM 背景。
    ///
    /// # Safety
    /// 调用者必须确保此时 GPU 队列中没有任何正在读取内部暂存缓冲的未完成命令。
    pub unsafe fn update_backdrop(&mut self, atmosphere: Atmosphere, phase: f32) {
        let (bgra8, _rgba16f) =
            generate_atmosphere_backdrop(self.width, self.height, atmosphere, phase);
        self.composited_bgra8.copy_from_slice(&bgra8);
        self.base_bgra8 = bgra8;
        self.uploaded_underlay_seq = 0;
        self.backdrop_dirty = true;
        self.pyramid_initialized = false;
    }

    /// 局部或全屏合成 Underlay 到 `composited_bgra8`，并将对应区域写入当前帧槽位的 `mip_stage_buf`
    /// （使用 512B L1 常驻 `u8 -> f16` LUT；Half-Mip 时执行 2×2 盒式预滤波消除锯齿闪烁）。
    /// 写入前按 `self.mip_stage_u16_len` 严格做 `checked_mul`/`checked_add` 边界校验；若超出映射容量返回 `None` 拒绝越界写。
    unsafe fn stage_composited_backdrop_region(
        &mut self,
        slot_idx: usize,
        underlay_bgra: Option<&[u8]>,
        underlay_extent: Option<(u32, u32)>,
        dirty_rect: Option<vk::Rect2D>,
    ) -> Option<(vk::Rect2D, vk::DeviceSize)> {
        let w = self.width as usize;
        let h = self.height as usize;
        let expected_bytes = w.checked_mul(h).and_then(|v| v.checked_mul(4))?;

        let (x0, y0, x1, y1) = match dirty_rect {
            Some(r) => {
                let x0 = r.offset.x.max(0) as u32;
                let y0 = r.offset.y.max(0) as u32;
                let x1 = x0.saturating_add(r.extent.width).min(self.width);
                let y1 = y0.saturating_add(r.extent.height).min(self.height);
                if x0 < x1 && y0 < y1 {
                    (x0 as usize, y0 as usize, x1 as usize, y1 as usize)
                } else {
                    (0, 0, w, h)
                }
            }
            None => (0, 0, w, h),
        };

        // 1. 仅在脏矩形区域内将 Underlay 与基础环境光场合成到 composited_bgra8
        if self.base_bgra8.len() == expected_bytes && self.composited_bgra8.len() == expected_bytes {
            let base = &self.base_bgra8;
            let dst = &mut self.composited_bgra8;
            let exact_match = underlay_bgra.filter(|s| {
                s.len() == expected_bytes
                    && underlay_extent.is_none_or(|(uw, uh)| uw == self.width && uh == self.height)
            });
            let cross_size = if exact_match.is_none() {
                underlay_bgra.and_then(|s| {
                    let (uw, uh) = underlay_extent?;
                    let uw_u = uw as usize;
                    let uh_u = uh as usize;
                    if uw_u > 0
                        && uh_u > 0
                        && uw_u.checked_mul(uh_u).and_then(|n| n.checked_mul(4)) == Some(s.len())
                    {
                        Some((s, uw_u, uh_u))
                    } else {
                        None
                    }
                })
            } else {
                None
            };

            if let Some(src) = exact_match {
                for y in y0..y1 {
                    let row = y * w;
                    for x in x0..x1 {
                        let p = (row + x) * 4;
                        let sa = src[p + 3] as u32;
                        let (b, g, r) = if sa == 0 {
                            (base[p], base[p + 1], base[p + 2])
                        } else if sa == 255 {
                            (src[p], src[p + 1], src[p + 2])
                        } else {
                            let inv = 255 - sa;
                            let ob = (src[p] as u32 + ((base[p] as u32 * inv + 127) / 255))
                                .min(255) as u8;
                            let og = (src[p + 1] as u32
                                + ((base[p + 1] as u32 * inv + 127) / 255))
                                .min(255) as u8;
                            let or = (src[p + 2] as u32
                                + ((base[p + 2] as u32 * inv + 127) / 255))
                                .min(255) as u8;
                            (ob, og, or)
                        };
                        dst[p] = b;
                        dst[p + 1] = g;
                        dst[p + 2] = r;
                        dst[p + 3] = 255;
                    }
                }
            } else if let Some((src, sw, sh)) = cross_size {
                // 跨尺寸容错路径（自由缩放过渡帧或 HiDPI 逻辑缓冲）：定点双线性重采样叠加至引擎物理背景，零闪屏零越界
                let max_sx = sw - 1;
                let max_sy = sh - 1;
                let scale_x_fp = ((sw as u64) << 16) / (w.max(1) as u64);
                let scale_y_fp = ((sh as u64) << 16) / (h.max(1) as u64);
                for y in y0..y1 {
                    let sy_fp = ((y as u64) * scale_y_fp)
                        .saturating_add(scale_y_fp >> 1)
                        .saturating_sub(32768);
                    let sy0 = ((sy_fp >> 16) as usize).min(max_sy);
                    let sy1 = (sy0 + 1).min(max_sy);
                    let fy = ((sy_fp >> 8) & 0xFF) as u32;
                    let ify = 256 - fy;
                    let row0 = sy0 * sw;
                    let row1 = sy1 * sw;
                    let dst_row = y * w;
                    for x in x0..x1 {
                        let sx_fp = ((x as u64) * scale_x_fp)
                            .saturating_add(scale_x_fp >> 1)
                            .saturating_sub(32768);
                        let sx0 = ((sx_fp >> 16) as usize).min(max_sx);
                        let sx1 = (sx0 + 1).min(max_sx);
                        let fx = ((sx_fp >> 8) & 0xFF) as u32;
                        let ifx = 256 - fx;

                        let w00 = ifx * ify;
                        let w10 = fx * ify;
                        let w01 = ifx * fy;
                        let w11 = fx * fy;

                        let p00 = (row0 + sx0) * 4;
                        let p10 = (row0 + sx1) * 4;
                        let p01 = (row1 + sx0) * 4;
                        let p11 = (row1 + sx1) * 4;

                        let sb = (src[p00] as u32 * w00
                            + src[p10] as u32 * w10
                            + src[p01] as u32 * w01
                            + src[p11] as u32 * w11
                            + 32768)
                            >> 16;
                        let sg = (src[p00 + 1] as u32 * w00
                            + src[p10 + 1] as u32 * w10
                            + src[p01 + 1] as u32 * w01
                            + src[p11 + 1] as u32 * w11
                            + 32768)
                            >> 16;
                        let sr = (src[p00 + 2] as u32 * w00
                            + src[p10 + 2] as u32 * w10
                            + src[p01 + 2] as u32 * w01
                            + src[p11 + 2] as u32 * w11
                            + 32768)
                            >> 16;
                        let sa = (src[p00 + 3] as u32 * w00
                            + src[p10 + 3] as u32 * w10
                            + src[p01 + 3] as u32 * w01
                            + src[p11 + 3] as u32 * w11
                            + 32768)
                            >> 16;

                        let p = (dst_row + x) * 4;
                        let (b, g, r) = if sa == 0 {
                            (base[p], base[p + 1], base[p + 2])
                        } else if sa >= 255 {
                            (sb.min(255) as u8, sg.min(255) as u8, sr.min(255) as u8)
                        } else {
                            let inv = 255 - sa;
                            (
                                (sb + ((base[p] as u32 * inv + 127) / 255)).min(255) as u8,
                                (sg + ((base[p + 1] as u32 * inv + 127) / 255)).min(255) as u8,
                                (sr + ((base[p + 2] as u32 * inv + 127) / 255)).min(255) as u8,
                            )
                        };
                        dst[p] = b;
                        dst[p + 1] = g;
                        dst[p + 2] = r;
                        dst[p + 3] = 255;
                    }
                }
            } else if x0 == 0 && y0 == 0 && x1 == w && y1 == h {
                dst.copy_from_slice(base);
            } else {
                let row_bytes = (x1 - x0) * 4;
                for y in y0..y1 {
                    let off = (y * w + x0) * 4;
                    dst[off..off + row_bytes].copy_from_slice(&base[off..off + row_bytes]);
                }
            }
        }

        // 2. 将对应区域紧凑编码为 RGBA16F 写入当前槽位的 mip_stage_ptr（Full 1:1 或 Half 2×2 盒式预滤波）
        if self.composited_bgra8.len() != expected_bytes || w == 0 || h == 0 {
            return None;
        }
        let mip_w = self.mip_pyramid.extent.width as usize;
        let mip_h = self.mip_pyramid.extent.height as usize;
        if mip_w == 0 || mip_h == 0 || self.staging_slots == 0 {
            return None;
        }
        let slot = slot_idx % self.staging_slots;
        let mip_slot_u16_offset = slot
            .checked_mul(mip_w)
            .and_then(|v| v.checked_mul(mip_h))
            .and_then(|v| v.checked_mul(4))?;
        let mip_slot_byte_offset = (mip_slot_u16_offset.checked_mul(2)?) as vk::DeviceSize;
        let lut = &self.u8_to_f16_lut;
        let one_f16 = lut[255];
        let src_bgra = &self.composited_bgra8;

        if self.resolved_cfg.use_half_mip {
            let mx0 = (x0 / 2).min(mip_w.saturating_sub(1));
            let my0 = (y0 / 2).min(mip_h.saturating_sub(1));
            let mx1 = x1.div_ceil(2).min(mip_w).max(mx0 + 1).min(mip_w);
            let my1 = y1.div_ceil(2).min(mip_h).max(my0 + 1).min(mip_h);
            let mrw = mx1 - mx0;
            let mrh = my1 - my0;
            let write_u16_len = mrw.checked_mul(mrh).and_then(|v| v.checked_mul(4))?;
            if mip_slot_u16_offset
                .checked_add(write_u16_len)
                .is_none_or(|end| end > self.mip_stage_u16_len)
            {
                eprintln!(
                    "[VulkanGlassEngine] blocked OOB half-mip stage write (offset={mip_slot_u16_offset}, len={write_u16_len}, cap={})",
                    self.mip_stage_u16_len
                );
                return None;
            }

            let dst16 =
                std::slice::from_raw_parts_mut(self.mip_stage_ptr.add(mip_slot_u16_offset), write_u16_len);
            for ly in 0..mrh {
                let sy0 = ((my0 + ly) * 2).min(h - 1);
                let sy1 = (sy0 + 1).min(h - 1);
                let row0 = sy0 * w;
                let row1 = sy1 * w;
                let dst_row = ly * mrw * 4;
                for lx in 0..mrw {
                    let sx0 = ((mx0 + lx) * 2).min(w - 1);
                    let sx1 = (sx0 + 1).min(w - 1);
                    let p00 = (row0 + sx0) * 4;
                    let p10 = (row0 + sx1) * 4;
                    let p01 = (row1 + sx0) * 4;
                    let p11 = (row1 + sx1) * 4;

                    let avg_b = ((src_bgra[p00] as u32
                        + src_bgra[p10] as u32
                        + src_bgra[p01] as u32
                        + src_bgra[p11] as u32
                        + 2)
                        >> 2) as usize;
                    let avg_g = ((src_bgra[p00 + 1] as u32
                        + src_bgra[p10 + 1] as u32
                        + src_bgra[p01 + 1] as u32
                        + src_bgra[p11 + 1] as u32
                        + 2)
                        >> 2) as usize;
                    let avg_r = ((src_bgra[p00 + 2] as u32
                        + src_bgra[p10 + 2] as u32
                        + src_bgra[p01 + 2] as u32
                        + src_bgra[p11 + 2] as u32
                        + 2)
                        >> 2) as usize;

                    let dp = dst_row + lx * 4;
                    dst16[dp] = lut[avg_r];
                    dst16[dp + 1] = lut[avg_g];
                    dst16[dp + 2] = lut[avg_b];
                    dst16[dp + 3] = one_f16;
                }
            }

            Some((
                vk::Rect2D {
                    offset: vk::Offset2D {
                        x: mx0 as i32,
                        y: my0 as i32,
                    },
                    extent: vk::Extent2D {
                        width: mrw as u32,
                        height: mrh as u32,
                    },
                },
                mip_slot_byte_offset,
            ))
        } else {
            let mrw = x1 - x0;
            let mrh = y1 - y0;
            let write_u16_len = mrw.checked_mul(mrh).and_then(|v| v.checked_mul(4))?;
            if mip_slot_u16_offset
                .checked_add(write_u16_len)
                .is_none_or(|end| end > self.mip_stage_u16_len)
            {
                eprintln!(
                    "[VulkanGlassEngine] blocked OOB full-mip stage write (offset={mip_slot_u16_offset}, len={write_u16_len}, cap={})",
                    self.mip_stage_u16_len
                );
                return None;
            }
            let dst16 =
                std::slice::from_raw_parts_mut(self.mip_stage_ptr.add(mip_slot_u16_offset), write_u16_len);
            for ly in 0..mrh {
                let src_row = (y0 + ly) * w;
                let dst_row = ly * mrw * 4;
                for lx in 0..mrw {
                    let sp = (src_row + x0 + lx) * 4;
                    let dp = dst_row + lx * 4;
                    dst16[dp] = lut[src_bgra[sp + 2] as usize];
                    dst16[dp + 1] = lut[src_bgra[sp + 1] as usize];
                    dst16[dp + 2] = lut[src_bgra[sp] as usize];
                    dst16[dp + 3] = one_f16;
                }
            }

            Some((
                vk::Rect2D {
                    offset: vk::Offset2D {
                        x: x0 as i32,
                        y: y0 as i32,
                    },
                    extent: vk::Extent2D {
                        width: mrw as u32,
                        height: mrh as u32,
                    },
                },
                mip_slot_byte_offset,
            ))
        }
    }

    /// 兼容旧调用方的单槽全屏录制封装（委托至 `record_composite_to_target_slot`）。
    ///
    /// # Safety
    /// 同 [`Self::record_composite_to_target_slot`]。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_composite_to_target(
        &mut self,
        cmd: vk::CommandBuffer,
        target_image: vk::Image,
        target_view: vk::ImageView,
        final_layout: vk::ImageLayout,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
    ) -> bool {
        self.record_composite_to_target_slot(
            cmd,
            0,
            target_image,
            target_view,
            final_layout,
            glass_instances,
            underlay_seq,
            underlay_bgra,
            &[],
            overlay_seq,
            overlay_bgra,
            &[],
            sweep,
            pointer_pos,
            light_mix,
        )
        .ran_downsample
    }

    /// 多帧并发（`slot_idx = 0..frames_in_flight`）+ 局部脏区增量上传 + Tile-Scoped 13-Tap Compute Mip +
    /// 单 Pass `LOAD_OP_DONT_CARE`（ARM TBDR 零 Tile DRAM 读取 & 静态背景 0 PCIe 拷贝）合成录制！
    ///
    /// # Safety
    /// - `cmd` 必须处于已开启的录制状态且所属队列与 `self.device` 匹配；
    /// - `slot_idx % frames_in_flight` 对应的上一轮 GPU 提交必须已通过 Fence 同步完成；
    /// - `target_image` 与 `target_view` 必须具有 `self.width × self.height` 尺寸及 `COLOR_ATTACHMENT` 用途。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_composite_to_target_slot(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        target_image: vk::Image,
        target_view: vk::ImageView,
        final_layout: vk::ImageLayout,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
    ) -> CompositePassReport {
        self.record_composite_to_target_slot_full(
            cmd,
            slot_idx,
            target_image,
            target_view,
            vk::Extent2D {
                width: self.width,
                height: self.height,
            },
            final_layout,
            glass_instances,
            underlay_seq,
            underlay_bgra,
            None,
            underlay_damage,
            overlay_seq,
            overlay_bgra,
            overlay_damage,
            sweep,
            pointer_pos,
            light_mix,
        )
    }

    /// 完整多帧并发合成录制（同时打通 `underlay_dmabuf` 与 `overlay_dmabuf` 零拷贝 GPU 管线，并按 `target_extent` 严格限制渲染与拷贝范围）。
    ///
    /// # Safety
    /// 同 [`Self::record_composite_to_target_slot`]；`target_extent` 必须不超过 `target_image` 的实际尺寸。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_composite_to_target_slot_full(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        target_image: vk::Image,
        target_view: vk::ImageView,
        target_extent: vk::Extent2D,
        final_layout: vk::ImageLayout,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
    ) -> CompositePassReport {
        self.record_composite_to_target_slot_tolerant(
            cmd,
            slot_idx,
            target_image,
            target_view,
            target_extent,
            final_layout,
            glass_instances,
            underlay_seq,
            underlay_bgra,
            None,
            underlay_dmabuf,
            underlay_damage,
            overlay_seq,
            overlay_bgra,
            None,
            overlay_damage,
            None,
            sweep,
            pointer_pos,
            light_mix,
        )
    }

    /// 跨尺寸容错多帧并发合成录制：
    /// - 允许 `underlay_bgra`、`overlay_bgra` 与 `glass_instances/sweep` 携带独立逻辑缓冲尺寸（自由拖拽过渡帧或 HiDPI 逻辑缓冲），
    ///   无缝对齐渲染至原生物理 `target_extent`，彻底消除缩放闪屏、黑边与玻璃错位。
    ///
    /// # Safety
    /// 同 [`Self::record_composite_to_target_slot_full`]。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_composite_to_target_slot_tolerant(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        target_image: vk::Image,
        target_view: vk::ImageView,
        target_extent: vk::Extent2D,
        final_layout: vk::ImageLayout,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_extent: Option<(u32, u32)>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_extent: Option<(u32, u32)>,
        overlay_damage: &[PhysicalRect],
        coord_extent: Option<(u32, u32)>,
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
    ) -> CompositePassReport {
        self.record_composite_to_target_slot_with_inner(
            cmd,
            slot_idx,
            target_image,
            target_view,
            target_extent,
            final_layout,
            glass_instances,
            underlay_seq,
            underlay_bgra,
            underlay_extent,
            underlay_dmabuf,
            underlay_damage,
            InnerContentInput::default(),
            overlay_seq,
            overlay_bgra,
            overlay_extent,
            overlay_damage,
            coord_extent,
            sweep,
            pointer_pos,
            light_mix,
        )
    }

    /// 完整「三层液态玻璃」跨尺寸容错多帧并发合成录制（Underlay + `uInnerContent` 玻璃夹层清晰内嵌图标层 + Overlay）：
    /// - Underlay 经 13-Tap Compute Mip 金字塔模糊供玻璃折射；
    /// - `inner`（`uInnerContent`）不进入模糊金字塔，在 Pass 3 `liquid_glass.frag` 中按夹层深度系数 `k` 独立清晰折射，并位于菲涅尔高光之下；
    /// - Overlay 保持未折射顶层清晰文本叠加。
    ///
    /// # Safety
    /// 同 [`Self::record_composite_to_target_slot_full`]。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_composite_to_target_slot_with_inner(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        target_image: vk::Image,
        target_view: vk::ImageView,
        target_extent: vk::Extent2D,
        final_layout: vk::ImageLayout,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_extent: Option<(u32, u32)>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        inner: InnerContentInput<'_>,
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_extent: Option<(u32, u32)>,
        overlay_damage: &[PhysicalRect],
        coord_extent: Option<(u32, u32)>,
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
    ) -> CompositePassReport {
        let mut report = CompositePassReport::default();
        let slot = slot_idx % self.staging_slots;
        let base_instance = slot * MAX_GLASS_INSTANCES;

        let upload_slice = if glass_instances.len() > MAX_GLASS_INSTANCES {
            eprintln!(
                "[harness-compositor] warning: clamping {} glass panels to {}",
                glass_instances.len(),
                MAX_GLASS_INSTANCES
            );
            &glass_instances[..MAX_GLASS_INSTANCES]
        } else {
            glass_instances
        };
        let instance_count = match self
            .glass_renderer
            .update_instances_at(base_instance, upload_slice)
        {
            Ok(count) => count,
            Err(err) => {
                eprintln!("[harness-compositor] warning: upload GlassInstance SSBO slot failed: {err}");
                0
            }
        };

        let need_backdrop_update = self.backdrop_dirty || underlay_seq != self.uploaded_underlay_seq;
        if need_backdrop_update {
            let bound_underlay_dmabuf = if let Some(u_dmabuf) = underlay_dmabuf {
                self.try_bind_underlay_dmabuf_slot(cmd, slot, u_dmabuf, underlay_seq)
            } else {
                false
            };
            let mut pyramid_updated = false;

            if bound_underlay_dmabuf {
                // 零拷贝 GPU Underlay 路径：先上传干净场景底色至 backdrop_blit，
                // 再以 Dynamic Rendering 将 GPU 导入的 underlay_dmabuf 直接混合叠加到 backdrop_blit，
                // 最后硬件 vkCmdBlitImage 转换 BGRA8 -> RGBA16F（含可选 Half-Mip 2x2 降采样）写入 Mip 0，全程零 CPU 回读！
                self.backdrop_upload_seq = self.backdrop_upload_seq.wrapping_add(1).max(1);
                let _ = self.backdrop_blit.record_upload_region(
                    cmd,
                    slot,
                    self.backdrop_upload_seq,
                    true,
                    &self.base_bgra8,
                    None,
                );

                let bg_to_color = [vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    )
                    .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .image(self.backdrop_blit.surface_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })];
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &bg_to_color,
                );

                let bg_att = [vk::RenderingAttachmentInfo::default()
                    .image_view(self.backdrop_blit.surface_view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)];
                let bg_render = vk::RenderingInfo::default()
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: vk::Extent2D {
                            width: self.width,
                            height: self.height,
                        },
                    })
                    .layer_count(1)
                    .color_attachments(&bg_att);
                self.device.cmd_begin_rendering(cmd, &bg_render);
                self.device.cmd_set_viewport(
                    cmd,
                    0,
                    &[vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: self.width as f32,
                        height: self.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }],
                );
                self.device.cmd_set_scissor(
                    cmd,
                    0,
                    &[vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: vk::Extent2D {
                            width: self.width,
                            height: self.height,
                        },
                    }],
                );
                self.underlay_dmabuf_pipe.record_draw_slot(
                    cmd,
                    slot,
                    self.width as f32,
                    self.height as f32,
                );
                self.device.cmd_end_rendering(cmd);

                let pre_blit = [
                    vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .image(self.backdrop_blit.surface_image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .image(self.mip_pyramid.image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                ];
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &pre_blit,
                );

                let blit_region = [vk::ImageBlit::default()
                    .src_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .src_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: self.width as i32,
                            y: self.height as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .dst_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: self.mip_pyramid.extent.width as i32,
                            y: self.mip_pyramid.extent.height as i32,
                            z: 1,
                        },
                    ])];
                self.device.cmd_blit_image(
                    cmd,
                    self.backdrop_blit.surface_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.mip_pyramid.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &blit_region,
                    vk::Filter::LINEAR,
                );

                let bg_to_read = [vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(self.backdrop_blit.surface_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })];
                self.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &bg_to_read,
                );

                self.mip_pyramid.record_downsample_region(cmd, None, false);
                report.ran_downsample = true;
                report.used_partial_mip = false;
                report.used_underlay_dmabuf = true;
                report.mip_dirty_area_pct = 100.0;
                pyramid_updated = true;
            } else {
                let underlay_matches_engine =
                    underlay_extent.is_none_or(|(uw, uh)| uw == self.width && uh == self.height);
                let can_partial = self.pyramid_initialized
                    && !self.backdrop_dirty
                    && self.resolved_cfg.partial_damage_mip
                    && underlay_matches_engine;
                let dirty_rect = if can_partial {
                    merge_damage_rect_with_threshold(
                        underlay_damage,
                        self.width,
                        self.height,
                        true,
                        self.resolved_cfg.partial_damage_threshold,
                    )
                } else {
                    None
                };

                let staged_mip = self.stage_composited_backdrop_region(
                    slot,
                    underlay_bgra,
                    underlay_extent,
                    dirty_rect,
                );

                self.backdrop_upload_seq = self.backdrop_upload_seq.wrapping_add(1).max(1);
                let _ = self.backdrop_blit.record_upload_region(
                    cmd,
                    slot,
                    self.backdrop_upload_seq,
                    true,
                    &self.composited_bgra8,
                    dirty_rect,
                );

                if let Some((mip_rect, mip_slot_byte_offset)) = staged_mip {
                    let is_partial_mip = dirty_rect.is_some() && self.pyramid_initialized;
                    let (mip0_old_layout, mip0_src_access, mip0_src_stage) = if is_partial_mip {
                        (
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            vk::AccessFlags::SHADER_READ,
                            vk::PipelineStageFlags::FRAGMENT_SHADER,
                        )
                    } else {
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::AccessFlags::empty(),
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                        )
                    };
                    let mip0_to_dst = [vk::ImageMemoryBarrier::default()
                        .src_access_mask(mip0_src_access)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .old_layout(mip0_old_layout)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .image(self.mip_pyramid.image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        })];
                    self.device.cmd_pipeline_barrier(
                        cmd,
                        mip0_src_stage,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &mip0_to_dst,
                    );

                    let mip_copy = [vk::BufferImageCopy::default()
                        .buffer_offset(mip_slot_byte_offset)
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_offset(vk::Offset3D {
                            x: mip_rect.offset.x,
                            y: mip_rect.offset.y,
                            z: 0,
                        })
                        .image_extent(vk::Extent3D {
                            width: mip_rect.extent.width,
                            height: mip_rect.extent.height,
                            depth: 1,
                        })];
                    self.device.cmd_copy_buffer_to_image(
                        cmd,
                        self.mip_stage_buf,
                        self.mip_pyramid.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &mip_copy,
                    );

                    // Pass 2: 全屏或 Tile-Scoped 13-Tap Compute Mip 降采样
                    self.mip_pyramid.record_downsample_region(
                        cmd,
                        if is_partial_mip { Some(mip_rect) } else { None },
                        self.pyramid_initialized,
                    );

                    let total_mip_px = (self.mip_pyramid.extent.width as f64
                        * self.mip_pyramid.extent.height as f64)
                        .max(1.0);
                    let dirty_mip_px = mip_rect.extent.width as f64 * mip_rect.extent.height as f64;
                    report.ran_downsample = true;
                    report.used_partial_mip = is_partial_mip;
                    report.mip_dirty_area_pct = (100.0 * dirty_mip_px / total_mip_px) as f32;
                    pyramid_updated = true;
                }
            }

            // 仅在实际完成 Mip 0 写入与降采样布局转换后才标记金字塔有效，
            // 杜绝 stage_composited_backdrop_region 拦截返回 None 后残留 UNDEFINED 布局被采样！
            if pyramid_updated {
                self.uploaded_underlay_seq = underlay_seq;
                self.backdrop_dirty = false;
                self.pyramid_initialized = true;
            }
        }

        // 若有 Wayland 客户端提交的透明 UI 层，先按 max_image_dim_2d 拒绝超限尺寸，
        // 再采用“容量内左上角子区复用（零 device_wait_idle）+ 超容单调扩容 + 连续 120 帧面积不足 1/4 时再缩容”策略，
        // 彻底消除客户端高频交替提交不同尺寸（如 1280×720 ↔ 1281×720）导致的逐帧 device_wait_idle() 停顿！
        if let Some(pixels) = overlay_bgra {
            let (ow, oh) = overlay_extent
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((self.width, self.height));
            let expected_ov_bytes = (ow <= self.max_image_dim_2d && oh <= self.max_image_dim_2d)
                .then(|| {
                    (ow as usize)
                        .checked_mul(oh as usize)
                        .and_then(|n| n.checked_mul(4))
                })
                .flatten();
            if expected_ov_bytes == Some(pixels.len()) {
                let exceeds_capacity = ow > self.overlay.width || oh > self.overlay.height;
                let backing_area = (self.overlay.width as u64) * (self.overlay.height as u64);
                let active_area = (ow as u64) * (oh as u64);
                let drastically_smaller = !exceeds_capacity
                    && backing_area > active_area.saturating_mul(4)
                    && (self.overlay.width > 64 || self.overlay.height > 64);
                if drastically_smaller {
                    self.overlay.shrink_streak = self.overlay.shrink_streak.saturating_add(1);
                } else {
                    self.overlay.shrink_streak = 0;
                }
                const OVERLAY_SHRINK_DEBOUNCE_FRAMES: u32 = 120;
                let should_shrink = self.overlay.shrink_streak >= OVERLAY_SHRINK_DEBOUNCE_FRAMES;

                let mut resized_overlay = false;
                let mut ready = true;
                if exceeds_capacity || should_shrink {
                    // 扩容采用高水位单调上界（max(ow, width) × max(oh, height)），防止宽增高减交替反复重建
                    let target_w = if exceeds_capacity {
                        ow.max(self.overlay.width)
                    } else {
                        ow
                    };
                    let target_h = if exceeds_capacity {
                        oh.max(self.overlay.height)
                    } else {
                        oh
                    };
                    let _ = self.device.device_wait_idle();
                    match self.overlay.resize_backing(
                        &self.instance,
                        self.phys_dev,
                        target_w,
                        target_h,
                        self.max_image_dim_2d,
                    ) {
                        Ok(()) => {
                            resized_overlay = true;
                        }
                        Err(err) => {
                            eprintln!(
                                "[harness-compositor] warning: overlay resize_backing({target_w}x{target_h}) failed: {err:?}; dropping overlay upload"
                            );
                            if exceeds_capacity {
                                ready = false;
                            } else {
                                // 缩容失败无损保留现有更大容量后备纹理，继续子区复用
                                self.overlay.shrink_streak = 0;
                            }
                        }
                    }
                }
                if ready {
                    let content_dim_changed =
                        self.overlay.active_width != ow || self.overlay.active_height != oh;
                    let ov_dirty = if !resized_overlay
                        && !content_dim_changed
                        && self.resolved_cfg.partial_damage_mip
                    {
                        merge_damage_rect_with_threshold(
                            overlay_damage,
                            ow,
                            oh,
                            false,
                            self.resolved_cfg.partial_damage_threshold,
                        )
                    } else {
                        None
                    };
                    report.used_partial_overlay = self.overlay.record_upload_region_sized(
                        cmd,
                        slot,
                        overlay_seq,
                        resized_overlay || content_dim_changed,
                        ow,
                        oh,
                        pixels,
                        ov_dirty,
                    );
                }
            }
        }

        // 玻璃夹层独立清晰内嵌图标层（uInnerContent）：支持 DMA-BUF 零拷贝或 wl_shm 局部脏区上传，
        // 不进入 13-Tap 模糊金字塔，在 Pass 3 liquid_glass.frag 中按深度系数 k 独立折射并置于菲涅尔高光之下。
        let mut has_inner_layer = false;
        let mut inner_uv_scale = [1.0f32, 1.0f32];
        let inner_requested = inner.seq > 0 && (inner.dmabuf.is_some() || inner.bgra.is_some());
        if inner_requested {
            let mut bound_inner_dmabuf = false;
            if let Some(dmabuf) = inner.dmabuf {
                bound_inner_dmabuf =
                    self.try_bind_inner_dmabuf_slot(cmd, slot, dmabuf, inner.seq);
            }
            if !bound_inner_dmabuf {
                if let Some(pixels) = inner.bgra {
                    let (iw, ih) = inner
                        .extent
                        .filter(|&(w, h)| w > 0 && h > 0)
                        .unwrap_or((self.width, self.height));
                    let expected_inner_bytes = (iw <= self.max_image_dim_2d
                        && ih <= self.max_image_dim_2d)
                        .then(|| {
                            (iw as usize)
                                .checked_mul(ih as usize)
                                .and_then(|n| n.checked_mul(4))
                        })
                        .flatten();
                    if expected_inner_bytes == Some(pixels.len()) {
                        let exceeds_capacity =
                            iw > self.inner_content.width || ih > self.inner_content.height;
                        let backing_area =
                            (self.inner_content.width as u64) * (self.inner_content.height as u64);
                        let active_area = (iw as u64) * (ih as u64);
                        let drastically_smaller = !exceeds_capacity
                            && backing_area > active_area.saturating_mul(4)
                            && (self.inner_content.width > 64 || self.inner_content.height > 64);
                        if drastically_smaller {
                            self.inner_content.shrink_streak =
                                self.inner_content.shrink_streak.saturating_add(1);
                        } else {
                            self.inner_content.shrink_streak = 0;
                        }
                        const INNER_SHRINK_DEBOUNCE_FRAMES: u32 = 120;
                        let should_shrink =
                            self.inner_content.shrink_streak >= INNER_SHRINK_DEBOUNCE_FRAMES;

                        let mut resized_inner = false;
                        let mut ready = true;
                        if exceeds_capacity || should_shrink {
                            let target_w = if exceeds_capacity {
                                iw.max(self.inner_content.width)
                            } else {
                                iw
                            };
                            let target_h = if exceeds_capacity {
                                ih.max(self.inner_content.height)
                            } else {
                                ih
                            };
                            let _ = self.device.device_wait_idle();
                            // 必须在销毁旧 surface_view 之前解绑 glass_renderer binding=3，杜绝悬垂描述符 UAF
                            self.glass_renderer
                                .reset_inner_content_to_backdrop(&self.mip_pyramid);
                            self.inner_bound_view_raw.fill(0);
                            match self.inner_content.resize_backing(
                                &self.instance,
                                self.phys_dev,
                                target_w,
                                target_h,
                                self.max_image_dim_2d,
                            ) {
                                Ok(()) => {
                                    resized_inner = true;
                                }
                                Err(err) => {
                                    eprintln!(
                                        "[harness-compositor] warning: inner_content resize_backing({target_w}x{target_h}) failed: {err:?}; skipping inner upload"
                                    );
                                    if exceeds_capacity {
                                        ready = false;
                                    } else {
                                        self.inner_content.shrink_streak = 0;
                                    }
                                }
                            }
                        }
                        if ready {
                            // 若此前该槽位绑定了外部 DMA-BUF，先解绑 glass_renderer binding=3 再由 record_upload_region_sized 释放旧 DMA-BUF
                            if self.inner_content.slot_using_external[slot] {
                                self.glass_renderer
                                    .reset_inner_content_slot_to_backdrop(slot, &self.mip_pyramid);
                                self.inner_bound_view_raw[slot] = 0;
                            }
                            let content_dim_changed = self.inner_content.active_width != iw
                                || self.inner_content.active_height != ih;
                            let in_dirty = if !resized_inner
                                && !content_dim_changed
                                && self.resolved_cfg.partial_damage_mip
                            {
                                merge_damage_rect_with_threshold(
                                    inner.damage,
                                    iw,
                                    ih,
                                    false,
                                    self.resolved_cfg.partial_damage_threshold,
                                )
                            } else {
                                None
                            };
                            let _ = self.inner_content.record_upload_region_sized(
                                cmd,
                                slot,
                                inner.seq,
                                resized_inner || content_dim_changed,
                                iw,
                                ih,
                                pixels,
                                in_dirty,
                            );
                        }
                    }
                }
            }
            if let Some(view) = self.inner_content.active_view_for_slot(slot) {
                let view_raw = vk::Handle::as_raw(view);
                if self.inner_content.slot_using_external[slot]
                    || self.inner_bound_view_raw[slot] != view_raw
                {
                    self.glass_renderer.bind_inner_content_slot(
                        slot,
                        self.inner_content.sampler,
                        view,
                    );
                    self.inner_bound_view_raw[slot] = if self.inner_content.slot_using_external[slot]
                    {
                        0
                    } else {
                        view_raw
                    };
                }
                has_inner_layer = true;
                inner_uv_scale = self.inner_content.uv_scale_for_slot(slot);
            }
        } else {
            if self.inner_content.slot_using_external[slot] {
                self.glass_renderer
                    .reset_inner_content_slot_to_backdrop(slot, &self.mip_pyramid);
                self.inner_bound_view_raw[slot] = 0;
                self.inner_content
                    .update_slot_descriptor_view(slot, self.inner_content.surface_view);
                self.inner_content.slot_dmabufs[slot] = None;
                self.inner_content.slot_using_external[slot] = false;
            }
            if self.inner_content.cached_dmabuf.is_some() {
                self.inner_content.cached_dmabuf = None;
                self.inner_content.cached_dmabuf_seq = 0;
            }
        }

        let (coord_w, coord_h) = coord_extent
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((self.width, self.height));

        // 合成器端强制门控波浪开关（self.resolved_cfg.wave_effects_enabled）且要求 sweep.active == true，
        // 防止不可信 Wayland 客户端在 --wave-effects off 时绕过 0 字节 VRAM 契约或触发多余全屏重绘 DoS
        let waves_on = self.resolved_cfg.wave_effects_enabled;
        let capture_for_gather = waves_on
            && sweep.active
            && sweep.base_origin_mode() == 5
            && !sweep.wants_dissolve_prev();
        let mut gather_scene_captured = false;
        if waves_on && sweep.active && (sweep.wants_capture_prev() || capture_for_gather) {
            match self.ensure_prev_frame_snapshot() {
                Ok(()) => {
                    if let Some(snap) = &self.prev_frame_snapshot {
                        let snap_extent = vk::Extent2D {
                            width: self.width,
                            height: self.height,
                        };
                        let to_color = [vk::ImageMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::empty())
                            .dst_access_mask(
                                vk::AccessFlags::COLOR_ATTACHMENT_READ
                                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                            )
                            .old_layout(vk::ImageLayout::UNDEFINED)
                            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                            .image(snap.image)
                            .subresource_range(vk::ImageSubresourceRange {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                base_mip_level: 0,
                                level_count: 1,
                                base_array_layer: 0,
                                layer_count: 1,
                            })];
                        self.device.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::FRAGMENT_SHADER,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &to_color,
                        );
                        let snap_att = [vk::RenderingAttachmentInfo::default()
                            .image_view(snap.view)
                            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                            .load_op(vk::AttachmentLoadOp::DONT_CARE)
                            .store_op(vk::AttachmentStoreOp::STORE)];
                        let snap_ri = vk::RenderingInfo::default()
                            .render_area(vk::Rect2D {
                                offset: vk::Offset2D { x: 0, y: 0 },
                                extent: snap_extent,
                            })
                            .layer_count(1)
                            .color_attachments(&snap_att);
                        self.device.cmd_begin_rendering(cmd, &snap_ri);
                        self.device.cmd_set_viewport(
                            cmd,
                            0,
                            &[vk::Viewport {
                                x: 0.0,
                                y: 0.0,
                                width: self.width as f32,
                                height: self.height as f32,
                                min_depth: 0.0,
                                max_depth: 1.0,
                            }],
                        );
                        self.device.cmd_set_scissor(
                            cmd,
                            0,
                            &[vk::Rect2D {
                                offset: vk::Offset2D { x: 0, y: 0 },
                                extent: snap_extent,
                            }],
                        );
                        self.backdrop_blit
                            .record_draw_slot(cmd, slot, self.width as f32, self.height as f32);
                        if self.pyramid_initialized {
                            self.glass_renderer.record_draw_with_pointer_slot(
                                cmd,
                                slot,
                                coord_w as f32,
                                coord_h as f32,
                                pointer_pos,
                                light_mix,
                                has_inner_layer,
                                inner_uv_scale,
                                base_instance as u32,
                                instance_count,
                            );
                        }
                        if self.overlay.is_renderable(slot) {
                            self.overlay
                                .record_draw_slot(cmd, slot, self.width as f32, self.height as f32);
                        }
                        self.device.cmd_end_rendering(cmd);

                        let to_sample = [vk::ImageMemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                            .dst_access_mask(vk::AccessFlags::SHADER_READ)
                            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                            .image(snap.image)
                            .subresource_range(vk::ImageSubresourceRange {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                base_mip_level: 0,
                                level_count: 1,
                                base_array_layer: 0,
                                layer_count: 1,
                            })];
                        self.device.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                            vk::PipelineStageFlags::FRAGMENT_SHADER,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &to_sample,
                        );
                        self.prev_frame_valid = true;
                        if capture_for_gather {
                            gather_scene_captured = true;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[VulkanGlassEngine] lazy prev_frame_snapshot allocation skipped: {e:?}");
                }
            }
        }
        // F-08：按当前帧槽位独立懒绑定旧帧快照至 wave_renderer binding=1（零 device_wait_idle 停顿）
        if waves_on && sweep.active && self.prev_frame_valid {
            if let Some(snap) = &self.prev_frame_snapshot {
                let view_raw = vk::Handle::as_raw(snap.view);
                if self.prev_frame_bound_view_raw[slot] != view_raw {
                    self.wave_renderer
                        .bind_prev_frame_slot(slot, snap.sampler, snap.view);
                    self.prev_frame_bound_view_raw[slot] = view_raw;
                }
            }
        }

        // 硬件自适配 Pass 1 背景呈现：
        // - 真实 GPU / ARM TBDR (Mali/Adreno/Apple Silicon)、非 B8G8R8A8_UNORM Swapchain 或 Swapchain 尺寸与引擎尺寸不一致时：
        //   Dynamic Rendering `LOAD_OP_DONT_CARE` + 自适应视口纹理直绘（自动完成格式转换与缩放，绝不触发越界拷贝/渲染！）。
        // - 软渲 / VM 且目标格式与尺寸严格匹配：设备内存 `vkCmdCopyImage` SIMD 块拷贝，省 ~15ms/帧！
        let safe_extent = vk::Extent2D {
            width: target_extent.width.max(1),
            height: target_extent.height.max(1),
        };
        let exact_extent_match =
            safe_extent.width == self.width && safe_extent.height == self.height;
        let use_transfer_copy = self.hw_caps.is_software_or_vm
            && self.color_format == vk::Format::B8G8R8A8_UNORM
            && exact_extent_match;
        let color_load_op = if use_transfer_copy {
            let pre_copy = [
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(self.backdrop_blit.surface_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(target_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
            ];
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &pre_copy,
            );
            let copy_reg = [vk::ImageCopy::default()
                .src_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .dst_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .extent(vk::Extent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                })];
            self.device.cmd_copy_image(
                cmd,
                self.backdrop_blit.surface_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                target_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &copy_reg,
            );
            let post_copy = [
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(self.backdrop_blit.surface_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    )
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .image(target_image)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
            ];
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &post_copy,
            );
            vk::AttachmentLoadOp::LOAD
        } else {
            let target_to_color = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(
                    vk::AccessFlags::COLOR_ATTACHMENT_READ
                        | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                )
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .image(target_image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &target_to_color,
            );
            vk::AttachmentLoadOp::DONT_CARE
        };

        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(target_view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(color_load_op)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let render_info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: safe_extent,
            })
            .layer_count(1)
            .color_attachments(&attachment);

        self.device.cmd_begin_rendering(cmd, &render_info);
        self.device.cmd_set_viewport(
            cmd,
            0,
            &[vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: safe_extent.width as f32,
                height: safe_extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }],
        );
        self.device.cmd_set_scissor(
            cmd,
            0,
            &[vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: safe_extent,
            }],
        );

        // Pass 1（真机 GPU / ARM TBDR 或格式转换）：不透明 VRAM 背景直绘（零混合，覆盖 100% 像素）
        if !use_transfer_copy {
            self.backdrop_blit
                .record_draw_slot(cmd, slot, self.width as f32, self.height as f32);
        }

        // Pass 3: 单次 Instanced Draw 渲染全部液态玻璃（使用帧逻辑缓冲坐标系，与 Underlay/Overlay 在缩放及 HiDPI 下零错位；
        // 仅在 Mip 金字塔已成功初始化至 SHADER_READ_ONLY_OPTIMAL 后绘制，杜绝采样 UNDEFINED 布局）
        if self.pyramid_initialized {
            self.glass_renderer.record_draw_with_pointer_slot(
                cmd,
                slot,
                coord_w as f32,
                coord_h as f32,
                pointer_pos,
                light_mix,
                has_inner_layer,
                inner_uv_scale,
                base_instance as u32,
                instance_count,
            );
        }

        // Pass 4: Wayland 透明前景 UI 叠加层（仅在后备图像已初始化或绑定有效零拷贝 DMA-BUF 时绘制，杜绝采样 UNDEFINED 布局）
        if self.overlay.is_renderable(slot) {
            self.overlay
                .record_draw_slot(cmd, slot, self.width as f32, self.height as f32);
        }

        // Pass 5: 可选全屏色波（7色+双缘+64/89动态微粒+双内容溶解）/ 页面引力 Gather + Ripple（合成器端强制门控）
        if waves_on && sweep.active && self.pyramid_initialized {
            let effective_sweep = if sweep.base_origin_mode() == 5 {
                sweep.with_dissolve_prev(
                    gather_scene_captured || (sweep.wants_dissolve_prev() && self.prev_frame_valid),
                )
            } else if self.prev_frame_valid {
                *sweep
            } else {
                sweep.with_dissolve_prev(false)
            };
            self.wave_renderer.record_draw_slot(
                cmd,
                slot,
                coord_w as f32,
                coord_h as f32,
                &effective_sweep,
            );
        }
        self.device.cmd_end_rendering(cmd);

        let (dst_access, dst_stage) = if final_layout == vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
            (vk::AccessFlags::TRANSFER_READ, vk::PipelineStageFlags::TRANSFER)
        } else {
            (vk::AccessFlags::empty(), vk::PipelineStageFlags::BOTTOM_OF_PIPE)
        };
        let to_final = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(dst_access)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(final_layout)
            .image(target_image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        self.device.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_final,
        );

        report
    }

    /// 兼容旧单槽入口（委托至 `try_bind_overlay_dmabuf_slot(..., 0, ...)`）。
    ///
    /// # Safety
    /// 同 [`Self::try_bind_overlay_dmabuf_slot`]。
    pub unsafe fn try_bind_overlay_dmabuf(
        &mut self,
        cmd: vk::CommandBuffer,
        dmabuf: &DmaBufBufferData,
        commit_seq: u64,
    ) -> bool {
        self.try_bind_overlay_dmabuf_slot(cmd, 0, dmabuf, commit_seq)
    }

    /// 按 `frame_slot` 零拷贝绑定前景 `zwp_linux_dmabuf_v1` 缓冲区：
    /// - 若 `commit_seq` 与上次已导入缓存一致（且非 0），直接复用既有 `Arc<ImportedDmaBufImage>`（零 FD dup、零 `vkCreateImage`、零 `device_wait_idle`！）；
    /// - 仅更新该 `slot_idx` 专属的 DescriptorSet，彻底消除多帧流水线停顿！
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 处于录制状态（不在 DynamicRendering 内），且 `slot_idx % frames_in_flight` 对应的上一轮 GPU Fence 已完成。
    pub unsafe fn try_bind_overlay_dmabuf_slot(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        dmabuf: &DmaBufBufferData,
        commit_seq: u64,
    ) -> bool {
        if !self.resolved_cfg.use_dmabuf {
            return false;
        }
        if commit_seq != 0 && self.overlay.cached_dmabuf_seq == commit_seq {
            if let Some(cached) = self.overlay.cached_dmabuf.clone() {
                self.overlay
                    .record_bind_external_dmabuf_slot(cmd, slot_idx, cached, false, commit_seq);
                return true;
            }
        }
        match import_dmabuf_to_vulkan_with_options(
            &self.instance,
            self.phys_dev,
            &self.device,
            self.hw_caps.has_drm_modifiers,
            dmabuf,
            self.allow_sw_opaque_fd,
        ) {
            Ok(imported) => {
                self.overlay.record_bind_external_dmabuf_slot(
                    cmd,
                    slot_idx,
                    Arc::new(imported),
                    true,
                    commit_seq,
                );
                true
            }
            Err(err) => {
                eprintln!("[harness-compositor] Overlay DMA-BUF zero-copy import fallback to wl_shm: {err}");
                false
            }
        }
    }

    /// 按 `frame_slot` 零拷贝绑定底层 `underlay_dmabuf`（同样按 `underlay_seq` 缓存复用，零 `device_wait_idle`）。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 处于录制状态（不在 DynamicRendering 内），且 `slot_idx` 对应的上一轮 GPU Fence 已完成。
    pub unsafe fn try_bind_underlay_dmabuf_slot(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        dmabuf: &DmaBufBufferData,
        underlay_seq: u64,
    ) -> bool {
        if !self.resolved_cfg.use_dmabuf {
            return false;
        }
        if underlay_seq != 0 && self.underlay_dmabuf_pipe.cached_dmabuf_seq == underlay_seq {
            if let Some(cached) = self.underlay_dmabuf_pipe.cached_dmabuf.clone() {
                self.underlay_dmabuf_pipe.record_bind_external_dmabuf_slot(
                    cmd,
                    slot_idx,
                    cached,
                    false,
                    underlay_seq,
                );
                return true;
            }
        }
        match import_dmabuf_to_vulkan_with_options(
            &self.instance,
            self.phys_dev,
            &self.device,
            self.hw_caps.has_drm_modifiers,
            dmabuf,
            self.allow_sw_opaque_fd,
        ) {
            Ok(imported) => {
                self.underlay_dmabuf_pipe.record_bind_external_dmabuf_slot(
                    cmd,
                    slot_idx,
                    Arc::new(imported),
                    true,
                    underlay_seq,
                );
                true
            }
            Err(err) => {
                eprintln!("[harness-compositor] Underlay DMA-BUF zero-copy import fallback to wl_shm: {err}");
                false
            }
        }
    }

    /// 按 `frame_slot` 零拷贝绑定玻璃夹层 `inner_dmabuf`（按 `inner_seq` 缓存复用，零 `device_wait_idle`）。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 处于录制状态（不在 DynamicRendering 内），且 `slot_idx` 对应的上一轮 GPU Fence 已完成。
    pub unsafe fn try_bind_inner_dmabuf_slot(
        &mut self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        dmabuf: &DmaBufBufferData,
        inner_seq: u64,
    ) -> bool {
        if !self.resolved_cfg.use_dmabuf {
            return false;
        }
        let slot = slot_idx % self.staging_slots;
        if inner_seq != 0 && self.inner_content.cached_dmabuf_seq == inner_seq {
            if let Some(cached) = self.inner_content.cached_dmabuf.clone() {
                if self.inner_content.slot_using_external[slot] {
                    self.glass_renderer
                        .reset_inner_content_slot_to_backdrop(slot, &self.mip_pyramid);
                    self.inner_bound_view_raw[slot] = 0;
                }
                self.inner_content.record_bind_external_dmabuf_slot(
                    cmd,
                    slot_idx,
                    cached,
                    false,
                    inner_seq,
                );
                return true;
            }
        }
        match import_dmabuf_to_vulkan_with_options(
            &self.instance,
            self.phys_dev,
            &self.device,
            self.hw_caps.has_drm_modifiers,
            dmabuf,
            self.allow_sw_opaque_fd,
        ) {
            Ok(imported) => {
                if self.inner_content.slot_using_external[slot] {
                    self.glass_renderer
                        .reset_inner_content_slot_to_backdrop(slot, &self.mip_pyramid);
                    self.inner_bound_view_raw[slot] = 0;
                }
                self.inner_content.record_bind_external_dmabuf_slot(
                    cmd,
                    slot_idx,
                    Arc::new(imported),
                    true,
                    inner_seq,
                );
                true
            }
            Err(err) => {
                eprintln!("[harness-compositor] Inner DMA-BUF zero-copy import fallback to wl_shm: {err}");
                false
            }
        }
    }

    /// 返回当前已零拷贝绑定到前景层的外部内存句柄类型（`DMA_BUF_EXT` 或 `OPAQUE_FD`）
    pub fn imported_overlay_handle_type(&self) -> Option<vk::ExternalMemoryHandleTypeFlags> {
        self.overlay.cached_dmabuf.as_ref().map(|d| d.handle_type)
    }

    /// 返回当前已零拷贝绑定到底层 Underlay 的外部内存句柄类型
    pub fn imported_underlay_handle_type(&self) -> Option<vk::ExternalMemoryHandleTypeFlags> {
        self.underlay_dmabuf_pipe
            .cached_dmabuf
            .as_ref()
            .map(|d| d.handle_type)
    }

    /// 返回当前已缓存前景 DMA-BUF 的底层 `VkImage` 原始句柄（供回归测试断言同 seq 零重新导入复用）
    pub fn imported_overlay_image_raw(&self) -> Option<u64> {
        self.overlay
            .cached_dmabuf
            .as_ref()
            .map(|d| vk::Handle::as_raw(d.image))
    }

    /// 当 `end_command_buffer` / `reset_fences` / `queue_submit` 失败、已录制的 DMA-BUF
    /// `PREINITIALIZED -> SHADER_READ_ONLY_OPTIMAL` 初始布局屏障未真正提交给 GPU 执行时调用：
    /// 清空前景、夹层与底层 DMA-BUF 缓存键，迫使下帧重新补发初始布局屏障。
    pub fn invalidate_dmabuf_caches(&mut self) {
        self.overlay.invalidate_dmabuf_cache();
        self.inner_content.invalidate_dmabuf_cache();
        self.underlay_dmabuf_pipe.invalidate_dmabuf_cache();
        self.prev_frame_valid = false;
    }

    /// 离屏渲染完整一帧并输出 PNG（支持 GPU 与 Mesa Lavapipe）。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_offscreen_png(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        sweep: &SweepWaveParams,
        out_path: &Path,
    ) -> FrameRenderStats {
        self.render_offscreen_frame_with_damage(
            glass_instances,
            underlay_seq,
            underlay_bgra,
            &[],
            overlay_seq,
            overlay_bgra,
            &[],
            sweep,
            Some(out_path),
        )
    }

    /// 动态调整局部脏区切换阈值（`0.0` = 强制全屏，`> 1.0` = 强制局部，供压力测试精准标定切换拐点）
    pub fn set_partial_damage_threshold(&mut self, threshold: f32) {
        self.resolved_cfg.partial_damage_threshold = threshold.clamp(0.0, 1.05);
    }

    /// 携带脏矩形离屏渲染一帧（`out_path = None` 时仅执行纯 GPU 渲染与同步，适合精确性能基准测试）。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_offscreen_frame_with_damage(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        out_path: Option<&Path>,
    ) -> FrameRenderStats {
        self.render_offscreen_frame_full(
            glass_instances,
            underlay_seq,
            underlay_bgra,
            underlay_damage,
            overlay_seq,
            overlay_bgra,
            None,
            overlay_damage,
            sweep,
            out_path,
            None,
        )
    }

    /// 完整离屏渲染入口：同时支持前景 `overlay_dmabuf` 零拷贝绑定、局部脏区上传、PNG 导出与内存 RGBA 回读校验。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_offscreen_frame_full(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_dmabuf: Option<&DmaBufBufferData>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        out_path: Option<&Path>,
        readback_rgba: Option<&mut Vec<u8>>,
    ) -> FrameRenderStats {
        self.render_offscreen_frame_with_dmabufs(
            glass_instances,
            underlay_seq,
            underlay_bgra,
            None,
            underlay_damage,
            overlay_seq,
            overlay_bgra,
            overlay_dmabuf,
            overlay_damage,
            sweep,
            out_path,
            readback_rgba,
        )
    }

    /// 将当前 `readback_mem` 中的离屏渲染像素安全映射并转换为 RGBA8（按 `self.color_format` 自动决定是否交换 R/B 通道）。
    /// 全路径返回 `Result`，彻底消除 `map_memory` 或主机内存分配失败时的运行期 Panic。
    ///
    /// # Safety
    /// 调用方必须确保 GPU 对 `self.readback_buf` 的拷贝提交已通过 Fence 完成且无并发映射。
    pub unsafe fn try_readback_rgba(&self) -> Result<Vec<u8>, String> {
        let byte_len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| "readback byte length overflow".to_string())?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(byte_len)
            .map_err(|e| format!("allocate readback rgba buffer failed: {e}"))?;
        rgba.resize(byte_len, 0);

        let ptr = self
            .device
            .map_memory(
                self.readback_mem,
                0,
                byte_len as vk::DeviceSize,
                vk::MemoryMapFlags::empty(),
            )
            .map_err(|e| format!("map readback memory failed: {e:?}"))? as *const u8;
        let raw_pixels = std::slice::from_raw_parts(ptr, byte_len);
        let swap_rb = matches!(
            self.color_format,
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB
        );
        for (dst, src) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(raw_pixels.as_chunks::<4>().0.iter())
        {
            if swap_rb {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
            } else {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
            dst[3] = 255;
        }
        self.device.unmap_memory(self.readback_mem);
        Ok(rgba)
    }

    /// 完整双路零拷贝离屏渲染入口（可恢复 `Result` 版本）：同时支持 `underlay_dmabuf` 与 `overlay_dmabuf`，
    /// 命令录制、队列提交、显存映射与 PNG 落盘全路径返回 `Result`，不触发 Panic。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn try_render_offscreen_frame_with_dmabufs(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_dmabuf: Option<&DmaBufBufferData>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        out_path: Option<&Path>,
        readback_rgba: Option<&mut Vec<u8>>,
    ) -> Result<FrameRenderStats, String> {
        self.try_render_offscreen_frame_with_inner(
            glass_instances,
            underlay_seq,
            underlay_bgra,
            None,
            underlay_dmabuf,
            underlay_damage,
            InnerContentInput::default(),
            overlay_seq,
            overlay_bgra,
            None,
            overlay_dmabuf,
            overlay_damage,
            None,
            sweep,
            [self.width as f32 * 0.35, self.height as f32 * 0.2],
            0.35,
            out_path,
            readback_rgba,
        )
    }

    /// 完整「三层液态玻璃（Underlay + `uInnerContent` 玻璃夹层 + Overlay）」离屏渲染入口（可恢复 `Result`）：
    /// 同时支持三路 `wl_shm` / `zwp_linux_dmabuf_v1` 零拷贝、真实缓冲尺寸 `underlay_extent`/`overlay_extent`、
    /// HiDPI 逻辑坐标 `coord_extent` 与自定义光标追光参数。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn try_render_offscreen_frame_with_inner(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_extent: Option<(u32, u32)>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        inner: InnerContentInput<'_>,
        overlay_seq: u64,
        mut overlay_bgra: Option<&[u8]>,
        overlay_extent: Option<(u32, u32)>,
        overlay_dmabuf: Option<&DmaBufBufferData>,
        overlay_damage: &[PhysicalRect],
        coord_extent: Option<(u32, u32)>,
        sweep: &SweepWaveParams,
        pointer_pos: [f32; 2],
        light_mix: f32,
        out_path: Option<&Path>,
        readback_rgba: Option<&mut Vec<u8>>,
    ) -> Result<FrameRenderStats, String> {
        let t0 = Instant::now();
        self.device
            .reset_command_buffer(self.cmd_buf, vk::CommandBufferResetFlags::empty())
            .map_err(|e| format!("reset offscreen cmd_buf failed: {e:?}"))?;
        self.device
            .begin_command_buffer(
                self.cmd_buf,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| format!("begin offscreen cmd_buf failed: {e:?}"))?;

        let mut used_dmabuf = false;
        if let Some(dmabuf) = overlay_dmabuf {
            if self.try_bind_overlay_dmabuf_slot(self.cmd_buf, 0, dmabuf, overlay_seq) {
                overlay_bgra = None;
                used_dmabuf = true;
            }
        }

        let need_readback = out_path.is_some() || readback_rgba.is_some();
        let final_layout = if need_readback {
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL
        } else {
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        };

        let report = self.record_composite_to_target_slot_with_inner(
            self.cmd_buf,
            0,
            self.offscreen_image,
            self.offscreen_view,
            vk::Extent2D {
                width: self.width,
                height: self.height,
            },
            final_layout,
            glass_instances,
            underlay_seq,
            underlay_bgra,
            underlay_extent,
            underlay_dmabuf,
            underlay_damage,
            inner,
            overlay_seq,
            overlay_bgra,
            overlay_extent,
            overlay_damage,
            coord_extent,
            sweep,
            pointer_pos,
            light_mix,
        );

        if need_readback {
            let region = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                })];
            self.device.cmd_copy_image_to_buffer(
                self.cmd_buf,
                self.offscreen_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.readback_buf,
                &region,
            );
        }
        if let Err(e) = self.device.end_command_buffer(self.cmd_buf) {
            self.invalidate_dmabuf_caches();
            return Err(format!("end offscreen cmd_buf failed: {e:?}"));
        }

        if let Err(e) = self.device.reset_fences(&[self.fence]) {
            self.invalidate_dmabuf_caches();
            return Err(format!("reset offscreen fence failed: {e:?}"));
        }
        let cmds = [self.cmd_buf];
        if let Err(e) = self.device.queue_submit(
            self.queue,
            &[vk::SubmitInfo::default().command_buffers(&cmds)],
            self.fence,
        ) {
            self.invalidate_dmabuf_caches();
            return Err(format!("offscreen queue_submit failed: {e:?}"));
        }
        self.device
            .wait_for_fences(&[self.fence], true, u64::MAX)
            .map_err(|e| format!("offscreen wait_for_fences failed: {e:?}"))?;
        let gpu_ms = t0.elapsed().as_secs_f64() * 1000.0;

        if need_readback {
            let rgba = self.try_readback_rgba()?;
            if let Some(out_path) = out_path {
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("create png output dir failed: {e}"))?;
                    }
                }
                let file = File::create(out_path)
                    .map_err(|e| format!("create png '{}' failed: {e}", out_path.display()))?;
                let mut encoder = png::Encoder::new(BufWriter::new(file), self.width, self.height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder
                    .write_header()
                    .map_err(|e| format!("write png header failed: {e}"))?;
                writer
                    .write_image_data(&rgba)
                    .map_err(|e| format!("write png pixels failed: {e}"))?;
            }
            if let Some(out_vec) = readback_rgba {
                *out_vec = rgba;
            }
        }

        let rendered_panels = glass_instances.len().min(MAX_GLASS_INSTANCES);
        Ok(FrameRenderStats {
            device_name: self.device_name.clone(),
            width: self.width,
            height: self.height,
            mip_extent: (
                self.mip_pyramid.extent.width,
                self.mip_pyramid.extent.height,
            ),
            mip_levels: self.mip_pyramid.mip_levels,
            glass_panels: rendered_panels,
            ssbo_bytes: std::mem::size_of_val(&glass_instances[..rendered_panels]),
            glass_draw_calls: if rendered_panels == 0 || !self.pyramid_initialized {
                0
            } else {
                1
            },
            overlay_draw_calls: if overlay_bgra.is_some()
                || used_dmabuf
                || self.overlay.slot_uses_external(0)
            {
                1
            } else {
                0
            },
            wave_draw_calls: if self.resolved_cfg.wave_effects_enabled
                && sweep.active
                && self.pyramid_initialized
            {
                1
            } else {
                0
            },
            ran_downsample_pass: report.ran_downsample,
            used_partial_mip: report.used_partial_mip,
            used_partial_overlay: report.used_partial_overlay,
            used_dmabuf,
            used_underlay_dmabuf: report.used_underlay_dmabuf,
            mip_dirty_area_pct: report.mip_dirty_area_pct,
            gpu_ms,
        })
    }

    /// 完整双路零拷贝离屏渲染兼容包装：委托至 [`Self::try_render_offscreen_frame_with_dmabufs`]，
    /// 失败时打印诊断日志并安全降级返回统计对象，绝不触发运行期 Panic。
    ///
    /// # Safety
    /// 调用者必须确保此时不存在并发访问同一 `VulkanGlassEngine` 内部 `cmd_buf`、`fence` 或回读缓冲的提交。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn render_offscreen_frame_with_dmabufs(
        &mut self,
        glass_instances: &[GlassInstance],
        underlay_seq: u64,
        underlay_bgra: Option<&[u8]>,
        underlay_dmabuf: Option<&DmaBufBufferData>,
        underlay_damage: &[PhysicalRect],
        overlay_seq: u64,
        overlay_bgra: Option<&[u8]>,
        overlay_dmabuf: Option<&DmaBufBufferData>,
        overlay_damage: &[PhysicalRect],
        sweep: &SweepWaveParams,
        out_path: Option<&Path>,
        readback_rgba: Option<&mut Vec<u8>>,
    ) -> FrameRenderStats {
        match self.try_render_offscreen_frame_with_dmabufs(
            glass_instances,
            underlay_seq,
            underlay_bgra,
            underlay_dmabuf,
            underlay_damage,
            overlay_seq,
            overlay_bgra,
            overlay_dmabuf,
            overlay_damage,
            sweep,
            out_path,
            readback_rgba,
        ) {
            Ok(stats) => stats,
            Err(err) => {
                eprintln!("[VulkanGlassEngine] offscreen frame failed gracefully: {err}");
                FrameRenderStats {
                    device_name: self.device_name.clone(),
                    width: self.width,
                    height: self.height,
                    mip_extent: (
                        self.mip_pyramid.extent.width,
                        self.mip_pyramid.extent.height,
                    ),
                    mip_levels: self.mip_pyramid.mip_levels,
                    glass_panels: 0,
                    ssbo_bytes: 0,
                    glass_draw_calls: 0,
                    overlay_draw_calls: 0,
                    wave_draw_calls: 0,
                    ran_downsample_pass: false,
                    used_partial_mip: false,
                    used_partial_overlay: false,
                    used_dmabuf: false,
                    used_underlay_dmabuf: false,
                    mip_dirty_area_pct: 0.0,
                    gpu_ms: 0.0,
                }
            }
        }
    }
}

impl Drop for VulkanGlassEngine {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            if let Some(snap) = self.prev_frame_snapshot.take() {
                self.device.destroy_sampler(snap.sampler, None);
                self.device.destroy_image_view(snap.view, None);
                self.device.destroy_image(snap.image, None);
                self.device.free_memory(snap.mem, None);
            }
            std::mem::ManuallyDrop::drop(&mut self.wave_renderer);
            std::mem::ManuallyDrop::drop(&mut self.overlay);
            std::mem::ManuallyDrop::drop(&mut self.inner_content);
            std::mem::ManuallyDrop::drop(&mut self.underlay_dmabuf_pipe);
            std::mem::ManuallyDrop::drop(&mut self.backdrop_blit);
            std::mem::ManuallyDrop::drop(&mut self.glass_renderer);
            std::mem::ManuallyDrop::drop(&mut self.mip_pyramid);
            std::mem::ManuallyDrop::drop(&mut self.pipeline_cache);
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_command_pool(self.cmd_pool, None);
            self.device.destroy_buffer(self.readback_buf, None);
            self.device.free_memory(self.readback_mem, None);
            self.device.destroy_image_view(self.offscreen_view, None);
            self.device.destroy_image(self.offscreen_image, None);
            self.device.free_memory(self.offscreen_mem, None);
            self.device.unmap_memory(self.mip_stage_mem);
            self.device.destroy_buffer(self.mip_stage_buf, None);
            self.device.free_memory(self.mip_stage_mem, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vulkan_engine_dynamic_resize_preserves_pipelines_and_composites_cleanly() {
        unsafe {
            let mut engine = VulkanGlassEngine::new(
                640,
                400,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            let orig_overlay_pipe = engine.overlay.pipeline;
            let orig_backdrop_pipe = engine.backdrop_blit.pipeline;
            let orig_underlay_pipe = engine.underlay_dmabuf_pipe.pipeline;
            let sweep = SweepWaveParams::default();

            for &(w, h) in &[(640u32, 400u32), (1024, 600), (480, 640), (1280, 720)] {
                engine
                    .resize(w, h, Atmosphere::GalleryLight)
                    .expect("dynamic resize failed");
                assert_eq!((engine.width, engine.height), (w, h));
                assert_eq!(
                    engine.overlay.pipeline, orig_overlay_pipe,
                    "resize must never recompile SurfaceOverlayPipeline"
                );
                assert_eq!(
                    engine.backdrop_blit.pipeline, orig_backdrop_pipe,
                    "resize must never recompile backdrop_blit pipeline"
                );
                assert_eq!(
                    engine.underlay_dmabuf_pipe.pipeline, orig_underlay_pipe,
                    "resize must never recompile underlay_dmabuf_pipe pipeline"
                );

                let ov_len = (w as usize) * (h as usize) * 4;
                let mut ov = vec![0u8; ov_len];
                // 在左上角涂一块非透明蓝绿前景像素（BGRA: B=220, G=160, R=40, A=255）验证 Overlay 与引擎同步缩放
                for y in 16..48 {
                    for x in 16..48 {
                        let off = (y * w as usize + x) * 4;
                        ov[off] = 220;
                        ov[off + 1] = 160;
                        ov[off + 2] = 40;
                        ov[off + 3] = 255;
                    }
                }
                let mut rgba = Vec::new();
                let stats = engine.render_offscreen_frame_full(
                    &[],
                    0,
                    None,
                    &[],
                    w as u64 + h as u64,
                    Some(&ov),
                    None,
                    &[],
                    &sweep,
                    None,
                    Some(&mut rgba),
                );
                assert_eq!(rgba.len(), ov_len);
                assert!(stats.ran_downsample_pass);
                assert_eq!(stats.overlay_draw_calls, 1);
                let sample_off = (32 * w as usize + 32) * 4;
                // readback_rgba 为 RGBA 顺序：R≈40, G≈160, B≈220, A=255
                assert!(
                    rgba[sample_off + 2] > 180 && rgba[sample_off + 1] > 120,
                    "resized frame {w}x{h} must present valid overlay pixels (got {:?})",
                    &rgba[sample_off..sample_off + 4]
                );
            }
        }
    }

    #[test]
    fn vulkan_engine_cross_size_underlay_overlay_and_glass_tolerance() {
        unsafe {
            // 引擎处于 960x600（模拟拖拽缩放后的新物理 Swapchain 或 1.5x HiDPI），
            // 客户端尚处于上一帧 640x400 缓冲（左半红色 Underlay + 右半蓝绿 Overlay + 居中液态玻璃）
            let mut engine = VulkanGlassEngine::new(
                960,
                600,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            let (bw, bh) = (640u32, 400u32);
            let mut u_bgra = vec![0u8; (bw * bh * 4) as usize];
            let mut o_bgra = vec![0u8; (bw * bh * 4) as usize];
            for y in 0..bh as usize {
                for x in 0..bw as usize {
                    let off = (y * bw as usize + x) * 4;
                    // 整幅 Underlay 涂亮红 (BGRA: 20, 30, 230, 255)
                    u_bgra[off] = 20;
                    u_bgra[off + 1] = 30;
                    u_bgra[off + 2] = 230;
                    u_bgra[off + 3] = 255;
                    // 右半 Overlay 涂不透明青蓝 (BGRA: 230, 200, 30, 255)
                    if x >= (bw as usize / 2) {
                        o_bgra[off] = 230;
                        o_bgra[off + 1] = 200;
                        o_bgra[off + 2] = 30;
                        o_bgra[off + 3] = 255;
                    }
                }
            }
            let sweep = SweepWaveParams::default();
            let panel = smithay_liquid_glass::GlassInstance::from_rect_and_style(
                [240.0, 150.0, 160.0, 100.0],
                smithay_liquid_glass::GlassStyle::default(),
            );

            engine
                .device
                .reset_command_buffer(engine.cmd_buf, vk::CommandBufferResetFlags::empty())
                .unwrap();
            engine
                .device
                .begin_command_buffer(
                    engine.cmd_buf,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
            let _ = engine.record_composite_to_target_slot_tolerant(
                engine.cmd_buf,
                0,
                engine.offscreen_image,
                engine.offscreen_view,
                vk::Extent2D {
                    width: engine.width,
                    height: engine.height,
                },
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                &[panel],
                1,
                Some(&u_bgra),
                Some((bw, bh)),
                None,
                &[],
                1,
                Some(&o_bgra),
                Some((bw, bh)),
                &[],
                Some((bw, bh)),
                &sweep,
                [320.0, 200.0],
                0.5,
            );
            let copy = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: engine.width,
                    height: engine.height,
                    depth: 1,
                })];
            engine.device.cmd_copy_image_to_buffer(
                engine.cmd_buf,
                engine.offscreen_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                engine.readback_buf,
                &copy,
            );
            engine.device.end_command_buffer(engine.cmd_buf).unwrap();
            engine.device.reset_fences(&[engine.fence]).unwrap();
            let cmds = [engine.cmd_buf];
            let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
            engine
                .device
                .queue_submit(engine.queue, &submit, engine.fence)
                .unwrap();
            engine
                .device
                .wait_for_fences(&[engine.fence], true, u64::MAX)
                .unwrap();

            let total_bytes = (engine.width * engine.height * 4) as usize;
            let ptr = engine
                .device
                .map_memory(
                    engine.readback_mem,
                    0,
                    total_bytes as vk::DeviceSize,
                    vk::MemoryMapFlags::empty(),
                )
                .unwrap() as *const u8;
            let bgra = std::slice::from_raw_parts(ptr, total_bytes).to_vec();
            engine.device.unmap_memory(engine.readback_mem);

            // 左侧 (x=120, y=300) 必须是缩放铺满的亮红 Underlay（BGRA: B≈20, G≈30, R≈230）
            let left_off = (300 * engine.width as usize + 120) * 4;
            assert!(
                bgra[left_off + 2] > 200 && bgra[left_off] < 60,
                "cross-size underlay must fill left side seamlessly (got BGRA={:?})",
                &bgra[left_off..left_off + 4]
            );
            // 右侧远端 (x=860, y=300，远超旧宽度 640!) 必须是缩放铺满的青蓝 Overlay（BGRA: B≈230, G≈200, R≈30）
            let right_off = (300 * engine.width as usize + 860) * 4;
            assert!(
                bgra[right_off] > 200 && bgra[right_off + 1] > 170 && bgra[right_off + 2] < 60,
                "cross-size overlay must stretch across full 960px viewport without right-edge clipping (got BGRA={:?})",
                &bgra[right_off..right_off + 4]
            );
        }
    }

    #[test]
    fn vulkan_engine_two_phase_resize_preserves_state_on_staged_failure_and_blocks_oob_mip_write() {
        unsafe {
            let mut engine = VulkanGlassEngine::new(
                480,
                320,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            let orig_mip_extent = engine.mip_pyramid.extent;
            let orig_u16_len = engine.mip_stage_u16_len;

            // 模拟阶段一：mip_pyramid.prepare_resize 成功，但随后的 backdrop_blit.prepare_resize_backing 因超限失败
            let staged_mip = engine
                .mip_pyramid
                .prepare_resize(&engine.instance, engine.phys_dev, 384, 256, 5)
                .expect("prepare mip resize must succeed");
            assert!(staged_mip.is_some());
            let bad_backdrop = engine.backdrop_blit.prepare_resize_backing(
                &engine.instance,
                engine.phys_dev,
                768,
                512,
                256, // 故意给小于目标尺寸的上限以触发阶段一失败
            );
            assert!(bad_backdrop.is_err());
            // 丢弃预构建对象模拟提前返回 Err：原 mip_pyramid 与 mip_stage_u16_len 必须完好无损！
            drop(staged_mip);
            assert_eq!(engine.mip_pyramid.extent, orig_mip_extent);
            assert_eq!(engine.mip_stage_u16_len, orig_u16_len);

            // 验证 stage_composited_backdrop_region 的显式容量守卫可拦截越界写
            engine.mip_stage_u16_len = 16;
            assert!(
                engine
                    .stage_composited_backdrop_region(0, None, None, None)
                    .is_none(),
                "OOB mip staging write must be blocked by mip_stage_u16_len guard"
            );
            engine.mip_stage_u16_len = orig_u16_len;

            // 恢复后可恢复离屏渲染 + try_readback_rgba 正常工作
            let sweep = SweepWaveParams::default();
            let mut rgba = Vec::new();
            let stats = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &sweep,
                    None,
                    Some(&mut rgba),
                )
                .expect("fallible offscreen render must succeed");
            assert_eq!(stats.width, 480);
            assert_eq!(rgba.len(), 480 * 320 * 4);
        }
    }

    #[test]
    fn glass_renderer_rejects_zero_max_instances_and_rebind_backdrop_updates_sharp_binding() {
        use smithay_liquid_glass::{
            BackdropMipPyramid, GlassRendererConfig, GlassRendererError, LiquidGlassRenderer,
        };

        unsafe {
            let engine = VulkanGlassEngine::new(
                320,
                200,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            let shaders = builtin_shaders().expect("builtin shaders");
            let pyramid = BackdropMipPyramid::new(
                &engine.instance,
                engine.phys_dev,
                engine.device.clone(),
                160,
                100,
                4,
                &shaders.downsample_13tap_comp,
            )
            .expect("create standalone BackdropMipPyramid");

            // Low #8: max_instances == 0 必须在 vkCreateBuffer 前返回 InvalidConfig
            let zero_cfg = GlassRendererConfig {
                color_format: engine.color_format,
                max_instances: 0,
                descriptor_slots: 1,
            };
            let err = LiquidGlassRenderer::new(
                &engine.instance,
                engine.phys_dev,
                engine.device.clone(),
                zero_cfg,
                &pyramid,
                &shaders.liquid_glass_vert,
                &shaders.liquid_glass_frag,
            )
            .err()
            .expect("max_instances=0 must be rejected before vkCreateBuffer");
            assert!(
                matches!(err, GlassRendererError::InvalidConfig(_)),
                "expected InvalidConfig, got {err:?}"
            );

            // Medium #1: 独立使用 LiquidGlassRenderer（未调 bind_sharp_backdrop）在 pyramid.resize() 后
            // 仅调用 rebind_backdrop(&pyramid)，必须同步更新 binding=2（uBackdropSharp），杜绝悬垂描述符 UAF！
            let mut standalone_pyramid = pyramid;
            let mut renderer = LiquidGlassRenderer::new(
                &engine.instance,
                engine.phys_dev,
                engine.device.clone(),
                GlassRendererConfig {
                    color_format: engine.color_format,
                    max_instances: 8,
                    descriptor_slots: 1,
                },
                &standalone_pyramid,
                &shaders.liquid_glass_vert,
                &shaders.liquid_glass_frag,
            )
            .expect("create standalone LiquidGlassRenderer");

            standalone_pyramid
                .resize(&engine.instance, engine.phys_dev, 240, 140, 4)
                .expect("resize standalone pyramid");
            renderer.rebind_backdrop(&standalone_pyramid);

            // 用新金字塔真实跑一次 rawLod=0.0 的清澈玻璃绘制（强制触发 binding=2 uBackdropSharp 采样），验证无 UAF/崩溃
            let panel = smithay_liquid_glass::GlassInstance::from_rect_and_style(
                [40.0, 30.0, 120.0, 80.0],
                smithay_liquid_glass::GlassStyle::default(),
            );
            renderer.update_instances(&[panel]).expect("update instances");

            engine
                .device
                .reset_command_buffer(engine.cmd_buf, vk::CommandBufferResetFlags::empty())
                .unwrap();
            engine
                .device
                .begin_command_buffer(
                    engine.cmd_buf,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
            // 先把新金字塔从 UNDEFINED 转换至 SHADER_READ_ONLY_OPTIMAL
            let pyr_barrier = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(standalone_pyramid.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: standalone_pyramid.mip_levels,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            let target_barrier = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .image(engine.offscreen_image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            engine.device.cmd_pipeline_barrier(
                engine.cmd_buf,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[pyr_barrier[0], target_barrier[0]],
            );
            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(engine.offscreen_view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let ri = vk::RenderingInfo::default()
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D {
                        width: engine.width,
                        height: engine.height,
                    },
                })
                .layer_count(1)
                .color_attachments(&att);
            engine.device.cmd_begin_rendering(engine.cmd_buf, &ri);
            engine.device.cmd_set_viewport(
                engine.cmd_buf,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: engine.width as f32,
                    height: engine.height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            engine.device.cmd_set_scissor(
                engine.cmd_buf,
                0,
                &[vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: vk::Extent2D {
                        width: engine.width,
                        height: engine.height,
                    },
                }],
            );
            renderer.record_draw(
                engine.cmd_buf,
                engine.width as f32,
                engine.height as f32,
                0,
                1,
            );
            engine.device.cmd_end_rendering(engine.cmd_buf);
            engine.device.end_command_buffer(engine.cmd_buf).unwrap();
            engine.device.reset_fences(&[engine.fence]).unwrap();
            let cmds = [engine.cmd_buf];
            engine
                .device
                .queue_submit(
                    engine.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cmds)],
                    engine.fence,
                )
                .unwrap();
            engine
                .device
                .wait_for_fences(&[engine.fence], true, u64::MAX)
                .unwrap();
            let _ = engine.device.device_wait_idle();
            drop(renderer);
            drop(standalone_pyramid);
        }
    }

    #[test]
    fn failed_mip_staging_does_not_mark_pyramid_initialized_or_sample_undefined() {
        unsafe {
            let mut engine = VulkanGlassEngine::new(
                320,
                200,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            engine.resolved_cfg.wave_effects_enabled = true;
            assert!(!engine.pyramid_initialized);
            let orig_u16_len = engine.mip_stage_u16_len;

            // 故意截断 mip_stage_u16_len 迫使 stage_composited_backdrop_region 返回 None
            engine.mip_stage_u16_len = 8;
            let panel = smithay_liquid_glass::GlassInstance::from_rect_and_style(
                [40.0, 30.0, 120.0, 80.0],
                smithay_liquid_glass::GlassStyle::default(),
            );
            let sweep = SweepWaveParams {
                active: true,
                ..Default::default()
            };
            let stats_blocked = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[panel],
                    1,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &sweep,
                    None,
                    None,
                )
                .expect("frame with blocked mip staging must still submit cleanly");
            assert!(
                !engine.pyramid_initialized,
                "pyramid_initialized must stay false when mip staging failed"
            );
            assert!(
                engine.backdrop_dirty,
                "backdrop_dirty must stay true so next healthy frame retries mip upload"
            );
            assert_eq!(engine.uploaded_underlay_seq, 0);
            assert!(!stats_blocked.ran_downsample_pass);
            assert_eq!(
                stats_blocked.glass_draw_calls, 0,
                "must not sample UNDEFINED mip pyramid in Pass 3"
            );
            assert_eq!(
                stats_blocked.wave_draw_calls, 0,
                "must not sample UNDEFINED mip pyramid in Pass 5"
            );

            // 恢复容量后下一帧必须正常完成降采样并激活 Pass 3 / Pass 5
            engine.mip_stage_u16_len = orig_u16_len;
            let stats_ok = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[panel],
                    1,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &sweep,
                    None,
                    None,
                )
                .expect("recovered frame must succeed");
            assert!(engine.pyramid_initialized);
            assert!(!engine.backdrop_dirty);
            assert_eq!(engine.uploaded_underlay_seq, 1);
            assert!(stats_ok.ran_downsample_pass);
            assert_eq!(stats_ok.glass_draw_calls, 1);
            assert_eq!(stats_ok.wave_draw_calls, 1);
        }
    }

    #[test]
    fn alternating_overlay_extents_reuse_backing_without_reallocation_or_edge_bleed_and_invalidate_dmabuf() {
        unsafe {
            let mut engine = VulkanGlassEngine::new(
                480,
                320,
                Atmosphere::GalleryLight,
                &[],
                false,
            );
            let sweep = SweepWaveParams::default();

            // 1. 先上传满尺寸 480x320 的纯红 Overlay（填满整个后备纹理，故意在右/下边留下红色残留）
            let mut red_full = vec![0u8; 480 * 320 * 4];
            for px in red_full.as_chunks_mut::<4>().0.iter_mut() {
                px[0] = 0;   // B
                px[1] = 0;   // G
                px[2] = 240; // R
                px[3] = 255; // A
            }
            let _ = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    1,
                    Some(&red_full),
                    None,
                    &[],
                    &sweep,
                    None,
                    None,
                )
                .expect("full red frame");
            let backing_img_after_full = engine.overlay.surface_image;

            // 2. 在 480x320 后备容量内高频交替提交不同小尺寸，验证 surface_image 句柄零重建（零 device_wait_idle）！
            let oscillating = [(478u32, 318u32), (480, 316), (476, 320), (400, 240)];
            for (idx, &(ow, oh)) in oscillating.iter().enumerate() {
                let mut green = vec![0u8; (ow * oh * 4) as usize];
                for px in green.as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = 20;  // B
                    px[1] = 230; // G
                    px[2] = 20;  // R
                    px[3] = 255; // A
                }
                engine
                    .device
                    .reset_command_buffer(engine.cmd_buf, vk::CommandBufferResetFlags::empty())
                    .unwrap();
                engine
                    .device
                    .begin_command_buffer(
                        engine.cmd_buf,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .unwrap();
                let _ = engine.record_composite_to_target_slot_tolerant(
                    engine.cmd_buf,
                    0,
                    engine.offscreen_image,
                    engine.offscreen_view,
                    vk::Extent2D {
                        width: engine.width,
                        height: engine.height,
                    },
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    &[],
                    0,
                    None,
                    None,
                    None,
                    &[],
                    (idx as u64) + 10,
                    Some(&green),
                    Some((ow, oh)),
                    &[],
                    Some((ow, oh)),
                    &sweep,
                    [0.0, 0.0],
                    0.0,
                );
                let copy = [vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: engine.width,
                        height: engine.height,
                        depth: 1,
                    })];
                engine.device.cmd_copy_image_to_buffer(
                    engine.cmd_buf,
                    engine.offscreen_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    engine.readback_buf,
                    &copy,
                );
                engine.device.end_command_buffer(engine.cmd_buf).unwrap();
                engine.device.reset_fences(&[engine.fence]).unwrap();
                let cmds = [engine.cmd_buf];
                engine
                    .device
                    .queue_submit(
                        engine.queue,
                        &[vk::SubmitInfo::default().command_buffers(&cmds)],
                        engine.fence,
                    )
                    .unwrap();
                engine
                    .device
                    .wait_for_fences(&[engine.fence], true, u64::MAX)
                    .unwrap();

                assert_eq!(
                    engine.overlay.surface_image, backing_img_after_full,
                    "oscillating overlay {ow}x{oh} inside 480x320 capacity must reuse backing without reallocation"
                );
                assert_eq!(engine.overlay.active_width, ow);
                assert_eq!(engine.overlay.active_height, oh);

                // 最右下角边界像素 (479, 319) 必须为纯绿且绝不能渗入旧 480x320 的红色残留像素！
                let rgba = engine.try_readback_rgba().expect("readback");
                let corner_off = (319 * 480 + 479) * 4;
                assert!(
                    rgba[corner_off + 1] > 200 && rgba[corner_off] < 45,
                    "sub-backing reuse at {ow}x{oh} leaked stale red pixels at right/bottom edge: RGBA={:?}",
                    &rgba[corner_off..corner_off + 4]
                );
            }

            // 3. Low #7: 验证 invalidate_dmabuf_caches 清空两路 cached_dmabuf_seq
            engine.overlay.cached_dmabuf_seq = 77;
            engine.underlay_dmabuf_pipe.cached_dmabuf_seq = 88;
            engine.invalidate_dmabuf_caches();
            assert_eq!(engine.overlay.cached_dmabuf_seq, 0);
            assert!(engine.overlay.cached_dmabuf.is_none());
            assert_eq!(engine.underlay_dmabuf_pipe.cached_dmabuf_seq, 0);
            assert!(engine.underlay_dmabuf_pipe.cached_dmabuf.is_none());
        }
    }

    #[test]
    fn vulkan_v34_bezel_mirror_rim_and_light_surface_gather_sweep_render_cleanly() {
        unsafe {
            let (w, h) = (320u32, 240u32);
            let mut engine = VulkanGlassEngine::new(w, h, Atmosphere::GalleryLight, &[], false);
            engine.resolved_cfg.wave_effects_enabled = true;
            let no_sweep = SweepWaveParams::default();

            // 1. GlassMaterial::Bezel (Glisse 端缘厚玻璃 + 7-Tap 连续色散) 在双色高对比背景上渲染
            let mut stripe_bg = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let off = ((y * w + x) * 4) as usize;
                    if x < w / 2 {
                        // 左半：高饱和深蓝 BGRA
                        stripe_bg[off] = 240;
                        stripe_bg[off + 1] = 80;
                        stripe_bg[off + 2] = 20;
                        stripe_bg[off + 3] = 255;
                    } else {
                        // 右半：高饱和暖橙红 BGRA
                        stripe_bg[off] = 25;
                        stripe_bg[off + 1] = 95;
                        stripe_bg[off + 2] = 248;
                        stripe_bg[off + 3] = 255;
                    }
                }
            }
            let bezel_style = smithay_liquid_glass::GlassStyle::bezel_edge_glass(
                20.0,
                18.0,
                0.24,
                [1.0, 1.0, 1.0, 0.08],
                true,
            );
            let bezel_inst =
                GlassInstance::from_rect_and_style([100.0, 60.0, 120.0, 120.0], bezel_style);
            let mut rgba_bezel = Vec::new();
            let stats_bezel = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[bezel_inst],
                    1,
                    Some(&stripe_bg),
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut rgba_bezel),
                )
                .expect("Bezel offscreen render");
            assert_eq!(stats_bezel.glass_draw_calls, 1);
            assert_eq!(rgba_bezel.len(), (w * h * 4) as usize);
            // 验证 Bezel 内部存在折射混合（同时出现偏蓝与偏红/暖色，无全黑/全白损坏）
            let p_left = ((120 * w + 112) * 4) as usize;
            let p_right = ((120 * w + 208) * 4) as usize;
            assert!(
                rgba_bezel[p_left + 2] > rgba_bezel[p_left] + 30
                    && rgba_bezel[p_right] > rgba_bezel[p_right + 2] + 30,
                "Bezel glass must refract left blue & right orange cleanly: left={:?}, right={:?}",
                &rgba_bezel[p_left..p_left + 4],
                &rgba_bezel[p_right..p_right + 4]
            );

            // 2. 实时 MIRROR 边缘环境反射与有色弹射边缘光：对比中性灰背景 vs 紧邻鲜红热色条
            let mut neutral_bg = vec![0u8; (w * h * 4) as usize];
            for px in neutral_bg.as_chunks_mut::<4>().0.iter_mut() {
                px[0] = 128;
                px[1] = 128;
                px[2] = 128;
                px[3] = 255;
            }
            let mut vivid_neighbor_bg = neutral_bg.clone();
            // 在玻璃面板右侧紧邻外侧 x = 224..290 铺设高饱和鲜红条（玻璃面板本身在 x = 100..220 覆盖灰底）
            for y in 40..200 {
                for x in 222..290 {
                    let off = ((y * w + x) * 4) as usize;
                    vivid_neighbor_bg[off] = 10;     // B
                    vivid_neighbor_bg[off + 1] = 20; // G
                    vivid_neighbor_bg[off + 2] = 255; // R
                    vivid_neighbor_bg[off + 3] = 255;
                }
            }
            let clear_style = smithay_liquid_glass::GlassStyle::crystal_clear_button(
                80.0,
                [1.0, 1.0, 1.0],
                0.08,
                0.0,
            );
            let clear_inst =
                GlassInstance::from_rect_and_style([100.0, 80.0, 120.0, 80.0], clear_style);
            let mut rgba_neutral = Vec::new();
            engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[clear_inst],
                    2,
                    Some(&neutral_bg),
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut rgba_neutral),
                )
                .expect("neutral rim render");
            let mut rgba_vivid = Vec::new();
            engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[clear_inst],
                    3,
                    Some(&vivid_neighbor_bg),
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut rgba_vivid),
                )
                .expect("vivid rim render");
            // 统计玻璃右边缘内侧 x = 212..219, y = 100..140 的 R-B 色偏，紧邻鲜红条时必须显著偏暖！
            let rim_warmth = |buf: &[u8]| -> i64 {
                let mut acc = 0i64;
                for y in 100..140 {
                    for x in 212..219 {
                        let off = ((y * w + x) * 4) as usize;
                        acc += buf[off] as i64 - buf[off + 2] as i64;
                    }
                }
                acc
            };
            let w_neutral = rim_warmth(&rgba_neutral);
            let w_vivid = rim_warmth(&rgba_vivid);
            assert!(
                w_vivid > w_neutral + 400,
                "Real-time MIRROR rim reflection must pick up adjacent vivid red strip (vivid={w_vivid}, neutral={w_neutral})"
            );

            // 3. Pass 5 wave_sweep.frag v3.4.9-3.4.10: Light Surface (0x100) vs Dark Surface & Gather-Before-Leave
            let mut white_bg = vec![245u8; (w * h * 4) as usize];
            for px in white_bg.as_chunks_mut::<4>().0.iter_mut() {
                px[3] = 255;
            }
            let dark_sweep = SweepWaveParams {
                active: true,
                origin_mode: 0,
                origin_px: [160.0, 0.0],
                progress: 0.45,
                lean: 0.8,
                colors: [
                    [0.06, 0.72, 0.96, 0.0],
                    [0.32, 0.42, 0.98, 1.0],
                    [0.72, 0.24, 0.96, 1.0],
                    [0.14, 0.92, 0.78, 1.0],
                ],
            };
            let light_sweep = dark_sweep.with_light_surface(true);
            let mut rgba_dark_sw = Vec::new();
            let mut rgba_light_sw = Vec::new();
            let st_dark = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    4,
                    Some(&white_bg),
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &dark_sweep,
                    None,
                    Some(&mut rgba_dark_sw),
                )
                .expect("dark sweep render");
            let st_light = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    4,
                    Some(&white_bg),
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &light_sweep,
                    None,
                    Some(&mut rgba_light_sw),
                )
                .expect("light sweep render");
            assert_eq!(st_dark.wave_draw_calls, 1);
            assert_eq!(st_light.wave_draw_calls, 1);
            assert_ne!(
                rgba_dark_sw, rgba_light_sw,
                "Light Surface wave mode (0x100) must produce distinct rendering from Dark Surface mode"
            );

            // Gather-Before-Leave (progress = 0.0, lean = 0.85) on edge mode 0 and center mode 4
            for base_mode in [0u32, 4u32] {
                let gather_prelaunch = SweepWaveParams {
                    active: true,
                    origin_mode: base_mode | smithay_liquid_glass::SWEEP_FLAG_LIGHT_SURFACE,
                    origin_px: if base_mode == 4 { [160.0, 120.0] } else { [160.0, 0.0] },
                    progress: 0.0,
                    lean: 0.85,
                    colors: light_sweep.colors,
                };
                let mut rgba_gather = Vec::new();
                let st_g = engine
                    .try_render_offscreen_frame_with_dmabufs(
                        &[],
                        4,
                        Some(&white_bg),
                        None,
                        &[],
                        0,
                        None,
                        None,
                        &[],
                        &gather_prelaunch,
                        None,
                        Some(&mut rgba_gather),
                    )
                    .expect("gather-before-leave render");
                assert_eq!(st_g.wave_draw_calls, 1);
                // 确认发波前聚拢确实对页面画出了可见的边缘/环形发光与色泽变化
                let diff_pixels = rgba_gather
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|p| (p[0] as i32 - 245).abs() > 4 || (p[1] as i32 - 245).abs() > 4 || (p[2] as i32 - 245).abs() > 4)
                    .count();
                assert!(
                    diff_pixels > 50,
                    "Gather-Before-Leave mode {base_mode} must emit visible pre-launch gather glow (diff_pixels={diff_pixels})"
                );
            }
        }
    }

    #[test]
    fn vulkan_glass_sandwich_depth_refraction_frost_bg_crisp_icon_edge_bend_and_fresnel_cover() {
        let (w, h) = (320u32, 220u32);
        let cfg = GlassRuntimeConfig::default();
        let mut engine = unsafe {
            VulkanGlassEngine::new_with_config(
                w,
                h,
                Atmosphere::Glacier,
                &[],
                false,
                &cfg,
            )
        };

        // 1. 高对比度黑白棋盘格底层（周期 8px）：经 blur_lod = 3.2 磨砂后对比度大幅衰减
        let mut checker_bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let bright = ((x / 8) + (y / 8)) % 2 == 0;
                let v = if bright { 235u8 } else { 25u8 };
                checker_bgra[idx] = v;
                checker_bgra[idx + 1] = v;
                checker_bgra[idx + 2] = v;
                checker_bgra[idx + 3] = 255;
            }
        }

        // 2. 玻璃夹层清晰透明图标纹理 uInnerContent（BGRA Premultiplied）：
        //    - 卡片中心 x ∈ [154..166], y ∈ [95..125]：锐利红色矩形（验证背景高度磨砂时图标仍刀锋般清晰）
        //    - 卡片左弧缘内侧 x ∈ [52..58], y ∈ [95..125]：锐利亮青色竖条（验证边缘按 k*bend 折射与 RGB 色散）
        let mut inner_bgra = vec![0u8; (w * h * 4) as usize];
        for y in 95..125 {
            for x in 154..166 {
                let idx = ((y * w + x) * 4) as usize;
                inner_bgra[idx] = 16;      // B
                inner_bgra[idx + 1] = 32;  // G
                inner_bgra[idx + 2] = 240; // R
                inner_bgra[idx + 3] = 255; // A
            }
            for x in 52..58 {
                let idx = ((y * w + x) * 4) as usize;
                inner_bgra[idx] = 245;     // B
                inner_bgra[idx + 1] = 235; // G
                inner_bgra[idx + 2] = 240; // R (纯白竖条以便清晰观测边缘 R/B 色散分离)
                inner_bgra[idx + 3] = 255; // A
            }
        }

        let make_card = |inner_depth: f32, press_light_strength: f32| {
            let mut st = smithay_liquid_glass::GlassStyle::field_or_surface(
                28.0,
                [0.92, 0.96, 1.0],
                0.14,
                3.2,
                true,
            );
            st.blur_lod = 3.2;
            st.blur_edge = 3.5;
            st.refraction_px = 42.0;
            st.bevel_ratio = 0.45;
            st.dispersion = 0.45;
            st.rim_intensity = 0.72;
            st.inner_depth = inner_depth;
            if press_light_strength > 0.0 {
                st.press_light = [0.0, 0.0, 90.0, press_light_strength];
            }
            GlassInstance::from_rect_and_style([40.0, 40.0, 240.0, 140.0], st)
        };

        let no_sweep = SweepWaveParams::default();
        let inner_in = InnerContentInput {
            seq: 1,
            bgra: Some(&inner_bgra),
            extent: Some((w, h)),
            dmabuf: None,
            damage: &[],
        };

        let sample_px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let idx = ((y * w + x) * 4) as usize;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };

        unsafe {
            // Frame A: inner_depth = 0.0（仅磨砂背景，不采样夹层）
            let mut rgba_bg_only = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.0, 0.0)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [160.0, 110.0],
                    0.0,
                    None,
                    Some(&mut rgba_bg_only),
                )
                .expect("render frosted bg only");

            // 验证玻璃中心磨砂背景棋盘格对比度被显著模糊（远小于玻璃外部 210 级跳变）
            let out_a = sample_px(&rgba_bg_only, 4, 4)[0] as i32;
            let out_b = sample_px(&rgba_bg_only, 12, 4)[0] as i32;
            let in_a = sample_px(&rgba_bg_only, 156, 108)[0] as i32;
            let in_b = sample_px(&rgba_bg_only, 164, 108)[0] as i32;
            let outside_contrast = (out_a - out_b).abs();
            let frosted_contrast = (in_a - in_b).abs();
            assert!(
                outside_contrast > 150 && frosted_contrast < outside_contrast / 3,
                "glass backdrop must be heavily frosted (outside={outside_contrast}, inside={frosted_contrast})"
            );

            // Frame B: inner_depth = 0.35（浅夹层）
            let mut rgba_k35 = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.35, 0.0)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [160.0, 110.0],
                    0.0,
                    None,
                    Some(&mut rgba_k35),
                )
                .expect("render k=0.35");

            // Frame C: inner_depth = 0.70（深夹层）
            let mut rgba_k70 = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.70, 0.0)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [160.0, 110.0],
                    0.0,
                    None,
                    Some(&mut rgba_k70),
                )
                .expect("render k=0.70");

            // 1) 验证中心红色图标在高度磨砂背景下依然保持刀锋清晰（边界 2px 内红-蓝差跳变 > 130）
            let icon_inside = sample_px(&rgba_k70, 160, 110);
            let icon_just_left = sample_px(&rgba_k70, 151, 110);
            let rb_inside = icon_inside[0] as i32 - icon_inside[2] as i32;
            let rb_outside = icon_just_left[0] as i32 - icon_just_left[2] as i32;
            assert!(
                rb_inside > 140 && rb_outside.abs() < 40,
                "embedded center icon must stay razor-sharp over frosted bg (inside={icon_inside:?}, outside={icon_just_left:?})"
            );

            // 2) 验证边缘竖条按深度系数 k 产生差异折射位移，且在 k=0.70 边缘存在可测 RGB 色散
            let mut edge_diff_sum = 0i64;
            let mut max_rb_chroma_edge = 0i32;
            for x in 42..68 {
                let p35 = sample_px(&rgba_k35, x, 110);
                let p70 = sample_px(&rgba_k70, x, 110);
                edge_diff_sum += (p35[0] as i64 - p70[0] as i64).abs()
                    + (p35[1] as i64 - p70[1] as i64).abs()
                    + (p35[2] as i64 - p70[2] as i64).abs();
                let chroma = (p70[0] as i32 - p70[2] as i32).abs();
                if chroma > max_rb_chroma_edge {
                    max_rb_chroma_edge = chroma;
                }
            }
            assert!(
                edge_diff_sum > 120,
                "k=0.70 vs k=0.35 must produce distinct edge refraction displacement (edge_diff_sum={edge_diff_sum})"
            );
            assert!(
                max_rb_chroma_edge >= 6,
                "k=0.70 curved rim must show subtle R/B chromatic dispersion on embedded white bar (max_rb_chroma_edge={max_rb_chroma_edge})"
            );

            // 3) 验证顶层高光（按压白光 + 菲涅尔）严密覆盖在夹层图标之上：开启 press_light 后中心红色图标绿/蓝通道明显被顶层白光提亮
            let mut rgba_lit = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.55, 0.85)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [160.0, 110.0],
                    0.0,
                    None,
                    Some(&mut rgba_lit),
                )
                .expect("render lit sandwich");
            let unlit_ic = sample_px(&rgba_k70, 160, 110);
            let lit_ic = sample_px(&rgba_lit, 160, 110);
            assert!(
                lit_ic[1] > unlit_ic[1] + 25 && lit_ic[2] > unlit_ic[2] + 25,
                "top-layer specular/press light must glaze OVER the embedded icon (unlit={unlit_ic:?}, lit={lit_ic:?})"
            );

            // 4) 验证光标 3D 视差（light_mix=1.0 时左/右光标位置使夹层图标边缘像素产生细微视差位移）
            let mut rgba_ptr_l = Vec::new();
            let mut rgba_ptr_r = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.65, 0.0)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [10.0, 110.0],
                    1.0,
                    None,
                    Some(&mut rgba_ptr_l),
                )
                .expect("render parallax left");
            engine
                .try_render_offscreen_frame_with_inner(
                    &[make_card(0.65, 0.0)],
                    1,
                    Some(&checker_bgra),
                    None,
                    None,
                    &[],
                    inner_in,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [310.0, 110.0],
                    1.0,
                    None,
                    Some(&mut rgba_ptr_r),
                )
                .expect("render parallax right");
            let edge_l = sample_px(&rgba_ptr_l, 154, 110);
            let edge_r = sample_px(&rgba_ptr_r, 154, 110);
            assert_ne!(
                edge_l, edge_r,
                "pointer parallax must shift embedded icon edge (left={edge_l:?}, right={edge_r:?})"
            );
        }
    }

    #[test]
    fn vulkan_phase2_dark_mode_page_l_morphing_lens_and_mirror_reflection() {
        let w = 320u32;
        let h = 200u32;
        let cfg = GlassRuntimeConfig {
            enable_pipeline_cache: false,
            frames_in_flight: Some(1),
            mip_scale: smithay_liquid_glass::MipScale::Full,
            wave_effects_enabled: true,
            ..Default::default()
        };

        let mut engine = unsafe {
            VulkanGlassEngine::new_with_config(w, h, Atmosphere::GalleryDark, &[], false, &cfg)
        };
        let no_sweep = SweepWaveParams::default();
        let sample_px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
            let idx = ((y * w + x) * 4) as usize;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };

        let fill_solid = |r: u8, g: u8, b: u8| -> Vec<u8> {
            let mut v = vec![0u8; (w * h * 4) as usize];
            for px in v.as_chunks_mut::<4>().0 {
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = 255;
            }
            v
        };
        let dark_bg = fill_solid(23, 24, 28); // #17181c
        let light_bg = fill_solid(222, 223, 226); // #dedfe2

        // 1) pageL 自适应按压光斑：同一 press_light 强度在深色底与浅色底上的白光增量比对齐 0.16/0.30
        let make_lit_btn = |light_strength: f32| {
            let mut st = smithay_liquid_glass::GlassStyle::crystal_clear_button(
                44.0,
                [0.5, 0.5, 0.5],
                0.0,
                0.0,
            );
            st.blur_lod = 0.0;
            st.blur_edge = 0.0;
            st.refraction_px = 0.0;
            st.rim_intensity = 0.0;
            st.inner_shading = 0.0;
            st.press_light = [0.0, 0.0, 120.0, light_strength];
            GlassInstance::from_rect_and_style([80.0, 78.0, 160.0, 44.0], st)
        };

        unsafe {
            let mut dark_unlit = Vec::new();
            let mut dark_lit = Vec::new();
            let mut light_unlit = Vec::new();
            let mut light_lit = Vec::new();
            engine
                .render_offscreen_frame_full(
                    &[make_lit_btn(0.0)],
                    1,
                    Some(&dark_bg),
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut dark_unlit),
                );
            engine
                .render_offscreen_frame_full(
                    &[make_lit_btn(0.30)],
                    1,
                    Some(&dark_bg),
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut dark_lit),
                );
            engine
                .render_offscreen_frame_full(
                    &[make_lit_btn(0.0)],
                    2,
                    Some(&light_bg),
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut light_unlit),
                );
            engine
                .render_offscreen_frame_full(
                    &[make_lit_btn(0.30)],
                    2,
                    Some(&light_bg),
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut light_lit),
                );
            let du = sample_px(&dark_unlit, 160, 100)[1] as f32;
            let dl = sample_px(&dark_lit, 160, 100)[1] as f32;
            let lu = sample_px(&light_unlit, 160, 100)[1] as f32;
            let ll = sample_px(&light_lit, 160, 100)[1] as f32;
            // 归一化向 255 混合比例 alpha = (lit - unlit) / (255 - unlit)
            let alpha_dark = (dl - du) / (255.0 - du).max(1.0);
            let alpha_light = (ll - lu) / (255.0 - lu).max(1.0);
            assert!(
                alpha_dark > 0.10 && alpha_dark < 0.22 && alpha_light > 0.24 && alpha_dark < alpha_light * 0.72,
                "pageL must dim press_light on dark surface (~0.16 vs ~0.30): alpha_dark={alpha_dark:.3}, alpha_light={alpha_light:.3}"
            );

            // 2) 深色 morphing_lens 静息态呈深石墨磨砂 (#2a2c31)，浅色呈亮霜白 (#f9fafc)
            let dark_lens = GlassInstance::from_rect_and_style(
                [100.0, 82.0, 120.0, 36.0],
                smithay_liquid_glass::GlassStyle::morphing_lens(36.0, 0.0, 1.0, 0.2, false),
            );
            let light_lens = GlassInstance::from_rect_and_style(
                [100.0, 82.0, 120.0, 36.0],
                smithay_liquid_glass::GlassStyle::morphing_lens(36.0, 0.0, 1.0, 0.2, true),
            );
            let mut dark_lens_rgba = Vec::new();
            let mut light_lens_rgba = Vec::new();
            engine.render_offscreen_frame_full(
                &[dark_lens],
                1,
                Some(&dark_bg),
                &[],
                0,
                None,
                None,
                &[],
                &no_sweep,
                None,
                Some(&mut dark_lens_rgba),
            );
            engine.render_offscreen_frame_full(
                &[light_lens],
                2,
                Some(&light_bg),
                &[],
                0,
                None,
                None,
                &[],
                &no_sweep,
                None,
                Some(&mut light_lens_rgba),
            );
            let dk_c = sample_px(&dark_lens_rgba, 160, 100);
            let lt_c = sample_px(&light_lens_rgba, 160, 100);
            assert!(
                dk_c[0] < 90 && dk_c[1] < 90 && dk_c[2] < 95 && lt_c[0] > 210,
                "dark morphing_lens must render dark graphite frost, not white: dark={dk_c:?}, light={lt_c:?}"
            );

            // 3) 深色玻璃 MIRROR 邻近色边缘映衬：右侧放高饱和洋红邻居，左侧为深色底 -> 玻璃右缘红/蓝反射高于左缘
            let mut neighbor_bg = dark_bg.clone();
            for y in 40..160 {
                for x in 226..290 {
                    let idx = ((y * w + x) * 4) as usize;
                    neighbor_bg[idx] = 220;     // B
                    neighbor_bg[idx + 1] = 30;  // G
                    neighbor_bg[idx + 2] = 250; // R (洋红邻居紧贴玻璃右侧)
                    neighbor_bg[idx + 3] = 255;
                }
            }
            let mut mirror_style = smithay_liquid_glass::GlassStyle::field_or_surface(
                20.0,
                [0.14, 0.16, 0.20],
                0.24,
                2.0,
                false,
            );
            mirror_style.frost_amount = 0.0;
            mirror_style.rim_intensity = 0.65;
            let mirror_card = GlassInstance::from_rect_and_style([80.0, 50.0, 140.0, 100.0], mirror_style);
            let mut mirror_rgba = Vec::new();
            engine.render_offscreen_frame_full(
                &[mirror_card],
                3,
                Some(&neighbor_bg),
                &[],
                0,
                None,
                None,
                &[],
                &no_sweep,
                None,
                Some(&mut mirror_rgba),
            );
            // 对比玻璃右内缘 (x=216) vs 左内缘 (x=84) 的洋红 (R - G) 映衬色度
            let left_rim = sample_px(&mirror_rgba, 84, 100);
            let right_rim = sample_px(&mirror_rgba, 216, 100);
            let left_rg = left_rim[0] as i32 - left_rim[1] as i32;
            let right_rg = right_rim[0] as i32 - right_rim[1] as i32;
            assert!(
                right_rg > left_rg + 12,
                "dark glass right rim must mirror magenta neighbor hue: left={left_rim:?} (R-G={left_rg}), right={right_rim:?} (R-G={right_rg})"
            );

            // 4) Phase 3 Gather Mode 5：中性纯灰背景上零自发光偏蓝，条纹背景上产生真实折射偏移，且 dusk=0.09 压暗远处
            let mut neutral_gray = vec![0u8; (w * h * 4) as usize];
            for px in neutral_gray.as_chunks_mut::<4>().0 {
                px[0] = 128;
                px[1] = 128;
                px[2] = 128;
                px[3] = 255;
            }
            let gather_ripple = smithay_liquid_glass::SweepWaveParams {
                active: true,
                origin_mode: 5,
                origin_px: [160.0, 100.0],
                progress: 0.25,
                lean: 0.65,
                colors: [
                    [0.0, 0.0, 0.0, 0.0], // dusk = 0
                    [0.0; 4],
                    [0.0; 4],
                    [1.0; 4],
                ],
            };
            let mut gray_gather = Vec::new();
            engine.render_offscreen_frame_full(
                &[],
                4,
                Some(&neutral_gray),
                &[],
                0,
                None,
                None,
                &[],
                &gather_ripple,
                None,
                Some(&mut gray_gather),
            );
            // 扫描全图任意像素：纯折射在中性灰背景上绝不可产生自发光蓝移
            let mut max_chroma_diff = 0i32;
            for y in (10..h - 10).step_by(4) {
                for x in (10..w - 10).step_by(4) {
                    let p = sample_px(&gray_gather, x, y);
                    let diff = (p[0] as i32 - p[2] as i32).abs().max((p[1] as i32 - p[2] as i32).abs());
                    max_chroma_diff = max_chroma_diff.max(diff);
                }
            }
            assert!(
                max_chroma_diff <= 2,
                "Mode 5 Gather must be pure refraction with zero blue self-emission on neutral gray (max_chroma_diff={max_chroma_diff})"
            );

            // 验证 dusk = 0.09 压暗远处像素
            let mut gather_dusk = gather_ripple;
            gather_dusk.lean = 1.0;
            gather_dusk.progress = 0.0;
            gather_dusk.colors[0][3] = 0.09;
            let mut gray_dusk = Vec::new();
            engine.render_offscreen_frame_full(
                &[],
                4,
                Some(&neutral_gray),
                &[],
                0,
                None,
                None,
                &[],
                &gather_dusk,
                None,
                Some(&mut gray_dusk),
            );
            let far_px = sample_px(&gray_dusk, 12, 12);
            assert!(
                far_px[1] < 124 && far_px[1] > 105,
                "Gather dusk=0.09 must softly dim distant neutral gray (128 -> ~117): got {far_px:?}"
            );
        }
    }

    #[test]
    fn vulkan_phase4_sweep_dual_frame_theme_turn_and_particles() {
        unsafe {
            let w = 320u32;
            let h = 200u32;
            let cfg = GlassRuntimeConfig {
                enable_pipeline_cache: false,
                frames_in_flight: Some(1),
                wave_effects_enabled: true,
                ..Default::default()
            };
            let mut engine = VulkanGlassEngine::new_with_config(
                w,
                h,
                Atmosphere::GalleryLight,
                &[],
                false,
                &cfg,
            );
            assert!(
                engine.prev_frame_snapshot.is_none(),
                "prev_frame_snapshot must stay lazily unallocated (0 VRAM) when waves are inactive"
            );

            // 旧主题：明亮浅灰白背景
            let mut old_light_bg = vec![0u8; (w * h * 4) as usize];
            for px in old_light_bg.as_chunks_mut::<4>().0 {
                px[0] = 244; // B
                px[1] = 240; // G
                px[2] = 238; // R
                px[3] = 255;
            }
            // 新主题：深黑石墨背景
            let mut new_dark_bg = vec![0u8; (w * h * 4) as usize];
            for px in new_dark_bg.as_chunks_mut::<4>().0 {
                px[0] = 28; // B
                px[1] = 24; // G
                px[2] = 22; // R
                px[3] = 255;
            }

            // Frame 1: 捕获旧浅色主题帧至 uPrevFrame（必须 active=true 且 wave_effects_enabled=true）
            let capture_sweep = SweepWaveParams {
                active: true,
                ..Default::default()
            }
            .with_capture_prev(true)
            .with_light_surface(true);
            let mut cap_out = Vec::new();
            engine.render_offscreen_frame_full(
                &[],
                1,
                Some(&old_light_bg),
                &[],
                0,
                None,
                None,
                &[],
                &capture_sweep,
                None,
                Some(&mut cap_out),
            );
            assert!(engine.prev_frame_snapshot.is_some());
            assert!(engine.prev_frame_valid);

            // Frame 2: 切换至新深色主题 + 自顶向下 7 色波 (palette_id=1 colorful) + 64 枚动态微粒 + 双内容溶解 (progress=0.45)
            let turn_sweep = SweepWaveParams {
                active: true,
                origin_mode: 0,
                origin_px: [160.0, 0.0],
                progress: 0.45,
                lean: 0.4,
                ..Default::default()
            }
            .with_palette_id(1)
            .with_dissolve_prev(true)
            .with_particles(true);
            let mut mid_out = Vec::new();
            engine.render_offscreen_frame_full(
                &[],
                2,
                Some(&new_dark_bg),
                &[],
                0,
                None,
                None,
                &[],
                &turn_sweep,
                None,
                Some(&mut mid_out),
            );
            let sample = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
                let i = ((y * w + x) * 4) as usize;
                [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
            };

            // 波后顶部 (y=14)：已扫过 -> 露出新深色主题
            let behind_px = sample(&mid_out, 160, 14);
            assert!(
                behind_px[0] < 60 && behind_px[1] < 60 && behind_px[2] < 65,
                "behind wave front must reveal new dark theme: got {behind_px:?}"
            );
            // 波前底部 (y=186)：未扫到 -> 保持 uPrevFrame 旧浅色主题
            let ahead_px = sample(&mid_out, 160, 186);
            assert!(
                ahead_px[0] > 210 && ahead_px[1] > 210 && ahead_px[2] > 210,
                "ahead of wave front must preserve old light theme from uPrevFrame: got {ahead_px:?}"
            );
            // 波峰中带 (y=75..125)：必须呈现 7 色彩虹色带与粒子彩度（非纯灰）
            let mut max_chroma = 0i32;
            for y in 72..128 {
                for x in (20..w - 20).step_by(6) {
                    let p = sample(&mid_out, x, y);
                    let mx = p[0].max(p[1]).max(p[2]) as i32;
                    let mn = p[0].min(p[1]).min(p[2]) as i32;
                    max_chroma = max_chroma.max(mx - mn);
                }
            }
            assert!(
                max_chroma > 35,
                "7-color colorful wave + dynamic particles must exhibit rich chroma across crest: max_chroma={max_chroma}"
            );

            // Resize 后旧帧快照安全销毁并重置 binding=1（零悬垂描述符），再渲染一帧验证无崩溃
            engine
                .resize(400, 240, Atmosphere::GalleryDark)
                .expect("resize after prev_frame_snapshot");
            assert!(engine.prev_frame_snapshot.is_none());
            assert!(!engine.prev_frame_valid);
            let mut post_resize = Vec::new();
            engine.render_offscreen_frame_full(
                &[],
                3,
                None,
                &[],
                0,
                None,
                None,
                &[],
                &turn_sweep,
                None,
                Some(&mut post_resize),
            );
            assert_eq!(post_resize.len(), (400 * 240 * 4) as usize);
        }
    }

    #[test]
    fn vulkan_wave_effects_disabled_blocks_pass5_and_capture_prev_vram_allocation() {
        unsafe {
            let (w, h) = (320u32, 200u32);
            // 默认配置：wave_effects_enabled == false
            let mut engine = VulkanGlassEngine::new(w, h, Atmosphere::GalleryDark, &[], false);
            assert!(!engine.resolved_cfg.wave_effects_enabled);
            assert!(engine.prev_frame_snapshot.is_none());

            let no_sweep = SweepWaveParams::default();
            let mut baseline_rgba = Vec::new();
            let st_base = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    1,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &no_sweep,
                    None,
                    Some(&mut baseline_rgba),
                )
                .expect("baseline frame");
            assert_eq!(st_base.wave_draw_calls, 0);
            assert!(engine.prev_frame_snapshot.is_none());

            // 1. 不可信客户端在 --wave-effects off 时提交 active=true 的色波 + capture_prev + particles：
            //    必须被合成器端强制拦截（wave_draw_calls == 0、零 prev_frame_snapshot 显存分配、像素与无波浪帧完全一致）
            let forced_wave = SweepWaveParams {
                active: true,
                origin_mode: 0,
                origin_px: [160.0, 0.0],
                progress: 0.45,
                lean: 0.8,
                ..Default::default()
            }
            .with_palette_id(1)
            .with_particles(true)
            .with_capture_prev(true);
            let mut blocked_rgba = Vec::new();
            let st_blocked = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    1,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &forced_wave,
                    None,
                    Some(&mut blocked_rgba),
                )
                .expect("blocked wave frame");
            assert_eq!(
                st_blocked.wave_draw_calls, 0,
                "compositor must gate Pass 5 when wave_effects_enabled == false"
            );
            assert!(
                engine.prev_frame_snapshot.is_none(),
                "prev_frame_snapshot must stay unallocated (0 VRAM) when wave_effects_enabled == false"
            );
            assert!(!engine.prev_frame_valid);
            assert_eq!(
                baseline_rgba, blocked_rgba,
                "Pass 5 must not alter pixels when wave_effects_enabled == false"
            );

            // 2. 即使 wave_effects_enabled == true，active == false 携带 SWEEP_FLAG_CAPTURE_PREV 也绝不得触发快照分配
            engine.resolved_cfg.wave_effects_enabled = true;
            let inactive_capture = SweepWaveParams::default().with_capture_prev(true);
            assert!(!inactive_capture.active);
            let st_inactive = engine
                .try_render_offscreen_frame_with_dmabufs(
                    &[],
                    1,
                    None,
                    None,
                    &[],
                    0,
                    None,
                    None,
                    &[],
                    &inactive_capture,
                    None,
                    None,
                )
                .expect("inactive capture frame");
            assert_eq!(st_inactive.wave_draw_calls, 0);
            assert!(
                engine.prev_frame_snapshot.is_none(),
                "SWEEP_FLAG_CAPTURE_PREV with active=false must not allocate prev_frame_snapshot"
            );
            assert!(!engine.prev_frame_valid);
        }
    }

    #[test]
    fn vulkan_offscreen_with_inner_respects_mismatched_hidpi_overlay_and_underlay_extents() {
        unsafe {
            // 模拟奇数物理宽度 (321x201) 下 2x HiDPI 客户端提交 320x200 物理缓冲（差 1px 整除偏差）
            let (eng_w, eng_h) = (321u32, 201u32);
            let (buf_w, buf_h) = (320u32, 200u32);
            let mut engine =
                VulkanGlassEngine::new(eng_w, eng_h, Atmosphere::GalleryDark, &[], false);

            // 纯蓝 Underlay (320x200 BGRA: B=220, G=40, R=20, A=255)
            let mut underlay_bgra = vec![0u8; (buf_w * buf_h * 4) as usize];
            for px in underlay_bgra.as_chunks_mut::<4>().0 {
                px[0] = 220;
                px[1] = 40;
                px[2] = 20;
                px[3] = 255;
            }
            // 纯绿不透明 Overlay (320x200 BGRA: B=10, G=235, R=15, A=255) 放在中心块，其余透明
            let mut overlay_bgra = vec![0u8; (buf_w * buf_h * 4) as usize];
            for y in 70..130 {
                for x in 110..210 {
                    let i = ((y * buf_w + x) * 4) as usize;
                    overlay_bgra[i] = 10;
                    overlay_bgra[i + 1] = 235;
                    overlay_bgra[i + 2] = 15;
                    overlay_bgra[i + 3] = 255;
                }
            }

            let no_sweep = SweepWaveParams::default();
            let mut out_rgba = Vec::new();
            engine
                .try_render_offscreen_frame_with_inner(
                    &[],
                    1,
                    Some(&underlay_bgra),
                    Some((buf_w, buf_h)),
                    None,
                    &[],
                    InnerContentInput::default(),
                    1,
                    Some(&overlay_bgra),
                    Some((buf_w, buf_h)),
                    None,
                    &[],
                    Some((buf_w / 2, buf_h / 2)),
                    &no_sweep,
                    [80.0, 50.0],
                    0.35,
                    None,
                    Some(&mut out_rgba),
                )
                .expect("offscreen render with 1px HiDPI extent difference must succeed");

            let sample = |x: u32, y: u32| -> [u8; 4] {
                let i = ((y * eng_w + x) * 4) as usize;
                [out_rgba[i], out_rgba[i + 1], out_rgba[i + 2], out_rgba[i + 3]]
            };
            // 中心区域必须可见绿色 Overlay（若被静默跳过则会退化为蓝色 Underlay/暗底）
            let center = sample(160, 100);
            assert!(
                center[1] > 200 && center[0] < 40 && center[2] < 40,
                "Overlay with 1px HiDPI extent delta must upload & render instead of being skipped: got {center:?}"
            );
            // 角落区域必须可见蓝色 Underlay（RGBA -> B 在通道 2）
            let corner = sample(16, 16);
            assert!(
                corner[2] > 180 && corner[0] < 60,
                "Underlay with 1px HiDPI extent delta must upload & render: got {corner:?}"
            );
        }
    }

    #[test]
    fn vulkan_inner_content_releases_external_dmabuf_when_inner_unmounted() {
        unsafe {
            let (w, h) = (160u32, 120u32);
            let cfg = GlassRuntimeConfig {
                enable_pipeline_cache: false,
                frames_in_flight: Some(1),
                dmabuf_mode: smithay_liquid_glass::DmaBufMode::ForceOn,
                ..Default::default()
            };
            let mut engine = VulkanGlassEngine::new_with_config(
                w,
                h,
                Atmosphere::GalleryDark,
                &[],
                false,
                &cfg,
            );
            engine.resolved_cfg.use_dmabuf = true;
            engine.allow_sw_opaque_fd = engine.hw_caps.is_software_or_vm;

            let mut inner_bgra = vec![0u8; (w * h * 4) as usize];
            for px in inner_bgra.as_chunks_mut::<4>().0 {
                px[0] = 30;
                px[1] = 210;
                px[2] = 240;
                px[3] = 255;
            }
            let exported = match crate::dmabuf::export_bgra_to_dmabuf(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                w,
                h,
                &inner_bgra,
            ) {
                Ok(exp) => exp,
                Err(err) => {
                    eprintln!(
                        "[test] skipping inner DMA-BUF release test on device without external memory fd: {err}"
                    );
                    return;
                }
            };
            let dmabuf_data = exported.to_dmabuf_data().expect("clone exported fd");
            let no_sweep = SweepWaveParams::default();

            // 1. 绑定外部 DMA-BUF 夹层并渲染一帧
            let inner_bound = InnerContentInput {
                seq: 1,
                bgra: None,
                extent: Some((w, h)),
                dmabuf: Some(&dmabuf_data),
                damage: &[],
            };
            engine
                .try_render_offscreen_frame_with_inner(
                    &[],
                    1,
                    None,
                    None,
                    None,
                    &[],
                    inner_bound,
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [80.0, 60.0],
                    0.0,
                    None,
                    None,
                )
                .expect("render with external inner DMA-BUF");
            assert!(
                engine.inner_content.slot_using_external[0],
                "slot 0 must bind external inner DMA-BUF"
            );
            assert!(engine.inner_content.slot_dmabufs[0].is_some());
            assert!(engine.inner_content.cached_dmabuf.is_some());

            // 2. 卸载夹层（inner_requested == false）：必须立即解绑并释放外部 DMA-BUF 显存引用
            engine
                .try_render_offscreen_frame_with_inner(
                    &[],
                    1,
                    None,
                    None,
                    None,
                    &[],
                    InnerContentInput::default(),
                    0,
                    None,
                    None,
                    None,
                    &[],
                    None,
                    &no_sweep,
                    [80.0, 60.0],
                    0.0,
                    None,
                    None,
                )
                .expect("render after unmounting inner surface");
            assert!(
                !engine.inner_content.slot_using_external[0],
                "slot_using_external must be cleared when inner_requested == false"
            );
            assert!(
                engine.inner_content.slot_dmabufs[0].is_none(),
                "slot_dmabufs[slot] must release external ImportedDmaBufImage when inner is unmounted"
            );
            assert!(
                engine.inner_content.cached_dmabuf.is_none(),
                "cached_dmabuf must also release external ref so VRAM drops immediately"
            );
            assert_eq!(engine.inner_content.cached_dmabuf_seq, 0);
        }
    }

    #[test]
    fn wave_renderer_allocates_per_slot_descriptors_and_binds_prev_frame_lazily_per_slot() {
        unsafe {
            let (w, h) = (160u32, 120u32);
            let cfg = GlassRuntimeConfig {
                enable_pipeline_cache: false,
                frames_in_flight: Some(3),
                wave_effects_enabled: true,
                ..Default::default()
            };
            let mut engine = VulkanGlassEngine::try_new_with_config(
                w,
                h,
                Atmosphere::GalleryDark,
                &[],
                false,
                &cfg,
            )
            .expect("try_new_with_config");
            assert!(!engine.allow_sw_opaque_fd, "OPAQUE_FD fallback must default to false");
            assert_eq!(engine.staging_slots, 3);
            assert_eq!(engine.wave_renderer.descriptor_slot_count(), 3);
            assert_eq!(engine.prev_frame_bound_view_raw, vec![0, 0, 0]);

            let sweep = SweepWaveParams {
                active: true,
                origin_mode: 4 | smithay_liquid_glass::SWEEP_FLAG_CAPTURE_PREV
                    | smithay_liquid_glass::SWEEP_FLAG_DISSOLVE_PREV,
                origin_px: [80.0, 60.0],
                progress: 0.35,
                lean: 0.0,
                ..Default::default()
            };

            // 仅在 slot 0 录制一帧：只应更新 slot 0 的 prev_frame 绑定，不触碰 slot 1/2
            engine
                .device
                .reset_command_buffer(engine.cmd_buf, vk::CommandBufferResetFlags::empty())
                .unwrap();
            engine
                .device
                .begin_command_buffer(
                    engine.cmd_buf,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
            engine.record_composite_to_target_slot_with_inner(
                engine.cmd_buf,
                0,
                engine.offscreen_image,
                engine.offscreen_view,
                vk::Extent2D {
                    width: w,
                    height: h,
                },
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                &[],
                1,
                None,
                None,
                None,
                &[],
                InnerContentInput::default(),
                0,
                None,
                None,
                &[],
                None,
                &sweep,
                [80.0, 60.0],
                0.0,
            );
            engine.device.end_command_buffer(engine.cmd_buf).unwrap();
            engine.device.reset_fences(&[engine.fence]).unwrap();
            let cmds = [engine.cmd_buf];
            engine
                .device
                .queue_submit(
                    engine.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cmds)],
                    engine.fence,
                )
                .unwrap();
            engine
                .device
                .wait_for_fences(&[engine.fence], true, u64::MAX)
                .unwrap();

            assert!(engine.prev_frame_snapshot.is_some());
            assert_ne!(engine.prev_frame_bound_view_raw[0], 0);
            assert_eq!(engine.prev_frame_bound_view_raw[1], 0);
            assert_eq!(engine.prev_frame_bound_view_raw[2], 0);
        }
    }
}
