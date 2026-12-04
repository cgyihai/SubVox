// SPDX-License-Identifier: GPL-3.0-or-later
//! SubVox 的库部分：两个工具的数据层与执行层，外加语言与配置。
//!
//! 界面是二进制 crate，但**参数映射与协议解析不是界面的事**，它们放在这里，
//! 集成测试才能拿真货来验（`tests/` 下用的就是这里的 `Options`，而不是抄一份）。
//!
//! ```text
//! avs/      bdnify：ASS/SSA/SRT 渲染为 BDN+XML / SUP / PES+MUI
//! supes/    SUPes：BDN+XML / SUP / PES 编码与转换为蓝光 PGS
//! bdmv/     蓝光播放列表解析：SUPes 页「导入识别」（肉酱盘分割）当场认片段用
//! i18n      界面语言（中文 / English）
//! config    exe 旁边的 subvox.ini
//! ```
//!
//! 两个工具的 `model` / `runner` 互不知晓，也都不知道界面的存在。

pub mod config;
pub mod i18n;

/// 蓝光播放列表（MPLS / CLPI）解析与肉酱盘分割时间轴。
///
/// 合并后只有 `supes-core` 里的一份实现，这里直接重导出：界面当场识别的片段，
/// 与 CLI 实际切出来的必然是同一回事。
pub use supes_core::bdmv;

/// bdnify：字幕渲染（旧名 avs2bdnxml，模块名沿用 `avs`）。
pub mod avs {
    pub mod model;
    pub mod runner;
}

/// SUPes：字幕编码 / 转换。
pub mod supes {
    pub mod model;
    pub mod runner;
}
