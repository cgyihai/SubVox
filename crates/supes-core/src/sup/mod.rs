// SPDX-License-Identifier: GPL-3.0-or-later
//! SUP 输入：把一条现成的 PGS 流转换成别的交付形式。
//!
//! | 转换 | 做法 | 用途 |
//! |---|---|---|
//! | SUP → PES+MUI（原样封装） | 段一个字节不动，只换容器、补 33 位时间戳 | 源本身合规，只是要导入 Scenarist |
//! | SUP → PES+MUI（重新编码） | 渲染回像素 → BDN+XML → 走完整的严格编码 | 源的时序/排版过不了 Scenarist |
//! | SUP → BDN+XML | 渲染回像素，逐帧写 PNG + XML | 交给别的工具编辑、重做 |
//!
//! 为什么"重新编码"要绕 BDN+XML 一圈：直接在段流上修修补补，源的对象尺寸、
//! 窗口排布、时间戳、版本号这些缺陷会原样留下来；渲染回像素再走 BDN 那条管线，
//! 用的就是**字面意义上同一份编码代码**，产出质量与直接编 BDN+XML 等价。
//! 这是 SUBView 的「合规处理」对 SUP 的同一做法。
//!
//! - [`parse`]：字节流 → Epoch / DisplaySet / Segment（与编码器产出的是同一套类型）
//! - [`render`]：模拟 PG 解码器状态，逐个 DS 合成出屏幕上的画面
//! - [`bdn_writer`]：画面 → 帧网格上的事件 → PNG + BDN XML

pub mod bdn_writer;
pub mod parse;
pub mod pes_reader;
pub mod render;

pub use parse::{SupStream, read_sup};
pub use pes_reader::read_pes_mui;

#[cfg(test)]
mod round_trip_tests {
    //! 整条链路：BDN+XML → 编码成 SUP → 读回 → 渲染 → BDN+XML。
    //!
    //! 事件的入出点必须一帧不差，像素只允许有调色板量化的误差。

    use super::bdn_writer::BdnWriter;
    use super::parse::parse_sup;
    use super::render::render_stream;
    use crate::bdn::BdnDocument;
    use crate::core::{EpochEncoderConfig, encode_document};
    use crate::image::ColorMatrix;

    /// 一条带抗锯齿边缘的彩色横杠，`shade` 改变颜色
    fn bar(shade: u8) -> image::RgbaImage {
        image::RgbaImage::from_fn(120, 24, |x, y| {
            let edge = y == 6 || y == 17 || x == 10 || x == 109;
            let inside = (6..=17).contains(&y) && (10..=109).contains(&x);
            let a = if !inside {
                0
            } else if edge {
                128
            } else {
                255
            };
            image::Rgba([240, shade, (x * 2) as u8, a])
        })
    }

    #[test]
    fn test_bdn_to_sup_to_bdn_is_faithful() {
        let dir = std::env::temp_dir().join("supes_sup_round_trip 测试");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 静止 1 秒 → 空档 → 逐帧变色 6 帧（调色板动画）→ 空档 → 强制事件
        let mut evs = vec![(24u32, 48u32, 60u8, false)];
        for k in 0..6u32 {
            evs.push((72 + k, 73 + k, 60 + 30 * k as u8, false));
        }
        evs.push((120, 150, 200, true));
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<BDN Version=\"0.93\"><Description>\
             <Name Title=\"rt\" Content=\"\"/><Format VideoFormat=\"1080p\" FrameRate=\"24\" \
             DropFrame=\"False\"/></Description><Events>\n",
        );
        let tc = |f: u32| format!("00:00:{:02}:{:02}", f / 24, f % 24);
        for (i, &(fin, fout, shade, forced)) in evs.iter().enumerate() {
            bar(shade).save(dir.join(format!("e{i}.png"))).unwrap();
            xml.push_str(&format!(
                "<Event Forced=\"{}\" InTC=\"{}\" OutTC=\"{}\"><Graphic Width=\"120\" Height=\"24\" \
                 X=\"900\" Y=\"950\">e{i}.png</Graphic></Event>\n",
                if forced { "True" } else { "False" },
                tc(fin),
                tc(fout)
            ));
        }
        xml.push_str("</Events></BDN>\n");
        std::fs::write(dir.join("src.xml"), xml).unwrap();

        let doc = BdnDocument::parse(&dir.join("src.xml")).unwrap();
        let cfg = EpochEncoderConfig {
            color_matrix: ColorMatrix::Bt709,
            redraw_period: 0.0,
            threads: 1,
            strict: false,
            on_infeasible: crate::core::OnInfeasible::Drop,
        };
        let epochs = encode_document(&doc, &cfg).unwrap();
        let sup: Vec<u8> = epochs.iter().flat_map(|e| e.to_bytes()).collect();

        let stream = parse_sup(&sup).unwrap();
        let out_dir = dir.join("back");
        let mut w = BdnWriter::new(&out_dir, stream.fps, 2).unwrap();
        let warnings = render_stream(&stream.epochs, 1920, 1080, ColorMatrix::Bt709, |r| {
            w.push(r).unwrap()
        });
        assert!(warnings.is_empty(), "{warnings:?}");
        let summary = w.finish("rt", 1920, 1080, ColorMatrix::Bt709).unwrap();
        let back = BdnDocument::parse(&summary.xml).unwrap();

        assert_eq!(back.events.len(), doc.events.len(), "事件数");
        for (a, b) in doc.events.iter().zip(&back.events) {
            assert_eq!(
                (a.tc_in.frames, a.tc_out.frames, a.forced),
                (b.tc_in.frames, b.tc_out.frames, b.forced),
                "入出点与强制属性必须一帧不差"
            );
            // 像素：源与还原图在屏幕坐标上逐点比
            let src = image::open(dir.join(&a.graphics[0].png_path))
                .unwrap()
                .to_rgba8();
            let got = image::open(out_dir.join(&b.graphics[0].png_path))
                .unwrap()
                .to_rgba8();
            let mut worst = 0i32;
            for (x, y, p) in src.enumerate_pixels() {
                let (sx, sy) = (a.x + x, a.y + y);
                let q = if sx >= b.x && sy >= b.y && sx < b.x + b.width && sy < b.y + b.height {
                    *got.get_pixel(sx - b.x, sy - b.y)
                } else {
                    image::Rgba([0, 0, 0, 0])
                };
                worst = worst.max((p[3] as i32 - q[3] as i32).abs());
                if p[3] == 255 {
                    for c in 0..3 {
                        worst = worst.max((p[c] as i32 - q[c] as i32).abs());
                    }
                }
            }
            assert!(
                worst <= 6,
                "帧 {} 像素误差 {worst} 超出量化范围",
                a.tc_in.frames
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
