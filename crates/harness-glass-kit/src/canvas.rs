//! 共享 2D 矢量与排版画笔（`tiny-skia` + `cosmic-text`），服务于 Underlay（玻璃下层）与 Overlay（玻璃上层）

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use cosmic_text::{
    fontdb, Attrs, Buffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache,
    Weight,
};
use smithay_liquid_glass::FontLoadMode;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint,
    Path, PathBuilder, Pixmap, Point, SpreadMode, Stroke, Transform,
};

use crate::theme::RectF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Play,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowUpRight,
    ChevronUp,
    ChevronDown,
    ChevronRight,
    Search,
    CloseX,
    Check,
    SunCloud,
    Sun,
    Moon,
    Bell,
    Calendar,
    Archive,
    Flag,
    Trash,
    Share,
    Clock,
    Plus,
    Minus,
    Copy,
    Folder,
    Sliders,
    Sparkles,
    Layers,
    Grid,
    List,
    Rows,
    Ellipsis,
    Mail,
    Users,
    Zap,
    Info,
    Warning,
    Flame,
    Locate,
    Pencil,
    Heart,
    Download,
    Headphones,
    Smartphone,
    Watch,
    RotateCcw,
}

/// `KitPainter` 排版与缓存性能配置（支持环境变量覆盖与按档位调优）
#[derive(Debug, Clone)]
pub struct KitPainterConfig {
    pub font_mode: FontLoadMode,
    /// 文本光栅化 Alpha Mask LRU 缓存内存上限（MB，默认 32MB；1 字节/像素等价于 128MB RGBA 覆盖率）
    pub text_cache_mb: usize,
    /// 启动时预热常用 SF Pro 字形进入 `SwashCache`，消除首次展开弹层/滚轮卡顿
    pub prewarm_glyphs: bool,
}

impl Default for KitPainterConfig {
    fn default() -> Self {
        Self {
            font_mode: FontLoadMode::SfProFast,
            text_cache_mb: 32,
            prewarm_glyphs: true,
        }
    }
}

impl KitPainterConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(v) = std::env::var("LIQUID_GLASS_FONT_MODE") {
            cfg.font_mode = FontLoadMode::from_str_lossy(&v);
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_TEXT_CACHE_MB") {
            if let Ok(mb) = v.trim().parse::<usize>() {
                cfg.text_cache_mb = mb.clamp(4, 256);
            }
        }
        if let Ok(v) = std::env::var("LIQUID_GLASS_PREWARM_GLYPHS") {
            cfg.prewarm_glyphs =
                !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
        }
        cfg
    }
}

/// 文本光栅化缓存统计（用于性能基准与调优观测）
#[derive(Debug, Clone, Copy, Default)]
pub struct TextCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
    pub bytes: usize,
    pub width_cache_entries: usize,
}

use std::cell::Cell;

thread_local! {
    static ACTIVE_RENDER_SCALE: Cell<f32> = const { Cell::new(1.0) };
}

/// 读取当前线程激活的 HiDPI 物理像素缩放系数（`1.0..=8.0`）
#[inline]
pub fn current_render_scale() -> f32 {
    ACTIVE_RENDER_SCALE.with(|c| c.get())
}

/// RAII 作用域 HiDPI 渲染缩放守卫：离开作用域自动恢复原缩放系数，保证嵌套调用与并发测试零污染。
pub struct RenderScaleGuard {
    prev: f32,
}

impl Drop for RenderScaleGuard {
    fn drop(&mut self) {
        ACTIVE_RENDER_SCALE.with(|c| c.set(self.prev));
    }
}

/// 在当前线程作用域内启用 HiDPI 原生物理像素渲染缩放（`1.0..=8.0`）。
pub fn push_render_scale(scale: f32) -> RenderScaleGuard {
    let clamped = if scale.is_finite() {
        scale.clamp(1.0, 8.0)
    } else {
        1.0
    };
    let prev = ACTIVE_RENDER_SCALE.with(|c| c.replace(clamped));
    RenderScaleGuard { prev }
}

#[inline]
fn current_scale_transform() -> Transform {
    let s = current_render_scale();
    if (s - 1.0).abs() < 1e-4 {
        Transform::identity()
    } else {
        Transform::from_scale(s, s)
    }
}

#[inline]
fn hash_text_lookup(
    text: &str,
    font_size_tenth: u16,
    bold: bool,
    optical_display: bool,
    max_w_px: u32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in text.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= (font_size_tenth as u64)
        | ((bold as u64) << 16)
        | ((optical_display as u64) << 17)
        | ((max_w_px as u64) << 24);
    h = h.wrapping_mul(0x100000001b3);
    h
}

#[inline]
fn div255_round(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TextCacheKey {
    text: String,
    font_size_tenth: u16,
    bold: bool,
    optical_display: bool,
    max_w_px: u32,
}

#[derive(Debug, Clone)]
struct CachedTextMask {
    min_x: i32,
    min_y: i32,
    width: u32,
    height: u32,
    /// 紧凑 1B/px 字形覆盖率蒙版（颜色无关，淡入淡出/深浅主题切换 100% 复用！）
    alpha: Vec<u8>,
    /// Second-Chance / Clock LRU 访问位：命中时 O(1) 置位（零队列搬移与堆分配），淘汰时给予热点条目二次机会
    referenced: bool,
}

struct TextMaskLru {
    buckets: HashMap<u64, Vec<(TextCacheKey, CachedTextMask)>>,
    order: VecDeque<(u64, TextCacheKey)>,
    entry_count: usize,
    bytes: usize,
    budget_bytes: usize,
    hits: u64,
    misses: u64,
}

impl TextMaskLru {
    fn new(budget_mb: usize) -> Self {
        Self {
            buckets: HashMap::with_capacity(256),
            order: VecDeque::with_capacity(256),
            entry_count: 0,
            bytes: 0,
            budget_bytes: budget_mb.max(1) * 1024 * 1024,
            hits: 0,
            misses: 0,
        }
    }

    /// 零堆分配查询：仅按 `&str` 哈希并精确比对，命中时零 `String::clone` 且 O(1) 刷新 Clock LRU 访问位！
    fn get_borrowed(
        &mut self,
        text: &str,
        font_size_tenth: u16,
        bold: bool,
        optical_display: bool,
        max_w_px: u32,
    ) -> Option<&CachedTextMask> {
        let h = hash_text_lookup(text, font_size_tenth, bold, optical_display, max_w_px);
        if let Some(bucket) = self.buckets.get_mut(&h) {
            for (k, v) in bucket.iter_mut() {
                if k.font_size_tenth == font_size_tenth
                    && k.bold == bold
                    && k.optical_display == optical_display
                    && k.max_w_px == max_w_px
                    && k.text == text
                {
                    v.referenced = true;
                    self.hits += 1;
                    return Some(v);
                }
            }
        }
        self.misses += 1;
        None
    }

    fn get_borrowed_no_stats(
        &self,
        text: &str,
        font_size_tenth: u16,
        bold: bool,
        optical_display: bool,
        max_w_px: u32,
    ) -> Option<&CachedTextMask> {
        let h = hash_text_lookup(text, font_size_tenth, bold, optical_display, max_w_px);
        if let Some(bucket) = self.buckets.get(&h) {
            for (k, v) in bucket {
                if k.font_size_tenth == font_size_tenth
                    && k.bold == bold
                    && k.optical_display == optical_display
                    && k.max_w_px == max_w_px
                    && k.text == text
                {
                    return Some(v);
                }
            }
        }
        None
    }

    fn insert(&mut self, key: TextCacheKey, mut val: CachedTextMask) {
        let entry_bytes = val.alpha.len() + key.text.len() + 64;
        if entry_bytes > self.budget_bytes {
            return;
        }
        val.referenced = true;
        while self.bytes + entry_bytes > self.budget_bytes {
            let Some((old_h, old_key)) = self.order.pop_front() else {
                break;
            };
            let mut give_second_chance = false;
            if let Some(bucket) = self.buckets.get_mut(&old_h) {
                if let Some(pos) = bucket.iter().position(|(k, _)| k == &old_key) {
                    if bucket[pos].1.referenced {
                        bucket[pos].1.referenced = false;
                        give_second_chance = true;
                    } else {
                        let (rk, rv) = bucket.swap_remove(pos);
                        let removed = rv.alpha.len() + rk.text.len() + 64;
                        self.bytes = self.bytes.saturating_sub(removed);
                        self.entry_count = self.entry_count.saturating_sub(1);
                    }
                }
                if bucket.is_empty() {
                    self.buckets.remove(&old_h);
                }
            }
            if give_second_chance {
                self.order.push_back((old_h, old_key));
            }
        }
        let h = hash_text_lookup(
            &key.text,
            key.font_size_tenth,
            key.bold,
            key.optical_display,
            key.max_w_px,
        );
        let bucket = self.buckets.entry(h).or_default();
        if let Some((_, prev)) = bucket.iter_mut().find(|(k, _)| k == &key) {
            let removed = prev.alpha.len() + key.text.len() + 64;
            self.bytes = self.bytes.saturating_sub(removed);
            *prev = val;
        } else {
            self.order.push_back((h, key.clone()));
            bucket.push((key, val));
            self.entry_count += 1;
        }
        self.bytes += entry_bytes;
    }
}

type WidthCacheBucket = Vec<((String, u16, bool), f32)>;

pub struct KitPainter {
    font_system: FontSystem,
    swash_cache: SwashCache,
    text_family: Option<String>,
    display_family: Option<String>,
    system_fallback_loaded: bool,
    prewarm_enabled: bool,
    prewarmed_scale_q: u16,
    width_cache: HashMap<u64, WidthCacheBucket>,
    width_cache_count: usize,
    text_cache: TextMaskLru,
}

impl Default for KitPainter {
    fn default() -> Self {
        Self::new()
    }
}

impl KitPainter {
    pub fn new() -> Self {
        Self::with_config(KitPainterConfig::from_env())
    }

    /// 使用指定性能配置构造 `KitPainter`：
    /// - `SfProFast` 模式直接加载核心 SF Pro `.otf`（跳过全系统字体扫描，冷启动 < 10ms），遇 CJK/特殊字符时自动懒加载系统回退字体；
    /// - `prewarm_glyphs` 预热常用字号与 ASCII/标点进 `SwashCache`，彻底消灭首开弹层卡顿；
    /// - `text_cache_mb` 启用颜色无关 Alpha Coverage LRU 缓存，动效帧零重复排版光栅化。
    pub fn with_config(cfg: KitPainterConfig) -> Self {
        let mut db = fontdb::Database::new();

        let mut candidate_dirs: Vec<PathBuf> = Vec::new();
        if let Ok(env_dir) = std::env::var("LIQUID_GLASS_FONT_DIR") {
            if !env_dir.trim().is_empty() {
                candidate_dirs.push(PathBuf::from(env_dir));
            }
        }
        candidate_dirs.push(PathBuf::from("assets/fonts"));
        if let Ok(home) = std::env::var("HOME") {
            candidate_dirs.push(PathBuf::from(&home).join(".local/share/fonts/SFPro"));
            candidate_dirs.push(PathBuf::from(home).join(".local/share/fonts"));
        }
        candidate_dirs.push(PathBuf::from("/usr/share/fonts/SFPro"));
        candidate_dirs.push(PathBuf::from("/usr/local/share/fonts/SFPro"));

        // 优先直接定位核心 4 份 SF Pro 光学字重文件（Regular + Semibold × Text/Display），极速冷启动！
        const CORE_SF_PRO_FILES: &[&str] = &[
            "SF-Pro-Text-Regular.otf",
            "SF-Pro-Text-Semibold.otf",
            "SF-Pro-Display-Regular.otf",
            "SF-Pro-Display-Semibold.otf",
            "SF-Pro.ttf",
        ];
        let mut loaded_core = 0usize;
        for dir in &candidate_dirs {
            if !dir.is_dir() {
                continue;
            }
            for file in CORE_SF_PRO_FILES {
                let p = dir.join(file);
                if p.is_file() && db.load_font_file(&p).is_ok() {
                    loaded_core += 1;
                }
            }
            if loaded_core >= 2 {
                break;
            }
        }

        let mut system_fallback_loaded = false;
        if loaded_core == 0 || cfg.font_mode == FontLoadMode::SfProWithSystemFallback {
            db.load_system_fonts();
            system_fallback_loaded = true;
        }

        let locale = sys_locale_or_en();
        let mut font_system = FontSystem::new_with_locale_and_db(locale, db);

        let has_family = |fs: &FontSystem, target: &str| -> bool {
            fs.db().faces().any(|face| {
                face.families
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(target))
            })
        };

        let text_family = if has_family(&font_system, "SF Pro Text") {
            Some("SF Pro Text".to_string())
        } else if has_family(&font_system, "SF Pro") {
            Some("SF Pro".to_string())
        } else {
            None
        };

        let display_family = if has_family(&font_system, "SF Pro Display") {
            Some("SF Pro Display".to_string())
        } else if has_family(&font_system, "SF Pro") {
            Some("SF Pro".to_string())
        } else {
            text_family.clone()
        };

        if let Some(ref fam) = text_family {
            font_system.db_mut().set_sans_serif_family(fam);
        }

        let mut painter = Self {
            font_system,
            swash_cache: SwashCache::new(),
            text_family,
            display_family,
            system_fallback_loaded,
            prewarm_enabled: cfg.prewarm_glyphs,
            prewarmed_scale_q: 0,
            width_cache: HashMap::with_capacity(256),
            width_cache_count: 0,
            text_cache: TextMaskLru::new(cfg.text_cache_mb),
        };

        if cfg.prewarm_glyphs {
            painter.prewarm_common_glyphs_at_scale(1.0);
        }
        painter
    }

    /// 返回当前生效的 HiDPI 渲染缩放系数（`1.0..=8.0`）
    #[inline]
    pub fn scale(&self) -> f32 {
        current_render_scale()
    }

    /// 在当前帧作用域内激活 HiDPI 物理像素缩放（如 2.0× Retina）：
    /// - 首次切换至新缩放系数时自动预热常用字号的高分辨率字形；
    /// - 返回 RAII `RenderScaleGuard`，离开作用域自动恢复原缩放系数，不持有 `&mut self` 借用。
    pub fn push_scale(&mut self, scale: f32) -> RenderScaleGuard {
        let s = if scale.is_finite() {
            scale.clamp(1.0, 8.0)
        } else {
            1.0
        };
        if self.prewarm_enabled {
            let sq = (s * 100.0).round() as u16;
            if sq != self.prewarmed_scale_q {
                self.prewarm_common_glyphs_at_scale(s);
            }
        }
        push_render_scale(s)
    }

    /// 预热核心 UI 字号与高频字符进 `SwashCache`，避免首次交互时同步光栅化引起帧抖动
    pub fn prewarm_common_glyphs(&mut self) {
        self.prewarm_common_glyphs_at_scale(current_render_scale());
    }

    fn prewarm_common_glyphs_at_scale(&mut self, scale: f32) {
        const SAMPLE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 .,:/-·…→°⌘+%@!?()";
        let s = scale.clamp(1.0, 8.0);
        let white = TextColor::rgba(255, 255, 255, 255);
        for &(logical_sz, bold) in &[
            (11.0f32, false),
            (12.0, false),
            (13.0, false),
            (13.5, true),
            (14.0, true),
            (16.0, true),
            (28.0, true),
        ] {
            let phys_sz = logical_sz * s;
            let attrs = Self::make_attrs_optical(
                &self.text_family,
                &self.display_family,
                logical_sz >= 20.0,
                bold,
            );
            let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(phys_sz, phys_sz * 1.24));
            buffer.set_size(&mut self.font_system, Some(2000.0 * s), Some(phys_sz * 2.0));
            buffer.set_text(&mut self.font_system, SAMPLE, attrs, Shaping::Advanced);
            buffer.shape_until_scroll(&mut self.font_system, false);
            buffer.draw(&mut self.font_system, &mut self.swash_cache, white, |_, _, _, _, _| {});
        }
        self.prewarmed_scale_q = (s * 100.0).round() as u16;
    }

    /// 按需懒加载系统回退字体（当 `SfProFast` 模式首次遇到 CJK 或扩展 Unicode 符号时触发一次）
    #[inline]
    fn ensure_fallback_for_text(&mut self, text: &str) {
        if !self.system_fallback_loaded && text.chars().any(|c| c as u32 > 0x2FFF) {
            self.font_system.db_mut().load_system_fonts();
            if let Some(ref fam) = self.text_family {
                self.font_system.db_mut().set_sans_serif_family(fam);
            }
            self.system_fallback_loaded = true;
        }
    }

    /// 返回文本位图缓存命中与内存占用统计
    pub fn text_cache_stats(&self) -> TextCacheStats {
        TextCacheStats {
            hits: self.text_cache.hits,
            misses: self.text_cache.misses,
            entries: self.text_cache.entry_count,
            bytes: self.text_cache.bytes,
            width_cache_entries: self.width_cache_count,
        }
    }

    /// 返回当前正文光学字族（优先 `SF Pro Text`）
    pub fn text_family_name(&self) -> Option<&str> {
        self.text_family.as_deref()
    }

    /// 返回当前大字号展示光学字族（`>= 20pt` 优先 `SF Pro Display`）
    pub fn display_family_name(&self) -> Option<&str> {
        self.display_family.as_deref()
    }

    /// 按 Apple HIG 光学字号规则（始终基于**逻辑字号**而非 HiDPI 物理像素）选择 `SF Pro Text`（`< 20pt`）或 `SF Pro Display`（`>= 20pt`）
    fn make_attrs_optical<'a>(
        text_family: &'a Option<String>,
        display_family: &'a Option<String>,
        optical_display: bool,
        bold: bool,
    ) -> Attrs<'a> {
        let family = if optical_display {
            display_family
                .as_deref()
                .map(Family::Name)
                .unwrap_or(Family::SansSerif)
        } else {
            text_family
                .as_deref()
                .map(Family::Name)
                .unwrap_or(Family::SansSerif)
        };
        Attrs::new()
            .family(family)
            .weight(if bold { Weight::SEMIBOLD } else { Weight::NORMAL })
    }

    pub fn rounded_rect_path(rect: RectF, radii: [f32; 4]) -> Option<Path> {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return None;
        }
        let max_r = (rect.w * 0.5).min(rect.h * 0.5);
        let tl = radii[0].clamp(0.0, max_r);
        let tr = radii[1].clamp(0.0, max_r);
        let br = radii[2].clamp(0.0, max_r);
        let bl = radii[3].clamp(0.0, max_r);
        let k = 0.552_284_8_f32;
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.x + rect.w;
        let y1 = rect.y + rect.h;

        let mut pb = PathBuilder::new();
        pb.move_to(x0 + tl, y0);
        pb.line_to(x1 - tr, y0);
        if tr > 0.0 {
            pb.cubic_to(x1 - tr + tr * k, y0, x1, y0 + tr - tr * k, x1, y0 + tr);
        }
        pb.line_to(x1, y1 - br);
        if br > 0.0 {
            pb.cubic_to(x1, y1 - br + br * k, x1 - br + br * k, y1, x1 - br, y1);
        }
        pb.line_to(x0 + bl, y1);
        if bl > 0.0 {
            pb.cubic_to(x0 + bl - bl * k, y1, x0, y1 - bl + bl * k, x0, y1 - bl);
        }
        pb.line_to(x0, y0 + tl);
        if tl > 0.0 {
            pb.cubic_to(x0, y0 + tl - tl * k, x0 + tl - tl * k, y0, x0 + tl, y0);
        }
        pb.close();
        pb.finish()
    }

    pub fn fill_rounded_rect(pixmap: &mut Pixmap, rect: RectF, radius: f32, color: Color) {
        Self::fill_rounded_rect_corners(pixmap, rect, [radius; 4], color);
    }

    pub fn fill_rounded_rect_corners(
        pixmap: &mut Pixmap,
        rect: RectF,
        radii: [f32; 4],
        color: Color,
    ) {
        if let Some(path) = Self::rounded_rect_path(rect, radii) {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
        }
    }

    pub fn stroke_rounded_rect(
        pixmap: &mut Pixmap,
        rect: RectF,
        radius: f32,
        width: f32,
        color: Color,
    ) {
        if let Some(path) = Self::rounded_rect_path(rect, [radius; 4]) {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            let stroke = Stroke {
                width,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, current_scale_transform(), None);
        }
    }

    /// 清除指定圆角区域像素（用于防止 Overlay 遮挡 Pass 3 液态玻璃）
    pub fn clear_rounded_rect(pixmap: &mut Pixmap, rect: RectF, radius: f32) {
        if let Some(path) = Self::rounded_rect_path(rect, [radius; 4]) {
            let mut paint = Paint::default();
            paint.set_color(Color::TRANSPARENT);
            paint.blend_mode = BlendMode::Clear;
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
        }
    }

    pub fn fill_gradient_rounded_rect(
        pixmap: &mut Pixmap,
        rect: RectF,
        radius: f32,
        start: Point,
        end: Point,
        stops: Vec<GradientStop>,
    ) {
        if let Some(path) = Self::rounded_rect_path(rect, [radius; 4]) {
            if let Some(shader) = LinearGradient::new(
                start,
                end,
                stops,
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let mut paint = Paint {
                    shader,
                    anti_alias: true,
                    ..Default::default()
                };
                paint.anti_alias = true;
                pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
            }
        }
    }

    pub fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
        if radius <= 0.0 {
            return;
        }
        if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
        }
    }

    pub fn stroke_circle(
        pixmap: &mut Pixmap,
        cx: f32,
        cy: f32,
        radius: f32,
        width: f32,
        color: Color,
    ) {
        if radius <= 0.0 {
            return;
        }
        if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            let stroke = Stroke {
                width,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, current_scale_transform(), None);
        }
    }

    pub fn stroke_line(
        pixmap: &mut Pixmap,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Color,
    ) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            let stroke = Stroke {
                width,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, current_scale_transform(), None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_arc(
        pixmap: &mut Pixmap,
        cx: f32,
        cy: f32,
        radius: f32,
        start_rad: f32,
        sweep_rad: f32,
        width: f32,
        color: Color,
    ) {
        let steps = 20usize;
        let mut pb = PathBuilder::new();
        for i in 0..=steps {
            let a = start_rad + sweep_rad * (i as f32 / steps as f32);
            let px = cx + a.cos() * radius;
            let py = cy + a.sin() * radius;
            if i == 0 {
                pb.move_to(px, py);
            } else {
                pb.line_to(px, py);
            }
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(color);
            paint.anti_alias = true;
            let stroke = Stroke {
                width,
                line_cap: LineCap::Round,
                ..Default::default()
            };
            pixmap.stroke_path(&path, &paint, &stroke, current_scale_transform(), None);
        }
    }

    /// 绘制锐利矢量图标（居中于 `(cx, cy)`，尺寸 `size` px）
    pub fn draw_icon(
        pixmap: &mut Pixmap,
        icon: IconKind,
        cx: f32,
        cy: f32,
        size: f32,
        color: Color,
    ) {
        let r = size * 0.5;
        let sw = (size * 0.125).clamp(1.4, 2.8);
        match icon {
            IconKind::Play => {
                let mut pb = PathBuilder::new();
                pb.move_to(cx - r * 0.45, cy - r * 0.62);
                pb.line_to(cx + r * 0.68, cy);
                pb.line_to(cx - r * 0.45, cy + r * 0.62);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(color);
                    paint.anti_alias = true;
                    pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
                }
            }
            IconKind::ArrowRight => {
                Self::stroke_line(pixmap, cx - r * 0.55, cy, cx + r * 0.50, cy, sw, color);
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.10,
                    cy - r * 0.42,
                    cx + r * 0.54,
                    cy,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.10,
                    cy + r * 0.42,
                    cx + r * 0.54,
                    cy,
                    sw,
                    color,
                );
            }
            IconKind::ArrowUpRight => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.45,
                    cy + r * 0.45,
                    cx + r * 0.45,
                    cy - r * 0.45,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.10,
                    cy - r * 0.45,
                    cx + r * 0.45,
                    cy - r * 0.45,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.45,
                    cy - r * 0.45,
                    cx + r * 0.45,
                    cy + r * 0.10,
                    sw,
                    color,
                );
            }
            IconKind::ChevronDown => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.48,
                    cy - r * 0.20,
                    cx,
                    cy + r * 0.28,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx,
                    cy + r * 0.28,
                    cx + r * 0.48,
                    cy - r * 0.20,
                    sw,
                    color,
                );
            }
            IconKind::ChevronRight => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.20,
                    cy - r * 0.48,
                    cx + r * 0.28,
                    cy,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.28,
                    cy,
                    cx - r * 0.20,
                    cy + r * 0.48,
                    sw,
                    color,
                );
            }
            IconKind::Search => {
                Self::stroke_circle(pixmap, cx - r * 0.14, cy - r * 0.14, r * 0.48, sw, color);
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.22,
                    cy + r * 0.22,
                    cx + r * 0.62,
                    cy + r * 0.62,
                    sw,
                    color,
                );
            }
            IconKind::CloseX => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.42,
                    cy - r * 0.42,
                    cx + r * 0.42,
                    cy + r * 0.42,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.42,
                    cy - r * 0.42,
                    cx - r * 0.42,
                    cy + r * 0.42,
                    sw,
                    color,
                );
            }
            IconKind::Check => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.50,
                    cy + r * 0.04,
                    cx - r * 0.14,
                    cy + r * 0.42,
                    sw * 1.1,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.14,
                    cy + r * 0.42,
                    cx + r * 0.54,
                    cy - r * 0.36,
                    sw * 1.1,
                    color,
                );
            }
            IconKind::SunCloud => {
                Self::fill_circle(
                    pixmap,
                    cx - r * 0.18,
                    cy - r * 0.18,
                    r * 0.34,
                    Color::from_rgba8(255, 198, 42, 245),
                );
                Self::fill_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.52, cy - r * 0.04, r * 1.12, r * 0.56),
                    r * 0.28,
                    color,
                );
                Self::fill_circle(pixmap, cx - r * 0.02, cy - r * 0.06, r * 0.32, color);
            }
            IconKind::Bell => {
                Self::fill_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.42, cy - r * 0.52, r * 0.84, r * 0.82),
                    r * 0.38,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.56,
                    cy + r * 0.32,
                    cx + r * 0.56,
                    cy + r * 0.32,
                    sw,
                    color,
                );
                Self::fill_circle(pixmap, cx, cy + r * 0.56, r * 0.14, color);
            }
            IconKind::Calendar => {
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.58, cy - r * 0.46, r * 1.16, r * 1.04),
                    r * 0.18,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.54,
                    cy - r * 0.12,
                    cx + r * 0.54,
                    cy - r * 0.12,
                    sw * 0.9,
                    color,
                );
            }
            IconKind::Archive => {
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.60, cy - r * 0.48, r * 1.20, r * 0.30),
                    r * 0.10,
                    sw,
                    color,
                );
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.50, cy - r * 0.16, r * 1.00, r * 0.68),
                    r * 0.10,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.20,
                    cy + r * 0.12,
                    cx + r * 0.20,
                    cy + r * 0.12,
                    sw,
                    color,
                );
            }
            IconKind::Flag => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.40,
                    cy - r * 0.55,
                    cx - r * 0.40,
                    cy + r * 0.58,
                    sw,
                    color,
                );
                Self::fill_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.34, cy - r * 0.52, r * 0.88, r * 0.50),
                    r * 0.10,
                    color,
                );
            }
            IconKind::Trash => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.55,
                    cy - r * 0.36,
                    cx + r * 0.55,
                    cy - r * 0.36,
                    sw,
                    color,
                );
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.40, cy - r * 0.34, r * 0.80, r * 0.88),
                    r * 0.12,
                    sw,
                    color,
                );
            }
            IconKind::Share => {
                Self::stroke_line(pixmap, cx, cy + r * 0.16, cx, cy - r * 0.54, sw, color);
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.32,
                    cy - r * 0.24,
                    cx,
                    cy - r * 0.56,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx + r * 0.32,
                    cy - r * 0.24,
                    cx,
                    cy - r * 0.56,
                    sw,
                    color,
                );
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.52, cy - r * 0.04, r * 1.04, r * 0.62),
                    r * 0.14,
                    sw,
                    color,
                );
            }
            IconKind::Clock => {
                Self::stroke_circle(pixmap, cx, cy, r * 0.60, sw, color);
                Self::stroke_line(pixmap, cx, cy, cx, cy - r * 0.34, sw, color);
                Self::stroke_line(pixmap, cx, cy, cx + r * 0.28, cy + r * 0.14, sw, color);
            }
            IconKind::Plus => {
                Self::stroke_line(pixmap, cx - r * 0.50, cy, cx + r * 0.50, cy, sw, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.50, cx, cy + r * 0.50, sw, color);
            }
            IconKind::Copy => {
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.50, cy - r * 0.50, r * 0.72, r * 0.72),
                    r * 0.12,
                    sw,
                    color,
                );
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.18, cy - r * 0.18, r * 0.72, r * 0.72),
                    r * 0.12,
                    sw,
                    color,
                );
            }
            IconKind::Folder => {
                Self::stroke_rounded_rect(
                    pixmap,
                    RectF::new(cx - r * 0.60, cy - r * 0.36, r * 1.20, r * 0.84),
                    r * 0.16,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.52,
                    cy - r * 0.36,
                    cx - r * 0.10,
                    cy - r * 0.52,
                    sw,
                    color,
                );
            }
            IconKind::Sliders => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.56,
                    cy - r * 0.28,
                    cx + r * 0.56,
                    cy - r * 0.28,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.56,
                    cy + r * 0.28,
                    cx + r * 0.56,
                    cy + r * 0.28,
                    sw,
                    color,
                );
                Self::fill_circle(pixmap, cx - r * 0.16, cy - r * 0.28, r * 0.18, color);
                Self::fill_circle(pixmap, cx + r * 0.20, cy + r * 0.28, r * 0.18, color);
            }
            IconKind::Sparkles => {
                Self::stroke_line(pixmap, cx, cy - r * 0.62, cx, cy + r * 0.62, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.62, cy, cx + r * 0.62, cy, sw, color);
                Self::fill_circle(pixmap, cx, cy, r * 0.18, color);
            }
            IconKind::Layers => {
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.56,
                    cy - r * 0.22,
                    cx,
                    cy - r * 0.54,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx,
                    cy - r * 0.54,
                    cx + r * 0.56,
                    cy - r * 0.22,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx - r * 0.56,
                    cy + r * 0.12,
                    cx,
                    cy + r * 0.44,
                    sw,
                    color,
                );
                Self::stroke_line(
                    pixmap,
                    cx,
                    cy + r * 0.44,
                    cx + r * 0.56,
                    cy + r * 0.12,
                    sw,
                    color,
                );
            }
            IconKind::ArrowLeft => {
                Self::stroke_line(pixmap, cx + r * 0.55, cy, cx - r * 0.50, cy, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.10, cy - r * 0.42, cx - r * 0.54, cy, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.10, cy + r * 0.42, cx - r * 0.54, cy, sw, color);
            }
            IconKind::ArrowUp => {
                Self::stroke_line(pixmap, cx, cy + r * 0.55, cx, cy - r * 0.50, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.42, cy - r * 0.10, cx, cy - r * 0.54, sw, color);
                Self::stroke_line(pixmap, cx + r * 0.42, cy - r * 0.10, cx, cy - r * 0.54, sw, color);
            }
            IconKind::ChevronUp => {
                Self::stroke_line(pixmap, cx - r * 0.48, cy + r * 0.20, cx, cy - r * 0.28, sw, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.28, cx + r * 0.48, cy + r * 0.20, sw, color);
            }
            IconKind::Sun => {
                Self::stroke_circle(pixmap, cx, cy, r * 0.34, sw, color);
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    Self::stroke_line(
                        pixmap,
                        cx + a.cos() * r * 0.52,
                        cy + a.sin() * r * 0.52,
                        cx + a.cos() * r * 0.72,
                        cy + a.sin() * r * 0.72,
                        sw * 0.9,
                        color,
                    );
                }
            }
            IconKind::Moon => {
                Self::stroke_arc(pixmap, cx + r * 0.08, cy, r * 0.56, 0.55, 4.4, sw, color);
                Self::stroke_arc(pixmap, cx + r * 0.28, cy - r * 0.14, r * 0.40, 1.35, 2.7, sw, color);
            }
            IconKind::Minus => {
                Self::stroke_line(pixmap, cx - r * 0.50, cy, cx + r * 0.50, cy, sw, color);
            }
            IconKind::Grid => {
                let s = r * 0.44;
                let g = r * 0.14;
                for (dx, dy) in [(-g - s, -g - s), (g, -g - s), (-g - s, g), (g, g)] {
                    Self::stroke_rounded_rect(pixmap, RectF::new(cx + dx, cy + dy, s, s), r * 0.12, sw, color);
                }
            }
            IconKind::List => {
                for dy in [-r * 0.42, 0.0, r * 0.42] {
                    Self::fill_circle(pixmap, cx - r * 0.48, cy + dy, sw * 0.65, color);
                    Self::stroke_line(pixmap, cx - r * 0.18, cy + dy, cx + r * 0.56, cy + dy, sw, color);
                }
            }
            IconKind::Rows => {
                Self::stroke_rounded_rect(pixmap, RectF::new(cx - r * 0.56, cy - r * 0.48, r * 1.12, r * 0.36), r * 0.12, sw, color);
                Self::stroke_rounded_rect(pixmap, RectF::new(cx - r * 0.56, cy + r * 0.12, r * 1.12, r * 0.36), r * 0.12, sw, color);
            }
            IconKind::Ellipsis => {
                for dx in [-r * 0.46, 0.0, r * 0.46] {
                    Self::fill_circle(pixmap, cx + dx, cy, sw * 0.72, color);
                }
            }
            IconKind::Mail => {
                Self::stroke_rounded_rect(pixmap, RectF::new(cx - r * 0.60, cy - r * 0.44, r * 1.20, r * 0.88), r * 0.16, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.54, cy - r * 0.34, cx, cy + r * 0.08, sw, color);
                Self::stroke_line(pixmap, cx + r * 0.54, cy - r * 0.34, cx, cy + r * 0.08, sw, color);
            }
            IconKind::Users => {
                Self::stroke_circle(pixmap, cx - r * 0.16, cy - r * 0.24, r * 0.26, sw, color);
                Self::stroke_arc(pixmap, cx - r * 0.16, cy + r * 0.60, r * 0.48, -2.55, 1.95, sw, color);
                Self::stroke_circle(pixmap, cx + r * 0.34, cy - r * 0.18, r * 0.18, sw * 0.9, color);
            }
            IconKind::Zap => {
                Self::stroke_line(pixmap, cx + r * 0.10, cy - r * 0.60, cx - r * 0.36, cy + r * 0.05, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.36, cy + r * 0.05, cx + r * 0.28, cy + r * 0.05, sw, color);
                Self::stroke_line(pixmap, cx + r * 0.28, cy + r * 0.05, cx - r * 0.12, cy + r * 0.60, sw, color);
            }
            IconKind::Info => {
                Self::stroke_circle(pixmap, cx, cy, r * 0.62, sw, color);
                Self::fill_circle(pixmap, cx, cy - r * 0.26, sw * 0.65, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.02, cx, cy + r * 0.34, sw, color);
            }
            IconKind::Warning => {
                Self::stroke_line(pixmap, cx, cy - r * 0.56, cx - r * 0.56, cy + r * 0.48, sw, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.56, cx + r * 0.56, cy + r * 0.48, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.56, cy + r * 0.48, cx + r * 0.56, cy + r * 0.48, sw, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.18, cx, cy + r * 0.14, sw, color);
                Self::fill_circle(pixmap, cx, cy + r * 0.32, sw * 0.55, color);
            }
            IconKind::Flame => {
                Self::fill_circle(pixmap, cx, cy + r * 0.14, r * 0.44, color);
                let mut pb = PathBuilder::new();
                pb.move_to(cx, cy - r * 0.62);
                pb.line_to(cx + r * 0.42, cy + r * 0.16);
                pb.line_to(cx - r * 0.42, cy + r * 0.16);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(color);
                    paint.anti_alias = true;
                    pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
                }
            }
            IconKind::Locate => {
                Self::stroke_circle(pixmap, cx, cy, r * 0.44, sw, color);
                Self::fill_circle(pixmap, cx, cy, r * 0.14, color);
                Self::stroke_line(pixmap, cx, cy - r * 0.68, cx, cy - r * 0.44, sw, color);
                Self::stroke_line(pixmap, cx, cy + r * 0.44, cx, cy + r * 0.68, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.68, cy, cx - r * 0.44, cy, sw, color);
                Self::stroke_line(pixmap, cx + r * 0.44, cy, cx + r * 0.68, cy, sw, color);
            }
            IconKind::Pencil => {
                Self::stroke_line(pixmap, cx - r * 0.48, cy + r * 0.48, cx + r * 0.38, cy - r * 0.38, sw * 1.1, color);
                Self::stroke_line(pixmap, cx - r * 0.54, cy + r * 0.54, cx - r * 0.24, cy + r * 0.48, sw, color);
            }
            IconKind::Heart => {
                Self::fill_circle(pixmap, cx - r * 0.24, cy - r * 0.14, r * 0.30, color);
                Self::fill_circle(pixmap, cx + r * 0.24, cy - r * 0.14, r * 0.30, color);
                let mut pb = PathBuilder::new();
                pb.move_to(cx - r * 0.52, cy - r * 0.04);
                pb.line_to(cx + r * 0.52, cy - r * 0.04);
                pb.line_to(cx, cy + r * 0.56);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(color);
                    paint.anti_alias = true;
                    pixmap.fill_path(&path, &paint, FillRule::Winding, current_scale_transform(), None);
                }
            }
            IconKind::Download => {
                Self::stroke_line(pixmap, cx, cy - r * 0.52, cx, cy + r * 0.22, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.32, cy - r * 0.06, cx, cy + r * 0.26, sw, color);
                Self::stroke_line(pixmap, cx + r * 0.32, cy - r * 0.06, cx, cy + r * 0.26, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.52, cy + r * 0.52, cx + r * 0.52, cy + r * 0.52, sw, color);
            }
            IconKind::Headphones => {
                Self::stroke_arc(pixmap, cx, cy + r * 0.08, r * 0.54, std::f32::consts::PI, std::f32::consts::PI, sw, color);
                Self::fill_rounded_rect(pixmap, RectF::new(cx - r * 0.62, cy + r * 0.04, r * 0.24, r * 0.46), r * 0.10, color);
                Self::fill_rounded_rect(pixmap, RectF::new(cx + r * 0.38, cy + r * 0.04, r * 0.24, r * 0.46), r * 0.10, color);
            }
            IconKind::Smartphone => {
                Self::stroke_rounded_rect(pixmap, RectF::new(cx - r * 0.36, cy - r * 0.58, r * 0.72, r * 1.16), r * 0.14, sw, color);
                Self::fill_circle(pixmap, cx, cy + r * 0.38, sw * 0.5, color);
            }
            IconKind::Watch => {
                Self::stroke_rounded_rect(pixmap, RectF::new(cx - r * 0.36, cy - r * 0.36, r * 0.72, r * 0.72), r * 0.16, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.18, cy - r * 0.58, cx + r * 0.18, cy - r * 0.58, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.18, cy + r * 0.58, cx + r * 0.18, cy + r * 0.58, sw, color);
            }
            IconKind::RotateCcw => {
                Self::stroke_arc(pixmap, cx, cy, r * 0.52, -2.4, 4.7, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.52, cy - r * 0.48, cx - r * 0.52, cy - r * 0.16, sw, color);
                Self::stroke_line(pixmap, cx - r * 0.52, cy - r * 0.16, cx - r * 0.20, cy - r * 0.16, sw, color);
            }
        }
    }

    /// 逐笔自绘勾选动画（`progress: 0.0..=1.0`，用于 `GlassActionButton`、`GlassSlideToConfirm`、`GlassCheckbox`）
    pub fn draw_check_animated(
        pixmap: &mut Pixmap,
        cx: f32,
        cy: f32,
        size: f32,
        progress: f32,
        color: Color,
    ) {
        let p = progress.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let r = size * 0.5;
        let sw = (size * 0.145).clamp(1.6, 3.0);
        let p0 = (cx - r * 0.50, cy + r * 0.04);
        let p1 = (cx - r * 0.14, cy + r * 0.42);
        let p2 = (cx + r * 0.54, cy - r * 0.36);

        let seg1 = (p / 0.38).clamp(0.0, 1.0);
        let mid_x = p0.0 + (p1.0 - p0.0) * seg1;
        let mid_y = p0.1 + (p1.1 - p0.1) * seg1;
        Self::stroke_line(pixmap, p0.0, p0.1, mid_x, mid_y, sw, color);

        if p > 0.38 {
            let seg2 = ((p - 0.38) / 0.62).clamp(0.0, 1.0);
            let end_x = p1.0 + (p2.0 - p1.0) * seg2;
            let end_y = p1.1 + (p2.1 - p1.1) * seg2;
            Self::stroke_line(pixmap, p1.0, p1.1, end_x, end_y, sw, color);
        }
    }

    pub fn measure_text_width(&mut self, text: &str, font_size: f32, bold: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let sz_q = (font_size * 10.0).round().clamp(1.0, u16::MAX as f32) as u16;
        let optical_display = font_size >= 20.0;
        let h = hash_text_lookup(text, sz_q, bold, optical_display, 0);
        if let Some(bucket) = self.width_cache.get(&h) {
            for ((k_txt, k_sz, k_bold), w) in bucket {
                if *k_sz == sz_q && *k_bold == bold && k_txt == text {
                    return *w;
                }
            }
        }
        self.ensure_fallback_for_text(text);
        let attrs = Self::make_attrs_optical(
            &self.text_family,
            &self.display_family,
            optical_display,
            bold,
        );
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(font_size, font_size * 1.25));
        buffer.set_size(&mut self.font_system, Some(4000.0), Some(font_size * 2.0));
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let w = buffer
            .layout_runs()
            .next()
            .map(|r| r.line_w)
            .unwrap_or(0.0);
        if self.width_cache_count < 4096 {
            self.width_cache
                .entry(h)
                .or_default()
                .push(((text.to_string(), sz_q, bold), w));
            self.width_cache_count += 1;
        }
        w
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_left(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        max_w: f32,
        font_size: f32,
        bold: bool,
        color: Color,
    ) {
        self.draw_text_inner(pixmap, text, x, y, max_w, font_size, bold, color, None);
    }

    pub fn draw_text_centered(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        rect: RectF,
        font_size: f32,
        bold: bool,
        color: Color,
    ) {
        let w = self.measure_text_width(text, font_size, bold);
        let x = rect.x + (rect.w - w) * 0.5;
        let y = rect.y + (rect.h - font_size * 1.18) * 0.5;
        self.draw_text_inner(pixmap, text, x, y, rect.w.max(w + 8.0), font_size, bold, color, None);
    }

    /// 在指定裁剪矩形内绘制文本（静态整数像素对齐）
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        font_size: f32,
        bold: bool,
        color: Color,
        clip_rect: RectF,
    ) {
        self.draw_text_inner(
            pixmap,
            text,
            x,
            y,
            4000.0,
            font_size,
            bold,
            color,
            Some(clip_rect),
        );
    }

    /// 亚像素平滑裁剪文本绘制（用于 `GlassBadge` 跑马灯等连续移动文字：100% 复用 `TextMaskLru`，零 0/1px 跳变与果冻抖动！）
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped_subpixel(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        font_size: f32,
        bold: bool,
        color: Color,
        clip_rect: RectF,
    ) {
        if text.is_empty() {
            return;
        }
        let cr = (color.red() * 255.0).round() as u8;
        let cg = (color.green() * 255.0).round() as u8;
        let cb = (color.blue() * 255.0).round() as u8;
        let ca = (color.alpha() * 255.0).round() as u8;
        if ca == 0 {
            return;
        }
        let is_color_emoji = text.chars().any(|c| c as u32 >= 0x1F000);
        if is_color_emoji {
            self.draw_text_clipped(pixmap, text, x, y, font_size, bold, color, clip_rect);
            return;
        }
        let s = current_render_scale();
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let cx0 = (clip_rect.x * s).floor() as i32;
        let cy0 = (clip_rect.y * s).floor() as i32;
        let cx1 = ((clip_rect.x + clip_rect.w) * s).ceil() as i32;
        let cy1 = ((clip_rect.y + clip_rect.h) * s).ceil() as i32;

        let px = x * s;
        let py = y * s;
        let mut ix = px.floor() as i32;
        let mut fx_u = ((px - px.floor()) * 256.0).round() as u32;
        if fx_u >= 256 {
            ix += 1;
            fx_u = 0;
        }
        let mut iy = py.floor() as i32;
        let mut fy_u = ((py - py.floor()) * 256.0).round() as u32;
        if fy_u >= 256 {
            iy += 1;
            fy_u = 0;
        }

        let Some(cached) = self.ensure_cached_text_mask(text, font_size, bold, 4000.0, s) else {
            return;
        };
        if fx_u == 0 && fy_u == 0 {
            Self::blit_alpha_mask(
                pixmap.data_mut(),
                pw,
                ph,
                ix + cached.min_x,
                iy + cached.min_y,
                cached.width as i32,
                cached.height as i32,
                &cached.alpha,
                cr,
                cg,
                cb,
                ca,
                cx0,
                cy0,
                cx1,
                cy1,
            );
        } else {
            Self::blit_alpha_mask_subpixel(
                pixmap.data_mut(),
                pw,
                ph,
                ix + cached.min_x,
                iy + cached.min_y,
                fx_u,
                fy_u,
                cached.width as i32,
                cached.height as i32,
                &cached.alpha,
                cr,
                cg,
                cb,
                ca,
                cx0,
                cy0,
                cx1,
                cy1,
            );
        }
    }

    /// 3D 圆柱滚轮专用文本绘制（用于 `GlassDateReel`）：
    /// - 固定字号与固定字重 100% 命中单份 `CachedTextMask`，杜绝因字号微变重新 Hinting 造成的左右晃动；
    /// - 水平轴向像素严格锁死，仅沿垂直轴做亚像素线性圆柱压缩投影（`scale_y = cos(theta)`），丝滑无抖动。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_drum_row(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        center_x: f32,
        center_y: f32,
        font_size: f32,
        bold: bool,
        scale_y: f32,
        color: Color,
        clip_rect: RectF,
    ) {
        if text.is_empty() || scale_y <= 0.05 {
            return;
        }
        let cr = (color.red() * 255.0).round() as u8;
        let cg = (color.green() * 255.0).round() as u8;
        let cb = (color.blue() * 255.0).round() as u8;
        let ca = (color.alpha() * 255.0).round() as u8;
        if ca == 0 {
            return;
        }
        let s = current_render_scale();
        let tw = self.measure_text_width(text, font_size, bold);
        let ox = ((center_x - tw * 0.5) * s).round() as i32;
        let phys_center_y = center_y * s;
        let line_cy = (font_size * s) * 0.59;
        let sy = scale_y.clamp(0.35, 1.20);

        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let cx0 = (clip_rect.x * s).floor() as i32;
        let cy0 = (clip_rect.y * s).floor() as i32;
        let cx1 = ((clip_rect.x + clip_rect.w) * s).ceil() as i32;
        let cy1 = ((clip_rect.y + clip_rect.h) * s).ceil() as i32;

        let Some(cached) = self.ensure_cached_text_mask(text, font_size, bold, 4000.0, s) else {
            return;
        };
        Self::blit_alpha_mask_scaled_y(
            pixmap.data_mut(),
            pw,
            ph,
            ox + cached.min_x,
            cached.min_y,
            cached.width as i32,
            cached.height as i32,
            &cached.alpha,
            phys_center_y,
            line_cy,
            sy,
            cr,
            cg,
            cb,
            ca,
            cx0,
            cy0,
            cx1,
            cy1,
        );
    }

    fn ensure_cached_text_mask(
        &mut self,
        text: &str,
        logical_font_size: f32,
        bold: bool,
        logical_max_w: f32,
        scale: f32,
    ) -> Option<&CachedTextMask> {
        let s = scale.clamp(1.0, 8.0);
        let optical_display = logical_font_size >= 20.0;
        let phys_font_size = logical_font_size * s;
        let max_w_clamped = (logical_max_w * s).max(16.0);
        let font_size_tenth = (phys_font_size * 10.0).round().clamp(1.0, u16::MAX as f32) as u16;
        let max_w_px = max_w_clamped.round() as u32;

        if self
            .text_cache
            .get_borrowed(text, font_size_tenth, bold, optical_display, max_w_px)
            .is_some()
        {
            return self.text_cache.get_borrowed_no_stats(
                text,
                font_size_tenth,
                bold,
                optical_display,
                max_w_px,
            );
        }

        let key = TextCacheKey {
            text: text.to_string(),
            font_size_tenth,
            bold,
            optical_display,
            max_w_px,
        };

        self.ensure_fallback_for_text(text);
        let attrs = Self::make_attrs_optical(
            &self.text_family,
            &self.display_family,
            optical_display,
            bold,
        );
        let mut buffer = Buffer::new(
            &mut self.font_system,
            Metrics::new(phys_font_size, phys_font_size * 1.24),
        );
        buffer.set_size(&mut self.font_system, Some(max_w_clamped), Some(600.0 * s));
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let white = TextColor::rgba(255, 255, 255, 255);
        let mut spans: Vec<(i32, i32, u32, u32, u8)> = Vec::with_capacity(text.len() * 24);
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        buffer.draw(&mut self.font_system, &mut self.swash_cache, white, |gx, gy, w, h, c| {
            let a = c.a();
            if a == 0 || w == 0 || h == 0 {
                return;
            }
            min_x = min_x.min(gx);
            min_y = min_y.min(gy);
            max_x = max_x.max(gx + w as i32);
            max_y = max_y.max(gy + h as i32);
            spans.push((gx, gy, w, h, a));
        });

        if spans.is_empty() || max_x <= min_x || max_y <= min_y {
            return None;
        }
        let bw = (max_x - min_x) as u32;
        let bh = (max_y - min_y) as u32;
        let mut alpha = vec![0u8; (bw as usize) * (bh as usize)];
        for (gx, gy, w, h, a) in spans {
            let lx0 = (gx - min_x) as usize;
            let ly0 = (gy - min_y) as usize;
            let a_u32 = a as u32;
            for dy in 0..h as usize {
                let row = (ly0 + dy) * (bw as usize) + lx0;
                for dx in 0..w as usize {
                    let dst = &mut alpha[row + dx];
                    let prev = *dst as u32;
                    // Porter-Duff SrcOver 合成叠加字形边缘，与逐像素绘制完全位等价
                    *dst = (a_u32 + (prev * (255 - a_u32) + 127) / 255).min(255) as u8;
                }
            }
        }

        self.text_cache.insert(
            key,
            CachedTextMask {
                min_x,
                min_y,
                width: bw,
                height: bh,
                alpha,
                referenced: true,
            },
        );
        self.text_cache.get_borrowed_no_stats(
            text,
            font_size_tenth,
            bold,
            optical_display,
            max_w_px,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_inner(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        max_w: f32,
        font_size: f32,
        bold: bool,
        color: Color,
        clip: Option<RectF>,
    ) {
        if text.is_empty() {
            return;
        }
        let cr = (color.red() * 255.0).round() as u8;
        let cg = (color.green() * 255.0).round() as u8;
        let cb = (color.blue() * 255.0).round() as u8;
        let ca = (color.alpha() * 255.0).round() as u8;
        if ca == 0 {
            return;
        }

        let s = current_render_scale();
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let (cx0, cy0, cx1, cy1) = match clip {
            Some(r) => (
                (r.x * s).floor() as i32,
                (r.y * s).floor() as i32,
                ((r.x + r.w) * s).ceil() as i32,
                ((r.y + r.h) * s).ceil() as i32,
            ),
            None => (0, 0, pw, ph),
        };
        let ox = (x * s).round() as i32;
        let oy = (y * s).round() as i32;

        // 对普通文本（非彩色 Emoji）走颜色无关 1B/px Alpha Coverage LRU 缓存：命中时零堆分配、完全跳过 HarfBuzz 排版与光栅化！
        let is_color_emoji = text.chars().any(|c| c as u32 >= 0x1F000);
        if !is_color_emoji {
            if let Some(cached) = self.ensure_cached_text_mask(text, font_size, bold, max_w, s) {
                Self::blit_alpha_mask(
                    pixmap.data_mut(),
                    pw,
                    ph,
                    ox + cached.min_x,
                    oy + cached.min_y,
                    cached.width as i32,
                    cached.height as i32,
                    &cached.alpha,
                    cr,
                    cg,
                    cb,
                    ca,
                    cx0,
                    cy0,
                    cx1,
                    cy1,
                );
            }
            return;
        }

        // 彩色 Emoji 回退路径：按原生物理像素字号光栅化并保留每像素多色 RGB
        self.ensure_fallback_for_text(text);
        let phys_font_size = font_size * s;
        let attrs = Self::make_attrs_optical(
            &self.text_family,
            &self.display_family,
            font_size >= 20.0,
            bold,
        );
        let mut buffer = Buffer::new(
            &mut self.font_system,
            Metrics::new(phys_font_size, phys_font_size * 1.24),
        );
        buffer.set_size(&mut self.font_system, Some((max_w * s).max(16.0)), Some(600.0 * s));
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let text_color = TextColor::rgba(cr, cg, cb, ca);
        let data = pixmap.data_mut();

        buffer.draw(&mut self.font_system, &mut self.swash_cache, text_color, |gx, gy, w, h, c| {
            let a = c.a();
            if a == 0 || w == 0 || h == 0 {
                return;
            }
            let px0 = ox + gx;
            let py0 = oy + gy;
            let sa = (a as u32 * ca as u32 + 127) / 255;
            if sa == 0 {
                return;
            }
            let sr = (c.r() as u32 * sa + 127) / 255;
            let sg = (c.g() as u32 * sa + 127) / 255;
            let sb = (c.b() as u32 * sa + 127) / 255;
            let inv_a = 255 - sa;

            for dy in 0..h as i32 {
                let py = py0 + dy;
                if py < 0 || py >= ph || py < cy0 || py >= cy1 {
                    continue;
                }
                for dx in 0..w as i32 {
                    let px = px0 + dx;
                    if px < 0 || px >= pw || px < cx0 || px >= cx1 {
                        continue;
                    }
                    let idx = ((py * pw + px) * 4) as usize;
                    data[idx] = (sr + (data[idx] as u32 * inv_a + 127) / 255).min(255) as u8;
                    data[idx + 1] =
                        (sg + (data[idx + 1] as u32 * inv_a + 127) / 255).min(255) as u8;
                    data[idx + 2] =
                        (sb + (data[idx + 2] as u32 * inv_a + 127) / 255).min(255) as u8;
                    data[idx + 3] =
                        (sa + (data[idx + 3] as u32 * inv_a + 127) / 255).min(255) as u8;
                }
            }
        });
    }

    /// 紧凑无分支（预裁剪）1B/px Alpha Coverage → Premultiplied RGBA 混合光栅贴图
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn blit_alpha_mask(
        data: &mut [u8],
        pw: i32,
        ph: i32,
        dst_x: i32,
        dst_y: i32,
        bw: i32,
        bh: i32,
        alpha: &[u8],
        cr: u8,
        cg: u8,
        cb: u8,
        ca: u8,
        cx0: i32,
        cy0: i32,
        cx1: i32,
        cy1: i32,
    ) {
        let clip_x0 = cx0.max(0);
        let clip_y0 = cy0.max(0);
        let clip_x1 = cx1.min(pw);
        let clip_y1 = cy1.min(ph);

        let x_start = dst_x.max(clip_x0);
        let y_start = dst_y.max(clip_y0);
        let x_end = (dst_x + bw).min(clip_x1);
        let y_end = (dst_y + bh).min(clip_y1);
        if x_start >= x_end || y_start >= y_end {
            return;
        }

        let cr_u = cr as u32;
        let cg_u = cg as u32;
        let cb_u = cb as u32;
        let ca_u = ca as u32;
        let bw_u = bw as usize;
        let pw_u = pw as usize;

        if ca_u == 255 {
            for py in y_start..y_end {
                let src_row = ((py - dst_y) as usize) * bw_u;
                let dst_row = (py as usize) * pw_u;
                for px in x_start..x_end {
                    let sa = alpha[src_row + (px - dst_x) as usize] as u32;
                    if sa == 0 {
                        continue;
                    }
                    let idx = (dst_row + px as usize) * 4;
                    if sa == 255 {
                        data[idx] = cr;
                        data[idx + 1] = cg;
                        data[idx + 2] = cb;
                        data[idx + 3] = 255;
                    } else {
                        let sr = div255_round(cr_u * sa);
                        let sg = div255_round(cg_u * sa);
                        let sb = div255_round(cb_u * sa);
                        let inv_a = 255 - sa;
                        data[idx] = (sr + div255_round(data[idx] as u32 * inv_a)).min(255) as u8;
                        data[idx + 1] =
                            (sg + div255_round(data[idx + 1] as u32 * inv_a)).min(255) as u8;
                        data[idx + 2] =
                            (sb + div255_round(data[idx + 2] as u32 * inv_a)).min(255) as u8;
                        data[idx + 3] =
                            (sa + div255_round(data[idx + 3] as u32 * inv_a)).min(255) as u8;
                    }
                }
            }
        } else {
            for py in y_start..y_end {
                let src_row = ((py - dst_y) as usize) * bw_u;
                let dst_row = (py as usize) * pw_u;
                for px in x_start..x_end {
                    let cov = alpha[src_row + (px - dst_x) as usize] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let sa = div255_round(cov * ca_u);
                    if sa == 0 {
                        continue;
                    }
                    let sr = div255_round(cr_u * sa);
                    let sg = div255_round(cg_u * sa);
                    let sb = div255_round(cb_u * sa);
                    let inv_a = 255 - sa;
                    let idx = (dst_row + px as usize) * 4;
                    data[idx] = (sr + div255_round(data[idx] as u32 * inv_a)).min(255) as u8;
                    data[idx + 1] =
                        (sg + div255_round(data[idx + 1] as u32 * inv_a)).min(255) as u8;
                    data[idx + 2] =
                        (sb + div255_round(data[idx + 2] as u32 * inv_a)).min(255) as u8;
                    data[idx + 3] =
                        (sa + div255_round(data[idx + 3] as u32 * inv_a)).min(255) as u8;
                }
            }
        }
    }

    /// 亚像素 256 级双线性 Alpha Mask 贴图（连续滚动跑马灯/运动文本零 0/1px 跳变与果冻抖动）
    #[allow(clippy::too_many_arguments)]
    fn blit_alpha_mask_subpixel(
        data: &mut [u8],
        pw: i32,
        ph: i32,
        dst_x: i32,
        dst_y: i32,
        fx_u: u32,
        fy_u: u32,
        bw: i32,
        bh: i32,
        alpha: &[u8],
        cr: u8,
        cg: u8,
        cb: u8,
        ca: u8,
        cx0: i32,
        cy0: i32,
        cx1: i32,
        cy1: i32,
    ) {
        let clip_x0 = cx0.max(0);
        let clip_y0 = cy0.max(0);
        let clip_x1 = cx1.min(pw);
        let clip_y1 = cy1.min(ph);

        let out_w = bw + i32::from(fx_u > 0);
        let out_h = bh + i32::from(fy_u > 0);
        let x_start = dst_x.max(clip_x0);
        let y_start = dst_y.max(clip_y0);
        let x_end = (dst_x + out_w).min(clip_x1);
        let y_end = (dst_y + out_h).min(clip_y1);
        if x_start >= x_end || y_start >= y_end {
            return;
        }

        let w_cx = 256 - fx_u;
        let w_px = fx_u;
        let w_cy = 256 - fy_u;
        let w_py = fy_u;
        let w00 = w_cx * w_cy;
        let w10 = w_px * w_cy;
        let w01 = w_cx * w_py;
        let w11 = w_px * w_py;

        let cr_u = cr as u32;
        let cg_u = cg as u32;
        let cb_u = cb as u32;
        let ca_u = ca as u32;
        let bw_u = bw as usize;
        let pw_u = pw as usize;

        let sample = |sx: i32, sy: i32| -> u32 {
            if sx >= 0 && sx < bw && sy >= 0 && sy < bh {
                alpha[(sy as usize) * bw_u + (sx as usize)] as u32
            } else {
                0
            }
        };

        for py in y_start..y_end {
            let sy = py - dst_y;
            let dst_row = (py as usize) * pw_u;
            for px in x_start..x_end {
                let sx = px - dst_x;
                let acc = sample(sx, sy) * w00
                    + sample(sx - 1, sy) * w10
                    + sample(sx, sy - 1) * w01
                    + sample(sx - 1, sy - 1) * w11;
                let cov = (acc + 32768) >> 16;
                if cov == 0 {
                    continue;
                }
                let sa = if ca_u == 255 {
                    cov
                } else {
                    div255_round(cov * ca_u)
                };
                if sa == 0 {
                    continue;
                }
                let sr = div255_round(cr_u * sa);
                let sg = div255_round(cg_u * sa);
                let sb = div255_round(cb_u * sa);
                let inv_a = 255 - sa;
                let idx = (dst_row + px as usize) * 4;
                data[idx] = (sr + div255_round(data[idx] as u32 * inv_a)).min(255) as u8;
                data[idx + 1] =
                    (sg + div255_round(data[idx + 1] as u32 * inv_a)).min(255) as u8;
                data[idx + 2] =
                    (sb + div255_round(data[idx + 2] as u32 * inv_a)).min(255) as u8;
                data[idx + 3] =
                    (sa + div255_round(data[idx + 3] as u32 * inv_a)).min(255) as u8;
            }
        }
    }

    /// 水平锁死、垂直亚像素线性缩放 Alpha Mask 贴图（3D 圆柱滚轮专用，零横向晃动 + 丝滑纵轴透视）
    #[allow(clippy::too_many_arguments)]
    fn blit_alpha_mask_scaled_y(
        data: &mut [u8],
        pw: i32,
        ph: i32,
        dst_x: i32,
        mask_min_y: i32,
        bw: i32,
        bh: i32,
        alpha: &[u8],
        center_y: f32,
        line_cy: f32,
        scale_y: f32,
        cr: u8,
        cg: u8,
        cb: u8,
        ca: u8,
        cx0: i32,
        cy0: i32,
        cx1: i32,
        cy1: i32,
    ) {
        let clip_x0 = cx0.max(0);
        let clip_y0 = cy0.max(0);
        let clip_x1 = cx1.min(pw);
        let clip_y1 = cy1.min(ph);

        let x_start = dst_x.max(clip_x0);
        let x_end = (dst_x + bw).min(clip_x1);
        if x_start >= x_end {
            return;
        }

        let top_rel = mask_min_y as f32 - line_cy;
        let bot_rel = (mask_min_y + bh) as f32 - line_cy;
        let y_start = (center_y + top_rel * scale_y - 1.0)
            .floor()
            .max(clip_y0 as f32) as i32;
        let y_end = (center_y + bot_rel * scale_y + 1.0)
            .ceil()
            .min(clip_y1 as f32) as i32;
        if y_start >= y_end {
            return;
        }

        let cr_u = cr as u32;
        let cg_u = cg as u32;
        let cb_u = cb as u32;
        let ca_u = ca as u32;
        let bw_u = bw as usize;
        let pw_u = pw as usize;
        let inv_sy = 1.0 / scale_y;

        let sample_row_linear = |sx: usize, sy_f: f32| -> u32 {
            let y0 = sy_f.floor() as i32;
            let fy = ((sy_f - y0 as f32) * 256.0).round() as u32;
            let a0 = if y0 >= 0 && y0 < bh {
                alpha[(y0 as usize) * bw_u + sx] as u32
            } else {
                0
            };
            let a1 = if y0 + 1 >= 0 && y0 + 1 < bh {
                alpha[((y0 + 1) as usize) * bw_u + sx] as u32
            } else {
                0
            };
            (a0 * (256 - fy) + a1 * fy + 128) >> 8
        };

        let supersample = scale_y < 0.78;
        let half_tap = 0.25 * inv_sy;

        for py in y_start..y_end {
            let buf_y = (py as f32 + 0.5 - center_y) * inv_sy + line_cy;
            let sy_f = buf_y - mask_min_y as f32 - 0.5;
            if sy_f < -1.5 || sy_f > bh as f32 + 0.5 {
                continue;
            }
            let dst_row = (py as usize) * pw_u;
            for px in x_start..x_end {
                let sx = (px - dst_x) as usize;
                let cov = if supersample {
                    (sample_row_linear(sx, sy_f - half_tap)
                        + sample_row_linear(sx, sy_f + half_tap)
                        + 1)
                        >> 1
                } else {
                    sample_row_linear(sx, sy_f)
                };
                if cov == 0 {
                    continue;
                }
                let sa = if ca_u == 255 {
                    cov
                } else {
                    div255_round(cov * ca_u)
                };
                if sa == 0 {
                    continue;
                }
                let sr = div255_round(cr_u * sa);
                let sg = div255_round(cg_u * sa);
                let sb = div255_round(cb_u * sa);
                let inv_a = 255 - sa;
                let idx = (dst_row + px as usize) * 4;
                data[idx] = (sr + div255_round(data[idx] as u32 * inv_a)).min(255) as u8;
                data[idx + 1] =
                    (sg + div255_round(data[idx + 1] as u32 * inv_a)).min(255) as u8;
                data[idx + 2] =
                    (sb + div255_round(data[idx + 2] as u32 * inv_a)).min(255) as u8;
                data[idx + 3] =
                    (sa + div255_round(data[idx + 3] as u32 * inv_a)).min(255) as u8;
            }
        }
    }

    /// 创建圆角裁剪蒙版（供需要圆角内裁剪的矢量绘图使用）
    pub fn rounded_mask(width: u32, height: u32, rect: RectF, radius: f32) -> Option<Mask> {
        let mut mask = Mask::new(width, height)?;
        let path = Self::rounded_rect_path(rect, [radius; 4])?;
        mask.fill_path(&path, FillRule::Winding, true, current_scale_transform());
        Some(mask)
    }
}

fn sys_locale_or_en() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.split('.').next().unwrap_or("").replace('_', "-");
            if !trimmed.is_empty() && trimmed != "C" && trimmed != "POSIX" {
                return trimmed;
            }
        }
    }
    "en-US".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dummy_mask(payload_len: usize) -> CachedTextMask {
        CachedTextMask {
            min_x: 0,
            min_y: 0,
            width: 8,
            height: 8,
            alpha: vec![255u8; payload_len],
            referenced: false,
        }
    }

    #[test]
    fn text_mask_lru_retains_hot_entries_over_cold_entries_under_budget() {
        // 每条记录约 100 + 5 + 64 = 169 字节；预算 560 字节刚好容纳 3 条
        let mk_key = |s: &str| TextCacheKey {
            text: s.to_string(),
            font_size_tenth: 140,
            bold: false,
            optical_display: false,
            max_w_px: 200,
        };
        let mut lru = TextMaskLru::new(1);
        lru.budget_bytes = 560;
        lru.insert(mk_key("cold1"), make_dummy_mask(100));
        lru.insert(mk_key("hot_a"), make_dummy_mask(100));
        lru.insert(mk_key("cold2"), make_dummy_mask(100));
        // 插入 new_1：一轮时钟扫描将 cold1/hot_a/cold2 均降为 referenced=false，并淘汰队首 cold1
        lru.insert(mk_key("new_1"), make_dummy_mask(100));
        assert!(lru
            .get_borrowed_no_stats("cold1", 140, false, false, 200)
            .is_none());
        // 此时队列顺序为 [hot_a(ref=false), cold2(ref=false), new_1(ref=true)]：
        // 命中一次 hot_a -> Second-Chance LRU 将 hot_a.referenced 重置为 true；
        // 旧 FIFO 会在插入 new_2 时误淘汰队首 hot_a，而 Second-Chance LRU 必须保住 hot_a 并淘汰 cold2！
        assert!(lru
            .get_borrowed("hot_a", 140, false, false, 200)
            .is_some());
        lru.insert(mk_key("new_2"), make_dummy_mask(100));
        assert!(
            lru.get_borrowed_no_stats("hot_a", 140, false, false, 200)
                .is_some(),
            "frequently accessed hot_a must survive eviction via Second-Chance LRU"
        );
        assert!(
            lru.get_borrowed_no_stats("cold2", 140, false, false, 200)
                .is_none(),
            "unreferenced cold2 must be evicted before hot_a"
        );
    }

    #[test]
    fn hidpi_2x_scale_rasterizes_vectors_and_text_at_native_physical_resolution() {
        let mut painter = KitPainter::with_config(KitPainterConfig {
            prewarm_glyphs: false,
            ..KitPainterConfig::default()
        });
        let w1 = painter.measure_text_width("Liquid Glass", 14.0, true);
        let mut pm1 = Pixmap::new(200, 80).unwrap();
        let mut pm2 = Pixmap::new(400, 160).unwrap();

        KitPainter::fill_rounded_rect(
            &mut pm1,
            RectF::new(10.0, 10.0, 80.0, 30.0),
            8.0,
            Color::from_rgba8(20, 120, 240, 255),
        );
        painter.draw_text_left(
            &mut pm1,
            "Liquid Glass",
            12.0,
            48.0,
            180.0,
            14.0,
            true,
            Color::from_rgba8(15, 23, 42, 255),
        );

        {
            let _guard = painter.push_scale(2.0);
            assert!((painter.scale() - 2.0).abs() < 1e-4);
            // 逻辑测宽必须与 HiDPI 缩放无关，保证布局和居中坐标不变
            let w2 = painter.measure_text_width("Liquid Glass", 14.0, true);
            assert!((w1 - w2).abs() < 1e-3);

            KitPainter::fill_rounded_rect(
                &mut pm2,
                RectF::new(10.0, 10.0, 80.0, 30.0),
                8.0,
                Color::from_rgba8(20, 120, 240, 255),
            );
            painter.draw_text_left(
                &mut pm2,
                "Liquid Glass",
                12.0,
                48.0,
                180.0,
                14.0,
                true,
                Color::from_rgba8(15, 23, 42, 255),
            );
        }
        // RAII 离开作用域必须自动恢复 1.0
        assert!((painter.scale() - 1.0).abs() < 1e-4);

        // 逻辑 (50, 25) 在 2x 物理缓冲应精确落在 (100, 50)
        let px_in = pm2.pixel(100, 50).unwrap();
        assert!(px_in.alpha() > 240 && px_in.blue() > 200);
        // 2x 文本区域 (y = 96..140) 必须包含高密度原生物理像素字形（像素覆盖面积约为 1x 的 4 倍）
        let text_ink_1x = (45..76)
            .flat_map(|y| (10..190).map(move |x| (x, y)))
            .filter(|&(x, y)| pm1.pixel(x, y).unwrap().alpha() > 32)
            .count();
        let text_ink_2x = (90..152)
            .flat_map(|y| (20..380).map(move |x| (x, y)))
            .filter(|&(x, y)| pm2.pixel(x, y).unwrap().alpha() > 32)
            .count();
        assert!(text_ink_1x > 50, "1x text must draw visible ink");
        assert!(
            text_ink_2x > text_ink_1x * 2,
            "2x HiDPI text must rasterize natively at 2x physical density (1x={text_ink_1x}, 2x={text_ink_2x})"
        );
    }
}
