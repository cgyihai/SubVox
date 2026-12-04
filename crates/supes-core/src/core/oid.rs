// SPDX-License-Identifier: GPL-3.0-or-later
//! 对象 ID 与解码器缓冲槽分配。
//!
//! PGS 约束：同一 Epoch 内，一个 object_id 的位图尺寸一经确定不可更改。
//! 因此尺寸不同的对象必须使用不同的 object_id；同一尺寸则用一对 id 做
//! 双缓冲（新位图写入备用 id，避免覆盖正在显示的那份）。
//!
//! 分配器同时受两个上限约束：object_id 数量（PGS 规定 64 个）与解码器
//! 对象缓冲总量（4 MiB）。超出时回落到该窗口的"兜底组"——尺寸取 Epoch 内
//! 最大对象 bbox，任何对象都装得下，只是会带上多余的透明边距。

/// 对象 ID 分配器（per-Acquisition 精确缓冲槽）。
///
/// PGS 约束：同一 `object_id` 的 ODS 尺寸在其缓冲槽生命周期内不可变
/// （[`dsnode::set_pts_dts_sc`] 强制校验尺寸一致）。因此尺寸变化的对象
/// 必须使用不同的 oid：同一窗口内按 (w, h) 分组，每组两个 oid 交替使用
/// （解码/显示双缓冲），互不冲突。
///
/// 对象缓冲有硬上限（4MB / 64 槽）。为控制资源：
/// - 同尺寸复用：优先无浪费交替；
/// - 预算内新尺寸：分配新组；
/// - 预算耗尽：回退复用"能完整容纳该对象"的最小已分配槽（不截断）；
/// - 对象大于所有精确槽：复用预分配的"全局最大兜底组"
///   （[`set_fallback`]，尺寸 = Epoch 内最大对象 bbox，永不截断、不新增槽）。
///
/// 修复：旧实现此时强制新增组，对象尺寸递增的长 Epoch
/// （如卡拉OK逐字增长）会无限累积缓冲槽，直至 4MB 溢出崩溃。
pub struct OidAllocator {
    /// 只用兜底组：每窗口一对定尺寸 oid，严格交替（见 [`Self::set_single_slot`]）。
    single_slot: bool,
    per_window: Vec<Vec<OidPair>>,
    /// 每窗口全局最大兜底组（convert 阶段预分配，尺寸 = 最大对象 bbox）。
    fallback: Vec<Option<OidPair>>,
    next: usize,
    /// 已分配精确组总面积（像素，每组计 2×size）。
    total_area: usize,
    /// 兜底组预留面积（像素，每组计 2×size）。
    reserved_area: usize,
}

/// 同一尺寸的一组双缓冲对象 ID。
pub struct OidPair {
    w: usize,
    h: usize,
    a: u16,
    b: u16,
    use_b: bool,
}

impl OidAllocator {
    /// 对象 ID 上限（PGObjectBuffer::MAX_OBJECTS = 64，留 4 余量）。
    const MAX_OIDS: usize = 60;
    /// 对象缓冲预算（像素）：PGObjectBuffer 4MB 上限留余量。
    const MAX_AREA: usize = 3_500_000;

    pub fn new(n_windows: usize) -> Self {
        Self {
            single_slot: false,
            per_window: (0..n_windows).map(|_| Vec::new()).collect(),
            fallback: (0..n_windows).map(|_| None).collect(),
            next: 0,
            total_area: 0,
            reserved_area: 0,
        }
    }

    /// 按 [`plan_slots`] 的结果预分配窗口 `wid` 的全部档位（须在编码前调用一次）。
    ///
    /// 预分配之后，`get` 基本只会命中"精确匹配"或"最小可容纳槽"两条路径，
    /// 兜底槽退化成纯粹的安全网。
    pub fn preallocate(&mut self, wid: usize, reps: &[(usize, usize)]) {
        for &(w, h) in reps {
            if self.next + 2 > Self::MAX_OIDS {
                break;
            }
            if self.per_window[wid].iter().any(|p| p.w == w && p.h == h) {
                continue;
            }
            // 兜底槽已经占了一份 oid 与面积；规划出的最大档通常与它同尺寸，
            // 再开一档等于把最大尺寸预留两次——热点段实测因此白占 1 MB 预算。
            // `get` 的第 4 条路径会用到兜底槽，覆盖能力一样。
            if self.fallback[wid]
                .as_ref()
                .is_some_and(|f| f.w == w && f.h == h)
            {
                continue;
            }
            if self.total_area + self.reserved_area + 2 * w * h > Self::MAX_AREA {
                continue;
            }
            let a = self.next as u16;
            self.next += 2;
            self.total_area += 2 * w * h;
            self.per_window[wid].push(OidPair {
                w,
                h,
                a,
                b: a + 1,
                use_b: false,
            });
        }
    }

    /// 切到「每窗口一对定尺寸 oid」模式。
    ///
    /// # 为什么要有这个模式
    ///
    /// 默认策略是按内容尺寸精确分档：每出现一种新尺寸就开一对 oid，位图裁得
    /// 紧、解码量最小。代价是**一个 Epoch 里会攒出几十个槽**，实测
    /// GUOPEI.JT 峰值用到 60 个 oid、30 种尺寸、对象缓冲 3.39 Mpx（上限 4 Mpx
    /// 的 85%）。缓冲一旦逼近上限，`get` 就落到第 3、4 条路径上去复用别的槽，
    /// 复用顺序跟内容尺寸的变化绑在一起、毫无规律——于是某个 oid 可能在**上一
    /// 个引用它的画面还没显示出来**时就被改写。
    ///
    /// 实测这正是碟机上撕裂与像素丢失的来源。拿成熟软件的产物逐段对照
    /// （同一部片、同一时刻）：
    ///
    /// | | 参考样本 | 本编码器（精确分档） |
    /// |---|---|---|
    /// | 每 Epoch object_id 数 | 中位 1，**最大 4** | 中位 1，**最大 60** |
    /// | 每 Epoch ODS 尺寸档数 | **最大 2** | **最大 30** |
    /// | 对象缓冲峰值 | **2.07 Mpx** | **3.39 Mpx** |
    /// | 缓冲改写重叠 >100 ms | **0 处** | **254 处**（其中 206 处 ≥500 ms） |
    ///
    /// 参考样本全片只用 oid 0 与 2（两窗口时再加 1、3），**逐帧严格交替**，
    /// 每个 ODS 都是同一个尺寸。重叠它也有 4000 多处，但**全部浅于 100 ms**
    /// ——那只是双缓冲正常的流水线重叠。而本编码器虽然只有 344 处，却有 206
    /// 处深达 500 ms 以上：对象在它要显示的画面之前半秒就被销毁了，画出来
    /// 必然是错的。
    ///
    /// # 代价与它为什么可接受
    ///
    /// 定尺寸槽要按「该窗口在本 Epoch 内最大的内容框」来开，于是每帧都按这个
    /// 尺寸解码，解码像素量约为精确分档的 9 倍（实测全片 0.31 → 2.79 Gpx，
    /// 文件从 108 MB 涨到 134 MB，与参考样本的 134 MB 一致）。
    ///
    /// 这在**宽松（仅 SUP）**路径上不构成问题：那条路径本来就不为了满足
    /// Scenarist 的解码顺序而丢 DS（见 `enforce_decode_order` 的 `strict`
    /// 分支），解码预算超了也只是让解码期与显示期重叠——参考样本自己就是
    /// 这么干的（解码时序 310%、DTS 倒退），碟机照样播得很好。
    ///
    /// 严格（PES+MUI → Scenarist）路径**不能**用这个模式：那里解码放不下是
    /// 要丢 DS 的，9 倍解码量会丢掉大量帧。
    pub fn set_single_slot(&mut self) {
        self.single_slot = true;
    }

    /// 该窗口还剩多少可用的 oid 组（规划时用来分配配额）。
    pub fn groups_left(&self) -> usize {
        (Self::MAX_OIDS.saturating_sub(self.next)) / 2
    }

    /// 面积预算上限（规划时用来分配配额）。
    pub const fn max_area() -> usize {
        Self::MAX_AREA
    }

    /// 预分配窗口 `wid` 的全局最大兜底组（须在编码前调用一次）。
    ///
    /// 尺寸应取该窗口所有对象的 bbox 最大值（含 8x8 下限与窗口上限），
    /// 保证任何对象都能完整装入兜底槽。
    ///
    /// # 预算不够时降级成单槽
    ///
    /// 兜底组按定义是"一对满尺寸槽"，也就是该窗口最大对象的 **2 倍**面积。
    /// 两窗口的整屏素材（1920×1080 拆成上下两个 1920×540）因此要
    /// `4 × 1920 × 540 = 4.15 Mpx`，直接越过 4 MiB 的对象缓冲硬上限——
    /// 解码器会崩，Scenarist 导入也会报错。而这两个槽里装的往往**是同一张
    /// 位图**（调色板动画只会重发 PDS，不是 ODS）。
    ///
    /// 所以这里按预算决定：装不下一对就只留一个 id（`a == b`），写入时原地
    /// 覆盖。代价是这一窗口失去双缓冲——如果位图逐帧都在变，正在显示的那份
    /// 可能被改到一半（撕裂）。但另一条路是缓冲溢出，那是硬失败；两害相权
    /// 取轻，并且会 WARN 出来让人看见。
    pub fn set_fallback(&mut self, wid: usize, w: usize, h: usize) {
        if let Some(fb) = &mut self.fallback[wid] {
            // 已有兜底组：只允许扩展（更大对象出现时）
            let nw = fb.w.max(w);
            let nh = fb.h.max(h);
            if nw != fb.w || nh != fb.h {
                let doubled = fb.a != fb.b;
                let mult = if doubled { 2 } else { 1 };
                self.reserved_area = self
                    .reserved_area
                    .saturating_sub(mult * fb.w * fb.h)
                    .saturating_add(mult * nw * nh);
                fb.w = nw;
                fb.h = nh;
            }
            return;
        }
        // 双缓冲优先；预算装不下一对就降成单槽
        let free = Self::MAX_AREA.saturating_sub(self.total_area + self.reserved_area);
        let doubled = 2 * w * h <= free && self.next + 2 <= Self::MAX_OIDS;
        let a = self.next as u16;
        let b = if doubled { a + 1 } else { a };
        self.next += if doubled { 2 } else { 1 };
        self.reserved_area += if doubled { 2 * w * h } else { w * h };
        if !doubled {
            log::warn!(
                "窗口 {wid} 的兜底对象槽降级为单缓冲（{w}×{h}）：双缓冲还要 {} Kpx，\
                 对象缓冲预算只剩 {} Kpx。该窗口的位图若逐帧变化，可能出现一帧撕裂；\
                 不降级则是解码器对象缓冲溢出（导入会被拒）",
                2 * w * h / 1000,
                free / 1000
            );
        }
        self.fallback[wid] = Some(OidPair {
            w,
            h,
            a,
            b,
            use_b: false,
        });
    }

    /// 为 (wid, w, h) 分配/复用 oid。
    ///
    /// 返回 (oid, 实际 w, 实际 h)：回退复用时实际尺寸为已分配槽的尺寸
    /// （≥ 请求值），调用方须据此编码 ODS 并同步 `node.slots`。
    pub fn get(&mut self, wid: usize, w: usize, h: usize) -> (u16, usize, usize) {
        let size = w * h;
        // 单槽模式：直接走兜底组，一对 oid 严格交替（见 [`Self::set_single_slot`]）
        if self.single_slot {
            return self.take_fallback(wid, w, h);
        }
        let pairs = &mut self.per_window[wid];
        // 1) 尺寸完全匹配 → 双缓冲交替复用（最理想，无浪费）
        if let Some(p) = pairs.iter_mut().find(|p| p.w == w && p.h == h) {
            p.use_b = !p.use_b;
            return if p.use_b {
                (p.b, p.w, p.h)
            } else {
                (p.a, p.w, p.h)
            };
        }
        // 2) 预算充足 → 分配新组（扣除兜底预留面积）
        let can_alloc = self.next + 2 <= Self::MAX_OIDS
            && self.total_area + self.reserved_area + 2 * size <= Self::MAX_AREA;
        if can_alloc {
            let a = self.next as u16;
            let b = a + 1;
            self.next += 2;
            self.total_area += 2 * size;
            pairs.push(OidPair {
                w,
                h,
                a,
                b,
                use_b: false,
            });
            return (a, w, h);
        }
        // 3) 预算耗尽 → 回退复用"能完整容纳该对象"的最小精确槽（不截断、不新增）
        if let Some(p) = pairs
            .iter_mut()
            .filter(|p| p.w >= w && p.h >= h)
            .min_by_key(|p| p.w * p.h)
        {
            p.use_b = !p.use_b;
            return if p.use_b {
                (p.b, p.w, p.h)
            } else {
                (p.a, p.w, p.h)
            };
        }
        // 4) 兜底：复用全局最大兜底组（不新增槽，杜绝尺寸递增时缓冲槽无限累积）。
        self.take_fallback(wid, w, h)
    }

    /// 取兜底组的下一个 oid（严格交替）。
    ///
    /// 兜底槽**必须**装得下任何请求——同一个 object_id 的尺寸不可变，所以这里
    /// 没有"临时放大"这个选项，返回一个偏小的槽就是直接把内容裁掉。调用方
    /// （`convert` 里的 `set_fallback`）负责按对象活跃期 bbox 的上界来定尺寸；
    /// 这条断言把那个契约钉死，免得两边再次悄悄漂移。
    fn take_fallback(&mut self, wid: usize, w: usize, h: usize) -> (u16, usize, usize) {
        let fb = self.fallback[wid]
            .as_mut()
            .expect("convert 前必须调用 set_fallback");
        debug_assert!(
            fb.w >= w && fb.h >= h,
            "兜底槽 {}x{} 装不下请求的 {}x{}，内容会被裁切",
            fb.w,
            fb.h,
            w,
            h
        );
        fb.use_b = !fb.use_b;
        let (ow, oh) = (fb.w, fb.h);
        if fb.use_b {
            (fb.b, ow, oh)
        } else {
            (fb.a, ow, oh)
        }
    }
}

/// 把一个窗口需要的全部槽尺寸**离线规划**成不超过 `max_groups` 个档位。
///
/// # 为什么要离线规划
///
/// 边走边分配对**增长型**特效必然失效：每次内容变大都没有更大的槽可复用，
/// 只能开新组；oid 上限（30 组）十几步就用光，之后所有对象——包括只有一两万
/// 像素的小对象——统统回落到兜底槽（= Epoch 内最大对象）。实测 chseng
/// 59.94fps 的热点段：兜底触发 582 次、新组只有 28 个，单帧解码量因此从约
/// 13 万像素涨到 54 万，是每帧预算 266,933 的 2.3 倍，只能靠丢帧兜。
///
/// 而所有槽尺寸在编码前就已确定（`shape_stream` 算完 `node.slots` 之后），
/// 完全可以先看全局再决定档位。
///
/// # 目标函数
///
/// 直接最小化 **Σ(每帧实际计费的槽面积)**——这正是解码预算的消耗量。
/// 贪心：先放一个能覆盖所有尺寸的档（逐维最大），然后每轮加入"能让总面积
/// 降得最多"的候选档，直到 oid 或缓冲预算用尽、或者已经没有收益。
///
/// 早先试过"按面积排序切段、每段取逐维最大"，那是错的：宽高不同步变化时，
/// `215x215` 和 `337x391` 落进同一段，代表尺寸会把前者撑大 2.9 倍。按目标函数
/// 直接贪心没有这个问题。
///
/// `sizes` **带重复**：出现次数就是该尺寸的权重，高频尺寸自然更值得单开一档。
/// 返回的档位按面积升序，调用方取"能装下且最小"的那一档。
/// 试过在目标里给"超出单帧预算的部分"加权（想直接压住越线的帧），实测更差：
/// `huge` 形态没改善，`grow` 反而从 28 涨到 38 个丢弃。纯粹最小化总计费面积
/// 才是稳的——越线与否由后续的解码顺序模拟决定，不是逐帧独立的阈值问题。
pub fn plan_slots(
    sizes: &[(usize, usize)],
    max_groups: usize,
    max_area: usize,
) -> Vec<(usize, usize)> {
    if sizes.is_empty() || max_groups == 0 {
        return Vec::new();
    }
    // 去重并统计权重
    let mut sorted = sizes.to_vec();
    sorted.sort_unstable();
    let mut kinds: Vec<((usize, usize), usize)> = Vec::new();
    for sz in sorted {
        match kinds.last_mut() {
            Some((k, c)) if *k == sz => *c += 1,
            _ => kinds.push((sz, 1)),
        }
    }
    // 档位够用就一档一个尺寸，零浪费
    let all_area: usize = kinds.iter().map(|&((w, h), _)| 2 * w * h).sum();
    if kinds.len() <= max_groups && all_area <= max_area {
        let mut v: Vec<(usize, usize)> = kinds.iter().map(|&(k, _)| k).collect();
        v.sort_unstable_by_key(|&(w, h)| (w * h, w, h));
        return v;
    }

    let fits = |r: (usize, usize), s: (usize, usize)| r.0 >= s.0 && r.1 >= s.1;
    let area = |r: (usize, usize)| r.0 * r.1;

    // 起点：一个覆盖全部的档（否则会有尺寸无处安放）
    let root = (
        kinds.iter().map(|&((w, _), _)| w).max().unwrap(),
        kinds.iter().map(|&((_, h), _)| h).max().unwrap(),
    );
    let mut reps = vec![root];
    let mut used_area = 2 * area(root);
    // best[i]：第 i 种尺寸当前会被计费的槽面积
    let mut best: Vec<usize> = vec![area(root); kinds.len()];

    while reps.len() < max_groups {
        let mut pick: Option<((usize, usize), usize, Vec<usize>)> = None;
        for &(cand, _) in &kinds {
            if reps.contains(&cand) || used_area + 2 * area(cand) > max_area {
                continue;
            }
            let ca = area(cand);
            let mut gain = 0usize;
            for (i, &(sz, cnt)) in kinds.iter().enumerate() {
                if fits(cand, sz) && ca < best[i] {
                    gain += cnt * (best[i] - ca);
                }
            }
            if gain > 0 && pick.as_ref().is_none_or(|(_, g, _)| gain > *g) {
                pick = Some((cand, gain, Vec::new()));
            }
        }
        let Some((cand, _, _)) = pick else { break };
        let ca = area(cand);
        for (i, &(sz, _)) in kinds.iter().enumerate() {
            if fits(cand, sz) && ca < best[i] {
                best[i] = ca;
            }
        }
        used_area += 2 * ca;
        reps.push(cand);
    }
    reps.sort_unstable_by_key(|&(w, h)| (w * h, w, h));
    reps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_same_size_alternates() {
        let mut a = OidAllocator::new(1);
        let (o1, w1, h1) = a.get(0, 100, 50);
        let (o2, w2, h2) = a.get(0, 100, 50);
        assert_eq!((w1, h1), (100, 50));
        assert_eq!((w2, h2), (100, 50));
        assert_ne!(o1, o2, "同一尺寸应双缓冲交替");
        let (o3, _, _) = a.get(0, 100, 50);
        assert_eq!(o3, o1, "第三次应回到第一个 oid");
    }

    /// 尺寸差得远的对象各自成组；差得近的**故意**复用同一个槽。
    ///
    /// 预算充足时不做任何"凑合复用"：档位由 [`plan_slots`] 在编码前统一规划，
    /// 运行时只负责按规划取槽。
    #[test]
    fn test_distinct_sizes_get_own_groups() {
        let mut a = OidAllocator::new(1);
        let (o1, _, _) = a.get(0, 600, 400); // 240,000 px
        let (o2, w2, h2) = a.get(0, 100, 100); // 10,000 px
        // 预算充足时每个尺寸各自成组，零浪费
        assert_ne!(o1, o2);
        assert_eq!((w2, h2), (100, 100), "浪费过大时应另开精确档");

        // 同一尺寸双缓冲交替
        let (o3, _, _) = a.get(0, 600, 400);
        assert_ne!(o3, o1, "同尺寸第二次应换到另一个 oid");
        let (o4, _, _) = a.get(0, 600, 400);
        assert_eq!(o4, o1, "第三次回到第一个");
    }

    /// 组数或面积预算耗尽后，**优先复用能装下的最小已有槽**，而不是直接
    /// 掉到兜底槽——兜底槽是 Epoch 内最大对象，动辄贵好几倍。
    #[test]
    fn test_reuses_smallest_fitting_slot_when_budget_is_gone() {
        let mut a = OidAllocator::new(1);
        a.set_fallback(0, 1385, 391);
        // 先把组数耗光
        for i in 0..40 {
            a.get(0, 100 + i * 7, 100 + i * 3);
        }
        // 再要一个小对象：应当落到某个能装下它的精确槽，而不是 1385x391
        let (_, w, h) = a.get(0, 120, 110);
        assert!(w >= 120 && h >= 110, "槽必须装得下");
        assert_ne!((w, h), (1385, 391), "不该直接掉到兜底槽");
        assert!(w * h < 1385 * 391 / 2, "应当明显小于兜底槽，实际 {w}x{h}");
    }

    /// 逐帧变化的特效不能把 oid 组耗光。
    ///
    /// 这是 chseng（59.94fps）热点段的形态：内容框每帧缩约 7%，一百多帧走出
    /// 几十个不同尺寸。若每个尺寸都开一组，30 组十几帧就用光，剩下的全部落到
    /// 兜底槽——单帧解码量从 13 万像素涨到 54 万，只能靠丢帧兜。
    #[test]
    fn test_shrinking_effect_does_not_exhaust_groups() {
        let mut a = OidAllocator::new(1);
        a.set_fallback(0, 1385, 391);
        let (mut w, mut h) = (400usize, 400usize);
        let mut fallback_hits = 0;
        for _ in 0..120 {
            let (_, gw, gh) = a.get(0, w, h);
            // 拿到兜底槽 = 该帧要按 1385x391 计费
            if (gw, gh) == (1385, 391) {
                fallback_hits += 1;
            }
            w = w * 96 / 100;
            h = h * 96 / 100;
            if w < 8 || h < 8 {
                break;
            }
        }
        assert_eq!(fallback_hits, 0, "缩小型特效不该触发兜底槽");
    }

    /// 兜底槽必须受面积预算约束。
    ///
    /// 兜底组按定义是一对**满尺寸**槽。整屏素材会被拆成上下两个窗口
    /// （1920×540 各一），两窗口各要一对就是 `4 × 1920 × 540 ≈ 4.15 Mpx`，
    /// 越过对象缓冲上限——解码器崩、Scenarist 导入直接拒。
    ///
    /// 而这两个槽里装的常常**是同一张位图**（调色板动画只重发 PDS）。所以
    /// 预算装不下一对时只留一个 id：写入原地覆盖，换来缓冲不溢出。
    #[test]
    fn test_fallback_respects_area_budget() {
        const MB4: usize = 4_000_000;
        let (w, h) = (1920usize, 540usize); // 单窗口半屏
        let mut a = OidAllocator::new(2);
        a.set_fallback(0, w, h);
        a.set_fallback(1, w, h);

        // 两窗口的兜底槽加起来不能越过上限——这正是整屏淡入会踩的坑
        assert!(
            a.reserved_area <= OidAllocator::max_area(),
            "兜底预留 {} Kpx 超过预算 {} Kpx",
            a.reserved_area / 1000,
            OidAllocator::max_area() / 1000
        );
        assert!(a.reserved_area <= MB4);

        // 降级出来的窗口取到的两个 id 必须相同（单槽原地覆盖）
        let (o1, _, _) = a.get(1, w, h);
        let (o2, _, _) = a.get(1, w, h);
        assert_eq!(o1, o2, "预算不足的窗口应退化为单缓冲");
        let (o3, _, _) = a.get(0, w, h);
        assert_ne!(o3, o1, "两个窗口仍须各用各的 id");
    }

    #[test]
    fn test_windows_are_independent() {
        let mut a = OidAllocator::new(2);
        let (o1, _, _) = a.get(0, 100, 50);
        let (o2, _, _) = a.get(1, 100, 50);
        assert_ne!(o1, o2, "不同窗口的 oid 独立分配");
    }

    #[test]
    fn test_fallback_slot_when_oid_limit_hit() {
        let mut a = OidAllocator::new(1);
        // 兜底组 = 全局最大（900x100）
        a.set_fallback(0, 900, 100);
        let mut used_oids = Vec::new();
        // 分配 29 个不同尺寸（58 个 oid，逼近 MAX_OIDS=60 上限）
        for i in 0..29 {
            let (oid, ow, oh) = a.get(0, 100 + i * 10, 50);
            used_oids.push(oid);
            assert_eq!((ow, oh), (100 + i * 10, 50), "预算内应保持精确尺寸");
        }
        // oid 数超限后：新尺寸回退到兜底组（不新增、不截断）
        let (oid, ow, oh) = a.get(0, 500, 100);
        assert_eq!((ow, oh), (900, 100), "回退应使用兜底组尺寸");
        assert!(!used_oids.contains(&oid), "回退应复用兜底组 oid");
        // 兜底组双缓冲交替
        let (oid2, _, _) = a.get(0, 520, 100);
        assert_ne!(oid, oid2, "兜底组也应双缓冲交替");
    }

    #[test]
    fn test_fallback_never_crops_larger_object() {
        let mut a = OidAllocator::new(1);
        a.set_fallback(0, 300, 150);
        // 兜底组可扩展：更大对象出现时扩到 max
        a.set_fallback(0, 500, 200);
        let (_, ow, oh) = a.get(0, 480, 180);
        assert!(ow >= 480 && oh >= 180, "兜底组必须完整容纳对象（不截断）");
    }

    /// 规划器的目标是**最小化总计费面积**，不是"尽量少开组"。
    #[test]
    fn test_plan_slots_minimises_billed_area() {
        // 大量小尺寸 + 少量大尺寸：只给 2 档时，应当留一档给高频的小尺寸，
        // 而不是把所有东西都塞进最大档
        let mut sizes: Vec<(usize, usize)> = vec![(100, 100); 50];
        sizes.extend(vec![(800, 600); 2]);
        let reps = plan_slots(&sizes, 2, usize::MAX);
        assert_eq!(reps.len(), 2);
        assert!(reps.contains(&(800, 600)), "必须有一档能装下最大的");
        assert!(reps.contains(&(100, 100)), "高频小尺寸应当单独成档");
    }

    /// 档位够用时零浪费：一个尺寸一档。
    #[test]
    fn test_plan_slots_exact_when_budget_allows() {
        let sizes = vec![(10, 10), (20, 20), (30, 30)];
        let reps = plan_slots(&sizes, 8, usize::MAX);
        assert_eq!(reps, vec![(10, 10), (20, 20), (30, 30)]);
    }

    /// 无论怎么压缩档位，**每个尺寸都必须有档装得下**——装不下就会裁掉内容。
    #[test]
    fn test_plan_slots_always_covers_every_size() {
        let sizes: Vec<(usize, usize)> = (1..40).map(|i| (i * 13, 400 - i * 5)).collect();
        for k in [1usize, 2, 3, 7, 40] {
            let reps = plan_slots(&sizes, k, usize::MAX);
            assert!(!reps.is_empty());
            assert!(reps.len() <= k.max(1));
            for &(w, h) in &sizes {
                assert!(
                    reps.iter().any(|&(rw, rh)| rw >= w && rh >= h),
                    "k={k} 时尺寸 {w}x{h} 无档可容"
                );
            }
        }
    }

    /// 面积预算收紧时档位要跟着减，但仍然全覆盖。
    #[test]
    fn test_plan_slots_respects_area_budget() {
        let sizes = vec![(100, 100), (200, 200), (400, 400)];
        // 只够放下最大那一档（双缓冲 2×160000）
        let reps = plan_slots(&sizes, 8, 2 * 400 * 400 + 10);
        assert_eq!(reps, vec![(400, 400)]);
    }

    #[test]
    fn test_plan_slots_empty_input() {
        assert!(plan_slots(&[], 8, usize::MAX).is_empty());
    }
}
