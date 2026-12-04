// SPDX-License-Identifier: GPL-3.0-or-later
//! 文件列表。
//!
//! 列：文件名 / 格式 / 分辨率 / 行数 / 时长 / 状态。元数据来自字幕表头
//! （见 [`subvox::avs::model::subtitle`]），导入时一次读出。
//!
//! 导入有三条路，都走同一套逻辑（[`super::App::add_paths`]）：
//! * **双击列表空白处**打开文件选择框（所以没有"添加文件"按钮）
//! * 把文件或整个文件夹拖进窗口
//! * 把文件拖到 exe 图标上
//!
//! 双击**某一行**则是打开该字幕的产物目录——与双击空白处是两件事，互不冲突。
//! 每行的其余动作（重跑、移除、打开源文件位置）在右键菜单里：一行塞三个按钮会
//! 把文件名挤没，而这些操作一次渲染里也按不了几回。
//!
//! 表格用斑马纹 + 整行命中：行背景先占一个图形位、拿到行矩形后回填，这样高亮画
//! 在文字**下面**（egui 同层按调用顺序绘制，先画文字再填矩形会盖住文字）。
//!
//! 分区**不用线**：表头留在面板底色上、表体套卡片色，靠这两个色调的落差分开；
//! 行与行靠极淡的隔行底纹，列与列靠对齐——拖动手柄平时不显形，鼠标压上去才出现。

use super::App;
use crate::ui::theme;
use subvox::avs::model::job::{Job, JobState};
use subvox::avs::runner::process::reveal;
use subvox::i18n::t;
use subvox::tr;

/// 可调宽度的列：`(标题, 默认宽度)`。最后的"状态"列吃掉剩余宽度，不参与拖动。
///
/// 不按内容自适应：文件名长短不一，自适应会让列宽逐行跳动。改成**用户可拖**——
/// 把鼠标放到标题之间的缝上，指针变成左右箭头即可拖动，双击还原。
pub const COLUMNS: [(&str, &str, f32); 5] = [
    ("文件名", "File", 280.0),
    ("格式", "Format", 60.0),
    ("分辨率", "Resolution", 104.0),
    ("行数", "Lines", 70.0),
    ("时长", "Duration", 84.0),
];

/// 列宽下限：再窄就连两个字都放不下了。
const COL_MIN: f32 = 44.0;
/// 拖动手柄的命中宽度（点）。比视觉上的分隔线宽，好抓。
const GRIP_W: f32 = 6.0;

const ROW_H: f32 = 22.0;
/// 行底色在文字上下各多出的高度。见 `rows` 里撑开矩形那一段。
const ROW_PAD: f32 = 3.0;
/// 行内容相对行底色左边缘的缩进。
///
/// 底色铺满整块列表的宽度，文字从这里才开始，两者之间就留出了一段空当。没有它
/// 时选中行的圆角矩形正好贴着文件名的第一个字，看着像给那几个字描了个框，而不是
/// "这一整行被选中了"。
const ROW_INDENT: f32 = 8.0;
/// 列表卡片左右的内边距。比上下窄：剩下的空间留给 [`ROW_INDENT`]，这样行底色
/// 离卡片边缘还有一点余量，不会顶到圆角上。
const CARD_INSET: i8 = 4;

pub fn default_widths() -> Vec<f32> {
    COLUMNS.iter().map(|(_, _, w)| *w).collect()
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    // 表头与表体都在同一张卡片里，中间一道细线分开——Web 表格的写法。早先表头
    // 留在面板底色上、表体套卡片色，靠两个色调的落差分区；卡片有了边框之后，
    // 表头落在卡片外面就像飘着的一行字。
    theme::card(ui)
        .inner_margin(egui::Margin::symmetric(CARD_INSET, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height());
            column_titles(app, ui);
            ui.add_space(2.0);
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("file_list")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if app.queue.jobs.is_empty() {
                        empty_hint(ui);
                    } else {
                        rows(app, ui);
                    }
                    blank_area_import(app, ui);
                });
        });
}

/// 列表下方的空白区域也能双击导入——整块列表都是"可以往里放文件"的地方，只有
/// 前几行能双击会让人摸不着头脑。
fn blank_area_import(app: &mut App, ui: &mut egui::Ui) {
    let remaining = ui.available_size_before_wrap();
    if remaining.y <= 1.0 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(remaining, egui::Sense::hover());
    let r = ui.interact(rect, ui.id().with("blank_import"), egui::Sense::click());
    if r.double_clicked() && !app.is_running() {
        app.pick_subtitles();
    }
}

/// 画一个定宽单元格。
///
/// `set_min_width` 是必须的：`allocate_ui_with_layout` 只按子 UI **实际用掉**的
/// 宽度推进父布局，不显式撑满的话，短内容的列会缩成文字宽度，整张表挤成一坨。
/// 文字超宽则截断，避免长文件名把后面的列顶跑。
fn cell(ui: &mut egui::Ui, text: egui::RichText, w: f32) {
    ui.allocate_ui_with_layout(
        egui::vec2(w, ROW_H),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(w);
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

/// 标题行。每两列之间放一个可拖的手柄，拖动即改列宽。
///
/// 行高压到与数据行一致（`ROW_H`），并把行内的纵向间距清零——默认的
/// `item_spacing.y` 在这里会上下各撑开一次，标题看起来浮在半空。
/// 标题行的最右端还挂着深浅色图标——那里就是窗口的右上角，而且这一行本来就
/// 存在、也已经有内容，不必为一个图标单开一条面板（单开的那条横带就是之前那块
/// 黑色色块的由来）。
fn column_titles(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        // 与数据行的文字对齐：表头已在卡片里，只补行缩进，表头与数据同一条左边线
        ui.add_space(ROW_INDENT);
        // 手柄自己占宽度，列与列之间不再另外留空
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, (zh, en, _)) in COLUMNS.iter().enumerate() {
            let name = t(zh, en);
            let w = app.col_w[i];
            ui.allocate_ui_with_layout(
                egui::vec2(w, ROW_H),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(w);
                    ui.add(egui::Label::new(header_text(ui, name)).truncate());
                },
            );
            grip(app, ui, i);
        }
        ui.label(header_text(ui, t("状态", "Status")));
    });
}

/// 表头文字：次要色、加粗。表头是给眼睛定位列的，不该和数据抢注意力。
fn header_text(ui: &egui::Ui, name: &str) -> egui::RichText {
    egui::RichText::new(name)
        .strong()
        .color(theme::muted(ui.visuals()))
}

/// 第 `i` 列右侧的拖动手柄。
fn grip(app: &mut App, ui: &mut egui::Ui, i: usize) {
    // 要 click_and_drag：只有 drag 的话双击还原宽度收不到事件
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(GRIP_W, ROW_H), egui::Sense::click_and_drag());
    if resp.dragged() {
        // 只认水平位移；下限挡住"拖到看不见"
        app.col_w[i] = (app.col_w[i] + resp.drag_delta().x).max(COL_MIN);
    }
    if resp.double_clicked() {
        app.col_w[i] = COLUMNS[i].2; // 双击还原默认宽度
    }
    let active = resp.hovered() || resp.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        // 平时**什么都不画**——列与列之间靠表头色带和文字对齐就够了，每列都描
        // 一竖杠会把表头切成栅栏。只有鼠标压上来时才提示这里能拖。
        let c = ui.visuals().widgets.active.fg_stroke.color;
        ui.painter()
            .rect_filled(rect.shrink2(egui::vec2(2.0, 2.0)), 2.0, c);
    }
}

/// 空列表时的提示：在整块列表区域里**上下居中**。
fn empty_hint(ui: &mut egui::Ui) {
    const TEXT_H: f32 = 72.0;
    let avail = ui.available_height();
    ui.add_space(((avail - TEXT_H) * 0.5).max(12.0));
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(t("双击此处添加字幕", "Double-click here to add subtitles"))
                .size(15.0),
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(t(
                "也可以把 .ass / .ssa / .srt 或整个文件夹拖进窗口",
                "Or drop .ass / .ssa / .srt files or whole folders onto the window",
            ))
            .weak(),
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(t(
                "产出默认写到字幕同目录下的同名文件夹",
                "By default, outputs go to a same-named folder next to each subtitle",
            ))
            .weak()
            .size(12.0),
        );
    });
}

fn rows(app: &mut App, ui: &mut egui::Ui) {
    let root = app.options.output_root_path();
    let accent = theme::accent(ui.visuals().dark_mode);
    // 列宽在标题行里可能刚被拖过；先取一份，循环里不再借用 app
    let w: Vec<f32> = app.col_w.iter().map(|x| x + GRIP_W).collect();
    // 循环里不可变借用 app.queue，动作先记下来、循环后统一执行
    let mut act_select = None;
    let mut act_reveal = None;
    let mut act_rerun = None;
    let mut act_remove = None;
    let active = app.active;

    for (i, job) in app.queue.jobs.iter().enumerate() {
        let selected = app.selected == Some(i);
        let bg_idx = ui.painter().add(egui::Shape::Noop);

        let resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(ROW_INDENT);
                cell(ui, egui::RichText::new(job.name()).color(accent), w[0]);
                cell(
                    ui,
                    egui::RichText::new(job.info.format.label()).weak(),
                    w[1],
                );
                cell(ui, egui::RichText::new(play_res(job)).weak(), w[2]);
                cell(
                    ui,
                    egui::RichText::new(job.info.dialogue_count.to_string()).weak(),
                    w[3],
                );
                cell(
                    ui,
                    egui::RichText::new(subvox::avs::model::subtitle::clock(
                        job.info.duration_seconds,
                    ))
                    .weak(),
                    w[4],
                );
                state_cell(ui, job, active == Some(i));
            })
            .response;

        // 整行命中：把响应区域横向铺满整块列表，否则只有文字那一小段能点。
        // 文字已经由 ROW_INDENT 往里让开，所以左右两端自然就空出一截。
        let mut rect = resp.rect;
        rect.min.x = ui.max_rect().left();
        rect.max.x = rect.max.x.max(ui.max_rect().right());
        let rect = rect.expand2(egui::vec2(0.0, ROW_PAD));
        let row = ui.interact(rect, ui.id().with(("row", i)), egui::Sense::click());

        if let Some(c) = theme::row_fill(ui, i, selected, row.hovered()) {
            ui.painter()
                .set(bg_idx, egui::Shape::rect_filled(rect, 4.0, c));
        }

        if row.clicked() {
            act_select = Some(i);
        }
        if row.double_clicked() {
            act_reveal = Some(job.output_dir(root.as_deref()));
        }
        // 没有悬停提示：鼠标在列表上扫过时不该一路弹气泡挡住下面几行。
        // 要看完整路径、要做动作，都在右键菜单里。
        let finished = job.state.is_finished();
        row.context_menu(|ui| {
            ui.label(
                egui::RichText::new(job.input.display().to_string())
                    .weak()
                    .small(),
            );
            ui.add_space(4.0);
            if ui.button(t("打开产物目录", "Open output folder")).clicked() {
                act_reveal = Some(job.output_dir(root.as_deref()));
                ui.close_menu();
            }
            if ui
                .button(t("打开字幕所在目录", "Open subtitle folder"))
                .clicked()
            {
                act_reveal = Some(job.input.clone());
                ui.close_menu();
            }
            if finished && ui.button(t("重新排队", "Queue again")).clicked() {
                act_rerun = Some(i);
                ui.close_menu();
            }
            ui.add_space(6.0);
            if ui.button(t("从列表移除", "Remove from list")).clicked() {
                act_remove = Some(i);
                ui.close_menu();
            }
        });
    }

    if let Some(i) = act_select {
        app.selected = Some(i);
    }
    if let Some(p) = act_reveal {
        reveal(&p);
    }
    if let Some(i) = act_rerun {
        if let Some(job) = app.queue.jobs.get_mut(i) {
            job.reset();
        }
    }
    if let Some(i) = act_remove {
        if !app.is_running() {
            app.queue.remove(i);
            app.selected = None;
        }
    }
}

fn play_res(job: &Job) -> String {
    match job.info.play_res {
        Some((w, h)) => format!("{w}×{h}"),
        None => "—".to_string(),
    }
}

/// 状态列：运行中画细进度条，其余用主题自带的语义色。
fn state_cell(ui: &mut egui::Ui, job: &Job, running_now: bool) {
    match &job.state {
        JobState::Running => {
            // 右端也留出和左端一样的空当，否则进度条正好顶在行底色的边上
            let mut bar = egui::ProgressBar::new(job.progress.unwrap_or(0.0))
                .desired_width((ui.available_width() - ROW_INDENT).max(120.0))
                .desired_height(14.0);
            bar = match job.progress {
                Some(p) => bar.text(format!("{:.0}%  {}", p * 100.0, job.detail)),
                None if running_now => bar.animate(true).text(t("准备中…", "Preparing…")),
                None => bar.text(t("排队中", "Queued")),
            };
            ui.add(bar);
        }
        JobState::Done(detail) => {
            // 缺挂图的任务虽然跑完了，画面里有纯色块：用警告色，别让它看起来和成功一样
            let missing = job.missing_images;
            let verdict = if missing > 0 {
                tr!(
                    "完成（{missing} 张挂图缺失）",
                    "Done ({missing} image(s) missing)"
                )
            } else {
                t("完成", "Done").to_string()
            };
            let text = if detail.is_empty() {
                format!("{verdict} · {:.1}s", job.elapsed)
            } else {
                format!("{verdict} · {:.1}s · {detail}", job.elapsed)
            };
            let color = if missing > 0 {
                ui.visuals().warn_fg_color
            } else {
                theme::OK_COLOR
            };
            ui.add(egui::Label::new(egui::RichText::new(text).color(color)).truncate());
        }
        JobState::Failed(why) => {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(tr!("失败 · {why}", "Failed · {why}"))
                        .color(ui.visuals().error_fg_color),
                )
                .truncate(),
            );
        }
        JobState::Cancelled => {
            ui.label(
                egui::RichText::new(t("已终止", "Cancelled")).color(ui.visuals().warn_fg_color),
            );
        }
        JobState::Pending => {
            ui.label(egui::RichText::new(t("待渲染", "Pending")).weak());
        }
    }
}
