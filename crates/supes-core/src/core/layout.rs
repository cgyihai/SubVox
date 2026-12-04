// SPDX-License-Identifier: GPL-3.0-or-later
//! Epoch 分组与窗口布局计算。
//!
//! 按 PG 解码器模型的时间约束，把邻近事件归入同一 Epoch 并求解
//! 窗口布局（行带分解近似像素级布局引擎，包围盒驱动）。
//! 分组规则：
//! 1. 事件间隔 ≥ EpochStart 解码时长（全屏擦除 + 对象解码 + 拷贝）→ 新组
//! 2. 组内回溯：间隔足以解码下一 Epoch 的窗口布局 → 拆分 Epoch
//!
//! 窗口布局：沿一条轴对齐分割线把内容分到两个窗口，各取包围盒，
//! 取总面积最小的切点。跨线的内容盒被切开（"分割位图"），一段字形可由
//! 两个窗口各画一半，因此 L 形分布的内容能被贴合覆盖，总面积小于并集框。
//! 大对象另有 50/50 贪婪拆分降低单窗口解码时长，都无收益则用单窗口。
//!
//! 另有一个与 Scenarist 对齐的候选（[`scenarist_split`]）：以 BDN 里每个 `<Graphic>`
//! 的内容框为单位，用一条横线或竖线把它们分成两组（框不切开），各组并集为一个窗口。
//! 这是用 Scenarist UHD 的 BDN import 实际产物反推出来的——37 份对照、28533 个窗口决定：
//! 能这样分开的 82 个 Epoch 它全部分成两窗口且取总面积最小的切法，分不开的一律单窗口
//! （= 全部 Graphic 的并集）。特效字幕常把标牌与对白导成同一事件的两个 Graphic，
//! 作者给的这层分组正是窗口该怎么切的答案；像素级分解看不出来，会切出覆盖两者的大窗口。

use crate::core::dsnode::PGDecoderModel;
use crate::core::geometry::Rect;

/// 每个事件参与布局的元数据。
#[derive(Debug, Clone)]
pub struct EventMeta {
    pub tc_in_ticks: i64,
    pub tc_out_ticks: i64,
    /// 非透明内容的行带分解盒（屏幕绝对坐标，1 个或多个）。
    ///
    /// 行带分解近似像素级布局引擎：同一事件内上下两条字幕分解为
    /// 两个盒，布局阶段才能拆出两个窗口。
    pub content_boxes: Vec<Rect>,
    /// 每个 `<Graphic>` 各自的内容框（屏幕绝对坐标，按 alpha 裁过）。
    /// 单个 Graphic 的事件就是一个框。用于与 Scenarist 对齐的切分（[`scenarist_split`]）。
    pub graphic_boxes: Vec<Rect>,
}

/// 一个 Epoch 的上下文：事件范围 + 窗口布局。
#[derive(Debug, Clone)]
pub struct EpochContext {
    /// 容器包围盒（屏幕绝对坐标）。
    pub bbox: Rect,
    /// 窗口列表（相对 bbox 坐标，1 或 2 个）。
    pub windows: Vec<Rect>,
    /// 事件索引范围 [start, end)（针对过滤后的事件列表）。
    pub ev_start: usize,
    pub ev_end: usize,
    /// 本 Epoch 首个 DS 的最早允许 DTS（ticks，i64::MIN 表示不限）。
    pub min_dts_ticks: i64,
    /// 本 Epoch 结束清屏的最晚 PTS（ticks，i64::MAX 表示不限）。
    pub max_pts_ticks: i64,
}

/// EpochStart 解码时长（ticks）：全屏擦除与对象解码取大 + 对象拷贝。
pub fn epoch_start_decode_ticks(screen_area: i64, obj_area: i64) -> i64 {
    PGDecoderModel::copy_gp_ticks(screen_area).max(PGDecoderModel::decode_obj_ticks(obj_area))
        + PGDecoderModel::copy_gp_ticks(obj_area)
}

/// 布局解码时长（ticks）：窗口擦除 + 对象拷贝。
fn decode_duration_base(windows: &[Rect], container_area: i64) -> i64 {
    let mut dd = PGDecoderModel::copy_gp_ticks(container_area);
    let mut t_dec: i64 = 0;
    for wd in windows {
        t_dec += PGDecoderModel::decode_obj_ticks(wd.area());
        dd = dd.max(t_dec) + PGDecoderModel::copy_gp_ticks(wd.area());
    }
    dd
}

/// 在容器内把窗口填充到最小 8x8。
fn pad_box_in(mut b: Rect, container: Rect) -> Rect {
    if b.w < 8 {
        let grow = 8 - b.w;
        let right = (container.x2() - b.x2()).min(grow);
        b.w += right;
        let left = (8 - b.w).min(b.x - container.x).max(0);
        b.x -= left;
        b.w += left;
        b.w = b.w.max(8.min(container.w));
    }
    if b.h < 8 {
        let grow = 8 - b.h;
        let down = (container.y2() - b.y2()).min(grow);
        b.h += down;
        let up = (8 - b.h).min(b.y - container.y).max(0);
        b.y -= up;
        b.h += up;
        b.h = b.h.max(8.min(container.h));
    }
    b
}

/// 寻找两窗口拆分：沿一条轴对齐分割线把内容分到两侧，各取包围盒。
///
/// 跨越分割线的内容盒被**切开**，上半计入上侧窗口、下半计入下侧窗口。
/// 这正是"分割位图"：一段字形可以由两个窗口各画一半，编码阶段自然产出
/// 两个对象（每窗口一个）。旧实现要求没有任何盒跨界，因而只能处理上下
/// 分栏这种本就分离的情形；一旦有盒横跨（全屏特效常态），就退化成单个
/// 大窗口。放开跨界后窗口能贴合 L 形内容，总面积可小于并集框。
///
/// 两个窗口天然不重叠（分列分割线两侧），无需再做相交检查。
///
/// 返回 (窗口对（绝对坐标）, 是否垂直拆分)。
fn find_two_window_split(boxes: &[Rect]) -> Option<(Rect, Rect, bool)> {
    let mut best: Option<(Rect, Rect, bool, i64)> = None;

    let mut try_split = |vertical: bool| {
        // 候选分割线取所有盒的**两条**边界（旧实现只取 x2/y2，会漏掉最优切点）
        let mut thresholds: Vec<i32> = Vec::with_capacity(boxes.len() * 2);
        for b in boxes {
            if vertical {
                thresholds.push(b.y);
                thresholds.push(b.y2());
            } else {
                thresholds.push(b.x);
                thresholds.push(b.x2());
            }
        }
        thresholds.sort_unstable();
        thresholds.dedup();

        for &t in &thresholds {
            let mut top: Vec<Rect> = Vec::new();
            let mut bot: Vec<Rect> = Vec::new();
            for b in boxes {
                let (lo, hi) = if vertical {
                    (b.y, b.y2())
                } else {
                    (b.x, b.x2())
                };
                if hi <= t {
                    top.push(*b);
                } else if lo >= t {
                    bot.push(*b);
                } else if vertical {
                    top.push(Rect::new(b.x, b.y, b.w, t - lo));
                    bot.push(Rect::new(b.x, t, b.w, hi - t));
                } else {
                    top.push(Rect::new(b.x, b.y, t - lo, b.h));
                    bot.push(Rect::new(t, b.y, hi - t, b.h));
                }
            }
            if top.is_empty() || bot.is_empty() {
                continue;
            }
            let u1 = Rect::union_all(&top).unwrap();
            let u2 = Rect::union_all(&bot).unwrap();
            let area = u1.area() + u2.area();
            if best.is_none() || area < best.as_ref().unwrap().3 {
                best = Some((u1, u2, vertical, area));
            }
        }
    };
    try_split(true);
    try_split(false);
    best.map(|(a, b, v, _)| (a, b, v))
}

/// Scenarist 的两窗口切法：以 Graphic 内容框为单位，用一条横线或竖线分成两组，
/// **框不切开**，取两组并集面积之和最小的切法；分不开返回 `None`。
///
/// 规则由 Scenarist UHD 的实际产物反推（见模块说明）：37 份 BDN import 结果里 82 个
/// 可分的 Epoch 全部吻合，含上下 30 个、左右 52 个；面积只省一点点也照切。
fn scenarist_split(gboxes: &[Rect]) -> Option<(Rect, Rect)> {
    let mut best: Option<(Rect, Rect, i64)> = None;
    for vertical in [true, false] {
        // 候选线 = 各框的远端边界；一侧全部 ≤ 线、另一侧全部 ≥ 线才算分得开
        let mut lines: Vec<i32> = gboxes
            .iter()
            .map(|b| if vertical { b.y2() } else { b.x2() })
            .collect();
        lines.sort_unstable();
        lines.dedup();
        for &t in &lines {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            let mut straddles = false;
            for g in gboxes {
                let (lo, hi) = if vertical {
                    (g.y, g.y2())
                } else {
                    (g.x, g.x2())
                };
                if hi <= t {
                    a.push(*g);
                } else if lo >= t {
                    b.push(*g);
                } else {
                    straddles = true;
                    break;
                }
            }
            if straddles || a.is_empty() || b.is_empty() {
                continue;
            }
            let (ua, ub) = (Rect::union_all(&a).unwrap(), Rect::union_all(&b).unwrap());
            let area = ua.area() + ub.area();
            if best.as_ref().is_none_or(|x| area < x.2) {
                best = Some((ua, ub, area));
            }
        }
    }
    best.map(|(a, b, _)| (a, b))
}

/// 计算一个 Epoch 的窗口布局。
///
/// `boxes`：Epoch 内所有事件的内容包围盒（绝对坐标）。
/// `gboxes`：同一批事件里每个 `<Graphic>` 的内容框（与 Scenarist 对齐的候选用）。
/// 返回 (cbox 绝对坐标, 窗口列表相对 cbox)。
pub fn compute_layout(boxes: &[Rect], gboxes: &[Rect], screen: Rect) -> (Rect, Vec<Rect>) {
    let ubox = Rect::union_all(boxes).expect("布局需要至少一个内容盒");
    let ubox = pad_box_in(ubox, screen);
    let screen_area = screen.area();

    // 候选：两窗口拆分
    let split = find_two_window_split(boxes).map(|(a, b, vertical, ..)| {
        let a = pad_box_in(a, screen);
        let b = pad_box_in(b, screen);
        (a, b, vertical)
    });

    let score_container = decode_duration_base(&[ubox], screen_area);

    let (mut windows_abs, mut score): (Vec<Rect>, i64) = match split {
        Some((a, b, _)) if Rect::intersect_area(a, b) == 0 => {
            // 两个解码顺序取更优（GREEDY/NORMAL 模式取 min）
            let s1 = decode_duration_base(&[a, b], screen_area);
            let s2 = decode_duration_base(&[b, a], screen_area);
            if s1 <= s2 {
                (vec![a, b], s1)
            } else {
                (vec![b, a], s2)
            }
        }
        _ => (vec![ubox], score_container),
    };

    let is_bad_split = windows_abs.len() == 2 && score >= 1.max(score_container - 10);
    let may_not_fit_buffer = windows_abs.iter().any(|b| b.area() >= (1 << 20) - 150);
    let is_greedy_worthwhile = (score_container as f64 * 0.85 < score as f64
        && ubox.area() > 125_000)
        || may_not_fit_buffer;

    // 贪婪 50/50 拆分：大对象水平切半，两半可流水线解码。
    //
    // 切完后**必须把每半收缩到该半区实际内容的包围盒**——直接沿用并集框的
    // 满宽会白白多出大片空白，窗口重绘按面积计费，多出来的全是浪费。
    // 实测商业级正确样本在这类 Epoch 上就是这么做的：同一处它给出
    // [1620x628, 1437x241]，而我们沿用满宽给出 [1620x434, 1620x435]，
    // 面积多 3%。收缩后每半仍在原半区内，不会互相重叠。
    if is_greedy_worthwhile && ubox.h >= 16 {
        let half = ubox.h / 2;
        let cut = ubox.y + half;
        // 按分割线把内容盒分到两侧（跨线的盒切开），各取紧包围盒
        let fit = |lo: i32, hi: i32| -> Rect {
            let mut acc: Option<Rect> = None;
            for b in boxes {
                let (y0, y1) = (b.y.max(lo), b.y2().min(hi));
                if y1 <= y0 {
                    continue;
                }
                let part = Rect::from_coords(b.x, y0, b.x2(), y1);
                acc = Some(match acc {
                    Some(a) => Rect::union(a, part),
                    None => part,
                });
            }
            // 该半区无内容时退回满宽半框，保证窗口非空
            acc.map(|r| pad_box_in(r, screen))
                .unwrap_or_else(|| Rect::from_coords(ubox.x, lo, ubox.x2(), hi))
        };
        let box1 = fit(ubox.y, cut);
        let box2 = fit(cut, ubox.y2());
        // 收缩后仍须互不重叠（分列分割线两侧，理论上必然成立，防御性检查）
        let greedy = if Rect::intersect_area(box1, box2) == 0 {
            vec![box1, box2]
        } else {
            vec![
                Rect::new(ubox.x, ubox.y, ubox.w, half),
                Rect::new(ubox.x, cut, ubox.w, ubox.h - half),
            ]
        };
        // 采用贪婪方案需**同时**满足：解码耗时更短、且窗口总面积不增加。
        //
        // 只看解码耗时会选到"两半更均衡因而流水线更快、但总面积更大"的方案。
        // 面积直接决定每次窗口重绘的开销，是长期成本；解码耗时只影响单次
        // Acquisition 的余量。实测漏掉面积约束时，某个 Epoch 从
        // [1437x780,1449x89]（1,249,821）变成 [1620x434,1437x435]（1,328,175），
        // 白涨 6%。
        let new_score = decode_duration_base(&greedy, screen_area);
        let cur_area: i64 = windows_abs.iter().map(|w| w.area()).sum();
        let new_area: i64 = greedy.iter().map(|w| w.area()).sum();
        if score > new_score && new_area <= cur_area {
            windows_abs = greedy;
            score = new_score;
        }
    } else if windows_abs.len() == 2 && is_bad_split && !may_not_fit_buffer {
        // 拆分无收益：回退单窗口
        windows_abs = vec![ubox];
    }
    let _ = score;

    // 与 Scenarist 对齐：按 Graphic 分组的切法总面积不大于上面的方案就用它。
    //
    // 上面的方案只看像素内容盒，看不到 BDN 作者把标牌、对白分成了不同的 Graphic；
    // 每个事件的内容盒同时罩住两者时，横切的上半截仍有整个事件那么宽，于是退而
    // 左右切出一个覆盖标牌与对白的大窗口——实测 1106×914 + 343×57，解码跟不上只能
    // 隔帧出图。Scenarist 按 Graphic 切成 395×465 + 1448×448，每帧都出得来。
    // 反过来，两行对白拆成两个窗口这类像素级切法 Scenarist 不会做、面积却更小，
    // 那就保留上面的方案——只在 Graphic 切法不吃亏时换过去。
    if let Some((a, b)) = scenarist_split(gboxes) {
        let (a, b) = (pad_box_in(a, screen), pad_box_in(b, screen));
        let cur_area: i64 = windows_abs.iter().map(|w| w.area()).sum();
        if Rect::intersect_area(a, b) == 0 && a.area() + b.area() <= cur_area {
            let s1 = decode_duration_base(&[a, b], screen_area);
            let s2 = decode_duration_base(&[b, a], screen_area);
            windows_abs = if s1 <= s2 { vec![a, b] } else { vec![b, a] };
        }
    }

    // 布局诊断：导出输入盒与最终窗口，供离线评估拆分算法优劣。
    // 格式稳定、单行可解析（`LAYOUT|盒数|各盒|窗口|各窗口|重绘ticks`）。
    if log::log_enabled!(log::Level::Debug) {
        let fmt = |bs: &[Rect]| {
            bs.iter()
                .map(|b| format!("{},{},{},{}", b.x, b.y, b.w, b.h))
                .collect::<Vec<_>>()
                .join(";")
        };
        log::debug!(
            "LAYOUT|{}|{}|{}|{}|{}",
            boxes.len(),
            fmt(boxes),
            windows_abs.len(),
            fmt(&windows_abs),
            windows_abs
                .iter()
                .map(|w| PGDecoderModel::copy_gp_ticks(w.area()))
                .sum::<i64>()
        );
    }

    // 容器 = 所有窗口的并集；窗口转为相对坐标
    let cbox = Rect::union_all(&windows_abs).unwrap();
    let windows_rel = windows_abs
        .iter()
        .map(|w| Rect::new(w.x - cbox.x, w.y - cbox.y, w.w, w.h))
        .collect();
    (cbox, windows_rel)
}

/// Epoch 分组 + 窗口布局计算。
///
/// `events` 必须已过滤掉全透明事件且按时间排序。
pub fn find_epoch_contexts(events: &[EventMeta], screen: Rect, fps: f64) -> Vec<EpochContext> {
    if events.is_empty() {
        return Vec::new();
    }
    let screen_area = screen.area();
    let dt_split_ticks = epoch_start_decode_ticks(screen_area, screen_area);

    // 1. 按大间隔分组
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for i in 1..events.len() {
        let td = events[i].tc_in_ticks - events[i - 1].tc_out_ticks;
        debug_assert!(td >= -1, "事件未按时间排序");
        if td >= dt_split_ticks {
            groups.push((start, i));
            start = i;
        }
    }
    groups.push((start, events.len()));

    // 2. 组内回溯拆分 Epoch
    let mut contexts: Vec<EpochContext> = Vec::new();
    for &(gs, ge) in &groups {
        let mut sub: Vec<EpochContext> = Vec::new(); // 逆序收集
        let mut run_start = ge - 1; // 当前 running 集的起始（含）
        let run_end = ge;
        let mut acc_boxes: Vec<Rect> = events[ge - 1].content_boxes.clone();
        let mut acc_gboxes: Vec<Rect> = events[ge - 1].graphic_boxes.clone();
        let mut cur_end = run_end;

        for i in (gs..ge - 1).rev() {
            let ev = &events[i];
            if ev.tc_out_ticks != events[run_start].tc_in_ticks {
                // 有间隔：判断是否足以解码 running 集的布局
                let (cbox, windows_rel) = compute_layout(&acc_boxes, &acc_gboxes, screen);
                let windows_abs: Vec<Rect> = windows_rel
                    .iter()
                    .map(|w| Rect::new(w.x + cbox.x, w.y + cbox.y, w.w, w.h))
                    .collect();
                let score = decode_duration_base(&windows_abs, screen_area);
                if ev.tc_out_ticks + score < events[run_start].tc_in_ticks {
                    sub.push(EpochContext {
                        bbox: cbox,
                        windows: windows_rel,
                        ev_start: run_start,
                        ev_end: cur_end,
                        min_dts_ticks: ev.tc_out_ticks,
                        max_pts_ticks: i64::MAX,
                    });
                    acc_boxes.clear();
                    acc_gboxes.clear();
                    cur_end = i + 1;
                }
            }
            acc_boxes.extend(ev.content_boxes.iter().copied());
            acc_gboxes.extend(ev.graphic_boxes.iter().copied());
            run_start = i;
        }
        // 组内首个 Epoch
        let (cbox, windows_rel) = compute_layout(&acc_boxes, &acc_gboxes, screen);
        sub.push(EpochContext {
            bbox: cbox,
            windows: windows_rel,
            ev_start: run_start,
            ev_end: cur_end,
            min_dts_ticks: i64::MIN,
            max_pts_ticks: i64::MAX,
        });
        sub.reverse();
        contexts.extend(sub);
    }

    // 窗口贴合度诊断。
    //
    // PGS 的窗口是 **Epoch 级**的：一个 Epoch 内窗口尺寸不可变，必须覆盖该
    // Epoch 内所有帧内容的并集。因此一段逐帧移动/扩散的特效，窗口会显著大于
    // 任意单帧的实际内容——检测软件里看到"窗口很大、字很小"就是这么来的，
    // 而窗口重绘按面积计费，虚胖会白白吃掉解码预算。
    //
    // 唯一的缩窗手段是把 Epoch 拆短，但每个新 Epoch 的 EpochStart 都要全屏
    // 擦除（1080p 64.8ms），必须有足够长的空档才放得下。这里如实报告：有多少
    // 窗口偏大、其中有没有本可拆分却没拆的（那才是编码器的锅）。
    {
        let mut fat = 0usize;
        let mut fat_splittable = 0usize;
        let mut worst = (1.0f64, 0i64, 0i64);
        for c in &contexts {
            let win_area: i64 = c.windows.iter().map(|w| w.area()).sum();
            let peak = events[c.ev_start..c.ev_end]
                .iter()
                .map(|e| e.content_boxes.iter().map(|b| b.area()).sum::<i64>())
                .max()
                .unwrap_or(0);
            if peak <= 0 {
                continue;
            }
            let ratio = win_area as f64 / peak as f64;
            if ratio <= 1.5 {
                continue;
            }
            fat += 1;
            if ratio > worst.0 {
                worst = (ratio, win_area, peak);
            }
            let max_gap = events[c.ev_start..c.ev_end]
                .windows(2)
                .map(|p| p[1].tc_in_ticks - p[0].tc_out_ticks)
                .max()
                .unwrap_or(0);
            let win_abs: Vec<Rect> = c
                .windows
                .iter()
                .map(|w| Rect::new(w.x + c.bbox.x, w.y + c.bbox.y, w.w, w.h))
                .collect();
            if max_gap > decode_duration_base(&win_abs, screen_area) {
                fat_splittable += 1;
            }
        }
        if fat == 0 {
            log::info!("窗口贴合度：{} 个 Epoch 的窗口均贴合内容", contexts.len());
        } else {
            log::info!(
                "窗口贴合度：{}/{} 个 Epoch 的窗口大于单帧内容 1.5 倍（最大 {:.0} 倍，{} px 窗口 / {} px 内容）",
                fat,
                contexts.len(),
                worst.0,
                worst.1,
                worst.2
            );
            if fat_splittable == 0 {
                log::info!(
                    "  · 这些都是逐帧连续的移动/扩散特效，事件之间没有空档，无法拆分 Epoch 来缩小窗口"
                );
                log::info!(
                    "  · PGS 窗口是 Epoch 级的、尺寸不可变，必须覆盖整段内容的并集；要缩窗只能在素材上让特效分段留出空档"
                );
            } else {
                log::warn!(
                    "  · 其中 {} 个存在足够长的空档却未被拆分，属编码器缺陷，请反馈",
                    fat_splittable
                );
            }
        }
    }

    // 超预算 Epoch 诊断：**这是丢帧的唯一来源，必须指名道姓报出来**。
    //
    // 窗口重绘是逐 DS 的固定开销：每个 DS 都要把**全部窗口**重画一遍，
    // 代价 = 窗口总面积 / RC。判据用**包络**（`PLANE_LOAD_ENVELOPE` × 每帧
    // 平面预算）而不是标称预算：`RC = 32 Mpx/s` 是规范要求解码器**至少**
    // 达到的下限，不是硬件天花板——成熟商业软件实测把平面负载开到 194.3%
    // 仍一帧不丢、碟机正常播放。按标称预算报，等于把商业碟的日常判成"必然
    // 丢帧"，是纯粹的误报（实测 001~004HDR 报 102%、实际零丢弃）。
    //
    // 越过包络才是真的画不完。这不是编码器可以优化掉的：窗口布局已按面积最优
    // 求解，窗口是 Epoch 级不可中途改尺寸，而拆 Epoch 需要一段足够长的空档来放
    // EpochStart 的全屏擦除。真正能解开它的只有**素材**——所以这里把话说全：
    // 超了多少、是哪一段时间、以及需要多长的空档才能拆开。
    {
        let frame_budget = (PGDecoderModel::RC as f64 / fps) as i64; // 每帧可重绘像素
        let envelope = frame_budget * crate::core::epoch_encoder::PLANE_LOAD_ENVELOPE;
        let mut over: Vec<(i64, i64, i64, i64, i64)> = Vec::new(); // (入tick, 窗口, 峰值内容, 最大间隙, 需要间隙)
        for c in &contexts {
            let win_area: i64 = c.windows.iter().map(|w| w.area()).sum();
            if win_area <= envelope {
                continue;
            }
            let peak = events[c.ev_start..c.ev_end]
                .iter()
                .map(|e| e.content_boxes.iter().map(|b| b.area()).sum::<i64>())
                .max()
                .unwrap_or(0);
            let max_gap = events[c.ev_start..c.ev_end]
                .windows(2)
                .map(|p| p[1].tc_in_ticks - p[0].tc_out_ticks)
                .max()
                .unwrap_or(0);
            let win_abs: Vec<Rect> = c
                .windows
                .iter()
                .map(|w| Rect::new(w.x + c.bbox.x, w.y + c.bbox.y, w.w, w.h))
                .collect();
            let need = decode_duration_base(&win_abs, screen_area);
            over.push((
                events[c.ev_start].tc_in_ticks,
                win_area,
                peak,
                max_gap,
                need,
            ));
        }
        if !over.is_empty() {
            log::warn!(
                "{} 个 Epoch 的窗口总面积超过每帧平面预算的 {} 倍（{} px @ {:.3}fps，\
                 成熟商业软件实测最坏 194% 仍零丢帧），这些段落真的画不完，会少发几帧位图：",
                over.len(),
                crate::core::epoch_encoder::PLANE_LOAD_ENVELOPE,
                envelope,
                fps
            );
            // 按超出比例排序，最严重的先报；最多列 8 条，够定位就行
            over.sort_by_key(|o| std::cmp::Reverse(o.1));
            for &(tc, win, peak, gap, need) in over.iter().take(8) {
                log::warn!(
                    "  · {:>9.3}s  窗口 {} px = 每帧预算的 {:.0}%（单帧实际内容峰值只有 {} px）；\
                     该段最大空档 {:.1} 帧，拆开需要 {:.1} 帧",
                    tc as f64 / PGDecoderModel::FREQ as f64,
                    win,
                    100.0 * win as f64 / frame_budget as f64,
                    peak,
                    gap as f64 * fps / PGDecoderModel::FREQ as f64,
                    need as f64 * fps / PGDecoderModel::FREQ as f64,
                );
            }
            log::warn!(
                "  · 窗口必须覆盖整个 Epoch 内容的并集，且 Epoch 内尺寸不可变。\
                 要缩窗只能拆 Epoch，而拆点需要上面那么长的空档来放 EpochStart 的全屏擦除。"
            );
            log::warn!(
                "  · 换句话说：让那段特效在时间轴上留出一处空档（哪怕只有上面列出的帧数），\
                 编码器就能把窗口缩到贴合内容，那一段即可逐帧全保留。"
            );
        }
    }

    // Epoch 诊断明细：`EPOCH|事件数|时长ticks|窗口面积|单帧内容峰值|最大间隙|解码耗时|窗口`。
    if log::log_enabled!(log::Level::Debug) {
        for c in &contexts {
            let win_area: i64 = c.windows.iter().map(|w| w.area()).sum();
            let peak = events[c.ev_start..c.ev_end]
                .iter()
                .map(|e| e.content_boxes.iter().map(|b| b.area()).sum::<i64>())
                .max()
                .unwrap_or(0);
            // Epoch 内部最大时间间隙 vs 本 Epoch 布局的解码耗时：
            // 若间隙 > 耗时却仍未拆分，说明有被漏掉的拆分机会（真 bug）。
            let max_gap = events[c.ev_start..c.ev_end]
                .windows(2)
                .map(|p| p[1].tc_in_ticks - p[0].tc_out_ticks)
                .max()
                .unwrap_or(0);
            let win_abs: Vec<Rect> = c
                .windows
                .iter()
                .map(|w| Rect::new(w.x + c.bbox.x, w.y + c.bbox.y, w.w, w.h))
                .collect();
            let score = decode_duration_base(&win_abs, screen_area);
            log::debug!(
                "EPOCH|{}|{}|{}|{}|{}|{}|{}",
                c.ev_end - c.ev_start,
                events[c.ev_end - 1].tc_out_ticks - events[c.ev_start].tc_in_ticks,
                win_area,
                peak,
                max_gap,
                score,
                c.windows
                    .iter()
                    .map(|w| format!("{}x{}", w.w, w.h))
                    .collect::<Vec<_>>()
                    .join(";")
            );
        }
    }

    // 3. 计算相邻 Epoch 的 max_pts / min_dts
    let wipe_margin_secs = {
        let copy_secs =
            PGDecoderModel::copy_gp_ticks(screen_area) as f64 / PGDecoderModel::FREQ as f64;
        (copy_secs * fps + 0.5 / fps).ceil() / fps
    };
    let wipe_margin_ticks = (wipe_margin_secs * PGDecoderModel::FREQ as f64).round() as i64;

    for i in 0..contexts.len().saturating_sub(1) {
        let event_max_pts = events[contexts[i].ev_end - 1].tc_out_ticks;
        if contexts[i + 1].min_dts_ticks == i64::MIN {
            let next = &contexts[i + 1];
            let windows_abs: Vec<Rect> = next
                .windows
                .iter()
                .map(|w| Rect::new(w.x + next.bbox.x, w.y + next.bbox.y, w.w, w.h))
                .collect();
            let dd = decode_duration_base(&windows_abs, screen_area);
            contexts[i + 1].min_dts_ticks =
                event_max_pts.max(events[next.ev_start].tc_in_ticks - dd - wipe_margin_ticks);
        }
        contexts[i].max_pts_ticks =
            (event_max_pts + wipe_margin_ticks).min(contexts[i + 1].min_dts_ticks);
        contexts[i + 1].min_dts_ticks += 1;
    }
    contexts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_two_window_split_top_bottom() {
        // 上下两条字幕 → 应产出 2 个窗口
        let boxes = vec![Rect::new(500, 50, 900, 80), Rect::new(400, 900, 1100, 120)];
        let (cbox, windows) = compute_layout(&boxes, &[], Rect::new(0, 0, 1920, 1080));
        assert_eq!(windows.len(), 2);
        let total: i64 = windows.iter().map(|w| w.area()).sum();
        assert!(total < cbox.area(), "两窗口应显著小于整体包围盒");
    }

    #[test]
    fn test_two_window_split_left_right() {
        // 左右分栏（垂直分割线）：与上下分栏对称，两个方向都必须能拆
        let boxes = vec![
            Rect::new(100, 400, 300, 400),
            Rect::new(1500, 400, 300, 400),
        ];
        let (cbox, windows) = compute_layout(&boxes, &[], Rect::new(0, 0, 1920, 1080));
        assert_eq!(windows.len(), 2, "左右分栏应产出 2 个窗口");
        let total: i64 = windows.iter().map(|w| w.area()).sum();
        assert!(total < cbox.area() / 2, "两窗口面积应远小于整体包围盒");
    }

    #[test]
    fn test_split_cuts_through_straddling_box() {
        // L 形内容：竖条 + 底部横条，横条横跨竖条的所有分割线候选。
        // 旧实现（禁止跨界）在这里只能退化成单个大窗口；新实现把横条切开，
        // 两个窗口贴合 L 形，总面积必须小于并集框。
        let boxes = vec![
            Rect::new(1400, 100, 200, 600), // 右上竖条
            Rect::new(200, 700, 1400, 200), // 底部横条（横跨竖条左右两侧）
        ];
        let screen = Rect::new(0, 0, 1920, 1080);
        let ubox = Rect::union_all(&boxes).unwrap();
        let (_, windows) = compute_layout(&boxes, &[], screen);
        assert_eq!(windows.len(), 2, "跨界盒应被切开而不是退化为单窗口");
        let total: i64 = windows.iter().map(|w| w.area()).sum();
        assert!(
            total < ubox.area(),
            "切分后总面积 {} 应小于并集框 {}",
            total,
            ubox.area()
        );
    }

    #[test]
    fn test_no_split_when_content_fills_bbox() {
        // 内容填满并集框（全屏特效的常态）：任何切法都省不下面积，
        // 不应为了拆而拆——多一个窗口只会多一次对象解码。
        let boxes = vec![Rect::new(100, 300, 1700, 400)];
        let screen = Rect::new(0, 0, 1920, 1080);
        let ubox = Rect::union_all(&boxes).unwrap();
        let (_, windows) = compute_layout(&boxes, &[], screen);
        let total: i64 = windows.iter().map(|w| w.area()).sum();
        assert!(
            total >= ubox.area(),
            "实心内容不该被拆出更小的总面积（{} < {}）",
            total,
            ubox.area()
        );
    }

    #[test]
    fn test_single_window_when_overlapping() {
        let boxes = vec![Rect::new(500, 800, 900, 100), Rect::new(520, 850, 860, 100)];
        let (_, windows) = compute_layout(&boxes, &[], Rect::new(0, 0, 1920, 1080));
        // 交叠内容盒 → 单窗口（或贪婪 50/50，两者皆可接受）
        assert!(!windows.is_empty());
    }

    #[test]
    fn test_epoch_grouping_by_gap() {
        let fps = 24.0;
        let frame = 3750i64; // 90000/24
        let mk = |fin: i64, fout: i64| EventMeta {
            tc_in_ticks: fin * frame,
            tc_out_ticks: fout * frame,
            content_boxes: vec![Rect::new(500, 900, 400, 100)],
            graphic_boxes: vec![Rect::new(500, 900, 400, 100)],
        };
        // 事件 0-1 连续，事件 2 相隔 10 秒
        let events = vec![mk(0, 10), mk(10, 20), mk(260, 280)];
        let ctxs = find_epoch_contexts(&events, Rect::new(0, 0, 1920, 1080), fps);
        assert_eq!(ctxs.len(), 2);
        assert_eq!((ctxs[0].ev_start, ctxs[0].ev_end), (0, 2));
        assert_eq!((ctxs[1].ev_start, ctxs[1].ev_end), (2, 3));
        // 第一个 Epoch 的 max_pts 有限
        assert!(ctxs[0].max_pts_ticks < i64::MAX);
        // 第二个 Epoch 的解码期下界必须已设置，且不早于第一个 Epoch 的最后出点
        assert!(
            ctxs[1].min_dts_ticks >= events[1].tc_out_ticks,
            "min_dts = {}",
            ctxs[1].min_dts_ticks
        );
    }

    #[test]
    fn test_small_gap_same_epoch() {
        let frame = 3750i64;
        let mk = |fin: i64, fout: i64| EventMeta {
            tc_in_ticks: fin * frame,
            tc_out_ticks: fout * frame,
            content_boxes: vec![Rect::new(500, 900, 400, 100)],
            graphic_boxes: vec![Rect::new(500, 900, 400, 100)],
        };
        // 间隔 1 帧（41ms）< EpochStart 解码时长 → 同一 Epoch
        let events = vec![mk(0, 10), mk(11, 20)];
        let ctxs = find_epoch_contexts(&events, Rect::new(0, 0, 1920, 1080), 24.0);
        assert_eq!(ctxs.len(), 1);
    }

    /// Scenarist 的切法：Graphic 框不切开，横竖两个方向取总面积最小；分不开返回 None。
    #[test]
    fn test_scenarist_split_rule() {
        // 上方标牌 + 下方对白（两个 Graphic）：横切
        let sign = Rect::new(818, 138, 395, 465);
        let dlg = Rect::new(253, 603, 1448, 448);
        assert_eq!(scenarist_split(&[sign, dlg]), Some((sign, dlg)));
        // 左右两侧竖排：竖切
        let l = Rect::new(178, 148, 63, 545);
        let r = Rect::new(1656, 173, 123, 592);
        assert_eq!(scenarist_split(&[l, r]), Some((l, r)));
        // 同一侧多个事件的框取并集
        let (a, b) = scenarist_split(&[sign, Rect::new(900, 200, 50, 50), dlg]).unwrap();
        assert_eq!((a, b), (sign, dlg));
        // 重叠的框分不开
        assert_eq!(
            scenarist_split(&[Rect::new(0, 0, 100, 100), Rect::new(50, 50, 100, 100)]),
            None
        );
        assert_eq!(scenarist_split(&[sign]), None);
    }

    /// 截图里的情形：每帧事件的像素内容盒同时罩住标牌与对白（外加右侧一个小元素），
    /// 像素级切法只能切出覆盖两者的大窗口；按 Graphic 分组得到 Scenarist 的
    /// 395×465 + 1448×448，面积更小，必须采用。
    #[test]
    fn test_layout_follows_graphic_grouping() {
        let screen = Rect::new(0, 0, 1920, 1080);
        let sign = Rect::new(818, 138, 395, 465);
        let right = Rect::new(1358, 603, 343, 57);
        let dlg = Rect::new(253, 990, 1200, 61);
        // 像素内容盒：一个 L 形整体（标牌下沿与对白区连成一片）
        let pixel = vec![Rect::new(253, 138, 1448, 913)];
        let gboxes = vec![sign, Rect::union(right, dlg)];
        let (cbox, wins) = compute_layout(&pixel, &gboxes, screen);
        let abs: Vec<Rect> = wins
            .iter()
            .map(|w| Rect::new(w.x + cbox.x, w.y + cbox.y, w.w, w.h))
            .collect();
        let mut got = abs.clone();
        got.sort_by_key(|r| r.y);
        assert_eq!(got, vec![sign, Rect::new(253, 603, 1448, 448)], "{abs:?}");
    }
}
