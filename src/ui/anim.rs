// SPDX-License-Identifier: GPL-3.0-or-later
//! 切页动画：WinUI 3 的「入场」——新页面从下方一小段滑上来，同时淡入。
//!
//! egui 是立即模式，没有"页面对象"可以挪。做法是切页时记下时刻，之后每个面板
//! 画内容时用 [`enter`] 包一层：按经过的时间把这一层画出来的图形整体往下平移
//! 一点、调低不透明度，动画期间每帧重绘，结束后什么都不做。
//!
//! 只动**画出来的样子**，不动命中区域：动画不到 0.3 秒，期间点下去落在最终位置
//! 上，与 WinUI 的行为一致。

use egui::{Context, Id, Ui, emath::TSTransform, vec2};

/// 动画时长（秒）。
const DURATION: f64 = 0.28;
/// 起始时往下偏移的距离（点）。
const OFFSET: f32 = 28.0;

fn key() -> Id {
    Id::new("page_enter_started")
}

/// 切页时调用：从这一刻开始播入场动画。
pub fn page_switched(ctx: &Context) {
    start_after(ctx, 0.0);
}

/// 过 `delay` 秒再开始播入场动画；在那之前内容保持完全透明、停在起点。
///
/// 启动时用：窗口现身前几帧就把动画"挂上"，窗口一出现，内容正好从起点开始
/// 滑上来，与系统的开窗动画叠在一起。
pub fn start_after(ctx: &Context, delay: f64) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(key(), now + delay));
}

/// 当前入场进度，已缓动（`0.0` 刚开始 → `1.0` 结束）。
fn progress(ctx: &Context) -> f32 {
    let Some(start) = ctx.data(|d| d.get_temp::<f64>(key())) else {
        return 1.0;
    };
    let p = ((ctx.input(|i| i.time) - start) / DURATION).clamp(0.0, 1.0) as f32;
    // ease-out cubic：一开始快，落定时很轻。尚未开始（`p == 0`）时停在起点
    1.0 - (1.0 - p).powi(3)
}

/// 用入场动画包住一块内容。动画结束后直接画，没有额外开销。
pub fn enter<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    let e = progress(ui.ctx());
    if e >= 1.0 {
        return add_contents(ui);
    }
    ui.ctx().request_repaint();
    ui.multiply_opacity(e);
    let shift = TSTransform::from_translation(vec2(0.0, (1.0 - e) * OFFSET));
    ui.with_visual_transform(shift, add_contents).inner
}
