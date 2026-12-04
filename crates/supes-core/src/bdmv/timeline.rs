// SPDX-License-Identifier: GPL-3.0-or-later
//! 分割时间轴：把播放列表的各段换算成**帧**，整片字幕按帧切回各片段。
//!
//! 一律以帧为单位：BDN 时码本来就是帧号，SUP 的 PTS 也按帧取整——片段边界都在
//! 帧边界上，按帧切不会切出半帧。

use crate::bdmv::mpls::{PlayItem, Playlist};

/// 片段首尾的留空（帧）：字幕不贴着片段边界显示。
///
/// 照《玩具总动员 5》原盘实测定的（79 个片段逐一核对）：
/// - 跨边界的字幕被切开处（`cut`）留 4 帧：约 30 处跨边界，都是前段结束前 4 帧清掉、
///   后段第 4 帧接着显示（仅一处 5 + 3，合计同样是 8 帧）；
/// - 字幕本来就在边界附近开始或结束（`edge`）时至少离边界 3 帧：原盘最近的一处
///   正好 3 帧，没有一个显示集落在片段的头 3 帧或尾 3 帧里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guard {
    pub cut: u64,
    pub edge: u64,
}

impl Guard {
    pub const NONE: Self = Self { cut: 0, edge: 0 };
    /// 原盘的做法
    pub const STUDIO: Self = Self { cut: 4, edge: 3 };
}

/// 精确帧率 `num / den`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRate {
    pub num: u64,
    pub den: u64,
}

impl FrameRate {
    /// 由 MPLS / CLPI 的帧率代码得到。
    pub fn from_code(code: u8) -> Option<Self> {
        let (num, den) = match code {
            1 => (24_000, 1001),
            2 => (24, 1),
            3 => (25, 1),
            4 => (30_000, 1001),
            6 => (50, 1),
            7 => (60_000, 1001),
            _ => return None,
        };
        Some(Self { num, den })
    }

    /// 名义帧率（时码按它计数：23.976 → 24）。
    pub fn nominal(self) -> u64 {
        self.num.div_ceil(self.den)
    }

    /// 45 kHz 时长折合的帧数（四舍五入）。
    ///
    /// MPLS / CLPI 里的时间是截断到 tick 的：23.976 fps 一帧 1876.875 tick，
    /// 整数帧的时长存下来总比真值少不到 1 tick，所以要取整而不是截断。
    pub fn frames_45k(self, ticks: u64) -> u64 {
        let d = 45_000 * self.den;
        (2 * ticks * self.num + d) / (2 * d)
    }

    /// 90 kHz 的 PTS 折合的帧号（四舍五入）。
    pub fn frames_90k(self, ticks: u64) -> u64 {
        let d = 90_000 * self.den;
        (2 * ticks * self.num + d) / (2 * d)
    }

    pub fn exact(self) -> f64 {
        self.num as f64 / self.den as f64
    }
}

impl std::fmt::Display for FrameRate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.den == 1 {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{:.3}", self.exact())
        }
    }
}

/// 时间轴上的一段（对应一个 m2ts 片段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// 片段名（输出文件以它命名）
    pub clip: String,
    /// 多角度时其余角度的片段名：内容与 `clip` 相同，另存一份
    pub angles: Vec<String>,
    /// 片段的入点 / 出点（45 kHz）
    pub in_time: u32,
    pub out_time: u32,
    /// 本段在整片时间轴上的起始帧
    pub start: u64,
    /// 本段帧数
    pub frames: u64,
}

impl Segment {
    pub fn end(&self) -> u64 {
        self.start + self.frames
    }
}

/// 整片字幕里的一段时间落到某个片段里的部分（帧，片段内时间，左闭右开）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    /// 在 `Segmentation::segments` 里的序号
    pub segment: usize,
    pub start: u64,
    pub end: u64,
}

/// 时间轴来自哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// 播放列表（名字，如 `00001`）
    Playlist(String),
    /// 片段信息（CLPI）
    ClipInfo,
    /// 直接扫描 m2ts 的视频时间戳
    Stream,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Playlist(name) => write!(f, "播放列表 {name}.mpls"),
            Self::ClipInfo => f.write_str("片段信息（CLPI）"),
            Self::Stream => f.write_str("m2ts 视频时间戳"),
        }
    }
}

/// 分割时间轴：各片段按播放顺序首尾相接。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segmentation {
    pub source: Source,
    pub rate: FrameRate,
    pub segments: Vec<Segment>,
}

impl Segmentation {
    /// 由播放列表建立：顺序**严格按 PlayItem 的顺序**，与片段编号无关。
    pub fn from_playlist(pl: &Playlist) -> Result<Self, String> {
        if pl.items.is_empty() {
            return Err(format!("播放列表 {} 是空的", pl.name));
        }
        let rate = playlist_rate(pl)?;
        let spans = pl.items.iter().map(|i: &PlayItem| Span {
            clip: i.clip.clone(),
            angles: i.angles.clone(),
            in_time: i.in_time,
            out_time: i.out_time,
        });
        Ok(Self::build(Source::Playlist(pl.name.clone()), rate, spans))
    }

    /// 由若干片段（按给定顺序）建立。
    pub fn from_spans(
        source: Source,
        rate: FrameRate,
        spans: impl IntoIterator<Item = Span>,
    ) -> Self {
        Self::build(source, rate, spans)
    }

    fn build(source: Source, rate: FrameRate, spans: impl IntoIterator<Item = Span>) -> Self {
        let mut start = 0;
        let segments = spans
            .into_iter()
            .map(|s| {
                let frames = rate.frames_45k(s.out_time.saturating_sub(s.in_time) as u64);
                let seg = Segment {
                    clip: s.clip,
                    angles: s.angles,
                    in_time: s.in_time,
                    out_time: s.out_time,
                    start,
                    frames,
                };
                start += frames;
                seg
            })
            .collect();
        Self {
            source,
            rate,
            segments,
        }
    }

    pub fn total_frames(&self) -> u64 {
        self.segments.last().map_or(0, Segment::end)
    }

    /// 整片第 `frame` 帧所在的片段。恰在边界上的帧属于**后一段**（它是后一段的
    /// 第 0 帧）；超出整片末尾返回 `None`。
    pub fn locate(&self, frame: u64) -> Option<usize> {
        let i = self.segments.partition_point(|s| s.end() <= frame);
        (i < self.segments.len()).then_some(i)
    }

    /// 把整片时间 `[start, end)`（帧）切到各片段上。跨边界的显示被切成几段；每段
    /// 离片段边界至少 `guard`（切开处用 `cut`，本来的起止处用 `edge`，见 [`Guard`]），
    /// 留不下的丢弃；超出整片末尾的部分丢弃。
    pub fn split(&self, start: u64, end: u64, guard: Guard) -> Vec<Piece> {
        let mut out = Vec::new();
        if end <= start {
            return out;
        }
        let Some(first) = self.locate(start) else {
            return out;
        };
        for (i, seg) in self.segments.iter().enumerate().skip(first) {
            if seg.start >= end {
                break;
            }
            let head = if start < seg.start {
                guard.cut
            } else {
                guard.edge
            };
            let tail = if end > seg.end() {
                guard.cut
            } else {
                guard.edge
            };
            let a = start.max(seg.start + head);
            let b = end.min(seg.end().saturating_sub(tail));
            if b > a {
                out.push(Piece {
                    segment: i,
                    start: a - seg.start,
                    end: b - seg.start,
                });
            }
        }
        out
    }

    /// 同名片段出现不止一次时，除第一次以外的各段序号（输出文件按片段名命名，
    /// 同一个 m2ts 只能有一份字幕）。
    pub fn repeats(&self) -> Vec<usize> {
        let mut seen = std::collections::HashSet::new();
        (0..self.segments.len())
            .filter(|&i| !seen.insert(self.segments[i].clip.as_str()))
            .collect()
    }

    /// 猜整片字幕的时间原点。
    ///
    /// 默认原点是播放列表的起点（第一段的 IN）——按播放列表 remux 出来的 SUP
    /// 就是这样（tsMuxeR 实测）。字幕软件导出的 BDN 常从 `01:00:00:00` 起算：
    /// 所有事件都在 1 小时之后、按 0 起算又会越过片尾、减掉 1 小时却正好放得下时，
    /// 判定原点是 1 小时。其余情况一律按 0，不猜。
    ///
    /// `first` / `last` 是字幕第一个事件的起点与最后一个事件的终点（帧，按名义
    /// 帧率计数的时码帧号）。
    pub fn guess_origin(&self, first: u64, last: u64) -> u64 {
        let hour = 3600 * self.rate.nominal();
        let total = self.total_frames();
        if last > total && first >= hour && last - hour <= total {
            hour
        } else {
            0
        }
    }
}

/// 建时间轴用的一段：片段名与入出点（45 kHz）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub clip: String,
    pub angles: Vec<String>,
    pub in_time: u32,
    pub out_time: u32,
}

/// 播放列表的帧率：各段必须一致。
fn playlist_rate(pl: &Playlist) -> Result<FrameRate, String> {
    let mut rate = None;
    for item in &pl.items {
        let Some(v) = item.video else {
            return Err(format!(
                "播放列表 {} 的片段 {} 没有视频流",
                pl.name, item.clip
            ));
        };
        let r = FrameRate::from_code(v.rate)
            .ok_or_else(|| format!("片段 {} 的帧率代码 {} 无法识别", item.clip, v.rate))?;
        match rate {
            None => rate = Some(r),
            Some(prev) if prev != r => {
                return Err(format!(
                    "播放列表 {} 里帧率不一致：{prev} 与 {r}（片段 {}）",
                    pl.name, item.clip
                ));
            }
            _ => {}
        }
    }
    rate.ok_or_else(|| format!("播放列表 {} 没有视频流", pl.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn feature() -> Segmentation {
        let p =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/bdmv/BDMV/PLAYLIST/00001.mpls");
        Segmentation::from_playlist(&Playlist::read(&p).unwrap()).unwrap()
    }

    const FILM: FrameRate = FrameRate {
        num: 24_000,
        den: 1001,
    };

    /// 截断到 tick 的整帧时长取整回整帧；一帧 = 1876.875 tick。
    #[test]
    fn test_frame_rounding() {
        assert_eq!(FILM.frames_45k(1876), 1);
        assert_eq!(FILM.frames_45k(1877), 1);
        // 1000 帧 = 1876875 tick；MPLS 里存 1876874 或 1876875 都是 1000 帧
        assert_eq!(FILM.frames_45k(1_876_874), 1000);
        assert_eq!(FILM.frames_45k(1_876_875), 1000);
        // 90 kHz：一帧 3753.75 tick
        assert_eq!(FILM.frames_90k(3753), 1);
        assert_eq!(FILM.frames_90k(3754 * 3), 3);
        assert_eq!(FrameRate::from_code(3).unwrap().frames_45k(45_000), 25);
    }

    /// 《玩具总动员 5》：79 段按播放列表顺序、总 146545 帧；首段 01088 = 1351 帧。
    #[test]
    fn test_feature_segments() {
        let s = feature();
        assert_eq!(s.rate, FILM);
        assert_eq!(s.segments.len(), 79);
        assert_eq!(s.total_frames(), 146_545);
        assert_eq!(s.segments[0].clip, "01088");
        assert_eq!(s.segments[0].frames, 1351);
        assert_eq!(s.segments[1].start, 1351);
        assert!(s.repeats().is_empty());
        // 各段首尾相接
        for w in s.segments.windows(2) {
            assert_eq!(w[0].end(), w[1].start);
        }
    }

    #[test]
    fn test_locate_boundaries() {
        let s = feature();
        assert_eq!(s.locate(0), Some(0));
        assert_eq!(s.locate(1350), Some(0));
        // 边界帧属于后一段
        assert_eq!(s.locate(1351), Some(1));
        assert_eq!(s.locate(s.total_frames() - 1), Some(78));
        assert_eq!(s.locate(s.total_frames()), None);
    }

    #[test]
    fn test_split_across_boundary() {
        let s = feature();
        let b = s.segments[1].start;
        assert_eq!(
            s.split(b - 10, b + 5, Guard::NONE),
            vec![
                Piece {
                    segment: 0,
                    start: 1341,
                    end: 1351
                },
                Piece {
                    segment: 1,
                    start: 0,
                    end: 5
                },
            ]
        );
        // 恰好止于边界：不产生后一段的空片
        assert_eq!(
            s.split(b - 10, b, Guard::NONE),
            vec![Piece {
                segment: 0,
                start: 1341,
                end: 1351
            }]
        );
        // 超出片尾的部分丢弃
        let t = s.total_frames();
        assert_eq!(s.split(t - 2, t + 100, Guard::NONE).len(), 1);
        assert!(s.split(t, t + 100, Guard::NONE).is_empty());
    }

    /// 首尾留空：跨边界的字幕在前一段尾 4 帧前清掉、后一段第 4 帧再出现；本来就贴着
    /// 边界起止的离边界 3 帧（原盘做法）；整个落在留空里的丢弃。
    #[test]
    fn test_split_studio_guard() {
        let s = feature();
        let b = s.segments[1].start;
        let g = Guard::STUDIO;
        assert_eq!(
            s.split(b - 100, b + 50, g),
            vec![
                Piece {
                    segment: 0,
                    start: 1251,
                    end: 1347
                },
                Piece {
                    segment: 1,
                    start: 4,
                    end: 50
                },
            ]
        );
        // 不跨边界：止于 b-1 → 离边界 3 帧；始于 b+1 → 第 3 帧
        assert_eq!(
            s.split(b - 100, b - 1, g),
            vec![Piece {
                segment: 0,
                start: 1251,
                end: 1348
            }]
        );
        assert_eq!(
            s.split(b + 1, b + 50, g),
            vec![Piece {
                segment: 1,
                start: 3,
                end: 50
            }]
        );
        // 原盘已留好空的（前段尾 5 帧、后段第 3 帧）原样不动
        assert_eq!(
            s.split(b - 50, b - 5, g),
            vec![Piece {
                segment: 0,
                start: 1301,
                end: 1346
            }]
        );
        assert_eq!(
            s.split(b + 3, b + 40, g),
            vec![Piece {
                segment: 1,
                start: 3,
                end: 40
            }]
        );
        assert!(s.split(b - 3, b + 2, g).is_empty());
        assert_eq!(
            s.split(0, 10, g),
            vec![Piece {
                segment: 0,
                start: 3,
                end: 10
            }]
        );
    }

    #[test]
    fn test_guess_origin() {
        let s = feature();
        let hour = 86_400;
        // 从 0 起算、放得下：不动
        assert_eq!(s.guess_origin(100, 140_000), 0);
        // 全在 1 小时之后、越过片尾、减 1 小时正好放得下：原点 1 小时
        assert_eq!(s.guess_origin(hour + 100, hour + 140_000), hour);
        // 片子本身长于 1 小时、字幕在 1 小时后也放得下：不猜
        assert_eq!(s.guess_origin(hour + 100, 140_000), 0);
    }
}
