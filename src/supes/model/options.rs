// SPDX-License-Identifier: GPL-3.0-or-later
//! 编码选项 ↔ CLI 参数。
//!
//! 本文件是**参数的唯一真相源**：界面上的每一个控件、预览框里显示的那行命令、
//! 以及真正传给子进程的参数表，全都出自 [`Options::to_args`]。
//!
//! 这样做是为了杜绝一类很难查的 bug——界面显示的命令和实际执行的命令不一致。
//! 用户照着预览框排错，却查不出问题在哪。
//!
//! ## 为什么参数表是 `OsString` 而不是 `String`
//!
//! 因为**路径不是文本**。Windows 的路径是 UTF-16，Unix 的是任意字节流，两者都
//! 存得下"不是合法 Unicode"的文件名；而 `Path::display()` / `to_string_lossy()`
//! 遇到这种字节会**换成 U+FFFD（�）再也换不回去**。把路径过一遍 `String` 就等于
//! 主动把它改坏，CLI 拿到的是一个带 � 的名字，报"文件不存在"。
//!
//! 所以真正要交给子进程的那一份全程走 `OsString`：从 [`Path`] 取出来直接塞进
//! `Command::args`，中间不落地成文本。`String` 只出现在[预览][`Options::preview`]
//! 里——那一行是给人看的，看不出来的字符本来也显示不了，有损转换在那儿才是对的。

use crate::i18n::t;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 色彩矩阵。对应 CLI 的 `-b/--bt`。
///
/// 字幕文件本身不记录矩阵，它只需与碟机解读时用的一致；白、灰、黑在各矩阵下
/// 完全相同，只影响彩色字幕。自动 = 标清 601、高清 709、HDR 字幕（按正文白的
/// 亮度判断，UHD 碟的字幕也是 1080 行）与 2160p 用 2020。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    /// CLI 默认：按分辨率与内容自动选
    Auto,
    Bt601,
    Bt709,
    Bt2020,
}

impl ColorMatrix {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Bt601, Self::Bt709, Self::Bt2020];

    /// CLI 取值。
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bt601 => "601",
            Self::Bt709 => "709",
            Self::Bt2020 => "2020",
        }
    }

    /// 下拉框里的文字。
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t("自动", "Auto"),
            Self::Bt601 => "601",
            Self::Bt709 => "709",
            Self::Bt2020 => "2020",
        }
    }
}

/// SDR ↔ HDR 字幕互转。对应 CLI 的 `--tone`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneMode {
    Off,
    SdrToHdr,
    HdrToSdr,
}

impl ToneMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::SdrToHdr, Self::HdrToSdr];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => t("不转换", "Off"),
            Self::SdrToHdr => "SDR → HDR",
            Self::HdrToSdr => "HDR → SDR",
        }
    }

    fn as_arg(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::SdrToHdr => Some("sdr2hdr"),
            Self::HdrToSdr => Some("hdr2sdr"),
        }
    }
}

/// 白点下拉的档位（尼特），`0` = CLI 默认（SDR→HDR 100，HDR→SDR 自动测）。
///
/// 实测商业 UHD 碟的正文白 82–476 尼特，多数 100–140；ITU BT.2408 推荐 203。
pub const TONE_WHITES: [u32; 9] = [0, 80, 100, 120, 140, 160, 203, 300, 400];

/// 输入文件的种类（按扩展名，与 CLI 的判断一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputKind {
    /// BDN+XML：素材，编码
    Xml,
    /// SUP：已编码的段流
    Sup,
    /// PES+MUI：已编码的段流（Scenarist 格式）
    Pes,
}

impl InputKind {
    pub fn of(p: &Path) -> Self {
        let ext = p.extension().map(|e| e.to_ascii_lowercase());
        match ext.as_deref().and_then(|e| e.to_str()) {
            Some("sup") => Self::Sup,
            Some("pes") => Self::Pes,
            _ => Self::Xml,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Xml => "BDN+XML",
            Self::Sup => "SUP",
            Self::Pes => "PES+MUI",
        }
    }
}

/// 路径是不是 SUP / PES 输入。
pub fn is_stream_path(p: &Path) -> bool {
    InputKind::of(p) != InputKind::Xml
}

/// 产出什么——**一个**下拉，三种输入共用。对应 CLI 的 `--to` 与 `--reencode`。
///
/// 早先是两个下拉：「输出」管 .xml 的编码产物，「SUP」管 .sup 的转换目标。同一批
/// 文件于是同时挂着两套产出设定，哪个管哪个文件要靠猜；两边还都有 SUP / PES 选项，
/// 意思却不一样。现在按"产出什么 × 怎么产出"排成一张表，每一项只有一种意思：
///
/// | 选项 | .xml | .sup / .pes |
/// |---|---|---|
/// | SUP+PES/MUI · 仅 SUP · 仅 PES/MUI | 编码 | **重新编码**（渲染回像素再编） |
/// | 转封装 → SUP / PES/MUI | ✗ 没有段流可转 | 段原样换容器（同格式只在 SDR↔HDR 时有意义） |
/// | BDN+XML | 只在 SDR↔HDR 时（另存换过颜色的素材） | 渲染回素材 |
///
/// 哪一项对列表里的哪种文件成立见 [`Output::check`]；界面只放开对**所有**文件都
/// 成立的项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// 编码出 SUP + PES + MUI（Scenarist 严格时序）
    Both,
    /// 只编 SUP（宽松时序：不丢帧，适合 MKV）
    Sup,
    /// 只编 PES + MUI（严格时序）
    Pes,
    /// 段原样装进 SUP
    RemuxSup,
    /// 段原样装进 PES + MUI
    RemuxPes,
    /// BDN+XML（PNG + XML）
    Bdn,
}

impl Output {
    pub const ALL: [Self; 6] = [
        Self::Both,
        Self::Sup,
        Self::Pes,
        Self::RemuxSup,
        Self::RemuxPes,
        Self::Bdn,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Both => "SUP+PES/MUI",
            Self::Sup => t("仅 SUP", "SUP only"),
            Self::Pes => t("仅 PES/MUI", "PES/MUI only"),
            Self::RemuxSup => t("转封装 → SUP", "Remux → SUP"),
            Self::RemuxPes => t("转封装 → PES/MUI", "Remux → PES/MUI"),
            Self::Bdn => "BDN+XML",
        }
    }

    /// 编码类（.sup / .pes 输入即重新编码）。
    pub fn encodes(self) -> bool {
        matches!(self, Self::Both | Self::Sup | Self::Pes)
    }

    /// 这一项对某种输入成立吗；不成立时给出原因（界面上的灰字提示）。
    /// `split`：开着肉酱盘分割（只能编码——每个片段要各自重新编码）。
    pub fn check(self, kind: InputKind, tone: bool, split: bool) -> Result<(), &'static str> {
        if split && !self.encodes() {
            return Err(t(
                "按片段分割要逐段重新编码——请选编码类（SUP+PES/MUI、仅 SUP、仅 PES/MUI）",
                "Splitting by clip re-encodes every clip — pick an encode option (SUP+PES/MUI, SUP only, PES/MUI only)",
            ));
        }
        match (self, kind) {
            (Self::RemuxSup | Self::RemuxPes, InputKind::Xml) => Err(t(
                "BDN+XML 是素材，没有现成的段流可转封装——请选编码类",
                "BDN+XML is source material with no segment stream to remux — pick an encode option",
            )),
            (Self::Bdn, InputKind::Xml) if !tone => Err(t(
                "BDN+XML 另存成 BDN+XML 什么都没变——只在做 SDR↔HDR 时可选",
                "BDN+XML to BDN+XML changes nothing — only available with SDR↔HDR",
            )),
            (Self::RemuxSup, InputKind::Sup) if !tone => Err(t(
                "SUP 原样转成 SUP 什么都没变——只在做 SDR↔HDR 时可选",
                "SUP to SUP changes nothing — only available with SDR↔HDR",
            )),
            (Self::RemuxPes, InputKind::Pes) if !tone => Err(t(
                "PES+MUI 原样转成 PES+MUI 什么都没变——只在做 SDR↔HDR 时可选",
                "PES+MUI to PES+MUI changes nothing — only available with SDR↔HDR",
            )),
            _ => Ok(()),
        }
    }

    /// 一批文件的默认产出（用户没亲手选过时用）：全是 .xml 两套都编；全是 .sup
    /// 转封装成 PES+MUI、全是 .pes 转回 SUP（最常见的用途，也最快）；混在一起时
    /// 取对所有文件都成立、又最常用的那一项。
    /// 开着分割时一律两套都编（Scenarist 要 PES+MUI，SUP 顺带）。
    pub fn default_for(kinds: &[InputKind], tone: bool, split: bool) -> Self {
        let only = |k| !kinds.is_empty() && kinds.iter().all(|&x| x == k);
        let preferred = if split {
            Self::Both
        } else if only(InputKind::Sup) {
            Self::RemuxPes
        } else if only(InputKind::Pes) {
            Self::RemuxSup
        } else if kinds.is_empty() || kinds.contains(&InputKind::Xml) {
            Self::Both
        } else {
            Self::Pes // .sup 与 .pes 混着：重新编码成 PES+MUI
        };
        if kinds
            .iter()
            .all(|&k| preferred.check(k, tone, split).is_ok())
        {
            preferred
        } else {
            Self::Both // 对任何输入都成立
        }
    }

    /// 该产出对某个输入实际写出的扩展名（BDN+XML 写一个目录，不在这里）。
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Both => &["sup", "pes", "pes.mui"],
            Self::Sup | Self::RemuxSup => &["sup"],
            Self::Pes | Self::RemuxPes => &["pes", "pes.mui"],
            Self::Bdn => &[],
        }
    }
}

/// 日志详略。对应 CLI 的 `-v` / `-q`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// 默认：INFO
    Normal,
    /// `-v`：DEBUG
    Verbose,
    /// `-q`：仅 WARN 及以上
    Quiet,
}

impl LogLevel {
    pub const ALL: [Self; 3] = [Self::Normal, Self::Verbose, Self::Quiet];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => t("常规", "Normal"),
            Self::Verbose => t("详细 (-v)", "Verbose (-v)"),
            Self::Quiet => t("静默 (-q)", "Quiet (-q)"),
        }
    }
}

/// 肉酱盘按片段分割。对应 CLI 的 `--split` / `--playlist`。
///
/// 开着时 `-o` 是一个**目录**（输出基名），CLI 在里面按片段写 `<片段>.pes` +
/// `<片段>.pes.mui` / `<片段>.sup`——批量里各字幕各占一个子目录，不同语言不会互相覆盖。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Split {
    pub enabled: bool,
    /// .mpls、原盘目录，或若干 .m2ts / .clpi
    pub sources: Vec<PathBuf>,
    /// 原盘目录里指定的播放列表（`None` = 让 CLI 自己认正片）
    pub playlist: Option<String>,
    /// 识别出的片段名（含多角度片段），按播放顺序。**不进命令行**：只用来列出
    /// 将要产出的文件（见 `Job::output_files`），由界面在识别后填上。
    pub clips: Vec<String>,
}

impl Split {
    /// 开着且选了来源——只有这时才真的分割。
    pub fn active(&self) -> bool {
        self.enabled && !self.sources.is_empty()
    }
}

/// 一次编码的全部选项。
#[derive(Debug, Clone)]
pub struct Options {
    pub matrix: ColorMatrix,
    /// 产出什么（三种输入共用一个设定，见 [`Output`]）
    pub output: Output,
    /// SDR ↔ HDR（对所有输入都起作用）
    pub tone: ToneMode,
    /// 肉酱盘按片段分割
    pub split: Split,
    /// 字幕正文白在 HDR 里的尼特数，`0` = CLI 默认（见 [`TONE_WHITES`]）
    pub tone_white: u32,
    pub log_level: LogLevel,
    /// 并行线程数，0 = 自动按 CPU 核心数。
    pub threads: u32,
    /// 周期重绘间隔（秒），0 = 关闭。
    pub redraw_period: f32,
    /// 附加参数：原样拆词后追加到命令**尾部**，留给未来新增的 CLI 开关。
    ///
    /// 界面上没有单独的输入框——就在命令框那一行里改行尾即可（见
    /// `ui::options_panel`）。一个参数没必要在两个地方各摆一个入口，而命令框
    /// 本来就把整条命令摊开了。
    pub extra: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            matrix: ColorMatrix::Auto,
            output: Output::Both,
            tone: ToneMode::Off,
            split: Split::default(),
            tone_white: 0,
            log_level: LogLevel::Normal,
            threads: 0,
            redraw_period: 0.0,
            extra: String::new(),
        }
    }
}

impl Options {
    /// 组装一次调用的完整参数表（不含可执行文件本身）。
    ///
    /// `--progress json` 是**固定加上**的：GUI 靠它拿进度与日志，不作为可调项
    /// 暴露给用户。若用户在"附加参数"里又写了一个 `--progress`，后写的会覆盖
    /// 前面的（clap 的行为），日志面板会因此失灵——所以这里主动过滤掉。
    ///
    /// 路径原样（`OsString`）传出，不过 `String`——理由见模块头。
    pub fn to_args(&self, input: &Path, output_base: &Path) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "-i".into(),
            input.as_os_str().to_os_string(),
            "-o".into(),
            output_base.as_os_str().to_os_string(),
        ];
        // 自动就是 CLI 的默认值，不必写出来
        if self.matrix != ColorMatrix::Auto {
            a.extend(["-b".into(), self.matrix.as_arg().into()]);
        }
        // 产出什么走 `--to`（三种输入同一套取值）；.sup / .pes 的编码类加 --reencode
        let kind = InputKind::of(input);
        let stream = kind != InputKind::Xml;
        let to = match self.output {
            Output::Both | Output::RemuxSup | Output::RemuxPes if !stream => None, // 默认
            Output::Both => Some("both"),
            Output::Sup | Output::RemuxSup => Some("sup"),
            Output::Pes | Output::RemuxPes => Some("pes"),
            Output::Bdn => Some("bdn"),
        };
        if let Some(t) = to {
            a.extend(["--to".into(), t.into()]);
        }
        if stream && self.output.encodes() {
            a.push("--reencode".into());
        }
        if let Some(t) = self.tone.as_arg() {
            a.extend(["--tone".into(), t.into()]);
            if self.tone_white > 0 {
                a.extend(["--hdr-white".into(), self.tone_white.to_string().into()]);
            }
        }
        if self.split.active() {
            a.push("--split".into());
            a.extend(
                self.split
                    .sources
                    .iter()
                    .map(|p| p.as_os_str().to_os_string()),
            );
            if let Some(pl) = &self.split.playlist {
                a.extend(["--playlist".into(), pl.into()]);
            }
        }
        match self.log_level {
            LogLevel::Normal => {}
            LogLevel::Verbose => a.push("-v".into()),
            LogLevel::Quiet => a.push("-q".into()),
        }
        if self.threads > 0 {
            a.push("-t".into());
            a.push(self.threads.to_string().into());
        }
        // 重绘周期只在真正编码时有意义：转封装与导出 BDN 都不编码
        if self.output.encodes() && self.redraw_period > 0.0 {
            a.push("--redraw-period".into());
            a.push(format!("{}", self.redraw_period).into());
        }
        a.push("--progress".into());
        a.push("json".into());
        // 附加参数**放在最末尾**。命令框把这一行整条显示出来、也能改，规则是
        // "行尾多出来的那截就是附加参数"——放中间的话这条规则就不成立了。
        //
        // `--progress` 由本程序固定为 json（进度协议靠它），所以用户就算在附加
        // 里写了也要滤掉，连同它后面那个值一起。
        let mut skip_next = false;
        for tok in split_args(&self.extra) {
            if skip_next {
                skip_next = false;
                continue;
            }
            if tok == "--progress" {
                skip_next = true;
                continue;
            }
            a.push(tok.into());
        }
        a
    }

    /// 不含附加参数的那一段命令。命令框用它当基准：框里比它多出来的就是附加参数。
    pub fn preview_base(&self, exe: &Path, input: &Path, output_base: &Path) -> String {
        let mut bare = self.clone();
        bare.extra = String::new();
        bare.preview(exe, input, output_base)
    }

    /// 预览用的单行命令（与 [`Self::to_args`] 同源，含空格的词加引号）。
    ///
    /// 这一份**是给人看的**，所以在这里、也只在这里做有损转换：屏幕上显示不出来
    /// 的字节本来就没法呈现，换成 � 至少位置对得上。真正执行的那份不经过这儿。
    pub fn preview(&self, exe: &Path, input: &Path, output_base: &Path) -> String {
        let mut s = quote(&exe.to_string_lossy());
        for t in self.to_args(input, output_base) {
            s.push(' ');
            s.push_str(&quote(&t.to_string_lossy()));
        }
        s
    }
}

/// 按空白拆词，支持双引号包裹含空格的路径。
///
/// 不追求完整的 shell 语义（没有转义、没有单引号）——"附加参数"框的定位是
/// 临时加一两个开关，不是嵌一整条命令。
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    for c in s.chars() {
        match c {
            '"' => in_quote = !in_quote,
            c if c.is_whitespace() && !in_quote => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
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
    use std::path::PathBuf;

    /// 参数表现在是 `OsString`（见模块头）；断言里比的是字面量，转成 `String` 更好读。
    fn args_of(o: &Options) -> Vec<String> {
        o.to_args(&PathBuf::from("in.xml"), &PathBuf::from("out"))
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn test_default_is_minimal() {
        // 默认值不该往命令里塞冗余开关——用户复制预览命令时看到的越少越清楚
        let a = args_of(&Options::default());
        assert_eq!(a, vec!["-i", "in.xml", "-o", "out", "--progress", "json"]);
    }

    /// 矩阵选"自动"就是 CLI 的默认值，不写 `-b`；手动选的照写。
    #[test]
    fn test_matrix_auto_is_omitted() {
        for (m, want) in [
            (ColorMatrix::Bt601, "601"),
            (ColorMatrix::Bt709, "709"),
            (ColorMatrix::Bt2020, "2020"),
        ] {
            let a = args_of(&Options {
                matrix: m,
                ..Default::default()
            });
            let i = a.iter().position(|t| t == "-b").expect("缺 -b");
            assert_eq!(a[i + 1], want);
        }
        assert!(!args_of(&Options::default()).iter().any(|t| t == "-b"));
    }

    /// SDR↔HDR：`--tone` 按方向写；白点 0 = CLI 默认，不写 `--hdr-white`。
    #[test]
    fn test_tone_flags() {
        let a = args_of(&Options {
            tone: ToneMode::HdrToSdr,
            ..Default::default()
        });
        let i = a.iter().position(|t| t == "--tone").expect("缺 --tone");
        assert_eq!(a[i + 1], "hdr2sdr");
        assert!(!a.iter().any(|t| t == "--hdr-white"));

        let a = args_of(&Options {
            tone: ToneMode::SdrToHdr,
            tone_white: 203,
            ..Default::default()
        });
        let i = a
            .iter()
            .position(|t| t == "--hdr-white")
            .expect("缺 --hdr-white");
        assert_eq!(a[i + 1], "203");
        assert!(a.iter().any(|t| t == "sdr2hdr"));

        // 不转换时白点不写（CLI 会拒绝单独给 --hdr-white）
        let a = args_of(&Options {
            tone_white: 203,
            ..Default::default()
        });
        assert!(!a.iter().any(|t| t == "--tone" || t == "--hdr-white"));
    }

    /// .xml：编码类按 `--to` 出（两套都要是默认值，不写）；BDN+XML 另存带 `--to bdn`；
    /// 从不带 `--reencode`（CLI 会拒绝）。
    #[test]
    fn test_xml_outputs() {
        for (out, want) in [
            (Output::Both, None),
            (Output::Sup, Some("sup")),
            (Output::Pes, Some("pes")),
            (Output::Bdn, Some("bdn")),
        ] {
            let a = args_of(&Options {
                output: out,
                tone: ToneMode::SdrToHdr,
                ..Default::default()
            });
            let got = a
                .iter()
                .position(|t| t == "--to")
                .map(|i| a[i + 1].as_str());
            assert_eq!(got, want, "{out:?}：{a:?}");
            assert!(!a.iter().any(|t| t == "--reencode"), "{a:?}");
            assert!(
                !a.iter().any(|t| t == "--sup-only" || t == "--pes-only"),
                "{a:?}"
            );
        }
    }

    /// 每一项对哪种输入成立：转封装不给 .xml；同格式转封装与 BDN+XML 另存只在
    /// SDR↔HDR 时成立；编码类对谁都成立。
    #[test]
    fn test_output_validity() {
        use InputKind::*;
        for k in [Xml, Sup, Pes] {
            for o in [Output::Both, Output::Sup, Output::Pes] {
                assert!(o.check(k, false, false).is_ok(), "{o:?} {k:?}");
            }
        }
        assert!(Output::RemuxPes.check(Xml, true, false).is_err());
        assert!(Output::RemuxSup.check(Xml, true, false).is_err());
        assert!(Output::Bdn.check(Xml, false, false).is_err());
        assert!(Output::Bdn.check(Xml, true, false).is_ok());
        assert!(Output::RemuxSup.check(Sup, false, false).is_err());
        assert!(Output::RemuxSup.check(Sup, true, false).is_ok());
        assert!(Output::RemuxPes.check(Sup, false, false).is_ok());
        assert!(Output::RemuxPes.check(Pes, false, false).is_err());
        assert!(Output::RemuxSup.check(Pes, false, false).is_ok());
        assert!(Output::Bdn.check(Sup, false, false).is_ok());
    }

    /// 默认产出跟着列表走，且一定对列表里每个文件都成立。
    #[test]
    fn test_default_output_follows_the_list() {
        use InputKind::*;
        assert_eq!(Output::default_for(&[], false, false), Output::Both);
        assert_eq!(Output::default_for(&[Xml, Xml], false, false), Output::Both);
        assert_eq!(Output::default_for(&[Sup], false, false), Output::RemuxPes);
        assert_eq!(Output::default_for(&[Pes], false, false), Output::RemuxSup);
        assert_eq!(Output::default_for(&[Sup, Pes], false, false), Output::Pes);
        assert_eq!(Output::default_for(&[Xml, Sup], false, false), Output::Both);
        for kinds in [&[Xml][..], &[Sup], &[Pes], &[Sup, Pes], &[Xml, Sup, Pes]] {
            for tone in [false, true] {
                let o = Output::default_for(kinds, tone, false);
                assert!(
                    kinds.iter().all(|&k| o.check(k, tone, false).is_ok()),
                    "{kinds:?} {o:?}"
                );
            }
        }
    }

    /// 分割：`--split` 带上全部来源，指定了播放列表才写 `--playlist`；识别出的片段
    /// 名不进命令行；只放开编码类产出，默认两套都编。
    #[test]
    fn test_split_flags() {
        let mut o = Options::default();
        o.split.sources = vec![PathBuf::from("D:/原盘 A")];
        assert!(!args_of(&o).iter().any(|t| t == "--split"), "没开就不写");
        o.split.enabled = true;
        o.split.clips = vec!["00023".into()];
        let a = args_of(&o);
        let i = a.iter().position(|t| t == "--split").expect("缺 --split");
        assert_eq!(a[i + 1], "D:/原盘 A");
        assert!(
            !a.iter().any(|t| t == "--playlist" || t == "00023"),
            "{a:?}"
        );
        o.split.playlist = Some("00125".into());
        o.split.sources = vec![PathBuf::from("a.m2ts"), PathBuf::from("b.m2ts")];
        let a = args_of(&o);
        let i = a.iter().position(|t| t == "--split").unwrap();
        assert_eq!(
            &a[i + 1..i + 5],
            ["a.m2ts", "b.m2ts", "--playlist", "00125"]
        );

        use InputKind::*;
        for k in [Xml, Sup, Pes] {
            for out in Output::ALL {
                assert_eq!(
                    out.check(k, true, true).is_ok(),
                    out.encodes(),
                    "{out:?} {k:?}"
                );
            }
        }
        assert_eq!(Output::default_for(&[Sup], false, true), Output::Both);
        assert_eq!(Output::default_for(&[Pes], false, true), Output::Both);
    }

    #[test]
    fn test_zero_values_are_omitted() {
        // threads=0 与 redraw=0 就是 CLI 的默认值，不必显式传
        let a = args_of(&Options {
            threads: 0,
            redraw_period: 0.0,
            ..Default::default()
        });
        assert!(!a.iter().any(|t| t == "-t" || t == "--redraw-period"));

        let a = args_of(&Options {
            threads: 4,
            redraw_period: 5.0,
            ..Default::default()
        });
        assert_eq!(
            a.iter().position(|t| t == "-t").map(|i| &a[i + 1]),
            Some(&"4".to_string())
        );
        assert!(a.iter().any(|t| t == "--redraw-period"));
    }

    /// GUI 靠 `--progress json` 拿进度，用户在附加参数里改它会让面板失灵。
    #[test]
    fn test_user_cannot_override_progress_mode() {
        let a = args_of(&Options {
            extra: "--progress bar --verbose".into(),
            ..Default::default()
        });
        let n = a.iter().filter(|t| *t == "--progress").count();
        assert_eq!(n, 1, "--progress 只能出现一次");
        let i = a.iter().position(|t| t == "--progress").unwrap();
        assert_eq!(a[i + 1], "json");
        // 附加参数里的其余部分要保留
        assert!(a.iter().any(|t| t == "--verbose"));
    }

    #[test]
    fn test_extra_args_respect_quotes() {
        assert_eq!(
            split_args(r#"--a 1  --b "c d""#),
            vec!["--a", "1", "--b", "c d"]
        );
        assert!(split_args("   ").is_empty());
    }

    /// `.sup` / `.pes` 输入：`--to` 定产出，编码类加 `--reencode`；重绘周期只在编码时带。
    #[test]
    fn test_stream_inputs() {
        let args = |o: &Options, input: &str| -> Vec<String> {
            o.to_args(&PathBuf::from(input), &PathBuf::from("out"))
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect()
        };
        for (out, want) in [
            (Output::Both, vec!["--to", "both", "--reencode"]),
            (Output::Sup, vec!["--to", "sup", "--reencode"]),
            (Output::Pes, vec!["--to", "pes", "--reencode"]),
            (Output::RemuxSup, vec!["--to", "sup"]),
            (Output::RemuxPes, vec!["--to", "pes"]),
            (Output::Bdn, vec!["--to", "bdn"]),
        ] {
            let o = Options {
                output: out,
                redraw_period: 5.0,
                ..Default::default()
            };
            for input in ["D:/片名.SUP", "D:/片名.pes"] {
                let a = args(&o, input);
                let i = a.iter().position(|x| x == "--to").expect("缺 --to");
                assert_eq!(&a[i..i + want.len()], want.as_slice(), "{out:?}：{a:?}");
                assert_eq!(a.iter().any(|x| x == "--reencode"), out.encodes(), "{a:?}");
                assert_eq!(
                    a.iter().any(|x| x == "--redraw-period"),
                    out.encodes(),
                    "{out:?}：{a:?}"
                );
            }
        }
    }

    /// 路径必须**原样**落进参数表。过一遍 `String` 的话，任何不是合法 Unicode 的
    /// 文件名都会变成带 � 的另一个名字，CLI 只会报"文件不存在"。
    #[test]
    fn test_paths_are_passed_through_verbatim() {
        let input = PathBuf::from("D:/素材 テスト/Кадр—三.xml");
        let out = PathBuf::from("D:/输出 出력/成品 한글");
        let a = Options::default().to_args(&input, &out);
        // 下标由 `test_default_is_minimal` 钉住：-i 输入 -o 输出
        assert_eq!(a[1], input.into_os_string());
        assert_eq!(a[3], out.into_os_string());
    }

    /// 真正的"非 Unicode 文件名"——Windows 下是落单的代理项，Unix 下是非法字节。
    /// 这种名字别的工具确实建得出来，而它一旦被转成 `String` 就再也转不回去。
    #[test]
    fn test_non_unicode_path_survives() {
        #[cfg(windows)]
        let weird: std::ffi::OsString = {
            use std::os::windows::ffi::OsStringExt;
            // 0xD800 是落单的高位代理项，不构成合法 UTF-16 字符
            std::ffi::OsString::from_wide(&[0x0061, 0xD800, 0x0062])
        };
        #[cfg(unix)]
        let weird: std::ffi::OsString = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![b'a', 0xFF, b'b'])
        };
        assert!(
            weird.to_string_lossy().contains('\u{FFFD}'),
            "样本本身得真的过不了 UTF-8，否则这条测试什么也没测"
        );
        let p = PathBuf::from(&weird);
        let a = Options::default().to_args(&p, &p);
        assert_eq!(a[1], weird, "输入路径被有损转换改坏了");
        assert_eq!(a[3], weird, "输出路径被有损转换改坏了");
    }

    #[test]
    fn test_preview_quotes_paths_with_spaces() {
        let o = Options::default();
        let s = o.preview(
            &PathBuf::from("C:/Program Files/supes.exe"),
            &PathBuf::from("D:/我的 字幕/a.xml"),
            &PathBuf::from("D:/out/a"),
        );
        assert!(s.contains("\"C:/Program Files/supes.exe\""));
        assert!(s.contains("\"D:/我的 字幕/a.xml\""));
    }
}

#[cfg(test)]
mod extra_tail_tests {
    use super::*;
    use std::path::Path;

    fn args(extra: &str) -> Vec<String> {
        let o = Options {
            extra: extra.to_string(),
            ..Default::default()
        };
        o.to_args(Path::new("in.xml"), Path::new("out"))
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    /// 附加参数必须落在**最末尾**——命令框"改行尾即改附加参数"这条规则靠它成立。
    #[test]
    fn test_extra_goes_last() {
        let a = args("--foo 1 --bar");
        assert_eq!(&a[a.len() - 3..], &["--foo", "1", "--bar"], "{a:?}");
    }

    /// 没有附加参数时，命令以 `--progress json` 收尾。
    #[test]
    fn test_progress_is_the_tail_without_extra() {
        let a = args("");
        assert_eq!(&a[a.len() - 2..], &["--progress", "json"], "{a:?}");
    }

    /// 用户在附加里写 `--progress`，连它的值一起滤掉：进度协议由本程序定。
    #[test]
    fn test_user_cannot_override_progress() {
        let a = args("--progress plain --foo");
        assert_eq!(a.iter().filter(|t| *t == "--progress").count(), 1, "{a:?}");
        assert!(!a.contains(&"plain".to_string()), "{a:?}");
        assert!(a.contains(&"--foo".to_string()), "{a:?}");
    }

    /// `preview_base` 就是"去掉附加参数"的那一条，且是带附加那条的前缀。
    #[test]
    fn test_preview_base_is_a_prefix_of_preview() {
        let o = Options {
            extra: "--foo bar".into(),
            ..Default::default()
        };
        let exe = Path::new("supes.exe");
        let (i, out) = (Path::new("in.xml"), Path::new("out"));
        let base = o.preview_base(exe, i, out);
        let full = o.preview(exe, i, out);
        assert!(full.starts_with(&base), "base={base}\nfull={full}");
        assert_eq!(full[base.len()..].trim(), "--foo bar");
    }
}
