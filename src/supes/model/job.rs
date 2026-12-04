// SPDX-License-Identifier: GPL-3.0-or-later
//! 任务项：列表里的一行。
//!
//! 一个 [`Job`] = 一个输入 BDNXML + 它的元数据 + 它的执行状态。
//! 队列本身（顺序、去重、进度汇总）在 [`JobQueue`]。

use crate::i18n::t;
use crate::supes::model::bdn::{self, BdnInfo};
use crate::supes::model::options::{InputKind, Options, Output};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 任务状态。
#[derive(Debug, Clone, PartialEq)]
pub enum JobState {
    /// 在队列里等着
    Pending,
    /// 正在执行（`0.0..=1.0`，`None` 表示阶段未知总量）
    Running {
        phase: String,
        progress: Option<f32>,
    },
    /// 成功（耗时秒）
    Done { elapsed: f64 },
    /// 失败（原因）
    Failed { reason: String },
    /// 被用户终止
    Cancelled,
}

impl JobState {
    pub fn label(&self) -> String {
        match self {
            Self::Pending => t("等待中", "Pending").into(),
            Self::Running { phase, progress } => match progress {
                Some(p) => format!("{phase} {:.0}%", p * 100.0),
                None => phase.clone(),
            },
            Self::Done { elapsed } => crate::tr!("完成 {elapsed:.1}s", "Done {elapsed:.1}s"),
            Self::Failed { reason } => crate::tr!("失败：{reason}", "Failed: {reason}"),
            Self::Cancelled => t("已终止", "Cancelled").into(),
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Done { .. } | Self::Failed { .. } | Self::Cancelled
        )
    }
}

/// 列表里的一行。
#[derive(Debug, Clone)]
pub struct Job {
    pub input: PathBuf,
    pub info: BdnInfo,
    pub state: JobState,
}

impl Job {
    /// 读入一个文件并嗅探表头。
    pub fn load(input: PathBuf) -> Self {
        let info = bdn::sniff(&input);
        Self {
            input,
            info,
            state: JobState::Pending,
        }
    }

    /// 显示用的文件名。
    pub fn file_name(&self) -> String {
        self.input
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// 本任务的输出目录：界面上指定了就用指定的；**留空就写在源文件旁边**。
    ///
    /// 留空时各文件各回各的目录——从几个文件夹拖进来的一批，产物不会全挤到
    /// 第一个文件的目录里去。输出框的提示文字说的就是这条规则。
    pub fn output_dir(&self, out_dir: Option<&Path>) -> PathBuf {
        match out_dir {
            Some(d) => d.to_path_buf(),
            None => self
                .input
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
        }
    }

    /// 输出基名：**沿用输入文件的主干名**，放到输出目录下（见 [`Self::output_dir`]）。
    ///
    /// CLI 会自己补 `.sup` / `.pes` / `.pes.mui`，所以这里只给到不带扩展名的
    /// 基路径。批量时各文件因此互不覆盖，用户也不必逐个起名。
    ///
    /// 主干名是**原样**拼过去的（`OsStr`，不过 `String`）：产出文件要跟着输入名
    /// 走，而输入名可能是任何语言、甚至不是合法 Unicode——有损转换会把「成品」变成
    /// 另一个名字，跟源文件再也对不上号。见 `model::options` 模块头。
    pub fn output_base(&self, out_dir: Option<&Path>) -> PathBuf {
        let dir = self.output_dir(out_dir);
        match self.input.file_stem() {
            Some(stem) => dir.join(stem),
            None => dir.join("output"),
        }
    }

    /// 输入种类（BDN+XML / SUP / PES+MUI）。
    pub fn kind(&self) -> InputKind {
        InputKind::of(&self.input)
    }

    /// 当前产出设定对这个任务成立吗（不成立时的原因给界面）。
    pub fn check(&self, opts: &Options) -> Result<(), &'static str> {
        opts.output.check(
            self.kind(),
            opts.tone != crate::supes::model::options::ToneMode::Off,
            opts.split.active(),
        )
    }

    /// CLI 对这个任务**实际会写出**的文件。
    ///
    /// BDN+XML 产出写成一个**目录**（输出基名），里面是 XML 与逐帧 PNG——这里只列
    /// XML（PNG 数量随内容而定，列出来也没法核对）。SUP / PES 还原出的 XML 以输入
    /// 主干名命名；BDN+XML 另存的沿用输入的文件名。
    ///
    /// 规则必须和 CLI 的 `derive_output_paths` 逐字一致：先剥掉末尾的
    /// `.sup` / `.pes` / `.mui`（大小写不敏感、可叠加），再**追加**扩展名。
    /// 早先这里用 `with_extension`——它会**替换**最后一个扩展名：
    /// `GUOPEI.FT.xml` 的产物是 `GUOPEI.FT.sup`，界面却去找 `GUOPEI.sup`，
    /// 于是明明生成了的文件被报成"未生成"。
    ///
    /// 分割时输出基名是一个**目录**，里面每个片段一组：`<片段>.pes` / `.pes.mui` / `.sup`。
    pub fn output_files(&self, out_dir: Option<&Path>, opts: &Options) -> Vec<PathBuf> {
        let mut base = self.output_base(out_dir);
        if opts.split.active() {
            let mut files = Vec::new();
            for c in &opts.split.clips {
                for ext in opts.output.extensions() {
                    files.push(base.join(format!("{c}.{ext}")));
                }
            }
            return files;
        }
        if opts.output == Output::Bdn {
            let name = if self.kind() == InputKind::Xml {
                self.input.file_name().unwrap_or_default().to_os_string()
            } else {
                let mut xml = self.input.file_stem().unwrap_or_default().to_os_string();
                xml.push(".xml");
                xml
            };
            return vec![base.join(name)];
        }
        while base.extension().is_some_and(|e| {
            ["sup", "pes", "mui"]
                .iter()
                .any(|k| e.eq_ignore_ascii_case(k))
        }) {
            base = base.with_extension("");
        }
        opts.output
            .extensions()
            .iter()
            .map(|ext| {
                let mut name: OsString = base.as_os_str().to_os_string();
                name.push(".");
                name.push(ext);
                PathBuf::from(name)
            })
            .collect()
    }
}

/// 任务队列。
#[derive(Debug, Default)]
pub struct JobQueue {
    pub jobs: Vec<Job>,
    /// 正在执行的下标。
    pub running: Option<usize>,
}

impl JobQueue {
    /// 批量加入，**按路径去重**。
    ///
    /// 重复拖入同一个文件是很常见的误操作；静默跳过比弹窗打断顺手。
    /// 返回实际新增的数量，供界面提示。
    pub fn add_all(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut n = 0;
        for p in paths {
            if !is_input(&p) || self.jobs.iter().any(|j| j.input == p) {
                continue;
            }
            self.jobs.push(Job::load(p));
            n += 1;
        }
        n
    }

    /// 把所有未完成的任务重置为等待中（"开始任务"时调用）。
    ///
    /// 已完成的保持原状：重跑一批文件时通常只想补跑失败的那几个，
    /// 把成功的也清零会让人分不清这轮到底跑了什么。
    pub fn reset_unfinished(&mut self) {
        for j in &mut self.jobs {
            if !matches!(j.state, JobState::Done { .. }) {
                j.state = JobState::Pending;
            }
        }
    }

    /// 整体进度：已完成数 / 总数，加上当前任务的小数进度。
    pub fn overall(&self) -> f32 {
        if self.jobs.is_empty() {
            return 0.0;
        }
        let done = self.jobs.iter().filter(|j| j.state.is_terminal()).count() as f32;
        let cur = match self.running.and_then(|i| self.jobs.get(i)) {
            Some(Job {
                state:
                    JobState::Running {
                        progress: Some(p), ..
                    },
                ..
            }) => *p,
            _ => 0.0,
        };
        ((done + cur) / self.jobs.len() as f32).clamp(0.0, 1.0)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let done = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Done { .. }))
            .count();
        let failed = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state, JobState::Failed { .. }))
            .count();
        (done, failed, self.jobs.len())
    }
}

/// 是否是能处理的输入：`.xml`（BDN+XML，编码）或 `.sup` / `.pes`（转换），
/// 大小写不敏感。
///
/// 拖入一整个文件夹时会混进 PNG，逐个过滤掉而不是报错——用户拖的是"素材
/// 目录"，意思很清楚。
pub fn is_input(p: &Path) -> bool {
    p.extension().is_some_and(|e| {
        ["xml", "sup", "pes"]
            .iter()
            .any(|k| e.eq_ignore_ascii_case(k))
    })
}

/// 能当分割来源的路径：`.mpls` / `.m2ts` / `.clpi`，或原盘（含 `BDMV`）目录。
pub fn is_split_source(p: &Path) -> bool {
    let ext_ok = p.extension().is_some_and(|e| {
        ["mpls", "m2ts", "clpi"]
            .iter()
            .any(|k| e.eq_ignore_ascii_case(k))
    });
    ext_ok || (p.is_dir() && crate::bdmv::disc::find_bdmv(p).is_some())
}

/// 展开拖入的路径：目录取其中一层的 `.xml` / `.sup` / `.pes`，文件直接返回。
pub fn expand_dropped(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut found: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|q| is_input(q))
                    .collect();
                found.sort();
                out.extend(found);
            }
        } else {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str) -> Job {
        Job {
            input: PathBuf::from(name),
            info: Default::default(),
            state: JobState::Pending,
        }
    }

    /// 分割：输出基名是目录，每个片段一组文件，按播放顺序。
    #[test]
    fn test_split_output_files() {
        let mut o = opts(Output::Pes);
        o.split.enabled = true;
        o.split.sources = vec![PathBuf::from("D:/盘")];
        o.split.clips = vec!["00023".into(), "00025".into(), "00024".into()];
        let files = job("D:/a/chs.sup").output_files(Some(Path::new("E:/out")), &o);
        let names: Vec<String> = files
            .iter()
            .map(|p| p.strip_prefix("E:/out/chs").unwrap().display().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "00023.pes",
                "00023.pes.mui",
                "00025.pes",
                "00025.pes.mui",
                "00024.pes",
                "00024.pes.mui"
            ]
        );
    }

    /// 分割来源：播放列表 / 片段文件、原盘目录；字幕文件不算。
    #[test]
    fn test_split_source_detection() {
        let disc = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/supes-core/testdata/bdmv");
        assert!(is_split_source(&disc));
        assert!(is_split_source(Path::new("x/00001.MPLS")));
        assert!(is_split_source(Path::new("x/01088.m2ts")));
        assert!(!is_split_source(Path::new("x/chs.sup")));
        assert!(!is_split_source(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path()
        ));
    }

    #[test]
    fn test_output_base_follows_input_stem() {
        let j = job("D:/素材/001HDR.xml");
        assert_eq!(
            j.output_base(Some(Path::new("E:/out"))),
            PathBuf::from("E:/out/001HDR")
        );
    }

    /// 输出目录留空 = 写在各自源文件旁边（输出框的提示文字承诺的就是这个）。
    #[test]
    fn test_empty_out_dir_means_next_to_source() {
        assert_eq!(
            job("D:/a/片名.xml").output_base(None),
            PathBuf::from("D:/a/片名")
        );
        assert_eq!(
            job("E:/b/片名.xml").output_base(None),
            PathBuf::from("E:/b/片名"),
            "不同目录的文件各回各的目录"
        );
    }

    /// 批量时各文件不得互相覆盖——输出名必须各不相同。
    #[test]
    fn test_batch_outputs_are_distinct() {
        let out = Some(Path::new("E:/out"));
        let a = job("D:/a/001.xml").output_base(out);
        let b = job("D:/b/002.xml").output_base(out);
        assert_ne!(a, b);
    }

    fn opts(output: Output) -> Options {
        Options {
            output,
            ..Default::default()
        }
    }

    /// 带点的名字（语言后缀）必须原样保留——CLI 是**追加**扩展名的。
    /// 早先用 `with_extension`，`GUOPEI.FT` 被当成"扩展名 FT"替换掉，
    /// 界面去找 `GUOPEI.sup`，把真实存在的 `GUOPEI.FT.sup` 报成"未生成"。
    #[test]
    fn test_output_files_match_cli_naming() {
        let out = Some(Path::new("E:/out"));
        assert_eq!(
            job("D:/参考样本/GUOPEI.FT.xml").output_files(out, &opts(Output::Both)),
            vec![
                PathBuf::from("E:/out/GUOPEI.FT.sup"),
                PathBuf::from("E:/out/GUOPEI.FT.pes"),
                PathBuf::from("E:/out/GUOPEI.FT.pes.mui"),
            ]
        );
        assert_eq!(
            job("D:/a/chseng.JT.xml").output_files(out, &opts(Output::Sup)),
            vec![PathBuf::from("E:/out/chseng.JT.sup")]
        );
        // 主干名本身以 .sup/.pes 结尾时，CLI 会先剥掉再追加——这里得同样处理
        assert_eq!(
            job("D:/a/片名.PES.xml").output_files(out, &opts(Output::Sup)),
            vec![PathBuf::from("E:/out/片名.sup")]
        );
    }

    /// SUP / PES 输入：编码类与转封装同一种文件名；BDN+XML 是 `<基名目录>/<主干名>.xml`。
    #[test]
    fn test_stream_output_files() {
        let out = Some(Path::new("E:/out"));
        for src in ["D:/src/GUOPEI.FT.sup", "D:/src/GUOPEI.FT.pes"] {
            let j = job(src);
            for o in [Output::Pes, Output::RemuxPes] {
                assert_eq!(
                    j.output_files(out, &opts(o)),
                    vec![
                        PathBuf::from("E:/out/GUOPEI.FT.pes"),
                        PathBuf::from("E:/out/GUOPEI.FT.pes.mui"),
                    ]
                );
            }
            for o in [Output::Sup, Output::RemuxSup] {
                assert_eq!(
                    j.output_files(out, &opts(o)),
                    vec![PathBuf::from("E:/out/GUOPEI.FT.sup")]
                );
            }
            assert_eq!(j.output_files(out, &opts(Output::Both)).len(), 3);
            assert_eq!(
                j.output_files(out, &opts(Output::Bdn)),
                vec![PathBuf::from("E:/out/GUOPEI.FT/GUOPEI.FT.xml")]
            );
        }
    }

    /// BDN+XML 另存：目录是输出基名，XML 沿用输入文件名。
    #[test]
    fn test_bdn_to_bdn_output_files() {
        let out = Some(Path::new("E:/out"));
        assert_eq!(
            job("D:/a/001HDR.xml").output_files(out, &opts(Output::Bdn)),
            vec![PathBuf::from("E:/out/001HDR/001HDR.xml")]
        );
    }

    #[test]
    fn test_add_all_dedupes_and_filters() {
        let mut q = JobQueue::default();
        let n = q.add_all(vec![
            PathBuf::from("a.xml"),
            PathBuf::from("a.xml"),     // 重复
            PathBuf::from("b.XML"),     // 大小写不敏感
            PathBuf::from("c.png"),     // 非 xml
            PathBuf::from("d.SUP"),     // SUP 也收（转换）
            PathBuf::from("e.pes"),     // PES 也收（转换）
            PathBuf::from("e.pes.mui"), // MUI 是 PES 的附属，不单独成任务
        ]);
        assert_eq!(n, 4);
        assert_eq!(q.jobs.len(), 4);
    }

    #[test]
    fn test_reset_keeps_done() {
        let mut q = JobQueue {
            jobs: vec![job("a.xml"), job("b.xml"), job("c.xml")],
            ..Default::default()
        };
        q.jobs[0].state = JobState::Done { elapsed: 1.0 };
        q.jobs[1].state = JobState::Failed { reason: "x".into() };
        q.reset_unfinished();
        assert!(
            matches!(q.jobs[0].state, JobState::Done { .. }),
            "已完成的不该被清零"
        );
        assert_eq!(q.jobs[1].state, JobState::Pending);
        assert_eq!(q.jobs[2].state, JobState::Pending);
    }

    #[test]
    fn test_overall_progress() {
        let mut q = JobQueue {
            jobs: vec![job("a.xml"), job("b.xml")],
            ..Default::default()
        };
        assert_eq!(q.overall(), 0.0);
        q.jobs[0].state = JobState::Done { elapsed: 1.0 };
        assert_eq!(q.overall(), 0.5);
        q.running = Some(1);
        q.jobs[1].state = JobState::Running {
            phase: "编码".into(),
            progress: Some(0.5),
        };
        assert_eq!(q.overall(), 0.75);
    }
}
