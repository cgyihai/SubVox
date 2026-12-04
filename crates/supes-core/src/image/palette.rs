// SPDX-License-Identifier: GPL-3.0-or-later
//! 调色板与色彩空间转换。
//!
//! PGS 调色板使用 YCrCbA 4:4:4 格式（limited range）：
//! - Y ∈ [16, 235]
//! - Cb, Cr ∈ [16, 240]
//! - A ∈ [0, 255]
//!
//! 内部存储顺序为 Y, Cr, Cb, A（PGS 历史规范，Cr 在 Cb 前）。
//!
//! 支持三种 BT 矩阵：BT.601（SD）、BT.709（HD，默认）、BT.2020（UHD）。

/// 色彩空间矩阵。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

/// 将一个 RGBA 颜色转换为 YCrCbA limited range（PGS 内部存储顺序）。
///
/// 返回 `(Y, Cr, Cb, A)`，全部为 u8；alpha 直通。系数表在共享色彩库里
/// （[`crate::pgs_color::Matrix::encode_rgb8`]），SubView 的编码器用的是同一份。
pub fn rgba_to_ycrcba(r: u8, g: u8, b: u8, a: u8, matrix: ColorMatrix) -> (u8, u8, u8, u8) {
    let (y, cb, cr) = matrix.to_pgs().encode_rgb8(r, g, b);
    (y, cr, cb, a)
}

impl ColorMatrix {
    /// 对应的共享色彩库矩阵（`crate::pgs_color`，与 SubView 里的那份逐字节相同）。
    pub fn to_pgs(self) -> crate::pgs_color::Matrix {
        match self {
            ColorMatrix::Bt601 => crate::pgs_color::Matrix::Bt601,
            ColorMatrix::Bt709 => crate::pgs_color::Matrix::Bt709,
            ColorMatrix::Bt2020 => crate::pgs_color::Matrix::Bt2020,
        }
    }

    pub fn from_pgs(m: crate::pgs_color::Matrix) -> Self {
        match m {
            crate::pgs_color::Matrix::Bt601 => ColorMatrix::Bt601,
            crate::pgs_color::Matrix::Bt709 => ColorMatrix::Bt709,
            crate::pgs_color::Matrix::Bt2020 => ColorMatrix::Bt2020,
        }
    }

    /// 宽容解析 `colorSpace` 的写法："BT.709"、"bt-709"、"709" 都认（实际解析
    /// 在共享色彩库里，与 SubView 的 `Matrix::parse` 同一份代码）。认不出的
    /// 返回 `None`（当作没标注，交给按高度的默认推断）。
    pub fn parse(value: &str) -> Option<Self> {
        crate::pgs_color::Matrix::parse(value).map(Self::from_pgs)
    }

    /// Scenarist 在 `colorSpace="..."` 里的写法。
    pub fn label(self) -> &'static str {
        self.to_pgs().label()
    }
}

/// [`rgba_to_ycrcba`] 的逆变换：YCrCbA limited range → 直通 alpha 的 RGBA。
///
/// 用于把现成的 SUP 渲染回像素（SUP → BDN+XML）。矩阵必须与编码时用的那个
/// 一致，颜色才对得上；重编码（SUP → 重新编码的 PES）时用同一个矩阵转回去，
/// 一来一回相互抵消。换算本身在共享色彩库里（[`crate::pgs_color::Matrix::to_rgb`]）。
pub fn ycrcba_to_rgba(y: u8, cr: u8, cb: u8, a: u8, matrix: ColorMatrix) -> [u8; 4] {
    let [r, g, b] = crate::pgs_color::unit_to_rgb8(matrix.to_pgs().to_rgb(y, cb, cr));
    [r, g, b, a]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGB → YCrCb → RGB 往返：三种矩阵下误差都只剩 limited range 的量化取整。
    ///
    /// 这是 SUP → BDN 还原颜色、再重编码回去不走样的前提。
    #[test]
    fn test_ycrcba_round_trip_all_matrices() {
        for m in [ColorMatrix::Bt601, ColorMatrix::Bt709, ColorMatrix::Bt2020] {
            let mut worst = 0i32;
            for &(r, g, b) in &[
                (0u8, 0u8, 0u8),
                (255, 255, 255),
                (255, 0, 0),
                (0, 255, 0),
                (0, 0, 255),
                (240, 200, 60),
                (12, 34, 56),
                (128, 128, 128),
            ] {
                let (y, cr, cb, a) = rgba_to_ycrcba(r, g, b, 200, m);
                let back = ycrcba_to_rgba(y, cr, cb, a, m);
                for (x, z) in [r, g, b].iter().zip(back.iter()) {
                    worst = worst.max((*x as i32 - *z as i32).abs());
                }
                assert_eq!(back[3], 200, "alpha 必须直通");
            }
            assert!(worst <= 3, "{m:?} 往返误差 {worst}，超出量化取整的范围");
        }
    }

    #[test]
    fn test_rgba_to_ycrcba_bt709() {
        // 白色 (255, 255, 255, 255) → Y=235, Cb=128, Cr=128
        let (y, cr, cb, a) = rgba_to_ycrcba(255, 255, 255, 255, ColorMatrix::Bt709);
        assert_eq!(y, 235);
        assert_eq!(cr, 128);
        assert_eq!(cb, 128);
        assert_eq!(a, 255);

        // 黑色 (0, 0, 0, 255) → Y=16, Cb=128, Cr=128
        let (y, cr, cb, _) = rgba_to_ycrcba(0, 0, 0, 255, ColorMatrix::Bt709);
        assert_eq!(y, 16);
        assert_eq!(cr, 128);
        assert_eq!(cb, 128);

        // 纯透明 (0, 0, 0, 0) → Y=16, Cb=128, Cr=128, A=0
        let (y, cr, cb, a) = rgba_to_ycrcba(0, 0, 0, 0, ColorMatrix::Bt709);
        assert_eq!(y, 16);
        assert_eq!(a, 0);
        let _ = (cr, cb);
    }

    #[test]
    fn test_red_green_blue() {
        // limited range：纯红 (255,0,0) BT.709: Y=0.2126*219+16=62.6→63, Cr=112+128=240
        let (y, cr, cb, _) = rgba_to_ycrcba(255, 0, 0, 255, ColorMatrix::Bt709);
        assert!(y > 55 && y < 70, "纯红 Y={}", y);
        assert_eq!(cr, 240);
        let _ = cb;

        // 纯绿 (0,255,0): Y=0.7152*219+16=172.6→173
        let (y, _, _, _) = rgba_to_ycrcba(0, 255, 0, 255, ColorMatrix::Bt709);
        assert!(y > 165 && y < 185, "纯绿 Y={}", y);
    }

    /// 色彩矩阵正确性验证：标准 ITU-R 浮点系数 vs 8 位定点近似系数
    ///
    /// 早期实现的 BT.709 r2y 矩阵（8 位定点近似）：
    ///   [0.183, 0.614, 0.062]
    ///   [-0.101, -0.339, 0.439]
    ///   [0.439, -0.399, -0.040]
    ///
    /// 当前实现 (palette.rs:44-49) 的 BT.709 r2y 矩阵：
    ///   [0.2126, 0.7152, 0.0722]   ← 标准ITU-R BT.709
    ///   [-0.1146, -0.3854, 0.5000]
    ///   [0.5000, -0.4542, -0.0458]
    ///
    /// 定点近似系数存在量化误差，本测试验证标准系数下关键颜色的输出。
    #[test]
    fn test_compare_matrix_variants() {
        // 早期 8 位定点近似的 BT.709 r2y 矩阵（full-range 输入，limited-range 输出）：
        //   [0.183, 0.614, 0.062, 0],
        //   [-0.101, -0.339, 0.439, 0],
        //   [0.439, -0.399, -0.040, 0],
        //   [0, 0, 0, 1]
        // 旧实现还会做 +16/+128 偏移和 [16,235]/[16,240] 限幅

        // PGS 调色板为 limited range（Y×219/255，C×224/255），
        // 使用标准 ITU-R 浮点系数（0.183≈0.2126×219/255）。
        // 旧实现用 full-range 系数 + 16 偏移，亮色 Y 溢出被钳位 → 色彩偏亮失真。

        // 纯白 (255,255,255)：Y = 219 + 16 = 235（精确，无钳位）
        let (y_rust, _cr_rust, _cb_rust, _) =
            rgba_to_ycrcba(255, 255, 255, 255, ColorMatrix::Bt709);
        assert_eq!(y_rust, 235, "纯白 Y 应为 235");

        // 纯黑 (0,0,0)
        let (y_rust, _, _, _) = rgba_to_ycrcba(0, 0, 0, 255, ColorMatrix::Bt709);
        assert_eq!(y_rust, 16, "纯黑 Y 应为 16");

        // 纯红 (255,0,0)：Y = 0.2126*219+16 = 62.6 → 63（标准系数舍入同为 63）
        let (y_rust, cr_rust, _, _) = rgba_to_ycrcba(255, 0, 0, 255, ColorMatrix::Bt709);
        assert_eq!(y_rust, 63, "纯红 Y 应为 63（limited range）");
        // Cr = 0.5*224 + 128 = 240（精确，无钳位）
        assert_eq!(cr_rust, 240, "纯红 Cr 应为 240");

        // 纯绿 (0,255,0)：Y = 0.7152*219+16 = 172.6 → 173
        let (y_rust, _, _, _) = rgba_to_ycrcba(0, 255, 0, 255, ColorMatrix::Bt709);
        assert_eq!(y_rust, 173, "纯绿 Y 应为 173（limited range）");

        // 纯蓝 (0,0,255)：Y = 0.0722*219+16 = 31.8 → 32
        let (y_rust, _, cb_rust, _) = rgba_to_ycrcba(0, 0, 255, 255, ColorMatrix::Bt709);
        assert_eq!(y_rust, 32, "纯蓝 Y 应为 32（limited range）");
        assert_eq!(cb_rust, 240, "纯蓝 Cb 应为 240");
    }

    /// 验证半透明像素的 alpha 直通
    ///
    /// 确保不同 alpha 级别（0/64/128/192/255）都被正确保留，
    /// 不被强制为 0 或 255。这关系到淡入淡出的渐变质量。
    #[test]
    fn test_alpha_passthrough_all_levels() {
        for &alpha in &[0u8, 64, 128, 192, 255] {
            let (_, _, _, a) = rgba_to_ycrcba(200, 100, 50, alpha, ColorMatrix::Bt709);
            assert_eq!(a, alpha, "alpha={} 应被直通保留", alpha);
        }
    }

    /// 验证三种色彩矩阵的关键差异
    ///
    /// 同一 RGB 颜色在不同矩阵下应产生不同的 Y 值，
    /// 确保 BT.601/709/2020 三套矩阵确实不同且都正确。
    #[test]
    fn test_three_matrices_produce_different_y() {
        // 纯绿 (0,255,0) 在三套矩阵下的 Y 值（limited range）：
        // BT.601:  0.587*219+16 = 144.6 → 145
        // BT.709:  0.7152*219+16 = 172.6 → 173
        // BT.2020: 0.6780*219+16 = 164.5 → 164/165
        let (y601, _, _, _) = rgba_to_ycrcba(0, 255, 0, 255, ColorMatrix::Bt601);
        let (y709, _, _, _) = rgba_to_ycrcba(0, 255, 0, 255, ColorMatrix::Bt709);
        let (y2020, _, _, _) = rgba_to_ycrcba(0, 255, 0, 255, ColorMatrix::Bt2020);

        assert_ne!(y601, y709, "BT.601 和 BT.709 应产生不同 Y");
        assert_ne!(y709, y2020, "BT.709 和 BT.2020 应产生不同 Y");
        assert_ne!(y601, y2020, "BT.601 和 BT.2020 应产生不同 Y");

        // 验证 BT.709 纯绿 Y 最大（绿色在 BT.709 中权重最高）
        assert!(y709 > y601, "BT.709 纯绿 Y 应 > BT.601");
        assert!(y709 > y2020, "BT.709 纯绿 Y 应 > BT.2020");

        // 验证值在合理范围（limited range）
        assert!(y601 > 135 && y601 < 155, "BT.601 纯绿 Y={}", y601);
        assert!(y709 > 165 && y709 < 185, "BT.709 纯绿 Y={}", y709);
        assert!(y2020 > 155 && y2020 < 175, "BT.2020 纯绿 Y={}", y2020);
    }
}
