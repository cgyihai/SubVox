// SPDX-License-Identifier: GPL-3.0-or-later
//! SDR ↔ HDR 字幕互转。
//!
//! 8 bit 位图本身没有 SDR / HDR 之分，区别全在**信号怎么被解释**：
//!
//! | | 矩阵 | 传输曲线 | 原色 | 白色字幕的典型码值 |
//! |---|---|---|---|---|
//! | SDR 字幕 | 709（标清 601） | BT.1886（γ2.4） | BT.709 | Y ≈ 180–235 |
//! | HDR 字幕（UHD 碟） | 2020 | PQ（ST 2084） | BT.2020 | Y ≈ 123–163（82–476 尼特） |
//!
//! 所以互转是一条纯色度学链路，每一步都按标准公式：
//!
//! ```text
//! SDR→HDR：R'G'B'₇₀₉ →BT.1886→ 相对亮度 →×白点尼特→ 绝对亮度 →709→2020 原色→ →PQ→ R'G'B'₂₀₂₀
//! HDR→SDR：R'G'B'₂₀₂₀ →PQ⁻¹→ 绝对亮度 →2020→709 原色→ →÷白点尼特→ 相对亮度 →BT.1886⁻¹→ R'G'B'₇₀₉
//! ```
//!
//! **白点**是唯一的自由参数：SDR 的满幅白对应 HDR 的多少尼特（`white_nits`）。
//! 这是创作者的选择，实测商业 UHD 碟的正文白从 82 到 476 尼特不等，多数在
//! 100–140；ITU-R BT.2408 推荐 203。调用方通常按**正文白**来定（[`crate::pgs_color::white`]
//! 按屏幕面积测出来）：HDR→SDR 让正文白正好对到 SDR 的满幅白，SDR→HDR 让 SDR
//! 的正文白落到指定的尼特数。
//!
//! 全程 f64，只在输出 8 bit 时取整一次；中性色（灰阶）在整条链路上严格保持中性
//! （Cb = Cr = 128 逐码不变）。
//!
//! # 精度
//!
//! 单向换算与数学上的精确结果只差输出的那一次取整（≤ ½ 码）。往返
//! （SDR→HDR→SDR）不可能逐码还原：8 bit HDR 只用约 111 个码值装下 SDR 的 219 个，
//! 2020→709 的原色换算还是大数相减、会放大量化误差——这是 8 bit HDR 数据本身的
//! 信息量，商业 HDR 碟一样。实测 5 张真实 SDR 碟的 20193 种调色板颜色（按使用次数
//! 加权）：往返 RGB 误差中位 1.4、p95 3.6、p99 4.7（/255）。灰阶往返误差 ≤ 2、
//! 约一半逐码还原——0–100 尼特这一段 HDR 的码值只有 SDR 的一半，每两级 SDR 灰
//! 就有一对落在同一个 HDR 码值上，这是信息量的上限，不是算法的误差。
//!
//! 试过"端点吸附"（在与 HDR 码值一致的候选里优先取 0 / 255）：合成的纯色能逐码
//! 还原，但真实碟上中位 / p95 / p99 一点没变、最差的一项反而更差（17 → 22.5）。
//! 按真实数据说话，不做。

use crate::pgs_color::primaries::{Mat3, apply, bt709_to_bt2020, bt2020_to_bt709};
use crate::pgs_color::transfer::{linear_to_sdr, nits_to_pq, pq_to_nits, sdr_to_linear};
use crate::pgs_color::{Matrix, rgb8_to_unit, unit_to_rgb8};

/// 换算方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    SdrToHdr,
    HdrToSdr,
}

/// 一次 SDR ↔ HDR 换算的全部参数。
#[derive(Debug, Clone)]
pub struct ToneMap {
    pub direction: Direction,
    /// SDR 的白（R'G'B' = 1）对应的 HDR 亮度，单位尼特。
    pub white_nits: f64,
    /// SDR 一侧的 Y'CbCr 矩阵（709，标清为 601）。
    pub sdr_matrix: Matrix,
    /// HDR 一侧的 Y'CbCr 矩阵。默认 2020（BT.2100 的约定）；碟机实际按哪个解码
    /// 从码流里判断不出来，所以留给调用方改（见 [`Self::with_hdr_matrix`]）。
    pub hdr_matrix: Matrix,
    m709_2020: Mat3,
    m2020_709: Mat3,
}

impl ToneMap {
    pub fn new(direction: Direction, white_nits: f64, sdr_matrix: Matrix) -> Self {
        Self {
            direction,
            white_nits,
            sdr_matrix,
            hdr_matrix: Matrix::Bt2020,
            m709_2020: bt709_to_bt2020(),
            m2020_709: bt2020_to_bt709(),
        }
    }

    /// 换一个 HDR 一侧的 Y'CbCr 矩阵（只影响彩色；原色与传输曲线仍是 BT.2020 + PQ）。
    pub fn with_hdr_matrix(mut self, m: Matrix) -> Self {
        self.hdr_matrix = m;
        self
    }

    /// 源一侧的 Y'CbCr 矩阵。
    pub fn source_matrix(&self) -> Matrix {
        match self.direction {
            Direction::SdrToHdr => self.sdr_matrix,
            Direction::HdrToSdr => self.hdr_matrix,
        }
    }

    /// 目标一侧的 Y'CbCr 矩阵。
    pub fn target_matrix(&self) -> Matrix {
        match self.direction {
            Direction::SdrToHdr => self.hdr_matrix,
            Direction::HdrToSdr => self.sdr_matrix,
        }
    }

    /// 非线性 R'G'B'（0..1）→ 目标域的非线性 R'G'B'。
    ///
    /// 返回值第二项表示**发生了钳位**：HDR→SDR 时颜色越出 709 色域，或亮度高于
    /// 白点。钳位方式见 [`fit_709`]，调用方据此统计、如实上报。
    pub fn map_rgb(&self, v: [f64; 3]) -> ([f64; 3], bool) {
        let v = v.map(|c| c.clamp(0.0, 1.0));
        match self.direction {
            Direction::SdrToHdr => {
                let lin = v.map(|c| sdr_to_linear(c) * self.white_nits);
                let wide = apply(&self.m709_2020, lin);
                (wide.map(nits_to_pq), false)
            }
            Direction::HdrToSdr => {
                let nits = v.map(pq_to_nits);
                let narrow = apply(&self.m2020_709, nits).map(|c| c / self.white_nits);
                // 只把**真的**越界算作钳位（见 [`excursion`]）
                let clipped = excursion(narrow) > 1.0;
                (fit_709(narrow).map(linear_to_sdr), clipped)
            }
        }
    }

    /// 8 bit limited range Y'CbCr 调色板项 → 目标域，返回 ((Y, Cb, Cr), 是否钳位)。
    pub fn map_ycbcr(&self, y: u8, cb: u8, cr: u8) -> ((u8, u8, u8), bool) {
        let (rgb, clipped) = self.map_rgb(self.source_matrix().to_rgb(y, cb, cr));
        (self.target_matrix().from_rgb(rgb), clipped)
    }

    /// 8 bit 满幅 R'G'B'（PNG 像素）→ 目标域。
    pub fn map_rgb8(&self, p: [u8; 3]) -> ([u8; 3], bool) {
        let (rgb, clipped) = self.map_rgb(rgb8_to_unit(p));
        (unit_to_rgb8(rgb), clipped)
    }
}

/// 量化噪声能把 709 色域内的颜色推出去多远（线性光，白 = 1）。
///
/// 8 bit HDR 的量化加上 2020→709 的大数相减，会把本在 709 色域内的颜色推到
/// −2.5% … +6.8%（实测），这里各留一点余量。
const NOISE_UNDER: f64 = 0.05;
const NOISE_OVER: f64 = 0.10;

/// 越界程度，以噪声带为单位：≤ 1 是量化噪声，> 1 是源里确实有 709 装不下的
/// 颜色、或比白点还亮的内容。
fn excursion(c: [f64; 3]) -> f64 {
    c.iter().fold(0.0f64, |e, &v| {
        e.max((v - 1.0) / NOISE_OVER).max(-v / NOISE_UNDER)
    })
}

/// 线性 709 RGB（白 = 1）收进 [0, 1]。越界分两种，处理也分两种：
///
/// * **量化噪声**（[`excursion`] ≤ 1）：按分量钳位。误差不超过噪声本身；
///   往返测试（SDR→HDR→SDR）就是在这条路径上验证的。
/// * **真的越界**：[`crate::pgs_color::gamut::clip_to_709`]，Oklab 色相严格不变；色度（色相 +
///   饱和度）能保就原样保、只降亮度，色度本身出了 709 才让出刚好够的饱和度——
///   比正文白亮的近中性色收成白，亮橙仍是橙，广色域的青绿收到 709 的边界上。
///   按分量钳位会改色相；只保亮度会把亮橙这类亮度贴着白的颜色收成近白（实测
///   某碟的橙字 Y127 Cb100 Cr138 → 231/126/130）。
///
/// 两者之间（1 < excursion < 2）平滑过渡，避免在阈值两侧出现色阶跳变。
fn fit_709(c: [f64; 3]) -> [f64; 3] {
    let clip = c.map(|v| v.clamp(0.0, 1.0));
    let e = excursion(c);
    if e <= 1.0 {
        return clip;
    }
    let t = (e - 1.0).min(1.0);
    let w = t * t * (3.0 - 2.0 * t); // smoothstep
    let g = crate::pgs_color::gamut::clip_to_709(c);
    [0, 1, 2].map(|k| clip[k] + w * (g[k] - clip[k]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真的越界（远超噪声带）：完全交给 Oklab 色域裁剪，落进 [0, 1]。
    #[test]
    fn test_far_out_of_range_uses_gamut_clip() {
        for c in [
            [1.4, 0.2, 0.1],
            [-0.3, 0.7, 0.3],
            [0.1, 0.3, 1.9],
            [0.4, 1.2, -0.25],
        ] {
            assert!(excursion(c) >= 2.0);
            let f = fit_709(c);
            assert!(f.iter().all(|v| (0.0..=1.0).contains(v)), "{f:?}");
            assert_eq!(f, crate::pgs_color::gamut::clip_to_709(c));
        }
        assert_eq!(fit_709([1.3, 1.3, 1.3]), [1.0; 3], "比白还亮的中性色就是白");
        assert_eq!(fit_709([0.2, 0.5, 0.9]), [0.2, 0.5, 0.9], "域内的颜色不动");
    }

    /// 实测的橙字（Y127 Cb100 Cr138，白点 = 正文白 Y131；亮度与白相当）转 SDR：
    /// 仍是鲜艳的橙（Cb 远低于、Cr 远高于 128），不是淡肉色，也不是金黄。
    #[test]
    fn test_disc_orange_stays_orange() {
        let white = pq_to_nits((131.0 - 16.0) / 219.0);
        let t = ToneMap::new(Direction::HdrToSdr, white, Matrix::Bt709);
        let ((y, cb, cr), clipped) = t.map_ycbcr(127, 100, 138);
        assert!(clipped, "它确实越界，要报出来");
        assert!(cb < 80 && cr > 150, "Y{y} Cb{cb} Cr{cr}");
        // 与 gamut 模块文档里的实测表一致
        assert_eq!((y, cb, cr), (163, 47, 175));
        // 同碟的浅鲑色高光（约白的 2.5 倍亮）：色度不变，只降亮度
        assert_eq!(t.map_ycbcr(155, 124, 132).0, (199, 114, 151));
    }

    /// 噪声带以内按分量钳位：高亮饱和色（亮黄）不会因为一点噪声褪色。
    #[test]
    fn test_noise_is_clipped_not_desaturated() {
        let yellow = [1.034, 0.985, 0.118]; // 实测：亮黄 255,255,105 往返途中的样子
        assert!(excursion(yellow) <= 1.0);
        assert_eq!(fit_709(yellow), [1.0, 0.985, 0.118]);
    }

    /// 从钳位过渡到色域映射是连续的：越界程度差一点，结果也只差一点。
    #[test]
    fn test_transition_is_continuous() {
        let mut prev = fit_709([0.9, 1.0, 1.0]);
        for k in 1..=400 {
            let c = [0.9, 1.0, 1.0 + k as f64 * 0.001]; // B 越界 0 → 40%
            let f = fit_709(c);
            let step = (0..3).map(|i| (f[i] - prev[i]).abs()).fold(0.0, f64::max);
            assert!(step < 0.01, "B={:.3} 处跳了 {step:.4}", c[2]);
            prev = f;
        }
    }

    /// SDR 白 → 100 尼特 → PQ 0.508 → Y 127；黑严格不动；灰阶严格中性。
    #[test]
    fn test_sdr_white_lands_on_the_pq_reference() {
        let t = ToneMap::new(Direction::SdrToHdr, 100.0, Matrix::Bt709);
        assert_eq!(t.map_ycbcr(235, 128, 128).0, (127, 128, 128));
        assert_eq!(t.map_ycbcr(16, 128, 128).0.0, 16, "黑");
        for y in 16..=235u8 {
            let (_, cb, cr) = t.map_ycbcr(y, 128, 128).0;
            assert_eq!((cb, cr), (128, 128), "灰阶 Y={y} 必须保持中性");
        }
        // BT.2408 的 203 尼特 → Y 143
        let t203 = ToneMap::new(Direction::SdrToHdr, 203.0, Matrix::Bt709);
        assert_eq!(t203.map_ycbcr(235, 128, 128).0.0, 143);
    }

    /// 实测商业 HDR 字幕的白（Y 132 ≈ 124 尼特）按测出的白点转 SDR，正好落在 235。
    #[test]
    fn test_detected_disc_white_maps_to_sdr_white() {
        let nits = pq_to_nits((132.0 - 16.0) / 219.0);
        let t = ToneMap::new(Direction::HdrToSdr, nits, Matrix::Bt709);
        assert_eq!(t.map_ycbcr(132, 128, 128).0, (235, 128, 128));
    }

    /// SDR → HDR → SDR（同一白点）：灰阶保持中性且误差 ≤ 2；中低饱和度（字幕的常见颜色）
    /// 误差受限；709 色域内的颜色不触发钳位上报。
    #[test]
    fn test_round_trip_error_is_bounded() {
        let fwd = ToneMap::new(Direction::SdrToHdr, 100.0, Matrix::Bt709);
        let back = ToneMap::new(Direction::HdrToSdr, 100.0, Matrix::Bt709);
        for v in 0..=255u8 {
            let (h, _) = fwd.map_rgb8([v, v, v]);
            let o = back.map_rgb8(h).0;
            assert!(o[0] == o[1] && o[1] == o[2], "灰阶 {v} 必须保持中性：{o:?}");
            assert!((o[0] as i32 - v as i32).abs() <= 2, "灰阶 {v} → {}", o[0]);
        }
        // 按测出的白点（自动检测的默认做法）反转：调色板的白逐码回到 235
        let white = crate::pgs_color::transfer::pq_to_nits(
            (fwd.map_ycbcr(235, 128, 128).0.0 as f64 - 16.0) / 219.0,
        );
        let auto = ToneMap::new(Direction::HdrToSdr, white, Matrix::Bt709);
        let h = fwd.map_ycbcr(235, 128, 128).0;
        assert_eq!(auto.map_ycbcr(h.0, h.1, h.2).0, (235, 128, 128));
        let (mut worst, mut clipped) = (0i32, 0usize);
        for r in (0..=255u16).step_by(15) {
            for g in (0..=255u16).step_by(15) {
                for b in (0..=255u16).step_by(15) {
                    let src = [r as u8, g as u8, b as u8];
                    let (hi, lo) = (
                        *src.iter().max().unwrap() as f64,
                        *src.iter().min().unwrap() as f64,
                    );
                    let (h, _) = fwd.map_rgb8(src);
                    let (sdr, c) = back.map_rgb8(h);
                    clipped += c as usize;
                    if hi > 0.0 && (hi - lo) / hi < 0.6 {
                        for k in 0..3 {
                            worst = worst.max((src[k] as i32 - sdr[k] as i32).abs());
                        }
                    }
                }
            }
        }
        assert_eq!(clipped, 0, "709 色域内的颜色往返不该被当成越界上报");
        assert!(worst <= 10, "中低饱和度颜色的往返误差 {worst} 超出预期");
    }

    /// 2020 色域外的纯色转 SDR 会被钳位，而且要报出来。
    #[test]
    fn test_out_of_gamut_is_reported() {
        let t = ToneMap::new(Direction::HdrToSdr, 100.0, Matrix::Bt709);
        // BT.2020 纯绿（远超 709）
        let (_, clipped) = t.map_rgb([0.0, 0.5, 0.0]);
        assert!(clipped);
        // 中性灰不越界
        assert!(!t.map_rgb([0.4, 0.4, 0.4]).1);
    }
}
