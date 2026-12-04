// SPDX-License-Identifier: GPL-3.0-or-later
//! 没有 CLPI 时，直接从 m2ts 里读视频时间戳：片头取最小 PTS（第一帧显示时间）、
//! 片尾取最大 PTS 再加一帧，帧率由相邻帧的 PTS 间隔认出。
//!
//! 只读开头和结尾各几 MB，不扫整个文件。主视频的 PID 在蓝光里固定是 0x1011。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::bdmv::timeline::FrameRate;

const VIDEO_PID: u16 = 0x1011;
const WINDOW: u64 = 8 << 20;
const PTS_MASK: u64 = (1 << 33) - 1;

/// 扫描结果（45 kHz，与 CLPI 同单位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scanned {
    pub in_time: u32,
    pub out_time: u32,
    pub rate: FrameRate,
}

pub fn scan(path: &Path) -> Result<Scanned, String> {
    let err = |e: std::io::Error| format!("读取 {} 失败：{e}", path.display());
    let mut f = std::fs::File::open(path).map_err(err)?;
    let len = f.metadata().map_err(err)?.len();

    let mut head = vec![0; WINDOW.min(len) as usize];
    f.read_exact(&mut head).map_err(err)?;
    let packet =
        packet_size(&head).ok_or_else(|| format!("{} 不是 MPEG-TS / m2ts", path.display()))?;
    let head_pts = video_pts(&head, packet);
    if head_pts.len() < 2 {
        return Err(format!(
            "{}：开头找不到主视频（PID 0x1011）的时间戳",
            path.display()
        ));
    }

    let tail_start = len.saturating_sub(WINDOW) / packet as u64 * packet as u64;
    let tail_pts = if tail_start == 0 {
        head_pts.clone()
    } else {
        let mut tail = vec![0; (len - tail_start) as usize];
        f.seek(SeekFrom::Start(tail_start)).map_err(err)?;
        f.read_exact(&mut tail).map_err(err)?;
        video_pts(&tail, packet)
    };

    let first = *head_pts.iter().min().unwrap();
    let (rate, frame) =
        detect_rate(&head_pts).ok_or_else(|| format!("{}：认不出视频帧率", path.display()))?;
    // 以第一帧为基准展开，避开 33 位 PTS 回绕
    let last = tail_pts
        .iter()
        .map(|&p| p.wrapping_sub(first) & PTS_MASK)
        .max()
        .ok_or_else(|| format!("{}：结尾找不到主视频的时间戳", path.display()))?;
    let dur90 = last as f64 + frame;
    Ok(Scanned {
        in_time: (first / 2) as u32,
        out_time: ((first as f64 + dur90) / 2.0).floor() as u32,
        rate,
    })
}

/// 188（TS）或 192（m2ts，每包前 4 字节时间戳）。
fn packet_size(b: &[u8]) -> Option<usize> {
    [192, 188].into_iter().find(|&n| {
        let off = if n == 192 { 4 } else { 0 };
        (0..4).all(|k| b.get(off + k * n) == Some(&0x47))
    })
}

/// 主视频各 PES 的 PTS。
fn video_pts(b: &[u8], packet: usize) -> Vec<u64> {
    let off = packet - 188;
    let mut out = Vec::new();
    for pkt in b.chunks_exact(packet) {
        let ts = &pkt[off..];
        if ts[0] != 0x47 || ts[1] & 0x40 == 0 {
            continue;
        }
        let pid = u16::from_be_bytes([ts[1] & 0x1F, ts[2]]);
        let afc = (ts[3] >> 4) & 3;
        if pid != VIDEO_PID || afc & 1 == 0 {
            continue;
        }
        let p = if afc & 2 != 0 { 5 + ts[4] as usize } else { 4 };
        let Some(h) = ts.get(p..p + 14) else { continue };
        if h[..3] != [0, 0, 1] || h[7] & 0x80 == 0 {
            continue;
        }
        let pts = ((h[9] as u64 >> 1) & 7) << 30
            | (h[10] as u64) << 22
            | (h[11] as u64 >> 1) << 15
            | (h[12] as u64) << 7
            | (h[13] as u64 >> 1);
        out.push(pts);
    }
    out
}

/// 由相邻帧的 PTS 间隔（中位数）认帧率；返回帧率与精确帧长（90 kHz）。
fn detect_rate(pts: &[u64]) -> Option<(FrameRate, f64)> {
    let mut sorted = pts.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut gaps: Vec<u64> = sorted.windows(2).map(|w| w[1] - w[0]).collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable();
    let gap = gaps[gaps.len() / 2] as f64;
    [1u8, 2, 3, 4, 6, 7]
        .into_iter()
        .filter_map(FrameRate::from_code)
        .map(|r| (r, 90_000.0 * r.den as f64 / r.num as f64))
        .find(|&(_, frame)| (gap - frame).abs() <= 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_rate() {
        // 23.976：间隔 3753 / 3754 交替
        let film: Vec<u64> = (0..50)
            .map(|k| (k as f64 * 3753.75).ceil() as u64)
            .collect();
        let (r, _) = detect_rate(&film).unwrap();
        assert_eq!(
            r,
            FrameRate {
                num: 24_000,
                den: 1001
            }
        );
        let pal: Vec<u64> = (0..50).map(|k| k * 3600).collect();
        assert_eq!(detect_rate(&pal).unwrap().0, FrameRate { num: 25, den: 1 });
    }

    /// 实盘核对：每个片段扫出来的起止与 CLPI 相同（帧数相同）。需要原盘，默认不跑：
    /// `BDMV_DISC=<原盘目录> cargo test -- --ignored scan_matches_clpi`
    #[test]
    #[ignore]
    fn scan_matches_clpi() {
        let disc = std::path::PathBuf::from(std::env::var("BDMV_DISC").expect("BDMV_DISC"));
        let pl = crate::bdmv::mpls::Playlist::read(&disc.join("BDMV/PLAYLIST/00001.mpls")).unwrap();
        let rate = FrameRate {
            num: 24_000,
            den: 1001,
        };
        for item in &pl.items {
            let s = scan(&disc.join(format!("BDMV/STREAM/{}.m2ts", item.clip))).unwrap();
            assert_eq!(s.rate, rate);
            assert_eq!(s.in_time, item.in_time, "{}", item.clip);
            assert_eq!(
                rate.frames_45k((s.out_time - s.in_time) as u64),
                rate.frames_45k(item.duration() as u64),
                "{}",
                item.clip
            );
        }
    }
}
