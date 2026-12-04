// SPDX-License-Identifier: GPL-3.0-or-later
//! PGS 模块：Presentation Graphic Stream 段结构、RLE 编码、时戳转换、合规性校验。
//!
//! 本模块包含蓝光 PGS 规范定义的二进制段结构（PCS/WDS/PDS/ODS/ENDS）、
//! PGS 专用 RLE 编码器（US 7912305 B1 专利算法）、时码（TC）到 PTS 的转换，
//! 以及流合规性校验（PTS/DTS 合理性、DisplaySet 结构、传输负载）。

pub mod compliance;
pub mod rle;
pub mod segment;
pub mod timecode;

pub use segment::Epoch;
