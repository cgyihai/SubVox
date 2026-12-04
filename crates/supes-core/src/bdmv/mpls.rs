// SPDX-License-Identifier: GPL-3.0-or-later
//! 播放列表（MPLS）：片段顺序、每段的 IN / OUT、连接方式、流表（视频格式与帧率、
//! PG 字幕流）、章节标记。
//!
//! 片段的**播放顺序就是 PlayItem 的顺序**，与片段文件的编号无关——`00023 00025
//! 00024` 这种顺序照样按列表来。

use std::path::Path;

/// 视频流属性（来自流表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoAttr {
    /// 编码类型：0x1B AVC、0x24 HEVC、0x02 MPEG-2、0xEA VC-1
    pub coding: u8,
    /// 视频格式：4 = 1080i、5 = 720p、6 = 1080p、8 = 2160p …
    pub format: u8,
    /// 帧率代码：1 = 23.976、2 = 24、3 = 25、4 = 29.97、6 = 50、7 = 59.94
    pub rate: u8,
}

/// 一个 PlayItem：播放列表里的一段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayItem {
    /// 片段名（`01088`，对应 `STREAM/01088.m2ts`）
    pub clip: String,
    /// 多角度时其余角度的片段名（时间轴与主片段相同）
    pub angles: Vec<String>,
    /// 与前一段的连接方式：1 = 非无缝，5 / 6 = 无缝
    pub connection: u8,
    /// 入点 / 出点（45 kHz）
    pub in_time: u32,
    pub out_time: u32,
    pub video: Option<VideoAttr>,
    /// PG 字幕流的语言（ISO 639-2），按流表顺序
    pub pg_langs: Vec<String>,
}

impl PlayItem {
    /// 本段时长（45 kHz）。
    pub fn duration(&self) -> u32 {
        self.out_time.saturating_sub(self.in_time)
    }
}

/// 章节等标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    /// 1 = 章节入口
    pub kind: u8,
    /// 所在的 PlayItem 序号
    pub item: u16,
    /// 标记时间（45 kHz，该 PlayItem 片段内的时间）
    pub time: u32,
}

/// 一个播放列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// 文件名（不含扩展名），如 `00001`
    pub name: String,
    pub items: Vec<PlayItem>,
    pub marks: Vec<Mark>,
}

fn be16(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .ok_or_else(|| "MPLS 文件截断".to_string())
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "MPLS 文件截断".to_string())
}

impl Playlist {
    pub fn read(path: &Path) -> Result<Self, String> {
        let b = std::fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self::parse(&b, name).map_err(|e| format!("{}：{e}", path.display()))
    }

    pub fn parse(b: &[u8], name: String) -> Result<Self, String> {
        if !b.starts_with(b"MPLS") {
            return Err("不是 MPLS 文件（文件头不是 MPLS）".into());
        }
        let pl = be32(b, 8)? as usize;
        let mk = be32(b, 12)? as usize;
        let n_items = be16(b, pl + 6)? as usize;
        let mut p = pl + 10;
        let mut items = Vec::with_capacity(n_items);
        for _ in 0..n_items {
            let len = be16(b, p)? as usize;
            let body = b.get(p + 2..p + 2 + len).ok_or("PlayItem 越界")?;
            items.push(parse_item(body)?);
            p += 2 + len;
        }
        let mut marks = Vec::new();
        if mk > 0 && mk + 6 <= b.len() {
            let n = be16(b, mk + 4)? as usize;
            for k in 0..n {
                let m = b
                    .get(mk + 6 + 14 * k..mk + 6 + 14 * (k + 1))
                    .ok_or("标记越界")?;
                marks.push(Mark {
                    kind: m[1],
                    item: u16::from_be_bytes([m[2], m[3]]),
                    time: u32::from_be_bytes([m[4], m[5], m[6], m[7]]),
                });
            }
        }
        Ok(Self { name, items, marks })
    }

    /// 总时长（45 kHz）。
    pub fn duration(&self) -> u64 {
        self.items.iter().map(|i| i.duration() as u64).sum()
    }

    /// 同一个片段在列表里出现了不止一次（诱饵播放列表的典型特征：同一个片段
    /// 重复几百次拼成"正片长度"）。
    pub fn has_repeated_clips(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        !self.items.iter().all(|i| seen.insert(i.clip.as_str()))
    }

    pub fn chapters(&self) -> usize {
        self.marks.iter().filter(|m| m.kind == 1).count()
    }

    /// PG 字幕流数（取第一段的流表）。
    pub fn pg_streams(&self) -> usize {
        self.items.first().map_or(0, |i| i.pg_langs.len())
    }
}

fn parse_item(body: &[u8]) -> Result<PlayItem, String> {
    let get = |r: std::ops::Range<usize>| body.get(r).ok_or("PlayItem 截断".to_string());
    let clip = String::from_utf8_lossy(get(0..5)?).into_owned();
    let flags = get(9..11)?;
    let multi = (flags[1] >> 4) & 1 == 1;
    let connection = flags[1] & 0x0F;
    let t = get(12..20)?;
    let in_time = u32::from_be_bytes([t[0], t[1], t[2], t[3]]);
    let out_time = u32::from_be_bytes([t[4], t[5], t[6], t[7]]);
    // UO 掩码(8) + 随机访问标志(1) + 静止模式(1) + 静止时间(2)
    let mut q = 32;
    let mut angles = Vec::new();
    if multi {
        let n = *body.get(q).ok_or("角度表截断")? as usize;
        q += 2;
        for _ in 1..n {
            angles.push(String::from_utf8_lossy(get(q..q + 5)?).into_owned());
            q += 10;
        }
    }
    let stn_len = u16::from_be_bytes(get(q..q + 2)?.try_into().unwrap()) as usize;
    let stn = get(q + 2..q + 2 + stn_len)?;
    let (video, pg_langs) = parse_stn(stn)?;
    Ok(PlayItem {
        clip,
        angles,
        connection,
        in_time,
        out_time,
        video,
        pg_langs,
    })
}

/// 流表：只取第一个视频流的属性与各 PG 流的语言。
fn parse_stn(s: &[u8]) -> Result<(Option<VideoAttr>, Vec<String>), String> {
    let counts = s.get(2..9).ok_or("流表截断")?;
    // 视频、音频、PG、IG、次音频、次视频、PiP PG——按这个顺序排列
    let order = [
        counts[0], counts[1], counts[2], counts[3], counts[4], counts[5], counts[6],
    ];
    let mut p = 14;
    let mut video = None;
    let mut pg = Vec::new();
    for (kind, &n) in order.iter().enumerate() {
        for _ in 0..n {
            let entry_len = *s.get(p).ok_or("流表截断")? as usize;
            p += 1 + entry_len;
            let attr_len = *s.get(p).ok_or("流表截断")? as usize;
            let attr = s.get(p + 1..p + 1 + attr_len).ok_or("流表截断")?;
            match kind {
                0 if video.is_none() && attr.len() >= 2 => {
                    video = Some(VideoAttr {
                        coding: attr[0],
                        format: attr[1] >> 4,
                        rate: attr[1] & 0x0F,
                    })
                }
                2 if attr.len() >= 4 => pg.push(String::from_utf8_lossy(&attr[1..4]).into_owned()),
                _ => {}
            }
            p += 1 + attr_len;
            // 次音频 / 次视频的条目后面还跟着引用表，本程序用不到它们；
            // 读到这两类就停，前面要的已经齐了
            if kind >= 4 {
                return Ok((video, pg));
            }
        }
    }
    Ok((video, pg))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Playlist {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("testdata/bdmv/BDMV/PLAYLIST/{name}.mpls"));
        Playlist::read(&p).unwrap()
    }

    /// 《玩具总动员 5》正片：79 段、无缝连接、1080p 23.976、5 条 PG、37 个章节。
    #[test]
    fn test_feature_playlist() {
        let pl = fixture("00001");
        assert_eq!(pl.items.len(), 79);
        assert_eq!(pl.items[0].clip, "01088");
        assert_eq!(pl.items[1].clip, "01089");
        assert_eq!(
            (pl.items[0].in_time, pl.items[0].out_time),
            (524280, 3059938)
        );
        assert_eq!(pl.items[0].connection, 1);
        assert!(pl.items[1..].iter().all(|i| i.connection == 5));
        assert_eq!(
            pl.items[0].video,
            Some(VideoAttr {
                coding: 0x1B,
                format: 6,
                rate: 1
            })
        );
        assert_eq!(pl.pg_streams(), 5);
        assert_eq!(pl.chapters(), 37);
        assert!(!pl.has_repeated_clips());
    }

    /// 诱饵：同一个片段重复几百次，比正片还长，没有字幕流。
    #[test]
    fn test_decoy_playlist() {
        let pl = fixture("00400");
        assert_eq!(pl.items.len(), 301);
        assert!(pl.has_repeated_clips());
        assert_eq!(pl.pg_streams(), 0);
        assert!(pl.duration() > fixture("00001").duration());
    }
}
