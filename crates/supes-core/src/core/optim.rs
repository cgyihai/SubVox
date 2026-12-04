// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN 事件预处理（精简：移除旧流水线遗留的淡入淡出检测与
//! 跨事件调色板优化，仅保留新流水线使用的重复事件去重）。
//!
//! `remove_dupes`：连续相同事件合并为一个长事件，减少 DisplaySet
//! 数量，降低码率。

use crate::bdn::BdnEvent;
use std::path::Path;

/// 重复事件去重。
///
/// 内容相同（同 PNG + 同位置）**且时间上首尾相接**的事件合并为一个长事件。
///
/// 时间相邻是必要条件，不能只看内容：同一张 PNG 在片中反复出现是常态（同一句
/// 台词、同一个标题），若只比内容就会把相隔几分钟的两次出现并成一条，字幕在
/// 整个空档期挂在屏幕上不消失。合并后的超长事件还会把下游的 Epoch 分组和窗口
/// 布局一起带偏（一个巨大的窗口覆盖两处内容）。
///
/// "内容相同"以 [`BdnEvent::is_same_content`] 为准：路径一致，或几何一致且
/// PNG 字节一致。后者是给那些逐帧导出、文件名各不相同而画面一模一样的
/// BDNXML 准备的（滚动字幕里静止的那几帧尤其常见）。
///
/// `base_dir` 是 BDNXML 所在目录，PNG 路径相对它解析（见 `is_same_content`）。
pub fn remove_dupes(events: Vec<BdnEvent>, base_dir: &Path) -> Vec<BdnEvent> {
    if events.len() < 2 {
        return events;
    }

    let mut result = Vec::with_capacity(events.len());
    let mut current = events[0].clone();

    for ev in &events[1..] {
        // 首尾相接：上一条的出点正是本条的入点（BDNXML 的 OutTC 是开区间）
        let adjacent = current.tc_out.frames == ev.tc_in.frames;
        if adjacent && current.is_same_content(ev, base_dir) {
            // 合并：延长 OutTC
            current.tc_out = ev.tc_out;
        } else {
            result.push(current);
            current = ev.clone();
        }
    }
    result.push(current);

    if result.len() < events.len() {
        log::info!(
            "去重：{} → {} 个事件（减少 {}）",
            events.len(),
            result.len(),
            events.len() - result.len()
        );
    }

    result
}

/// 周期性重绘：把超过 `period` 秒的长事件按周期切成若干段。
///
/// 返回 (新事件表, 重绘标志表)。标志为 `true` 的事件是切分产生的重绘点，
/// 会强制窗口分析器在此处开启新对象（即发一次完整 Acquisition）。
///
/// 用途：长时间静止的字幕若只在开头发一次位图，观众从中途跳转/拖动进入时
/// 解码器缓冲里没有该对象，字幕不显示。周期重绘让播放器在任意时刻进入后
/// 最多等待 `period` 秒即可恢复显示。代价是每个重绘点多一次完整位图传输。
///
/// `period <= 0` 表示关闭，原样返回。
pub fn add_periodic_refreshes(
    events: Vec<BdnEvent>,
    fps: f64,
    period: f64,
) -> (Vec<BdnEvent>, Vec<bool>) {
    if period <= 0.0 || events.is_empty() {
        let n = events.len();
        return (events, vec![false; n]);
    }

    let frame_period = (period * fps).round() as u64;
    if frame_period == 0 {
        let n = events.len();
        return (events, vec![false; n]);
    }

    let mut out: Vec<BdnEvent> = Vec::with_capacity(events.len());
    let mut flags: Vec<bool> = Vec::with_capacity(events.len());

    for ev in events {
        let start = ev.tc_in.frames;
        let end = ev.tc_out.frames;
        // 切成 [start, start+P), [start+P, start+2P), ... 最后一段并入剩余
        let mut seg_start = start;
        let mut first = true;
        while end.saturating_sub(seg_start) > frame_period {
            let seg_end = seg_start + frame_period;
            let mut part = ev.clone();
            part.tc_in.frames = seg_start;
            part.tc_out.frames = seg_end;
            out.push(part);
            flags.push(!first);
            first = false;
            seg_start = seg_end;
        }
        let mut tail = ev.clone();
        tail.tc_in.frames = seg_start;
        tail.tc_out.frames = end;
        out.push(tail);
        flags.push(!first);
    }

    let added = out.len() - flags.iter().filter(|f| !**f).count();
    if added > 0 {
        log::info!(
            "周期重绘（每 {:.1}s）：{} 个事件 → {} 个，新增 {} 个重绘点",
            period,
            flags.iter().filter(|f| !**f).count(),
            out.len(),
            added
        );
    }
    (out, flags)
}

#[cfg(test)]
mod tests {

    /// 内容相同但**时间上不相邻**的事件绝不能合并。
    ///
    /// 同一张 PNG 在片中反复出现是常态（同一句台词、同一个标题）。早先只比
    /// 内容不比时码，相隔几分钟的两次出现会被并成一条，字幕在整个空档期挂在
    /// 屏幕上不消失，合并出的超长事件还会把 Epoch 分组和窗口布局一起带偏。
    use super::*;
    use crate::bdn::GraphicSpec;
    use crate::pgs::timecode::{Fps, Timecode};
    use std::path::PathBuf;

    fn make_event(tc_in: &str, tc_out: &str, png: &str, x: u32, y: u32) -> BdnEvent {
        let fps = Fps::from_bdn(24.0).unwrap();
        BdnEvent {
            tc_in: Timecode::parse(tc_in, fps).unwrap(),
            tc_out: Timecode::parse(tc_out, fps).unwrap(),
            graphics: vec![GraphicSpec {
                png_path: PathBuf::from(png),
                x,
                y,
                width: 100,
                height: 50,
                effects: Vec::new(),
                fx: None,
                palette: None,
            }],
            x,
            y,
            width: 100,
            height: 50,
            forced: false,
        }
    }

    #[test]
    fn test_remove_dupes_requires_time_adjacency() {
        // 相邻：00:00:01:00~02:00 与 02:00~03:00 → 合并成 01:00~03:00
        let merged = remove_dupes(
            vec![
                make_event("00:00:01:00", "00:00:02:00", "a.png", 100, 200),
                make_event("00:00:02:00", "00:00:03:00", "a.png", 100, 200),
            ],
            Path::new("."),
        );
        assert_eq!(merged.len(), 1, "首尾相接的同图事件应合并");
        assert_eq!(merged[0].tc_out.frames, 24 * 3);

        // 不相邻：01:00~03:00 与 05:00:00~05:02:00（相隔约 5 分钟）→ 必须保持两条
        let kept = remove_dupes(
            vec![
                make_event("00:00:01:00", "00:00:03:00", "a.png", 100, 200),
                make_event("00:05:00:00", "00:05:02:00", "a.png", 100, 200),
            ],
            Path::new("."),
        );
        assert_eq!(kept.len(), 2, "隔着空档的同图事件不得合并");
        assert_eq!(
            kept[0].tc_out.frames,
            24 * 3,
            "前一条的出点不得被拉长到第二次出现"
        );
        assert_eq!(kept[1].tc_in.frames, 24 * 300);
    }

    #[test]
    fn test_remove_dupes_no_dupes() {
        let events = vec![
            make_event("00:00:01:00", "00:00:02:00", "a.png", 100, 200),
            make_event("00:00:02:00", "00:00:03:00", "b.png", 100, 200),
        ];
        let result = remove_dupes(events, Path::new("."));
        assert_eq!(result.len(), 2);
    }

    #[test]
    fn test_remove_dupes_with_dupes() {
        let events = vec![
            make_event("00:00:01:00", "00:00:02:00", "a.png", 100, 200),
            make_event("00:00:02:00", "00:00:03:00", "a.png", 100, 200), // 相同
            make_event("00:00:03:00", "00:00:04:00", "a.png", 100, 200), // 相同
        ];
        let result = remove_dupes(events, Path::new("."));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].tc_in.frames, 24); // 00:00:01:00
        assert_eq!(result[0].tc_out.frames, 96); // 00:00:04:00
    }

    /// 文件名不同但字节一模一样的相邻 PNG 也要合并——逐帧导出的 BDNXML
    /// 常常如此，只比路径会让解码器每帧重解同一张位图。
    ///
    /// PNG 名是**相对 XML 目录**的（真实 BDNXML 就是这样），测试进程的工作目录
    /// 却不在那儿——这正是早先这条去重从未生效的原因：它按工作目录去读文件。
    #[test]
    fn test_remove_dupes_matches_identical_png_bytes_under_different_names() {
        let dir = std::env::temp_dir().join("supes_dupe_bytes_test 相对路径");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f1.png"), b"IDENTICAL").unwrap();
        std::fs::write(dir.join("f2.png"), b"IDENTICAL").unwrap();
        std::fs::write(dir.join("f3.png"), b"DIFFERENT").unwrap();
        assert_ne!(
            std::env::current_dir().unwrap(),
            dir,
            "工作目录恰好是素材目录的话，这条测试就测不出相对路径的问题"
        );

        let merged = remove_dupes(
            vec![
                make_event("00:00:01:00", "00:00:02:00", "f1.png", 100, 200),
                make_event("00:00:02:00", "00:00:03:00", "f2.png", 100, 200),
            ],
            &dir,
        );
        assert_eq!(merged.len(), 1, "字节相同的相邻事件应合并");
        assert_eq!(merged[0].tc_out.frames, 24 * 3);

        let kept = remove_dupes(
            vec![
                make_event("00:00:01:00", "00:00:02:00", "f1.png", 100, 200),
                make_event("00:00:02:00", "00:00:03:00", "f3.png", 100, 200),
            ],
            &dir,
        );
        assert_eq!(kept.len(), 2, "字节不同的事件不得合并");

        // 位置不同就不该去比字节——画面位置变了本来就是两个事件
        let moved = remove_dupes(
            vec![
                make_event("00:00:01:00", "00:00:02:00", "f1.png", 100, 200),
                make_event("00:00:02:00", "00:00:03:00", "f2.png", 100, 400),
            ],
            &dir,
        );
        assert_eq!(moved.len(), 2, "位置不同的事件不得合并");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_redraw_period_off() {
        let events = vec![make_event("00:00:00:00", "00:01:00:00", "a.png", 0, 0)];
        let (out, flags) = add_periodic_refreshes(events, 24.0, 0.0);
        assert_eq!(out.len(), 1);
        assert_eq!(flags, vec![false]);
    }

    #[test]
    fn test_redraw_period_splits_long_event() {
        // 10 秒事件，每 3 秒重绘 → 3 段满周期 + 1 段尾巴 = 4 段
        let events = vec![make_event("00:00:00:00", "00:00:10:00", "a.png", 0, 0)];
        let (out, flags) = add_periodic_refreshes(events, 24.0, 3.0);
        assert_eq!(out.len(), 4);
        assert_eq!(flags, vec![false, true, true, true]);
        // 时间轴连续且首尾不变
        assert_eq!(out[0].tc_in.frames, 0);
        assert_eq!(out[3].tc_out.frames, 240);
        for w in out.windows(2) {
            assert_eq!(w[0].tc_out.frames, w[1].tc_in.frames);
        }
    }

    #[test]
    fn test_redraw_period_short_event_untouched() {
        let events = vec![make_event("00:00:00:00", "00:00:02:00", "a.png", 0, 0)];
        let (out, flags) = add_periodic_refreshes(events, 24.0, 5.0);
        assert_eq!(out.len(), 1);
        assert_eq!(flags, vec![false]);
        assert_eq!(out[0].tc_out.frames, 48);
    }

    #[test]
    fn test_remove_dupes_partial() {
        let events = vec![
            make_event("00:00:01:00", "00:00:02:00", "a.png", 100, 200),
            make_event("00:00:02:00", "00:00:03:00", "a.png", 100, 200), // 相同
            make_event("00:00:03:00", "00:00:04:00", "b.png", 100, 200), // 不同
        ];
        let result = remove_dupes(events, Path::new("."));
        assert_eq!(result.len(), 2);
    }
}
