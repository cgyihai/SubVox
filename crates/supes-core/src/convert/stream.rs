// SPDX-License-Identifier: GPL-3.0-or-later
//! SUP / PES+MUI 输入 → SUP / PES+MUI / BDN+XML（可带 SDR↔HDR）。
//!
//! `--to` 定产出什么，`--reencode` 定怎么产出：
//!
//! | `--to` | 不加 `--reencode` | 加 `--reencode` |
//! |---|---|---|
//! | `sup` / `pes` / `both` | 段原样换容器（带 `--tone` 时只改调色板） | 渲染回像素 → 临时 BDN+XML → 编码（只出 SUP 走宽松时序，含 PES 走严格时序，与 BDN+XML 输入同一规则） |
//! | `bdn` | 渲染每一帧，写 PNG + XML | —— |
//!
//! 默认互转：SUP 输入出 PES+MUI，PES 输入出 SUP。

use super::encode::{encode_bdn, report_compliance};
use super::tone::{ToneRequest, apply_to_epochs, log_report, probe_usage};
use super::{InputKind, Target, TempDir, log_capped, resolve_matrix, thread_count};
use crate::cli::{Cli, derive_output_paths};
use crate::image::ColorMatrix;
use crate::sup::SupStream;
use crate::sup::bdn_writer::{BdnSummary, BdnWriter};
use anyhow::{Context, Result, bail};
use std::path::Path;

pub fn run(
    args: &Cli,
    kind: InputKind,
    tone: Option<ToneRequest>,
    split: Option<&crate::bdmv::Segmentation>,
) -> Result<()> {
    let target = Target::resolve(args, kind);
    if args.reencode && target == Target::Bdn {
        bail!("--reencode 与 --to bdn 不能同用：导出 BDN+XML 本来就是渲染回像素");
    }
    if split.is_some() && target == Target::Bdn {
        bail!("--split 产出 SUP / PES+MUI（--to sup / pes / both），不产出 BDN+XML");
    }
    // 分割必须重新编码：每个片段要从 EpochStart 开始、各自合规，段原样搬不过去
    let reencode = args.reencode || split.is_some();
    if split.is_some() && !args.reencode {
        log::info!("分割按片段重新编码（每段从 EpochStart 开始、各自合规）");
    }
    if target != Target::Bdn && split.is_none() {
        let (sup, pes, mui) = derive_output_paths(&args.output);
        let src_mui = crate::sup::pes_reader::mui_path_of(&args.input);
        for src in [args.input.as_path(), src_mui.as_path()] {
            super::refuse_overwriting_input(src, &[&sup, &pes, &mui])?;
        }
    }

    log::info!("读取 {}: {}", kind.label(), args.input.display());
    let mut stream = match kind {
        InputKind::Pes => crate::sup::read_pes_mui(&args.input),
        _ => crate::sup::read_sup(&args.input),
    }
    .with_context(|| format!("解析 {} 失败: {}", kind.label(), args.input.display()))?;
    log::info!(
        "{} 解析完成：{}x{}，{} fps（{}），{} 个 Epoch / {} 个 DisplaySet",
        kind.label(),
        stream.video_w,
        stream.video_h,
        stream.fps,
        if stream.fps_inferred {
            "由 PTS 间隔推断"
        } else {
            "取自 PCS"
        },
        stream.epochs.len(),
        stream.ds_count()
    );
    log_capped("解析", &stream.warnings);

    // 流的矩阵：换算后以目标一侧为准（HDR 恒为 2020）。只有渲染回像素
    // （→ BDN、重新编码）才用得上；原样换容器不碰颜色
    let height = stream.video_h as u32;
    let renders = target == Target::Bdn || reencode;
    let matrix = match tone {
        Some(req) => {
            let sdr = sdr_side_matrix(args, height, None)?;
            let usage =
                crate::sup::render::pixel_usage(&stream.epochs, stream.video_w, stream.video_h);
            let tm = req.build(sdr, &probe_usage(&usage))?;
            let report = apply_to_epochs(&mut stream.epochs, &tm, &usage);
            log_report(&req, "调色板项（位图、时码、结构未动）", &report);
            ColorMatrix::from_pgs(tm.target_matrix())
        }
        None if !renders => ColorMatrix::Bt709, // 用不上
        None => {
            // 自动时看内容判断 HDR：UHD 碟的字幕也是 1080 行
            let hdr = height >= 2160
                || (args.bt == "auto"
                    && height > 576
                    && super::looks_hdr(&super::tone::probe_usage(
                        &crate::sup::render::pixel_usage(
                            &stream.epochs,
                            stream.video_w,
                            stream.video_h,
                        ),
                    )));
            resolve_matrix(&args.bt, height, hdr, "")?
        }
    };

    let (want_sup, want_pes) = target.wants();
    if target == Target::Bdn {
        log::info!("→ BDN+XML：渲染每一帧，写出 PNG + XML");
        let summary = render_to_bdn(args, &stream, matrix, &args.output)?;
        log::info!("BDN XML 已生成: {}", summary.xml.display());
        log::info!(
            "PNG 已写入: {}（{} 张）",
            args.output.display(),
            summary.events
        );
    } else if reencode {
        log::info!(
            "→ 重新编码（渲染回像素 → BDN+XML → {}）",
            if want_pes {
                "严格时序"
            } else {
                "宽松时序"
            }
        );
        let tmp = TempDir::new("supes_reencode")?;
        let summary = render_to_bdn(args, &stream, matrix, tmp.path())?;
        log::info!("中间 BDN+XML：{} 个事件，开始重新编码", summary.events);
        encode_bdn(args, &summary.xml, matrix, want_sup, want_pes, split)?;
    } else {
        let (sup_path, pes_path, mui_path) = derive_output_paths(&args.output);
        if want_sup {
            if tone.is_none() && kind == InputKind::Sup {
                log::info!("SUP → SUP 且不做转换：产物与源逐字节相同");
            }
            crate::output::SupWriter::write(&sup_path, &stream.epochs)
                .with_context(|| format!("写出 SUP 失败: {}", sup_path.display()))?;
            log::info!("SUP 文件已生成: {}", sup_path.display());
        }
        if want_pes {
            // 原样封装：能不能导入 Scenarist 取决于源本身，先用同一套合规校验摆出来
            log::info!("→ PES+MUI：原样封装（段结构不变）");
            let report = report_compliance(
                &stream.epochs,
                stream.video_w,
                stream.video_h,
                stream.fps,
                true,
            );
            if !report.is_compliant {
                log::warn!(
                    "源本身有合规错误，原样封装的 PES+MUI 导入 Scenarist 可能被拒；\
                     加 --reencode 可重新编码成合规的 PES+MUI"
                );
            }
            crate::output::PesMuiWriter::write(&pes_path, &mui_path, &stream.epochs)
                .with_context(|| format!("写出 PES+MUI 失败: {}", pes_path.display()))?;
            log::info!("PES 文件已生成: {}", pes_path.display());
            log::info!("MUI 文件已生成: {}", mui_path.display());
        }
    }
    Ok(())
}

/// `--tone` 时 SDR 一侧的矩阵：`-b` 指定的（不能是 2020）、调用方从输入
/// 里读到的 `colorSpace` 标注，或按分辨率自动。
///
/// `annotated` 是 BDN 文档声明的矩阵；流式输入（SUP / PES）没有这种元
/// 数据，传 `None`。SDR→HDR 时把源文档的标注传进来才合理：那是「像素
/// 是按哪个矩阵写的」的直接证据。
pub fn sdr_side_matrix(
    args: &Cli,
    height: u32,
    annotated: Option<ColorMatrix>,
) -> Result<ColorMatrix> {
    if args.bt == "2020" {
        bail!("配合 --tone 时 -b 指的是 SDR 一侧的矩阵（601 / 709 / auto）；HDR 一侧恒为 2020");
    }
    if args.bt == "auto"
        && let Some(m) = annotated
    {
        log::info!(
            "SDR 一侧色彩矩阵：{}（取自 BDN colorSpace 标注）",
            super::matrix_label(m)
        );
        return Ok(m);
    }
    resolve_matrix(&args.bt, height, false, "SDR 一侧")
}

/// 渲染整条流并写成 BDN+XML（PNG + XML）到 `dir`。
fn render_to_bdn(
    args: &Cli,
    stream: &SupStream,
    matrix: ColorMatrix,
    dir: &Path,
) -> Result<BdnSummary> {
    let title = args
        .input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitle".into());
    let mut writer = BdnWriter::new(dir, stream.fps, thread_count(args))?;
    let prog = crate::progress::reporter();
    prog.begin("render", "渲染字幕画面", stream.ds_count());
    let mut failed: Option<anyhow::Error> = None;
    let warnings = crate::sup::render::render_stream(
        &stream.epochs,
        stream.video_w,
        stream.video_h,
        matrix,
        |frame| {
            if failed.is_none()
                && let Err(e) = writer.push(frame)
            {
                failed = Some(e);
            }
            prog.inc(1);
        },
    );
    prog.end();
    if let Some(e) = failed {
        return Err(e);
    }
    log_capped("渲染", &warnings);
    let summary = writer.finish(&title, stream.video_w, stream.video_h, matrix)?;
    log::info!(
        "渲染完成：{} 个事件（相邻相同画面合并 {} 个，同帧覆盖 {} 个）",
        summary.events,
        summary.merged,
        summary.collisions
    );
    if summary.out_of_order > 0 {
        log::warn!(
            "{} 个 DisplaySet 的 PTS 倒退（坏流），没有生成事件",
            summary.out_of_order
        );
    }
    Ok(summary)
}
