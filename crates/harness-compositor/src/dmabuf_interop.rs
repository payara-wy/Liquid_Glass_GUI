//! 真实 DMA-BUF 端到端互操作验证（Vulkan 导出 FD → Wayland `zwp_linux_dmabuf_v1` Socket 传输 →
//! 合成器 `import_dmabuf_to_vulkan` 零拷贝导入 → Pass 4 采样合成呈现 → 回读像素校验）

use std::os::unix::io::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use harness_glass_protocol::client::{z_glass_shell_v1, z_glass_surface_v1};
use smithay_liquid_glass::{DmaBufMode, GlassRuntimeConfig, GlassStyle, PerformanceProfile};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};

use crate::dmabuf::{
    export_bgra_to_dmabuf, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR,
};
use crate::vulkan_engine::{Atmosphere, VulkanGlassEngine};
use crate::wayland_server::WaylandCompositorServer;

/// 真实 DMA-BUF 端到端互操作测试结果报告
#[derive(Debug, Clone)]
pub struct DmaBufInteropReport {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub advertised_argb_linear: bool,
    pub server_received_dmabuf: bool,
    pub server_shm_bytes: usize,
    pub vulkan_imported_zero_copy: bool,
    pub export_handle_type: String,
    pub import_handle_type: String,
    pub overlay_draw_calls: u32,
    pub quadrant_samples_rgba: [[u8; 4]; 4],
    pub max_color_error: u8,
    pub render_ms: f64,
}

struct DmaBufTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    glass_shell: Option<z_glass_shell_v1::ZGlassShellV1>,
    dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    advertised_formats: Vec<(u32, u64)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for DmaBufTestClient {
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
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "z_glass_shell_v1" => {
                    state.glass_shell = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwp_linux_dmabuf_v1" => {
                    state.dmabuf = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for DmaBufTestClient {
    fn event(_: &mut Self, _: &wl_compositor::WlCompositor, _: wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_surface::WlSurface, ()> for DmaBufTestClient {
    fn event(_: &mut Self, _: &wl_surface::WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_buffer::WlBuffer, ()> for DmaBufTestClient {
    fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<z_glass_shell_v1::ZGlassShellV1, ()> for DmaBufTestClient {
    fn event(_: &mut Self, _: &z_glass_shell_v1::ZGlassShellV1, _: z_glass_shell_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<z_glass_surface_v1::ZGlassSurfaceV1, ()> for DmaBufTestClient {
    fn event(_: &mut Self, _: &z_glass_surface_v1::ZGlassSurfaceV1, _: z_glass_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for DmaBufTestClient {
    fn event(
        _: &mut Self,
        _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        _: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for DmaBufTestClient {
    fn event(
        state: &mut Self,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                let m = ((modifier_hi as u64) << 32) | (modifier_lo as u64);
                state.advertised_formats.push((format, m));
            }
            zwp_linux_dmabuf_v1::Event::Format { format }
                if !state.advertised_formats.iter().any(|(f, _)| *f == format) =>
            {
                state
                    .advertised_formats
                    .push((format, DRM_FORMAT_MOD_LINEAR));
            }
            _ => {}
        }
    }
}

/// 构造带 4 象限高对比校准块 + 中央透明液态玻璃窗口的 Premultiplied BGRA8 图像
fn build_dmabuf_calibration_bgra(width: u32, height: u32) -> (Vec<u8>, [[u8; 4]; 4]) {
    // 期望呈现出的 RGBA 目标色（不透明象限，直接检验零拷贝采样精度与通道顺序 BGRA->RGBA）
    let expected_rgba: [[u8; 4]; 4] = [
        [24, 214, 118, 255],  // 左上：Emerald
        [232, 42, 184, 255],  // 右上：Magenta
        [28, 196, 246, 255],  // 左下：Cyan
        [248, 198, 24, 255],  // 右下：Gold
    ];
    let mut bgra = vec![0u8; (width * height * 4) as usize];
    let hw = width / 2;
    let hh = height / 2;
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let hole_rx = width as f32 * 0.22;
    let hole_ry = height as f32 * 0.22;

    for y in 0..height {
        for x in 0..width {
            let off = ((y * width + x) * 4) as usize;
            // 中央留空透明区，展示下方 Pass 3 液态玻璃折射效果；四周 4 象限为不透明校准色块
            let in_center_hole =
                (x as f32 - cx).abs() < hole_rx && (y as f32 - cy).abs() < hole_ry;
            if in_center_hole {
                continue;
            }
            let q = match (x >= hw, y >= hh) {
                (false, false) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (true, true) => 3,
            };
            let rgba = expected_rgba[q];
            // BGRA8 Premultiplied Alpha (alpha=255)
            bgra[off] = rgba[2];
            bgra[off + 1] = rgba[1];
            bgra[off + 2] = rgba[0];
            bgra[off + 3] = rgba[3];
        }
    }
    (bgra, expected_rgba)
}

/// 运行完整端到端真实 DMA-BUF 互操作校验：
/// 1. 在 Vulkan 1.3 设备上分配真实 `DMA_BUF_EXT` 图像、写入校准图案并导出真实 Linux `OwnedFd`；
/// 2. 启动真实 `WaylandCompositorServer`（开启 `zwp_linux_dmabuf_v1` v3）；
/// 3. 启动真实 `wayland-client` 线程经 Unix Socket (`SCM_RIGHTS`) 提交 `zwp_linux_buffer_params_v1.create_immed` 缓冲（0 字节 `wl_shm`）；
/// 4. 合成器通过 `VulkanGlassEngine::render_offscreen_frame_full` 零拷贝导入 FD 并在 Pass 4 采样呈现；
/// 5. 回读呈现像素，验证 4 象限色彩通道完全精确对齐（零拷贝导入 + 采样呈现闭环验证通过！）。
pub fn run_real_dmabuf_interop_test(
    width: u32,
    height: u32,
    out_png: Option<&Path>,
) -> Result<DmaBufInteropReport, String> {
    let runtime_tempdir = tempfile::Builder::new()
        .prefix("lg-dmabuf-interop-")
        .tempdir()
        .map_err(|e| format!("create secure temporary runtime_dir failed: {e}"))?;
    let runtime_dir = runtime_tempdir.path().to_path_buf();
    let socket_name = "wayland-dmabuf-test-0";
    let mut server = WaylandCompositorServer::start_with_dmabuf(
        &runtime_dir,
        socket_name,
        width,
        height,
        true,
    )
    .map_err(|e| format!("start Wayland server failed: {e}"))?;

    let cfg = GlassRuntimeConfig {
        profile: PerformanceProfile::Balanced,
        dmabuf_mode: DmaBufMode::ForceOn,
        enable_pipeline_cache: true,
        ..Default::default()
    };

    let mut engine = unsafe {
        VulkanGlassEngine::try_new_with_config(
            width,
            height,
            Atmosphere::GalleryDark,
            &[],
            false,
            &cfg,
        )?
    };
    // 仅在无 /dev/udmabuf 的容器 CPU 软件光栅化自测路径显式允许 OPAQUE_FD 回退
    engine.allow_sw_opaque_fd = engine.hw_caps.is_software_or_vm;
    if !engine.resolved_cfg.use_dmabuf {
        return Err(format!(
            "Vulkan device '{}' does not support VK_EXT_external_memory_dma_buf + VK_KHR_external_memory_fd",
            engine.device_name
        ));
    }

    let (bgra_pattern, expected_rgba) = build_dmabuf_calibration_bgra(width, height);
    let exported = unsafe {
        export_bgra_to_dmabuf(
            &engine.instance,
            engine.phys_dev,
            &engine.device,
            width,
            height,
            &bgra_pattern,
        )
    }
    .map_err(|e| format!("Vulkan DMA-BUF export failed: {e}"))?;

    let client_fd = exported
        .fd
        .try_clone()
        .map_err(|e| format!("dup exported dmabuf fd: {e}"))?;
    let socket_path = server.socket_path.clone();
    let offset = exported.offset;
    let stride = exported.stride;
    let modifier = exported.modifier;

    let client_adv_ok = Arc::new(Mutex::new(false));
    let client_adv_ok_clone = Arc::clone(&client_adv_ok);
    let client_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let client_err_clone = Arc::clone(&client_err);

    // 真实独立客户端线程通过 Wayland Unix Socket 发送 DMA-BUF FD（SCM_RIGHTS）
    let client_handle = std::thread::spawn(move || {
        let run = || -> Result<(), String> {
            let stream = UnixStream::connect(&socket_path)
                .map_err(|e| format!("connect wayland socket: {e}"))?;
            let conn = Connection::from_socket(stream)
                .map_err(|e| format!("Connection::from_socket: {e}"))?;
            let mut eq = conn.new_event_queue::<DmaBufTestClient>();
            let qh = eq.handle();
            let _reg = conn.display().get_registry(&qh, ());

            let mut app = DmaBufTestClient {
                compositor: None,
                glass_shell: None,
                dmabuf: None,
                advertised_formats: Vec::new(),
            };
            eq.roundtrip(&mut app).map_err(|e| format!("roundtrip 1: {e}"))?;
            eq.roundtrip(&mut app).map_err(|e| format!("roundtrip 2: {e}"))?;

            let comp = app.compositor.as_ref().ok_or("missing wl_compositor")?;
            let gs_shell = app.glass_shell.as_ref().ok_or("missing z_glass_shell_v1")?;
            let dmabuf_global = app.dmabuf.as_ref().ok_or("missing zwp_linux_dmabuf_v1")?;

            let adv_ok = app
                .advertised_formats
                .contains(&(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR));
            *client_adv_ok_clone.lock().unwrap_or_else(|e| e.into_inner()) = adv_ok;

            let surface = comp.create_surface(&qh, ());
            let glass = gs_shell.get_glass_surface(&surface, &qh, ());
            glass.clear_panels();
            // 在中央透空区放置一枚真实液态玻璃面板，验证 DMA-BUF Overlay 与 Pass 3 液态玻璃同帧混合
            let panel_style = GlassStyle::crystal_clear_button(120.0, [0.92, 0.96, 1.0], 0.14, 0.25);
            let pw = (width as f64) * 0.34;
            let ph = (height as f64) * 0.30;
            glass.add_panel(
                (width as f64 - pw) * 0.5,
                (height as f64 - ph) * 0.5,
                pw,
                ph,
                28.0,
                panel_style.blur_lod as f64,
                panel_style.refraction_px as f64,
                panel_style.rim_width_px as f64,
                harness_glass_protocol::pack_rgba8(panel_style.tint),
                panel_style.saturation as f64,
                panel_style.luminance_roll_off as f64,
                panel_style.shadow_bleed_px as f64,
                panel_style.shadow_alpha as f64,
            );

            let params = dmabuf_global.create_params(&qh, ());
            params.add(
                client_fd.as_fd(),
                0,
                offset,
                stride,
                (modifier >> 32) as u32,
                modifier as u32,
            );
            let wl_buf = params.create_immed(
                width as i32,
                height as i32,
                DRM_FORMAT_ARGB8888,
                zwp_linux_buffer_params_v1::Flags::empty(),
                &qh,
                (),
            );
            surface.attach(Some(&wl_buf), 0, 0);
            surface.damage_buffer(0, 0, width as i32, height as i32);
            surface.commit();
            conn.flush().map_err(|e| format!("flush dmabuf commit: {e}"))?;
            // 等待合成器接收并处理 commit
            eq.roundtrip(&mut app).map_err(|e| format!("roundtrip 3: {e}"))?;

            // 第二次提交：纯玻璃面板动画帧（未 attach 新 wl_buffer），验证 commit_seq 递增但 overlay_buffer_seq 保持不变！
            glass.clear_panels();
            glass.add_panel(
                (width as f64 - pw) * 0.5 + 8.0,
                (height as f64 - ph) * 0.5,
                pw,
                ph,
                28.0,
                panel_style.blur_lod as f64,
                panel_style.refraction_px as f64,
                panel_style.rim_width_px as f64,
                harness_glass_protocol::pack_rgba8(panel_style.tint),
                panel_style.saturation as f64,
                panel_style.luminance_roll_off as f64,
                panel_style.shadow_bleed_px as f64,
                panel_style.shadow_alpha as f64,
            );
            surface.commit();
            conn.flush().map_err(|e| format!("flush glass anim commit: {e}"))?;
            eq.roundtrip(&mut app).map_err(|e| format!("roundtrip 4: {e}"))?;
            Ok(())
        };
        if let Err(err) = run() {
            *client_err_clone.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
        }
    });

    // 合成器主线程轮询真实 Wayland Socket 直至收到第 2 次纯玻璃动画 commit（commit_seq >= 2）
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.state.commit_seq < 2 && Instant::now() < deadline {
        server
            .poll_once()
            .map_err(|e| format!("poll_once during dmabuf interop: {e}"))?;
        if let Some(err) = client_err.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            let _ = client_handle.join();
            return Err(err);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // 再泵一次以完成客户端 roundtrip 4
    let _ = server.poll_once();
    let _ = client_handle.join();
    if let Some(err) = client_err.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Err(err);
    }

    let frame = server
        .state
        .latest_frame
        .clone()
        .ok_or("Compositor never received DMA-BUF CommittedFrame")?;
    if frame.commit_seq < 2 || frame.overlay_buffer_seq != 1 {
        return Err(format!(
            "Expected commit_seq >= 2 and overlay_buffer_seq == 1 after pure glass-animation commit, got commit_seq={} overlay_buffer_seq={}",
            frame.commit_seq, frame.overlay_buffer_seq
        ));
    }
    let server_received_dmabuf = frame.overlay_dmabuf.is_some();
    let server_shm_bytes = frame.bgra_pixels.len();
    if !server_received_dmabuf {
        return Err("CommittedFrame::overlay_dmabuf is None".into());
    }
    if server_shm_bytes != 0 {
        return Err(format!("Expected 0 wl_shm bytes on DMA-BUF path, got {server_shm_bytes}"));
    }

    // 执行真实 Vulkan 零拷贝导入 + Pass 1..5 渲染呈现 + RGBA 像素回读
    let mut readback = Vec::new();
    let stats = unsafe {
        engine.render_offscreen_frame_full(
            &frame.glass_instances,
            frame.underlay_seq,
            None,
            &[],
            frame.overlay_buffer_seq,
            None,
            frame.overlay_dmabuf.as_deref(),
            &frame.overlay_damage,
            &frame.sweep,
            out_png,
            Some(&mut readback),
        )
    };
    if !stats.used_dmabuf {
        return Err("VulkanGlassEngine did not bind imported DMA-BUF (fell back to shm)".into());
    }

    // 采样 4 个象限的远离边界中心点，逐通道校验真实呈现像素！
    let sample_coords = [
        (width / 8, height / 8),
        (width - width / 8, height / 8),
        (width / 8, height - height / 8),
        (width - width / 8, height - height / 8),
    ];
    let mut quadrant_samples_rgba = [[0u8; 4]; 4];
    let mut max_color_error = 0u8;
    for (qi, (sx, sy)) in sample_coords.into_iter().enumerate() {
        let off = ((sy * width + sx) * 4) as usize;
        let px = [
            readback[off],
            readback[off + 1],
            readback[off + 2],
            readback[off + 3],
        ];
        quadrant_samples_rgba[qi] = px;
        let exp = expected_rgba[qi];
        for ch in 0..3 {
            max_color_error = max_color_error.max(px[ch].abs_diff(exp[ch]));
        }
    }

    let export_handle_type = format!("{:?}", exported.handle_type);
    let import_handle_type = engine
        .imported_overlay_handle_type()
        .map(|h| format!("{h:?}"))
        .unwrap_or_else(|| "NONE".to_string());

    drop(server);
    drop(runtime_tempdir);
    drop(exported);

    if max_color_error > 2 {
        return Err(format!(
            "Presented DMA-BUF pixels mismatch (max_err={max_color_error}): got={quadrant_samples_rgba:?} expected={expected_rgba:?}"
        ));
    }

    let advertised_argb_linear = *client_adv_ok.lock().unwrap_or_else(|e| e.into_inner());
    Ok(DmaBufInteropReport {
        device_name: stats.device_name,
        width,
        height,
        stride,
        advertised_argb_linear,
        server_received_dmabuf,
        server_shm_bytes,
        vulkan_imported_zero_copy: stats.used_dmabuf,
        export_handle_type,
        import_handle_type,
        overlay_draw_calls: stats.overlay_draw_calls,
        quadrant_samples_rgba,
        max_color_error,
        render_ms: stats.gpu_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_wayland_vulkan_dmabuf_export_import_and_present_interop() {
        let rep = run_real_dmabuf_interop_test(640, 360, None)
            .expect("Real Wayland zwp_linux_dmabuf_v1 -> Vulkan zero-copy import & present failed");
        assert!(rep.advertised_argb_linear);
        assert!(rep.server_received_dmabuf);
        assert_eq!(rep.server_shm_bytes, 0);
        assert!(rep.vulkan_imported_zero_copy);
        assert_eq!(rep.overlay_draw_calls, 1);
        assert!(rep.max_color_error <= 2);
    }

    #[test]
    fn real_underlay_dmabuf_zero_copy_composite_and_overlay_cache_reuse() {
        let width = 320u32;
        let height = 180u32;
        let cfg = GlassRuntimeConfig {
            profile: PerformanceProfile::Balanced,
            dmabuf_mode: DmaBufMode::ForceOn,
            enable_pipeline_cache: false,
            ..Default::default()
        };
        let mut engine = unsafe {
            VulkanGlassEngine::new_with_config(width, height, Atmosphere::GalleryDark, &[], false, &cfg)
        };
        engine.allow_sw_opaque_fd = engine.hw_caps.is_software_or_vm;
        if !engine.resolved_cfg.use_dmabuf {
            return;
        }

        // 1. 导出真实 Underlay DMA-BUF（4 象限纯色校准图案）
        let (underlay_bgra, expected_rgba) = build_dmabuf_calibration_bgra(width, height);
        let exported_underlay = unsafe {
            export_bgra_to_dmabuf(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                width,
                height,
                &underlay_bgra,
            )
        }
        .expect("export underlay dmabuf");
        let underlay_dmabuf = exported_underlay
            .to_dmabuf_data()
            .expect("clone underlay dmabuf data");

        // 2. 导出真实 Overlay DMA-BUF（全透明前景，仅用于校验同 commit_seq 缓存复用、不重复导入）
        let transparent_overlay = vec![0u8; (width * height * 4) as usize];
        let exported_overlay = unsafe {
            export_bgra_to_dmabuf(
                &engine.instance,
                engine.phys_dev,
                &engine.device,
                width,
                height,
                &transparent_overlay,
            )
        }
        .expect("export overlay dmabuf");
        let overlay_dmabuf = exported_overlay
            .to_dmabuf_data()
            .expect("clone overlay dmabuf data");

        let sweep = smithay_liquid_glass::SweepWaveParams::default();
        let mut readback = Vec::new();
        let stats1 = unsafe {
            engine.render_offscreen_frame_with_dmabufs(
                &[],
                1,
                None,
                Some(&underlay_dmabuf),
                &[],
                1,
                None,
                Some(&overlay_dmabuf),
                &[],
                &sweep,
                None,
                Some(&mut readback),
            )
        };
        assert!(stats1.used_underlay_dmabuf, "Underlay DMA-BUF GPU path must execute");
        assert!(stats1.used_dmabuf, "Overlay DMA-BUF GPU path must execute");
        assert!(stats1.ran_downsample_pass, "Pass 2 Compute Mip must run after Underlay DMA-BUF blit");

        // 校验 4 象限 Underlay DMA-BUF 零拷贝混合结果（无 CPU 拷贝，直接经 GPU 渲染至 backdrop_blit + 呈现）
        let sample_coords = [
            (width / 8, height / 8),
            (width - width / 8, height / 8),
            (width / 8, height - height / 8),
            (width - width / 8, height - height / 8),
        ];
        for (qi, (sx, sy)) in sample_coords.into_iter().enumerate() {
            let off = ((sy * width + sx) * 4) as usize;
            let px = [readback[off], readback[off + 1], readback[off + 2]];
            let exp = expected_rgba[qi];
            for ch in 0..3 {
                assert!(
                    px[ch].abs_diff(exp[ch]) <= 2,
                    "Underlay DMA-BUF quadrant {qi} mismatch: got={px:?} expected={:?}",
                    &exp[..3]
                );
            }
        }

        // 3. 第二帧使用相同 overlay_seq=1 与 underlay_seq=1：验证零重新导入（VkImage 句柄完全复用）且静态背景 0 次降采样
        let img_handle_frame1 = engine
            .imported_overlay_image_raw()
            .expect("overlay dmabuf cached image");
        let stats2 = unsafe {
            engine.render_offscreen_frame_with_dmabufs(
                &[],
                1,
                None,
                Some(&underlay_dmabuf),
                &[],
                1,
                None,
                Some(&overlay_dmabuf),
                &[],
                &sweep,
                None,
                None,
            )
        };
        let img_handle_frame2 = engine
            .imported_overlay_image_raw()
            .expect("overlay dmabuf cached image on frame 2");
        assert_eq!(
            img_handle_frame1, img_handle_frame2,
            "Same commit_seq must reuse cached ImportedDmaBufImage without re-importing"
        );
        assert!(stats2.used_dmabuf);
        assert!(
            !stats2.ran_downsample_pass,
            "Static underlay_seq=1 frame 2 must skip Compute Mip"
        );
    }
}
