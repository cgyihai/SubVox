// SPDX-License-Identifier: GPL-3.0-or-later
//! 弹窗外壳：照 DTS-HD Encoder 的 `fluent_modal`。
//!
//! ```text
//! ┌──────────────────────────────────────┐
//! │ ▣ 标题（粗体 19）  [附加内容]      ✕ │  ← 头部：一条略亮的底
//! ├──────────────────────────────────────┤
//! │                                      │
//! │  正文（左右 20、上下 18 的内边距）   │  ← 开了云母：透着壁纸
//! │                                      │
//! └──────────────────────────────────────┘
//! ```
//!
//! 身后一层压暗的遮罩；弹窗本身 10 点圆角、一道细边框、一圈柔和的投影。
//!
//! ## 云母
//!
//! 开着云母时，弹窗身后再铺一块**同一张**云母纹理：按弹窗在窗口里的位置从窗口底下
//! 那张里裁出对应的一块（[`mica::modal_sample`]），所以弹窗像一块透着壁纸的玻璃，
//! 颜色与窗口底下的云母完全接得上。不另读壁纸，打开弹窗没有任何额外开销。
//!
//! 弹窗多大要等内容排完才知道，所以先在最底下**占一个空位**（`Shape::Noop`），内容
//! 画完再把云母填进这个空位——它仍在所有内容的下面。

use crate::ui::{icons, mica, theme};
use egui::{Color32, CornerRadius, Frame, Margin, Painter, Rect, RichText, Stroke, Ui, vec2};
use subvox::i18n::t;

/// 弹窗圆角。
const RADIUS: u8 = 10;

/// 显示一个弹窗。返回 `(正文的返回值, 是否该关了)`：点了右上角的 ✕、按了 Esc、
/// 点了弹窗外面，都算该关。
///
/// - `icon`：标题左边那个强调色的小图标；
/// - `width`：期望的宽度，窗口太窄时自动收窄；
/// - `header_extra`：标题右边追加的内容（版本号小标签之类），没有就传 `|_| {}`。
pub fn show<T>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    icon: fn(&Painter, Rect, Color32),
    width: f32,
    header_extra: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui) -> T,
) -> (T, bool) {
    let v = ctx.style().visuals.clone();
    let dark = v.dark_mode;
    let width = width.min((ctx.screen_rect().width() - 48.0).max(300.0));
    let mica_ready = mica::modal_sample(ctx, ctx.screen_rect()).is_some();
    // 底色带一点点冷色，与 Win11 的对话框一样；几乎不透明——没开云母时它就是底，
    // 开了云母时正文部分会被云母盖住，只剩头部那条半透明的底叠在云母上
    let surface = if dark {
        Color32::from_rgba_unmultiplied(37, 43, 46, 244)
    } else {
        Color32::from_rgba_unmultiplied(247, 251, 253, 244)
    };
    let header_alpha = if mica_ready { 188 } else { 248 };
    let header = if dark {
        Color32::from_rgba_unmultiplied(42, 49, 53, header_alpha)
    } else {
        Color32::from_rgba_unmultiplied(239, 248, 253, header_alpha)
    };
    let border = theme::border(&v);
    let mut close = false;

    let resp = egui::Modal::new(egui::Id::new(id))
        .backdrop_color(Color32::from_black_alpha(118))
        .frame(
            Frame::new()
                .fill(surface)
                .stroke(Stroke::new(1.0_f32, border))
                .corner_radius(CornerRadius::same(RADIUS))
                .shadow(egui::Shadow {
                    offset: [0, 8],
                    blur: 28,
                    spread: 0,
                    color: Color32::from_black_alpha(80),
                })
                .inner_margin(Margin::ZERO),
        )
        .show(ctx, |ui| {
            // 云母的空位：先占上，内容排完再填（见模块说明）
            let mica_slot = ui.painter().add(egui::Shape::Noop);
            ui.set_width(width);
            ui.set_max_width(width);
            let spacing = ui.spacing().item_spacing;
            // 头部、分隔线、正文三块紧挨着，中间不留 egui 默认的行距
            ui.spacing_mut().item_spacing.y = 0.0;
            // 头部的底只圆上面两个角，下缘是直的，接着分隔线
            let inner_r = RADIUS - 1;
            Frame::new()
                .fill(header)
                .corner_radius(CornerRadius {
                    nw: inner_r,
                    ne: inner_r,
                    sw: 0,
                    se: 0,
                })
                .inner_margin(Margin {
                    left: 20,
                    right: 16,
                    top: 16,
                    bottom: 16,
                })
                .show(ui, |ui| {
                    ui.set_width(width - 36.0);
                    ui.spacing_mut().item_spacing = spacing;
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::hover());
                        icon(ui.painter(), r, theme::accent(dark));
                        ui.add_space(5.0);
                        ui.label(
                            RichText::new(title)
                                .font(theme::bold(19.0))
                                .color(theme::text_strong(&v)),
                        );
                        header_extra(ui);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if close_button(ui) {
                                close = true;
                            }
                        });
                    });
                });
            let line = ui.max_rect();
            ui.painter().hline(
                line.x_range(),
                ui.cursor().top(),
                Stroke::new(1.0_f32, border),
            );
            let inner = Frame::new()
                .inner_margin(Margin {
                    left: 20,
                    right: 20,
                    top: 18,
                    bottom: 18,
                })
                .show(ui, |ui| {
                    ui.set_width(width - 40.0);
                    ui.spacing_mut().item_spacing = spacing;
                    body(ui)
                })
                .inner;
            // 内容排完了，弹窗多大已经确定：把云母填进最底下那个空位，圆角与边框
            // 内侧对齐
            let rect = ui.min_rect();
            if let Some((texture, uv)) = mica::modal_sample(ui.ctx(), rect) {
                ui.painter().set(
                    mica_slot,
                    egui::epaint::RectShape::filled(
                        rect,
                        CornerRadius::same(inner_r),
                        Color32::WHITE,
                    )
                    .with_texture(texture, uv),
                );
            }
            inner
        });
    let closed = close || resp.should_close();
    (resp.inner, closed)
}

/// 右上角的 ✕：无底，悬停时一块淡淡的底。
fn close_button(ui: &mut Ui) -> bool {
    let v = ui.visuals().clone();
    let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            r,
            CornerRadius::same(theme::WIDGET_RADIUS),
            theme::chrome_hover(&v, resp.is_pointer_button_down_on()),
        );
    }
    icons::close(
        ui.painter(),
        Rect::from_center_size(r.center(), vec2(16.0, 16.0)),
        v.text_color(),
    );
    resp.on_hover_text(t("关闭", "Close")).clicked()
}
