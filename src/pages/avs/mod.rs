// SPDX-License-Identifier: GPL-3.0-or-later
//! bdnify 页：ASS/SSA/SRT 渲染为 BDN+XML / SUP / PES+MUI。
//!
//! 这里只串联，不画控件：具体的绘制都在本目录的各个文件里。状态集中在一处，
//! 是为了让"现在能不能点开始"这类判断只有一个答案。
//!
//! 标题栏、侧栏、拖入、窗口缩放归外壳（`crate::app`）管；本页只画自己那块区域，
//! 并且**不论当前显示的是哪一页**，外壳每帧都会调 [`App::poll`]。

pub mod action_bar;
pub mod file_list;
pub mod log_panel;
pub mod options_panel;

use crate::ui;
use std::path::PathBuf;
use subvox::avs::model::job::{Job, JobState, Queue};
use subvox::avs::model::options::Options;
use subvox::avs::runner::event::{CliEvent, missing_images};
use subvox::avs::runner::locate;
use subvox::avs::runner::process::{RunMsg, Runner, Task, probe_version};
use subvox::i18n::t;
use subvox::tr;

/// 日志面板里的一行。
#[derive(Debug, Clone)]
pub struct LogLine {
    pub level: String,
    pub text: String,
}

pub struct App {
    pub queue: Queue,
    pub options: Options,

    /// CLI 路径（自动找到或用户指定）。
    pub cli: Option<PathBuf>,
    /// CLI 版本号，找到才有。
    pub cli_version: Option<String>,

    pub logs: Vec<LogLine>,

    runner: Option<Runner>,
    /// 正在跑的任务下标。
    pub active: Option<usize>,
    /// 整批的起始时间，用来算总耗时。
    pub batch_started: Option<std::time::Instant>,
    /// 选中的那一行。右键菜单与命令预览按它取样本。
    pub selected: Option<usize>,
    /// 文件列表各列的宽度，用户可拖。
    pub col_w: Vec<f32>,
    /// PGS 编码器当前阶段的中文名。只有阶段开始那一行带，后续进度行沿用它。
    pub pgs_label: String,
    /// 命令预览框里的文字。可以手改，所以是一份独立的缓冲。
    pub command_edit: String,
    /// 上一次**自动生成**的命令。用来区分"参数变了要重写"和"用户改过别动它"。
    pub command_shown: String,
}

impl App {
    pub fn new() -> Self {
        let cli = locate::find_cli(locate::load_manual_cli().as_deref());
        let cli_version = cli.as_deref().and_then(probe_version);
        let options = default_options(cli.as_deref());
        let mut app = Self {
            queue: Queue::default(),
            options,
            cli,
            cli_version,
            logs: Vec::new(),
            runner: None,
            active: None,
            batch_started: None,
            selected: None,
            col_w: file_list::default_widths(),
            pgs_label: String::new(),
            command_edit: String::new(),
            command_shown: String::new(),
        };
        app.check_environment();
        app
    }

    /// 「恢复默认」用的那份默认值。见 [`default_options`]。
    pub fn default_options(&self) -> Options {
        default_options(self.cli.as_deref())
    }

    /// 启动时把环境问题一次说清楚，而不是等用户点了"开始"再一个个蹦出来。
    fn check_environment(&mut self) {
        match self.cli.clone() {
            None => self.log(
                "ERROR",
                tr!(
                    "没有找到 {}。把它和 {} 一起放到本程序所在的文件夹里。",
                    "{} not found. Put it together with {} in this program's folder.",
                    locate::EXE_NAME,
                    locate::DLL_NAME
                ),
            ),
            Some(cli) => {
                let version = self
                    .cli_version
                    .clone()
                    .unwrap_or_else(|| t("版本未知", "version unknown").to_string());
                self.log(
                    "INFO",
                    tr!(
                        "已连接 {} · {version}",
                        "Connected {} · {version}",
                        cli.display()
                    ),
                );
                if locate::dll_beside(&cli).is_none() && self.options.vsfiltermod_dll.is_none() {
                    self.log(
                        "WARN",
                        tr!(
                            "{} 的 csri 文件夹里没有 {}。渲染会因为找不到渲染器而失败——请把它放进 csri 文件夹。",
                            "No {1} in the csri folder for {0}. Rendering will fail without a renderer — put it in the csri folder.",
                            cli.display(),
                            locate::DLL_NAME
                        ),
                    );
                }
            }
        }
    }

    pub fn log(&mut self, level: &str, text: impl Into<String>) {
        self.logs.push(LogLine {
            level: level.into(),
            text: text.into(),
        });
        // 日志无上限会让跑一整夜的批量吃光内存；留足够回溯的量就行。
        const MAX: usize = 20_000;
        if self.logs.len() > MAX {
            self.logs.drain(..self.logs.len() - MAX);
        }
    }

    /// 导入路径（拖入窗口、命令行传入、或从对话框选）。
    ///
    /// 结果只写日志，不在界面上留一句浮动提示：列表本身已经把"进来了几个"显示
    /// 得明明白白，再在进度条下面挂一行字，就是同一件事说两遍。
    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let n = self.queue.add(paths);
        if n == 0 {
            self.log(
                "WARN",
                t(
                    "没有可导入的字幕文件（只收 .ass / .ssa / .srt）",
                    "No subtitle files to import (only .ass / .ssa / .srt)",
                ),
            );
        } else {
            self.log("INFO", tr!("已加入 {n} 个字幕", "Added {n} subtitles"));
        }
    }

    pub fn is_running(&self) -> bool {
        self.runner.is_some()
    }

    /// 现在能不能开始，不能的话为什么。
    pub fn blocking_reason(&self) -> Option<String> {
        if self.is_running() {
            return Some(t("正在渲染", "Rendering in progress").into());
        }
        if self.cli.is_none() {
            return Some(tr!("未找到 {}", "{} not found", locate::EXE_NAME));
        }
        if let Some(p) = self.options.problems().first() {
            return Some(p.clone());
        }
        self.queue
            .pending()
            .is_empty()
            .then(|| t("列表里没有待渲染的字幕", "No subtitles waiting to render").to_string())
    }

    /// 开跑。
    pub fn start(&mut self, ctx: &egui::Context) {
        if let Some(reason) = self.blocking_reason() {
            self.log("WARN", tr!("无法开始：{reason}", "Cannot start: {reason}"));
            return;
        }
        let Some(cli) = self.cli.clone() else { return };

        let pending = self.queue.pending();
        for index in &pending {
            self.queue.jobs[*index].reset();
        }
        let tasks: Vec<Task> = pending
            .into_iter()
            .map(|idx| Task {
                idx,
                args: self.options.to_args(&self.queue.jobs[idx].input),
            })
            .collect();
        if tasks.is_empty() {
            self.log("WARN", t("没有要跑的任务", "Nothing to run"));
            return;
        }

        self.log(
            "STEP",
            tr!("开始渲染 {} 个任务", "Rendering {} jobs", tasks.len()),
        );
        self.batch_started = Some(std::time::Instant::now());
        let ctx2 = ctx.clone();
        self.runner = Some(Runner::spawn(cli, tasks, move || ctx2.request_repaint()));
    }

    /// 终止。
    pub fn cancel(&mut self) {
        if let Some(r) = &self.runner {
            r.cancel();
            self.log("WARN", t("已请求终止", "Stop requested"));
        }
    }

    /// 每帧收一次后台消息。
    pub fn poll(&mut self) {
        let Some(runner) = &self.runner else { return };
        let msgs: Vec<RunMsg> = runner.rx.try_iter().collect();
        for msg in msgs {
            self.handle(msg);
        }
    }

    fn handle(&mut self, msg: RunMsg) {
        match msg {
            RunMsg::JobStart { idx } => {
                self.active = Some(idx);
                self.pgs_label.clear();
                if let Some(job) = self.job_mut(idx) {
                    job.state = JobState::Running;
                    job.progress = None;
                    job.missing_images = 0;
                }
                let name = self.job_name(idx);
                self.log("STEP", format!("▶ {name}"));
            }
            RunMsg::JobEvent { idx, event } => self.handle_event(idx, event),
            RunMsg::JobEnd {
                idx,
                ok,
                detail,
                elapsed,
            } => {
                let name = self.job_name(idx);
                if let Some(job) = self.job_mut(idx) {
                    job.elapsed = elapsed;
                    job.progress = Some(1.0);
                    job.state = if ok {
                        JobState::Done(std::mem::take(&mut job.detail))
                    } else if detail == subvox::avs::runner::process::CANCELLED {
                        JobState::Cancelled
                    } else {
                        JobState::Failed(detail.clone())
                    };
                }
                if ok {
                    self.log("STEP", format!("✔ {name} · {elapsed:.1}s"));
                    let missing = self.job_mut(idx).map_or(0, |job| job.missing_images);
                    if missing > 0 {
                        self.log(
                            "WARN",
                            tr!(
                                "⚠ {name}：{missing} 张挂图找不到。VSFilterMod 会用样式纯色填满这些图形（常见为整屏色块），请把挂图放回工程文件夹后重新渲染",
                                "⚠ {name}: {missing} image(s) not found. VSFilterMod fills those shapes with the plain style colour (often a full-screen block); put the images back in the project folder and render again"
                            ),
                        );
                    }
                } else {
                    let detail = if detail == subvox::avs::runner::process::CANCELLED {
                        t("已终止", "Cancelled").to_string()
                    } else {
                        detail
                    };
                    self.log("ERROR", format!("✘ {name} · {detail}"));
                }
                self.active = None;
            }
            RunMsg::AllDone => {
                self.runner = None;
                self.active = None;
                let total = self
                    .batch_started
                    .take()
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0);
                let (all, done, failed) = self.queue.counts();
                let flawed = self
                    .queue
                    .jobs
                    .iter()
                    .filter(|job| matches!(job.state, JobState::Done(_)) && job.missing_images > 0)
                    .count();
                let flawed = if flawed > 0 {
                    tr!(
                        "（其中 {flawed} 个缺挂图）",
                        " ({flawed} with missing images)"
                    )
                } else {
                    String::new()
                };
                self.log(
                    "STEP",
                    tr!(
                        "完成：{done} 成功{flawed} / {failed} 失败 / 共 {all} · {total:.1}s",
                        "Finished: {done} ok{flawed} / {failed} failed / {all} total · {total:.1}s"
                    ),
                );
            }
        }
    }

    fn handle_event(&mut self, idx: usize, event: CliEvent) {
        match event {
            CliEvent::Plan {
                total_frames,
                render_frames,
                reuse_frames,
                transparent_frames,
            } => self.log(
                "INFO",
                tr!(
                    "计划：{total_frames} 帧 = 渲染 {render_frames} + 复用 {reuse_frames} + 透明 {transparent_frames}",
                    "Plan: {total_frames} frames = render {render_frames} + reuse {reuse_frames} + transparent {transparent_frames}"
                ),
            ),
            CliEvent::Progress {
                phase,
                percent,
                processed,
                total,
                images,
                events,
                fps,
                eta,
                ..
            } => {
                if let Some(job) = self.job_mut(idx) {
                    job.progress = (total > 0).then(|| percent as f32 / 100.0);
                    // 每个阶段量的东西不一样，别拿"帧"去套合并阶段的计数
                    job.detail = match phase.as_str() {
                        "merge" => t(
                            "合并产物：拼时间线、补发首帧位图、写出索引",
                            "Merging: building the timeline, publishing the remaining bitmaps, writing the index",
                        )
                        .to_string(),
                        "bdn" => t("写出 BDN XML", "Writing BDN XML").to_string(),
                        // 蓝光流阶段的进度来自编码器自己的上报，不走这里
                        _ => tr!(
                            "{processed}/{total} 帧 · {images} 图 · {fps:.0} fps{}",
                            "{processed}/{total} frames · {images} images · {fps:.0} fps{}",
                            match eta {
                                Some(s) if s.is_finite() => tr!(" · 剩余 {}", " · {} left", clock(s)),
                                _ => String::new(),
                            }
                        ),
                    };
                    let _ = events;
                    job.phase = phase;
                }
            }
            CliEvent::Summary {
                mode,
                workers,
                tasks,
                images,
                events,
                total_seconds,
                output,
            } => self.log(
                "INFO",
                tr!(
                    "产出 {events} 事件 / {images} 图（{mode}，{workers} 服务 / {tasks} 任务，{total_seconds:.1}s）→ {output}",
                    "Produced {events} events / {images} images ({mode}, {workers} services / {tasks} tasks, {total_seconds:.1}s) → {output}"
                ),
            ),
            CliEvent::Pgs {
                mode,
                epochs,
                compliant,
                errors,
                warnings,
                sup,
                pes,
                mui,
            } => {
                let files: Vec<&str> = [sup.as_str(), pes.as_str(), mui.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect();
                let verdict = if compliant {
                    t("合规", "compliant").to_string()
                } else {
                    tr!("{errors} 错误 / {warnings} 警告", "{errors} errors / {warnings} warnings")
                };
                // 宽松模式本来就不合规，那是它的定义，不是故障。
                let level = if compliant || mode == "relaxed" {
                    "INFO"
                } else {
                    "WARN"
                };
                self.log(
                    level,
                    format!("PGS {mode} · {epochs} epoch · {verdict} · {}", files.join("、")),
                );
            }
            CliEvent::PgsProgress {
                key,
                label,
                done,
                total,
            } => {
                // 只有 `begin` 那一行带阶段名，后续的进度行只有键；记下来接着用
                if !label.is_empty() {
                    self.pgs_label = label;
                } else if self.pgs_label.is_empty() {
                    self.pgs_label = key;
                }
                let detail = if total > 0 {
                    tr!(
                        "蓝光流编码 · {} {done}/{total}",
                        "Blu-ray stream encoding · {} {done}/{total}",
                        self.pgs_label
                    )
                } else {
                    tr!(
                        "蓝光流编码 · {}",
                        "Blu-ray stream encoding · {}",
                        self.pgs_label
                    )
                };
                if let Some(job) = self.job_mut(idx) {
                    job.phase = "pgs".into();
                    job.progress = (total > 0).then(|| done as f32 / total as f32);
                    job.detail = detail;
                }
            }
            CliEvent::Log { level, msg } => {
                if let Some(missing) = missing_images(&msg) {
                    if let Some(job) = self.job_mut(idx) {
                        job.missing_images = missing;
                    }
                }
                self.log(&level, msg);
            }
        }
    }

    fn job_mut(&mut self, idx: usize) -> Option<&mut Job> {
        self.queue.jobs.get_mut(idx)
    }

    fn job_name(&self, idx: usize) -> String {
        self.queue
            .jobs
            .get(idx)
            .map(|j| j.name())
            .unwrap_or_else(|| t("批量任务", "Batch").to_string())
    }

    /// 当前该显示哪条命令。参数面板下方的预览框用它。
    pub fn preview(&self) -> String {
        let Some(cli) = &self.cli else {
            return tr!("（未找到 {}）", "({} not found)", locate::EXE_NAME);
        };
        let input = self
            .queue
            .jobs
            .first()
            .map(|j| j.input.clone())
            .unwrap_or_else(|| PathBuf::from(t("<字幕>.ass", "<subtitle>.ass")));
        self.options.preview(cli, &input)
    }

    /// 选字幕。双击列表走这里。
    pub fn pick_subtitles(&mut self) {
        if self.is_running() {
            return;
        }
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                t("字幕文件", "Subtitle files"),
                &subvox::avs::model::subtitle::Format::EXTENSIONS,
            )
            .set_title(t("选择字幕文件", "Choose subtitle files"))
            .pick_files()
        {
            self.add_paths(files);
        }
    }
}

/// 出厂设置：CLI 的默认值，外加**自动固定使用真正找到的那个渲染器 DLL**。
///
/// 渲染器路径不在界面上暴露，但命令里仍明确带上自动找到的文件；预览出来的那行
/// 复制到别处仍然成立。「恢复默认」走同一条路，不会把已经找到的 DLL 丢掉。
fn default_options(cli: Option<&std::path::Path>) -> Options {
    Options {
        vsfiltermod_dll: cli.and_then(locate::dll_beside),
        ..Options::default()
    }
}

/// 秒 → `MM:SS` 或 `H:MM:SS`。
pub fn clock(seconds: f64) -> String {
    let t = seconds.max(0.0).round() as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60)
    } else {
        format!("{:02}:{:02}", t / 60, t % 60)
    }
}

impl App {
    /// 外部送来的路径（拖入窗口、命令行传入）。
    pub fn accept_paths(&mut self, paths: Vec<PathBuf>) {
        self.add_paths(paths);
    }

    /// 整批进度（`0.0..=1.0`）：已完成的份额加上当前任务自己的进度。
    pub fn overall(&self) -> f32 {
        let (all, done, failed) = self.queue.counts();
        if all == 0 {
            return 0.0;
        }
        let current = self
            .active
            .and_then(|i| self.queue.jobs.get(i))
            .and_then(|j| j.progress)
            .unwrap_or(0.0);
        (((done + failed) as f32 + current) / all as f32).clamp(0.0, 1.0)
    }

    /// 画本页。须在外壳的标题栏与侧栏之后调用，余下的区域都归本页。
    #[allow(dead_code)]
    pub fn show(&mut self, ctx: &egui::Context) {
        self.show_content(ctx);
    }

    /// 页面主体（不含大标题）。统一处理页把它嵌在自己的类型切换条下面。
    pub fn show_content(&mut self, ctx: &egui::Context) {
        // 声明顺序决定从外到内：底栏最下，往上依次是日志、调用参数，中间剩下的
        // 空间归文件列表。
        //
        // 文件列表、调用参数、日志各是一张带边框的卡片（卡片由各模块自己画），
        // 面板本身透明，只留出卡片之间的缝（`theme::GAP`），缝里露出窗口底色。
        // 面板 id 带页名前缀：两页的日志高度各记各的。
        use ui::theme::{self, GAP, PAGE_LEFT as L, PAGE_MARGIN as M};
        theme::page_header(ctx, "avs", t("字幕渲染", "Render"));
        egui::TopBottomPanel::bottom("avs_action")
            .show_separator_line(false)
            .frame(theme::gap(L, M, GAP / 2, M))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| action_bar::show(self, ui, ctx))
            });
        egui::TopBottomPanel::bottom("avs_log")
            .resizable(true)
            // 平时只要能看见最近几行就够，出问题再往上拖
            .default_height(126.0)
            .min_height(72.0)
            .show_separator_line(false)
            .frame(theme::gap(L, M, GAP / 2, GAP / 2))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| log_panel::show(self, ui))
            });
        egui::TopBottomPanel::bottom("avs_options")
            .show_separator_line(false)
            .frame(theme::gap(L, M, GAP / 2, GAP / 2))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| options_panel::show(self, ui))
            });
        egui::CentralPanel::default()
            .frame(theme::gap(L, M, 0, GAP / 2))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| file_list::show(self, ui))
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 渲染器路径虽然不显示成选项，后台仍要默认指向真正找到的那个 DLL，而且
    /// 按下「恢复默认」之后不能变成空的。
    #[test]
    fn test_default_options_preselect_the_dll_beside_the_cli() {
        let dir = std::env::temp_dir().join(format!("bdnify-gui-dll-{}", std::process::id()));
        let csri = dir.join("csri");
        std::fs::create_dir_all(&csri).unwrap();
        let cli = dir.join(locate::EXE_NAME);
        let dll = csri.join(locate::DLL_NAME);
        std::fs::write(&cli, b"").unwrap();
        std::fs::write(&dll, b"").unwrap();

        assert_eq!(
            default_options(Some(&cli)).vsfiltermod_dll,
            Some(dll.clone())
        );
        // 其余各项仍然是 CLI 的默认值，别的什么都没动
        assert_eq!(
            Options {
                vsfiltermod_dll: None,
                ..default_options(Some(&cli))
            },
            Options::default()
        );

        // DLL 不在旁边时不能凭空编一个路径出来
        std::fs::remove_file(&dll).unwrap();
        assert_eq!(default_options(Some(&cli)).vsfiltermod_dll, None);
        assert_eq!(default_options(None), Options::default());

        std::fs::remove_file(&cli).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_clock_switches_to_hours_when_needed() {
        assert_eq!(clock(0.0), "00:00");
        assert_eq!(clock(95.0), "01:35");
        assert_eq!(clock(3661.0), "1:01:01");
        // 负数来自异常的 eta，不该显示成奇怪的东西
        assert_eq!(clock(-5.0), "00:00");
    }
}
