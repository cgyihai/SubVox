// SPDX-License-Identifier: GPL-3.0-or-later
//! 输出模块：SUP 文件与 PES+MUI 文件写出。
//!
//! - SUP 文件：所有 Epoch 的段按顺序拼接，每段含 13 字节 PGS 头部。
//! - PES+MUI 文件：
//!   - PES（.pes）：每段去掉 PGS 头部前 10 字节（"PG" + PTS + DTS），
//!     保留 type(1) + length(2) + payload。
//!   - MUI（.mui）：头 `[0x00, 0x00, 0x00, 0x03]` + 每段记录
//!     `type(1) + length(4) + TSPair(9)` + 尾 `[0xFF, 0x00*13]`。
//!   - TSPair 使用 33 位 DTS/PTS + 54e6 偏移（TSOffset.MUIES）。
//!
//! 所有产物都经 [`atomic::AtomicFile`] 写出：写完才以正式文件名出现，
//! 中途被打断不会留下"名字对、内容缺一半"的文件。

pub(crate) mod atomic;
pub mod pes_mui_writer;
pub mod sup_writer;

pub use pes_mui_writer::PesMuiWriter;
pub use sup_writer::SupWriter;
