// SPDX-License-Identifier: GPL-3.0-or-later
//! 片段信息（CLPI）：片段的显示起止时间与视频帧率。
//!
//! 没有播放列表、只给了几个 m2ts 时用它：`BDMV/CLIPINF/<片段>.clpi` 里的
//! presentation_start / end 与正片播放列表的 IN / OUT 逐一相同（《玩具总动员 5》
//! 79 个片段全部核对过），精度一样。

use std::path::Path;

use crate::bdmv::mpls::VideoAttr;

/// 一个片段的时间信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipInfo {
    /// 显示起止时间（45 kHz）：第一个 STC 序列的起点、最后一个的终点
    pub start: u32,
    pub end: u32,
    pub video: Option<VideoAttr>,
}

fn be16(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .ok_or_else(|| "CLPI 文件截断".to_string())
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "CLPI 文件截断".to_string())
}

fn byte(b: &[u8], at: usize) -> Result<u8, String> {
    b.get(at)
        .copied()
        .ok_or_else(|| "CLPI 文件截断".to_string())
}

impl ClipInfo {
    pub fn read(path: &Path) -> Result<Self, String> {
        let b = std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        Self::parse(&b).map_err(|e| format!("{}：{e}", path.display()))
    }

    pub fn parse(b: &[u8]) -> Result<Self, String> {
        if !b.starts_with(b"HDMV") {
            return Err("不是 CLPI 文件（文件头不是 HDMV）".into());
        }
        let seq = be32(b, 8)? as usize;
        let prog = be32(b, 12)? as usize;

        // SequenceInfo：ATC 序列 → STC 序列 → 每个 STC 的显示起止时间
        let n_atc = byte(b, seq + 5)?;
        let mut p = seq + 6;
        let mut start = None;
        let mut end = 0;
        for _ in 0..n_atc {
            let n_stc = byte(b, p + 4)?;
            p += 6;
            for _ in 0..n_stc {
                start.get_or_insert(be32(b, p + 6)?);
                end = be32(b, p + 10)?;
                p += 14;
            }
        }
        let start = start.ok_or("CLPI 里没有 STC 序列")?;

        // ProgramInfo：第一个视频流的格式与帧率
        let mut video = None;
        let n_prog = byte(b, prog + 5)?;
        let mut p = prog + 6;
        'programs: for _ in 0..n_prog {
            let n_streams = byte(b, p + 6)?;
            p += 8;
            for _ in 0..n_streams {
                let _pid = be16(b, p)?;
                let len = byte(b, p + 2)? as usize;
                let coding = byte(b, p + 3)?;
                if matches!(coding, 0x01 | 0x02 | 0x1B | 0x20 | 0x24 | 0xEA) {
                    let fr = byte(b, p + 4)?;
                    video = Some(VideoAttr {
                        coding,
                        format: fr >> 4,
                        rate: fr & 0x0F,
                    });
                    break 'programs;
                }
                p += 3 + len;
            }
        }
        Ok(Self { start, end, video })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bdmv::mpls::Playlist;

    fn dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/bdmv/BDMV")
    }

    /// CLPI 的显示起止时间与正片播放列表里该片段的 IN / OUT 逐一相同。
    #[test]
    fn test_matches_playlist() {
        let pl = Playlist::read(&dir().join("PLAYLIST/00001.mpls")).unwrap();
        for item in &pl.items[..2] {
            let ci = ClipInfo::read(&dir().join(format!("CLIPINF/{}.clpi", item.clip))).unwrap();
            assert_eq!(
                (ci.start, ci.end),
                (item.in_time, item.out_time),
                "{}",
                item.clip
            );
            assert_eq!(ci.video, item.video);
        }
    }
}
