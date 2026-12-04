// SPDX-License-Identifier: GPL-3.0-or-later
//! PGS 字幕的色彩换算。SUPes（CLI）与 SubView 共用这一份实现。
//!
//! # 三件经常被混为一谈的事
//!
//! | 概念 | 是什么 | 这里的实现 |
//! |---|---|---|
//! | **矩阵** | R'G'B' ↔ Y'CbCr 的换算系数（601 / 709 / 2020） | [`Matrix`] |
//! | **传输曲线** | 信号值 ↔ 屏幕亮度：SDR 是 BT.1886（γ2.4），HDR 是 SMPTE ST 2084（PQ） | [`transfer`] |
//! | **原色（色域）** | 红绿蓝三个基色在哪：BT.709 还是 BT.2020 | [`primaries`] |
//!
//! PGS / BDN+XML 文件本身**都不标注**这三者。SDR 字幕按惯例是 709 矩阵 +
//! BT.1886 + 709 原色；HDR（UHD 碟）字幕直接写在 HDR 信号里：2020 矩阵 + PQ +
//! 2020 原色——所以 HDR 字幕的位图单看是"发灰"的（100 尼特的白在 PQ 里只有
//! 码值 ≈ 127）。
//!
//! # SDR ↔ HDR
//!
//! 见 [`tone`]。全程 f64、按标准公式计算，只在最后量化成 8 bit 时取整一次。
//!
//! 本模块在 SUPes CLI 与 SubView 里各有一份，**逐字节相同**（SubView 的
//! `tests/shared_modules.rs` 负责核对）。改动时两边一起改。

// 各项目只用到其中一部分：没用到的公开项与再导出不算死代码
#![allow(dead_code, unused_imports)]

pub mod gamut;
pub mod plan;
pub mod primaries;
pub mod tone;
pub mod transfer;
pub mod white;

/// Y'CbCr 矩阵（非恒定亮度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// BDN `<Format colorSpace>` 的字面值（"BT.601" / "BT.709" / "BT.2020"）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Bt601 => "BT.601",
            Self::Bt709 => "BT.709",
            Self::Bt2020 => "BT.2020",
        }
    }

    /// 宽容解析 `colorSpace` 的写法："BT.709"、"bt-709"、"709" 都认。
    /// 认不出的返回 `None`，由调用方退回按分辨率/正文白的自动推断
    /// （旧素材没有这个属性，不能报错）。
    pub fn parse(s: &str) -> Option<Self> {
        let normalized: String = s
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match normalized.as_str() {
            "bt601" | "601" => Some(Self::Bt601),
            "bt709" | "709" => Some(Self::Bt709),
            "bt2020" | "2020" => Some(Self::Bt2020),
            _ => None,
        }
    }

    /// 亮度系数 (Kr, Kb)。Kg = 1 − Kr − Kb。
    pub fn kr_kb(self) -> (f64, f64) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        }
    }

    /// 8 bit limited range Y'CbCr → 非线性 R'G'B'（0..1，**不钳位**：越界值
    /// 留给调用方决定怎么处理）。
    pub fn to_rgb(self, y: u8, cb: u8, cr: u8) -> [f64; 3] {
        let (kr, kb) = self.kr_kb();
        let kg = 1.0 - kr - kb;
        let yf = (y as f64 - 16.0) / 219.0;
        let cbf = (cb as f64 - 128.0) / 224.0;
        let crf = (cr as f64 - 128.0) / 224.0;
        let r = yf + 2.0 * (1.0 - kr) * crf;
        let b = yf + 2.0 * (1.0 - kb) * cbf;
        let g = (yf - kr * r - kb * b) / kg;
        [r, g, b]
    }

    /// 非线性 R'G'B'（0..1）→ 8 bit limited range Y'CbCr，返回 (Y, Cb, Cr)。
    pub fn from_rgb(self, rgb: [f64; 3]) -> (u8, u8, u8) {
        let (kr, kb) = self.kr_kb();
        let kg = 1.0 - kr - kb;
        let [r, g, b] = rgb;
        let y = kr * r + kg * g + kb * b;
        let cb = (b - y) / (2.0 * (1.0 - kb));
        let cr = (r - y) / (2.0 * (1.0 - kr));
        let q = |v: f64, lo: f64, hi: f64| v.round().clamp(lo, hi) as u8;
        (
            q(16.0 + 219.0 * y, 16.0, 235.0),
            q(128.0 + 224.0 * cb, 16.0, 240.0),
            q(128.0 + 224.0 * cr, 16.0, 240.0),
        )
    }

    /// 编码器用的 8 bit R'G'B' → limited range Y'CbCr，返回 (Y, Cb, Cr)。
    ///
    /// 系数是 SUPes 编码器历来用的四位小数表，与由 Kr / Kb 精确推出的
    /// [`Self::from_rgb`] 在个别颜色上差 1 码。两个编码器（SUPes / SubView）共用这
    /// 一份：同一张 PNG 编出来的调色板逐字节相同，SUPes 过去的输出也不变。
    pub fn encode_rgb8(self, r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        let [y, cb, cr] = match self {
            Matrix::Bt601 => [
                [0.2990, 0.5870, 0.1140],
                [-0.1687, -0.3313, 0.5000],
                [0.5000, -0.4187, -0.0813],
            ],
            Matrix::Bt709 => [
                [0.2126, 0.7152, 0.0722],
                [-0.1146, -0.3854, 0.5000],
                [0.5000, -0.4542, -0.0458],
            ],
            Matrix::Bt2020 => [
                [0.2627, 0.6780, 0.0593],
                [-0.1396, -0.3604, 0.5000],
                [0.5000, -0.4598, -0.0402],
            ],
        };
        const YS: f64 = 219.0 / 255.0;
        const CS: f64 = 224.0 / 255.0;
        let (rf, gf, bf) = (r as f64, g as f64, b as f64);
        let dot = |m: [f64; 3]| m[0] * rf + m[1] * gf + m[2] * bf;
        let q = |v: f64, off: f64, hi: f64| (v + off).round().clamp(16.0, hi) as u8;
        (
            q(dot(y) * YS, 16.0, 235.0),
            q(dot(cb) * CS, 128.0, 240.0),
            q(dot(cr) * CS, 128.0, 240.0),
        )
    }
}

/// 8 bit 满幅 R'G'B'（PNG）→ 0..1。
pub fn rgb8_to_unit(p: [u8; 3]) -> [f64; 3] {
    [
        p[0] as f64 / 255.0,
        p[1] as f64 / 255.0,
        p[2] as f64 / 255.0,
    ]
}

/// 0..1 → 8 bit 满幅 R'G'B'（钳位 + 四舍五入）。
pub fn unit_to_rgb8(v: [f64; 3]) -> [u8; 3] {
    let q = |x: f64| (x * 255.0).round().clamp(0.0, 255.0) as u8;
    [q(v[0]), q(v[1]), q(v[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中性色在三种矩阵下都必须严格是 Cb = Cr = 128；黑白两端落在 16 / 235。
    #[test]
    fn test_neutrals_are_exact() {
        for m in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for v in [0.0, 0.25, 0.5, 1.0] {
                let (y, cb, cr) = m.from_rgb([v, v, v]);
                assert_eq!((cb, cr), (128, 128), "{m:?} {v}");
                assert_eq!(y, (16.0 + 219.0 * v).round() as u8);
            }
        }
    }

    /// 编码器的四位小数表与精确推导最多差 1 码；中性色完全一致（Cb = Cr = 128）。
    #[test]
    fn test_encoder_table_matches_exact_within_one_code() {
        for m in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for v in 0..=255u8 {
                let (y, cb, cr) = m.encode_rgb8(v, v, v);
                assert_eq!((cb, cr), (128, 128), "{m:?} 灰 {v}");
                assert_eq!(y, m.from_rgb(rgb8_to_unit([v, v, v])).0, "{m:?} 灰 {v}");
            }
            for r in (0..=255u8).step_by(17) {
                for g in (0..=255u8).step_by(17) {
                    for b in (0..=255u8).step_by(17) {
                        let t = m.encode_rgb8(r, g, b);
                        let e = m.from_rgb(rgb8_to_unit([r, g, b]));
                        assert!(
                            t.0.abs_diff(e.0) <= 1
                                && t.1.abs_diff(e.1) <= 1
                                && t.2.abs_diff(e.2) <= 1,
                            "{m:?} {r},{g},{b}: {t:?} vs {e:?}"
                        );
                    }
                }
            }
        }
    }

    /// Y'CbCr → R'G'B' → Y'CbCr 往返：量化范围内逐码还原。
    #[test]
    fn test_matrix_round_trip() {
        for m in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for y in (16u8..=235).step_by(7) {
                for c in [(128u8, 128u8), (100, 150), (140, 110)] {
                    let rgb = m.to_rgb(y, c.0, c.1);
                    assert_eq!(m.from_rgb(rgb), (y, c.0, c.1), "{m:?}");
                }
            }
        }
    }
}
