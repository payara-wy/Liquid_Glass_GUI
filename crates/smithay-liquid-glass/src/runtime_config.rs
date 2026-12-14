//! 跨架构（x86_64 / ARM64）与多运行环境（真机 / 虚拟机 / Live 只读镜像）自适应性能配置。
//!
//! 设计原则：**内存换流畅度、视觉体验与零冷启动卡顿优先**，同时提供全套可选项（Rust API / 环境变量 / CLI），
//! 自动识别硬件能力并在受限环境（如只读 Live ISO、软件 Vulkan `llvmpipe`、ARM TBDR 核显）下无缝优雅降级。

use std::path::{Path, PathBuf};

use ash::vk;

/// 性能预设档位（支持 `Auto` 自动硬件探测，也可手动覆盖）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PerformanceProfile {
    /// 自动根据 GPU 类型（独显 / 核显 / ARM TBDR / 虚拟 GPU / 软件 Vulkan）与磁盘可写性选择最优配置
    #[default]
    Auto,
    /// 极致流畅档（独显 / 120–240Hz）：3 帧并行、`MAILBOX`、Full Mip、64MB 文本缓存、持久化 PipelineCache
    Ultra,
    /// 均衡高刷档（核显 / ARM64 Apple Silicon / Mali / Adreno）：2 帧并行、`MAILBOX`→`FIFO`、2K+ 半分辨率 Mip、32MB 文本缓存
    Balanced,
    /// 虚拟环境 / 软件光栅档（QEMU VirGL/Venus / `llvmpipe` / `lavapipe`）：Half Mip（4× 降模糊开销）、48MB CPU 缓存、强制 `wl_shm`
    Software,
    /// Live ISO / 只读根文件系统档：PipelineCache 自动落盘到 `tmpfs`（绝不因只读 FS 报错）、24MB 内存安全上限
    Live,
}

impl PerformanceProfile {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ultra" | "max" | "high" => Self::Ultra,
            "balanced" | "default" | "arm" | "igpu" => Self::Balanced,
            "software" | "vm" | "virtual" | "llvmpipe" | "low" => Self::Software,
            "live" | "iso" | "ro" | "readonly" => Self::Live,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ultra => "ultra",
            Self::Balanced => "balanced",
            Self::Software => "software",
            Self::Live => "live",
        }
    }
}

/// Pass 2 13-Tap Compute Mip 金字塔基础分辨率缩放策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MipScale {
    /// 自动：4K / ARM TBDR / 虚拟 GPU / 软件 Vulkan 使用 Half（视觉无损且降 75% 模糊带宽），1080p 真机独显使用 Full
    #[default]
    Auto,
    /// 全分辨率 mip 0（最高锐度，适合真机独显 / 1080p–1440p）
    Full,
    /// 半分辨率 mip 0（模糊本身为低通滤波，人眼无损，显存带宽与模糊耗时直降 ~75%）
    Half,
}

impl MipScale {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" | "1" | "1.0" => Self::Full,
            "half" | "0.5" | "fast" => Self::Half,
            _ => Self::Auto,
        }
    }
}

/// Swapchain 呈现模式偏好
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentModePreference {
    /// 自动：优先 `MAILBOX`（低延迟无撕裂三缓冲），不支持时回退 `FIFO_RELAXED` → `FIFO`
    #[default]
    Auto,
    Mailbox,
    FifoRelaxed,
    Fifo,
}

impl PresentModePreference {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mailbox" | "triple" => Self::Mailbox,
            "fifo-relaxed" | "relaxed" => Self::FifoRelaxed,
            "fifo" | "vsync" => Self::Fifo,
            _ => Self::Auto,
        }
    }

    /// 根据当前设备支持的 PresentMode 列表选出最优模式
    pub fn pick(self, available: &[vk::PresentModeKHR]) -> vk::PresentModeKHR {
        let has = |m: vk::PresentModeKHR| available.contains(&m);
        match self {
            Self::Auto | Self::Mailbox => {
                if has(vk::PresentModeKHR::MAILBOX) {
                    vk::PresentModeKHR::MAILBOX
                } else if has(vk::PresentModeKHR::FIFO_RELAXED) {
                    vk::PresentModeKHR::FIFO_RELAXED
                } else {
                    vk::PresentModeKHR::FIFO
                }
            }
            Self::FifoRelaxed => {
                if has(vk::PresentModeKHR::FIFO_RELAXED) {
                    vk::PresentModeKHR::FIFO_RELAXED
                } else {
                    vk::PresentModeKHR::FIFO
                }
            }
            Self::Fifo => vk::PresentModeKHR::FIFO,
        }
    }
}

/// Wayland 客户端缓冲区传输模式（DMA-BUF 零拷贝 vs `wl_shm` 缓冲池）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DmaBufMode {
    /// 自动：检测到 `VK_EXT_external_memory_dma_buf` + `VK_KHR_external_memory_fd` 时启用零拷贝，否则自动无缝回退 `wl_shm`
    #[default]
    Auto,
    ForceOn,
    ForceShm,
}

impl DmaBufMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "on" | "force" | "dmabuf" | "true" => Self::ForceOn,
            "off" | "shm" | "false" => Self::ForceShm,
            _ => Self::Auto,
        }
    }
}

/// 字体加载模式（控制冷启动扫描开销）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontLoadMode {
    /// 极速冷启动：直载 SF Pro 核心字重，跳过全系统 200+ 字体扫描（遇非拉丁/CJK 字符时按需懒加载系统回退字体）
    #[default]
    SfProFast,
    /// 启动即加载 SF Pro + 全部系统字体（适合冷启动即包含大量 CJK/多语种的场景）
    SfProWithSystemFallback,
}

impl FontLoadMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "full" | "all" | "fallback" => Self::SfProWithSystemFallback,
            _ => Self::SfProFast,
        }
    }
}

/// 运行期硬件与操作系统环境探测快照（兼容 ARM64 / x86_64 / 真机 / VM / Live ISO）
#[derive(Debug, Clone)]
pub struct HardwareCapabilities {
    pub arch: &'static str,
    pub device_name: String,
    pub device_type: vk::PhysicalDeviceType,
    pub vendor_id: u32,
    pub device_id: u32,
    pub pipeline_cache_uuid: [u8; 16],
    pub is_arm_tbdr: bool,
    pub is_software_or_vm: bool,
    pub has_dmabuf: bool,
    pub has_drm_modifiers: bool,
    pub is_live_readonly_home: bool,
}

impl HardwareCapabilities {
    /// 基于 Vulkan 物理设备属性、扩展列表与磁盘可写性完成一次性能力探测
    pub fn detect(
        props: &vk::PhysicalDeviceProperties,
        has_dmabuf: bool,
        has_drm_modifiers: bool,
        preferred_cache_dir: Option<&Path>,
    ) -> Self {
        let device_name = unsafe {
            std::ffi::CStr::from_ptr(props.device_name.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        let low = device_name.to_ascii_lowercase();
        let arch = std::env::consts::ARCH;

        // ARM Mali (0x13B5), Qualcomm Adreno (0x5143), Broadcom VideoCore (0x14E4),
        // Apple Silicon (0x106B), Imagination PowerVR (0x1010) 均为 Tile-Based Deferred Renderer
        let is_tbdr_vendor = matches!(
            props.vendor_id,
            0x13B5 | 0x5143 | 0x14E4 | 0x106B | 0x1010
        );
        let is_arm_tbdr = is_tbdr_vendor
            || (arch == "aarch64" && props.device_type == vk::PhysicalDeviceType::INTEGRATED_GPU);

        let is_software_or_vm = matches!(
            props.device_type,
            vk::PhysicalDeviceType::CPU | vk::PhysicalDeviceType::VIRTUAL_GPU
        ) || low.contains("llvmpipe")
            || low.contains("lavapipe")
            || low.contains("swiftshader")
            || low.contains("virgl")
            || low.contains("venus")
            || low.contains("vmware")
            || low.contains("svga");

        let is_live_readonly_home = !is_dir_writable_or_creatable(
            preferred_cache_dir
                .map(PathBuf::from)
                .unwrap_or_else(default_persistent_cache_dir)
                .as_path(),
        );

        Self {
            arch,
            device_name,
            device_type: props.device_type,
            vendor_id: props.vendor_id,
            device_id: props.device_id,
            pipeline_cache_uuid: props.pipeline_cache_uuid,
            is_arm_tbdr,
            is_software_or_vm,
            has_dmabuf,
            has_drm_modifiers,
            is_live_readonly_home,
        }
    }

    /// 为当前 `(arch, vendor, device, pipelineCacheUUID)` 生成跨平台、防冲突的管线缓存文件名
    pub fn pipeline_cache_filename(&self) -> String {
        let mut uuid_hex = String::with_capacity(32);
        for b in &self.pipeline_cache_uuid {
            use std::fmt::Write as _;
            let _ = write!(&mut uuid_hex, "{b:02x}");
        }
        format!(
            "lg_{}_{:04x}_{:04x}_{}.vkcache",
            self.arch, self.vendor_id, self.device_id, uuid_hex
        )
    }
}

/// 默认 Half-Mip GPU 局部脏区上传 + Tile-Scoped 13-Tap Compute Mip 切换阈值
/// （经 1%–100% 压测标定：Half-Mip 在 65% 仍保持 1.06× 加速、75% 处因果锥扩张达 1.01× 拐点，故定为 65%）
pub const DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD: f32 = 0.65;

/// Full-Mip 模式下 GPU 局部脏区切换阈值（经 1%–100% 压测标定：65% 达 1.22×、75% 仍达 1.13×，故放宽至 70%）
pub const DEFAULT_GPU_FULL_MIP_DAMAGE_THRESHOLD: f32 = 0.70;

/// 用户可配置的液态玻璃运行时性能选项（所有字段均有最优默认值并可从环境变量/CLI 覆盖）
#[derive(Debug, Clone)]
pub struct GlassRuntimeConfig {
    pub profile: PerformanceProfile,
    /// `None` 表示按 Profile 自动选择（1 / 2 / 3）
    pub frames_in_flight: Option<usize>,
    pub present_mode: PresentModePreference,
    pub mip_scale: MipScale,
    /// 启用脏区子矩形纹理上传 + 局部 13-Tap Compute Mip（单个控件交互降 85–95% 模糊负载）
    pub partial_damage_mip: bool,
    /// 局部更新切换阈值（脏区面积占全屏比例 `< threshold` 走局部子矩形更新，否则切全屏连续上传）
    pub partial_damage_threshold: Option<f32>,
    /// 启用 `VkPipelineCache` 持久化加速冷启动（Live 只读环境自动回退 tmpfs）
    pub enable_pipeline_cache: bool,
    /// 自定义缓存目录（`None` 时按 `$XDG_CACHE_HOME/liquid-glass` → `/tmp/liquid-glass-cache` 自动降级）
    pub cache_dir: Option<PathBuf>,
    /// 文本光栅化 LRU 缓存内存预算（MB，`None` 按档位自动选 24–64MB）
    pub text_cache_mb: Option<usize>,
    /// 是否在启动期预热常用 SF Pro 字形进 `SwashCache`
    pub prewarm_glyphs: bool,
    pub font_mode: FontLoadMode,
    pub dmabuf_mode: DmaBufMode,
    /// 启用保留静态图层缓存（静态底图与动态交互层分离）
    pub retained_layer_cache: bool,
    /// 清澈透镜 5-tap Catmull-Rom 锐化采样开关（`None` = 自动：桌面/均衡/软件默认开启，ARM TBDR 核显与 Live 低功耗档回退单次双线性以省带宽）
    pub sharp_bicubic: Option<bool>,
    /// 全屏液态色波/波浪翻面附加动画总开关（默认 `false` 关闭，按需由 CLI / 环境变量 / UI 开关启用）
    pub wave_effects_enabled: bool,
}

impl Default for GlassRuntimeConfig {
    fn default() -> Self {
        Self {
            profile: PerformanceProfile::Auto,
            frames_in_flight: None,
            present_mode: PresentModePreference::Auto,
            mip_scale: MipScale::Auto,
            partial_damage_mip: true,
            partial_damage_threshold: None,
            enable_pipeline_cache: true,
            cache_dir: None,
            text_cache_mb: None,
            prewarm_glyphs: true,
            font_mode: FontLoadMode::SfProFast,
            dmabuf_mode: DmaBufMode::Auto,
            retained_layer_cache: true,
            sharp_bicubic: None,
            wave_effects_enabled: false,
        }
    }
}

impl GlassRuntimeConfig {
    /// 从环境变量读取覆盖项（适合系统服务、Live ISO 启动脚本、容器与桌面会话配置）
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(v) = std::env::var("LIQUID_GLASS_PROFILE") {
            cfg.profile = PerformanceProfile::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_FRAMES") {
            if let Ok(n) = v.trim().parse::<usize>() {
                cfg.frames_in_flight = Some(n.clamp(1, 3));
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_PRESENT_MODE") {
            cfg.present_mode = PresentModePreference::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_MIP_SCALE") {
            cfg.mip_scale = MipScale::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_PARTIAL_MIP") {
            cfg.partial_damage_mip = !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_DAMAGE_THRESHOLD") {
            if let Ok(th) = v.trim().parse::<f32>() {
                cfg.partial_damage_threshold = Some(th.clamp(0.0, 1.05));
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_PIPELINE_CACHE") {
            cfg.enable_pipeline_cache = !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_CACHE_DIR") {
            if !v.trim().is_empty() {
                cfg.cache_dir = Some(PathBuf::from(v));
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_TEXT_CACHE_MB") {
            if let Ok(mb) = v.trim().parse::<usize>() {
                cfg.text_cache_mb = Some(mb.clamp(4, 256));
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_PREWARM_GLYPHS") {
            cfg.prewarm_glyphs = !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_FONT_MODE") {
            cfg.font_mode = FontLoadMode::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_DMABUF") {
            cfg.dmabuf_mode = DmaBufMode::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_RETAINED_CACHE") {
            cfg.retained_layer_cache = !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_SHARP_BICUBIC") {
            match v.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" => cfg.sharp_bicubic = Some(false),
                "1" | "true" | "on" => cfg.sharp_bicubic = Some(true),
                _ => cfg.sharp_bicubic = None,
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_WAVE_EFFECTS") {
            cfg.wave_effects_enabled = matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            );
        }
        cfg
    }

    /// 结合探测到的硬件与输出分辨率，解析出最终生效的确定性执行参数
    pub fn resolve(&self, hw: &HardwareCapabilities, extent: vk::Extent2D) -> ResolvedRuntimeConfig {
        let effective_profile = match self.profile {
            PerformanceProfile::Auto => {
                if hw.is_software_or_vm {
                    PerformanceProfile::Software
                } else if hw.is_live_readonly_home {
                    PerformanceProfile::Live
                } else if hw.device_type == vk::PhysicalDeviceType::DISCRETE_GPU && !hw.is_arm_tbdr {
                    PerformanceProfile::Ultra
                } else {
                    PerformanceProfile::Balanced
                }
            }
            explicit => explicit,
        };

        let default_frames = match effective_profile {
            PerformanceProfile::Ultra => 3,
            PerformanceProfile::Balanced | PerformanceProfile::Live => 2,
            PerformanceProfile::Software => 1,
            PerformanceProfile::Auto => 2,
        };
        let frames_in_flight = self.frames_in_flight.unwrap_or(default_frames).clamp(1, 3);

        let is_high_res = extent.width >= 2560 || extent.height >= 1440;
        let use_half_mip = match self.mip_scale {
            MipScale::Full => false,
            MipScale::Half => true,
            MipScale::Auto => match effective_profile {
                PerformanceProfile::Software => true,
                PerformanceProfile::Balanced | PerformanceProfile::Live => {
                    is_high_res || hw.is_arm_tbdr
                }
                PerformanceProfile::Ultra | PerformanceProfile::Auto => is_high_res,
            },
        };

        let present_mode = match self.present_mode {
            PresentModePreference::Auto => match effective_profile {
                PerformanceProfile::Software => PresentModePreference::Fifo,
                _ => PresentModePreference::Mailbox,
            },
            explicit => explicit,
        };

        let default_text_mb = match effective_profile {
            PerformanceProfile::Ultra => 64,
            PerformanceProfile::Software => 48,
            PerformanceProfile::Balanced | PerformanceProfile::Auto => 32,
            PerformanceProfile::Live => 24,
        };
        let text_cache_mb = self.text_cache_mb.unwrap_or(default_text_mb);

        let use_dmabuf = match self.dmabuf_mode {
            DmaBufMode::ForceOn => hw.has_dmabuf,
            DmaBufMode::ForceShm => false,
            DmaBufMode::Auto => {
                hw.has_dmabuf
                    && !hw.is_software_or_vm
                    && effective_profile != PerformanceProfile::Software
            }
        };

        let pipeline_cache_file = if self.enable_pipeline_cache {
            resolve_writable_cache_dir(self.cache_dir.as_deref(), effective_profile == PerformanceProfile::Live)
                .map(|dir| dir.join(hw.pipeline_cache_filename()))
        } else {
            None
        };

        let default_threshold = if use_half_mip {
            DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD
        } else {
            DEFAULT_GPU_FULL_MIP_DAMAGE_THRESHOLD
        };
        let partial_damage_threshold = self
            .partial_damage_threshold
            .unwrap_or(default_threshold)
            .clamp(0.0, 1.05);

        let use_sharp_bicubic = self.sharp_bicubic.unwrap_or_else(|| {
            !hw.is_arm_tbdr && effective_profile != PerformanceProfile::Live
        });

        ResolvedRuntimeConfig {
            effective_profile,
            frames_in_flight,
            present_mode,
            use_half_mip,
            partial_damage_mip: self.partial_damage_mip,
            partial_damage_threshold,
            pipeline_cache_file,
            text_cache_mb,
            prewarm_glyphs: self.prewarm_glyphs,
            font_mode: self.font_mode,
            use_dmabuf,
            retained_layer_cache: self.retained_layer_cache,
            prefer_tbdr_dont_care: hw.is_arm_tbdr,
            use_sharp_bicubic,
            wave_effects_enabled: self.wave_effects_enabled,
        }
    }
}

/// 经硬件与环境解析后的最终生效运行时参数
#[derive(Debug, Clone)]
pub struct ResolvedRuntimeConfig {
    pub effective_profile: PerformanceProfile,
    pub frames_in_flight: usize,
    pub present_mode: PresentModePreference,
    pub use_half_mip: bool,
    pub partial_damage_mip: bool,
    pub partial_damage_threshold: f32,
    pub pipeline_cache_file: Option<PathBuf>,
    pub text_cache_mb: usize,
    pub prewarm_glyphs: bool,
    pub font_mode: FontLoadMode,
    pub use_dmabuf: bool,
    pub retained_layer_cache: bool,
    pub prefer_tbdr_dont_care: bool,
    pub use_sharp_bicubic: bool,
    pub wave_effects_enabled: bool,
}

#[cfg(unix)]
fn current_euid() -> Option<u32> {
    Some(unsafe { libc::geteuid() })
}

#[cfg(unix)]
fn uid_scoped_tmp_cache_dir() -> PathBuf {
    match current_euid() {
        Some(uid) => PathBuf::from(format!("/tmp/liquid-glass-cache-{uid}")),
        None => PathBuf::from(format!("/tmp/liquid-glass-cache-p{}", std::process::id())),
    }
}

#[cfg(not(unix))]
fn uid_scoped_tmp_cache_dir() -> PathBuf {
    std::env::temp_dir().join("liquid-glass-cache")
}

fn default_persistent_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("liquid-glass");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".cache").join("liquid-glass");
        }
    }
    uid_scoped_tmp_cache_dir()
}

fn tmpfs_fallback_cache_dir() -> PathBuf {
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        if !rt.trim().is_empty() {
            return PathBuf::from(rt).join("liquid-glass-cache");
        }
    }
    uid_scoped_tmp_cache_dir()
}

/// 通过 `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` 打开目录句柄，并在同一 FD 上原子执行
/// `fstat`（校验真实目录与当前 EUID 归属）与可选 `fchmod(fd, 0o700)`，返回固定目录 `OwnedFd` 供调用方
/// 直接使用 `openat` / `fstatat` / `renameat` / `unlinkat`，彻底消除后续路径二次解析 TOCTOU 竞争。
#[cfg(unix)]
pub(crate) fn verify_and_tighten_private_dir(
    dir: &Path,
    tighten_0700: bool,
) -> std::io::Result<std::os::unix::io::OwnedFd> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

    if dir == Path::new("/tmp") || dir == Path::new("/var/tmp") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to use shared /tmp or /var/tmp directly as private directory",
        ));
    }
    let c_path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "directory path contains NUL")
    })?;
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "path is not a directory",
        ));
    }
    let my_uid = unsafe { libc::geteuid() };
    if st.st_uid != my_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("directory '{}' owned by uid {}, expected {my_uid}", dir.display(), st.st_uid),
        ));
    }
    if tighten_0700 && unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

#[cfg(unix)]
pub(crate) fn ensure_and_open_private_dir(
    dir: &Path,
    tighten_0700: bool,
) -> std::io::Result<std::os::unix::io::OwnedFd> {
    use std::os::unix::fs::MetadataExt;

    if dir == Path::new("/tmp") || dir == Path::new("/var/tmp") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to create or use shared /tmp or /var/tmp directly",
        ));
    }
    // 在 create_dir_all 之前先自底向上校验已存在的目标与父级目录：拒绝符号链接或非本 UID 的共享 /tmp 子目录
    let my_uid = unsafe { libc::geteuid() };
    let in_shared_tmp = dir.starts_with("/tmp") || dir.starts_with("/var/tmp");
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p == Path::new("/") || p == Path::new("/tmp") || p == Path::new("/var/tmp") {
            break;
        }
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("refusing symlink or non-directory ancestor '{}'", p.display()),
                ));
            }
            if in_shared_tmp && meta.uid() != my_uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("ancestor '{}' in shared tmp owned by uid {}", p.display(), meta.uid()),
                ));
            }
        }
        cur = p.parent();
    }
    std::fs::create_dir_all(dir)?;
    verify_and_tighten_private_dir(dir, tighten_0700)
}

#[cfg(not(unix))]
pub(crate) fn verify_and_tighten_private_dir(_dir: &Path, _tighten_0700: bool) -> std::io::Result<()> {
    Ok(())
}

/// 探测目录是否可创建且可写入（Live ISO 只读根文件系统上安全返回 `false` 而绝不 panic）；
/// Unix 下全程在已校验并 `fchmod(0o700)` 的目录 `OwnedFd` 上执行 `openat` + `unlinkat`，彻底消除路径 TOCTOU 竞争。
pub fn is_dir_writable_or_creatable(dir: &Path) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_name = format!(".lg_probe_{}_{seq}", std::process::id());

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};

        let tighten = dir.starts_with("/tmp") || dir.starts_with("/var/tmp");
        let Ok(dir_fd) = ensure_and_open_private_dir(dir, tighten) else {
            return false;
        };
        let Ok(c_probe) = CString::new(probe_name) else {
            return false;
        };
        let raw_fd = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                c_probe.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if raw_fd < 0 {
            return false;
        }
        let _probe_file = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        unsafe {
            let _ = libc::unlinkat(dir_fd.as_raw_fd(), c_probe.as_ptr(), 0);
        }
        true
    }

    #[cfg(not(unix))]
    {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let probe = dir.join(probe_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }
}

fn resolve_writable_cache_dir(explicit: Option<&Path>, prefer_tmpfs: bool) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        if is_dir_writable_or_creatable(dir) {
            return Some(dir.to_path_buf());
        }
    }
    if !prefer_tmpfs {
        let persistent = default_persistent_cache_dir();
        if is_dir_writable_or_creatable(&persistent) {
            return Some(persistent);
        }
    }
    let tmp = tmpfs_fallback_cache_dir();
    if is_dir_writable_or_creatable(&tmp) {
        return Some(tmp);
    }
    None
}
