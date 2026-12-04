// SPDX-License-Identifier: GPL-3.0-or-later
//! 字幕表头嗅探：只读需要的那几行，给文件列表填分辨率、行数、时长。
//!
//! 这不是解析器，也不想成为解析器——真正解析字幕的是 CLI 和 VSFilterMod。
//! 这里只回答"列表里该显示什么"，以及一个实用的问题：这个字幕是不是用
//! `\1img` 画外部位图的。那类字幕会让渲染服务的内存持续增长（CLI 已有应对，
//! 会按预算轮换服务进程），提前标出来，用户看到内存涨也不会以为是出了故障。
//!
//! 两种格式：ASS/SSA 数 `Dialogue:` 行，SRT 数 `-->` 行。SRT 没有 PlayRes
//! 这回事，画布就是 `--video-format`，所以那一栏留空而不是猜一个。

use std::path::Path;

/// 支持的字幕格式。与 CLI 的 `SubtitleFormat` 一一对应。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Ass,
    Srt,
}

impl Format {
    /// 导入时认的扩展名，也是文件对话框的过滤器。
    pub const EXTENSIONS: [&'static str; 3] = ["ass", "ssa", "srt"];

    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("ass") || extension.eq_ignore_ascii_case("ssa") {
            Some(Self::Ass)
        } else if extension.eq_ignore_ascii_case("srt") {
            Some(Self::Srt)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ass => "ASS",
            Self::Srt => "SRT",
        }
    }
}

/// 从字幕表头读到的信息。字段都是可选的：残缺的文件也要能进列表。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubtitleInfo {
    pub format: Format,
    /// `PlayResX` / `PlayResY`，只有 ASS 有。注意这是**创作坐标系**，不是渲染
    /// 画布——画布由 `--video-format` 决定，VSFilterMod 会把 PlayRes 缩放上去。
    pub play_res: Option<(u32, u32)>,
    /// 事件条数：ASS 的 Dialogue 行，或 SRT 的 cue。
    pub dialogue_count: u32,
    /// 最后一条事件的结束时间（秒）。
    pub duration_seconds: f64,
    /// 是否用 `\1img` 引用外部位图。
    pub external_bitmaps: bool,
    /// UTF-8 但没有 BOM。VSFilterMod 会把这种文件按样式的 Encoding / 系统 ANSI
    /// 代码页读，中日韩文字会渲染成乱码；CLI 在内存里给它补上 BOM 再交给渲染器
    /// （不写副本文件），这里只是让列表里能看到一句说明。
    pub utf8_without_bom: bool,
}

impl SubtitleInfo {
    /// 列表里那一行副标题。
    pub fn summary(&self) -> String {
        let res = match (self.format, self.play_res) {
            (_, Some((w, h))) => format!("PlayRes {w}×{h}"),
            (Format::Srt, None) => "无 PlayRes".to_string(),
            (Format::Ass, None) => "PlayRes 未声明".to_string(),
        };
        let mut s = format!(
            "{} · {res} · {} 行 · {}",
            self.format.label(),
            self.dialogue_count,
            clock(self.duration_seconds)
        );
        if self.external_bitmaps {
            s.push_str(" · 含外部位图");
        }
        if self.utf8_without_bom {
            s.push_str(" · UTF-8 无 BOM（渲染时自动补 BOM）");
        }
        s
    }
}

/// 读表头。读不动就返回默认值，不让一个坏文件挡住整个列表。
pub fn sniff(path: &Path) -> SubtitleInfo {
    let Ok(bytes) = std::fs::read(path) else {
        return SubtitleInfo::default();
    };
    // 字幕通常是 UTF-8（常带 BOM）；非法字节用替换字符顶过去，表头照样能读。
    let text = String::from_utf8_lossy(&bytes);
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF]);
    let mut info = parse(
        Format::of(path).unwrap_or_default(),
        text.trim_start_matches('\u{feff}'),
    );
    info.utf8_without_bom =
        !has_bom && !bytes.iter().all(u8::is_ascii) && std::str::from_utf8(&bytes).is_ok();
    info
}

/// 与 CLI 一致：四个通道的挂图标签都算。
fn uses_external_bitmaps(text: &str) -> bool {
    [r"\1img(", r"\2img(", r"\3img(", r"\4img("]
        .iter()
        .any(|tag| text.contains(tag))
}

fn parse(format: Format, text: &str) -> SubtitleInfo {
    let mut info = SubtitleInfo {
        format,
        external_bitmaps: uses_external_bitmaps(text),
        ..Default::default()
    };
    match format {
        Format::Ass => parse_ass(text, &mut info),
        Format::Srt => parse_srt(text, &mut info),
    }
    info
}

fn parse_ass(text: &str, info: &mut SubtitleInfo) {
    let (mut w, mut h) = (None, None);
    for raw in text.lines() {
        let line = raw.trim();
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("PlayResX") {
            w = value.trim().parse().ok();
        } else if name.eq_ignore_ascii_case("PlayResY") {
            h = value.trim().parse().ok();
        } else if name.eq_ignore_ascii_case("Dialogue") {
            info.dialogue_count += 1;
            // Layer,Start,End,... —— 只要第三个字段
            if let Some(end) = value.split(',').nth(2) {
                if let Some(s) = ass_timestamp(end.trim()) {
                    info.duration_seconds = info.duration_seconds.max(s);
                }
            }
        }
    }
    info.play_res = w.zip(h);
}

fn parse_srt(text: &str, info: &mut SubtitleInfo) {
    for raw in text.lines() {
        let Some((_, right)) = raw.split_once("-->") else {
            continue;
        };
        info.dialogue_count += 1;
        if let Some(end) = right.split_whitespace().next() {
            if let Some(s) = srt_timestamp(end) {
                info.duration_seconds = info.duration_seconds.max(s);
            }
        }
    }
}

/// `H:MM:SS.cc` → 秒。
fn ass_timestamp(value: &str) -> Option<f64> {
    let mut parts = value.split(':');
    let h: f64 = parts.next()?.trim().parse().ok()?;
    let m: f64 = parts.next()?.trim().parse().ok()?;
    let s: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(h * 3600.0 + m * 60.0 + s)
}

/// `HH:MM:SS,mmm` → 秒。逗号和点都收：两种写法播放器都认。
fn srt_timestamp(value: &str) -> Option<f64> {
    let value = value.trim();
    let (clock, fraction) = value.rsplit_once([',', '.']).unwrap_or((value, "0"));
    let mut parts = clock.split(':');
    let h: f64 = parts.next()?.trim().parse().ok()?;
    let m: f64 = parts.next()?.trim().parse().ok()?;
    let s: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let fraction: f64 = format!("0.{fraction}").parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s + fraction)
}

/// 秒 → `H:MM:SS`，列表里够用。
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    format!(
        "{}:{:02}:{:02}",
        total / 3600,
        total % 3600 / 60,
        total % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
[Script Info]
PlayResX: 1920
PlayResY: 1080

[Events]
Format: Layer,Start,End,Style,Name,MarginL,MarginR,MarginV,Effect,Text
Dialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,first
Dialogue: 0,0:00:04.00,1:02:03.25,Default,,0,0,0,,second
";

    const SRT_SAMPLE: &str = "1\r\n00:00:01,000 --> 00:00:03,500\r\nfirst\r\n\r\n\
2\r\n00:00:04,000 --> 01:02:03,250\r\nsecond line\r\nwrapped\r\n";

    #[test]
    fn test_reads_resolution_count_and_duration() {
        let info = parse(Format::Ass, SAMPLE);
        assert_eq!(info.play_res, Some((1920, 1080)));
        assert_eq!(info.dialogue_count, 2);
        assert!((info.duration_seconds - 3723.25).abs() < 0.001);
        assert!(!info.external_bitmaps);
    }

    /// SRT 的行数与时长要和同内容的 ASS 数出一样，换行的 cue 不能重复计数。
    #[test]
    fn test_srt_counts_cues_not_text_lines() {
        let info = parse(Format::Srt, SRT_SAMPLE);
        assert_eq!(info.dialogue_count, 2);
        assert!((info.duration_seconds - 3723.25).abs() < 0.001);
        // SRT 没有 PlayRes，不该猜一个出来
        assert_eq!(info.play_res, None);
        assert!(info.summary().starts_with("SRT · 无 PlayRes"));
    }

    #[test]
    fn test_format_follows_the_extension() {
        assert_eq!(Format::of(Path::new("a.ass")), Some(Format::Ass));
        assert_eq!(Format::of(Path::new("a.SSA")), Some(Format::Ass));
        assert_eq!(Format::of(Path::new("a.Srt")), Some(Format::Srt));
        assert_eq!(Format::of(Path::new("a.sub")), None);
    }

    /// 时长取**最大**的结束时间，不是最后一行的——字幕文件不保证按时间排序。
    #[test]
    fn test_duration_is_the_latest_end_not_the_last_line() {
        let out_of_order = "\
[Events]
Dialogue: 0,0:00:01.00,0:10:00.00,Default,,0,0,0,,late
Dialogue: 0,0:00:02.00,0:00:05.00,Default,,0,0,0,,early
";
        assert!((parse(Format::Ass, out_of_order).duration_seconds - 600.0).abs() < 0.001);
        let srt =
            "1\n00:00:01,000 --> 00:10:00,000\nlate\n\n2\n00:00:02,000 --> 00:00:05,000\nearly\n";
        assert!((parse(Format::Srt, srt).duration_seconds - 600.0).abs() < 0.001);
    }

    #[test]
    fn test_external_bitmaps_are_flagged() {
        let with_img = String::from(SAMPLE)
            + r"Dialogue: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,{\1img(D:\a\b.png)}";
        let info = parse(Format::Ass, &with_img);
        assert!(info.external_bitmaps);
        assert!(info.summary().contains("含外部位图"));
    }

    /// 表头残缺也要能进列表，不能 panic、不能拒收。
    #[test]
    fn test_missing_header_degrades_gracefully() {
        let info = parse(Format::Ass, "这不是一个字幕文件");
        assert_eq!(info.play_res, None);
        assert_eq!(info.dialogue_count, 0);
        assert!(info.summary().contains("未声明"));
    }

    #[test]
    fn test_bad_timestamps_are_ignored_not_fatal() {
        let broken = "[Events]\nDialogue: 0,0:00:01.00,不是时间,Default,,0,0,0,,x\n";
        let info = parse(Format::Ass, broken);
        assert_eq!(info.dialogue_count, 1);
        assert_eq!(info.duration_seconds, 0.0);
    }

    /// 无 BOM 的 UTF-8 要标出来：CLI 会为此在内存里补上 BOM，列表里
    /// 有一句说明，用户才知道渲染器看到的其实是补过 BOM 的内容。
    #[test]
    fn test_utf8_without_bom_is_flagged_only_when_it_matters() {
        let dir = std::env::temp_dir().join(format!("bdnify-gui-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&str, Vec<u8>, bool); 3] = [
            (
                "plain.srt",
                "1\n00:00:01,000 --> 00:00:02,000\n中文\n".into(),
                true,
            ),
            (
                "bom.srt",
                [
                    b"\xEF\xBB\xBF".to_vec(),
                    "1\n00:00:01,000 --> 00:00:02,000\n中文\n".into(),
                ]
                .concat(),
                false,
            ),
            (
                "ascii.srt",
                b"1\n00:00:01,000 --> 00:00:02,000\nplain\n".to_vec(),
                false,
            ),
        ];
        for (name, bytes, expected) in cases {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(sniff(&path).utf8_without_bom, expected, "{name}");
            std::fs::remove_file(&path).unwrap();
        }
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn test_clock_formats_hours() {
        assert_eq!(clock(0.0), "0:00:00");
        assert_eq!(clock(3723.4), "1:02:03");
    }
}
