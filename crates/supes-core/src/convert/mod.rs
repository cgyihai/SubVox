// SPDX-License-Identifier: GPL-3.0-or-later
//! 作业编排：输入是什么、要做什么、产出什么。
//!
//! | 输入 | 产出 | 模块 |
//! |---|---|---|
//! | BDN+XML | SUP / PES+MUI（编码） | [`encode`] |
//! | BDN+XML + `--tone` | 转换后再编码，或 `--to bdn` 另存 BDN+XML | [`bdn`] |
//! | SUP / PES+MUI | SUP / PES+MUI / BDN+XML（可带 `--tone`） | [`stream`] |
//! | 以上任一 + `--split` | 按原盘片段分割，逐段编码 | [`split`] |
//!
//! 色彩的两个问题也在这一层定下来：用哪个 Y'CbCr 矩阵（[`resolve_matrix`]），
//! 要不要做 SDR ↔ HDR（[`tone`]）。

pub mod bdn;
pub mod encode;
pub mod split;
pub mod stream;
pub mod tone;

use crate::cli::Cli;
use crate::image::ColorMatrix;
use anyhow::{Context, Result, bail};
use std::path::Path;

/// 输入文件的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Bdn,
    Sup,
    Pes,
}

impl InputKind {
    /// 按扩展名判断；扩展名认不出时看内容（SUP 以 `PG` 段头开头）。
    pub fn detect(path: &Path) -> Self {
        let ext = path.extension().map(|e| e.to_ascii_lowercase());
        match ext.as_deref().and_then(|e| e.to_str()) {
            Some("pes") => InputKind::Pes,
            Some("sup") => InputKind::Sup,
            Some("xml") => InputKind::Bdn,
            _ if crate::cli::input_is_sup(path) => InputKind::Sup,
            _ => InputKind::Bdn,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            InputKind::Bdn => "BDN+XML",
            InputKind::Sup => "SUP",
            InputKind::Pes => "PES+MUI",
        }
    }
}

/// 产出什么。三种输入同一套取值（`--to`），怎么产出（编码 / 原样转封装 / 渲染）
/// 由输入种类与 `--reencode` 决定——两个维度分开，选项才不会互相重叠。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Sup,
    Pes,
    Both,
    Bdn,
}

impl Target {
    /// `--to`（或旧写法 `--sup-only` / `--pes-only`）→ 产出；都没给按输入种类取默认：
    /// BDN+XML 两套都出，SUP / PES 互转。
    pub fn resolve(args: &Cli, kind: InputKind) -> Self {
        match (args.to.as_deref(), args.sup_only, args.pes_only) {
            (Some("sup"), ..) | (None, true, _) => Target::Sup,
            (Some("pes"), ..) | (None, _, true) => Target::Pes,
            (Some("both"), ..) => Target::Both,
            (Some(_), ..) => Target::Bdn,
            (None, false, false) => match kind {
                InputKind::Bdn => Target::Both,
                InputKind::Sup => Target::Pes,
                InputKind::Pes => Target::Sup,
            },
        }
    }

    /// (要 SUP, 要 PES+MUI)
    pub fn wants(self) -> (bool, bool) {
        match self {
            Target::Sup => (true, false),
            Target::Pes => (false, true),
            Target::Both => (true, true),
            Target::Bdn => (false, false),
        }
    }
}

/// 按分辨率与"是不是 HDR 信号"自动选矩阵。
///
/// * 标清（≤ 576 行）：601
/// * HDR（UHD 碟的字幕直接写在 HDR 信号里）：2020
/// * 其余：709
///
/// 白、灰、黑在三种矩阵下完全相同，选错只影响彩色字幕的色相。
pub fn auto_matrix(height: u32, hdr: bool) -> ColorMatrix {
    if height <= 576 {
        ColorMatrix::Bt601
    } else if hdr {
        ColorMatrix::Bt2020
    } else {
        ColorMatrix::Bt709
    }
}

/// `-b` 的取值 + 场景 → 实际用的矩阵，并把理由写进日志。
///
/// `hdr` 表示这一侧是 HDR 信号。显式给了 `-b` 就照办。
pub fn resolve_matrix(arg: &str, height: u32, hdr: bool, side: &str) -> Result<ColorMatrix> {
    let (m, why) = match arg {
        "601" => (ColorMatrix::Bt601, "手动指定".to_string()),
        "709" => (ColorMatrix::Bt709, "手动指定".to_string()),
        "2020" => (ColorMatrix::Bt2020, "手动指定".to_string()),
        "auto" => (
            auto_matrix(height, hdr),
            format!("自动：{height} 行{}", if hdr { " HDR" } else { " SDR" }),
        ),
        other => bail!("不支持的色彩矩阵 {other}，可选 auto / 601 / 709 / 2020"),
    };
    log::info!("{side}色彩矩阵：{}（{why}）", matrix_label(m));
    Ok(m)
}

/// 字幕本身看起来是不是 HDR（PQ）信号（判据见 [`crate::pgs_color::white::WhiteProbe::looks_hdr`]），
/// 并把依据写进日志。测不准（几乎没有白色正文）时按 SDR 处理。
pub fn looks_hdr(probe: &crate::pgs_color::white::WhiteProbe) -> bool {
    let (Some(hdr), Some(e)) = (probe.looks_hdr(), probe.white_signal()) else {
        return false;
    };
    log::info!(
        "正文白 Y≈{:.0}（信号 {:.0}%）：{}",
        16.0 + 219.0 * e,
        e * 100.0,
        if hdr {
            format!(
                "按 HDR 字幕处理（PQ 下约 {:.0} 尼特）",
                crate::pgs_color::transfer::pq_to_nits(e)
            )
        } else {
            "按 SDR 字幕处理".to_string()
        }
    );
    hdr
}

pub fn matrix_label(m: ColorMatrix) -> &'static str {
    match m {
        ColorMatrix::Bt601 => "BT.601",
        ColorMatrix::Bt709 => "BT.709",
        ColorMatrix::Bt2020 => "BT.2020",
    }
}

/// 逐条报警告，但只列前 20 条，其余进调试日志（与合规报告同一规矩）。
pub fn log_capped(stage: &str, warnings: &[String]) {
    const LISTED: usize = 20;
    for (k, w) in warnings.iter().enumerate() {
        if k < LISTED {
            log::warn!("{stage}：{w}");
        } else {
            log::debug!("{stage}：{w}");
        }
    }
    if warnings.len() > LISTED {
        log::warn!(
            "  · {stage}另有 {} 条警告未逐条列出（加 -v 查看全部）",
            warnings.len() - LISTED
        );
    }
}

/// 产物路径与输入是同一个文件时拒绝执行。
///
/// PES → PES（换调色板）、SUP → SUP 时，输出基名沿用输入名、又没换目录，
/// 算出来的产物就是源文件本身：先读后写不会读坏，但源就此没了。
pub fn refuse_overwriting_input(input: &Path, outputs: &[&Path]) -> Result<()> {
    let Ok(src) = std::fs::canonicalize(input) else {
        return Ok(());
    };
    for out in outputs {
        let dir = out.parent().filter(|d| !d.as_os_str().is_empty());
        let resolved = match (
            dir.map_or(std::env::current_dir(), std::fs::canonicalize),
            out.file_name(),
        ) {
            (Ok(d), Some(name)) => d.join(name),
            _ => continue,
        };
        // Windows 的文件名不分大小写
        let same = if cfg!(windows) {
            resolved.to_string_lossy().to_lowercase() == src.to_string_lossy().to_lowercase()
        } else {
            resolved == src
        };
        if same {
            bail!(
                "产物 {} 就是输入文件本身，写出会把源覆盖掉；请换一个输出目录或输出名",
                out.display()
            );
        }
    }
    Ok(())
}

/// 可用线程数（`-t 0` = 按 CPU 核心数）。
pub fn thread_count(args: &Cli) -> usize {
    if args.threads == 0 {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    } else {
        args.threads
    }
}

/// 用完即删的临时目录（中间 BDN+XML 放这里）。
///
/// 出错提前返回、甚至 panic 展开时也会删掉——中间产物动辄几千张 PNG，
/// 不能留在用户的临时目录里越积越多。
pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("无法创建临时目录 {}", dir.display()))?;
        Ok(Self(dir))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auto_matrix_by_resolution_and_signal() {
        assert_eq!(auto_matrix(480, false), ColorMatrix::Bt601);
        assert_eq!(auto_matrix(576, true), ColorMatrix::Bt601);
        assert_eq!(auto_matrix(1080, false), ColorMatrix::Bt709);
        assert_eq!(auto_matrix(2160, false), ColorMatrix::Bt709);
        assert_eq!(auto_matrix(2160, true), ColorMatrix::Bt2020);
    }

    /// 按正文白判断 HDR：实测 HDR 碟正文 Y123–132，SDR 碟 Y181–234；
    /// 几乎没有中性正文时不下结论。
    #[test]
    fn test_looks_hdr_by_body_white() {
        use crate::pgs_color::white::WhiteProbe;
        let probe = |y: u8| {
            let mut p = WhiteProbe::default();
            p.add_ycbcr(y, 128, 128, 255, 50_000);
            p.add_ycbcr(16, 128, 128, 255, 40_000);
            p
        };
        for y in [123, 128, 132, 150] {
            assert!(looks_hdr(&probe(y)), "Y{y}");
        }
        for y in [181, 192, 234] {
            assert!(!looks_hdr(&probe(y)), "Y{y}");
        }
        let mut colour_only = WhiteProbe::default();
        colour_only.add_ycbcr(16, 128, 128, 255, 1_000_000);
        colour_only.add_ycbcr(120, 128, 128, 255, 100);
        assert!(!looks_hdr(&colour_only));
    }

    /// 产物落在输入文件上要拒绝（大小写不同也算同一个文件，Windows 上）；
    /// 换了扩展名或目录的不受影响。
    #[test]
    fn test_refuses_to_overwrite_input() {
        let dir = std::env::temp_dir().join("supes_overwrite 测试");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("片名.pes");
        std::fs::write(&src, b"x").unwrap();
        assert!(refuse_overwriting_input(&src, &[&dir.join("片名.pes")]).is_err());
        if cfg!(windows) {
            assert!(refuse_overwriting_input(&src, &[&dir.join("片名.PES")]).is_err());
        }
        assert!(refuse_overwriting_input(&src, &[&dir.join("片名.sup")]).is_ok());
        assert!(refuse_overwriting_input(&src, &[&dir.join("sub").join("片名.pes")]).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--to` 三种输入同一套取值；旧写法等价；缺省按输入种类。
    #[test]
    fn test_target_resolution() {
        use clap::Parser;
        let t = |argv: &[&str], kind| {
            let mut v = vec!["supes", "-i", "x", "-o", "y"];
            v.extend_from_slice(argv);
            Target::resolve(&Cli::try_parse_from(v).unwrap(), kind)
        };
        assert_eq!(t(&[], InputKind::Bdn), Target::Both);
        assert_eq!(t(&[], InputKind::Sup), Target::Pes);
        assert_eq!(t(&[], InputKind::Pes), Target::Sup);
        assert_eq!(t(&["--to", "sup"], InputKind::Bdn), Target::Sup);
        assert_eq!(t(&["--sup-only"], InputKind::Bdn), Target::Sup);
        assert_eq!(t(&["--pes-only"], InputKind::Sup), Target::Pes);
        assert_eq!(t(&["--to", "both"], InputKind::Pes), Target::Both);
        assert_eq!(t(&["--to", "bdn"], InputKind::Sup), Target::Bdn);
        // 新旧写法不能同时给
        assert!(
            Cli::try_parse_from(["supes", "-i", "x", "-o", "y", "--to", "pes", "--sup-only"])
                .is_err()
        );
    }

    #[test]
    fn test_input_kind_detection() {
        assert_eq!(InputKind::detect(Path::new("a.PES")), InputKind::Pes);
        assert_eq!(InputKind::detect(Path::new("a.sup")), InputKind::Sup);
        assert_eq!(InputKind::detect(Path::new("不存在.xml")), InputKind::Bdn);
    }
}
