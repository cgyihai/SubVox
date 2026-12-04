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
//! 输出目录与「复制命令」不在这里，挪到了参数面板：那些是**跑之前要设的东西**，
//! 和矩阵、线程是同一类；底栏只留"现在跑到哪了"和"跑 / 停"。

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
                    app.clear_all();
                }
            });
            ui.add_space(6.0);

            let stop = action_button(ui, t("终止编码", "Stop"), Kind::Danger, running);
            if stop
                .on_hover_text(t(
                    "立即结束当前文件的编码进程；已完成的文件不受影响",
                    "Stop encoding the current file now; finished files are kept",
                ))
                .clicked()
            {
                app.cancel();
            }
            ui.add_space(6.0);

            let blocked = app.blocking_reason();
            let start = action_button(
                ui,
                t("开始编码", "Start encoding"),
                Kind::Primary,
                !running && blocked.is_none(),
            );
            match &blocked {
                Some(reason) if !running => {
                    start.on_disabled_hover_text(tr!(
                        "无法开始：{reason}",
                        "Cannot start: {reason}"
                    ));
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
///
/// 空队列时不画进度条：0% 的条在 egui 里会渲染成一个圆角小块，看着像"卡在某个
/// 进度"，反而误导。直接给一句提示更干净。
fn overall(app: &App, ui: &mut Ui) {
    let (done, failed, total) = app.queue.counts();
    if total == 0 {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(t(
                    "队列为空 · 双击列表或拖入文件",
                    "Queue is empty · double-click the list or drop files",
                ))
                .weak(),
            );
        });
        return;
    }
    let phase = if app.is_running() && !app.phase.is_empty() {
        format!(" · {}", app.phase)
    } else {
        String::new()
    };
    // 底栏落在窗口底色上，轨道要换成在底色上看得见的那一档
    ui.visuals_mut().extreme_bg_color = theme::track(ui.visuals());
    ui.add(
        ProgressBar::new(app.queue.overall())
            .desired_height(theme::CONTROL_H)
            .corner_radius(egui::CornerRadius::same(theme::WIDGET_RADIUS))
            .show_percentage()
            .text(tr!(
                "{done} 成功 · {failed} 失败 · 共 {total}{phase}",
                "{done} ok · {failed} failed · {total} total{phase}"
            )),
    );
}
