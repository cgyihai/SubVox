// SPDX-License-Identifier: GPL-3.0-or-later
//! 数据模型层：只描述"是什么"，不碰界面、不碰进程。
//!
//! * [`options`]：编码选项 ↔ CLI 参数（参数的唯一真相源）
//! * [`bdn`]：BDN+XML 表头嗅探，给文件列表填元数据
//! * [`job`]：任务项与任务队列

pub mod bdn;
pub mod job;
pub mod options;
