// SPDX-License-Identifier: GPL-3.0-or-later
//! 日志面板。
//!
//! CLI 在 `--progress json` 下把**全部日志**和进度放在同一条 stderr 流里，
//! 所以这里显示的与直接在终端跑 CLI 看到的是同一份内容，一条不少。
//! 行数上限在 [`super::App::log`] 里裁剪；长批量跑一小时不会吃光内存。
//!
//! ## 为什么是一个只读输入框，而不是一堆 Label
//!
//! 因为日志要**能用鼠标划选**。一行一个 `Label` 时选中范围跨不出单个 Label，也
//! 没有"全选"可用——egui 的跨 Label 选中状态（`LabelSelectionState`）只给了
//! `clear_selection`，没给设置选区的口子。
//!
//! 换成 `TextEdit::multiline`，传进去的缓冲是 `&mut &str`（egui 给 `&str` 实现的
//! 是**只读** `TextBuffer`），于是拿到了划选、Ctrl+A、Ctrl+C，却改不动内容。
//! 分级上色靠 `layouter`：它按行重建 `LayoutJob`，每行取自己那一档颜色。
//!
//! ## 头上为什么只剩标题
//!
//! 「跟随」「清空」「复制全部」「保存日志」原来是四个常驻按钮，现在全在日志框的
//! **右键菜单**里。跟随本来就该一直开着（看日志就是看最新几行，要翻历史往上滚
//! 一下，egui 会自动让出），另外三个一次会话也按不了几回，占着一整行不值。
//!
//! 这一行也**不再显示状态提示**：那句话本来就是日志的最后一条，头上再写一遍等于
//! 同一句话并排出现两次。

use super::App;
use crate::ui::{log_console, theme};
use egui::Ui;
use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use subvox::i18n::t;
use subvox::tr;

pub fn show(app: &mut App, ui: &mut Ui) {
    // 与文件列表同一套：头部与正文在同一张卡片里
    theme::well(ui).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.set_min_height(ui.available_height());
        header(app, ui);
        ui.add_space(2.0);
        body(app, ui);
    });
}

fn header(app: &mut App, ui: &mut Ui) {
    ui.horizontal(|ui| {
        theme::card_title(ui, t("日志", "Log"));
        log_console::count_pill(ui, app.logs.len());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // 常用的两个放到标题行上，与 Web 控制台一致；全选、保存仍在右键菜单里
            if log_console::tool_button(ui, t("清空", "Clear")).clicked() {
                app.logs.clear();
            }
            if log_console::tool_button(ui, t("复制", "Copy")).clicked() {
                let all = app
                    .logs
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                ui.ctx().copy_text(all);
            }
        });
    });
}

fn body(app: &mut App, ui: &mut Ui) {
    let text = app
        .logs
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    let levels: Vec<log_console::Level> = app
        .logs
        .iter()
        .map(|l| log_console::Level::from_tag(&l.level, &l.text))
        .collect();

    // 外观（终端底、行号、级别色）交给控制台组件；划选、右键菜单、焦点照旧在这里
    let console = log_console::show(ui, "log-text", &text, &levels, t("暂无日志", "No log yet"));
    let (response, id) = (console.response, console.id);

    let mut clear = false;
    let mut save = false;
    response.context_menu(|ui| {
        if ui.button(t("全选", "Select all")).clicked() {
            select_all(ui.ctx(), id, text.chars().count());
            ui.close_menu();
        }
        if ui.button(t("复制", "Copy")).clicked() {
            let picked = selected_text(ui.ctx(), id, &text).unwrap_or_else(|| text.clone());
            ui.ctx().copy_text(picked);
            ui.close_menu();
        }
        ui.add_space(6.0);
        if ui.button(t("保存日志…", "Save log…")).clicked() {
            save = true;
            ui.close_menu();
        }
        if ui.button(t("清空", "Clear")).clicked() {
            clear = true;
            ui.close_menu();
        }
    });
    // 右键菜单一开，焦点就跟着菜单走了，而 egui **只在有焦点时**才画选中背景
    // （`text_edit/builder.rs`：`if has_focus { paint_text_selection(...) }`）——于是
    // 你正要对选区动手的那一刻，高亮没了。选区本身还在（`state.cursor` 不受焦点
    // 影响，所以「复制」复制的仍是对的那一段），纯粹是看不见。
    //
    // **必须放在 `context_menu` 之后**：菜单自己每帧也会要焦点，放在前面等于先
    // 要一次再被它当场顶掉，下一帧照样没有高亮——这正是"右键一下高亮就消失"的
    // 由来。放在后面，我们是这一帧最后表态的那个。
    //
    // 菜单刚关的那一帧也要接着要：`select_all` 之后菜单立刻关闭，只看
    // `is_context_menu_open()` 会在这一帧就撒手，全选的高亮跟着闪没。
    let menu_open = ui.ctx().is_context_menu_open();
    let keep = ui.ctx().memory_mut(|m| {
        let was = m.data.get_temp::<bool>(id).unwrap_or(false);
        m.data.insert_temp(id, menu_open);
        menu_open || was
    });
    if keep {
        ui.ctx().memory_mut(|m| m.request_focus(id));
        ui.ctx().request_repaint();
    }

    if save {
        save_log(app);
    }
    if clear {
        app.logs.clear();
    }
}

/// 把选区设成整段文字，并把焦点给这个框——否则 Ctrl+C 还落不到它身上。
fn select_all(ctx: &egui::Context, id: egui::Id, chars: usize) {
    let mut state = TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(0),
        CCursor::new(chars),
    )));
    state.store(ctx, id);
    ctx.memory_mut(|memory| memory.request_focus(id));
}

/// 当前选中的那一段。没有选区、或选区是空的，返回 `None`——调用方据此退回"复制
/// 全部"，这也是右键菜单里「复制」在没划选时该有的行为。
fn selected_text(ctx: &egui::Context, id: egui::Id, text: &str) -> Option<String> {
    let range = TextEditState::load(ctx, id)?.cursor.char_range()?;
    let (start, end) = (
        range.primary.index.min(range.secondary.index),
        range.primary.index.max(range.secondary.index),
    );
    if start >= end {
        return None;
    }
    let picked: String = text.chars().skip(start).take(end - start).collect();
    (!picked.is_empty()).then_some(picked)
}

fn save_log(app: &mut App) {
    let Some(path) = rfd::FileDialog::new()
        .set_title(t("保存日志", "Save log"))
        .set_file_name("supes_log.txt")
        .add_filter(t("文本", "Text"), &["txt", "log"])
        .save_file()
    else {
        return;
    };
    let body: String = app
        .logs
        .iter()
        .map(|l| format!("[{}] {}\n", l.level, l.text))
        .collect();
    match std::fs::write(&path, body) {
        Ok(_) => app.log(
            "INFO",
            tr!("日志已保存：{}", "Log saved: {}", path.display()),
        ),
        Err(e) => app.log("ERROR", tr!("日志保存失败：{e}", "Failed to save log: {e}")),
    }
}
