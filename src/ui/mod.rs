// SPDX-License-Identifier: GPL-3.0-or-later
//! 外壳与共用界面件：只负责画和收集输入，状态放在 [`crate::app::App`] 与各页里。
//!
//! * [`theme`]：字体、配色、卡片与按钮样式（两个工具本来就是同一套）
//! * [`window_chrome`]：自绘窗口外框（拖动、窗口按钮、四边缩放）
//! * [`log_console`]：日志控制台外观
//! * [`title_bar`]：标题栏（语言、深浅色、窗口按钮）
//! * [`icons`]：线性图标（Lucide 几何，画出来的）
//! * [`sidebar`]：左侧导航
//! * [`settings`]：设置页
//! * [`modal`]：弹窗外壳（头部 + 正文，开了云母时透着壁纸）

pub mod anim;
pub mod cli_help;
pub mod color_wheel;
pub mod icons;
pub mod log_console;
pub mod mica;
pub mod modal;
pub mod settings;
pub mod sidebar;
pub mod theme;
pub mod title_bar;
pub mod updater;
pub mod window_chrome;
