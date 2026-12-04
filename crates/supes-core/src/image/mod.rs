// SPDX-License-Identifier: GPL-3.0-or-later
//! 图像处理模块：调色板、色彩空间转换、libimagequant 量化集成。
//!
//! 量化流程：
//! 1. PNG RGBA → libimagequant 量化 → (索引位图, RGBA 调色板)
//! 2. RGBA 调色板 → BT.709/601/2020 矩阵 → YCrCbA limited range 调色板
//! 3. 索引 0xFF 强制为透明（PGS 约定）

pub mod composite;
pub mod palette;

pub use palette::ColorMatrix;
