// SPDX-License-Identifier: GPL-3.0-or-later
//! 标题栏：语言、深浅色切换、窗口按钮。
//!
//! 系统标题栏已去掉，由这里自绘（窗口控制的细节见 [`crate::ui::window_chrome`]）。
//! 右上角两个快捷键——语言与深浅色——改的是 [`crate::app::App`] 里唯一的那份
//! 设置，与设置页是同一个状态，所以两处天然同步。
//!
//! ## 深浅色图标
//!
//! 图标画的是**当前生效的那一档**，点一下换下一档，三档循环：
//!
//! | 图标 | 当前 |
//! |---|---|
//! | 半明半暗（Fluent `Dark Theme`） | 跟随系统 |
//! | 月亮（Fluent `Weather Moon`） | 固定深色 |
//! | 太阳（Fluent `Weather Sunny`） | 固定浅色 |
//!
//! 图标都是 Fluent UI System Icons（见 [`crate::ui::icons`]），不用 `☀`/`☾` 这类
//! 字符：它们在中文字体里时有时无，缺字形时是一个空方框。

use crate::app::App;
use crate::ui::window_chrome as chrome;
use crate::ui::{icons, theme};
use egui::{Align, Color32, Layout, Rect, ThemePreference, Ui, UiBuilder};
use subvox::i18n::{self, Lang, t};

/// 标题栏。须放在 `exact_height(window_chrome::TITLE_H)` 的顶栏面板里。
///
/// 只盖侧栏右边那一块，里面没有图标也没有标题：品牌已经在侧栏顶上，当前是哪一页
/// 侧栏的选中项也说得清清楚楚。整条都是拖动区，右端是两个快捷键与窗口按钮。
pub fn show(app: &mut App, ui: &mut Ui) {
    let bar = ui.max_rect();
    // 先铺拖动区，后面的按钮压在它上面、优先接收点击
    chrome::drag_region(ui, bar);
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(bar)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            // 窗口按钮之间不留缝，与系统标题栏一样连成一排
            ui.spacing_mut().item_spacing.x = 0.0;
            chrome::window_buttons(ui);
            ui.add_space(if chrome::IS_MAC { 10.0 } else { 8.0 });
            theme_toggle(app, ui);
            ui.add_space(4.0);
            language_menu(app, ui);
        },
    );
}

/// 深浅色切换键（标题栏右端）。
pub fn theme_toggle(app: &mut App, ui: &mut Ui) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
    // 悬停给圆角浅底，与窗口按钮同一套标题栏悬停色
    if response.hovered() {
        let bg = theme::chrome_hover(ui.visuals(), response.is_pointer_button_down_on());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(theme::WIDGET_RADIUS), bg);
    }
    draw_theme_icon(
        ui.painter(),
        rect.shrink(4.0),
        app.theme,
        ui.visuals().text_color(),
    );

    let system = match ui.ctx().system_theme() {
        Some(egui::Theme::Dark) => t("深色", "dark"),
        Some(egui::Theme::Light) => t("浅色", "light"),
        None => t("未知", "unknown"),
    };
    let hint = match app.theme {
        ThemePreference::System => subvox::tr!(
            "当前：跟随系统（系统是{system}）\n点击固定为深色",
            "Current: follow system ({system})\nClick for dark"
        ),
        ThemePreference::Dark => t(
            "当前：固定深色\n点击固定为浅色",
            "Current: dark\nClick for light",
        )
        .to_string(),
        ThemePreference::Light => t(
            "当前：固定浅色\n点击跟随系统",
            "Current: light\nClick to follow system",
        )
        .to_string(),
    };
    if response.on_hover_text(hint).clicked() {
        let next = next(app.theme);
        app.set_theme(ui.ctx(), next);
    }
}

/// 语言下拉（标题栏右端）：显示当前语言代号，点开列出全部语言。
fn language_menu(app: &mut App, ui: &mut Ui) {
    let code = i18n::lang().code();
    let font = egui::FontId::proportional(12.5);
    let color = ui.visuals().text_color();
    let galley = ui.painter().layout_no_wrap(code.to_string(), font, color);
    let size = egui::vec2(galley.size().x + 30.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let popup_id = ui.make_persistent_id("language_menu");
    let open = ui.memory(|m| m.is_popup_open(popup_id));
    if response.hovered() || open {
        let bg = theme::chrome_hover(ui.visuals(), response.is_pointer_button_down_on());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(theme::WIDGET_RADIUS), bg);
    }
    let text_pos = egui::pos2(rect.left() + 9.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    // 下拉箭头（Fluent `Chevron Down`）
    let chevron = Rect::from_center_size(
        egui::pos2(rect.right() - 11.0, rect.center().y),
        egui::vec2(12.0, 12.0),
    );
    icons::chevron_down(ui.painter(), chevron, color);

    let response = response.on_hover_text(t("界面语言", "Interface language"));
    if response.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }
    egui::popup_below_widget(
        ui,
        popup_id,
        &response,
        egui::PopupCloseBehavior::CloseOnClick,
        |ui| {
            ui.set_min_width(120.0);
            for l in Lang::ALL {
                if ui
                    .selectable_label(i18n::lang() == l, l.native_name())
                    .clicked()
                {
                    app.set_lang(l);
                }
            }
        },
    );
}

/// 画深浅色图标（Fluent）：跟随系统 = `Dark Theme`（半明半暗），深色 = 月亮，浅色 = 太阳。
pub fn draw_theme_icon(painter: &egui::Painter, r: Rect, mode: ThemePreference, c: Color32) {
    let draw: fn(&egui::Painter, Rect, Color32) = match mode {
        ThemePreference::System => icons::contrast,
        ThemePreference::Dark => icons::moon,
        ThemePreference::Light => icons::sunny,
    };
    draw(painter, r, c);
}

/// 三档循环：跟随系统 → 深色 → 浅色 → 跟随系统。
pub fn next(current: ThemePreference) -> ThemePreference {
    match current {
        ThemePreference::System => ThemePreference::Dark,
        ThemePreference::Dark => ThemePreference::Light,
        ThemePreference::Light => ThemePreference::System,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 三档必须首尾相接：一直点下去要能回到原处，不能卡在某两档之间。
    #[test]
    fn test_the_three_modes_form_a_cycle() {
        let start = ThemePreference::System;
        let mut seen = vec![start];
        let mut mode = start;
        for _ in 0..3 {
            mode = next(mode);
            seen.push(mode);
        }
        assert_eq!(seen.last(), Some(&start), "点三下该回到起点：{seen:?}");
        assert!(seen.contains(&ThemePreference::Dark));
        assert!(seen.contains(&ThemePreference::Light));
    }
}
