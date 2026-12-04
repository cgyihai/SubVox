// SPDX-License-Identifier: GPL-3.0-or-later
//! 数据层：渲染选项 ↔ CLI 参数、字幕表头、任务队列。
//!
//! 这一层不知道界面存在，也不知道子进程存在，所以可以脱离 egui 单测。

pub mod job;
pub mod languages;
pub mod options;
pub mod subtitle;
