// SPDX-License-Identifier: GPL-3.0-or-later
//! 传输曲线：信号值（0..1）↔ 屏幕亮度（cd/m²，即尼特）。

/// SMPTE ST 2084（PQ）常量，按标准写成有理数，不写近似小数。
const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = 2523.0 / 4096.0 * 128.0;
const C1: f64 = 3424.0 / 4096.0;
const C2: f64 = 2413.0 / 4096.0 * 32.0;
const C3: f64 = 2392.0 / 4096.0 * 32.0;

/// PQ 的绝对亮度上限。
pub const PQ_PEAK_NITS: f64 = 10_000.0;

/// PQ EOTF：信号 → 尼特。
pub fn pq_to_nits(e: f64) -> f64 {
    let p = e.clamp(0.0, 1.0).powf(1.0 / M2);
    let num = (p - C1).max(0.0);
    PQ_PEAK_NITS * (num / (C2 - C3 * p)).powf(1.0 / M1)
}

/// PQ 逆 EOTF：尼特 → 信号。
pub fn nits_to_pq(nits: f64) -> f64 {
    let y = (nits / PQ_PEAK_NITS).clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

/// BT.1886 EOTF（黑电平取 0）：SDR 信号 → 相对亮度（白 = 1）。
///
/// 黑电平取 0 是 BT.2087 / BT.2408 做 SDR↔HDR 换算时的约定，也让白与黑
/// 两端在互转中都严格不动。
pub fn sdr_to_linear(e: f64) -> f64 {
    e.max(0.0).powf(2.4)
}

/// BT.1886 逆 EOTF：相对亮度（白 = 1）→ SDR 信号。
pub fn linear_to_sdr(l: f64) -> f64 {
    l.max(0.0).powf(1.0 / 2.4)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 与 BT.2100 / BT.2408 给出的参考值逐位对照。
    #[test]
    fn test_pq_reference_values() {
        assert!(
            (nits_to_pq(100.0) - 0.508078).abs() < 1e-5,
            "{}",
            nits_to_pq(100.0)
        );
        assert!(
            (nits_to_pq(203.0) - 0.580689).abs() < 1e-5,
            "{}",
            nits_to_pq(203.0)
        );
        assert!(
            (nits_to_pq(1000.0) - 0.751827).abs() < 1e-5,
            "{}",
            nits_to_pq(1000.0)
        );
        assert!((nits_to_pq(10_000.0) - 1.0).abs() < 1e-12);
        assert_eq!(nits_to_pq(0.0), C1.powf(M2)); // PQ 的零点
    }

    #[test]
    fn test_pq_round_trip() {
        for n in [0.1, 1.0, 48.0, 100.0, 203.0, 1000.0, 4000.0] {
            let back = pq_to_nits(nits_to_pq(n));
            assert!((back - n).abs() / n < 1e-9, "{n} → {back}");
        }
    }

    #[test]
    fn test_sdr_round_trip() {
        for e in [0.0, 0.1, 0.5, 0.9, 1.0] {
            assert!((linear_to_sdr(sdr_to_linear(e)) - e).abs() < 1e-12);
        }
    }
}
