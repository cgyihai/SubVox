// SPDX-License-Identifier: GPL-3.0-or-later
//! 原色换算：线性光 RGB 在 BT.709 与 BT.2020 之间的 3×3 矩阵。
//!
//! 矩阵**由色度坐标现算**（CIE xy → 归一化原色矩阵 NPM），而不是抄一张四位
//! 小数的表：两个方向都从同一组坐标出发，互为精确的逆，往返没有额外误差。
//! 结果与 ITU-R BT.2087 附表对照（见测试）。

pub type Mat3 = [[f64; 3]; 3];

/// 三原色与白点的 CIE xy 坐标。
struct Chroma {
    r: (f64, f64),
    g: (f64, f64),
    b: (f64, f64),
    w: (f64, f64),
}

const D65: (f64, f64) = (0.3127, 0.3290);
const BT709: Chroma = Chroma {
    r: (0.640, 0.330),
    g: (0.300, 0.600),
    b: (0.150, 0.060),
    w: D65,
};
const BT2020: Chroma = Chroma {
    r: (0.708, 0.292),
    g: (0.170, 0.797),
    b: (0.131, 0.046),
    w: D65,
};

fn xyz(c: (f64, f64)) -> [f64; 3] {
    [c.0 / c.1, 1.0, (1.0 - c.0 - c.1) / c.1]
}

fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

pub fn apply(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn inverse(m: &Mat3) -> Mat3 {
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let c = |a: usize, b: usize, c: usize, d: usize| m[a][b] * m[c][d] - m[a][d] * m[c][b];
    [
        [
            c(1, 1, 2, 2) / det,
            -c(0, 1, 2, 2) / det,
            c(0, 1, 1, 2) / det,
        ],
        [
            -c(1, 0, 2, 2) / det,
            c(0, 0, 2, 2) / det,
            -c(0, 0, 1, 2) / det,
        ],
        [
            c(1, 0, 2, 1) / det,
            -c(0, 0, 2, 1) / det,
            c(0, 0, 1, 1) / det,
        ],
    ]
}

/// 归一化原色矩阵：线性 RGB → CIE XYZ（白点 Y = 1）。
fn npm(c: &Chroma) -> Mat3 {
    let (r, g, b) = (xyz(c.r), xyz(c.g), xyz(c.b));
    let p = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let s = apply(&inverse(&p), xyz(c.w));
    [
        [p[0][0] * s[0], p[0][1] * s[1], p[0][2] * s[2]],
        [p[1][0] * s[0], p[1][1] * s[1], p[1][2] * s[2]],
        [p[2][0] * s[0], p[2][1] * s[1], p[2][2] * s[2]],
    ]
}

/// 线性 BT.709 RGB → 线性 BT.2020 RGB。
pub fn bt709_to_bt2020() -> Mat3 {
    mul(&inverse(&npm(&BT2020)), &npm(&BT709))
}

/// 线性 BT.2020 RGB → 线性 BT.709 RGB（结果可能越出 [0,1]：2020 比 709 宽）。
pub fn bt2020_to_bt709() -> Mat3 {
    inverse(&bt709_to_bt2020())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ITU-R BT.2087 给出的 709→2020 矩阵（四位小数）。
    #[test]
    fn test_matches_bt2087() {
        let want = [
            [0.6274, 0.3293, 0.0433],
            [0.0691, 0.9195, 0.0114],
            [0.0164, 0.0880, 0.8956],
        ];
        let m = bt709_to_bt2020();
        for i in 0..3 {
            for j in 0..3 {
                assert!(
                    (m[i][j] - want[i][j]).abs() < 5e-5,
                    "[{i}][{j}] = {}",
                    m[i][j]
                );
            }
        }
    }

    /// 白点换算后仍是白点（行和为 1），两个方向互为精确的逆。
    #[test]
    fn test_white_preserved_and_inverse_exact() {
        let (f, b) = (bt709_to_bt2020(), bt2020_to_bt709());
        for m in [f, b] {
            let w = apply(&m, [1.0, 1.0, 1.0]);
            assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-12), "{w:?}");
        }
        for (i, row) in mul(&f, &b).iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                let e = if i == j { 1.0 } else { 0.0 };
                assert!((v - e).abs() < 1e-12);
            }
        }
    }
}
