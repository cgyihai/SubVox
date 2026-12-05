// SPDX-License-Identifier: GPL-3.0-or-later
//! 左侧导航：品牌（图标 + 程序名）在顶，紧接着「收起 / 展开」按钮，然后两个工具页，
//! 设置沉到最底下。布局与动效照 DTS-HD Encoder 的导航。
//!
//! 侧栏**不是卡片**：直接落在窗口底色上、从窗口顶一直铺到底（标题栏只盖右边
//! 那一块），与内容之间不画线，靠留白分开。品牌那一块同时是窗口的拖动区。
//!
//! ## 收起
//!
//! 品牌下面那个三道横线的按钮（Fluent `Navigation`）收起 / 展开侧栏：按下时图标
//! 缩一下，松手弹一下。收起后只剩一列图标（[`COLLAPSED_WIDTH`]），名字改成悬停
//! 提示。宽度的过渡由外壳按目标宽度插值（见 `app.rs`），这里每帧按**当前实际宽度**
//! 画：图标的横坐标在两种宽度下是同一个值，过渡时图标纹丝不动，名字随宽度淡出。
//!
//! ## 设置
//!
//! 点「设置」时齿轮转一整圈（0.48 秒，缓出）。
//!
//! ## 选中指示条
//!
//! 左侧那道强调色竖条不跟着选中项"跳"，而是从旧位置**滑**到新位置——WinUI 3
//! NavigationView 的做法。每帧先记下选中项的矩形，所有项画完之后再按插值后的
//! 纵坐标画竖条。

use crate::app::{App, Page};
use crate::ui::{icons, theme, window_chrome as chrome};
use egui::{Color32, Pos2, Rect, Sense, Ui, vec2};
use subvox::i18n::t;

/// 侧栏展开时的宽度。窗口下限据此加宽，见 [`crate::BASE_WINDOW`]。
pub const WIDTH: f32 = 200.0;
/// 收起后的宽度：刚好放下一列图标。图标中心到左缘的距离与展开时相同。
pub const COLLAPSED_WIDTH: f32 = 68.0;

/// 导航项高度（WinUI NavigationViewItem：36）。
const ITEM_H: f32 = 36.0;
/// 导航项左右离侧栏边缘的距离。
const INSET: f32 = 12.0;
/// 图标中心相对导航项左缘的距离。
const ICON_X: f32 = 22.0;
/// 名字相对导航项左缘的距离（WinUI：图标区 40 + 间距 8）。
const TEXT_X: f32 = 48.0;

pub fn show(app: &mut App, ui: &mut Ui) {
    // 选中项的矩形：画完所有项之后，指示条按它插值
    let mut selected: Option<Rect> = None;
    // 名字的不透明度：宽度从收起往展开走到一半多才开始浮现，展开到底时完全不透明
    let alpha = label_alpha(ui.max_rect().width());

    // 间距全部显式给出：egui 默认每两个控件之间还要再插 6 点，叠上去项与项就隔得太开
    ui.spacing_mut().item_spacing.y = 0.0;
    brand(ui, alpha);
    ui.add_space(4.0);
    collapse_button(app, ui);
    ui.add_space(4.0);
    nav_item(app, ui, Page::Avs, alpha, &mut selected);
    nav_item(app, ui, Page::Supes, alpha, &mut selected);

    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(12.0);
        nav_item(app, ui, Page::Settings, alpha, &mut selected);
    });

    indicator(ui, app.page, selected);
}

/// 名字的不透明度：侧栏宽 108 以下完全不显示，再宽 50 点内淡入（DTS-HD Encoder
/// 的取值）。收起时名字先淡掉、宽度再收，不会被右边缘生硬地裁成半个字。
fn label_alpha(width: f32) -> f32 {
    ((width - 108.0) / 50.0).clamp(0.0, 1.0)
}

/// 顶部品牌：`assets/icon/top.png` + 粗体的程序名。整块也是窗口的拖动区。
fn brand(ui: &mut Ui, alpha: f32) {
    let top = if chrome::IS_MAC {
        // 原生红绿灯在左上角，品牌让到它下面
        chrome::TITLE_H
    } else {
        0.0
    };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), top + 56.0), Sense::hover());
    chrome::drag_region(ui, rect);
    let cy = rect.top() + top + 30.0;
    let icon_center = Pos2::new(rect.left() + INSET + ICON_X, cy);
    let icon_right = brand_icon(ui, icon_center, 22.0);
    if alpha > 0.0 {
        ui.painter_at(rect).text(
            Pos2::new(icon_right + 8.0, cy),
            egui::Align2::LEFT_CENTER,
            crate::APP_NAME,
            theme::bold(18.0),
            theme::text_strong(ui.visuals()).gamma_multiply(alpha),
        );
    }
}

/// 画品牌图标（`assets/icon/top.png`，按原图宽高比缩到 `height` 点高），返回它的右边缘。
///
/// **按屏幕的实际像素现做一张**，而不是做一张大图让显卡去缩：显卡缩放是双线性的，
/// 缩小一半以上就发糊。这里按 `height × 缩放倍率` 算出真实像素高，在 CPU 上用
/// Lanczos 缩到正好这么大，贴图时再把位置对齐到整像素，一个纹素对一个屏幕像素。
/// 缩放在预乘 alpha 下做，圆角边缘不会带一圈黑边。
///
/// 纹理按像素高缓存：换了缩放比例（Ctrl +/-、换到别的 DPI 的屏）会重做一张。
fn brand_icon(ui: &mut Ui, center: Pos2, height: f32) -> f32 {
    let ppp = ui.ctx().pixels_per_point();
    let h_px = (height * ppp).round().max(8.0) as u32;
    let id = egui::Id::new(("brand_icon", h_px));
    let tex = ui.ctx().data_mut(|d| d.get_temp::<egui::TextureHandle>(id));
    let tex = match tex {
        Some(t) => t,
        None => {
            let Some(img) = brand_image(h_px) else {
                return center.x;
            };
            let t = ui.ctx().load_texture(
                format!("brand_icon_{h_px}"),
                img,
                egui::TextureOptions::LINEAR,
            );
            ui.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
            t
        }
    };
    let [w, h] = tex.size();
    let size = vec2(w as f32 / ppp, h as f32 / ppp);
    // 左上角对齐到整像素
    let min = center - size / 2.0;
    let min = Pos2::new((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp);
    let rect = Rect::from_min_size(min, size);
    ui.painter().image(
        tex.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    rect.right()
}

/// 把 `top.png` 缩到 `h_px` 像素高（预乘 alpha 下做 Lanczos，再还原）。
fn brand_image(h_px: u32) -> Option<egui::ColorImage> {
    let src = image::load_from_memory_with_format(
        include_bytes!("../../assets/icon/top.png"),
        image::ImageFormat::Png,
    )
    .ok()?
    .to_rgba8();
    let w_px = ((src.width() as f32 * h_px as f32 / src.height() as f32).round() as u32).max(1);
    let mut pre = src;
    for p in pre.pixels_mut() {
        let a = p.0[3] as u32;
        for c in 0..3 {
            p.0[c] = ((p.0[c] as u32 * a + 127) / 255) as u8;
        }
    }
    let small = image::imageops::resize(&pre, w_px, h_px, image::imageops::FilterType::Lanczos3);
    // egui 的纹理本来就收预乘 alpha，直接交出去，省一次来回换算
    Some(egui::ColorImage::from_rgba_premultiplied(
        [w_px as usize, h_px as usize],
        small.as_raw(),
    ))
}

/// 占一行导航项的位置，返回项的矩形与点击响应。
fn item_slot(ui: &mut Ui, id: egui::Id) -> (Rect, egui::Response) {
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), ITEM_H), Sense::hover());
    let rect = Rect::from_min_max(
        Pos2::new(slot.left() + INSET, slot.top()),
        Pos2::new(
            (slot.right() - INSET).max(slot.left() + INSET + 2.0 * ICON_X),
            slot.bottom(),
        ),
    );
    let resp = ui.interact(rect, id, Sense::click());
    (rect, resp)
}

/// WinUI 的圆角：控件一律 4。
const RADIUS: u8 = 4;
/// 图标边长。Fluent 的 20px 档原尺寸显示，笔画最清楚。
const ICON: f32 = 20.0;

/// 导航项的底色（WinUI 的 Subtle Fill 那一组：一层中性的薄纱，**不带强调色**）。
///
/// | 状态 | 深色 | 浅色 |
/// |---|---|---|
/// | 悬停 / 选中 | 6% 白 | 3.7% 黑 |
/// | 按下 / 选中且悬停 | 4% 白 | 2.4% 黑 |
///
/// 直接写预乘字节（理由见 `theme::mica_layers`），叠在云母或纯色底上都成立。
fn subtle_fill(dark: bool, strong: bool) -> Color32 {
    let a = match (dark, strong) {
        (true, true) => 0.06,
        (true, false) => 0.04,
        (false, true) => 0.037,
        (false, false) => 0.024,
    };
    let a = (a * 255.0f32).round() as u8;
    if dark {
        Color32::from_rgba_premultiplied(a, a, a, a)
    } else {
        Color32::from_rgba_premultiplied(0, 0, 0, a)
    }
}

/// 一个项的底：选中、悬停、按下三态，照 WinUI 的取值。悬停的底**淡入淡出**
/// （DTS-HD Encoder 的做法），鼠标扫过一排项时不会一格一格地闪。
fn item_background(ui: &Ui, rect: Rect, resp: &egui::Response, selected: bool) {
    let dark = ui.visuals().dark_mode;
    let pressed = resp.is_pointer_button_down_on();
    let hover = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.12);
    let fill = match (selected, resp.hovered(), pressed) {
        (_, _, true) => Some(subtle_fill(dark, false)),
        (true, true, _) => Some(subtle_fill(dark, false)),
        (true, false, _) => Some(subtle_fill(dark, true)),
        (false, _, _) if hover > 0.0 => Some(subtle_fill(dark, true).gamma_multiply(hover)),
        (false, _, _) => None,
    };
    if let Some(fill) = fill {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(RADIUS), fill);
    }
}

/// 项的名字：裁在项的矩形里，宽度过渡时从右边一点点被裁掉而不是换行。
fn item_text(ui: &Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter_at(rect).text(
        Pos2::new(rect.left() + TEXT_X, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(14.0),
        color,
    );
}

fn icon_rect(rect: Rect) -> Rect {
    Rect::from_center_size(
        Pos2::new(rect.left() + ICON_X, rect.center().y),
        vec2(ICON, ICON),
    )
}

/// 一个导航项：图标 + 名字，整块可点。
///
/// 照 WinUI 3 的 NavigationViewItem：选中时只有一层**中性**的薄底，图标与文字仍是
/// 普通字色、图标也不换样式；"哪一项选中"全靠左侧那一小段强调色的胶囊（见
/// [`indicator`]）。强调色只出现在那一处，才显得克制。
fn nav_item(app: &mut App, ui: &mut Ui, page: Page, alpha: f32, selected_rect: &mut Option<Rect>) {
    let (rect, resp) = item_slot(ui, ui.id().with(("nav", page as u8)));
    let v = ui.visuals().clone();
    let selected = app.page == page;
    let expanded = alpha > 0.0;

    if selected {
        *selected_rect = Some(rect);
    }
    item_background(ui, rect, &resp, selected);

    let fg = theme::text_strong(&v);
    let icon = icon_rect(rect);
    let svg = match page {
        Page::Avs => icons::Svg::Subtitles,
        Page::Supes => icons::Svg::ClosedCaption,
        Page::Settings => icons::Svg::Settings,
    };
    // 设置：点一下齿轮转一整圈
    let spin_id = resp.id.with("spin");
    if page == Page::Settings && resp.clicked() {
        let now = ui.ctx().input(|i| i.time);
        ui.ctx().data_mut(|d| d.insert_temp(spin_id, now));
    }
    let angle = if page == Page::Settings {
        settings_spin(ui.ctx(), spin_id)
    } else {
        0.0
    };
    icons::paint_transformed(ui.painter(), icon, svg, fg, 1.0, angle);

    // 发现新版本：设置齿轮右上角加黄点（设置页从不 busy，与绿点不冲突）。
    // 黄点仅作提醒，细节在设置页「关于」里。
    if page == Page::Settings && crate::update::available().is_some() {
        ui.painter()
            .circle_filled(icon.right_top() + vec2(2.0, -1.0), 3.5, theme::WARN_COLOR);
    }

    // 正在跑：展开时右端显示进度，收起时图标右上角一个小绿点
    let busy = app.busy(page);
    if busy {
        if expanded {
            let pct = match page {
                Page::Avs => app.avs.overall(),
                Page::Supes => app.supes.overall(),
                Page::Settings => 0.0,
            };
            ui.painter().text(
                Pos2::new(rect.right() - 10.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                format!("{:.0}%", pct * 100.0),
                egui::FontId::proportional(11.5),
                theme::OK_COLOR,
            );
        } else {
            ui.painter()
                .circle_filled(icon.right_top() + vec2(2.0, -1.0), 3.5, theme::OK_COLOR);
        }
    }
    if expanded {
        item_text(ui, rect, page.title(), fg.gamma_multiply(alpha));
    }

    // 收起时名字只在悬停提示里
    let resp = if expanded {
        resp
    } else {
        resp.on_hover_text(page.title())
    };
    if resp.clicked() {
        app.set_page(page);
    }
}

/// 设置齿轮的转角（弧度）：点击后 0.48 秒内按缓出曲线转满一圈，之后归零。
fn settings_spin(ctx: &egui::Context, id: egui::Id) -> f32 {
    const DURATION: f64 = 0.48;
    let Some(start) = ctx.data(|d| d.get_temp::<f64>(id)) else {
        return 0.0;
    };
    let progress = ((ctx.input(|i| i.time) - start) / DURATION) as f32;
    if progress >= 1.0 {
        ctx.data_mut(|d| d.remove::<f64>(id));
        return 0.0;
    }
    ctx.request_repaint();
    // 缓出（三次）：一下子转起来，慢慢停住
    let eased = 1.0 - (1.0 - progress.max(0.0)).powi(3);
    std::f32::consts::TAU * eased
}

/// 品牌下面的「收起侧边栏」/「展开侧边栏」：只有一个三道横线的图标，44×36，
/// 与导航项的图标同一列（照 DTS-HD Encoder）。
///
/// 按下时图标缩到 0.84，松手后弹到 1.10 再回到原大；按住和刚点过的那一下有一层
/// 淡淡的底。名字在悬停提示里。
fn collapse_button(app: &mut App, ui: &mut Ui) {
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), ITEM_H), Sense::hover());
    let rect = Rect::from_min_size(
        Pos2::new(slot.left() + INSET, slot.top()),
        vec2(2.0 * ICON_X, ITEM_H),
    );
    let resp = ui.interact(rect, ui.id().with("collapse"), Sense::click());
    let ctx = ui.ctx().clone();
    let v = ui.visuals().clone();
    let pressed = resp.is_pointer_button_down_on();
    if pressed || resp.clicked() {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(RADIUS),
            subtle_fill(v.dark_mode, true),
        );
    }
    let now = ctx.input(|i| i.time);
    let bounce_id = resp.id.with("bounce_at");
    if resp.clicked() {
        ctx.data_mut(|d| d.insert_temp(bounce_id, now));
    }
    let since = ctx
        .data(|d| d.get_temp::<f64>(bounce_id))
        .map_or(f64::INFINITY, |t| now - t);
    let target = if pressed {
        0.84
    } else if since < 0.12 {
        1.10
    } else {
        1.0
    };
    let scale = ctx.animate_value_with_time(resp.id.with("scale"), target, 0.08);
    if since < 0.32 {
        ctx.request_repaint();
    }
    icons::paint_transformed(
        ui.painter(),
        icon_rect(rect),
        icons::Svg::Navigation,
        theme::text_strong(&v),
        scale,
        0.0,
    );
    let tip = if app.collapsed {
        t("展开侧边栏", "Expand sidebar")
    } else {
        t("收起侧边栏", "Collapse sidebar")
    };
    if resp.on_hover_text(tip).clicked() {
        app.toggle_sidebar();
    }
}

/// 指示条动画的状态：从哪一项滑到哪一项、何时开始。
#[derive(Clone, Copy)]
struct IndicatorAnim {
    page: Page,
    /// 当前（目标）项的矩形，每帧更新——窗口缩放、侧栏展开收起时它会移动
    to: Rect,
    /// 起点项的矩形
    from: Rect,
    start: f64,
}

/// 胶囊的长、宽。
const PILL_H: f32 = 16.0;
const PILL_W: f32 = 3.0;

/// 选中指示条：左侧一段 3×16 的强调色胶囊，切页时从旧项**滑**到新项。
///
/// 动画照搬 WinUI 3 `NavigationView::PlayIndicatorAnimations` 的关键帧（600 ms）：
///
/// 1. 前 1/3：**后沿不动，前沿**用缓入曲线 `cubic-bezier(0.9, 0.1, 1.0, 0.2)`
///    一路伸到新位置的前端——胶囊被拉成一长条；
/// 2. 后 2/3：**前沿不动，后沿**用缓出曲线 `cubic-bezier(0.1, 0.9, 0.2, 1.0)`
///    收过去——长条缩回新项里的 16。
///
/// 旧项里那一份在第 2 段按同一条缓出曲线淡出（WinUI 也是这样）。
///
/// 胶囊只在旧项、新项的**圆角矩形之内**可见：一直能伸到圆角里，出了圆角才看不见。
/// egui 只能按直角矩形裁剪，所以这里直接算出胶囊与圆角矩形的交集（两个凸形的交
/// 仍是凸多边形）画出来，边缘照样抗锯齿。
fn indicator(ui: &Ui, page: Page, selected: Option<Rect>) {
    const DURATION: f64 = 0.6;
    let Some(rect) = selected else { return };
    let ctx = ui.ctx();
    let id = egui::Id::new("nav_indicator_anim");
    let now = ctx.input(|i| i.time);

    let mut st = ctx
        .data(|d| d.get_temp::<IndicatorAnim>(id))
        .unwrap_or(IndicatorAnim {
            page,
            to: rect,
            from: rect,
            start: f64::NEG_INFINITY,
        });
    if st.page != page {
        // 换了页：从上一帧的目标项出发
        st = IndicatorAnim {
            page,
            to: rect,
            from: st.to,
            start: now,
        };
    } else {
        st.to = rect;
    }
    ctx.data_mut(|d| d.insert_temp(id, st));

    let color = theme::accent(ui.visuals().dark_mode);
    let (a, b) = (st.from.center().y, rect.center().y);
    let t = ((now - st.start) / DURATION).clamp(0.0, 1.0) as f32;
    if t >= 1.0 || (a - b).abs() < 0.5 {
        paint_pill(ui, rect, b - PILL_H / 2.0, b + PILL_H / 2.0, color);
        return;
    }
    ctx.request_repaint();

    // 胶囊的两端：起点 [a±8]，终点 [b±8]。往下走时下端是前沿，往上走时上端是前沿
    let down = b > a;
    let (lead0, lead1) = if down {
        (a + PILL_H / 2.0, b + PILL_H / 2.0)
    } else {
        (a - PILL_H / 2.0, b - PILL_H / 2.0)
    };
    let (trail0, trail1) = if down {
        (a - PILL_H / 2.0, b - PILL_H / 2.0)
    } else {
        (a + PILL_H / 2.0, b + PILL_H / 2.0)
    };
    const SPLIT: f32 = 1.0 / 3.0;
    let (lead, trail, fade) = if t < SPLIT {
        let e = cubic_bezier(0.9, 0.1, 1.0, 0.2, t / SPLIT);
        (lead0 + (lead1 - lead0) * e, trail0, 1.0)
    } else {
        let e = cubic_bezier(0.1, 0.9, 0.2, 1.0, (t - SPLIT) / (1.0 - SPLIT));
        (lead1, trail0 + (trail1 - trail0) * e, 1.0 - e)
    };
    let (top, bottom) = (lead.min(trail), lead.max(trail));

    // 同一根胶囊在旧项、新项里各画一份，各自只显示落在自己圆角矩形里的部分
    let from = Rect::from_min_max(
        Pos2::new(rect.left(), st.from.top()),
        Pos2::new(rect.right(), st.from.bottom()),
    );
    paint_pill(ui, from, top, bottom, color.gamma_multiply(fade));
    paint_pill(ui, rect, top, bottom, color);
}

/// 在项 `item` 的圆角矩形里画一段 `[top, bottom]` 的胶囊（左缘贴着项的左缘），
/// 只画两者的交集。
fn paint_pill(ui: &Ui, item: Rect, top: f32, bottom: f32, color: Color32) {
    let r_item = RADIUS as f32;
    let r_pill = PILL_W / 2.0;
    let left = item.left();
    let y0 = top.max(item.top());
    let y1 = bottom.min(item.bottom());
    if y1 - y0 < 0.25 || color.a() == 0 {
        return;
    }
    // 圆角矩形左缘在高度 y 处的横坐标（圆角段是圆弧）
    let item_left_at = |y: f32| {
        let dy = if y < item.top() + r_item {
            item.top() + r_item - y
        } else if y > item.bottom() - r_item {
            y - (item.bottom() - r_item)
        } else {
            return left;
        };
        left + r_item - (r_item * r_item - dy * dy).max(0.0).sqrt()
    };
    // 胶囊两端是半圆：高度 y 处的左右边界
    let pill_span = |y: f32| {
        let cx = left + r_pill;
        let dy = if y < top + r_pill {
            top + r_pill - y
        } else if y > bottom - r_pill {
            y - (bottom - r_pill)
        } else {
            return (left, left + PILL_W);
        };
        let half = (r_pill * r_pill - dy * dy).max(0.0).sqrt();
        (cx - half, cx + half)
    };
    let steps = ((y1 - y0) / 0.25).ceil().max(2.0) as usize;
    let mut lefts = Vec::with_capacity(steps + 1);
    let mut rights = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let y = y0 + (y1 - y0) * i as f32 / steps as f32;
        let (pl, pr) = pill_span(y);
        let lo = pl.max(item_left_at(y));
        if lo < pr {
            lefts.push(Pos2::new(lo, y));
            rights.push(Pos2::new(pr, y));
        }
    }
    if lefts.len() < 2 {
        return;
    }
    rights.reverse();
    lefts.extend(rights);
    ui.painter().add(egui::Shape::convex_polygon(
        lefts,
        color,
        egui::Stroke::NONE,
    ));
}

/// CSS / WinUI 的 `cubic-bezier(x1, y1, x2, y2)` 缓动：给时间进度 `x`，求动画进度。
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let bez = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // 二分求出 x 对应的曲线参数 t（x(t) 单调），再代进 y(t)
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(x1, x2, mid) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez(y1, y2, (lo + hi) / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cubic_bezier_endpoints_and_shape() {
        for (x1, y1, x2, y2) in [(0.9, 0.1, 1.0, 0.2), (0.1, 0.9, 0.2, 1.0)] {
            assert!(cubic_bezier(x1, y1, x2, y2, 0.0).abs() < 1e-3);
            assert!((cubic_bezier(x1, y1, x2, y2, 1.0) - 1.0).abs() < 1e-3);
        }
        // 缓入：一半时间只走了一小段；缓出：一半时间已走了大半
        assert!(cubic_bezier(0.9, 0.1, 1.0, 0.2, 0.5) < 0.2);
        assert!(cubic_bezier(0.1, 0.9, 0.2, 1.0, 0.5) > 0.8);
    }
}
