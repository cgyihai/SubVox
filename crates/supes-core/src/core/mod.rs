// SPDX-License-Identifier: GPL-3.0-or-later
//! 核心模块：BDN 文档到 PGS Epoch 的编码逻辑。
//!
//! 本模块是整个程序的"大脑"，将解析后的 BDN 文档（事件列表）编码为
//! 可直接序列化为 SUP / PES+MUI 的 PGS Epoch 列表。
//!
//! ## 模块分工
//! * `geometry` / `plane` / `pal` / `pgobject`：基础数据结构
//! * `optim`：BDN 事件预处理（去重、周期重绘切分）
//! * `layout`：Epoch 分组与窗口布局（PGS 最多两个窗口，Epoch 内尺寸不可变）
//! * `analyzer`：窗口帧融合分析（SSIM）→ 对象链
//! * `optimise`：调色板动画求解（一条链一张位图 + 每帧 PDS 差分）
//! * `oid`：对象 ID 分配（同 object_id 尺寸不可变，故按尺寸分组 + 双缓冲）
//! * `dsnode`：PG 解码器模型的逐段时间戳
//! * `epoch_encoder`：主编码器（`shaping` 排布 + `assembly` 组装）

pub mod analyzer;
pub mod dsnode;
pub mod epoch_encoder;
pub mod geometry;
pub mod layout;
pub mod oid;
pub mod optim;
pub mod optimise;
pub mod pal;
pub mod pgobject;
pub mod plane;

pub use epoch_encoder::{EpochEncoderConfig, OnInfeasible, encode_document};
