// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN+XML → PGS（SUP 和/或 PES+MUI）的编码作业，以及合规报告。
//!
//! 所有"最后要编码"的路径都汇到这里：直接编 BDN+XML、SUP 重新编码、SDR↔HDR
//! 转换后再编码——同一份编码代码，产出质量因此等价。

use crate::cli::Cli;
use crate::image::ColorMatrix;
use anyhow::{Context, Result, bail};
use std::time::Instant;

/// BDN+XML → SUP 和/或 PES+MUI（`-o` 给出输出基名）。
///
/// SUP 输入的"重新编码"也走这里：先渲染成临时 BDN+XML，再原样交给本函数——
/// 两条路用的是同一份编码代码，产出质量因此等价。
pub fn encode_bdn_file(
    args: &Cli,
    xml: &std::path::Path,
    color_matrix: ColorMatrix,
    output_sup: bool,
    output_pes: bool,
) -> Result<()> {
    log::info!("解析 BDNXML: {}", xml.display());
    let doc = crate::bdn::BdnDocument::parse(xml)
        .with_context(|| format!("解析 BDNXML 失败: {}", xml.display()))?;
    log::info!(
        "BDNXML 解析完成：{}x{}，{} 个事件",
        doc.format.width,
        doc.format.height,
        doc.events.len()
    );
    // 帧率单独成行并给出精确分数与 PCS 编码：编码全程以此为准，
    // 用错帧率会让字幕与画面逐渐错位，这里让它一眼可核对。
    log::info!(
        "帧率：{} fps（精确 {}/{}，PCS 编码 0x{:02X}）— 取自 BDNXML 的 FrameRate 属性",
        doc.fps,
        doc.fps.numerator,
        doc.fps.denominator,
        doc.fps.pcs_byte
    );

    if doc.events.is_empty() {
        bail!("BDNXML 中没有有效事件");
    }

    let (video_w, video_h) = (doc.format.width as u16, doc.format.height as u16);

    let (sup_path, pes_path, mui_path) = crate::cli::derive_output_paths(&args.output);

    if output_sup {
        log::info!("将输出 SUP: {}", sup_path.display());
    }
    if output_pes {
        log::info!(
            "将输出 PES: {} + MUI: {}",
            pes_path.display(),
            mui_path.display()
        );
    }

    // 4. 编码 + 5. 合规性校验（单次编码，不做码率自适应降级重编码）
    //
    // RLE 体积不随 max_colors 显著变化（编的是游程而非颜色数），降色重编码省不下
    // 码率、只损画质，还让编码时间翻几倍。所以只编一次（max_colors=255），
    // 传输负载按商业零售碟的实测范围评估（见 `compliance::TransferReport`）。
    // 输出含 PES+MUI 时必须走严格模式（Scenarist 导入约束）；
    // 仅输出 SUP 时走宽松模式：保留原始时码与完整解码窗口，零顺延、少丢弃，
    // 代价是该 SUP 不保证能被 Scenarist 导入（用 tsMuxeR 封装、碟机播放不受影响）。
    let strict = output_pes;
    if !strict {
        log::info!("仅输出 SUP：启用宽松模式");
        log::info!("  · 保留每个 DS 的原始时码，不做 Scenarist 导入所需的 DTS 钳制与 PTS 顺延");
        log::info!(
            "  · 该 SUP 适合 tsMuxeR 封装后在蓝光机播放；如需导入 Scenarist，请用默认输出或 --pes-only"
        );
    }
    log::info!(
        "开始编码（色彩矩阵 {:?}，max_colors=255，重绘周期 {}，线程 {}）",
        color_matrix,
        if args.redraw_period > 0.0 {
            format!("{}s", args.redraw_period)
        } else {
            "关闭".into()
        },
        if args.threads == 0 {
            "自动".to_string()
        } else {
            args.threads.to_string()
        }
    );
    let start_encode = Instant::now();
    let epochs = encode_doc(args, &doc, color_matrix, strict)?;
    log::info!(
        "编码完成：{} 个 Epoch，耗时 {:.1}s",
        epochs.len(),
        start_encode.elapsed().as_secs_f64()
    );
    let report = report_compliance(&epochs, video_w, video_h, doc.fps, strict);
    // 码率与传输负载。参照系是同类素材的商业零售碟，理由见 `TransferReport`
    if let Some(ref t) = report.transfer {
        log::info!(
            "码率统计：总 {:.1} KB，时长 {:.2}s，平均 {:.0} kbps，1 秒峰值 {:.1} Mbps",
            t.total_bytes as f64 / 1024.0,
            t.duration_secs,
            t.average_bitrate / 1000.0,
            t.peak_1s_bitrate / 1e6
        );
        log::info!(
            "传输负载：1 MiB 编码缓冲下需 {:.1} Mbps（商业零售碟同类素材实测 14.4–18.2 Mbps）",
            t.required_rate / 1e6
        );
    }

    if output_sup {
        crate::output::SupWriter::write(&sup_path, &epochs)
            .with_context(|| format!("写出 SUP 失败: {}", sup_path.display()))?;
        log::info!("SUP 文件已生成: {}", sup_path.display());
    }
    if output_pes {
        crate::output::PesMuiWriter::write(&pes_path, &mui_path, &epochs)
            .with_context(|| format!("写出 PES+MUI 失败: {}", pes_path.display()))?;
        log::info!("PES 文件已生成: {}", pes_path.display());
        log::info!("MUI 文件已生成: {}", mui_path.display());
    }
    Ok(())
}

/// 编码一份已解析的 BDN 文档（只编码，不写文件、不做合规汇报）。
pub fn encode_doc(
    args: &Cli,
    doc: &crate::bdn::BdnDocument,
    color_matrix: ColorMatrix,
    strict: bool,
) -> Result<Vec<crate::pgs::Epoch>> {
    let cfg = crate::core::EpochEncoderConfig {
        color_matrix,
        redraw_period: args.redraw_period,
        threads: args.threads,
        strict,
        on_infeasible: args.on_infeasible(),
    };
    crate::core::encode_document(doc, &cfg).context("编码失败")
}

/// 编码的收口：给了分割时间轴就按片段分割编码，否则整份编码到 `-o`。
pub fn encode_bdn(
    args: &Cli,
    xml: &std::path::Path,
    color_matrix: ColorMatrix,
    output_sup: bool,
    output_pes: bool,
    split: Option<&crate::bdmv::Segmentation>,
) -> Result<()> {
    match split {
        Some(seg) => super::split::encode(args, xml, color_matrix, output_sup, output_pes, seg),
        None => encode_bdn_file(args, xml, color_matrix, output_sup, output_pes),
    }
}

/// 合规校验并按严重度汇报，返回完整报告（码率统计要用）。
pub fn report_compliance(
    epochs: &[crate::pgs::Epoch],
    video_w: u16,
    video_h: u16,
    fps: crate::pgs::timecode::Fps,
    strict: bool,
) -> crate::pgs::compliance::ComplianceReport {
    log::info!("执行合规性校验...");
    let report = crate::pgs::compliance::full_compliance_check(epochs, video_w, video_h, fps);
    if report.is_compliant {
        log::info!("合规性校验通过");
    } else {
        let errors = report
            .issues
            .iter()
            .filter(|i| i.severity == crate::pgs::compliance::IssueSeverity::Error)
            .count();
        let warnings = report
            .issues
            .iter()
            .filter(|i| i.severity == crate::pgs::compliance::IssueSeverity::Warning)
            .count();
        log::warn!("合规性校验发现 {} 个错误、{} 个警告", errors, warnings);
        // 每种严重度只逐条列前几条，其余进调试日志（-v 可见）。
        //
        // 宽松模式一部片能有上千条"刻意保留"的时序提示，全部逐行打出来，GUI 的
        // 日志面板就被它们刷满，真正该看的那一两行反而找不到了。前几条足够看出
        // 是哪一类问题、出在哪一段。
        const LISTED: usize = 20;
        for sev in [
            crate::pgs::compliance::IssueSeverity::Error,
            crate::pgs::compliance::IssueSeverity::Warning,
        ] {
            let same: Vec<_> = report.issues.iter().filter(|i| i.severity == sev).collect();
            for (k, issue) in same.iter().enumerate() {
                match (k < LISTED, sev) {
                    (true, crate::pgs::compliance::IssueSeverity::Error) => {
                        log::error!("{}", issue.message)
                    }
                    (true, crate::pgs::compliance::IssueSeverity::Warning) => {
                        log::warn!("{}", issue.message)
                    }
                    (false, _) => log::debug!("{}", issue.message),
                }
            }
            if same.len() > LISTED {
                log::warn!(
                    "  · 另有 {} 条{}未逐条列出（加 -v 查看全部）",
                    same.len() - LISTED,
                    if sev == crate::pgs::compliance::IssueSeverity::Error {
                        "错误"
                    } else {
                        "警告"
                    }
                );
            }
        }
        if errors > 0 {
            log::warn!("存在合规性错误，输出文件可能无法被商业蓝光制作软件接受");
            // 宽松模式下「解码顺序」那一类错误是**刻意保留**的，不是缺陷：
            // 商业零售碟在同一部片上违反同一条判据 985 次，照样正常播。
            // 不说清楚的话，用户看到一串红字会以为编码坏了。
            if !strict {
                log::warn!(
                    "  · 其中「解码顺序」一类是宽松模式有意保留的（商业零售碟同一部片违反 985 次）：\
                     不深压 DTS 才能避免对象缓冲被提前改写，那正是碟机上撕裂／闪烁的来源"
                );
                log::warn!(
                    "  · 需要导入 Scenarist 的话请用默认输出或 --pes-only，那条路径仍走严格时序"
                );
            }
        }
    }
    report
}
