// SPDX-License-Identifier: GPL-3.0-or-later
//! 共享模块单一真相源守护。
//!
//! 合并前 GUI 与 SUPes CLI 各有一份 MPLS/CLPI/时间轴实现。合并后唯一实现是
//! `crates/supes-core/src/bdmv`，界面通过 `pub use supes_core::bdmv` 使用同一份代码。
//! 这条测试防止旧副本或第二份实现悄悄回来——分割时间轴一旦分叉，界面识别的片段
//! 就会和 CLI 产物对不上。

use std::path::PathBuf;

#[test]
fn test_bdmv_has_one_canonical_implementation() {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(
        here.join("crates/supes-core/src/bdmv/mod.rs").is_file(),
        "缺少 supes-core 的唯一 BDMV 实现"
    );
    assert!(
        !here.join("src/bdmv").exists(),
        "src/bdmv 是合并前的重复副本；请改用 supes_core::bdmv"
    );
    assert!(
        !here.join("crates/bdnify-core/src/bdmv").exists(),
        "渲染核心不应再复制 BDMV 分割实现"
    );
}
