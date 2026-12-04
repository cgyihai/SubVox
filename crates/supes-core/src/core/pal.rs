// SPDX-License-Identifier: GPL-3.0-or-later
//! 调色板结构与解码器调色板管理。
//!
//! - `PalMap`：稀疏调色板（索引 → YCrCbA 条目）
//! - `PgPalette`：解码器内部调色板槽（版本号 + 锁定时刻）
//! - `PaletteManager`：8 个调色板槽的分配器，确保 PDS 写入不会
//!   覆盖仍在显示中的调色板（硬件解码器约束）

use crate::pgs::segment::PaletteEntry;
use std::collections::BTreeMap;

/// 稀疏调色板：索引 → YCrCbA。
pub type PalMap = BTreeMap<u8, PaletteEntry>;

/// 合并调色板（`other` 覆盖 `base`，对应 Python `pal | other`）。
pub fn pal_or(base: &PalMap, other: &PalMap) -> PalMap {
    let mut out = base.clone();
    for (k, v) in other {
        out.insert(*k, *v);
    }
    out
}

/// 解码器内部调色板槽。
#[derive(Debug, Clone)]
struct PgPalette {
    version: u32,
    /// 锁定截止 PTS（ticks）。写入必须发生在此之后。
    pts_ticks: i64,
}

impl PgPalette {
    fn new() -> Self {
        Self {
            version: 0,
            pts_ticks: i64::MIN,
        }
    }

    fn writable_at(&self, dts_ticks: i64) -> bool {
        self.pts_ticks < dts_ticks
    }

    fn lock_until(&mut self, pts_ticks: i64) {
        self.pts_ticks = pts_ticks;
        self.version += 1;
    }

    fn version_as_byte(&self) -> u8 {
        (self.version.wrapping_sub(1) & 0xFF) as u8
    }
}

/// 调色板管理器：跟踪解码器 8 个调色板的占用情况。
pub struct PaletteManager {
    palettes: Vec<PgPalette>,
}

impl PaletteManager {
    pub fn new() -> Self {
        Self {
            palettes: (0..8).map(|_| PgPalette::new()).collect(),
        }
    }

    /// 找到在给定 DTS 时可写的调色板 ID（优先选版本消耗最少的）。
    pub fn get_palette(&self, dts_ticks: i64) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (k, p) in self.palettes.iter().enumerate() {
            if p.writable_at(dts_ticks) {
                let better = match best {
                    None => true,
                    Some(b) => (self.palettes[b].version >> 8) > (p.version >> 8),
                };
                if better {
                    best = Some(k);
                }
            }
        }
        best
    }

    /// 锁定调色板直至其 PTS 过去。返回是否成功。
    pub fn lock_palette(&mut self, palette_id: usize, pts_ticks: i64, dts_ticks: i64) -> bool {
        let p = &mut self.palettes[palette_id];
        if p.writable_at(dts_ticks) {
            p.lock_until(pts_ticks);
            true
        } else {
            false
        }
    }

    /// 获取调色板当前版本字节（须在 lock 之后调用）。
    pub fn get_palette_version(&self, palette_id: usize) -> u8 {
        self.palettes[palette_id].version_as_byte()
    }

    /// 延长某个调色板槽的占用到 `pts_ticks`，**不增加版本号**。
    ///
    /// 用于「只改合成对象、不重发 PDS」的 DisplaySet：解码器里那张调色板的内容
    /// 一个字节都没变，版本号也就不能变——合规校验要求同一 `palette_id` 的版本号
    /// 按 1 递增，没有 PDS 的帧不该凭空占掉一个版本号（否则后续真正写 PDS 时
    /// 会出现版本跳号，Scenarist 侧会判为调色板版本不连续）。
    ///
    /// 只延长不缩短：`pts_ticks` 比现值早时不回退，避免把仍在使用中的槽提前释放。
    pub fn hold(&mut self, palette_id: usize, pts_ticks: i64) {
        let p = &mut self.palettes[palette_id];
        if pts_ticks > p.pts_ticks {
            p.pts_ticks = pts_ticks;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_palette_manager_cycle() {
        let mut pm = PaletteManager::new();
        let id = pm.get_palette(100).unwrap();
        assert!(pm.lock_palette(id, 1000, 100));
        // 同一 DTS 无法再次锁定同一调色板
        assert!(!pm.lock_palette(id, 2000, 500));
        // 但可以拿到另一个
        let id2 = pm.get_palette(500).unwrap();
        assert_ne!(id, id2);
        // pts 过后可重新使用
        assert!(pm.lock_palette(id, 3000, 1500));
    }
}
