// SPDX-License-Identifier: GPL-3.0-or-later
//! SUP 文件写出器。
//!
//! SUP 文件就是所有 Epoch 的所有 DisplaySet 的所有段按顺序拼接的
//! 字节流。每个段含 13 字节 PGS 头部（"PG" + PTS + DTS + type + length）
//! 和段负载。

use super::atomic::AtomicFile;
use crate::pgs::Epoch;
use anyhow::{Context, Result};
use std::io::Write;
use std::path::Path;

/// SUP 文件写出器。
pub struct SupWriter;

impl SupWriter {
    /// 将 Epoch 列表写为 SUP 文件。
    ///
    /// 文件格式：所有段的字节序列按顺序连接，无额外封装。
    pub fn write(path: &Path, epochs: &[Epoch]) -> Result<()> {
        let mut writer = AtomicFile::create(path)?;

        let mut total_bytes = 0usize;
        let mut total_segments = 0usize;
        for epoch in epochs {
            for ds in &epoch.display_sets {
                for seg in &ds.segments {
                    let bytes = seg.to_bytes();
                    writer.write_all(&bytes).context("写入 SUP 段失败")?;
                    total_bytes += bytes.len();
                    total_segments += 1;
                }
            }
        }
        writer.commit()?;

        log::info!(
            "SUP 写出完成：{} 个段，{} 字节（{} KB）",
            total_segments,
            total_bytes,
            total_bytes / 1024
        );
        Ok(())
    }
}
