// SPDX-License-Identifier: GPL-3.0-or-later
//! SUPes 页：BDN+XML / SUP / PES 批量编码与转换为蓝光 PGS。
//!
//! 本文件**只放状态和串联**，不写具体控件——每块面板在本目录下各占一个文件。
//! 这样"改一块面板"和"改整体布局"是两件互不干扰的事。
//!
//! 标题栏、侧栏、拖入、窗口缩放归外壳（`crate::app`）管；本页只画自己那块区域，
//! 并且**不论当前显示的是哪一页**，外壳每帧都会调 [`App::poll`]——切到别的页
//! 看一眼，这边的编码照样在跑、进度照样在走。

pub mod action_bar;
pub mod file_list;
pub mod log_panel;
pub mod options_panel;

use crate::ui;
use std::path::PathBuf;
use subvox::i18n::t;
use subvox::supes::model::job::{self, JobQueue, JobState};
use subvox::supes::model::options::{InputKind, Options, Output, ToneMode};
use subvox::supes::runner::locate;
use subvox::supes::runner::process::{JobOutcome, RunMsg, Runner};
use subvox::tr;

/// 日志面板的一行。
/// 分割来源的识别结果（选好 MPLS / 原盘就当场识别，不等到开始编码）。
#[derive(Debug, Clone)]
pub struct SplitRecognized {
    /// 一行摘要：播放列表、片段数、帧率、时长
    pub summary: String,
    /// 原盘目录时：按正片可能性排好的播放列表（名字, 描述）
    pub candidates: Vec<(String, String)>,
    /// 实际用的播放列表名（来源是片段列表时为空）
    pub playlist: Option<String>,
    /// 视频帧率（与字幕核对用）
    pub fps: f64,
}

pub struct LogLine {
    pub level: String,
    pub text: String,
}

pub struct App {
    // ---- 数据 ----
    pub queue: JobQueue,
    pub opts: Options,
    /// 用户亲手选过「输出」没有。没选过时它跟着列表里的文件种类走
    /// （见 [`Self::sync_output`]）；选过就尊重用户，除非它对列表不再成立。
    pub output_touched: bool,
    pub out_dir: Option<PathBuf>,
    /// 列表里选中的行（用于"移除选中"与预览命令）
    pub selected: Option<usize>,
    /// 文件列表各列宽度（可在标题行的分隔处拖动调整）。
    ///
    /// 放在 App 而不是列表模块的局部：拖完要一直保持，重绘一次就复位
    /// 等于没法调。顺序见 [`file_list::COLUMNS`]。
    pub col_w: Vec<f32>,

    /// 分割来源的识别结果；`split_key` 是它对应的（来源, 播放列表），变了才重新识别
    pub split_seen: Option<Result<SplitRecognized, String>>,
    split_key: Option<(Vec<PathBuf>, Option<String>)>,

    // ---- CLI ----
    pub exe: Option<PathBuf>,
    /// CLI 版本号（设置页的「关于」显示）
    pub exe_version: Option<String>,

    // ---- 执行 ----
    pub runner: Option<Runner>,
    pub logs: Vec<LogLine>,
    /// 当前阶段的显示文字（阶段名 + 进度计数）与其总量（`total == 0` 表示未知）
    pub phase: String,
    pub phase_total: u64,
    /// 当前阶段的原始名称。进度计数每次都在它后面重拼，不从显示文字里反推。
    phase_label: String,
    /// 上一次**生成**的命令行。与 [`Self::command_edit`] 比对，用来判断参数是否
    /// 变过——变了就重新生成，没变则保留用户在框里的改动。
    pub command_shown: String,
    /// 命令框里**当前显示**的内容。可以手改，改动只停留在框里。
    pub command_edit: String,
    /// 当前任务由 CLI 自报的耗时（`done` 事件），优先于 GUI 的墙钟
    cli_elapsed: Option<f64>,
}

impl Default for App {
    fn default() -> Self {
        // 固定按"同目录 → 开发目录 → PATH"查找，界面上不提供手动指定：
        // 两个程序本来就该放在一起，多一个选择器只是多一处可以填错的地方。
        let exe = locate::resolve(None);
        let exe_version = exe.as_deref().and_then(locate::probe_version);
        // 编码器的路径与版本号**只报一次，进日志**。那是启动时看一眼就够的信息，
        // 常驻界面上只是一行永远不变的字。
        let (level, status) = match (&exe, &exe_version) {
            (Some(p), Some(v)) => (
                "INFO",
                tr!(
                    "已找到编码器 {v}（{}）",
                    "Found encoder {v} ({})",
                    p.display()
                ),
            ),
            (Some(p), None) => (
                "WARN",
                tr!(
                    "已找到 {}，但取不到版本号",
                    "Found {}, but could not read its version",
                    p.display()
                ),
            ),
            (None, _) => (
                "ERROR",
                tr!(
                    "未找到 {}——把它和本程序放在同一目录即可",
                    "{} not found — put it in the same folder as this program",
                    locate::EXE_NAME
                ),
            ),
        };
        let boot = LogLine {
            level: level.to_string(),
            text: status,
        };
        Self {
            queue: JobQueue::default(),
            opts: Options::default(),
            output_touched: false,
            out_dir: None,
            selected: None,
            col_w: file_list::default_widths(),
            split_seen: None,
            split_key: None,
            exe,
            exe_version,
            runner: None,
            logs: vec![boot],
            phase: String::new(),
            phase_total: 0,
            phase_label: String::new(),
            command_shown: String::new(),
            command_edit: String::new(),
            cli_elapsed: None,
        }
    }
}

impl App {
    pub fn is_running(&self) -> bool {
        self.runner.is_some()
    }

    pub fn log(&mut self, level: &str, text: impl Into<String>) {
        // 日志无上限会在长批量里吃掉几百 MB；超量后丢最旧的一批。
        // 一次丢一截而不是每行丢一条，避免每条日志都触发一次数组搬移。
        const MAX: usize = 20_000;
        if self.logs.len() >= MAX {
            self.logs.drain(..MAX / 4);
        }
        self.logs.push(LogLine {
            level: level.to_string(),
            text: text.into(),
        });
    }

    // ---------- 文件列表操作 ----------

    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let expanded = job::expand_dropped(paths);
        let tried = expanded.len();
        let n = self.queue.add_all(expanded);
        let msg: String = match (n, tried) {
            (0, 0) => t(
                "没有可导入的 .xml / .sup / .pes 文件",
                "No .xml / .sup / .pes files to import",
            )
            .into(),
            (0, t) => tr!(
                "{t} 个文件已在列表中或不是 .xml / .sup / .pes",
                "{t} files are already listed or not .xml / .sup / .pes"
            ),
            (n, t) if n == t => tr!("已导入 {n} 个文件", "Imported {n} files"),
            (n, t) => tr!(
                "已导入 {n} 个文件（{} 个重复或不是 .xml / .sup / .pes，已跳过）",
                "Imported {n} files ({} duplicates or not .xml / .sup / .pes skipped)",
                t - n
            ),
        };
        self.log("INFO", msg);
        // 输出目录**不再**自动填成第一个文件的目录：留空的含义就是"各自写在
        // 源文件旁边"（见 `Job::output_dir`）。自动填上反而会把从几个文件夹拖进
        // 来的一批产物全挤到第一个文件的目录里。
    }

    pub fn pick_files(&mut self) {
        if let Some(v) = rfd::FileDialog::new()
            .add_filter("BDN+XML / SUP / PES+MUI", &["xml", "sup", "pes"])
            .add_filter("BDN+XML", &["xml"])
            .add_filter("SUP", &["sup"])
            .add_filter("PES+MUI", &["pes"])
            .set_title(t(
                "选择 BDN+XML 或 SUP 文件（可多选）",
                "Choose BDN+XML or SUP files (multiple allowed)",
            ))
            .pick_files()
        {
            self.add_paths(v);
        }
    }

    pub fn pick_out_dir(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title(t("选择输出目录", "Choose output folder"));
        if let Some(d) = &self.out_dir {
            dlg = dlg.set_directory(d);
        }
        if let Some(d) = dlg.pick_folder() {
            self.out_dir = Some(d);
        }
    }

    /// 选分割来源：.mpls / .m2ts / .clpi 文件（可多选）。
    pub fn pick_split_files(&mut self) {
        if let Some(v) = rfd::FileDialog::new()
            .add_filter(
                t("播放列表 / 片段", "Playlist / clips"),
                &["mpls", "m2ts", "clpi"],
            )
            .set_title(t(
                "选择 MPLS，或若干 m2ts / clpi",
                "Pick an MPLS, or some m2ts / clpi files",
            ))
            .pick_files()
        {
            self.set_split_sources(v);
        }
    }

    /// 选分割来源：原盘目录（含 BDMV 的那一层或 BDMV 本身都行）。
    pub fn pick_split_disc(&mut self) {
        if let Some(d) = rfd::FileDialog::new()
            .set_title(t("选择原盘目录", "Pick the disc folder"))
            .pick_folder()
        {
            self.set_split_sources(vec![d]);
        }
    }

    /// 设分割来源并打开分割（拖入 MPLS / 原盘目录也走这里）。
    pub fn set_split_sources(&mut self, sources: Vec<PathBuf>) {
        self.opts.split.enabled = true;
        self.opts.split.sources = sources;
        // 换了来源，之前指定的播放列表不再作数
        self.opts.split.playlist = None;
        self.refresh_split();
    }

    /// 来源或播放列表变了就重新识别（读 MPLS / CLPI，几十毫秒）。每帧调用。
    pub fn refresh_split(&mut self) {
        let sp = &self.opts.split;
        if !sp.active() {
            self.split_seen = None;
            self.split_key = None;
            self.opts.split.clips.clear();
            return;
        }
        let key = (sp.sources.clone(), sp.playlist.clone());
        if self.split_key.as_ref() == Some(&key) {
            return;
        }
        self.split_key = Some(key);
        match recognize(&sp.sources, sp.playlist.as_deref()) {
            Ok((r, clips, notes)) => {
                self.log("INFO", tr!("分割来源：{}", "Split source: {}", r.summary));
                for n in notes {
                    self.log("INFO", n);
                }
                self.opts.split.clips = clips;
                self.split_seen = Some(Ok(r));
            }
            Err(e) => {
                self.log(
                    "WARN",
                    tr!(
                        "分割来源无法识别：{e}",
                        "Cannot recognise the split source: {e}"
                    ),
                );
                self.opts.split.clips.clear();
                self.split_seen = Some(Err(e));
            }
        }
    }

    pub fn clear_all(&mut self) {
        if self.is_running() {
            return;
        }
        self.queue.jobs.clear();
        self.selected = None;
        self.logs.clear();
        self.phase.clear();
        self.log("INFO", t("已清空列表", "List cleared"));
    }

    // ---------- 执行 ----------

    /// 开始前的自检：把所有拦路条件一次性说清，而不是让用户点一次发现一个。
    /// 将要执行的命令，**不含附加参数**。命令框拿它当基准：框里比它多出来的就是附加参数。
    pub fn preview_base(&self) -> String {
        self.preview_with(|o, exe, input, base| o.preview_base(exe, input, base))
    }

    fn preview_with(
        &self,
        f: impl Fn(&Options, &std::path::Path, &std::path::Path, &std::path::Path) -> String,
    ) -> String {
        let sample = self
            .selected
            .and_then(|i| self.queue.jobs.get(i))
            .or_else(|| self.queue.jobs.first());
        match (sample, &self.exe) {
            (Some(job), Some(exe)) => {
                let base = job.output_base(self.out_dir.as_deref());
                f(&self.opts, exe, &job.input, &base)
            }
            _ => String::new(),
        }
    }

    pub fn blocking_reason(&self) -> Option<String> {
        if self.exe.is_none() {
            return Some(tr!("未找到 {}", "{} not found", locate::EXE_NAME));
        }
        if self.queue.jobs.is_empty() {
            return Some(t("列表为空", "The list is empty").into());
        }
        // 界面上已经只放开成立的选项，这里再兜一次底：CLI 必然拒绝的组合不发出去
        if let Some((j, why)) = self
            .queue
            .jobs
            .iter()
            .find_map(|j| j.check(&self.opts).err().map(|e| (j, e)))
        {
            return Some(format!("{}：{why}", j.file_name()));
        }
        if let Some(why) = self.split_blocker() {
            return Some(why);
        }
        // 输出目录可以留空：留空就写在各自的源文件旁边
        None
    }

    /// 分割开着时的拦路条件：没选来源、识别失败、字幕帧率与原盘对不上。
    fn split_blocker(&self) -> Option<String> {
        if !self.opts.split.enabled {
            return None;
        }
        if self.opts.split.sources.is_empty() {
            return Some(
                t(
                    "分割：请先选择 MPLS 或原盘目录",
                    "Split: pick an MPLS or the disc folder first",
                )
                .into(),
            );
        }
        let r = match &self.split_seen {
            Some(Ok(r)) => r,
            Some(Err(e)) => return Some(tr!("分割：{e}", "Split: {e}")),
            None => return Some(t("分割：正在识别来源", "Split: recognising the source").into()),
        };
        // BDN+XML 表头里有帧率：与原盘对不上的话 CLI 必然拒绝，提前说
        let j = self.queue.jobs.iter().find(|j| {
            j.info
                .frame_rate
                .trim()
                .parse::<f64>()
                .is_ok_and(|f| (f - r.fps).abs() > 0.01)
        })?;
        Some(tr!(
            "{}：帧率 {} 与原盘 {:.3} 不一致，按帧分割会整体错位",
            "{}: frame rate {} does not match the disc ({:.3}); a frame-based split would be offset",
            j.file_name(),
            j.info.frame_rate,
            r.fps
        ))
    }

    /// 列表里有哪几种输入（去重，按 XML / SUP / PES 的顺序）。
    pub fn queue_kinds(&self) -> Vec<InputKind> {
        let mut kinds: Vec<InputKind> = self.queue.jobs.iter().map(|j| j.kind()).collect();
        kinds.sort_by_key(|k| *k as u8);
        kinds.dedup();
        kinds
    }

    /// 让「输出」对列表成立：用户没亲手选过就跟着列表的默认走；选过的若对列表
    /// 里某种文件不成立（加了文件、关了 SDR↔HDR），换成默认并说明。每帧调用。
    pub fn sync_output(&mut self) {
        let kinds = self.queue_kinds();
        let tone = self.opts.tone != ToneMode::Off;
        let split = self.opts.split.active();
        let ok = kinds
            .iter()
            .all(|&k| self.opts.output.check(k, tone, split).is_ok());
        if self.output_touched && ok {
            return;
        }
        let want = Output::default_for(&kinds, tone, split);
        if want != self.opts.output {
            if self.output_touched {
                self.log(
                    "INFO",
                    tr!(
                        "「输出」由「{}」改为「{}」：原来的选项对列表里的文件不成立",
                        "Output changed from “{}” to “{}”: the previous choice does not fit the files in the list",
                        self.opts.output.label(),
                        want.label()
                    ),
                );
            }
            self.opts.output = want;
        }
    }

    pub fn start(&mut self, ctx: &egui::Context) {
        if self.is_running() {
            return;
        }
        if let Some(r) = self.blocking_reason() {
            self.log("WARN", tr!("无法开始：{r}", "Cannot start: {r}"));
            return;
        }
        let Some(exe) = self.exe.clone() else { return };
        let out_dir = self.out_dir.clone();
        self.queue.reset_unfinished();
        self.logs.clear();

        let items: Vec<(usize, PathBuf, PathBuf)> = self
            .queue
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.state == JobState::Pending)
            .map(|(i, j)| (i, j.input.clone(), j.output_base(out_dir.as_deref())))
            .collect();
        if items.is_empty() {
            self.log(
                "INFO",
                t(
                    "没有待处理的文件（全部已完成）",
                    "Nothing to process (all done)",
                ),
            );
            return;
        }
        self.log(
            "STEP",
            tr!("开始处理 {} 个文件…", "Processing {} files…", items.len()),
        );
        let ctx2 = ctx.clone();
        self.runner = Some(Runner::spawn(exe, self.opts.clone(), items, move || {
            ctx2.request_repaint()
        }));
    }

    pub fn cancel(&mut self) {
        if let Some(r) = &self.runner {
            r.cancel();
            self.log("WARN", t("正在终止…", "Stopping…"));
        }
    }

    /// 抽干后台线程送来的消息。每帧调用一次。
    fn pump(&mut self) {
        let Some(runner) = &self.runner else { return };
        let msgs: Vec<RunMsg> = runner.rx.try_iter().collect();
        let mut finished = false;
        for m in msgs {
            match m {
                RunMsg::JobStart { idx } => {
                    self.queue.running = Some(idx);
                    if let Some(j) = self.queue.jobs.get_mut(idx) {
                        j.state = JobState::Running {
                            phase: t("启动", "Starting").into(),
                            progress: None,
                        };
                        let name = j.file_name();
                        self.log("STEP", format!("▶ {name}"));
                    }
                }
                RunMsg::JobEvent { idx, event } => self.on_cli_event(idx, event),
                RunMsg::JobEnd {
                    idx,
                    outcome,
                    elapsed,
                } => {
                    let elapsed = self.cli_elapsed.take().unwrap_or(elapsed);
                    if let Some(j) = self.queue.jobs.get_mut(idx) {
                        j.state = match &outcome {
                            JobOutcome::Ok => JobState::Done { elapsed },
                            JobOutcome::Cancelled => JobState::Cancelled,
                            JobOutcome::Failed(reason) => JobState::Failed {
                                reason: reason.clone(),
                            },
                        };
                    }
                    match outcome {
                        JobOutcome::Ok => {
                            self.log(
                                "STEP",
                                tr!("✔ 完成（{elapsed:.1}s）", "✔ Done ({elapsed:.1}s)"),
                            );
                            self.log_outputs(idx);
                        }
                        JobOutcome::Cancelled => self.log("WARN", t("✘ 已终止", "✘ Cancelled")),
                        JobOutcome::Failed(reason) => self.log("ERROR", format!("✘ {reason}")),
                    }
                    self.queue.running = None;
                    self.phase.clear();
                }
                RunMsg::AllDone => finished = true,
            }
        }
        if finished {
            self.runner = None;
            let (done, failed, total) = self.queue.counts();
            let msg = if failed == 0 {
                tr!("全部完成：{done}/{total}", "All done: {done}/{total}")
            } else {
                tr!(
                    "完成 {done}/{total}，失败 {failed}",
                    "Done {done}/{total}, failed {failed}"
                )
            };
            self.log(if failed == 0 { "INFO" } else { "WARN" }, msg);
        }
    }

    /// 列出该任务实际产出的文件与体积。
    ///
    /// CLI 说"完成"之后再到磁盘上核一遍：产出少了、大小为 0 这类问题，
    /// 用户不必打开文件夹就能看见。
    fn log_outputs(&mut self, idx: usize) {
        let Some(job) = self.queue.jobs.get(idx) else {
            return;
        };
        // 分割：几十个片段逐个列出会刷屏，只报总数与缺了哪些
        if self.opts.split.active() {
            let files = job.output_files(self.out_dir.as_deref(), &self.opts);
            let dir = job.output_base(self.out_dir.as_deref());
            let (mut bytes, mut missing) = (0u64, Vec::new());
            for p in &files {
                match std::fs::metadata(p) {
                    Ok(m) => bytes += m.len(),
                    Err(_) => missing.push(
                        p.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    ),
                }
            }
            let line = tr!(
                "   {}：{} 个片段、{} 个文件，共 {:.1} MB",
                "   {}: {} clips, {} files, {:.1} MB in total",
                dir.display(),
                self.opts.split.clips.len(),
                files.len() - missing.len(),
                bytes as f64 / (1024.0 * 1024.0)
            );
            self.log("INFO", line);
            if !missing.is_empty() {
                let shown: Vec<_> = missing.iter().take(10).cloned().collect();
                let more = if missing.len() > 10 { " …" } else { "" };
                let n = missing.len();
                let list = shown.join(" ");
                self.log(
                    "WARN",
                    tr!(
                        "   未生成 {n} 个：{list}{more}",
                        "   {n} not created: {list}{more}"
                    ),
                );
            }
            return;
        }
        let mut lines = Vec::new();
        for p in job.output_files(self.out_dir.as_deref(), &self.opts) {
            match std::fs::metadata(&p) {
                // SUP → BDN：XML 旁边还有逐帧 PNG，报一下张数
                Ok(_) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xml")) => {
                    let pngs = p
                        .parent()
                        .and_then(|d| std::fs::read_dir(d).ok())
                        .map_or(0, |rd| {
                            rd.flatten()
                                .filter(|e| {
                                    e.path()
                                        .extension()
                                        .is_some_and(|x| x.eq_ignore_ascii_case("png"))
                                })
                                .count()
                        });
                    lines.push(tr!(
                        "   {}（{pngs} 张 PNG）",
                        "   {} ({pngs} PNGs)",
                        p.display()
                    ));
                }
                Ok(m) => lines.push(format!(
                    "   {}  {:.1} MB",
                    p.file_name().unwrap_or_default().to_string_lossy(),
                    m.len() as f64 / (1024.0 * 1024.0)
                )),
                Err(_) => lines.push(tr!(
                    "   {}  未生成",
                    "   {}  not created",
                    p.file_name().unwrap_or_default().to_string_lossy()
                )),
            }
        }
        for l in lines {
            self.log("INFO", l);
        }
    }

    fn on_cli_event(&mut self, idx: usize, ev: subvox::supes::runner::event::CliEvent) {
        use subvox::supes::runner::event::CliEvent as E;
        match ev {
            E::PhaseBegin { label, total } => {
                self.phase = label.clone();
                self.phase_label = label.clone();
                self.phase_total = total;
                if let Some(JobState::Running { phase, progress }) =
                    self.queue.jobs.get_mut(idx).map(|j| &mut j.state)
                {
                    *phase = label;
                    *progress = Some(0.0);
                }
            }
            E::Progress {
                done,
                total,
                percent,
            } => {
                // 带上 done/total：长任务里"523/745 个 Epoch"比"70%"更能让人
                // 估出还要多久，也能看出总量是否符合预期
                if total > 0 {
                    self.phase_total = total;
                    if !self.phase_label.is_empty() {
                        self.phase = format!("{} {done}/{total}", self.phase_label);
                    }
                }
                if let Some(JobState::Running { progress, .. }) =
                    self.queue.jobs.get_mut(idx).map(|j| &mut j.state)
                {
                    *progress = Some((percent / 100.0).clamp(0.0, 1.0));
                }
            }
            E::PhaseEnd => {
                self.phase.clear();
                self.phase_label.clear();
            }
            E::Log { level, msg } => self.log(&level, msg),
            // CLI 自报的耗时不含进程启动与文件系统开销，比 GUI 的墙钟更贴近
            // "编码本身花了多久"，记下来覆盖掉墙钟值
            E::Done { elapsed, .. } => self.cli_elapsed = Some(elapsed),
        }
    }
}

impl App {
    /// 外部送来的路径（拖入窗口、命令行传入）。编码进行中不改队列。
    pub fn accept_paths(&mut self, paths: Vec<PathBuf>) {
        if self.is_running() {
            // 跑着的时候不改队列（后台线程按下标认任务），但不能一声不吭地吞掉
            self.log(
                "WARN",
                t(
                    "编码进行中，拖入的文件没有加入列表——结束后再拖一次即可",
                    "Encoding in progress; dropped files were not added — drop them again when it finishes",
                ),
            );
        } else {
            self.add_paths(paths);
        }
    }

    /// 拖入的分割来源（MPLS / m2ts / 原盘目录）。编码进行中不改设定。
    pub fn accept_split_sources(&mut self, sources: Vec<PathBuf>) {
        if self.is_running() {
            self.log(
                "WARN",
                t(
                    "编码进行中，拖入的分割来源没有采用——结束后再拖一次即可",
                    "Encoding in progress; the dropped split source was not used — drop it again when it finishes",
                ),
            );
        } else {
            self.set_split_sources(sources);
        }
    }

    /// 每帧调用：收后台消息。不管本页是否正在显示。
    pub fn poll(&mut self) {
        self.pump();
    }

    /// 整批进度（`0.0..=1.0`），侧栏上的小进度用。
    pub fn overall(&self) -> f32 {
        self.queue.overall()
    }

    /// 画本页。须在外壳的标题栏与侧栏之后调用，余下的区域都归本页。
    #[allow(dead_code)]
    pub fn show(&mut self, ctx: &egui::Context) {
        self.show_content(ctx);
    }

    /// 页面主体（不含大标题）。统一处理页把它嵌在自己的类型切换条下面。
    pub fn show_content(&mut self, ctx: &egui::Context) {
        // 声明顺序决定从外到内：底栏最下，往上依次是日志、编码选项，中间剩下的
        // 空间归文件列表。参数与底栏**各占一个独立面板**，不与文件列表共用
        // CentralPanel——早先挤在一起，窗口一小或日志一拉高，参数就被压没了。
        //
        // 文件列表、编码选项、日志各是一张带边框的卡片（卡片由各模块自己画），
        // 面板本身透明，只留出卡片之间的缝（`theme::GAP`），缝里露出窗口底色。
        // 面板 id 带页名前缀：两页的日志高度各记各的。
        use ui::theme::{self, GAP, PAGE_LEFT as L, PAGE_MARGIN as M};
        theme::page_header(ctx, "supes", t("字幕编码", "Encode"));
        egui::TopBottomPanel::bottom("supes_action")
            .show_separator_line(false)
            .frame(theme::gap(L, M, GAP / 2, M))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| action_bar::show(self, ui, ctx))
            });
        egui::TopBottomPanel::bottom("supes_log")
            .resizable(true)
            // 平时只要能看见最近几行就够，出问题再往上拖
            .default_height(126.0)
            .min_height(72.0)
            .show_separator_line(false)
            .frame(theme::gap(L, M, GAP / 2, GAP / 2))
            .show(ctx, |ui| {
                ui::anim::enter(ui, |ui| log_panel::show(self, ui))
            });
        egui::TopBottomPanel::bottom("supes_options")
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

/// 识别分割来源：摘要、片段名（含多角度片段，按播放顺序去重——输出文件就是这些）、
/// 给日志的说明。
fn recognize(
    sources: &[PathBuf],
    playlist: Option<&str>,
) -> Result<(SplitRecognized, Vec<String>, Vec<String>), String> {
    let l = subvox::bdmv::load(sources, playlist)?;
    let seg = &l.segmentation;
    let secs = seg.total_frames() * seg.rate.den / seg.rate.num;
    let summary = tr!(
        "{} · {} 段 · {} fps · {}:{:02}:{:02}",
        "{} · {} clips · {} fps · {}:{:02}:{:02}",
        seg.source,
        seg.segments.len(),
        seg.rate,
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    );
    let mut clips: Vec<String> = Vec::new();
    for s in &seg.segments {
        for c in std::iter::once(&s.clip).chain(&s.angles) {
            if !clips.contains(c) {
                clips.push(c.clone());
            }
        }
    }
    let r = SplitRecognized {
        summary,
        candidates: l
            .candidates
            .iter()
            .take(12)
            .map(|c| (c.name().to_string(), c.describe()))
            .collect(),
        playlist: match &seg.source {
            subvox::bdmv::Source::Playlist(name) => Some(name.clone()),
            _ => None,
        },
        fps: seg.rate.exact(),
    };
    Ok((r, clips, l.notes))
}
