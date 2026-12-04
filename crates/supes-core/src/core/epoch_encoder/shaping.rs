// SPDX-License-Identifier: GPL-3.0-or-later
//! 流编排：把事件序列排布成 EpochStart / Acquisition / 调色板更新，
//! 并按 PG 解码器模型剔除物理上无法解码的事件。
//!
//! 本文件是 [`super::EpochEncoder`] 的一部分——Rust 允许同一类型的
//! 固有 impl 分布在多个模块中；子模块可访问父模块类型的私有字段，
//! 因此拆分不需要放宽任何可见性。

use super::*;

impl<'a> EpochEncoder<'a> {
    /// 事件时长与节点序列。
    pub(super) fn get_durations(&self) -> (Vec<i64>, Vec<DSNode>) {
        let n_windows = self.windows.len();
        let mut top = self.events[0].in_frames;
        let mut delays: Vec<i64> = Vec::new();
        let mut nodes: Vec<DSNode> = Vec::new();
        for (ne, ev) in self.events.iter().enumerate() {
            let tic = ev.in_frames;
            let toc = ev.out_frames;
            let clear = tic - top;
            if clear > 0 {
                delays.push(clear);
                let prev = &self.events[ne - 1];
                let mut node =
                    DSNode::new(n_windows, prev.tc_out_ticks, prev.tc_out_str.clone(), true);
                node.cheap_palette = !self.cfg.strict;
                node.idx = -1;
                nodes.push(node);
            }
            delays.push(toc - tic);
            let mut node = DSNode::new(n_windows, ev.tc_in_ticks, ev.tc_in_str.clone(), false);
            node.cheap_palette = !self.cfg.strict;
            node.idx = ne as isize;
            nodes.push(node);
            top = toc;
        }
        (delays, nodes)
    }

    /// 寻找可行的 Acquisition 点。
    ///
    /// 返回 (valid, absolutes, margins, slots, chain_boxes)。
    #[allow(clippy::type_complexity)]
    fn find_acqs(
        &self,
        durs: &[i64],
        nodes: &mut [DSNode],
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> (
        Vec<bool>,
        Vec<bool>,
        Vec<f64>,
        Vec<(usize, usize)>,
        Vec<Vec<Option<Rect>>>,
    ) {
        let n_windows = self.windows.len();
        let windows = &self.windows_abs;
        let mut valid = vec![false; durs.len()];
        let mut absolutes = vec![false; durs.len()];
        let mut dtl = vec![0f64; durs.len()];
        let mut chain_boxes: Vec<Vec<Option<Rect>>> = Vec::with_capacity(durs.len());
        let mut min_boxes: Vec<(usize, usize)> = vec![(8, 8); n_windows]; // (h, w)

        // 每窗口待分配对象队列
        let mut queues: Vec<std::collections::VecDeque<usize>> = pgobjs
            .iter()
            .map(|objs| (0..objs.len()).collect())
            .collect();
        let mut cur_obj: Vec<Option<usize>> = vec![None; n_windows];
        let mut running_bbox: Vec<Option<Rect>> = vec![None; n_windows];
        let write_duration_ticks = DSNode::write_duration(windows);

        for node_i in 0..nodes.len() {
            let mut is_new = vec![false; n_windows];
            let mut boxes: Vec<Option<Rect>> = vec![None; n_windows];
            let mut force_acq = false;
            if !nodes[node_i].nc_refresh {
                let idx = nodes[node_i].idx as usize;
                for wid in 0..n_windows {
                    if let Some(oi) = cur_obj[wid]
                        && !pgobjs[wid][oi].is_active(idx)
                    {
                        cur_obj[wid] = None;
                    }
                    if let Some(&front) = queues[wid].front()
                        && cur_obj[wid].is_none()
                        && pgobjs[wid][front].is_active(idx)
                    {
                        cur_obj[wid] = Some(front);
                        queues[wid].pop_front();
                        force_acq = true;
                        is_new[wid] = true;
                    }
                    if let Some(oi) = cur_obj[wid] {
                        let pgo = &pgobjs[wid][oi];
                        let ob = if pgo.is_visible(idx) {
                            let ob = pgo.get_bbox_at(idx).unwrap();
                            min_boxes[wid] = (
                                min_boxes[wid].0.max(ob.h as usize),
                                min_boxes[wid].1.max(ob.w as usize),
                            );
                            running_bbox[wid] = Some(ob);
                            ob
                        } else {
                            running_bbox[wid].expect("对象既不可见也无历史包围盒")
                        };
                        boxes[wid] = Some(ob);
                    }
                }
                nodes[node_i].objects = cur_obj.clone();
            }
            nodes[node_i].new_mask = is_new;
            chain_boxes.push(boxes);
            absolutes[node_i] = force_acq;
        }

        // 分配缓冲槽尺寸
        // per-Acquisition 精确槽（对象实际 bbox，最小 8x8，不超窗口）。
        // 旧实现用 Epoch 全局最大 bbox，导致小对象 ODS 携带大透明边距：
        // 解码耗时按槽面积计算（dsnode.rs），RLE 也更大。尺寸变化的对象
        // 由 OidAllocator 分配不同 oid，满足 PGS 同 oid 尺寸不可变约束。
        for node in nodes.iter_mut() {
            if !node.nc_refresh {
                node.slots = (0..n_windows)
                    .map(|wid| {
                        node.objects[wid].map(|oi| {
                            let b = pgobjs[wid][oi].bbox;
                            let win = windows[wid];
                            (
                                (b.h as usize).max(8).min(win.h as usize),
                                (b.w as usize).max(8).min(win.w as usize),
                            )
                        })
                    })
                    .collect();
            }
        }

        // 快照各节点 (dts_end, pts) 后计算可行性与裕量
        let snap: Vec<(i64, i64)> = nodes
            .iter()
            .map(|n| (n.dts_end(windows), n.pts()))
            .collect();
        let mut prev_dt: i64 = 6;
        let mut margin_secs = prev_dt as f64 / self.fps;
        for k in 0..nodes.len() {
            if !nodes[k].nc_refresh {
                margin_secs = prev_dt as f64 / self.fps;
            }
            let (prev_dts_end, prev_pts) = if k == 0 {
                (i64::MIN / 4, i64::MIN / 4)
            } else {
                snap[k - 1]
            };
            let dts_k = nodes[k].dts(windows);
            let pts_k = nodes[k].pts();
            valid[k] = dts_k > prev_dts_end && pts_k - prev_pts > write_duration_ticks;
            dtl[k] = if valid[k] && k > 0 {
                ((dts_k - prev_dts_end) as f64 / PGDecoderModel::FREQ as f64) / margin_secs
            } else if k == 0 {
                1.0
            } else {
                -1.0
            };
            prev_dt = durs[k];
        }

        (valid, absolutes, dtl, min_boxes, chain_boxes)
    }

    /// 流编排：确定 EpochStart / Acquisition / 调色板更新的排布。
    #[allow(clippy::type_complexity)]
    pub(super) fn shape_stream(
        &self,
        durs: &[i64],
        nodes: &mut [DSNode],
        pgobjs: &mut [Vec<ProspectiveObject>],
    ) -> Result<(Vec<State>, Vec<i32>, Vec<Vec<Option<Rect>>>)> {
        let n_windows = self.windows.len();
        let (acqs, mut absolutes, margins, bslots, cboxes) = self.find_acqs(durs, nodes, pgobjs);
        let mut flags = vec![0i32; durs.len()];
        let mut states = vec![State::Normal; durs.len()];
        states[0] = State::EpochStart;
        let mut drought = 0f64;

        let thresh = tuning::QUALITY_FACTOR;
        let dthresh = tuning::DQUALITY_FACTOR;
        let refresh_rate = tuning::REFRESH_RATE.clamp(0.0, 1.0);

        let mut positions: Vec<Option<Rect>> = cboxes[0].clone();
        let mut last_acq = 0usize;
        let mut k_last = 0usize;
        for k in 1..nodes.len() {
            k_last = k;
            // 内容移动检测——本帧 bbox 是否移出链内运行区域。
            // 移动/缩放的特效逐帧变化位置，位图必须随 Acquisition 刷新，
            // 否则长调色板链中的新位置内容不被位图覆盖（特效+对白场景
            // 特效消失）。必须在下面的运行区域更新循环**之前**快照：循环会把
            // 本帧 bbox 并进 positions，之后再快照的话 `pb` 已经包含 `cb`，
            // 判定恒为 false，等于整个 moved 机制失效。
            let prev_pos = if !nodes[k].nc_refresh {
                Some(positions.clone())
            } else {
                None
            };
            if !nodes[k].nc_refresh {
                for wid in 0..n_windows {
                    // 本帧该窗口无内容 → 运行区域不变，无需判定
                    let Some(cur) = cboxes[k][wid] else { continue };
                    let cont = match positions[wid] {
                        Some(p) => Rect::union(p, cur),
                        None => cur,
                    };
                    // 判据用 `bslots`（Epoch 内逐帧 bbox 的最大值），而**不是**
                    // 对象整条链的并集 bbox。
                    //
                    // 两次尝试改用并集 bbox 都失败：它让调色板链长到上百帧，
                    // 逐像素颜色序列远超 PGS 的 255 上限被强行合并，文字笔画残缺
                    // （真实片源 20:36 处像素丢失 3.10% → 9.4%），第二次还额外
                    // 引发 524 个合规错误。即使在窗口分析器里加了颜色序列预算
                    // 门控也无效——链长由本函数的 Acquisition 排布决定，不由
                    // 分析器的对象边界决定，护栏加错了地方。
                    //
                    // 用逐帧最大框会更早触发 Acquisition、把链切短，序列因此留在
                    // 预算内。这是**画质优先**的取舍，不是笔误。
                    if cont.w as usize > bslots[wid].1 || cont.h as usize > bslots[wid].0 {
                        states[k] = State::Acquisition;
                        absolutes[k] = true;
                        nodes[k].new_mask[wid] = true;
                        drought = 0.0;
                    } else {
                        positions[wid] = Some(cont);
                    }
                }
            }
            let moved = prev_pos
                .as_ref()
                .map(|pp| {
                    (0..n_windows).any(|wid| match (cboxes[k][wid], pp[wid]) {
                        (Some(cb), Some(pb)) => {
                            cb.x < pb.x || cb.y < pb.y || cb.x2() > pb.x2() || cb.y2() > pb.y2()
                        }
                        _ => false,
                    })
                })
                .unwrap_or(false);
            // 可见范围（crop 效果）变了，同样必须刷新——裁剪只能靠 PCS 的
            // object_cropping_* 表达，靠调色板动画把边缘"变透明"只是恰好成立，
            // 帧数一多就会撑爆 255 个索引。这里把它并入 `moved`，让每一帧都成为
            // Acquisition；随后 `assembly` 会把它们改写成"只改裁剪"的轻量 DS。
            let clip_changed =
                !nodes[k].nc_refresh && nodes[k].idx >= 0 && nodes[k - 1].idx >= 0 && {
                    let cur = &self.events[nodes[k].idx as usize].event;
                    let prev = &self.events[nodes[k - 1].idx as usize].event;
                    cur.graphics.len() == prev.graphics.len()
                        && cur.graphics.iter().zip(prev.graphics.iter()).any(|(a, b)| {
                            a.fx.as_ref().and_then(|f| f.clip) != b.fx.as_ref().and_then(|f| f.clip)
                        })
                };
            if states[k] != State::Acquisition {
                let forced = absolutes[k];
                // 内容未变化（无新对象）的连续帧不应仅因时序裕量触发
                // Acquisition——否则淡入/渐变/卡拉OK等动画被逐帧编码为独立 ODS，
                // 码率与解码压力翻倍。只有新对象（new_mask）才需要尽快 Acquisition。
                // `moved`（内容位置移动）与 `clip_changed`（可见范围变化）也计入。
                let has_new_object = nodes[k].new_mask.iter().any(|&m| m);
                if (forced
                    || ((has_new_object || moved || clip_changed)
                        && acqs[k]
                        && margins[k] > (thresh - dthresh * drought).max(0.0)))
                    && !nodes[k].nc_refresh
                {
                    states[k] = State::Acquisition;
                    drought = 0.0;
                } else {
                    drought += refresh_rate;
                }
                if states[k] == State::Normal {
                    nodes[k].nc_refresh = true;
                }
            }
            if is_refresh(states[k]) {
                for zk in last_acq..k {
                    nodes[zk].pos = positions.clone();
                }
                positions = cboxes[k].clone();
                last_acq = k;
            }
        }
        for zk in last_acq..=k_last {
            nodes[zk].pos = positions.clone();
        }

        // 缓冲槽按**本链**的内容并集重新定尺寸。
        //
        // `find_acqs` 只能先用对象整个活跃期的并集 bbox——那时还不知道链在哪断。
        // 但那个框往往远大于链内实际用到的区域：扩散/移动特效的对象活跃几十帧、
        // 横跨一大片，而 89% 的链只有一帧，只需要那一帧的内容框。解码耗时按
        // **槽面积**计费，与透明与否无关，多出来的部分是纯浪费。
        //
        // 实测 chseng（59.94fps）30-36s 与 20:30-20:36 两处热点：对象 604,010 px
        // 里非透明只占 3.3~7.6%，按每帧内容框贴合后面积降到 32%，24 个超预算的
        // DS 只剩 5 个。59.94fps 每帧预算只有 266,933 px，这个差别是决定性的。
        //
        // `pos` 是链内逐帧 bbox 的并集，正是 ODS 必须覆盖的范围，一个像素都不会裁掉。
        for node in nodes.iter_mut() {
            if node.nc_refresh {
                continue;
            }
            for wid in 0..n_windows {
                if node.objects.get(wid).copied().flatten().is_none() {
                    continue;
                }
                let Some(b) = node.pos.get(wid).copied().flatten() else {
                    continue;
                };
                let win = self.windows_abs[wid];
                node.slots[wid] = Some((
                    (b.h as usize).max(8).min(win.h as usize),
                    (b.w as usize).max(8).min(win.w as usize),
                ));
            }
        }

        self.filter_events(nodes, &mut states, &mut flags, pgobjs)?;
        self.verify_palette_usage(nodes, &mut states, &mut flags);
        Ok((states, flags, cboxes))
    }

    /// 事件过滤：按解码器模型验证时序，丢弃物理上不可解码的事件。
    ///
    /// 回溯校验每个 Acquisition 的解码窗口，丢弃与之冲突的调色板更新；
    /// 与 EpochStart 冲突时执行"Epoch Start 压缩"（丢弃之前所有事件）。
    fn filter_events(
        &self,
        nodes: &mut [DSNode],
        states: &mut [State],
        flags: &mut [i32],
        pgobjs: &mut [Vec<ProspectiveObject>],
    ) -> Result<()> {
        let windows = self.windows_abs.clone();
        let n_events = self.events.len();
        let mut last_dts = nodes[nodes.len() - 1].dts(&windows) + PGDecoderModel::FREQ;

        let mut k = states.len();
        while k > 1 {
            k -= 1;
            if flags[k] < 0 {
                continue;
            }
            if states[k] == State::Normal {
                last_dts = nodes[k].dts(&windows);
                continue;
            }

            // 双窗口：检查对象在下一 Acquisition 前是否真正可见
            if self.windows.len() == 2 && !nodes[k].objects.is_empty() {
                let mut zk = k + 1;
                while zk < states.len() && states[zk] == State::Normal {
                    zk += 1;
                }
                let upper_bound = if zk == states.len() {
                    (nodes.last().unwrap().idx + 1) as usize
                } else {
                    nodes[zk].idx as usize
                };
                let ev_flags = Self::event_flags(nodes, flags, n_events);
                let k_idx = nodes[k].idx as usize;
                let dec_objs: Vec<Option<usize>> = nodes[k]
                    .objects
                    .iter()
                    .enumerate()
                    .map(|(wid, o)| {
                        let pgo = o.map(|oi| &pgobjs[wid][oi]);
                        if Self::object_is_relevant(pgo, &ev_flags, k_idx, upper_bound) {
                            *o
                        } else {
                            None
                        }
                    })
                    .collect();
                let diff =
                    nodes[k].objects.iter().flatten().count() - dec_objs.iter().flatten().count();
                if diff == 1 {
                    let old_objects = nodes[k].objects.clone();
                    nodes[k].objects = dec_objs.clone();
                    let real_dts_end = nodes[k].dts_end(&windows);
                    let real_margin = last_dts - real_dts_end;
                    if real_margin < 0 {
                        // 强制编码空对象，避免 DTS 冲突
                        log::debug!(
                            "在 {} 的 Acquisition 中保留空对象（DTS 冲突规避）",
                            nodes[k].tc_str
                        );
                        nodes[k].objects = old_objects;
                        let discarded_wid = dec_objs.iter().position(|o| o.is_none()).unwrap();
                        if let Some(oi) = nodes[k].objects[discarded_wid] {
                            let pgo = &mut pgobjs[discarded_wid][oi];
                            let mi = k_idx - pgo.f;
                            pgo.mask[mi] = true;
                        }
                    }
                }
            }

            // **不因解码时序丢弃事件**（严格与宽松模式一致）。
            //
            // 这里曾有一套回溯丢弃：按 PG 解码器模型（RD=16M px/s、RC=32M px/s）
            // 判"来不及解码"就替碟机把事件丢掉。拿商业级正确样本逐段核对后确认
            // 那不是规范要求——该样本 6396 个相邻 DS 里有 985 处解码期重叠、
            // 1098 处间隔只有 3753 tick，却完全合规、可 MUX，而且一帧不丢。
            // PG 解码器的对象缓冲与图形平面是两级流水，解码第 n 个 DS 与显示
            // 第 n-1 个本就并行，重叠由解码器余量吸收；丢帧却是不可逆的内容损失
            // （按旧判据 001HDR 丢 3932 帧、最长连续 118 帧，整段消失近 5 秒）。
            //
            // 真正的解码顺序约束由写出前的 `enforce_decode_order` 负责：它优先
            // 前压上一个 DS 的 DTS（零滞后），只在解码工作量真超预算时才丢 DS。
            //
            // 此处仍会丢的硬限：调色板槽耗尽（`verify_palette_usage`）、
            // 对象缓冲溢出（`check_object_buffer` 预检）。那些是真解码错误。
            last_dts = nodes[k].dts(&windows);
        }

        let es_count = states
            .iter()
            .filter(|s| matches!(s, State::EpochStart))
            .count();
        anyhow::ensure!(es_count == 1, "Epoch 内必须恰好一个 EpochStart");
        Ok(())
    }

    /// 调色板占用验证。
    /// 调色板占用预检：模拟解码器的 8 个调色板槽，提前剔除拿不到槽的事件。
    ///
    /// 丢弃事件时必须与 `filter_events` 保持一致——同时把状态降为 `Normal`。
    /// 否则若被丢弃的是某条链的链首，`convert` 会推进到一个 `Normal` 且
    /// `flags >= 0` 的节点上，触发"链首必须是 Acquisition/EpochStart"断言。
    fn verify_palette_usage(&self, nodes: &mut [DSNode], states: &mut [State], flags: &mut [i32]) {
        let windows = &self.windows_abs;
        let mut pm = PaletteManager::new();
        for (k, node) in nodes.iter_mut().enumerate() {
            if flags[k] < 0 {
                continue;
            }
            let dts = node.dts(windows);
            let ok = match pm.get_palette(dts) {
                Some(pid) => pm.lock_palette(pid, node.pts(), dts),
                None => false,
            };
            if !ok {
                log::error!("无法在 {} 获取解码器调色板，丢弃该事件", node.tc_str);
                flags[k] = -1;
                states[k] = State::Normal;
            }
        }
    }

    /// 对象扩展可见期。
    pub(super) fn set_pgobjects_extended_visibilities(
        &self,
        nodes: &[DSNode],
        pgobjs: &mut [Vec<ProspectiveObject>],
    ) {
        let n_windows = self.windows.len();
        let mut running: Vec<Vec<usize>> = vec![Vec::new(); n_windows];
        let mut nk = 0usize;
        for node in nodes {
            if node.objects.is_empty() {
                continue;
            }
            nk = node.idx as usize;
            let mut wipe = vec![false; n_windows];
            for (wid, obj) in node.objects.iter().enumerate() {
                let visible = obj
                    .map(|oi| pgobjs[wid][oi].is_visible(nk))
                    .unwrap_or(false);
                if !visible {
                    wipe[wid] = true;
                }
            }
            for wid in 0..n_windows {
                if wipe[wid] {
                    for &oi in &running[wid] {
                        pgobjs[wid][oi].set_extended_visibility_limit(nk);
                    }
                    running[wid].clear();
                }
            }
            for (wid, obj) in node.objects.iter().enumerate() {
                if let Some(oi) = obj
                    && running[wid].last() != Some(oi)
                {
                    running[wid].push(*oi);
                }
            }
        }
        for wid in 0..n_windows {
            for &oi in &running[wid] {
                pgobjs[wid][oi].set_extended_visibility_limit(nk + 1);
            }
        }
    }

    /// 节点卷动到事件索引。
    #[allow(clippy::type_complexity)]
    pub(super) fn roll_nodes(
        &self,
        nodes: &mut [DSNode],
        durs: &[i64],
        flags: &mut [i32],
        states: &mut [State],
    ) -> (Vec<State>, Vec<(i64, i64)>, Vec<DSNode>, Vec<i32>) {
        let mut k = 0usize;
        let mut r_nodes = Vec::new();
        let mut r_durs = Vec::new();
        let mut r_states = Vec::new();
        let mut r_flags = Vec::new();
        for _ne in 0..self.events.len() {
            let parent = if nodes[k].objects.is_empty() {
                Some(k)
            } else {
                None
            };
            let valid_parent = parent.is_some() && flags[k] == 0;
            let parent_node = parent.map(|pk| Box::new(nodes[pk].clone()));
            if parent.is_some() {
                k += 1;
            }
            let mut node = nodes[k].clone();
            node.parent = parent_node;
            r_durs.push((durs[k], if valid_parent { durs[k - 1] } else { 0 }));
            r_nodes.push(node);
            r_flags.push(flags[k]);
            r_states.push(states[k]);
            k += 1;
        }
        assert_eq!(k, nodes.len());
        (r_states, r_durs, r_nodes, r_flags)
    }
}
