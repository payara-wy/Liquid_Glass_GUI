use std::sync::Mutex;

use crate::types::{
    GlassDroplet, GlassInstance, GlassMaterial, GlassMorphBlob, GlassStyle, SweepWaveParams,
};

#[derive(Debug, Clone, Copy)]
pub struct PendingGlassPanel {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub style: GlassStyle,
}

/// 挂载到 Smithay / Wayland `WlSurface` 的双缓冲状态
/// 实现原生 Wayland 客户端液态玻璃几何、SDF 水滴/融液颈部、全屏色波与 `wl_surface.commit()` 的零帧差原子同步。
#[derive(Debug, Default)]
pub struct GlassSurfaceState {
    inner: Mutex<DoubleBufferedGlass>,
}

#[derive(Debug, Default)]
struct DoubleBufferedGlass {
    pending: Vec<PendingGlassPanel>,
    committed: Vec<PendingGlassPanel>,
    pending_sweep: SweepWaveParams,
    committed_sweep: SweepWaveParams,
    generation: u64,
}

/// 单个 Wayland Surface 允许挂起的最大玻璃面板数上限（防客户端恶意 OOM DoS）
pub const MAX_PENDING_GLASS_PANELS: usize = 512;

impl GlassSurfaceState {
    #[inline]
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, DoubleBufferedGlass> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clear_pending(&self) {
        let mut guard = self.lock_inner();
        guard.pending.clear();
        guard.pending_sweep = SweepWaveParams::default();
    }

    pub fn push_pending(&self, panel: PendingGlassPanel) {
        let mut guard = self.lock_inner();
        if guard.pending.len() < MAX_PENDING_GLASS_PANELS {
            guard.pending.push(panel);
        }
    }

    pub fn set_last_pending_optics(
        &self,
        material: GlassMaterial,
        dispersion: f32,
        bevel_ratio: f32,
        press_amount: f32,
        press_light: [f32; 4],
    ) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.material = material;
            last.style.dispersion = dispersion;
            last.style.bevel_ratio = bevel_ratio;
            last.style.press_amount = press_amount;
            last.style.press_light = press_light;
        }
    }

    pub fn set_last_pending_corners(&self, radii: [f32; 4]) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.corner_radii = radii;
            last.style.corner_radius = radii[0].max(radii[1]).max(radii[2]).max(radii[3]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_last_pending_lens(
        &self,
        blur_edge: f32,
        magnification: f32,
        frost_amount: f32,
        inner_shading: f32,
        rim_intensity: f32,
        caustic_strength: f32,
        outline_rgba: [f32; 4],
        outline_width_px: f32,
    ) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.blur_edge = blur_edge;
            last.style.magnification = magnification;
            last.style.frost_amount = frost_amount;
            last.style.inner_shading = inner_shading;
            last.style.rim_intensity = rim_intensity;
            last.style.caustic_strength = caustic_strength;
            last.style.outline_rgba = outline_rgba;
            last.style.outline_width_px = outline_width_px;
        }
    }

    pub fn set_last_pending_blob(&self, blob: GlassMorphBlob) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.blob = blob;
        }
    }

    pub fn add_last_pending_droplet(&self, droplet: GlassDroplet) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            for slot in &mut last.style.droplets {
                if slot.radius <= 0.0 {
                    *slot = droplet;
                    break;
                }
            }
        }
    }

    pub fn set_last_pending_motion(&self, stretch_x: f32, stretch_y: f32, glow_amount: f32) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.stretch = [stretch_x.max(0.25), stretch_y.max(0.25)];
            last.style.glow_amount = glow_amount.max(0.0);
        }
    }

    pub fn set_last_pending_inner_depth(&self, depth: f32) {
        let mut guard = self.lock_inner();
        if let Some(last) = guard.pending.last_mut() {
            last.style.inner_depth = if depth.is_finite() {
                depth.clamp(0.0, 0.95)
            } else {
                0.0
            };
        }
    }

    pub fn set_pending_sweep(&self, sweep: SweepWaveParams) {
        let mut guard = self.lock_inner();
        guard.pending_sweep = sweep;
    }

    /// 在 `wl_surface.commit()` 回调中调用，将全部 pending 面板与色波参数原子切换为 committed
    pub fn commit(&self) {
        let mut guard = self.lock_inner();
        guard.committed = guard.pending.clone();
        guard.committed_sweep = guard.pending_sweep;
        guard.generation = guard.generation.wrapping_add(1);
    }

    pub fn committed_sweep(&self, surface_origin_x: f32, surface_origin_y: f32, scale: f32) -> SweepWaveParams {
        let guard = self.lock_inner();
        let mut s = guard.committed_sweep;
        s.origin_px[0] = (surface_origin_x + s.origin_px[0]) * scale;
        s.origin_px[1] = (surface_origin_y + s.origin_px[1]) * scale;
        s.sanitized()
    }

    /// 读取已提交的面板并转换为屏幕物理像素坐标下的 `GlassInstance`
    pub fn collect_instances(
        &self,
        surface_origin_x: f32,
        surface_origin_y: f32,
        scale: f32,
        out: &mut Vec<GlassInstance>,
    ) -> u64 {
        let guard = self.lock_inner();
        let safe_scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.1, 8.0)
        } else {
            1.0
        };
        for panel in &guard.committed {
            if !panel.width.is_finite()
                || !panel.height.is_finite()
                || panel.width <= 0.0
                || panel.height <= 0.0
            {
                continue;
            }
            let rect = [
                (surface_origin_x + panel.x) * safe_scale,
                (surface_origin_y + panel.y) * safe_scale,
                panel.width * safe_scale,
                panel.height * safe_scale,
            ];
            let mut style = panel.style;
            for r in &mut style.corner_radii {
                *r *= safe_scale;
            }
            style.corner_radius *= safe_scale;
            style.refraction_px *= safe_scale;
            style.rim_width_px *= safe_scale;
            style.shadow_bleed_px *= safe_scale;
            style.outline_width_px *= safe_scale;
            style.press_light[0] *= safe_scale;
            style.press_light[1] *= safe_scale;
            style.press_light[2] *= safe_scale;
            style.blob.dx *= safe_scale;
            style.blob.dy *= safe_scale;
            style.blob.width *= safe_scale;
            style.blob.height *= safe_scale;
            style.blob.radius *= safe_scale;
            style.blob.melt_k *= safe_scale;
            style.blob.neck_x *= safe_scale;
            style.blob.neck_width *= safe_scale;
            for d in &mut style.droplets {
                d.dx *= safe_scale;
                d.dy *= safe_scale;
                d.radius *= safe_scale;
                d.melt_k *= safe_scale;
            }
            let inst = GlassInstance::from_rect_and_style(rect, style);
            if inst.rect[2] > 0.0 && inst.rect[3] > 0.0 {
                out.push(inst);
            }
        }
        guard.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GlassDroplet, GlassMorphBlob, GlassStyle, SweepWaveParams};

    #[test]
    fn protocol_and_glass_instance_sanitize_nan_inf_negative_and_overdraw() {
        let gs = GlassSurfaceState::default();
        // 1. 负/零/NaN 尺寸面板应被直接过滤，绝不流入片段着色器产生 0/0 NaN
        gs.push_pending(PendingGlassPanel {
            x: 10.0,
            y: 10.0,
            width: -50.0,
            height: 40.0,
            style: GlassStyle::default(),
        });
        gs.push_pending(PendingGlassPanel {
            x: 10.0,
            y: 10.0,
            width: f32::NAN,
            height: 40.0,
            style: GlassStyle::default(),
        });
        // 2. 携带极端 shadow_bleed_px (Overdraw DoS)、NaN/Inf 光学参数的合法面板应被消毒至安全物理区间
        gs.push_pending(PendingGlassPanel {
            x: f32::NAN,
            y: f32::INFINITY,
            width: 240.0,
            height: 80.0,
            style: GlassStyle {
                corner_radius: f32::INFINITY,
                corner_radii: [f32::NAN, -10.0, 9999.0, 12.0],
                blur_lod: f32::INFINITY,
                refraction_px: f32::NAN,
                rim_width_px: -5.0,
                shadow_bleed_px: 1_000_000.0,
                shadow_alpha: 99.0,
                magnification: f32::INFINITY,
                blob: GlassMorphBlob {
                    dx: f32::NAN,
                    dy: 0.0,
                    width: 1e7,
                    height: -5.0,
                    radius: f32::INFINITY,
                    melt_k: 9999.0,
                    neck_x: f32::NEG_INFINITY,
                    neck_width: 9999.0,
                },
                droplets: [
                    GlassDroplet {
                        dx: f32::NAN,
                        dy: 0.0,
                        radius: 1e6,
                        melt_k: f32::INFINITY,
                    },
                    GlassDroplet::default(),
                    GlassDroplet::default(),
                    GlassDroplet::default(),
                ],
                ..Default::default()
            },
        });
        gs.set_pending_sweep(SweepWaveParams {
            active: true,
            origin_mode: 99,
            origin_px: [f32::NAN, f32::INFINITY],
            progress: f32::INFINITY,
            lean: f32::NEG_INFINITY,
            colors: [[f32::NAN, 2.0, -1.0, 0.5]; 4],
        });
        gs.commit();

        let mut out = Vec::new();
        gs.collect_instances(0.0, 0.0, 1.0, &mut out);
        assert_eq!(out.len(), 1, "negative and NaN-sized panels must be filtered");
        let inst = out[0];
        // 检查整个 256B std430 GlassInstance 的全部 64 个 f32 槽位均为有限值（杜绝 NaN/Inf 污染着色器）
        let all_lanes: &[f32] = bytemuck::cast_slice(std::slice::from_ref(&inst));
        assert_eq!(all_lanes.len(), 64);
        for (idx, &v) in all_lanes.iter().enumerate() {
            assert!(v.is_finite(), "non-finite f32 leaked at GlassInstance lane {idx}: {v}");
        }
        assert!(
            inst.extra[2] <= 256.0,
            "shadow_bleed_px must be clamped <= 256px against Overdraw DoS (got {})",
            inst.extra[2]
        );
        assert!(inst.extra[3] <= 1.0 && inst.extra[3] >= 0.0);

        let sweep = gs.committed_sweep(0.0, 0.0, 1.0);
        assert!(sweep.origin_mode <= 5);
        assert!(sweep.origin_px[0].is_finite() && sweep.origin_px[1].is_finite());
        assert!(sweep.progress.is_finite() && sweep.lean.is_finite());
        for c in sweep.colors {
            for ch in c {
                assert!(ch.is_finite() && (0.0..=1.0).contains(&ch));
            }
        }
    }
}
