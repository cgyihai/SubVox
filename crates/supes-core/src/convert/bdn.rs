// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN+XML 输入：直接编码，或先做 SDR↔HDR 再编码 / 另存 BDN+XML。

use super::encode::encode_bdn;
use super::stream::sdr_side_matrix;
use super::tone::{ToneReport, ToneRequest, convert_png, log_report, probe_pngs};
use super::{InputKind, Target, TempDir, resolve_matrix, thread_count};
use crate::bdn::BdnDocument;
use crate::cli::Cli;
use crate::image::ColorMatrix;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub fn run(
    args: &Cli,
    tone: Option<ToneRequest>,
    split: Option<&crate::bdmv::Segmentation>,
) -> Result<()> {
    let target = Target::resolve(args, InputKind::Bdn);
    if target == Target::Bdn && split.is_some() {
        bail!("--split 产出 SUP / PES+MUI（--to sup / pes / both），不产出 BDN+XML");
    }
    if target == Target::Bdn && tone.is_none() {
        bail!("BDN+XML → BDN+XML 需要配合 --tone（否则什么都没变）");
    }
    if args.reencode {
        bail!("--reencode 只用于 SUP / PES 输入（BDN+XML 本来就是编码）");
    }
    let (want_sup, want_pes) = target.wants();
    let doc = BdnDocument::parse(&args.input)
        .with_context(|| format!("解析 BDNXML 失败: {}", args.input.display()))?;
    let height = doc.format.height;

    let Some(req) = tone else {
        // 自动时看内容判断 HDR：UHD 碟的字幕素材多是 1080 行
        let probe = (args.bt == "auto" && height > 576)
            .then(|| sample_probe(&doc, thread_count(args)))
            .flatten();
        let hdr = height >= 2160 || probe.as_ref().is_some_and(super::looks_hdr);
        // 优先级：显式 -b > 文档声明的 colorSpace > 按高度/HDR 的自动推断。
        // 标注是文档作者写下的意图，比猜测可靠；显式 -b 又是人的明确指令。
        let m = match doc.color_space.filter(|_| args.bt == "auto") {
            Some(annotated) => {
                log::info!(
                    "色彩矩阵：{}（取自 BDN colorSpace 标注）",
                    super::matrix_label(annotated)
                );
                annotated
            }
            None => resolve_matrix(&args.bt, height, hdr, "")?,
        };
        // 2160 + 2020 才需要核对"SDR 像素编进 HDR 片会刺眼"；文档明确声明
        // 709 时素材本来就是按 SDR 交付的，警告纯属噪音。
        if m == ColorMatrix::Bt2020
            && height >= 2160
            && let Some(p) = &probe
        {
            warn_if_looks_sdr(p);
        }
        return encode_bdn(args, &args.input, m, want_sup, want_pes, split);
    };

    let pngs = unique_pngs(&doc);
    log::info!("{}：读取 {} 张 PNG 测白点", req.label(), pngs.len());
    let probe = probe_pngs(
        &pngs.iter().map(|p| p.1.clone()).collect::<Vec<_>>(),
        thread_count(args),
    )?;
    // SDR→HDR 的 SDR 一侧就是源文档，它的 colorSpace 标注直接说明矩阵；
    // HDR→SDR 时 SDR 一侧是目标，源文档的标注说明不了目标该用什么。
    let sdr_side = (req.direction == crate::pgs_color::tone::Direction::SdrToHdr)
        .then_some(doc.color_space)
        .flatten();
    let tm = req.build(sdr_side_matrix(args, height, sdr_side)?, &probe)?;

    let tmp;
    let out_dir: &Path = if target == Target::Bdn {
        &args.output
    } else {
        tmp = TempDir::new("supes_tone")?;
        tmp.path()
    };
    let src_dir = args.input.parent().unwrap_or(Path::new("."));
    if same_dir(src_dir, out_dir) {
        bail!("输出目录就是素材目录，转换会覆盖原来的 PNG；请换一个输出目录");
    }
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("无法创建目录 {}", out_dir.display()))?;

    let report = convert_all(&pngs, out_dir, &tm, thread_count(args))?;
    log_report(&req, "像素", &report);
    let xml = write_xml(&args.input, &doc, out_dir)?;

    if target == Target::Bdn {
        log::info!("BDN XML 已生成: {}", xml.display());
        return Ok(());
    }
    encode_bdn(
        args,
        &xml,
        ColorMatrix::from_pgs(tm.target_matrix()),
        want_sup,
        want_pes,
        split,
    )
}

/// XML 里引用的每张 PNG：(XML 里写的原样文本, 实际文件路径)，去重。
fn unique_pngs(doc: &BdnDocument) -> Vec<(PathBuf, PathBuf)> {
    let mut seen = std::collections::BTreeMap::new();
    for g in doc.events.iter().flat_map(|e| e.graphics.iter()) {
        seen.entry(g.png_path.clone())
            .or_insert_with(|| doc.base_dir.join(&g.png_path));
    }
    seen.into_iter().collect()
}

/// 转换后的 PNG 在输出目录里放哪：相对路径原样保留；绝对路径只取文件名
/// （否则会写回源文件的位置，把素材覆盖掉）。
fn out_rel(written: &Path) -> PathBuf {
    if written.is_absolute() {
        PathBuf::from(written.file_name().unwrap_or_default())
    } else {
        written.to_path_buf()
    }
}

fn convert_all(
    pngs: &[(PathBuf, PathBuf)],
    out_dir: &Path,
    tm: &crate::pgs_color::tone::ToneMap,
    threads: usize,
) -> Result<ToneReport> {
    let prog = crate::progress::reporter();
    prog.begin("tone", "转换 PNG 颜色", pngs.len());
    let per = pngs.len().div_ceil(threads.max(1)).max(1);
    let parts: Vec<Result<ToneReport>> = std::thread::scope(|s| {
        let hs: Vec<_> = pngs
            .chunks(per)
            .map(|chunk| {
                s.spawn(move || -> Result<ToneReport> {
                    let mut sum = ToneReport::default();
                    for (written, src) in chunk {
                        sum += convert_png(src, &out_dir.join(out_rel(written)), tm)?;
                        prog.inc(1);
                    }
                    Ok(sum)
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("转换 PNG 的线程崩溃")))
            })
            .collect()
    });
    prog.end();
    let mut total = ToneReport::default();
    for p in parts {
        total += p?;
    }
    Ok(total)
}

/// 把 XML 另存到输出目录：内容原样（只把绝对路径的 PNG 改成文件名），
/// 统一存成 UTF-8。
fn write_xml(src: &Path, doc: &BdnDocument, out_dir: &Path) -> Result<PathBuf> {
    let raw = std::fs::read(src).context("无法读取 BDNXML")?;
    let mut text = crate::bdn::xml::decode_xml(&raw)?;
    // 源若是 UTF-16 等编码，声明也要跟着改成实际写出的 UTF-8
    if let Some(start) = text.find("encoding=")
        && let Some(q) = text[start + 9..]
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')
    {
        let from = start + 10;
        if let Some(len) = text[from..].find(q) {
            text.replace_range(from..from + len, "UTF-8");
        }
    }
    for g in doc.events.iter().flat_map(|e| e.graphics.iter()) {
        if g.png_path.is_absolute() {
            let abs = g.png_path.to_string_lossy();
            let rel = out_rel(&g.png_path);
            text = text.replace(&format!(">{abs}<"), &format!(">{}<", rel.to_string_lossy()));
        }
    }
    let name = src.file_name().context("输入路径没有文件名")?;
    let dst = out_dir.join(name);
    let mut f = crate::output::atomic::AtomicFile::create(&dst)?;
    std::io::Write::write_all(&mut f, text.as_bytes()).context("写 XML 失败")?;
    f.commit()?;
    Ok(dst)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// 抽查约 200 张 PNG 测正文白：判断 HDR / SDR 够用，不必全读。读失败时不下结论
/// （编码阶段会把坏图如实报出来）。
fn sample_probe(doc: &BdnDocument, threads: usize) -> Option<crate::pgs_color::white::WhiteProbe> {
    let all = unique_pngs(doc);
    let step = (all.len() / 200).max(1);
    let sample: Vec<PathBuf> = all.iter().step_by(step).map(|p| p.1.clone()).collect();
    probe_pngs(&sample, threads).ok()
}

/// 2160p 素材按 HDR 编码（2020 矩阵）之前核对一下：PNG 若是普通 SDR 亮度
/// （白在满幅 255 附近），编进 HDR 碟后在 PQ 下是上千尼特，刺眼。
fn warn_if_looks_sdr(probe: &crate::pgs_color::white::WhiteProbe) {
    if let Some(e) = probe.white_signal()
        && e > 0.80
    {
        log::warn!(
            "这份 2160p 素材的白达到满幅的 {:.0}%，看起来是 SDR 字幕：直接编进 HDR 片，在 PQ 下相当于 {:.0} 尼特，会非常刺眼。\
             若是 HDR 片请先 --tone sdr2hdr；若确实是 SDR 的 UHD 片请加 -b 709",
            e * 100.0,
            crate::pgs_color::transfer::pq_to_nits(e)
        );
    }
}
