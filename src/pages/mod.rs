// SPDX-License-Identifier: GPL-3.0-or-later
//! 两个工具页。各自是原来那个独立程序的全部状态与面板，互不知晓。
//!
//! * [`avs`]：bdnify —— ASS/SSA/SRT 渲染为 BDN+XML / SUP / PES+MUI
//! * [`supes`]：SUPes —— BDN+XML / SUP / PES 编码与转换为蓝光 PGS

pub mod avs;
pub mod process;
pub mod supes;
