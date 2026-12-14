//! 嵌套窗口实时交互呈现器（用于 Linux 桌面实时预览与调试 Wayland + Vulkan 1.3 液态玻璃 GUI 套件）
//!
//! - 通过 `winit` + `ash-window` 创建本地 Vulkan Swapchain
//! - 持续轮询内嵌的真实 Wayland 合成器 Socket (`WaylandCompositorServer`)
//! - 将真实鼠标移动、左键点击与键盘事件通过 Wayland `wl_seat` 转发给 Wayland 客户端
//! - 每帧以 Vulkan 1.3 五阶段管线（13-Tap Mip + 单 Draw SDF 玻璃 + Wayland Overlay + 全屏色波）呈现至屏幕

use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::vulkan_engine::{Atmosphere, VulkanGlassEngine};
use crate::wayland_server::{DeferredWlBufferRelease, WaylandCompositorServer};
use smithay_liquid_glass::GlassRuntimeConfig;

/// 交互式窗口启动配置（支持原生显示器自动探测、显式尺寸覆盖与无边框全屏）
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowLaunchConfig {
    pub explicit_width: Option<u32>,
    pub explicit_height: Option<u32>,
    pub fullscreen: bool,
}

/// 根据显示器物理分辨率、DPI 缩放系数与显式 CLI 覆写计算窗口初始逻辑尺寸（偶数对齐，预留桌面面板边距）
pub(crate) fn compute_initial_window_logical_size(
    monitor_phys: Option<(u32, u32)>,
    scale_factor: f64,
    explicit_w: Option<u32>,
    explicit_h: Option<u32>,
    fullscreen: bool,
) -> (u32, u32) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.25 {
        scale_factor
    } else {
        1.0
    };
    let align_even = |v: u32| -> u32 { (v & !1).max(320) };

    if fullscreen {
        if let Some((mw, mh)) = monitor_phys.filter(|&(w, h)| w > 0 && h > 0) {
            let lw = ((mw as f64) / scale).round().clamp(640.0, 8192.0) as u32;
            let lh = ((mh as f64) / scale).round().clamp(480.0, 8192.0) as u32;
            return (lw, lh);
        }
        return (1440, 900);
    }

    let (auto_w, auto_h) = match monitor_phys.filter(|&(w, h)| w > 0 && h > 0) {
        Some((mw, mh)) => {
            let mon_lw = ((mw as f64) / scale).round().clamp(640.0, 8192.0) as u32;
            let mon_lh = ((mh as f64) / scale).round().clamp(480.0, 8192.0) as u32;
            let target_w = ((mon_lw as f64) * 0.88).round() as u32;
            let target_h = ((mon_lh as f64) * 0.88).round() as u32;
            let w = align_even(target_w.clamp(640.min(mon_lw), mon_lw));
            let h = align_even(target_h.clamp(480.min(mon_lh), mon_lh));
            (w, h)
        }
        None => (1440, 900),
    };

    let w = explicit_w
        .map(|v| v.clamp(320, 8192))
        .unwrap_or(auto_w);
    let h = explicit_h
        .map(|v| v.clamp(240, 8192))
        .unwrap_or(auto_h);
    (w, h)
}

struct FrameSlot {
    image_available: vk::Semaphore,
    in_flight: vk::Fence,
    cmd_buf: vk::CommandBuffer,
    /// 当前槽位在途 GPU 命令缓冲引用的零拷贝 DMA-BUF 释放令牌：
    /// 仅当下一轮 `wait_for_fences(&[slot.in_flight])` 完成后清空，保证 GPU 读完才发送 `wl_buffer.release()`！
    held_dmabuf_releases: Vec<Arc<DeferredWlBufferRelease>>,
}

struct SwapchainState {
    surface_loader: ash::khr::surface::Instance,
    swapchain_loader: ash::khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    surface_format: vk::SurfaceFormatKHR,
    extent: vk::Extent2D,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    /// 按 `img_idx` 索引的呈现完成信号量（严格遵守 Vulkan 同步规范，避免 `VUID-vkQueueSubmit-pSignalSemaphores-00067`）
    render_finished_sems: Vec<vk::Semaphore>,
    images_in_flight: Vec<vk::Fence>,
    cmd_pool: vk::CommandPool,
    frame_slots: Vec<FrameSlot>,
    current_slot: usize,
    present_mode: vk::PresentModeKHR,
    needs_recreate: bool,
}

type ClientSpawner = Box<dyn FnOnce() -> std::io::Result<Child>>;

struct InteractiveApp {
    launch_cfg: WindowLaunchConfig,
    width: u32,
    height: u32,
    scale_factor: f64,
    refresh_mhz: i32,
    minimized: bool,
    atmosphere: Atmosphere,
    runtime_cfg: GlassRuntimeConfig,
    wl_server: WaylandCompositorServer,
    pending_client: Option<ClientSpawner>,
    child_client: Option<Child>,
    window: Option<Arc<Window>>,
    engine: Option<VulkanGlassEngine>,
    swapchain: Option<SwapchainState>,
    last_frame: Instant,
    init_error: Option<String>,
}

struct BuiltSwapchain {
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    extent: vk::Extent2D,
    present_mode: vk::PresentModeKHR,
}

impl InteractiveApp {
    unsafe fn create_swapchain_objects(
        engine: &VulkanGlassEngine,
        surface_loader: &ash::khr::surface::Instance,
        swapchain_loader: &ash::khr::swapchain::Device,
        surface: vk::SurfaceKHR,
        chosen_fmt: vk::SurfaceFormatKHR,
        desired_extent: vk::Extent2D,
        old_swapchain: vk::SwapchainKHR,
    ) -> Option<BuiltSwapchain> {
        let caps = surface_loader
            .get_physical_device_surface_capabilities(engine.phys_dev, surface)
            .ok()?;
        let extent = if caps.current_extent.width != u32::MAX && caps.current_extent.height != u32::MAX
        {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: desired_extent
                    .width
                    .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: desired_extent
                    .height
                    .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        if extent.width == 0 || extent.height == 0 {
            return None;
        }

        let present_modes = surface_loader
            .get_physical_device_surface_present_modes(engine.phys_dev, surface)
            .unwrap_or_else(|_| vec![vk::PresentModeKHR::FIFO]);
        let chosen_present = engine.resolved_cfg.present_mode.pick(&present_modes);

        let frames_in_flight = engine.resolved_cfg.frames_in_flight.clamp(1, 3);
        let desired_images = (caps.min_image_count + 1).max(frames_in_flight as u32);
        let image_count = if caps.max_image_count > 0 {
            desired_images.min(caps.max_image_count)
        } else {
            desired_images.min(4)
        };

        let mut swap_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT;
        if engine.hw_caps.is_software_or_vm
            && chosen_fmt.format == vk::Format::B8G8R8A8_UNORM
            && caps
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::TRANSFER_DST)
        {
            swap_usage |= vk::ImageUsageFlags::TRANSFER_DST;
        }
        let sc_info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface)
            .min_image_count(image_count)
            .image_format(chosen_fmt.format)
            .image_color_space(chosen_fmt.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(swap_usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .present_mode(chosen_present)
            .clipped(true)
            .old_swapchain(old_swapchain);
        let swapchain = swapchain_loader.create_swapchain(&sc_info, None).ok()?;
        let Ok(images) = swapchain_loader.get_swapchain_images(swapchain) else {
            swapchain_loader.destroy_swapchain(swapchain, None);
            return None;
        };
        let mut views = Vec::with_capacity(images.len());
        for &img in &images {
            let Ok(v) = engine.device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(img)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(chosen_fmt.format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    }),
                None,
            ) else {
                for created in views {
                    engine.device.destroy_image_view(created, None);
                }
                swapchain_loader.destroy_swapchain(swapchain, None);
                return None;
            };
            views.push(v);
        }
        Some(BuiltSwapchain {
            swapchain,
            images,
            views,
            extent,
            present_mode: chosen_present,
        })
    }

    fn init_vulkan_window(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(err) = self.try_init_vulkan_window(event_loop) {
            eprintln!("[harness-compositor] interactive Vulkan window initialization failed: {err}");
            self.init_error = Some(err);
            event_loop.exit();
        }
    }

    fn try_init_vulkan_window(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        struct WindowVulkanGuard {
            instance: Option<ash::Instance>,
            surface_loader: Option<ash::khr::surface::Instance>,
            surface: Option<vk::SurfaceKHR>,
            engine: Option<VulkanGlassEngine>,
            swapchain_loader: Option<ash::khr::swapchain::Device>,
            swapchain: Option<vk::SwapchainKHR>,
            views: Vec<vk::ImageView>,
            cmd_pool: Option<vk::CommandPool>,
            frame_slots: Vec<FrameSlot>,
            render_finished_sems: Vec<vk::Semaphore>,
        }
        impl Drop for WindowVulkanGuard {
            fn drop(&mut self) {
                unsafe {
                    if let Some(ref eng) = self.engine {
                        let _ = eng.device.device_wait_idle();
                        for sem in self.render_finished_sems.drain(..) {
                            if sem != vk::Semaphore::null() {
                                eng.device.destroy_semaphore(sem, None);
                            }
                        }
                        for slot in self.frame_slots.drain(..) {
                            if slot.in_flight != vk::Fence::null() {
                                eng.device.destroy_fence(slot.in_flight, None);
                            }
                            if slot.image_available != vk::Semaphore::null() {
                                eng.device.destroy_semaphore(slot.image_available, None);
                            }
                        }
                        if let Some(cp) = self.cmd_pool.take() {
                            eng.device.destroy_command_pool(cp, None);
                        }
                        for v in self.views.drain(..) {
                            eng.device.destroy_image_view(v, None);
                        }
                        if let (Some(scl), Some(sc)) =
                            (self.swapchain_loader.as_ref(), self.swapchain.take())
                        {
                            if sc != vk::SwapchainKHR::null() {
                                scl.destroy_swapchain(sc, None);
                            }
                        }
                    }
                    if let (Some(sl), Some(surf)) =
                        (self.surface_loader.as_ref(), self.surface.take())
                    {
                        sl.destroy_surface(surf, None);
                    }
                    if let Some(eng) = self.engine.take() {
                        drop(eng);
                    } else if let Some(inst) = self.instance.take() {
                        inst.destroy_instance(None);
                    }
                }
            }
        }

        let monitor = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next());
        let monitor_phys = monitor.as_ref().map(|m| {
            let sz = m.size();
            (sz.width, sz.height)
        });
        let monitor_scale = monitor
            .as_ref()
            .map(|m| m.scale_factor())
            .filter(|s| s.is_finite() && *s > 0.25)
            .unwrap_or(1.0);
        self.refresh_mhz = monitor
            .as_ref()
            .and_then(|m| m.refresh_rate_millihertz())
            .map(|hz| hz as i32)
            .filter(|&hz| hz > 0)
            .unwrap_or(60_000);
        let (init_lw, init_lh) = compute_initial_window_logical_size(
            monitor_phys,
            monitor_scale,
            self.launch_cfg.explicit_width,
            self.launch_cfg.explicit_height,
            self.launch_cfg.fullscreen,
        );

        let mut attrs = Window::default_attributes()
            .with_title("Liquid Glass Kit — Wayland + Vulkan 1.3 21-Component Gallery")
            .with_inner_size(LogicalSize::new(init_lw, init_lh))
            .with_min_inner_size(LogicalSize::new(640.0, 480.0))
            .with_resizable(true);
        if self.launch_cfg.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(monitor.clone())));
        }
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("create winit window: {e}"))?,
        );
        let actual_scale = window.scale_factor();
        self.scale_factor = if actual_scale.is_finite() && actual_scale > 0.25 {
            actual_scale
        } else {
            monitor_scale
        };
        let actual_inner = window.inner_size();
        let initial_phys_w = if actual_inner.width > 0 {
            actual_inner.width
        } else {
            ((init_lw as f64) * self.scale_factor).round() as u32
        }
        .clamp(320, 8192);
        let initial_phys_h = if actual_inner.height > 0 {
            actual_inner.height
        } else {
            ((init_lh as f64) * self.scale_factor).round() as u32
        }
        .clamp(240, 8192);

        let display_handle = window
            .display_handle()
            .map_err(|e| format!("winit display_handle: {e}"))?
            .as_raw();
        let window_handle = window
            .window_handle()
            .map_err(|e| format!("winit window_handle: {e}"))?
            .as_raw();
        let required_exts = ash_window::enumerate_required_extensions(display_handle)
            .map_err(|e| format!("enumerate required Vulkan window extensions: {e:?}"))?;

        unsafe {
            let mut guard = WindowVulkanGuard {
                instance: None,
                surface_loader: None,
                surface: None,
                engine: None,
                swapchain_loader: None,
                swapchain: None,
                views: Vec::new(),
                cmd_pool: None,
                frame_slots: Vec::new(),
                render_finished_sems: Vec::new(),
            };

            // 先创建 Instance + Surface 并探测真实支持的 Swapchain 色彩格式，再构建匹配格式的 Dynamic Rendering 管线
            let (entry, instance) = VulkanGlassEngine::try_create_vulkan_instance(required_exts)?;
            guard.instance = Some(instance.clone());

            let (phys_dev, queue_family_idx, props) =
                VulkanGlassEngine::try_pick_vulkan_13_physical_device(&instance)?;

            let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
            let surface = ash_window::create_surface(
                &entry,
                &instance,
                display_handle,
                window_handle,
                None,
            )
            .map_err(|e| format!("create VkSurfaceKHR: {e:?}"))?;
            guard.surface_loader = Some(surface_loader.clone());
            guard.surface = Some(surface);

            let formats = surface_loader
                .get_physical_device_surface_formats(phys_dev, surface)
                .unwrap_or_default();
            let chosen_fmt = formats
                .iter()
                .copied()
                .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
                .or_else(|| {
                    formats
                        .iter()
                        .copied()
                        .find(|f| f.format == vk::Format::R8G8B8A8_UNORM)
                })
                .or_else(|| formats.first().copied())
                .ok_or_else(|| "VkSurfaceKHR reported zero supported surface formats".to_string())?;

            // 以探测后的真实窗口物理尺寸创建引擎与 Swapchain（兼容平铺 WM 强制尺寸与 HiDPI）
            let caps = surface_loader
                .get_physical_device_surface_capabilities(phys_dev, surface)
                .map_err(|e| format!("query surface capabilities: {e:?}"))?;
            let initial_extent = if caps.current_extent.width != u32::MAX
                && caps.current_extent.height != u32::MAX
                && caps.current_extent.width > 0
                && caps.current_extent.height > 0
            {
                caps.current_extent
            } else {
                vk::Extent2D {
                    width: initial_phys_w
                        .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                    height: initial_phys_h
                        .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
                }
            };

            let engine = VulkanGlassEngine::try_new_with_instance_and_format(
                entry,
                instance,
                phys_dev,
                queue_family_idx,
                props,
                initial_extent.width,
                initial_extent.height,
                self.atmosphere,
                true,
                chosen_fmt.format,
                &self.runtime_cfg,
            )?;
            // 引擎已接管 instance 生命周期，释放 guard.instance 的独立所有权，避免重复 destroy_instance
            guard.instance = None;
            guard.engine = Some(engine);

            let (swapchain_loader, built) = {
                let eng = guard
                    .engine
                    .as_ref()
                    .ok_or_else(|| "internal error: missing engine".to_string())?;
                let swapchain_loader = ash::khr::swapchain::Device::new(&eng.instance, &eng.device);
                let built = Self::create_swapchain_objects(
                    eng,
                    &surface_loader,
                    &swapchain_loader,
                    surface,
                    chosen_fmt,
                    initial_extent,
                    vk::SwapchainKHR::null(),
                )
                .ok_or_else(|| "create initial Vulkan swapchain failed".to_string())?;
                (swapchain_loader, built)
            };
            let BuiltSwapchain {
                swapchain,
                images,
                views,
                extent,
                present_mode: chosen_present,
            } = built;
            guard.swapchain_loader = Some(swapchain_loader);
            guard.swapchain = Some(swapchain);
            guard.views = views;

            let (frames_in_flight, device_name, effective_profile, use_half_mip, partial_damage_mip) = {
                let eng = guard
                    .engine
                    .as_ref()
                    .ok_or_else(|| "internal error: missing engine".to_string())?;
                let frames_in_flight = eng.resolved_cfg.frames_in_flight.clamp(1, 3);
                let cmd_pool = eng
                    .device
                    .create_command_pool(
                        &vk::CommandPoolCreateInfo::default()
                            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                            .queue_family_index(eng.queue_family_idx),
                        None,
                    )
                    .map_err(|e| format!("create presenter command pool: {e:?}"))?;
                guard.cmd_pool = Some(cmd_pool);
                let cmd_bufs = eng
                    .device
                    .allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(cmd_pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(frames_in_flight as u32),
                    )
                    .map_err(|e| format!("allocate presenter command buffers: {e:?}"))?;

                let sem_info = vk::SemaphoreCreateInfo::default();
                let fence_info =
                    vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
                for cmd_buf in cmd_bufs {
                    let image_available = eng
                        .device
                        .create_semaphore(&sem_info, None)
                        .map_err(|e| format!("create image_available semaphore: {e:?}"))?;
                    let in_flight = match eng.device.create_fence(&fence_info, None) {
                        Ok(f) => f,
                        Err(e) => {
                            eng.device.destroy_semaphore(image_available, None);
                            return Err(format!("create in_flight fence: {e:?}"));
                        }
                    };
                    guard.frame_slots.push(FrameSlot {
                        image_available,
                        in_flight,
                        cmd_buf,
                        held_dmabuf_releases: Vec::with_capacity(2),
                    });
                }
                for _ in 0..images.len() {
                    let sem = eng
                        .device
                        .create_semaphore(&sem_info, None)
                        .map_err(|e| format!("create render_finished semaphore: {e:?}"))?;
                    guard.render_finished_sems.push(sem);
                }
                (
                    frames_in_flight,
                    eng.device_name.clone(),
                    eng.resolved_cfg.effective_profile,
                    eng.resolved_cfg.use_half_mip,
                    eng.resolved_cfg.partial_damage_mip,
                )
            };

            let images_in_flight = vec![vk::Fence::null(); images.len()];
            let (
                Some(engine),
                Some(surface_loader),
                Some(swapchain_loader),
                Some(surface),
                Some(swapchain),
                Some(cmd_pool),
            ) = (
                guard.engine.take(),
                guard.surface_loader.take(),
                guard.swapchain_loader.take(),
                guard.surface.take(),
                guard.swapchain.take(),
                guard.cmd_pool.take(),
            )
            else {
                return Err("internal error: incomplete interactive Vulkan state".to_string());
            };
            let views = std::mem::take(&mut guard.views);
            let frame_slots = std::mem::take(&mut guard.frame_slots);
            let render_finished_sems = std::mem::take(&mut guard.render_finished_sems);
            std::mem::forget(guard);

            self.width = extent.width;
            self.height = extent.height;
            self.wl_server.state.update_output_mode(
                extent.width,
                extent.height,
                self.scale_factor,
                self.refresh_mhz,
            );
            let _ = self.wl_server.display.flush_clients();
            if let Some(spawn_fn) = self.pending_client.take() {
                match spawn_fn() {
                    Ok(child) => self.child_client = Some(child),
                    Err(e) => {
                        eprintln!("[harness-compositor] warning: failed to spawn client process: {e}");
                    }
                }
            }

            println!("=== Liquid Glass Kit · Wayland + Vulkan 1.3 Interactive Window ===");
            println!("Wayland Socket : {}", self.wl_server.socket_path.display());
            println!("Vulkan Device  : {device_name}");
            if let Some((mw, mh)) = monitor_phys {
                println!(
                    "Native Monitor : {}x{} (scale={:.2}x, fullscreen={})",
                    mw, mh, self.scale_factor, self.launch_cfg.fullscreen
                );
            }
            println!(
                "Swapchain      : {}x{} format={:?} present={:?}",
                extent.width, extent.height, chosen_fmt.format, chosen_present
            );
            println!(
                "Runtime Profile: {:?} (frames_in_flight={}, half_mip={}, partial_mip={})",
                effective_profile, frames_in_flight, use_half_mip, partial_damage_mip
            );
            println!("快捷键         : [1-4] 切换页面/氛围 | [T] 浅/深主题 | [F11] 全屏 | [ESC] 退出");

            self.window = Some(window);
            self.engine = Some(engine);
            self.swapchain = Some(SwapchainState {
                surface_loader,
                swapchain_loader,
                surface,
                surface_format: chosen_fmt,
                extent,
                swapchain,
                images,
                views,
                render_finished_sems,
                images_in_flight,
                cmd_pool,
                frame_slots,
                current_slot: 0,
                present_mode: chosen_present,
                needs_recreate: false,
            });
        }
        Ok(())
    }

    fn recreate_swapchain(&mut self) -> bool {
        let (Some(engine), Some(sc)) = (self.engine.as_mut(), self.swapchain.as_mut()) else {
            return false;
        };
        let desired = self
            .window
            .as_ref()
            .map(|w| {
                let sz = w.inner_size();
                vk::Extent2D {
                    width: sz.width,
                    height: sz.height,
                }
            })
            .unwrap_or(sc.extent);
        if desired.width == 0 || desired.height == 0 {
            return false;
        }
        let new_extent = unsafe {
            let _ = engine.device.device_wait_idle();
            // 设备已完全空闲，安全释放所有槽位上挂起的 DMA-BUF 令牌
            for slot in &mut sc.frame_slots {
                slot.held_dmabuf_releases.clear();
            }
            let sem_info = vk::SemaphoreCreateInfo::default();
            // 先预分配不依赖新 Swapchain 图像数的 per-slot `image_available` 信号量，
            // 避免 vkCreateSwapchainKHR 将 old_swapchain 退役后再因信号量分配失败而进入半毁态。
            let mut fresh_img_avail = Vec::with_capacity(sc.frame_slots.len());
            for _ in 0..sc.frame_slots.len() {
                match engine.device.create_semaphore(&sem_info, None) {
                    Ok(sem) => fresh_img_avail.push(sem),
                    Err(_) => {
                        for s in fresh_img_avail {
                            engine.device.destroy_semaphore(s, None);
                        }
                        return false;
                    }
                }
            }

            let old_swapchain = sc.swapchain;
            let Some(built) = Self::create_swapchain_objects(
                engine,
                &sc.surface_loader,
                &sc.swapchain_loader,
                sc.surface,
                sc.surface_format,
                desired,
                old_swapchain,
            ) else {
                for s in fresh_img_avail {
                    engine.device.destroy_semaphore(s, None);
                }
                return false;
            };

            // 预分配与新 Swapchain 图像数匹配的 per-image `render_finished` 信号量；
            // 注意：vkCreateSwapchainKHR 成功后 old_swapchain 已被规范标记为 retired，
            // 若此处失败必须同时销毁 old_swapchain 并将 sc.swapchain 置 null，
            // 确保下次重试传入 VK_NULL_HANDLE 而非违例重传已退役句柄（VUID-VkSwapchainCreateInfoKHR-oldSwapchain-01933）！
            let mut fresh_render_done = Vec::with_capacity(built.images.len());
            for _ in 0..built.images.len() {
                match engine.device.create_semaphore(&sem_info, None) {
                    Ok(sem) => fresh_render_done.push(sem),
                    Err(_) => {
                        for s in fresh_render_done {
                            engine.device.destroy_semaphore(s, None);
                        }
                        for s in fresh_img_avail {
                            engine.device.destroy_semaphore(s, None);
                        }
                        for v in built.views {
                            engine.device.destroy_image_view(v, None);
                        }
                        sc.swapchain_loader.destroy_swapchain(built.swapchain, None);
                        for v in sc.views.drain(..) {
                            engine.device.destroy_image_view(v, None);
                        }
                        if old_swapchain != vk::SwapchainKHR::null() {
                            sc.swapchain_loader.destroy_swapchain(old_swapchain, None);
                        }
                        sc.swapchain = vk::SwapchainKHR::null();
                        sc.images.clear();
                        sc.images_in_flight.clear();
                        sc.needs_recreate = true;
                        return false;
                    }
                }
            }

            // 同步替换全部槽位的 `image_available` 二进制信号量与可能失效的 Fence，
            // 彻底消除“acquire 之后异常早退导致 signaled 信号量残留”的同步违例！
            let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
            for (slot, new_sem) in sc.frame_slots.iter_mut().zip(fresh_img_avail) {
                if slot.image_available != vk::Semaphore::null() {
                    engine.device.destroy_semaphore(slot.image_available, None);
                }
                slot.image_available = new_sem;
                if slot.in_flight == vk::Fence::null() {
                    if let Ok(fresh_fence) = engine.device.create_fence(&fence_info, None) {
                        slot.in_flight = fresh_fence;
                    }
                }
            }

            for sem in sc.render_finished_sems.drain(..) {
                if sem != vk::Semaphore::null() {
                    engine.device.destroy_semaphore(sem, None);
                }
            }
            sc.render_finished_sems = fresh_render_done;

            for v in sc.views.drain(..) {
                engine.device.destroy_image_view(v, None);
            }
            if old_swapchain != vk::SwapchainKHR::null() {
                sc.swapchain_loader.destroy_swapchain(old_swapchain, None);
            }
            sc.swapchain = built.swapchain;
            sc.images = built.images;
            sc.views = built.views;
            sc.extent = built.extent;
            sc.present_mode = built.present_mode;
            sc.images_in_flight = vec![vk::Fence::null(); sc.images.len()];
            sc.needs_recreate = false;

            // 同步执行零重编管线动态缩放，使引擎背景/Mip金字塔与 Swapchain 始终保持 1:1 原生物理分辨率；
            // 若显存不足导致 resize 失败，优雅保留上一有效引擎尺寸并由自适应视口继续缩放呈现。
            if engine.width != built.extent.width || engine.height != built.extent.height {
                if let Err(err) =
                    engine.resize(built.extent.width, built.extent.height, self.atmosphere)
                {
                    eprintln!(
                        "[harness-compositor] warning: engine resize to {}x{} failed ({err}); continuing with adaptive viewport scaling",
                        built.extent.width, built.extent.height
                    );
                }
            }
            built.extent
        };
        self.width = new_extent.width;
        self.height = new_extent.height;
        if let Some(w) = &self.window {
            let s = w.scale_factor();
            if s.is_finite() && s > 0.25 {
                self.scale_factor = s;
            }
            if let Some(hz) = w
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz())
            {
                if hz > 0 {
                    self.refresh_mhz = hz as i32;
                }
            }
        }
        self.wl_server.state.update_output_mode(
            new_extent.width,
            new_extent.height,
            self.scale_factor,
            self.refresh_mhz,
        );
        let _ = self.wl_server.display.flush_clients();
        true
    }

    fn render_present(&mut self) {
        let _ = self.wl_server.poll_once();
        if self.minimized {
            return;
        }
        if self
            .swapchain
            .as_ref()
            .is_some_and(|sc| sc.needs_recreate || sc.swapchain == vk::SwapchainKHR::null())
            && !self.recreate_swapchain()
        {
            return;
        }
        let (Some(engine), Some(sc)) = (self.engine.as_mut(), self.swapchain.as_mut()) else {
            return;
        };
        if sc.swapchain == vk::SwapchainKHR::null()
            || sc.extent.width == 0
            || sc.extent.height == 0
        {
            sc.needs_recreate = true;
            return;
        }

        let frame = self.wl_server.state.latest_frame.clone();
        let slot_idx = sc.current_slot;
        let slot_in_flight = sc.frame_slots[slot_idx].in_flight;
        let slot_img_avail = sc.frame_slots[slot_idx].image_available;
        let slot_cmd = sc.frame_slots[slot_idx].cmd_buf;

        let mut trigger_recreate = false;
        unsafe {
            if slot_in_flight == vk::Fence::null() || slot_img_avail == vk::Semaphore::null() {
                sc.needs_recreate = true;
                return;
            }
            if engine
                .device
                .wait_for_fences(&[slot_in_flight], true, u64::MAX)
                .is_err()
            {
                return;
            }
            // 当前槽位的上一轮 GPU 提交已彻底完成：安全释放该槽位持有的 DMA-BUF wl_buffer.release() 令牌
            sc.frame_slots[slot_idx].held_dmabuf_releases.clear();

            let (img_idx, suboptimal_acquire) = match sc.swapchain_loader.acquire_next_image(
                sc.swapchain,
                u64::MAX,
                slot_img_avail,
                vk::Fence::null(),
            ) {
                Ok(pair) => pair,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    sc.needs_recreate = true;
                    return;
                }
                Err(_) => return,
            };
            if suboptimal_acquire {
                trigger_recreate = true;
            }
            let img_i = img_idx as usize;
            if img_i >= sc.images.len() || img_i >= sc.render_finished_sems.len() {
                sc.needs_recreate = true;
                return;
            }
            let img_render_done = sc.render_finished_sems[img_i];
            // 若该 Swapchain 图像仍被更早槽位引用，先等待其 Fence（标准三缓冲防冲突）
            if sc.images_in_flight[img_i] != vk::Fence::null()
                && sc.images_in_flight[img_i] != slot_in_flight
            {
                let _ = engine
                    .device
                    .wait_for_fences(&[sc.images_in_flight[img_i]], true, u64::MAX);
            }

            if engine
                .device
                .reset_command_buffer(slot_cmd, vk::CommandBufferResetFlags::empty())
                .is_err()
            {
                // acquire_next_image 已触发 slot_img_avail，设置 needs_recreate 确保下帧在 device_wait_idle 后重建全部信号量
                sc.needs_recreate = true;
                return;
            }
            if engine
                .device
                .begin_command_buffer(
                    slot_cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .is_err()
            {
                sc.needs_recreate = true;
                return;
            }

            let default_sweep = smithay_liquid_glass::SweepWaveParams::default();
            let mut pending_releases: Vec<Arc<crate::wayland_server::DeferredWlBufferRelease>> =
                Vec::with_capacity(3);
            let (
                instances,
                u_seq,
                u_pixels,
                u_extent,
                u_dmabuf,
                u_dmg,
                inner_input,
                o_buf_seq,
                mut pixels,
                o_extent,
                o_dmg,
                coord_extent,
                sweep,
                o_dmabuf,
            ) = match &frame {
                Some(f) => {
                    if let Some(rel) = &f.overlay_dmabuf_release {
                        pending_releases.push(Arc::clone(rel));
                    }
                    if let Some(rel) = &f.underlay_dmabuf_release {
                        pending_releases.push(Arc::clone(rel));
                    }
                    if let Some(rel) = &f.inner_dmabuf_release {
                        pending_releases.push(Arc::clone(rel));
                    }
                    let u_ext = (f.underlay_width > 0 && f.underlay_height > 0)
                        .then_some((f.underlay_width, f.underlay_height));
                    let i_ext = (f.inner_width > 0 && f.inner_height > 0)
                        .then_some((f.inner_width, f.inner_height));
                    let o_ext = (f.width > 0 && f.height > 0).then_some((f.width, f.height));
                    // 玻璃与波纹坐标采用客户端表面逻辑尺寸（buffer_px / buffer_scale），
                    // 让 HiDPI 客户端既以原生 2×/3× 物理像素提交 crisp overlay/underlay/inner，又与逻辑玻璃坐标 100% 精准对齐！
                    let c_ext = (f.width > 0 && f.height > 0).then(|| f.logical_size());
                    let inner_in = crate::vulkan_engine::InnerContentInput {
                        seq: f.inner_seq,
                        bgra: f.inner_bgra.as_deref().map(|v| v.as_slice()),
                        extent: i_ext,
                        dmabuf: f.inner_dmabuf.as_deref(),
                        damage: f.inner_damage.as_slice(),
                    };
                    (
                        f.glass_instances.as_slice(),
                        f.underlay_seq,
                        f.underlay_bgra.as_deref().map(|v| v.as_slice()),
                        u_ext,
                        f.underlay_dmabuf.as_deref(),
                        f.underlay_damage.as_slice(),
                        inner_in,
                        f.overlay_buffer_seq,
                        if f.bgra_pixels.is_empty() {
                            None
                        } else {
                            Some(f.bgra_pixels.as_slice())
                        },
                        o_ext,
                        f.overlay_damage.as_slice(),
                        c_ext,
                        &f.sweep,
                        f.overlay_dmabuf.as_deref(),
                    )
                }
                None => (
                    &[][..],
                    0,
                    None,
                    None,
                    None,
                    &[][..],
                    crate::vulkan_engine::InnerContentInput::default(),
                    0,
                    None,
                    None,
                    &[][..],
                    None,
                    &default_sweep,
                    None,
                ),
            };
            if let Some(dmabuf) = o_dmabuf {
                // 按独立 overlay_buffer_seq 复用已导入的 DMA-BUF（纯玻璃动画帧零重新导入，零 device_wait_idle 停顿！）
                if engine.try_bind_overlay_dmabuf_slot(slot_cmd, slot_idx, dmabuf, o_buf_seq) {
                    pixels = None;
                }
            }
            let ptr_pos = self.wl_server.state.pointer_pos;
            let light_mix = if self.wl_server.state.pointer_active {
                1.0
            } else {
                0.35
            };
            let _ = engine.record_composite_to_target_slot_with_inner(
                slot_cmd,
                slot_idx,
                sc.images[img_i],
                sc.views[img_i],
                sc.extent,
                vk::ImageLayout::PRESENT_SRC_KHR,
                instances,
                u_seq,
                u_pixels,
                u_extent,
                u_dmabuf,
                u_dmg,
                inner_input,
                o_buf_seq,
                pixels,
                o_extent,
                o_dmg,
                coord_extent,
                sweep,
                ptr_pos,
                light_mix,
            );
            if engine.device.end_command_buffer(slot_cmd).is_err() {
                engine.invalidate_dmabuf_caches();
                sc.needs_recreate = true;
                return;
            }

            // 仅在 CommandBuffer 完整录制成功后、queue_submit 紧前重置 Fence，防止早退导致永久死锁！
            if engine.device.reset_fences(&[slot_in_flight]).is_err() {
                engine.invalidate_dmabuf_caches();
                sc.needs_recreate = true;
                return;
            }

            let wait_sems = [slot_img_avail];
            let exact_extent_match =
                sc.extent.width == engine.width && sc.extent.height == engine.height;
            let wait_stages = [if engine.hw_caps.is_software_or_vm
                && engine.color_format == vk::Format::B8G8R8A8_UNORM
                && exact_extent_match
            {
                vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            } else {
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            }];
            let signal_sems = [img_render_done];
            let cmds = [slot_cmd];
            let submit = [vk::SubmitInfo::default()
                .wait_semaphores(&wait_sems)
                .wait_dst_stage_mask(&wait_stages)
                .command_buffers(&cmds)
                .signal_semaphores(&signal_sems)];
            if engine
                .device
                .queue_submit(engine.queue, &submit, slot_in_flight)
                .is_err()
            {
                // queue_submit 失败时 slot_in_flight 已处于 Unsignaled：立即销毁并重建 Signaled Fence，
                // 清空 DMA-BUF 缓存（防止跳过未执行的 PREINITIALIZED 转换屏障），并标记 needs_recreate
                engine.invalidate_dmabuf_caches();
                engine.device.destroy_fence(slot_in_flight, None);
                sc.frame_slots[slot_idx].in_flight = vk::Fence::null();
                if let Ok(fresh_fence) = engine.device.create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                ) {
                    sc.frame_slots[slot_idx].in_flight = fresh_fence;
                }
                sc.needs_recreate = true;
                return;
            }
            sc.images_in_flight[img_i] = slot_in_flight;
            sc.frame_slots[slot_idx]
                .held_dmabuf_releases
                .extend(pending_releases);

            let swapchains = [sc.swapchain];
            let indices = [img_idx];
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&signal_sems)
                .swapchains(&swapchains)
                .image_indices(&indices);
            match sc.swapchain_loader.queue_present(engine.queue, &present) {
                Ok(true)
                | Err(vk::Result::ERROR_OUT_OF_DATE_KHR)
                | Err(vk::Result::SUBOPTIMAL_KHR) => {
                    trigger_recreate = true;
                }
                Ok(false) => {}
                Err(_) => {
                    trigger_recreate = true;
                }
            }
            sc.current_slot = (slot_idx + 1) % sc.frame_slots.len();
            if trigger_recreate {
                sc.needs_recreate = true;
            }
        }

        self.wl_server.state.notify_frame_presented();
        let _ = self.wl_server.display.flush_clients();
        if trigger_recreate {
            let _ = self.recreate_swapchain();
        }
    }
}

impl ApplicationHandler for InteractiveApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            self.init_vulkan_window(event_loop);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(new_size) => {
                if new_size.width == 0 || new_size.height == 0 {
                    self.minimized = true;
                    return;
                }
                self.minimized = false;
                if let Some(sc) = self.swapchain.as_mut() {
                    sc.needs_recreate = true;
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if scale_factor.is_finite() && scale_factor > 0.25 {
                    self.scale_factor = scale_factor;
                }
                if let Some(sc) = self.swapchain.as_mut() {
                    sc.needs_recreate = true;
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (phys_w, phys_h) = self
                    .swapchain
                    .as_ref()
                    .filter(|sc| sc.extent.width > 0 && sc.extent.height > 0)
                    .map(|sc| (sc.extent.width, sc.extent.height))
                    .or_else(|| {
                        self.window.as_ref().map(|w| {
                            let s = w.inner_size();
                            (s.width, s.height)
                        })
                    })
                    .filter(|&(w, h)| w > 0 && h > 0)
                    .unwrap_or((self.width, self.height));
                let (logical_w, logical_h) = self
                    .wl_server
                    .state
                    .latest_frame
                    .as_ref()
                    .filter(|f| f.width > 0 && f.height > 0)
                    .map(|f| f.logical_size())
                    .unwrap_or_else(|| self.wl_server.state.output_logical_size());
                let (lx, ly) = map_physical_cursor_to_logical(
                    position.x,
                    position.y,
                    logical_w,
                    logical_h,
                    phys_w,
                    phys_h,
                );
                self.wl_server.state.send_pointer_motion(lx, ly);
                let _ = self.wl_server.display.flush_clients();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let code = match button {
                    MouseButton::Left => 0x110,   // BTN_LEFT
                    MouseButton::Right => 0x111,  // BTN_RIGHT
                    MouseButton::Middle => 0x112, // BTN_MIDDLE
                    _ => return,
                };
                self.wl_server
                    .state
                    .send_pointer_button(code, state == ElementState::Pressed);
                let _ = self.wl_server.display.flush_clients();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => -(y as f64) * 18.0,
                    winit::event::MouseScrollDelta::PixelDelta(pos) => -pos.y,
                };
                self.wl_server.state.send_pointer_axis(dy);
                let _ = self.wl_server.display.flush_clients();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = event.physical_key {
                    let is_gallery_or_studio = matches!(
                        self.atmosphere,
                        Atmosphere::GalleryLight
                            | Atmosphere::GalleryDark
                            | Atmosphere::ShowcaseStudio
                    );
                    if pressed {
                        match code {
                            KeyCode::Escape => {
                                event_loop.exit();
                                return;
                            }
                            KeyCode::F11 => {
                                if let Some(w) = &self.window {
                                    if w.fullscreen().is_some() {
                                        w.set_fullscreen(None);
                                    } else {
                                        w.set_fullscreen(Some(Fullscreen::Borderless(
                                            w.current_monitor(),
                                        )));
                                    }
                                }
                                return;
                            }
                            KeyCode::Digit1 if !is_gallery_or_studio => {
                                self.atmosphere = Atmosphere::Glacier;
                                if let Some(e) = self.engine.as_mut() {
                                    unsafe {
                                        let _ = e.device.device_wait_idle();
                                        e.update_backdrop(Atmosphere::Glacier, 0.0);
                                    }
                                }
                            }
                            KeyCode::Digit2 if !is_gallery_or_studio => {
                                self.atmosphere = Atmosphere::Alabaster;
                                if let Some(e) = self.engine.as_mut() {
                                    unsafe {
                                        let _ = e.device.device_wait_idle();
                                        e.update_backdrop(Atmosphere::Alabaster, 0.0);
                                    }
                                }
                            }
                            KeyCode::Digit3 if !is_gallery_or_studio => {
                                self.atmosphere = Atmosphere::Obsidian;
                                if let Some(e) = self.engine.as_mut() {
                                    unsafe {
                                        let _ = e.device.device_wait_idle();
                                        e.update_backdrop(Atmosphere::Obsidian, 0.0);
                                    }
                                }
                            }
                            KeyCode::Digit4 if !is_gallery_or_studio => {
                                self.atmosphere = Atmosphere::GalleryLight;
                                if let Some(e) = self.engine.as_mut() {
                                    unsafe {
                                        let _ = e.device.device_wait_idle();
                                        e.update_backdrop(Atmosphere::GalleryLight, 0.0);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let evdev = match code {
                        KeyCode::Backspace => 14,
                        KeyCode::Enter => 28,
                        KeyCode::Digit1 => 2,
                        KeyCode::Digit2 => 3,
                        KeyCode::Digit3 => 4,
                        KeyCode::Digit4 => 5,
                        KeyCode::KeyW => 17,
                        KeyCode::KeyR => 19,
                        KeyCode::KeyT => 20,
                        KeyCode::Space => 57,
                        KeyCode::Tab => 15,
                        KeyCode::Home => 102,
                        KeyCode::ArrowUp => 103,
                        KeyCode::PageUp => 104,
                        KeyCode::ArrowLeft => 105,
                        KeyCode::ArrowRight => 106,
                        KeyCode::End => 107,
                        KeyCode::ArrowDown => 108,
                        KeyCode::PageDown => 109,
                        _ => 0,
                    };
                    if evdev != 0 {
                        self.wl_server.state.send_key(evdev, pressed);
                        let _ = self.wl_server.display.flush_clients();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.render_present();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        // 高刷真机 (MAILBOX / 多帧并发) 放开至 240Hz 轮询（由 Swapchain 硬件自然限速），软渲保守 60Hz
        let interval_ms = match self.swapchain.as_ref() {
            Some(sc) if sc.present_mode == vk::PresentModeKHR::MAILBOX && sc.frame_slots.len() >= 2 => 4,
            _ => 16,
        };
        if now.duration_since(self.last_frame) >= Duration::from_millis(interval_ms) {
            self.last_frame = now;
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            now + Duration::from_millis((interval_ms / 2).max(2)),
        ));
    }
}

impl Drop for InteractiveApp {
    fn drop(&mut self) {
        if let Some(mut child) = self.child_client.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let (Some(engine), Some(sc)) = (self.engine.as_ref(), self.swapchain.take()) {
            unsafe {
                let _ = engine.device.device_wait_idle();
                engine.device.destroy_command_pool(sc.cmd_pool, None);
                for sem in sc.render_finished_sems {
                    if sem != vk::Semaphore::null() {
                        engine.device.destroy_semaphore(sem, None);
                    }
                }
                for slot in sc.frame_slots {
                    if slot.in_flight != vk::Fence::null() {
                        engine.device.destroy_fence(slot.in_flight, None);
                    }
                    if slot.image_available != vk::Semaphore::null() {
                        engine.device.destroy_semaphore(slot.image_available, None);
                    }
                }
                for v in sc.views {
                    engine.device.destroy_image_view(v, None);
                }
                if sc.swapchain != vk::SwapchainKHR::null() {
                    sc.swapchain_loader.destroy_swapchain(sc.swapchain, None);
                }
                sc.surface_loader.destroy_surface(sc.surface, None);
            }
        }
    }
}

/// 将 winit 物理窗口像素坐标按当前 Swapchain 物理尺寸重映射回合成器逻辑尺寸（防止平铺缩放/HiDPI 下点击与追光偏移）
pub(crate) fn map_physical_cursor_to_logical(
    pos_x: f64,
    pos_y: f64,
    logical_w: u32,
    logical_h: u32,
    physical_w: u32,
    physical_h: u32,
) -> (f64, f64) {
    let sx = logical_w.max(1) as f64 / physical_w.max(1) as f64;
    let sy = logical_h.max(1) as f64 / physical_h.max(1) as f64;
    (pos_x * sx, pos_y * sy)
}

pub fn run_interactive_window(
    wl_server: WaylandCompositorServer,
    launch_cfg: WindowLaunchConfig,
    atmosphere: Atmosphere,
    runtime_cfg: GlassRuntimeConfig,
    pending_client: Option<Box<dyn FnOnce() -> std::io::Result<Child>>>,
) -> Result<(), String> {
    let event_loop = EventLoop::new().map_err(|e| format!("create winit event loop: {e}"))?;
    let mut app = InteractiveApp {
        launch_cfg,
        width: launch_cfg.explicit_width.unwrap_or(1440),
        height: launch_cfg.explicit_height.unwrap_or(900),
        scale_factor: 1.0,
        refresh_mhz: 60_000,
        minimized: false,
        atmosphere,
        runtime_cfg,
        wl_server,
        pending_client,
        child_client: None,
        window: None,
        engine: None,
        swapchain: None,
        last_frame: Instant::now(),
        init_error: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("run interactive window event loop: {e}"))?;
    if let Some(err) = app.init_error.take() {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{compute_initial_window_logical_size, map_physical_cursor_to_logical};

    #[test]
    fn cursor_mapping_scales_physical_swapchain_extent_to_logical_compositor_coords() {
        // 1:1 无缩放
        let (x1, y1) = map_physical_cursor_to_logical(720.0, 450.0, 1440, 900, 1440, 900);
        assert!((x1 - 720.0).abs() < 1e-6 && (y1 - 450.0).abs() < 1e-6);

        // HiDPI 2x 放大（Swapchain = 2880x1800，逻辑 = 1440x900）
        let (x2, y2) = map_physical_cursor_to_logical(1440.0, 900.0, 1440, 900, 2880, 1800);
        assert!((x2 - 720.0).abs() < 1e-6 && (y2 - 450.0).abs() < 1e-6);

        // 平铺 WM 压缩窗口（Swapchain = 720x600，逻辑 = 1440x900）
        let (x3, y3) = map_physical_cursor_to_logical(360.0, 300.0, 1440, 900, 720, 600);
        assert!((x3 - 720.0).abs() < 1e-6 && (y3 - 450.0).abs() < 1e-6);
    }

    #[test]
    fn initial_window_size_probes_native_monitor_hidpi_fullscreen_and_explicit_overrides() {
        // 1920x1080 @ 1x -> ~88% 工作区（留出任务栏与装饰栏空间，偶数对齐）
        let (w1, h1) = compute_initial_window_logical_size(Some((1920, 1080)), 1.0, None, None, false);
        assert_eq!((w1, h1), (1690, 950));

        // 2560x1440 @ 1x -> ~88%
        let (w2, h2) = compute_initial_window_logical_size(Some((2560, 1440)), 1.0, None, None, false);
        assert_eq!((w2, h2), (2252, 1266));

        // 3840x2160 @ 2x HiDPI -> 逻辑工作区同 1920x1080 的 88%
        let (w3, h3) = compute_initial_window_logical_size(Some((3840, 2160)), 2.0, None, None, false);
        assert_eq!((w3, h3), (1690, 950));

        // 1366x768 小屏笔记本 -> 适配不越界
        let (w4, h4) = compute_initial_window_logical_size(Some((1366, 768)), 1.0, None, None, false);
        assert!(w4 <= 1366 && h4 <= 768 && w4 >= 1100 && h4 >= 640);

        // Fullscreen -> 原生逻辑尺寸
        let (wf, hf) = compute_initial_window_logical_size(Some((2560, 1440)), 1.0, None, None, true);
        assert_eq!((wf, hf), (2560, 1440));

        // 显式 --width / --height 覆盖
        let (we, he) = compute_initial_window_logical_size(
            Some((2560, 1440)),
            1.0,
            Some(1280),
            Some(720),
            false,
        );
        assert_eq!((we, he), (1280, 720));

        // 无显示器回退
        let (wn, hn) = compute_initial_window_logical_size(None, 1.0, None, None, false);
        assert_eq!((wn, hn), (1440, 900));
    }
}
