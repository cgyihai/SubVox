// SPDX-License-Identifier: GPL-3.0-or-later
//! 任务队列：一个 ASS 文件一条任务，外加它的进度与结果。

use crate::avs::model::subtitle::{self, Format, SubtitleInfo};
use std::path::{Path, PathBuf};

/// 一条任务的状态。
#[derive(Debug, Clone, PartialEq)]
pub enum JobState {
    /// 排队中
    Pending,
    /// 正在渲染
    Running,
    /// 成功，附一句产出摘要
    Done(String),
    /// 失败，附原因
    Failed(String),
    /// 用户终止
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_) | Self::Cancelled)
    }
}

/// 一次渲染任务。
#[derive(Debug, Clone)]
pub struct Job {
    pub input: PathBuf,
    pub info: SubtitleInfo,
    pub state: JobState,
    /// 0.0 ~ 1.0；总量未知时为 `None`，界面画成来回滚动的不确定进度。
    pub progress: Option<f32>,
    /// 当前阶段名，例如 `render` / `merge`。
    pub phase: String,
    /// 最近一次进度里的帧数与速度，给列表显示。
    pub detail: String,
    /// 本任务耗时（秒）。
    pub elapsed: f64,
    /// CLI 报告找不到的 `\1img`～`\4img` 挂图张数（见
    /// `avs::runner::event::missing_images`）。非零时任务虽然完成，画面里会有纯色块。
    pub missing_images: usize,
}

impl Job {
    pub fn new(input: PathBuf) -> Self {
        let info = subtitle::sniff(&input);
        Self {
            input,
            info,
            state: JobState::Pending,
            progress: None,
            phase: String::new(),
            detail: String::new(),
            elapsed: 0.0,
            missing_images: 0,
        }
    }

    /// 列表里显示的文件名。
    pub fn name(&self) -> String {
        self.input
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.input.display().to_string())
    }

    /// 这个字幕的产物目录。
    ///
    /// 界面靠它做"打开输出"，所以必须和实际写出的位置一致，写错了按钮就会打开
    /// 一个空目录。两种情况的结构相同，只是同名文件夹挂在哪：
    ///
    /// * `root` 为 `None` —— CLI 的默认，挂在字幕自己所在的目录下。
    /// * `root` 为 `Some` —— 挂在这个统一根目录下。
    pub fn output_dir(&self, root: Option<&Path>) -> PathBuf {
        let stem = self.input.file_stem().unwrap_or_default();
        match root {
            Some(root) => root.join(stem),
            None => self
                .input
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(stem),
        }
    }

    /// 重新排队（用于"重跑"）。
    pub fn reset(&mut self) {
        self.state = JobState::Pending;
        self.progress = None;
        self.phase.clear();
        self.detail.clear();
        self.elapsed = 0.0;
    }
}

/// 队列。只是一个 `Vec` 加几个约定，独立于界面便于单测。
#[derive(Debug, Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
}

impl Queue {
    /// 加入若干路径，忽略不是字幕的与已在列表里的。
    ///
    /// 返回真正加进去的条数——界面据此提示"已忽略 N 个重复/不支持的文件"。
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut added = 0;
        for path in paths {
            if path.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&path) {
                    let mut nested: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_file())
                        .collect();
                    nested.sort();
                    added += self.add(nested);
                }
                continue;
            }
            if !is_subtitle(&path) || self.jobs.iter().any(|j| j.input == path) {
                continue;
            }
            self.jobs.push(Job::new(path));
            added += 1;
        }
        added
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.jobs.len() {
            self.jobs.remove(index);
        }
    }

    /// 清掉已完成的，保留还没跑或失败的。
    pub fn clear_finished(&mut self) {
        self.jobs.retain(|j| !matches!(j.state, JobState::Done(_)));
    }

    /// 待跑任务的下标。
    pub fn pending(&self) -> Vec<usize> {
        self.jobs
            .iter()
            .enumerate()
            .filter(|(_, j)| j.state == JobState::Pending)
            .map(|(i, _)| i)
            .collect()
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let done = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Done(_)))
            .count();
        let failed = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Failed(_) | JobState::Cancelled))
            .count();
        (self.jobs.len(), done, failed)
    }
}

/// 只收字幕文件。大小写不敏感：资源管理器里 `.ASS` 很常见。
pub fn is_subtitle(path: &Path) -> bool {
    Format::of(path).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ass(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bdnify-gui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(
            &path,
            "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,x\n",
        )
        .unwrap();
        path
    }

    #[test]
    fn test_only_subtitles_are_accepted() {
        assert!(is_subtitle(Path::new("a.ass")));
        assert!(is_subtitle(Path::new("a.ASS")));
        assert!(is_subtitle(Path::new("a.ssa")));
        assert!(is_subtitle(Path::new("a.srt")));
        assert!(is_subtitle(Path::new("a.SRT")));
        assert!(!is_subtitle(Path::new("a.sub")));
        assert!(!is_subtitle(Path::new("a")));
    }

    #[test]
    fn test_duplicates_are_not_added_twice() {
        let path = temp_ass("dup.ass");
        let mut q = Queue::default();
        assert_eq!(q.add([path.clone()]), 1);
        assert_eq!(q.add([path.clone()]), 0);
        assert_eq!(q.jobs.len(), 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn test_non_subtitles_are_ignored() {
        let mut q = Queue::default();
        assert_eq!(
            q.add([PathBuf::from("note.txt"), PathBuf::from("clip.mkv")]),
            0
        );
        assert!(q.jobs.is_empty());
    }

    /// 输出目录的规则必须与 CLI 一致，否则"打开输出目录"会开到空文件夹。
    #[test]
    fn test_default_output_dir_matches_the_cli_rule() {
        let job = Job {
            input: PathBuf::from("D:/subs/episode.ass"),
            info: SubtitleInfo::default(),
            state: JobState::Pending,
            progress: None,
            phase: String::new(),
            detail: String::new(),
            elapsed: 0.0,
            missing_images: 0,
        };
        assert_eq!(job.output_dir(None), PathBuf::from("D:/subs/episode"));
        // 统一根目录下仍是同名文件夹，只是换了个地方挂
        assert_eq!(
            job.output_dir(Some(Path::new("D:/桌面"))),
            PathBuf::from("D:/桌面/episode")
        );
        assert_eq!(job.name(), "episode.ass");
    }

    #[test]
    fn test_pending_and_counts_track_state() {
        let a = temp_ass("a.ass");
        let b = temp_ass("b.ass");
        let mut q = Queue::default();
        q.add([a.clone(), b.clone()]);
        assert_eq!(q.pending(), vec![0, 1]);

        q.jobs[0].state = JobState::Done("ok".into());
        q.jobs[1].state = JobState::Failed("boom".into());
        assert!(q.pending().is_empty());
        assert_eq!(q.counts(), (2, 1, 1));

        q.clear_finished();
        assert_eq!(q.jobs.len(), 1, "失败的要留下来，用户还想重跑");

        q.jobs[0].reset();
        assert_eq!(q.jobs[0].state, JobState::Pending);
        for p in [a, b] {
            let _ = std::fs::remove_file(p);
        }
    }
}
