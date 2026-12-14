//! Liquid Glass Kit — 21-Component Wayland + Vulkan 1.3 Showcase Client
//!
//! Uses a dual native Wayland `wl_surface` architecture:
//! - `underlay_surface` (without `z_glass_surface_v1`): paints tracks, marquees, cylindrical drums,
//!   and optical calibration patterns into the compositor backdrop before 13-Tap Compute Mip blurring,
//!   so Vulkan refracts & magnifies them in real time.
//! - `overlay_surface` (bound to `z_glass_surface_v1` v3): atomically submits all 21 components'
//!   256B `GlassInstance` SSBOs, optional `GlassSweep` / `GlassGather` Pass 5 waves, and crisp
//!   foreground typography & vector icons.

mod interactive;
mod layout;
mod pages;

use std::os::unix::io::AsFd;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;

use harness_glass_kit::{
    copy_pixmap_subrect, emit_glass_frame, DmaBufClientCapabilities, GlassFrameBuilder,
    GlassPalette, GlassThemeMode, InvalidationDomain, InvalidationTracker, KitPainter, RectF,
    RetainedLayerCache, SweepOrigin, SweepPalettePreset,
};
use harness_glass_protocol::client::{z_glass_shell_v1, z_glass_surface_v1};
use memmap2::MmapMut;
use smithay_liquid_glass::{GlassRuntimeConfig, PhysicalRect};
use tiny_skia::Pixmap;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
    wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use crate::interactive::{StageUpdate, SweepControlRef};
use crate::pages::{
    render_gallery_page_dynamic, render_gallery_page_static, render_gallery_page_transient,
    GalleryConfig, GalleryPage, TransientOverlayState,
};

const MAX_PENDING_SLOT_DAMAGE: usize = 16;
const MAX_CLIENT_DIM: u32 = 8_192;

/// 每个 `wl_buffer` 专属的释放信号标志：
/// 即使窗口重建销毁旧 `DoubleShmPool`，旧缓冲延迟到达的 `wl_buffer.release` 也仅更新旧标志，绝不误改新槽位状态。
struct ShmBufferReleaseFlag(Arc<AtomicBool>);

struct ShmSlot {
    _file: std::fs::File,
    mmap: MmapMut,
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    busy: Arc<AtomicBool>,
    width: u32,
    height: u32,
}

impl Drop for ShmSlot {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl ShmSlot {
    fn create(
        shm: &wl_shm::WlShm,
        width: u32,
        height: u32,
        qh: &QueueHandle<GalleryApp>,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 || width > MAX_CLIENT_DIM || height > MAX_CLIENT_DIM {
            return Err(format!(
                "invalid wl_shm dimensions {width}x{height} (limit 1..={MAX_CLIENT_DIM})"
            ));
        }
        let stride_u32 = width
            .checked_mul(4)
            .ok_or_else(|| "wl_shm stride overflow for width * 4".to_string())?;
        let stride = i32::try_from(stride_u32)
            .map_err(|_| "wl_shm stride exceeds i32::MAX".to_string())?;
        let size = (stride_u32 as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "wl_shm pool byte size overflow".to_string())?;
        let pool_size_i32 = i32::try_from(size)
            .map_err(|_| "wl_shm pool size exceeds i32::MAX".to_string())?;
        // 使用立即 unlink 的匿名临时文件（在 /tmp 中不留可见路径）
        let file =
            tempfile::tempfile().map_err(|e| format!("create anonymous wl_shm file failed: {e}"))?;
        file.set_len(size as u64)
            .map_err(|e| format!("set wl_shm backing length failed: {e}"))?;
        let mmap = unsafe {
            MmapMut::map_mut(&file).map_err(|e| format!("mmap wl_shm backing file failed: {e}"))?
        };
        let pool = shm.create_pool(file.as_fd(), pool_size_i32, qh, ());
        let busy = Arc::new(AtomicBool::new(false));
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride,
            wl_shm::Format::Argb8888,
            qh,
            ShmBufferReleaseFlag(Arc::clone(&busy)),
        );
        Ok(Self {
            _file: file,
            mmap,
            pool,
            buffer,
            busy,
            width,
            height,
        })
    }
}

fn upload_pixmap_regions_into_slice(
    dst_bgra: &mut [u8],
    width: u32,
    height: u32,
    pixmap: &Pixmap,
    rects: &[PhysicalRect],
    force_full: bool,
) {
    // Premultiplied RGBA -> Wayland wl_shm ARGB8888 (little-endian BGRA)
    let w = width as usize;
    let h = height as usize;
    if pixmap.width() as usize != w || pixmap.height() as usize != h || dst_bgra.len() < w * h * 4 {
        return;
    }
    let is_full = force_full
        || rects.is_empty()
        || rects
            .iter()
            .any(|r| r.x <= 0 && r.y <= 0 && r.width >= width as i32 && r.height >= height as i32);
    if is_full {
        for (dst, src) in dst_bgra[..w * h * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixmap.data().as_chunks::<4>().0.iter())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        return;
    }
    let src_all = pixmap.data();
    let stride = w * 4;
    for r in rects {
        let x0 = r.x.max(0) as usize;
        let y0 = r.y.max(0) as usize;
        let x1 = (r.x.saturating_add(r.width).max(0) as usize).min(w);
        let y1 = (r.y.saturating_add(r.height).max(0) as usize).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let row_bytes = (x1 - x0) * 4;
        for y in y0..y1 {
            let off = y * stride + x0 * 4;
            let dst_row = &mut dst_bgra[off..off + row_bytes];
            let src_row = &src_all[off..off + row_bytes];
            for (dst, src) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<4>().0.iter())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
        }
    }
}

struct SlotSync {
    busy: Arc<AtomicBool>,
    /// 新分配槽位或另一槽位发生全屏重绘/脏区溢出时置 true，保证下次复用该槽位时整帧同步
    needs_full_sync: bool,
    /// 自本槽位上次提交以来，另一槽位所提交的增量脏区（Wayland buffer_age=2 同步集合）
    pending_damage: Vec<PhysicalRect>,
}

impl SlotSync {
    fn new(busy: Arc<AtomicBool>) -> Self {
        Self {
            busy,
            needs_full_sync: true,
            pending_damage: Vec::new(),
        }
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

struct DoubleSlotScheduler {
    slots: [SlotSync; 2],
    width: u32,
    height: u32,
    next_hint: usize,
    upload_scratch: Vec<PhysicalRect>,
}

impl DoubleSlotScheduler {
    fn new(busy0: Arc<AtomicBool>, busy1: Arc<AtomicBool>, width: u32, height: u32) -> Self {
        Self {
            slots: [SlotSync::new(busy0), SlotSync::new(busy1)],
            width,
            height,
            next_hint: 0,
            upload_scratch: Vec::with_capacity(MAX_PENDING_SLOT_DAMAGE + 8),
        }
    }

    fn has_free_slot(&self) -> bool {
        !self.slots[0].is_busy() || !self.slots[1].is_busy()
    }

    fn pick_free_slot(&self) -> Option<usize> {
        let first = self.next_hint & 1;
        let second = 1 - first;
        if !self.slots[first].is_busy() {
            Some(first)
        } else if !self.slots[second].is_busy() {
            Some(second)
        } else {
            None
        }
    }

    /// 选取空闲槽位、计算 (chosen_slot, force_full, &upload_rects) 并原子置位 busy + 同步对端槽位脏区欠账
    fn plan_acquire(&mut self, damage: &[PhysicalRect]) -> Option<(usize, bool)> {
        let chosen = self.pick_free_slot()?;
        let other = 1 - chosen;
        let damage_is_full = damage.is_empty()
            || damage.iter().any(|r| {
                r.x <= 0 && r.y <= 0 && r.width >= self.width as i32 && r.height >= self.height as i32
            });

        self.upload_scratch.clear();
        let force_full = self.slots[chosen].needs_full_sync || damage_is_full;
        if !force_full {
            self.upload_scratch
                .extend_from_slice(&self.slots[chosen].pending_damage);
            self.upload_scratch.extend_from_slice(damage);
        }

        {
            let slot = &mut self.slots[chosen];
            slot.needs_full_sync = false;
            slot.pending_damage.clear();
            slot.busy.store(true, Ordering::Release);
        }

        let other_slot = &mut self.slots[other];
        if !other_slot.needs_full_sync {
            if damage_is_full
                || other_slot.pending_damage.len().saturating_add(damage.len())
                    > MAX_PENDING_SLOT_DAMAGE
            {
                other_slot.needs_full_sync = true;
                other_slot.pending_damage.clear();
            } else {
                other_slot.pending_damage.extend_from_slice(damage);
            }
        }

        self.next_hint = other;
        Some((chosen, force_full))
    }

    /// 带源像素尺寸强校验的槽位申请入口：若 `src_w/src_h` 与双缓冲池不匹配则立即返回 `None`，
    /// 绝不将槽位标记为 busy 或推进 `pending_damage` 状态机。
    fn plan_acquire_for_size(
        &mut self,
        src_w: u32,
        src_h: u32,
        damage: &[PhysicalRect],
    ) -> Option<(usize, bool)> {
        if self.width != src_w || self.height != src_h {
            return None;
        }
        self.plan_acquire(damage)
    }
}

/// 2-slot 双缓冲 `wl_shm` 缓冲池：
/// - 严格遵循 `wl_buffer::Event::Release` 释放语义，绝不覆写合成器仍在读取的在途槽位；
/// - 自动维护跨槽位 `pending_damage`（buffer_age = 2），保证局部更新在双槽交替下 100% 位精确无撕裂。
struct DoubleShmPool {
    slots: [ShmSlot; 2],
    scheduler: DoubleSlotScheduler,
}

impl DoubleShmPool {
    fn create(
        shm: &wl_shm::WlShm,
        width: u32,
        height: u32,
        qh: &QueueHandle<GalleryApp>,
    ) -> Result<Self, String> {
        let s0 = ShmSlot::create(shm, width, height, qh)?;
        let s1 = ShmSlot::create(shm, width, height, qh)?;
        let scheduler = DoubleSlotScheduler::new(
            Arc::clone(&s0.busy),
            Arc::clone(&s1.busy),
            width,
            height,
        );
        Ok(Self {
            slots: [s0, s1],
            scheduler,
        })
    }

    fn matches_size(&self, width: u32, height: u32) -> bool {
        self.scheduler.width == width && self.scheduler.height == height
    }

    fn has_free_slot(&self) -> bool {
        self.scheduler.has_free_slot()
    }

    /// 选取空闲槽位、应用（本槽历史欠账 + 当前帧脏区）并标记为占用，返回待 attach 的 `WlBuffer` 引用；
    /// 入口严格校验 `pixmap` 与缓冲池尺寸一致，杜绝局部 OOM 失配时推进脏区并提交空白零页帧。
    fn acquire_and_upload(
        &mut self,
        pixmap: &Pixmap,
        damage: &[PhysicalRect],
    ) -> Option<&wl_buffer::WlBuffer> {
        let (chosen, force_full) =
            self.scheduler
                .plan_acquire_for_size(pixmap.width(), pixmap.height(), damage)?;
        let slot = &mut self.slots[chosen];
        upload_pixmap_regions_into_slice(
            &mut slot.mmap,
            slot.width,
            slot.height,
            pixmap,
            &self.scheduler.upload_scratch,
            force_full,
        );
        Some(&self.slots[chosen].buffer)
    }
}

struct GalleryApp {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    glass_shell: Option<z_glass_shell_v1::ZGlassShellV1>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    output: Option<wl_output::WlOutput>,
    dmabuf_caps: DmaBufClientCapabilities,

    /// Surface 1: Underlay（不绑定 z_glass_surface_v1，位于液态玻璃下方供折射，2-slot 双缓冲防撕裂）
    underlay_surface: Option<wl_surface::WlSurface>,
    underlay_shm: Option<DoubleShmPool>,

    /// Surface 2: Glass Sandwich Inner Content（绑定 z_glass_surface_v1 v4 set_inner_surface，清晰内嵌图标层）
    inner_surface: Option<wl_surface::WlSurface>,
    inner_shm: Option<DoubleShmPool>,
    inner_bound: bool,

    /// Surface 3: Glass + Foreground Overlay（绑定 z_glass_surface_v1 v4，2-slot 双缓冲防撕裂）
    overlay_surface: Option<wl_surface::WlSurface>,
    glass_surface: Option<z_glass_surface_v1::ZGlassSurfaceV1>,
    overlay_shm: Option<DoubleShmPool>,

    /// 内存换流畅度：持久化复用三 `Pixmap`（underlay + inner + overlay）、三层保留缓存与 6 域精确版本号追踪器
    underlay_px: Option<Pixmap>,
    inner_px: Option<Pixmap>,
    overlay_px: Option<Pixmap>,
    panels_scratch: Vec<smithay_liquid_glass::PendingGlassPanel>,
    retained: RetainedLayerCache,
    tracker: InvalidationTracker,
    transient: TransientOverlayState,

    width: u32,
    height: u32,
    output_version: u32,
    output_scale: u32,
    pending_output_mode: Option<(u32, u32)>,
    pending_output_scale: Option<u32>,
    palette: GlassPalette,
    cfg: GalleryConfig,
    animate_live: bool,
    sweep_step: f32,
    deterministic_sweep_step: bool,
    transient_demo: bool,
    pointer_pos: (f32, f32),
    painter: KitPainter,
    needs_redraw: bool,
    last_tick: Instant,
    stage_animating: bool,
    frame_callback_pending: bool,
    feedback_timer: f32,
    /// 双内容波浪翻面 Theme Turn 待切换的新主题（首帧保留旧主题供合成器捕获 `uPrevFrame`，提交后即刻切换至新主题）
    pending_theme_turn: Option<GlassPalette>,
}

impl GalleryApp {
    fn new(
        palette: GlassPalette,
        mut cfg: GalleryConfig,
        animate_live: bool,
        retained_enabled: bool,
        sweep_step: f32,
        deterministic_sweep_step: bool,
        transient_demo: bool,
    ) -> Self {
        cfg.relayout(1440.0, 900.0);
        cfg.stage
            .sync_initial_state(palette, cfg.anim_t, cfg.sweep_origin, cfg.gather_mode);
        cfg.live_interactive = !deterministic_sweep_step;
        let transient = if transient_demo {
            TransientOverlayState {
                cursor_visible: true,
                cursor_pos: (520.0, 310.0),
                tooltip: Some("Transient Layer · Cursor & Tooltip".into()),
                drag_preview: Some((
                    RectF::new(540.0, 340.0, 178.0, 34.0),
                    "Drag Preview · Layer 3".into(),
                )),
                transition_alpha: 0.85,
            }
        } else {
            TransientOverlayState::default()
        };
        Self {
            compositor: None,
            shm: None,
            glass_shell: None,
            seat: None,
            pointer: None,
            keyboard: None,
            output: None,
            dmabuf_caps: DmaBufClientCapabilities::default(),
            underlay_surface: None,
            underlay_shm: None,
            inner_surface: None,
            inner_shm: None,
            inner_bound: false,
            overlay_surface: None,
            glass_surface: None,
            overlay_shm: None,
            underlay_px: None,
            inner_px: None,
            overlay_px: None,
            panels_scratch: Vec::with_capacity(64),
            retained: RetainedLayerCache::new(retained_enabled),
            tracker: InvalidationTracker::new(1440, 900, 1.0),
            transient,
            width: 1440,
            height: 900,
            output_version: 2,
            output_scale: 1,
            pending_output_mode: None,
            pending_output_scale: None,
            palette,
            cfg,
            animate_live,
            sweep_step,
            deterministic_sweep_step,
            transient_demo,
            pointer_pos: (500.0, 240.0),
            painter: KitPainter::new(),
            needs_redraw: true,
            last_tick: Instant::now(),
            stage_animating: false,
            frame_callback_pending: false,
            feedback_timer: 0.0,
            pending_theme_turn: None,
        }
    }

    /// 切换浅色/深色主题：
    /// - 当 `wave_effects_enabled == false`（默认）：干净瞬间切换，零波浪、零 `uPrevFrame` 显存开销；
    /// - 当 `wave_effects_enabled == true`：触发 1:1 双内容波浪翻面 Theme Turn（首帧捕获旧画面 → `dusk=0.09` 聚拢 → 89 微粒波浪翻面露出新主题）。
    fn toggle_theme_from(&mut self, origin_px: [f32; 2], explicit_target: Option<GlassPalette>) {
        let target = explicit_target.unwrap_or_else(|| {
            if self.palette.is_light() {
                GlassPalette::dark()
            } else {
                GlassPalette::light()
            }
        });
        if target.is_light() == self.palette.is_light() && self.pending_theme_turn.is_none() {
            return;
        }
        if !self.cfg.wave_effects_enabled {
            self.pending_theme_turn = None;
            self.cfg.theme_turn_sweep.active = false;
            self.palette = target;
            self.cfg.stage.sync_palette(self.palette);
            self.tracker.bump(InvalidationDomain::Style);
            self.needs_redraw = true;
            self.show_feedback(if target.is_light() {
                "Theme: Light".into()
            } else {
                "Theme: Dark".into()
            });
        } else {
            // 保留旧主题 1 帧供合成器捕获 uPrevFrame，随后立即切至新主题并由 89 微粒折射波翻面露出
            self.pending_theme_turn = Some(target);
            self.cfg
                .theme_turn_sweep
                .trigger_theme_turn(origin_px, target.is_light());
            self.tracker.bump(InvalidationDomain::Dynamic);
            self.stage_animating = true;
            self.last_tick = Instant::now();
            self.needs_redraw = true;
            self.show_feedback(if target.is_light() {
                "Theme Turn → Light".into()
            } else {
                "Theme Turn → Dark".into()
            });
        }
    }

    /// 切换可选波浪附加动画总开关（默认关闭）；关闭时立即停止一切进行中的色波并落地未完成的主题切换。
    fn toggle_wave_effects(&mut self) {
        self.cfg.wave_effects_enabled = !self.cfg.wave_effects_enabled;
        if !self.cfg.wave_effects_enabled {
            self.cfg.theme_turn_sweep.active = false;
            self.cfg.stage.p4_live_playing = false;
            if let Some(target) = self.pending_theme_turn.take() {
                self.palette = target;
                self.cfg.stage.sync_palette(self.palette);
                self.tracker.bump(InvalidationDomain::Style);
            }
        }
        self.tracker.bump(InvalidationDomain::Content);
        self.tracker.bump(InvalidationDomain::Dynamic);
        self.needs_redraw = true;
        self.show_feedback(if self.cfg.wave_effects_enabled {
            "Wave Effects: ON (Optional)".into()
        } else {
            "Wave Effects: OFF".into()
        });
    }

    fn show_feedback(&mut self, msg: String) {
        if !self.transient_demo {
            self.transient.cursor_visible = false;
            self.transient.cursor_pos = (
                self.pointer_pos
                    .0
                    .clamp(24.0, (self.width as f32 - 260.0).max(24.0)),
                self.pointer_pos
                    .1
                    .clamp(48.0, (self.height as f32 - 48.0).max(48.0)),
            );
            self.transient.tooltip = Some(msg);
            self.feedback_timer = 1.6;
            self.tracker.bump(InvalidationDomain::Transient);
            if !self.stage_animating {
                self.last_tick = Instant::now();
            }
            self.stage_animating = true;
            self.needs_redraw = true;
        }
    }

    /// 计算当前逻辑视口与 `output_scale` 对应的原生物理像素缓冲尺寸（`wl_surface.set_buffer_scale` 严格整数倍）
    fn buffer_size(&self) -> (u32, u32) {
        let s = self.output_scale.clamp(1, 8);
        let bw = self.width.saturating_mul(s).clamp(640, MAX_CLIENT_DIM);
        let bh = self.height.saturating_mul(s).clamp(480, MAX_CLIENT_DIM);
        (bw, bh)
    }

    /// 原子应用 `wl_output` 物理分辨率与 HiDPI 缩放因子，推算逻辑视口尺寸（保证 `logical * scale <= MAX_CLIENT_DIM`）并触发响应流式重排
    fn apply_output_geometry(&mut self) {
        let scale = self
            .pending_output_scale
            .take()
            .unwrap_or(self.output_scale)
            .clamp(1, 8);
        let max_logical_w = (MAX_CLIENT_DIM / scale).max(640);
        let max_logical_h = (MAX_CLIENT_DIM / scale).max(480);
        let (logical_w, logical_h) = if let Some((phys_w, phys_h)) = self.pending_output_mode.take()
        {
            (
                (phys_w / scale).clamp(640, max_logical_w),
                (phys_h / scale).clamp(480, max_logical_h),
            )
        } else if scale != self.output_scale {
            let old_phys_w = self.width.saturating_mul(self.output_scale);
            let old_phys_h = self.height.saturating_mul(self.output_scale);
            (
                (old_phys_w / scale).clamp(640, max_logical_w),
                (old_phys_h / scale).clamp(480, max_logical_h),
            )
        } else {
            return;
        };

        let size_changed = logical_w != self.width || logical_h != self.height;
        let scale_changed = scale != self.output_scale;
        self.output_scale = scale;
        if size_changed || scale_changed {
            self.width = logical_w;
            self.height = logical_h;
            self.cfg.relayout(logical_w as f32, logical_h as f32);
            self.tracker.set_viewport(logical_w, logical_h);
            let _ = self.tracker.set_scale(scale as f32);
            self.retained.invalidate();
            self.needs_redraw = true;
        }
    }

    fn apply_stage_update(&mut self, upd: StageUpdate) {
        if let Some(mode) = upd.toggle_theme {
            let new_pal = match mode {
                GlassThemeMode::Light => GlassPalette::light(),
                GlassThemeMode::Dark => GlassPalette::dark(),
            };
            self.toggle_theme_from([self.pointer_pos.0, self.pointer_pos.1], Some(new_pal));
        }
        if upd.static_dirty {
            self.tracker.bump(InvalidationDomain::Content);
            self.needs_redraw = true;
        }
        if upd.dynamic_dirty {
            self.tracker.bump(InvalidationDomain::Dynamic);
            self.needs_redraw = true;
        }
        if let Some(msg) = upd.feedback {
            self.show_feedback(msg);
        }
        if upd.needs_anim || self.feedback_timer > 0.0 || self.cfg.theme_turn_sweep.active {
            if !self.stage_animating {
                self.last_tick = Instant::now();
            }
            self.stage_animating = true;
            self.needs_redraw = true;
        }
    }

    fn ensure_surfaces(&mut self, qh: &QueueHandle<Self>) {
        if let Some(comp) = &self.compositor {
            if self.underlay_surface.is_none() {
                self.underlay_surface = Some(comp.create_surface(qh, ()));
            }
            if self.inner_surface.is_none() {
                self.inner_surface = Some(comp.create_surface(qh, ()));
            }
            if self.overlay_surface.is_none() {
                self.overlay_surface = Some(comp.create_surface(qh, ()));
            }
        }
        if self.glass_surface.is_none() {
            if let (Some(gs), Some(surf)) = (&self.glass_shell, &self.overlay_surface) {
                self.glass_surface = Some(gs.get_glass_surface(surf, qh, ()));
            }
        }
        if !self.inner_bound {
            if let (Some(gs), Some(i_surf)) = (&self.glass_surface, &self.inner_surface) {
                if gs.version() >= 4 {
                    gs.set_inner_surface(Some(i_surf));
                    self.inner_bound = true;
                }
            }
        }
        let Some(shm) = &self.shm else {
            return;
        };

        // 按原生物理像素尺寸（logical * output_scale）原子对齐分配全部 6 份缓冲（underlay + inner + overlay）：
        // 若任一份 OOM 失败，整体回滚保留上一套一致尺寸缓冲，绝不产生 DoubleShmPool/Pixmap 失配与空白帧！
        let (buf_w, buf_h) = self.buffer_size();
        let all_match = self
            .underlay_shm
            .as_ref()
            .is_some_and(|p| p.matches_size(buf_w, buf_h))
            && self
                .inner_shm
                .as_ref()
                .is_some_and(|p| p.matches_size(buf_w, buf_h))
            && self
                .overlay_shm
                .as_ref()
                .is_some_and(|p| p.matches_size(buf_w, buf_h))
            && self
                .underlay_px
                .as_ref()
                .is_some_and(|p| p.width() == buf_w && p.height() == buf_h)
            && self
                .inner_px
                .as_ref()
                .is_some_and(|p| p.width() == buf_w && p.height() == buf_h)
            && self
                .overlay_px
                .as_ref()
                .is_some_and(|p| p.width() == buf_w && p.height() == buf_h);
        if all_match {
            return;
        }

        let (Some(u_px), Some(i_px), Some(o_px)) = (
            Pixmap::new(buf_w, buf_h),
            Pixmap::new(buf_w, buf_h),
            Pixmap::new(buf_w, buf_h),
        ) else {
            eprintln!(
                "[harness-glass-gallery] warning: allocate Pixmap ({buf_w}x{buf_h}) failed; keeping previous consistent buffers"
            );
            return;
        };
        let u_shm = match DoubleShmPool::create(shm, buf_w, buf_h, qh) {
            Ok(pool) => pool,
            Err(err) => {
                eprintln!(
                    "[harness-glass-gallery] warning: allocate underlay wl_shm ({buf_w}x{buf_h}) failed: {err}; keeping previous consistent buffers"
                );
                return;
            }
        };
        let i_shm = match DoubleShmPool::create(shm, buf_w, buf_h, qh) {
            Ok(pool) => pool,
            Err(err) => {
                eprintln!(
                    "[harness-glass-gallery] warning: allocate inner wl_shm ({buf_w}x{buf_h}) failed: {err}; keeping previous consistent buffers"
                );
                return;
            }
        };
        let o_shm = match DoubleShmPool::create(shm, buf_w, buf_h, qh) {
            Ok(pool) => pool,
            Err(err) => {
                eprintln!(
                    "[harness-glass-gallery] warning: allocate overlay wl_shm ({buf_w}x{buf_h}) failed: {err}; keeping previous consistent buffers"
                );
                return;
            }
        };

        self.underlay_px = Some(u_px);
        self.inner_px = Some(i_px);
        self.overlay_px = Some(o_px);
        self.underlay_shm = Some(u_shm);
        self.inner_shm = Some(i_shm);
        self.overlay_shm = Some(o_shm);
        self.tracker.set_viewport(self.width, self.height);
        self.retained.invalidate();
    }

    fn render_and_commit(&mut self, qh: &QueueHandle<Self>) {
        self.ensure_surfaces(qh);

        let use_inner = self.inner_bound;
        let (
            Some(u_surf),
            Some(u_shm),
            Some(i_surf),
            Some(i_shm),
            Some(o_surf),
            Some(o_shm),
            Some(underlay_px),
            Some(inner_px),
            Some(overlay_px),
        ) = (
            self.underlay_surface.as_ref(),
            self.underlay_shm.as_mut(),
            self.inner_surface.as_ref(),
            self.inner_shm.as_mut(),
            self.overlay_surface.as_ref(),
            self.overlay_shm.as_mut(),
            self.underlay_px.as_mut(),
            self.inner_px.as_mut(),
            self.overlay_px.as_mut(),
        ) else {
            return;
        };

        // 统一核验六份缓冲尺寸完全一致，杜绝局部降级提交失配空白帧
        let (buf_w, buf_h) = (underlay_px.width(), underlay_px.height());
        if inner_px.width() != buf_w
            || inner_px.height() != buf_h
            || overlay_px.width() != buf_w
            || overlay_px.height() != buf_h
            || !u_shm.matches_size(buf_w, buf_h)
            || !i_shm.matches_size(buf_w, buf_h)
            || !o_shm.matches_size(buf_w, buf_h)
        {
            return;
        }

        // 若任一表面的双缓冲槽位均被合成器占用，暂缓渲染等待 wl_buffer::Event::Release 到达（避免帧内读写竞争与丢失脏区）
        if !u_shm.has_free_slot() || (use_inner && !i_shm.has_free_slot()) || !o_shm.has_free_slot()
        {
            self.needs_redraw = true;
            return;
        }

        let buf_scale = (buf_w / self.width.max(1)).clamp(1, 8);
        let palette = self.palette;
        let pointer_pos = self.pointer_pos;
        let cfg = &self.cfg;
        let transient = &self.transient;
        let painter = &mut self.painter;
        let mut sweep = None;

        // 激活当前帧 HiDPI 原生物理像素渲染作用域（文本/矢量/图标直接以 physical = logical * scale 光栅化，零拉伸模糊！）
        let _scale_guard = painter.push_scale(buf_scale as f32);

        // 三层正式渲染管线：Static Layer（6 域精确失效）→ Dynamic Layer（Sweep/动画）→ Transient Layer（光标/提示/拖拽）
        let res = if use_inner {
            self.retained.render_three_layers_with_inner(
                painter,
                self.tracker.static_stamp(),
                self.tracker.dynamic_version(),
                self.tracker.transient_version(),
                underlay_px,
                inner_px,
                overlay_px,
                &mut self.panels_scratch,
                &mut sweep,
                |painter, u, inn, o, p| {
                    let mut static_sweep = None;
                    let mut static_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: Some(inn),
                        overlay: o,
                        panels: p,
                        sweep: &mut static_sweep,
                        pointer_pos,
                    };
                    render_gallery_page_static(&mut static_frame, cfg);
                },
                |painter, u, inn, o, p, sw| {
                    let mut dyn_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: Some(inn),
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos,
                    };
                    render_gallery_page_dynamic(&mut dyn_frame, cfg)
                },
                |painter, u, inn, o, p| {
                    let mut trans_sweep = None;
                    let mut trans_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: Some(inn),
                        overlay: o,
                        panels: p,
                        sweep: &mut trans_sweep,
                        pointer_pos,
                    };
                    render_gallery_page_transient(&mut trans_frame, transient)
                },
            )
        } else {
            self.retained.render_three_layers(
                painter,
                self.tracker.static_stamp(),
                self.tracker.dynamic_version(),
                self.tracker.transient_version(),
                underlay_px,
                overlay_px,
                &mut self.panels_scratch,
                &mut sweep,
                |painter, u, o, p| {
                    let mut static_sweep = None;
                    let mut static_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut static_sweep,
                        pointer_pos,
                    };
                    render_gallery_page_static(&mut static_frame, cfg);
                },
                |painter, u, o, p, sw| {
                    let mut dyn_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos,
                    };
                    render_gallery_page_dynamic(&mut dyn_frame, cfg)
                },
                |painter, u, o, p| {
                    let mut trans_sweep = None;
                    let mut trans_frame = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut trans_sweep,
                        pointer_pos,
                    };
                    render_gallery_page_transient(&mut trans_frame, transient)
                },
            )
        };
        let damage = &res.damage_rects;

        // 1. 选取空闲 Underlay 槽位做局部 RGBA->BGRA 转换并向 Underlay 表面声明 buffer_scale + damage_buffer
        if !damage.is_empty() {
            if let Some(u_buf) = u_shm.acquire_and_upload(underlay_px, damage) {
                if u_surf.version() >= 3 {
                    u_surf.set_buffer_scale(buf_scale as i32);
                }
                u_surf.attach(Some(u_buf), 0, 0);
                for d in damage {
                    u_surf.damage_buffer(d.x, d.y, d.width, d.height);
                }
                u_surf.commit();
            }
        }

        // 2. 选取空闲 Inner Content 槽位提交「玻璃夹层」清晰内嵌图标层（必须在 Overlay 原子 commit 之前提交！）
        if use_inner && !damage.is_empty() {
            if let Some(i_buf) = i_shm.acquire_and_upload(inner_px, damage) {
                if i_surf.version() >= 3 {
                    i_surf.set_buffer_scale(buf_scale as i32);
                }
                i_surf.attach(Some(i_buf), 0, 0);
                for d in damage {
                    i_surf.damage_buffer(d.x, d.y, d.width, d.height);
                }
                i_surf.commit();
            }
        }

        // 3. 通过 z_glass_surface_v1 v4 发射全部液态玻璃、夹层深度与色波参数，并向空闲 Overlay 槽位声明 buffer_scale + 局部更新
        if let Some(gs) = &self.glass_surface {
            emit_glass_frame(gs, &self.panels_scratch, sweep.as_ref());
        }
        if o_surf.version() >= 3 {
            o_surf.set_buffer_scale(buf_scale as i32);
        }
        if !damage.is_empty() {
            if let Some(o_buf) = o_shm.acquire_and_upload(overlay_px, damage) {
                o_surf.attach(Some(o_buf), 0, 0);
                for d in damage {
                    o_surf.damage_buffer(d.x, d.y, d.width, d.height);
                }
            }
        }
        if !self.frame_callback_pending {
            let _cb = o_surf.frame(qh, ());
            self.frame_callback_pending = true;
        }
        o_surf.commit();
        self.needs_redraw = false;

        // 若本帧是 Theme Turn 旧画面快照捕获帧，提交后立即清除捕获位并切换至目标新主题，下帧起由 89 微粒波浪翻面露出新主题
        if let Some(next_pal) = self.pending_theme_turn.take() {
            self.cfg.theme_turn_sweep.consume_capture_flag();
            self.palette = next_pal;
            self.cfg.stage.sync_palette(self.palette);
            self.tracker.bump(InvalidationDomain::Style);
            self.tracker.bump(InvalidationDomain::Dynamic);
            self.stage_animating = true;
            self.needs_redraw = true;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.dmabuf_caps.observe_registry_global(name, &interface, version);
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => {
                    let bound_ver = version.min(2);
                    state.output_version = bound_ver;
                    state.output = Some(registry.bind(name, bound_ver, qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "z_glass_shell_v1" => {
                    state.glass_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for GalleryApp {
    fn event(_: &mut Self, _: &wl_compositor::WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_surface::WlSurface, ()> for GalleryApp {
    fn event(_: &mut Self, _: &wl_surface::WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm::WlShm, ()> for GalleryApp {
    fn event(_: &mut Self, _: &wl_shm::WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_shm_pool::WlShmPool, ()> for GalleryApp {
    fn event(_: &mut Self, _: &wl_shm_pool::WlShmPool, _: wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_buffer::WlBuffer, ShmBufferReleaseFlag> for GalleryApp {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        data: &ShmBufferReleaseFlag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            data.0.store(false, Ordering::Release);
        }
    }
}
impl Dispatch<z_glass_shell_v1::ZGlassShellV1, ()> for GalleryApp {
    fn event(_: &mut Self, _: &z_glass_shell_v1::ZGlassShellV1, _: z_glass_shell_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<z_glass_surface_v1::ZGlassSurfaceV1, ()> for GalleryApp {
    fn event(_: &mut Self, _: &z_glass_surface_v1::ZGlassSurfaceV1, _: z_glass_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<wl_callback::WlCallback, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.frame_callback_pending = false;

        if state.deterministic_sweep_step {
            if state.animate_live {
                state.cfg.anim_t += 1.0 / 60.0;
                if state.cfg.page == GalleryPage::Sweep {
                    state.cfg.sweep_progress = (state.cfg.sweep_progress + state.sweep_step) % 1.0;
                }
                state.tracker.bump(InvalidationDomain::Dynamic);
                if state.transient_demo {
                    let p = state.cfg.anim_t;
                    let vw = state.width as f32;
                    let vh = state.height as f32;
                    state.transient.cursor_pos = (
                        vw * 0.5 + vw * 0.25 * (p * 1.4).sin(),
                        vh * 0.49 + vh * 0.20 * (p * 1.1).cos(),
                    );
                    state.transient.tooltip = Some(format!(
                        "Sweep {:.0}% · Transient Cursor",
                        state.cfg.sweep_progress * 100.0
                    ));
                    state.tracker.bump(InvalidationDomain::Transient);
                }
                state.needs_redraw = true;
            }
            return;
        }

        if state.animate_live || state.stage_animating {
            let now = Instant::now();
            let dt = now.duration_since(state.last_tick).as_secs_f32().clamp(0.001, 0.05);
            state.last_tick = now;

            let page = state.cfg.page;
            let animate_live = state.animate_live;
            let upd = {
                let mut swp = SweepControlRef {
                    origin: &mut state.cfg.sweep_origin,
                    palette: &mut state.cfg.sweep_palette,
                    progress: &mut state.cfg.sweep_progress,
                    gather_mode: &mut state.cfg.gather_mode,
                };
                state.cfg.stage.step(page, dt, animate_live, &mut swp)
            };

            let mut theme_turn_active = false;
            if state.cfg.wave_effects_enabled && state.cfg.theme_turn_sweep.active {
                if state.pending_theme_turn.is_none() {
                    theme_turn_active = state.cfg.theme_turn_sweep.step(dt);
                } else {
                    theme_turn_active = true;
                }
                state.tracker.bump(InvalidationDomain::Dynamic);
            }

            if upd.static_dirty {
                state.tracker.bump(InvalidationDomain::Content);
            }
            if upd.dynamic_dirty {
                state.tracker.bump(InvalidationDomain::Dynamic);
            }

            if state.animate_live {
                state.cfg.anim_t += dt;
                if state.cfg.wave_effects_enabled
                    && state.cfg.page == GalleryPage::Sweep
                    && !state.cfg.stage.p4_live_playing
                {
                    state.cfg.sweep_progress =
                        (state.cfg.sweep_progress + state.sweep_step * (dt * 60.0)) % 1.0;
                }
                state.tracker.bump(InvalidationDomain::Dynamic);
                if state.transient_demo {
                    let p = state.cfg.anim_t;
                    let vw = state.width as f32;
                    let vh = state.height as f32;
                    state.transient.cursor_pos = (
                        vw * 0.5 + vw * 0.25 * (p * 1.4).sin(),
                        vh * 0.49 + vh * 0.20 * (p * 1.1).cos(),
                    );
                    state.transient.tooltip = Some(format!(
                        "Sweep {:.0}% · Transient Cursor",
                        state.cfg.sweep_progress * 100.0
                    ));
                    state.tracker.bump(InvalidationDomain::Transient);
                }
            }

            if state.feedback_timer > 0.0 {
                state.feedback_timer = (state.feedback_timer - dt).max(0.0);
                if state.feedback_timer == 0.0 && !state.transient_demo {
                    state.transient.tooltip = None;
                    state.tracker.bump(InvalidationDomain::Transient);
                    state.needs_redraw = true;
                }
            }

            state.stage_animating = upd.needs_anim
                || state.feedback_timer > 0.0
                || theme_turn_active
                || state.pending_theme_turn.is_some();
            if state.animate_live
                || state.stage_animating
                || upd.static_dirty
                || upd.dynamic_dirty
                || theme_turn_active
            {
                state.needs_redraw = true;
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Mode { width, height, .. } => {
                if width > 0 && height > 0 {
                    state.pending_output_mode = Some((width as u32, height as u32));
                    if state.output_version < 2 {
                        state.apply_output_geometry();
                    }
                }
            }
            wl_output::Event::Scale { factor } => {
                if factor > 0 {
                    state.pending_output_scale = Some(factor as u32);
                }
            }
            wl_output::Event::Done => {
                state.apply_output_geometry();
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let pos = (surface_x as f32, surface_y as f32);
                state.pointer_pos = pos;
                let allow_content_move = state.cfg.layout.scroll_y <= 0.5
                    || pos.1 >= state.cfg.layout.header_h
                    || state.cfg.stage.is_dragging();
                if allow_content_move {
                    let upd = state.cfg.stage.on_pointer_move(state.cfg.page, pos.0, pos.1);
                    state.apply_stage_update(upd);
                }
                if state.transient_demo {
                    state.transient.cursor_visible = true;
                    state.transient.cursor_pos = pos;
                    state.transient.tooltip = Some(format!("({:.0}, {:.0})", pos.0, pos.1));
                    state.tracker.bump(InvalidationDomain::Transient);
                    state.needs_redraw = true;
                }
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let pressed = matches!(btn_state, wl_pointer::ButtonState::Pressed);
                let (px, py) = state.pointer_pos;
                if pressed {
                    for (page, rect, _) in state.cfg.layout.nav_rects {
                        if rect.contains(px, py) {
                            if state.cfg.set_page(page) {
                                state.tracker.bump(InvalidationDomain::Content);
                                state.tracker.bump(InvalidationDomain::Geometry);
                                state.needs_redraw = true;
                            }
                            return;
                        }
                    }
                    // 页眉主题切换胶囊（Wave Off 瞬间切换；Wave On 触发双内容 Theme Turn 波浪翻面）
                    if state.cfg.layout.theme_toggle_rect.contains(px, py) {
                        let (tx, ty) = state.cfg.layout.theme_toggle_rect.center();
                        state.toggle_theme_from([tx, ty], None);
                        return;
                    }
                    // 页眉可选波浪动画开关（默认关闭 Wave: Off）
                    if state.cfg.layout.wave_toggle_rect.contains(px, py) {
                        state.toggle_wave_effects();
                        return;
                    }
                    // 阻断吸顶页眉区域穿透点击到下方滚动卡片
                    if py < state.cfg.layout.header_h {
                        return;
                    }
                }
                let page = state.cfg.page;
                let palette = state.palette;
                let upd = {
                    let mut swp = SweepControlRef {
                        origin: &mut state.cfg.sweep_origin,
                        palette: &mut state.cfg.sweep_palette,
                        progress: &mut state.cfg.sweep_progress,
                        gather_mode: &mut state.cfg.gather_mode,
                    };
                    state
                        .cfg
                        .stage
                        .on_pointer_button(page, px, py, pressed, palette, &mut swp)
                };
                state.apply_stage_update(upd);
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
                ..
            } => {
                let (px, py) = state.pointer_pos;
                if py >= state.cfg.layout.header_h {
                    let upd = state
                        .cfg
                        .stage
                        .on_pointer_wheel(state.cfg.page, px, py, value as f32);
                    if upd.static_dirty || upd.dynamic_dirty || upd.needs_anim {
                        state.apply_stage_update(upd);
                        return;
                    }
                }
                // 未被滚轮控件（如 DateReel）消费时，驱动响应式页面垂直滚动
                if state.cfg.scroll_by(value as f32 * 2.2) {
                    state.tracker.bump(InvalidationDomain::Geometry);
                    state.needs_redraw = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for GalleryApp {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(wl_keyboard::KeyState::Pressed),
            ..
        } = event
        {
            match key {
                2 => {
                    if state.cfg.set_page(GalleryPage::Controls) {
                        state.tracker.bump(InvalidationDomain::Content);
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                3 => {
                    if state.cfg.set_page(GalleryPage::Overlays) {
                        state.tracker.bump(InvalidationDomain::Content);
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                4 => {
                    if state.cfg.set_page(GalleryPage::Surfaces) {
                        state.tracker.bump(InvalidationDomain::Content);
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                5 => {
                    if state.cfg.set_page(GalleryPage::Sweep) {
                        state.tracker.bump(InvalidationDomain::Content);
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                102 => {
                    // Home 键回到页首
                    if state.cfg.scroll_to(0.0) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                103 => {
                    // ArrowUp 向上滚动
                    if state.cfg.scroll_by(-64.0) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                104 => {
                    // PageUp 向上翻页
                    if state.cfg.scroll_by(-(state.height as f32 * 0.72)) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                107 => {
                    // End 键直达页底
                    let max_s = state.cfg.layout.max_scroll;
                    if state.cfg.scroll_to(max_s) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                108 => {
                    // ArrowDown 向下滚动
                    if state.cfg.scroll_by(64.0) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                109 => {
                    // PageDown 向下翻页
                    if state.cfg.scroll_by(state.height as f32 * 0.72) {
                        state.tracker.bump(InvalidationDomain::Geometry);
                        state.needs_redraw = true;
                    }
                }
                17 => {
                    // W 键实时切换可选波浪动画开关（默认关闭）
                    state.toggle_wave_effects();
                }
                20 => {
                    // T 键实时切换浅色/深色主题（遵循 wave_effects_enabled）
                    let (tx, ty) = state.cfg.layout.theme_toggle_rect.center();
                    state.toggle_theme_from([tx, ty], None);
                }
                57 => {
                    // Space 切换波源方向并发射 Pass 5 色波（仅在波浪附加动画已开启时触发）
                    if !state.cfg.wave_effects_enabled {
                        state.show_feedback("Wave Effects OFF — press [W] or click 'Wave: Off'".into());
                        return;
                    }
                    state.cfg.gather_mode = false;
                    state.cfg.sweep_origin = match state.cfg.sweep_origin {
                        SweepOrigin::Top => SweepOrigin::Center,
                        SweepOrigin::Center => SweepOrigin::Left,
                        SweepOrigin::Left => SweepOrigin::Bottom,
                        SweepOrigin::Bottom => SweepOrigin::Right,
                        SweepOrigin::Right => SweepOrigin::Top,
                    };
                    state.cfg.sweep_progress = 0.05;
                    if state.cfg.page == GalleryPage::Sweep {
                        let mut swp = SweepControlRef {
                            origin: &mut state.cfg.sweep_origin,
                            palette: &mut state.cfg.sweep_palette,
                            progress: &mut state.cfg.sweep_progress,
                            gather_mode: &mut state.cfg.gather_mode,
                        };
                        state.cfg.stage.trigger_page4_wave(None, &mut swp);
                        state.stage_animating = true;
                        state.last_tick = Instant::now();
                    } else {
                        state.animate_live = true;
                    }
                    state.tracker.bump(InvalidationDomain::Style);
                    state.tracker.bump(InvalidationDomain::Dynamic);
                    state.needs_redraw = true;
                }
                _ => {}
            }
        }
    }
}

fn main() {
    let mut palette = GlassPalette::light();
    let mut cfg = GalleryConfig::default();
    let runtime_cfg = GlassRuntimeConfig::from_env();
    cfg.wave_effects_enabled = runtime_cfg.wave_effects_enabled;
    let mut explicit_wave_flag: Option<bool> = None;
    let mut animate_live = false;
    let mut sweep_step: f32 = 0.012;
    let mut deterministic_sweep_step = false;
    let mut transient_demo = false;
    let mut retained_enabled = RetainedLayerCache::from_env().is_enabled();
    let mut bench_cpu_frames: Option<usize> = None;
    let mut bench_damage_sweep_iters: Option<usize> = None;
    let mut initial_scroll_y: f32 = 0.0;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--atmosphere" => {
                if let Some(a) = args.next() {
                    let low = a.to_lowercase();
                    if low.contains("dark") || low == "glacier" || low == "obsidian" {
                        palette = GlassPalette::dark();
                    } else {
                        palette = GlassPalette::light();
                    }
                }
            }
            "--page" => {
                if let Some(p) = args.next() {
                    let _ = cfg.set_page(GalleryPage::from_str_lossy(&p));
                }
            }
            "--scroll" => {
                if let Some(v) = args.next() {
                    initial_scroll_y = v.parse::<f32>().unwrap_or(0.0).max(0.0);
                }
            }
            "--anim-t" => {
                if let Some(v) = args.next() {
                    cfg.anim_t = v.parse().unwrap_or(0.45);
                }
            }
            "--wave-effects" => {
                if let Some(v) = args.next() {
                    let on = matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "on" | "yes"
                    );
                    explicit_wave_flag = Some(on);
                    cfg.wave_effects_enabled = on;
                }
            }
            "--sweep-origin" => {
                if let Some(o) = args.next() {
                    if explicit_wave_flag.is_none() {
                        cfg.wave_effects_enabled = true;
                    }
                    let low = o.to_lowercase();
                    if low == "gather" || low == "ripple" {
                        cfg.gather_mode = true;
                    } else {
                        cfg.gather_mode = false;
                        cfg.sweep_origin = match low.as_str() {
                            "bottom" => SweepOrigin::Bottom,
                            "left" => SweepOrigin::Left,
                            "right" => SweepOrigin::Right,
                            "center" | "ring" => SweepOrigin::Center,
                            _ => SweepOrigin::Top,
                        };
                    }
                }
            }
            "--sweep-palette" => {
                if let Some(p) = args.next() {
                    cfg.sweep_palette = match p.to_lowercase().as_str() {
                        "green" => SweepPalettePreset::Green,
                        "ocean" => SweepPalettePreset::Ocean,
                        "sunset" | "coral" => SweepPalettePreset::SunsetCoral,
                        "aurora" | "violet" => SweepPalettePreset::AuroraViolet,
                        "emerald" | "mint" => SweepPalettePreset::EmeraldMint,
                        "candy" | "colorful" => SweepPalettePreset::Candy,
                        "mono" => SweepPalettePreset::Mono,
                        _ => SweepPalettePreset::GlacierCyan,
                    };
                }
            }
            "--sweep-progress" => {
                if let Some(v) = args.next() {
                    if explicit_wave_flag.is_none() {
                        cfg.wave_effects_enabled = true;
                    }
                    cfg.sweep_progress = v.parse().unwrap_or(0.46);
                }
            }
            "--sweep-step" => {
                if let Some(v) = args.next() {
                    if explicit_wave_flag.is_none() {
                        cfg.wave_effects_enabled = true;
                    }
                    sweep_step = v.parse().unwrap_or(0.012);
                    deterministic_sweep_step = true;
                }
            }
            "--dusk" => {
                if let Some(v) = args.next() {
                    cfg.sweep_dusk = v.parse().unwrap_or(0.09);
                }
            }
            "--retained-cache" => {
                if let Some(v) = args.next() {
                    retained_enabled =
                        !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
                }
            }
            "--transient-demo" => {
                transient_demo = true;
            }
            "--live" => {
                animate_live = true;
            }
            "--bench-cpu" => {
                let n: usize = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(60)
                    .max(1);
                bench_cpu_frames = Some(n);
            }
            "--bench-damage-sweep" => {
                let n: usize = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(80)
                    .max(5);
                bench_damage_sweep_iters = Some(n);
            }
            _ => {}
        }
    }

    if let Some(iters) = bench_damage_sweep_iters {
        run_client_damage_sweep_bench(iters);
        return;
    }

    if let Some(n) = bench_cpu_frames {
        cfg.relayout(1440.0, 900.0);
        cfg.stage
            .sync_initial_state(palette, cfg.anim_t, cfg.sweep_origin, cfg.gather_mode);
        let t_init0 = std::time::Instant::now();
        let mut painter = KitPainter::new();
        let init_ms = t_init0.elapsed().as_secs_f64() * 1000.0;

        let mut underlay_px = Pixmap::new(1440, 900).expect("underlay");
        let mut overlay_px = Pixmap::new(1440, 900).expect("overlay");
        let mut panels = Vec::with_capacity(64);
        let mut retained = RetainedLayerCache::new(retained_enabled);
        let mut tracker = InvalidationTracker::new(1440, 900, 1.0);
        let mut sweep = None;
        let mut tr = TransientOverlayState {
            cursor_visible: transient_demo,
            cursor_pos: (500.0, 240.0),
            tooltip: transient_demo.then(|| "Transient Cursor".into()),
            drag_preview: None,
            transition_alpha: 0.0,
        };

        let t_f1 = std::time::Instant::now();
        {
            let _ = retained.render_three_layers(
                &mut painter,
                tracker.static_stamp(),
                tracker.dynamic_version(),
                tracker.transient_version(),
                &mut underlay_px,
                &mut overlay_px,
                &mut panels,
                &mut sweep,
                |painter, u, o, p| {
                    let mut ss = None;
                    let mut sf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ss,
                        pointer_pos: (500.0, 240.0),
                    };
                    render_gallery_page_static(&mut sf, &cfg);
                },
                |painter, u, o, p, sw| {
                    let mut df = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos: (500.0, 240.0),
                    };
                    render_gallery_page_dynamic(&mut df, &cfg)
                },
                |painter, u, o, p| {
                    let mut ts = None;
                    let mut tf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ts,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_transient(&mut tf, &tr)
                },
            );
        }
        let frame1_ms = t_f1.elapsed().as_secs_f64() * 1000.0;

        // 阶段 A：Dynamic Layer 动画帧均值（Static 命中，Dynamic 推进）
        let t_warm = std::time::Instant::now();
        for i in 0..n {
            cfg.anim_t += 1.0 / 60.0;
            if cfg.page == GalleryPage::Sweep {
                cfg.sweep_progress = (cfg.sweep_progress + 0.012) % 1.0;
            }
            tracker.bump(InvalidationDomain::Dynamic);
            let ptr = (500.0 + (i as f32 * 0.5) % 40.0, 240.0);
            if transient_demo {
                tr.cursor_pos = ptr;
                tracker.bump(InvalidationDomain::Transient);
            }
            let _ = retained.render_three_layers(
                &mut painter,
                tracker.static_stamp(),
                tracker.dynamic_version(),
                tracker.transient_version(),
                &mut underlay_px,
                &mut overlay_px,
                &mut panels,
                &mut sweep,
                |painter, u, o, p| {
                    let mut ss = None;
                    let mut sf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ss,
                        pointer_pos: ptr,
                    };
                    render_gallery_page_static(&mut sf, &cfg);
                },
                |painter, u, o, p, sw| {
                    let mut df = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos: ptr,
                    };
                    render_gallery_page_dynamic(&mut df, &cfg)
                },
                |painter, u, o, p| {
                    let mut ts = None;
                    let mut tf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ts,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_transient(&mut tf, &tr)
                },
            );
        }
        let warm_avg_ms = t_warm.elapsed().as_secs_f64() * 1000.0 / n as f64;

        // 阶段 B：Transient-Only 光标/提示移动均值（Static 与 Dynamic 双命中，仅重绘 Layer 3）
        tr.cursor_visible = true;
        tr.tooltip = Some("Transient Cursor".into());
        let t_tr = std::time::Instant::now();
        for i in 0..n {
            tr.cursor_pos = (240.0 + (i as f32 * 7.0) % 900.0, 220.0 + (i as f32 * 4.0) % 460.0);
            tracker.bump(InvalidationDomain::Transient);
            let _ = retained.render_three_layers(
                &mut painter,
                tracker.static_stamp(),
                tracker.dynamic_version(),
                tracker.transient_version(),
                &mut underlay_px,
                &mut overlay_px,
                &mut panels,
                &mut sweep,
                |painter, u, o, p| {
                    let mut ss = None;
                    let mut sf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ss,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_static(&mut sf, &cfg);
                },
                |painter, u, o, p, sw| {
                    let mut df = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_dynamic(&mut df, &cfg)
                },
                |painter, u, o, p| {
                    let mut ts = None;
                    let mut tf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ts,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_transient(&mut tf, &tr)
                },
            );
        }
        let transient_avg_ms = t_tr.elapsed().as_secs_f64() * 1000.0 / n as f64;

        let stats = painter.text_cache_stats();
        let hit_rate = if stats.hits + stats.misses > 0 {
            100.0 * stats.hits as f64 / (stats.hits + stats.misses) as f64
        } else {
            0.0
        };
        let rstats = retained.stats();
        println!(
            "=== Liquid Glass Kit · 3-Layer Client CPU Benchmark (1440x900, Page={:?}, RetainedCache={}) ===",
            cfg.page, rstats.enabled
        );
        println!(
            "Font Family         : text={:?}, display={:?}",
            painter.text_family_name(),
            painter.display_family_name()
        );
        println!("Cold KitPainter::new: {:.2} ms", init_ms);
        println!("Cold Frame 1 CPU    : {:.2} ms (panels={})", frame1_ms, panels.len());
        println!(
            "Dynamic Layer Avg   : {:.2} ms/frame ({:.1} CPU FPS)",
            warm_avg_ms,
            1000.0 / warm_avg_ms.max(0.001)
        );
        println!(
            "Transient-Only Avg  : {:.3} ms/frame ({:.1} CPU FPS, Static+Dynamic hits)",
            transient_avg_ms,
            1000.0 / transient_avg_ms.max(0.001)
        );
        println!(
            "3-Layer Cache Stats : static_hits={}, static_misses={}, dynamic_hits={}, transient_updates={}, mem={:.2} MB, last_damage={:.2}%",
            rstats.hits,
            rstats.misses,
            rstats.dynamic_hits,
            rstats.transient_updates,
            rstats.memory_bytes as f64 / (1024.0 * 1024.0),
            rstats.last_damage_area_pct
        );
        println!(
            "Text LRU Cache      : hits={}, misses={}, hit_rate={:.1}%, entries={}, mem={:.1} KB",
            stats.hits,
            stats.misses,
            hit_rate,
            stats.entries,
            stats.bytes as f64 / 1024.0,
        );
        return;
    }

    let conn = Connection::connect_to_env().expect(
        "Failed to connect to Wayland compositor (set WAYLAND_DISPLAY and XDG_RUNTIME_DIR)",
    );
    let mut event_queue = conn.new_event_queue();
    let qh = event_queue.handle();

    let display = conn.display();
    let _registry = display.get_registry(&qh, ());

    let mut app = GalleryApp::new(
        palette,
        cfg,
        animate_live,
        retained_enabled,
        sweep_step,
        deterministic_sweep_step,
        transient_demo,
    );
    event_queue.roundtrip(&mut app).expect("wayland initial roundtrip");
    event_queue.roundtrip(&mut app).expect("wayland output configure roundtrip");
    if initial_scroll_y > 0.0 && app.cfg.scroll_to(initial_scroll_y) {
        app.tracker.bump(InvalidationDomain::Geometry);
    }

    app.render_and_commit(&qh);
    conn.flush().expect("flush initial Wayland gallery commit");

    loop {
        if let Err(err) = event_queue.blocking_dispatch(&mut app) {
            eprintln!("Wayland gallery connection closed: {err}");
            break;
        }
        if app.needs_redraw {
            app.render_and_commit(&qh);
            if conn.flush().is_err() {
                break;
            }
        }
    }
}

fn swizzle_subrect(dst_bgra: &mut [u8], src_rgba: &[u8], w: usize, r: PhysicalRect) {
    let x0 = r.x.max(0) as usize;
    let y0 = r.y.max(0) as usize;
    let x1 = (r.x + r.width).max(0) as usize;
    let y1 = (r.y + r.height).max(0) as usize;
    let row_bytes = (x1 - x0) * 4;
    let stride = w * 4;
    for y in y0..y1 {
        let off = y * stride + x0 * 4;
        for (dst, src) in dst_bgra[off..off + row_bytes]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_rgba[off..off + row_bytes].as_chunks::<4>().0.iter())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
}

fn run_client_damage_sweep_bench(iters: usize) {
    let (w, h) = (1440u32, 900u32);
    let mut src_u = Pixmap::new(w, h).unwrap();
    let mut src_o = Pixmap::new(w, h).unwrap();
    for (i, b) in src_u.data_mut().iter_mut().enumerate() {
        *b = (i.wrapping_mul(31) & 0xFF) as u8;
    }
    for (i, b) in src_o.data_mut().iter_mut().enumerate() {
        *b = (i.wrapping_mul(17) & 0xFF) as u8;
    }
    let mut dst_u = Pixmap::new(w, h).unwrap();
    let mut dst_o = Pixmap::new(w, h).unwrap();
    let mut shm_u = vec![0u8; (w * h * 4) as usize];
    let mut shm_o = vec![0u8; (w * h * 4) as usize];

    // 先测全屏连续基线（copy_from_slice + 线性 BGRA swizzle）
    let t_full = std::time::Instant::now();
    for _ in 0..iters {
        dst_u.data_mut().copy_from_slice(src_u.data());
        dst_o.data_mut().copy_from_slice(src_o.data());
        for (dst, src) in shm_u
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(dst_u.data().as_chunks::<4>().0.iter())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        for (dst, src) in shm_o
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(dst_o.data().as_chunks::<4>().0.iter())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    let full_ms = t_full.elapsed().as_secs_f64() * 1000.0 / iters as f64;

    println!("=== Liquid Glass Kit · Client CPU Damage Sweep Stress Test (1440x900, {iters} iters) ===");
    println!("Full Contiguous Baseline (Restore + BGRA Swizzle x2): {:.3} ms/frame", full_ms);
    println!("| Target % | Rect (WxH) | Actual % | Partial (ms) | Full (ms) | Speedup | Winner |");
    println!("|---:|---|---:|---:|---:|---:|---|");

    for pct in [1.0f64, 5.8, 25.0, 50.0, 65.0, 75.0, 100.0] {
        let scale = (pct / 100.0).sqrt();
        let rw = ((w as f64 * scale).round() as i32).clamp(2, w as i32);
        let rh = ((h as f64 * scale).round() as i32).clamp(2, h as i32);
        let rect = PhysicalRect {
            x: (w as i32 - rw) / 2,
            y: (h as i32 - rh) / 2,
            width: rw,
            height: rh,
        };
        let actual_pct = 100.0 * (rw as f64 * rh as f64) / (w as f64 * h as f64);

        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            copy_pixmap_subrect(&mut dst_u, &src_u, rect);
            copy_pixmap_subrect(&mut dst_o, &src_o, rect);
            swizzle_subrect(&mut shm_u, dst_u.data(), w as usize, rect);
            swizzle_subrect(&mut shm_o, dst_o.data(), w as usize, rect);
        }
        let partial_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let speedup = full_ms / partial_ms.max(0.0001);
        let winner = if partial_ms < full_ms { "Partial" } else { "Full" };
        println!(
            "| {:5.1}% | {:4}x{:<4} | {:6.2}% | {:12.3} | {:9.3} | {:6.2}x | {} |",
            pct, rw, rh, actual_pct, partial_ms, full_ms, speedup, winner
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint_rect(px: &mut Pixmap, rect: PhysicalRect, rgba: [u8; 4]) {
        let w = px.width() as usize;
        let data = px.data_mut();
        for y in rect.y.max(0) as usize..(rect.y + rect.height) as usize {
            for x in rect.x.max(0) as usize..(rect.x + rect.width) as usize {
                let off = (y * w + x) * 4;
                data[off..off + 4].copy_from_slice(&rgba);
            }
        }
    }

    fn expected_bgra(px: &Pixmap) -> Vec<u8> {
        let mut out = vec![0u8; px.data().len()];
        upload_pixmap_regions_into_slice(&mut out, px.width(), px.height(), px, &[], true);
        out
    }

    #[test]
    fn double_buffered_shm_scheduler_prevents_tearing_and_syncs_partial_damage_bit_exact() {
        let (w, h) = (32u32, 24u32);
        let busy0 = Arc::new(AtomicBool::new(false));
        let busy1 = Arc::new(AtomicBool::new(false));
        let mut sched = DoubleSlotScheduler::new(Arc::clone(&busy0), Arc::clone(&busy1), w, h);
        let mut bufs = [vec![0u8; (w * h * 4) as usize], vec![0u8; (w * h * 4) as usize]];

        let mut px = Pixmap::new(w, h).unwrap();
        paint_rect(
            &mut px,
            PhysicalRect {
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
            },
            [10, 20, 30, 255],
        );

        // Frame 1: 全屏写入 Slot 0，Slot 0 保持 busy（模拟合成器正在持有/读取）
        let full = [PhysicalRect {
            x: 0,
            y: 0,
            width: w as i32,
            height: h as i32,
        }];
        let (s0, f0) = sched.plan_acquire(&full).expect("slot 0 must be free");
        assert_eq!(s0, 0);
        assert!(f0);
        upload_pixmap_regions_into_slice(&mut bufs[s0], w, h, &px, &sched.upload_scratch, f0);
        assert_eq!(bufs[0], expected_bgra(&px));
        assert!(busy0.load(Ordering::Acquire));

        // Frame 2: 局部脏区 A 写入 Slot 1（Slot 0 仍 busy，不可覆写！Slot 1 首次使用自动全量同步）
        let rect_a = PhysicalRect {
            x: 2,
            y: 2,
            width: 8,
            height: 6,
        };
        paint_rect(&mut px, rect_a, [200, 40, 80, 255]);
        let (s1, f1) = sched.plan_acquire(&[rect_a]).expect("slot 1 must be free");
        assert_eq!(s1, 1);
        assert!(f1, "fresh slot 1 must perform initial full sync");
        upload_pixmap_regions_into_slice(&mut bufs[s1], w, h, &px, &sched.upload_scratch, f1);
        assert_eq!(bufs[1], expected_bgra(&px));

        // 此时双槽均 busy：再次申请必须返回 None，绝不覆写正在读取的槽位
        assert!(!sched.has_free_slot());
        assert!(sched.plan_acquire(&[rect_a]).is_none());

        // 模拟合成器处理 Frame 2 commit 后发送 wl_buffer.release() 释放 Slot 0
        busy0.store(false, Ordering::Release);
        assert!(sched.has_free_slot());

        // Frame 3: 局部脏区 B 写入已释放的 Slot 0，自动补齐 Frame 2 的 rect_a 欠账 + Frame 3 的 rect_b
        let rect_b = PhysicalRect {
            x: 16,
            y: 10,
            width: 10,
            height: 8,
        };
        paint_rect(&mut px, rect_b, [30, 220, 140, 255]);
        let (s2, f2) = sched
            .plan_acquire(&[rect_b])
            .expect("released slot 0 must be acquired");
        assert_eq!(s2, 0);
        assert!(!f2, "steady-state partial damage should not force full upload");
        upload_pixmap_regions_into_slice(&mut bufs[s2], w, h, &px, &sched.upload_scratch, f2);
        assert_eq!(
            bufs[0],
            expected_bgra(&px),
            "slot 0 must be 100% bit-exact after syncing buffer_age=2 pending damage (rect_a + rect_b)"
        );

        // 模拟合成器释放 Slot 1 -> Frame 4 写入局部脏区 C 到 Slot 1，同步 rect_b + rect_c
        busy1.store(false, Ordering::Release);
        let rect_c = PhysicalRect {
            x: 4,
            y: 14,
            width: 6,
            height: 6,
        };
        paint_rect(&mut px, rect_c, [250, 190, 20, 255]);
        let (s3, f3) = sched
            .plan_acquire(&[rect_c])
            .expect("released slot 1 must be acquired");
        assert_eq!(s3, 1);
        assert!(!f3);
        upload_pixmap_regions_into_slice(&mut bufs[s3], w, h, &px, &sched.upload_scratch, f3);
        assert_eq!(bufs[1], expected_bgra(&px));
    }

    #[test]
    fn apply_output_geometry_clamps_extreme_dimensions_and_scale() {
        let cfg = GalleryConfig::default();
        let mut app = GalleryApp::new(GlassPalette::light(), cfg, false, true, 0.0, false, false);
        app.pending_output_mode = Some((100_000, 90_000));
        app.pending_output_scale = Some(1);
        app.apply_output_geometry();
        assert_eq!(app.width, MAX_CLIENT_DIM);
        assert_eq!(app.height, MAX_CLIENT_DIM);

        // 极端零值与非法 scale=0 也不崩溃，安全钳制到最小下限 640x480 与 scale=1
        app.pending_output_mode = Some((0, 0));
        app.pending_output_scale = Some(0);
        app.apply_output_geometry();
        assert_eq!(app.width, 640);
        assert_eq!(app.height, 480);
        assert_eq!(app.output_scale, 1);

        // 正常 4K HiDPI 2x 输出正确映射为 1920x1080 逻辑尺寸与 3840x2160 原生物理缓冲尺寸
        app.pending_output_mode = Some((3840, 2160));
        app.pending_output_scale = Some(2);
        app.apply_output_geometry();
        assert_eq!(app.width, 1920);
        assert_eq!(app.height, 1080);
        assert_eq!(app.output_scale, 2);
        assert_eq!(app.buffer_size(), (3840, 2160));

        // 真实 2372x1624 @ 2x HiDPI 屏幕：逻辑 1186x812 + 物理缓冲 2372x1624（1:1 零拉伸！）
        app.pending_output_mode = Some((2372, 1624));
        app.pending_output_scale = Some(2);
        app.apply_output_geometry();
        assert_eq!(app.width, 1186);
        assert_eq!(app.height, 812);
        assert_eq!(app.output_scale, 2);
        assert_eq!(app.buffer_size(), (2372, 1624));

        // 极端超大 2x 分辨率必须限制逻辑尺寸使得物理缓冲不超过 MAX_CLIENT_DIM (8192)
        app.pending_output_mode = Some((100_000, 90_000));
        app.pending_output_scale = Some(2);
        app.apply_output_geometry();
        assert_eq!(app.width, MAX_CLIENT_DIM / 2);
        assert_eq!(app.height, MAX_CLIENT_DIM / 2);
        assert_eq!(app.buffer_size(), (MAX_CLIENT_DIM, MAX_CLIENT_DIM));
    }

    #[test]
    fn size_mismatch_upload_guard_never_consumes_slot_or_writes_blank_frame() {
        // 验证 Medium #4 守卫逻辑：当 DoubleSlotScheduler / DoubleShmPool 尺寸与 Pixmap 不一致时，
        // plan_acquire_for_size 立即拦截并返回 None，绝不将槽位标记为 busy，也不破坏 needs_full_sync
        let busy0 = Arc::new(AtomicBool::new(false));
        let busy1 = Arc::new(AtomicBool::new(false));
        let mut sched = DoubleSlotScheduler::new(Arc::clone(&busy0), Arc::clone(&busy1), 64, 48);
        let mismatched_px = Pixmap::new(32, 24).unwrap();
        let rect = [PhysicalRect {
            x: 0,
            y: 0,
            width: 32,
            height: 24,
        }];
        assert!(
            sched
                .plan_acquire_for_size(mismatched_px.width(), mismatched_px.height(), &rect)
                .is_none(),
            "mismatched pixmap size must be rejected before marking slot busy"
        );
        assert!(!busy0.load(Ordering::Acquire));
        assert!(!busy1.load(Ordering::Acquire));
        assert!(sched.slots[0].needs_full_sync);
        assert!(sched.slots[1].needs_full_sync);

        // 尺寸恢复一致后首次申请仍能正常获取槽位 0 并执行全量同步
        let matched_px = Pixmap::new(64, 48).unwrap();
        let (slot, force_full) = sched
            .plan_acquire_for_size(matched_px.width(), matched_px.height(), &rect)
            .expect("matched pixmap size must acquire slot 0");
        assert_eq!(slot, 0);
        assert!(force_full);
        assert!(busy0.load(Ordering::Acquire));
    }

    #[test]
    fn phase5_theme_toggle_respects_optional_wave_switch() {
        let mut app = GalleryApp::new(
            GlassPalette::light(),
            GalleryConfig::default(),
            false,
            true,
            0.012,
            false,
            false,
        );
        // 1. 默认关闭波浪：切换主题瞬间生效、零波浪、零旧帧捕获
        assert!(!app.cfg.wave_effects_enabled);
        let (tx, ty) = app.cfg.layout.theme_toggle_rect.center();
        app.toggle_theme_from([tx, ty], None);
        assert!(!app.palette.is_light(), "Wave OFF must immediately switch Light -> Dark");
        assert!(app.pending_theme_turn.is_none());
        assert!(!app.cfg.theme_turn_sweep.active);

        // 2. 开启波浪后再切主题：保留旧主题 1 帧供捕获 uPrevFrame 并启动 dusk=0.09 + dissolve_prev + particles Theme Turn
        app.toggle_wave_effects();
        assert!(app.cfg.wave_effects_enabled);
        app.toggle_theme_from([tx, ty], None);
        assert!(!app.palette.is_light(), "Capture frame must keep OLD Dark theme until committed");
        assert!(app.pending_theme_turn.is_some_and(|p| p.is_light()));
        let p = app.cfg.theme_turn_sweep.to_params();
        assert!(p.active && p.wants_capture_prev() && p.wants_dissolve_prev() && p.has_particles());

        // 3. 若在 Theme Turn 期间关闭波浪：立即停止色波并干净落地目标主题
        app.toggle_wave_effects();
        assert!(!app.cfg.wave_effects_enabled);
        assert!(!app.cfg.theme_turn_sweep.active);
        assert!(app.pending_theme_turn.is_none());
        assert!(app.palette.is_light(), "Disabling waves mid-turn must cleanly commit target Light theme");
    }
}
