// SPDX-License-Identifier: GPL-3.0-or-later
//! 时间重叠事件的合并（对齐 Scenarist 的 `TimeOverlapEventAdjustment`）。
//!
//! BDN 允许两个 `<Event>` 在时间上重叠，专业素材里很常见：一块标牌横跨好几句
//! 对白、强制字幕叠在普通字幕上。PGS 没有"事件"这个概念，只有"某一时刻屏幕上
//! 有哪些合成对象"，所以重叠必须先归一化成互斥区段。
//!
//! 做法与 Scenarist 一致：用**所有**事件的入点/出点把时间轴切成互斥段，
//! 每段把覆盖它的所有事件的对象合并成一个事件。单事件区段原样保留
//! （只在别的事件的边界处切开，下游 `remove_dupes` 会再并回去）。

use crate::bdn::BdnEvent;
use crate::pgs::timecode::Timecode;
use anyhow::{Result, bail};
use std::collections::{BTreeSet, HashMap};

/// 同一时刻最多允许几个事件同时在屏。
///
/// PGS 一个 DisplaySet 最多两个合成对象、两个窗口；Scenarist 的
/// `BdnGraphicElementMaxOver` 用的也是 2。
const MAX_ACTIVE: usize = 2;

/// 把重叠的事件切成互斥区段并合并对象。无重叠时原样返回（零开销）。
pub fn merge_overlaps(events: Vec<BdnEvent>) -> Result<Vec<BdnEvent>> {
    if events.len() < 2 {
        return Ok(events);
    }

    // 快速路径：按入点扫一遍，没有任何重叠就直接返回。
    // 绝大多数素材走这条，不应该为它付出任何排序/切分的代价。
    let mut order: Vec<usize> = (0..events.len()).collect();
    order.sort_by_key(|&i| (events[i].tc_in.frames, events[i].tc_out.frames));
    let mut max_out = 0u64;
    let mut has_overlap = false;
    for &i in &order {
        let e = &events[i];
        if e.tc_out.frames <= e.tc_in.frames {
            continue;
        }
        if e.tc_in.frames < max_out {
            has_overlap = true;
            break;
        }
        max_out = max_out.max(e.tc_out.frames);
    }
    if !has_overlap {
        return Ok(events);
    }

    // 切点 = 所有事件的入点/出点。取全集（而不是只取相邻边界），
    // 嵌套事件（B 完全落在 A 里）才能被正确切出来。
    let mut bounds: BTreeSet<u64> = BTreeSet::new();
    for e in &events {
        if e.tc_out.frames > e.tc_in.frames {
            bounds.insert(e.tc_in.frames);
            bounds.insert(e.tc_out.frames);
        }
    }
    let bounds: Vec<u64> = bounds.into_iter().collect();
    if bounds.len() < 2 {
        return Ok(events);
    }
    let index: HashMap<u64, usize> = bounds.iter().enumerate().map(|(k, &b)| (b, k)).collect();
    let mut starts: Vec<Vec<usize>> = vec![Vec::new(); bounds.len()];
    let mut ends: Vec<Vec<usize>> = vec![Vec::new(); bounds.len()];
    for (i, e) in events.iter().enumerate() {
        if e.tc_out.frames <= e.tc_in.frames {
            continue;
        }
        starts[index[&e.tc_in.frames]].push(i);
        ends[index[&e.tc_out.frames]].push(i);
    }

    let fps = events[0].tc_in.fps;
    let mut active: BTreeSet<usize> = BTreeSet::new();
    let mut out: Vec<BdnEvent> = Vec::with_capacity(events.len() + 4);
    let mut merged_segments = 0usize;

    for k in 0..bounds.len() - 1 {
        for &i in &starts[k] {
            active.insert(i);
        }
        for &i in &ends[k] {
            active.remove(&i);
        }
        if active.is_empty() {
            continue; // 空档：留给清屏/下一屏
        }
        let (a, b) = (bounds[k], bounds[k + 1]);
        if b <= a {
            continue;
        }
        if active.len() > MAX_ACTIVE {
            let tc = format_tc(a, fps);
            bail!(
                "{} 处有 {} 个事件同时在屏；PGS 一个显示集最多 {} 个合成对象，\
                 请把这几条字幕合并成一条（一条事件里可以有多个 <Graphic>）或错开时间",
                tc,
                active.len(),
                MAX_ACTIVE
            );
        }
        if active.len() == 1 {
            let mut e = events[*active.iter().next().unwrap()].clone();
            e.tc_in.frames = a;
            e.tc_out.frames = b;
            out.push(e);
        } else {
            let idxs: Vec<usize> = active.iter().copied().collect();
            out.push(splice(&events, &idxs, a, b));
            merged_segments += 1;
        }
    }

    if merged_segments > 0 {
        log::info!(
            "重叠事件合并：切出 {} 个同时刻区段（同一时刻最多 {} 个事件并为一屏）",
            merged_segments,
            MAX_ACTIVE
        );
    }
    Ok(out)
}

/// 把若干个事件在该区段内的对象合成一个新事件。
///
/// 对象按事件顺序拼接：合成时后画的盖在前面的上面，与 BDN 里多个 `<Graphic>`
/// 的语义一致。`forced` 取或——只要有一个来源是强制字幕，合并后仍按强制处理。
fn splice(events: &[BdnEvent], idxs: &[usize], a: u64, b: u64) -> BdnEvent {
    let fps = events[idxs[0]].tc_in.fps;
    let mut graphics = Vec::new();
    let mut forced = false;
    for &i in idxs {
        let e = &events[i];
        forced |= e.forced;
        graphics.extend(e.graphics.iter().cloned());
    }
    // 与特效展开用同一个包围盒函数：裁剪（crop）已作用在 graphics 上，
    // 这里必须按同样的口径算，否则画布和内容会对不上。
    let (x0, y0, x1, y1) = crate::bdn::effect::bbox_of(&graphics);
    BdnEvent {
        tc_in: Timecode { frames: a, fps },
        tc_out: Timecode { frames: b, fps },
        graphics,
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0),
        height: y1.saturating_sub(y0),
        forced,
    }
}

fn format_tc(frames: u64, fps: crate::pgs::timecode::Fps) -> String {
    Timecode { frames, fps }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bdn::GraphicSpec;
    use crate::pgs::timecode::Fps;
    use std::path::PathBuf;

    fn fps() -> Fps {
        Fps::from_bdn(24.0).unwrap()
    }

    fn ev(in_f: u64, out_f: u64, x: u32, png: &str, forced: bool) -> BdnEvent {
        BdnEvent {
            tc_in: Timecode {
                frames: in_f,
                fps: fps(),
            },
            tc_out: Timecode {
                frames: out_f,
                fps: fps(),
            },
            graphics: vec![GraphicSpec {
                png_path: PathBuf::from(png),
                x,
                y: 900,
                width: 100,
                height: 50,
                effects: Vec::new(),
                fx: None,
                palette: None,
            }],
            x,
            y: 900,
            width: 100,
            height: 50,
            forced,
        }
    }

    #[test]
    fn test_no_overlap_is_untouched() {
        let input = vec![ev(0, 10, 0, "a.png", false), ev(10, 20, 0, "b.png", false)];
        let out = merge_overlaps(input).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].tc_in.frames, 0);
        assert_eq!(out[1].tc_out.frames, 20);
    }

    #[test]
    fn test_partial_overlap_is_split_into_three_segments() {
        // A[10,20) 与 B[15,25)
        let out = merge_overlaps(vec![
            ev(10, 20, 0, "a.png", false),
            ev(15, 25, 300, "b.png", false),
        ])
        .unwrap();
        assert_eq!(out.len(), 3, "应为 A / A+B / B 三段");
        assert_eq!((out[0].tc_in.frames, out[0].tc_out.frames), (10, 15));
        assert_eq!(out[0].graphics.len(), 1);
        assert_eq!((out[1].tc_in.frames, out[1].tc_out.frames), (15, 20));
        assert_eq!(out[1].graphics.len(), 2, "重叠段应有两个对象");
        assert_eq!((out[2].tc_in.frames, out[2].tc_out.frames), (20, 25));
        assert_eq!(out[2].graphics.len(), 1);
        // 合并段的位置：两个对象各自保留自己的 x
        let xs: Vec<u32> = out[1].graphics.iter().map(|g| g.x).collect();
        assert_eq!(xs, vec![0, 300]);
    }

    #[test]
    fn test_nested_event_is_spliced() {
        // A[10,30) 完全包住 B[15,20)
        let out = merge_overlaps(vec![
            ev(10, 30, 0, "a.png", false),
            ev(15, 20, 300, "b.png", false),
        ])
        .unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!((out[1].tc_in.frames, out[1].tc_out.frames), (15, 20));
        assert_eq!(out[1].graphics.len(), 2);
    }

    #[test]
    fn test_forced_is_propagated() {
        let out = merge_overlaps(vec![
            ev(10, 20, 0, "a.png", false),
            ev(15, 25, 300, "b.png", true),
        ])
        .unwrap();
        assert!(out[1].forced, "合并段里只要有一个强制，就按强制处理");
        assert!(!out[0].forced);
    }

    #[test]
    fn test_three_way_overlap_is_an_error() {
        let err = merge_overlaps(vec![
            ev(10, 20, 0, "a.png", false),
            ev(12, 22, 300, "b.png", false),
            ev(14, 24, 600, "c.png", false),
        ])
        .unwrap_err();
        assert!(
            err.to_string().contains("3 个事件"),
            "错误里应说明同时有几个事件：{err}"
        );
    }
}
