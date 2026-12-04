// SPDX-License-Identifier: GPL-3.0-or-later
//! SUPes 核心库：BDN+XML / SUP / PES+MUI 的解析、编码、转换与写出。
//!
//! CLI（`src/main.rs`）只是这套库的命令行外壳；GUI 也通过本库共享播放列表
//! 与时间轴实现。模块保持公开，便于同一 workspace 内的其它前端复用。

pub mod bdmv;
pub mod bdn;
pub mod cli;
pub mod cli_runner;
pub mod convert;
pub mod core;
pub mod encoder;
pub mod image;
pub mod output;
pub mod pgs;
pub mod pgs_color;
pub mod progress;
pub mod sup;
