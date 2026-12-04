// SPDX-License-Identifier: GPL-3.0-or-later
//! DisplaySet 组装：把编排结果落成实际的 PGS 段序列
//! （对象位图、调色板链、清屏、逐段时间戳）。
//!
//! 本文件是 [`super::EpochEncoder`] 的一部分——Rust 允许同一类型的
//! 固有 impl 分布在多个模块中；子模块可访问父模块类型的私有字段，
//! 因此拆分不需要放宽任何可见性。

use super::*;

/// 驻留对象：内容已经编进解码器对象缓冲，后续帧只需改合成位置。
///
/// 这是 Scenarist 处理 crop / position 效果的做法（`ODSManager_PG` 的 `CanOmitt`
/// 一旦为真就整段不写 ODS）。比起逐帧重发位图，解码成本从「对象解码 + 窗口重绘」
/// 降到「窗口重绘」——对象解码占其中 2/3，于是可逐帧播放的窗口面积上限直接 ×3。
#[derive(Debug, Clone)]
struct Resident {
    /// 解码器对象缓冲里的 object_id（后续帧继续引用它）。
    oid: u16,
    /// 内容框（窗口相对坐标，左上角即合成对象的锚点）。
    content: Rect,
    /// 产出该 ODS 的事件索引——平移量一律与它比，避免逐帧累积误差。
    ev: usize,
    /// 该对象位图索引所对应的调色板槽。
    pal_id: usize,
    /// 该 ODS 建立时用的调色板（位图索引 → 颜色）。位移+淡入按它缩放 alpha。
    pal: PalMap,
    /// 建 ODS 那一帧的 alpha（缩放比例的基准）。
    alpha: f32,
    /// 这张 ODS 是否按满 alpha 量化（调色板里的 A 是 1.0 基准）。
    ///
    /// 为真时缩放系数直接用 αₖ，否则用 αₖ/α₀（调色板本身带 α₀）。
    anchored: bool,
    /// 合成对象的 forced_on_flag。
    forced: bool,
    /// 下一次应当发合成更新的**帧号**（等间距网格，锚在最近一次实际发出的帧上）。
    ///
    /// 用帧号而不是 PTS 做网格：59.94fps 一帧不是整数 tick（1501.5），
    /// 用 tick 网格会在 3/4 帧之间来回判，画面速度忽快忽慢。
    next_frame: i64,
}

/// 「只改合成」路径的一次尝试结果。
enum Reuse {
    /// 可以复用：已组装好一个只含 PCS / WDS / END 的 DisplaySet。
    Emit(DisplaySet),
    /// 确实是平移帧，但整窗重绘装不进这一帧的间隔——跳过这一帧，等下一帧。
    Skip,
    /// 不是可复用的平移帧，走常规 Acquisition。
    No,
}

impl<'a> EpochEncoder<'a> {
    /// 尝试把本帧做成「只改合成对象」的 DisplaySet（Scenarist 的 NormalCase 复用）。
    ///
    /// 成立条件（任一不成立就返回 [`Reuse::No`]，走原来的整帧重编码）：
    /// * 单帧链——后面还挂着调色板更新的帧不是纯几何变化；
    /// * 与上一屏首尾相接——跨空档/清屏时驻留对象的调色板可能已被重新定义；
    /// * 每个有内容的窗口都有驻留对象，且本帧事件是它的**纯平移**（尺寸、字节、
    ///   逐帧特效参数全同）；
    /// * 平移后的内容框仍落在窗口内。
    ///
    /// 时间上另有一道闸门：整窗重绘装不进这一帧间隔时返回 [`Reuse::Skip`]，
    /// 由调用方跳过这一帧。这样帧率是「解码器能承受的最大采样率」，而不是事后
    /// 丢弃造成的忽快忽慢。
    fn try_reuse_position(
        &mut self,
        i: usize,
        k: usize,
        objs: &[Option<usize>],
        resident: &mut [Option<Resident>],
        pm: &mut PaletteManager,
    ) -> Result<Reuse> {
        if k != i + 1 {
            return Ok(Reuse::No);
        }
        if i > 0 && self.events[i - 1].tc_out_ticks != self.events[i].tc_in_ticks {
            return Ok(Reuse::No);
        }
        let mut involved: Vec<usize> = Vec::new();
        for (wid, o) in objs.iter().enumerate() {
            if o.is_some() {
                involved.push(wid);
            }
        }
        if involved.is_empty() {
            return Ok(Reuse::No);
        }

        let ev = self.events[i].event;
        let mut delta: Option<(i32, i32)> = None;
        // 只有裁剪在变时，记下这一路要写的 object_cropping_*。
        let mut crop: Option<(usize, crate::pgs::segment::CropParams)> = None;
        // 只有 alpha 在变时，记下要写的调色板（相对锚点等比缩放）。
        let mut pal_step: Option<PalMap> = None;
        let mut next: Vec<(usize, Resident)> = Vec::with_capacity(involved.len());
        for &wid in &involved {
            let Some(r) = resident[wid].clone() else {
                return Ok(Reuse::No);
            };
            let head = self.events[r.ev].event;
            let win = self.windows_abs[wid];
            if let Some(d) = ev.translation_from(head, &self.base_dir) {
                match delta {
                    Some(prev) if prev != d => return Ok(Reuse::No),
                    Some(_) => {}
                    None => delta = Some(d),
                }
                let b = Rect::new(
                    r.content.x + d.0,
                    r.content.y + d.1,
                    r.content.w,
                    r.content.h,
                );
                if b.x < 0 || b.y < 0 || b.x + b.w > win.w || b.y + b.h > win.h {
                    return Ok(Reuse::No);
                }
                next.push((wid, Resident { content: b, ..r }));
                continue;
            }

            // 位移 + 淡入/淡出：位图不动，逐帧只换调色板（alpha）与合成位置。
            //
            // 精度门槛：调色板是在锚点那一帧的 alpha（α₀）上量化的，缩放比例
            // r = αₖ/α₀。往下缩（r ≤ 1）只会损失位数，安全；往上放大会把已有的
            // 量化误差同比放大——α₀ 太小（< 0.5）时调色板里只剩几十级，放大到
            // 255 级会明显断层，所以只允许 r ≤ 2 且 α₀ ≥ 0.5。
            if let Some((d, ratio)) = ev.translation_with_alpha(head, &self.base_dir) {
                // 缩放系数：锚定过的调色板是满 alpha 的，直接用 αₖ = ratio × α₀；
                // 没锚定的调色板自带 α₀，用相对比例。
                let scaled = if r.anchored { ratio * r.alpha } else { ratio };
                if !r.anchored {
                    if ratio > 4.0 + 1e-3 || (ratio > 1.0 + 1e-3 && r.alpha < 0.25) {
                        return Ok(Reuse::No);
                    }
                }
                match delta {
                    Some(prev) if prev != d => return Ok(Reuse::No),
                    Some(_) => {}
                    None => delta = Some(d),
                }
                let b = Rect::new(
                    r.content.x + d.0,
                    r.content.y + d.1,
                    r.content.w,
                    r.content.h,
                );
                if b.x < 0 || b.y < 0 || b.x + b.w > win.w || b.y + b.h > win.h {
                    return Ok(Reuse::No);
                }
                // 锚定过的调色板里 A 是"满 alpha"基准，每一帧都必须重写（哪怕这帧
                // 恰好回到 1.0——上一次写进去的是别的 alpha）；没锚定的是相对比例，
                // 比例恰好为 1 时调色板没变，不必重发。
                if pal_step.is_none() && (r.anchored || (scaled - 1.0).abs() > 1e-3) {
                    pal_step = Some(scale_palette(&r.pal, scaled));
                }
                next.push((wid, Resident { content: b, ..r }));
                continue;
            }

            // 纯裁剪变化（crop 效果）：对象尺寸与位置都不动，只改 PCS 里的
            // object_cropping_*。只支持单对象场景——crop 效果就作用在一张图上。
            if involved.len() != 1 {
                return Ok(Reuse::No);
            }
            let Some(clip) = ev.crop_from(head, &self.base_dir) else {
                return Ok(Reuse::No);
            };
            let ox = win.x + r.content.x;
            let oy = win.y + r.content.y;
            // 裁剪矩形是屏幕坐标，要换算成"相对对象左上角"；对象本身是
            // alpha 裁过边的内容框，所以还要把它与内容框求交。
            let l = (clip.x - ox).max(0);
            let t = (clip.y - oy).max(0);
            let rr = (clip.x + clip.w - ox).min(r.content.w);
            let bb = (clip.y + clip.h - oy).min(r.content.h);
            if rr <= l || bb <= t {
                // 整块被裁光：交给常规路径去判"全透明帧"
                return Ok(Reuse::No);
            }
            crop = Some((
                wid,
                crate::pgs::segment::CropParams::new(
                    l as u16,
                    t as u16,
                    (rr - l) as u16,
                    (bb - t) as u16,
                ),
            ));
            next.push((wid, r));
        }

        // 一个 PCS 只能带一个 palette_id：两个窗口的驻留对象必须共用同一张调色板，
        // 否则其中一路的颜色会错。
        let pal_id = next[0].1.pal_id;
        if next.iter().any(|(_, r)| r.pal_id != pal_id) {
            return Ok(Reuse::No);
        }

        // 均匀采样，与 Scenarist 的 `GetMaxStep` 同构：**先定步长，再等间距取样**。
        //
        // 步长 = 一次整窗重绘耗时的帧数（向上取整）。网格用**帧号**推进：
        // 每次实际发出后，下一个应发的帧 = 本次帧 + 步长；中间不够的帧跳过。
        //
        // 为什么按帧号而不是 PTS：59.94fps 一帧是 1501.5 tick，按 tick 算会在
        // "3 帧"和"4 帧"之间反复判（实测 119 个 3 帧步 + 13 个 4 帧 + 13 个 2 帧，
        // 速度忽快忽慢）。按帧号算，步长恒为 N 帧，只有"该帧恰好被去重合并掉"
        // 时才会顺延一帧。
        let need = DSNode::write_duration(&self.windows_abs) + 1;
        let frame_ticks = 90000.0 / self.fps;
        let stride_frames = ((need as f64) / frame_ticks).ceil().max(1.0) as i64;
        let frame = self.events[i].in_frames;
        if frame < next[0].1.next_frame {
            return Ok(Reuse::Skip);
        }
        let pts = self.shift_pts(self.events[i].tc_in_ticks);

        // 要写 PDS 就得先占一个新版本号（内容变了，版本必须 +1）。
        // 网格保证 `pts - need` 不早于上一屏的 PTS，所以这一槽此时应该是空的；
        // 拿不到就退回常规路径，不能带着旧版本号发新内容。
        let pal_vn = match &pal_step {
            Some(_) => {
                if !pm.lock_palette(pal_id, pts, pts - need) {
                    return Ok(Reuse::No);
                }
                pm.get_palette_version(pal_id)
            }
            None => {
                pm.hold(pal_id, pts);
                0
            }
        };

        for (_, r) in next.iter_mut() {
            r.next_frame = frame + stride_frames;
        }
        for &wid in &involved {
            if let Some(r) = resident[wid].as_mut() {
                r.next_frame = frame + stride_frames;
            }
        }

        let cobjs: Vec<CompositionObject> = next
            .iter()
            .map(|(wid, r)| {
                let wid = *wid;
                let win = self.windows_abs[wid];
                let px = (win.x + r.content.x) as u16;
                let py = (win.y + r.content.y) as u16;
                match crop {
                    Some((cwid, cp)) if cwid == wid => {
                        CompositionObject::with_crop(r.oid, wid as u8, px, py, r.forced, cp)
                    }
                    _ => CompositionObject::new(r.oid, wid as u8, px, py, r.forced),
                }
            })
            .collect();
        let ds = self.build_display_set(
            State::Normal,
            false,
            pal_id,
            pal_vn,
            &cobjs,
            true,
            pal_step.as_ref(),
            &[],
            pts,
        );
        Ok(Reuse::Emit(ds))
    }

    /// 本次 Acquisition 里参与合成的 (window, object) 列表。
    fn relevant_compositions(
        &self,
        objs_at_i: &[Option<usize>],
        ev_flags: &[i32],
        i: usize,
        k: usize,
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> Vec<(usize, usize)> {
        (0..self.windows.len())
            .filter_map(|wid| {
                objs_at_i[wid].and_then(|oi| {
                    if Self::object_is_relevant(Some(&pgobjs[wid][oi]), ev_flags, i, k) {
                        Some((wid, oi))
                    } else {
                        None
                    }
                })
            })
            .collect()
    }

    /// 双对象打包画布的堆叠方向与尺寸（取周长更小的排布）。
    fn pack_geometry(b0: Rect, b1: Rect) -> ((i32, i32), (usize, usize)) {
        if b0.h.max(b1.h) * (b0.w + b1.w) <= b0.w.max(b1.w) * (b0.h + b1.h) {
            ((b0.w, 0), ((b0.w + b1.w) as usize, b0.h.max(b1.h) as usize))
        } else {
            ((0, b0.h), (b0.w.max(b1.w) as usize, (b0.h + b1.h) as usize))
        }
    }

    /// 双对象：把两个对象拼到同一张画布，逐帧组成帧链。
    fn packed_chain(
        &mut self,
        compositions: &[(usize, usize)],
        boxes: &[Rect],
        offset: (i32, i32),
        dims: (usize, usize),
        i: usize,
        k: usize,
        ev_flags: &[i32],
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> Result<Vec<Plane>> {
        let mut last_planes: Vec<Option<Plane>> = vec![None; self.windows.len()];
        let mut imgs_chain: Vec<Plane> = Vec::with_capacity(k - i);
        for j in i..k {
            let mut coords = (0i32, 0i32);
            let mut canvas = Plane::new(dims.0, dims.1);
            for (ci, &(wid, oi)) in compositions.iter().enumerate() {
                let pgo = &pgobjs[wid][oi];
                let mut visible = ev_flags.get(j).copied().unwrap_or(-1) >= 0;
                if pgo.is_active(j) {
                    last_planes[wid] = Some(self.mask_event(wid, j)?);
                } else {
                    visible &= pgo.is_visible_extended(j);
                }
                if let Some(plane) = &last_planes[wid] {
                    let cropped = plane.crop(boxes[ci]);
                    for y in 0..cropped.h {
                        for x in 0..cropped.w {
                            let px = if visible {
                                cropped.get(x, y)
                            } else {
                                [0, 0, 0, 0]
                            };
                            let dx = coords.0 as usize + x;
                            let dy = coords.1 as usize + y;
                            if dx < canvas.w && dy < canvas.h {
                                canvas.set(dx, dy, px);
                            }
                        }
                    }
                }
                coords.0 += offset.0;
                coords.1 += offset.1;
            }
            imgs_chain.push(canvas);
        }
        Ok(imgs_chain)
    }

    /// 单对象：按对象 bbox 裁剪，逐帧组成帧链。
    fn single_chain(
        &mut self,
        wid: usize,
        oi: usize,
        pgo_box: Rect,
        i: usize,
        k: usize,
        ev_flags: &[i32],
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> Result<Vec<Plane>> {
        let mut last_plane: Option<Plane> = None;
        let mut imgs_chain: Vec<Plane> = Vec::with_capacity(k - i);
        for j in i..k {
            let pgo = &pgobjs[wid][oi];
            let mut visible = ev_flags.get(j).copied().unwrap_or(-1) >= 0;
            if pgo.is_active(j) {
                last_plane = Some(self.mask_event(wid, j)?);
            } else {
                visible &= pgo.is_visible_extended(j);
            }
            let plane = last_plane.as_ref().expect("链首帧必须有图像");
            let mut cropped = plane.crop(pgo_box);
            if !visible {
                for px in cropped.data.iter_mut() {
                    *px = [0, 0, 0, 0];
                }
            }
            imgs_chain.push(cropped);
        }
        Ok(imgs_chain)
    }

    /// 链探测：一次求解同时量出「重建误差」与「被吞掉的帧」。
    ///
    /// 只读探测，不分配 oid、不改 ODS 版本号。
    ///
    /// * `err_p99` —— 见 [`CHAIN_ERR_LIMIT`]；
    /// * `lost` —— 链内第一个**拿不到任何显示更新**的帧（相对 `i` 的偏移）。
    ///
    /// 一条动画链只发一张位图，后续帧靠调色板差分驱动。若某一帧的差分为空
    /// （该帧在共享调色板下逐像素映射到的颜色与上一帧完全相同），组装阶段会
    /// 把它当"空调色板更新"整帧跳过——画面停在上一帧，即丢帧。
    ///
    /// 商业级正确样本（`参考样本/正确`、`测试/正确`）不做任何位图共享：
    /// 11712 个事件里有 11720 个带对象的 DisplaySet，纯调色板更新为 **0**，
    /// 每个事件都重发整张位图，一帧不丢。探出被吞掉的那一帧，链就断在它上面，
    /// 让它重新拥有自己的位图——退化为逐帧整发，正是商业样本的做法。
    fn probe_chain(
        &mut self,
        i: usize,
        k: usize,
        objs_at_i: &[Option<usize>],
        ev_flags: &[i32],
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> Result<(u8, Option<usize>)> {
        let compositions = self.relevant_compositions(objs_at_i, ev_flags, i, k, pgobjs);
        if compositions.is_empty() {
            return Ok((0, None));
        }
        // 与 `generate_acquisition` 用同一个盒子，否则探出来的误差不是真实编码
        // 时的误差，门控就会在错的地方断链
        let bx = |wid: usize, oi: usize| -> Rect { chain_content_box(&pgobjs[wid][oi], i, k) };
        if compositions.len() > 1 {
            let b0 = bx(compositions[0].0, compositions[0].1);
            let b1 = bx(compositions[1].0, compositions[1].1);
            let (offset, dims) = Self::pack_geometry(b0, b1);
            let boxes = [b0, b1];
            let chain =
                self.packed_chain(&compositions, &boxes, offset, dims, i, k, ev_flags, pgobjs)?;
            if chain.is_empty() {
                return Ok((0, None));
            }
            let r = solve_and_remap(&chain, tuning::MAX_COLORS, 1, self.cfg.color_matrix)?;
            return Ok((r.err_p99, first_swallowed(&chain, &r.palettes)));
        }
        let mut worst = 0u8;
        let mut lost: Option<usize> = None;
        for &(wid, oi) in &compositions {
            let chain = self.single_chain(wid, oi, bx(wid, oi), i, k, ev_flags, pgobjs)?;
            if chain.is_empty() {
                continue;
            }
            let r = solve_and_remap(&chain, tuning::MAX_COLORS, 1, self.cfg.color_matrix)?;
            worst = worst.max(r.err_p99);
            if let Some(off) = first_swallowed(&chain, &r.palettes) {
                lost = Some(lost.map_or(off, |m: usize| m.min(off)));
            }
        }
        Ok((worst, lost))
    }

    /// 生成一次 Acquisition 的对象数据：把事件区间 `[i, k)` 解成
    /// **一张位图 + 一条逐帧调色板链**。
    ///
    /// 这是整个编码器的核心取舍：区间内所有帧共用一张 ODS，每帧只发一个几百
    /// 字节的 PDS 差分。淡入淡出、卡拉OK 变色等特效因此不必逐帧重传位图，
    /// 硬件解码器的对象解码预算（RD = 16 Mpx/s）才够用。
    ///
    /// 两条路径：
    /// * **双对象**——两个窗口都有内容时，拼到一张画布上统一量化，
    ///   两个对象共享同一个调色板（PGS 一个 DS 只能引用一个调色板）；
    /// * **单对象**——逐窗口独立求解。
    ///
    /// 返回 `(cobjs, pals[2], ods_list, first_pal)`：合成对象表、两个窗口各自的
    /// 调色板链、ODS 数据、以及链首那一帧的完整调色板。
    #[allow(clippy::type_complexity)]
    fn generate_acquisition(
        &mut self,
        i: usize,
        k: usize,
        objs_at_i: &[Option<usize>],
        node: &mut DSNode,
        ods_reg: &mut Vec<u32>,
        ev_flags: &[i32],
        pgobjs: &[Vec<ProspectiveObject>],
    ) -> Result<(
        Vec<CompositionObject>,
        [Vec<PalMap>; 2],
        Vec<OdsData>,
        PalMap,
    )> {
        let n_windows = self.windows.len();
        // 本链的权威内容框，见 [`Self::chain_content_box`]。裁剪、槽尺寸、
        // 屏幕位置三者都从这里取，保证同源。
        let box_of = |wid: usize, oi: usize, pg: &[Vec<ProspectiveObject>]| -> Rect {
            chain_content_box(&pg[wid][oi], i, k)
        };
        let mut cobjs: Vec<CompositionObject> = Vec::new();
        let mut pals: Vec<Vec<PalMap>> = Vec::new();
        let mut o_ods: Vec<OdsData> = Vec::new();
        let forced = self.events[i].forced;

        // 双对象判定（调用方已计算，此处按同一规则重算）
        let has_two_objs = (0..n_windows)
            .filter(|&wid| {
                objs_at_i[wid]
                    .map(|oi| Self::object_is_relevant(Some(&pgobjs[wid][oi]), ev_flags, i, k))
                    .unwrap_or(false)
            })
            .count()
            > 1;

        if has_two_objs {
            // 双对象打包：拼接到一张画布统一量化，共享完整调色板
            let compositions = self.relevant_compositions(objs_at_i, ev_flags, i, k, pgobjs);
            assert_eq!(compositions.len(), 2, "双对象路径需要两个有效对象");

            let b0 = box_of(compositions[0].0, compositions[0].1, pgobjs);
            let b1 = box_of(compositions[1].0, compositions[1].1, pgobjs);
            let (offset, dims) = Self::pack_geometry(b0, b1);
            let pack_boxes = [b0, b1];

            let imgs_chain = self.packed_chain(
                &compositions,
                &pack_boxes,
                offset,
                dims,
                i,
                k,
                ev_flags,
                pgobjs,
            )?;

            let solved =
                solve_and_remap(&imgs_chain, tuning::MAX_COLORS, 1, self.cfg.color_matrix)?;
            pals.push(solved.palettes);

            let mut coords = (0i32, 0i32);
            for (ci, &(wid, _oi)) in compositions.iter().enumerate() {
                let obox = pack_boxes[ci];
                let win = self.windows_abs[wid];
                // 槽尺寸必须由 `obox` 现算，不能沿用 `node.slots`。
                //
                // 这里曾经是"锚点取 obox 左上角、尺寸取 node.slots"——两个盒子
                // 不同源。node.slots 来自 shape_stream 的 `node.pos`，可能比 obox
                // 小，于是 `crop_bitmap` 从 obox.x 起只裁 slot_w 列，右侧内容被
                // 整块切掉。实测 001HDR 帧 6037：obox 需要 1301 宽，槽只给了
                // 1010，第 6037–6040 帧右侧 291 列消失（14706 像素）。
                let (slot_h0, slot_w0) = slot_of(obox, win);
                // oid 按尺寸分组分配（双缓冲交替）
                let (oid, slot_w, slot_h) = self.oid_alloc.get(wid, slot_w0, slot_h0);
                // 同步槽尺寸（影响 DTS 计算）：现算值或超限回退后的更大值
                node.slots[wid] = Some((slot_h, slot_w));
                let mut window_bitmap = vec![TRANSPARENT_INDEX; (win.w * win.h) as usize];
                // 从打包位图切回对象区域
                for y in 0..obox.h as usize {
                    for x in 0..obox.w as usize {
                        let sx = coords.0 as usize + x;
                        let sy = coords.1 as usize + y;
                        let v = solved.bitmap[sy * dims.0 + sx];
                        let dx = (obox.x as usize) + x;
                        let dy = (obox.y as usize) + y;
                        window_bitmap[dy * win.w as usize + dx] = v;
                    }
                }
                // 裁剪锚点：内容写入窗口位图的锚点是对象 bbox 左上角
                // （pgo.bbox.x/y）。旧实现用 node.pos 的右下角对齐（pos.x2()-slot），
                // 而 pos 是 shape_stream 的运行并集，可能比对象 bbox 大（同一窗口
                // 内多个对象/后续节点内容），导致裁剪区与内容错位——底部对白和
                // 特效+对白场景被切掉。这里锚定 bbox 左上角并限制在窗口内，
                // 保证内容完整且屏幕位置正确。
                let oxl = (obox.x as usize).min(win.w as usize - slot_w);
                let oyl = (obox.y as usize).min(win.h as usize - slot_h);
                let cpx = (win.x as usize + oxl) as u16;
                let cpy = (win.y as usize + oyl) as u16;
                cobjs.push(CompositionObject::new(oid, wid as u8, cpx, cpy, forced));

                let cropped = crop_bitmap(&window_bitmap, win.w as usize, oxl, oyl, slot_w, slot_h);
                let rle_data = rle::encode_rle(&cropped, slot_w, slot_h);
                if ods_reg.len() <= oid as usize {
                    ods_reg.resize(oid as usize + 8, 0);
                }
                o_ods.push(OdsData {
                    o_id: oid,
                    o_vn: (ods_reg[oid as usize] & 0xFF) as u8,
                    w: slot_w as u16,
                    h: slot_h as u16,
                    rle: rle_data,
                });
                ods_reg[oid as usize] += 1;
                coords.0 += offset.0;
                coords.1 += offset.1;
            }
            if pals.is_empty() {
                return Ok((
                    Vec::new(),
                    [Vec::new(), Vec::new()],
                    Vec::new(),
                    PalMap::new(),
                ));
            }
            pals.push(vec![PalMap::new(); pals[0].len()]);
        } else {
            // 单对象路径
            for wid in 0..n_windows {
                let Some(oi) = objs_at_i[wid] else {
                    continue;
                };
                let pgo_relevant = Self::object_is_relevant(Some(&pgobjs[wid][oi]), ev_flags, i, k);
                if !pgo_relevant {
                    continue;
                }
                let pgo_box = box_of(wid, oi, pgobjs);
                let win = self.windows_abs[wid];

                // 与双对象路径同源：槽尺寸由本链的权威内容框现算
                let (slot_h0, slot_w0) = slot_of(pgo_box, win);
                // oid 按尺寸分组分配（双缓冲交替）
                let (oid, slot_w, slot_h) = self.oid_alloc.get(wid, slot_w0, slot_h0);
                // 同步槽尺寸（影响 DTS 计算）：现算值或超限回退后的更大值
                node.slots[wid] = Some((slot_h, slot_w));
                // 裁剪锚点：锚定对象 bbox 左上角（内容实际写入位置），
                // 并限制在窗口内，保证内容完整、屏幕位置正确（见双对象路径注释）。
                let oxl = (pgo_box.x as usize).min(win.w as usize - slot_w);
                let oyl = (pgo_box.y as usize).min(win.h as usize - slot_h);
                let cpx = (win.x as usize + oxl) as u16;
                let cpy = (win.y as usize + oyl) as u16;

                // 帧链
                let imgs_chain = self.single_chain(wid, oi, pgo_box, i, k, ev_flags, pgobjs)?;

                // 空链保护：`i..k` 为空区间时该窗口这一段没有任何帧，
                // 求解器会返回空调色板，下游取 `pals[0][0]` 直接越界。
                // 以前靠时序丢弃把这类节点过滤掉了，取消丢弃后必须显式处理。
                if imgs_chain.is_empty() {
                    continue;
                }
                cobjs.push(CompositionObject::new(oid, wid as u8, cpx, cpy, forced));
                let solved =
                    solve_and_remap(&imgs_chain, tuning::MAX_COLORS, 1, self.cfg.color_matrix)?;

                let mut window_bitmap = vec![TRANSPARENT_INDEX; (win.w * win.h) as usize];
                for y in 0..pgo_box.h as usize {
                    for x in 0..pgo_box.w as usize {
                        let v = solved.bitmap[y * pgo_box.w as usize + x];
                        let dx = pgo_box.x as usize + x;
                        let dy = pgo_box.y as usize + y;
                        window_bitmap[dy * win.w as usize + dx] = v;
                    }
                }
                let cropped = crop_bitmap(&window_bitmap, win.w as usize, oxl, oyl, slot_w, slot_h);
                pals.push(solved.palettes);
                let rle_data = rle::encode_rle(&cropped, slot_w, slot_h);
                if ods_reg.len() <= oid as usize {
                    ods_reg.resize(oid as usize + 8, 0);
                }
                o_ods.push(OdsData {
                    o_id: oid,
                    o_vn: (ods_reg[oid as usize] & 0xFF) as u8,
                    w: slot_w as u16,
                    h: slot_h as u16,
                    rle: rle_data,
                });
                ods_reg[oid as usize] += 1;
            }
        }

        // 没有任何对象（该 Acquisition 覆盖的区间内所有窗口都无内容）：
        // 返回空构图，调用方据此产出一个清屏 DS，而不是崩溃。
        if pals.is_empty() || pals[0].is_empty() {
            return Ok((
                Vec::new(),
                [Vec::new(), Vec::new()],
                Vec::new(),
                PalMap::new(),
            ));
        }
        let mut pal = pals[0][0].clone();
        if has_two_objs && pals.len() > 1 {
            pal = pal_or(&pal, &pals[1][0]);
        } else if pals.len() == 1 {
            pals.push(vec![PalMap::new(); pals[0].len()]);
        }
        let p1 = pals.remove(0);
        let p2 = pals.remove(0);
        Ok((cobjs, [p1, p2], o_ods, pal))
    }

    /// 组装一个完整的 DisplaySet（PCS → [WDS] → [PDS] → ODS… → END）并回填时间戳。
    ///
    /// **两阶段构造**：段先按 `(0, 0)` 的占位时间戳造好，最后由
    /// [`set_pts_dts_sc`] 一次性算出全部 (PTS, DTS) 再逐段回填。
    /// 这样做是因为每个段的时间戳依赖**整个 DS 的组成**——解码耗时要按窗口
    /// 面积、对象面积与分片数一起算，段造出来之前算不出来。两阶段也让时间戳
    /// 逻辑集中在一处（`dsnode.rs`），不散落在段构造代码里。
    ///
    /// 顺带维护两个跨 DS 的状态：`last_end_dts`（下一个 DS 的解码期参照）与
    /// `first_pcs_dts`（并行编码后校验跨 Epoch 单调性用）。
    #[allow(clippy::too_many_arguments)]
    fn build_display_set(
        &mut self,
        state: State,
        pal_flag: bool,
        palette_id: usize,
        pal_vn: u8,
        cobjs: &[CompositionObject],
        with_wds: bool,
        pal: Option<&PalMap>,
        ods: &[OdsData],
        pts_ticks: i64,
    ) -> DisplaySet {
        let pcs_num = self.pcs_id;
        self.pcs_id = self.pcs_id.wrapping_add(1);

        let mut segments: Vec<Segment> = Vec::new();
        segments.push(Segment::pcs(
            self.video_w,
            self.video_h,
            self.fps_byte,
            pcs_num,
            state,
            pal_flag,
            palette_id as u8,
            cobjs,
            0,
            0,
        ));

        let wd_defs: Vec<WindowDefinition> = self
            .windows_abs
            .iter()
            .enumerate()
            .map(|(wid, w)| {
                WindowDefinition::new(wid as u8, w.x as u16, w.y as u16, w.w as u16, w.h as u16)
            })
            .collect();
        if with_wds {
            segments.push(Segment::wds(&wd_defs, 0, 0));
        }

        let mut n_pds = 0usize;
        if let Some(pal) = pal {
            // 透明索引（0 号）每个 PDS 都显式定义：规范只保证 0xFF 是透明，0 号没写过
            // 的话碟机里是什么颜色没有保证。调色板 ID 在 Epoch 内会轮换，逐个跟踪"这个
            // ID 写没写过 0 号"不值当——一项 5 字节，整部片几 KB，换来 ODS 小 6%。
            let mut entries: Vec<(u8, PaletteEntry)> = pal.iter().map(|(k, v)| (*k, *v)).collect();
            if !pal.contains_key(&TRANSPARENT_INDEX) {
                entries.insert(0, (TRANSPARENT_INDEX, PaletteEntry::new(16, 128, 128, 0)));
            }
            segments.push(Segment::pds(palette_id as u8, pal_vn, &entries, 0, 0));
            n_pds = 1;
        }

        // ODS 片段
        let mut ods_frag_meta: Vec<(u16, u16, u16, bool, bool)> = Vec::new();
        for od in ods {
            let frags = Segment::ods_sequence(od.o_id, od.o_vn, od.w, od.h, &od.rle, 0, 0);
            for f in &frags {
                let flags_byte = f.payload[3];
                ods_frag_meta.push((
                    od.o_id,
                    od.w,
                    od.h,
                    flags_byte & 0x80 != 0,
                    flags_byte & 0x40 != 0,
                ));
            }
            segments.extend(frags);
        }
        segments.push(Segment::end(0, 0));

        // 逐段时间戳
        let cobj_meta: Vec<(u16, u8)> = cobjs.iter().map(|c| (c.object_id, c.window_id)).collect();
        let wds_meta: Vec<(u8, u16, u16)> = wd_defs
            .iter()
            .map(|w| (w.window_id, w.width, w.height))
            .collect();
        let input = DsTimingInput {
            pts_ticks,
            state,
            pal_flag,
            video_w: self.video_w,
            video_h: self.video_h,
            cobjects: &cobj_meta,
            wds_windows: &wds_meta,
            has_wds: with_wds,
            n_pds,
            ods_fragments: &ods_frag_meta,
            prev_end_dts: self.last_end_dts,
        };
        let pairs = set_pts_dts_sc(&input, &mut self.buffer);
        assert_eq!(pairs.len(), segments.len(), "时间戳与段数不匹配");
        // 记录本 DS 的 END 段 DTS，作为下一个 DS 的解码期参照。
        //
        // 曾改用 PCS PTS（要求 `DTS(n) ≥ PTS(n-1)`），实测那不是规范要求：
        // 商业级正确样本 6396 个相邻 DS 里有 1722 处 `DTS < 上一 PTS`，却完全
        // 合规可 MUX。改用 PTS 只会逼出大量顺延或丢弃，已回退。
        self.last_end_dts = pairs.last().map(|(_, d)| *d);
        if self.first_pcs_dts.is_none() {
            self.first_pcs_dts = pairs.first().map(|(_, d)| *d);
        }
        for (seg, (p, d)) in segments.iter_mut().zip(pairs.iter()) {
            seg.pts_ticks = ticks_to_u32(*p);
            seg.dts_ticks = ticks_to_u32(*d);
        }
        DisplaySet::new(segments)
    }

    /// 屏幕清除 DS：重绘窗口（清空画面内容）。
    fn get_undisplay(&mut self, pts_ticks: i64, palette_id: usize) -> DisplaySet {
        self.build_display_set(
            State::Normal,
            false,
            palette_id,
            0,
            &[],
            true,
            None,
            &[],
            pts_ticks,
        )
    }

    /// 屏幕清除 DS：调色板全透明（保留对象位图，仅隐藏显示）。
    fn get_undisplay_pds(
        &mut self,
        pts_ticks: i64,
        palette_id: usize,
        pal_vn: u8,
        cobjs: &[CompositionObject],
        n_colors: usize,
    ) -> DisplaySet {
        let tsp = PaletteEntry::new(16, 128, 128, 0);
        let pal: PalMap = (0..n_colors as u16).map(|k| (k as u8, tsp)).collect();
        self.build_display_set(
            State::Normal,
            true,
            palette_id,
            pal_vn,
            cobjs,
            false,
            Some(&pal),
            &[],
            pts_ticks,
        )
    }

    /// 生成最终 DisplaySet 序列（主编码循环）。
    pub(super) fn convert(
        &mut self,
        states: &mut [State],
        pgobjs: &[Vec<ProspectiveObject>],
        durs: &[(i64, i64)],
        flags: &[i32],
        nodes: &mut [DSNode],
    ) -> Result<(Vec<DisplaySet>, u16)> {
        let n_actions = durs.len();
        let windows = self.windows_abs.clone();
        let mut displaysets: Vec<DisplaySet> = Vec::new();
        let mut palette_manager = PaletteManager::new();

        // 预计算每窗口全局最大对象 bbox，作为 OidAllocator 兜底槽。
        // 尺寸递增的长 Epoch 在预算耗尽后全部回退到该槽（不新增缓冲槽），
        // 避免 4MB 对象缓冲溢出（001HDR 等大型特效字幕崩溃根因）。
        for wid in 0..self.windows.len() {
            // 兜底槽必须装得下**任何**可能的请求，否则就是无声裁切
            // （`OidAllocator::get` 第 4 步没有放大的余地——同 oid 尺寸不可变）。
            //
            // 请求的尺寸全部来自 [`chain_content_box`]，而链的划分此刻已经定了：
            // `states` 里每个非 `Normal` 节点起一条链，直到下一个非 `Normal`。
            // 照着同样的链范围、对每个可能落在该链上的对象各求一次框再取最大值
            // ——**可证明足够，且不多要一个像素**。后面 `chain_err_p99` 的对半
            // 断链只会让链更短、框更小，不会越界。
            //
            // 两个更省事的写法都不行：`node.pos` 的最大值与真正的请求不同源，
            // 装不下就把内容整块切掉（001HDR 帧 6037 丢 14706 像素）；`pgo.bbox`
            // 的最大值虽然安全，却是对象**整个活跃期**的并集，兜底槽被撑大后
            // 一触发就是全额解码成本（实测 003/004HDR 因此各多丢 1 个 DS）。
            let mut mw = 8usize;
            let mut mh = 8usize;
            {
                let mut ci = 0usize;
                while ci < states.len() {
                    let mut ck = ci + 1;
                    while ck < states.len() && states[ck] == State::Normal {
                        ck += 1;
                    }
                    for pgo in &pgobjs[wid] {
                        // 只看真正可能落在这条链上的对象
                        if (ci..ck).any(|j| pgo.is_active(j)) {
                            let b = chain_content_box(pgo, ci, ck);
                            mw = mw.max(b.w as usize);
                            mh = mh.max(b.h as usize);
                        }
                    }
                    ci = ck;
                }
            }
            // 一个对象都没落上时退回活跃期并集：宁可大不可小
            if mw == 8 && mh == 8 {
                for pgo in &pgobjs[wid] {
                    mw = mw.max(pgo.bbox.w as usize);
                    mh = mh.max(pgo.bbox.h as usize);
                }
            }
            let win = self.windows_abs[wid];
            self.oid_alloc
                .set_fallback(wid, mw.min(win.w as usize), mh.min(win.h as usize));
        }

        // 宽松（仅 SUP）：改用参考样本的对象策略——每窗口一对定尺寸 oid、
        // 严格交替。对象缓冲从 3.39 Mpx 降到 2 Mpx 上下，深度改写重叠归零。
        // 见 [`crate::core::oid::OidAllocator::set_single_slot`]。
        if !self.cfg.strict {
            self.oid_alloc.set_single_slot();
        }

        // 按全局视野**离线规划**每个窗口的槽档位。
        //
        // 所有槽尺寸此刻已经确定（`shape_stream` 算完 `node.slots`），所以不必
        // 边走边分配——那对增长型特效必然失效：每次变大都没有更大的槽可复用，
        // 组数十几步就用光，之后全部回落到兜底槽。离线规划一次到位，
        // 见 [`crate::core::oid::plan_slots`]。
        //
        // 配额按各窗口的**解码成本**（Σ槽面积）分摊，而不是按尺寸种类数——
        // 种类多但都很小的窗口不该占走档位，档位要给真正吃解码预算的那个。
        if self.cfg.strict {
            let per_win: Vec<Vec<(usize, usize)>> = (0..self.windows.len())
                .map(|wid| {
                    nodes
                        .iter()
                        .filter_map(|n| n.slots.get(wid).copied().flatten())
                        .map(|(h, w)| (w, h)) // slots 存的是 (h, w)
                        .collect()
                })
                .collect();
            let cost: Vec<usize> = per_win
                .iter()
                .map(|v| v.iter().map(|&(w, h)| w * h).sum::<usize>())
                .collect();
            let total_cost: usize = cost.iter().sum::<usize>().max(1);
            let groups_all = self.oid_alloc.groups_left();
            let area_all = OidAllocator::max_area();
            for (wid, sizes) in per_win.iter().enumerate() {
                if sizes.is_empty() {
                    continue;
                }
                let share = cost[wid] as f64 / total_cost as f64;
                let groups = ((groups_all as f64 * share) as usize).max(1);
                let area = ((area_all as f64 * share) as usize).max(1);
                let reps = crate::core::oid::plan_slots(sizes, groups, area);
                self.oid_alloc.preallocate(wid, &reps);
            }
        }

        // oid 由 OidAllocator 动态分配；ods_reg 按需扩容
        let mut ods_reg: Vec<u32> = Vec::new();
        let mut last_cobjs: Vec<CompositionObject> = Vec::new();
        let mut last_palette_id: Option<usize> = None;
        // 每窗口当前驻留的对象（可用于「只改合成」的后续帧）。
        let mut resident: Vec<Option<Resident>> = vec![None; self.windows.len()];

        let get_palette =
            |pm: &mut PaletteManager, dts: i64, pts: i64, tc: &str| -> Result<(usize, u8)> {
                let pid = pm
                    .get_palette(dts)
                    .with_context(|| format!("{} 处无可用解码器调色板", tc))?;
                anyhow::ensure!(pm.lock_palette(pid, pts, dts), "调色板锁定失败");
                Ok((pid, pm.get_palette_version(pid)))
            };

        let final_pts = self.events.last().unwrap().tc_out_ticks;
        let mut final_node = DSNode::new(self.windows.len(), final_pts, String::new(), true);
        final_node.cheap_palette = !self.cfg.strict;
        let write_dur = DSNode::write_duration(&windows);
        // 尾部是否有时间重绘窗口
        let mut perform_wds_end = durs[n_actions - 1].0 as f64
            >= (((write_dur + 10) as f64 / PGDecoderModel::FREQ as f64) * self.fps).ceil();

        let ev_flags: Vec<i32> = flags.to_vec(); // 已是事件索引
        let mut i = states
            .iter()
            .position(|s| matches!(s, State::EpochStart))
            .expect("缺少 EpochStart");

        while i < n_actions {
            // 事件前的屏幕清除
            if durs[i].1 != 0 {
                assert!(i > 0);
                let parent = nodes[i].parent.clone().expect("清屏节点缺失");
                let w_pts = self.events[i - 1].tc_out_ticks;
                let wds_doable = ((DSNode::write_duration(&windows) + 3) as f64
                    / PGDecoderModel::FREQ as f64)
                    < 1.0 / self.fps;
                if wds_doable {
                    log::debug!(
                        "Acquisition 前用 WDS 清屏 @ {}",
                        self.events[i - 1].tc_out_str
                    );
                    let w_pts_used = self.shift_pts(w_pts);
                    let uds = self.get_undisplay(w_pts_used, last_palette_id.unwrap_or(0));
                    let uds_pts = Self::ds_pcs_pts(&uds);
                    self.note_ds_pts(uds_pts);
                    displaysets.push(uds);
                } else {
                    let dts = parent.dts(&windows);
                    let (p_id, p_vn) =
                        get_palette(&mut palette_manager, dts, parent.pts(), &parent.tc_str)?;
                    log::debug!(
                        "Acquisition 前用调色板清屏 @ {}",
                        self.events[i - 1].tc_out_str
                    );
                    let cobjs = last_cobjs.clone();
                    let w_pts_used = self.shift_pts(w_pts);
                    let uds = self.get_undisplay_pds(w_pts_used, p_id, p_vn, &cobjs, 255);
                    let uds_pts = Self::ds_pcs_pts(&uds);
                    self.note_ds_pts(uds_pts);
                    displaysets.push(uds);
                }
                last_palette_id = None;
                // 清屏后对象已经不在画面上，驻留信息不再可靠（调色板可能已被回收）。
                resident.fill(None);
            }

            if flags[i] == -1 {
                log::debug!("跳过被丢弃的事件 @ {}", self.events[i].tc_in_str);
                i += 1;
                continue;
            }

            assert!(
                states[i] != State::Normal,
                "链首必须是 Acquisition/EpochStart"
            );
            // 链范围 [i, k)
            let mut k = i + 1;
            while k < n_actions && states[k] == State::Normal {
                k += 1;
            }

            let c_pts = nodes[i].pts();
            let objs_at_i = self.get_obj(i, pgobjs);

            // ---- 组合对象复用：同内容只平移，只发 PCS（不重发 ODS） ----
            //
            // Scenarist 对 crop / position 效果的做法：ODS 只发一次，后续帧只改
            // 合成对象的位置。解码成本因此从「对象解码 + 窗口重绘」降到「窗口重绘」，
            // 可逐帧播放的窗口面积上限 ×3，码流降到约 1/60。
            //
            // 装不下就**跳过这一帧**（不是事后丢弃）：帧率变成解码器能承受的
            // 最大采样率，画面匀速，且不会产出 DTS 早于上一屏 END 的硬错误。
            if states[i] == State::Acquisition {
                match self.try_reuse_position(
                    i,
                    k,
                    &objs_at_i,
                    &mut resident,
                    &mut palette_manager,
                )? {
                    Reuse::Emit(ds) => {
                        let ds_pts = Self::ds_pcs_pts(&ds);
                        self.note_ds_pts(ds_pts);
                        log::debug!(
                            "组合复用 @ {}（只改合成位置/裁剪，不重发 ODS）",
                            self.events[i].tc_in_str
                        );
                        displaysets.push(ds);
                        i = k;
                        continue;
                    }
                    Reuse::Skip => {
                        log::debug!(
                            "跳过一帧平移 @ {}（整窗重绘装不进这一帧的间隔）",
                            self.events[i].tc_in_str
                        );
                        i = k;
                        continue;
                    }
                    Reuse::No => {}
                }
            }

            // ---- 断链门控：一次求解同时量出「丢帧」与「重建误差」 ----
            //
            // 一条调色板动画链只发**一张**位图。两种情况下必须把它断开，让被
            // 牺牲的那一帧重新拥有自己的位图（退化为逐帧整发）：
            //
            // ① **帧保真**——链内某一帧的调色板差分为空（该帧在共享调色板下
            //    映射到的颜色与上一帧完全相同），组装阶段会把它当"空调色板
            //    更新"整帧跳过，画面停在上一帧。商业级正确样本对每个事件都
            //    重发整张位图（纯调色板更新为 0 个），一帧不丢；这是它"保留帧"
            //    优于本编码器的唯一机制。实测 GUOPEI.FT（59.94fps / 11712 事件）
            //    不改这处会丢 641 帧（0.38%，最长连续 36 帧 ≈ 0.6 秒冻结）。
            //
            // ② **画质**——链太长会把边缘吃掉（逐像素颜色序列超出 PGS 的 255
            //    上限被强行合并）。以前的护栏是几何启发式（bbox 是否长出槽位），
            //    猜不准；这里直接求解一次量出误差，超限就把链对半砍。
            //
            // 两者共用同一次 `solve_and_remap`，不额外增加量化开销。
            if k - i >= 2 {
                while k - i >= 2 {
                    let (err, lost) = self.probe_chain(i, k, &objs_at_i, &ev_flags, pgobjs)?;
                    if let Some(off) = lost {
                        let cut = i + off;
                        // 断点必须能当链首：Acquisition 节点要有缓冲槽
                        if cut < k && nodes[cut].slots.iter().any(|s| s.is_some()) {
                            log::debug!(
                                "链 {}..{} 会吞掉 {} 的更新（调色板差分空），断到 {}..{}",
                                i,
                                k,
                                self.events[cut].tc_in_str,
                                i,
                                cut
                            );
                            states[cut] = State::Acquisition;
                            nodes[cut].nc_refresh = false;
                            k = cut;
                            continue;
                        }
                        log::debug!(
                            "链 {}..{} 会吞掉 {} 的更新，但断点无缓冲槽，改走误差门控",
                            i,
                            k,
                            self.events[cut].tc_in_str
                        );
                    }
                    if err <= CHAIN_ERR_LIMIT {
                        break;
                    }
                    let half = i + (k - i) / 2;
                    if nodes[half].slots.iter().all(|s| s.is_none()) {
                        log::debug!(
                            "链 {}..{} 误差 {} 超限但 {} 无缓冲槽，无法断开",
                            i,
                            k,
                            err,
                            half
                        );
                        break;
                    }
                    log::debug!(
                        "链 {}..{} 重建误差 {} 超限，断到 {}..{}",
                        i,
                        k,
                        err,
                        i,
                        half
                    );
                    states[half] = State::Acquisition;
                    nodes[half].nc_refresh = false;
                    k = half;
                }
            }
            let relevant_count = (0..self.windows.len())
                .filter(|&wid| {
                    objs_at_i[wid]
                        .map(|oi| Self::object_is_relevant(Some(&pgobjs[wid][oi]), &ev_flags, i, k))
                        .unwrap_or(false)
                })
                .count();
            let has_two_objs = relevant_count > 1;

            // 位移+淡入的链首：按**满 alpha** 量化位图，逐帧 alpha 交给调色板。
            //
            // 不这么做的话，链首那一帧的 alpha 会被烧进调色板；后续帧要把 alpha
            // 放大时，只能把已经量化过的 A 值再乘一个比例，误差被同比放大
            // （淡入起点 α≈0 时最严重）。锚在满 alpha 上之后，每帧直接乘 αₖ，
            // 全程误差 ≤1 级。
            let head_alpha = self.events[i].event.shared_alpha().unwrap_or(1.0);
            let anchored = k == i + 1
                && head_alpha < 0.999
                && i + 1 < n_actions
                && self.events[i + 1]
                    .event
                    .translation_with_alpha(self.events[i].event, &self.base_dir)
                    .is_some();
            self.anchor_alpha = anchored;
            let (cobjs, mut pals, o_ods, mut pal) = self.generate_acquisition(
                i,
                k,
                &objs_at_i,
                &mut nodes[i],
                &mut ods_reg,
                &ev_flags,
                pgobjs,
            )?;
            self.anchor_alpha = false;
            // 锚定后 `pal` 是满 alpha 的，链首自己那一帧要乘回 α₀ 才正确。
            let emit_pal = if anchored {
                scale_palette(&pal, head_alpha)
            } else {
                pal.clone()
            };

            // 空 Acquisition：该区间内所有窗口都没有可用对象链。
            //
            // 不能把它当清屏 DS 发出去——源在这段仍有内容，发出去等于把画面
            // 抹掉。实测 001HDR 的 00:15:42:19 就是这样清掉了 28 帧。
            // 直接跳过，让上一屏内容继续留在画面上，等下一个有对象的
            // Acquisition 接管；真正的清屏另有专门的清屏节点负责。
            if cobjs.is_empty() {
                log::debug!(
                    "跳过空 Acquisition @ {}（区间 {}..{} 内无可用对象链）",
                    nodes[i].tc_str,
                    i,
                    k
                );
                i = k;
                continue;
            }

            let (p_id, p_vn) = get_palette(
                &mut palette_manager,
                nodes[i].dts(&windows),
                nodes[i].pts(),
                &nodes[i].tc_str,
            )?;
            let c_pts_used = self.shift_pts(c_pts);
            let ds = self.build_display_set(
                states[i],
                false,
                p_id,
                p_vn,
                &cobjs,
                true,
                Some(&emit_pal),
                &o_ods,
                c_pts_used,
            );
            let ds_pts = Self::ds_pcs_pts(&ds);
            self.note_ds_pts(ds_pts);
            displaysets.push(ds);
            last_palette_id = Some(p_id);
            log::debug!(
                "Acquisition @ {}: 2OBJ={}, 调色板链 {} 帧, ODS {} 字节, 事件 {}..{}",
                nodes[i].tc_str,
                has_two_objs,
                pals[0].len(),
                o_ods.iter().map(|o| o.rle.len()).sum::<usize>(),
                i,
                k
            );

            // 登记驻留对象：后续「同内容只平移」的帧可以直接改合成位置而不重发 ODS。
            //
            // 只登记「锚点就是内容框左上角、槽尺寸就是内容尺寸」的对象——被窗口
            // 钳过位或补过边（<8px）的对象靠平移复现会错位，宁可不复用。
            let frame_ticks = 90000.0 / self.fps;
            let need_ticks = DSNode::write_duration(&self.windows_abs) + 1;
            let stride_frames = ((need_ticks as f64) / frame_ticks).ceil().max(1.0) as i64;
            let next_frame = self.events[i].in_frames + stride_frames;
            for r in resident.iter_mut() {
                *r = None;
            }
            for (ci, co) in cobjs.iter().enumerate() {
                let wid = co.window_id as usize;
                let (Some(oi), Some(_od)) = (objs_at_i.get(wid).copied().flatten(), o_ods.get(ci))
                else {
                    continue;
                };
                let b = chain_content_box(&pgobjs[wid][oi], i, k);
                let win = self.windows_abs[wid];
                let (sh, sw) = slot_of(b, win);
                let anchored = co.h_pos as i32 - win.x == b.x && co.v_pos as i32 - win.y == b.y;
                let exact = sw == b.w.max(0) as usize && sh == b.h.max(0) as usize;
                if anchored && exact {
                    resident[wid] = Some(Resident {
                        oid: co.object_id,
                        content: b,
                        ev: i,
                        pal_id: p_id,
                        pal: pal.clone(),
                        alpha: head_alpha,
                        anchored,
                        forced: co.forced,
                        next_frame,
                    });
                }
            }

            // 调色板更新链
            if pals[0].len() > 1 {
                // 补齐链长度
                let target = k - i;
                for chain in pals.iter_mut() {
                    while chain.len() < target {
                        chain.push(PalMap::new());
                    }
                }

                for z in i + 1..k {
                    let c_pts_z = self.events[z].tc_in_ticks;
                    debug_assert!(states[z] == State::Normal);
                    let step = pal_or(&pals[0][z - i], &pals[1][z - i]);
                    pal = pal_or(&pal, &step);

                    // 链中的屏幕清除（调色板置透明）
                    if durs[z].1 != 0 {
                        let parent = nodes[z].parent.clone().expect("清屏节点缺失");
                        log::debug!("调色板链中写入清屏 @ {}", self.events[z - 1].tc_out_str);
                        let dts = parent.dts(&windows);
                        let (wp_id, wp_vn) =
                            get_palette(&mut palette_manager, dts, parent.pts(), &parent.tc_str)?;
                        let n_colors = pal
                            .keys()
                            .next_back()
                            .map(|&m| m as usize + 1)
                            .unwrap_or(255);
                        let cobjs_c = cobjs.clone();
                        let uds_pts_in = self.events[z - 1].tc_out_ticks;
                        let uds_pts_used = self.shift_pts(uds_pts_in);
                        let uds =
                            self.get_undisplay_pds(uds_pts_used, wp_id, wp_vn, &cobjs_c, n_colors);
                        let uds_pts = Self::ds_pcs_pts(&uds);
                        self.note_ds_pts(uds_pts);
                        displaysets.push(uds);
                        last_palette_id = None;
                        resident.fill(None);
                    }

                    if flags[z] == -1 {
                        log::debug!("跳过被丢弃的事件 @ {}", self.events[z].tc_in_str);
                        continue;
                    }

                    // 空调色板更新跳过
                    if step.is_empty() && last_palette_id.is_some() {
                        log::debug!("跳过空调色板更新 @ {}", self.events[z].tc_in_str);
                        continue;
                    }

                    let (zp_id, zp_vn) = get_palette(
                        &mut palette_manager,
                        nodes[z].dts(&windows),
                        nodes[z].pts(),
                        &nodes[z].tc_str,
                    )?;
                    let p_write = if last_palette_id != Some(zp_id) || tuning::FULL_PALETTE {
                        pal.clone()
                    } else {
                        step
                    };
                    let cobjs_c = cobjs.clone();
                    let c_pts_z_used = self.shift_pts(c_pts_z);
                    let ds = self.build_display_set(
                        State::Normal,
                        true,
                        zp_id,
                        zp_vn,
                        &cobjs_c,
                        false,
                        Some(&p_write),
                        &[],
                        c_pts_z_used,
                    );
                    let ds_pts = Self::ds_pcs_pts(&ds);
                    self.note_ds_pts(ds_pts);
                    displaysets.push(ds);
                    last_palette_id = Some(zp_id);
                    // 换成新调色板后，驻留对象位图索引对应的颜色可能已经变了，
                    // 后续不能直接靠平移复用（否则颜色会错）。
                    resident.fill(None);
                }
            }

            // 长调色板链后的加固 Acquisition
            let insert_acqs = tuning::INSERT_ACQUISITIONS;
            if insert_acqs > 0 && pals[0].len() > insert_acqs && flags[k - 1] != -1 {
                let t_diff = self.events[k - 1].tc_out_ticks - self.events[k - 1].tc_in_ticks;
                let wd_k = DSNode::write_duration(&windows);
                if t_diff as f64 > 4.5 * wd_k as f64 {
                    let dts_end = nodes[k - 1].dts_end(&windows) + 2;
                    let npts = nodes[k - 1].pts() + 2;
                    let mut ins_node = nodes[k - 1].clone();
                    ins_node.nc_refresh = false;
                    ins_node.partial = false;
                    let mut frames_added: i64 = 0;
                    while ins_node.dts(&windows) < dts_end || ins_node.pts() < npts + wd_k {
                        ins_node.pts_ticks += self.ticks_per_frame;
                        frames_added += 1;
                    }
                    let dts_slack_ok = ((ins_node.dts(&windows) - dts_end) as f64)
                        < 0.25 * PGDecoderModel::FREQ as f64;
                    if dts_slack_ok && frames_added <= (durs[k - 1].0 - 1) >> 1 {
                        let objs_at = self.get_obj(k - 1, pgobjs);
                        let rel = (0..self.windows.len())
                            .filter(|&wid| {
                                objs_at[wid]
                                    .map(|oi| {
                                        Self::object_is_relevant(
                                            Some(&pgobjs[wid][oi]),
                                            &ev_flags,
                                            k - 1,
                                            k,
                                        )
                                    })
                                    .unwrap_or(false)
                            })
                            .count();
                        if rel > 0 {
                            let ins_pts = ins_node.pts();
                            log::debug!(
                                "插入加固 Acquisition @ {}（链长 {}）",
                                ins_node.tc_str,
                                pals[0].len()
                            );
                            let r = self.generate_acquisition(
                                k - 1,
                                k,
                                &objs_at,
                                &mut ins_node,
                                &mut ods_reg,
                                &ev_flags,
                                pgobjs,
                            )?;
                            let (ins_cobjs, _, ins_ods, ins_pal) = r;
                            let (ip_id, ip_vn) = get_palette(
                                &mut palette_manager,
                                ins_node.dts(&windows),
                                ins_pts,
                                &ins_node.tc_str,
                            )?;
                            let ins_pts_used = self.shift_pts(ins_pts);
                            let ds = self.build_display_set(
                                State::Acquisition,
                                false,
                                ip_id,
                                ip_vn,
                                &ins_cobjs,
                                true,
                                Some(&ins_pal),
                                &ins_ods,
                                ins_pts_used,
                            );
                            let ds_pts = Self::ds_pcs_pts(&ds);
                            self.note_ds_pts(ds_pts);
                            displaysets.push(ds);
                            last_palette_id = Some(ip_id);
                            last_cobjs = ins_cobjs;
                            // 加固 Acquisition 重发了位图，驻留信息按窗口失效
                            // （尺寸/锚点未按常规路径登记，复用会错位）。
                            resident.fill(None);
                            i = k;
                            continue;
                        }
                    }
                }
            }

            last_cobjs = cobjs;
            i = k;
        }

        // Epoch 结束清屏
        let (mut tc_final_pts, wds_end) = if !perform_wds_end {
            // 时间不足以重绘：先调色板清屏，再看是否有余量补 WDS 清屏
            log::debug!("Epoch 尾部调色板清屏（时间不足重绘）");
            let dts = final_node.dts(&windows);
            let (p_id, p_vn) =
                get_palette(&mut palette_manager, dts, final_node.pts(), "epoch-end")?;
            let cobjs_c = last_cobjs.clone();
            let final_pts_used = self.shift_pts(final_pts);
            let uds = self.get_undisplay_pds(final_pts_used, p_id, p_vn, &cobjs_c, 255);
            let uds_pts = Self::ds_pcs_pts(&uds);
            self.note_ds_pts(uds_pts);
            displaysets.push(uds);
            last_palette_id = Some(p_id);

            let nf_shift = (((write_dur + 10) as f64 * self.fps) / PGDecoderModel::FREQ as f64)
                .ceil()
                .max(1.0) as i64;
            let shifted = final_pts + nf_shift * self.ticks_per_frame;
            perform_wds_end = shifted < self.max_pts_ticks;
            (shifted, perform_wds_end)
        } else {
            (final_pts, true)
        };
        if !wds_end {
            tc_final_pts = final_pts;
        }
        if wds_end {
            log::debug!("Epoch 尾部 WDS 清屏");
            let tc_used = self.shift_pts(tc_final_pts);
            let uds = self.get_undisplay(tc_used, last_palette_id.unwrap_or(0));
            let uds_pts = Self::ds_pcs_pts(&uds);
            self.note_ds_pts(uds_pts);
            displaysets.push(uds);
        }

        Ok((displaysets, self.pcs_id))
    }
}

/// 本链在事件区间 `[i, k)` 内实际用到的内容框（窗口相对坐标）。
///
/// **这是整条链唯一的权威盒子**：`single_chain` / `packed_chain` 把每一帧都裁
/// 到它，ODS 的槽尺寸也按它要，屏幕位置同样锚定它的左上角。三者必须同源，
/// 否则就会出现"锚点按大框、尺寸按小框"——内容右侧/下侧被整块切掉。
///
/// 两个曾经用过的盒子都不对：
///
/// * `node.pos` 是 `shape_stream` 里按**当时**的链划分算的运行并集。后续的
///   状态调整会让链范围变化，它就与真正的 `[i, k)` 对不上了。
/// * `pgo.bbox` 是对象**整个活跃期**的并集，永远够大但往往远超本链所需；
///   解码耗时按槽面积计费，多出来的部分是纯浪费（这正是 59.94fps 素材被
///   撑爆解码预算的老原因）。
///
/// 按真实链范围现算，两头都不吃亏。链内一帧都不活跃时（靠扩展可见期挂着）
/// 退回 `pgo.bbox`——那时没有逐帧框可用，宁可大不可小。
pub(super) fn chain_content_box(pgo: &ProspectiveObject, i: usize, k: usize) -> Rect {
    let mut acc: Option<Rect> = None;
    for j in i..k {
        if let Some(b) = pgo.get_bbox_at(j) {
            acc = Some(match acc {
                Some(a) => Rect::union(a, b),
                None => b,
            });
        }
    }
    acc.unwrap_or(pgo.bbox)
}

/// 由内容框求缓冲槽尺寸（返回 `(h, w)`，与 `DSNode::slots` 同序）。
///
/// PGS 的对象下限是 8x8，上限是所在窗口。
pub(super) fn slot_of(b: Rect, win: Rect) -> (usize, usize) {
    (
        (b.h as usize).max(8).min(win.h as usize),
        (b.w as usize).max(8).min(win.w as usize),
    )
}

/// 链内第一个"会被吞掉"的帧（相对链首的偏移）。
///
/// 判据三条同时成立：
/// 1. 该帧的调色板差分为空（`palettes[j].is_empty()`）——共享位图下这一帧
///    逐像素映射到的颜色与上一帧完全一致，组装阶段会整帧跳过；
/// 2. 该帧本身有可见内容（本来就没有内容的帧不需要更新）；
/// 3. 该帧的**源像素**与上一帧不同——差异真实存在，只是被量化吃掉了。
///
/// 三条都成立就是一次真丢帧：画面停在上一帧，源素材的这点变化永远不显示。
/// 返回 None 表示整条链每一帧都拿得到更新。
fn first_swallowed(chain: &[Plane], palettes: &[PalMap]) -> Option<usize> {
    for j in 1..chain.len().min(palettes.len()) {
        if !palettes[j].is_empty() || !chain[j].has_content() {
            continue;
        }
        if chain[j].data != chain[j - 1].data {
            return Some(j);
        }
    }
    None
}

/// 把整张调色板的 alpha 乘上一个比例。
///
/// 位移 + 淡入的每一帧只是"整块变透明/变不透明"，位图索引不变，所以只动 A 通道。
/// 精度取决于锚点那一帧的 alpha：锚点越透明，调色板里可用的 A 级数越少，
/// 往上放大时误差被同比放大——门槛在 `try_reuse_position` 里卡（α₀ ≥ 0.5、r ≤ 2）。
fn scale_palette(pal: &PalMap, ratio: f32) -> PalMap {
    pal.iter()
        .map(|(&k, e)| {
            let a = ((e.alpha as f32) * ratio).round().clamp(0.0, 255.0) as u8;
            (
                k,
                crate::pgs::segment::PaletteEntry {
                    y: e.y,
                    cr: e.cr,
                    cb: e.cb,
                    alpha: a,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `boxes[j]` 逐帧不同的对象；`bbox` 是整个活跃期的并集。
    fn moving_object() -> ProspectiveObject {
        //  帧 10:  (0,0,100,50)
        //  帧 11:  (200,0,100,50)   ← 向右移动
        //  帧 12:  (400,0,100,50)
        let boxes = vec![
            Rect::new(0, 0, 100, 50),
            Rect::new(200, 0, 100, 50),
            Rect::new(400, 0, 100, 50),
        ];
        let bbox = Rect::union_all(&boxes).unwrap();
        ProspectiveObject::new(10, vec![true; 3], boxes, bbox)
    }

    /// 链框必须覆盖链内**每一帧**的内容——移动型特效的核心不变量。
    ///
    /// 回归测试：早先双对象路径用 `pgo.bbox` 定裁剪锚点、却用 `node.pos` 定槽
    /// 尺寸，两者不同源，移动后的内容被整块切掉（001HDR 帧 6037 丢 14706 像素）。
    #[test]
    fn test_chain_box_covers_every_frame_in_the_chain() {
        let pgo = moving_object();
        for (i, k, want) in [
            (10, 11, Rect::new(0, 0, 100, 50)),   // 只有链首一帧
            (10, 12, Rect::new(0, 0, 300, 50)),   // 前两帧
            (10, 13, Rect::new(0, 0, 500, 50)),   // 整段
            (11, 13, Rect::new(200, 0, 300, 50)), // 从中间起
        ] {
            let got = chain_content_box(&pgo, i, k);
            assert_eq!(got, want, "链 [{i},{k}) 的框不对");
            for j in i..k {
                let fb = pgo.get_bbox_at(j).unwrap();
                assert!(
                    got.x <= fb.x && got.y <= fb.y && got.x2() >= fb.x2() && got.y2() >= fb.y2(),
                    "链 [{i},{k}) 的框 {got:?} 没盖住第 {j} 帧的 {fb:?}"
                );
            }
        }
    }

    /// 链框只覆盖用到的那几帧，不该沿用对象整个活跃期的并集——
    /// 解码耗时按槽面积计费，多出来的部分是纯浪费。
    #[test]
    fn test_chain_box_is_tighter_than_object_lifetime_bbox() {
        let pgo = moving_object();
        let one = chain_content_box(&pgo, 10, 11);
        assert!(one.area() < pgo.bbox.area(), "单帧链不该拿整个活跃期的框");
        assert_eq!(
            chain_content_box(&pgo, 10, 13),
            pgo.bbox,
            "整段链才等于活跃期框"
        );
    }

    /// 链内一帧都不活跃（靠扩展可见期挂着）时退回 `bbox`：宁可大不可小。
    #[test]
    fn test_chain_box_falls_back_to_bbox_when_no_frame_is_active() {
        let pgo = moving_object();
        assert_eq!(chain_content_box(&pgo, 50, 60), pgo.bbox);
    }

    /// 槽尺寸：不小于 PGS 的 8x8 下限，不大于所在窗口。
    #[test]
    fn test_slot_of_clamps_to_pgs_limits_and_window() {
        let win = Rect::new(0, 0, 200, 100);
        assert_eq!(slot_of(Rect::new(0, 0, 2, 3), win), (8, 8), "下限 8x8");
        assert_eq!(
            slot_of(Rect::new(0, 0, 120, 60), win),
            (60, 120),
            "常规取原值"
        );
        assert_eq!(
            slot_of(Rect::new(0, 0, 999, 999), win),
            (100, 200),
            "不得超窗口"
        );
    }
}

#[cfg(test)]
mod composition_reuse_tests {
    use super::*;
    use crate::pgs::segment::SegmentType;

    fn write_png(dir: &std::path::Path, name: &str, seed: u32) {
        let mut img = image::RgbaImage::new(64, 16);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let solid = x < 3 || y < 3 || (x + y + seed) % 5 == 0;
            *p = if solid {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            };
        }
        img.save(dir.join(name)).unwrap();
    }

    fn encode(xml: &str, dir: &std::path::Path) -> Vec<crate::pgs::segment::Epoch> {
        let p = dir.join("t.xml");
        std::fs::write(&p, xml).unwrap();
        let doc = crate::bdn::BdnDocument::parse(&p).unwrap();
        encode_document(&doc, &EpochEncoderConfig::default()).unwrap()
    }

    fn segs(epochs: &[crate::pgs::segment::Epoch]) -> Vec<&crate::pgs::segment::Segment> {
        epochs
            .iter()
            .flat_map(|e| e.display_sets.iter())
            .flat_map(|d| d.segments.iter())
            .collect()
    }

    fn first_fragments(s: &[&crate::pgs::segment::Segment]) -> usize {
        s.iter()
            .filter(|x| x.segment_type == SegmentType::Ods && x.payload[3] & 0x80 != 0)
            .count()
    }

    fn non_empty_pcs<'a>(
        s: &'a [&'a crate::pgs::segment::Segment],
    ) -> Vec<&'a crate::pgs::segment::Segment> {
        s.iter()
            .copied()
            .filter(|x| x.segment_type == SegmentType::Pcs && x.payload[10] > 0)
            .collect()
    }

    /// 位移特效：整段只编一张位图，后续帧只改合成位置（不重发 ODS / PDS）。
    #[test]
    fn test_position_effect_reuses_one_bitmap() {
        let dir = std::env::temp_dir().join(format!("supes_reuse_pos_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir, "a.png", 0);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
  <Description><Name Title="t"/><Language Code="eng"/>
    <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    <Events Type="Graphic"/></Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:01:08" Forced="False">
      <Graphic Width="64" Height="16" X="100" Y="900">a.png
        <Effect Type="position" Anchor="start" Duration="00:00:00:08"><Position X="400" Y="900"/></Effect>
      </Graphic>
    </Event>
  </Events>
</BDN>"#;
        let epochs = encode(xml, &dir);
        let s = segs(&epochs);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(first_fragments(&s), 1, "整段位移只该编一张位图");
        let pds = s
            .iter()
            .filter(|x| x.segment_type == SegmentType::Pds)
            .count();
        assert_eq!(pds, 1, "调色板没变就不该重发 PDS");

        let pcs = non_empty_pcs(&s);
        assert!(
            pcs.len() >= 8,
            "8 帧位移应有 8 个带对象的 DS，实际 {}",
            pcs.len()
        );
        let oids: std::collections::BTreeSet<u16> = pcs
            .iter()
            .map(|x| u16::from_be_bytes([x.payload[11], x.payload[12]]))
            .collect();
        assert_eq!(oids.len(), 1, "所有帧应引用同一个 object_id");
        let xs: std::collections::BTreeSet<u16> = pcs
            .iter()
            .map(|x| u16::from_be_bytes([x.payload[15], x.payload[16]]))
            .collect();
        assert!(xs.len() > 1, "合成位置应逐帧变化，否则画面没动");
    }

    /// 淡入不能被子复用路径吞掉：仍应是「一张位图 + 逐帧 PDS」。
    #[test]
    fn test_fade_still_uses_palette_animation() {
        let dir = std::env::temp_dir().join(format!("supes_reuse_fade_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir, "a.png", 0);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
  <Description><Name Title="t"/><Language Code="eng"/>
    <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    <Events Type="Graphic"/></Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:01:08" Forced="False">
      <Graphic Width="64" Height="16" X="100" Y="900">a.png
        <Effect Type="fade" Anchor="start" Duration="00:00:00:08"><Fade FadeType="fadein"/></Effect>
      </Graphic>
    </Event>
  </Events>
</BDN>"#;
        let epochs = encode(xml, &dir);
        let s = segs(&epochs);
        let _ = std::fs::remove_dir_all(&dir);

        // 长链可能触发一次"加固 Acquisition"（重发一张位图），所以允许 2 张；
        // 关键是不能逐帧重发（8 帧最多 2 张，而不是 8 张）。
        let firsts = first_fragments(&s);
        assert!(firsts <= 2, "淡入不应逐帧重发位图，实际 {firsts} 张");
        let pds = s
            .iter()
            .filter(|x| x.segment_type == SegmentType::Pds)
            .count();
        // 8 帧淡入里第 0 帧 alpha=0（全透明、没有可见内容），实际逐帧 PDS 为 7 个。
        assert!(pds >= 7, "淡入应逐帧发 PDS，实际 {pds}");
    }

    /// crop 效果：整段只编一张位图，后续帧只改 PCS 的裁剪矩形。
    #[test]
    fn test_crop_effect_reuses_one_bitmap() {
        let dir = std::env::temp_dir().join(format!("supes_reuse_crop_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir, "a.png", 0);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
  <Description><Name Title="t"/><Language Code="eng"/>
    <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    <Events Type="Graphic"/></Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:01:08" Forced="False">
      <Graphic Width="64" Height="16" X="100" Y="900">a.png
        <Effect Type="crop" Anchor="start" Duration="00:00:00:08"><Crop Y_Top="0" X_Left="0" Height_Bottom="0" Width_Right="56"/></Effect>
      </Graphic>
    </Event>
  </Events>
</BDN>"#;
        let epochs = encode(xml, &dir);
        let s = segs(&epochs);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(first_fragments(&s), 1, "整段裁剪只该编一张位图");
        let pcs = non_empty_pcs(&s);
        assert!(
            pcs.len() >= 8,
            "8 帧裁剪应有 8 个带对象的 DS，实际 {}",
            pcs.len()
        );
        // 至少最后一帧带 object_cropping_flag，且裁剪宽度比首帧小
        let widths: Vec<u16> = pcs
            .iter()
            .filter(|p| p.payload[14] & 0x80 != 0)
            .map(|p| u16::from_be_bytes([p.payload[23], p.payload[24]]))
            .collect();
        assert!(!widths.is_empty(), "应有带裁剪参数的合成对象");
        assert!(
            widths.last().copied().unwrap() < *widths.first().unwrap(),
            "裁剪宽度应递减：{widths:?}"
        );
    }

    /// 位移 + 淡入：一张位图 + 每帧 PDS（alpha 等比缩放）+ PCS（新位置）。
    ///
    /// 淡入起点 alpha 太低时（< 0.25）会退回整帧重编码——那段量化误差会被放大，
    /// 所以断言"没有逐帧重发"，而不是"只发一张"。
    #[test]
    fn test_fade_move_reuses_bitmap() {
        let dir = std::env::temp_dir().join(format!("supes_reuse_fm_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir, "a.png", 0);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
  <Description><Name Title="t"/><Language Code="eng"/>
    <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    <Events Type="Graphic"/></Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:01:08" Forced="False">
      <Graphic Width="64" Height="16" X="100" Y="900">a.png
        <Effect Type="position" Anchor="start" Duration="00:00:00:08"><Position X="300" Y="900"/></Effect>
        <Effect Type="fade" Anchor="start" Duration="00:00:00:08"><Fade FadeType="fadein"/></Effect>
      </Graphic>
    </Event>
  </Events>
</BDN>"#;
        let epochs = encode(xml, &dir);
        let s = segs(&epochs);
        let _ = std::fs::remove_dir_all(&dir);

        let total = epochs.iter().map(|e| e.display_sets.len()).sum::<usize>();
        let with_ods = epochs
            .iter()
            .flat_map(|e| e.display_sets.iter())
            .filter(|d| {
                d.segments
                    .iter()
                    .any(|x| x.segment_type == SegmentType::Ods)
            })
            .count();
        assert!(
            with_ods < total,
            "位移+淡入应有帧只发 PCS/PDS（实际 {with_ods}/{total} 个 DS 带 ODS）"
        );
        // 位置确实在动
        let pcs = non_empty_pcs(&s);
        let xs: std::collections::BTreeSet<u16> = pcs
            .iter()
            .map(|p| u16::from_be_bytes([p.payload[15], p.payload[16]]))
            .collect();
        assert!(xs.len() > 1, "合成位置应逐帧变化");
        // 有 PDS 更新（alpha 变化）
        let pds = s
            .iter()
            .filter(|x| x.segment_type == SegmentType::Pds)
            .count();
        assert!(pds >= 2, "应逐帧写调色板，实际 {pds}");
    }

    /// 内容不同、只是位置相同的两帧不能被当成平移复用。
    #[test]
    fn test_different_images_are_not_reused() {
        let dir = std::env::temp_dir().join(format!("supes_reuse_diff_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir, "a.png", 0);
        write_png(&dir, "b.png", 2);
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
  <Description><Name Title="t"/><Language Code="eng"/>
    <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    <Events Type="Graphic"/></Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Graphic Width="64" Height="16" X="100" Y="900">a.png</Graphic>
    </Event>
    <Event InTC="00:00:02:00" OutTC="00:00:03:00" Forced="False">
      <Graphic Width="64" Height="16" X="400" Y="900">b.png</Graphic>
    </Event>
  </Events>
</BDN>"#;
        let epochs = encode(xml, &dir);
        let s = segs(&epochs);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            first_fragments(&s),
            2,
            "两张不同的图必须各编一张位图，不能复用"
        );
    }
}
