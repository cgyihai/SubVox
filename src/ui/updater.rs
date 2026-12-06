// SPDX-License-Identifier: GPL-3.0-or-later
//! 「下载更新」弹窗：进度条、手动下载入口、失败重试，以及准备好后的自动重启。

use crate::app::App;
use crate::ui::{modal, theme};
use crate::update::{Download, Stage};
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, RichText, Sense, Stroke, Ui, vec2};
use subvox::i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    None,
    Close,
    Retry,
    Launch,
}

/// 每帧画更新弹窗。下载是在设置页点击后开始的，但弹窗放在外层，切换页面也不会丢状态。
pub fn show(app: &mut App, ctx: &egui::Context) {
    if app.updater.is_none() {
        return;
    }
    let mut action = Action::None;
    let mut close_from_chrome = false;

    if let Some(download) = app.updater.as_ref() {
        let snapshot = download.snapshot();
        let version = download.update.version.clone();
        let url = download.update.url.clone();
        let (_body, closed) = modal::show(
            ctx,
            "subvox_update_dialog",
            &t("下载更新", "Download update"),
            download_icon,
            470.0,
            |ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("v{version}"))
                        .size(12.5)
                        .color(theme::muted(ui.visuals())),
                );
            },
            |ui| body(ui, download, &snapshot, &url),
        );
        action = _body;
        close_from_chrome = closed;
    }

    match action {
        Action::Launch => {
            if let Some(download) = app.updater.take() {
                match download.launch() {
                    Ok(()) => {
                        // 更新器是脱离 GUI 的临时副本。这里与正常关窗一样先请求任务停下，
                        // 随后立即退出；真正的文件替换与重启由更新器完成。
                        app.avs.cancel();
                        app.supes.cancel();
                        crate::ui::window_chrome::quit();
                    }
                    Err(_) => {
                        // launch 已把详细错误写回下载状态，下一帧显示失败与重试。
                        app.updater = Some(download);
                    }
                }
            }
        }
        Action::Retry => {
            if let Some(download) = app.updater.take() {
                app.updater = Some(Download::start(download.update));
            }
        }
        Action::Close => {
            app.updater = None;
        }
        Action::None => {
            if close_from_chrome {
                if let Some(download) = app.updater.take() {
                    download.cancel();
                }
            }
        }
    }
}

fn body(ui: &mut Ui, download: &Download, snapshot: &crate::update::Snapshot, url: &str) -> Action {
    let mut action = Action::None;
    let active = matches!(
        snapshot.stage,
        Stage::Downloading | Stage::Verifying | Stage::Extracting
    );

    ui.label(
        RichText::new(match snapshot.stage {
            Stage::Downloading => t(
                "正在从 GitHub 下载当前平台的发行包…",
                "Downloading the release package for this platform from GitHub…",
            ),
            Stage::Verifying => t("正在校验更新包…", "Verifying the update package…"),
            Stage::Extracting => t("正在解压更新包…", "Extracting the update package…"),
            Stage::Ready => t(
                "下载完成，正在关闭并安装更新…",
                "Download complete. Closing and installing the update…",
            ),
            Stage::Failed => t("更新没有完成", "The update did not complete"),
            Stage::Cancelled => t("下载已取消", "Download cancelled"),
        })
        .color(theme::text_strong(ui.visuals())),
    );
    ui.add_space(10.0);

    ui.visuals_mut().extreme_bg_color = theme::track(ui.visuals());
    let mut bar = egui::ProgressBar::new(snapshot.fraction().unwrap_or(0.0))
        .desired_width(ui.available_width())
        .desired_height(12.0)
        .corner_radius(CornerRadius::same(6));
    if let Some(fraction) = snapshot.fraction() {
        bar = bar.text(format!("{:.0}%", fraction * 100.0));
    }
    ui.add(bar);
    ui.add_space(7.0);

    let detail = match snapshot.stage {
        Stage::Downloading => format!(
            "{} · {}",
            download.update.asset_name,
            format_bytes_progress(snapshot.downloaded, snapshot.total)
        ),
        Stage::Verifying => t("检查文件完整性", "Checking file integrity").to_string(),
        Stage::Extracting => t("准备安装文件", "Preparing installation files").to_string(),
        Stage::Ready => t("即将自动重启", "Restarting automatically").to_string(),
        Stage::Failed | Stage::Cancelled => String::new(),
    };
    if !detail.is_empty() {
        ui.label(
            RichText::new(detail)
                .size(12.5)
                .color(theme::muted(ui.visuals())),
        );
    }
    if snapshot.stage == Stage::Failed && !snapshot.error.is_empty() {
        ui.label(
            RichText::new(&snapshot.error)
                .size(12.5)
                .color(Color32::from_rgb(0xe0, 0x52, 0x52)),
        );
    }

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if text_link(
            ui,
            t("手动下载", "Download manually"),
            t(
                "在浏览器中打开 GitHub 发行页",
                "Open the GitHub release page in your browser",
            ),
        ) {
            crate::update::open_url(url);
        }
    });

    ui.add_space(14.0);
    ui.with_layout(
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| match snapshot.stage {
            Stage::Downloading | Stage::Verifying | Stage::Extracting => {
                if ui
                    .add(
                        egui::Button::new(t("取消", "Cancel"))
                            .min_size(vec2(82.0, theme::CONTROL_H)),
                    )
                    .clicked()
                {
                    download.cancel();
                    action = Action::Close;
                }
            }
            Stage::Failed | Stage::Cancelled => {
                if ui
                    .add(
                        theme::primary(ui.visuals(), t("重试", "Retry"))
                            .min_size(vec2(82.0, theme::CONTROL_H)),
                    )
                    .clicked()
                {
                    action = Action::Retry;
                }
                if ui
                    .add(
                        egui::Button::new(t("关闭", "Close"))
                            .min_size(vec2(82.0, theme::CONTROL_H)),
                    )
                    .clicked()
                {
                    action = Action::Close;
                }
            }
            Stage::Ready => {}
        },
    );

    if active {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(80));
    }
    if snapshot.stage == Stage::Ready {
        action = Action::Launch;
    }
    action
}

fn text_link(ui: &mut Ui, text: &str, tooltip: &str) -> bool {
    let resp = ui.add(
        egui::Label::new(
            RichText::new(text)
                .size(13.0)
                .underline()
                .color(theme::accent(ui.visuals().dark_mode)),
        )
        .sense(Sense::click()),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text(tooltip).clicked()
}

fn format_bytes_progress(done: u64, total: u64) -> String {
    if total > 0 {
        format!("{} / {}", format_bytes(done), format_bytes(total))
    } else {
        format_bytes(done)
    }
}

fn format_bytes(n: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if n as f64 >= MIB {
        format!("{:.1} MB", n as f64 / MIB)
    } else if n as f64 >= KIB {
        format!("{:.0} KB", n as f64 / KIB)
    } else {
        format!("{n} B")
    }
}

/// 标题栏图标：向下箭头 + 托盘。与内置线性图标同一套画法，避免为多一个图标引图片资产。
fn download_icon(p: &Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.7_f32, c);
    let x = r.center().x;
    let top = r.top() + 3.0;
    let bottom = r.bottom() - 7.0;
    p.line_segment([Pos2::new(x, top), Pos2::new(x, bottom)], stroke);
    p.line_segment(
        [Pos2::new(x - 4.5, bottom - 4.5), Pos2::new(x, bottom)],
        stroke,
    );
    p.line_segment(
        [Pos2::new(x + 4.5, bottom - 4.5), Pos2::new(x, bottom)],
        stroke,
    );
    let tray_y = r.bottom() - 2.5;
    p.line_segment(
        [
            Pos2::new(r.left() + 3.0, tray_y),
            Pos2::new(r.right() - 3.0, tray_y),
        ],
        stroke,
    );
}
