// SPDX-License-Identifier: GPL-3.0-or-later
//! 肉酱盘分割：整片字幕按原盘播放列表切成每个 m2ts 片段各一份，逐段编码。
//!
//! 时间轴来自 MPLS / CLPI（见 `crate::bdmv`）：每段按帧取整后累加，整片第 N 帧
//! 落在哪一段、是那一段的第几帧都是精确的。分割在 BDN 事件这一层做——每段是一份
//! 独立的 BDN 文档，走与整片完全相同的编码器，所以每段都从 EpochStart 开始、各自
//! 合规，可以直接导入 Scenarist 对应的片段。
//!
//! 与原盘一致的两条做法（《玩具总动员 5》实测）：
//! - 跨片段边界的字幕切开，切口两侧各留 4 帧；本来就贴着边界起止的字幕离边界
//!   至少 3 帧（[`crate::bdmv::Guard::STUDIO`]）；
//! - 没有字幕的片段也写一条字幕流（一个不显示任何东西的显示集），各片段的
//!   流构成保持一致，无缝连接的播放列表要求这样。
//!
//! 输出按片段命名：`<片段>.sup`、`<片段>.pes` + `<片段>.pes.mui`。

use super::encode::encode_doc;
use crate::bdmv::{Guard, Segmentation};
use crate::bdn::{BdnDocument, BdnEvent};
use crate::cli::{Cli, derive_output_paths};
use crate::image::ColorMatrix;
use crate::pgs::Epoch;
use crate::pgs::compliance::{IssueSeverity, full_compliance_check};
use crate::pgs::segment::{CompositionState, DisplaySet, PaletteEntry, Segment, WindowDefinition};
use crate::pgs::timecode::{Fps, Timecode};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// 读入 `--split` 给的播放列表 / 原盘 / 片段，建好时间轴并写日志。没给返回 `None`。
pub fn load(args: &Cli) -> Result<Option<Segmentation>> {
    if args.split.is_empty() {
        return Ok(None);
    }
    let loaded =
        crate::bdmv::load(&args.split, args.playlist.as_deref()).map_err(anyhow::Error::msg)?;
    for note in &loaded.notes {
        log::info!("{note}");
    }
    let seg = loaded.segmentation;
    let total = seg.total_frames();
    log::info!(
        "分割时间轴（{}）：{} 个片段，{} fps，共 {} 帧（{}）",
        seg.source,
        seg.segments.len(),
        seg.rate,
        total,
        clock(total, seg.rate)
    );
    let order: Vec<&str> = seg.segments.iter().map(|s| s.clip.as_str()).collect();
    log::info!("片段顺序：{}", order.join(" "));
    Ok(Some(seg))
}

/// 帧数 → `H:MM:SS.mmm`（真实时间）。
fn clock(frames: u64, rate: crate::bdmv::FrameRate) -> String {
    let ms = frames * 1000 * rate.den / rate.num;
    format!(
        "{}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// 每个片段的输出基名：`<输出目录>/<片段>`（多角度片段各一份）。
fn clip_bases(out_dir: &Path, seg: &crate::bdmv::Segment) -> Vec<PathBuf> {
    std::iter::once(&seg.clip)
        .chain(&seg.angles)
        .map(|c| out_dir.join(c))
        .collect()
}

/// 整片事件落到各片段后的结果。
#[derive(Debug, Default)]
struct Distribution {
    /// 按 `Segmentation::segments` 的序号
    per_segment: Vec<Vec<BdnEvent>>,
    /// 跨边界被切开的事件
    crossed: usize,
    /// 被首尾留空裁短的事件
    trimmed: usize,
    /// 整个落在留空里、丢弃的事件
    in_guard: usize,
    /// 在播放列表起点之前的事件
    before: usize,
    /// 在播放列表末尾之后的事件
    after: usize,
}

fn distribute(events: &[BdnEvent], seg: &Segmentation, origin: i64, fps: Fps) -> Distribution {
    let mut d = Distribution {
        per_segment: vec![Vec::new(); seg.segments.len()],
        ..Default::default()
    };
    let total = seg.total_frames();
    for e in events {
        let start = e.tc_in.frames as i64 - origin;
        let end = e.tc_out.frames as i64 - origin;
        if end <= 0 {
            d.before += 1;
            continue;
        }
        let start = start.max(0) as u64;
        let end = end as u64;
        if start >= total {
            d.after += 1;
            continue;
        }
        let pieces = seg.split(start, end, Guard::STUDIO);
        if pieces.is_empty() {
            d.in_guard += 1;
            continue;
        }
        let raw = seg.split(start, end, Guard::NONE);
        if raw.len() > 1 {
            d.crossed += 1;
        }
        let len = |ps: &[crate::bdmv::Piece]| ps.iter().map(|p| p.end - p.start).sum::<u64>();
        if len(&pieces) < len(&raw) {
            d.trimmed += 1;
        }
        for p in pieces {
            let mut piece = e.clone();
            piece.tc_in = Timecode {
                frames: p.start,
                fps,
            };
            piece.tc_out = Timecode { frames: p.end, fps };
            d.per_segment[p.segment].push(piece);
        }
    }
    d
}

/// 整片字幕的时间原点（帧，可为负）：字幕里这一帧 = 播放列表起点。
fn origin(args: &Cli, doc: &BdnDocument, seg: &Segmentation) -> Result<i64> {
    let text = args.split_offset.trim();
    if text.eq_ignore_ascii_case("auto") {
        let (Some(first), Some(last)) = (doc.events.first(), doc.events.last()) else {
            return Ok(0);
        };
        let o = seg.guess_origin(first.tc_in.frames, last.tc_out.frames);
        if o > 0 {
            log::warn!(
                "字幕从 {} 起算、按 0 起算会越过片尾：按 {} 为播放列表起点（不对的话用 --split-offset 指定）",
                first.tc_in,
                Timecode {
                    frames: o,
                    fps: doc.fps
                }
            );
        }
        return Ok(o as i64);
    }
    let (neg, tc) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let frames = Timecode::parse(tc, doc.fps)
        .with_context(|| format!("--split-offset 取值无效：{text}（应为 auto 或 HH:MM:SS:FF）"))?
        .frames as i64;
    log::info!("时间原点：字幕里的 {text} = 播放列表起点");
    Ok(if neg { -frames } else { frames })
}

/// 暂时把 INFO 日志压下去：逐段编码时编码器每段都要打一遍"预分析 / 划分 Epoch /
/// 并行编码"，几十个片段下来日志就淹了。WARN 以上照常输出；`-v` 时不压。
struct QuietInfo(log::LevelFilter);

impl QuietInfo {
    fn new() -> Self {
        let prev = log::max_level();
        if prev == log::LevelFilter::Info {
            log::set_max_level(log::LevelFilter::Warn);
        }
        Self(prev)
    }
}

impl Drop for QuietInfo {
    fn drop(&mut self) {
        log::set_max_level(self.0);
    }
}

/// 没有字幕的片段写的空字幕流，照原盘的样子：
///
/// ```text
/// 第 22 帧  PCS(EpochStart, 0 个对象) + WDS(10×10 窗口，位于 256,256) + PDS(全透明) + END
/// 第 24 帧  PCS(Normal, 0 个对象) + WDS + END
/// ```
///
/// 第一个显示集的 DTS 提前一次整屏清除的时间（1080p 为 5832 tick，按 32 Mpx/s）
/// 再多 1 tick：原盘恰好 5832，本程序的合规校验要求严格大于。
fn blank_stream(width: u16, height: u16, fps: Fps, frames: u64) -> Vec<Epoch> {
    let f1 = 22.min(frames.saturating_sub(Guard::STUDIO.edge + 3));
    let pts = |f: u64| Timecode { frames: f, fps }.to_pts_ticks() as u32;
    let clear = (90_000 * width as u64 * height as u64).div_ceil(32_000_000) as u32 + 1;
    let window = [WindowDefinition::new(0, 256, 256, 10, 10)];

    let t = pts(f1);
    let d = t.wrapping_sub(clear);
    let pcs = |n, state, pts, dts| {
        Segment::pcs(
            width,
            height,
            fps.pcs_byte,
            n,
            state,
            false,
            0,
            &[],
            pts,
            dts,
        )
    };
    let first = DisplaySet::new(vec![
        pcs(0, CompositionState::EpochStart, t, d),
        Segment::wds(&window, t - 1, d),
        Segment::pds(0, 0, &[(0, PaletteEntry::new(0x1E, 0x80, 0x80, 0))], d, d),
        Segment::end(d, d),
    ]);
    let q = pts(f1 + 2);
    let second = DisplaySet::new(vec![
        pcs(1, CompositionState::Normal, q, q - 2),
        Segment::wds(&window, q - 1, q - 2),
        Segment::end(q - 2, q - 2),
    ]);
    vec![Epoch::new(vec![first, second])]
}

/// 分割编码：BDN+XML（整片）→ 每个片段一份 SUP / PES+MUI，写进 `-o` 目录。
pub fn encode(
    args: &Cli,
    xml: &Path,
    matrix: ColorMatrix,
    want_sup: bool,
    want_pes: bool,
    seg: &Segmentation,
) -> Result<()> {
    let doc =
        BdnDocument::parse(xml).with_context(|| format!("解析 BDNXML 失败: {}", xml.display()))?;
    log::info!(
        "整片字幕：{}x{}，{} fps，{} 个事件",
        doc.format.width,
        doc.format.height,
        doc.fps,
        doc.events.len()
    );
    if (doc.fps.numerator, doc.fps.denominator) != (seg.rate.num, seg.rate.den) {
        bail!(
            "字幕帧率 {} fps 与原盘视频 {} fps 不一致：按帧分割会整体错位。请确认字幕对应的是这张盘",
            doc.fps,
            seg.rate
        );
    }
    let origin = origin(args, &doc, seg)?;
    let dist = distribute(&doc.events, seg, origin, doc.fps);
    if dist.before > 0 {
        log::warn!("{} 个事件在播放列表起点之前，已丢弃", dist.before);
    }
    if dist.after > 0 {
        log::warn!(
            "{} 个事件在播放列表末尾（{}）之后，已丢弃——字幕可能不对应这个播放列表",
            dist.after,
            Timecode {
                frames: seg.total_frames(),
                fps: doc.fps
            }
        );
    }
    if dist.crossed > 0 {
        log::info!(
            "{} 个事件跨片段边界，已切开（前段结束前 {c} 帧清掉、后段第 {c} 帧起接着显示，与原盘做法相同）",
            dist.crossed,
            c = Guard::STUDIO.cut
        );
    }
    let near_edge = dist.trimmed.saturating_sub(dist.crossed);
    if near_edge > 0 {
        log::info!(
            "{near_edge} 个事件贴着片段边界，已让到离边界 {} 帧（与原盘做法相同）",
            Guard::STUDIO.edge
        );
    }
    if dist.in_guard > 0 {
        log::warn!(
            "{} 个事件整个落在片段边界的留空里（不足几帧），已丢弃",
            dist.in_guard
        );
    }

    let out_dir = &args.output;
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("无法创建输出目录 {}", out_dir.display()))?;
    // 同名片段（同一个 m2ts 在列表里出现不止一次）只能有一份字幕：取第一次
    let repeats = seg.repeats();
    for &i in &repeats {
        if !dist.per_segment[i].is_empty() {
            log::warn!(
                "片段 {} 在播放列表里重复出现，第 {} 段上的 {} 个事件无法另存（同一个 m2ts 只能有一份字幕），以第一次出现时为准",
                seg.segments[i].clip,
                i + 1,
                dist.per_segment[i].len()
            );
        }
    }
    let src_mui = crate::sup::pes_reader::mui_path_of(&args.input);
    for s in &seg.segments {
        for base in clip_bases(out_dir, s) {
            let (sup, pes, mui) = derive_output_paths(&base);
            for src in [args.input.as_path(), src_mui.as_path()] {
                super::refuse_overwriting_input(src, &[&sup, &pes, &mui])?;
            }
        }
    }

    let strict = want_pes;
    log::info!(
        "逐段编码（{}）→ {}",
        if strict {
            "严格时序"
        } else {
            "宽松时序"
        },
        out_dir.display()
    );
    let started = Instant::now();
    let (w, h) = (doc.format.width as u16, doc.format.height as u16);
    let n = seg.segments.len();
    let (mut with_subs, mut blank, mut non_compliant) = (0, 0, 0);
    for (i, s) in seg.segments.iter().enumerate() {
        if repeats.contains(&i) {
            continue;
        }
        let events = &dist.per_segment[i];
        let epochs = if events.is_empty() {
            blank += 1;
            blank_stream(w, h, doc.fps, s.frames)
        } else {
            with_subs += 1;
            let sub = BdnDocument {
                format: doc.format,
                fps: doc.fps,
                events: events.clone(),
                base_dir: doc.base_dir.clone(),
                color_space: doc.color_space,
            };
            let _quiet = QuietInfo::new();
            encode_doc(args, &sub, matrix, strict)
                .with_context(|| format!("片段 {} 编码失败", s.clip))?
        };
        let report = full_compliance_check(&epochs, w, h, doc.fps);
        let errors: Vec<_> = report
            .issues
            .iter()
            .filter(|x| x.severity == IssueSeverity::Error)
            .collect();
        if !errors.is_empty() && strict {
            non_compliant += 1;
            log::warn!(
                "片段 {}：{} 个合规错误，首条：{}",
                s.clip,
                errors.len(),
                errors[0].message
            );
        }
        for base in clip_bases(out_dir, s) {
            let _quiet = QuietInfo::new();
            let (sup, pes, mui) = derive_output_paths(&base);
            if want_sup {
                crate::output::SupWriter::write(&sup, &epochs)
                    .with_context(|| format!("写出 SUP 失败: {}", sup.display()))?;
            }
            if want_pes {
                crate::output::PesMuiWriter::write(&pes, &mui, &epochs)
                    .with_context(|| format!("写出 PES+MUI 失败: {}", pes.display()))?;
            }
        }
        let angles = if s.angles.is_empty() {
            String::new()
        } else {
            format!("（多角度，另存 {}）", s.angles.join(" "))
        };
        log::info!(
            "[{}/{n}] {}  {} 帧  {}{angles}",
            i + 1,
            s.clip,
            s.frames,
            if events.is_empty() {
                "无字幕 → 空字幕流".to_string()
            } else {
                format!("{} 个事件", events.len())
            }
        );
    }
    log::info!(
        "分割完成：{} 个片段（有字幕 {with_subs}、空字幕流 {blank}），耗时 {:.1}s，输出 {}",
        with_subs + blank,
        started.elapsed().as_secs_f64(),
        out_dir.display()
    );
    if non_compliant > 0 {
        log::warn!("{non_compliant} 个片段有合规错误，导入 Scenarist 时可能被拒");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film() -> Fps {
        Fps::from_bdn(23.976).unwrap()
    }

    fn seg() -> Segmentation {
        let spans = [("00023", 1000u32), ("00025", 500), ("00024", 800)].map(|(c, frames)| {
            crate::bdmv::Span {
                clip: c.into(),
                angles: Vec::new(),
                in_time: 0,
                // 整帧时长按 MPLS 的截断存法
                out_time: (frames as f64 * 1876.875) as u32,
            }
        });
        Segmentation::from_spans(
            crate::bdmv::Source::ClipInfo,
            crate::bdmv::FrameRate {
                num: 24_000,
                den: 1001,
            },
            spans,
        )
    }

    fn event(a: u64, b: u64) -> BdnEvent {
        BdnEvent {
            tc_in: Timecode {
                frames: a,
                fps: film(),
            },
            tc_out: Timecode {
                frames: b,
                fps: film(),
            },
            graphics: Vec::new(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            forced: false,
        }
    }

    /// 顺序按列表（00023 00025 00024），跨边界切开并留空，片外的计数丢弃。
    #[test]
    fn test_distribute() {
        let s = seg();
        assert_eq!(s.segments[1].clip, "00025");
        let evs = [
            event(10, 50),
            event(980, 1030),
            event(1497, 1499),
            event(2400, 2400 + 100),
        ];
        let d = distribute(&evs, &s, 0, film());
        let frames = |i: usize| -> Vec<(u64, u64)> {
            d.per_segment[i]
                .iter()
                .map(|e| (e.tc_in.frames, e.tc_out.frames))
                .collect()
        };
        assert_eq!(frames(0), [(10, 50), (980, 996)]);
        assert_eq!(frames(1), [(4, 30)]);
        assert_eq!((d.crossed, d.in_guard), (1, 1));
        // 2400..2500：第三段 1500..2300 之外
        assert_eq!(d.after, 1);
        // 原点 1 小时：全部前移
        let hour = 86_400;
        let d = distribute(
            &[event(hour + 10, hour + 50), event(5, 9)],
            &s,
            hour as i64,
            film(),
        );
        assert_eq!(d.per_segment[0][0].tc_in.frames, 10);
        assert_eq!(d.before, 1);
    }

    /// 空字幕流与原盘逐字节同构（时间按本程序的向上取整：原盘 82582，这里 82583），
    /// 并通过合规校验。
    #[test]
    fn test_blank_stream() {
        let epochs = blank_stream(1920, 1080, film(), 1000);
        let ds = &epochs[0].display_sets;
        assert_eq!(ds[0].segments[0].payload, hex("0780043810000080000000"));
        assert_eq!(ds[0].segments[1].payload, hex("010001000100000a000a"));
        assert_eq!(ds[0].segments[2].payload, hex("0000001e808000"));
        assert_eq!(
            (ds[0].pts_ticks(), ds[0].dts_ticks()),
            (82583, 82583 - 5833)
        );
        assert_eq!(ds[1].pts_ticks(), 90090);
        let report = full_compliance_check(&epochs, 1920, 1080, film());
        let errors: Vec<_> = report
            .issues
            .iter()
            .filter(|x| x.severity == IssueSeverity::Error)
            .map(|x| &x.message)
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
