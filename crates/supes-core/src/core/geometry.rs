// SPDX-License-Identifier: GPL-3.0-or-later
//! 几何基础：矩形区域定义与运算。

/// 矩形区域（像素坐标，含 x/y 左上角与宽高）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// 由对角坐标构造（x2/y2 不含）。
    pub fn from_coords(x1: i32, y1: i32, x2: i32, y2: i32) -> Self {
        Self {
            x: x1,
            y: y1,
            w: x2 - x1,
            h: y2 - y1,
        }
    }

    pub fn x2(&self) -> i32 {
        self.x + self.w
    }

    pub fn y2(&self) -> i32 {
        self.y + self.h
    }

    pub fn area(&self) -> i64 {
        (self.w.max(0) as i64) * (self.h.max(0) as i64)
    }

    /// 两矩形的并集包围盒。
    pub fn union(a: Rect, b: Rect) -> Rect {
        let x1 = a.x.min(b.x);
        let y1 = a.y.min(b.y);
        let x2 = a.x2().max(b.x2());
        let y2 = a.y2().max(b.y2());
        Rect::from_coords(x1, y1, x2, y2)
    }

    /// 一组矩形的并集包围盒。
    pub fn union_all(rects: &[Rect]) -> Option<Rect> {
        let mut it = rects.iter();
        let first = *it.next()?;
        Some(it.fold(first, |acc, r| Rect::union(acc, *r)))
    }

    /// 两矩形的交集（可能为空，w/h <= 0 表示无交集）。
    pub fn intersect(a: Rect, b: Rect) -> Rect {
        let x1 = a.x.max(b.x);
        let y1 = a.y.max(b.y);
        let x2 = a.x2().min(b.x2());
        let y2 = a.y2().min(b.y2());
        Rect::from_coords(x1, y1, x2, y2)
    }

    /// 交集面积（无交集时为 0）。
    pub fn intersect_area(a: Rect, b: Rect) -> i64 {
        let r = Self::intersect(a, b);
        if r.w <= 0 || r.h <= 0 { 0 } else { r.area() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_union_intersect() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        let u = Rect::union(a, b);
        assert_eq!((u.x, u.y, u.w, u.h), (0, 0, 15, 15));
        assert_eq!(Rect::intersect_area(a, b), 25);
        let c = Rect::new(20, 20, 5, 5);
        assert_eq!(Rect::intersect_area(a, c), 0);
    }
}
