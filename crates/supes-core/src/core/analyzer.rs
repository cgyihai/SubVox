// SPDX-License-Identifier: GPL-3.0-or-later
//! 窗口分析器：逐事件分析窗口位图的相似度并构建对象链。
//!
//! 逐事件分析一个窗口内的位图：相似的连续帧融合为同一个
//! `ProspectiveObject`（一张位图 + 调色板动画），差异过大时切分新对象
//! （对应流中的一次 Acquisition）。
//!
//! 相似度判定：
//! - alpha 掩码重叠率（不重叠 = 可无冲突共存于一张位图 → 融合）
//! - 交叠区域的加窗 SSIM（灰度）与梯度 SSIM（结构变化检测），取较小者

use crate::core::geometry::Rect;
use crate::core::pgobject::ProspectiveObject;
use crate::core::plane::Plane;

/// 灰度转换（PIL convert('L') 的 Rec.601 亮度）。
fn to_gray(p: &Plane) -> Vec<f32> {
    p.data
        .iter()
        .map(|px| 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32)
        .collect()
}

/// 布尔掩码膨胀（半径 r 方形核）。
fn dilate(mask: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    let mut out = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            if mask[y * w + x] {
                let y1 = y.saturating_sub(r);
                let y2 = (y + r + 1).min(h);
                let x1 = x.saturating_sub(r);
                let x2 = (x + r + 1).min(w);
                for yy in y1..y2 {
                    for xx in x1..x2 {
                        out[yy * w + xx] = true;
                    }
                }
            }
        }
    }
    out
}

/// 3x3 盒式模糊。
fn blur3(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0f32;
            let mut cnt = 0f32;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let yy = y as i32 + dy;
                    let xx = x as i32 + dx;
                    if yy >= 0 && (yy as usize) < h && xx >= 0 && (xx as usize) < w {
                        sum += src[yy as usize * w + xx as usize];
                        cnt += 1.0;
                    }
                }
            }
            out[y * w + x] = sum / cnt;
        }
    }
    out
}

/// Sobel 梯度幅值（|gx| + |gy|，钳位 255）。
fn sobel_mag(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    if w < 3 || h < 3 {
        return out;
    }
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let s =
                |dy: i32, dx: i32| src[((y as i32 + dy) as usize) * w + (x as i32 + dx) as usize];
            let gx = -s(-1, -1) - 2.0 * s(0, -1) - s(1, -1) + s(-1, 1) + 2.0 * s(0, 1) + s(1, 1);
            let gy = -s(-1, -1) - 2.0 * s(-1, 0) - s(-1, 1) + s(1, -1) + 2.0 * s(1, 0) + s(1, 1);
            out[y * w + x] = (gx.abs() + gy.abs()).min(255.0);
        }
    }
    out
}

/// 加窗 SSIM（8x8 块，步长 4），值域 [0, 1]。
/// 在指定矩形内计算加窗 SSIM（8x8 块，步长 4），值域 [0, 1]。
fn ssim_rect(a: &[f32], b: &[f32], stride: usize, rect: Rect) -> f64 {
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    const WIN: usize = 8;
    const STEP: usize = 4;

    let w = rect.w.max(0) as usize;
    let h = rect.h.max(0) as usize;
    let ox = rect.x.max(0) as usize;
    let oy = rect.y.max(0) as usize;
    if w == 0 || h == 0 {
        return 1.0;
    }

    let mut total = 0f64;
    let mut count = 0usize;
    let y_starts: Vec<usize> = if h <= WIN {
        vec![0]
    } else {
        (0..=(h - WIN)).step_by(STEP).collect()
    };
    let x_starts: Vec<usize> = if w <= WIN {
        vec![0]
    } else {
        (0..=(w - WIN)).step_by(STEP).collect()
    };

    for &ry in &y_starts {
        for &rx in &x_starts {
            let wy = oy + ry;
            let wx = ox + rx;
            let wh = WIN.min(h - ry);
            let ww = WIN.min(w - rx);
            let n = (wh * ww) as f64;
            let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0f64, 0f64, 0f64, 0f64, 0f64);
            for y in wy..wy + wh {
                for x in wx..wx + ww {
                    let va = a[y * stride + x] as f64;
                    let vb = b[y * stride + x] as f64;
                    sa += va;
                    sb += vb;
                    saa += va * va;
                    sbb += vb * vb;
                    sab += va * vb;
                }
            }
            let ma = sa / n;
            let mb = sb / n;
            let var_a = (saa / n - ma * ma).max(0.0);
            let var_b = (sbb / n - mb * mb).max(0.0);
            let cov = sab / n - ma * mb;
            let s = ((2.0 * ma * mb + C1) * (2.0 * cov + C2))
                / ((ma * ma + mb * mb + C1) * (var_a + var_b + C2));
            total += s;
            count += 1;
        }
    }
    if count == 0 {
        1.0
    } else {
        total / count as f64
    }
}

/// CTU 递归分区的最大深度（与 SUPer CTU.MAX_DEPTH 一致）。
const CTU_MAX_DEPTH: usize = 4;

/// 预计算的比较上下文（整帧算一次，递归分区时按矩形复用）。
struct CompareCtx {
    stride: usize,
    /// 两图 alpha 均非零（内容交叠）。
    inters: Vec<bool>,
    /// 两图 alpha 均为零（共同空白）。
    inters_inv: Vec<bool>,
    /// 交叠掩码膨胀后的比较区。
    mask: Vec<bool>,
    /// 任一图有内容（用于寻找分区间隙）。
    union: Vec<bool>,
    /// 掩码内的灰度与梯度图。
    gray_a: Vec<f32>,
    gray_b: Vec<f32>,
    edge_a: Vec<f32>,
    edge_b: Vec<f32>,
}

/// 统计矩形内 `flags` 为 true 的像素数。
fn count_rect(flags: &[bool], stride: usize, rect: Rect) -> usize {
    let mut n = 0usize;
    for y in rect.y.max(0) as usize..rect.y2().max(0) as usize {
        let row =
            &flags[y * stride + rect.x.max(0) as usize..y * stride + rect.x2().max(0) as usize];
        n += row.iter().filter(|&&f| f).count();
    }
    n
}

/// 矩形内 `union` 内容的包围盒（无内容返回 None）。
fn content_bbox_in(ctx: &CompareCtx, rect: Rect) -> Option<Rect> {
    let (mut x1, mut y1) = (i32::MAX, i32::MAX);
    let (mut x2, mut y2) = (i32::MIN, i32::MIN);
    for y in rect.y..rect.y2() {
        for x in rect.x..rect.x2() {
            if ctx.union[y as usize * ctx.stride + x as usize] {
                x1 = x1.min(x);
                y1 = y1.min(y);
                x2 = x2.max(x + 1);
                y2 = y2.max(y + 1);
            }
        }
    }
    if x1 == i32::MAX {
        None
    } else {
        Some(Rect::from_coords(x1, y1, x2, y2))
    }
}

/// 在矩形内寻找一次有效的二分：沿内容的最大空白间隙切开。
///
/// 对应 SUPer `CTU._get_layout` + `_validate_layout`：只有当切分后两块
/// 的内容包围盒总面积显著小于原区域时才认为切分有效（深度越大要求越严）。
fn find_split(ctx: &CompareCtx, rect: Rect, depth: usize) -> Option<(Rect, Rect)> {
    if rect.w < 16 || rect.h < 16 {
        return None;
    }

    // 行/列占用
    let mut row_used = vec![false; rect.h as usize];
    let mut col_used = vec![false; rect.w as usize];
    for y in 0..rect.h {
        for x in 0..rect.w {
            if ctx.union[(rect.y + y) as usize * ctx.stride + (rect.x + x) as usize] {
                row_used[y as usize] = true;
                col_used[x as usize] = true;
            }
        }
    }

    // 找最长的内部空白游程（不含首尾），返回其中点
    let longest_gap = |used: &[bool]| -> Option<usize> {
        let mut best_len = 0usize;
        let mut best_mid = 0usize;
        let mut run_start: Option<usize> = None;
        for (i, &u) in used.iter().enumerate() {
            match (u, run_start) {
                (false, None) => run_start = Some(i),
                (true, Some(st)) => {
                    if st > 0 && i - st > best_len {
                        best_len = i - st;
                        best_mid = (st + i) / 2;
                    }
                    run_start = None;
                }
                _ => {}
            }
        }
        if best_len > 0 { Some(best_mid) } else { None }
    };

    let mut best: Option<(Rect, Rect, i64)> = None;
    let mut consider = |r1: Rect, r2: Rect| {
        let (b1, b2) = (content_bbox_in(ctx, r1), content_bbox_in(ctx, r2));
        if let (Some(b1), Some(b2)) = (b1, b2) {
            let area = b1.area() + b2.area();
            if best.is_none() || area < best.as_ref().unwrap().2 {
                best = Some((b1, b2, area));
            }
        }
    };

    if let Some(m) = longest_gap(&row_used) {
        let cut = rect.y + m as i32;
        consider(
            Rect::from_coords(rect.x, rect.y, rect.x2(), cut),
            Rect::from_coords(rect.x, cut, rect.x2(), rect.y2()),
        );
    }
    if let Some(m) = longest_gap(&col_used) {
        let cut = rect.x + m as i32;
        consider(
            Rect::from_coords(rect.x, rect.y, cut, rect.y2()),
            Rect::from_coords(cut, rect.y, rect.x2(), rect.y2()),
        );
    }

    let (b1, b2, area) = best?;
    // 收益门槛：深度越大越苛刻（SUPer: 0.9 - depth/13）
    let gain_limit = 0.9 - depth as f64 / 13.0;
    if rect.area() > 0 && (area as f64 / rect.area() as f64) < gain_limit {
        Some((b1, b2))
    } else {
        None
    }
}

/// 单个区域的相似度代价：返回 ((score, cross), 面积权重)。
///
/// 对应 SUPer `CTU.get_region_cost`：完全一致的区域权重打 0.325 折，
/// 以免大片未变化的背景把局部差异稀释掉。
fn region_cost(ctx: &CompareCtx, rect: Rect) -> ((f64, f64), f64) {
    let area = rect.area().max(1) as f64;
    let inters_area = count_rect(&ctx.inters, ctx.stride, rect);
    let inv_area = count_rect(&ctx.inters_inv, ctx.stride, rect);

    // 无交叠：两图内容互不冲突，可共存于同一位图
    if inters_area == 0 {
        return ((1.0, 1.0), area * 0.325);
    }
    let _overlap = (inters_area + inv_area) as f64 / area;

    let cross = count_rect(&ctx.mask, ctx.stride, rect) as f64 / area;
    let s_gray = ssim_rect(&ctx.gray_a, &ctx.gray_b, ctx.stride, rect);
    let s_edge = ssim_rect(&ctx.edge_a, &ctx.edge_b, ctx.stride, rect);
    let score = s_gray.min(s_edge);

    let coeff = if score >= 1.0 && cross >= 1.0 {
        0.325
    } else {
        1.0
    };
    ((score, cross), area * coeff)
}

/// 递归求解区域代价列表（对应 SUPer `CTU._get_score`）。
fn ctu_scores(ctx: &CompareCtx, rect: Rect, depth: usize, out: &mut Vec<((f64, f64), f64)>) {
    if depth < CTU_MAX_DEPTH
        && let Some((r1, r2)) = find_split(ctx, rect, depth)
    {
        ctu_scores(ctx, r1, depth + 1, out);
        ctu_scores(ctx, r2, depth + 1, out);
        return;
    }
    out.push(region_cost(ctx, rect));
}

/// 比较合成位图与当前帧，返回相似度评分。
///
/// 采用递归 CTU 分区（移植 SUPer `CTU`）：按内容的空白间隙把画面切成
/// 若干区域分别评分，再按面积加权合并。相比整幅算一个 SSIM，局部的小幅
/// 内容变化不会被大片未变化区域稀释，融合/切分的判断更准确。
///
/// 返回 (score, cross_percentage)。
pub fn compare_planes(composite: &Plane, current: &Plane) -> (f64, f64) {
    debug_assert_eq!(composite.w, current.w);
    debug_assert_eq!(composite.h, current.h);
    let w = composite.w;
    let h = composite.h;
    let n = w * h;

    let mut inters = vec![false; n];
    let mut inters_inv = vec![false; n];
    let mut union = vec![false; n];
    let mut any_inters = false;
    for i in 0..n {
        let a = composite.data[i][3] != 0;
        let b = current.data[i][3] != 0;
        if a && b {
            inters[i] = true;
            any_inters = true;
        } else if !a && !b {
            inters_inv[i] = true;
        }
        union[i] = a || b;
    }

    // 完全无交叠：内容可无冲突共存于同一位图 → 直接判定为可融合
    if !any_inters {
        return (1.0, 1.0);
    }

    let mask = dilate(&inters, w, h, 2);
    let ga = to_gray(composite);
    let gb = to_gray(current);
    let ea = sobel_mag(&blur3(&ga, w, h), w, h);
    let eb = sobel_mag(&blur3(&gb, w, h), w, h);
    let apply = |src: &[f32]| -> Vec<f32> {
        src.iter()
            .zip(mask.iter())
            .map(|(&v, &m)| if m { v } else { 0.0 })
            .collect()
    };
    let ctx = CompareCtx {
        stride: w,
        gray_a: apply(&ga),
        gray_b: apply(&gb),
        edge_a: apply(&ea),
        edge_b: apply(&eb),
        inters,
        inters_inv,
        mask,
        union,
    };

    let mut costs: Vec<((f64, f64), f64)> = Vec::new();
    ctu_scores(&ctx, Rect::new(0, 0, w as i32, h as i32), 0, &mut costs);

    let sum_area: f64 = costs.iter().map(|c| c.1).sum();
    if sum_area <= 0.0 {
        return (1.0, 1.0);
    }
    let score: f64 = costs.iter().map(|c| c.1 * c.0.0).sum::<f64>() / sum_area;
    let cross: f64 = costs.iter().map(|c| c.1 * c.0.1).sum::<f64>() / sum_area;
    (score, cross)
}

/// 窗口分析器：迭代式帧融合状态机。
///
/// 逐帧喂入（[`Self::push`]），内部累积一个"合成图"；当新帧与合成图差异过大
/// 时吐出一个 [`ProspectiveObject`] 并重新起算。对象边界即流中 Acquisition 的
/// 候选位置——切得太碎会逐帧重传位图（撑爆解码预算），切得太粗会让调色板链的
/// 颜色序列超出 255 上限（边缘被合并掉）。
pub struct WindowAnalyzer {
    /// SSIM 融合阈值，由分辨率插值得出（见 `epoch_encoder` 的 `ssim_threshold`）。
    ssim_threshold: f64,
    /// 阈值微调（`tuning::SSIM_TOL` 换算而来，当前恒为 0）。
    ssim_offset: f64,
    /// 当前对象的合成图：链内所有帧按 alpha 叠加的结果。
    ///
    /// 用合成图而非"上一帧"做比较，是为了让淡入这类**逐帧微变**的序列能一路
    /// 融合下去——与上一帧比每步都很像，累积起来却已面目全非；与合成图比才
    /// 反映"这一帧能不能装进同一张位图"。
    compo: Option<Plane>,
    /// 链内每帧是否有可见内容（供 `ProspectiveObject` 判定活跃期）。
    mask: Vec<bool>,
    /// 链内每帧的内容包围盒（窗口相对坐标）。
    containers: Vec<Rect>,
    /// 最近一帧的内容包围盒；本帧全透明时沿用它，避免包围盒塌成 0。
    last_container: Option<Rect>,
    /// 链尾连续多少帧没有内容。收尾时要把这段裁掉，否则对象的活跃期会
    /// 拖到一段空白上，白白占着缓冲槽。
    unseen: usize,
    /// 本对象起始的全局事件序号。
    f_start: usize,
    /// 已喂入的事件数（全局序号计数器）。
    event_cnt: usize,
}

impl WindowAnalyzer {
    /// `ssim_threshold` 越高越容易切分新对象（位图更新更勤、码率更高）；
    /// `ssim_offset` 是它的微调量。
    pub fn new(ssim_threshold: f64, ssim_offset: f64) -> Self {
        Self {
            ssim_threshold,
            ssim_offset,
            compo: None,
            mask: Vec::new(),
            containers: Vec::new(),
            last_container: None,
            unseen: 0,
            f_start: 0,
            event_cnt: 0,
        }
    }

    /// 收尾当前链，产出一个 [`ProspectiveObject`]。
    ///
    /// 会先裁掉链尾那段连续无内容的帧（`unseen`）：留着它们只会让对象的活跃期
    /// 拖长，白占一个缓冲槽，而画面上什么都没有。裁完若一帧可见内容都不剩，
    /// 说明这段本就是空的，返回 `None`。
    fn generate_object(&mut self) -> Option<ProspectiveObject> {
        if self.mask.is_empty() {
            return None;
        }
        let compo = self.compo.as_ref()?;
        let bbox = compo.content_bbox()?;
        let mut mask = std::mem::take(&mut self.mask);
        let mut containers = std::mem::take(&mut self.containers);
        if self.unseen > 0 {
            let keep = mask.len().saturating_sub(self.unseen);
            mask.truncate(keep);
            containers.truncate(keep);
        }
        if mask.is_empty() || !mask.iter().any(|&m| m) {
            return None;
        }
        Some(ProspectiveObject::new(self.f_start, mask, containers, bbox))
    }

    /// 输入一帧（None 表示流结束，flush 剩余对象）。
    ///
    /// `rflag`：周期性重绘标志，强制切分新对象。
    /// 返回完结的 ProspectiveObject（如有）。
    pub fn push(&mut self, rgba: Option<&Plane>, rflag: bool) -> Option<ProspectiveObject> {
        let Some(rgba) = rgba else {
            // 流结束：flush
            let pgo = self.generate_object();
            self.mask.clear();
            self.containers.clear();
            return pgo;
        };

        let mut pgo_yield = None;
        let has_content = rgba.has_content();

        if has_content || !self.mask.is_empty() {
            if self.mask.is_empty() {
                self.f_start = self.event_cnt;
            }

            if has_content {
                self.last_container = rgba.content_bbox();
            }
            let event_container = self.last_container.unwrap_or(Rect::new(0, 0, 1, 1));

            let (score, cross) = if !rflag {
                if !self.mask.is_empty() && has_content {
                    compare_planes(self.compo.as_ref().unwrap(), rgba)
                } else {
                    (1.0, 1.0)
                }
            } else if has_content {
                (0.0, 1.0) // 强制新对象
            } else {
                (1.0, 1.0)
            };

            let t = self.ssim_threshold;
            let thr =
                (t + (1.0 - t) * (1.0 - cross) - 0.008333 * (1.0 - self.ssim_offset)).min(1.0);
            let fuse = score >= thr;

            log::trace!(
                "帧分析: score={:.5} cross={:.5} fuse={}",
                score,
                cross,
                fuse
            );

            if fuse {
                // 融合到当前对象
                match self.compo.as_mut() {
                    Some(c) => c.alpha_composite(rgba),
                    None => self.compo = Some(rgba.clone()),
                }
                self.mask.push(has_content);
                self.containers.push(event_container);
            } else {
                debug_assert!(has_content, "新对象必须有可见内容");
                pgo_yield = self.generate_object();
                self.mask = vec![has_content];
                self.containers = vec![event_container];
                self.f_start = self.event_cnt;
                self.compo = Some(rgba.clone());
            }
            self.unseen = if has_content { 0 } else { self.unseen + 1 };
        }
        self.event_cnt += 1;
        pgo_yield
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_with_rect(w: usize, h: usize, r: Rect, color: [u8; 4]) -> Plane {
        let mut p = Plane::new(w, h);
        for y in r.y.max(0) as usize..(r.y2() as usize).min(h) {
            for x in r.x.max(0) as usize..(r.x2() as usize).min(w) {
                p.set(x, y, color);
            }
        }
        p
    }

    #[test]
    fn test_fade_chain_fuses() {
        // 淡入：同形状不同 alpha → 应融合为一个对象
        let mut wa = WindowAnalyzer::new(0.986, 0.0);
        let r = Rect::new(8, 8, 32, 16);
        for a in [32u8, 96, 160, 255] {
            let f = frame_with_rect(64, 32, r, [220, 220, 220, a]);
            assert!(wa.push(Some(&f), false).is_none(), "淡入链不应切分");
        }
        let pgo = wa.push(None, false).expect("应产出一个对象");
        assert_eq!(pgo.f, 0);
        assert_eq!(pgo.mask.len(), 4);
        assert!(pgo.mask.iter().all(|&m| m));
    }

    #[test]
    fn test_content_change_splits() {
        let mut wa = WindowAnalyzer::new(0.986, 0.0);
        // 第一段：左侧方块
        let f1 = frame_with_rect(64, 32, Rect::new(2, 2, 20, 20), [255, 255, 255, 255]);
        assert!(wa.push(Some(&f1), false).is_none());
        assert!(wa.push(Some(&f1), false).is_none());
        // 第二段：同位置完全不同的纹理（棋盘格）→ 应切分
        let mut f2 = Plane::new(64, 32);
        for y in 2..22 {
            for x in 2..22 {
                if (x + y) % 2 == 0 {
                    f2.set(x, y, [0, 0, 0, 255]);
                }
            }
        }
        let pgo = wa.push(Some(&f2), false);
        assert!(pgo.is_some(), "内容突变应切分新对象");
        let pgo = pgo.unwrap();
        assert_eq!(pgo.f, 0);
        assert_eq!(pgo.mask.len(), 2);
    }

    #[test]
    fn test_rflag_forces_split() {
        let mut wa = WindowAnalyzer::new(0.986, 0.0);
        let f = frame_with_rect(64, 32, Rect::new(2, 2, 20, 20), [255, 255, 255, 255]);
        assert!(wa.push(Some(&f), false).is_none());
        let pgo = wa.push(Some(&f), true);
        assert!(pgo.is_some(), "rflag 应强制切分");
    }
}
