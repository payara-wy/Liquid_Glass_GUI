//! Native Wayland `zwp_linux_dmabuf_v1` → Vulkan 1.3 Zero-Copy External Memory Importer
//!
//! - 在真机 GPU（AMD / Intel / NVIDIA / ARM Mali / Adreno / Broadcom VideoCore / Apple Silicon）上，
//!   通过 `VK_KHR_external_memory_fd` + `VK_EXT_external_memory_dma_buf`（可选 `VK_EXT_image_drm_format_modifier`）
//!   将 Wayland 客户端提交的 DMA-BUF FD 零拷贝导入为 `vk::Image` + `vk::ImageView`，彻底消除 CPU 像素拷贝与 PCIe 上传！
//! - 在虚拟机 / `llvmpipe` / `--dmabuf off` 环境下自动平滑回退到池化 `wl_shm` 零分配路径。
//! - 100% 跨架构可移植（`x86_64` 与 `aarch64` 均使用标准 POSIX `fcntl(F_DUPFD_CLOEXEC)` / `OwnedFd`）。

use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

use ash::vk;
use thiserror::Error;

use crate::vulkan_engine::find_memory_type;

/// 标准 DRM FourCC 格式码（与 `<drm/drm_fourcc.h>` 1:1 对齐，x86_64 / aarch64 通用小端 FourCC）
pub const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');

/// DRM Format Modifiers
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// 合成器通过 `zwp_linux_dmabuf_v1` 向客户端广播的受支持 `(fourcc, modifier)` 组合表
pub const ADVERTISED_DMABUF_FORMATS: &[(u32, u64)] = &[
    (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
    (DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
    (DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
];

#[inline]
pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

/// 将 Linux DRM FourCC 映射为对应的 Vulkan 图像格式
pub const fn drm_fourcc_to_vk_format(drm_format: u32) -> Option<vk::Format> {
    match drm_format {
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => Some(vk::Format::B8G8R8A8_UNORM),
        DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Some(vk::Format::R8G8B8A8_UNORM),
        _ => None,
    }
}

/// Wayland `zwp_linux_buffer_params_v1.add` 收集到的单个 DMA-BUF 内存平面
#[derive(Debug)]
pub struct DmaBufPlane {
    pub fd: OwnedFd,
    pub plane_idx: u32,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

/// 绑定在 Wayland `wl_buffer` 上的零拷贝 DMA-BUF 元数据与文件描述符集合
#[derive(Debug)]
pub struct DmaBufBufferData {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub flags: u32,
    pub planes: Vec<DmaBufPlane>,
}

impl DmaBufBufferData {
    pub fn vk_format(&self) -> Option<vk::Format> {
        drm_fourcc_to_vk_format(self.format)
    }

    pub fn primary_modifier(&self) -> u64 {
        self.planes
            .first()
            .map(|p| p.modifier)
            .unwrap_or(DRM_FORMAT_MOD_INVALID)
    }
}

#[derive(Debug, Error)]
pub enum DmaBufImportError {
    #[error("DMA-BUF extension not enabled on current Vulkan device")]
    UnsupportedDevice,
    #[error("Unsupported DRM FourCC format: 0x{0:08x}")]
    UnsupportedFormat(u32),
    #[error("DMA-BUF buffer has no planes or invalid dimensions ({0}x{1})")]
    InvalidBuffer(u32, u32),
    #[error("Multi-plane DMA-BUF ({0} planes) is not yet supported on non-disjoint single-memory import; falling back to wl_shm")]
    UnsupportedMultiPlane(usize),
    #[error("DMA-BUF plane 0 stride ({stride}) is smaller than row width ({min_stride})")]
    InvalidStride { stride: u32, min_stride: u32 },
    #[error("Imported file descriptor is not a real Linux kernel dma-buf (OPAQUE_FD fallback disabled)")]
    NotKernelDmaBuf,
    #[error("Failed to duplicate DMA-BUF fd: {0}")]
    FdDup(#[from] std::io::Error),
    #[error("No compatible Vulkan memory type for imported DMA-BUF fd")]
    NoCompatibleMemoryType,
    #[error("Vulkan error during DMA-BUF import: {0}")]
    Vk(#[from] vk::Result),
}

/// 成功通过 `VK_EXT_external_memory_dma_buf`（或 `VK_KHR_external_memory_fd` `OPAQUE_FD`）零拷贝导入至 Vulkan 的图像句柄
pub struct ImportedDmaBufImage {
    device: ash::Device,
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub handle_type: vk::ExternalMemoryHandleTypeFlags,
}

impl Drop for ImportedDmaBufImage {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// 局部 RAII 清理守卫：防止 `import_external_fd_with_type` 与 `export_bgra_with_handle_type`
/// 在任一 `?` 提前返回路径（如 `try_clone()` EMFILE、布局越界或映射失败）泄漏 `vk::Image` / `vk::DeviceMemory` / `vk::ImageView`。
struct VkImageMemGuard<'a> {
    device: &'a ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl<'a> VkImageMemGuard<'a> {
    fn new(device: &'a ash::Device) -> Self {
        Self {
            device,
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
        }
    }
}

impl Drop for VkImageMemGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.view != vk::ImageView::null() {
                self.device.destroy_image_view(self.view, None);
            }
            if self.image != vk::Image::null() {
                self.device.destroy_image(self.image, None);
            }
            if self.memory != vk::DeviceMemory::null() {
                self.device.free_memory(self.memory, None);
            }
        }
    }
}

/// Linux 内核 `include/uapi/linux/magic.h` 常量：`DMA_BUF_MAGIC` 与 `TMPFS_MAGIC`
const LINUX_DMA_BUF_MAGIC: i64 = 0x444d_4142;
const LINUX_TMPFS_MAGIC: i64 = 0x0102_1994;

/// 检测 FD 是否为 Linux 内核真实 `dma_buf` 句柄：
/// - 优先通过 `fstatfs(fd)` 校验文件系统魔数：`DMA_BUF_MAGIC` (0x444d4142) 必为真实内核 dma-buf，
///   `TMPFS_MAGIC` (`memfd_create` / `/dev/shm`) 必返回 `false`（彻底防御 `memfd_create("dmabuf", 0)` 伪造绕过！）；
/// - 兜底严格匹配 `/proc/self/fd/<fd>` 目标为 `anon_inode:dmabuf` 或 `dmabuf:` 前缀。
fn is_kernel_dmabuf_fd(fd: &OwnedFd) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(fd.as_raw_fd(), &mut st) } == 0 {
            let ftype = st.f_type as i64;
            if ftype == LINUX_DMA_BUF_MAGIC {
                return true;
            }
            if ftype == LINUX_TMPFS_MAGIC {
                return false;
            }
        }
    }
    let link_path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    match std::fs::read_link(&link_path) {
        Ok(target) => {
            let s = target.to_string_lossy();
            s == "anon_inode:dmabuf" || s.starts_with("dmabuf:")
        }
        Err(_) => false,
    }
}

/// 将 Wayland `zwp_linux_dmabuf_v1` 缓冲区零拷贝导入为可采样的 Vulkan `vk::Image` + `vk::ImageView`（生产默认严格模式）。
///
/// 生产路径仅接受真实内核 `dma-buf` 句柄并走 `VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT`；
/// 非内核 DMA-BUF FD 直接返回 `Err(DmaBufImportError::NotKernelDmaBuf)`，绝不默认回退为 `OPAQUE_FD`
/// 以避免违背 `VUID-VkImportMemoryFdInfoKHR-fd-00668`。
///
/// # Safety
/// - `instance`、`phys_dev` 与 `device` 必须为同一有效 Vulkan 1.3 设备；
/// - 设备必须已启用 `VK_KHR_external_memory_fd` 与 `VK_EXT_external_memory_dma_buf`；
/// - 若 `has_drm_modifiers` 为 `true`，设备必须已启用 `VK_EXT_image_drm_format_modifier`。
pub unsafe fn import_dmabuf_to_vulkan(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    has_drm_modifiers: bool,
    dmabuf: &DmaBufBufferData,
) -> Result<ImportedDmaBufImage, DmaBufImportError> {
    import_dmabuf_to_vulkan_with_options(instance, phys_dev, device, has_drm_modifiers, dmabuf, false)
}

/// 带显式软件测试回退开关的外部内存导入入口：
/// 仅当 `allow_sw_opaque_fd == true` **且** 物理设备确认为 `vk::PhysicalDeviceType::CPU`（如无 `/dev/udmabuf`
/// 容器内的 `llvmpipe`）时，才允许非内核 FD 走 `OPAQUE_FD` 回退；硬件 GPU 上恒定拒绝非内核 DMA-BUF FD。
///
/// # Safety
/// 同 [`import_dmabuf_to_vulkan`]。
pub unsafe fn import_dmabuf_to_vulkan_with_options(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    has_drm_modifiers: bool,
    dmabuf: &DmaBufBufferData,
    allow_sw_opaque_fd: bool,
) -> Result<ImportedDmaBufImage, DmaBufImportError> {
    if dmabuf.width == 0 || dmabuf.height == 0 || dmabuf.planes.is_empty() {
        return Err(DmaBufImportError::InvalidBuffer(dmabuf.width, dmabuf.height));
    }
    if dmabuf.planes.len() != 1 {
        return Err(DmaBufImportError::UnsupportedMultiPlane(dmabuf.planes.len()));
    }
    let first_plane = &dmabuf.planes[0];
    let min_stride = dmabuf
        .width
        .checked_mul(4)
        .ok_or(DmaBufImportError::InvalidBuffer(dmabuf.width, dmabuf.height))?;
    if first_plane.plane_idx != 0 || first_plane.stride < min_stride {
        return Err(DmaBufImportError::InvalidStride {
            stride: first_plane.stride,
            min_stride,
        });
    }
    if dmabuf.vk_format().is_none() {
        return Err(DmaBufImportError::UnsupportedFormat(dmabuf.format));
    }

    if is_kernel_dmabuf_fd(&first_plane.fd) {
        return import_external_fd_with_type(
            instance,
            phys_dev,
            device,
            has_drm_modifiers,
            dmabuf,
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        );
    }

    if allow_sw_opaque_fd {
        let props = instance.get_physical_device_properties(phys_dev);
        if props.device_type == vk::PhysicalDeviceType::CPU {
            return import_external_fd_with_type(
                instance,
                phys_dev,
                device,
                false,
                dmabuf,
                vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD,
            );
        }
    }

    Err(DmaBufImportError::NotKernelDmaBuf)
}

unsafe fn import_external_fd_with_type(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    has_drm_modifiers: bool,
    dmabuf: &DmaBufBufferData,
    handle_type: vk::ExternalMemoryHandleTypeFlags,
) -> Result<ImportedDmaBufImage, DmaBufImportError> {
    if dmabuf.width == 0 || dmabuf.height == 0 || dmabuf.planes.is_empty() {
        return Err(DmaBufImportError::InvalidBuffer(dmabuf.width, dmabuf.height));
    }
    if dmabuf.planes.len() != 1 {
        return Err(DmaBufImportError::UnsupportedMultiPlane(dmabuf.planes.len()));
    }
    let plane0 = &dmabuf.planes[0];
    let min_stride = dmabuf
        .width
        .checked_mul(4)
        .ok_or(DmaBufImportError::InvalidBuffer(dmabuf.width, dmabuf.height))?;
    if plane0.plane_idx != 0 || plane0.stride < min_stride {
        return Err(DmaBufImportError::InvalidStride {
            stride: plane0.stride,
            min_stride,
        });
    }
    let vk_format = dmabuf
        .vk_format()
        .ok_or(DmaBufImportError::UnsupportedFormat(dmabuf.format))?;

    let modifier = dmabuf.primary_modifier();
    let use_explicit_mod = handle_type == vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT
        && has_drm_modifiers
        && modifier != DRM_FORMAT_MOD_INVALID;

    let plane_layouts = [vk::SubresourceLayout {
        offset: plane0.offset as vk::DeviceSize,
        size: 0,
        row_pitch: plane0.stride as vk::DeviceSize,
        array_pitch: 0,
        depth_pitch: 0,
    }];

    let mut ext_img_info = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);

    let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(modifier)
        .plane_layouts(&plane_layouts);

    let mut img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D {
            width: dmabuf.width,
            height: dmabuf.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(if use_explicit_mod {
            vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
        } else {
            vk::ImageTiling::LINEAR
        })
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::PREINITIALIZED)
        .push_next(&mut ext_img_info);

    if use_explicit_mod {
        img_info = img_info.push_next(&mut drm_mod_info);
    }

    let mut guard = VkImageMemGuard::new(device);
    let image = device.create_image(&img_info, None)?;
    guard.image = image;

    // 当未走显式 DRM Modifier 扩展（退化为 LINEAR 图像）时，严格核验客户端平面 offset/stride
    // 与 Vulkan 驱动实际线性布局一致，防止非零偏移或行对齐填充导致错位/越界采样。
    if !use_explicit_mod {
        let driver_layout = device.get_image_subresource_layout(
            image,
            vk::ImageSubresource {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                array_layer: 0,
            },
        );
        if (plane0.offset as u64) != driver_layout.offset
            || (plane0.stride as u64) != driver_layout.row_pitch
        {
            return Err(DmaBufImportError::InvalidStride {
                stride: plane0.stride,
                min_stride: driver_layout.row_pitch.min(u32::MAX as u64) as u32,
            });
        }
    }

    // 复制一份 OwnedFd 供 Vulkan 接管（Vulkan 规范规定 vkAllocateMemory 成功导入 FD 后所有权转移给驱动）
    let dup_fd = dmabuf.planes[0].fd.try_clone()?;
    let mem_reqs = device.get_image_memory_requirements(image);
    let mem_props = instance.get_physical_device_memory_properties(phys_dev);

    // 规范要求：仅非不透明外部句柄（DMA_BUF_EXT）需调用 vkGetMemoryFdPropertiesKHR；OPAQUE_FD 直接使用 mem_reqs
    let type_bits = if handle_type == vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT {
        let ext_mem_fd = ash::khr::external_memory_fd::Device::new(instance, device);
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        ext_mem_fd.get_memory_fd_properties(handle_type, dup_fd.as_raw_fd(), &mut fd_props)?;
        mem_reqs.memory_type_bits & fd_props.memory_type_bits
    } else {
        mem_reqs.memory_type_bits
    };

    let Some(mem_type) = find_memory_type(&mem_props, type_bits, vk::MemoryPropertyFlags::empty())
    else {
        return Err(DmaBufImportError::NoCompatibleMemoryType);
    };

    let raw_fd = dup_fd.into_raw_fd();
    let mut import_info = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(handle_type)
        .fd(raw_fd);
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut import_info)
        .push_next(&mut dedicated_info);

    let memory = match device.allocate_memory(&alloc_info, None) {
        Ok(m) => m,
        Err(err) => {
            // 仅在 allocate_memory 失败时，调用方仍保留 raw_fd 所有权，需安全关闭防泄漏
            drop(OwnedFd::from_raw_fd(raw_fd));
            return Err(DmaBufImportError::Vk(err));
        }
    };
    guard.memory = memory;

    device.bind_image_memory(image, memory, 0)?;

    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    let view = device.create_image_view(&view_info, None)?;
    guard.view = view;
    std::mem::forget(guard);

    Ok(ImportedDmaBufImage {
        device: device.clone(),
        image,
        memory,
        view,
        width: dmabuf.width,
        height: dmabuf.height,
        format: vk_format,
        handle_type,
    })
}

/// 真实 Vulkan 外部内存导出缓冲区（支持真机 `DMA_BUF_EXT` 与无 `/dev/udmabuf` 容器的 `OPAQUE_FD` 共享 `memfd`）
pub struct ExportedVulkanDmaBuf {
    device: ash::Device,
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub offset: u32,
    pub stride: u32,
    pub format: u32,
    pub modifier: u64,
    pub handle_type: vk::ExternalMemoryHandleTypeFlags,
}

impl ExportedVulkanDmaBuf {
    /// 复制出独立 `OwnedFd` 与完整 `DmaBufBufferData`（可直接提交给 `zwp_linux_dmabuf_v1` 或 `import_dmabuf_to_vulkan`）
    pub fn to_dmabuf_data(&self) -> Result<DmaBufBufferData, DmaBufImportError> {
        let dup = self.fd.try_clone()?;
        Ok(DmaBufBufferData {
            width: self.width,
            height: self.height,
            format: self.format,
            flags: 0,
            planes: vec![DmaBufPlane {
                fd: dup,
                plane_idx: 0,
                offset: self.offset,
                stride: self.stride,
                modifier: self.modifier,
            }],
        })
    }
}

impl Drop for ExportedVulkanDmaBuf {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// 在真实 Vulkan 1.3 设备上分配可导出外部内存图像、写入 `bgra_pixels` 并通过 `vkGetMemoryFdKHR` 导出真实 Linux FD。
/// 优先尝试真机 `DMA_BUF_EXT`；若当前容器无 `/dev/udmabuf` 导致 `DMA_BUF_EXT` 分配失败，则自动回退 `OPAQUE_FD` (`memfd`)。
///
/// # Safety
/// - `instance`、`phys_dev` 与 `device` 必须启用 `VK_KHR_external_memory_fd` 与 `VK_EXT_external_memory_dma_buf`；
/// - `bgra_pixels.len()` 必须等于 `width * height * 4`。
pub unsafe fn export_bgra_to_dmabuf(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    width: u32,
    height: u32,
    bgra_pixels: &[u8],
) -> Result<ExportedVulkanDmaBuf, DmaBufImportError> {
    match export_bgra_with_handle_type(
        instance,
        phys_dev,
        device,
        width,
        height,
        bgra_pixels,
        vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
    ) {
        Ok(exp) => Ok(exp),
        Err(_) => export_bgra_with_handle_type(
            instance,
            phys_dev,
            device,
            width,
            height,
            bgra_pixels,
            vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD,
        ),
    }
}

unsafe fn export_bgra_with_handle_type(
    instance: &ash::Instance,
    phys_dev: vk::PhysicalDevice,
    device: &ash::Device,
    width: u32,
    height: u32,
    bgra_pixels: &[u8],
    handle_type: vk::ExternalMemoryHandleTypeFlags,
) -> Result<ExportedVulkanDmaBuf, DmaBufImportError> {
    let expected_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4));
    if width == 0 || height == 0 || expected_bytes != Some(bgra_pixels.len()) {
        return Err(DmaBufImportError::InvalidBuffer(width, height));
    }

    let mut ext_img_info = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
    let img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::B8G8R8A8_UNORM)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::LINEAR)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::PREINITIALIZED)
        .push_next(&mut ext_img_info);

    let mut guard = VkImageMemGuard::new(device);
    let image = device.create_image(&img_info, None)?;
    guard.image = image;

    let layout = device.get_image_subresource_layout(
        image,
        vk::ImageSubresource {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            array_layer: 0,
        },
    );
    let mem_reqs = device.get_image_memory_requirements(image);
    let mem_props = instance.get_physical_device_memory_properties(phys_dev);
    let Some(mem_type) = find_memory_type(
        &mem_props,
        mem_reqs.memory_type_bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    ) else {
        return Err(DmaBufImportError::NoCompatibleMemoryType);
    };

    let mut export_info = vk::ExportMemoryAllocateInfo::default().handle_types(handle_type);
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut export_info)
        .push_next(&mut dedicated_info);
    let memory = device.allocate_memory(&alloc_info, None)?;
    guard.memory = memory;
    device.bind_image_memory(image, memory, 0)?;

    // 写入映射显存前严格校验 SubresourceLayout 步长与内存总边界，避免驱动异常布局导致越界写或 u32 截断
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or(DmaBufImportError::InvalidBuffer(width, height))?;
    let pitch = usize::try_from(layout.row_pitch)
        .map_err(|_| DmaBufImportError::InvalidBuffer(width, height))?;
    let base_off = usize::try_from(layout.offset)
        .map_err(|_| DmaBufImportError::InvalidBuffer(width, height))?;
    let mem_size = usize::try_from(mem_reqs.size)
        .map_err(|_| DmaBufImportError::InvalidBuffer(width, height))?;
    let offset_u32 = u32::try_from(layout.offset)
        .map_err(|_| DmaBufImportError::InvalidBuffer(width, height))?;
    let stride_u32 = u32::try_from(layout.row_pitch)
        .map_err(|_| DmaBufImportError::InvalidBuffer(width, height))?;
    let layout_end = (height as usize)
        .checked_sub(1)
        .and_then(|rows| rows.checked_mul(pitch))
        .and_then(|v| base_off.checked_add(v))
        .and_then(|v| v.checked_add(row_bytes));
    if pitch < row_bytes || layout_end.is_none_or(|end| end > mem_size) {
        return Err(DmaBufImportError::InvalidStride {
            stride: stride_u32,
            min_stride: row_bytes.min(u32::MAX as usize) as u32,
        });
    }

    // 按硬件真实 row_pitch 写入 BGRA8 像素数据
    let ptr = device.map_memory(memory, 0, mem_reqs.size, vk::MemoryMapFlags::empty())? as *mut u8;
    for y in 0..height as usize {
        let src_off = y * row_bytes;
        let dst_off = base_off + y * pitch;
        std::ptr::copy_nonoverlapping(
            bgra_pixels.as_ptr().add(src_off),
            ptr.add(dst_off),
            row_bytes,
        );
    }
    device.unmap_memory(memory);

    let ext_mem_fd = ash::khr::external_memory_fd::Device::new(instance, device);
    let get_fd_info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(handle_type);
    let raw_fd = ext_mem_fd.get_memory_fd(&get_fd_info)?;
    std::mem::forget(guard);

    Ok(ExportedVulkanDmaBuf {
        device: device.clone(),
        image,
        memory,
        fd: OwnedFd::from_raw_fd(raw_fd),
        width,
        height,
        offset: offset_u32,
        stride: stride_u32,
        format: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        handle_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drm_fourcc_mapping_supports_argb_xrgb_abgr_xbgr_and_rejects_unknown() {
        assert_eq!(
            drm_fourcc_to_vk_format(DRM_FORMAT_ARGB8888),
            Some(vk::Format::B8G8R8A8_UNORM)
        );
        assert_eq!(
            drm_fourcc_to_vk_format(DRM_FORMAT_XRGB8888),
            Some(vk::Format::B8G8R8A8_UNORM)
        );
        assert_eq!(
            drm_fourcc_to_vk_format(DRM_FORMAT_ABGR8888),
            Some(vk::Format::R8G8B8A8_UNORM)
        );
        assert_eq!(
            drm_fourcc_to_vk_format(DRM_FORMAT_XBGR8888),
            Some(vk::Format::R8G8B8A8_UNORM)
        );
        assert_eq!(drm_fourcc_to_vk_format(fourcc(b'N', b'V', b'1', b'2')), None);
    }

    #[test]
    fn dmabuf_modifier_table_covers_linear_and_argb8888() {
        assert!(ADVERTISED_DMABUF_FORMATS
            .contains(&(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR)));
        assert!(ADVERTISED_DMABUF_FORMATS
            .contains(&(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)));
    }

    #[test]
    fn dmabuf_import_rejects_multiplane_and_invalid_stride_before_touching_vulkan() {
        use std::fs::File;
        use std::os::fd::OwnedFd;
        use smithay_liquid_glass::{GlassRuntimeConfig, PerformanceProfile};
        use crate::vulkan_engine::{Atmosphere, VulkanGlassEngine};

        let cfg = GlassRuntimeConfig {
            profile: PerformanceProfile::Balanced,
            enable_pipeline_cache: false,
            ..Default::default()
        };
        let engine = unsafe {
            VulkanGlassEngine::new_with_config(64, 64, Atmosphere::GalleryDark, &[], false, &cfg)
        };
        let f0: OwnedFd = File::open("/dev/null").expect("open /dev/null").into();
        let f1: OwnedFd = File::open("/dev/null").expect("open /dev/null").into();

        // 多平面（如 Intel/AMD CCS AUX 平面）必须被安全拒绝，回退 wl_shm
        let multiplane = DmaBufBufferData {
            width: 64,
            height: 64,
            format: DRM_FORMAT_ARGB8888,
            flags: 0,
            planes: vec![
                DmaBufPlane {
                    fd: f0.try_clone().unwrap(),
                    plane_idx: 0,
                    offset: 0,
                    stride: 64 * 4,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                },
                DmaBufPlane {
                    fd: f1,
                    plane_idx: 1,
                    offset: 0,
                    stride: 64,
                    modifier: DRM_FORMAT_MOD_LINEAR,
                },
            ],
        };
        let err = unsafe {
            import_dmabuf_to_vulkan(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                engine.hw_caps.has_drm_modifiers,
                &multiplane,
            )
        }
        .err()
        .expect("multi-plane dmabuf must be rejected cleanly");
        assert!(
            matches!(err, DmaBufImportError::UnsupportedMultiPlane(2)),
            "expected UnsupportedMultiPlane(2), got {err:?}"
        );

        // stride < width * 4 必须被安全拒绝
        let bad_stride = DmaBufBufferData {
            width: 64,
            height: 64,
            format: DRM_FORMAT_ARGB8888,
            flags: 0,
            planes: vec![DmaBufPlane {
                fd: f0,
                plane_idx: 0,
                offset: 0,
                stride: 128, // < 64 * 4 = 256
                modifier: DRM_FORMAT_MOD_LINEAR,
            }],
        };
        let err2 = unsafe {
            import_dmabuf_to_vulkan(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                engine.hw_caps.has_drm_modifiers,
                &bad_stride,
            )
        }
        .err()
        .expect("under-sized stride dmabuf must be rejected cleanly");
        assert!(
            matches!(
                err2,
                DmaBufImportError::InvalidStride {
                    stride: 128,
                    min_stride: 256
                }
            ),
            "expected InvalidStride {{ stride: 128, min_stride: 256 }}, got {err2:?}"
        );
    }

    #[test]
    fn memfd_named_dmabuf_cannot_spoof_kernel_dmabuf_detection() {
        let raw = unsafe { libc::memfd_create(c"dmabuf".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(raw >= 0, "memfd_create failed");
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        assert!(
            !is_kernel_dmabuf_fd(&fd),
            "memfd_create(\"dmabuf\") must NEVER pass is_kernel_dmabuf_fd"
        );
    }

    #[test]
    fn non_kernel_fd_rejected_by_default_without_opaque_fallback() {
        let engine = unsafe {
            crate::vulkan_engine::VulkanGlassEngine::new(
                64,
                64,
                crate::vulkan_engine::Atmosphere::GalleryDark,
                &[],
                false,
            )
        };
        let raw = unsafe { libc::memfd_create(c"not-a-dmabuf".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(raw >= 0, "memfd_create failed");
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let bogus = DmaBufBufferData {
            width: 64,
            height: 64,
            format: DRM_FORMAT_ARGB8888,
            flags: 0,
            planes: vec![DmaBufPlane {
                fd,
                plane_idx: 0,
                offset: 0,
                stride: 256,
                modifier: DRM_FORMAT_MOD_LINEAR,
            }],
        };
        let err = unsafe {
            import_dmabuf_to_vulkan(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                engine.hw_caps.has_drm_modifiers,
                &bogus,
            )
        }
        .err()
        .expect("non-kernel memfd must be rejected by default without OPAQUE_FD fallback");
        assert!(
            matches!(err, DmaBufImportError::NotKernelDmaBuf),
            "expected NotKernelDmaBuf, got {err:?}"
        );
    }
}
