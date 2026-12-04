// SPDX-License-Identifier: GPL-3.0-or-later
//! 端到端测试用的自带素材。
//!
//! 现场生成一份极小的 BDN+XML（几帧、几十像素），**不依赖项目外的任何路径**。
//! 早先这个测试指向一个固定的绝对路径，那个目录一消失测试就静默跳过——
//! 看起来是绿的，其实什么都没验证。素材自带才是可信的。
//!
//! PNG 是手写的：只为几十像素的纯色图引一个图像库不值当，而 PNG 的最小合法
//! 形态很短——用 deflate 的 "stored"（不压缩）块，连压缩器都不需要。

use std::path::{Path, PathBuf};

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + data.len());
    v.extend_from_slice(&(data.len() as u32).to_be_bytes());
    v.extend_from_slice(kind);
    v.extend_from_slice(data);
    let mut crc_src = kind.to_vec();
    crc_src.extend_from_slice(data);
    v.extend_from_slice(&crc32(&crc_src).to_be_bytes());
    v
}

/// 写一张 `w×h` 的 RGBA PNG，内容是一条居中的不透明横杠（模拟字幕笔画）。
pub fn write_png(path: &Path, w: u32, h: u32, shift: u32) {
    // 原始扫描线：每行一个 filter 字节 0 + w*4 像素
    let mut raw = Vec::with_capacity(((w * 4 + 1) * h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let on = y >= h / 3 && y < h * 2 / 3 && x >= shift && x < w.saturating_sub(shift);
            // 抗锯齿边缘：横杠上下各留一行半透明，让编码器有真实的 alpha 层级
            let edge = y == h / 3 || y == h * 2 / 3 - 1;
            let a = if !on {
                0
            } else if edge {
                128
            } else {
                255
            };
            raw.extend_from_slice(&[240, (120 + shift * 7) as u8, 60, a]);
        }
    }
    // zlib：0x78 0x01 + deflate stored 块 + adler32
    let mut z = vec![0x78, 0x01];
    for (i, part) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(if last { 1 } else { 0 });
        z.extend_from_slice(&(part.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
        z.extend_from_slice(part);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8bit / RGBA / 无压缩滤波 / 非隔行

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&chunk(b"IDAT", &z));
    png.extend_from_slice(&chunk(b"IEND", &[]));
    std::fs::write(path, png).expect("写 PNG 失败");
}

fn tc(frame: u32, nom: u32) -> String {
    let (s, f) = (frame / nom, frame % nom);
    let (m, s) = (s / 60, s % 60);
    let (h, m) = (m / 60, m % 60);
    format!("{h:02}:{m:02}:{s:02}:{f:02}")
}

/// 在 `dir` 下生成一份可编码的 BDN+XML，返回 XML 路径。
///
/// 内容刻意覆盖几种形态：逐帧变化的特效（考验调色板链）、一段空档（考验清屏
/// 与 Epoch 划分）、一个长静止事件。帧数控制在几十帧，整个测试一秒内跑完。
pub fn make_bdn(dir: &Path) -> PathBuf {
    build(dir, "fixture.xml", |i| format!("e{i:03}.png"), "still.png")
}

/// 同 [`make_bdn`]，但 XML 与 PNG 的文件名用中文 / 日文 / 俄文 / 韩文。
///
/// 编码器不该在乎文件名是什么文字——而这恰恰是**只有拿非 ASCII 名字跑才测得到**
/// 的一类错误：路径被 `Path → String → Path` 转了一圈。ASCII 路径转一圈毫发无
/// 伤，所以那种 bug 在普通素材上永远不会露面。
#[allow(dead_code)]
pub fn make_bdn_intl(dir: &Path) -> PathBuf {
    build(
        dir,
        "中文 字幕 テスト Тест.xml",
        |i| format!("字幕_第{i:03}帧 テスト.png"),
        "静止 Кадр—한글.png",
    )
}

fn build(
    dir: &Path,
    xml_name: &str,
    png_name: impl Fn(u32) -> String,
    still_name: &str,
) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let nom = 24;
    let (w, h) = (320u32, 64u32);
    let mut events = Vec::new();
    let mut f = nom; // 从第 1 秒开始

    // 段 1：12 帧逐帧变化
    for i in 0..12u32 {
        let name = png_name(i);
        write_png(&dir.join(&name), w, h, i % 5);
        events.push((f, f + 1, name));
        f += 1;
    }
    f += nom; // 空档 1 秒

    // 段 2：一个长静止事件（2 秒）
    let name = still_name.to_string();
    write_png(&dir.join(&name), w, h, 0);
    events.push((f, f + nom * 2, name));

    let last = events.last().unwrap().1;
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x.push_str("<BDN Version=\"0.93\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n");
    x.push_str("xsi:noNamespaceSchemaLocation=\"BD-03-006-0093b BDN File Format.xsd\">\n");
    x.push_str("<Description>\n<Name Title=\"自带测试素材\" Content=\"\"/>\n");
    x.push_str("<Language Code=\"zho\"/>\n");
    x.push_str("<Format VideoFormat=\"1080p\" FrameRate=\"24\" DropFrame=\"False\"/>\n");
    x.push_str(&format!(
        "<Events LastEventOutTC=\"{}\" FirstEventInTC=\"{}\"\nContentInTC=\"00:00:00:00\" \
         ContentOutTC=\"{}\" NumberofEvents=\"{}\" Type=\"Graphic\"/>\n</Description>\n<Events>\n",
        tc(last, nom),
        tc(events[0].0, nom),
        tc(last, nom),
        events.len()
    ));
    for (a, b, name) in &events {
        x.push_str(&format!(
            "<Event Forced=\"False\" InTC=\"{}\" OutTC=\"{}\">\n\
             <Graphic Width=\"{w}\" Height=\"{h}\" X=\"600\" Y=\"860\">{name}</Graphic>\n</Event>\n",
            tc(*a, nom),
            tc(*b, nom)
        ));
    }
    x.push_str("</Events>\n</BDN>\n");
    let p = dir.join(xml_name);
    std::fs::write(&p, x).unwrap();
    p
}
