// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN 模块：解析 Sony BDN XML 字幕文件及其引用的 PNG 资源。
//!
//! BDNXML 是一种基于 XML 的蓝光字幕描述格式，每个事件（Event）指定
//! 一段显示时间（InTC/OutTC）和一个或多个 PNG 图像（Graphic）及其位置。
//!
//! 典型结构：
//! ```xml
//! <BDN>
//!   <Description>
//!     <VideoFormat>
//!       <Format VideoFormat="1080p" FrameRate="23.976" DropFrame="False"/>
//!     </VideoFormat>
//!   </Description>
//!   <Events>
//!     <Event InTC="00:00:01:00" OutTC="00:00:03:00" Forced="False">
//!       <Graphic X="100" Y="200" Width="800" Height="100">image001.png</Graphic>
//!     </Event>
//!     ...
//!   </Events>
//! </BDN>
//! ```

pub mod effect;
pub mod event;
pub mod overlap;
pub mod palette;
pub mod xml;

#[allow(unused_imports)]
pub use effect::{Anchor, Effect, EffectKind, EffectStats, expand_events_in};
#[allow(unused_imports)]
pub use event::{BdnEvent, BdnFormat, ClipRect, ColorFactor, FxFrame, GraphicSpec};
pub use xml::BdnDocument;
