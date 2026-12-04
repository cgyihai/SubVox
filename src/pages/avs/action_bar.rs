// SPDX-License-Identifier: GPL-3.0-or-later
//! 底栏：总进度在左，开始 / 终止 / 全部移除在右。
//!
//! 三个按钮始终都在，只是按当前状态灰掉——位置固定，眼睛不用每次重新找。
//! 三个按钮三种分量，与 SubView 同一套按钮语言：「开始」是这一屏唯一的**主按钮**
//! （实心反色），「终止」是**危险按钮**（实心红，会打断正在跑的活），「全部移除」
//! 是普通描边按钮——它清的是队列不是产物，不该抢那两个的注意力。
//!
//! 三个按钮和进度条全都是 [`theme::CONTROL_H`] 高——这一行上曾经有 30 高的彩色
//! 按钮配 26 高的普通按钮，并排放着就是一条高低不齐的边。
//!
//! 这一行**不套卡片**，直接坐在窗口底色上，与上面几张卡片隔着一道缝——与标题栏
//! 一样是窗口的"框"，不是一个内容模块。

use super::App;
use crate::ui::theme;
use egui::{ProgressBar, RichText, Ui};
use subvox::i18n::t;
use subvox::tr;

pub fn show(app: &mut App, ui: &mut Ui, ctx: &egui::Context) {
    ui.horizontal(|ui| {
        // 先放右侧按钮，剩下的宽度全给进度条
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let running = app.is_running();

            // 最右边是「全部移除」，紧挨着它的才是终止/开始
            let any = !app.queue.jobs.is_empty();
            ui.add_enabled_ui(any && !running, |ui| {
                if theme::sized(ui, 88.0, egui::Button::new(t("全部移除", "Remove all"))).clicked()
                {
                    app.queue.jobs.clear();
                    app.selected = None;
                }
            });
            ui.add_space(6.0);

            let stop = action_button(ui, t("终止渲染", "Stop"), Kind::Danger, running);
            if stop.clicked() {
                app.cancel();
            }
            ui.add_space(6.0);

            let blocked = app.blocking_reason();
            let start = action_button(
                ui,
                t("开始渲染", "Start rendering"),
                Kind::Primary,
                blocked.is_none(),
            );
            match &blocked {
                Some(reason) if !running => {
                    start.on_disabled_hover_text(reason);
                }
                _ => {
                    if start.clicked() {
                        app.start(ctx);
                    }
                }
            }

            ui.add_space(10.0);
            overall(app, ui);
        });
    });
}

/// 动作按钮的分量。
enum Kind {
    /// 主按钮：实心反色
    Primary,
    /// 危险按钮：实心红
    Danger,
}

/// 带底色的动作按钮。**禁用时退回普通描边样式**并淡出，避免一排刺眼的彩色死按钮。
fn action_button(ui: &mut Ui, text: &str, kind: Kind, enabled: bool) -> egui::Response {
    let button = if !enabled {
        egui::Button::new(text)
    } else {
        match kind {
            Kind::Primary => theme::primary(ui.visuals(), text),
            Kind::Danger => theme::destructive(text),
        }
    };
    ui.add_enabled(
        enabled,
        button.min_size(egui::vec2(104.0, theme::CONTROL_H)),
    )
}

/// 整批进度：已完成的份额加上当前任务自己的进度。
fn overall(app: &App, ui: &mut Ui) {
    let (all, done, failed) = app.queue.counts();
    if all == 0 {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(RichText::new(t("队列为空", "Queue is empty")).weak());
        });
        return;
    }
    let finished = (done + failed) as f32;
    let current = app
        .active
        .and_then(|i| app.queue.jobs.get(i))
        .and_then(|j| j.progress)
        .unwrap_or(0.0);
    let fraction = ((finished + current) / all as f32).clamp(0.0, 1.0);
    // 底栏落在窗口底色上，轨道要换成在底色上看得见的那一档
    ui.visuals_mut().extreme_bg_color = theme::track(ui.visuals());
    ui.add(
        ProgressBar::new(fraction)
            .desired_height(theme::CONTROL_H)
            .corner_radius(egui::CornerRadius::same(theme::WIDGET_RADIUS))
            .show_percentage()
            .text(tr!(
                "{done} 成功 · {failed} 失败 · 共 {all}",
                "{done} ok · {failed} failed · {all} total"
            )),
    );
}
