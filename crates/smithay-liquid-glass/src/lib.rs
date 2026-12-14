pub mod element;
pub mod glass_renderer;
pub mod mip_pyramid;
pub mod pipeline_cache;
pub mod protocol;
pub mod runtime_config;
pub mod types;
pub mod wave_renderer;

pub use element::{expanded_glass_damage, LiquidGlassBatchElement, PhysicalRect};
pub use glass_renderer::{GlassRendererConfig, GlassRendererError, LiquidGlassRenderer};
pub use mip_pyramid::{
    propagate_mip_dirty_rect, BackdropMipPyramid, MipPyramidError, StagedMipPyramidResize,
};
pub use pipeline_cache::VulkanPipelineCache;
pub use protocol::{GlassSurfaceState, PendingGlassPanel, MAX_PENDING_GLASS_PANELS};
pub use runtime_config::{
    is_dir_writable_or_creatable, DmaBufMode, FontLoadMode, GlassRuntimeConfig,
    HardwareCapabilities, MipScale, PerformanceProfile, PresentModePreference,
    ResolvedRuntimeConfig, DEFAULT_GPU_FULL_MIP_DAMAGE_THRESHOLD,
    DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD,
};
pub use types::{
    GlassDroplet, GlassId, GlassInstance, GlassMaterial, GlassMorphBlob, GlassStyle,
    SweepWaveParams, SWEEP_FLAG_CAPTURE_PREV, SWEEP_FLAG_DISSOLVE_PREV, SWEEP_FLAG_LIGHT_SURFACE,
    SWEEP_FLAG_PARTICLES, SWEEP_PALETTE_MASK, SWEEP_PALETTE_SHIFT,
};
pub use wave_renderer::WaveSweepRenderer;

/// 将 `include_bytes!("...spv")` 读入的字节切片安全转换为 4 字节对齐的 SPIR-V `Vec<u32>`，
/// 避免直接强制类型转换导致的对齐未定义行为。
pub fn bytes_to_spv_words(bytes: &[u8]) -> Result<Vec<u32>, &'static str> {
    if !bytes.len().is_multiple_of(4) {
        return Err("SPIR-V byte length must be a multiple of 4");
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect())
}

/// 构建期通过 `build.rs`（glslc / glslangValidator）编译并内嵌的 Vulkan 1.3 SPIR-V 着色器字节码。
#[derive(Debug, Clone)]
pub struct BuiltinShaders {
    pub downsample_13tap_comp: Vec<u32>,
    pub liquid_glass_vert: Vec<u32>,
    pub liquid_glass_frag: Vec<u32>,
    pub wave_sweep_vert: Vec<u32>,
    pub wave_sweep_frag: Vec<u32>,
    pub wave_particles_vert: Vec<u32>,
    pub wave_particles_frag: Vec<u32>,
}

/// 返回内嵌的 SPIR-V 字节码（需在构建环境具备 `glslc` 或 `glslangValidator`）。
pub fn builtin_shaders() -> Option<BuiltinShaders> {
    #[cfg(has_compiled_spv)]
    {
        const COMP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/downsample13tap.comp.spv"));
        const VERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/liquid_glass.vert.spv"));
        const FRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/liquid_glass.frag.spv"));
        const WVERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/wave_sweep.vert.spv"));
        const WFRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/wave_sweep.frag.spv"));
        const PVERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/wave_particles.vert.spv"));
        const PFRAG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/spv/wave_particles.frag.spv"));
        Some(BuiltinShaders {
            downsample_13tap_comp: bytes_to_spv_words(COMP).expect("valid compute SPIR-V"),
            liquid_glass_vert: bytes_to_spv_words(VERT).expect("valid vertex SPIR-V"),
            liquid_glass_frag: bytes_to_spv_words(FRAG).expect("valid fragment SPIR-V"),
            wave_sweep_vert: bytes_to_spv_words(WVERT).expect("valid wave vert SPIR-V"),
            wave_sweep_frag: bytes_to_spv_words(WFRAG).expect("valid wave frag SPIR-V"),
            wave_particles_vert: bytes_to_spv_words(PVERT).expect("valid wave particles vert SPIR-V"),
            wave_particles_frag: bytes_to_spv_words(PFRAG).expect("valid wave particles frag SPIR-V"),
        })
    }
    #[cfg(not(has_compiled_spv))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk;

    #[test]
    fn glass_instance_matches_std430_256_bytes() {
        assert_eq!(std::mem::size_of::<GlassInstance>(), 256);
        assert_eq!(std::mem::align_of::<GlassInstance>(), 4);
    }

    #[test]
    fn expanded_damage_covers_droplets_blobs_and_shadow_bleed() {
        let mut style = GlassStyle {
            refraction_px: 18.0,
            shadow_bleed_px: 28.0,
            ..Default::default()
        };
        style.droplets[0] = GlassDroplet {
            dx: 240.0,
            dy: 0.0,
            radius: 24.0,
            melt_k: 12.0,
        };
        let inst = GlassInstance::from_rect_and_style([100.0, 200.0, 400.0, 120.0], style);
        let dmg = expanded_glass_damage(&inst);
        assert_eq!(dmg.x, 68);
        assert!(dmg.x + dmg.width >= 602);
    }

    #[test]
    fn surface_state_double_buffers_v3_optics_and_sweep_atomically() {
        let state = GlassSurfaceState::default();
        state.push_pending(PendingGlassPanel {
            x: 10.0,
            y: 20.0,
            width: 200.0,
            height: 80.0,
            style: GlassStyle::default(),
        });
        state.add_last_pending_droplet(GlassDroplet {
            dx: 120.0,
            dy: 0.0,
            radius: 20.0,
            melt_k: 10.0,
        });
        state.set_pending_sweep(SweepWaveParams {
            active: true,
            progress: 0.45,
            ..Default::default()
        });

        let mut before = Vec::new();
        assert_eq!(state.collect_instances(0.0, 0.0, 2.0, &mut before), 0);
        assert!(before.is_empty());
        assert!(!state.committed_sweep(0.0, 0.0, 2.0).active);

        state.commit();
        let mut after = Vec::new();
        assert_eq!(state.collect_instances(5.0, 10.0, 2.0, &mut after), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].drops[0], [240.0, 0.0, 40.0, 20.0]);
        assert!(state.committed_sweep(5.0, 10.0, 2.0).active);
    }

    #[test]
    fn runtime_config_adapts_across_dgpu_arm_tbdr_vm_and_live_iso() {
        let cfg = GlassRuntimeConfig::default();
        let ext_1080 = vk::Extent2D { width: 1920, height: 1080 };
        let ext_4k = vk::Extent2D { width: 3840, height: 2160 };

        // 1. x86/ARM Discrete GPU -> Ultra, 3 frames in flight, Full Mip at 1080p, Half at 4K, DMA-BUF on
        let dgpu = HardwareCapabilities {
            arch: "x86_64",
            device_name: "AMD Radeon RX 7900".into(),
            device_type: vk::PhysicalDeviceType::DISCRETE_GPU,
            vendor_id: 0x1002,
            device_id: 0x744C,
            pipeline_cache_uuid: [0xAB; 16],
            is_arm_tbdr: false,
            is_software_or_vm: false,
            has_dmabuf: true,
            has_drm_modifiers: true,
            is_live_readonly_home: false,
        };
        let r_dgpu = cfg.resolve(&dgpu, ext_1080);
        assert_eq!(r_dgpu.effective_profile, PerformanceProfile::Ultra);
        assert_eq!(r_dgpu.frames_in_flight, 3);
        assert!(!r_dgpu.use_half_mip);
        assert!(r_dgpu.use_dmabuf);
        assert!(r_dgpu.use_sharp_bicubic);
        assert_eq!(r_dgpu.text_cache_mb, 64);
        assert!((r_dgpu.partial_damage_threshold - DEFAULT_GPU_FULL_MIP_DAMAGE_THRESHOLD).abs() < 1e-6);
        let r_dgpu_4k = cfg.resolve(&dgpu, ext_4k);
        assert!(r_dgpu_4k.use_half_mip);
        assert!((r_dgpu_4k.partial_damage_threshold - DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD).abs() < 1e-6);

        // 2. ARM64 TBDR (Mali / Apple Silicon) -> Balanced, 2 frames, Half Mip, TBDR DONT_CARE, bilinear fast path
        let arm = HardwareCapabilities {
            arch: "aarch64",
            device_name: "Mali-G610".into(),
            device_type: vk::PhysicalDeviceType::INTEGRATED_GPU,
            vendor_id: 0x13B5,
            device_id: 0xA867,
            pipeline_cache_uuid: [0x11; 16],
            is_arm_tbdr: true,
            is_software_or_vm: false,
            has_dmabuf: true,
            has_drm_modifiers: true,
            is_live_readonly_home: false,
        };
        let r_arm = cfg.resolve(&arm, ext_1080);
        assert_eq!(r_arm.effective_profile, PerformanceProfile::Balanced);
        assert_eq!(r_arm.frames_in_flight, 2);
        assert!(r_arm.use_half_mip);
        assert!(r_arm.prefer_tbdr_dont_care);
        assert!(!r_arm.use_sharp_bicubic);
        assert!((r_arm.partial_damage_threshold - DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD).abs() < 1e-6);
        assert!(arm.pipeline_cache_filename().starts_with("lg_aarch64_13b5_"));

        // 3. VM / Software Vulkan (llvmpipe) -> Software, Half Mip, wl_shm forced, 48MB CPU text cache
        let vm = HardwareCapabilities {
            arch: "x86_64",
            device_name: "llvmpipe (LLVM 20.1.2)".into(),
            device_type: vk::PhysicalDeviceType::CPU,
            vendor_id: 0x10005,
            device_id: 0,
            pipeline_cache_uuid: [0x22; 16],
            is_arm_tbdr: false,
            is_software_or_vm: true,
            has_dmabuf: false,
            has_drm_modifiers: false,
            is_live_readonly_home: false,
        };
        let r_vm = cfg.resolve(&vm, ext_1080);
        assert_eq!(r_vm.effective_profile, PerformanceProfile::Software);
        assert!(r_vm.use_half_mip);
        assert!(!r_vm.use_dmabuf);
        assert!(r_vm.use_sharp_bicubic);
        assert_eq!(r_vm.text_cache_mb, 48);
        assert!((r_vm.partial_damage_threshold - DEFAULT_GPU_PARTIAL_DAMAGE_THRESHOLD).abs() < 1e-6);

        // 4. Read-only Live ISO -> Live profile with safe tmpfs cache fallback, 24MB RAM cap & low-power bilinear
        let live = HardwareCapabilities {
            is_live_readonly_home: true,
            ..dgpu
        };
        let r_live = cfg.resolve(&live, ext_1080);
        assert_eq!(r_live.effective_profile, PerformanceProfile::Live);
        assert_eq!(r_live.text_cache_mb, 24);
        assert!(!r_live.use_sharp_bicubic);
    }

    #[test]
    fn partial_mip_causal_cone_stays_within_bounds_and_covers_halo() {
        // 1440x900 mip 0 中间一个 200x100 滑块脏区 -> 传至 720x450 mip 1
        let (x0, y0, x1, y1) = propagate_mip_dirty_rect(400, 300, 600, 400, 720, 450);
        assert_eq!((x0, y0, x1, y1), (197, 147, 303, 203));
        // 紧贴左上边界 (0, 0) 不下溢
        let (bx0, by0, bx1, by1) = propagate_mip_dirty_rect(0, 0, 10, 10, 720, 450);
        assert_eq!((bx0, by0, bx1, by1), (0, 0, 8, 8));
        // 紧贴右下边界不越界
        let (ex0, ey0, ex1, ey1) = propagate_mip_dirty_rect(1430, 890, 1440, 900, 720, 450);
        assert_eq!((ex0, ey0, ex1, ey1), (712, 442, 720, 450));
    }

    #[test]
    fn phase3_wave_effects_default_off_and_sweep_flags() {
        let cfg = GlassRuntimeConfig::default();
        assert!(!cfg.wave_effects_enabled, "wave_effects_enabled must default to false");
        let hw = HardwareCapabilities {
            arch: "x86_64",
            device_name: "Test GPU".into(),
            device_type: vk::PhysicalDeviceType::DISCRETE_GPU,
            vendor_id: 0x10DE,
            device_id: 0x2684,
            pipeline_cache_uuid: [0xAB; 16],
            is_arm_tbdr: false,
            is_software_or_vm: false,
            has_dmabuf: true,
            has_drm_modifiers: true,
            is_live_readonly_home: false,
        };
        let resolved = cfg.resolve(&hw, vk::Extent2D { width: 1920, height: 1080 });
        assert!(!resolved.wave_effects_enabled);

        let p = SweepWaveParams::default()
            .with_light_surface(true)
            .with_capture_prev(true)
            .with_dissolve_prev(true)
            .with_particles(true)
            .with_palette_id(3);
        assert!(p.is_light_surface());
        assert!(p.wants_capture_prev());
        assert!(p.wants_dissolve_prev());
        assert!(p.has_particles());
        assert_eq!(p.palette_id(), 3);
        let s = p.sanitized();
        assert_eq!(s.origin_mode, p.origin_mode);

        // 越界 palette_id (15) 消毒后钳制到 5，未知高位被剥离
        let dirty = SweepWaveParams {
            origin_mode: 0xFFFF_FFFF,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(dirty.base_origin_mode(), 5);
        assert_eq!(dirty.palette_id(), 5);
        assert_eq!(dirty.origin_mode & 0xFFFF_0000, 0);
    }
}
