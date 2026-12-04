// SPDX-License-Identifier: GPL-3.0-or-later
//! 执行层：定位 CLI、驱动子进程、把它的输出翻译成界面能用的事件。
//!
//! * [`locate`]：找到 `supes` 可执行文件（同目录优先，保证便携）
//! * [`event`]：`--progress json` 协议的解析
//! * [`process`]：子进程生命周期与事件泵

pub mod event;
pub mod locate;
pub mod process;
