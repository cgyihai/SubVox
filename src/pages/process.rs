// SPDX-License-Identifier: GPL-3.0-or-later
//! 统一字幕处理页。
//!
//! 这里只有一个导航页：ASS/SSA/SRT 与 BDN+XML/SUP/PES 都拖进同一个窗口。
//! 渲染与编码两套专门状态仍然分开保存（它们的时间线、输出与进度协议不同），
//! 但用户看到的是同一页顶部的类型切换。没有对应输入的一侧会被锁住；两种输入
//! 都存在时两侧都可用。这样不支持的参数不会敞开给人误配，支持的参数才放开。

use subvox::avs::model::job as avs_job;
use subvox::i18n::t;
use subvox::supes::model::job as enc_job;

use super::{avs, supes};
use crate::ui::theme;

/// 处理类型。它不是两个导航页，只是同一页内两套专门参数的切换。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Render,
    Encode,
}

pub struct App {
    pub avs: avs::App,
    pub supes: supes::App,
    kind: Kind,
}

impl App {
    pub fn new() -> Self {
        Self {
            avs: avs::App::new(),
            supes: supes::App::default(),
            kind: Kind::Render,
        }
    }

    pub fn poll(&mut self) {
        self.avs.poll();
        self.supes.poll();
    }

    pub fn cancel(&mut self) {
        self.avs.cancel();
        self.supes.cancel();
    }

    pub fn is_running(&self) -> bool {
        self.avs.is_running() || self.supes.is_running()
    }

    /// 侧栏小进度。两个队列都存在时按任务数加权，否则用非空那一个。
    pub fn overall(&self) -> f32 {
        let render_total = self.avs.queue.jobs.len() as f32;
        let encode_total = self.supes.queue.jobs.len() as f32;
        let total = render_total + encode_total;
        if total <= 0.0 {
            return 0.0;
        }
        ((self.avs.overall() * render_total + self.supes.overall() * encode_total) / total)
            .clamp(0.0, 1.0)
    }

    /// 拖入或命令行传入的路径。按扩展名分进两套队列，并自动切到刚收到输入的一侧。
    pub fn accept_paths(&mut self, paths: Vec<std::path::PathBuf>) {
        let (split, paths): (Vec<_>, Vec<_>) =
            paths.into_iter().partition(|p| enc_job::is_split_source(p));
        if !split.is_empty() {
            self.supes.accept_split_sources(split);
            self.kind = Kind::Encode;
            if paths.is_empty() {
                return;
            }
        }

        let (mut render, mut encode, mut rest) = (Vec::new(), Vec::new(), Vec::new());
        for p in paths {
            if p.is_dir() {
                let entries: Vec<_> = std::fs::read_dir(&p)
                    .map(|rd| rd.flatten().map(|e| e.path()).collect())
                    .unwrap_or_default();
                let has_render = entries.iter().any(|e| avs_job::is_subtitle(e));
                let has_encode = entries.iter().any(|e| enc_job::is_input(e));
                if has_render {
                    render.push(p.clone());
                }
                if has_encode {
                    encode.push(p.clone());
                }
                if !has_render && !has_encode {
                    rest.push(p);
                }
            } else if avs_job::is_subtitle(&p) {
                render.push(p);
            } else if enc_job::is_input(&p) {
                encode.push(p);
            } else {
                rest.push(p);
            }
        }
        // 认不出的交给当前那一侧，让它在日志里说明为什么没收。
        match self.kind {
            Kind::Render => render.extend(rest),
            Kind::Encode => encode.extend(rest),
        }
        if !render.is_empty() {
            self.avs.accept_paths(render);
            self.kind = Kind::Render;
        }
        if !encode.is_empty() {
            self.supes.accept_paths(encode);
            self.kind = Kind::Encode;
        }
    }

    /// 统一的文件选择框：不再需要用户先想清楚该进哪个旧页面。
    fn pick_files(&mut self) {
        if let Some(v) = rfd::FileDialog::new()
            .add_filter(
                t("字幕与蓝光字幕", "Subtitles and Blu-ray subtitles"),
                &["ass", "ssa", "srt", "xml", "sup", "pes"],
            )
            .add_filter("ASS / SSA / SRT", &["ass", "ssa", "srt"])
            .add_filter("BDN+XML / SUP / PES+MUI", &["xml", "sup", "pes"])
            .set_title(t("选择要处理的文件（可多选）", "Choose files to process"))
            .pick_files()
        {
            self.accept_paths(v);
        }
    }

    fn has_input(&self, kind: Kind) -> bool {
        match kind {
            Kind::Render => !self.avs.queue.jobs.is_empty() || self.avs.is_running(),
            Kind::Encode => !self.supes.queue.jobs.is_empty() || self.supes.is_running(),
        }
    }

    fn counts(&self, kind: Kind) -> usize {
        match kind {
            Kind::Render => self.avs.queue.jobs.len(),
            Kind::Encode => self.supes.queue.jobs.len(),
        }
    }

    /// 类型切换条。没有对应输入时锁住；两个队列都空时两边都开，便于先浏览参数。
    fn kind_bar(&mut self, ui: &mut egui::Ui) {
        let empty = self.avs.queue.jobs.is_empty() && self.supes.queue.jobs.is_empty();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            for (kind, zh, en) in [
                (Kind::Render, "字幕渲染输入", "Render input"),
                (Kind::Encode, "编码 / 转换输入", "Encode input"),
            ] {
                let enabled = empty || self.has_input(kind);
                let n = self.counts(kind);
                let label = if n == 0 {
                    t(zh, en).to_string()
                } else {
                    format!("{} · {n}", t(zh, en))
                };
                let response = ui.add_enabled(
                    enabled,
                    egui::SelectableLabel::new(self.kind == kind, label),
                );
                if !enabled {
                    response.on_disabled_hover_text(t(
                        "列表里没有这一类型支持的文件；拖入或点右侧“添加文件”后会自动解锁",
                        "No files of this type are listed; drop files or use Add files to unlock it",
                    ));
                } else if response.clicked() {
                    self.kind = kind;
                }
            }
            ui.separator();
            if ui
                .button(t("添加文件", "Add files"))
                .on_hover_text(t(
                    "支持 .ass / .ssa / .srt / .xml / .sup / .pes，也可以直接拖进窗口",
                    "Supports .ass / .ssa / .srt / .xml / .sup / .pes; files can also be dropped into the window",
                ))
                .clicked()
            {
                self.pick_files();
            }
            ui.label(
                egui::RichText::new(t(
                    "不支持的参数会随输入类型锁定",
                    "Unsupported parameters stay locked for each input type",
                ))
                .weak()
                .small(),
            );
        });
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        theme::page_header(ctx, "process", t("字幕处理", "Process"));
        egui::TopBottomPanel::top("process_kind_bar")
            .exact_height(34.0)
            .show_separator_line(false)
            .frame(theme::gap(theme::PAGE_LEFT, theme::PAGE_MARGIN, 0, 6))
            .show(ctx, |ui| crate::ui::anim::enter(ui, |ui| self.kind_bar(ui)));
        match self.kind {
            Kind::Render => self.avs.show_content(ctx),
            Kind::Encode => self.supes.show_content(ctx),
        }
    }
}
