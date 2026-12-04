// SPDX-License-Identifier: GPL-3.0-or-later
//! 调色板动画求解器。
//!
//! 核心思想：一段连续帧（动画链）里，每个像素在时间轴上有一个"颜色序列"。
//! 序列相同的像素共享同一个调色板索引。这样整条动画只需要**一张位图**
//! （ODS 只发一次），每帧只发一个小的调色板差分（PDS，几百字节）。
//! 淡入淡出、卡拉OK 变色等特效因此变成纯调色板更新，
//! 硬件解码器逐帧解码毫无压力——这是碟机上流畅播放特效的关键。

use crate::core::pal::PalMap;
use crate::core::plane::Plane;
use crate::image::ColorMatrix;
use crate::image::palette::rgba_to_ycrcba;
use crate::pgs::segment::PaletteEntry;
use anyhow::{Context, Result};
use std::collections::HashMap;

/// 求解结果：单张位图 + 每帧调色板差分链。
pub struct SolveResult {
    /// 位图（与输入帧同尺寸），值为最终调色板索引（含 first_index 偏移，0 = 透明）。
    pub bitmap: Vec<u8>,
    /// 每帧调色板（帧 0 为完整调色板，之后为差分）。
    pub palettes: Vec<PalMap>,
    /// 本链相对**源像素**的重建误差（0-255，各通道最大绝对差的 P99）。
    ///
    /// 一条链只发一张位图，逐像素的"颜色序列"被限制在 255 条之内。序列一旦
    /// 溢出就要向最近邻合并，抗锯齿边缘那些只出现几次的过渡色首当其冲。
    /// 这个指标量化的正是那部分损失，供调用方决定是否断链改发整帧。
    pub err_p99: u8,
}

/// 计算链的重建误差 P99（各通道最大绝对差），只统计源里非全透明的像素。
fn chain_error_p99(frames: &[Plane], bitmap: &[u8], cluts: &[Vec<[u8; 4]>]) -> u8 {
    let mut hist = [0u32; 256];
    let mut n = 0u64;
    for (t, f) in frames.iter().enumerate() {
        for (i, src) in f.data.iter().enumerate() {
            let id = bitmap[i] as usize;
            let Some(seq) = cluts.get(id) else { continue };
            let got = seq[t];
            if src[3] == 0 && got[3] == 0 {
                continue;
            }
            // 颜色差按 alpha 加权：全透明像素的 RGB 不可见，不该计入
            let a = src[3].max(got[3]) as u32;
            let mut d = (src[3] as i32 - got[3] as i32).unsigned_abs();
            for c in 0..3 {
                let cd = (src[c] as i32 - got[c] as i32).unsigned_abs() * a / 255;
                d = d.max(cd);
            }
            hist[d.min(255) as usize] += 1;
            n += 1;
        }
    }
    if n == 0 {
        return 0;
    }
    let cut = (n as f64 * 0.99) as u64;
    let mut acc = 0u64;
    for (d, &c) in hist.iter().enumerate() {
        acc += c as u64;
        if acc >= cut {
            return d as u8;
        }
    }
    255
}

/// 对单帧做 libimagequant 量化，返回逐像素的量化后 RGBA（clut[img]）。
///
/// 仅用于单帧事件（无动画链）：此时不存在跨帧一致性需求，
/// 用满色数（不抖动）可得最佳静态画质。多帧链走
/// [`quantize_chain_shared`]（共享调色板）。
fn quantize_frame(frame: &Plane, colors: usize) -> Result<Vec<[u8; 4]>> {
    // 全透明帧直接返回（imagequant 对全透明输入可能产生空调色板）
    if !frame.has_content() {
        return Ok(vec![[0, 0, 0, 0]; frame.w * frame.h]);
    }

    let mut liq = imagequant::Attributes::new();
    let _ = liq.set_speed(4);
    let _ = liq.set_quality(0, 100);
    liq.set_max_colors(colors.min(256) as u32).ok();

    // gamma = 1.0（线性加权）而非 sRGB 默认的 0.45455。
    //
    // 默认的感知加权会把调色板槽偏向不透明的亮部，抗锯齿边缘那一圈低 alpha
    // 的过渡色因此配不到槽。字幕的可读性恰恰依赖那圈过渡色，线性加权让
    // 色表在各 alpha 层级上平均分配。实测边缘误差 0.70 → 0.64、
    // 保留色数 176 → 180（源 206）。
    let rgba: Vec<imagequant::RGBA> = frame
        .data
        .iter()
        .map(|p| imagequant::RGBA::new(p[0], p[1], p[2], p[3]))
        .collect();
    let mut img = liq
        .new_image(&rgba[..], frame.w, frame.h, 1.0)
        .context("创建 libimagequant 图像失败")?;
    let mut res = liq.quantize(&mut img).context("libimagequant 量化失败")?;
    // 关闭抖动。字幕位图的色数远小于 255 个槽，量化几乎无损，抖动带来的
    // 是纯粹的噪声：实测抗锯齿边缘的逐像素误差被抖动图案抬高，而边缘正是
    // 观感最敏感的地方。商业级正确样本的边缘同样干净（无抖动图案）。
    let _ = res.set_dithering_level(0.0);
    let (palette, pixels) = res.remapped(&mut img).context("libimagequant 重映射失败")?;

    Ok(pixels
        .iter()
        .map(|&idx| {
            let c = palette[idx as usize];
            [c.r, c.g, c.b, c.a]
        })
        .collect())
}

/// 用整条动画链构建一个共享调色板，再逐帧按该调色板重映射。
///
/// 这是动画画质的关键：若每帧各自独立量化，同一逻辑颜色会因每帧簇边界
/// 不同而落到不同的 RGBA，逐像素颜色序列随之爆炸。序列数一旦超过 255，
/// 多余序列会被强行合并到最近邻，画面出现色带与细节丢失。
///
/// 共享调色板让每帧的颜色都取自同一色表，序列只在**内容真正变化**时才
/// 增加，255 个槽位因此能用在刀刃上。
///
/// 实测（HD 渐变+抗锯齿淡入 31 帧链）：伪序列 3194 → 2461，
/// P99 像素误差 20.7 → 6.3（SUPer 为 4.0），码流 190KB → 172KB
/// （SUPer 为 904KB）。即画质接近 SUPer，码流只有其 1/5。
fn quantize_chain_shared(frames: &[Plane], colors: usize) -> Result<Vec<Vec<[u8; 4]>>> {
    // 建调色板的像素预算。超预算时**按行抽样**而非丢帧：
    // 淡入这类特效里每一帧都携带独有的 alpha 级别，整帧丢弃会让那些级别
    // 缺席色表，重映射只能就近取整 → 渐变出现台阶。按行抽样保证每一帧
    // 都对色表有贡献。
    const PALETTE_PIXEL_BUDGET: usize = 8_000_000;

    let w = frames[0].w;
    let h = frames[0].h;
    let n = frames.len();

    let budget_rows = (PALETTE_PIXEL_BUDGET / w.max(1)).max(n);
    // 每帧取多少行（至少 1 行，保证该帧颜色进入色表）
    let rows_per_frame = (budget_rows / n).clamp(1, h);
    let row_step = (h / rows_per_frame).max(1);

    let mut stack: Vec<imagequant::RGBA> = Vec::with_capacity(w * rows_per_frame * n);
    let mut stack_rows = 0usize;
    for f in frames {
        for y in (0..h).step_by(row_step).take(rows_per_frame) {
            stack.extend(
                f.data[y * w..(y + 1) * w]
                    .iter()
                    .map(|p| imagequant::RGBA::new(p[0], p[1], p[2], p[3])),
            );
            stack_rows += 1;
        }
    }

    let mut liq = imagequant::Attributes::new();
    let _ = liq.set_speed(4);
    let _ = liq.set_quality(0, 100);
    liq.set_max_colors(colors.min(256) as u32).ok();

    let mut stack_img = liq
        .new_image(&stack[..], w, stack_rows, 1.0)
        .context("创建共享调色板图像失败")?;
    let mut res = liq.quantize(&mut stack_img).context("共享调色板量化失败")?;
    // 关闭抖动：抖动图案逐帧漂移会重新引入伪序列
    let _ = res.set_dithering_level(0.0);
    drop(stack_img);
    drop(stack);

    let mut out: Vec<Vec<[u8; 4]>> = Vec::with_capacity(frames.len());
    for f in frames {
        debug_assert_eq!(f.w, w);
        debug_assert_eq!(f.h, h);
        let rgba: Vec<imagequant::RGBA> = f
            .data
            .iter()
            .map(|p| imagequant::RGBA::new(p[0], p[1], p[2], p[3]))
            .collect();
        let mut img = liq
            .new_image(&rgba[..], w, h, 1.0)
            .context("创建帧图像失败")?;
        let (palette, pixels) = res.remapped(&mut img).context("按共享调色板重映射失败")?;
        out.push(
            pixels
                .iter()
                .map(|&idx| {
                    let c = palette[idx as usize];
                    [c.r, c.g, c.b, c.a]
                })
                .collect(),
        );
    }
    Ok(out)
}

/// 求解动画链：单张位图 + 每帧 CLUT。
///
/// 返回 (bitmap, cluts)：bitmap 值 ∈ [0, n_kept)，
/// cluts[id][frame] = 该索引在该帧的 RGBA。
fn solve_sequence_fast(frames: &[Plane], colors: usize) -> Result<(Vec<u8>, Vec<Vec<[u8; 4]>>)> {
    let n = frames.len();
    assert!(n >= 1);
    let w = frames[0].w;
    let h = frames[0].h;
    let n_px = w * h;

    if n == 1 {
        // 单帧：全色数、不抖动（静态画质最优，无跨帧一致性需求）
        let q = quantize_frame(&frames[0], colors)?;
        // 用像素颜色去重构建调色板
        let mut map: HashMap<[u8; 4], usize> = HashMap::new();
        let mut cluts: Vec<Vec<[u8; 4]>> = Vec::new();
        let mut bitmap = vec![0u8; n_px];
        for (i, px) in q.iter().enumerate() {
            let id = *map.entry(*px).or_insert_with(|| {
                cluts.push(vec![*px]);
                cluts.len() - 1
            });
            // 颜色数受 colors 限制（量化器保证），这里防御性钳位
            bitmap[i] = id.min(255) as u8;
        }
        return Ok((bitmap, cluts));
    }

    // 多帧：用整条链构建**一个共享调色板**，再逐帧按同一调色板重映射。
    let quantized = quantize_chain_shared(frames, colors)?;

    // 逐像素收集颜色序列并编目（序列 → (出现次数, 首次出现顺序)）
    // 序列打包为 Vec<u8>（长度 4n）作为键
    struct SeqInfo {
        count: usize,
        order: usize,
    }
    let mut seq_occ: HashMap<Vec<u8>, SeqInfo> = HashMap::new();
    let mut px_keys: Vec<Vec<u8>> = Vec::with_capacity(n_px);
    for i in 0..n_px {
        let mut key = Vec::with_capacity(4 * n);
        for q in &quantized {
            key.extend_from_slice(&q[i]);
        }
        let next_order = seq_occ.len();
        seq_occ
            .entry(key.clone())
            .and_modify(|s| s.count += 1)
            .or_insert(SeqInfo {
                count: 1,
                order: next_order,
            });
        px_keys.push(key);
    }

    // 按出现次数降序排序（次数相同按首次出现顺序，与 Python 稳定排序一致）
    let mut seqs: Vec<(&Vec<u8>, &SeqInfo)> = seq_occ.iter().collect();
    seqs.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.1.order.cmp(&b.1.order)));

    let n_kept = seqs.len().min(colors);
    if seqs.len() > n_kept {
        log::debug!(
            "序列求解：{} 帧 / {} 个不同颜色序列 > 上限 {}，{} 个序列被合并（动画时间分辨率可能下降）",
            n,
            seqs.len(),
            n_kept,
            seqs.len() - n_kept
        );
    } else {
        log::debug!("序列求解：{} 帧 / {} 个颜色序列（无合并）", n, seqs.len());
    }
    // 序列 → 最终 ID
    let mut seq_ids: HashMap<&Vec<u8>, usize> = HashMap::with_capacity(seqs.len());
    for (rank, (key, _)) in seqs.iter().enumerate() {
        seq_ids.insert(*key, rank);
    }

    // 溢出序列重映射到最接近的保留序列（L2 距离，简化 Python 的启发式）
    let kept: Vec<&Vec<u8>> = seqs.iter().take(n_kept).map(|(k, _)| *k).collect();
    let mut remap: HashMap<usize, usize> = HashMap::new();
    for (rank, (key, _)) in seqs.iter().enumerate().skip(n_kept) {
        let mut best = 0usize;
        let mut best_d = u64::MAX;
        for (kid, kseq) in kept.iter().enumerate() {
            let mut d: u64 = 0;
            for (a, b) in key.iter().zip(kseq.iter()) {
                let diff = (*a as i64 - *b as i64).unsigned_abs();
                d += diff * diff;
                if d >= best_d {
                    break;
                }
            }
            if d < best_d {
                best_d = d;
                best = kid;
            }
        }
        remap.insert(rank, best);
    }

    // 构建位图
    let mut bitmap = vec![0u8; n_px];
    for (i, key) in px_keys.iter().enumerate() {
        let rank = seq_ids[key];
        let id = if rank < n_kept { rank } else { remap[&rank] };
        bitmap[i] = id as u8;
    }

    // 构建保留的 CLUT（n_kept × n 帧）
    let cluts: Vec<Vec<[u8; 4]>> = kept
        .iter()
        .map(|key| {
            (0..n)
                .map(|t| {
                    let o = t * 4;
                    [key[o], key[o + 1], key[o + 2], key[o + 3]]
                })
                .collect()
        })
        .collect();

    Ok((bitmap, cluts))
}

/// 差分调色板链。
///
/// cluts[id][frame] → 每帧 PalMap：帧 0 全量，之后只含相对最近一次
/// 设置发生变化的条目。索引 = id（调用方再统一 offset）。
fn diff_cluts(cluts: &[Vec<[u8; 4]>], matrix: ColorMatrix) -> Vec<PalMap> {
    let n_ids = cluts.len();
    let n_frames = if n_ids > 0 { cluts[0].len() } else { 0 };

    // 先全部转换为 YCrCbA
    let ycc: Vec<Vec<PaletteEntry>> = cluts
        .iter()
        .map(|seq| {
            seq.iter()
                .map(|c| {
                    let (y, cr, cb, a) = rgba_to_ycrcba(c[0], c[1], c[2], c[3], matrix);
                    PaletteEntry::new(y, cr, cb, a)
                })
                .collect()
        })
        .collect();

    let mut l_pal: Vec<PalMap> = Vec::with_capacity(n_frames);
    for j in 0..n_frames {
        let mut pal = PalMap::new();
        for k in 0..n_ids {
            let n_e = ycc[k][j];
            if j == 0 {
                pal.insert(k as u8, n_e);
                continue;
            }
            // 回溯找最近一次设置
            for bw in (0..j).rev() {
                if let Some(p_e) = l_pal[bw].get(&(k as u8)) {
                    if *p_e != n_e {
                        pal.insert(k as u8, n_e);
                    }
                    break;
                }
            }
        }
        l_pal.push(pal);
    }
    l_pal
}

/// 透明像素用的调色板索引。
///
/// 取 0，与 Scenarist 一致：PGS 的 RLE 给颜色 0 的游程留了更短的编码（每段少 1 字节），
/// 字幕每行字间都是透明空隙，透明放在 0 号上 ODS 能小一截。用 Scenarist 对 37 份 BDN+XML
/// 的实际产物核对过：两边窗口与对象完全相同的 536 个 Epoch，透明放在 0xFF 时 SUPes 的
/// RLE 比 Scenarist 大 6.41%，放在 0 号后小 0.31%。
///
/// 0xFF 仍然空着不用：它是 PGS 的保留索引（只能是透明），Scenarist 的调色板也只到 0..254。
/// 0 号**不是**规范保证的透明，所以每个 PDS 都显式把它定义成透明（见 assembly 的
/// `build_display_set`）。
pub const TRANSPARENT_INDEX: u8 = 0;

/// 求解 + 索引重映射。
///
/// - `colors`：最大颜色数（不含透明）
/// - `first_index`：CLUT 起始偏移（≥1，索引 0 留给透明）
/// - 全透明序列映射到 [`TRANSPARENT_INDEX`]（0）；0xFF 是 PGS 保留索引，不用
pub fn solve_and_remap(
    frames: &[Plane],
    colors: usize,
    first_index: usize,
    matrix: ColorMatrix,
) -> Result<SolveResult> {
    assert!(first_index > 0, "调色板 ID 0 留给透明");
    assert!(first_index + colors <= 256, "8-bit 索引越界");

    let (mut bitmap, mut cluts) = solve_sequence_fast(frames, colors)?;

    // 找出全透明序列（所有帧 alpha == 0）
    let transparent_ids: Vec<usize> = cluts
        .iter()
        .enumerate()
        .filter(|(_, seq)| seq.iter().all(|c| c[3] == 0))
        .map(|(i, _)| i)
        .collect();

    if transparent_ids.is_empty() {
        // 无透明：若所有 colors 用满（最大索引 == colors-1 会与保留位冲突），降色重解
        let max_id = bitmap.iter().copied().max().unwrap_or(0) as usize;
        if max_id == colors - 1 && first_index + colors >= 256 {
            log::debug!(
                "颜色用满且与保留索引冲突，降色重解（{} → {}）",
                colors,
                colors - 1
            );
            let r = solve_sequence_fast(frames, colors - 1)?;
            bitmap = r.0;
            cluts = r.1;
        }
        let err_p99 = chain_error_p99(frames, &bitmap, &cluts);
        for b in bitmap.iter_mut() {
            *b += first_index as u8;
        }
        let mut palettes = diff_cluts(&cluts, matrix);
        for pal in palettes.iter_mut() {
            offset_pal(pal, first_index);
        }
        Ok(SolveResult {
            bitmap,
            palettes,
            err_p99,
        })
    } else {
        // 取第一个全透明序列 ID，位图中该 ID → 透明索引，其余 ID 平移
        let tid = transparent_ids[0];
        let err_p99 = chain_error_p99(frames, &bitmap, &cluts);
        for b in bitmap.iter_mut() {
            let v = *b as usize;
            if v == tid {
                *b = TRANSPARENT_INDEX;
            } else if v < tid {
                *b = (v + first_index) as u8;
            } else {
                *b = (v + first_index - 1) as u8;
            }
        }
        cluts.remove(tid);
        let mut palettes = diff_cluts(&cluts, matrix);
        for pal in palettes.iter_mut() {
            offset_pal(pal, first_index);
        }
        Ok(SolveResult {
            bitmap,
            palettes,
            err_p99,
        })
    }
}

/// 调色板 ID 整体偏移。
fn offset_pal(pal: &mut PalMap, offset: usize) {
    if offset == 0 || pal.is_empty() {
        return;
    }
    let old = std::mem::take(pal);
    for (k, v) in old {
        let nk = k as usize + offset;
        debug_assert!(nk <= 0xFF);
        pal.insert(nk as u8, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(w: usize, h: usize, color: [u8; 4]) -> Plane {
        let mut p = Plane::new(w, h);
        for px in p.data.iter_mut() {
            *px = color;
        }
        p
    }

    #[test]
    fn test_fade_becomes_palette_animation() {
        // 三帧淡入：同形状不同 alpha → 应产生一张位图 + 3 帧调色板
        let mut frames = Vec::new();
        for a in [64u8, 128, 255] {
            let mut p = Plane::new(16, 16);
            for y in 4..12 {
                for x in 4..12 {
                    p.set(x, y, [200, 40, 40, a]);
                }
            }
            frames.push(p);
        }
        let r = solve_and_remap(&frames, 255, 1, ColorMatrix::Bt709).unwrap();
        assert_eq!(r.palettes.len(), 3);
        // 文字区域像素共享同一索引
        let idx_text = r.bitmap[5 * 16 + 5];
        assert_eq!(r.bitmap[8 * 16 + 8], idx_text);
        assert_ne!(idx_text, TRANSPARENT_INDEX);
        assert_ne!(idx_text, 0xFF, "0xFF 是保留索引，不该用于颜色");
        // 背景透明
        assert_eq!(r.bitmap[0], TRANSPARENT_INDEX);
        // 帧 1、2 有调色板差分（alpha 变化）
        assert!(!r.palettes[1].is_empty());
        assert!(!r.palettes[2].is_empty());
        // 帧间 alpha 递增
        let a0 = r.palettes[0][&idx_text].alpha;
        let a2 = r.palettes[2][&idx_text].alpha;
        assert!(a2 > a0);
    }

    #[test]
    fn test_static_chain_has_empty_diffs() {
        let frames = vec![
            solid_frame(8, 8, [10, 200, 30, 255]),
            solid_frame(8, 8, [10, 200, 30, 255]),
        ];
        let r = solve_and_remap(&frames, 255, 1, ColorMatrix::Bt709).unwrap();
        assert_eq!(r.palettes.len(), 2);
        assert!(r.palettes[1].is_empty(), "静止链的后续帧不应有调色板差分");
    }

    /// 造一张 w*h 的伪随机噪声帧（几乎每个像素颜色都不同）。
    fn noise(w: usize, h: usize, seed: u32) -> Plane {
        let mut p = Plane::new(w, h);
        for i in 0..w * h {
            let mut n = (i as u32).wrapping_mul(2_654_435_761) ^ seed;
            n ^= n >> 13;
            n = n.wrapping_mul(1_274_126_177);
            n ^= n >> 16;
            p.data[i] = [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255];
        }
        p
    }

    /// 画质门控的量尺：序列严重溢出的链，误差必须能被量出来，
    /// 而且断成单帧后必然下降——这正是 `CHAIN_ERR_LIMIT` 依赖的单调性。
    #[test]
    fn test_chain_err_rises_with_sequence_overflow() {
        let (w, h) = (128, 128);
        let f0 = noise(w, h, 0x1234_5678);
        let f1 = noise(w, h, 0x9ABC_DEF0);
        let two = solve_and_remap(&[f0.clone(), f1], 255, 1, ColorMatrix::Bt709).unwrap();
        let one = solve_and_remap(&[f0], 255, 1, ColorMatrix::Bt709).unwrap();
        assert!(
            two.err_p99 > crate::core::epoch_encoder::CHAIN_ERR_LIMIT,
            "序列严重溢出的链应超限，实际 {}",
            two.err_p99
        );
        assert!(
            one.err_p99 < two.err_p99,
            "断链后误差应下降：单帧 {} 应低于两帧链 {}",
            one.err_p99,
            two.err_p99
        );
    }

    /// 字幕这类色数远小于 255 的内容，成链也应当无损——
    /// 门控不该把正常的调色板动画链误伤掉。
    #[test]
    fn test_low_color_chain_is_lossless() {
        let (w, h) = (64, 64);
        let mk = |shift: u8| {
            let mut p = Plane::new(w, h);
            for i in 0..w * h {
                let on = (i / 7) % 3 == 0;
                p.data[i] = if on {
                    [240u8.wrapping_sub(shift), 240, 240, 255]
                } else {
                    [0, 0, 0, 0]
                };
            }
            p
        };
        let r = solve_and_remap(&[mk(0), mk(40), mk(80)], 255, 1, ColorMatrix::Bt709).unwrap();
        assert!(
            r.err_p99 <= crate::core::epoch_encoder::CHAIN_ERR_LIMIT,
            "少色内容成链应无损，实际 {}",
            r.err_p99
        );
    }
}
