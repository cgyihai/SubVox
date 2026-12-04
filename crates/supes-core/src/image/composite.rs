// SPDX-License-Identifier: GPL-3.0-or-later
//! 直通 alpha 的像素合成（source-over）。
//!
//! 全流程只此一份实现：BDNXML 多 `<Graphic>` 合并（`bdn::event`）与窗口
//! 帧融合分析（`core::plane`）都调用它。两处若各自实现，分析器看到的像素
//! 会与编码器实际编码的像素产生细微偏差，进而影响包围盒与 SSIM 判断。
//!
//! 采用定点运算（分母 255）而非浮点：结果可复现、无舍入漂移，且更快。

/// `src` 叠加到 `dst` 之上（source-over），alpha 直通不预乘。
#[inline]
pub fn composite_px(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let sa = src[3] as u32;
    // 快速路径：完全不透明直接覆盖
    if sa == 255 {
        return src;
    }
    let da = dst[3] as u32;
    // 结果完全透明时统一归零 RGB。保留残留 RGB 虽然肉眼不可见，
    // 却会被量化器当成有效颜色占用调色板槽位（255 个槽很宝贵）。
    if sa == 0 {
        return if da == 0 { [0, 0, 0, 0] } else { dst };
    }
    // out_a = sa + da*(1-sa)，此处以 255 为分母做定点
    let out_a_255 = sa * 255 + da * (255 - sa);
    if out_a_255 == 0 {
        return [0, 0, 0, 0];
    }
    let blend = |s: u8, d: u8| -> u8 {
        let v = (s as u32) * sa * 255 + (d as u32) * da * (255 - sa);
        ((v + out_a_255 / 2) / out_a_255) as u8
    };
    [
        blend(src[0], dst[0]),
        blend(src[1], dst[1]),
        blend(src[2], dst[2]),
        ((out_a_255 + 127) / 255) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 浮点参考实现，用于验证定点版的等价性。
    fn reference(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
        let sa = src[3] as f64 / 255.0;
        let da = dst[3] as f64 / 255.0;
        let oa = sa + da * (1.0 - sa);
        if oa == 0.0 {
            return [0, 0, 0, 0];
        }
        let b = |s: u8, d: u8| -> u8 {
            let v = (s as f64 * sa + d as f64 * da * (1.0 - sa)) / oa;
            v.round().clamp(0.0, 255.0) as u8
        };
        [
            b(src[0], dst[0]),
            b(src[1], dst[1]),
            b(src[2], dst[2]),
            (oa * 255.0).round() as u8,
        ]
    }

    #[test]
    fn test_edge_cases() {
        assert_eq!(
            composite_px([0, 0, 0, 0], [10, 20, 30, 255]),
            [10, 20, 30, 255]
        );
        assert_eq!(composite_px([1, 2, 3, 4], [9, 9, 9, 0]), [1, 2, 3, 4]);
        assert_eq!(composite_px([0, 0, 0, 0], [10, 20, 30, 128])[3], 128);
        assert_eq!(composite_px([0, 0, 0, 0], [0, 0, 0, 0]), [0, 0, 0, 0]);
    }

    /// 定点实现必须与浮点参考在整个取值域上高度一致
    /// （允许 ±1 的舍入差，这是两种取整方式的固有差别）。
    #[test]
    fn test_matches_float_reference() {
        let mut worst = 0i32;
        for &sa in &[0u8, 1, 37, 64, 128, 200, 254, 255] {
            for &da in &[0u8, 1, 37, 64, 128, 200, 254, 255] {
                for &c in &[0u8, 1, 77, 128, 200, 255] {
                    let src = [c, 255 - c, c / 2, sa];
                    let dst = [255 - c, c, c / 3, da];
                    let a = composite_px(dst, src);
                    let b = reference(dst, src);
                    for k in 0..4 {
                        worst = worst.max((a[k] as i32 - b[k] as i32).abs());
                    }
                }
            }
        }
        assert!(worst <= 1, "定点与浮点实现偏差 {} > 1", worst);
    }
}
