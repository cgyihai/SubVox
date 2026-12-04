// SPDX-License-Identifier: GPL-3.0-or-later
//! 从字幕本身测出 HDR 白点。
//!
//! 实测商业 UHD 碟的字幕白从 82 到 476 尼特不等——这是创作者的选择，文件里
//! 没有记录。HDR→SDR 若按一个固定尼特数换算，有的碟会过亮、有的会发灰；
//! 测出每条字幕自己的白，再把它对到 SDR 的白，才是逐碟准确的。
//!
//! 白点定义为**正文的白**：不透明的中性色里、亮的那一半中**像素最多**的码值。
//! 权重必须是像素数（屏幕上实际露出的面积），不是调色板项出现的次数——实测
//! 一张碟调色板里最亮的常见白是 Y142（按项数占 0.11%），按像素却是 0.00%，正文
//! 实际是 Y132（40%）；按项数取白点，整条字幕转 SDR 后只有 Y198，明显发灰。
//!
//! 取众数而不取"最亮"：同一条字幕里常有比正文略亮的少量元素（片头、强调），
//! 取最亮就会把正文压暗；比正文亮的那部分转 SDR 时按亮度收进白（见
//! [`crate::pgs_color::tone`]），不丢失什么。
//!
//! "亮的那一半"以离群值以外的最亮码值为准（信号值的一半以上），把黑边、阴影
//! 与抗锯齿的过渡灰排除在外。

use crate::pgs_color::transfer::pq_to_nits;

/// 离群阈值：份额低于这个比例的码值不参与"最亮"的判定。
const OUTLIER_SHARE: f64 = 0.001;

/// 正文白信号值低于它就当 HDR 字幕（见 [`WhiteProbe::looks_hdr`]）。
pub const HDR_BODY_WHITE_MAX: f64 = 0.65;

/// 正文白占不透明中性色像素的比例低于它，测出的白点就不可靠（整条字幕是彩色
/// 的，只有描边是中性色）。实测商业碟都在 15% 以上（黑边也算在分母里）。
pub const RELIABLE_SHARE: f64 = 0.05;

/// 正文白的信号值至少要到这里（Y≈82）。实测 HDR 碟最暗的正文白也有 0.49、
/// SDR 碟 0.75；更暗的"白"说明根本没有中性色正文（只有黑描边），不算数。
const MIN_WHITE_SIGNAL: f64 = 0.3;

/// 白点统计（按信号值分 1024 档累加权重）。
#[derive(Debug, Clone)]
pub struct WhiteProbe {
    bins: Vec<u64>,
    total: u64,
}

impl Default for WhiteProbe {
    fn default() -> Self {
        Self {
            bins: vec![0; 1024],
            total: 0,
        }
    }
}

impl WhiteProbe {
    fn add_signal(&mut self, e: f64, weight: u64) {
        let k = (e.clamp(0.0, 1.0) * 1023.0).round() as usize;
        self.bins[k] += weight;
        self.total += weight;
    }

    /// 调色板项（8 bit limited range）。`weight` 是该项在屏幕上占的像素数。
    pub fn add_ycbcr(&mut self, y: u8, cb: u8, cr: u8, alpha: u8, weight: u64) {
        let neutral = cb.abs_diff(128) <= 2 && cr.abs_diff(128) <= 2;
        if neutral && alpha >= 200 {
            self.add_signal((y as f64 - 16.0) / 219.0, weight);
        }
    }

    /// PNG 像素（8 bit 满幅 R'G'B'）。
    pub fn add_rgba8(&mut self, p: [u8; 4]) {
        let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
        if hi - lo <= 3 && p[3] >= 200 {
            self.add_signal(hi as f64 / 255.0, 1);
        }
    }

    pub fn merge(&mut self, other: &WhiteProbe) {
        for (a, b) in self.bins.iter_mut().zip(&other.bins) {
            *a += b;
        }
        self.total += other.total;
    }

    /// 正文白所在的档：(档号, 该档的权重)。
    fn body_white(&self) -> Option<(usize, u64)> {
        if self.total == 0 {
            return None;
        }
        let floor = ((self.total as f64 * OUTLIER_SHARE).ceil() as u64).max(1);
        let top = self.bins.iter().rposition(|&w| w >= floor)?;
        // 同样多时取亮的一档（max_by_key 取最后一个最大值，档号递增）
        (top.div_ceil(2)..=top)
            .map(|k| (k, self.bins[k]))
            .max_by_key(|&(_, w)| w)
            .filter(|&(k, _)| k as f64 / 1023.0 >= MIN_WHITE_SIGNAL)
    }

    /// 测到的白点信号值（0..1）；没有任何不透明中性色时为 `None`。
    pub fn white_signal(&self) -> Option<f64> {
        self.body_white().map(|(k, _)| k as f64 / 1023.0)
    }

    /// 正文白占全部不透明中性色的比例。很低（例如整条字幕是黄字，只有描边
    /// 是中性色）说明测出的白点靠不住，应请用户手动指定。
    pub fn white_share(&self) -> f64 {
        self.body_white()
            .map_or(0.0, |(_, w)| w as f64 / self.total as f64)
    }

    /// 字幕本身看起来是不是 HDR（PQ）信号，按正文白的亮度判断；测不准（几乎没有
    /// 白色正文）时为 `None`。
    ///
    /// UHD 碟的字幕是 1080 行的 PGS，分辨率分不出 HDR / SDR，只能看内容。实测正文白
    /// （按屏幕面积）：HDR 碟 Y123–132（信号 0.49–0.53），SDR 碟 Y181–234（0.75–1.0），
    /// 分界取中间的 0.65（Y158）。
    pub fn looks_hdr(&self) -> Option<bool> {
        if self.white_share() < RELIABLE_SHARE {
            return None;
        }
        self.white_signal().map(|e| e < HDR_BODY_WHITE_MAX)
    }

    /// 按 PQ 解读的白点亮度（尼特）。
    pub fn white_nits_pq(&self) -> Option<f64> {
        self.white_signal().map(pq_to_nits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 大量 Y 132 的白字、零星几个更亮的离群项与少量略亮的元素：白点取正文的
    /// 132，既不被离群项带走，也不被略亮的少数派带走。
    #[test]
    fn test_body_text_white_wins() {
        let mut p = WhiteProbe::default();
        p.add_ycbcr(132, 128, 128, 255, 50_000);
        p.add_ycbcr(131, 128, 128, 255, 20_000); // 正文的抗锯齿
        p.add_ycbcr(142, 129, 127, 255, 1_500); // 略亮的少数元素（真实碟上见过）
        p.add_ycbcr(16, 128, 128, 255, 80_000); // 黑边
        p.add_ycbcr(200, 128, 128, 255, 3); // 离群
        p.add_ycbcr(150, 60, 200, 255, 10_000); // 彩色：不参与
        let e = p.white_signal().unwrap();
        assert!(
            (e * 219.0 + 16.0 - 132.0).abs() < 0.2,
            "{}",
            e * 219.0 + 16.0
        );
        let nits = p.white_nits_pq().unwrap();
        assert!((nits - 123.8).abs() < 1.0, "{nits}");
        let share = p.white_share();
        assert!((share - 50_000.0 / 151_500.0).abs() < 1e-3, "{share}");
    }

    /// 黄字白描边这类几乎没有中性正文的字幕：比例很低，调用方据此提醒。
    #[test]
    fn test_share_is_low_without_neutral_text() {
        let mut p = WhiteProbe::default();
        p.add_ycbcr(16, 128, 128, 255, 90_000);
        p.add_ycbcr(120, 128, 128, 255, 900);
        p.add_ycbcr(180, 30, 150, 255, 200_000); // 黄字：不计入
        assert!(p.white_share() < 0.05, "{}", p.white_share());
    }

    /// HDR / SDR 按正文白判断；没有白色正文时不下结论。
    #[test]
    fn test_looks_hdr() {
        let probe = |y: u8| {
            let mut p = WhiteProbe::default();
            p.add_ycbcr(y, 128, 128, 255, 50_000);
            p.add_ycbcr(16, 128, 128, 255, 40_000);
            p
        };
        for y in [123, 132, 150] {
            assert_eq!(probe(y).looks_hdr(), Some(true), "Y{y}");
        }
        for y in [181, 192, 235] {
            assert_eq!(probe(y).looks_hdr(), Some(false), "Y{y}");
        }
        let mut weak = WhiteProbe::default();
        weak.add_ycbcr(16, 128, 128, 255, 1_000_000);
        weak.add_ycbcr(130, 128, 128, 255, 1_000);
        assert_eq!(weak.looks_hdr(), None);
    }

    #[test]
    fn test_empty_probe_has_no_white() {
        assert!(WhiteProbe::default().white_signal().is_none());
    }

    /// 只有黑描边、没有中性色正文：没有白点，而不是"白点 = 黑"。
    #[test]
    fn test_black_is_not_a_white() {
        let mut p = WhiteProbe::default();
        p.add_ycbcr(16, 128, 128, 255, 1_000_000);
        p.add_ycbcr(120, 128, 128, 255, 100);
        assert!(p.white_signal().is_none());
        assert_eq!(p.white_share(), 0.0);
    }
}
