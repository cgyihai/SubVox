// SPDX-License-Identifier: GPL-3.0-or-later
//! 模拟 PG 解码器，逐个 DisplaySet 合成出屏幕上**实际显示**的画面。
//!
//! 解码器的状态在 Epoch 内累积、在 EpochStart 处清空：
//!
//! * 窗口（WDS）——对象只在自己的窗口内可见，窗口外的部分被裁掉；
//! * 调色板（PDS）——按 palette_id 分表，同一张表可以只更新其中几项；
//! * 对象缓冲（ODS）——按 object_id 存放，同 id 再来一次就整张替换；
//! * 合成（PCS）——带对象的 PCS 换一组要显示的对象；不带对象的普通 PCS 是清屏；
//!   纯调色板更新（palette_update_flag）不带对象时沿用上一组。
//!
//! 输出是**直通 alpha** 的 RGBA（PNG 的约定）。SUBView 的同名功能在这里渲染进
//! egui 的预乘色（Color32）再原样写进 PNG，半透明的抗锯齿边缘因此被压暗；这里
//! 从调色板直接转成直通 alpha，不经过预乘。
//!
//! 只在对象覆盖的区域内合成，不铺满整屏：一部电影上万个 DS，每个都开一张
//! 1920×1080 的画布纯属浪费，实际内容通常只有几万像素。
//!
//! 同一套解码器状态还给出 [`pixel_usage`]：每个调色板项在屏幕上实际露出多少
//! 像素——SDR↔HDR 测白点要按面积算，调色板里出现得多不等于屏幕上用得多。

use crate::image::ColorMatrix;
use crate::image::palette::ycrcba_to_rgba;
use crate::pgs::rle::decode_rle_lenient;
use crate::pgs::segment::{DisplaySet, SegmentType};
use std::collections::HashMap;
use std::rc::Rc;

/// 一个 DS 显示时的画面。
pub struct Rendered {
    /// PCS 的 PTS（90 kHz）
    pub pts: u32,
    /// 任一合成对象带强制显示位
    pub forced: bool,
    /// 画面内容的紧包围盒；`None` = 空画面（清屏、或只剩全透明像素）
    pub image: Option<Crop>,
}

/// 裁到内容紧包围盒的画面：屏幕位置 + 直通 alpha RGBA。
#[derive(Clone, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

struct Object {
    w: usize,
    h: usize,
    indices: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Placed {
    oid: u16,
    wid: u8,
    x: i64,
    y: i64,
    /// object_cropped_flag 置位时的 (x, y, w, h)
    crop: Option<(usize, usize, usize, usize)>,
    forced: bool,
}

/// PG 解码器在一个 Epoch 内的状态。
#[derive(Default)]
struct Decoder {
    windows: HashMap<u8, (i64, i64, i64, i64)>,
    /// 原始调色板项 (Y, Cr, Cb, A)，按 palette_id 分表
    palettes: HashMap<u8, [[u8; 4]; 256]>,
    objects: HashMap<u16, Rc<Object>>,
    /// 分片到达中的 ODS：id → (宽, 高, 已收 RLE)
    pending: HashMap<u16, (usize, usize, Vec<u8>)>,
    composition: Vec<Placed>,
    palette_id: u8,
}

/// 逐个 DS 渲染整条流，`sink` 按流的顺序收到每一帧。
///
/// 用回调而不是返回 `Vec`：一部电影上万个 DS，每帧几十 KB 的像素全攒在内存里
/// 就是上 GB，下游（写 PNG）边收边处理即可。返回渲染中发现的问题。
pub fn render_stream(
    epochs: &[crate::pgs::Epoch],
    video_w: u16,
    video_h: u16,
    matrix: ColorMatrix,
    mut sink: impl FnMut(Rendered),
) -> Vec<String> {
    let mut warnings = Vec::new();
    replay(epochs, &mut warnings, |dec, pts, warnings| {
        sink(dec.compose(pts, video_w as i64, video_h as i64, matrix, warnings));
    });
    warnings
}

/// 每个调色板项 (Y, Cr, Cb, A) 在屏幕上露出的像素数，所有 DS 累加。
///
/// 只数真正看得见的：被窗口、屏幕、对象裁剪挡掉的不算，全透明的项不算，
/// 对象互相重叠时被盖住的也不算（与 [`render_stream`] 合成的结果一致）。
pub fn pixel_usage(
    epochs: &[crate::pgs::Epoch],
    video_w: u16,
    video_h: u16,
) -> HashMap<[u8; 4], u64> {
    let mut usage = HashMap::new();
    replay(epochs, &mut Vec::new(), |dec, _, _| {
        dec.count_visible(video_w as i64, video_h as i64, &mut usage);
    });
    usage
}

/// 按流的顺序把每个 DS 喂给解码器，每个 DS 之后回调一次（此时的状态就是
/// 这个 DS 显示时的状态）。
fn replay(
    epochs: &[crate::pgs::Epoch],
    warnings: &mut Vec<String>,
    mut each: impl FnMut(&Decoder, u32, &mut Vec<String>),
) {
    let mut dec = Decoder::default();
    for ep in epochs {
        for ds in &ep.display_sets {
            if ds.segments.first().and_then(|s| s.payload.get(7)) == Some(&0x80) {
                dec = Decoder::default(); // EpochStart：解码器状态清空
            }
            dec.apply(ds, warnings);
            each(&dec, ds.pts_ticks(), warnings);
        }
    }
}

/// 一个对象在屏幕上实际露出的部分。
struct Part {
    obj: Rc<Object>,
    /// 对象（裁剪后）左上角对应的屏幕坐标
    ox: i64,
    oy: i64,
    /// 露出的屏幕矩形 [x0, x1) × [y0, y1)
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Part {
    fn index_at(&self, x: i64, y: i64) -> u8 {
        self.obj.indices[(y - self.oy) as usize * self.obj.w + (x - self.ox) as usize]
    }
}

impl Decoder {
    fn apply(&mut self, ds: &DisplaySet, warnings: &mut Vec<String>) {
        let at = ds.pts_ticks();
        for seg in &ds.segments {
            let p = &seg.payload;
            match seg.segment_type {
                SegmentType::Wds if !p.is_empty() => {
                    self.windows.clear();
                    for k in 0..p[0] as usize {
                        let Some(w) = p.get(1 + 9 * k..10 + 9 * k) else {
                            break;
                        };
                        let rd = |o: usize| u16::from_be_bytes([w[o], w[o + 1]]) as i64;
                        self.windows.insert(w[0], (rd(1), rd(3), rd(5), rd(7)));
                    }
                }
                SegmentType::Pds if p.len() >= 2 => {
                    let table = self.palettes.entry(p[0]).or_insert([[0; 4]; 256]);
                    for e in p[2..].as_chunks::<5>().0 {
                        // PGS 调色板项：id, Y, Cr, Cb, A
                        table[e[0] as usize] = [e[1], e[2], e[3], e[4]];
                    }
                }
                SegmentType::Ods if p.len() >= 4 => self.apply_ods(p, at, warnings),
                SegmentType::Pcs if p.len() >= 11 => self.apply_pcs(p),
                _ => {}
            }
        }
    }

    fn apply_ods(&mut self, p: &[u8], at: u32, warnings: &mut Vec<String>) {
        let oid = u16::from_be_bytes([p[0], p[1]]);
        let flags = p[3];
        if flags & 0x80 != 0 {
            // 首片：object_data_length(3) + 宽(2) + 高(2) + RLE
            let Some(hdr) = p.get(4..11) else {
                warnings.push(format!("PTS {at}：对象 #{oid} 的首片太短"));
                return;
            };
            let w = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
            let h = u16::from_be_bytes([hdr[5], hdr[6]]) as usize;
            self.pending.insert(oid, (w, h, p[11..].to_vec()));
        } else if let Some(entry) = self.pending.get_mut(&oid) {
            entry.2.extend_from_slice(&p[4..]);
        } else {
            warnings.push(format!("PTS {at}：对象 #{oid} 的后续分片没有首片，已忽略"));
            return;
        }
        if flags & 0x40 == 0 {
            return; // 还没收齐
        }
        let Some((w, h, rle)) = self.pending.remove(&oid) else {
            return;
        };
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            warnings.push(format!("PTS {at}：对象 #{oid} 尺寸 {w}x{h} 非法，已忽略"));
            return;
        }
        let (indices, problem) = decode_rle_lenient(&rle, w, h);
        if let Some(e) = problem {
            warnings.push(format!(
                "PTS {at}：对象 #{oid} 的 RLE 损坏（{e}），已保留解出的部分"
            ));
        }
        self.objects.insert(oid, Rc::new(Object { w, h, indices }));
    }

    fn apply_pcs(&mut self, p: &[u8]) {
        let palette_update = p[8] & 0x80 != 0;
        self.palette_id = p[9];
        let n = p[10] as usize;
        let mut placed = Vec::with_capacity(n);
        let mut off = 11usize;
        for _ in 0..n {
            let Some(o) = p.get(off..off + 8) else { break };
            let rd = |b: &[u8], i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
            let cropped = o[3] & 0x80 != 0;
            let crop = if cropped {
                p.get(off + 8..off + 16).map(|c| {
                    (
                        rd(c, 0) as usize,
                        rd(c, 2) as usize,
                        rd(c, 4) as usize,
                        rd(c, 6) as usize,
                    )
                })
            } else {
                None
            };
            placed.push(Placed {
                oid: rd(o, 0),
                wid: o[2],
                x: rd(o, 4) as i64,
                y: rd(o, 6) as i64,
                crop,
                forced: o[3] & 0x40 != 0,
            });
            off += if cropped { 16 } else { 8 };
        }
        if !placed.is_empty() {
            self.composition = placed;
        } else if !palette_update {
            self.composition.clear(); // 不带对象的普通 PCS = 清屏
        }
    }

    fn palette(&self) -> &[[u8; 4]; 256] {
        const EMPTY: [[u8; 4]; 256] = [[0; 4]; 256];
        self.palettes.get(&self.palette_id).unwrap_or(&EMPTY)
    }

    /// 当前合成里每个对象实际露出的部分：先按裁剪取源区域，再裁到窗口与屏幕。
    fn visible_parts(&self, vw: i64, vh: i64, mut missing: impl FnMut(u16)) -> Vec<Part> {
        let mut parts = Vec::new();
        for c in &self.composition {
            let Some(obj) = self.objects.get(&c.oid) else {
                missing(c.oid);
                continue;
            };
            let (sx, sy, sw, sh) = match c.crop {
                Some((cx, cy, cw, ch)) => (
                    cx.min(obj.w),
                    cy.min(obj.h),
                    cw.min(obj.w.saturating_sub(cx)),
                    ch.min(obj.h.saturating_sub(cy)),
                ),
                None => (0, 0, obj.w, obj.h),
            };
            let (mut x0, mut y0) = (c.x, c.y);
            let (mut x1, mut y1) = (c.x + sw as i64, c.y + sh as i64);
            if let Some(&(wx, wy, ww, wh)) = self.windows.get(&c.wid) {
                x0 = x0.max(wx);
                y0 = y0.max(wy);
                x1 = x1.min(wx + ww);
                y1 = y1.min(wy + wh);
            }
            (x0, y0, x1, y1) = (x0.max(0), y0.max(0), x1.min(vw), y1.min(vh));
            if x0 < x1 && y0 < y1 {
                parts.push(Part {
                    obj: obj.clone(),
                    ox: c.x - sx as i64,
                    oy: c.y - sy as i64,
                    x0,
                    y0,
                    x1,
                    y1,
                });
            }
        }
        parts
    }

    fn compose(
        &self,
        pts: u32,
        vw: i64,
        vh: i64,
        matrix: ColorMatrix,
        warnings: &mut Vec<String>,
    ) -> Rendered {
        let forced = self.composition.iter().any(|c| c.forced);
        let parts = self.visible_parts(vw, vh, |oid| {
            warnings.push(format!("PTS {pts}：合成引用了未定义的对象 #{oid}"));
        });
        if parts.is_empty() {
            return Rendered {
                pts,
                forced,
                image: None,
            };
        }
        let palette = self
            .palette()
            .map(|[y, cr, cb, a]| ycrcba_to_rgba(y, cr, cb, a, matrix));

        let rx0 = parts.iter().map(|p| p.x0).min().unwrap();
        let ry0 = parts.iter().map(|p| p.y0).min().unwrap();
        let rx1 = parts.iter().map(|p| p.x1).max().unwrap();
        let ry1 = parts.iter().map(|p| p.y1).max().unwrap();
        let (rw, rh) = ((rx1 - rx0) as usize, (ry1 - ry0) as usize);
        let mut buf = vec![0u8; rw * rh * 4];
        for p in &parts {
            for y in p.y0..p.y1 {
                let dst_row = (y - ry0) as usize * rw;
                for x in p.x0..p.x1 {
                    let px = palette[p.index_at(x, y) as usize];
                    if px[3] != 0 {
                        let d = (dst_row + (x - rx0) as usize) * 4;
                        buf[d..d + 4].copy_from_slice(&px);
                    }
                }
            }
        }
        Rendered {
            pts,
            forced,
            image: tighten(&buf, rw, rh, rx0 as u32, ry0 as u32),
        }
    }

    /// 把当前画面的每个可见像素记到它的调色板项上。对象互相重叠时与合成一致：
    /// 后画的不透明像素盖住先画的。常见情况（对象不重叠）直接数，不开画布。
    fn count_visible(&self, vw: i64, vh: i64, usage: &mut HashMap<[u8; 4], u64>) {
        let parts = self.visible_parts(vw, vh, |_| {});
        let palette = self.palette();
        let overlap = parts.iter().enumerate().any(|(i, a)| {
            parts[i + 1..]
                .iter()
                .any(|b| a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1)
        });
        let mut hist = [0u64; 256];
        if !overlap {
            for p in &parts {
                for y in p.y0..p.y1 {
                    for x in p.x0..p.x1 {
                        hist[p.index_at(x, y) as usize] += 1;
                    }
                }
            }
        } else {
            // 罕见：按合成的规矩逐像素定下最终露出的是哪一项
            let rx0 = parts.iter().map(|p| p.x0).min().unwrap();
            let ry0 = parts.iter().map(|p| p.y0).min().unwrap();
            let rw = (parts.iter().map(|p| p.x1).max().unwrap() - rx0) as usize;
            let rh = (parts.iter().map(|p| p.y1).max().unwrap() - ry0) as usize;
            let mut top: Vec<Option<u8>> = vec![None; rw * rh];
            for p in &parts {
                for y in p.y0..p.y1 {
                    for x in p.x0..p.x1 {
                        let i = p.index_at(x, y);
                        if palette[i as usize][3] != 0 {
                            top[(y - ry0) as usize * rw + (x - rx0) as usize] = Some(i);
                        }
                    }
                }
            }
            for i in top.into_iter().flatten() {
                hist[i as usize] += 1;
            }
        }
        for (i, &n) in hist.iter().enumerate() {
            if n > 0 && palette[i][3] != 0 {
                *usage.entry(palette[i]).or_default() += n;
            }
        }
    }
}

/// 裁到非透明像素的紧包围盒；全透明返回 `None`。
fn tighten(buf: &[u8], w: usize, h: usize, ox: u32, oy: u32) -> Option<Crop> {
    let opaque = |x: usize, y: usize| buf[(y * w + x) * 4 + 3] != 0;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            if opaque(x, y) {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
        }
    }
    if x0 == usize::MAX {
        return None;
    }
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    let mut rgba = Vec::with_capacity(cw * ch * 4);
    for y in y0..=y1 {
        rgba.extend_from_slice(&buf[(y * w + x0) * 4..(y * w + x1 + 1) * 4]);
    }
    Some(Crop {
        x: ox + x0 as u32,
        y: oy + y0 as u32,
        w: cw as u32,
        h: ch as u32,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::palette::rgba_to_ycrcba;
    use crate::pgs::Epoch;
    use crate::pgs::rle::encode_rle;
    use crate::pgs::segment::{
        CompositionObject, CompositionState, CropParams, PaletteEntry, Segment, WindowDefinition,
    };

    const M: ColorMatrix = ColorMatrix::Bt709;

    fn pal(rgba: [u8; 4]) -> (u8, PaletteEntry) {
        let (y, cr, cb, a) = rgba_to_ycrcba(rgba[0], rgba[1], rgba[2], rgba[3], M);
        (1, PaletteEntry::new(y, cr, cb, a))
    }

    /// 一个 4×2 的对象：左半边索引 1，右半边透明。
    fn object_ds(
        state: CompositionState,
        pts: u32,
        win: (u16, u16, u16, u16),
        co: CompositionObject,
    ) -> DisplaySet {
        let bitmap = [1u8, 1, 0, 0, 1, 1, 0, 0];
        let rle = encode_rle(&bitmap, 4, 2);
        let mut segs = vec![
            Segment::pcs(1920, 1080, 0x10, 0, state, false, 0, &[co], pts, pts),
            Segment::wds(
                &[WindowDefinition::new(0, win.0, win.1, win.2, win.3)],
                pts,
                pts,
            ),
            Segment::pds(0, 0, &[pal([200, 100, 50, 255])], pts, pts),
        ];
        segs.extend(Segment::ods_sequence(co.object_id, 0, 4, 2, &rle, pts, pts));
        segs.push(Segment::end(pts, pts));
        DisplaySet::new(segs)
    }

    fn clear_ds(pts: u32) -> DisplaySet {
        DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x10,
                1,
                CompositionState::Normal,
                false,
                0,
                &[],
                pts,
                pts,
            ),
            Segment::end(pts, pts),
        ])
    }

    fn render_all(eps: &[Epoch]) -> (Vec<Rendered>, Vec<String>) {
        let mut out = Vec::new();
        let w = render_stream(eps, 1920, 1080, M, |r| out.push(r));
        (out, w)
    }

    /// 对象按调色板着色、裁到非透明区域；清屏 DS 得到空画面；颜色是直通 alpha。
    #[test]
    fn test_render_object_then_clear() {
        let co = CompositionObject::new(3, 0, 100, 200, true);
        let eps = vec![Epoch::new(vec![
            object_ds(CompositionState::EpochStart, 1000, (100, 200, 4, 2), co),
            clear_ds(5000),
        ])];
        let (r, warnings) = render_all(&eps);
        assert!(warnings.is_empty(), "{warnings:?}");
        let img = r[0].image.as_ref().expect("第一个 DS 有画面");
        assert_eq!(
            (img.x, img.y, img.w, img.h),
            (100, 200, 2, 2),
            "右半透明应被裁掉"
        );
        let px = &img.rgba[0..4];
        assert!(
            (px[0] as i32 - 200).abs() <= 3
                && (px[1] as i32 - 100).abs() <= 3
                && (px[2] as i32 - 50).abs() <= 3,
            "颜色还原不对：{px:?}"
        );
        assert!(r[0].forced, "强制位要带出来");
        assert!(r[1].image.is_none(), "清屏后画面为空");
    }

    /// 对象超出窗口的部分不显示——解码器就是这么裁的。
    #[test]
    fn test_window_clips_object() {
        let co = CompositionObject::new(0, 0, 100, 200, false);
        // 窗口只有 1 像素宽
        let eps = vec![Epoch::new(vec![object_ds(
            CompositionState::EpochStart,
            1000,
            (100, 200, 1, 2),
            co,
        )])];
        let img = render_all(&eps).0.remove(0).image.unwrap();
        assert_eq!((img.w, img.h), (1, 2));
    }

    /// 对象裁剪（object_cropped_flag）：只取源位图的一块，贴在合成位置上。
    #[test]
    fn test_object_crop_is_honoured() {
        let co = CompositionObject::with_crop(0, 0, 300, 400, false, CropParams::new(1, 0, 1, 2));
        let eps = vec![Epoch::new(vec![object_ds(
            CompositionState::EpochStart,
            1000,
            (0, 0, 1920, 1080),
            co,
        )])];
        let img = render_all(&eps).0.remove(0).image.unwrap();
        // 源的第 1 列（索引 1）贴到 (300,400)，1×2
        assert_eq!((img.x, img.y, img.w, img.h), (300, 400, 1, 2));
    }

    /// 按屏幕面积计数：窗口外的、透明的不算；对象重叠处只算后画的那个，
    /// 与合成出来的画面一致。
    #[test]
    fn test_pixel_usage_counts_what_is_visible() {
        // 4×2 对象，左半索引 1（不透明），右半索引 0（未定义 = 透明）
        let co = CompositionObject::new(3, 0, 100, 200, false);
        let eps = vec![Epoch::new(vec![
            object_ds(CompositionState::EpochStart, 1000, (100, 200, 4, 2), co),
            clear_ds(5000),
        ])];
        let usage = pixel_usage(&eps, 1920, 1080);
        assert_eq!(usage.values().sum::<u64>(), 4, "{usage:?}");

        // 窗口只露出 1 列
        let eps = vec![Epoch::new(vec![object_ds(
            CompositionState::EpochStart,
            1000,
            (100, 200, 1, 2),
            co,
        )])];
        assert_eq!(pixel_usage(&eps, 1920, 1080).values().sum::<u64>(), 2);

        // 同一对象摆两次、错开 1 列：不透明部分 2 列 + 2 列，重叠 1 列只算一次
        let two = [co, CompositionObject::new(3, 0, 101, 200, false)];
        let bitmap = [1u8, 1, 0, 0, 1, 1, 0, 0];
        let rle = encode_rle(&bitmap, 4, 2);
        let pts = 1000;
        let mut segs = vec![
            Segment::pcs(
                1920,
                1080,
                0x10,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &two,
                pts,
                pts,
            ),
            Segment::wds(&[WindowDefinition::new(0, 100, 200, 8, 2)], pts, pts),
            Segment::pds(0, 0, &[pal([200, 100, 50, 255])], pts, pts),
        ];
        segs.extend(Segment::ods_sequence(3, 0, 4, 2, &rle, pts, pts));
        segs.push(Segment::end(pts, pts));
        let eps = vec![Epoch::new(vec![DisplaySet::new(segs)])];
        assert_eq!(pixel_usage(&eps, 1920, 1080).values().sum::<u64>(), 6);
    }

    /// 合成引用了从没送过的对象：如实报出来，不渲染、不崩。
    #[test]
    fn test_missing_object_is_reported() {
        let co = CompositionObject::new(9, 0, 0, 0, false);
        let eps = vec![Epoch::new(vec![DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x10,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                10,
                10,
            ),
            Segment::end(10, 10),
        ])])];
        let (r, warnings) = render_all(&eps);
        assert!(r[0].image.is_none());
        assert!(warnings.iter().any(|w| w.contains("#9")), "{warnings:?}");
    }
}
