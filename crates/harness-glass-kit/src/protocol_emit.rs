//! 将 `harness-glass-kit` 输出的 `PendingGlassPanel` 与 `SweepWaveParams` 发射至 Wayland `z_glass_surface_v1` v3

use harness_glass_protocol::client::z_glass_surface_v1::ZGlassSurfaceV1;
use harness_glass_protocol::pack_rgba8;
use smithay_liquid_glass::{GlassMaterial, PendingGlassPanel, SweepWaveParams};
use wayland_client::Proxy;

/// 原子编码所有液态玻璃实例与可选全屏色波到 `z_glass_surface_v1`（自动协商协议版本 v1/v2/v3）
pub fn emit_glass_frame(
    gs: &ZGlassSurfaceV1,
    panels: &[PendingGlassPanel],
    sweep: Option<&SweepWaveParams>,
) {
    gs.clear_panels();
    let ver = gs.version();

    for panel in panels {
        let s = panel.style;
        gs.add_panel(
            panel.x as f64,
            panel.y as f64,
            panel.width as f64,
            panel.height as f64,
            s.corner_radius as f64,
            s.blur_lod as f64,
            s.refraction_px as f64,
            s.rim_width_px as f64,
            pack_rgba8(s.tint),
            s.saturation as f64,
            s.luminance_roll_off as f64,
            s.shadow_bleed_px as f64,
            s.shadow_alpha as f64,
        );

        if ver >= 2 {
            let mode = match s.material {
                GlassMaterial::Clear => 0u32,
                GlassMaterial::Tinted => 1u32,
                GlassMaterial::Bezel => 2u32,
            };
            gs.set_last_optics(
                mode,
                s.dispersion as f64,
                s.bevel_ratio as f64,
                s.press_amount as f64,
                s.press_light[0] as f64,
                s.press_light[1] as f64,
                s.press_light[2] as f64,
                s.press_light[3] as f64,
            );
        }

        if ver >= 3 {
            // 四角独立圆角（当四角不一致时发射，或直接全发保证 Accordion Tiles 等精准无误）
            let r0 = s.corner_radii[0];
            if (s.corner_radii[1] - r0).abs() > 0.01
                || (s.corner_radii[2] - r0).abs() > 0.01
                || (s.corner_radii[3] - r0).abs() > 0.01
                || (r0 - s.corner_radius).abs() > 0.01
            {
                gs.set_last_corners(
                    s.corner_radii[0] as f64,
                    s.corner_radii[1] as f64,
                    s.corner_radii[2] as f64,
                    s.corner_radii[3] as f64,
                );
            }

            gs.set_last_lens(
                s.blur_edge as f64,
                s.magnification as f64,
                s.frost_amount as f64,
                s.inner_shading as f64,
                s.rim_intensity as f64,
                s.caustic_strength as f64,
                pack_rgba8(s.outline_rgba),
                s.outline_width_px as f64,
            );

            if s.blob.melt_k > 0.0 && s.blob.width > 0.0 && s.blob.height > 0.0 {
                gs.set_last_blob(
                    s.blob.dx as f64,
                    s.blob.dy as f64,
                    s.blob.width as f64,
                    s.blob.height as f64,
                    s.blob.radius as f64,
                    s.blob.melt_k as f64,
                    s.blob.neck_x as f64,
                    s.blob.neck_width as f64,
                );
            }

            for d in &s.droplets {
                if d.radius > 0.0 {
                    gs.add_last_droplet(
                        d.dx as f64,
                        d.dy as f64,
                        d.radius as f64,
                        d.melt_k as f64,
                    );
                }
            }

            if (s.stretch[0] - 1.0).abs() > 0.002
                || (s.stretch[1] - 1.0).abs() > 0.002
                || s.glow_amount > 0.002
            {
                gs.set_last_motion(
                    s.stretch[0] as f64,
                    s.stretch[1] as f64,
                    s.glow_amount as f64,
                );
            }
        }

        if ver >= 4 && s.inner_depth > 0.001 {
            gs.set_last_inner_depth(s.inner_depth.clamp(0.0, 0.95) as f64);
        }
    }

    if ver >= 3 {
        if let Some(sw) = sweep.filter(|sw| sw.active) {
            gs.set_sweep_wave(
                1,
                sw.origin_mode,
                sw.origin_px[0] as f64,
                sw.origin_px[1] as f64,
                sw.progress as f64,
                sw.lean as f64,
                pack_rgba8(sw.colors[0]),
                pack_rgba8(sw.colors[1]),
                pack_rgba8(sw.colors[2]),
                pack_rgba8(sw.colors[3]),
            );
        }
    }
}

/// Wayland 客户端像素提交传输方式（自动在真机 DMA-BUF 与虚拟环境 `wl_shm` 间协商）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferTransport {
    DmaBufZeroCopy,
    WlShmPooled,
}

/// 标准 DRM ARGB8888 FourCC（与合成器 `dmabuf::DRM_FORMAT_ARGB8888` 1:1 对齐）
pub const CLIENT_DRM_FORMAT_ARGB8888: u32 =
    (b'A' as u32) | ((b'R' as u32) << 8) | ((b'2' as u32) << 16) | ((b'4' as u32) << 24);
pub const CLIENT_DRM_MOD_LINEAR: u64 = 0;

/// 客户端侧 `zwp_linux_dmabuf_v1` 能力协商状态机（供任何基于 `harness-glass-kit` 的 Wayland 客户端复用）
#[derive(Debug, Clone, Default)]
pub struct DmaBufClientCapabilities {
    pub global_name: Option<u32>,
    pub global_version: u32,
    pub advertised_formats: Vec<(u32, u64)>,
}

impl DmaBufClientCapabilities {
    /// 在 `wl_registry::Event::Global` 中调用，记录合成器是否广播了 `zwp_linux_dmabuf_v1`
    pub fn observe_registry_global(&mut self, name: u32, interface: &str, version: u32) -> bool {
        if interface == "zwp_linux_dmabuf_v1" {
            self.global_name = Some(name);
            self.global_version = version;
            true
        } else {
            false
        }
    }

    pub fn record_format_modifier(&mut self, fourcc: u32, modifier: u64) {
        if !self.advertised_formats.contains(&(fourcc, modifier)) {
            self.advertised_formats.push((fourcc, modifier));
        }
    }

    pub fn supports_argb8888_linear(&self) -> bool {
        self.global_name.is_some()
            && (self.advertised_formats.is_empty()
                || self
                    .advertised_formats
                    .contains(&(CLIENT_DRM_FORMAT_ARGB8888, CLIENT_DRM_MOD_LINEAR)))
    }

    /// 结合环境变量 `LIQUID_GLASS_DMABUF` 与合成器广播能力，协商最终像素传输路径
    pub fn negotiate_transport(&self, mode: smithay_liquid_glass::DmaBufMode) -> BufferTransport {
        match mode {
            smithay_liquid_glass::DmaBufMode::ForceShm => BufferTransport::WlShmPooled,
            smithay_liquid_glass::DmaBufMode::ForceOn | smithay_liquid_glass::DmaBufMode::Auto => {
                if self.supports_argb8888_linear() {
                    BufferTransport::DmaBufZeroCopy
                } else {
                    BufferTransport::WlShmPooled
                }
            }
        }
    }
}
