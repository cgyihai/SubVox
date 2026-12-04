// SPDX-License-Identifier: GPL-3.0-or-later
//! PG 对象与解码器对象缓冲模型。
//!
use crate::core::geometry::Rect;
use std::collections::BTreeMap;

/// 一个"预期对象"：窗口内一段连续事件融合成的单一位图对象。
///
/// - `f`：对象起始事件索引（Epoch 内）
/// - `mask[j]`：事件 f+j 时对象是否可见
/// - `boxes[j]`：事件 f+j 时内容的包围盒（窗口相对坐标）
/// - `bbox`：对象整个生命周期的内容包围盒（窗口相对坐标）
/// - `ext_range`：扩展可见期上限（用于调色板更新链中保持旧对象不闪烁）
#[derive(Debug, Clone)]
pub struct ProspectiveObject {
    pub f: usize,
    pub mask: Vec<bool>,
    pub boxes: Vec<Rect>,
    pub bbox: Rect,
    pub ext_range: usize,
}

impl ProspectiveObject {
    pub fn new(f: usize, mask: Vec<bool>, boxes: Vec<Rect>, bbox: Rect) -> Self {
        assert_eq!(mask.len(), boxes.len());
        assert!(mask.iter().any(|&m| m), "对象必须至少有一帧可见");
        assert!(bbox.area() > 0);
        let ext_range = f + mask.len();
        Self {
            f,
            mask,
            boxes,
            bbox,
            ext_range,
        }
    }

    /// 对象在给定事件帧是否处于活动期（已定义且未过期）。
    pub fn is_active(&self, frame: usize) -> bool {
        frame >= self.f && frame < self.f + self.mask.len()
    }

    /// 对象在给定事件帧是否可见。
    pub fn is_visible(&self, frame: usize) -> bool {
        if self.is_active(frame) {
            self.mask[frame - self.f]
        } else {
            false
        }
    }

    /// 对象在给定事件帧的内容包围盒。
    pub fn get_bbox_at(&self, frame: usize) -> Option<Rect> {
        if self.is_active(frame) {
            Some(self.boxes[frame - self.f])
        } else {
            None
        }
    }

    /// 设置扩展可见期上限。
    pub fn set_extended_visibility_limit(&mut self, f_max: usize) {
        self.ext_range = f_max;
    }

    /// 活动期外的扩展可见性（保持旧对象显示直到窗口被清空）。
    pub fn is_visible_extended(&self, frame: usize) -> bool {
        debug_assert!(frame >= self.f && !self.is_active(frame));
        frame < self.ext_range
    }
}

/// 解码器对象缓冲槽。
#[derive(Debug, Clone)]
pub struct BufferSlot {
    pub width: usize,
    pub height: usize,
}

impl BufferSlot {
    pub fn size(&self) -> usize {
        self.width * self.height
    }
}

/// PG 解码器对象缓冲（4MB 上限，最多 64 个对象槽）。
///
/// 一个 Epoch 内对象槽的尺寸一旦分配不可变；
/// `set_pts_dts` 在遇到新 object_id 时分配槽并校验尺寸一致性。
pub struct PGObjectBuffer {
    max_size: usize,
    slots: BTreeMap<usize, BufferSlot>,
}

impl PGObjectBuffer {
    /// 解码对象缓冲总大小（字节）。
    pub const DECODED_BUF_SIZE: usize = 4 * 1024 * 1024;
    const MAX_OBJECTS: usize = 64;

    pub fn new() -> Self {
        Self {
            max_size: Self::DECODED_BUF_SIZE,
            slots: BTreeMap::new(),
        }
    }

    pub fn get_free_size(&self) -> usize {
        let used: usize = self.slots.values().map(|s| s.size()).sum();
        self.max_size.saturating_sub(used)
    }

    pub fn get(&self, slot_id: usize) -> Option<&BufferSlot> {
        self.slots.get(&slot_id)
    }

    /// 按指定 ID 分配缓冲槽。
    pub fn allocate_id(&mut self, slot_id: usize, width: usize, height: usize) -> bool {
        if slot_id >= Self::MAX_OBJECTS {
            return false;
        }
        let size = width * height;
        if self.slots.contains_key(&slot_id) || self.get_free_size() < size {
            return false;
        }
        self.slots.insert(slot_id, BufferSlot { width, height });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pgo_visibility() {
        let boxes = vec![Rect::new(0, 0, 10, 10); 3];
        let pgo =
            ProspectiveObject::new(2, vec![true, false, true], boxes, Rect::new(0, 0, 10, 10));
        assert!(!pgo.is_active(1));
        assert!(pgo.is_active(2));
        assert!(pgo.is_visible(2));
        assert!(!pgo.is_visible(3));
        assert!(pgo.is_visible(4));
        assert!(!pgo.is_active(5));
        assert!(!pgo.is_visible_extended(5));
    }

    #[test]
    fn test_buffer_alloc() {
        let mut buf = PGObjectBuffer::new();
        assert!(buf.allocate_id(0, 1920, 1080));
        assert!(!buf.allocate_id(0, 100, 100)); // 已占用
        assert!(buf.allocate_id(1, 1000, 1000));
        // 4MB 上限：1920*1080 + 1000*1000 = 3.07M，再来 1920*1080 会超
        assert!(!buf.allocate_id(2, 1920, 1080));
    }
}
