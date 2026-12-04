// SPDX-License-Identifier: GPL-3.0-or-later
//! 日志面板：CLI 的全部输出，按级别上色。
//!
//! 两条流都在这里：stdout 的 JSON 被翻译成人话，stderr 的文本原样呈现。CLI 报
//! 错时那一行就是排错的全部线索，所以什么都不过滤、不折叠。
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
//! 头上不再有「自动滚动」勾选和「复制全部」按钮：前者本来就该一直开着（看日志
//! 就是看最新几行，要翻历史往上滚一下就行，egui 会自动让出），后者挪进了右键
//! 菜单——那里本来就该有全选、复制、清空。

use super::App;
use crate::ui::{log_console, theme};
use egui::Ui;
use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use subvox::i18n::t;

pub fn show(app: &mut App, ui: &mut Ui) {
    // 头部与正文在同一张卡片里（与文件列表同一套）
    theme::well(ui).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.set_min_height(ui.available_height());
        ui.horizontal(|ui| {
            theme::card_title(ui, t("日志", "Log"));
            log_console::count_pill(ui, app.logs.len());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
        ui.add_space(2.0);
        body(app, ui);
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

    // 外观（终端底、行号、级别色）交给控制台组件；划选、右键菜单照旧在这里
    let console = log_console::show(ui, "log-text", &text, &levels, t("暂无日志", "No log yet"));
    let (response, id) = (console.response, console.id);

    // 右键菜单一开，焦点就跟着菜单走了，而 egui **只在有焦点时**才画选中背景——
    // 于是你正要对选区动手的那一刻，高亮没了（选区本身还在，`state.cursor` 不受
    // 焦点影响，所以"复制"复制的仍是对的那一段，纯粹是看不见）。菜单开着的时候
    // 把焦点要回来，高亮就一直在。
    if ui.ctx().is_context_menu_open() {
        ui.ctx().memory_mut(|memory| memory.request_focus(id));
    }

    let mut clear = false;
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
        if ui.button(t("清空", "Clear")).clicked() {
            clear = true;
            ui.close_menu();
        }
    });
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
