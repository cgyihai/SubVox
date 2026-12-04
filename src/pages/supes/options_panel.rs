// SPDX-License-Identifier: GPL-3.0-or-later
//! 编码选项：**一行**放下全部参数；「输出」一个下拉管三种输入的产出。
//!
//! 控件与 CLI 参数一一对应，映射规则集中在
//! [`subvox::supes::model::options::Options::to_args`]，本文件只负责画。
//!
//! 本面板占一个独立的固定高度面板（见 [`crate::app`] 的布局），不与文件列表
//! 抢空间——早先两者同在 CentralPanel 里，窗口一小参数就被挤没了。
//!
//! 五行：标题、参数、SDR↔HDR、目录、命令。SDR↔HDR 单独一行：它是一件事
//! （换颜色）的两个参数，挤进参数行会让那一行排不下最小窗口宽度。目录与命令是从别处挪来的——目录原在
//! 底栏（那里该只留"跑到哪了"和"跑 / 停"），命令原本藏在一个按钮的 hover 里
//! （要把鼠标停上去才看得见，一移开就没）。
//!
//! 编码器**不在界面上选**：固定用本程序同目录下的 CLI，路径与版本号只在启动时
//! 往日志里报一次。那是看一眼就够的信息，常驻界面只是一行永远不变的字；找不到
//! 时「开始编码」会禁用并说明原因。
//!
//! 标签一律用两个字：横向空间要留给"附加参数"输入框，说明文字放 hover。

use super::{App, SplitRecognized};
use crate::ui::theme;
use subvox::i18n::t;
use subvox::supes::model::options::{ColorMatrix, LogLevel, Output, TONE_WHITES, ToneMode};
use subvox::supes::runner::process;
use subvox::tr;

/// 下拉框宽度：**一律等宽，且是死宽度**（「输出」除外，见 [`W_OUTPUT`]）。
///
/// 取 118：几组「标签 + 下拉」要在最小窗口宽度（1040）里排成一行，每组约占
/// `宽度 + 44`。
///
/// 早先按各自最长的选项文字分别定死（104 / 116 / 84 / 76 / 76），一行看过去五个
/// 框长短不一。统一之后还有第二个问题：`ComboBox::width()` 在 egui 里只是**最小**
/// 宽度，按钮实际宽度是 `文字宽.at_least(最小宽)`——**选一项就换一个宽度**，一行
/// 五个框跟着左右横跳。所以还要把它关进定宽的子 Ui 并允许截断，见 [`combo`]。
const W_COMBO: f32 = 118.0;

/// 「输出」下拉宽一些：它一个管三种输入，选项文字最长（「转封装 → PES/MUI」）。
/// 早先的「SUP」下拉并进来之后这一行少了一组，腾出的宽度正好给它。
const W_OUTPUT: f32 = 150.0;

/// 行尾按钮统一宽度（「浏览…」「复制」）。两个按钮分处两行的行尾，
/// 宽度不一样的话右边缘就对不齐。
const W_BTN: f32 = 72.0;

/// 线程数的可选档位。`0` = 自动（按 CPU 核心数）。
///
/// 这里**不用 `DragValue`**：那个控件单击会就地变成输入框，而框里显示的是
/// 「自动」「关」这类文字，回车又解析不回数字——用户看到的就是"点一下选项
/// 变成了一段改不动的文字"。同排其余三项都是下拉框，这两项跟着统一，
/// 点击行为也就一致了。
const THREADS: [u32; 12] = [0, 1, 2, 3, 4, 6, 8, 10, 12, 16, 24, 32];

/// 重绘周期档位（秒）。`0` = 关闭。说明见控件的 hover。
const REDRAW: [f32; 8] = [0.0, 3.0, 5.0, 8.0, 10.0, 15.0, 20.0, 30.0];

fn threads_label(n: u32) -> String {
    if n == 0 {
        t("自动", "Auto").to_string()
    } else {
        format!("{n}")
    }
}

fn redraw_label(v: f32) -> String {
    if v <= 0.0 {
        t("关", "Off").to_string()
    } else {
        format!("{v:.0}s")
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    // 分割来源先识别好：「输出」的可选项要看分割开没开
    app.refresh_split();
    theme::card(ui).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        theme::card_title(ui, t("编码选项", "Encoding options"));
        ui.add_space(6.0);
        row(app, ui);
        ui.add_space(4.0);
        tone_row(app, ui);
        ui.add_space(4.0);
        split_row(app, ui);
        ui.add_space(4.0);
        output_row(app, ui);
        ui.add_space(4.0);
        command_row(app, ui);
    });
}

/// 参数一行：矩阵 / 输出 / 日志 / 线程 / 重绘。
///
/// **左对齐横排**，每个下拉都是死宽度（见 [`W_COMBO`] 与 [`combo`]）。
///
/// 试过 `ui.columns(5)` 五等分：五个下拉的左右边界确实对齐了，但窗口一宽，每格
/// 里的「标签 + 下拉」之间就被撑出一大段空白，五组东西散在一行上反而不成组。
/// 定宽 + 左对齐既保住了对齐，又让五组挨在一起。
///
/// 「附加参数」不在这里：它已经并进命令框（见 [`command_row`]）。
fn row(app: &mut App, ui: &mut egui::Ui) {
    ui.add_enabled_ui(!app.is_running(), |ui| {
        ui.horizontal(|ui| {
            let hint = t(
                "Y'CbCr 色彩矩阵（-b）。字幕文件本身不记录矩阵，只需与碟机解读时一致；\n\
                 白、灰、黑在各矩阵下完全相同，只影响彩色字幕。\n\
                 自动：BDN XML 带 colorSpace 标注时优先采纳；否则标清 601、高清 709，\n\
                 HDR 字幕（按正文白的亮度判断——UHD 碟的字幕也是 1080 行）与 2160p 用 2020。\n\
                 做 SDR↔HDR 时它指 SDR 一侧",
                "Y'CbCr color matrix (-b). Subtitle files do not record a matrix; it only has to match how the player decodes.\nWhite, gray and black are identical under every matrix; only colored subtitles are affected.\nAuto: a colorSpace annotation in the BDN XML wins first; otherwise SD 601, HD 709, and HDR\nsubtitles (judged by the body-text white — UHD disc subtitles are 1080 lines too) and 2160p use 2020.\nWith SDR↔HDR it refers to the SDR side",
            );
            ui.label(t("矩阵", "Matrix")).on_hover_text(hint);
            combo(ui, "matrix", hint, app.opts.matrix.label(), |ui| {
                for m in ColorMatrix::ALL {
                    ui.selectable_value(&mut app.opts.matrix, m, m.label());
                }
            });

            // 「输出」一个下拉管三种输入（见 model::options::Output）：只放开对列表里
            // 每个文件都成立的项，灰掉的项悬停说明原因
            app.sync_output();
            let kinds = app.queue_kinds();
            let tone = app.opts.tone != ToneMode::Off;
            let split = app.opts.split.active();
            let hint = t(
                "产出什么，列表里的所有文件共用：\n\
                 · SUP+PES/MUI / 仅 SUP / 仅 PES/MUI：编码。.xml 是编码；.sup / .pes 是渲染回\n\
                 \u{3000}像素重新编码（能修好源的合规问题，慢）。仅 SUP 走宽松时序（适合 MKV），\n\
                 \u{3000}含 PES 的走 Scenarist 严格时序\n\
                 · 转封装 → SUP / PES/MUI：.sup / .pes 的段原样换容器，一个字节不动，最快\n\
                 · BDN+XML：.sup / .pes 渲染回素材；.xml 只在做 SDR↔HDR 时另存换过颜色的素材\n\
                 只有对列表里所有文件都成立的项可选；没亲手选过时按文件种类自动选",
                "What to produce, shared by every file in the list:\n· SUP+PES/MUI / SUP only / PES/MUI only: encode. .xml is encoded; .sup / .pes are rendered back to\n\u{3000}pixels and re-encoded (fixes compliance issues of the source, slow). SUP only uses relaxed timing (for MKV),\n\u{3000}anything with PES uses strict Scenarist timing\n· Remux → SUP / PES/MUI: .sup / .pes segments are moved to the other container byte for byte, fastest\n· BDN+XML: .sup / .pes are rendered back to source material; .xml only when saving recolored material for SDR↔HDR\nOnly options valid for every file in the list are selectable; until you pick one it follows the file types",
            );
            ui.label(t("输出", "Output")).on_hover_text(hint);
            let current = app.opts.output;
            combo_w(ui, "output", hint, W_OUTPUT, current.label(), |ui| {
                for (i, o) in Output::ALL.into_iter().enumerate() {
                    // 三组：编码 / 转封装 / 导出素材
                    if i == 3 || i == 5 {
                        ui.separator();
                    }
                    let why = kinds
                        .iter()
                        .find_map(|&k| o.check(k, tone, split).err().map(|e| (k, e)));
                    let item = ui.add_enabled(
                        why.is_none(),
                        egui::SelectableLabel::new(current == o, o.label()),
                    );
                    match why {
                        Some((k, e)) => {
                            item.on_disabled_hover_text(tr!(
                                "列表里有 {}：{e}",
                                "The list contains {}: {e}",
                                k.label()
                            ));
                        }
                        None => {
                            if item.clicked() {
                                app.opts.output = o;
                                app.output_touched = true;
                            }
                        }
                    }
                }
            });

            let hint = t(
                "详细 = -v（DEBUG），静默 = -q（仅警告及以上）",
                "Verbose = -v (DEBUG), Quiet = -q (warnings and above only)",
            );
            ui.label(t("日志", "Log")).on_hover_text(hint);
            combo(ui, "loglevel", hint, app.opts.log_level.label(), |ui| {
                for l in LogLevel::ALL {
                    ui.selectable_value(&mut app.opts.log_level, l, l.label());
                }
            });

            let hint = t(
                "-t：自动 = 按 CPU 核心数。Epoch 之间相互独立，可并行编码。",
                "-t: Auto = number of CPU cores. Epochs are independent and can be encoded in parallel.",
            );
            ui.label(t("线程", "Threads")).on_hover_text(hint);
            combo(ui, "threads", hint, threads_label(app.opts.threads), |ui| {
                // 当前值不在档位里（比如从配置里读回来的）也要能显示出来
                if !THREADS.contains(&app.opts.threads) {
                    let cur = app.opts.threads;
                    ui.selectable_value(&mut app.opts.threads, cur, threads_label(cur));
                }
                for n in THREADS {
                    ui.selectable_value(&mut app.opts.threads, n, threads_label(n));
                }
            });

            let hint = t(
                "--redraw-period：长事件按此周期强制重发位图，改善从中途跳转/拖动后的\n\
                 字幕恢复速度。0 = 关闭，建议 5–10 秒。代价是每个重绘点多传一次完整位图。",
                "--redraw-period: long events resend their bitmap at this interval, so subtitles recover faster after\nseeking. 0 = off, 5–10 s recommended. Costs one full bitmap per redraw point.",
            );
            ui.label(t("重绘", "Redraw")).on_hover_text(hint);
            combo(ui, "redraw", hint, redraw_label(app.opts.redraw_period), |ui| {
                if !REDRAW
                    .iter()
                    .any(|v| (*v - app.opts.redraw_period).abs() < 1e-3)
                {
                    let cur = app.opts.redraw_period;
                    ui.selectable_value(&mut app.opts.redraw_period, cur, redraw_label(cur));
                }
                for v in REDRAW {
                    ui.selectable_value(&mut app.opts.redraw_period, v, redraw_label(v));
                }
            });
        });
    });
}

fn white_label(nits: u32, tone: ToneMode) -> String {
    match (nits, tone) {
        (0, ToneMode::HdrToSdr) => t("自动（测正文白）", "Auto (measured)").to_string(),
        (0, _) => t("100 尼特（默认）", "100 nits (default)").to_string(),
        (n, _) => tr!("{n} 尼特", "{n} nits"),
    }
}

/// SDR↔HDR 一行：方向 + 白点，行尾一句随选项变化的说明。
///
/// 白点指**字幕正文的白在 HDR 里的尼特数**，两个方向同一个意思：HDR→SDR 时
/// 它对到 SDR 的满幅白（默认从字幕本身测出），SDR→HDR 时 SDR 字幕的正文白
/// 落到这个亮度（默认 100）。
fn tone_row(app: &mut App, ui: &mut egui::Ui) {
    ui.add_enabled_ui(!app.is_running(), |ui| {
        ui.horizontal(|ui| {
            let hint = t(
                "SDR ↔ HDR 字幕互转（--tone），对 .xml / .sup / .pes 都起作用。\n\
                 8 bit 位图本身没有 SDR / HDR 之分，区别在信号怎么被解读：\n\
                 HDR 字幕是 PQ + BT.2020，同一个白在码值上偏灰；SDR 是 γ2.4 + BT.709。\n\
                 按标准公式逐项换算，SUP / PES 只换调色板，BDN+XML 逐像素换 PNG。",
                "SDR ↔ HDR subtitle conversion (--tone), works for .xml / .sup / .pes.\nAn 8-bit bitmap is neither SDR nor HDR; the difference is how the signal is interpreted:\nHDR subtitles are PQ + BT.2020, where the same white is a grayer code value; SDR is γ2.4 + BT.709.\nConverted by the standard formulas: SUP / PES only swap palettes, BDN+XML converts PNGs pixel by pixel.",
            );
            ui.label(t("转换", "Tone")).on_hover_text(hint);
            combo(ui, "tone", hint, app.opts.tone.label(), |ui| {
                for t in ToneMode::ALL {
                    ui.selectable_value(&mut app.opts.tone, t, t.label());
                }
            });
            let on = app.opts.tone != ToneMode::Off;
            ui.add_enabled_ui(on, |ui| {
                let hint = t(
                    "字幕正文的白在 HDR 里是多少尼特（--hdr-white），与 SDR 的满幅白互相对应。\n\
                     HDR→SDR 默认自动：从字幕本身按屏幕面积测出正文白。\n\
                     SDR→HDR 默认 100 尼特。实测商业 UHD 碟 82–476 尼特，多数 100–140；\n\
                     ITU BT.2408 推荐 203。",
                    "How many nits the subtitle body white is in HDR (--hdr-white); it maps to SDR full white.\nHDR→SDR defaults to auto: measured from the subtitles by screen area.\nSDR→HDR defaults to 100 nits. Commercial UHD discs measure 82–476 nits, mostly 100–140;\nITU BT.2408 recommends 203.",
                );
                ui.label(t("白点", "White")).on_hover_text(hint);
                let tone = app.opts.tone;
                combo(ui, "tone_white", hint,
                    white_label(app.opts.tone_white, tone),
                    |ui| {
                        for n in TONE_WHITES {
                            ui.selectable_value(&mut app.opts.tone_white, n, white_label(n, tone));
                        }
                    },
                );
            });
            let hint = match app.opts.tone {
                ToneMode::Off => t("不改颜色", "Colors unchanged"),
                ToneMode::SdrToHdr => t(
                    "SDR 字幕的正文白放到上面的亮度，颜色按 BT.709 → BT.2020、γ2.4 → PQ 换算",
                    "SDR body white goes to the brightness above; colors converted BT.709 → BT.2020, γ2.4 → PQ",
                ),
                ToneMode::HdrToSdr => t(
                    "正文白对到 SDR 的白；BT.709 装不下的颜色保住色相与饱和度，只让出亮度",
                    "Body white maps to SDR white; colors outside BT.709 keep hue and saturation, giving up only brightness",
                ),
            };
            ui.label(egui::RichText::new(hint).weak());
        });
    });
}

/// 肉酱盘分割一行：开关 + 播放列表 + 来源（MPLS / 原盘 / m2ts）+ 两个选择按钮。
///
/// **始终只有这一行**：识别结果不另起一行，而是放进来源框（及框右侧 ✔ / ✘ 标记）的
/// 悬浮提示里——早先开关一开下面多出一行，整块面板跟着往上挤。开关关着时，它右边的
/// 控件一律禁用；播放列表下拉位置固定，只在原盘目录认出多个版本时可选。
///
/// 识别在选好来源的当下就做（几十毫秒），用户点「开始编码」之前就能看到认出的是
/// 哪个播放列表、几段、什么帧率——认错了当场改，不必等编码跑完才发现。
fn split_row(app: &mut App, ui: &mut egui::Ui) {
    ui.add_enabled_ui(!app.is_running(), |ui| {
        ui.horizontal(|ui| {
            let hint = t(
                "肉酱盘按片段分割（--split）：整片字幕按原盘播放列表切成每个 m2ts 片段各一份，\n\
                 逐段编码成合规的流，按片段命名（00023.pes + 00023.pes.mui），可直接导入\n\
                 Scenarist 对应的片段。时间严格取自 MPLS / CLPI，顺序严格按播放列表。\n\
                 打开开关后选来源：.mpls；原盘目录（自动认正片、排除诱饵播放列表）；\n\
                 或若干 .m2ts / .clpi。也可以直接把 MPLS / 原盘目录拖进窗口（会自动打开）。\n\
                 识别结果看来源框的悬浮提示",
                "Split by clip (--split): cut a whole-film subtitle into one stream per m2ts clip of the\n\
                 disc playlist, each encoded compliantly and named after its clip (00023.pes +\n\
                 00023.pes.mui), ready for the matching clip in Scenarist. Timing comes strictly from\n\
                 MPLS / CLPI, order strictly from the playlist.\n\
                 Turn the switch on, then pick a source: an .mpls; the disc folder (main feature\n\
                 detected, decoy playlists skipped); or some .m2ts / .clpi. Dropping an MPLS / disc\n\
                 folder onto the window turns it on. Hover the source box to see what was recognised",
            );
            ui.label(t("分割", "Split")).on_hover_text(hint);
            let mut on = app.opts.split.enabled;
            if crate::ui::settings::toggle(ui, &mut on, true) {
                app.opts.split.enabled = on;
            }
            let seen = app.split_seen.clone();
            let recognized = seen.as_ref().and_then(|s| s.as_ref().ok());
            let tip = split_tip(on, seen.as_ref(), &app.opts.split.clips);
            ui.add_enabled_ui(on, |ui| {
                ui.add_space(4.0);
                // 播放列表：位置固定，不随识别结果出现或消失
                let choosable = recognized.filter(|r| r.candidates.len() > 1);
                let text = match recognized.and_then(|r| r.playlist.as_ref()) {
                    Some(p) => format!("{p}.mpls"),
                    None => t("播放列表", "Playlist").to_string(),
                };
                ui.add_enabled_ui(choosable.is_some(), |ui| {
                    combo_w(ui, "split_playlist", hint, W_OUTPUT, text, |ui| {
                        let Some(r) = choosable else { return };
                        for (name, desc) in &r.candidates {
                            let current = r.playlist.as_ref() == Some(name);
                            if ui.selectable_label(current, desc).clicked() {
                                app.opts.split.playlist = Some(name.clone());
                            }
                        }
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::sized(ui, W_BTN, egui::Button::new(t("原盘…", "Disc…")))
                        .on_hover_text(t("选原盘目录（含 BDMV 的那一层或 BDMV 本身）：自动认正片", "Pick the disc folder (the one containing BDMV, or BDMV itself): the main feature is detected"))
                        .clicked()
                    {
                        app.pick_split_disc();
                    }
                    if theme::sized(ui, W_BTN, egui::Button::new("MPLS…"))
                        .on_hover_text(t("选一个 .mpls（就用它），或若干 .m2ts / .clpi", "Pick one .mpls (used as is), or some .m2ts / .clpi files"))
                        .clicked()
                    {
                        app.pick_split_files();
                    }
                    ui.add_space(2.0);
                    // 识别状态标记：定宽一格，有没有识别结果都占着，不挤动左边的框
                    let (rect, mark) = ui.allocate_exact_size(
                        egui::vec2(18.0, theme::CONTROL_H),
                        egui::Sense::hover(),
                    );
                    let (glyph, color) = match &seen {
                        Some(Ok(_)) if on => ("✔", theme::OK_COLOR),
                        Some(Err(_)) if on => ("✘", ui.visuals().error_fg_color),
                        _ => ("", egui::Color32::TRANSPARENT),
                    };
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        glyph,
                        egui::FontId::proportional(14.0),
                        color,
                    );
                    mark.on_hover_text(&tip);
                    let sources = &app.opts.split.sources;
                    let multi = sources.len() > 1;
                    let mut text = match sources.as_slice() {
                        [] => String::new(),
                        [one] => one.display().to_string(),
                        many => tr!("{} 个片段：{} …", "{} clips: {} …", many.len(), many[0].display()),
                    };
                    let resp = ui
                        .add_enabled_ui(!multi, |ui| {
                            theme::text_edit(
                                ui,
                                (ui.available_width() - 4.0).max(160.0),
                                egui::TextEdit::singleline(&mut text).hint_text(t("选择或拖入 MPLS / 原盘目录 / m2ts", "Pick or drop an MPLS / disc folder / m2ts")),
                            )
                        })
                        .inner;
                    let resp = resp.on_hover_text(&tip).on_disabled_hover_text(&tip);
                    if resp.changed() {
                        let p = text.trim();
                        app.opts.split.sources = if p.is_empty() {
                            Vec::new()
                        } else {
                            vec![std::path::PathBuf::from(p)]
                        };
                        app.opts.split.playlist = None;
                    }
                });
            });
        });
    });
}

/// 来源框的悬浮提示：没开 / 没选 / 认不出 / 认出了什么。
fn split_tip(on: bool, seen: Option<&Result<SplitRecognized, String>>, clips: &[String]) -> String {
    if !on {
        return t(
            "打开左边的开关后才能选择来源",
            "Turn the switch on the left on to pick a source",
        )
        .to_string();
    }
    match seen {
        None => t(
            "选择或拖入 MPLS / 原盘目录 / m2ts 后在这里显示识别结果",
            "The recognised playlist shows here once you pick or drop an MPLS / disc folder / m2ts",
        )
        .to_string(),
        Some(Err(e)) => tr!("无法识别：{e}", "Cannot recognise: {e}"),
        Some(Ok(r)) => {
            let order = clips.join(" ");
            tr!(
                "✔ {}\n片段顺序：{order}\n输出：<目录>/<字幕名>/<片段>.pes + .pes.mui（及 .sup）",
                "✔ {}\nClip order: {order}\nOutput: <folder>/<subtitle name>/<clip>.pes + .pes.mui (and .sup)",
                r.summary
            )
        }
    }
}

/// 一个**宽度固定**的下拉框。
///
/// `ComboBox::width()` 只是最小宽度，egui 会按当前选中项的文字把按钮撑开
/// （`actual_width = 文字宽.at_least(最小宽)`）。所以这里把它关进一个定宽的子
/// Ui——`available_width` 被钉死，再配合 `Truncate`，超长的选项文字就截断而不是
/// 把框顶宽。宽度于是只由 [`W_COMBO`] 决定，跟选了什么无关。
fn combo(
    ui: &mut egui::Ui,
    id: &str,
    hint: &str,
    text: impl Into<egui::WidgetText>,
    body: impl FnOnce(&mut egui::Ui),
) {
    combo_w(ui, id, hint, W_COMBO, text, body);
}

fn combo_w(
    ui: &mut egui::Ui,
    id: &str,
    hint: &str,
    width: f32,
    text: impl Into<egui::WidgetText>,
    body: impl FnOnce(&mut egui::Ui),
) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, theme::CONTROL_H),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_max_width(width);
            egui::ComboBox::from_id_salt(id)
                .width(width)
                .wrap_mode(egui::TextWrapMode::Truncate)
                .selected_text(text)
                .show_ui(ui, body)
                .response
                // 与左边标签同一段说明：鼠标停在下拉框上也能看到这一项是干什么的
                .on_hover_text(hint);
        },
    );
}

/// 输出目录一行：路径框 + 浏览 + 打开 + 复制命令。
///
/// 从底栏挪过来的——它是**跑之前要设的东西**，和矩阵、线程同一类；底栏只留
/// "现在跑到哪了"和"跑 / 停"。
fn output_row(app: &mut App, ui: &mut egui::Ui) {
    let busy = app.is_running();
    ui.horizontal(|ui| {
        let hint = t(
            "产出文件写入这里，文件名沿用各自的输入名",
            "Outputs are written here, named after their inputs",
        );
        ui.label(t("目录", "Folder")).on_hover_text(hint);
        let mut text = app
            .out_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        // 按钮先靠右放，输入框再吃掉这一行剩下的宽度——这样「浏览…」与下一行的
        // 「复制」右边缘对齐，不随输入框内容长短漂移。
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if theme::sized(ui, W_BTN, egui::Button::new(t("浏览…", "Browse…"))).clicked()
                {
                    app.pick_out_dir();
                }
            });
            ui.add_space(6.0);
            let resp = ui
                .add_enabled_ui(!busy, |ui| {
                    theme::text_edit(
                        ui,
                        (ui.available_width() - 4.0).max(200.0),
                        egui::TextEdit::singleline(&mut text).hint_text(t(
                            "留空则写到各自源文件所在目录；双击此处可打开",
                            "Leave empty to write next to each source; double-click to open",
                        )),
                    )
                })
                .inner;
            if resp.changed() {
                app.out_dir = if text.trim().is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(text.trim()))
                };
            }
            // 「打开」按钮撤了——双击路径框即可打开那个目录。一个只在"目录已存在"
            // 时才亮的按钮，常驻一格不值，而双击路径去打开它本来就是常识。
            if resp.double_clicked()
                && let Some(d) = app.out_dir.as_ref().filter(|d| d.exists())
            {
                process::reveal(d);
            }
        });
    });
}

/// 将要执行的命令，独立成一行。
///
/// 它是"界面所见即命令行所得"的凭证：复制出去能在命令行原样复现。
///
/// 框子**可以编辑**，方便改一两处再复制到命令行去跑。改动只停留在这个框里：
/// 点「开始编码」执行的始终是上面那些参数现在的样子。把人手改过的一行反解析回
/// 控件，得先能分辨"用户改的"和"参数变了自动重写的"——两种都会让界面和实际执行
/// 的命令对不上，而这个框存在的全部意义就是让它们对得上。参数一变，框里的内容
/// 就重新生成。
///
/// 原先它是「命令」按钮的 hover 提示，要把鼠标停上去才看得见一眼就没；现在一直
/// 在那儿，也能划选、能改。
fn command_row(app: &mut App, ui: &mut egui::Ui) {
    // 基准 = 不含附加参数的那一条。参数或选中项一变就重新生成，并把当前的附加
    // 参数接回行尾；没变则原样保留，用户正在里面打字。
    let base = app.preview_base();
    if base != app.command_shown {
        app.command_shown = base.clone();
        app.command_edit = join_extra(&base, &app.opts.extra);
    }
    ui.horizontal(|ui| {
        let hint = t(
            "实际会执行的命令行，与「开始编码」同源",
            "The command line that will actually run, same source as Start encoding",
        );
        ui.label(t("命令", "Command")).on_hover_text(hint);
        // 按钮先放右边，输入框再吃掉这一行剩下的宽度
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let empty = app.command_edit.is_empty();
            ui.add_enabled_ui(!empty, |ui| {
                if theme::sized(ui, W_BTN, egui::Button::new(t("复制", "Copy"))).clicked() {
                    let text = app.command_edit.clone();
                    ui.ctx().copy_text(text);
                    app.log("INFO", t("命令已复制到剪贴板", "Command copied to clipboard"));
                }
            });
            ui.add_space(6.0);
            let resp = theme::text_edit(
                ui,
                (ui.available_width() - 4.0).max(200.0),
                egui::TextEdit::singleline(&mut app.command_edit)
                    .font(egui::TextStyle::Monospace)
                    .hint_text(t(
                        "先添加文件；要加参数就写在这一行的末尾",
                        "Add files first; append extra arguments at the end of this line",
                    )),
            )
            .on_hover_text(t(
                "在行尾追加的参数会真的用上（原「附加」框就是它）。\n                 前面那段由上面的选项生成，改了不作数——选项一变整行会重新生成。",
                "Arguments appended at the end of the line are really used (this replaces the old Extra box).\nThe part before is generated from the options above; edits there are ignored and regenerated when options change.",
            ));
            if resp.changed() {
                app.opts.extra = extra_of(&app.command_shown, &app.command_edit);
            }
        });
    });
}

/// 把附加参数接到基准命令后面。
fn join_extra(base: &str, extra: &str) -> String {
    let extra = extra.trim();
    if extra.is_empty() {
        base.to_string()
    } else {
        format!("{base} {extra}")
    }
}

/// 从命令框里反推附加参数：**基准之后多出来的那一截**。
///
/// 用户把前半段改花了（不再以基准开头）就返回原样的空——那半段本来就不作数，
/// 硬去解析只会把界面和实际执行的命令弄得对不上，而这个框存在的全部意义就是
/// 让它们对得上。
fn extra_of(base: &str, edited: &str) -> String {
    match edited.strip_prefix(base) {
        Some(rest) => rest.trim().to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在**最小窗口宽度**下按真实字体把整块选项面板排一遍：参数行六组
    /// 「标签 + 下拉」必须排得下，不能把面板撑宽、挤出窗口。
    ///
    /// 加了第 7 个控件、改了下拉宽度或标签文字，都靠这条兜底——肉眼截图容易漏看
    /// 最小宽度那一档。
    #[test]
    fn test_options_fit_minimum_window_width() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let [w, h] = crate::PAGE_SIZE;
        // 面板两侧各让出页面安全距离
        let w = w - (theme::PAGE_MARGIN + theme::PAGE_LEFT) as f32;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w, h),
            )),
            ..Default::default()
        };
        // SDR↔HDR 那一行的说明随选项变长，每种都量一遍
        // 分割开着、认出原盘（带播放列表下拉）时那一行最满，也量一遍
        let disc = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("crates/supes-core/testdata/bdmv");
        for (tone, split) in ToneMode::ALL
            .into_iter()
            .map(|t| (t, false))
            .chain([(ToneMode::HdrToSdr, true)])
        {
            let mut app = App::default();
            app.opts.tone = tone;
            app.opts.tone_white = 203;
            if split {
                app.set_split_sources(vec![disc.clone()]);
                assert!(
                    matches!(&app.split_seen, Some(Ok(r)) if r.candidates.len() > 1),
                    "测试原盘应当认出多个播放列表"
                );
            }
            let mut used = 0.0f32;
            let mut avail = 0.0f32;
            // 字体在第一帧才装载完，量第二帧
            for _ in 0..2 {
                let _ = ctx.run(input.clone(), |ctx| {
                    egui::TopBottomPanel::bottom("options").show(ctx, |ui| {
                        avail = ui.max_rect().width();
                        show(&mut app, ui);
                        used = ui.min_rect().width();
                    });
                });
            }
            assert!(
                used <= avail + 0.5,
                "{tone:?}：选项面板在 {w} 宽的窗口里需要 {used:.0}，只有 {avail:.0}——排不下"
            );
        }
    }

    /// 分割开关一开一关、来源认出来没认出来，面板高度都不变：识别结果只进悬浮提示，
    /// 不另起一行（早先开关一开多出一行，整块面板跟着往上挤）。
    #[test]
    fn test_split_toggle_keeps_panel_height() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 900.0),
            )),
            ..Default::default()
        };
        let height = |app: &mut App| {
            let mut h = 0.0f32;
            for _ in 0..2 {
                let _ = ctx.run(input.clone(), |ctx| {
                    egui::TopBottomPanel::bottom("options").show(ctx, |ui| {
                        show(app, ui);
                        h = ui.min_rect().height();
                    });
                });
            }
            h
        };
        let disc = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("crates/supes-core/testdata/bdmv");
        let mut app = App::default();
        let off = height(&mut app);
        app.opts.split.enabled = true;
        let on_empty = height(&mut app);
        app.set_split_sources(vec![disc]);
        let on_found = height(&mut app);
        app.opts.split.enabled = false;
        let off_again = height(&mut app);
        for (what, h) in [
            ("开关打开", on_empty),
            ("认出原盘", on_found),
            ("再关上", off_again),
        ] {
            assert!((h - off).abs() < 0.5, "{what}后面板高度 {h}，原来 {off}");
        }
    }

    /// 行尾多出来的那截就是附加参数，来回一趟不走样。
    #[test]
    fn test_extra_round_trips_through_the_command_box() {
        let base = "supes.exe -i a.xml -o a --progress json";
        for extra in ["", "--foo", "--foo 1 --bar", "  --spaced  "] {
            let line = join_extra(base, extra);
            assert_eq!(extra_of(base, &line), extra.trim(), "extra={extra:?}");
        }
    }

    /// 前半段被改花时不猜：返回空，界面与实际执行的命令不会互相说谎。
    #[test]
    fn test_mangled_prefix_yields_no_extra() {
        let base = "supes.exe -i a.xml -o a --progress json";
        assert_eq!(extra_of(base, "完全不一样的一行 --foo"), "");
    }
}
