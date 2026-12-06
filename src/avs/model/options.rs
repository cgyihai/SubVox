// SPDX-License-Identifier: GPL-3.0-or-later
//! 渲染选项 ↔ CLI 参数。
//!
//! 本文件是**参数的唯一真相源**：界面上的每一个控件、预览框里显示的那行命令、
//! 以及真正传给子进程的 `Vec<String>`，全都出自 [`Options::to_args`]。
//!
//! 这样做是为了杜绝一类很难查的 bug——界面显示的命令和实际执行的命令不一致，
//! 用户照着预览框排错却查不出问题在哪。
//!
//! ## 这里放哪些参数
//!
//! 凡是会改变产物的，界面上都有，包括 CLI 用 `hide` 从 `--help` 里收起来的那
//! 几项——隐藏只是不在帮助里列出，参数一直可用。
//!
//! 不放的只有一类：**选了也只有一个合理答案的**。AVS 脚本的落点跟着输出走，
//! 字符集对 Unicode 字幕永远是 DEFAULT，编码线程与任务数只影响快慢不影响字节。
//! 这些在 CLI 侧也已经不是选项，摆出来只会让人以为有什么可调。
//!
//! ## 只发非默认值
//!
//! [`Options::to_args`] 只把与 CLI 默认值不同的项写进命令。预览框因此短得能一
//! 眼看完，复制出去也就是一条最小可复现命令。

use crate::i18n::t;
use std::path::{Path, PathBuf};

/// 位图布局。对应 CLI 的 `--image-mode`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMode {
    /// 默认：裁剪为最多两个分离的 Graphic。
    DualWindow,
    /// 每张图都是整个画布，不裁剪。
    FullFrame,
}

impl ImageMode {
    pub const ALL: [Self; 2] = [Self::DualWindow, Self::FullFrame];

    pub fn as_arg(self) -> &'static str {
        match self {
            Self::DualWindow => "dual-window",
            Self::FullFrame => "full-frame",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DualWindow => t("双窗口分割 · 默认", "Dual window · default"),
            Self::FullFrame => t("全屏帧", "Full frame"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::DualWindow => t(
                "裁剪出最多两个分离区域，PNG 最小，蓝光制作软件期望的形态",
                "Crop to at most two separate regions: smallest PNGs, the form Blu-ray authoring tools expect",
            ),
            Self::FullFrame => t(
                "每个不同的位图写一张画布大小的图，文件大但不做任何裁剪",
                "Write each distinct bitmap as a full-canvas image: larger files, no cropping",
            ),
        }
    }
}

/// 蓝光流输出。对应 CLI 的 `--pgs`。
///
/// 只管**额外**编码哪些蓝光流。BDN XML + PNG 是主产物，选哪一档都照写不误——
/// 包括「关闭」：关的是蓝光流，不是产物。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgsTarget {
    Off,
    Sup,
    Pes,
    All,
}

impl PgsTarget {
    pub const ALL: [Self; 4] = [Self::Off, Self::Sup, Self::All, Self::Pes];

    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Sup => "sup",
            Self::Pes => "pes",
            Self::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => t("关闭", "Off"),
            Self::Sup => "SUP",
            Self::All => t("SUP + PES + MUI · 默认", "SUP + PES + MUI · default"),
            Self::Pes => t("仅 PES + MUI", "PES + MUI only"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Off => t(
                "只要 BDN XML + PNG。蓝光流编码在一部长片上要好几分钟，不需要就别等",
                "BDN XML + PNG only. Encoding Blu-ray streams takes minutes on a feature — skip it if not needed",
            ),
            Self::Sup => t(
                "宽松整形：原时间码、不延迟、不丢事件，照搬字幕。适合 MKV / tsMuxeR，不保证满足蓝光制作约束",
                "Relaxed shaping: original timecodes, no delays, no dropped events. For MKV / tsMuxeR; not guaranteed to meet Blu-ray authoring limits",
            ),
            Self::All => t(
                "两个流都按 PG 解码器模型严格整形，SUP 也因此合规。蓝光原盘用这个",
                "Both streams strictly shaped to the PG decoder model, so the SUP is compliant too. Use this for Blu-ray discs",
            ),
            Self::Pes => t(
                "只写严格整形的 PES + MUI，不写 SUP",
                "Write only the strictly shaped PES + MUI, no SUP",
            ),
        }
    }
}

/// PGS 色彩矩阵。对应 CLI 的 `--pgs-matrix`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgsMatrix {
    Auto,
    Bt601,
    Bt709,
    Bt2020,
}

impl PgsMatrix {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Bt601, Self::Bt709, Self::Bt2020];

    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bt601 => "601",
            Self::Bt709 => "709",
            Self::Bt2020 => "2020",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t("自动 · 默认", "Auto · default"),
            Self::Bt601 => "601 · SD",
            Self::Bt709 => "709 · HD",
            Self::Bt2020 => "2020 · UHD",
        }
    }
}

/// 进度条模式。对应 CLI 的 `--progress`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressMode {
    Auto,
    Off,
}

impl ProgressMode {
    pub const ALL: [Self; 2] = [Self::Auto, Self::Off];

    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t("开 · 默认", "On · default"),
            Self::Off => t("关", "Off"),
        }
    }
}

/// BDN 视频格式。名字同时决定渲染画布尺寸。
pub const VIDEO_FORMATS: [(&str, u32, u32); 8] = [
    ("480i", 720, 480),
    ("480p", 720, 480),
    ("576i", 720, 576),
    ("576p", 720, 576),
    ("720p", 1_280, 720),
    ("1080i", 1_920, 1_080),
    ("1080p", 1_920, 1_080),
    ("2160p", 3_840, 2_160),
];

/// 常用帧率。`--fps` 仍可自由输入分数或小数。
pub const FRAME_RATES: [(&str, &str); 7] = [
    ("24000/1001", "23.976"),
    ("24", "24"),
    ("25", "25 · PAL"),
    ("30000/1001", "29.97"),
    ("50", "50"),
    ("60000/1001", "59.94"),
    ("60", "60"),
];

/// 一次渲染的全部选项，一一对应 CLI 的调用参数。
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    // —— 输入输出 ——
    /// 统一输出根目录，**直接就是输入框里的那串字**。留空即沿用 CLI 的默认：
    /// 写到每个字幕自己所在的目录。
    ///
    /// 存字符串而不是 `PathBuf`，是因为它是个可以随手编辑的输入框：用户打到
    /// 一半的路径不该被当成一个"当前设置"，也不该在每次按键时被规范化。要拿
    /// 路径用 [`Options::output_root_path`]。
    ///
    /// 设了之后**每个字幕仍各自建同名文件夹**，只是这些文件夹改挂在这个根下：
    /// 根设成桌面时，`001.ass` 的产物进 `桌面/001/`。产物必须分目录装，因为
    /// PNG 以源帧号命名，在单个字幕内唯一但跨字幕不唯一，平铺会互相覆盖。
    pub output_root: String,
    /// `--vsfiltermod-dll`，留空则先找 exe 旁边 `csri/` 目录里的渲染器库，
    /// 再兼容旧版 exe 同目录布局（见 `locate::DLL_NAMES`）。
    pub vsfiltermod_dll: Option<PathBuf>,
    /// `--overwrite`
    pub overwrite: bool,

    // —— 画布与时间 ——
    /// `-v/--video-format`，同时决定画布尺寸。
    pub video_format: String,
    /// `-f/--fps`
    pub fps: String,

    // —— BDN 语义 ——
    /// `-l/--language`：写进 BDN 的 Language Code。
    ///
    /// 默认 `zho`——这个程序做的是中文字幕。CLI 那边默认仍是 `und`（未声明），
    /// 所以命令里会看到 `--language zho`，不是偷偷改行为。
    pub language: String,
    /// `-n/--name`：写进 BDN 的 `<Name Title>`。
    ///
    /// Scenarist 拿它当导入素材名（后面还会拼上 `_语种`）。留空则 CLI 用
    /// 输出文件名——与 Scenarist 对缺省 Title 的回退规则一致。
    pub title: String,
    /// `--image-mode`
    pub image_mode: ImageMode,
    /// `-p/--palette`：索引 PNG（带 tRNS），关掉则写 RGBA。
    pub palette: bool,

    // —— 蓝光流 ——
    /// `--pgs`
    pub pgs: PgsTarget,
    /// `--pgs-matrix`
    pub pgs_matrix: PgsMatrix,

    // —— 性能 ——
    /// `--render-workers`：0 常驻动态调度，1 单一调度。
    pub render_workers: usize,
    /// `--static-reuse`：静止段复用同一张位图。
    pub static_reuse: bool,

    // —— 进度 ——
    /// `--progress`
    pub progress: ProgressMode,
}

impl Default for Options {
    /// 与 CLI 的默认值逐项一致。[`Options::to_args`] 靠这份默认值判断
    /// 哪些参数不必写进命令。
    fn default() -> Self {
        Self {
            output_root: String::new(),
            vsfiltermod_dll: None,
            overwrite: true,
            video_format: "1080p".into(),
            fps: "24000/1001".into(),
            language: "zho".into(),
            title: String::new(),
            image_mode: ImageMode::DualWindow,
            palette: true,
            // 默认就把 SUP 与 PES+MUI 都出齐：Scenarist 直接吃这一对，
            // 只想要其中一个时在「蓝光流」里改小即可。
            pgs: PgsTarget::All,
            pgs_matrix: PgsMatrix::Auto,
            render_workers: 0,
            static_reuse: true,
            progress: ProgressMode::Auto,
        }
    }
}

/// CLI 的默认值，用来判断某项是否需要显式写进命令。
///
/// **这里写的必须是 CLI 自己的默认值，不是界面的。** 两处不同：
///
/// * `overwrite`：CLI 默认不覆盖，GUI 默认覆盖——在图形界面里重跑同一个文件是
///   再普通不过的操作，每次都因为"文件已存在"失败只会让人恼火。
/// * `language`：CLI 默认 `und`（未声明），GUI 默认 `zho`——这个程序做的是中文
///   字幕。
/// * `pgs`：CLI 默认 `sup`，GUI 默认 `all`（SUP + PES + MUI）——界面主产物是
///   Scenarist 能直接导入的那一对，默认就把两条流都出齐；只想要其中一个时可以
///   在「蓝光流」里改小。
///
/// 三处差异都体现在命令里（会看到 `--overwrite`、`--language zho`、`--pgs all`），
/// 不是偷偷改行为。反过来说，要是这里跟着界面一起写，`to_args` 就会认为"和默认
/// 一样，不必发"，CLI 于是用回它自己的默认——界面显示"SUP + PES + MUI"、却只
/// 编出一条 SUP。
fn cli_defaults() -> Options {
    Options {
        overwrite: false,
        language: "und".into(),
        pgs: PgsTarget::Sup,
        ..Options::default()
    }
}

impl Options {
    /// 输入框里那串字当成路径。全空白等于没填。
    pub fn output_root_path(&self) -> Option<PathBuf> {
        let text = self.output_root.trim();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// 这个字幕的产物目录。
    ///
    /// 没设根目录时返回 `None`，让 CLI 用它自己的规则（字幕同目录下的同名
    /// 文件夹）；设了就把同名文件夹挂到根下。两条路的目录结构是一样的。
    pub fn output_dir_for(&self, input: &Path) -> Option<PathBuf> {
        let root = self.output_root_path()?;
        let stem = input.file_stem()?;
        Some(root.join(stem))
    }

    /// 组装 `render-ass` 的完整参数表（不含可执行文件本身）。
    pub fn to_args(&self, input: &Path) -> Vec<String> {
        let mut a = vec!["render-ass".to_string(), input.display().to_string()];
        if let Some(dir) = self.output_dir_for(input) {
            let stem = input.file_stem().unwrap_or_default().to_string_lossy();
            a.push("-o".into());
            a.push(dir.join(format!("{stem}.xml")).display().to_string());
        }
        self.push_common(&mut a);
        self.push_logging(&mut a);
        a
    }

    /// 命令里除子命令与输入之外的部分。
    fn push_common(&self, a: &mut Vec<String>) {
        let d = cli_defaults();

        if let Some(p) = &self.vsfiltermod_dll {
            a.push("--vsfiltermod-dll".into());
            a.push(p.display().to_string());
        }
        push_ne(a, "--render-workers", self.render_workers, d.render_workers);
        push_ne_str(a, "--fps", &self.fps, &d.fps);
        push_ne_str(a, "--language", &self.language, &d.language);
        push_ne_str(a, "--name", self.title.trim(), &d.title);
        push_ne_str(a, "--video-format", &self.video_format, &d.video_format);
        push_ne_str(a, "--pgs", self.pgs.as_arg(), d.pgs.as_arg());
        push_ne_str(
            a,
            "--pgs-matrix",
            self.pgs_matrix.as_arg(),
            d.pgs_matrix.as_arg(),
        );
        push_bool_ne(a, "--palette", self.palette, d.palette);
        push_ne_str(
            a,
            "--image-mode",
            self.image_mode.as_arg(),
            d.image_mode.as_arg(),
        );
        push_bool_ne(a, "--static-reuse", self.static_reuse, d.static_reuse);
        if self.overwrite {
            a.push("--overwrite".into());
        }
    }

    /// `--log-format json` 是**固定加上**的：GUI 靠它拿进度、计划与汇总。
    /// 它不作为可调项暴露，否则日志面板会失灵。
    fn push_logging(&self, a: &mut Vec<String>) {
        let d = cli_defaults();
        push_ne_str(a, "--progress", self.progress.as_arg(), d.progress.as_arg());
        a.push("--log-format".into());
        a.push("json".into());
    }

    /// 预览用的单行命令（与 [`Self::to_args`] 同源，含空格的词加引号）。
    pub fn preview(&self, exe: &Path, input: &Path) -> String {
        command_line(exe, &self.to_args(input))
    }

    /// `--video-format` 对应的画布尺寸。
    pub fn raster(&self) -> Option<(u32, u32)> {
        VIDEO_FORMATS
            .iter()
            .find(|(name, _, _)| name.eq_ignore_ascii_case(&self.video_format))
            .map(|&(_, w, h)| (w, h))
    }

    /// 开跑之前能在本地查出来的问题。
    ///
    /// 这些校验 CLI 自己也会做，在这里重做一遍只是为了**早点说**——渲染一部电影
    /// 要几分钟，没必要等它跑到写文件才发现画布尺寸对不上。
    pub fn problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.raster().is_none() {
            v.push(crate::tr!(
                "未知的视频格式 {}",
                "Unknown video format {}",
                self.video_format
            ));
        }
        if self.fps.trim().is_empty() {
            v.push(t("帧率不能为空", "Frame rate cannot be empty").into());
        }
        // 根目录只在**填了却不是个目录**时才算问题：留空是默认行为，不是错误。
        if let Some(root) = self.output_root_path() {
            if root.exists() && !root.is_dir() {
                v.push(crate::tr!(
                    "输出位置不是文件夹：{}",
                    "Output location is not a folder: {}",
                    root.display()
                ));
            }
        }
        v
    }
}

fn push_ne<T: PartialEq + ToString>(a: &mut Vec<String>, flag: &str, value: T, default: T) {
    if value != default {
        push_value(a, flag, &value.to_string());
    }
}

fn push_ne_str(a: &mut Vec<String>, flag: &str, value: &str, default: &str) {
    if value != default {
        push_value(a, flag, value);
    }
}

/// 写一个 `--flag value` 对。
///
/// 负数必须写成 `--flag=-2`：分开传时 clap 会把 `-2` 当成另一个开关，报
/// `unexpected argument '-2' found` 而不是把它当值。位置偏移和时间码偏移都可能
/// 是负的，所以这不是理论问题。
fn push_value(a: &mut Vec<String>, flag: &str, value: &str) {
    if value.starts_with('-') {
        a.push(format!("{flag}={value}"));
    } else {
        a.push(flag.into());
        a.push(value.to_string());
    }
}

/// 布尔开关在 CLI 上是 `--flag true|false`，不是有无即真假。
fn push_bool_ne(a: &mut Vec<String>, flag: &str, value: bool, default: bool) {
    if value != default {
        a.push(flag.into());
        a.push(if value { "true".into() } else { "false".into() });
    }
}

fn command_line(exe: &Path, args: &[String]) -> String {
    let mut s = quote(&exe.display().to_string());
    for t in args {
        s.push(' ');
        s.push_str(&quote(t));
    }
    s
}

fn quote(s: &str) -> String {
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_of(o: &Options) -> Vec<String> {
        o.to_args(Path::new("in.ass"))
    }

    fn has_pair(a: &[String], flag: &str, value: &str) -> bool {
        a.windows(2).any(|w| w[0] == flag && w[1] == value)
    }

    /// 默认值不该往命令里塞冗余开关——用户复制预览命令时看到的越少越清楚。
    ///
    /// 只有三项与 CLI 默认值不同（language / pgs / overwrite），再加上 GUI 必需
    /// 的 `--log-format json`。
    #[test]
    fn test_default_command_is_minimal() {
        let a = args_of(&Options::default());
        assert_eq!(
            a,
            vec![
                "render-ass",
                "in.ass",
                "--language",
                "zho",
                "--pgs",
                "all",
                "--overwrite",
                "--log-format",
                "json"
            ]
        );
    }

    /// 界面默认中文，CLI 默认未声明——这一项必须真的发出去，否则界面显示 zho、
    /// 产物里却写着 und。
    #[test]
    fn test_chinese_language_is_actually_sent() {
        assert_eq!(Options::default().language, "zho");
        assert_eq!(cli_defaults().language, "und");
        assert!(has_pair(&args_of(&Options::default()), "--language", "zho"));
    }

    /// 默认就把两条蓝光流都出齐（SUP + PES + MUI）——与 CLI 的默认 `sup` 不同，
    /// 所以必须真的发出去，否则界面写着「SUP + PES + MUI」、实际只编出一条 SUP。
    #[test]
    fn test_blu_ray_streams_default_to_all_and_the_flag_is_sent() {
        assert_eq!(Options::default().pgs, PgsTarget::All);
        assert_eq!(cli_defaults().pgs, PgsTarget::Sup);
        assert!(has_pair(&args_of(&Options::default()), "--pgs", "all"));

        // 选了别的档就发别的值
        let o = Options {
            pgs: PgsTarget::Off,
            ..Default::default()
        };
        assert!(has_pair(&args_of(&o), "--pgs", "off"));
    }

    /// GUI 靠 `--log-format json` 拿进度，它必须永远在，且只出现一次。
    #[test]
    fn test_json_logging_is_always_present_exactly_once() {
        for o in [
            Options::default(),
            Options {
                pgs: PgsTarget::All,
                render_workers: 4,
                ..Default::default()
            },
        ] {
            let a = args_of(&o);
            assert_eq!(a.iter().filter(|t| *t == "--log-format").count(), 1);
            assert!(has_pair(&a, "--log-format", "json"));
        }
    }

    /// 布尔项在 CLI 上要带显式取值，只写 `--palette` 会被当成 true。
    #[test]
    fn test_booleans_are_sent_with_explicit_values() {
        let a = args_of(&Options {
            palette: false,
            static_reuse: false,
            ..Default::default()
        });
        assert!(has_pair(&a, "--palette", "false"));
        assert!(has_pair(&a, "--static-reuse", "false"));
        // 保持默认的那些一个都不该出现
        assert!(!a.iter().any(|t| t == "--video-format"));
        assert!(!a.iter().any(|t| t == "--fps"));
    }

    /// 每一个字段都必须真的能到达命令行；漏接一个就是界面上调了却没生效。
    #[test]
    fn test_every_field_reaches_the_command_line() {
        let o = Options {
            output_root: "out".into(),
            vsfiltermod_dll: Some(PathBuf::from("V.dll")),
            overwrite: true,
            video_format: "720p".into(),
            fps: "25".into(),
            language: "chi".into(),
            title: "我的标题".into(),
            image_mode: ImageMode::FullFrame,
            palette: false,
            pgs: PgsTarget::All,
            pgs_matrix: PgsMatrix::Bt2020,
            render_workers: 4,
            static_reuse: false,
            progress: ProgressMode::Off,
        };
        let a = args_of(&o);
        for flag in [
            "-o",
            "--vsfiltermod-dll",
            "--overwrite",
            "--video-format",
            "--fps",
            "--language",
            "--name",
            "--image-mode",
            "--palette",
            "--pgs",
            "--pgs-matrix",
            "--render-workers",
            "--static-reuse",
            "--progress",
        ] {
            // 负值走 `--flag=value` 的合并形式，两种都算数到了
            assert!(
                a.iter()
                    .any(|t| t == flag || t.starts_with(&format!("{flag}="))),
                "{flag} 没有出现在命令里"
            );
        }
    }

    /// 统一根目录下，每个字幕仍进自己的同名文件夹——产物不能平铺，
    /// 因为 PNG 以源帧号命名，跨字幕会互相覆盖。
    #[test]
    fn test_output_root_still_gives_each_subtitle_its_own_folder() {
        let o = Options {
            output_root: "D:/桌面".into(),
            ..Default::default()
        };
        assert_eq!(
            o.output_dir_for(Path::new("C:/subs/001.ass")),
            Some(PathBuf::from("D:/桌面/001"))
        );
        assert_eq!(
            o.output_dir_for(Path::new("E:/other/002.ASS")),
            Some(PathBuf::from("D:/桌面/002"))
        );

        let a = o.to_args(Path::new("C:/subs/001.ass"));
        let i = a.iter().position(|t| t == "-o").expect("-o 没传");
        let got = a[i + 1].replace('\\', "/");
        assert!(got.ends_with("D:/桌面/001/001.xml"), "{got}");
    }

    /// 不设根目录就不传 `-o`，让 CLI 用它自己的规则写在字幕旁边。
    ///
    /// 输入框里只剩空格也算没设——否则会拿一个空路径去拼，产物落到盘符根上。
    #[test]
    fn test_no_output_root_leaves_the_cli_default_alone() {
        for text in ["", "   ", "\t"] {
            let o = Options {
                output_root: text.into(),
                ..Default::default()
            };
            assert_eq!(o.output_root_path(), None, "{text:?}");
            assert_eq!(o.output_dir_for(Path::new("C:/subs/001.ass")), None);
            assert!(
                !o.to_args(Path::new("C:/subs/001.ass"))
                    .iter()
                    .any(|t| t == "-o")
            );
            assert!(o.problems().is_empty());
        }
    }

    /// 目前没有可以为负的参数，但这条规则要留着：clap 会把独立的 `-2` 当成
    /// 另一个开关，将来谁加一个带符号的选项就会踩到。
    #[test]
    fn test_negative_values_use_the_equals_form() {
        let mut a = Vec::new();
        push_value(&mut a, "--offset", "-2");
        assert_eq!(a, vec!["--offset=-2"]);

        let mut b = Vec::new();
        push_value(&mut b, "--offset", "2");
        assert_eq!(b, vec!["--offset", "2"]);
    }

    #[test]
    fn test_raster_follows_the_format_name() {
        let mut o = Options::default();
        assert_eq!(o.raster(), Some((1920, 1080)));
        o.video_format = "2160p".into();
        assert_eq!(o.raster(), Some((3840, 2160)));
        o.video_format = "360p".into();
        assert_eq!(o.raster(), None);
        assert!(!o.problems().is_empty());
    }

    #[test]
    fn test_preview_quotes_paths_with_spaces() {
        let s = Options::default().preview(
            Path::new("C:/Program Files/bdnify.exe"),
            Path::new("D:/我的 字幕/a.ass"),
        );
        assert!(s.contains("\"C:/Program Files/bdnify.exe\""));
        assert!(s.contains("\"D:/我的 字幕/a.ass\""));
    }
}
