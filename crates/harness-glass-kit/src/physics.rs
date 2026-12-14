//! 精确解析弹簧物理与液态形变动力学
//!
//! 完整复刻 `bilalgursen/liquid-glass` (`controls/glass/physics.ts`) 的解析闭式二阶阻尼弹簧、
//! 双轴异相果冻悬停晃动（HOVER_X / HOVER_Y）、橡皮筋拖拽回弹、速度拉伸、
//! `pressedLens` 磨砂-水晶透镜动态材质映射、Accordion 三次贝塞尔曲线与 Input 报错抖动。

use smithay_liquid_glass::{GlassStyle, SweepWaveParams};

/// 全局/单组件动效节拍（对齐 `bilalgursen/liquid-glass` `tempo: 'default' | 'quick'`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlassTempo {
    /// 套件原生沉稳弹性节拍
    #[default]
    Default,
    /// Emil Kowalski 快速利落节拍（250ms 展开 / 200ms 收起 / 0.30s 手风琴）
    Quick,
}

impl GlassTempo {
    pub fn popup_spring(self) -> SpringParams {
        match self {
            Self::Default => POP_SPRING,
            Self::Quick => POP_SPRING_QUICK,
        }
    }

    pub fn accordion_pill_duration(self, opening: bool) -> f32 {
        match (self, opening) {
            (Self::Default, true) => 0.45,
            (Self::Default, false) => 0.38,
            (Self::Quick, true) => 0.30,
            (Self::Quick, false) => 0.25,
        }
    }

    pub fn accordion_tiles_spring(self, bounce: bool) -> SpringParams {
        match (self, bounce) {
            (Self::Default, true) => TILES_SPRING_BOUNCE,
            (Self::Default, false) => TILES_SPRING_FLAT,
            (Self::Quick, true) => TILES_SPRING_QUICK_BOUNCE,
            (Self::Quick, false) => TILES_SPRING_QUICK_FLAT,
        }
    }

    pub fn reveal_duration(self) -> f32 {
        match self {
            Self::Default => 0.32,
            Self::Quick => 0.25,
        }
    }
}

/// 弹簧参数（自然角频率 `omega` 与阻尼比 `zeta`）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub omega: f32,
    pub zeta: f32,
}

/// X 轴悬停果冻弹簧（较快，与 Y 轴异相形成真实液滴晃动）
pub const HOVER_X: SpringParams = SpringParams {
    omega: 17.0,
    zeta: 0.42,
};

/// Y 轴悬停果冻弹簧（较慢低阻尼，滞后于 X 轴形成柔和果冻波纹）
pub const HOVER_Y: SpringParams = SpringParams {
    omega: 12.0,
    zeta: 0.34,
};

/// 按压胀大与透镜绽放弹簧
pub const PRESS_SPRING: SpringParams = SpringParams {
    omega: 16.0,
    zeta: 0.60,
};

/// Tabs / Slider / Switch 位置追随弹簧
pub const TRAVEL_SPRING: SpringParams = SpringParams {
    omega: 19.0,
    zeta: 0.72,
};

/// 弹窗 / 下拉 / Popover / Menu 默认弹性弹簧（轻度超调落定）
pub const POP_SPRING: SpringParams = SpringParams {
    omega: 15.0,
    zeta: 0.64,
};

/// Quick 节拍弹窗弹簧（250ms 级收放）
pub const POP_SPRING_QUICK: SpringParams = SpringParams {
    omega: 22.0,
    zeta: 0.74,
};

/// Accordion Tiles 弹性展开弹簧（~10% 超调落定，对应 `bounce: true`）
pub const TILES_SPRING_BOUNCE: SpringParams = SpringParams {
    omega: 16.5,
    zeta: 0.58,
};

/// Accordion Tiles 无超调平滑弹簧（对应 `bounce: false`）
pub const TILES_SPRING_FLAT: SpringParams = SpringParams {
    omega: 16.5,
    zeta: 1.0,
};

/// Accordion Tiles Quick 节拍弹性弹簧
pub const TILES_SPRING_QUICK_BOUNCE: SpringParams = SpringParams {
    omega: 23.0,
    zeta: 0.64,
};

/// Accordion Tiles Quick 节拍无超调弹簧
pub const TILES_SPRING_QUICK_FLAT: SpringParams = SpringParams {
    omega: 23.0,
    zeta: 1.0,
};

/// 独立液滴分离/融回弹簧（对齐 `engine.ts` `SPRINGS.dropletOut / dropletIn`：ActionButton / Input 清除液滴）
pub const DROPLET_OUT_SPRING: SpringParams = SpringParams {
    omega: 5.0,
    zeta: 0.72,
};
pub const DROPLET_IN_SPRING: SpringParams = SpringParams {
    omega: 13.0,
    zeta: 0.70,
};

/// Budding 出芽弹簧组（对齐 `engine.ts` `SPRINGS.budBody / budOut / budIn`：Search 多层与 Carousel 控制条出芽）
pub const BUD_BODY_SPRING: SpringParams = SpringParams {
    omega: 9.0,
    zeta: 0.60,
};
pub const BUD_OUT_SPRING: SpringParams = SpringParams {
    omega: 10.8,
    zeta: 0.75,
};
pub const BUD_IN_SPRING: SpringParams = SpringParams {
    omega: 31.46,
    zeta: 1.0,
};

/// Carousel 5 rad/s 临界阻尼滑行弹簧（对齐 `CAROUSEL.glide` / HorizonX Glass Edge Slider）
pub const CAROUSEL_GLIDE_SPRING: SpringParams = SpringParams {
    omega: 5.0,
    zeta: 1.0,
};

/// Carousel 首次抵达升起弹簧（对齐 `CAROUSEL.arrive.spring`）
pub const CAROUSEL_ARRIVE_SPRING: SpringParams = SpringParams {
    omega: 10.0,
    zeta: 0.8,
};

/// 由弹簧周期（秒）与弹跳度 `bounce`（0 = 临界阻尼，> 0 欠阻尼）构建精确弹簧参数（对齐 `PULL` 与 `MENU`）
pub fn spring_from_period(period_s: f32, bounce: f32) -> SpringParams {
    let p = period_s.max(0.02);
    SpringParams {
        omega: std::f32::consts::TAU / p,
        zeta: (1.0 - bounce).clamp(0.05, 4.0),
    }
}

/// 一维解析阻尼弹簧状态（无欧拉数值漂移）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring1D {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub params: SpringParams,
}

impl Spring1D {
    pub fn new(initial: f32, params: SpringParams) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            params,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// 闭式解析步进 `dt` 秒，返回是否仍在运动中
    pub fn step(&mut self, dt: f32) -> bool {
        let (v, vel, moving) = step_spring(
            self.value,
            self.velocity,
            self.target,
            self.params.omega,
            self.params.zeta,
            dt,
        );
        self.value = v;
        self.velocity = vel;
        moving
    }
}

/// 精确闭式二阶阻尼谐振子步进（兼容欠阻尼 `zeta < 1`、临界阻尼 `zeta == 1`、真过阻尼 `zeta > 1`；
/// 收束阈值严格对齐原版 `engine.ts` 目标量级缩放 `5e-4 * scale` / `0.005 * scale`，避免像素坐标弹簧拖尾空转）
pub fn step_spring(
    value: f32,
    velocity: f32,
    target: f32,
    omega: f32,
    zeta: f32,
    dt: f32,
) -> (f32, f32, bool) {
    let dt = dt.clamp(0.0, 0.05);
    let x0 = value - target;
    let v0 = velocity;
    let scale = target.abs().max(1.0);
    let pos_eps = 5e-4 * scale;
    let vel_eps = 0.005 * scale;

    if x0.abs() < pos_eps && v0.abs() < vel_eps {
        return (target, 0.0, false);
    }

    let (x, v) = if zeta < 0.999 {
        let wd = omega * (1.0 - zeta * zeta).sqrt();
        let decay = (-zeta * omega * dt).exp();
        let cos_t = (wd * dt).cos();
        let sin_t = (wd * dt).sin();
        let a = x0;
        let b = (v0 + zeta * omega * x0) / wd;
        let x_new = decay * (a * cos_t + b * sin_t);
        let v_new = decay
            * ((-zeta * omega * a + wd * b) * cos_t + (-zeta * omega * b - wd * a) * sin_t);
        (x_new, v_new)
    } else if zeta <= 1.001 {
        let decay = (-omega * dt).exp();
        let a = x0;
        let b = v0 + omega * x0;
        let x_new = decay * (a + b * dt);
        let v_new = decay * (b - omega * (a + b * dt));
        (x_new, v_new)
    } else {
        // 刻意保留真过阻尼精确闭式解析解（优于上游近似临界阻尼）
        let s = (zeta * zeta - 1.0).sqrt();
        let r1 = -omega * (zeta - s);
        let r2 = -omega * (zeta + s);
        let c1 = (v0 - r2 * x0) / (r1 - r2);
        let c2 = x0 - c1;
        let e1 = (r1 * dt).exp();
        let e2 = (r2 * dt).exp();
        let x_new = c1 * e1 + c2 * e2;
        let v_new = c1 * r1 * e1 + c2 * r2 * e2;
        (x_new, v_new)
    };

    if x.abs() < pos_eps && v.abs() < vel_eps {
        (target, 0.0, false)
    } else {
        (target + x, v, true)
    }
}

/// 悬停双轴果冻形变（`sx`, `sy`）：按钮悬停时 X 轴快于 Y 轴产生液滴弹性轻颤
#[derive(Debug, Clone, Copy)]
pub struct WobbleSpring {
    pub x: Spring1D,
    pub y: Spring1D,
}

impl WobbleSpring {
    pub fn new() -> Self {
        Self {
            x: Spring1D::new(1.0, HOVER_X),
            y: Spring1D::new(1.0, HOVER_Y),
        }
    }

    pub fn set_target(&mut self, scale_x: f32, scale_y: f32) {
        self.x.set_target(scale_x);
        self.y.set_target(scale_y);
    }

    pub fn impulse(&mut self, vx: f32, vy: f32) {
        self.x.velocity += vx;
        self.y.velocity += vy;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.x.step(dt);
        let b = self.y.step(dt);
        a || b
    }
}

impl Default for WobbleSpring {
    fn default() -> Self {
        Self::new()
    }
}

/// 标准 iOS 双曲线橡皮筋公式（逐字对齐 `engine.ts:711` `rubberBand(offset, limit, resistance = 0.55)`）：
/// `sign(offset) * limit * (1 - 1 / (|offset| * resistance / limit + 1))`
/// 短距离拖拽近乎 1:1 跟随（斜率 = `resistance`），长距离平滑渐近 `limit` 且永不撞墙。
pub fn rubber_band(offset: f32, limit: f32, resistance: f32) -> f32 {
    if !limit.is_finite() || limit <= 0.0 || offset == 0.0 || !offset.is_finite() {
        return 0.0;
    }
    let r = resistance.max(0.0);
    offset.signum() * limit * (1.0 - 1.0 / ((offset.abs() * r) / limit + 1.0))
}

/// 按钮按住拖拽橡皮筋参数（逐字对齐 `engine.ts` `PULL`）
pub mod pull_constants {
    pub const SMALL_UNTIL: f32 = 72.0;
    pub const SMALL_REACH: f32 = 4.0;
    pub const SMALL_REACH_PER_PX: f32 = 0.15;
    pub const REACH: f32 = 3.0;
    pub const REACH_PER_PX: f32 = 0.04;
    pub const REACH_MAX: f32 = 10.0;
    pub const RESISTANCE: f32 = 0.55;
    pub const FOLLOW: f32 = 0.18;
    pub const FOLLOW_PER_PX: f32 = 5e-4;
    pub const RELEASE: f32 = 0.50;
    pub const RELEASE_BOUNCE: f32 = 0.42;
    pub const STRETCH: f32 = 0.50;
    pub const STRETCH_PER_SPEED: f32 = 7e-5;
    pub const STRETCH_PER_DRIFT: f32 = 5e-5;
    pub const SMALL_STRETCH_MAX: f32 = 0.20;
    pub const STRETCH_MAX: f32 = 0.12;
    pub const DRIFT_IN: f32 = 12.0;
    pub const DRIFT_OUT: f32 = 10.0;
}

/// 完整双轴按住拖拽橡皮筋控制器（对齐 `engine.ts:548-584` `PULL`：
/// 按按钮长边尺寸计算重量跟随延迟 `0.18 + 0.0005*L`、双曲线限幅、叠加拖拽速度与布局漂移速度
/// 做严格 `1/sqrt(s)` 面积守恒拉伸、松手以 `release=0.50s, bounce=0.42` 过冲弹性回弹）
#[derive(Debug, Clone, Copy)]
pub struct PullState {
    pub x: Spring1D,
    pub y: Spring1D,
    pub held: bool,
    pub stretch_x: f32,
    pub stretch_y: f32,
    pub drift_vx: f32,
    pub drift_vy: f32,
    last_origin: Option<(f32, f32)>,
}

impl PullState {
    pub fn new() -> Self {
        let rest = spring_from_period(pull_constants::RELEASE, pull_constants::RELEASE_BOUNCE);
        Self {
            x: Spring1D::new(0.0, rest),
            y: Spring1D::new(0.0, rest),
            held: false,
            stretch_x: 1.0,
            stretch_y: 1.0,
            drift_vx: 0.0,
            drift_vy: 0.0,
            last_origin: None,
        }
    }

    /// 静态演示瞬间定位（用于无头回归静态截帧，不影响真实交互回弹）
    pub fn snap_pull(&mut self, dx: f32, dy: f32, w: f32, h: f32) {
        let size = w.max(h).max(1.0);
        let small = size <= pull_constants::SMALL_UNTIL;
        let limit = if small {
            pull_constants::SMALL_REACH + pull_constants::SMALL_REACH_PER_PX * size
        } else {
            (pull_constants::REACH + pull_constants::REACH_PER_PX * size).min(pull_constants::REACH_MAX)
        };
        let (eff_dx, eff_dy) = Self::effective_delta(dx, dy, w, h, small);
        let ox = rubber_band(eff_dx, limit, pull_constants::RESISTANCE);
        let oy = rubber_band(eff_dy, limit, pull_constants::RESISTANCE);
        self.x.snap(ox);
        self.y.snap(oy);
        self.held = ox.abs() > 1e-4 || oy.abs() > 1e-4;
        self.drift_vx = 0.0;
        self.drift_vy = 0.0;
        self.recompute_stretch(w, h, small);
    }

    #[inline]
    fn effective_delta(dx: f32, dy: f32, w: f32, h: f32, small: bool) -> (f32, f32) {
        if small {
            (dx, dy)
        } else {
            let ex = (dx.abs() - w * 0.25).max(0.0) * dx.signum();
            let ey = (dy.abs() - h * 0.25).max(0.0) * dy.signum();
            (ex, ey)
        }
    }

    #[inline]
    fn recompute_stretch(&mut self, w: f32, h: f32, small: bool) {
        let most = if small {
            pull_constants::SMALL_STRETCH_MAX
        } else {
            pull_constants::STRETCH_MAX
        };
        let gx = (pull_constants::STRETCH * self.x.value.abs() / w.max(1.0)
            + pull_constants::STRETCH_PER_SPEED * self.x.velocity.abs()
            + pull_constants::STRETCH_PER_DRIFT * self.drift_vx.abs())
        .min(most);
        let gy = (pull_constants::STRETCH * self.y.value.abs() / h.max(1.0)
            + pull_constants::STRETCH_PER_SPEED * self.y.velocity.abs()
            + pull_constants::STRETCH_PER_DRIFT * self.drift_vy.abs())
        .min(most);
        // 严格面积守恒：沿拉伸轴放大 (1+g)，垂直轴按 1/sqrt(1+g) 收窄
        let sx = (1.0 + gx) / (1.0 + gy).sqrt();
        let sy = (1.0 + gy) / (1.0 + gx).sqrt();
        self.stretch_x = sx.clamp(0.84, 1.24);
        self.stretch_y = sy.clamp(0.84, 1.24);
    }

    /// 按住拖拽步进：`dx/dy` 为指针相对按压点（小按钮 `<=72px`）或越过按钮边缘（宽按钮）的偏移，
    /// `w/h` 为按钮尺寸。返回是否仍在运动中。
    pub fn step_pull(&mut self, held: bool, dx: f32, dy: f32, w: f32, h: f32, dt: f32) -> bool {
        self.step_pull_raw(held, dx, dy, None, w, h, dt)
    }

    /// 带宿主页坐标漂移追踪的完整 `PULL` 步进（`dx/dy` 为原始指针相对按压点偏移，内部按 `SMALL_UNTIL` 区分小/宽按钮）
    #[allow(clippy::too_many_arguments)]
    pub fn step_pull_with_origin(
        &mut self,
        held: bool,
        raw_dx: f32,
        raw_dy: f32,
        origin_xy: (f32, f32),
        w: f32,
        h: f32,
        dt: f32,
    ) -> bool {
        let size = w.max(h).max(1.0);
        let small = size <= pull_constants::SMALL_UNTIL;
        let (dx, dy) = Self::effective_delta(raw_dx, raw_dy, w, h, small);
        self.step_pull_raw(held, dx, dy, Some(origin_xy), w, h, dt)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_pull_raw(
        &mut self,
        held: bool,
        dx: f32,
        dy: f32,
        origin_xy: Option<(f32, f32)>,
        w: f32,
        h: f32,
        dt: f32,
    ) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        self.held = held;
        let size = w.max(h).max(1.0);
        let small = size <= pull_constants::SMALL_UNTIL;
        let limit = if small {
            pull_constants::SMALL_REACH + pull_constants::SMALL_REACH_PER_PX * size
        } else {
            (pull_constants::REACH + pull_constants::REACH_PER_PX * size).min(pull_constants::REACH_MAX)
        };

        // 漂移速度追踪（`driftIn=12` 拖住平滑跟随，`driftOut=10` 松手指数消退）
        let mut drift_moving = false;
        if let Some((ox, oy)) = origin_xy {
            if let Some((prev_x, prev_y)) = self.last_origin {
                if dt > 1e-4 {
                    let inst_vx = (ox - prev_x) / dt;
                    let inst_vy = (oy - prev_y) / dt;
                    let rate = if held {
                        pull_constants::DRIFT_IN
                    } else {
                        pull_constants::DRIFT_OUT
                    };
                    let alpha = 1.0 - (-rate * dt).exp();
                    let target_vx = if held { inst_vx } else { 0.0 };
                    let target_vy = if held { inst_vy } else { 0.0 };
                    self.drift_vx += (target_vx - self.drift_vx) * alpha;
                    self.drift_vy += (target_vy - self.drift_vy) * alpha;
                    if self.drift_vx.abs() < 0.5 && !held {
                        self.drift_vx = 0.0;
                    }
                    if self.drift_vy.abs() < 0.5 && !held {
                        self.drift_vy = 0.0;
                    }
                    drift_moving = self.drift_vx.abs() > 0.5 || self.drift_vy.abs() > 0.5;
                }
            }
            self.last_origin = Some((ox, oy));
        } else if !held && (self.drift_vx.abs() > 0.5 || self.drift_vy.abs() > 0.5) {
            let decay = (-pull_constants::DRIFT_OUT * dt).exp();
            self.drift_vx *= decay;
            self.drift_vy *= decay;
            if self.drift_vx.abs() < 0.5 {
                self.drift_vx = 0.0;
            }
            if self.drift_vy.abs() < 0.5 {
                self.drift_vy = 0.0;
            }
            drift_moving = self.drift_vx.abs() > 0.5 || self.drift_vy.abs() > 0.5;
        }

        let (tx, ty, spring) = if held {
            (
                rubber_band(dx, limit, pull_constants::RESISTANCE),
                rubber_band(dy, limit, pull_constants::RESISTANCE),
                spring_from_period(
                    pull_constants::FOLLOW + pull_constants::FOLLOW_PER_PX * size,
                    0.0,
                ),
            )
        } else {
            (
                0.0,
                0.0,
                spring_from_period(pull_constants::RELEASE, pull_constants::RELEASE_BOUNCE),
            )
        };
        self.x.params = spring;
        self.y.params = spring;
        self.x.set_target(tx);
        self.y.set_target(ty);
        let mx = self.x.step(dt);
        let my = self.y.step(dt);

        self.recompute_stretch(w, h, small);
        mx || my || drift_moving
    }

    pub fn is_active(&self) -> bool {
        self.held
            || self.x.value.abs() > 0.01
            || self.y.value.abs() > 0.01
            || self.x.velocity.abs() > 0.05
            || self.y.velocity.abs() > 0.05
            || self.drift_vx.abs() > 0.5
            || self.drift_vy.abs() > 0.5
    }
}

impl Default for PullState {
    fn default() -> Self {
        Self::new()
    }
}

/// 液滴芽生交错时序参数（逐字对齐 `engine.ts:637-656` `BUD`）
pub mod bud_constants {
    /// 本体先回缩 117ms 后首颗液滴开始吐出
    pub const WAIT: f32 = 0.117;
    /// 首滴吐出后延迟 50ms，其余液滴成串跟出
    pub const LEAD: f32 = 0.050;
    /// 后续每颗液滴之间交错间隔 20ms
    pub const STAGGER: f32 = 0.020;
    /// 后续液滴起始位置（从首滴位置到自身目标位的 50% 处）
    pub const FROM: f32 = 0.50;
    /// 刚芽生时的初始半径比例（0.35×）
    pub const SEED: f32 = 0.35;
    /// 首滴行进至 55% 处长至满尺寸，其后每颗递延 5%
    pub const GROWN: f32 = 0.55;
    pub const GROWN_STEP: f32 = 0.05;
    /// 液滴冲过目标位的最大过冲比例
    pub const OVERSHOOT: f32 = 0.06;
    /// 液桥最大柔化系数（× 本体静息高度）
    pub const SOFTNESS: f32 = 0.26;
}

/// 单枚独立液滴分离/融回弹簧（严格对齐 `SPRINGS.dropletOut (5, 0.72)` / `dropletIn (13, 0.70)`）
#[derive(Debug, Clone, Copy)]
pub struct DropletSpring {
    pub spring: Spring1D,
    pub out: bool,
}

impl DropletSpring {
    pub fn new(initial_out: bool) -> Self {
        let params = if initial_out {
            DROPLET_OUT_SPRING
        } else {
            DROPLET_IN_SPRING
        };
        Self {
            spring: Spring1D::new(if initial_out { 1.0 } else { 0.0 }, params),
            out: initial_out,
        }
    }

    pub fn set_out(&mut self, out: bool) {
        self.out = out;
        self.spring.params = if out {
            DROPLET_OUT_SPRING
        } else {
            DROPLET_IN_SPRING
        };
        self.spring.set_target(if out { 1.0 } else { 0.0 });
    }

    pub fn snap(&mut self, val: f32) {
        self.out = val > 0.5;
        self.spring.snap(val);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.spring.step(dt)
    }

    pub fn value(&self) -> f32 {
        self.spring.value
    }
}

/// 单颗芽生液滴在当前帧的求值结果
#[derive(Debug, Clone, Copy, Default)]
pub struct BudDropletEval {
    /// 沿路径的位移进度（可轻微超调至 `1.0 + OVERSHOOT`）
    pub travel: f32,
    /// 半径缩放倍率（从 `SEED = 0.35` 胀大至 `1.0`，消失前平滑归零）
    pub scale: f32,
    /// 液滴内容不透明度 `0..=1`
    pub alpha: f32,
    /// 与本体/前滴的液桥融合强度 `0..=1`（出芽中段最大，就位后收束）
    pub bridge: f32,
}

/// 多颗液滴链式芽生控制器（逐字对齐 `engine.ts:528-530, 629-656` `BUD`：
/// 本体先以 `budBody (9, 0.6)` 回缩 `117ms` → 首滴以 `budOut (10.8, 0.75)` 从 `0.35×` 胀大抽离 →
/// 延迟 `50ms` 其余液滴按 `20ms` 交错拉丝吐出；回收时全链路切换 `budIn (31.46, 1.0)` 迅速吸回）
#[derive(Debug, Clone)]
pub struct BudChainState {
    pub count: usize,
    pub budded: bool,
    pub elapsed_out: f32,
    pub body: Spring1D,
    pub drops: [Spring1D; 4],
}

impl BudChainState {
    pub fn new(count: usize, initial_budded: bool) -> Self {
        let v = if initial_budded { 1.0 } else { 0.0 };
        let body_p = if initial_budded {
            BUD_BODY_SPRING
        } else {
            BUD_IN_SPRING
        };
        let drop_p = if initial_budded {
            BUD_OUT_SPRING
        } else {
            BUD_IN_SPRING
        };
        Self {
            count: count.min(4),
            budded: initial_budded,
            elapsed_out: if initial_budded { 1.0 } else { 0.0 },
            body: Spring1D::new(v, body_p),
            drops: [Spring1D::new(v, drop_p); 4],
        }
    }

    pub fn set_budded(&mut self, budded: bool) {
        if self.budded == budded {
            return;
        }
        self.budded = budded;
        if budded {
            self.elapsed_out = 0.0;
            self.body.params = BUD_BODY_SPRING;
            self.body.set_target(1.0);
            for d in &mut self.drops {
                d.params = BUD_OUT_SPRING;
                // 等各自交错延迟到期后在 step() 中置 target = 1.0
                d.set_target(0.0);
            }
        } else {
            self.elapsed_out = 0.0;
            self.body.params = BUD_IN_SPRING;
            self.body.set_target(0.0);
            for d in &mut self.drops {
                d.params = BUD_IN_SPRING;
                d.set_target(0.0);
            }
        }
    }

    pub fn snap(&mut self, budded: bool) {
        let v = if budded { 1.0 } else { 0.0 };
        self.budded = budded;
        self.elapsed_out = if budded { 1.0 } else { 0.0 };
        self.body.snap(v);
        for d in &mut self.drops {
            d.snap(v);
        }
    }

    /// 返回第 `idx` 颗液滴应当触发吐出的延迟秒数（0 号 `117ms`，i>=1 号 `117ms + 50ms + (i-1)*20ms`）
    pub fn droplet_delay(idx: usize) -> f32 {
        if idx == 0 {
            bud_constants::WAIT
        } else {
            bud_constants::WAIT + bud_constants::LEAD + (idx - 1) as f32 * bud_constants::STAGGER
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        let mut moving = self.body.step(dt);
        if self.budded {
            let max_delay = Self::droplet_delay(self.count.saturating_sub(1));
            if self.elapsed_out < max_delay + 0.02 {
                self.elapsed_out += dt;
                moving = true;
            }
            for i in 0..self.count {
                if self.elapsed_out >= Self::droplet_delay(i) {
                    self.drops[i].params = BUD_OUT_SPRING;
                    self.drops[i].set_target(1.0);
                }
                moving |= self.drops[i].step(dt);
            }
        } else {
            for i in 0..self.count {
                moving |= self.drops[i].step(dt);
            }
        }
        moving
    }

    pub fn body_retract(&self) -> f32 {
        self.body.value.clamp(0.0, 1.0)
    }

    pub fn eval_droplet(&self, idx: usize) -> BudDropletEval {
        if idx >= 4 {
            return BudDropletEval::default();
        }
        let raw = self.drops[idx].value;
        let travel = raw.clamp(0.0, 1.0 + bud_constants::OVERSHOOT);
        let clamped = raw.clamp(0.0, 1.0);
        if clamped <= 0.004 {
            return BudDropletEval::default();
        }
        let grown_at = (bud_constants::GROWN + idx as f32 * bud_constants::GROWN_STEP).min(0.95);
        let grow_t = smoothstep(0.0, grown_at, clamped);
        let appear = smoothstep(0.0, 0.14, clamped);
        let scale = appear * lerp(bud_constants::SEED, 1.0, grow_t);
        let alpha = smoothstep(0.18, 0.72, clamped);
        // 拉丝融桥在中段最强，远离后逐渐变细收束
        let bridge = (clamped * std::f32::consts::PI).sin().max(0.18 * clamped);
        BudDropletEval {
            travel,
            scale,
            alpha,
            bridge,
        }
    }
}

/// 按钮邻近融桥与跨桥导光参数（逐字对齐 `engine.ts:602-626` `COHESION`）
pub mod cohesion_constants {
    pub const REACH: f32 = 1.2;
    pub const REACH_MIN: f32 = 2.0;
    pub const REACH_MAX: f32 = 6.0;
    /// 按压其中一枚时，经液桥传导至邻居玻璃体的光晕比例（`COHESION.light = 0.07`）
    pub const LIGHT: f32 = 0.07;
    /// 传导光在进入邻居玻璃 `lightFade * half_h` 距离时衰减至 1/3
    pub const LIGHT_FADE: f32 = 1.0;
}

/// 计算两枚相邻玻璃按钮的液桥柔度上限（`clamp(1.2 * min_h, 2, 6)`）
pub fn cohesion_softness(min_height: f32) -> f32 {
    (min_height * cohesion_constants::REACH).clamp(
        cohesion_constants::REACH_MIN,
        cohesion_constants::REACH_MAX,
    )
}

/// 根据两枚按钮当前实际边间距 `gap_px` 计算动态耦合结果 `(melt_k, joined)`：
/// 间距小于 `soft` 时开始拉出液桥，小于 `soft / 2` 时完全融为一体（`joined = 1.0`）。
pub fn cohesion_coupling(gap_px: f32, min_height: f32) -> (f32, f32) {
    let soft = cohesion_softness(min_height);
    if gap_px >= soft {
        return (0.0, 0.0);
    }
    let joined = smoothstep(soft, soft * 0.5, gap_px);
    let melt_k = soft * joined;
    (melt_k, joined)
}

/// 计算按压光晕跨液桥传入邻居玻璃后的衰减系数（`COHESION.light = 0.07`，距交界 `half_h` 处降至 1/3）
pub fn cohesion_cross_light_factor(dist_from_bridge_px: f32, half_h: f32, joined: f32) -> f32 {
    if joined <= 0.001 {
        return 0.0;
    }
    let decay_len = (half_h.max(1.0) * cohesion_constants::LIGHT_FADE).max(1.0);
    let falloff = (-(dist_from_bridge_px.max(0.0) / decay_len) * 3.0_f32.ln()).exp();
    joined.clamp(0.0, 1.0) * cohesion_constants::LIGHT * falloff
}

/// 按压内发光与瞬时辉光参数（逐字对齐 `engine.ts:483, 501-516` `LIGHT` & `GLOW_BRIEF`）
pub mod light_constants {
    pub const STRENGTH: f32 = 0.30;
    pub const STRENGTH_DARK: f32 = 0.16;
    pub const PRESS: f32 = 1.0;
    pub const SIZE: f32 = 0.90;
    pub const SIZE_MIN: f32 = 36.0;
    pub const SIZE_MAX: f32 = 180.0;
    /// 按下快升且带轻微过冲（240ms, bounce=0.20）
    pub const RISE: f32 = 0.24;
    pub const RISE_BOUNCE: f32 = 0.20;
    /// 松手慢落无回弹（420ms, zeta=1.0）
    pub const FADE: f32 = 0.42;

    /// `GLOW_BRIEF`：Tabs 落点与 SlideToConfirm 确认瞬间的短促内闪
    pub const GLOW_BRIEF_HOLD: f32 = 0.05;
    pub const GLOW_BRIEF_RISE_SPEED: f32 = 90.0;
    pub const GLOW_BRIEF_FADE_SPEED: f32 = 11.0;
}

/// 独立非对称按压内发光状态机（逐字对齐 `engine.ts:501-516` & `runtime.ts:648`）：
/// - 按下时切换为 `rise = 0.24s, bounce = 0.20`（快升微过冲，点亮瞬间冲一下）；
/// - 松手时切换为 `fade = 0.42s, zeta = 1.0`（柔缓无回弹褪去）；
/// - 按压点坐标 `local_xy` 在按压瞬间锁死，不随后续拖拽飘离。
#[derive(Debug, Clone, Copy)]
pub struct PressLightState {
    pub glow: Spring1D,
    pub held: bool,
    pub local_xy: (f32, f32),
}

impl PressLightState {
    pub fn new() -> Self {
        Self {
            glow: Spring1D::new(0.0, spring_from_period(light_constants::FADE, 0.0)),
            held: false,
            local_xy: (0.0, 0.0),
        }
    }

    pub fn press_at(&mut self, local_x: f32, local_y: f32) {
        self.held = true;
        self.local_xy = (local_x, local_y);
        self.glow.params =
            spring_from_period(light_constants::RISE, light_constants::RISE_BOUNCE);
        self.glow.set_target(light_constants::PRESS);
    }

    pub fn release(&mut self) {
        self.held = false;
        self.glow.params = spring_from_period(light_constants::FADE, 0.0);
        self.glow.set_target(0.0);
    }

    pub fn snap(&mut self, intensity: f32, local_x: f32, local_y: f32) {
        let clamped = intensity.clamp(0.0, 1.0);
        self.held = clamped > 0.05;
        self.local_xy = (local_x, local_y);
        self.glow.snap(clamped);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.glow.params = if self.held {
            spring_from_period(light_constants::RISE, light_constants::RISE_BOUNCE)
        } else {
            spring_from_period(light_constants::FADE, 0.0)
        };
        self.glow.set_target(if self.held {
            light_constants::PRESS
        } else {
            0.0
        });
        self.glow.step(dt)
    }

    /// 归一化光强（保留微过冲峰值供 `LIGHT` 呼吸感表现，截断于 `[0.0, 1.15]`）
    pub fn value(&self) -> f32 {
        self.glow.value.clamp(0.0, 1.15)
    }

    /// 计算 `GlassStyle.press_light = [local_x, local_y, radius, strength]`
    /// （基础强度按浅色 `0.30` 写入，片元着色器再依据局部背景亮度 `pageL` 连续调制至 `0.16..0.30`）
    pub fn to_press_light_vec(&self, w: f32, h: f32) -> [f32; 4] {
        let v = self.glow.value.clamp(0.0, 1.05);
        if v <= 0.002 {
            return [0.0; 4];
        }
        let span = (light_constants::SIZE * w.max(h))
            .clamp(light_constants::SIZE_MIN, light_constants::SIZE_MAX);
        [
            self.local_xy.0,
            self.local_xy.1,
            span,
            (v * light_constants::STRENGTH).clamp(0.0, 0.42),
        ]
    }
}

impl Default for PressLightState {
    fn default() -> Self {
        Self::new()
    }
}

/// 短促玻璃内辉光状态机（对齐 `engine.ts:483` `GLOW_BRIEF`：Tabs 落定 / SlideToConfirm 确认瞬闪）
#[derive(Debug, Clone, Copy, Default)]
pub struct GlassGlowState {
    pub value: f32,
    hold_remaining: f32,
    rising: bool,
}

impl GlassGlowState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger_brief(&mut self) {
        self.rising = true;
        self.hold_remaining = light_constants::GLOW_BRIEF_HOLD;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        if self.rising {
            self.value = (self.value + light_constants::GLOW_BRIEF_RISE_SPEED * dt).min(1.0);
            if self.value >= 0.999 {
                self.value = 1.0;
                self.rising = false;
            }
            return true;
        }
        if self.hold_remaining > 0.0 {
            self.hold_remaining = (self.hold_remaining - dt).max(0.0);
            return true;
        }
        if self.value > 0.002 {
            self.value *= (-light_constants::GLOW_BRIEF_FADE_SPEED * dt).exp();
            if self.value <= 0.002 {
                self.value = 0.0;
                return false;
            }
            return true;
        }
        false
    }
}

/// 无状态橡皮筋牵拉位移与体积守恒果冻拉伸（严格对齐 `rubber_band(..., 0.55)` 与 `1/sqrt(s)` 体积守恒）
/// 返回 `(offset_x, offset_y, stretch_x, stretch_y)`
pub fn rubber_band_pull(dx: f32, dy: f32, max_pull: f32) -> (f32, f32, f32, f32) {
    if !max_pull.is_finite() || max_pull <= 0.0 || (dx.abs() < 1e-4 && dy.abs() < 1e-4) {
        return (0.0, 0.0, 1.0, 1.0);
    }
    let ox = rubber_band(dx, max_pull, pull_constants::RESISTANCE);
    let oy = rubber_band(dy, max_pull, pull_constants::RESISTANCE);
    let gx = (ox.abs() / max_pull).clamp(0.0, 1.0) * pull_constants::STRETCH_MAX;
    let gy = (oy.abs() / max_pull).clamp(0.0, 1.0) * pull_constants::STRETCH_MAX;
    let sx = ((1.0 + gx) / (1.0 + gy).sqrt()).clamp(0.84, 1.22);
    let sy = ((1.0 + gy) / (1.0 + gx).sqrt()).clamp(0.84, 1.22);
    (ox, oy, sx, sy)
}

/// 根据水平/垂直瞬时速度计算体积守恒果冻拉伸 `[stretch_x, stretch_y]`（Tabs / Slider / Switch 拖动专用）
pub fn velocity_stretch(vx: f32, vy: f32) -> [f32; 2] {
    let gx = (vx.abs() / 900.0).clamp(0.0, 0.22);
    let gy = (vy.abs() / 900.0).clamp(0.0, 0.22);
    let sx = ((1.0 + gx) / (1.0 + gy).sqrt()).clamp(0.84, 1.24);
    let sy = ((1.0 + gy) / (1.0 + gx).sqrt()).clamp(0.84, 1.24);
    [sx, sy]
}

/// 对齐 `pressedLens()`：根据按压度 `press` 在静息贴平磨砂胶囊与通透放大水晶透镜之间连续插值
pub fn pressed_lens_style(
    height: f32,
    press: f32,
    frost_at_rest: f32,
    magnification: f32,
    light_mode: bool,
    stretch: [f32; 2],
) -> GlassStyle {
    let mut style =
        GlassStyle::morphing_lens(height, press, frost_at_rest, magnification, light_mode);
    style.stretch = stretch;
    style
}

/// Accordion `pills` 标准三次贝塞尔缓动 `cubic-bezier(0.645, 0.045, 0.355, 1.0)`
pub fn accordion_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    cubic_bezier_y(t, 0.645, 0.045, 0.355, 1.0)
}

/// 牛顿迭代求解 1D 三次贝塞尔曲线 `y(x)`（兼容 y1 < 0 如 `REEL.ease = [0.35, -0.02, 0.43, 1]`）
pub fn cubic_bezier_y(x: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    let mut u = x;
    for _ in 0..14 {
        let inv = 1.0 - u;
        let bx = 3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u;
        if (bx - x).abs() < 1e-5 {
            break;
        }
        if bx < x {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    let inv = 1.0 - u;
    3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
}

/// Input 校验失败水平微抖动（严格对齐参考 `[0, -2, 2, -2, 2, 0]` 200ms 关键帧）
pub fn input_shake_x(progress: f32) -> f32 {
    let p = progress.clamp(0.0, 1.0);
    const KEYS: [f32; 6] = [0.0, -2.0, 2.0, -2.0, 2.0, 0.0];
    let scaled = p * (KEYS.len() - 1) as f32;
    let idx = (scaled.floor() as usize).min(KEYS.len() - 2);
    let frac = scaled - idx as f32;
    KEYS[idx] + (KEYS[idx + 1] - KEYS[idx]) * frac
}

/// DateReel 有限端（如 Year / AM-PM）超界橡皮筋阻力阻尼函数
/// （严格对齐 `glass-date-reel.tsx` `DATE_REEL.stretch`: `limit = 3.0` 行、`resistance = 0.5`）
pub fn date_reel_overdrag(offset: f32, min_idx: f32, max_idx: f32) -> f32 {
    const LIMIT_ROWS: f32 = 3.0;
    const RESISTANCE: f32 = 0.5;
    if offset < min_idx {
        min_idx - rubber_band(min_idx - offset, LIMIT_ROWS, RESISTANCE)
    } else if offset > max_idx {
        max_idx + rubber_band(offset - max_idx, LIMIT_ROWS, RESISTANCE)
    } else {
        offset
    }
}

/// iOS 26 Menu 抛射展开四弹簧参数（逐字对齐 `engine.ts` `MENU`, v3.4.6）
pub mod menu_throw_constants {
    pub const OPEN_PERIOD: f32 = 0.94;
    pub const OPEN_BOUNCE: f32 = 0.18;
    pub const CLOSE_PERIOD: f32 = 0.56;
    pub const CLOSE_BOUNCE: f32 = 0.10;
    pub const REACH_PERIOD: f32 = 0.43;
    pub const REACH_BOUNCE: f32 = 0.47;
    pub const SIZE_PERIOD: f32 = 0.33;
    pub const SIZE_BOUNCE: f32 = 0.0;
    pub const REACH_ACROSS_PERIOD: f32 = 0.54;
    pub const REACH_ACROSS_BOUNCE: f32 = 0.28;
    pub const SIZE_ACROSS_PERIOD: f32 = 0.58;
    pub const SIZE_ACROSS_BOUNCE: f32 = 0.20;
    pub const ROUND: f32 = 0.50;
    pub const ROUND_FROM: f32 = 0.55;
    pub const ROUND_UNTIL: f32 = 0.85;
    pub const LABEL_FROM: f32 = 0.01;
    pub const LABEL_TO: f32 = 0.12;
    pub const CONTENT_FROM: f32 = 0.30;
    pub const CONTENT_TO: f32 = 0.70;
    pub const CLOSE_FADE: f32 = 0.12;
    pub const CONTENT_ZOOM: f32 = 0.22;
    pub const CONTENT_ZOOM_FROM: f32 = 0.45;
    pub const FROST_FROM: f32 = 0.0;
    pub const FROST_TO: f32 = 0.30;
}

/// iOS 26 Menu 抛射展开帧几何结果（由 [`MenuThrowState::evaluate`] 输出）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuThrowFrame {
    pub cx: f32,
    pub cy: f32,
    pub half_w: f32,
    pub half_h: f32,
    pub radius: f32,
    pub label_alpha: f32,
    pub content_alpha: f32,
    pub content_scale: f32,
    pub frost_mix: f32,
}

/// iOS 26 Menu 四弹簧抛射运动学状态机（v3.4.6）：
/// 尺寸先到位、前缘超调约 1/7 冲过菜单位置再回弹，圆角从药丸平滑退圆至菜单圆角，内容先放大 1.22× 再落定。
#[derive(Debug, Clone, Copy)]
pub struct MenuThrowState {
    pub open_pace: Spring1D,
    pub edge_along: Spring1D,
    pub size_along: Spring1D,
    pub edge_across: Spring1D,
    pub size_across: Spring1D,
    pub content_alpha: f32,
    pub is_open: bool,
}

impl MenuThrowState {
    pub fn new(initial_open: bool) -> Self {
        let v = if initial_open { 1.0 } else { 0.0 };
        let open_sp = spring_from_period(
            menu_throw_constants::OPEN_PERIOD,
            menu_throw_constants::OPEN_BOUNCE,
        );
        Self {
            open_pace: Spring1D::new(v, open_sp),
            edge_along: Spring1D::new(
                v,
                spring_from_period(
                    menu_throw_constants::REACH_PERIOD,
                    menu_throw_constants::REACH_BOUNCE,
                ),
            ),
            size_along: Spring1D::new(
                v,
                spring_from_period(
                    menu_throw_constants::SIZE_PERIOD,
                    menu_throw_constants::SIZE_BOUNCE,
                ),
            ),
            edge_across: Spring1D::new(
                v,
                spring_from_period(
                    menu_throw_constants::REACH_ACROSS_PERIOD,
                    menu_throw_constants::REACH_ACROSS_BOUNCE,
                ),
            ),
            size_across: Spring1D::new(
                v,
                spring_from_period(
                    menu_throw_constants::SIZE_ACROSS_PERIOD,
                    menu_throw_constants::SIZE_ACROSS_BOUNCE,
                ),
            ),
            content_alpha: v,
            is_open: initial_open,
        }
    }

    pub fn set_open(&mut self, open: bool, tempo: GlassTempo) {
        self.is_open = open;
        let speed = match tempo {
            GlassTempo::Default => 1.0,
            GlassTempo::Quick => 1.45,
        };
        if open {
            self.open_pace.params = spring_from_period(
                menu_throw_constants::OPEN_PERIOD / speed,
                menu_throw_constants::OPEN_BOUNCE,
            );
            self.edge_along.params = spring_from_period(
                menu_throw_constants::REACH_PERIOD / speed,
                menu_throw_constants::REACH_BOUNCE,
            );
            self.size_along.params = spring_from_period(
                menu_throw_constants::SIZE_PERIOD / speed,
                menu_throw_constants::SIZE_BOUNCE,
            );
            self.edge_across.params = spring_from_period(
                menu_throw_constants::REACH_ACROSS_PERIOD / speed,
                menu_throw_constants::REACH_ACROSS_BOUNCE,
            );
            self.size_across.params = spring_from_period(
                menu_throw_constants::SIZE_ACROSS_PERIOD / speed,
                menu_throw_constants::SIZE_ACROSS_BOUNCE,
            );
        } else {
            let close_sp = spring_from_period(
                menu_throw_constants::CLOSE_PERIOD / speed,
                menu_throw_constants::CLOSE_BOUNCE,
            );
            self.open_pace.params = close_sp;
            self.edge_along.params = close_sp;
            self.size_along.params = close_sp;
            self.edge_across.params = close_sp;
            self.size_across.params = close_sp;
        }
        let target = if open { 1.0 } else { 0.0 };
        self.open_pace.set_target(target);
        self.edge_along.set_target(target);
        self.size_along.set_target(target);
        self.edge_across.set_target(target);
        self.size_across.set_target(target);
    }

    pub fn snap(&mut self, open: bool) {
        let v = if open { 1.0 } else { 0.0 };
        self.is_open = open;
        self.open_pace.snap(v);
        self.edge_along.snap(v);
        self.size_along.snap(v);
        self.edge_across.snap(v);
        self.size_across.snap(v);
        self.content_alpha = v;
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.open_pace.step(dt);
        let b = self.edge_along.step(dt);
        let c = self.size_along.step(dt);
        let d = self.edge_across.step(dt);
        let e = self.size_across.step(dt);

        let t = self.open_pace.value.clamp(0.0, 1.0);
        let follows = smoothstep(
            menu_throw_constants::CONTENT_FROM,
            menu_throw_constants::CONTENT_TO,
            t,
        );
        self.content_alpha = if !self.is_open {
            follows.min((self.content_alpha - dt / menu_throw_constants::CLOSE_FADE).max(0.0))
        } else {
            follows
        };
        a || b || c || d || e || (!self.is_open && self.content_alpha > 0.005)
    }

    /// 精确复刻 `glass-popup.tsx:687-705` 的 `axis(c0, h0, c1, h1, e, s)` 四弹簧包络合成
    pub fn evaluate(
        &self,
        trigger: [f32; 4],
        menu: [f32; 4],
        panel_radius: f32,
        along_y: bool,
    ) -> MenuThrowFrame {
        fn axis(c0: f32, h0: f32, c1: f32, h1: f32, e: f32, s: f32) -> (f32, f32) {
            let dh = h1 - h0;
            let w = ((c1 - c0).abs() / dh.abs().max(1.0)).clamp(0.0, 1.0);
            let q = lerp(e, s, w);
            let half = (h0 + dh * q).max(0.5);
            let dir = if (c1 - c0).abs() < 1e-4 {
                0.0
            } else {
                (c1 - c0).signum()
            };
            let mid = c0 + (c1 - c0) * e + w * dir * dh * (e - q);
            (mid, half)
        }

        let (t_cx, t_cy, t_hx, t_hy) = (
            trigger[0] + trigger[2] * 0.5,
            trigger[1] + trigger[3] * 0.5,
            trigger[2] * 0.5,
            trigger[3] * 0.5,
        );
        let (m_cx, m_cy, m_hx, m_hy) = (
            menu[0] + menu[2] * 0.5,
            menu[1] + menu[3] * 0.5,
            menu[2] * 0.5,
            menu[3] * 0.5,
        );

        let (ex, sx, ey, sy) = if along_y {
            (
                self.edge_across.value,
                self.size_across.value,
                self.edge_along.value,
                self.size_along.value,
            )
        } else {
            (
                self.edge_along.value,
                self.size_along.value,
                self.edge_across.value,
                self.size_across.value,
            )
        };
        let (cx, half_w) = axis(t_cx, t_hx, m_cx, m_hx, ex, sx);
        let (cy, half_h) = axis(t_cy, t_hy, m_cy, m_hy, ey, sy);

        let p = self.open_pace.value.clamp(0.0, 1.0);
        let half = half_w.min(half_h);
        let own = lerp(t_hx.min(t_hy), panel_radius.min(half), p);
        let round = (2.0 * menu_throw_constants::ROUND * half).max(own).min(half);
        let unround = smoothstep(
            menu_throw_constants::ROUND_FROM,
            menu_throw_constants::ROUND_UNTIL,
            p,
        );
        let radius = lerp(round, own, unround).min(half);

        let label_alpha = 1.0
            - smoothstep(
                menu_throw_constants::LABEL_FROM,
                menu_throw_constants::LABEL_TO,
                p,
            );
        let zoom_settle = smoothstep(menu_throw_constants::CONTENT_ZOOM_FROM, 1.0, p);
        let content_scale = 1.0 + menu_throw_constants::CONTENT_ZOOM * (1.0 - zoom_settle);
        let frost_mix = smoothstep(
            menu_throw_constants::FROST_FROM,
            menu_throw_constants::FROST_TO,
            p,
        );

        MenuThrowFrame {
            cx,
            cy,
            half_w,
            half_h,
            radius,
            label_alpha,
            content_alpha: self.content_alpha,
            content_scale,
            frost_mix,
        }
    }
}

/// 页面引力倾斜 + 环形柔焦 + 外扩涟漪常量（逐字对齐 `glass-gather.ts` `GATHER`）
pub mod gather_constants {
    pub const SPAN: f32 = 420.0;
    pub const REACH: f32 = 1.15;
    /// 收拢持续时长 360ms
    pub const IN_SEC: f32 = 0.36;
    /// 释放后收拢回弹的二次衰减时长 220ms
    pub const RELEASE_SEC: f32 = 0.22;
    /// 涟漪减速外扩总时长 1100ms
    pub const RUN_SEC: f32 = 1.10;
    /// 涟漪起步坡道 140ms / 120ms
    pub const RAMP_SEC: f32 = 0.14;
    pub const RING_IN_SEC: f32 = 0.12;
    /// 初始波前占比 0.08
    pub const PEEK: f32 = 0.08;
    pub const TIGHT: f32 = 28.0;
    pub const PULL: f32 = 0.16;
    pub const FALLOFF: f32 = 0.45;
    pub const HAZE: f32 = 16.0;
    pub const CREST: f32 = 22.0;
    pub const TROUGH: f32 = 8.0;
    pub const WAKE: f32 = 14.0;
    pub const SPLIT: f32 = 2.0;
    /// Theme Turn 期间远处压暗强度
    pub const THEME_TURN_DUSK: f32 = 0.09;
}

/// 页面引力倾斜 + 环形柔焦 + 外扩涟漪控制器（1:1 对齐 `glass-gather.ts`：`gatherPage` / `leanPage` / `pullPage`）
///
/// 通过 Vulkan 1.3 Pass 5 (`wave_sweep.frag`, `origin_mode = 5`) 在单次全屏 Pass 中执行纯折射 + 黄金角柔焦圆盘。
#[derive(Debug, Clone)]
pub struct GlassGather {
    pub active: bool,
    pub origin_px: [f32; 2],
    /// 引力内收强度 `0.0..=1.5`（1.0 = Toast 到来标准倾斜）
    pub lean: f32,
    /// 外扩涟漪线性相位 `k` in `0.0..=1.0`（着色器与 `front_norm()` 据此计算 `0.08 + 0.92*(1-(1-k)^2.4)` 减速前沿）
    pub ripple_progress: f32,
    /// 可选页面微暗化（0.0 = Toast 默认无暗化，0.09 = Theme Turn dusk）
    pub dusk: f32,
    elapsed: f32,
    gather_duration: f32,
    release_duration: f32,
    ripple_duration: f32,
    start_lean: f32,
    peak_lean: f32,
    manual: bool,
}

impl GlassGather {
    pub fn new(origin_px: [f32; 2]) -> Self {
        Self {
            active: false,
            origin_px,
            lean: 0.0,
            ripple_progress: 0.0,
            dusk: 0.0,
            elapsed: 0.0,
            gather_duration: gather_constants::IN_SEC,
            release_duration: gather_constants::RELEASE_SEC,
            ripple_duration: gather_constants::RUN_SEC,
            start_lean: 0.0,
            peak_lean: 1.0,
            manual: false,
        }
    }

    /// 触发一次完整的「360ms 向 `(x, y)` 聚拢 → 220ms 二次衰减释放 + 1100ms 减速涟漪」动画（对应 `gatherPage({ x, y })`）
    pub fn trigger(&mut self, origin_px: [f32; 2]) {
        self.trigger_with_dusk(origin_px, 0.0);
    }

    /// 触发带可选远处压暗（如 Theme Turn `dusk = 0.09`）的 Gather 动画
    pub fn trigger_with_dusk(&mut self, origin_px: [f32; 2], dusk: f32) {
        self.origin_px = origin_px;
        self.start_lean = if self.active { self.lean.clamp(0.0, 1.0) } else { 0.0 };
        self.peak_lean = 1.0;
        self.dusk = dusk.clamp(0.0, 0.35);
        self.active = true;
        self.manual = false;
        self.elapsed = 0.0;
        self.lean = self.start_lean;
        self.ripple_progress = 0.0;
    }

    /// 手动驱动引力倾斜与涟漪（对应 `leanPage` / `pullPage`）
    pub fn set_manual(&mut self, origin_px: [f32; 2], lean: f32, ripple_progress: f32, dusk: f32) {
        self.origin_px = origin_px;
        self.manual = true;
        self.lean = lean.clamp(0.0, 2.0);
        self.ripple_progress = ripple_progress.clamp(0.0, 1.0);
        self.dusk = dusk.clamp(0.0, 0.35);
        self.active = self.lean > 0.005 || (self.ripple_progress > 0.005 && self.ripple_progress < 0.995);
    }

    /// 当前减速外扩前沿归一化半径 `0.08 + 0.92 * (1 - (1 - k)^2.4)`（对齐 `glass-gather.ts`）
    pub fn front_norm(&self) -> f32 {
        let k = self.ripple_progress.clamp(0.0, 1.0);
        if k <= 0.001 {
            return 0.0;
        }
        gather_constants::PEEK + (1.0 - gather_constants::PEEK) * (1.0 - (1.0 - k).powf(2.4))
    }

    /// 当前涟漪环能量 `(1 - k)^1.2 * smoothstep(since/140ms) * smoothstep(since/120ms)`
    pub fn ring_strength(&self) -> f32 {
        let k = self.ripple_progress.clamp(0.0, 1.0);
        if k <= 0.001 {
            return 0.0;
        }
        let since = k * self.ripple_duration;
        (1.0 - k).powf(1.2)
            * smoothstep(0.0, gather_constants::RAMP_SEC, since)
            * smoothstep(0.0, gather_constants::RING_IN_SEC, since)
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !self.active || self.manual {
            return false;
        }
        self.elapsed += dt.max(0.0);
        let total = self.gather_duration + self.ripple_duration;
        if self.elapsed >= total {
            self.active = false;
            self.lean = 0.0;
            self.ripple_progress = 0.0;
            return false;
        }
        if self.elapsed < self.gather_duration {
            let pull = (self.elapsed / self.gather_duration).clamp(0.0, 1.0);
            // 对齐 glass-gather.ts: top0 = from + (1 - from) * ease(pull) * pull
            let ease_p = smoothstep(0.0, 1.0, pull);
            self.lean = self.start_lean + (self.peak_lean - self.start_lean) * ease_p * pull;
            self.ripple_progress = 0.0;
        } else {
            let since = (self.elapsed - self.gather_duration).max(0.0);
            let k = (since / self.ripple_duration).clamp(0.0, 1.0);
            // 对齐 glass-gather.ts: 220ms 二次衰减释放
            let rel = (1.0 - since / self.release_duration).max(0.0);
            self.lean = self.peak_lean * rel * rel;
            self.ripple_progress = k;
        }
        true
    }

    pub fn to_wave_params(&self) -> SweepWaveParams {
        self.to_wave_params_for_surface(false)
    }

    pub fn to_wave_params_for_surface(&self, light_surface: bool) -> SweepWaveParams {
        SweepWaveParams {
            active: self.active,
            origin_mode: 5,
            origin_px: self.origin_px,
            progress: self.ripple_progress,
            lean: self.lean,
            colors: [
                [0.0, 0.0, 0.0, self.dusk],
                [0.0; 4],
                [0.0; 4],
                [1.0, 1.0, 1.0, 1.0],
            ],
        }
        .with_light_surface(light_surface)
    }
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
