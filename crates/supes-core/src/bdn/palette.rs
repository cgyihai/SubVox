// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN `<Palettes>` 表与索引 PNG 的着色。
//!
//! BDN 的 `<Palette>` 有两种颜色模式：
//! * `rgb`  —— 三个属性就是 R / G / B（0..255）；
//! * `ycrcb`—— `R_Y`=Y(16..235)、`G_Cr`=Cr(16..240)、`B_Cb`=Cb(16..240)，limited range。
//!
//! 属性名两套写法都兼容（`R_Y`/`Y_R`、`G_Cr`/`Cb_G`、`B_Cb`/`Cr_B`、`A_T`/`T_A`），
//! 与 Scenarist 的 `BdnReadDom` 一致。
//!
//! 这里只在**渲染**时用得到：把索引 PNG 的每个像素按调色板查成 RGBA，
//! 之后仍走原有的量化 / 编码流水线。

use crate::image::palette::{ColorMatrix, ycrcba_to_rgba};
use std::sync::Arc;

/// `<Palette ColorMode>`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Rgb,
    YCbCr,
}

impl ColorMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rgb" => Some(Self::Rgb),
            "ycrcb" | "ycbcr" => Some(Self::YCbCr),
            _ => None,
        }
    }
}

/// 调色板条目（原始三通道 + alpha，解释方式由 [`Palette::mode`] 决定）。
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    /// rgb: R；ycrcb: Y
    pub c0: u8,
    /// rgb: G；ycrcb: Cr
    pub c1: u8,
    /// rgb: B；ycrcb: Cb
    pub c2: u8,
    pub alpha: u8,
}

/// 一张 BDN 调色板（最多 256 个条目，索引即数组下标）。
#[derive(Debug, Clone, Default)]
pub struct Palette {
    pub mode: Option<ColorMode>,
    entries: Vec<Option<Entry>>,
}

impl Palette {
    pub fn new(mode: ColorMode) -> Self {
        Self {
            mode: Some(mode),
            entries: vec![None; 256],
        }
    }

    pub fn set(&mut self, index: u8, e: Entry) {
        self.entries[index as usize] = Some(e);
    }

    pub fn len(&self) -> usize {
        self.entries.iter().filter(|e| e.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 条目 → RGBA。未定义的索引当作全透明——与"调色板只写了用到的项"一致。
    pub fn rgba(&self, index: u8, matrix: ColorMatrix) -> [u8; 4] {
        let Some(e) = self.entries[index as usize] else {
            return [0, 0, 0, 0];
        };
        match self.mode.unwrap_or(ColorMode::Rgb) {
            ColorMode::Rgb => [e.c0, e.c1, e.c2, e.alpha],
            // 存储顺序是 Y, Cr, Cb；`ycrcba_to_rgba` 要的也是 (y, cr, cb, a)。
            ColorMode::YCbCr => ycrcba_to_rgba(e.c0, e.c1, e.c2, e.alpha, matrix),
        }
    }

    /// 由 PNG 自带的调色板（RGB 三元组 + tRNS alpha）构造。
    pub fn from_png_rgb(palette: &[u8], trns: Option<&[u8]>) -> Self {
        let mut p = Self::new(ColorMode::Rgb);
        for (i, rgb) in palette.chunks_exact(3).take(256).enumerate() {
            let a = trns.filter(|t| i < t.len()).map(|t| t[i]).unwrap_or(255);
            p.set(
                i as u8,
                Entry {
                    c0: rgb[0],
                    c1: rgb[1],
                    c2: rgb[2],
                    alpha: a,
                },
            );
        }
        p
    }
}

/// 把索引 PNG 解成"索引 + 自带调色板"。
///
/// 返回 `(index_buf, width, height, png_palette)`；不是索引格式时返回 `None`
/// （调用方退回按 RGBA 处理）。
pub fn decode_indexed(
    path: &std::path::Path,
) -> anyhow::Result<Option<(Vec<u8>, usize, usize, Palette)>> {
    use anyhow::Context;
    let file =
        std::fs::File::open(path).with_context(|| format!("无法打开图像 {}", path.display()))?;
    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
        .read_info()
        .with_context(|| format!("无法解析 PNG {}", path.display()))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .with_context(|| format!("无法解码 PNG {}", path.display()))?;
    if info.color_type != png::ColorType::Indexed {
        return Ok(None);
    }
    let (w, h) = (info.width as usize, info.height as usize);
    let n = w * h;
    if buf.len() < n {
        return Ok(None);
    }
    buf.truncate(n);
    let palette = reader
        .info()
        .palette
        .as_deref()
        .map(|p| Palette::from_png_rgb(p, reader.info().trns.as_deref()))
        .unwrap_or_default();
    Ok(Some((buf, w, h, palette)))
}

/// 判断一张 PNG 是不是索引格式。
///
/// 带缓存：同一个文件会被逐帧问到（`<Color><Palette>` 展开后每帧一次）。
pub fn is_indexed(path: &std::path::Path) -> bool {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<std::collections::HashMap<std::path::PathBuf, bool>>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Some(&v) = cache.lock().unwrap().get(path) {
        return v;
    }
    let v = std::fs::File::open(path)
        .ok()
        .and_then(|f| {
            png::Decoder::new(std::io::BufReader::new(f))
                .read_info()
                .ok()
        })
        .is_some_and(|r| r.info().color_type == png::ColorType::Indexed);
    cache.lock().unwrap().insert(path.to_path_buf(), v);
    v
}

/// 共享所有权：`GraphicSpec` 会被大量克隆（每帧一份）。
pub type SharedPalette = Arc<Palette>;
