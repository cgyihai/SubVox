// SPDX-License-Identifier: GPL-3.0-or-later
//! 日志控制台：Web 控制台里那种日志查看器（GitHub Actions、Vercel 构建日志一路）。
//!
//! SubView、SUPes_GUI、bdnify GUI 三个程序用的是**同一份**代码，改一处时另外
//! 两处也要跟着改。这里只管「长什么样」；划选、复制、右键菜单这些交互由调用方
//! 接着 [`Console::response`] 去做，各程序原有的逻辑一行不动。
//!
//! ## 为什么要像终端
//!
//! 日志是 CLI 输出的原样转述，读它的方式就是读终端：按行扫、找红的黄的、对行号。
//! 早先它是卡片里的一段普通文字——比例字体、没有行号、错误行只是字换了个颜色，
//! 长日志里要找一处报错得一行行读。
//!
//! ## 外观
//!
//! * **跟主题走的终端底。** 深色主题是近黑底，浅色主题是浅灰底（[`Scheme`]），
//!   两套各配一组级别色——同一个黄色在白底上根本读不出来，不能共用。
//! * **等宽字体。** 英文、数字、路径用 egui 自带的 Hack，中文回落到系统中文字体
//!   （见 [`install_font`]）。不能直接用 egui 的 `Monospace` 族：这几个程序为了中英
//!   混排不跳字体，把中文字体插在了等宽族最前面，结果日志里的英文其实是比例字体。
//! * **行号栏。** 自动换行时行号只标在每个逻辑行的第一行，对的是日志的行而不是
//!   屏幕上的行——从排版结果（`Galley`）里逐行找换行符定位，所以永远对得齐。
//! * **警告、错误整行淡色高亮**，不只是字换颜色：长日志里扫一眼就能停在那几行上。
//!
//! 正文仍是只读的 `TextEdit`：跨行划选、Ctrl+A、Ctrl+C 都是现成的。

use egui::{Color32, FontFamily, FontId, Margin, Pos2, Rect, Shape, Stroke, Ui, vec2};

/// 日志专用字体族的名字（见 [`install_font`]）。
pub const FAMILY: &str = "console";

/// 一行日志的级别。决定这一行的字色与底色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    /// 阶段标题（▶ 开始处理某个文件…）
    Step,
    /// 成功（✔ 完成…）
    Ok,
    Warn,
    Error,
    /// 调试信息（只有带级别名的 CLI 日志才有；SubView 用不上）
    #[allow(dead_code)]
    Debug,
}

impl Level {
    /// CLI 日志级别名 → 级别。`STEP` 里以 ✔ 开头的是结果行，单独算作成功。
    /// SUPes_GUI、bdnify GUI 的日志是这种；SubView 的日志没有级别名，用不上它。
    #[allow(dead_code)]
    pub fn from_tag(tag: &str, text: &str) -> Self {
        match tag {
            "ERROR" | "RAW" => Self::Error,
            "WARN" => Self::Warn,
            "DEBUG" | "TRACE" => Self::Debug,
            "STEP" if text.trim_start().starts_with('✔') => Self::Ok,
            "STEP" => Self::Step,
            _ => Self::Info,
        }
    }

    /// 没有级别名的日志（只有一行文字）按行首符号与关键字判断。SubView 的日志是
    /// 这种；另外两个程序的日志自带级别名，用不上它。
    #[allow(dead_code)]
    pub fn guess(text: &str) -> Self {
        let t = text.trim_start();
        if t.starts_with('▶') {
            Self::Step
        } else if t.starts_with('✔') {
            Self::Ok
        } else if t.starts_with('✘')
            || t.starts_with('✗')
            || t.contains("失败")
            || t.contains("错误")
            || t.contains("failed")
            || t.contains("error")
        {
            Self::Error
        } else if t.starts_with('⚠') || t.contains("警告") || t.contains("warning") {
            Self::Warn
        } else {
            Self::Info
        }
    }

    fn color(self, s: &Scheme) -> Color32 {
        match self {
            Self::Info => s.info,
            Self::Step => s.step,
            Self::Ok => s.ok,
            Self::Warn => s.warn,
            Self::Error => s.error,
            Self::Debug => s.debug,
        }
    }

    /// 整行底色：只给警告和错误。
    fn tint(self, s: &Scheme) -> Option<Color32> {
        match self {
            Self::Warn => Some(s.warn_tint),
            Self::Error => Some(s.error_tint),
            _ => None,
        }
    }
}

/// 一套控制台配色。深浅主题各一套，按当前 `dark_mode` 取。
struct Scheme {
    bg: Color32,
    border: Color32,
    gutter_text: Color32,
    gutter_line: Color32,
    /// 划选底色：Claude 客户端的陶土色（clay）调淡，不用蓝色
    selection: Color32,
    empty_text: Color32,
    info: Color32,
    step: Color32,
    ok: Color32,
    warn: Color32,
    error: Color32,
    debug: Color32,
    warn_tint: Color32,
    error_tint: Color32,
}

/// 深色：底比卡片（#323232）低一档，像一块凹下去的槽，而不是一个黑洞
const DARK: Scheme = Scheme {
    bg: Color32::from_rgb(0x28, 0x28, 0x28),
    border: Color32::from_rgb(0x3A, 0x3A, 0x3A),
    gutter_text: Color32::from_rgb(0x70, 0x70, 0x70),
    gutter_line: Color32::from_rgb(0x36, 0x36, 0x36),
    selection: Color32::from_rgb(0x66, 0x44, 0x38),
    empty_text: Color32::from_rgb(0x8A, 0x8A, 0x8A),
    info: Color32::from_rgb(0xD4, 0xD4, 0xD4),
    step: Color32::from_rgb(0x93, 0xC5, 0xFD),
    ok: Color32::from_rgb(0x4A, 0xDE, 0x80),
    warn: Color32::from_rgb(0xFA, 0xCC, 0x15),
    error: Color32::from_rgb(0xF8, 0x71, 0x71),
    debug: Color32::from_rgb(0x73, 0x73, 0x73),
    warn_tint: Color32::from_rgba_premultiplied(0x14, 0x10, 0x02, 20),
    error_tint: Color32::from_rgba_premultiplied(0x19, 0x0B, 0x0B, 26),
};

/// 浅色：级别色取各色系 700 那一档，衬 #F7F7F7 都在 4.5:1 以上
const LIGHT: Scheme = Scheme {
    bg: Color32::from_rgb(0xF7, 0xF7, 0xF7),
    border: Color32::from_rgb(0xE4, 0xE4, 0xE4),
    gutter_text: Color32::from_rgb(0xA3, 0xA3, 0xA3),
    gutter_line: Color32::from_rgb(0xE4, 0xE4, 0xE4),
    selection: Color32::from_rgb(0xF3, 0xD9, 0xCF),
    empty_text: Color32::from_rgb(0x8A, 0x8A, 0x8A),
    info: Color32::from_rgb(0x26, 0x26, 0x26),
    step: Color32::from_rgb(0x1D, 0x4E, 0xD8),
    ok: Color32::from_rgb(0x15, 0x80, 0x3D),
    warn: Color32::from_rgb(0xA1, 0x62, 0x07),
    error: Color32::from_rgb(0xB9, 0x1C, 0x1C),
    debug: Color32::from_rgb(0x8A, 0x8A, 0x8A),
    warn_tint: Color32::from_rgba_premultiplied(0x23, 0x1B, 0x01, 38),
    error_tint: Color32::from_rgba_premultiplied(0x18, 0x07, 0x07, 26),
};

/// 云母开着时的控制台底：一层压暗（深色）/ 提亮（浅色）的薄纱，而不是实色的黑 /
/// 白——实色在一片透着壁纸色调的界面里是个突兀的洞。直接写预乘字节，理由见
/// `theme::mica_layers`。
fn mica_bg(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgba_premultiplied(0, 0, 0, 56)
    } else {
        Color32::from_rgba_premultiplied(140, 140, 140, 140)
    }
}

fn scheme(ui: &Ui) -> &'static Scheme {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

/// 正文字号。
const SIZE: f32 = 12.5;

/// 在字体表里加上日志专用字体族：英文用 egui 自带的等宽字体 Hack，中文回落到
/// `cjk`（各程序装的系统中文字体），其余照搬 egui 默认等宽族的后备字体。
///
/// 必须在 `ctx.set_fonts` **之前**调用；族名没注册就拿去用，egui 会直接 panic。
pub fn install_font(fonts: &mut egui::FontDefinitions, cjk: &str) {
    let mut list: Vec<String> = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f != cjk && f != "Hack")
        .collect();
    let mut head = Vec::new();
    if fonts.font_data.contains_key("Hack") {
        head.push("Hack".to_owned());
    }
    if fonts.font_data.contains_key(cjk) {
        head.push(cjk.to_owned());
    }
    head.append(&mut list);
    fonts.families.insert(FontFamily::Name(FAMILY.into()), head);
}

fn font() -> FontId {
    FontId::new(SIZE, FontFamily::Name(FAMILY.into()))
}

/// 控制台画完的结果：调用方接着在 `response` 上挂右键菜单、用 `id` 读写选区。
pub struct Console {
    pub response: egui::Response,
    pub id: egui::Id,
}

/// 画控制台，撑满剩余空间。
///
/// `text` 是全部日志用换行连起来的正文，`levels` 与它的行一一对应（对不上的行
/// 按普通信息处理，不会错位）。`empty` 是没有日志时显示的一句提示。
pub fn show(ui: &mut Ui, id_salt: &str, text: &str, levels: &[Level], empty: &str) -> Console {
    let id = ui.make_persistent_id(id_salt);
    let sc = scheme(ui);
    let frame = egui::Frame::NONE
        .fill(if crate::ui::theme::mica_on() {
            mica_bg(ui.visuals().dark_mode)
        } else {
            sc.bg
        })
        .stroke(Stroke::new(
            1.0_f32,
            if crate::ui::theme::mica_on() {
                crate::ui::theme::border(ui.visuals())
            } else {
                sc.border
            },
        ))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(Margin {
            left: 0,
            right: 10,
            top: 8,
            bottom: 8,
        });
    frame
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            // 划选底色用控制台自己那一档：主题的选中色是按卡片底调的，落在控制台底上
            // 会淡得看不出选了哪段
            ui.visuals_mut().selection.bg_fill = sc.selection;

            if text.is_empty() {
                let r = ui.max_rect();
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    empty,
                    FontId::proportional(12.5),
                    sc.empty_text,
                );
                return Console {
                    response: ui.interact(r, id.with("empty"), egui::Sense::click()),
                    id,
                };
            }

            let lines = text.split('\n').count();
            let digit_w = ui.fonts(|f| f.glyph_width(&font(), '0'));
            // 行号栏：数字宽度按实际行数的位数算（至少两位），左右各留一点
            let digits = lines.to_string().len().max(2) as f32;
            let gutter = digits * digit_w + 26.0;

            egui::ScrollArea::vertical()
                .id_salt(id.with("scroll"))
                .auto_shrink([false, false])
                // 一直跟着最新一行。往上滚查看历史时 egui 自己会让出。
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    // 行底色要画在文字**下面**：先占一个图形位，排完版拿到每行的
                    // 位置再回填（egui 同层按调用顺序绘制）
                    let tint_slot = ui.painter().add(Shape::Noop);
                    let row_left = ui.max_rect().left();
                    let row_right = ui.max_rect().right();

                    let out = ui
                        .horizontal_top(|ui| {
                            ui.add_space(gutter);
                            let width = ui.available_width();
                            let mut layouter = |ui: &Ui, source: &str, wrap_width: f32| {
                                let mut job = egui::text::LayoutJob::default();
                                job.wrap.max_width = wrap_width;
                                for (i, line) in source.split('\n').enumerate() {
                                    let color =
                                        levels.get(i).copied().unwrap_or(Level::Info).color(sc);
                                    let fmt = egui::TextFormat::simple(font(), color);
                                    if i > 0 {
                                        job.append("\n", 0.0, fmt.clone());
                                    }
                                    job.append(line, 0.0, fmt);
                                }
                                ui.fonts(|f| f.layout_job(job))
                            };
                            // `&str` 的 TextBuffer 是只读的：能划选、能复制，改不动内容
                            let mut buf: &str = text;
                            egui::TextEdit::multiline(&mut buf)
                                .id(id)
                                .frame(false)
                                .desired_width(width)
                                .margin(Margin::ZERO)
                                .layouter(&mut layouter)
                                .show(ui)
                        })
                        .inner;

                    // 逐个逻辑行定位：一行被自动换成好几行时，行号只标在第一行
                    let origin = out.galley_pos;
                    let mut tints = Vec::new();
                    let mut line = 0usize;
                    let mut start_y: Option<f32> = None;
                    for (k, row) in out.galley.rows.iter().enumerate() {
                        let top = origin.y + row.rect.min.y;
                        if start_y.is_none() {
                            start_y = Some(top);
                            ui.painter().text(
                                Pos2::new(origin.x - 14.0, top),
                                egui::Align2::RIGHT_TOP,
                                (line + 1).to_string(),
                                font(),
                                sc.gutter_text,
                            );
                        }
                        let last_row = k + 1 == out.galley.rows.len();
                        if row.ends_with_newline || last_row {
                            let bottom = origin.y + row.rect.max.y;
                            if let Some(c) = levels.get(line).and_then(|l| l.tint(sc)) {
                                tints.push(Shape::rect_filled(
                                    Rect::from_min_max(
                                        Pos2::new(row_left, start_y.unwrap_or(top)),
                                        Pos2::new(row_right, bottom),
                                    ),
                                    0.0,
                                    c,
                                ));
                            }
                            line += 1;
                            start_y = None;
                        }
                    }
                    // 行号栏与正文之间一道细竖线
                    let x = origin.x - 7.0;
                    tints.push(Shape::line_segment(
                        [
                            Pos2::new(x, origin.y),
                            Pos2::new(x, origin.y + out.galley.rect.height()),
                        ],
                        Stroke::new(1.0_f32, sc.gutter_line),
                    ));
                    ui.painter().set(tint_slot, Shape::Vec(tints));

                    Console {
                        response: out.response,
                        id,
                    }
                })
                .inner
        })
        .inner
}

/// 标题行右端的小号按钮（复制 / 清空）：平时不画底，悬停时出一块圆角浅底、
/// 按下再深一档——与标题栏上的语言、深浅色按钮同一套反馈。
pub fn tool_button(ui: &mut Ui, text: &str) -> egui::Response {
    let color = ui.visuals().text_color();
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(12.5), color);
    let size = vec2(galley.size().x + 16.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.hovered() {
        let bg = crate::ui::theme::chrome_hover(ui.visuals(), resp.is_pointer_button_down_on());
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(crate::ui::theme::WIDGET_RADIUS),
            bg,
        );
    }
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, color);
    resp
}

/// 标题旁的行数小标签（圆角胶囊）。
pub fn count_pill(ui: &mut Ui, n: usize) {
    let text = subvox::tr!("{n} 行", "{n} lines");
    let galley =
        ui.painter()
            .layout_no_wrap(text, FontId::proportional(11.0), ui.visuals().text_color());
    let size = galley.size() + vec2(14.0, 4.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(255),
        ui.visuals().faint_bg_color,
        Stroke::new(1.0_f32, ui.visuals().widgets.noninteractive.bg_stroke.color),
        egui::StrokeKind::Inside,
    );
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, Color32::PLACEHOLDER);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 日志级别必须各自可分辨；未知级别当普通文本，不吞也不报警。
    ///
    /// （原先是 bdnify GUI 主题模块里对 `level_color` 的测试，级别映射挪进这里
    /// 之后测试跟着搬过来，三个程序共用。）
    #[test]
    fn test_levels_map_and_stay_distinct() {
        let (error, warn, info) = (
            Level::from_tag("ERROR", ""),
            Level::from_tag("WARN", ""),
            Level::from_tag("INFO", ""),
        );
        for sc in [&DARK, &LIGHT] {
            assert_ne!(error.color(sc), info.color(sc));
            assert_ne!(warn.color(sc), info.color(sc));
        }
        assert_eq!(Level::from_tag("什么级别", "x"), Level::Info);
        // RAW 是认不出来的行，按错误对待才不会被忽略
        assert_eq!(Level::from_tag("RAW", ""), Level::Error);
        // STEP 里的 ✔ 是结果行，按成功上色；其余是阶段标题
        assert_eq!(Level::from_tag("STEP", "✔ 完成（1.2s）"), Level::Ok);
        assert_eq!(Level::from_tag("STEP", "▶ a.xml"), Level::Step);
        // 只有警告和错误整行加底色——底色是给眼睛停下来的，给多了就等于没给
        assert!(error.tint(&DARK).is_some() && warn.tint(&LIGHT).is_some());
        assert!(info.tint(&DARK).is_none() && Level::Ok.tint(&LIGHT).is_none());
    }

    /// 没有级别名的日志（SubView）按行首符号判断。
    #[test]
    fn test_guess_from_line_marks() {
        assert_eq!(Level::guess("▶ 编码（严格时序）"), Level::Step);
        assert_eq!(Level::guess("✔ 合规处理完成"), Level::Ok);
        assert_eq!(Level::guess("保存 SUP 失败：拒绝访问"), Level::Error);
        assert_eq!(Level::guess("  产出 12 个 DisplaySet"), Level::Info);
    }

    /// 日志字体族必须注册上，而且英文在前、中文在后：反过来英文就不是等宽的了。
    #[test]
    fn test_console_font_puts_monospace_before_cjk() {
        let mut fonts = egui::FontDefinitions::default();
        fonts
            .font_data
            .insert("cjk".into(), fonts.font_data["Hack"].clone());
        install_font(&mut fonts, "cjk");
        let fam = &fonts.families[&FontFamily::Name(FAMILY.into())];
        assert_eq!(&fam[..2], &["Hack".to_owned(), "cjk".to_owned()]);
    }
}
