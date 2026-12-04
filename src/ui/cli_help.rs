// SPDX-License-Identifier: GPL-3.0-or-later
//! 「参数信息」弹窗：把 CLI 的 `--help` 解析成分节、分条目的卡片来显示。
//!
//! 两个 CLI 都用 clap，长帮助（`--help`）的格式是固定的：
//!
//! ```text
//! 简介……                       ← Usage 之前的段落
//!
//! Usage: supes.exe [OPTIONS] --input <FILE>
//!
//! Options:                     ← 顶格、冒号结尾：分节标题
//!   -i, --input <FILE>         ← 缩进不足 8：一个条目的开头（参数名）
//!           输入文件……         ← 缩进 ≥ 8：条目的说明
//!
//!           [default: auto]    ← 默认值
//!           [possible values: auto, 601, 709, 2020]
//!           Possible values:   ← 或者一张"取值 - 含义"的表
//!           - off: BDN XML + PNG only
//! ```
//!
//! 解析不认识的行一律当说明文字保留——宁可排版朴素一点，也不能把 CLI 说的话丢掉。
//! 原文仍可一键「复制全部」。

use crate::app::App;
use crate::ui::{icons, modal, theme};
use egui::{Color32, RichText, Ui, vec2};
use subvox::i18n::t;

/// 弹窗要显示的内容。
#[derive(Clone)]
pub struct CliHelp {
    /// 哪个工具（决定图标）
    pub supes: bool,
    /// 工具名，如 `bdnify`
    pub name: String,
    /// 版本信息（`--version` 的那一行）
    pub version: String,
    /// 取帮助用的命令，如 `bdnify render-ass --help`
    pub command: String,
    /// CLI 打印的原文
    pub text: String,
}

/// 解析结果。
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    /// Usage 之前的简介段落
    pub about: Vec<String>,
    pub usage: Option<String>,
    pub sections: Vec<Section>,
    /// 所有分节之后的顶格文字（如 `Author: …`）
    pub notes: Vec<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    /// 参数名那一行，如 `-i, --input <FILE>`
    pub flags: String,
    /// 说明段落（空行分段）
    pub desc: Vec<String>,
    pub default: Option<String>,
    /// `[possible values: …]` 里的取值
    pub possible: Vec<String>,
    /// `Possible values:` 表：`(取值, 含义)`
    pub values: Vec<(String, String)>,
}

impl Entry {
    fn matches(&self, q: &str) -> bool {
        let q = q.to_lowercase();
        self.flags.to_lowercase().contains(&q)
            || self.desc.iter().any(|d| d.to_lowercase().contains(&q))
            || self
                .values
                .iter()
                .any(|(k, v)| k.to_lowercase().contains(&q) || v.to_lowercase().contains(&q))
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// 把 clap 的长帮助拆成结构。
pub fn parse(text: &str) -> Parsed {
    let mut p = Parsed::default();
    let mut para = String::new();
    let flush_para = |para: &mut String, out: &mut Vec<String>| {
        let s = para.trim().to_string();
        if !s.is_empty() {
            out.push(s);
        }
        para.clear();
    };
    // 当前条目里是否正在读 `Possible values:` 表
    let mut in_values = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim();
        let ind = indent(line);

        // Usage 行
        if let Some(rest) = trimmed.strip_prefix("Usage:").filter(|_| ind == 0) {
            p.usage = Some(rest.trim().to_string());
            continue;
        }
        // 顶格、冒号结尾：新的一节
        if ind == 0 && trimmed.ends_with(':') && !trimmed.contains(' ') {
            p.sections.push(Section {
                title: trimmed.trim_end_matches(':').to_string(),
                entries: Vec::new(),
            });
            in_values = false;
            continue;
        }
        let Some(section) = p.sections.last_mut() else {
            // 还没进任何一节：简介（Usage 之前）
            if trimmed.is_empty() {
                let mut para2 = std::mem::take(&mut para);
                flush_para(&mut para2, &mut p.about);
            } else {
                if !para.is_empty() {
                    para.push('\n');
                }
                para.push_str(trimmed);
            }
            continue;
        };
        if trimmed.is_empty() {
            if let Some(e) = section.entries.last_mut() {
                // 空行：说明分段
                if e.desc.last().is_some_and(|d| !d.is_empty()) {
                    e.desc.push(String::new());
                }
            }
            continue;
        }
        if ind == 0 {
            // 分节之后的顶格文字
            p.notes.push(trimmed.to_string());
            continue;
        }
        if ind < 8 {
            // 新条目。短帮助格式里说明跟在同一行、隔两个以上空格
            let (flags, inline) = match trimmed.find("  ") {
                Some(i) => (trimmed[..i].trim(), trimmed[i..].trim()),
                None => (trimmed, ""),
            };
            let mut e = Entry {
                flags: flags.to_string(),
                ..Default::default()
            };
            if !inline.is_empty() {
                e.desc.push(inline.to_string());
            }
            section.entries.push(e);
            in_values = false;
            continue;
        }
        let Some(e) = section.entries.last_mut() else {
            continue;
        };
        if let Some(v) = trimmed
            .strip_prefix("[default:")
            .and_then(|s| s.strip_suffix(']'))
        {
            e.default = Some(v.trim().to_string());
            continue;
        }
        if let Some(v) = trimmed
            .strip_prefix("[possible values:")
            .and_then(|s| s.strip_suffix(']'))
        {
            e.possible = v.split(',').map(|x| x.trim().to_string()).collect();
            continue;
        }
        if trimmed == "Possible values:" {
            in_values = true;
            continue;
        }
        if in_values && let Some(item) = trimmed.strip_prefix("- ") {
            let (k, v) = item.split_once(':').unwrap_or((item, ""));
            e.values.push((k.trim().to_string(), v.trim().to_string()));
            continue;
        }
        // 说明文字：接在当前段落后面
        match e.desc.last_mut() {
            Some(last) if !last.is_empty() => {
                last.push(' ');
                last.push_str(trimmed);
            }
            Some(last) => last.push_str(trimmed),
            None => e.desc.push(trimmed.to_string()),
        }
    }
    let mut para2 = std::mem::take(&mut para);
    flush_para(&mut para2, &mut p.about);
    for s in &mut p.sections {
        for e in &mut s.entries {
            e.desc.retain(|d| !d.is_empty());
        }
    }
    p
}

/// 画「参数信息」弹窗（模态）。关掉时把 `app.cli_help` 清空。
pub fn show(app: &mut App, ctx: &egui::Context) {
    let Some(help) = app.cli_help.clone() else {
        return;
    };
    let parsed = parse(&help.text);
    let screen = ctx.screen_rect();
    let size = vec2(
        (screen.width() - 120.0).clamp(480.0, 900.0),
        (screen.height() - 120.0).clamp(360.0, 760.0),
    );
    let query_id = egui::Id::new("cli_help_query");
    let icon: fn(&egui::Painter, egui::Rect, Color32) = if help.supes {
        icons::closed_caption
    } else {
        icons::captions
    };
    let (close, closed) = modal::show(
        ctx,
        "cli_help_dialog",
        t("参数信息", "Parameters"),
        icon,
        size.x,
        |ui| {
            ui.add_space(4.0);
            chip(ui, &help.name, theme::muted(ui.visuals()));
        },
        |ui| {
            let mut close = false;
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{} · {}", help.version, help.command))
                        .size(12.5)
                        .color(theme::muted(ui.visuals())),
                )
                .truncate(),
            );
            ui.add_space(10.0);

            // 搜索框
            let mut query = ui
                .ctx()
                .data(|d| d.get_temp::<String>(query_id))
                .unwrap_or_default();
            theme::text_edit(
                ui,
                ui.available_width(),
                egui::TextEdit::singleline(&mut query)
                    .hint_text(t("搜索参数或说明…", "Search options or descriptions…")),
            );
            ui.ctx()
                .data_mut(|d| d.insert_temp(query_id, query.clone()));
            ui.add_space(10.0);

            let body_h = (size.y - 230.0).max(160.0);
            egui::ScrollArea::vertical()
                .max_height(body_h)
                .min_scrolled_height(body_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 12.0);
                    body(ui, &parsed, query.trim());
                });

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let count: usize = parsed.sections.iter().map(|s| s.entries.len()).sum();
                ui.label(
                    RichText::new(subvox::tr!("共 {count} 项", "{count} entries"))
                        .color(theme::muted(ui.visuals())),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok = theme::primary(ui.visuals(), t("关闭", "Close"))
                        .min_size(vec2(96.0, theme::CONTROL_H + 4.0));
                    if ui.add(ok).clicked() {
                        close = true;
                    }
                    let copy = egui::Button::new(t("复制原文", "Copy raw text"))
                        .min_size(vec2(96.0, theme::CONTROL_H + 4.0));
                    if ui.add(copy).clicked() {
                        ui.ctx().copy_text(help.text.clone());
                    }
                });
            });
            close
        },
    );
    if close || closed {
        app.cli_help = None;
        ctx.data_mut(|d| d.remove::<String>(query_id));
    }
}

/// 正文：简介、用法、各节条目。`query` 非空时只显示匹配的条目。
fn body(ui: &mut Ui, p: &Parsed, query: &str) {
    let v = ui.visuals().clone();
    let filtering = !query.is_empty();
    if !filtering {
        if !p.about.is_empty() {
            card(ui, |ui| {
                for (i, para) in p.about.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(4.0);
                    }
                    ui.add(egui::Label::new(RichText::new(para).color(v.text_color())).wrap());
                }
            });
            ui.add_space(12.0);
        }
        if let Some(usage) = &p.usage {
            section_title(ui, t("用法", "Usage"));
            code_block(ui, usage);
            ui.add_space(12.0);
        }
    }
    let mut shown = 0;
    for s in &p.sections {
        let entries: Vec<&Entry> = s
            .entries
            .iter()
            .filter(|e| !filtering || e.matches(query))
            .collect();
        if entries.is_empty() {
            continue;
        }
        shown += entries.len();
        section_title(ui, &section_name(&s.title));
        card(ui, |ui| {
            for (i, e) in entries.iter().enumerate() {
                if i > 0 {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);
                }
                entry(ui, e);
            }
        });
        ui.add_space(12.0);
    }
    if filtering && shown == 0 {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(t("没有匹配的参数", "No matching options")).color(theme::muted(&v)),
            );
        });
    }
    if !filtering && !p.notes.is_empty() {
        for n in &p.notes {
            ui.label(RichText::new(n).size(12.0).color(theme::muted(&v)));
        }
    }
}

/// clap 的英文节名翻成界面语言。
fn section_name(title: &str) -> String {
    match title {
        "Options" => t("选项", "Options").to_string(),
        "Arguments" => t("参数", "Arguments").to_string(),
        "Commands" => t("子命令", "Commands").to_string(),
        other => other.to_string(),
    }
}

/// 一个条目：参数名（等宽、强调色的小胶囊）、说明、默认值与取值徽章、取值表。
fn entry(ui: &mut Ui, e: &Entry) {
    let v = ui.visuals().clone();
    let accent = theme::accent(v.dark_mode);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(&e.flags)
                .monospace()
                .size(13.5)
                .strong()
                .color(accent),
        );
    });
    for d in &e.desc {
        ui.add_space(3.0);
        ui.add(egui::Label::new(RichText::new(d).color(v.text_color())).wrap());
    }
    if !e.values.is_empty() {
        ui.add_space(6.0);
        // 不用 Grid：Grid 的格子不换行，一条长说明就把整张卡片、连同弹窗一起撑宽，
        // 撑出窗口外。逐行排：左边取值胶囊，右边说明在剩下的宽度里换行
        for (k, desc) in &e.values {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                chip(ui, k, theme::text_strong(&v));
                ui.add(
                    egui::Label::new(RichText::new(desc).size(12.5).color(theme::muted(&v))).wrap(),
                );
            });
            ui.add_space(3.0);
        }
    }
    if e.default.is_some() || !e.possible.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            if let Some(d) = &e.default {
                badge(ui, t("默认", "Default"), d, accent);
            }
            if !e.possible.is_empty() {
                ui.label(
                    RichText::new(t("可选：", "Values:"))
                        .size(12.0)
                        .color(theme::muted(&v)),
                );
                for p in &e.possible {
                    chip(ui, p, theme::text_strong(&v));
                }
            }
        });
    }
}

fn section_title(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(13.0)
            .strong()
            .color(theme::muted(ui.visuals())),
    );
    ui.add_space(4.0);
}

/// 一组条目外面的卡片（与设置页的卡片同一套）。
fn card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let v = ui.visuals().clone();
    egui::Frame::NONE
        .fill(theme::surface(&v))
        .stroke(egui::Stroke::new(1.0_f32, theme::border(&v)))
        .corner_radius(egui::CornerRadius::same(theme::CARD_RADIUS))
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

/// 用法那一行：等宽字体、输入框底色的代码块，可划选。
fn code_block(ui: &mut Ui, code: &str) {
    let v = ui.visuals().clone();
    egui::Frame::NONE
        .fill(v.extreme_bg_color)
        .stroke(egui::Stroke::new(1.0_f32, theme::border(&v)))
        .corner_radius(egui::CornerRadius::same(theme::WIDGET_RADIUS))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(
                    RichText::new(code)
                        .monospace()
                        .color(theme::text_strong(&v)),
                )
                .wrap(),
            );
        });
}

/// 小胶囊：等宽字、淡底。
fn chip(ui: &mut Ui, text: &str, color: Color32) {
    let v = ui.visuals().clone();
    egui::Frame::NONE
        .fill(theme::ctrl_fill(&v))
        .stroke(egui::Stroke::new(1.0_f32, theme::border(&v)))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).monospace().size(12.0).color(color));
        });
}

/// 徽章：「默认 | auto」两段式。
fn badge(ui: &mut Ui, key: &str, value: &str, accent: Color32) {
    egui::Frame::NONE
        .fill(accent.gamma_multiply(0.16))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new(key).size(12.0).color(accent));
                ui.label(
                    RichText::new(value)
                        .monospace()
                        .size(12.0)
                        .color(theme::text_strong(ui.visuals())),
                );
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "SUPes 编码器。\n作者：LINMENG\n\nUsage: supes.exe [OPTIONS] --input <FILE>\n\nOptions:\n  -i, --input <FILE>\n          输入文件\n\n  -b, --bt <MATRIX>\n          色彩矩阵。\n          \n          第二段说明\n          \n          [default: auto]\n          [possible values: auto, 601, 709, 2020]\n\n      --pgs <PGS>\n          要编码的蓝光流\n\n          Possible values:\n          - off: 只要 XML\n          - all: 全部\n          \n          [default: sup]\n\n  -h, --help\n          Print help\n\nAuthor: LINMENG\n";

    #[test]
    fn test_parse_sections_and_entries() {
        let p = parse(SAMPLE);
        assert_eq!(p.about, vec!["SUPes 编码器。\n作者：LINMENG".to_string()]);
        assert_eq!(
            p.usage.as_deref(),
            Some("supes.exe [OPTIONS] --input <FILE>")
        );
        assert_eq!(p.sections.len(), 1);
        let s = &p.sections[0];
        assert_eq!(s.title, "Options");
        assert_eq!(s.entries.len(), 4);

        let bt = &s.entries[1];
        assert_eq!(bt.flags, "-b, --bt <MATRIX>");
        assert_eq!(bt.desc, vec!["色彩矩阵。", "第二段说明"]);
        assert_eq!(bt.default.as_deref(), Some("auto"));
        assert_eq!(bt.possible, vec!["auto", "601", "709", "2020"]);

        let pgs = &s.entries[2];
        assert_eq!(
            pgs.values,
            vec![
                ("off".to_string(), "只要 XML".to_string()),
                ("all".to_string(), "全部".to_string())
            ]
        );
        assert_eq!(pgs.default.as_deref(), Some("sup"));
        assert_eq!(p.notes, vec!["Author: LINMENG".to_string()]);
    }

    /// 短帮助格式：说明跟在参数名同一行。
    #[test]
    fn test_parse_inline_descriptions() {
        let p = parse("Options:\n  -h, --help     Print help\n  -V, --version  Print version\n");
        let e = &p.sections[0].entries;
        assert_eq!(e[0].flags, "-h, --help");
        assert_eq!(e[0].desc, vec!["Print help"]);
        assert_eq!(e[1].flags, "-V, --version");
    }

    #[test]
    fn test_search_matches_flags_and_text() {
        let p = parse(SAMPLE);
        let s = &p.sections[0];
        assert!(s.entries[1].matches("MATRIX"));
        assert!(s.entries[1].matches("第二段"));
        assert!(s.entries[2].matches("只要"));
        assert!(!s.entries[0].matches("矩阵"));
    }
}
