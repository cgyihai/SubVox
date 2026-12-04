// SPDX-License-Identifier: GPL-3.0-or-later
//! 色环取色器：外圈色相环 + 环内饱和度 / 明度方块。
//!
//! egui 自带的取色器是"方块 + 色相条"，没有色环。这里用顶点着色的网格自己画：
//!
//! * **色相环**：一圈梯形，每个顶点按它的角度取纯色，GPU 在顶点之间插值，
//!   分段足够多（128 段）时看不出折线；
//! * **方块**：横向饱和度、纵向明度，左上白、右上纯色、底边黑，同样是一张网格。
//!
//! 按下时看落在哪一块，之后整段拖动都只改那一块（拖出环外也不会跳去改方块）。
//! 颜色在 gamma 空间的 HSV 里算（`HsvaGamma`），和人眼的"均匀"一致。

use egui::ecolor::HsvaGamma;
use egui::{Color32, Mesh, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, vec2};

/// 色环外径（点）。
const SIZE: f32 = 196.0;
/// 色相环的宽度。
const RING: f32 = 18.0;

/// 画色环并处理拖动。`hsv` 就地修改；返回的 `Response` 的 `changed()` 表示这一帧
/// 颜色变了，`drag_stopped()` 表示松手（适合在这时写配置）。
pub fn color_wheel(ui: &mut Ui, hsv: &mut HsvaGamma) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(SIZE, SIZE), Sense::click_and_drag());
    let c = rect.center();
    let r_out = SIZE / 2.0;
    let r_in = r_out - RING;
    // 方块内切于环的内圈，四周再留一点缝
    let half = (r_in - 8.0) / std::f32::consts::SQRT_2;
    let square = Rect::from_center_size(c, vec2(half * 2.0, half * 2.0));

    // ---- 交互 ----
    // 按下那一帧看落在哪一块并记住；之后一直按着拖，都只改那一块
    let drag_id = resp.id.with("part");
    if resp.is_pointer_button_down_on()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let pressed = ui.input(|i| i.pointer.any_pressed());
        let part: u8 = if pressed {
            let d = (pos - c).length();
            let part = if d >= r_in - 4.0 {
                1 // 环
            } else if square.expand(6.0).contains(pos) {
                2 // 方块
            } else {
                0
            };
            ui.ctx().data_mut(|m| m.insert_temp(drag_id, part));
            part
        } else {
            ui.ctx().data(|m| m.get_temp::<u8>(drag_id)).unwrap_or(0)
        };
        let before = *hsv;
        match part {
            1 => {
                let a = (pos - c).angle(); // -π..π，0 在右
                hsv.h = (a / std::f32::consts::TAU).rem_euclid(1.0);
            }
            2 => {
                hsv.s = ((pos.x - square.left()) / square.width()).clamp(0.0, 1.0);
                hsv.v = 1.0 - ((pos.y - square.top()) / square.height()).clamp(0.0, 1.0);
            }
            _ => {}
        }
        if *hsv != before {
            resp.mark_changed();
        }
    }

    // ---- 绘制 ----
    let painter = ui.painter_at(rect.expand(4.0));

    // 色相环（边缘带羽化，见 [`hue_ring`]）
    let feather = 1.0 / ui.ctx().pixels_per_point();
    painter.add(Shape::mesh(hue_ring(c, r_in, r_out, 1.0, feather)));

    // 饱和度 / 明度方块
    let mut sq = Mesh::default();
    let g = 16;
    for yi in 0..=g {
        for xi in 0..=g {
            let (s, v) = (xi as f32 / g as f32, 1.0 - yi as f32 / g as f32);
            let col: Color32 = HsvaGamma {
                h: hsv.h,
                s,
                v,
                a: 1.0,
            }
            .into();
            sq.colored_vertex(
                Pos2::new(
                    square.left() + square.width() * xi as f32 / g as f32,
                    square.top() + square.height() * yi as f32 / g as f32,
                ),
                col,
            );
            if xi > 0 && yi > 0 {
                let w = (g + 1) as u32;
                let (x, y) = (xi as u32, yi as u32);
                let (a, b, cc, d) = (
                    (y - 1) * w + x - 1,
                    (y - 1) * w + x,
                    y * w + x - 1,
                    y * w + x,
                );
                sq.add_triangle(a, b, cc);
                sq.add_triangle(b, d, cc);
            }
        }
    }
    painter.add(Shape::mesh(sq));

    // 两个标记：白圈 + 黑描边，任何底色上都看得见
    let marker = |p: Pos2, r: f32| {
        painter.circle_stroke(
            p,
            r + 1.0,
            Stroke::new(1.0_f32, Color32::from_black_alpha(160)),
        );
        painter.circle_stroke(p, r, Stroke::new(2.0_f32, Color32::WHITE));
    };
    let a = hsv.h * std::f32::consts::TAU;
    marker(
        c + vec2(a.cos(), a.sin()) * (r_in + RING / 2.0),
        RING / 2.0 - 2.0,
    );
    marker(
        Pos2::new(
            square.left() + hsv.s * square.width(),
            square.top() + (1.0 - hsv.v) * square.height(),
        ),
        6.0,
    );
    resp
}

/// 一个彩虹圈色块（「自定义」那一格）：外圈色相渐变，中间填 `center`。
pub fn rainbow_swatch(ui: &Ui, center_pos: Pos2, radius: f32, center: Color32) {
    let painter = ui.painter();
    let feather = 1.0 / ui.ctx().pixels_per_point();
    let r_in = radius * 0.55;
    painter.add(Shape::mesh(hue_ring(
        center_pos, r_in, radius, 0.85, feather,
    )));
    // 实心圆走 egui 自己的形状，本来就有抗锯齿；压住圆环内缘一点，不露缝
    painter.circle_filled(center_pos, r_in - 1.0, center);
}

/// 色相环网格，**内外两道边缘各带一圈羽化**。
///
/// egui 画 `Mesh` 不做抗锯齿（它只给自己的线、圆、矩形加羽化），顶点着色的圆环
/// 边缘因此是一级级的台阶。这里手动补上：在内、外边缘外侧各多一圈顶点，颜色同色但
/// 完全透明，与实色边缘之间隔 `feather`（一个物理像素）——GPU 在这段距离上把不透明度
/// 从 1 插值到 0，效果就是抗锯齿。
///
/// 分段数随半径增加（周长上每 2 点左右一段），大环小环都看不出折线。
fn hue_ring(c: Pos2, r_in: f32, r_out: f32, saturation: f32, feather: f32) -> Mesh {
    let mut mesh = Mesh::default();
    let n = ((std::f32::consts::TAU * r_out / 2.0).ceil() as usize).clamp(64, 512);
    // 每个角度 4 个顶点：内羽化(透明) · 内缘 · 外缘 · 外羽化(透明)
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let a = t * std::f32::consts::TAU;
        let dir = vec2(a.cos(), a.sin());
        let col: Color32 = HsvaGamma {
            h: t,
            s: saturation,
            v: 1.0,
            a: 1.0,
        }
        .into();
        let clear = Color32::from_rgba_premultiplied(0, 0, 0, 0);
        mesh.colored_vertex(c + dir * (r_in - feather), clear);
        mesh.colored_vertex(c + dir * r_in, col);
        mesh.colored_vertex(c + dir * r_out, col);
        mesh.colored_vertex(c + dir * (r_out + feather), clear);
        if i > 0 {
            let k = (i * 4) as u32;
            let p = k - 4;
            // 三条环带：内羽化、实色、外羽化
            for band in 0..3 {
                let (a0, a1, b0, b1) = (p + band, p + band + 1, k + band, k + band + 1);
                mesh.add_triangle(a0, a1, b0);
                mesh.add_triangle(a1, b1, b0);
            }
        }
    }
    mesh
}
