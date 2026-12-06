// SPDX-License-Identifier: GPL-3.0-or-later
//! 设置页：常规、窗口、组件、关于。
//!
//! 版式是"分组小标题 + 一张卡片装几行"：每行左边一个线性图标，中间粗体标题配
//! 一行说明，控件靠右。行与行之间一道缩进的细线。
//!
//! 这里改的与标题栏右上角的快捷键是**同一份状态**（[`App::theme`] 与当前语言），
//! 任何一处改了，另一处下一帧就跟着变。所有设置都立即写进 exe 旁边的
//! `subvox.ini`，下次启动照此恢复。
//!
//! 界面缩放的滑块**松手才生效**：边拖边缩放的话，滑块本身也跟着变大变小，
//! 指针底下的位置一直在跑，根本拖不准。

use crate::app::{App, ZOOM_STEPS};
use crate::ui::{color_wheel, icons, theme};
use egui::{Color32, Painter, Pos2, Rect, RichText, ThemePreference, Ui, vec2};
use subvox::i18n::{self, Lang, t};

/// 一行的最小高度。
const ROW_H: f32 = 64.0;
/// 行内左右留白。
const PAD: f32 = 18.0;
/// 右侧控件区至少留出的宽度（分段按钮、滑块）。
const CONTROL_W: f32 = 320.0;

type Icon = fn(&Painter, Rect, Color32);

pub fn show(app: &mut App, ui: &mut Ui) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 卡片随窗口一起变宽（拖大、最大化都跟着走），标题在页头面板里。
            //
            // 面板右侧不留边，滚动条贴着窗口右缘；右侧的安全距离改在内容里留，
            // 滚动条就落在这段空白里，不会压在卡片上。
            ui.set_max_width(ui.available_width() - theme::PAGE_MARGIN as f32);
            group(ui, t("常规", "General"));
            card(ui, |ui| {
                row(
                    ui,
                    icons::languages,
                    t("界面语言", "Language"),
                    t(
                        "选择 SubVox 使用的界面语言；CLI 输出的日志保持原文",
                        "Interface language of SubVox; CLI output in the log stays as-is",
                    ),
                    |ui| language_choice(app, ui),
                );
                divider(ui);
                row(
                    ui,
                    icons::contrast,
                    t("显示主题", "Theme"),
                    t(
                        "选择浅色、深色或跟随系统；与标题栏右上角的切换键同步",
                        "Light, dark or follow the system; synced with the title-bar toggle",
                    ),
                    |ui| theme_choice(app, ui),
                );
                divider(ui);
                row(
                    ui,
                    icons::palette,
                    t("强调色", "Accent color"),
                    t(
                        "选中项、导航指示条与文件名用的颜色",
                        "Used for selections, the navigation indicator and file names",
                    ),
                    |ui| accent_choice(app, ui),
                );
            });

            group(ui, t("窗口", "Window"));
            card(ui, |ui| {
                row(
                    ui,
                    icons::zoom_in,
                    t("界面缩放", "Interface scale"),
                    t(
                        "松手生效，下次启动按此比例打开；Ctrl + / Ctrl − / Ctrl + 滚轮同样会被记住",
                        "Applies on release and is used at next launch; Ctrl + / − / wheel are remembered too",
                    ),
                    |ui| zoom_choice(app, ui),
                );
                divider(ui);
                let supported = crate::ui::mica::Mica::SUPPORTED;
                row(
                    ui,
                    icons::mica,
                    t("云母效果", "Mica"),
                    if supported {
                        t(
                            "窗口底色透出桌面壁纸的色调（WinUI 3 风格）；窗口不在前台时自动变回纯色",
                            "Let the desktop wallpaper tint the window background (WinUI 3 style); solid again when inactive",
                        )
                    } else {
                        t("仅在 Windows 上可用", "Available on Windows only")
                    },
                    |ui| {
                        let mut on = app.mica_on;
                        if toggle(ui, &mut on, supported) {
                            app.set_mica(on);
                        }
                    },
                );
            });

            group(ui, t("组件", "Components"));
            card(ui, |ui| {
                let avs = component(app.avs.cli.as_deref(), app.avs.cli_version.as_deref());
                row(
                    ui,
                    icons::captions,
                    t("字幕渲染 · SUPes", "Render · SUPes"),
                    &avs,
                    |ui| {
                        let cli = app.avs.cli.clone();
                        if help_button(ui, cli.is_some())
                            && let Some(exe) = cli
                        {
                            app.cli_help = Some(crate::ui::cli_help::CliHelp {
                                supes: false,
                                name: "SUPes".to_string(),
                                version: app.avs.cli_version.clone().unwrap_or_default(),
                                command: "supes render-ass --help".to_string(),
                                text: cli_help_text(&exe, &["render-ass", "--help"]),
                            });
                        }
                    },
                );
                divider(ui);
                let supes = component(app.supes.exe.as_deref(), app.supes.exe_version.as_deref());
                row(
                    ui,
                    icons::closed_caption,
                    t("字幕编码 · SUPes", "Encode · SUPes"),
                    &supes,
                    |ui| {
                        let exe = app.supes.exe.clone();
                        if help_button(ui, exe.is_some())
                            && let Some(exe) = exe
                        {
                            app.cli_help = Some(crate::ui::cli_help::CliHelp {
                                supes: true,
                                name: "SUPes".to_string(),
                                version: app.supes.exe_version.clone().unwrap_or_default(),
                                command: "supes --help".to_string(),
                                text: cli_help_text(&exe, &["--help"]),
                            });
                        }
                    },
                );
                divider(ui);
                let dir = subvox::config::path()
                    .parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default();
                row(
                    ui,
                    icons::folder,
                    t("程序目录", "Program folder"),
                    &dir,
                    |ui| {
                        if link(ui, t("打开文件夹", "Open folder")) {
                            subvox::supes::runner::process::reveal(&subvox::config::path());
                        }
                    },
                );
            });

            group(ui, t("关于", "About"));
            card(ui, |ui| {
                row(
                    ui,
                    app_icon,
                    &format!("{} {}", t("关于", "About"), crate::APP_NAME),
                    &subvox::tr!(
                        "字幕渲染与字幕编码合一的蓝光字幕工具 · 作者 {}",
                        "Blu-ray subtitle rendering and encoding in one · by {}",
                        crate::AUTHOR
                    ),
                    |ui| {
                        // 后台检查到有新版本时才出现更新按钮；平时只有版本号。
                        if let Some(update) = crate::update::available() {
                            let label = subvox::tr!(
                                "下载更新 v{}",
                                "Get v{}",
                                update.version.as_str()
                            );
                            if link(ui, &label) {
                                app.updater = Some(crate::update::Download::start(update));
                            }
                            ui.label(
                                RichText::new("·").color(theme::muted(ui.visuals())),
                            );
                        }
                        ui.label(
                            RichText::new(subvox::tr!(
                                "版本 {}",
                                "Version {}",
                                crate::VERSION
                            ))
                            .color(theme::muted(ui.visuals())),
                        );
                    },
                );
                divider(ui);
                row(
                    ui,
                    icons::heart,
                    t("捐赠", "Donate"),
                    t(
                        "如果 SubVox 帮到了你，可以请作者喝一杯咖啡",
                        "If SubVox helps you, consider buying the author a coffee",
                    ),
                    |ui| donate_button(ui),
                );
            });
            ui.add_space(12.0);
        });
    crate::ui::cli_help::show(app, ui.ctx());
    donate_modal(ui.ctx());
}

/// 「参数信息」按钮。找不到 CLI 时灰掉。
fn help_button(ui: &mut Ui, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(t("参数信息", "Parameters")).min_size(vec2(88.0, theme::CONTROL_H)),
    )
    .on_hover_text(t(
        "查看这个命令行程序的完整参数说明",
        "Show the full parameter reference of this command-line tool",
    ))
    .clicked()
}

/// 跑一次 `exe args…`，把它打印的帮助原样取回来（stdout 与 stderr 都收）。
fn cli_help_text(exe: &std::path::Path, args: &[&str]) -> String {
    match subvox::supes::runner::process::command(exe)
        .args(args)
        .output()
    {
        Ok(out) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(&err);
            }
            s.trim_end().to_string()
        }
        Err(e) => subvox::tr!("无法运行 {}：{e}", "Cannot run {}: {e}", exe.display()),
    }
}

/// 分组小标题。
fn group(ui: &mut Ui, text: &str) {
    ui.add_space(12.0);
    ui.label(
        RichText::new(text)
            .size(13.0)
            .strong()
            .color(theme::muted(ui.visuals())),
    );
    ui.add_space(4.0);
}

/// 一组设置外面那张卡片。
fn card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let v = ui.visuals().clone();
    egui::Frame::NONE
        .fill(theme::surface(&v))
        .stroke(egui::Stroke::new(1.0_f32, theme::border(&v)))
        .corner_radius(egui::CornerRadius::same(theme::CARD_RADIUS + 2))
        .inner_margin(egui::Margin::symmetric(0, 2))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            body(ui);
        });
}

/// 行与行之间的细线：从标题那一列开始，不穿过图标。
fn divider(ui: &mut Ui) {
    let r = ui.available_rect_before_wrap();
    let y = r.top();
    ui.painter().hline(
        (r.left() + PAD + 44.0)..=(r.right() - PAD),
        y,
        egui::Stroke::new(1.0_f32, theme::border(ui.visuals())),
    );
}

/// 一行：图标 | 标题 + 说明 | 右侧控件。
fn row(ui: &mut Ui, icon: Icon, title: &str, desc: &str, control: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        vec2(width, ROW_H),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(vec2(width, ROW_H));
            ui.add_space(PAD);
            let (ir, _) = ui.allocate_exact_size(vec2(26.0, 26.0), egui::Sense::hover());
            icon(ui.painter(), ir.shrink(2.0), theme::muted(ui.visuals()));
            ui.add_space(18.0);

            // 右边先占位，中间的文字吃掉剩下的宽度（过长截断）
            let text_w = (ui.available_width() - CONTROL_W - PAD - 12.0).max(120.0);
            ui.allocate_ui_with_layout(
                vec2(text_w, ROW_H),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(text_w);
                    ui.add_space(12.0);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .size(15.0)
                                .strong()
                                .color(theme::text_strong(ui.visuals())),
                        )
                        .truncate(),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(desc)
                                .size(12.5)
                                .color(theme::muted(ui.visuals())),
                        )
                        .truncate(),
                    );
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(PAD);
                control(ui);
            });
        },
    );
}

/// 设置页里的应用图标（「关于」那一行）。
fn app_icon(p: &Painter, r: Rect, _c: Color32) {
    if let Some(tex) = crate::ui::window_chrome::app_icon_texture(p.ctx(), 64) {
        p.image(
            tex.id(),
            r.expand(3.0),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

/// 右侧的文字链接：文字 + 外链小箭头，悬停变亮。
fn link(ui: &mut Ui, text: &str) -> bool {
    let color = ui.visuals().text_color();
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), egui::FontId::proportional(14.0), color);
    let size = vec2(galley.size().x + 24.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let c = if resp.hovered() {
        theme::text_strong(ui.visuals())
    } else {
        color
    };
    ui.painter().galley(
        Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        c,
    );
    icons::external(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(rect.right() - 8.0, rect.center().y),
            vec2(15.0, 15.0),
        ),
        c,
    );
    resp.clicked()
}

fn component(path: Option<&std::path::Path>, version: Option<&str>) -> String {
    match (path, version) {
        (Some(p), Some(v)) => format!("{v} · {}", p.display()),
        (Some(p), None) => format!("{} · {}", t("版本未知", "version unknown"), p.display()),
        (None, _) => t(
            "未找到——放到本程序同目录即可",
            "Not found — put it next to this program",
        )
        .to_string(),
    }
}

/// 分段选择：一排并列的按钮，当前项有一块实心高亮。
///
/// 不用下拉框：下拉展开的列表会盖住下面那张卡片；选项只有两三个，平铺出来
/// 一眼就看全，也少点一下。
///
/// 高亮块**滑**到新选中的那一格（WinUI 3 SelectorBar 的做法）：插值的是"第几格"
/// 这个数而不是像素位置，窗口拖宽拖窄时高亮不会拖着尾巴追。
///
/// 返回被点中的那一项（点当前项不算）。
fn segmented<T: Copy + PartialEq>(
    ui: &mut Ui,
    id_salt: &str,
    current: T,
    items: &[(T, &str)],
) -> Option<T> {
    let v = ui.visuals().clone();
    let font = egui::FontId::proportional(13.5);
    let item_w = items
        .iter()
        .map(|(_, s)| {
            ui.painter()
                .layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max)
        + 28.0;
    let h = theme::CONTROL_H + 4.0;
    let pad = 3.0;
    let size = vec2(item_w * items.len() as f32 + pad * 2.0, h);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    // 外框：凹进去的一条轨道
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(theme::WIDGET_RADIUS + 2),
        v.extreme_bg_color,
        egui::Stroke::new(1.0_f32, v.widgets.inactive.bg_stroke.color),
        egui::StrokeKind::Inside,
    );
    let cell = |i: f32| {
        Rect::from_min_size(
            Pos2::new(rect.left() + pad + item_w * i, rect.top() + pad),
            vec2(item_w, h - pad * 2.0),
        )
    };
    let radius = egui::CornerRadius::same(theme::WIDGET_RADIUS);

    // 先画悬停底，再画滑动的高亮块，最后画字：字永远在最上面
    let resps: Vec<egui::Response> = items
        .iter()
        .enumerate()
        .map(|(i, (_, label))| {
            ui.interact(
                cell(i as f32),
                ui.id().with((id_salt, "seg", *label)),
                egui::Sense::click(),
            )
        })
        .collect();
    for (i, (value, _)) in items.iter().enumerate() {
        if *value != current && resps[i].hovered() {
            ui.painter()
                .rect_filled(cell(i as f32), radius, v.widgets.hovered.weak_bg_fill);
        }
    }
    let target = items.iter().position(|(x, _)| *x == current).unwrap_or(0) as f32;
    let at =
        ui.ctx()
            .animate_value_with_time(ui.id().with((id_salt, "seg_highlight")), target, 0.2);
    ui.painter()
        .rect_filled(cell(at), radius, theme::sel_bg(&v));

    let mut picked = None;
    for (i, (value, label)) in items.iter().enumerate() {
        // 高亮块经过哪一格，哪一格的字就是实色
        let near = 1.0 - (at - i as f32).abs().min(1.0);
        let color = lerp_color(v.text_color(), theme::text_strong(&v), near);
        ui.painter().text(
            cell(i as f32).center(),
            egui::Align2::CENTER_CENTER,
            *label,
            font.clone(),
            color,
        );
        if resps[i].clicked() && *value != current {
            picked = Some(*value);
        }
    }
    picked
}

/// 两个颜色之间插值。按**预乘**的四个分量逐一插：半透明的颜色（云母下的薄纱）
/// 插出来仍是半透明的，不透明的颜色与按 RGB 插完全一样。
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        m(a.r(), b.r()),
        m(a.g(), b.g()),
        m(a.b(), b.b()),
        m(a.a(), b.a()),
    )
}

fn language_choice(app: &mut App, ui: &mut Ui) {
    let items: Vec<(Lang, &str)> = Lang::ALL.iter().map(|l| (*l, l.native_name())).collect();
    if let Some(l) = segmented(ui, "language", i18n::lang(), &items) {
        app.set_lang(l);
    }
}

fn theme_choice(app: &mut App, ui: &mut Ui) {
    let items = [
        (ThemePreference::System, t("跟随系统", "System")),
        (ThemePreference::Light, t("浅色", "Light")),
        (ThemePreference::Dark, t("深色", "Dark")),
    ];
    if let Some(p) = segmented(ui, "theme", app.theme, &items) {
        app.set_theme(ui.ctx(), p);
    }
}

/// 一排色块，当前那个外面套一圈；最右边是「自定义」彩虹圈，点开是色环。
///
/// 外层是右对齐布局（右到左排），所以倒着放：先放自定义，再倒序放预设。
fn accent_choice(app: &mut App, ui: &mut Ui) {
    let dark = ui.visuals().dark_mode;
    let ring = theme::text_strong(ui.visuals());
    let muted = theme::muted(ui.visuals());
    let outline = |ui: &Ui, c: Pos2, selected: bool, hovered: bool| {
        if selected {
            ui.painter()
                .circle_stroke(c, 13.0, egui::Stroke::new(2.0_f32, ring));
        } else if hovered {
            ui.painter()
                .circle_stroke(c, 13.0, egui::Stroke::new(1.0_f32, muted));
        }
    };

    // 自定义：彩虹圈，中间是当前自定义色
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), egui::Sense::click());
    outline(
        ui,
        rect.center(),
        app.accent == theme::Accent::Custom,
        resp.hovered(),
    );
    color_wheel::rainbow_swatch(ui, rect.center(), 11.0, theme::custom_color());
    let resp = resp.on_hover_text(t("自定义颜色…", "Custom color…"));
    let popup_id = ui.make_persistent_id("accent_wheel");
    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup_id));
    }
    egui::popup_below_widget(
        ui,
        popup_id,
        &resp,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| custom_picker(app, ui),
    );
    ui.add_space(4.0);

    for a in theme::Accent::ALL.iter().rev() {
        let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), egui::Sense::click());
        let selected = app.accent == *a;
        outline(ui, rect.center(), selected, resp.hovered());
        ui.painter()
            .circle_filled(rect.center(), 9.5, a.swatch(dark));
        if resp.on_hover_text(a.name()).clicked() && !selected {
            app.set_accent(*a);
        }
    }
}

/// 色环弹窗的内容：色环 + 预览 + 十六进制输入。拖动时即时预览，松手才写配置。
fn custom_picker(app: &mut App, ui: &mut Ui) {
    ui.set_width(212.0);
    let id = ui.make_persistent_id("accent_wheel_hsv");
    // HSV 单独存一份：纯黑 / 纯灰时色相无从推回，只存 RGB 的话色相点会跳回 0
    let mut hsv = ui
        .ctx()
        .data(|d| d.get_temp::<egui::ecolor::HsvaGamma>(id))
        .unwrap_or_else(|| theme::custom_color().into());
    ui.vertical_centered(|ui| {
        let resp = color_wheel::color_wheel(ui, &mut hsv);
        if resp.changed() {
            app.set_custom_accent(hsv.into(), false);
        }
        if resp.drag_stopped() || resp.clicked() {
            app.set_custom_accent(hsv.into(), true);
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(id, hsv));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let current: Color32 = hsv.into();
        let (sw, _) = ui.allocate_exact_size(vec2(28.0, 28.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(sw, egui::CornerRadius::same(theme::WIDGET_RADIUS), current);
        // 输入框在编辑时保留用户正在打的字；失焦时显示当前颜色
        let hex_id = ui.make_persistent_id("accent_hex");
        let focused = ui.memory(|m| m.has_focus(hex_id));
        let mut hex = if focused {
            ui.ctx()
                .data(|d| d.get_temp::<String>(hex_id))
                .unwrap_or_else(|| theme::to_hex(current))
        } else {
            theme::to_hex(current)
        };
        let resp = theme::text_edit(
            ui,
            ui.available_width(),
            egui::TextEdit::singleline(&mut hex)
                .id(hex_id)
                .font(egui::TextStyle::Monospace)
                .char_limit(7),
        );
        if resp.changed()
            && let Some(c) = theme::from_hex(&hex)
        {
            let new: egui::ecolor::HsvaGamma = c.into();
            ui.ctx().data_mut(|d| d.insert_temp(id, new));
            app.set_custom_accent(c, true);
        }
        ui.ctx().data_mut(|d| d.insert_temp(hex_id, hex));
    });
}

/// 捐赠弹窗开关的记忆键。
fn donate_open_id() -> egui::Id {
    egui::Id::new("donate_modal_open")
}

/// 「捐赠」按钮：点击后在窗口中央弹出收款码。
fn donate_button(ui: &mut Ui) {
    let resp = ui
        .add(egui::Button::new(t("捐赠", "Donate")).min_size(vec2(88.0, theme::CONTROL_H)))
        .on_hover_text(t(
            "在窗口中央显示支付宝与微信收款码",
            "Show Alipay and WeChat donation QR codes centered on the window",
        ));
    if resp.clicked() {
        ui.ctx().data_mut(|d| d.insert_temp(donate_open_id(), true));
    }
}

/// 中央的捐赠弹窗：没有标题栏，两张码并排，点任意处（遮罩或码本身）或按
/// Esc 关闭。图片编译进程序，用户不必带着 Donate 目录。
fn donate_modal(ctx: &egui::Context) {
    if !ctx
        .data(|d| d.get_temp::<bool>(donate_open_id()))
        .unwrap_or(false)
    {
        return;
    }
    let v = ctx.style().visuals.clone();
    let surface = if v.dark_mode {
        Color32::from_rgba_unmultiplied(37, 43, 46, 244)
    } else {
        Color32::from_rgba_unmultiplied(247, 251, 253, 244)
    };
    let resp = egui::Modal::new(egui::Id::new("donate_modal"))
        .backdrop_color(Color32::from_black_alpha(118))
        .frame(
            egui::Frame::new()
                .fill(surface)
                .stroke(egui::Stroke::new(1.0_f32, theme::border(&v)))
                .corner_radius(egui::CornerRadius::same(10))
                .shadow(egui::Shadow {
                    offset: [0, 8],
                    blur: 28,
                    spread: 0,
                    color: Color32::from_black_alpha(80),
                })
                .inner_margin(egui::Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                donate_qr(
                    ui,
                    "alipay",
                    include_bytes!("../../assets/Donate/alipay.jpg"),
                    t("支付宝", "Alipay"),
                );
                ui.add_space(12.0);
                donate_qr(
                    ui,
                    "weixin",
                    include_bytes!("../../assets/Donate/weixin.jpg"),
                    t("微信", "WeChat"),
                );
            });
            // 码里没有别的可点控件，整块弹窗点了都算关闭
            ui.interact(
                ui.min_rect(),
                ui.id().with("donate_click_close"),
                egui::Sense::click(),
            )
            .clicked()
        });
    if resp.should_close() || resp.inner {
        ctx.data_mut(|d| d.insert_temp(donate_open_id(), false));
    }
}

fn donate_qr(ui: &mut Ui, key: &str, jpg: &[u8], label: &str) {
    ui.vertical(|ui| {
        let Some(tex) = jpeg_texture(ui.ctx(), key, jpg) else {
            ui.label(t("二维码图片解码失败", "Could not decode the QR image"));
            return;
        };
        // 828×1124 原图按 240 宽等比缩；纹理只解码一次，绘制交给显卡。
        let size = vec2(240.0, 240.0 * 1124.0 / 828.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        ui.add_space(4.0);
        ui.label(RichText::new(label).strong());
    });
}

fn jpeg_texture(ctx: &egui::Context, key: &str, jpg: &[u8]) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(("donate_qr", key));
    if let Some(tex) = ctx.data_mut(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(tex);
    }
    let img = image::load_from_memory_with_format(jpg, image::ImageFormat::Jpeg)
        .ok()?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let color = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &img);
    let tex = ctx.load_texture(format!("donate_{key}"), color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

/// 开关（WinUI 的 ToggleSwitch，样式照 DTS-HD Encoder）：40×22 的胶囊轨道 + 圆形
/// 滑块。返回这一帧是否被点了。设置页「云母效果」、SUPes 页「分割」都用它。
///
/// | | 轨道 | 描边 | 滑块 |
/// |---|---|---|---|
/// | 关 | 一层中性的薄纱 | 次要字色 | 次要字色 |
/// | 开 | 强调色 | 强调色 | 深色主题下近黑、浅色主题下白 |
///
/// 关着时轨道是**半透明**的一层（深色 6% 白 / 浅色 3% 黑；开了云母时 8% 白 /
/// 6% 黑），而不是输入框那种实色的槽：叠在云母上也只是薄薄一层，不会是一块黑。
pub(crate) fn toggle(ui: &mut Ui, on: &mut bool, enabled: bool) -> bool {
    let size = vec2(40.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(
        size,
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let clicked = enabled && resp.clicked();
    if clicked {
        *on = !*on;
        resp.mark_changed();
    }
    let value = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, value, ""));
    let v = ui.visuals().clone();
    let dark = v.dark_mode;
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.15);
    let accent = theme::accent(dark);
    let muted = theme::muted(&v);
    let off_fill = {
        // 直接写预乘字节（理由见 `theme::mica_layers`）
        let a = |f: f32| (f * 255.0f32).round() as u8;
        match (dark, theme::mica_on()) {
            (true, false) => {
                Color32::from_rgba_premultiplied(a(0.063), a(0.063), a(0.063), a(0.063))
            }
            (true, true) => Color32::from_rgba_premultiplied(a(0.08), a(0.08), a(0.08), a(0.08)),
            (false, false) => Color32::from_rgba_premultiplied(0, 0, 0, a(0.031)),
            (false, true) => Color32::from_rgba_premultiplied(0, 0, 0, a(0.06)),
        }
    };
    let track = lerp_color(off_fill, accent, t);
    let stroke = lerp_color(muted, accent, t);
    let alpha = if enabled { 1.0 } else { 0.4 };
    ui.painter().rect(
        rect,
        egui::CornerRadius::same((size.y / 2.0) as u8),
        track.gamma_multiply(alpha),
        egui::Stroke::new(1.0_f32, stroke.gamma_multiply(alpha)),
        egui::StrokeKind::Inside,
    );
    let on_knob = if dark {
        Color32::from_rgb(28, 28, 28)
    } else {
        Color32::WHITE
    };
    let knob = lerp_color(muted, on_knob, t);
    // 悬停时滑块略大一点（WinUI 的反馈），按下时略小
    let target_r = if resp.is_pointer_button_down_on() && enabled {
        5.5
    } else if resp.hovered() && enabled {
        6.5
    } else {
        6.0
    };
    let r = ui
        .ctx()
        .animate_value_with_time(resp.id.with("knob"), target_r, 0.1);
    let x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), t);
    ui.painter()
        .circle_filled(Pos2::new(x, rect.center().y), r, knob.gamma_multiply(alpha));
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    clicked
}

/// `value` 落在档位条上的位置（0..1）：档位之间等距，档位之间的值按线性插值——
/// Ctrl +/- 调出来的不在档位上的缩放，拇指也停在两档之间的对应处。
fn step_fraction(steps: &[f32], value: f32) -> f32 {
    let n = steps.len();
    if n < 2 {
        return 0.0;
    }
    if value <= steps[0] {
        return 0.0;
    }
    for i in 0..n - 1 {
        let (a, b) = (steps[i], steps[i + 1]);
        if value <= b {
            return (i as f32 + (value - a) / (b - a)) / (n - 1) as f32;
        }
    }
    1.0
}

/// WinUI 3 样式的**档位滑块**：4 点高的细轨道，拇指左边填强调色、右边中性色，
/// 每个档位下面一道刻度；拇指是带描边的圆，中间一颗强调色圆点，悬停变大、按下变小。
///
/// **按住期间只移动拇指**（写进 `draft`），**松手才返回要提交的值**。这是有意的：
/// 这个滑块调的是界面缩放，一提交整个界面就按新比例重排，滑块本身也跟着挪位——
/// 要是按下就生效，指针底下的档位立刻变了，又触发下一次缩放，界面就会来回乱跳。
fn step_slider(
    ui: &mut Ui,
    current: f32,
    draft: &mut Option<f32>,
    steps: &[f32],
    width: f32,
) -> Option<f32> {
    const THUMB_R: f32 = 10.0;
    let (rect, resp) = ui.allocate_exact_size(
        vec2(width, theme::CONTROL_H + 8.0),
        egui::Sense::click_and_drag(),
    );
    let track = egui::Rect::from_min_max(
        egui::pos2(rect.left() + THUMB_R, rect.center().y - 4.0),
        egui::pos2(rect.right() - THUMB_R, rect.center().y),
    );
    let n = steps.len();

    // 按住：拇指吸附到最近的档位（只是预览）
    if resp.is_pointer_button_down_on()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let f = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        let idx = (f * (n - 1) as f32).round() as usize;
        *draft = Some(steps[idx.min(n - 1)]);
    }
    // 松手（点一下或拖完）：提交
    let mut commit = None;
    if resp.drag_stopped() || resp.clicked() {
        commit = draft.take();
    }

    let shown = draft.unwrap_or(current);
    let v = ui.visuals().clone();
    let accent = theme::accent(v.dark_mode);
    // 拇指位置平滑地滑到档位上，而不是一格一格地跳
    let f =
        ui.ctx()
            .animate_value_with_time(resp.id.with("pos"), step_fraction(steps, shown), 0.08);
    let x = track.left() + f * track.width();

    // 刻度
    let tick = theme::muted(&v).gamma_multiply(0.6);
    for i in 0..n {
        let tx = track.left() + track.width() * i as f32 / (n - 1) as f32;
        ui.painter().line_segment(
            [
                egui::pos2(tx, track.bottom() + 6.0),
                egui::pos2(tx, track.bottom() + 10.0),
            ],
            egui::Stroke::new(1.0_f32, tick),
        );
    }
    // 轨道：左段强调色、右段中性色（WinUI 的 ControlStrongFill：深色 54% 白、浅色 45% 黑）
    let rest = if v.dark_mode {
        Color32::from_rgba_premultiplied(138, 138, 138, 138)
    } else {
        Color32::from_rgba_premultiplied(0, 0, 0, 114)
    };
    let r = egui::CornerRadius::same(2);
    ui.painter().rect_filled(
        egui::Rect::from_min_max(egui::pos2(x, track.top()), track.max),
        r,
        rest,
    );
    ui.painter().rect_filled(
        egui::Rect::from_min_max(track.min, egui::pos2(x, track.bottom())),
        r,
        accent,
    );
    // 拇指
    let c = egui::pos2(x, track.center().y);
    let (outer, ring) = if v.dark_mode {
        (
            Color32::from_rgb(0x45, 0x45, 0x45),
            Color32::from_rgba_premultiplied(24, 24, 24, 24),
        )
    } else {
        (
            Color32::WHITE,
            Color32::from_rgba_premultiplied(0, 0, 0, 30),
        )
    };
    ui.painter()
        .circle_filled(c + vec2(0.0, 1.0), THUMB_R, Color32::from_black_alpha(30));
    ui.painter()
        .circle(c, THUMB_R, outer, egui::Stroke::new(1.0_f32, ring));
    let target = if resp.is_pointer_button_down_on() {
        5.0
    } else if resp.hovered() {
        7.5
    } else {
        6.0
    };
    let dot = ui
        .ctx()
        .animate_value_with_time(resp.id.with("dot"), target, 0.1);
    ui.painter().circle_filled(c, dot, accent);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    commit
}

fn zoom_choice(app: &mut App, ui: &mut Ui) {
    let live = ui.ctx().zoom_factor();
    // 右到左排：重置键、百分比、滑块
    let is_default = (live - 1.0).abs() < 1e-3;
    if ui
        .add_enabled(
            !is_default,
            egui::Button::new(t("重置", "Reset")).min_size(vec2(0.0, theme::CONTROL_H)),
        )
        .on_hover_text(t("恢复 100%", "Back to 100%"))
        .clicked()
    {
        app.zoom_draft = None;
        app.set_zoom(ui.ctx(), 1.0);
    }
    // 按住滑块时显示将要生效的那一档
    let shown = app.zoom_draft.unwrap_or(live);
    ui.add_sized(
        vec2(46.0, theme::CONTROL_H),
        egui::Label::new(
            RichText::new(format!("{:.0}%", shown * 100.0))
                .strong()
                .color(theme::text_strong(ui.visuals())),
        ),
    );
    if let Some(z) = step_slider(ui, live, &mut app.zoom_draft, &ZOOM_STEPS, 220.0) {
        app.set_zoom(ui.ctx(), z);
    }
}

#[cfg(test)]
mod slider_tests {
    use super::*;

    #[test]
    fn test_step_fraction() {
        let s = [0.75, 1.0, 1.5, 2.0];
        assert_eq!(step_fraction(&s, 0.75), 0.0);
        assert_eq!(step_fraction(&s, 2.0), 1.0);
        assert!((step_fraction(&s, 1.0) - 1.0 / 3.0).abs() < 1e-5);
        // 两档之间按线性插值
        assert!((step_fraction(&s, 1.25) - 0.5).abs() < 1e-5);
        // 超出范围的钉在两端
        assert_eq!(step_fraction(&s, 0.5), 0.0);
        assert_eq!(step_fraction(&s, 3.0), 1.0);
    }
}
