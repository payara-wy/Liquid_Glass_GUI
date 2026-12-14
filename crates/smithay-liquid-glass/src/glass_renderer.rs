use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use bytemuck::{Pod, Zeroable};
use thiserror::Error;

use crate::mip_pyramid::{find_memory_type, BackdropMipPyramid};
use crate::types::GlassInstance;

#[derive(Debug, Error)]
pub enum GlassRendererError {
    #[error("Vulkan error: {0}")]
    Vk(#[from] vk::Result),
    #[error("Instance range [{0}..{1}) exceeds SSBO capacity {2}")]
    CapacityExceeded(usize, usize, usize),
    #[error("Invalid glass renderer configuration: {0}")]
    InvalidConfig(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct GlassRendererConfig {
    pub color_format: vk::Format,
    /// SSBO 总容量（若使用双缓冲/多帧并发，请设为 max_per_frame * frames_in_flight）
    pub max_instances: usize,
    /// 多帧并发描述符槽位数（通常设为 `frames_in_flight`，默认为 1；允许每帧槽位无锁绑定独立 `uInnerContent` DMA-BUF 视图）
    pub descriptor_slots: usize,
}

impl Default for GlassRendererConfig {
    fn default() -> Self {
        Self {
            color_format: vk::Format::B8G8R8A8_UNORM,
            max_instances: 512,
            descriptor_slots: 1,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct PushConstants {
    screen_size: [f32; 2],
    pointer_pos: [f32; 2],
    instance_offset: u32,
    light_mix: f32,
    mip_lod_bias: f32,
    sharp_bicubic: f32,
    inner_uv_scale: [f32; 2],
    has_inner: f32,
    _pad0: f32,
}

const _: () = assert!(std::mem::size_of::<PushConstants>() == 48);

/// 统一液态玻璃实例化渲染器（Vulkan 1.3 Dynamic Rendering，Premultiplied Alpha 混合）
pub struct LiquidGlassRenderer {
    device: ash::Device,
    max_instances: usize,
    mip_lod_bias: f32,
    sharp_bicubic: bool,
    has_custom_sharp_backdrop: AtomicBool,
    slot_custom_inner: Vec<AtomicBool>,
    ssbo_buffer: vk::Buffer,
    ssbo_memory: vk::DeviceMemory,
    ssbo_ptr: *mut GlassInstance,

    descriptor_set_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: Vec<vk::DescriptorSet>,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    vert_module: vk::ShaderModule,
    frag_module: vk::ShaderModule,
}

impl LiquidGlassRenderer {
    /// 创建统一液态玻璃实例化渲染器。
    ///
    /// # Safety
    /// 调用方必须确保 `instance`、`physical_device` 与 `device` 为同一有效 Vulkan 1.3 设备，
    /// `backdrop` 存活时间长于渲染器，`vert_spv` / `frag_spv` 为合法 SPIR-V。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn new(
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        device: ash::Device,
        config: GlassRendererConfig,
        backdrop: &BackdropMipPyramid,
        vert_spv: &[u32],
        frag_spv: &[u32],
    ) -> Result<Self, GlassRendererError> {
        Self::new_with_cache(
            instance,
            physical_device,
            device,
            config,
            backdrop,
            vert_spv,
            frag_spv,
            vk::PipelineCache::null(),
        )
    }

    /// 创建统一液态玻璃实例化渲染器（复用持久化 `VkPipelineCache` 消除冷启动编译卡顿）。
    ///
    /// # Safety
    /// 调用方必须确保 `instance`、`physical_device` 与 `device` 为同一有效 Vulkan 1.3 设备，
    /// `backdrop` 存活时间长于渲染器，`vert_spv` / `frag_spv` 为合法 SPIR-V。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn new_with_cache(
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        device: ash::Device,
        config: GlassRendererConfig,
        backdrop: &BackdropMipPyramid,
        vert_spv: &[u32],
        frag_spv: &[u32],
        pipeline_cache: vk::PipelineCache,
    ) -> Result<Self, GlassRendererError> {
        struct InitCleanup<'a> {
            device: &'a ash::Device,
            ssbo_buffer: Option<vk::Buffer>,
            ssbo_memory: Option<vk::DeviceMemory>,
            ssbo_mapped: bool,
            descriptor_set_layout: Option<vk::DescriptorSetLayout>,
            descriptor_pool: Option<vk::DescriptorPool>,
            pipeline_layout: Option<vk::PipelineLayout>,
            vert_module: Option<vk::ShaderModule>,
            frag_module: Option<vk::ShaderModule>,
            pipeline: Option<vk::Pipeline>,
        }
        impl Drop for InitCleanup<'_> {
            fn drop(&mut self) {
                unsafe {
                    if let Some(p) = self.pipeline {
                        self.device.destroy_pipeline(p, None);
                    }
                    if let Some(pl) = self.pipeline_layout {
                        self.device.destroy_pipeline_layout(pl, None);
                    }
                    if let Some(vm) = self.vert_module {
                        self.device.destroy_shader_module(vm, None);
                    }
                    if let Some(fm) = self.frag_module {
                        self.device.destroy_shader_module(fm, None);
                    }
                    if let Some(dp) = self.descriptor_pool {
                        self.device.destroy_descriptor_pool(dp, None);
                    }
                    if let Some(dsl) = self.descriptor_set_layout {
                        self.device.destroy_descriptor_set_layout(dsl, None);
                    }
                    if self.ssbo_mapped {
                        if let Some(mem) = self.ssbo_memory {
                            self.device.unmap_memory(mem);
                        }
                    }
                    if let Some(buf) = self.ssbo_buffer {
                        self.device.destroy_buffer(buf, None);
                    }
                    if let Some(mem) = self.ssbo_memory {
                        self.device.free_memory(mem, None);
                    }
                }
            }
        }

        let mut cleanup = InitCleanup {
            device: &device,
            ssbo_buffer: None,
            ssbo_memory: None,
            ssbo_mapped: false,
            descriptor_set_layout: None,
            descriptor_pool: None,
            pipeline_layout: None,
            vert_module: None,
            frag_module: None,
            pipeline: None,
        };

        if config.max_instances == 0 {
            return Err(GlassRendererError::InvalidConfig(
                "max_instances must be >= 1 (VUID-VkBufferCreateInfo-size-00912)",
            ));
        }
        let slot_count = config.descriptor_slots.clamp(1, 8);
        let ssbo_bytes = config
            .max_instances
            .checked_mul(std::mem::size_of::<GlassInstance>())
            .ok_or(GlassRendererError::InvalidConfig(
                "max_instances * size_of::<GlassInstance>() overflowed usize",
            ))?;
        let ssbo_size = vk::DeviceSize::try_from(ssbo_bytes).map_err(|_| {
            GlassRendererError::InvalidConfig("SSBO byte size exceeds VkDeviceSize")
        })?;
        let buf_info = vk::BufferCreateInfo::default()
            .size(ssbo_size)
            .usage(vk::BufferUsageFlags::STORAGE_BUFFER)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let ssbo_buffer = device.create_buffer(&buf_info, None)?;
        cleanup.ssbo_buffer = Some(ssbo_buffer);

        let mem_reqs = device.get_buffer_memory_requirements(ssbo_buffer);
        let mem_props = instance.get_physical_device_memory_properties(physical_device);
        let mem_type = find_memory_type(
            &mem_props,
            mem_reqs.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY)?;

        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(mem_reqs.size)
            .memory_type_index(mem_type);
        let ssbo_memory = device.allocate_memory(&alloc_info, None)?;
        cleanup.ssbo_memory = Some(ssbo_memory);
        device.bind_buffer_memory(ssbo_buffer, ssbo_memory, 0)?;

        let ssbo_ptr = device.map_memory(ssbo_memory, 0, ssbo_size, vk::MemoryMapFlags::empty())?
            as *mut GlassInstance;
        cleanup.ssbo_mapped = true;

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let dsl_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let descriptor_set_layout = device.create_descriptor_set_layout(&dsl_info, None)?;
        cleanup.descriptor_set_layout = Some(descriptor_set_layout);

        let pool_sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                descriptor_count: (3 * slot_count) as u32,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_BUFFER,
                descriptor_count: slot_count as u32,
            },
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .pool_sizes(&pool_sizes)
            .max_sets(slot_count as u32);
        let descriptor_pool = device.create_descriptor_pool(&pool_info, None)?;
        cleanup.descriptor_pool = Some(descriptor_pool);

        let set_layouts = vec![descriptor_set_layout; slot_count];
        let alloc_set = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(descriptor_pool)
            .set_layouts(&set_layouts);
        let descriptor_sets = device.allocate_descriptor_sets(&alloc_set)?;

        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let buf_desc = [vk::DescriptorBufferInfo::default()
            .buffer(ssbo_buffer)
            .offset(0)
            .range(ssbo_size)];
        for &ds in &descriptor_sets {
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buf_desc),
                vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
            ];
            device.update_descriptor_sets(&writes, &[]);
        }

        let push_range = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(std::mem::size_of::<PushConstants>() as u32)];
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(std::slice::from_ref(&descriptor_set_layout))
            .push_constant_ranges(&push_range);
        let pipeline_layout = device.create_pipeline_layout(&pl_info, None)?;
        cleanup.pipeline_layout = Some(pipeline_layout);

        let vert_module =
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(vert_spv), None)?;
        cleanup.vert_module = Some(vert_module);
        let frag_module =
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(frag_spv), None)?;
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

        // Premultiplied Alpha 混合（ONE / ONE_MINUS_SRC_ALPHA），匹配 liquid_glass.frag 与 Wayland 合成约定
        let blend_attachment = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(true)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .alpha_blend_op(vk::BlendOp::ADD)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachment);

        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state =
            vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let color_formats = [config.color_format];
        let mut rendering_info = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&color_formats);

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

        let pipeline = device
            .create_graphics_pipelines(pipeline_cache, &[gp_info], None)
            .map_err(|(_, e)| e)?[0];
        cleanup.pipeline = Some(pipeline);

        std::mem::forget(cleanup);

        let slot_custom_inner = (0..slot_count).map(|_| AtomicBool::new(false)).collect();

        Ok(Self {
            device,
            max_instances: config.max_instances,
            mip_lod_bias: 0.0,
            sharp_bicubic: true,
            has_custom_sharp_backdrop: AtomicBool::new(false),
            slot_custom_inner,
            ssbo_buffer,
            ssbo_memory,
            ssbo_ptr,
            descriptor_set_layout,
            descriptor_pool,
            descriptor_sets,
            pipeline_layout,
            pipeline,
            vert_module,
            frag_module,
        })
    }

    /// 配置 Backdrop Mip LOD 偏移（`MipScale::Full` = `0.0`，`MipScale::Half` = `-1.0` 以保持物理模糊半径 100% 一致）
    pub fn set_mip_lod_bias(&mut self, bias: f32) {
        self.mip_lod_bias = bias;
    }

    /// 切换清澈透镜 5-tap Catmull-Rom 锐化采样（`true` = 锐利双三次，`false` = 低功耗/ARM 单次双线性）
    pub fn set_sharp_bicubic(&mut self, enabled: bool) {
        self.sharp_bicubic = enabled;
    }

    /// 当输出分辨率变化并重建 `BackdropMipPyramid` 后调用，重新绑定所有槽位的背景纹理描述符（无需重建管线）。
    /// 未绑定自定义锐利背景/内嵌图标层的槽位会同步更新 `binding = 2` / `binding = 3`，杜绝任何 Vulkan 悬垂描述符访问。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 不再使用任何 `descriptor_sets`（例如已完成 `device_wait_idle()`）。
    pub unsafe fn rebind_backdrop(&self, backdrop: &BackdropMipPyramid) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let custom_sharp = self.has_custom_sharp_backdrop.load(Ordering::Acquire);
        for (idx, &ds) in self.descriptor_sets.iter().enumerate() {
            let mut writes = Vec::with_capacity(3);
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(ds)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
            );
            if !custom_sharp {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(ds)
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&img_info),
                );
            }
            if !self.slot_custom_inner[idx].load(Ordering::Acquire) {
                writes.push(
                    vk::WriteDescriptorSet::default()
                        .dst_set(ds)
                        .dst_binding(3)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&img_info),
                );
            }
            self.device.update_descriptor_sets(&writes, &[]);
        }
    }

    /// 绑定原生全分辨率锐利背景视图（`binding = 2`），供 `MipScale::Half` 模式下 `rawLod < 1.0` 的清澈透镜零损耗直采。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 不再使用当前 `descriptor_sets`，且 `sampler` / `view` 存活时间长于渲染调用。
    pub unsafe fn bind_sharp_backdrop(&self, sampler: vk::Sampler, view: vk::ImageView) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        for &ds in &self.descriptor_sets {
            let write = [vk::WriteDescriptorSet::default()
                .dst_set(ds)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)];
            self.device.update_descriptor_sets(&write, &[]);
        }
        self.has_custom_sharp_backdrop.store(true, Ordering::Release);
    }

    /// 绑定全分辨率透明「玻璃夹层」内嵌图标纹理视图（`binding = 3`，`uInnerContent`）至指定并发槽位。
    ///
    /// # Safety
    /// 调用方必须确保 `slot_idx % descriptor_slots` 对应的上一帧 GPU Fence 已信号，且 `sampler` / `view` 存活至本帧完成。
    pub unsafe fn bind_inner_content_slot(
        &self,
        slot_idx: usize,
        sampler: vk::Sampler,
        view: vk::ImageView,
    ) {
        let slot = slot_idx % self.descriptor_sets.len();
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_sets[slot])
            .dst_binding(3)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&img_info)];
        self.device.update_descriptor_sets(&write, &[]);
        self.slot_custom_inner[slot].store(true, Ordering::Release);
    }

    /// 解除全部槽位自定义内嵌图标纹理视图并回退至 `backdrop` 占位视图（用于内嵌纹理销毁或 resize 前防悬垂句柄）。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 队列空闲（例如 `device_wait_idle()` 后）。
    pub unsafe fn reset_inner_content_to_backdrop(&self, backdrop: &BackdropMipPyramid) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        for (idx, &ds) in self.descriptor_sets.iter().enumerate() {
            let write = [vk::WriteDescriptorSet::default()
                .dst_set(ds)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)];
            self.device.update_descriptor_sets(&write, &[]);
            self.slot_custom_inner[idx].store(false, Ordering::Release);
        }
    }

    /// 解除单个并发槽位的自定义内嵌图标纹理视图并回退至 `backdrop` 占位视图，同时清除 `slot_custom_inner[slot]` 标志。
    ///
    /// # Safety
    /// 调用方必须确保 `slot_idx % descriptor_slots` 对应的上一帧 GPU Fence 已信号。
    pub unsafe fn reset_inner_content_slot_to_backdrop(
        &self,
        slot_idx: usize,
        backdrop: &BackdropMipPyramid,
    ) {
        let slot = slot_idx % self.descriptor_sets.len();
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_sets[slot])
            .dst_binding(3)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&img_info)];
        self.device.update_descriptor_sets(&write, &[]);
        self.slot_custom_inner[slot].store(false, Ordering::Release);
    }

    /// 将当前帧全部可见玻璃写入 Host-Coherent SSBO 的指定分片偏移位置（推荐多帧并发时配合 frame_slot 使用）。
    ///
    /// # Safety
    /// 调用方必须确保 GPU 当前不在读取 `[offset..offset+instances.len())` 区间内的 SSBO 内存。
    pub unsafe fn update_instances_at(
        &mut self,
        offset: usize,
        instances: &[GlassInstance],
    ) -> Result<u32, GlassRendererError> {
        let end = offset.saturating_add(instances.len());
        if end > self.max_instances {
            return Err(GlassRendererError::CapacityExceeded(
                offset,
                end,
                self.max_instances,
            ));
        }
        if !instances.is_empty() {
            std::ptr::copy_nonoverlapping(
                instances.as_ptr(),
                self.ssbo_ptr.add(offset),
                instances.len(),
            );
        }
        Ok(instances.len() as u32)
    }

    /// 便捷方法：从 SSBO 偏移 0 写入当前帧实例（单帧同步场景）。
    ///
    /// # Safety
    /// 调用方必须确保上一帧提交已完成，GPU 不再读取 SSBO 区间 `[0..instances.len())`。
    pub unsafe fn update_instances(
        &mut self,
        instances: &[GlassInstance],
    ) -> Result<u32, GlassRendererError> {
        self.update_instances_at(0, instances)
    }

    /// 在已开启的 `vkCmdBeginRendering` 内录制单次 Instanced Draw（默认摄影棚定向光）。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 已开启 Vulkan 1.3 Dynamic Rendering 且 `BackdropMipPyramid` 处于 `SHADER_READ_ONLY_OPTIMAL`。
    pub unsafe fn record_draw(
        &self,
        cmd: vk::CommandBuffer,
        screen_width: f32,
        screen_height: f32,
        instance_offset: u32,
        instance_count: u32,
    ) {
        self.record_draw_with_pointer_slot(
            cmd,
            0,
            screen_width,
            screen_height,
            [0.0, 0.0],
            0.0,
            false,
            [0.0, 0.0],
            instance_offset,
            instance_count,
        );
    }

    /// 携带实时光标坐标与追光权重录制单次 Instanced Draw（兼容默认无夹层槽位 0 调用）。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 已开启 Vulkan 1.3 Dynamic Rendering，且 `[instance_offset..instance_offset+instance_count)` 已写入 SSBO。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_draw_with_pointer(
        &self,
        cmd: vk::CommandBuffer,
        screen_width: f32,
        screen_height: f32,
        pointer_pos: [f32; 2],
        light_mix: f32,
        instance_offset: u32,
        instance_count: u32,
    ) {
        self.record_draw_with_pointer_slot(
            cmd,
            0,
            screen_width,
            screen_height,
            pointer_pos,
            light_mix,
            false,
            [0.0, 0.0],
            instance_offset,
            instance_count,
        );
    }

    /// 携带并发描述符槽位、`uInnerContent` 夹层状态与光标追光录制单次 Instanced Draw。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 已开启 Vulkan 1.3 Dynamic Rendering、`uBackdropMip` 与（若 `has_inner` 为真）
    /// 槽位 `slot_idx` 绑定的 `uInnerContent` 均处于 `SHADER_READ_ONLY_OPTIMAL`。
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_draw_with_pointer_slot(
        &self,
        cmd: vk::CommandBuffer,
        slot_idx: usize,
        screen_width: f32,
        screen_height: f32,
        pointer_pos: [f32; 2],
        light_mix: f32,
        has_inner: bool,
        inner_uv_scale: [f32; 2],
        instance_offset: u32,
        instance_count: u32,
    ) {
        let start = instance_offset as usize;
        if instance_count == 0 || start >= self.max_instances {
            return;
        }
        let safe_count = (instance_count as usize).min(self.max_instances - start) as u32;
        if safe_count == 0 {
            return;
        }
        let slot = slot_idx % self.descriptor_sets.len();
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

        let safe_uv = if has_inner
            && inner_uv_scale[0].is_finite()
            && inner_uv_scale[1].is_finite()
            && inner_uv_scale[0] > 0.0
            && inner_uv_scale[1] > 0.0
        {
            [
                inner_uv_scale[0].clamp(0.001, 1.0),
                inner_uv_scale[1].clamp(0.001, 1.0),
            ]
        } else {
            [0.0, 0.0]
        };

        let pc = PushConstants {
            screen_size: [screen_width, screen_height],
            pointer_pos,
            instance_offset,
            light_mix: if light_mix.is_finite() {
                light_mix.clamp(0.0, 1.0)
            } else {
                0.0
            },
            mip_lod_bias: self.mip_lod_bias,
            sharp_bicubic: if self.sharp_bicubic { 1.0 } else { 0.0 },
            inner_uv_scale: safe_uv,
            has_inner: if has_inner && safe_uv[0] > 0.0 { 1.0 } else { 0.0 },
            _pad0: 0.0,
        };
        self.device.cmd_push_constants(
            cmd,
            self.pipeline_layout,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            0,
            bytemuck::bytes_of(&pc),
        );
        self.device.cmd_draw(cmd, 4, safe_count, 0, 0);
    }
}

impl Drop for LiquidGlassRenderer {
    fn drop(&mut self) {
        unsafe {
            self.device.unmap_memory(self.ssbo_memory);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.destroy_shader_module(self.vert_module, None);
            self.device.destroy_shader_module(self.frag_module, None);
            self.device.destroy_descriptor_pool(self.descriptor_pool, None);
            self.device.destroy_descriptor_set_layout(self.descriptor_set_layout, None);
            self.device.destroy_buffer(self.ssbo_buffer, None);
            self.device.free_memory(self.ssbo_memory, None);
        }
    }
}
