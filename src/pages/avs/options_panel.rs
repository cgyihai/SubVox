// SPDX-License-Identifier: GPL-3.0-or-later
//! 调用参数：文件列表与日志之间的一条横带。
//!
//! 会改变产物的参数全在这里，四列平铺、一屏看完，能做成下拉的一律做成下拉——
//! 单选按钮组在横带里太占高度，而且选项之间的互斥关系下拉本来就表达得更清楚。
//!
//! 选了也只有一个合理答案的那几项（字符集、编码线程、任务数、AVS 脚本落点）
//! 不在这里，也已经不是 CLI 的选项，理由见 `model::options` 的模块说明。
//!
//! 面板只写 `Options` 的字段，不做任何换算或联动——参数怎么变成命令行，只有
//! `model::options` 一处说了算。

use super::App;
use crate::ui::theme::{FIELD_W, LABEL_W};
use crate::ui::{icons, theme};
use egui::{ComboBox, DragValue, RichText, Ui};
use subvox::avs::model::languages::{LangEntry, menu_groups};
use subvox::avs::model::options::{
    FRAME_RATES, ImageMode, PgsMatrix, PgsTarget, ProgressMode, VIDEO_FORMATS,
};
use subvox::avs::runner::locate;
use subvox::i18n::{self, t};
use subvox::tr;

/// 横带本体。
pub fn show(app: &mut App, ui: &mut Ui) {
    theme::card(ui).show(ui, |ui| {
        ui.horizontal(|ui| {
            theme::card_title(ui, t("调用参数", "Parameters"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::sized(ui, 80.0, egui::Button::new(t("恢复默认", "Defaults"))).clicked()
                {
                    app.options = app.default_options();
                }
            });
        });
        ui.add_space(6.0);

        ui.add_enabled_ui(!app.is_running(), |ui| {
            ui.columns(4, |cols| {
                column(&mut cols[0], "col-a", |ui| {
                    video_format(app, ui);
                    frame_rate(app, ui);
                    language(app, ui);
                    track_title(app, ui);
                });
                column(&mut cols[1], "col-b", |ui| {
                    image_mode(app, ui);
                    png_format(app, ui);
                    static_reuse(app, ui);
                });
                column(&mut cols[2], "col-c", |ui| {
                    pgs_target(app, ui);
                    pgs_matrix(app, ui);
                    overwrite(app, ui);
                });
                column(&mut cols[3], "col-d", |ui| {
                    schedule(app, ui);
                    vsfiltermod_dll(app, ui);
                    progress_mode(app, ui);
                });
            });
            ui.add_space(6.0);
            // 产物去哪、命令长什么样，是同一个问题的两半，挨着放
            output_root(app, ui);
        });

        ui.add_space(6.0);
        preview(app, ui);

        let problems = app.options.problems();
        if !problems.is_empty() {
            ui.add_space(4.0);
            for p in problems {
                ui.label(
                    RichText::new(format!("⚠ {p}"))
                        .color(ui.visuals().warn_fg_color)
                        .small(),
                );
            }
        }
    });
}

/// 一列：两行「标签 + 控件」，标签列等宽，四列才能对齐。
fn column(ui: &mut Ui, id: &str, body: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([8.0, 6.0])
        .min_col_width(LABEL_W)
        .show(ui, body);
}

/// 标签 + 悬停说明。返回同一段说明，调用方再挂到控件本身上——鼠标停在下拉框、
/// 输入框上也能看到这一项是干什么的，不必去找左边那几个字。
fn label(ui: &mut Ui, text: &str, flag: &str, hint: &str) -> String {
    let full = format!("{flag}\n\n{hint}");
    ui.label(text).on_hover_text(&full);
    full
}

/// 每个控件都是同一个固定宽度，见 [`FIELD_W`]。
///
/// 留一个函数而不是到处写常量，是因为窗口被拖到比设计下限还窄时（高 DPI 缩放
/// 下会发生）还得让一步，不然控件会把列顶破。
fn combo_width(ui: &Ui) -> f32 {
    FIELD_W.min((ui.available_width() - 4.0).max(90.0))
}

/// egui 的 `ComboBox::width` 是**最小**宽度：选中文字更长时按钮会继续变宽。
/// 「蓝光流」最长的选项天然超过 [`FIELD_W`]，同一列下面两项如果只给 `FIELD_W`
/// 就会短一截。这里按蓝光流所有选项里最宽的一项算出同一列的统一外宽。
fn pgs_column_width(ui: &Ui) -> f32 {
    PgsTarget::ALL
        .iter()
        .map(|target| natural_combo_width(ui, target.label()))
        .fold(combo_width(ui), f32::max)
}

/// 与 egui ComboBox 的内部尺寸算法一致：文字 + 图标间距 + 图标 + 两侧按钮内边距。
fn natural_combo_width(ui: &Ui, text: &'static str) -> f32 {
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let spacing = ui.spacing();
    galley.size().x + spacing.icon_spacing + spacing.icon_width + 2.0 * spacing.button_padding.x
}

fn video_format(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("分辨率", "Video"),
        "-v, --video-format",
        t(
            "同时决定渲染画布尺寸。ASS 的 PlayRes 只是创作坐标系，VSFilterMod 会把它缩放到这个画布上。",
            "Also sets the render canvas size. ASS PlayRes is only the authoring coordinate system; VSFilterMod scales it to this canvas.",
        ),
    );
    let width = combo_width(ui);
    ComboBox::from_id_salt("video-format")
        .width(width)
        .selected_text(match app.options.raster() {
            Some((w, h)) => format!("{} · {w}×{h}", app.options.video_format),
            None => app.options.video_format.clone(),
        })
        .show_ui(ui, |ui| {
            for (name, w, h) in VIDEO_FORMATS {
                ui.selectable_value(
                    &mut app.options.video_format,
                    name.to_string(),
                    format!("{name} · {w}×{h}"),
                );
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

fn frame_rate(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("帧率", "FPS"),
        "-f, --fps",
        t(
            "常用帧率直接选；选「自定义」可填任意分数或小数，如 24000/1001。",
            "Pick a common rate, or choose Custom to enter any fraction or decimal, e.g. 24000/1001.",
        ),
    );
    let is_preset = FRAME_RATES.iter().any(|(v, _)| *v == app.options.fps);
    let width = combo_width(ui);
    ui.vertical(|ui| {
        ComboBox::from_id_salt("fps")
            .width(width)
            .selected_text(
                FRAME_RATES
                    .iter()
                    .find(|(v, _)| *v == app.options.fps)
                    .map(|(_, l)| *l)
                    .unwrap_or(t("自定义", "Custom")),
            )
            .show_ui(ui, |ui| {
                for (value, shown) in FRAME_RATES {
                    ui.selectable_value(&mut app.options.fps, value.to_string(), shown);
                }
                // 从预设切到自定义：保留当前值做起点，避免变成空框
                if ui
                    .selectable_label(!is_preset, t("自定义…", "Custom…"))
                    .clicked()
                    && is_preset
                {
                    app.options.fps.push(' ');
                }
            })
            .response
            .on_hover_text(&hint);
        if !is_preset {
            theme::text_edit(
                ui,
                width,
                egui::TextEdit::singleline(&mut app.options.fps).hint_text("24000/1001"),
            );
        }
    });
    ui.end_row();
}

fn image_mode(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("位图模式", "Bitmap"),
        "--image-mode",
        t(
            "一帧画面怎么变成 BDN 图元。",
            "How a frame becomes BDN graphics.",
        ),
    );
    let width = combo_width(ui);
    ComboBox::from_id_salt("image-mode")
        .width(width)
        .selected_text(app.options.image_mode.label())
        .show_ui(ui, |ui| {
            for mode in ImageMode::ALL {
                ui.selectable_value(&mut app.options.image_mode, mode, mode.label())
                    .on_hover_text(mode.hint());
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

fn png_format(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("PNG 格式", "PNG"),
        "-p, --palette",
        t(
            "索引图是蓝光制作期望的形态，文件也小；RGBA 不做量化。",
            "Indexed images are what Blu-ray authoring expects and are small; RGBA is not quantized.",
        ),
    );
    let width = combo_width(ui);
    ComboBox::from_id_salt("palette")
        .width(width)
        .selected_text(if app.options.palette {
            t("8-bit 索引 · 默认", "8-bit indexed · default")
        } else {
            "32-bit RGBA"
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut app.options.palette,
                true,
                t("8-bit 索引 · 默认", "8-bit indexed · default"),
            );
            ui.selectable_value(&mut app.options.palette, false, "32-bit RGBA");
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

fn pgs_target(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("蓝光流", "PGS"),
        "--pgs",
        t(
            "在 BDN XML + PNG 之外还要编码哪些蓝光流。\n\
             BDN XML + PNG 永远最先写出，不管这里选什么都一定有。",
            "Which Blu-ray streams to encode besides BDN XML + PNG.\n\
             BDN XML + PNG is always written first, whatever you pick here.",
        ),
    );
    let width = pgs_column_width(ui);
    ComboBox::from_id_salt("pgs")
        .width(width)
        .selected_text(app.options.pgs.label())
        .show_ui(ui, |ui| {
            for target in PgsTarget::ALL {
                ui.selectable_value(&mut app.options.pgs, target, target.label())
                    .on_hover_text(target.hint());
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

fn pgs_matrix(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("色彩空间", "Color space"),
        "--pgs-matrix",
        t(
            "Y′CbCr 转换矩阵，同时写进 BDN <Format colorSpace>。\n\
             自动：按画布高度选（≤576→601，≤1080→709，更高→2020）。",
            "Y'CbCr conversion matrix, also written as the BDN <Format colorSpace> attribute.\nAuto: chosen from canvas height (≤576→601, ≤1080→709, taller→2020).",
        ),
    );
    let width = pgs_column_width(ui);
    ComboBox::from_id_salt("pgs-matrix")
        .width(width)
        .selected_text(app.options.pgs_matrix.label())
        .show_ui(ui, |ui| {
            for m in PgsMatrix::ALL {
                ui.selectable_value(&mut app.options.pgs_matrix, m, m.label());
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

/// 调度模式：三档合成一个下拉，选「固定」时才露出服务数。
fn schedule(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("调度模式", "Schedule"),
        "--render-workers",
        t(
            "常驻动态调度：多个隔离的 VSFilterMod 服务从同一队列取活，自动定数。\n\
             单一调度：一个服务按顺序渲染，与原版 avs2bdnxml 相同，较慢。\n\
             两种模式的产出已验证逐字节一致。",
            "Dynamic: several isolated VSFilterMod services take work from one queue, count chosen automatically.\n\
             Single: one service renders in order, like the original avs2bdnxml; slower.\n\
             Both modes are verified to produce byte-identical output.",
        ),
    );
    let width = combo_width(ui);
    let workers = app.options.render_workers;
    let text = match workers {
        0 => t("常驻动态调度 · 默认", "Dynamic · default").to_string(),
        1 => t("单一调度（同原版）", "Single (as original)").to_string(),
        n => tr!("固定 {n} 个服务", "Fixed {n} services"),
    };
    ui.vertical(|ui| {
        ComboBox::from_id_salt("workers")
            .width(width)
            .selected_text(text)
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut app.options.render_workers,
                    0,
                    t("常驻动态调度 · 默认", "Dynamic · default"),
                );
                ui.selectable_value(
                    &mut app.options.render_workers,
                    1,
                    t("单一调度（同原版）", "Single (as original)"),
                );
                if ui
                    .selectable_label(workers > 1, t("固定服务数…", "Fixed count…"))
                    .clicked()
                    && workers <= 1
                {
                    app.options.render_workers = 4;
                }
            })
            .response
            .on_hover_text(&hint);
        if app.options.render_workers > 1 {
            theme::sized(
                ui,
                width,
                DragValue::new(&mut app.options.render_workers).range(2..=64),
            );
        }
    });
    ui.end_row();
}

fn overwrite(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("已有文件", "Existing"),
        "--overwrite",
        t(
            "选「保留并报错」时，输出目录已存在同名产物会直接失败。",
            "With Keep & fail, an existing output of the same name makes the job fail.",
        ),
    );
    let width = pgs_column_width(ui);
    ComboBox::from_id_salt("overwrite")
        .width(width)
        .selected_text(if app.options.overwrite {
            t("覆盖 · 默认", "Overwrite · default")
        } else {
            t("保留并报错", "Keep & fail")
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut app.options.overwrite,
                true,
                t("覆盖 · 默认", "Overwrite · default"),
            );
            ui.selectable_value(
                &mut app.options.overwrite,
                false,
                t("保留并报错", "Keep & fail"),
            );
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

/// 将要执行的命令。只列出与 CLI 默认值不同的参数，所以一行就够。
///
/// 它是"界面所见即命令行所得"的凭证：复制出去能在命令行原样复现。
///
/// 框子**可以编辑**，方便改一两处再复制到命令行去跑。改动只停留在这个框里：
/// 点「开始渲染」执行的始终是上面那些参数现在的样子。理由是这个框本来就只列
/// 非默认项，把人手改过的一行反解析回控件，得先能分辨"用户改的"和"参数变了
/// 自动重写的"——两种都会让界面和实际执行的命令对不上，而这个框存在的全部意义
/// 就是让它们对得上。参数一变，框里的内容就重新生成。
fn preview(app: &mut App, ui: &mut Ui) {
    let generated = app.preview();
    if generated != app.command_shown {
        app.command_shown = generated.clone();
        app.command_edit = generated;
    }
    ui.horizontal(|ui| {
        wide_label(
            ui,
            t("命令", "Command"),
            t(
                "将要执行的完整命令。可以直接改，方便复制到命令行去跑；\n改动不影响「开始渲染」，参数一变这里会重新生成。",
                "The full command that will run. You can edit it to copy into a terminal;\nedits do not affect Start rendering and are regenerated when parameters change.",
            ),
        );
        // 按钮先放右边，输入框再吃掉这一行剩下的宽度
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::sized(ui, 80.0, egui::Button::new(t("复制命令", "Copy"))).clicked() {
                let text = app.command_edit.clone();
                ui.ctx().copy_text(text);
            }
            ui.add_space(6.0);
            // 与上一行的输出位置输入框等高：TextEdit 默认按字号定高，比按钮矮
            // 一截，两行叠在一起高度不齐很显眼
            theme::text_edit(
                ui,
                (ui.available_width() - 4.0).max(200.0),
                egui::TextEdit::singleline(&mut app.command_edit).font(egui::TextStyle::Monospace),
            )
            .on_hover_text(
                t(
                    "可以直接改，方便复制到命令行去跑；改动不影响「开始渲染」，参数一变这里会重新生成",
                    "Editable for copying into a terminal; edits do not affect Start rendering and are regenerated when parameters change",
                ),
            );
        });
    });
}

/// 统一输出根目录：一个可以直接打字、也可以用「浏览…」填的输入框。
///
/// 不做成下拉，是因为这里只有"填了"和"没填"两种状态，而路径本身就得看得见、
/// 改得动——下拉只会把真正要看的那串字藏进一层菜单里。留空即默认：产物写到每
/// 个字幕自己所在的目录。
/// 横带最底下那两行「标签 + 输入框 + 按钮」的标签宽度。
///
/// 两行必须用同一个值：标签宽度一不一样，下面两个输入框的左边就对不齐，而它们是
/// 上下紧挨着的两条长框，差一点点都看得出来。
///
/// 只比两个汉字宽一点点：多出来的每一点都变成标签与输入框之间的空当，而那两行
/// 装的是长路径和整条命令，宽度全该留给框。
const WIDE_LABEL_W: f32 = 36.0;
/// 英文界面下「Output」「Command」更宽。
const WIDE_LABEL_W_EN: f32 = 62.0;

/// 定宽标签，让「输出」「命令」两行的输入框从同一条竖线开始。
fn wide_label(ui: &mut Ui, text: &str, hint: &str) {
    let w = if i18n::is_en() {
        WIDE_LABEL_W_EN
    } else {
        WIDE_LABEL_W
    };
    ui.allocate_ui_with_layout(
        egui::vec2(w, theme::CONTROL_H),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(w);
            ui.label(text).on_hover_text(hint);
        },
    );
}

fn output_root(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        wide_label(
            ui,
            t("输出", "Output"),
            t(
                "-o, --output\n\n\
                 留空：产物写到每个字幕自己所在的目录。\n\
                 填一个目录：所有产物挂到它下面，每个字幕仍各自建同名文件夹\n\
                 （填桌面时，001.ass 的产物进「桌面/001/」）。",
                "-o, --output\n\n\
                 Empty: outputs go to each subtitle's own folder.\n\
                 A folder: all outputs go under it, each subtitle still in its own same-named folder\n\
                 (with Desktop, the outputs of 001.ass go to Desktop/001/).",
            ),
        );
        // 按钮先放右边，输入框再吃掉这一行剩下的宽度：路径长，看得全才有意义
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::sized(ui, 80.0, egui::Button::new(t("浏览…", "Browse…"))).clicked() {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title(t("所有产物写到哪个目录", "Folder for all outputs"))
                    .pick_folder()
                {
                    app.options.output_root = dir.display().to_string();
                }
            }
            ui.add_space(6.0);
            theme::text_edit(
                ui,
                (ui.available_width() - 4.0).max(200.0),
                egui::TextEdit::singleline(&mut app.options.output_root)
                    .hint_text(t(
                        "留空：产物写在每个字幕旁边的同名文件夹里",
                        "Empty: outputs go to a same-named folder next to each subtitle",
                    )),
            )
            .on_hover_text(t(
                "每个字幕仍会在这个目录下建自己的同名文件夹",
                "Each subtitle still gets its own same-named folder in here",
            ));
        });
    });
}

fn language(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("语言代码", "Language"),
        "-l, --language",
        t(
            "写进 BDN 的 ISO 639-2 三字母语言码。可直接输入，也可从下拉表里选；
前排是常用语种，后面是完整代码表，输入时会按代码或语言名过滤。",
            "ISO 639-2 three-letter language code written into the BDN. Type it directly or pick it from the list;
common languages come first, followed by the complete table, and typing filters by code or language name.",
        ),
    );
    let width = combo_width(ui);
    const ARROW_W: f32 = 26.0;
    let edit_w = (width - ARROW_W).max(80.0);
    let popup_id = ui.make_persistent_id("bd_language_popup");

    // egui 没有现成的“可编辑 ComboBox”，这里自己拼一个：外框与下拉钮是一个
    // 整体，输入框本身去掉边框嵌在左边。外观保持与普通下拉一致，行为保持与
    // TypeSub 一致——既能选，也能直接打制作软件要求的自定义三字母码。
    let (rect, row) =
        ui.allocate_exact_size(egui::vec2(width, theme::CONTROL_H), egui::Sense::hover());
    let frame_shape = ui.painter().add(egui::Shape::Noop);
    let mut edit_response = None;
    let mut arrow_response = None;
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.horizontal_centered(|ui| {
            edit_response = Some(
                ui.add_sized(
                    [edit_w, theme::CONTROL_H],
                    egui::TextEdit::singleline(&mut app.options.language)
                        .hint_text("zho")
                        .frame(false)
                        .vertical_align(egui::Align::Center),
                )
                .on_hover_text(&hint),
            );
            let (_, arrow) =
                ui.allocate_exact_size(egui::vec2(ARROW_W, theme::CONTROL_H), egui::Sense::click());
            arrow_response = Some(arrow.on_hover_text(&hint));
        });
    });
    let edit = edit_response.expect("language edit was allocated");
    let arrow = arrow_response.expect("language arrow was allocated");
    if arrow.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }

    let visuals = ui.visuals();
    let widget_visuals = if !ui.is_enabled() {
        &visuals.widgets.noninteractive
    } else if edit.has_focus() {
        &visuals.widgets.active
    } else if edit.hovered() || arrow.hovered() {
        &visuals.widgets.hovered
    } else {
        &visuals.widgets.inactive
    };
    let stroke = if edit.has_focus() {
        visuals.selection.stroke
    } else {
        widget_visuals.bg_stroke
    };
    ui.painter().set(
        frame_shape,
        epaint_shape(
            rect,
            widget_visuals.corner_radius,
            visuals.extreme_bg_color,
            stroke,
        ),
    );
    let chevron = egui::Rect::from_center_size(
        egui::pos2(rect.right() - ARROW_W / 2.0, rect.center().y),
        egui::vec2(12.0, 12.0),
    );
    let chevron_color = if !ui.is_enabled() {
        widget_visuals.text_color()
    } else if arrow.hovered() {
        theme::text_strong(visuals)
    } else {
        theme::muted(visuals)
    };
    icons::chevron_down(ui.painter(), chevron, chevron_color);

    // 菜单不能贴着屏幕底缘：按触发框以下实际剩余空间收缩，并至少留出 24 点
    // 的视觉边距。空间不足时仍保留一个可滚动的小列表，而不是直接弹出屏幕外。
    let menu_max_height =
        (ui.ctx().screen_rect().bottom() - row.rect.bottom() - 24.0).clamp(96.0, 300.0);

    egui::popup_below_widget(
        ui,
        popup_id,
        &row,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            // 与 TypeSub 一致：弹层和输入框左右对齐、同宽；长语言名在滚动列表里截断，
            // 不把下拉菜单撑到旁边的参数列上。
            let typed = app.options.language.clone();
            let current = typed.trim().to_ascii_lowercase();
            let (mainstream, rest) = menu_groups(&typed, &language_menu_tr);
            egui::ScrollArea::vertical()
                .id_salt("bd_language_menu")
                .max_height(menu_max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let separate = !mainstream.is_empty() && !rest.is_empty();
                    language_entries(app, ui, mainstream, &current);
                    if !rest.is_empty() {
                        if separate {
                            ui.separator();
                        }
                        language_entries(app, ui, rest, &current);
                    }
                });
        },
    );
    ui.end_row();
}

/// 外框形状。单独一个函数是为了让上面的控件拼法读起来不把重心放在 egui
/// 的底层绘制类型上。
fn epaint_shape(
    rect: egui::Rect,
    radius: egui::CornerRadius,
    fill: egui::Color32,
    stroke: egui::Stroke,
) -> egui::Shape {
    egui::Shape::Rect(egui::epaint::RectShape::new(
        rect,
        radius,
        fill,
        stroke,
        egui::StrokeKind::Inside,
    ))
}

/// 下拉的一组语言项。选中后立即把输入框收敛为三字母码——命令行与 BDN 里
/// 真正要的是码，语言名只负责让人认得出来。
fn language_entries(app: &mut App, ui: &mut Ui, entries: Vec<LangEntry>, current: &str) {
    for (code, label) in entries {
        if ui.selectable_label(code == current, label).clicked() {
            app.options.language = code.to_string();
            ui.memory_mut(|m| m.close_popup());
        }
    }
}

/// TypeSub 的语言名翻译入口。SubVox 没有 gettext 表，这里至少把常用语种
/// 按界面语言本地化；其余语言保留 ISO 英文原名。
fn language_menu_tr(key: &str) -> String {
    let Some(name) = key.strip_prefix("lang:") else {
        return key.to_string();
    };
    if i18n::is_en() {
        return key.to_string();
    }
    match name {
        "Chinese" => "中文",
        "English" => "英语",
        "Japanese" => "日语",
        "Korean" => "韩语",
        "French" => "法语",
        "German" => "德语",
        "Spanish" => "西班牙语",
        "Russian" => "俄语",
        "Portuguese" => "葡萄牙语",
        "Italian" => "意大利语",
        "Thai" => "泰语",
        "Vietnamese" => "越南语",
        "Arabic" => "阿拉伯语",
        "Hindi" => "印地语",
        "Turkish" => "土耳其语",
        "Indonesian" => "印度尼西亚语",
        "Dutch" => "荷兰语",
        "Polish" => "波兰语",
        "Swedish" => "瑞典语",
        "Ukrainian" => "乌克兰语",
        "Undetermined" => "未指定",
        _ => return key.to_string(),
    }
    .to_string()
}

fn track_title(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("字幕标题", "Title"),
        "-n, --name",
        t(
            "写进 BDN 的 <Name Title>，Scenarist 拿它当导入素材名。\n留空＝用输出文件名。",
            "Written into the BDN <Name Title> — Scenarist uses it as the imported asset name.\nEmpty = output file name.",
        ),
    );
    let width = combo_width(ui);
    theme::text_edit(
        ui,
        width,
        egui::TextEdit::singleline(&mut app.options.title)
            .hint_text(t("默认＝文件名", "file name")),
    )
    .on_hover_text(&hint);
    ui.end_row();
}

fn static_reuse(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("静止段", "Static"),
        "--static-reuse",
        t(
            "画面不变的连续帧共用同一张位图。与上一项一样，关掉即得到逐帧基准。",
            "Consecutive unchanged frames share one bitmap. Turn it off for a per-frame baseline.",
        ),
    );
    let width = combo_width(ui);
    ComboBox::from_id_salt("static-reuse")
        .width(width)
        .selected_text(if app.options.static_reuse {
            t("复用 · 默认", "Reuse · default")
        } else {
            t("逐帧重渲", "Per frame")
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut app.options.static_reuse,
                true,
                t("复用 · 默认", "Reuse · default"),
            );
            ui.selectable_value(
                &mut app.options.static_reuse,
                false,
                t("逐帧重渲", "Per frame"),
            );
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

fn progress_mode(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("进度输出", "Progress"),
        "--progress",
        t(
            "CLI 自己的终端进度条；本界面的进度不受影响。",
            "The CLI's own terminal progress bar; progress in this window is unaffected.",
        ),
    );
    let width = combo_width(ui);
    ComboBox::from_id_salt("progress")
        .width(width)
        .selected_text(app.options.progress.label())
        .show_ui(ui, |ui| {
            for m in ProgressMode::ALL {
                ui.selectable_value(&mut app.options.progress, m, m.label());
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}

/// 渲染器 DLL：把找得到的那几个列成下拉，而不是让人去翻文件对话框。
///
/// 候选来自 CLI 同目录与本程序同目录（只认本平台的 VSFilterMod：Windows `.dll`、
/// Linux `.so`、macOS `.dylib`）。发布形态就是三个文件
/// 放一起，所以绝大多数时候这里只有一项，选「默认」即可；留着「其他…」是为了
/// 手上有另一份 DLL 要比对的情况。
fn vsfiltermod_dll(app: &mut App, ui: &mut Ui) {
    let hint = label(
        ui,
        t("渲染器", "Renderer"),
        "--vsfiltermod-dll",
        &subvox::tr!(
            "默认用 CLI 同目录的 {}（VSFilterMod，经 CSRI 接口加载）。",
            "Defaults to {} next to the CLI (VSFilterMod, loaded through CSRI).",
            locate::DLL_NAME
        ),
    );
    let width = combo_width(ui);
    let candidates = locate::dll_candidates(app.cli.as_deref());
    let selected = match &app.options.vsfiltermod_dll {
        None => t("默认 · CLI 同目录", "Default · next to CLI").to_string(),
        Some(p) => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.display().to_string()),
    };
    ComboBox::from_id_salt("vsfiltermod-dll")
        .width(width)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            ui.selectable_value(
                &mut app.options.vsfiltermod_dll,
                None,
                t("默认 · CLI 同目录", "Default · next to CLI"),
            );
            for path in candidates {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                let hover = path.display().to_string();
                ui.selectable_value(&mut app.options.vsfiltermod_dll, Some(path), name)
                    .on_hover_text(hover);
            }
            if ui.selectable_label(false, t("其他…", "Other…")).clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("VSFilterMod", &[locate::DLL_EXTENSION])
                    .set_title(subvox::tr!("选择 {}", "Choose {}", locate::DLL_NAME))
                    .pick_file()
                {
                    app.options.vsfiltermod_dll = Some(p);
                }
            }
        })
        .response
        .on_hover_text(&hint);
    ui.end_row();
}
