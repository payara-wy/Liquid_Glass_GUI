//! 主题配色、矩形几何与双层帧缓冲上下文（Underlay 可折射层 + Glass 面板 + Overlay 前景层）

use smithay_liquid_glass::{GlassStyle, PendingGlassPanel, SweepWaveParams};
use tiny_skia::{Color, Pixmap};

use crate::canvas::KitPainter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassThemeMode {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    #[default]
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconPosition {
    #[default]
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelSide {
    Left,
    #[default]
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PopupOver {
    #[default]
    Center,
    Edge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PopupFrom {
    #[default]
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PopupSide {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSize {
    Sm,
    Md,
    Lg,
    Xl,
}

impl ControlSize {
    /// `GlassButton` / `GlassInput` / `GlassButtonGroup`: 32, 40, 48, 64 px
    pub fn button_height(self) -> f32 {
        match self {
            Self::Sm => 32.0,
            Self::Md => 40.0,
            Self::Lg => 48.0,
            Self::Xl => 64.0,
        }
    }

    /// `GlassTabs`: 28, 32, 40 px (+ padding)
    pub fn tab_height(self) -> f32 {
        match self {
            Self::Sm => 32.0,
            Self::Md => 38.0,
            Self::Lg | Self::Xl => 46.0,
        }
    }

    /// `GlassSlideToConfirm`: 40, 48, 56, 96 px
    pub fn slide_height(self) -> f32 {
        match self {
            Self::Sm => 40.0,
            Self::Md => 48.0,
            Self::Lg => 56.0,
            Self::Xl => 84.0,
        }
    }

    /// `RangeSlider`: track height 8, 12, 18, 26 px
    pub fn slider_track_height(self) -> f32 {
        match self {
            Self::Sm => 8.0,
            Self::Md => 12.0,
            Self::Lg => 18.0,
            Self::Xl => 26.0,
        }
    }

    /// `Switch`: track height 22, 28, 36 px
    pub fn switch_height(self) -> f32 {
        match self {
            Self::Sm => 22.0,
            Self::Md => 28.0,
            Self::Lg | Self::Xl => 36.0,
        }
    }

    /// `Checkbox`: box size 18, 22, 28 px
    pub fn checkbox_size(self) -> f32 {
        match self {
            Self::Sm => 18.0,
            Self::Md => 22.0,
            Self::Lg | Self::Xl => 28.0,
        }
    }

    /// `GlassInput`: 32, 40, 48 px
    pub fn input_height(self) -> f32 {
        match self {
            Self::Sm => 32.0,
            Self::Md => 40.0,
            Self::Lg | Self::Xl => 48.0,
        }
    }

    pub fn font_size(self) -> f32 {
        match self {
            Self::Sm => 13.0,
            Self::Md => 14.5,
            Self::Lg => 16.0,
            Self::Xl => 19.5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassPalette {
    pub mode: GlassThemeMode,
    pub ink_primary: Color,
    pub ink_secondary: Color,
    pub ink_muted: Color,
    pub accent_blue: [f32; 3],
    pub accent_green: [f32; 3],
    pub accent_red: [f32; 3],
    pub accent_orange: [f32; 3],
    pub accent_indigo: [f32; 3],
    pub accent_pink: [f32; 3],
    pub track_bg: Color,
    pub track_border: Color,
    pub divider: Color,
    pub scrim: Color,
}

impl GlassPalette {
    pub fn light() -> Self {
        Self {
            mode: GlassThemeMode::Light,
            ink_primary: Color::from_rgba8(18, 22, 28, 242),
            ink_secondary: Color::from_rgba8(68, 76, 88, 220),
            ink_muted: Color::from_rgba8(116, 124, 138, 210),
            accent_blue: [0.196, 0.569, 1.00], // #3291FF
            accent_green: [0.204, 0.780, 0.349], // #34C759
            accent_red: [1.00, 0.176, 0.333], // #FF2D55
            accent_orange: [1.00, 0.584, 0.00], // #FF9500
            accent_indigo: [0.369, 0.361, 0.902], // #5E5CE6
            accent_pink: [1.00, 0.216, 0.373], // #FF375F
            track_bg: Color::from_rgba8(120, 128, 142, 62),
            track_border: Color::from_rgba8(15, 23, 42, 26),
            divider: Color::from_rgba8(15, 23, 42, 32),
            scrim: Color::from_rgba8(15, 23, 42, 118),
        }
    }

    pub fn dark() -> Self {
        Self {
            mode: GlassThemeMode::Dark,
            ink_primary: Color::from_rgba8(244, 248, 255, 244),
            ink_secondary: Color::from_rgba8(190, 204, 224, 220),
            ink_muted: Color::from_rgba8(136, 152, 174, 200),
            accent_blue: [0.039, 0.518, 1.00], // #0A84FF
            accent_green: [0.188, 0.820, 0.345], // #30D158
            accent_red: [1.00, 0.271, 0.227], // #FF453A
            accent_orange: [1.00, 0.624, 0.039], // #FF9F0A
            accent_indigo: [0.46, 0.45, 0.96],
            accent_pink: [1.00, 0.216, 0.373],
            track_bg: Color::from_rgba8(255, 255, 255, 42),
            track_border: Color::from_rgba8(255, 255, 255, 34),
            divider: Color::from_rgba8(255, 255, 255, 36),
            scrim: Color::from_rgba8(2, 6, 14, 158),
        }
    }

    pub fn is_light(&self) -> bool {
        self.mode == GlassThemeMode::Light
    }

    pub fn clear_glass_tint(&self) -> [f32; 3] {
        if self.is_light() {
            [1.0, 1.0, 1.0]
        } else {
            [0.86, 0.93, 1.0]
        }
    }
}

/// 判断线性/sRGB 颜色是否为浅色（供 Tinted 按钮与徽章自动选择深墨或纯白前景字）
pub fn is_light_rgb(rgb: [f32; 3]) -> bool {
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    luma > 0.62
}

pub fn contrast_ink_for_rgb(rgb: [f32; 3], alpha: u8) -> Color {
    if is_light_rgb(rgb) {
        Color::from_rgba8(18, 22, 28, alpha)
    } else {
        Color::from_rgba8(252, 253, 255, alpha)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }

    pub fn scaled_from_center(&self, sx: f32, sy: f32) -> Self {
        let nw = self.w * sx;
        let nh = self.h * sy;
        Self {
            x: self.x - (nw - self.w) * 0.5,
            y: self.y - (nh - self.h) * 0.5,
            w: nw,
            h: nh,
        }
    }
}

pub fn rgba_from_rgb(rgb: [f32; 3], a: u8) -> Color {
    Color::from_rgba8(
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        a,
    )
}

/// 一帧完整的四层输出构建器：
/// - `underlay`: 绘制在液态玻璃下方（滑轨/开关轨道/跑马灯文字/滚轮文字/装饰圆盘/弹窗暗幕），交由 Vulkan Pass 1+2 合成后被 Pass 3 液态玻璃真实折射模糊
/// - `inner`: 可选「玻璃夹层」清晰透明图标层（`z_glass_shell_v1` v4 `uInnerContent`），不进 13-Tap 模糊金字塔，在玻璃内部按深度系数 `k` 独立清晰折射并位于顶层菲涅尔高光之下
/// - `panels`: 提交至 `z_glass_surface_v1` v4 的物理液态玻璃实例（单次 Instanced Draw）
/// - `overlay`: 绘制在液态玻璃上方的未折射锐利文字与顶层叠加元素（Pass 4）
/// - `sweep`: 可选全屏四色液态折射波（Pass 5）
pub struct GlassFrameBuilder<'a> {
    pub palette: GlassPalette,
    pub painter: &'a mut KitPainter,
    pub underlay: &'a mut Pixmap,
    pub inner: Option<&'a mut Pixmap>,
    pub overlay: &'a mut Pixmap,
    pub panels: &'a mut Vec<PendingGlassPanel>,
    pub sweep: &'a mut Option<SweepWaveParams>,
    pub pointer_pos: (f32, f32),
}

impl<'a> GlassFrameBuilder<'a> {
    pub fn push_glass(&mut self, rect: RectF, style: GlassStyle) {
        self.panels.push(PendingGlassPanel {
            x: rect.x,
            y: rect.y,
            width: rect.w,
            height: rect.h,
            style,
        });
    }

    pub fn set_sweep(&mut self, params: SweepWaveParams) {
        *self.sweep = Some(params);
    }

    /// 返回当前帧是否启用了独立「玻璃夹层」纹理（`inner.is_some()`）
    #[inline]
    pub fn has_inner_layer(&self) -> bool {
        self.inner.is_some()
    }

    /// 返回内嵌图标绘制目标位图（已启用 `inner` 则指向 `inner`，否则无缝回退至 `overlay`）
    #[inline]
    pub fn icon_layer(&mut self) -> &mut Pixmap {
        match self.inner.as_deref_mut() {
            Some(inner) => inner,
            None => self.overlay,
        }
    }

    /// 返回 `(painter, icon_pixmap)` 拆分可变借用：已启用 `inner` 时指向 `inner`，否则回退至 `overlay`
    #[inline]
    pub fn icon_painter(&mut self) -> (&mut KitPainter, &mut Pixmap) {
        let px = match self.inner.as_deref_mut() {
            Some(inner) => inner,
            None => self.overlay,
        };
        (self.painter, px)
    }
}
