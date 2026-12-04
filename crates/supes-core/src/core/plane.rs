// SPDX-License-Identifier: GPL-3.0-or-later
//! RGBA 图像平面：窗口化处理的基础容器（每像素 RGBA 数组）。

use crate::core::geometry::Rect;
use crate::image::composite::composite_px;

/// RGBA 平面（直通 alpha，行优先）。
#[derive(Debug, Clone)]
pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub data: Vec<[u8; 4]>,
}

impl Plane {
    /// 全透明平面。
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            data: vec![[0, 0, 0, 0]; w * h],
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        self.data[y * self.w + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, px: [u8; 4]) {
        self.data[y * self.w + x] = px;
    }

    /// 是否存在非透明像素。
    pub fn has_content(&self) -> bool {
        self.data.iter().any(|p| p[3] != 0)
    }

    /// 非透明内容的包围盒（无内容时 None）。
    pub fn content_bbox(&self) -> Option<Rect> {
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;
        for y in 0..self.h {
            let row = &self.data[y * self.w..(y + 1) * self.w];
            for (x, p) in row.iter().enumerate() {
                if p[3] != 0 {
                    found = true;
                    if x < min_x {
                        min_x = x;
                    }
                    if x > max_x {
                        max_x = x;
                    }
                    if y < min_y {
                        min_y = y;
                    }
                    if y > max_y {
                        max_y = y;
                    }
                }
            }
        }
        if found {
            Some(Rect::from_coords(
                min_x as i32,
                min_y as i32,
                (max_x + 1) as i32,
                (max_y + 1) as i32,
            ))
        } else {
            None
        }
    }

    /// 裁剪出子矩形（rect 必须在平面内）。
    pub fn crop(&self, rect: Rect) -> Plane {
        let x1 = rect.x.max(0) as usize;
        let y1 = rect.y.max(0) as usize;
        let x2 = (rect.x2() as usize).min(self.w);
        let y2 = (rect.y2() as usize).min(self.h);
        let cw = x2.saturating_sub(x1);
        let ch = y2.saturating_sub(y1);
        let mut out = Plane::new(cw, ch);
        for y in 0..ch {
            let src = (y1 + y) * self.w + x1;
            let dst = y * cw;
            out.data[dst..dst + cw].copy_from_slice(&self.data[src..src + cw]);
        }
        out
    }

    /// alpha 合成（src over self，直通 alpha，与 PIL alpha_composite 一致）。
    pub fn alpha_composite(&mut self, src: &Plane) {
        debug_assert_eq!(self.w, src.w);
        debug_assert_eq!(self.h, src.h);
        for (d, s) in self.data.iter_mut().zip(src.data.iter()) {
            *d = composite_px(*d, *s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bbox_and_crop() {
        let mut p = Plane::new(10, 10);
        p.set(3, 4, [255, 0, 0, 255]);
        p.set(6, 7, [0, 255, 0, 128]);
        let bb = p.content_bbox().unwrap();
        assert_eq!((bb.x, bb.y, bb.x2(), bb.y2()), (3, 4, 7, 8));
        let c = p.crop(bb);
        assert_eq!((c.w, c.h), (4, 4));
        assert_eq!(c.get(0, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn test_composite() {
        let opaque = composite_px([0, 0, 0, 0], [10, 20, 30, 255]);
        assert_eq!(opaque, [10, 20, 30, 255]);
        let onto_transparent = composite_px([0, 0, 0, 0], [10, 20, 30, 128]);
        assert_eq!(onto_transparent[3], 128);
    }
}
