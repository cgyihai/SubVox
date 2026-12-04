// SPDX-License-Identifier: GPL-3.0-or-later
//! 把 BT.709 装不下的颜色收进 709 色域（HDR→SDR 时，源里广色域或比白还亮的颜色）。
//!
//! 两步，每一步都在 Oklab 里严格保持色相：
//!
//! 1. **色度超出 709**（线性 RGB 有负分量）：明度不变，把饱和度 S = C/L 降到该色相
//!    在 709 里的上限；
//! 2. **比白还亮**（有分量 > 1）：三个分量同除以最大分量。Oklab 里 (L, L·S·u) 对应
//!    的线性 RGB 正是 (1, S·u) 的 L³ 倍，所以这一步色相、饱和度都不变，只降亮度。
//!
//! 也就是说：色度（色相 + 饱和度）能保就原样保，只让出亮度；色度本身出了 709，
//! 才让出刚好够的饱和度。这是字幕的意图——同一部片的 SDR 版与 HDR 版，创作者给
//! SDR 的是鲜艳的颜色、给 HDR 的偏灰偏亮。实测某碟（白点 = 正文白 Y131），
//! 转出的 SDR 调色板项：
//!
//! | 源（HDR） | 按分量钳位 | 保亮度、让彩度 | 保绝对彩度 | **本方法** |
//! |---|---|---|---|---|
//! | 橙字 Y127 Cb100 Cr138（亮度≈白，R 是白的 2.1 倍） | Y198 Cb28 Cr152 金黄，色相偏 | Y231 Cb126 Cr130 近白 | Y163 Cb47 Cr175 | **Y163 Cb47 Cr175** 橙 |
//! | 浅鲑色高光 Y155 Cb124 Cr132（约白的 2.5 倍亮） | Y235 纯白，颜色没了 | — | Y179 Cb106 Cr165 饱和度翻倍 | **Y199 Cb114 Cr151** 色度不变 |
//!
//! （HDR 的色度码值看着只差几码，但在 PQ 高亮段、2020 原色下是很明显的颜色：
//! 按标准解码，上面那个高光在 HDR 屏上就是浅鲑色。）
//!
//! 比白亮的近中性色因此收成白（或只带原有那一点色调的白）。
//!
//! 饱和度上限用二分求，不用多项式近似。
//! Oklab 定义与矩阵：<https://bottosson.github.io/posts/oklab/>

/// 线性 709 RGB（白 = 1）→ Oklab (L, a, b)。
pub fn oklab_from_linear(c: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = c;
    let l = 0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b;
    let m = 0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b;
    let s = 0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b;
    let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
    [
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    ]
}

/// Oklab → 线性 709 RGB。
pub fn linear_from_oklab(lab: [f64; 3]) -> [f64; 3] {
    let [ll, a, b] = lab;
    let l = (ll + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (ll - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (ll - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
}

fn in_gamut(c: [f64; 3]) -> bool {
    const EPS: f64 = 1e-9;
    c.iter().all(|v| (-EPS..=1.0 + EPS).contains(v))
}

/// 二分：`ok(lo)` 为真、`ok(hi)` 为假，返回分界处仍为真的一侧。
fn bisect(mut lo: f64, mut hi: f64, ok: impl Fn(f64) -> bool) -> f64 {
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if ok(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// 某个色相（Oklab 单位向量 `u`）在 709 里能达到的最大饱和度 S = C/L。
///
/// (L, L·S·u) 的线性 RGB 是 (1, S·u) 的 L³ 倍，分量是否为负与 L 无关，所以只看
/// L = 1 这一条射线：往外走到第一个分量变负为止。要从里往外找第一次出界：
/// 蓝色附近这条射线出界后还会再回到"非负"（R 先降到 −0.7% 再回到 0，蓝原色
/// 就在回来的那一点上），远处的那一段与色域并不相连。
fn max_saturation(u: [f64; 2]) -> f64 {
    let ok = |s: f64| {
        linear_from_oklab([1.0, s * u[0], s * u[1]])
            .iter()
            .all(|&v| v >= 0.0)
    };
    let mut hi = 0.05;
    while ok(hi) {
        hi *= 1.25;
    }
    bisect(hi / 1.25, hi, ok)
}

/// 收进 [0, 1]³（见模块说明）。域内的颜色原样返回。
pub fn clip_to_709(c: [f64; 3]) -> [f64; 3] {
    if in_gamut(c) {
        return c.map(|v| v.clamp(0.0, 1.0));
    }
    let [l, a, b] = oklab_from_linear(c);
    if l <= 0.0 {
        return [0.0; 3];
    }
    let chroma = a.hypot(b);
    // 中性色经过 Oklab 的立方根也会带上 1e-8 量级的"彩度"
    let rgb = if chroma < 1e-6 {
        [l.powi(3); 3]
    } else {
        let u = [a / chroma, b / chroma];
        let s = (chroma / l).min(max_saturation(u));
        linear_from_oklab([l, l * s * u[0], l * s * u[1]])
    };
    let peak = rgb.iter().cloned().fold(0.0f64, f64::max);
    let k = if peak > 1.0 { 1.0 / peak } else { 1.0 };
    rgb.map(|v| (v * k).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lch(c: [f64; 3]) -> (f64, f64, f64) {
        let [l, a, b] = oklab_from_linear(c);
        (l, a.hypot(b), b.atan2(a))
    }

    fn sdr8(c: [f64; 3]) -> [i32; 3] {
        c.map(|v| (v.clamp(0.0, 1.0).powf(1.0 / 2.4) * 255.0).round() as i32)
    }

    /// 正逆变换互逆（任何一个系数抄错都过不了）；白 = (1, 0, 0)。
    #[test]
    fn test_oklab_round_trip_and_white() {
        let w = oklab_from_linear([1.0; 3]);
        assert!(
            (w[0] - 1.0).abs() < 1e-6 && w[1].abs() < 1e-6 && w[2].abs() < 1e-6,
            "{w:?}"
        );
        for c in [
            [0.2, 0.5, 0.9],
            [1.0, 1.0, 0.1],
            [0.0, 0.7, 0.0],
            [1.3, -0.2, 0.4],
        ] {
            let back = linear_from_oklab(oklab_from_linear(c));
            for k in 0..3 {
                assert!((back[k] - c[k]).abs() < 1e-6, "{c:?} → {back:?}");
            }
        }
    }

    /// 709 原色与二次色的饱和度就是该色相的上限（蓝除外，见 [`max_saturation`]）。
    #[test]
    fn test_max_saturation_of_primaries() {
        for p in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [1.0, 0.0, 1.0],
        ] {
            let (l, ch, h) = lch(p);
            let s = max_saturation([h.cos(), h.sin()]);
            assert!(
                (s - ch / l).abs() < 1e-6,
                "{p:?}: 应为 {}，算得 {s}",
                ch / l
            );
        }
        let (l, ch, h) = lch([0.0, 0.0, 1.0]);
        let s = max_saturation([h.cos(), h.sin()]);
        assert!(s < ch / l && s > 0.8 * ch / l, "蓝 {s}（原色 {}）", ch / l);
    }

    /// 任何域外颜色：落进色域、色相不变；饱和度要么原样、要么是该色相的上限。
    #[test]
    fn test_hue_kept_and_saturation_kept_when_possible() {
        for c in [
            [1.4, 0.2, 0.1],
            [-0.3, 0.7, 0.3],
            [0.1, 0.3, 1.9],
            [1.2, 1.15, 0.1],
            [0.4, 1.2, -0.25],
            [2.13, 0.70, -0.04],
            [1.12, 1.2, 1.3],
            [2.9, 2.7, 2.4],
        ] {
            let f = clip_to_709(c);
            assert!(in_gamut(f), "{c:?} → {f:?}");
            let ((l0, c0, h0), (l1, c1, h1)) = (lch(c), lch(f));
            assert!((h1 - h0).abs() < 1e-6, "色相变了：{c:?} → {f:?}");
            let smax = max_saturation([h0.cos(), h0.sin()]);
            assert!(
                (c1 / l1 - (c0 / l0).min(smax)).abs() < 1e-6,
                "饱和度 {:.4} → {:.4}（上限 {smax:.4}）",
                c0 / l0,
                c1 / l1
            );
        }
    }

    /// 实测的橙字（Y127 Cb100 Cr138，白点 = 正文白）：仍是鲜艳的橙，不是淡肉色，
    /// 也不是按分量钳位的金黄。
    #[test]
    fn test_bright_orange_stays_orange() {
        let f = sdr8(clip_to_709([2.13, 0.70, -0.04]));
        assert_eq!(f[0], 255);
        assert!(f[1] < 190 && f[2] < 60, "{f:?}");
    }

    /// 亮黄（亮度贴着白、又越出一点）：仍是饱和的黄。
    #[test]
    fn test_bright_yellow_stays_yellow() {
        let f = sdr8(clip_to_709([1.2, 1.12, 0.05]));
        assert!(f[0] >= 250 && f[1] >= 240 && f[2] < 110, "{f:?}");
    }

    /// 比白亮好几倍、带淡色调的高光：只降亮度，色调深浅不变——不会被钳成纯白，
    /// 也不会因为明度降下来变得更浓。
    #[test]
    fn test_bright_tint_keeps_its_depth() {
        let c = [2.9, 2.7, 2.4];
        let f = clip_to_709(c);
        for k in 0..3 {
            assert!((f[k] - c[k] / 2.9).abs() < 1e-6, "{f:?}");
        }
    }

    /// 比白亮的中性色收成白；带一点色调的亮白收成只带那一点色调的白；
    /// 域内的颜色不动。
    #[test]
    fn test_bright_neutral_becomes_white() {
        assert_eq!(clip_to_709([1.15, 1.15, 1.15]), [1.0; 3]);
        let f = sdr8(clip_to_709([1.12, 1.2, 1.3]));
        assert!(f.iter().all(|&v| v >= 230) && f[2] == 255, "{f:?}");
        assert_eq!(clip_to_709([0.2, 0.5, 0.9]), [0.2, 0.5, 0.9]);
    }
}
