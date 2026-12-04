// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI 参数定义。
//!
//! 使用 clap derive 宏定义命令行参数。设计原则：简洁、常用参数优先。
//!
//! ## 参数列表
//! - `-i, --input <FILE>`：输入 BDN+XML（.xml）、SUP（.sup）或 PES+MUI（.pes）（必需）
//! - `-o, --output <BASE>`：输出基础路径（必需，扩展名自动添加）；`--to bdn` 时是输出目录
//! - `-b, --bt <MATRIX>`：色彩矩阵，默认 auto
//! - `--to <sup|pes|both|bdn>`：产出**什么**，三种输入同一套取值（BDN+XML 默认 both，
//!   SUP 默认 pes，PES 默认 sup）
//! - `--reencode`：SUP / PES 输入**怎么**产出——渲染回像素重新编码，而不是原样转封装
//! - `--sup-only` / `--pes-only`：旧写法，等同 `--to sup` / `--to pes`（隐藏，保留兼容）
//! - `--tone <sdr2hdr|hdr2sdr>`、`--hdr-white <NITS|auto>`：SDR ↔ HDR 字幕互转
//! - `--split <MPLS|原盘|m2ts…>`、`--playlist`、`--split-offset`：肉酱盘按片段分割
//!   （`-o` 是输出目录）
//! - `-v, --verbose`：详细输出
//! - `-q, --quiet`：静默模式（仅错误）
//! - `--version`：显示版本与作者信息（取自 Cargo.toml · 作者: LINMENG；无短参数，
//!   避免与 `-v/--verbose` 混淆）
//! - `-h, --help`：显示帮助（clap 自动）
//!
//! 编码质量相关参数（--legacy / --compression / --acqrate）移除，
//! 全部使用最佳默认值：Epoch 流水线 + 压缩系数 80 + Acquisition 频率 100。

use clap::Parser;
use std::path::{Path, PathBuf};

/// SUPes：BDN+XML 到蓝光 PGS（SUP）和 PES+MUI 字幕编码器。
///
/// 将蓝光 BDN+XML 字幕文件（PNG + XML）重新量化、编码为标准 PGS 字幕流。
/// 默认输出 SUP 和 PES+MUI 两套文件，使用最高质量设置。
#[derive(Parser, Debug)]
#[command(
    name = "SUPes",
    version = concat!("v", env!("CARGO_PKG_VERSION"), " (作者: LINMENG)"),
    disable_version_flag = true,
    about = "BDN+XML to Blu-ray PGS (SUP) and PES+MUI subtitle encoder",
    long_about = "SUPes 是统一的蓝光字幕工具。

                  编码 / 转换（本帮助）：supes -i movie.xml -o movie
                  字幕渲染：supes render-ass input.ass -o output/movie.xml
                  对比 BDN：supes bdn-diff left.xml right.xml

                  编码将蓝光 BDN+XML 字幕（PNG + XML）重新量化、编码为标准 PGS 字幕流。
                  默认输出 SUP 和 PES+MUI 两套文件，采用最高质量设置。
                  PES+MUI 可导入 Scenarist UHD、Scenarist BD、KITe UHD Authoring Suite 等商业蓝光制作软件。
                  作者：LINMENG"
)]
pub struct Cli {
    /// 输入文件：BDN+XML（.xml）编码成 PGS；SUP（.sup）/ PES+MUI（.pes）做格式转换（见 --to）
    #[arg(short, long, required = true, value_name = "FILE")]
    pub input: PathBuf,

    /// 输出基础路径（扩展名自动添加：.sup / .pes / .mui）
    ///
    /// 若指定路径已含 .sup 或 .pes 扩展名，将作为基础名去除后重新添加。
    /// `--to bdn` 与 `--split` 时这是输出目录。
    #[arg(short, long, required = true, value_name = "BASE")]
    pub output: PathBuf,

    /// Y'CbCr 色彩矩阵：auto（默认）/ 601 / 709 / 2020。
    ///
    /// 字幕文件本身不记录矩阵，它只需与播放器解读时用的一致；白、灰、黑在三种
    /// 矩阵下完全相同，只有彩色字幕受影响。auto：标清 601、高清 709；HDR 字幕
    /// 与 2160p 用 2020——UHD 碟的字幕也是 1080 行，所以 HDR 按字幕本身正文白的
    /// 亮度判断（HDR 碟实测 Y123–132，SDR 碟 Y181–234）。配合 --tone 时它指
    /// SDR 一侧（HDR 一侧恒为 2020）
    #[arg(short, long, default_value = "auto", value_name = "MATRIX",
          value_parser = ["auto", "601", "709", "2020"])]
    pub bt: String,

    /// 旧写法，等同 `--to sup`
    #[arg(long, hide = true, conflicts_with_all = ["pes_only", "to"])]
    pub sup_only: bool,

    /// 旧写法，等同 `--to pes`
    #[arg(long, hide = true, conflicts_with_all = ["sup_only", "to"])]
    pub pes_only: bool,

    /// 产出什么（三种输入同一套取值）：sup / pes（PES+MUI）/ both（SUP + PES+MUI）
    /// / bdn（BDN+XML：PNG + XML，`-o` 是输出目录）。
    ///
    /// BDN+XML 输入默认 both；sup 走宽松时序（不丢帧，适合 MKV），含 PES 的走 Scenarist
    /// 严格时序；bdn 只配合 --tone 另存转换过的素材。SUP / PES 输入默认互转（SUP→PES、
    /// PES→SUP），原样转封装、段一个字节不动；要重新编码加 --reencode
    #[arg(long = "to", value_name = "TARGET", value_parser = ["sup", "pes", "both", "bdn"])]
    pub to: Option<String>,

    /// SDR ↔ HDR 字幕互转：sdr2hdr / hdr2sdr。
    ///
    /// SUP / PES 只换调色板（位图、时码、结构一个字节不动）；BDN+XML 逐像素换 PNG。
    /// 按标准公式换算：BT.1886 ↔ PQ（ST 2084），BT.709 ↔ BT.2020 原色
    #[arg(long = "tone", value_name = "DIR", value_parser = ["sdr2hdr", "hdr2sdr"])]
    pub tone: Option<String>,

    /// 字幕正文的白在 HDR 里是多少尼特（10–10000）；正文白与 SDR 的满幅白互相对应。
    ///
    /// 正文白按屏幕面积从字幕本身测出。sdr2hdr 默认 100（多数 UHD 碟在 100–140；
    /// ITU BT.2408 推荐 203）。hdr2sdr 默认 auto：测出的正文白就是它的尼特数——
    /// 各碟实测 82–476 尼特不等
    #[arg(long = "hdr-white", value_name = "NITS|auto")]
    pub hdr_white: Option<String>,

    /// SUP / PES 输入：渲染回像素、按 BDN+XML 走完整编码，而不是原样转封装。
    ///
    /// 时序规则与 BDN+XML 编码相同：只出 SUP 走宽松时序，含 PES 的走严格时序。
    /// 源过不了 Scenarist、或者想按本程序的方案重排时用它
    #[arg(long)]
    pub reencode: bool,

    /// 肉酱盘分割：按原盘播放列表把整片字幕切成每个 m2ts 片段各一份，`-o` 是输出目录。
    ///
    /// 给 .mpls（就用它）、原盘目录（自动认正片，诱饵播放列表排除），
    /// 或若干 .m2ts / .clpi（盘上有由它们组成的播放列表时按它排序）。
    /// 每段各自编码成合规的流，按片段命名：00023.pes + 00023.pes.mui（及 00023.sup）；
    /// 没有字幕的片段写一条空字幕流。时间严格取自 MPLS / CLPI，逐帧对齐
    #[arg(long, value_name = "PATH", num_args = 1..)]
    pub split: Vec<PathBuf>,

    /// 分割时指定播放列表（如 00001），原盘目录里有几个同长版本时用
    #[arg(long, value_name = "NAME", requires = "split")]
    pub playlist: Option<String>,

    /// 分割时整片字幕的时间原点：auto（默认：播放列表起点；字幕从 01:00:00:00 起算时自动识别），
    /// 或时码 HH:MM:SS:FF（字幕里这个时刻 = 播放列表起点，可带负号）
    #[arg(
        long = "split-offset",
        value_name = "TC|auto",
        default_value = "auto",
        requires = "split"
    )]
    pub split_offset: String,

    /// 详细输出（debug 级别日志）
    #[arg(short = 'v', long, conflicts_with = "quiet")]
    pub verbose: bool,

    /// 静默模式（仅输出 warning 及以上）
    #[arg(short = 'q', long, conflicts_with = "verbose")]
    pub quiet: bool,

    /// 周期重绘间隔（秒）：长事件按此周期强制重发位图，改善中途跳转/拖动
    /// 后的字幕恢复速度。0 = 关闭（默认）。建议值 5-10。
    #[arg(long = "redraw-period", default_value = "0", value_name = "SEC")]
    pub redraw_period: f64,

    /// 并行编码线程数（0 = 自动按 CPU 核心数，1 = 单线程）
    #[arg(short = 't', long = "threads", default_value = "0", value_name = "N")]
    pub threads: usize,

    /// 解码器物理上放不下某个 DisplaySet 时怎么办。
    ///
    /// 预算很硬：一帧（23.976fps ≈ 41.7 ms）只够解约 667k 像素，逐帧重发大对象的
    /// 特效段（整屏淡入最典型）必然超预算。
    ///
    /// drop（默认）= 丢掉放不下的那一帧，画面停在上一帧、时码不动，只损失该特效
    /// 段的时间分辨率，输出可被 Scenarist UHD 导入；
    /// keep = 一帧不丢，但导入校验会报错（用来看「本该长什么样」）；
    /// fail = 有放不下的就报错退出，附成因与改法。
    #[arg(
        long = "on-infeasible",
        default_value = "drop",
        value_name = "POLICY",
        value_parser = ["drop", "keep", "fail"]
    )]
    pub on_infeasible: String,

    /// 进度输出方式：auto（终端显示进度条，重定向时关闭）/ bar（强制进度条）
    /// / json（行分隔 JSON，供 GUI 或脚本读取，进度与日志同在一条 stderr 流）
    /// / none（关闭）
    #[arg(long = "progress", default_value = "auto", value_name = "MODE")]
    pub progress: String,

    /// 显示版本与作者信息（仅 `--version`，避免与 `-v/--verbose` 混淆）
    #[arg(long = "version", action = clap::ArgAction::Version)]
    pub version: Option<bool>,
}

impl Cli {
    /// `--on-infeasible` 的字符串 → 枚举。clap 的 `value_parser` 已经限定了
    /// 取值，这里的 `_` 分支只是兜底，等于默认的 `Drop`。
    pub fn on_infeasible(&self) -> crate::core::OnInfeasible {
        use crate::core::OnInfeasible;
        match self.on_infeasible.as_str() {
            "keep" => OnInfeasible::Keep,
            "fail" => OnInfeasible::Fail,
            _ => OnInfeasible::Drop,
        }
    }
}

/// 输入是不是 SUP：扩展名是 `.sup`（大小写不敏感），或文件以 PGS 段头 `PG` 开头。
///
/// 看内容是为了扩展名不可靠的情况（有人把 SUP 存成 `.pgs`、`.bin`）；
/// BDN+XML 以 `<?xml` 或 `<BDN` 开头，不会误判。
pub fn input_is_sup(path: &Path) -> bool {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sup"))
    {
        return true;
    }
    use std::io::Read;
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|_| head == *b"PG")
}

/// 根据输出路径推导三个文件路径：(sup, pes, mui)。
///
/// - SUP 文件：`base.sup`
/// - PES 文件：`base.pes`
/// - MUI 文件：`base.pes.mui`（Scenarist/ScenariStream 约定：MUI 是 PES 文件的附属文件）
///
/// 若 output 含 .sup / .pes / .mui 扩展名，去除后作为基础名。
pub fn derive_output_paths(output: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let base = strip_known_extension(output);
    // 用**追加**而非 with_extension：后者会替换掉任何已有扩展名，
    // 导致 `-o movie.chs` 与 `-o movie.eng` 都写成 movie.sup 互相覆盖。
    // 语言/版本后缀属于基础名的一部分，必须原样保留。
    let sup = append_ext(&base, "sup");
    let pes = append_ext(&base, "pes");
    // MUI 命名遵循 ScenariStream 约定：pes_file + ".mui"
    // 即 PES 为 "001HDR.pes" 时，MUI 为 "001HDR.pes.mui"
    let mui = append_ext(&pes, "mui");
    (sup, pes, mui)
}

/// 在路径末尾追加扩展名（保留已有扩展名）。
fn append_ext(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

/// 仅去除 SUPes 自己产出的扩展名（.sup / .pes / .mui），其余原样保留。
///
/// **反复剥**，直到末尾不再是这三者之一：MUI 的全名是 `x.pes.mui`，只剥一层
/// 会剩下 `x.pes`，于是 `-o x.pes.mui` 产出 `x.pes.sup` / `x.pes.pes` /
/// `x.pes.pes.mui`——用户把上次的 MUI 路径贴进来就会踩到。
fn strip_known_extension(path: &Path) -> PathBuf {
    let mut base = path.to_path_buf();
    while base.extension().is_some_and(|e| {
        ["sup", "pes", "mui"]
            .iter()
            .any(|k| e.eq_ignore_ascii_case(k))
    }) {
        base = base.with_extension("");
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_derive_output_paths_with_sup_ext() {
        let (sup, pes, mui) = derive_output_paths(&PathBuf::from("output.sup"));
        assert_eq!(sup, PathBuf::from("output.sup"));
        assert_eq!(pes, PathBuf::from("output.pes"));
        assert_eq!(mui, PathBuf::from("output.pes.mui"));
    }

    #[test]
    fn test_derive_output_paths_with_pes_ext() {
        let (sup, pes, mui) = derive_output_paths(&PathBuf::from("/tmp/subtitle.pes"));
        assert_eq!(sup, PathBuf::from("/tmp/subtitle.sup"));
        assert_eq!(pes, PathBuf::from("/tmp/subtitle.pes"));
        assert_eq!(mui, PathBuf::from("/tmp/subtitle.pes.mui"));
    }

    #[test]
    fn test_derive_output_paths_keeps_language_suffix() {
        // 语言/版本后缀必须保留，否则多语种输出会互相覆盖
        let (sup, pes, mui) = derive_output_paths(&PathBuf::from("movie.chs"));
        assert_eq!(sup, PathBuf::from("movie.chs.sup"));
        assert_eq!(pes, PathBuf::from("movie.chs.pes"));
        assert_eq!(mui, PathBuf::from("movie.chs.pes.mui"));

        let (sup2, _, _) = derive_output_paths(&PathBuf::from("movie.eng"));
        assert_ne!(sup, sup2, "不同语言后缀不得产出同名文件");
    }

    /// 把上次产出的 MUI 路径当 `-o` 传进来，得到的必须还是同一组文件。
    #[test]
    fn test_derive_output_paths_from_mui_path() {
        let (sup, pes, mui) = derive_output_paths(&PathBuf::from("out/片名.pes.mui"));
        assert_eq!(sup, PathBuf::from("out/片名.sup"));
        assert_eq!(pes, PathBuf::from("out/片名.pes"));
        assert_eq!(mui, PathBuf::from("out/片名.pes.mui"));
        // 大小写不敏感，且语言后缀照样保留
        let (sup, _, _) = derive_output_paths(&PathBuf::from("movie.chs.PES.MUI"));
        assert_eq!(sup, PathBuf::from("movie.chs.sup"));
    }

    #[test]
    fn test_derive_output_paths_no_ext() {
        let (sup, pes, mui) = derive_output_paths(&PathBuf::from("subtitle"));
        assert_eq!(sup, PathBuf::from("subtitle.sup"));
        assert_eq!(pes, PathBuf::from("subtitle.pes"));
        assert_eq!(mui, PathBuf::from("subtitle.pes.mui"));
    }
}
