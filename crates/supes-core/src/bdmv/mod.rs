// SPDX-License-Identifier: GPL-3.0-or-later
//! 蓝光播放列表与片段信息，以及"肉酱盘"字幕分割的时间轴。SUPes（CLI）与 SubView
//! 共用这一份。
//!
//! # 肉酱盘
//!
//! 正片由几十上百个 m2ts 片段按播放列表（`BDMV/PLAYLIST/*.mpls`）的顺序无缝拼成，
//! 每个片段里各有一条 PG 字幕流。拿到的整片字幕（按播放列表 remux 出来的连续时间
//! 轴）要切回每个片段，Scenarist 按片段制作时字幕才能与画面对齐。
//!
//! # 数据源
//!
//! **只用 MPLS / CLPI**，不用 BDInfo 之类的报告：它们读的也是这两个文件，只是把
//! 时间四舍五入成毫秒文本，精度在转述中丢了——23.976 fps 一帧 41.708… ms，不是整
//! 毫秒，几十个片段累加下来就差出整帧。
//!
//! # 时间轴（按实测定下的规则）
//!
//! 片段时长 `OUT − IN`（45 kHz）**不是**整数个 tick：23.976 fps 一帧是 1876.875
//! tick，MPLS 里存的是截断值（实测每段都比整帧少不到 1 tick）。所以每个片段**先按帧
//! 取整、再累加帧数**；直接累加 tick 会一段段漂下去。
//!
//! 以《玩具总动员 5》（79 个片段）为基准核对：用盘上自带的中文字幕，按播放列表 remux
//! 成整片 SUP，再按本规则切回——4368 个显示集**全部**落在正确的片段、正确的帧上，与
//! 各片段 m2ts 里原本的字幕逐帧一致。
//!
//! 片段内的零点是该片段的 IN（= m2ts 里第一帧视频，实测 PTS 恰为 IN × 2）。
//!
//! 跨片段边界的字幕照原盘的做法切开，并与片段边界留出几帧（[`timeline::Guard`]）。
//!
//! 本模块在 SUPes CLI、SUPes_GUI、SubView、SubVox 里各有一份，**逐字节相同**
//! （三个 GUI 的 `tests/shared_modules.rs` 负责核对）。改动时几边一起改。

// 各项目只用到其中一部分：没用到的公开项与再导出不算死代码
#![allow(dead_code, unused_imports)]

pub mod clpi;
pub mod disc;
pub mod mpls;
pub mod stream;
pub mod timeline;

pub use disc::{Candidate, Loaded, load};
pub use mpls::{PlayItem, Playlist};
pub use timeline::Source;
pub use timeline::{FrameRate, Guard, Piece, Segment, Segmentation, Span};
