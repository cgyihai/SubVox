// SPDX-License-Identifier: GPL-3.0-or-later
//! SUP 字节流 → Epoch / DisplaySet / Segment。
//!
//! 解析成编码器产出的**同一套类型**，于是 PES+MUI 写出器、合规校验这些现成的
//! 代码不用改一行就能直接用在别人的 SUP 上。
//!
//! 对坏流的态度：**能用的部分尽量用，问题逐条如实上报**。末尾截断、缺 END、
//! 开头不是 EpochStart 这类常见毛病只记警告；只有段头错位（后面的字节已经
//! 无法可靠地切分成段）才整个报错。

use crate::pgs::segment::{DisplaySet, Epoch, PGS_HEADER_LEN, PGS_MAGIC, Segment, SegmentType};
use crate::pgs::timecode::{Fps, MPEGTS_FREQ};
use anyhow::{Context, Result, bail};
use std::path::Path;

/// 解析好的一条 SUP 流。
pub struct SupStream {
    pub epochs: Vec<Epoch>,
    pub video_w: u16,
    pub video_h: u16,
    pub fps: Fps,
    /// 帧率是从 PTS 间隔推断的（PCS 里的帧率字节非法）
    pub fps_inferred: bool,
    /// 解析时发现的问题，逐条如实上报
    pub warnings: Vec<String>,
}

impl SupStream {
    pub fn ds_count(&self) -> usize {
        self.epochs.iter().map(|e| e.display_sets.len()).sum()
    }
}

pub fn read_sup(path: &Path) -> Result<SupStream> {
    let bytes = std::fs::read(path).context("无法读取文件")?;
    parse_sup(&bytes)
}

/// PCS 负载偏移 7：composition_state，0x80 = EpochStart
fn is_epoch_start(ds: &DisplaySet) -> bool {
    ds.segments
        .first()
        .filter(|s| s.segment_type == SegmentType::Pcs)
        .and_then(|s| s.payload.get(7))
        .is_some_and(|&v| v == 0x80)
}

pub fn parse_sup(b: &[u8]) -> Result<SupStream> {
    let mut warnings = Vec::new();
    let mut epochs: Vec<Epoch> = Vec::new();
    let mut cur_ep: Vec<DisplaySet> = Vec::new();
    let mut cur_ds: Vec<Segment> = Vec::new();
    let (mut no_end, mut orphans) = (0usize, 0usize);

    // 一个 DS 收齐（或被迫收尾）时归入 Epoch：遇到 EpochStart 就另起一个
    let mut close_ds =
        |segs: Vec<Segment>, cur_ep: &mut Vec<DisplaySet>, epochs: &mut Vec<Epoch>| {
            if segs.first().map(|s| s.segment_type) != Some(SegmentType::Pcs) {
                // 不以 PCS 开头的段组：解码器同样会丢弃它们
                orphans += 1;
                return;
            }
            let ds = DisplaySet::new(segs);
            if is_epoch_start(&ds) && !cur_ep.is_empty() {
                epochs.push(Epoch::new(std::mem::take(cur_ep)));
            }
            cur_ep.push(ds);
        };

    let mut i = 0usize;
    while i < b.len() {
        if b.len() - i < PGS_HEADER_LEN {
            warnings.push(format!(
                "文件末尾有 {} 字节不足一个段头，已忽略（文件可能被截断）",
                b.len() - i
            ));
            break;
        }
        if b[i..i + 2] != PGS_MAGIC {
            if i == 0 {
                bail!("不是 SUP（PGS）文件：开头不是 \"PG\" 段头");
            }
            bail!("第 {i} 字节处不是 \"PG\" 段头，文件已损坏，无法继续切分");
        }
        let pts = u32::from_be_bytes([b[i + 2], b[i + 3], b[i + 4], b[i + 5]]);
        let dts = u32::from_be_bytes([b[i + 6], b[i + 7], b[i + 8], b[i + 9]]);
        let Some(ty) = SegmentType::from_u8(b[i + 10]) else {
            bail!(
                "第 {i} 字节处的段类型 0x{:02X} 无法识别，文件已损坏",
                b[i + 10]
            );
        };
        let len = u16::from_be_bytes([b[i + 11], b[i + 12]]) as usize;
        let end = i + PGS_HEADER_LEN + len;
        if end > b.len() {
            warnings.push("最后一个段的负载被截断，已忽略（文件可能不完整）".to_string());
            break;
        }
        let seg = Segment {
            pts_ticks: pts,
            dts_ticks: dts,
            segment_type: ty,
            payload: b[i + PGS_HEADER_LEN..end].to_vec(),
        };
        i = end;

        // 新的 PCS 到了而上一个 DS 还没等到 END：按解码器的做法，前一个就此收尾
        if ty == SegmentType::Pcs && !cur_ds.is_empty() {
            no_end += 1;
            close_ds(std::mem::take(&mut cur_ds), &mut cur_ep, &mut epochs);
        }
        cur_ds.push(seg);
        if ty == SegmentType::End {
            close_ds(std::mem::take(&mut cur_ds), &mut cur_ep, &mut epochs);
        }
    }
    if !cur_ds.is_empty() {
        no_end += 1;
        close_ds(cur_ds, &mut cur_ep, &mut epochs);
    }
    if !cur_ep.is_empty() {
        epochs.push(Epoch::new(cur_ep));
    }

    if no_end > 0 {
        warnings.push(format!(
            "{no_end} 个 DisplaySet 缺少 END 段（已按下一个 PCS 收尾）"
        ));
    }
    if orphans > 0 {
        warnings.push(format!(
            "{orphans} 组段不以 PCS 开头，解码器同样会丢弃，已忽略"
        ));
    }
    let first_pcs = epochs
        .iter()
        .flat_map(|e| e.display_sets.iter())
        .filter_map(|d| d.segments.first())
        .find(|s| s.payload.len() >= 5)
        .context("SUP 里没有任何有效的 PCS 段")?;
    if !epochs
        .first()
        .and_then(|e| e.display_sets.first())
        .is_some_and(is_epoch_start)
    {
        warnings.push(
            "流的第一个 DisplaySet 不是 EpochStart（解码器会等到下一个 EpochStart 才开始显示）"
                .to_string(),
        );
    }

    let p = &first_pcs.payload;
    let video_w = u16::from_be_bytes([p[0], p[1]]);
    let video_h = u16::from_be_bytes([p[2], p[3]]);
    let (fps, fps_inferred) = match Fps::from_pcs_byte(p[4]) {
        Ok(f) => (f, false),
        Err(_) => {
            let f = infer_fps(&epochs).with_context(|| {
                format!(
                    "PCS 的帧率字节 0x{:02X} 非法，而且 PTS 间隔也推不出帧率",
                    p[4]
                )
            })?;
            warnings.push(format!(
                "PCS 的帧率字节 0x{:02X} 非法，按最小 DS 间隔推断为 {f} fps——若与片源不符请核对",
                p[4]
            ));
            (f, true)
        }
    };

    Ok(SupStream {
        epochs,
        video_w,
        video_h,
        fps,
        fps_inferred,
        warnings,
    })
}

/// 帧率字节非法时，由相邻 DS 的**最小非零** PTS 间隔反推。
///
/// 取最小而不是众数：逐帧字幕的相邻 DS 正好差一帧，而长间隔是事件之间的空档，
/// 会把估计带偏。结果必须落在蓝光允许的那几档上，否则宁可报错也不猜。
fn infer_fps(epochs: &[Epoch]) -> Option<Fps> {
    let mut pts: Vec<u32> = epochs
        .iter()
        .flat_map(|e| e.display_sets.iter().map(|d| d.pts_ticks()))
        .collect();
    pts.sort_unstable();
    pts.dedup();
    let gap = pts.windows(2).map(|w| w[1] - w[0]).min()? as f64;
    [23.976, 24.0, 25.0, 29.97, 50.0, 59.94, 60.0]
        .into_iter()
        .filter_map(|r| Fps::from_bdn(r).ok())
        .min_by(|a, b| {
            let da = (MPEGTS_FREQ as f64 / a.exact() - gap).abs();
            let db = (MPEGTS_FREQ as f64 / b.exact() - gap).abs();
            da.total_cmp(&db)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgs::segment::{CompositionObject, CompositionState, WindowDefinition};

    fn ds(state: CompositionState, pts: u32, fps_byte: u8) -> DisplaySet {
        let co = CompositionObject::new(0, 0, 10, 20, false);
        DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                fps_byte,
                0,
                state,
                false,
                0,
                &[co],
                pts,
                pts - 10,
            ),
            Segment::wds(&[WindowDefinition::new(0, 10, 20, 100, 50)], pts, pts - 10),
            Segment::end(pts, pts - 10),
        ])
    }

    fn bytes_of(eps: &[Epoch]) -> Vec<u8> {
        eps.iter().flat_map(|e| e.to_bytes()).collect()
    }

    /// 编码器写出的流读回来，Epoch / DS / 段的切分必须一个不差。
    #[test]
    fn test_parse_round_trips_structure() {
        let src = vec![
            Epoch::new(vec![
                ds(CompositionState::EpochStart, 90_000, 0x10),
                ds(CompositionState::Normal, 93_754, 0x10),
            ]),
            Epoch::new(vec![ds(CompositionState::EpochStart, 900_000, 0x10)]),
        ];
        let s = parse_sup(&bytes_of(&src)).unwrap();
        assert_eq!(s.epochs.len(), 2);
        assert_eq!(s.ds_count(), 3);
        assert_eq!((s.video_w, s.video_h), (1920, 1080));
        assert_eq!(s.fps, Fps::from_bdn(23.976).unwrap());
        assert!(!s.fps_inferred);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(bytes_of(&s.epochs), bytes_of(&src), "逐字节往返");
    }

    /// 截断的尾巴只记警告，前面完好的部分照用。
    #[test]
    fn test_truncated_tail_is_a_warning() {
        let src = vec![Epoch::new(vec![
            ds(CompositionState::EpochStart, 90_000, 0x10),
            ds(CompositionState::Normal, 93_754, 0x10),
        ])];
        let mut b = bytes_of(&src);
        b.truncate(b.len() - 5);
        let s = parse_sup(&b).unwrap();
        assert_eq!(s.ds_count(), 2, "最后一个 DS 缺了 END 也要收下");
        assert!(s.warnings.len() >= 2, "{:?}", s.warnings);
    }

    #[test]
    fn test_not_a_sup_is_an_error() {
        assert!(parse_sup(b"<?xml version").is_err());
    }

    /// 帧率字节非法时从 PTS 间隔推断，并如实标注是推断来的。
    #[test]
    fn test_fps_inferred_from_pts_gaps() {
        let src = vec![Epoch::new(vec![
            ds(CompositionState::EpochStart, 90_000, 0x00),
            ds(CompositionState::Normal, 91_501, 0x00),
            ds(CompositionState::Normal, 93_003, 0x00),
        ])];
        let s = parse_sup(&bytes_of(&src)).unwrap();
        assert!(s.fps_inferred);
        assert_eq!(s.fps, Fps::from_bdn(59.94).unwrap());
    }
}
