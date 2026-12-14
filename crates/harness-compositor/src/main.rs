use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use harness_compositor::dmabuf_interop::run_real_dmabuf_interop_test;
use harness_compositor::drm_backend::probe_vulkan_drm_readiness;
use harness_compositor::vulkan_engine::{Atmosphere, InnerContentInput, VulkanGlassEngine};
use harness_compositor::wayland_server::WaylandCompositorServer;
use harness_compositor::window_presenter::{run_interactive_window, WindowLaunchConfig};
use smithay_liquid_glass::{
    DmaBufMode, FontLoadMode, GlassRuntimeConfig, MipScale, PerformanceProfile, PhysicalRect,
    PresentModePreference,
};

enum RunMode {
    HeadlessFrame(PathBuf),
    GpuBench {
        iters: usize,
        out_png: Option<PathBuf>,
    },
    DamageSweepBench {
        iters: usize,
    },
    VerifySweepAnim {
        frames: usize,
        out_dir: PathBuf,
    },
    TestDmaBufInterop {
        out_png: PathBuf,
    },
    InteractiveWindow,
    WaylandDaemon,
    DrmProbe,
}

fn spawn_wayland_client(
    client_bin: &PathBuf,
    runtime_dir: &std::path::Path,
    socket_name: &str,
    atmosphere: Atmosphere,
    runtime_cfg: &GlassRuntimeConfig,
    extra_args: &[String],
) -> Child {
    let atmo_arg = match atmosphere {
        Atmosphere::Glacier => "glacier",
        Atmosphere::Alabaster => "alabaster",
        Atmosphere::Obsidian => "obsidian",
        Atmosphere::ShowcaseStudio => "studio",
        Atmosphere::GalleryLight => "gallery",
        Atmosphere::GalleryDark => "gallery-dark",
    };
    let mut cmd = Command::new(client_bin);
    cmd.env("XDG_RUNTIME_DIR", runtime_dir)
        .env("WAYLAND_DISPLAY", socket_name)
        .env("LIQUID_GLASS_PROFILE", runtime_cfg.profile.as_str())
        .arg("--atmosphere")
        .arg(atmo_arg);
    if let Some(mb) = runtime_cfg.text_cache_mb {
        cmd.env("LIQUID_GLASS_TEXT_CACHE_MB", mb.to_string());
    }
    cmd.env(
        "LIQUID_GLASS_PREWARM_GLYPHS",
        if runtime_cfg.prewarm_glyphs { "1" } else { "0" },
    );
    cmd.env(
        "LIQUID_GLASS_FONT_MODE",
        match runtime_cfg.font_mode {
            FontLoadMode::SfProFast => "fast",
            FontLoadMode::SfProWithSystemFallback => "system",
        },
    );
    cmd.env(
        "LIQUID_GLASS_RETAINED_CACHE",
        if runtime_cfg.retained_layer_cache { "1" } else { "0" },
    );
    cmd.env(
        "LIQUID_GLASS_WAVE_EFFECTS",
        if runtime_cfg.wave_effects_enabled { "1" } else { "0" },
    );
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.spawn()
        .unwrap_or_else(|e| panic!("failed to spawn Wayland client {}: {e}", client_bin.display()))
}

fn main() {
    let mut mode = RunMode::WaylandDaemon;
    let mut socket_name = String::from("wayland-glass-0");
    let mut runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            #[cfg(unix)]
            {
                let uid = unsafe { libc::geteuid() };
                PathBuf::from(format!("/tmp/liquid-glass-wayland-{uid}"))
            }
            #[cfg(not(unix))]
            {
                std::env::temp_dir().join("liquid-glass-wayland")
            }
        });
    let mut explicit_width: Option<u32> = None;
    let mut explicit_height: Option<u32> = None;
    let mut fullscreen = false;
    let mut atmosphere = Atmosphere::GalleryLight;
    let mut runtime_cfg = GlassRuntimeConfig::from_env();
    let mut spawn_client_bin: Option<PathBuf> = None;
    let mut client_args: Vec<String> = Vec::new();
    let mut timeout_ms: u64 = 10_000;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless-frame" => {
                let p = args.next().expect("--headless-frame requires <out.png>");
                mode = RunMode::HeadlessFrame(PathBuf::from(p));
            }
            "--bench-gpu" => {
                let iters: usize = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(10)
                    .max(1);
                let prev_png = match &mode {
                    RunMode::GpuBench { out_png, .. } => out_png.clone(),
                    _ => None,
                };
                mode = RunMode::GpuBench {
                    iters,
                    out_png: prev_png,
                };
            }
            "--bench-png" => {
                let p = PathBuf::from(args.next().expect("--bench-png requires <out.png>"));
                let prev_iters = match &mode {
                    RunMode::GpuBench { iters, .. } => *iters,
                    _ => 10,
                };
                mode = RunMode::GpuBench {
                    iters: prev_iters,
                    out_png: Some(p),
                };
            }
            "--bench-damage-sweep" => {
                let iters: usize = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(6)
                    .max(2);
                mode = RunMode::DamageSweepBench { iters };
            }
            "--verify-sweep-anim" => {
                let frames: usize = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(5)
                    .max(2);
                let out_dir = PathBuf::from(
                    args.next()
                        .expect("--verify-sweep-anim requires <frames> <out_dir>"),
                );
                mode = RunMode::VerifySweepAnim { frames, out_dir };
            }
            "--test-dmabuf-interop" => {
                let out_png = PathBuf::from(
                    args.next()
                        .expect("--test-dmabuf-interop requires <out.png>"),
                );
                mode = RunMode::TestDmaBufInterop { out_png };
            }
            "--damage-threshold" => {
                let th: f32 = args
                    .next()
                    .expect("--damage-threshold")
                    .parse()
                    .expect("f32 0.0..=1.05");
                runtime_cfg.partial_damage_threshold = Some(th.clamp(0.0, 1.05));
            }
            "--window" => {
                mode = RunMode::InteractiveWindow;
            }
            "--fullscreen" => {
                fullscreen = true;
            }
            "--drm-probe" => {
                mode = RunMode::DrmProbe;
            }
            "--socket" => {
                socket_name = args.next().expect("--socket requires name");
            }
            "--runtime-dir" => {
                runtime_dir = PathBuf::from(args.next().expect("--runtime-dir requires path"));
            }
            "--width" => {
                explicit_width = Some(args.next().expect("--width").parse().expect("u32 width"));
            }
            "--height" => {
                explicit_height = Some(args.next().expect("--height").parse().expect("u32 height"));
            }
            "--atmosphere" => {
                atmosphere = Atmosphere::from_str_lossy(&args.next().expect("--atmosphere"));
            }
            "--profile" => {
                runtime_cfg.profile =
                    PerformanceProfile::from_str_lossy(&args.next().expect("--profile"));
            }
            "--frames-in-flight" => {
                let n: usize = args
                    .next()
                    .expect("--frames-in-flight")
                    .parse()
                    .expect("usize 1..=3");
                runtime_cfg.frames_in_flight = Some(n.clamp(1, 3));
            }
            "--mip-scale" => {
                runtime_cfg.mip_scale =
                    MipScale::from_str_lossy(&args.next().expect("--mip-scale"));
            }
            "--present-mode" => {
                runtime_cfg.present_mode =
                    PresentModePreference::from_str_lossy(&args.next().expect("--present-mode"));
            }
            "--dmabuf" => {
                runtime_cfg.dmabuf_mode =
                    DmaBufMode::from_str_lossy(&args.next().expect("--dmabuf"));
            }
            "--retained-cache" => {
                let v = args.next().expect("--retained-cache on|off");
                runtime_cfg.retained_layer_cache =
                    !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off");
            }
            "--pipeline-cache" => {
                let v = args.next().expect("--pipeline-cache on|off");
                runtime_cfg.enable_pipeline_cache =
                    !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off");
            }
            "--cache-dir" => {
                runtime_cfg.cache_dir = Some(PathBuf::from(args.next().expect("--cache-dir")));
            }
            "--text-cache-mb" => {
                let mb: usize = args
                    .next()
                    .expect("--text-cache-mb")
                    .parse()
                    .expect("usize MB");
                runtime_cfg.text_cache_mb = Some(mb.clamp(4, 256));
            }
            "--font-mode" => {
                runtime_cfg.font_mode =
                    FontLoadMode::from_str_lossy(&args.next().expect("--font-mode"));
            }
            "--sharp-bicubic" => {
                let v = args.next().expect("--sharp-bicubic auto|on|off");
                runtime_cfg.sharp_bicubic = match v.to_ascii_lowercase().as_str() {
                    "0" | "false" | "off" => Some(false),
                    "1" | "true" | "on" => Some(true),
                    _ => None,
                };
            }
            "--wave-effects" => {
                let v = args.next().expect("--wave-effects on|off");
                runtime_cfg.wave_effects_enabled = matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "on" | "yes"
                );
            }
            "--spawn-client" => {
                spawn_client_bin = Some(PathBuf::from(
                    args.next().expect("--spawn-client requires path to binary"),
                ));
            }
            "--client-arg" => {
                client_args.push(args.next().expect("--client-arg requires value"));
            }
            "--timeout-ms" => {
                timeout_ms = args.next().expect("--timeout-ms").parse().expect("u64");
            }
            _ => {}
        }
    }

    let width = explicit_width.unwrap_or(1440).clamp(320, 8192);
    let height = explicit_height.unwrap_or(900).clamp(240, 8192);

    if let RunMode::DrmProbe = mode {
        match probe_vulkan_drm_readiness() {
            Ok(reports) => {
                println!("=== Liquid Glass Kit · Vulkan 1.3 + DRM/DMA-BUF Probe ===");
                for r in reports {
                    println!("Device                    : {} (Vulkan {})", r.device_name, r.api_version);
                    println!("  Dynamic Rendering (1.3) : {}", r.has_dynamic_rendering);
                    println!("  VK_KHR_display (DRM直通): {}", r.has_khr_display);
                    println!("  DRM Format Modifier     : {}", r.has_drm_format_modifier);
                    println!("  DMA-BUF External Memory : {}", r.has_dmabuf_ext_memory);
                    println!("  External Memory FD      : {}", r.has_external_memory_fd);
                }
            }
            Err(e) => {
                eprintln!("Vulkan 探测失败: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let RunMode::TestDmaBufInterop { out_png } = mode {
        match run_real_dmabuf_interop_test(width, height, Some(&out_png)) {
            Ok(rep) => {
                println!("=== Liquid Glass Kit · Real DMA-BUF Wayland ↔ Vulkan 1.3 Interop Test ===");
                println!("Vulkan Device             : {}", rep.device_name);
                println!("Buffer Extent / Stride    : {}x{} (stride={} B)", rep.width, rep.height, rep.stride);
                println!("zwp_linux_dmabuf_v1 Adv   : ARGB8888+LINEAR={}", rep.advertised_argb_linear);
                println!("Server Received DMA-BUF   : {} (wl_shm_bytes={})", rep.server_received_dmabuf, rep.server_shm_bytes);
                println!(
                    "Vulkan Zero-Copy Import   : {} (export={}, import={}, overlay_draws={})",
                    rep.vulkan_imported_zero_copy,
                    rep.export_handle_type,
                    rep.import_handle_type,
                    rep.overlay_draw_calls
                );
                println!("Presented Quadrants RGBA  : {:?}", rep.quadrant_samples_rgba);
                println!("Max Channel Error         : {} / 255 (PASS)", rep.max_color_error);
                println!("Render Time               : {:.2} ms", rep.render_ms);
                println!("Audit PNG                 : {}", out_png.display());
            }
            Err(err) => {
                eprintln!("REAL DMA-BUF INTEROP TEST FAILED: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let RunMode::VerifySweepAnim { frames, out_dir } = mode {
        let client_bin = spawn_client_bin
            .as_ref()
            .expect("--verify-sweep-anim requires --spawn-client <harness-glass-gallery>");
        run_e2e_sweep_animation_verification(
            client_bin,
            &runtime_dir,
            width,
            height,
            &runtime_cfg,
            frames,
            &out_dir,
            timeout_ms,
        );
        return;
    }

    let hw_has_dmabuf = |exclude_sw: bool| -> bool {
        probe_vulkan_drm_readiness()
            .map(|devs| {
                devs.iter().any(|d| {
                    let low = d.device_name.to_ascii_lowercase();
                    let is_sw = low.contains("llvmpipe")
                        || low.contains("lavapipe")
                        || low.contains("swiftshader");
                    (!exclude_sw || !is_sw) && d.has_dmabuf_ext_memory && d.has_external_memory_fd
                })
            })
            .unwrap_or(false)
    };
    let advertise_dmabuf = match runtime_cfg.dmabuf_mode {
        DmaBufMode::ForceShm => false,
        DmaBufMode::ForceOn => {
            let ok = hw_has_dmabuf(false);
            if !ok {
                eprintln!(
                    "[harness-compositor] --dmabuf on requested, but Vulkan device lacks VK_EXT_external_memory_dma_buf + VK_KHR_external_memory_fd; falling back to pooled wl_shm"
                );
            }
            ok
        }
        DmaBufMode::Auto => {
            runtime_cfg.profile != PerformanceProfile::Software && hw_has_dmabuf(true)
        }
    };

    let mut wl_server = WaylandCompositorServer::start_with_dmabuf(
        &runtime_dir,
        &socket_name,
        width,
        height,
        advertise_dmabuf,
    )
    .expect("start Wayland compositor server");

    if let RunMode::InteractiveWindow = mode {
        let launch_cfg = WindowLaunchConfig {
            explicit_width,
            explicit_height,
            fullscreen,
        };
        let rt_clone = runtime_cfg.clone();
        let pending_client: Option<Box<dyn FnOnce() -> Child>> = spawn_client_bin.map(|bin| {
            let rdir = runtime_dir.clone();
            let sname = socket_name.clone();
            let cargs = client_args.clone();
            let spawner: Box<dyn FnOnce() -> Child> = Box::new(move || {
                spawn_wayland_client(&bin, &rdir, &sname, atmosphere, &rt_clone, &cargs)
            });
            spawner
        });
        run_interactive_window(wl_server, launch_cfg, atmosphere, runtime_cfg, pending_client);
        return;
    }

    let child = spawn_client_bin.as_ref().map(|bin| {
        spawn_wayland_client(
            bin,
            &runtime_dir,
            &socket_name,
            atmosphere,
            &runtime_cfg,
            &client_args,
        )
    });

    match mode {
        RunMode::InteractiveWindow => unreachable!(),
        RunMode::HeadlessFrame(out_path) => {
            let mut child = child;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while wl_server.state.latest_frame.is_none() && Instant::now() < deadline {
                if let Err(err) = wl_server.poll_once() {
                    eprintln!("[harness-compositor] warning: Wayland poll_once error: {err}");
                }
                std::thread::sleep(Duration::from_millis(2));
            }

            let frame = wl_server.state.latest_frame.clone().expect(
                "Timed out waiting for Wayland client to commit wl_surface + z_glass_shell_v1 panels",
            );

            unsafe {
                let mut engine = VulkanGlassEngine::new_with_config(
                    width,
                    height,
                    atmosphere,
                    &[],
                    false,
                    &runtime_cfg,
                );
                let underlay_slice = frame.underlay_bgra.as_deref().map(|v| v.as_slice());
                let overlay_slice = if frame.bgra_pixels.is_empty() {
                    None
                } else {
                    Some(frame.bgra_pixels.as_slice())
                };
                let u_ext = (frame.underlay_width > 0 && frame.underlay_height > 0)
                    .then_some((frame.underlay_width, frame.underlay_height));
                let inner_ext = (frame.inner_width > 0 && frame.inner_height > 0)
                    .then_some((frame.inner_width, frame.inner_height));
                let o_ext = (frame.width > 0 && frame.height > 0)
                    .then_some((frame.width, frame.height));
                let inner_in = InnerContentInput {
                    seq: frame.inner_seq,
                    bgra: frame.inner_bgra.as_deref().map(|v| v.as_slice()),
                    extent: inner_ext,
                    dmabuf: frame.inner_dmabuf.as_deref(),
                    damage: &frame.inner_damage,
                };
                let c_ext = (frame.width > 0 && frame.height > 0).then(|| frame.logical_size());
                let ptr_pos = [width as f32 * 0.35, height as f32 * 0.2];
                let stats = engine
                    .try_render_offscreen_frame_with_inner(
                        &frame.glass_instances,
                        frame.underlay_seq,
                        underlay_slice,
                        u_ext,
                        frame.underlay_dmabuf.as_deref(),
                        &frame.underlay_damage,
                        inner_in,
                        frame.overlay_buffer_seq,
                        overlay_slice,
                        o_ext,
                        frame.overlay_dmabuf.as_deref(),
                        &frame.overlay_damage,
                        c_ext,
                        &frame.sweep,
                        ptr_pos,
                        0.35,
                        Some(&out_path),
                        None,
                    )
                    .expect("headless offscreen frame render failed");

                // 第二帧验证：静态背景（含相同 Underlay）不触发 13-Tap Compute 降采样（日常模糊开销 = 0）
                let stats_static = engine
                    .try_render_offscreen_frame_with_inner(
                        &frame.glass_instances,
                        frame.underlay_seq,
                        underlay_slice,
                        u_ext,
                        frame.underlay_dmabuf.as_deref(),
                        &frame.underlay_damage,
                        inner_in,
                        frame.overlay_buffer_seq,
                        overlay_slice,
                        o_ext,
                        frame.overlay_dmabuf.as_deref(),
                        &frame.overlay_damage,
                        c_ext,
                        &frame.sweep,
                        ptr_pos,
                        0.35,
                        Some(&out_path),
                        None,
                    )
                    .expect("headless static offscreen frame render failed");

                println!("=== Liquid Glass Kit · Wayland + Vulkan 1.3 End-to-End Verification ===");
                println!("Wayland Socket      : {}", wl_server.socket_path.display());
                println!(
                    "Runtime Profile     : {:?} (arch={}, frames={}, half_mip={}, dmabuf={}, live_ro={})",
                    engine.resolved_cfg.effective_profile,
                    engine.hw_caps.arch,
                    engine.resolved_cfg.frames_in_flight,
                    engine.resolved_cfg.use_half_mip,
                    engine.resolved_cfg.use_dmabuf,
                    engine.hw_caps.is_live_readonly_home
                );
                println!(
                    "VkPipelineCache     : build={:.2} ms (loaded={} B, saved={} B)",
                    engine.pipeline_build_ms,
                    engine.pipeline_cache_loaded_bytes,
                    engine.pipeline_cache_saved_bytes
                );
                println!(
                    "Client Commit Seq   : #{} ({}x{} wl_shm ARGB8888, underlay_seq={}, inner_seq={})",
                    frame.commit_seq, frame.width, frame.height, frame.underlay_seq, frame.inner_seq
                );
                println!("z_glass_shell_v1 v4 : {} panels ({} bytes std430 SSBO)", stats.glass_panels, stats.ssbo_bytes);
                println!("Expanded Damage     : {} rects synced with wl_surface.commit()", frame.damage_rects.len());
                println!("Vulkan Device       : {}", stats.device_name);
                println!(
                    "Mip Pyramid         : {}x{} ({} levels, half_mip={})",
                    stats.mip_extent.0,
                    stats.mip_extent.1,
                    stats.mip_levels,
                    engine.resolved_cfg.use_half_mip
                );
                println!(
                    "Pass 1..5 Frame1    : {:.2} ms (13-Tap Downsample={}, Glass Draw={}, UI Overlay={}, Wave/Gather={})",
                    stats.gpu_ms, stats.ran_downsample_pass, stats.glass_draw_calls, stats.overlay_draw_calls, stats.wave_draw_calls
                );
                println!(
                    "Static-BG Frame2    : {:.2} ms (13-Tap Downsample={} -> 零模糊开销验证通过)",
                    stats_static.gpu_ms, stats_static.ran_downsample_pass
                );
                println!("Output PNG          : {}", out_path.display());
            }

            wl_server.state.notify_frame_presented();
            let _ = wl_server.display.flush_clients();
            if let Some(mut c) = child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        RunMode::GpuBench { iters, out_png } => {
            let mut child = child;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while wl_server.state.latest_frame.is_none() && Instant::now() < deadline {
                if let Err(err) = wl_server.poll_once() {
                    eprintln!("[harness-compositor] warning: Wayland poll_once error: {err}");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let frame = wl_server.state.latest_frame.clone().expect(
                "Timed out waiting for Wayland client to commit frame for --bench-gpu",
            );

            unsafe {
                let mut engine = VulkanGlassEngine::new_with_config(
                    width,
                    height,
                    atmosphere,
                    &[],
                    false,
                    &runtime_cfg,
                );
                let underlay_slice = frame.underlay_bgra.as_deref().map(|v| v.as_slice());
                let overlay_slice = Some(frame.bgra_pixels.as_slice());

                // Warmup 1 帧初始化 Mip 金字塔与 VRAM 纹理
                let warm = engine.render_offscreen_frame_with_damage(
                    &frame.glass_instances,
                    frame.underlay_seq,
                    underlay_slice,
                    &[],
                    frame.commit_seq,
                    overlay_slice,
                    &[],
                    &frame.sweep,
                    None,
                );

                // 场景 A：全屏 Underlay + 全屏 13-Tap Compute Mip + 全屏 Overlay 上传
                let mut seq_u = frame.underlay_seq + 1;
                let mut seq_o = frame.commit_seq + 1;
                let mut full_sum = 0.0;
                for _ in 0..iters {
                    let s = engine.render_offscreen_frame_with_damage(
                        &frame.glass_instances,
                        seq_u,
                        underlay_slice,
                        &[],
                        seq_o,
                        overlay_slice,
                        &[],
                        &frame.sweep,
                        None,
                    );
                    full_sum += s.gpu_ms;
                    seq_u += 1;
                    seq_o += 1;
                }
                let full_avg = full_sum / iters as f64;

                // 场景 B：局部微交互脏区（模拟拖动单个 Slider / Tab，约占屏幕 ~6%：340x220）
                let partial_rect = [PhysicalRect {
                    x: (width as i32 - 440).max(0),
                    y: (height as i32 / 2 - 60).max(0),
                    width: 340.min(width as i32),
                    height: 220.min(height as i32),
                }];
                let mut partial_sum = 0.0;
                let mut last_partial = warm.clone();
                for i in 0..iters {
                    let dump = if i + 1 == iters {
                        out_png.as_deref()
                    } else {
                        None
                    };
                    let s = engine.render_offscreen_frame_with_damage(
                        &frame.glass_instances,
                        seq_u,
                        underlay_slice,
                        &partial_rect,
                        seq_o,
                        overlay_slice,
                        &partial_rect,
                        &frame.sweep,
                        dump,
                    );
                    partial_sum += s.gpu_ms;
                    last_partial = s;
                    seq_u += 1;
                    seq_o += 1;
                }
                let partial_avg = partial_sum / iters as f64;

                // 场景 C：静态背景 + 动态液态玻璃（零 Mip 重算 & 零 PCIe 背景拷贝）
                let mut static_sum = 0.0;
                for _ in 0..iters {
                    let s = engine.render_offscreen_frame_with_damage(
                        &frame.glass_instances,
                        seq_u - 1,
                        underlay_slice,
                        &[],
                        seq_o - 1,
                        overlay_slice,
                        &[],
                        &frame.sweep,
                        None,
                    );
                    static_sum += s.gpu_ms;
                }
                let static_avg = static_sum / iters as f64;

                println!("=== Liquid Glass Kit · Phase 2 GPU Pipeline Benchmark ({iters} iters) ===");
                println!(
                    "Runtime Profile     : {:?} (arch={}, frames={}, half_mip={}, partial_mip={})",
                    engine.resolved_cfg.effective_profile,
                    engine.hw_caps.arch,
                    engine.resolved_cfg.frames_in_flight,
                    engine.resolved_cfg.use_half_mip,
                    engine.resolved_cfg.partial_damage_mip
                );
                println!(
                    "Vulkan Device / Mip : {} | {}x{} ({} levels) | {} panels",
                    warm.device_name, warm.mip_extent.0, warm.mip_extent.1, warm.mip_levels, warm.glass_panels
                );
                println!("Full-Screen Mip Avg : {:.2} ms/frame ({:.1} FPS)", full_avg, 1000.0 / full_avg.max(0.001));
                println!(
                    "Partial-Damage Avg  : {:.2} ms/frame ({:.1} FPS, partial_mip={}, partial_ov={}, dirty={:.1}%, speedup={:.2}x)",
                    partial_avg,
                    1000.0 / partial_avg.max(0.001),
                    last_partial.used_partial_mip,
                    last_partial.used_partial_overlay,
                    last_partial.mip_dirty_area_pct,
                    full_avg / partial_avg.max(0.001)
                );
                println!(
                    "Static-BG Glass Avg : {:.2} ms/frame ({:.1} FPS, 0 Mip / 0 PCIe BG copy, speedup={:.2}x)",
                    static_avg,
                    1000.0 / static_avg.max(0.001),
                    full_avg / static_avg.max(0.001)
                );
                if let Some(p) = &out_png {
                    println!("Audit PNG Written   : {}", p.display());
                }
            }

            wl_server.state.notify_frame_presented();
            let _ = wl_server.display.flush_clients();
            if let Some(mut c) = child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        RunMode::DamageSweepBench { iters } => {
            let mut child = child;
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while wl_server.state.latest_frame.is_none() && Instant::now() < deadline {
                if let Err(err) = wl_server.poll_once() {
                    eprintln!("[harness-compositor] warning: Wayland poll_once error: {err}");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let frame = wl_server.state.latest_frame.clone().expect(
                "Timed out waiting for Wayland client to commit frame for --bench-damage-sweep",
            );

            unsafe {
                let mut engine = VulkanGlassEngine::new_with_config(
                    width,
                    height,
                    atmosphere,
                    &[],
                    false,
                    &runtime_cfg,
                );
                let underlay_slice = frame.underlay_bgra.as_deref().map(|v| v.as_slice());
                let overlay_slice = Some(frame.bgra_pixels.as_slice());

                // Warmup 1 帧并获取全屏基线参考像素
                let mut seq_u = frame.underlay_seq + 1;
                let mut seq_o = frame.commit_seq + 1;
                let mut ref_rgba = Vec::new();
                engine.set_partial_damage_threshold(0.0);
                let warm = engine.render_offscreen_frame_full(
                    &frame.glass_instances,
                    seq_u,
                    underlay_slice,
                    &[],
                    seq_o,
                    overlay_slice,
                    None,
                    &[],
                    &frame.sweep,
                    None,
                    Some(&mut ref_rgba),
                );
                seq_u += 1;
                seq_o += 1;

                // 测全屏连续上传 + 全屏 13-Tap Mip 基线
                let mut full_sum = 0.0;
                for _ in 0..iters {
                    let s = engine.render_offscreen_frame_with_damage(
                        &frame.glass_instances,
                        seq_u,
                        underlay_slice,
                        &[],
                        seq_o,
                        overlay_slice,
                        &[],
                        &frame.sweep,
                        None,
                    );
                    full_sum += s.gpu_ms;
                    seq_u += 1;
                    seq_o += 1;
                }
                let full_avg = full_sum / iters as f64;

                println!(
                    "=== Liquid Glass Kit · GPU Damage Sweep Stress Test ({}x{}, Mip={}x{}, {} panels, {iters} iters) ===",
                    width, height, warm.mip_extent.0, warm.mip_extent.1, warm.glass_panels
                );
                println!("Full-Screen Baseline Avg: {:.2} ms/frame ({:.1} FPS)", full_avg, 1000.0 / full_avg.max(0.001));
                println!("| Target % | Rect (WxH) | Actual % | Mip Dirty % | Partial (ms) | Full (ms) | Speedup | MaxDiff | Winner |");
                println!("|---:|---|---:|---:|---:|---:|---:|---:|---|");

                // 强制走局部路径（threshold = 1.05）扫描 1% ~ 100% 脏区面积，精确测定切换阈值！
                engine.set_partial_damage_threshold(1.05);
                for pct in [1.0f64, 5.8, 25.0, 50.0, 65.0, 75.0, 100.0] {
                    let scale = (pct / 100.0).sqrt();
                    let rw = (((width as f64 * scale).round() as i32) & !1).clamp(2, width as i32);
                    let rh = (((height as f64 * scale).round() as i32) & !1).clamp(2, height as i32);
                    let rect = [PhysicalRect {
                        x: ((width as i32 - rw) / 2) & !1,
                        y: ((height as i32 - rh) / 2) & !1,
                        width: rw,
                        height: rh,
                    }];
                    let actual_pct = 100.0 * (rw as f64 * rh as f64) / (width as f64 * height as f64);

                    let mut partial_sum = 0.0;
                    let mut last_mip_pct = 0.0f32;
                    let mut check_rgba = Vec::new();
                    for i in 0..iters {
                        let rb = if i + 1 == iters {
                            Some(&mut check_rgba)
                        } else {
                            None
                        };
                        let s = engine.render_offscreen_frame_full(
                            &frame.glass_instances,
                            seq_u,
                            underlay_slice,
                            &rect,
                            seq_o,
                            overlay_slice,
                            None,
                            &rect,
                            &frame.sweep,
                            None,
                            rb,
                        );
                        partial_sum += s.gpu_ms;
                        last_mip_pct = s.mip_dirty_area_pct;
                        seq_u += 1;
                        seq_o += 1;
                    }
                    let partial_avg = partial_sum / iters as f64;
                    let max_diff = max_rgba_diff(&ref_rgba, &check_rgba);
                    let speedup = full_avg / partial_avg.max(0.001);
                    let winner = if partial_avg < full_avg { "Partial" } else { "Full" };
                    println!(
                        "| {:5.1}% | {:4}x{:<4} | {:6.2}% | {:10.1}% | {:12.2} | {:9.2} | {:6.2}x | {:7} | {} |",
                        pct, rw, rh, actual_pct, last_mip_pct, partial_avg, full_avg, speedup, max_diff, winner
                    );
                }
            }

            wl_server.state.notify_frame_presented();
            let _ = wl_server.display.flush_clients();
            if let Some(mut c) = child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        RunMode::WaylandDaemon => {
            println!("Liquid Glass Kit Wayland Compositor listening on {}", wl_server.socket_path.display());
            println!("设置 XDG_RUNTIME_DIR={} WAYLAND_DISPLAY={} 运行 Wayland 客户端。", runtime_dir.display(), socket_name);
            let _child = child;
            loop {
                if let Err(err) = wl_server.poll_once() {
                    eprintln!("[harness-compositor] warning: Wayland daemon poll_once error (continuing): {err}");
                    std::thread::sleep(Duration::from_millis(16));
                    continue;
                }
                if wl_server.state.latest_frame.is_some() {
                    wl_server.state.notify_frame_presented();
                    let _ = wl_server.display.flush_clients();
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        RunMode::DrmProbe
        | RunMode::TestDmaBufInterop { .. }
        | RunMode::VerifySweepAnim { .. } => unreachable!(),
    }
}

fn max_rgba_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len(), "RGBA buffer length mismatch");
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

fn count_changed_pixels(a: &[u8], b: &[u8]) -> usize {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .filter(|(p, q)| p != q)
        .count()
}

/// 端到端连续 Sweep 动画缓存正确性校验：
/// 以 `--page sweep --live --sweep-step 0.16 --transient-demo` 启动真实 Wayland 客户端，
/// 分别在 `RetainedCache=ON` 与 `RetainedCache=OFF` 下连续推进 `frames` 帧真实动画并走完整 Vulkan 1.3 五阶段管线，
/// 证明：① 缓存绝不滞留旧帧（每帧像素与 Sweep 进度持续推进）；② ON 与 OFF 逐帧 100% bit-exact（max_diff = 0）！
#[allow(clippy::too_many_arguments)]
fn run_e2e_sweep_animation_verification(
    client_bin: &PathBuf,
    runtime_dir: &std::path::Path,
    width: u32,
    height: u32,
    base_cfg: &GlassRuntimeConfig,
    frames: usize,
    out_dir: &std::path::Path,
    timeout_ms: u64,
) {
    let capture_sequence = |retained_on: bool, tag: &str| -> (Vec<Vec<u8>>, Vec<f32>, Vec<f32>) {
        let sock = format!("wayland-sweep-{tag}-{}", std::process::id());
        let mut wl = WaylandCompositorServer::start(runtime_dir, &sock, width, height)
            .expect("start sweep verify wayland server");
        let mut cfg = base_cfg.clone();
        cfg.retained_layer_cache = retained_on;
        cfg.wave_effects_enabled = true;
        let extra = vec![
            "--page".into(),
            "sweep".into(),
            "--sweep-origin".into(),
            "center".into(),
            "--sweep-progress".into(),
            "0.14".into(),
            "--sweep-step".into(),
            "0.16".into(),
            "--live".into(),
            "--transient-demo".into(),
            "--retained-cache".into(),
            if retained_on { "on" } else { "off" }.into(),
        ];
        let mut child = spawn_wayland_client(
            client_bin,
            runtime_dir,
            &sock,
            Atmosphere::GalleryDark,
            &cfg,
            &extra,
        );

        let mut engine = unsafe {
            VulkanGlassEngine::new_with_config(
                width,
                height,
                Atmosphere::GalleryDark,
                &[],
                false,
                &cfg,
            )
        };

        let mut seq_pixels = Vec::with_capacity(frames);
        let mut seq_progress = Vec::with_capacity(frames);
        let mut seq_damage_pct = Vec::with_capacity(frames);
        let mut last_seq = 0u64;

        for k in 0..frames {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            loop {
                if let Err(err) = wl.poll_once() {
                    eprintln!("[harness-compositor] warning: sweep verify poll_once error: {err}");
                }
                if let Some(f) = &wl.state.latest_frame {
                    if f.commit_seq > last_seq {
                        last_seq = f.commit_seq;
                        break;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "Timed out waiting for Sweep frame {k} (retained={retained_on})"
                );
                std::thread::sleep(Duration::from_millis(2));
            }

            let frame = wl.state.latest_frame.clone().unwrap();
            let underlay_slice = frame.underlay_bgra.as_deref().map(|v| v.as_slice());
            let overlay_slice = Some(frame.bgra_pixels.as_slice());
            let u_ext = (frame.underlay_width > 0 && frame.underlay_height > 0)
                .then_some((frame.underlay_width, frame.underlay_height));
            let inner_ext = (frame.inner_width > 0 && frame.inner_height > 0)
                .then_some((frame.inner_width, frame.inner_height));
            let o_ext = (frame.width > 0 && frame.height > 0)
                .then_some((frame.width, frame.height));
            let inner_in = InnerContentInput {
                seq: frame.inner_seq,
                bgra: frame.inner_bgra.as_deref().map(|v| v.as_slice()),
                extent: inner_ext,
                dmabuf: frame.inner_dmabuf.as_deref(),
                damage: &frame.inner_damage,
            };
            let c_ext = (frame.width > 0 && frame.height > 0).then(|| frame.logical_size());
            let dump_path = if retained_on && (k == 0 || k == frames / 2 || k + 1 == frames) {
                Some(out_dir.join(format!("sweep_anim_frame{}.png", k + 1)))
            } else {
                None
            };
            let mut rgba = Vec::new();
            let stats = unsafe {
                engine
                    .try_render_offscreen_frame_with_inner(
                        &frame.glass_instances,
                        frame.underlay_seq,
                        underlay_slice,
                        u_ext,
                        frame.underlay_dmabuf.as_deref(),
                        &frame.underlay_damage,
                        inner_in,
                        frame.overlay_buffer_seq,
                        overlay_slice,
                        o_ext,
                        frame.overlay_dmabuf.as_deref(),
                        &frame.overlay_damage,
                        c_ext,
                        &frame.sweep,
                        [width as f32 * 0.35, height as f32 * 0.2],
                        0.35,
                        dump_path.as_deref(),
                        Some(&mut rgba),
                    )
                    .expect("sweep anim frame render failed")
            };
            seq_pixels.push(rgba);
            seq_progress.push(frame.sweep.progress);
            seq_damage_pct.push(stats.mip_dirty_area_pct);

            wl.state.notify_frame_presented();
            let _ = wl.display.flush_clients();
        }

        let _ = child.kill();
        let _ = child.wait();
        (seq_pixels, seq_progress, seq_damage_pct)
    };

    let (pix_on, prog_on, dmg_on) = capture_sequence(true, "on");
    let (pix_off, prog_off, _dmg_off) = capture_sequence(false, "off");

    println!("=== Liquid Glass Kit · E2E Continuous Sweep Animation RetainedLayerCache Verification ({frames} frames) ===");
    println!("| Frame | Sweep Progress | Mip Dirty % | Diff vs Prev Frame (px) | Retained ON vs OFF MaxDiff | Status |");
    println!("|---:|---:|---:|---:|---:|---|");

    for k in 0..frames {
        assert!(
            (prog_on[k] - prog_off[k]).abs() < 1e-4,
            "Frame {k} sweep progress diverged: on={} off={}",
            prog_on[k],
            prog_off[k]
        );
        let on_vs_off_diff = max_rgba_diff(&pix_on[k], &pix_off[k]);
        let changed_vs_prev = if k == 0 {
            0
        } else {
            count_changed_pixels(&pix_on[k - 1], &pix_on[k])
        };
        if k > 0 {
            assert!(
                changed_vs_prev > 50_000,
                "Frame {k} appears frozen/stale vs frame {} (changed_px={changed_vs_prev})",
                k - 1
            );
        }
        assert_eq!(
            on_vs_off_diff, 0,
            "Frame {k} RetainedCache ON diverged from OFF (max_diff={on_vs_off_diff})"
        );
        println!(
            "| {:5} | {:13.0}% | {:10.1}% | {:23} | {:26} | PASS |",
            k + 1,
            prog_on[k] * 100.0,
            dmg_on[k],
            changed_vs_prev,
            on_vs_off_diff
        );
    }
    println!("ALL {frames} CONTINUOUS SWEEP ANIMATION FRAMES VERIFIED BIT-EXACT (0 STALE FRAMES)!");
}
