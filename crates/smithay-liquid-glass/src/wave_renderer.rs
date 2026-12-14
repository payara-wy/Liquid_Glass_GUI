use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use bytemuck::{Pod, Zeroable};

use crate::mip_pyramid::BackdropMipPyramid;
use crate::types::SweepWaveParams;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct WavePush {
    screen_size: [f32; 2],
    origin_px: [f32; 2],
    progress: f32,
    lean: f32,
    origin_mode: u32,
    mip_lod_bias: f32,
    color0: [f32; 4],
    color1: [f32; 4],
    color2: [f32; 4],
    color3: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<WavePush>() == 96);

/// 全屏液态折射波（7 色双缘 + 可选旧帧双内容溶解 + 64/89 实例化动态微粒）与页面引力 Gather 渲染器
pub struct WaveSweepRenderer {
    device: ash::Device,
    mip_lod_bias: f32,
    has_custom_prev_frame: AtomicBool,
    descriptor_set_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_set: vk::DescriptorSet,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    vert_module: vk::ShaderModule,
    frag_module: vk::ShaderModule,
    particle_pipeline: Option<vk::Pipeline>,
    particle_vert_module: Option<vk::ShaderModule>,
    particle_frag_module: Option<vk::ShaderModule>,
}

impl WaveSweepRenderer {
    /// 创建全屏液态折射波渲染器（不含粒子管线的向后兼容入口）。
    ///
    /// # Safety
    /// 调用方必须确保 `device` 有效且启用了 Vulkan 1.3 Dynamic Rendering，
    /// `backdrop` 存活时间长于渲染器且在销毁前已完成 GPU 同步，`vert_spv` / `frag_spv` 为合法 SPIR-V 字节码。
    pub unsafe fn new(
        device: ash::Device,
        color_format: vk::Format,
        backdrop: &BackdropMipPyramid,
        vert_spv: &[u32],
        frag_spv: &[u32],
    ) -> Result<Self, vk::Result> {
        Self::new_with_particles_and_cache(
            device,
            color_format,
            backdrop,
            vert_spv,
            frag_spv,
            None,
            vk::PipelineCache::null(),
        )
    }

    /// 创建全屏液态折射波渲染器（复用持久化 `VkPipelineCache`）。
    ///
    /// # Safety
    /// 同 [`Self::new`]。
    pub unsafe fn new_with_cache(
        device: ash::Device,
        color_format: vk::Format,
        backdrop: &BackdropMipPyramid,
        vert_spv: &[u32],
        frag_spv: &[u32],
        pipeline_cache: vk::PipelineCache,
    ) -> Result<Self, vk::Result> {
        Self::new_with_particles_and_cache(
            device,
            color_format,
            backdrop,
            vert_spv,
            frag_spv,
            None,
            pipeline_cache,
        )
    }

    /// 创建包含可选 GPU 实例化动态微粒管线的全屏液态折射波渲染器（复用 `VkPipelineCache`）。
    ///
    /// # Safety
    /// 同 [`Self::new`]；若提供 `particle_spvs`，其必须为合法的 `wave_particles.vert` / `wave_particles.frag` SPIR-V 字节码。
    pub unsafe fn new_with_particles_and_cache(
        device: ash::Device,
        color_format: vk::Format,
        backdrop: &BackdropMipPyramid,
        vert_spv: &[u32],
        frag_spv: &[u32],
        particle_spvs: Option<(&[u32], &[u32])>,
        pipeline_cache: vk::PipelineCache,
    ) -> Result<Self, vk::Result> {
        struct InitCleanup<'a> {
            device: &'a ash::Device,
            descriptor_set_layout: Option<vk::DescriptorSetLayout>,
            descriptor_pool: Option<vk::DescriptorPool>,
            pipeline_layout: Option<vk::PipelineLayout>,
            vert_module: Option<vk::ShaderModule>,
            frag_module: Option<vk::ShaderModule>,
            pipeline: Option<vk::Pipeline>,
            particle_vert_module: Option<vk::ShaderModule>,
            particle_frag_module: Option<vk::ShaderModule>,
            particle_pipeline: Option<vk::Pipeline>,
        }
        impl Drop for InitCleanup<'_> {
            fn drop(&mut self) {
                unsafe {
                    if let Some(p) = self.particle_pipeline {
                        self.device.destroy_pipeline(p, None);
                    }
                    if let Some(vm) = self.particle_vert_module {
                        self.device.destroy_shader_module(vm, None);
                    }
                    if let Some(fm) = self.particle_frag_module {
                        self.device.destroy_shader_module(fm, None);
                    }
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
                }
            }
        }

        let mut cleanup = InitCleanup {
            device: &device,
            descriptor_set_layout: None,
            descriptor_pool: None,
            pipeline_layout: None,
            vert_module: None,
            frag_module: None,
            pipeline: None,
            particle_vert_module: None,
            particle_frag_module: None,
            particle_pipeline: None,
        };

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let descriptor_set_layout = device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )?;
        cleanup.descriptor_set_layout = Some(descriptor_set_layout);

        let pool_sizes = [vk::DescriptorPoolSize {
            ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 2,
        }];
        let descriptor_pool = device.create_descriptor_pool(
            &vk::DescriptorPoolCreateInfo::default()
                .pool_sizes(&pool_sizes)
                .max_sets(1),
            None,
        )?;
        cleanup.descriptor_pool = Some(descriptor_pool);

        let descriptor_set = device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(descriptor_pool)
                .set_layouts(std::slice::from_ref(&descriptor_set_layout)),
        )?[0];

        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        device.update_descriptor_sets(
            &[
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
            ],
            &[],
        );

        let push_range = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(std::mem::size_of::<WavePush>() as u32)];
        let pipeline_layout = device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(std::slice::from_ref(&descriptor_set_layout))
                .push_constant_ranges(&push_range),
            None,
        )?;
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
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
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

        let pipeline = device
            .create_graphics_pipelines(pipeline_cache, &[gp_info], None)
            .map_err(|(_, e)| e)?[0];
        cleanup.pipeline = Some(pipeline);

        let (particle_pipeline, particle_vert_module, particle_frag_module) =
            if let Some((pv_spv, pf_spv)) = particle_spvs {
                let pvm = device.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(pv_spv),
                    None,
                )?;
                cleanup.particle_vert_module = Some(pvm);
                let pfm = device.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(pf_spv),
                    None,
                )?;
                cleanup.particle_frag_module = Some(pfm);
                let p_stages = [
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::VERTEX)
                        .module(pvm)
                        .name(entry),
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::FRAGMENT)
                        .module(pfm)
                        .name(entry),
                ];
                let mut p_rendering_info = vk::PipelineRenderingCreateInfo::default()
                    .color_attachment_formats(&color_formats);
                let p_gp_info = vk::GraphicsPipelineCreateInfo::default()
                    .push_next(&mut p_rendering_info)
                    .stages(&p_stages)
                    .vertex_input_state(&vertex_input)
                    .input_assembly_state(&input_assembly)
                    .viewport_state(&viewport_state)
                    .rasterization_state(&rasterizer)
                    .multisample_state(&multisample)
                    .color_blend_state(&color_blend)
                    .dynamic_state(&dynamic_state)
                    .layout(pipeline_layout);
                let pp = device
                    .create_graphics_pipelines(pipeline_cache, &[p_gp_info], None)
                    .map_err(|(_, e)| e)?[0];
                cleanup.particle_pipeline = Some(pp);
                (Some(pp), Some(pvm), Some(pfm))
            } else {
                (None, None, None)
            };

        std::mem::forget(cleanup);

        Ok(Self {
            device,
            mip_lod_bias: 0.0,
            has_custom_prev_frame: AtomicBool::new(false),
            descriptor_set_layout,
            descriptor_pool,
            descriptor_set,
            pipeline_layout,
            pipeline,
            vert_module,
            frag_module,
            particle_pipeline,
            particle_vert_module,
            particle_frag_module,
        })
    }

    /// 配置 Backdrop Mip LOD 偏移（`MipScale::Full` = `0.0`，`MipScale::Half` = `-1.0`）
    pub fn set_mip_lod_bias(&mut self, bias: f32) {
        self.mip_lod_bias = bias;
    }

    /// 输出分辨率变更并重建 `BackdropMipPyramid` 后重新绑定背景纹理描述符；
    /// 若尚未绑定独立旧帧快照，则同步更新 `binding = 1 (uPrevFrame)` 防止悬垂描述符。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 不再引用当前 `descriptor_set`（例如已完成上一帧 Fence 同步）。
    pub unsafe fn rebind_backdrop(&self, backdrop: &BackdropMipPyramid) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        if self.has_custom_prev_frame.load(Ordering::Acquire) {
            self.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info)],
                &[],
            );
        } else {
            self.device.update_descriptor_sets(
                &[
                    vk::WriteDescriptorSet::default()
                        .dst_set(self.descriptor_set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&img_info),
                    vk::WriteDescriptorSet::default()
                        .dst_set(self.descriptor_set)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&img_info),
                ],
                &[],
            );
        }
    }

    /// 将独立的旧帧快照纹理绑定到 `binding = 1 (uPrevFrame)`，供双内容波浪翻面转场采样。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 不再引用当前 `descriptor_set`，且 `view` 在解绑前持续有效。
    pub unsafe fn bind_prev_frame(&self, sampler: vk::Sampler, view: vk::ImageView) {
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        self.device.update_descriptor_sets(
            &[vk::WriteDescriptorSet::default()
                .dst_set(self.descriptor_set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)],
            &[],
        );
        self.has_custom_prev_frame.store(true, Ordering::Release);
    }

    /// 在销毁旧帧快照（如窗口缩放）前，将 `binding = 1 (uPrevFrame)` 安全回退绑定到 `backdrop`。
    ///
    /// # Safety
    /// 调用前必须确保 GPU 不再引用当前 `descriptor_set`。
    pub unsafe fn reset_prev_frame_to_backdrop(&self, backdrop: &BackdropMipPyramid) {
        self.has_custom_prev_frame.store(false, Ordering::Release);
        let img_info = [vk::DescriptorImageInfo::default()
            .sampler(backdrop.sampler)
            .image_view(backdrop.full_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        self.device.update_descriptor_sets(
            &[vk::WriteDescriptorSet::default()
                .dst_set(self.descriptor_set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img_info)],
            &[],
        );
    }

    /// 在已开启的 Vulkan 1.3 Dynamic Rendering 内录制全屏色波（及可选 64/89 实例化微粒）绘制命令。
    ///
    /// # Safety
    /// 调用方必须确保 `cmd` 处于已开启的 `cmd_begin_rendering` 录制状态且关联的 `BackdropMipPyramid`（以及启用 `SWEEP_FLAG_DISSOLVE_PREV` 时的 `uPrevFrame`）处于 `SHADER_READ_ONLY_OPTIMAL` 布局。
    pub unsafe fn record_draw(
        &self,
        cmd: vk::CommandBuffer,
        screen_width: f32,
        screen_height: f32,
        params: &SweepWaveParams,
    ) {
        if !params.active {
            return;
        }
        self.device
            .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
        self.device.cmd_bind_descriptor_sets(
            cmd,
            vk::PipelineBindPoint::GRAPHICS,
            self.pipeline_layout,
            0,
            &[self.descriptor_set],
            &[],
        );
        let pc = WavePush {
            screen_size: [screen_width, screen_height],
            origin_px: params.origin_px,
            progress: params.progress,
            lean: params.lean,
            origin_mode: params.origin_mode,
            mip_lod_bias: self.mip_lod_bias,
            color0: params.colors[0],
            color1: params.colors[1],
            color2: params.colors[2],
            color3: params.colors[3],
        };
        self.device.cmd_push_constants(
            cmd,
            self.pipeline_layout,
            vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
            0,
            bytemuck::bytes_of(&pc),
        );
        self.device.cmd_draw(cmd, 3, 1, 0, 0);

        // 可选动态微粒系统：仅在显式启用 SWEEP_FLAG_PARTICLES 且为 Sweep 模式 (0..=4) 时绘制（64 边缘 / 89 中心环）
        let base_mode = params.base_origin_mode();
        if params.has_particles() && base_mode <= 4 {
            if let Some(pp) = self.particle_pipeline {
                let count = if base_mode == 4 { 89 } else { 64 };
                self.device
                    .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pp);
                self.device.cmd_draw(cmd, 6, count, 0, 0);
            }
        }
    }
}

impl Drop for WaveSweepRenderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(pp) = self.particle_pipeline {
                self.device.destroy_pipeline(pp, None);
            }
            if let Some(pvm) = self.particle_vert_module {
                self.device.destroy_shader_module(pvm, None);
            }
            if let Some(pfm) = self.particle_frag_module {
                self.device.destroy_shader_module(pfm, None);
            }
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.destroy_shader_module(self.vert_module, None);
            self.device.destroy_shader_module(self.frag_module, None);
            self.device.destroy_descriptor_pool(self.descriptor_pool, None);
            self.device
                .destroy_descriptor_set_layout(self.descriptor_set_layout, None);
        }
    }
}
