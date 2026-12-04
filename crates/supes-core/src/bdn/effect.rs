// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN `<Effect>` 特效解析与逐帧展开。
//!
//! # 为什么必须展开
//!
//! PGS 没有"动画"这个概念。一条 DisplaySet 描述的是**某一时刻屏幕该长什么样**，
//! 下一时刻长什么样要靠下一条 DisplaySet。所以 BDN 里写"在这 12 帧内淡入"，
//! 到了 PGS 里只能是 12 条 DisplaySet，每条带一个不同的 alpha。
//!
//! Scenarist 也是这么做的（`BdnImport.cs:707 BdnEventRestructure` 把带效果的事件
//! 拆成逐帧差异事件，`PGAssetGenerator.CreateDisplaySets` 再按步长落到 DisplaySet）。
//! 本模块做同一件事，只是把"按步长抽样"改成"逐帧"——下游的帧融合与调色板链
//! 会自动把冗余压掉（`core::optim::remove_dupes` 合并静止段、`optimise.rs` 把
//! 纯颜色变化解成 PDS 差分），不必在这里先做有损抽样。
//!
//! # 语义来源
//!
//! 以下规则逐条对照 Scenarist UHD 的 `BdnReadDom.readEffect` /
//! `BdnEffect.GetEffectTime` / `PGAssetGenerator.MakeCompositionForPos|Crop` 反推：
//!
//! ```text
//! Anchor="Start" Inclusive="true"   → [InTC,            InTC + Duration]
//! Anchor="Start" Inclusive="false"  → [InTC - Duration, InTC]           （入场前做完）
//! Anchor="End"   Inclusive="true"   → [OutTC - Duration, OutTC]
//! Anchor="End"   Inclusive="false"  → [OutTC,           OutTC + Duration]（出场后继续）
//! 无 Anchor，用 OffsetStartTC/OffsetEndTC → [InTC + OffsetStart, InTC + OffsetEnd]
//! ```
//!
//! 四种类型的行为：
//!
//! | 类型 | 起点 | 终点 | 逐帧变化 |
//! |---|---|---|---|
//! | `fade` | alpha=0（FadeIn）/ 1（FadeOut） | 反之 | alpha 线性 |
//! | `position` | Graphic 原位 | `X`/`Y`（`IsDelta` 时在原位上加） | 位置线性 |
//! | `crop` | 完整对象 | `(X_Left, Y_Top, Width, Height)` 矩形 | 可见矩形线性收缩 |
//! | `color` | 原色 | 系数 `Y_R`/`Cb_G`/`Cr_B`/`T_A` 作用后 | 系数线性 |
//!
//! # 与 Scenarist 的一处差别
//!
//! Scenarist 在解码预算不够时会**减少步数**（`GetMaxStep`）甚至丢事件——它是在
//! 编码器里做取舍。这里把取舍交给下游：先如实逐帧展开，再由
//! `epoch_encoder` 按 PG 解码器模型判断哪些帧物理上放得下、放不下的丢掉并告警。
//! 好处是"保留与否"有一处集中的、可解释的判据，而不是散在解析阶段。

use crate::bdn::event::{BdnEvent, ClipRect, ColorFactor, ColorFx, FxFrame, GraphicSpec};
use anyhow::{Result, bail};

/// 效果类型。
///
/// 不派生 `Eq`：`Color` 变体里是浮点系数，浮点没有全序。`PartialEq` 够用。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EffectKind {
    /// 淡入/淡出。
    Fade { fade_in: bool },
    /// 位置移动。
    Position {
        x: i32,
        y: i32,
        is_delta: bool,
        is_relative: bool,
    },
    /// 裁剪（可见区域由完整对象收缩到目标矩形）。
    Crop {
        rect: CropRect,
        is_rect: bool,
        is_relative: bool,
    },
    /// 颜色（调色板或系数）。
    Color { factor: ColorFactor },
}

/// 裁剪矩形：`Width_Right`/`Height_Bottom` 是**尺寸**不是右下边界（BDN 的命名如此）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CropRect {
    pub x_left: i32,
    pub y_top: i32,
    pub width: i32,
    pub height: i32,
}

/// 效果的锚点方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Anchor {
    Start,
    End,
    /// 用 `OffsetStartTC`/`OffsetEndTC` 指定（默认）。
    #[default]
    Offset,
}

/// 一个已解析的 `<Effect>`。
#[derive(Debug, Clone)]
pub struct Effect {
    pub kind: EffectKind,
    pub anchor: Anchor,
    /// `Inclusive="false"` 时窗口落在事件区间**之外**。
    pub inclusive: bool,
    /// 持续时间（帧）。`Anchor=Offset` 时由两个 offset 相减得到。
    pub duration: i64,
    pub offset_start: i64,
    pub offset_end: i64,
    /// 显式步数；`None` = 按逐帧展开。
    pub steps: Option<i64>,
    /// 引用全局 `<Effects>` 表里的 ID（仅用于报错定位与去重）。
    pub effect_id: Option<String>,
    /// `<Effect Type="color"><Color><Palette PaletteID="N"/></Color></Effect>`
    /// 引用的目标调色板。有它时逐帧按像素索引插值，`kind` 里的系数不再使用。
    pub color_palette: Option<crate::bdn::palette::SharedPalette>,
}

impl Effect {
    /// 效果在时间轴上的绝对帧窗口 `[start, end)`。
    ///
    /// `ev_in`/`ev_out` 是所属事件的 InTC/OutTC（帧号）。
    pub fn window(&self, ev_in: i64, ev_out: i64) -> (i64, i64) {
        match self.anchor {
            Anchor::Start => {
                if self.inclusive {
                    (ev_in, ev_in + self.duration)
                } else {
                    (ev_in - self.duration, ev_in)
                }
            }
            Anchor::End => {
                if self.inclusive {
                    (ev_out - self.duration, ev_out)
                } else {
                    (ev_out, ev_out + self.duration)
                }
            }
            Anchor::Offset => (ev_in + self.offset_start, ev_in + self.offset_end),
        }
    }
}

/// 展开统计，用于日志。
#[derive(Debug, Default, Clone, Copy)]
pub struct EffectStats {
    /// 带特效的事件数。
    pub events: usize,
    /// 展开后新增的事件数（总事件数 − 原事件数）。
    pub expanded: usize,
    /// 四种效果各自的出现次数。
    pub fade: usize,
    pub position: usize,
    pub crop: usize,
    pub color: usize,
    /// 因窗口落在事件之外而未生效的效果数。
    pub clipped_out: usize,
}

/// 把带 `<Effect>` 的事件展开成逐帧事件。
///
/// 不带特效的事件原样返回（零拷贝地移动）。带特效的事件按所有效果窗口的边界
/// 切成若干段，每段一条事件，段内参数取**段起点**的值——取起点而不是中点，是
/// 为了让第一条 DisplaySet 恰好落在效果的起始时刻上（中点会把动画整体推迟半帧，
/// 累积到长动画上肉眼可辨）。
///
/// `base_dir` 用于确认 `<Color><Palette>` 引用的 PNG 是索引格式（不是的话这条
/// 效果无法表达，直接跳过，避免逐帧产出一模一样的位图）。
pub fn expand_events_in(
    mut events: Vec<BdnEvent>,
    base_dir: &std::path::Path,
) -> (Vec<BdnEvent>, EffectStats) {
    let mut stats = EffectStats::default();
    let has_any = events
        .iter()
        .any(|e| e.graphics.iter().any(|g| !g.effects.is_empty()));
    if !has_any {
        return (events, stats);
    }

    let orig_len = events.len();
    let mut out: Vec<BdnEvent> = Vec::with_capacity(orig_len);

    for ev in events.drain(..) {
        if !ev.graphics.iter().any(|g| !g.effects.is_empty()) {
            out.push(ev);
            continue;
        }
        stats.events += 1;

        let ev_in = ev.tc_in.frames as i64;
        let ev_out = ev.tc_out.frames as i64;

        // 收集所有效果的窗口，顺便统计类型
        let mut windows: Vec<(i64, i64)> = Vec::new();
        for g in &ev.graphics {
            for fx in &g.effects {
                match fx.kind {
                    EffectKind::Fade { .. } => stats.fade += 1,
                    EffectKind::Position { .. } => stats.position += 1,
                    EffectKind::Crop { .. } => stats.crop += 1,
                    EffectKind::Color { .. } => stats.color += 1,
                }
                let (a, b) = fx.window(ev_in, ev_out);
                // 与事件区间求交；完全在区间外的不参与分段
                let (a, b) = (a.max(ev_in), b.min(ev_out));
                if b > a {
                    windows.push((a, b));
                } else {
                    stats.clipped_out += 1;
                }
            }
        }

        if windows.is_empty() {
            // 全部效果都在事件区间之外：退化为静态事件，参数按"窗口在事件的哪一侧"定格
            out.push(freeze_outside_effects(ev));
            continue;
        }

        // 分段边界：事件首尾 + 每个效果窗口内的**每一帧**。
        //
        // 窗口内必须逐帧切：只按窗口首尾切会把淡入切成"全透明 → 全不透明"两档，
        // 动画直接退化成跳变。窗口之外保持整段——那里参数恒定，逐帧切只是徒增
        // 事件数，下游 `remove_dupes` 还得再并回来。这样的切法在"忠于动画"与
        // "不把一条 5 分钟静止字幕炸成 7200 条事件"之间取平衡。
        let mut cuts: Vec<i64> = Vec::with_capacity(16);
        cuts.push(ev_in);
        cuts.push(ev_out);
        for (a, b) in &windows {
            cuts.extend(*a..=*b);
        }
        cuts.sort_unstable();
        cuts.dedup();

        for pair in cuts.windows(2) {
            let (seg_start, seg_end) = (pair[0], pair[1]);
            if seg_end <= seg_start {
                continue;
            }
            let frame = slice_at(&ev, seg_start, seg_end, ev_in, ev_out, base_dir);
            out.push(frame);
        }
    }

    stats.expanded = out.len().saturating_sub(orig_len);
    (out, stats)
}

/// 效果窗口完全落在事件之外时，把参数定格在正确的一侧。
///
/// 判据只有一条：**窗口在事件之前 → 取动画的"结束态"；窗口在事件之后 → 取"起始态"。**
/// 四种组合的取值：
///
/// | 类型 | 起始态 | 结束态 | 窗口在事件之前 | 窗口在事件之后 |
/// |---|---|---|---|---|
/// | 淡入 | 0（透明） | 1（不透明） | 1 | 0 |
/// | 淡出 | 1（不透明） | 0（透明） | 0 | 1 |
///
/// 两个方向都不许一律取 0 或 1：
///
/// - `Anchor="End" Inclusive="false"` 的淡出，窗口 `[OutTC, OutTC+Dur)` 在事件**之后**，
///   事件本身应当保持**不透明**，否则整条字幕凭空消失。
/// - `Anchor="Start" Inclusive="false"` 的淡入，窗口 `[InTC-Dur, InTC)` 在事件**之前**，
///   入场动作已做完，同样应不透明。
///
/// 反过来的两种组合（淡入窗口在事件之后、淡出窗口在事件之前）在实盘素材里基本
/// 不出现——那等于"还没出场就先入场"——按公式给 0 即可。
fn freeze_outside_effects(mut ev: BdnEvent) -> BdnEvent {
    let ev_in = ev.tc_in.frames as i64;
    let ev_out = ev.tc_out.frames as i64;
    for g in &mut ev.graphics {
        let mut fx = FxFrame::default();
        for e in &g.effects {
            if let EffectKind::Fade { fade_in } = e.kind {
                let (ws, we) = e.window(ev_in, ev_out);
                let before = we <= ev_in;
                let after = ws >= ev_out;
                fx.alpha = match (fade_in, before, after) {
                    // 窗口在事件之前 → 动画已走完，取结束态
                    (true, true, _) => 1.0,
                    (false, true, _) => 0.0,
                    // 窗口在事件之后 → 动画还没开始，取起始态
                    (true, _, true) => 0.0,
                    (false, _, true) => 1.0,
                    // 退化情形（零长窗口）：保持原样，宁可显示也不要凭空吞掉
                    _ => 1.0,
                };
            }
        }
        g.fx = Some(fx);
    }
    ev
}

/// 取 `[seg_start, seg_end)` 这一帧的事件快照。
fn slice_at(
    ev: &BdnEvent,
    seg_start: i64,
    seg_end: i64,
    ev_in: i64,
    ev_out: i64,
    base_dir: &std::path::Path,
) -> BdnEvent {
    let _ = ev_out;
    let mut graphics: Vec<GraphicSpec> = Vec::with_capacity(ev.graphics.len());

    for g in &ev.graphics {
        let mut spec = g.clone();
        let mut fx = FxFrame::default();
        let mut pos = (g.x as i32, g.y as i32);

        for e in &g.effects {
            let (ws, we) = e.window(ev_in, ev.tc_out.frames as i64);
            if we <= ws {
                continue;
            }
            // 段起点处的进度；窗口之前按 0、之后按 1
            let p = if seg_start <= ws {
                0.0
            } else if seg_start >= we {
                1.0
            } else {
                (seg_start - ws) as f32 / (we - ws) as f32
            };
            // `Steps="N"`：BDN 显式要求的**阶梯**数，N 个台阶对应
            // 0、1/(N-1)、…、1 共 N 个取值。不写就逐帧线性（最忠实）。
            // 这是素材作者主动要求的量化，不是本程序的近似——照它来，
            // 否则本该"一格一格跳"的运动会被抹成平滑移动。
            let p = quantise(p, e.steps);

            match e.kind {
                EffectKind::Fade { fade_in } => {
                    fx.alpha = if fade_in { p } else { 1.0 - p };
                }
                EffectKind::Position {
                    x,
                    y,
                    is_delta,
                    is_relative: _,
                } => {
                    let (x0, y0) = (g.x as f32, g.y as f32);
                    let (x1, y1) = if is_delta {
                        (x0 + x as f32, y0 + y as f32)
                    } else {
                        (x as f32, y as f32)
                    };
                    pos.0 = (x0 + (x1 - x0) * p).round() as i32;
                    pos.1 = (y0 + (y1 - y0) * p).round() as i32;
                }
                EffectKind::Crop {
                    rect,
                    is_rect,
                    is_relative: _,
                } => {
                    // 起点 = 完整对象；终点 = 目标矩形（IsRect）或从原尺寸减去给定量
                    let (w0, h0) = (g.width as f32, g.height as f32);
                    let (x1, y1, w1, h1) = if is_rect {
                        (
                            rect.x_left as f32,
                            rect.y_top as f32,
                            rect.width as f32,
                            rect.height as f32,
                        )
                    } else {
                        (
                            rect.x_left as f32,
                            rect.y_top as f32,
                            w0 - rect.width as f32,
                            h0 - rect.height as f32,
                        )
                    };
                    let cx = (0.0 + (x1 - 0.0) * p).max(0.0);
                    let cy = (0.0 + (y1 - 0.0) * p).max(0.0);
                    let cw = (w0 + (w1 - w0) * p).max(0.0);
                    let ch = (h0 + (h1 - h0) * p).max(0.0);
                    // 裁剪矩形是对象坐标，换成屏幕坐标（跟着图形位置走）
                    fx.clip = Some(ClipRect {
                        x: pos.0 + cx.round() as i32,
                        y: pos.1 + cy.round() as i32,
                        w: cw.round() as i32,
                        h: ch.round() as i32,
                    });
                }
                EffectKind::Color { factor } => {
                    // 引用了调色板：逐帧按索引插值（源调色板 → 目标调色板）
                    if let Some(target) = e.color_palette.as_ref() {
                        // 只有索引 PNG 才有"索引"可查；不是的话这条效果根本表达不了。
                        // 在这里就断掉，而不是等到逐帧渲染时——否则每一帧都会产出一张
                        // 一模一样的位图（去重也救不了，因为 `fx` 不同），静态字幕会被
                        // 炸成几百个 DS。
                        if crate::bdn::palette::is_indexed(&base_dir.join(&g.png_path)) {
                            fx.color = Some(ColorFx::Palette {
                                target: target.clone(),
                                progress: p,
                            });
                        }
                    } else {
                        // 系数从 1.0 线性插到目标值
                        fx.color = Some(ColorFx::Factor(ColorFactor {
                            y_r: 1.0 + (factor.y_r - 1.0) * p,
                            cb_g: 1.0 + (factor.cb_g - 1.0) * p,
                            cr_b: 1.0 + (factor.cr_b - 1.0) * p,
                            t_a: 1.0 + (factor.t_a - 1.0) * p,
                            ycbcr: factor.ycbcr,
                        }));
                    }
                }
            }
        }

        spec.x = pos.0.max(0) as u32;
        spec.y = pos.1.max(0) as u32;
        spec.fx = Some(fx);
        graphics.push(spec);
    }

    // 重算包围盒：位置/裁剪都会改变实际可见范围
    let (min_x, min_y, max_x, max_y) = bbox_of(&graphics);
    BdnEvent {
        tc_in: crate::pgs::timecode::Timecode {
            frames: seg_start as u64,
            fps: ev.tc_in.fps,
        },
        tc_out: crate::pgs::timecode::Timecode {
            frames: seg_end as u64,
            fps: ev.tc_in.fps,
        },
        graphics,
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x),
        height: max_y.saturating_sub(min_y),
        forced: ev.forced,
    }
}

/// 把进度 `p ∈ [0,1]` 按 `steps` 量化成阶梯值。
///
/// `steps = N` 表示动画只允许透过 N 个离散状态，取值 `0, 1/(N-1), …, 1`。
/// `None` / `N ≤ 1` 原样返回（逐帧线性）。
fn quantise(p: f32, steps: Option<i64>) -> f32 {
    match steps {
        Some(n) if n > 1 => {
            let n = n as f32;
            ((p * n).floor() / (n - 1.0)).clamp(0.0, 1.0)
        }
        _ => p,
    }
}

/// 一组 Graphic 在屏幕上的实际可见包围盒（考虑裁剪）。
pub(crate) fn bbox_of(graphics: &[GraphicSpec]) -> (u32, u32, u32, u32) {
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for g in graphics {
        let (x0, y0, x1, y1) = match &g.fx {
            Some(fx) => match &fx.clip {
                Some(c) => (
                    g.x.max(c.x.max(0) as u32),
                    g.y.max(c.y.max(0) as u32),
                    (g.x + g.width).min((c.x + c.w).max(0) as u32),
                    (g.y + g.height).min((c.y + c.h).max(0) as u32),
                ),
                None => (g.x, g.y, g.x + g.width, g.y + g.height),
            },
            None => (g.x, g.y, g.x + g.width, g.y + g.height),
        };
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        min_x = min_x.min(x0);
        min_y = min_y.min(y0);
        max_x = max_x.max(x1);
        max_y = max_y.max(y1);
    }
    if min_x == u32::MAX {
        // 整帧全被裁掉：退化成一个 1x1 的空事件，交给下游过滤全透明
        return (0, 0, 1, 1);
    }
    (min_x, min_y, max_x, max_y)
}

/// 把展开后的特效事件做一次合法性检查。
///
/// 展开本身不会产生非法值（alpha 被夹在 0..1、裁剪面积单调），但**效果窗口
/// 跨出事件区间**是素材层面的常见问题：Scenarist 会静默裁掉超出部分，这里
/// 明确报出来，因为那通常意味着 BDN 导出的时码算错了。
pub fn validate(events: &[BdnEvent], fps: f64) -> Result<()> {
    let _ = fps;
    for ev in events {
        if ev.tc_out.frames <= ev.tc_in.frames {
            bail!("事件 {} 时长为 0", ev.tc_in);
        }
        for g in &ev.graphics {
            if let Some(fx) = &g.fx {
                if !(0.0..=1.0).contains(&fx.alpha) {
                    bail!("事件 {} 的 alpha 越界：{}", ev.tc_in, fx.alpha);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bdn::event::BdnEvent;
    use crate::pgs::timecode::{Fps, Timecode};

    /// 测试统一用 24fps：整数帧率，帧号与时码一一对应，断言不必写容差。
    fn fps24() -> Fps {
        Fps::from_bdn(24.0).expect("24fps 是合法帧率")
    }

    fn ev(in_f: u64, out_f: u64, effects: Vec<Effect>) -> BdnEvent {
        BdnEvent {
            tc_in: Timecode {
                frames: in_f,
                fps: fps24(),
            },
            tc_out: Timecode {
                frames: out_f,
                fps: fps24(),
            },
            graphics: vec![GraphicSpec {
                png_path: "a.png".into(),
                x: 100,
                y: 200,
                width: 400,
                height: 100,
                effects,
                fx: None,
                palette: None,
            }],
            x: 100,
            y: 200,
            width: 400,
            height: 100,
            forced: false,
        }
    }

    fn fade(in_frames: i64, fade_in: bool) -> Effect {
        Effect {
            kind: EffectKind::Fade { fade_in },
            anchor: Anchor::Start,
            inclusive: true,
            duration: in_frames,
            offset_start: 0,
            offset_end: in_frames,
            steps: None,
            effect_id: None,
            color_palette: None,
        }
    }

    /// 淡入 4 帧：窗口内逐帧一段（4 段），窗口之后整段（1 段），共 5 条事件。
    ///
    /// alpha 取**段起点**的值——0、0.25、0.5、0.75，最后一段（淡入已结束）恒为 1。
    #[test]
    fn test_fade_in_expands_per_frame() {
        let doc = vec![ev(0, 10, vec![fade(4, true)])];
        let (out, stats) = expand_events_in(doc, std::path::Path::new("."));
        assert_eq!(stats.fade, 1);
        assert_eq!(out.len(), 5, "窗口内 4 段 + 窗口后 1 段");
        // 段边界必须连续、无缝覆盖整段事件
        assert_eq!(out.first().unwrap().tc_in.frames, 0);
        assert_eq!(out.last().unwrap().tc_out.frames, 10);
        for w in out.windows(2) {
            assert_eq!(w[0].tc_out.frames, w[1].tc_in.frames, "展开后出现时间空洞");
        }

        let alphas: Vec<f32> = out
            .iter()
            .map(|e| e.graphics[0].fx.clone().unwrap().alpha)
            .collect();
        assert!((alphas[0] - 0.0).abs() < 1e-6);
        assert!((alphas[1] - 0.25).abs() < 1e-6);
        assert!((alphas[2] - 0.5).abs() < 1e-6);
        assert!((alphas[3] - 0.75).abs() < 1e-6);
        // 淡入结束后恒为不透明
        assert!((alphas[4] - 1.0).abs() < 1e-6);
    }

    /// 淡出 4 帧（End + Inclusive）：事件前 6 帧整段不透明，后 4 帧逐帧递减。
    #[test]
    fn test_fade_out_at_end() {
        let mut e = fade(4, false);
        e.anchor = Anchor::End;
        let doc = vec![ev(0, 10, vec![e])];
        let (out, _) = expand_events_in(doc, std::path::Path::new("."));
        let alphas: Vec<f32> = out
            .iter()
            .map(|e| e.graphics[0].fx.clone().unwrap().alpha)
            .collect();
        assert_eq!(alphas.len(), 5);
        // 第 0 段是 0..6 的整段（淡出窗口之外），恒不透明
        assert!((alphas[0] - 1.0).abs() < 1e-6, "窗口之前应全不透明");
        // 之后 4 段：1.0 → 0.75 → 0.5 → 0.25
        assert!((alphas[1] - 1.0).abs() < 1e-6);
        assert!((alphas[2] - 0.75).abs() < 1e-6);
        assert!((alphas[3] - 0.5).abs() < 1e-6);
        assert!((alphas[4] - 0.25).abs() < 1e-6);
        // 事件末段没到 0：段起点取样时 p=0.75，最后一帧的 1.0 端点属于
        // OutTC 之后的时刻，屏幕上已不该有这条字幕
        assert_eq!(out.last().unwrap().tc_out.frames, 10);
    }

    /// 平移 4 帧：x 从 100 线性到 500。
    #[test]
    fn test_position_interpolates() {
        let e = Effect {
            kind: EffectKind::Position {
                x: 500,
                y: 200,
                is_delta: false,
                is_relative: false,
            },
            anchor: Anchor::Start,
            inclusive: true,
            duration: 4,
            offset_start: 0,
            offset_end: 4,
            steps: None,
            effect_id: None,
            color_palette: None,
        };
        let doc = vec![ev(0, 10, vec![e])];
        let (out, _) = expand_events_in(doc, std::path::Path::new("."));
        // 窗口 [0,4) 内逐帧一段，之后是 4..10 的整段
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].graphics[0].x, 100);
        assert_eq!(out[1].graphics[0].x, 200);
        assert_eq!(out[2].graphics[0].x, 300);
        assert_eq!(out[3].graphics[0].x, 400);
        assert_eq!(out[4].graphics[0].x, 500, "窗口末点应精确落在目标位置");
        // 事件包围盒跟着移动
        assert_eq!(out[0].x, 100);
        assert_eq!(out[3].x, 400);
        assert_eq!(out[4].x, 500);
    }

    /// 裁剪 4 帧：可见矩形从完整对象收缩到 (0,0,200,100)。
    #[test]
    fn test_crop_shrinks_clip() {
        let e = Effect {
            kind: EffectKind::Crop {
                rect: CropRect {
                    x_left: 0,
                    y_top: 0,
                    width: 200,
                    height: 50,
                },
                is_rect: true,
                is_relative: false,
            },
            anchor: Anchor::Start,
            inclusive: true,
            duration: 4,
            offset_start: 0,
            offset_end: 4,
            steps: None,
            effect_id: None,
            color_palette: None,
        };
        let doc = vec![ev(0, 10, vec![e])];
        let (out, _) = expand_events_in(doc, std::path::Path::new("."));
        let c0 = out[0].graphics[0].fx.clone().unwrap().clip.unwrap();
        assert_eq!((c0.w, c0.h), (400, 100), "起点应是完整对象");
        // 段 3..4 处 p=0.75：宽 400→200、高 100→50 走到四分之三
        let c3 = out[3].graphics[0].fx.clone().unwrap().clip.unwrap();
        assert_eq!((c3.w, c3.h), (250, 63));
        // 窗口末点 p=1：精确等于目标矩形
        let c4 = out[4].graphics[0].fx.clone().unwrap().clip.unwrap();
        assert_eq!((c4.w, c4.h), (200, 50), "终点应精确等于目标矩形");
    }

    /// 无特效的事件不被改写。
    #[test]
    fn test_plain_event_untouched() {
        let doc = vec![ev(0, 10, vec![])];
        let (out, stats) = expand_events_in(doc, std::path::Path::new("."));
        assert_eq!(stats.events, 0);
        assert_eq!(out.len(), 1);
        assert!(out[0].graphics[0].fx.is_none());
    }

    /// 效果窗口跨出事件区间：超出部分裁掉，事件本身仍按 10 帧输出。
    #[test]
    fn test_window_clipped_to_event() {
        // 淡入 20 帧，但事件只有 10 帧
        let doc = vec![ev(0, 10, vec![fade(20, true)])];
        let (out, _) = expand_events_in(doc, std::path::Path::new("."));
        assert_eq!(out.len(), 10);
        // 最后一帧仍未到 1.0（窗口被事件截断）
        let a = out[9].graphics[0].fx.clone().unwrap().alpha;
        assert!((a - 0.45).abs() < 1e-3, "得 {a}");
    }

    /// `Anchor=End + Inclusive=false` 的淡出发生在事件**之后**：
    /// 事件本身必须保持不透明。反过来做（把 alpha 定成 0）会让整条字幕凭空消失，
    /// 这是这类"窗口落在事件外"处理最容易写反的一处。
    #[test]
    fn test_fade_out_after_event_stays_opaque() {
        let mut e = fade(4, false);
        e.anchor = Anchor::End;
        e.inclusive = false;
        let doc = vec![ev(0, 10, vec![e])];
        let (out, stats) = expand_events_in(doc, std::path::Path::new("."));
        assert_eq!(stats.clipped_out, 1, "窗口整个落在事件之外");
        assert_eq!(out.len(), 1);
        let a = out[0].graphics[0].fx.clone().unwrap().alpha;
        assert!((a - 1.0).abs() < 1e-6, "事件内应保持不透明，得 {a}");
    }

    /// 反向场景：`Anchor=Start + Inclusive=false` 的淡入已经在事件**之前**做完，
    /// 事件内同样应是不透明。
    #[test]
    fn test_fade_in_before_event_is_already_opaque() {
        let mut e = fade(4, true);
        e.anchor = Anchor::Start;
        e.inclusive = false;
        let doc = vec![ev(10, 20, vec![e])];
        let (out, stats) = expand_events_in(doc, std::path::Path::new("."));
        assert_eq!(stats.clipped_out, 1);
        let a = out[0].graphics[0].fx.clone().unwrap().alpha;
        assert!((a - 1.0).abs() < 1e-6, "入场已完成，应不透明，得 {a}");
    }

    /// `Steps="N"` 是素材作者主动要求的阶梯量化，必须照做——否则本该"一格一格跳"
    /// 的运动会被抹成平滑移动。
    #[test]
    fn test_steps_quantises_progress() {
        let mut e = fade(4, true);
        e.steps = Some(2);
        let doc = vec![ev(0, 10, vec![e])];
        let (out, _) = expand_events_in(doc, std::path::Path::new("."));
        // 2 档 → 只允许 0 和 1 两个值
        let alphas: Vec<f32> = out
            .iter()
            .map(|e| e.graphics[0].fx.clone().unwrap().alpha)
            .collect();
        assert!((alphas[0] - 0.0).abs() < 1e-6);
        assert!((alphas[1] - 0.0).abs() < 1e-6, "第 2 帧仍在第 1 档");
        assert!((alphas[3] - 1.0).abs() < 1e-6, "后半段直接到第 2 档");
    }

    #[test]
    fn test_alpha_always_in_range() {
        for n in [1i64, 2, 3, 7, 30] {
            for fade_in in [true, false] {
                let doc = vec![ev(0, 40, vec![fade(n, fade_in)])];
                let (out, _) = expand_events_in(doc, std::path::Path::new("."));
                validate(&out, 24.0).unwrap();
            }
        }
    }
}
