use bytemuck::{Pod, Zeroable};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlassId(pub u64);

/// 液态玻璃材质模式（对齐物理光学多材质体系）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlassMaterial {
    /// 通透水晶折射材质：穹顶折射 + 实时 MIRROR 边缘环境倒影 + 7-Tap 连续色散
    #[default]
    Clear,
    /// 彩色实体透光玻璃（如强调按钮 Save / Delete / 语义主操作）：保留真实底层模糊折射、3D 内暗槽与边缘透薄
    Tinted,
    /// Glisse Bezel 光学厚倒角玻璃（`pull = refract * (1 - sqrt((2-x)x))` + 7-Tap 连续色散，适用于卡片/Carousel 端缘厚玻璃）
    Bezel,
}

/// 单个 SDF 液滴定义（相对主玻璃中心，逻辑/物理像素）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GlassDroplet {
    pub dx: f32,
    pub dy: f32,
    pub radius: f32,
    /// Smooth-minimum 融液半径（0 = 禁用/硬并集，> 0 = 液态拉伸融桥）
    pub melt_k: f32,
}

/// 第二形变体（用于 Select 下拉颈部拉伸、Dropdown/Popover/Menu 倾泻、相邻按钮融液 Cohesion）
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GlassMorphBlob {
    pub dx: f32,
    pub dy: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    /// Smooth-minimum 融液半径（0 = 无第二形变体）
    pub melt_k: f32,
    /// 颈部收缩中心 X（相对主玻璃中心）
    pub neck_x: f32,
    /// 颈部收缩半宽（> 0 时启用 `exp(0.2 - sqrt(n^2 + 0.04))` 液态细颈变窄效果）
    pub neck_width: f32,
}

/// 逻辑层完整液态玻璃样式（覆盖全部 21 类组件：Button、ActionButton、Tabs、Badge、Slider、Switch、Select、Search、Input、Accordion、DateReel 等）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassStyle {
    /// 四角独立圆角 [top_left, top_right, bottom_right, bottom_left]
    pub corner_radii: [f32; 4],
    /// 兼容快捷字段：若四圆角一致则等于 `corner_radii[0]`
    pub corner_radius: f32,
    /// 中心模糊 LOD（通透按钮为 0.35，磨砂面板为 2.2~3.0）
    pub blur_lod: f32,
    /// 边缘弯曲区模糊 LOD（按钮通常为 2.2）
    pub blur_edge: f32,
    /// 边缘强弯曲折射偏移（px）
    pub refraction_px: f32,
    /// 中心凸透镜放大倍率（Tabs / Slider / DateReel 常用 0.08..0.22）
    pub magnification: f32,
    pub rim_width_px: f32,
    pub tint: [f32; 4],
    pub saturation: f32,
    pub luminance_roll_off: f32,
    pub shadow_bleed_px: f32,
    pub shadow_alpha: f32,
    /// 材质类型：Clear（通透折射）或 Tinted（彩色透光）
    pub material: GlassMaterial,
    /// RGB 光学色散强度（参考值 0.12 -> 通道偏移 4.2%）
    pub dispersion: f32,
    /// 凸面穹顶斜角占短边比例（参考值 0.42）
    pub bevel_ratio: f32,
    /// 按压进度 [0.0..1.0]
    pub press_amount: f32,
    /// 静息磨砂覆盖度 [0.0..1.0]（Slider/Switch/Tabs 静息白胶囊 = 1.0，按下绽放水晶透镜 = 0.0）
    pub frost_amount: f32,
    /// 三层内暗槽强度倍率（1.0 = 标准按钮立体感，0.0 = 平面）
    pub inner_shading: f32,
    /// 边缘高光强度（参考值 0.58）
    pub rim_intensity: f32,
    /// 底部暖焦散强度（参考值 0.085）
    pub caustic_strength: f32,
    /// 按压点注入白光：[local_x, local_y, radius_px, strength]
    pub press_light: [f32; 4],
    /// 极细轮廓线：[r, g, b, width_px]（alpha 存在 `outline_alpha`）
    pub outline_rgba: [f32; 4],
    pub outline_width_px: f32,
    /// 第二融合体（Select/Popover/Menu/Dropdown/Cohesion）
    pub blob: GlassMorphBlob,
    /// 最多 4 枚 SDF 融液水滴（ActionButton 箭头水滴、Input 清除水滴、Search 多层水滴链）
    pub droplets: [GlassDroplet; 4],
    /// 速度果冻拉伸与整体按压发光
    pub stretch: [f32; 2],
    pub glow_amount: f32,
    /// 「玻璃夹层」内嵌图标光学深度系数 `k ∈ [0.0, 0.95]`（典型值 `0.30..=0.70`，`0.0` = 关闭夹层采样）：
    /// 内嵌图标直接采样全分辨率透明 `uInnerContent`（不进入 13-Tap 模糊金字塔），按 `k * bend` 独立折射与轻微色散并位于顶层菲涅尔高光之下。
    pub inner_depth: f32,
}

impl Default for GlassStyle {
    fn default() -> Self {
        Self {
            corner_radii: [20.0; 4],
            corner_radius: 20.0,
            blur_lod: 2.2,
            blur_edge: 1.6,
            refraction_px: 20.0,
            magnification: 0.0,
            rim_width_px: 24.0,
            tint: [1.0, 1.0, 1.0, 0.14],
            saturation: 1.18,
            luminance_roll_off: 0.0,
            shadow_bleed_px: 34.0,
            shadow_alpha: 0.16,
            material: GlassMaterial::Clear,
            dispersion: 0.12,
            bevel_ratio: 0.42,
            press_amount: 0.0,
            frost_amount: 0.0,
            inner_shading: 1.0,
            rim_intensity: 0.58,
            caustic_strength: 0.085,
            press_light: [0.0; 4],
            outline_rgba: [0.0, 0.0, 0.0, 0.0],
            outline_width_px: 0.0,
            blob: GlassMorphBlob::default(),
            droplets: [GlassDroplet::default(); 4],
            stretch: [1.0, 1.0],
            glow_amount: 0.0,
            inner_depth: 0.0,
        }
    }
}

impl GlassStyle {
    pub fn with_uniform_radius(mut self, r: f32) -> Self {
        self.corner_radius = r;
        self.corner_radii = [r; 4];
        self
    }

    pub fn with_corners(mut self, tl: f32, tr: f32, br: f32, bl: f32) -> Self {
        self.corner_radii = [tl, tr, br, bl];
        self.corner_radius = tl.max(tr).max(br).max(bl);
        self
    }

    /// 配置「玻璃夹层」内嵌图标深度系数 `k ∈ [0.0, 0.95]`（典型物理范围 `0.3..=0.7`）
    pub fn with_inner_depth(mut self, depth: f32) -> Self {
        self.inner_depth = if depth.is_finite() {
            depth.clamp(0.0, 0.95)
        } else {
            0.0
        };
        self
    }

    /// 预设：水滴通透按钮（对齐 `liquidglass.onemorethink.dev` Clear Button）
    pub fn crystal_clear_button(height: f32, tint_rgb: [f32; 3], tint_alpha: f32, press: f32) -> Self {
        let scale = (height / 120.0).max(0.22);
        let refract = (44.0 + (37.0 - 44.0) * press) * scale;
        let r = height * 0.5;
        Self {
            corner_radii: [r; 4],
            corner_radius: r,
            blur_lod: 0.35,
            blur_edge: 2.2,
            refraction_px: refract,
            magnification: 0.0,
            rim_width_px: (50.4 + (62.0 - 50.4) * press) * scale,
            tint: [tint_rgb[0], tint_rgb[1], tint_rgb[2], tint_alpha],
            saturation: 1.08,
            luminance_roll_off: 0.0,
            shadow_bleed_px: 42.0 * scale.max(0.55),
            shadow_alpha: 0.13 * (0.62 + 0.38 * press),
            material: GlassMaterial::Clear,
            dispersion: 0.12,
            bevel_ratio: 0.42,
            press_amount: press,
            frost_amount: 0.0,
            inner_shading: 1.0,
            rim_intensity: 0.58,
            caustic_strength: 0.085,
            ..Default::default()
        }
    }

    /// 预设：彩色透光玻璃按钮（对齐 `liquidglass.onemorethink.dev` Tinted Button）
    pub fn crystal_tinted_button(height: f32, color_rgb: [f32; 3], press: f32) -> Self {
        let scale = (height / 120.0).max(0.22);
        let r = height * 0.5;
        Self {
            corner_radii: [r; 4],
            corner_radius: r,
            blur_lod: 0.8,
            blur_edge: 1.8,
            refraction_px: 26.0 * scale,
            magnification: 0.0,
            rim_width_px: (50.4 + (62.0 - 50.4) * press) * scale,
            tint: [color_rgb[0], color_rgb[1], color_rgb[2], 1.0],
            saturation: 1.12,
            luminance_roll_off: 0.0,
            shadow_bleed_px: 42.0 * scale.max(0.55),
            shadow_alpha: 0.16 * (0.65 + 0.35 * press),
            material: GlassMaterial::Tinted,
            dispersion: 0.10,
            bevel_ratio: 0.42,
            press_amount: press,
            frost_amount: 0.0,
            inner_shading: 1.0,
            rim_intensity: 0.58,
            caustic_strength: 0.085,
            ..Default::default()
        }
    }

    /// 预设：Slider / Switch / Tabs 的 `pressedLens` 动态形变材质（`frost_at_rest`: 1.0 = 静息磨砂贴平胶囊，按下绽放通透放大水晶镜；
    /// 深色模式严格对齐 `tokens.ts` `#2a2c31` 深石墨磨砂、柔和边缘高光与 `luminance_roll_off = 0.14`，避免暗底泛白刺眼）
    pub fn morphing_lens(height: f32, press: f32, frost_at_rest: f32, magnification: f32, light_mode: bool) -> Self {
        let pc = press.clamp(0.0, 1.0);
        // 严格对齐原版 `pressedLens`: 线性退霜 `frost = frostAtRest * (1 - pc)`
        let frost = (frost_at_rest * (1.0 - pc)).clamp(0.0, 1.0);
        let clear = 1.0 - frost;
        let scale = (height / 120.0).max(0.24);
        let r = height * 0.5;
        let (tint_rgb, tint_alpha, rim_base, rim_rest_floor, roll_off, sh_alpha, outline_rgba, outline_w) =
            if light_mode {
                (
                    [0.976, 0.980, 0.988], // #f9fafc
                    0.02 + 0.92 * frost,
                    0.55,
                    0.04,
                    0.0,
                    0.12,
                    [0.0, 0.0, 0.0, 0.0],
                    0.0,
                )
            } else {
                (
                    [0.165, 0.173, 0.192], // #2a2c31 深石墨磨砂（绝不在暗底发白）
                    0.05 + 0.87 * frost,
                    0.42,
                    0.08,
                    0.14,
                    0.22,
                    [1.0, 1.0, 1.0, 0.14 * frost],
                    0.85 * frost,
                )
            };
        Self {
            corner_radii: [r; 4],
            corner_radius: r,
            // 保留清晰字体刻意优化：完全清澈态（frost == 0）中心与边缘均 0 模糊，确保 2x HiDPI 透镜内笔画全幅锐利；
            // 静息磨砂态（frost > 0）平滑增加磨砂模糊。
            blur_lod: 2.8 * frost * frost,
            blur_edge: 2.2 * frost,
            // 对齐原版 `lerp(6, 37, pc) * lerp(0.06, 1, clear)`（着色器内自带 shortSide*0.44 物理防折叠限幅）
            refraction_px: (6.0 + (37.0 - 6.0) * pc) * scale * (0.06 + 0.94 * clear),
            // 对齐原版 `o.magnification * pc`（消除静息态放大下限偏移）
            magnification: magnification * pc,
            rim_width_px: (height * 0.42 + (62.0 * scale - height * 0.42) * pc).max(2.0),
            tint: [tint_rgb[0], tint_rgb[1], tint_rgb[2], tint_alpha],
            saturation: if light_mode { 1.10 } else { 1.18 },
            luminance_roll_off: roll_off,
            shadow_bleed_px: 34.0 * scale.max(0.55) * (0.60 + 0.40 * pc),
            // 对齐原版 `o.shadowOpacity * lerp(0.55, 1, pc) * clear`：静息全磨砂胶囊贴平无投影（0.0）
            shadow_alpha: sh_alpha * (0.55 + 0.45 * pc) * clear,
            material: GlassMaterial::Clear,
            dispersion: 0.12 * clear,
            bevel_ratio: 0.34 + 0.08 * pc,
            press_amount: pc,
            frost_amount: frost,
            // 对齐原版：全磨砂胶囊无内暗槽、高光衰减、无底缘焦散
            inner_shading: 0.85 * clear,
            rim_intensity: rim_base * (rim_rest_floor + (1.0 - rim_rest_floor) * clear),
            caustic_strength: (if light_mode { 0.08 } else { 0.055 }) * clear,
            outline_rgba,
            outline_width_px: outline_w,
            ..Default::default()
        }
    }

    /// 预设：输入框 / 搜索框 / 卡片 / 弹窗的细腻磨砂通透玻璃（带轻微边缘微描边）
    pub fn field_or_surface(radius: f32, tint_rgb: [f32; 3], tint_alpha: f32, blur: f32, light_mode: bool) -> Self {
        Self {
            corner_radii: [radius; 4],
            corner_radius: radius,
            blur_lod: blur,
            blur_edge: (blur * 0.65).max(1.2),
            refraction_px: 22.0,
            magnification: 0.0,
            rim_width_px: 28.0,
            tint: [tint_rgb[0], tint_rgb[1], tint_rgb[2], tint_alpha],
            saturation: if light_mode { 1.15 } else { 1.24 },
            luminance_roll_off: if light_mode { 0.0 } else { 0.14 },
            shadow_bleed_px: if light_mode { 28.0 } else { 32.0 },
            shadow_alpha: if light_mode { 0.12 } else { 0.26 },
            material: GlassMaterial::Clear,
            dispersion: 0.10,
            bevel_ratio: 0.36,
            press_amount: 0.0,
            frost_amount: 0.0,
            inner_shading: 0.65,
            rim_intensity: 0.52,
            caustic_strength: 0.06,
            outline_rgba: if light_mode {
                [0.0, 0.0, 0.0, 0.11]
            } else {
                [1.0, 1.0, 1.0, 0.16]
            },
            outline_width_px: 0.9,
            ..Default::default()
        }
    }

    /// 预设：Glisse Bezel 光学厚倒角玻璃（适用于 Carousel 端缘厚折射玻璃与高折光卡片）
    pub fn bezel_edge_glass(
        radius: f32,
        refraction_px: f32,
        dispersion: f32,
        tint: [f32; 4],
        light_mode: bool,
    ) -> Self {
        Self {
            corner_radii: [radius; 4],
            corner_radius: radius,
            blur_lod: 0.45,
            blur_edge: 1.6,
            refraction_px,
            magnification: 0.095,
            rim_width_px: 34.0,
            tint,
            saturation: if light_mode { 1.12 } else { 1.22 },
            luminance_roll_off: 0.0,
            shadow_bleed_px: 0.0,
            shadow_alpha: 0.0,
            material: GlassMaterial::Bezel,
            dispersion,
            bevel_ratio: 0.48,
            press_amount: 0.0,
            frost_amount: 0.0,
            inner_shading: 0.35,
            rim_intensity: 0.42,
            caustic_strength: 0.04,
            ..Default::default()
        }
    }
}

/// `SweepWaveParams::origin_mode` 高位标志：亮色表面专属渲染模式（Distortion Waves 2026-12-10 规范：
/// 彩度×0.6、模糊×0.35、尾迹×0.5、波缘细线与微粒转近黑、去除发白波核）
pub const SWEEP_FLAG_LIGHT_SURFACE: u32 = 0x0100;
/// `SweepWaveParams::origin_mode` 标志位：渲染当前新帧前先将上一帧合成结果快照至 `uPrevFrame`（供双内容波浪翻面转场）
pub const SWEEP_FLAG_CAPTURE_PREV: u32 = 0x0200;
/// `SweepWaveParams::origin_mode` 标志位：Pass 5 在波前采样旧帧 `uPrevFrame`、波后露出新帧并沿波峰柔边溶解
pub const SWEEP_FLAG_DISSOLVE_PREV: u32 = 0x0400;
/// `SweepWaveParams::origin_mode` 标志位：启用动态微粒系统（64 边缘 / 89 中心环形微粒）
pub const SWEEP_FLAG_PARTICLES: u32 = 0x0800;
/// `SweepWaveParams::origin_mode` 高 4 位：内置 7 色调色板 ID（0=自定义4色, 1=colorful, 2=green, 3=ocean, 4=sunset, 5=mono）
pub const SWEEP_PALETTE_SHIFT: u32 = 12;
pub const SWEEP_PALETTE_MASK: u32 = 0xF000;

/// 全屏液态色波转场参数（对应 `GlassSweep`）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SweepWaveParams {
    pub active: bool,
    /// 低字节：0=top, 1=bottom, 2=left, 3=right, 4=center(radial ring), 5=gather；
    /// 位 `0x0100` (`SWEEP_FLAG_LIGHT_SURFACE`)：亮色页面模式；
    /// 位 `0x0200` (`SWEEP_FLAG_CAPTURE_PREV`)：快照上一帧至 `uPrevFrame`；
    /// 位 `0x0400` (`SWEEP_FLAG_DISSOLVE_PREV`)：波前旧帧→波后新帧双内容转场；
    /// 位 `0x0800` (`SWEEP_FLAG_PARTICLES`)：动态微粒系统；
    /// 高 4 位 `0xF000` (`SWEEP_PALETTE_MASK`)：7 色调色板 ID（`0..=5`）。
    pub origin_mode: u32,
    /// 归一化/像素起点坐标
    pub origin_px: [f32; 2],
    /// 波峰推进进度 [0.0..1.0]
    pub progress: f32,
    /// 页面向起点/边缘聚集强度 [0.0..2.0]（发波前 Gather-before-leave 与 Mode 5 Gather 共用）
    pub lean: f32,
    /// 4 色色波（从波尾到波前：deep, vivid, light, pale；`colors[0][3]` 复用为 `dusk` 暗化强度）
    pub colors: [[f32; 4]; 4],
}

impl Default for SweepWaveParams {
    fn default() -> Self {
        Self {
            active: false,
            origin_mode: 0,
            origin_px: [720.0, 0.0],
            progress: 0.0,
            lean: 0.0,
            colors: [
                [0.09, 0.25, 0.78, 1.0], // deep cobalt
                [0.14, 0.58, 0.96, 1.0], // vivid azure
                [0.44, 0.84, 0.98, 1.0], // light glacier cyan
                [0.92, 0.98, 1.00, 1.0], // pale crystal foam
            ],
        }
    }
}

/// GPU SSBO 实例结构，必须与 shaders/liquid_glass.vert 中的 std430 布局严格一致（256 字节 = 16 x vec4）
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct GlassInstance {
    /// [0] [x, y, width, height] (物理像素)
    pub rect: [f32; 4],
    /// [1] [r_tl, r_tr, r_br, r_bl] (四角独立圆角)
    pub radii: [f32; 4],
    /// [2] [blur_center, blur_edge, refraction_px, magnification]
    pub params: [f32; 4],
    /// [3] [r, g, b, a]
    pub tint: [f32; 4],
    /// [4] [saturation, luminance_roll_off, shadow_bleed_px, shadow_alpha]
    pub extra: [f32; 4],
    /// [5] [material_mode (0=clear, 1=tinted, 2=bezel) + inner_depth(0..0.95), dispersion, bevel_ratio, press_amount]
    pub optics: [f32; 4],
    /// [6] [frost_amount, inner_shading, rim_intensity, caustic_strength]
    pub surface_fx: [f32; 4],
    /// [7] [press_light_local_x, press_light_local_y, press_light_radius_px, press_light_strength]
    pub light: [f32; 4],
    /// [8] [blob_dx, blob_dy, blob_half_w, blob_half_h]
    pub blob_rect: [f32; 4],
    /// [9] [blob_radius, blob_melt_k, neck_x, neck_width]
    pub blob_params: [f32; 4],
    /// [10..13] 4 枚 SDF 融液水滴 [dx, dy, radius, melt_k]
    pub drops: [[f32; 4]; 4],
    /// [14] [outline_r, outline_g, outline_b, outline_alpha]
    pub outline_rgba: [f32; 4],
    /// [15] [outline_width_px, stretch_x, stretch_y, glow_amount]
    pub misc: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GlassInstance>() == 256);

#[inline]
fn sanitize_f32(v: f32, lo: f32, hi: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        default
    }
}

impl SweepWaveParams {
    /// 设置或清除亮色页面标志位（`SWEEP_FLAG_LIGHT_SURFACE`）
    pub fn with_light_surface(mut self, light: bool) -> Self {
        if light {
            self.origin_mode |= SWEEP_FLAG_LIGHT_SURFACE;
        } else {
            self.origin_mode &= !SWEEP_FLAG_LIGHT_SURFACE;
        }
        self
    }

    pub fn is_light_surface(&self) -> bool {
        (self.origin_mode & SWEEP_FLAG_LIGHT_SURFACE) != 0
    }

    /// 设置或清除旧帧快照捕获位（`SWEEP_FLAG_CAPTURE_PREV`）
    pub fn with_capture_prev(mut self, capture: bool) -> Self {
        if capture {
            self.origin_mode |= SWEEP_FLAG_CAPTURE_PREV;
        } else {
            self.origin_mode &= !SWEEP_FLAG_CAPTURE_PREV;
        }
        self
    }

    pub fn wants_capture_prev(&self) -> bool {
        (self.origin_mode & SWEEP_FLAG_CAPTURE_PREV) != 0
    }

    /// 设置或清除旧帧→新帧波浪溶解位（`SWEEP_FLAG_DISSOLVE_PREV`）
    pub fn with_dissolve_prev(mut self, dissolve: bool) -> Self {
        if dissolve {
            self.origin_mode |= SWEEP_FLAG_DISSOLVE_PREV;
        } else {
            self.origin_mode &= !SWEEP_FLAG_DISSOLVE_PREV;
        }
        self
    }

    pub fn wants_dissolve_prev(&self) -> bool {
        (self.origin_mode & SWEEP_FLAG_DISSOLVE_PREV) != 0
    }

    /// 设置或清除动态微粒开关位（`SWEEP_FLAG_PARTICLES`）
    pub fn with_particles(mut self, enabled: bool) -> Self {
        if enabled {
            self.origin_mode |= SWEEP_FLAG_PARTICLES;
        } else {
            self.origin_mode &= !SWEEP_FLAG_PARTICLES;
        }
        self
    }

    pub fn has_particles(&self) -> bool {
        (self.origin_mode & SWEEP_FLAG_PARTICLES) != 0
    }

    /// 指定 7 色内置调色板 ID（`0`=自定义4色, `1`=colorful, `2`=green, `3`=ocean, `4`=sunset, `5`=mono）
    pub fn with_palette_id(mut self, id: u8) -> Self {
        let clamped = (id.min(5) as u32) << SWEEP_PALETTE_SHIFT;
        self.origin_mode = (self.origin_mode & !SWEEP_PALETTE_MASK) | clamped;
        self
    }

    pub fn palette_id(&self) -> u8 {
        (((self.origin_mode & SWEEP_PALETTE_MASK) >> SWEEP_PALETTE_SHIFT) as u8).min(5)
    }

    pub fn base_origin_mode(&self) -> u32 {
        (self.origin_mode & 0xFF).min(5)
    }

    /// 消毒来自不可信 Wayland 客户端的色波参数（过滤 NaN/Inf 并限定合理物理区间）
    pub fn sanitized(self) -> Self {
        let base_mode = (self.origin_mode & 0xFF).min(5);
        let flags = self.origin_mode
            & (SWEEP_FLAG_LIGHT_SURFACE
                | SWEEP_FLAG_CAPTURE_PREV
                | SWEEP_FLAG_DISSOLVE_PREV
                | SWEEP_FLAG_PARTICLES);
        let palette = ((((self.origin_mode & SWEEP_PALETTE_MASK) >> SWEEP_PALETTE_SHIFT).min(5))
            << SWEEP_PALETTE_SHIFT)
            & SWEEP_PALETTE_MASK;
        Self {
            active: self.active,
            origin_mode: base_mode | flags | palette,
            origin_px: [
                sanitize_f32(self.origin_px[0], -32768.0, 32768.0, 0.0),
                sanitize_f32(self.origin_px[1], -32768.0, 32768.0, 0.0),
            ],
            progress: sanitize_f32(self.progress, 0.0, 2.0, 0.0),
            lean: sanitize_f32(self.lean, -2.0, 2.0, 0.0),
            colors: self.colors.map(|c| {
                [
                    sanitize_f32(c[0], 0.0, 1.0, 0.0),
                    sanitize_f32(c[1], 0.0, 1.0, 0.0),
                    sanitize_f32(c[2], 0.0, 1.0, 0.0),
                    sanitize_f32(c[3], 0.0, 1.0, 0.0),
                ]
            }),
        }
    }
}

impl GlassInstance {
    pub fn from_rect_and_style(rect: [f32; 4], style: GlassStyle) -> Self {
        let mode = match style.material {
            GlassMaterial::Clear => 0.0,
            GlassMaterial::Tinted => 1.0,
            GlassMaterial::Bezel => 2.0,
        };
        let safe_rect = [
            sanitize_f32(rect[0], -32768.0, 32768.0, 0.0),
            sanitize_f32(rect[1], -32768.0, 32768.0, 0.0),
            sanitize_f32(rect[2], 0.0, 16384.0, 0.0),
            sanitize_f32(rect[3], 0.0, 16384.0, 0.0),
        ];
        // 若调用方仅修改了 corner_radius 而未更新 corner_radii，自动同步
        let raw_radii =
            if style.corner_radii == [20.0; 4] && (style.corner_radius - 20.0).abs() > 1e-4 {
                [style.corner_radius; 4]
            } else {
                style.corner_radii
            };
        let radii = raw_radii.map(|r| sanitize_f32(r, 0.0, 4096.0, 0.0));
        let drops = style.droplets.map(|d| {
            [
                sanitize_f32(d.dx, -4096.0, 4096.0, 0.0),
                sanitize_f32(d.dy, -4096.0, 4096.0, 0.0),
                sanitize_f32(d.radius, 0.0, 256.0, 0.0),
                sanitize_f32(d.melt_k, 0.0, 256.0, 0.0),
            ]
        });
        Self {
            rect: safe_rect,
            radii,
            params: [
                sanitize_f32(style.blur_lod, 0.0, 16.0, 0.0),
                sanitize_f32(style.blur_edge, 0.0, 16.0, 0.0),
                sanitize_f32(style.refraction_px, 0.0, 256.0, 0.0),
                sanitize_f32(style.magnification, 0.0, 4.0, 0.0),
            ],
            tint: [
                sanitize_f32(style.tint[0], 0.0, 1.0, 1.0),
                sanitize_f32(style.tint[1], 0.0, 1.0, 1.0),
                sanitize_f32(style.tint[2], 0.0, 1.0, 1.0),
                sanitize_f32(style.tint[3], 0.0, 1.0, 0.0),
            ],
            extra: [
                sanitize_f32(style.saturation, 0.0, 4.0, 1.0),
                sanitize_f32(style.luminance_roll_off, 0.0, 4.0, 0.0),
                sanitize_f32(style.shadow_bleed_px, 0.0, 256.0, 0.0),
                sanitize_f32(style.shadow_alpha, 0.0, 1.0, 0.0),
            ],
            optics: [
                mode + sanitize_f32(style.inner_depth, 0.0, 0.95, 0.0),
                sanitize_f32(style.dispersion, 0.0, 2.0, 0.0),
                sanitize_f32(style.bevel_ratio, 0.0, 1.0, 0.42),
                sanitize_f32(style.press_amount, 0.0, 1.0, 0.0),
            ],
            surface_fx: [
                sanitize_f32(style.frost_amount, 0.0, 1.0, 0.0),
                sanitize_f32(style.inner_shading, 0.0, 4.0, 1.0),
                sanitize_f32(style.rim_intensity, 0.0, 4.0, 0.58),
                sanitize_f32(style.caustic_strength, 0.0, 4.0, 0.085),
            ],
            light: [
                sanitize_f32(style.press_light[0], -4096.0, 4096.0, 0.0),
                sanitize_f32(style.press_light[1], -4096.0, 4096.0, 0.0),
                sanitize_f32(style.press_light[2], 0.0, 1024.0, 0.0),
                sanitize_f32(style.press_light[3], 0.0, 4.0, 0.0),
            ],
            blob_rect: [
                sanitize_f32(style.blob.dx, -4096.0, 4096.0, 0.0),
                sanitize_f32(style.blob.dy, -4096.0, 4096.0, 0.0),
                sanitize_f32(style.blob.width, 0.0, 8192.0, 0.0) * 0.5,
                sanitize_f32(style.blob.height, 0.0, 8192.0, 0.0) * 0.5,
            ],
            blob_params: [
                sanitize_f32(style.blob.radius, 0.0, 4096.0, 0.0),
                sanitize_f32(style.blob.melt_k, 0.0, 256.0, 0.0),
                sanitize_f32(style.blob.neck_x, -4096.0, 4096.0, 0.0),
                sanitize_f32(style.blob.neck_width, 0.0, 4096.0, 0.0),
            ],
            drops,
            outline_rgba: [
                sanitize_f32(style.outline_rgba[0], 0.0, 1.0, 1.0),
                sanitize_f32(style.outline_rgba[1], 0.0, 1.0, 1.0),
                sanitize_f32(style.outline_rgba[2], 0.0, 1.0, 1.0),
                sanitize_f32(style.outline_rgba[3], 0.0, 1.0, 0.0),
            ],
            misc: [
                sanitize_f32(style.outline_width_px, 0.0, 32.0, 0.0),
                sanitize_f32(style.stretch[0], 0.25, 4.0, 1.0),
                sanitize_f32(style.stretch[1], 0.25, 4.0, 1.0),
                sanitize_f32(style.glow_amount, 0.0, 4.0, 0.0),
            ],
        }
    }

    /// 返回包含全部水滴、第二融合体、外扩双层阴影与折射采样边界的物理包围盒 [x, y, width, height]
    pub fn expanded_bounds(&self) -> [f32; 4] {
        let cx = self.rect[0] + self.rect[2] * 0.5;
        let cy = self.rect[1] + self.rect[3] * 0.5;
        let mut min_x = -self.rect[2] * 0.5;
        let mut min_y = -self.rect[3] * 0.5;
        let mut max_x = self.rect[2] * 0.5;
        let mut max_y = self.rect[3] * 0.5;

        if self.blob_params[1] > 0.0 && self.blob_rect[2] > 0.0 && self.blob_rect[3] > 0.0 {
            let pad = self.blob_params[1] * 0.5;
            min_x = min_x.min(self.blob_rect[0] - self.blob_rect[2] - pad);
            min_y = min_y.min(self.blob_rect[1] - self.blob_rect[3] - pad);
            max_x = max_x.max(self.blob_rect[0] + self.blob_rect[2] + pad);
            max_y = max_y.max(self.blob_rect[1] + self.blob_rect[3] + pad);
        }

        for d in &self.drops {
            if d[2] > 0.0 {
                let r = d[2] + d[3] * 0.5;
                min_x = min_x.min(d[0] - r);
                min_y = min_y.min(d[1] - r);
                max_x = max_x.max(d[0] + r);
                max_y = max_y.max(d[1] + r);
            }
        }

        let sx = self.misc[1].max(1.0);
        let sy = self.misc[2].max(1.0);
        min_x *= sx;
        max_x *= sx;
        min_y *= sy;
        max_y *= sy;

        let bleed = self.extra[2].max(self.params[2]).max(2.0) + 4.0;
        let bottom_extra = (self.extra[2] * 0.65).max(8.0);
        let x0 = cx + min_x - bleed;
        let y0 = cy + min_y - bleed;
        let x1 = cx + max_x + bleed;
        let y1 = cy + max_y + bleed + bottom_extra;
        [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_instance_inner_depth_packing_and_sanitization() {
        assert_eq!(std::mem::size_of::<GlassInstance>(), 256);

        // 1. 默认 inner_depth == 0.0 与历史版本位等价
        for (mat, expected_base) in [
            (GlassMaterial::Clear, 0.0f32),
            (GlassMaterial::Tinted, 1.0f32),
            (GlassMaterial::Bezel, 2.0f32),
        ] {
            let st = GlassStyle {
                material: mat,
                ..Default::default()
            };
            let inst = GlassInstance::from_rect_and_style([10.0, 20.0, 120.0, 80.0], st);
            assert_eq!(inst.optics[0], expected_base);

            let st_depth = st.with_inner_depth(0.56);
            let inst_d = GlassInstance::from_rect_and_style([10.0, 20.0, 120.0, 80.0], st_depth);
            let mode_f = (inst_d.optics[0] + 1e-4).floor();
            let decoded_k = inst_d.optics[0] - mode_f;
            assert_eq!(mode_f, expected_base);
            assert!((decoded_k - 0.56).abs() < 1e-5);
        }

        // 2. 不可信输入 NaN / Inf / 负值 / 超 1.0 必须被消毒至 [0.0, 0.95]，绝不污染材质整数位
        for (raw, expected_k) in [
            (f32::NAN, 0.0f32),
            (f32::INFINITY, 0.0f32),
            (f32::NEG_INFINITY, 0.0f32),
            (-2.0, 0.0f32),
            (3.7, 0.95f32),
        ] {
            let st = GlassStyle {
                material: GlassMaterial::Tinted,
                inner_depth: raw,
                ..Default::default()
            };
            let inst = GlassInstance::from_rect_and_style([0.0, 0.0, 100.0, 60.0], st);
            let mode_f = (inst.optics[0] + 1e-4).floor();
            let decoded_k = inst.optics[0] - mode_f;
            assert_eq!(mode_f, 1.0);
            assert!((decoded_k - expected_k).abs() < 1e-5);
        }
    }
}
