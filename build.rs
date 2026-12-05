// SPDX-License-Identifier: GPL-3.0-or-later
//! 把 `assets/icon/icon.png` 打包成 Windows 图标资源，编进可执行文件。
//!
//! 管的是**程序自身**的图标：资源管理器里的文件图标、任务栏图标、Alt+Tab 里的
//! 图标。窗口左上角那个图标是另一回事，由运行时的 `ViewportBuilder::with_icon`
//! 设置（见 `main.rs`），两者都读同一张 `icon.png`。
//!
//! ## 为什么在这里现做，而不是提交一个 .ico
//!
//! 因为提交的 .ico 会过期，而且过期得悄无声息。这个项目已经踩过两次：改了图，
//! 编译也过了，资源管理器里还是旧图标——一次是 .ico 忘了重新生成，一次是被一份
//! 旧文件覆盖回去。**图只有一个来源：`assets/icon/icon.png`。** .ico 是构建产物，放在
//! `OUT_DIR` 里，永远和 PNG 同步。
//!
//! ## 为什么要自己拼 .ico
//!
//! 两条格式约束，随便一条没满足都会让图标看起来"没换"：
//!
//! 1. **必须带小尺寸。** 只放一帧 256×256 是合法的，但资源管理器的列表与详细
//!    信息视图要的是 16 和 32；拿不到就退回通用 exe 图标——看上去和根本没设图标
//!    一模一样。
//! 2. **小尺寸要用 BMP，128/256 用 PNG。** 这是 Windows 各版本都认的组合。
//!
//! 缩放在**预乘 alpha** 下做：直接平均直通 alpha 会把全透明像素的颜色拌进圆角
//! 边缘，缩到 16px 时四角发黑。

use std::io::Write;
use std::path::{Path, PathBuf};

/// 打进 .ico 的尺寸。16/20/24/32/40/48 是资源管理器各视图会要的档位。
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];
/// 这个尺寸及以上存 PNG，以下存 BMP。
const PNG_FROM: u32 = 128;

fn main() {
    // 图换了要重新打包，否则改了 PNG 也看不到变化
    println!("cargo:rerun-if-changed=assets/icon/icon.png");

    // 按**目标**平台判断，不能用 `#[cfg(windows)]`：build.rs 是在**编译机**上跑的，
    // `cfg(windows)` 问的是编译机。在 Windows 上交叉编译 Linux / macOS 版时它照样为真，
    // 会去给非 Windows 的可执行文件嵌 Windows 资源段；反过来在 Linux 上交叉编译
    // Windows 版时又会漏掉图标。
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        // 非 Windows 平台不需要资源段（图标由 .desktop / .app 包描述）
        return;
    }

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let png = manifest.join("assets/icon/icon.png");
    if !png.exists() {
        // 缺图标不该让编译失败——换台机器只拿了源码也要能构建
        println!("cargo:warning=未找到 assets/icon/icon.png，可执行文件将没有图标");
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("icon.ico");
    match build_ico(&png, &out) {
        Ok(frames) => {
            eprintln!("packed {frames} icon sizes from {}", png.display());
            let mut res = winresource::WindowsResource::new();
            res.set_icon(&out.to_string_lossy());
            // 资源管理器「属性 → 详细信息」里看到的名字与作者
            res.set("ProductName", "SubVox");
            res.set("FileDescription", "SubVox");
            res.set("CompanyName", "LINMENG");
            res.set("LegalCopyright", "LINMENG");
            if let Err(e) = res.compile() {
                // 缺少资源编译器（如在 Linux 上交叉编译又没装 mingw 的 windres）时
                // 只警告，不阻断
                println!("cargo:warning=嵌入图标失败：{e}");
            }
        }
        Err(e) => println!("cargo:warning=打包图标失败：{e}"),
    }
}

fn build_ico(png: &Path, out: &Path) -> Result<usize, String> {
    let source = image::open(png)
        .map_err(|e| format!("{}: {e}", png.display()))?
        .to_rgba8();
    if source.width() != source.height() {
        return Err(format!(
            "{} 是 {}x{}，图标必须是正方形",
            png.display(),
            source.width(),
            source.height()
        ));
    }

    let mut frames: Vec<(u32, Vec<u8>)> = Vec::new();
    for size in SIZES {
        let scaled = resize_premultiplied(&source, size);
        let data = if size >= PNG_FROM {
            encode_png(&scaled, size)?
        } else {
            encode_bmp(&scaled, size)
        };
        frames.push((size, data));
    }

    let mut file = Vec::new();
    file.extend_from_slice(&0u16.to_le_bytes()); // reserved
    file.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    file.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * frames.len() as u32;
    for (size, data) in &frames {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        file.push(dim); // width, 0 means 256
        file.push(dim); // height
        file.push(0); // palette entries
        file.push(0); // reserved
        file.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        file.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &frames {
        file.extend_from_slice(data);
    }

    let mut fh = std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
    fh.write_all(&file).map_err(|e| e.to_string())?;
    Ok(frames.len())
}

/// 在预乘 alpha 下缩放，再还原成直通 alpha。
///
/// `imageops::resize` 按直通 alpha 逐通道平均，边缘上全透明像素的 RGB（通常是
/// 黑）会被拌进来，圆角缩小后带一圈脏边。
fn resize_premultiplied(source: &image::RgbaImage, size: u32) -> image::RgbaImage {
    let mut premultiplied = source.clone();
    for p in premultiplied.pixels_mut() {
        let a = p.0[3] as u32;
        for c in 0..3 {
            p.0[c] = ((p.0[c] as u32 * a + 127) / 255) as u8;
        }
    }
    let mut scaled = image::imageops::resize(
        &premultiplied,
        size,
        size,
        image::imageops::FilterType::Lanczos3,
    );
    for p in scaled.pixels_mut() {
        let a = p.0[3] as u32;
        if a == 0 {
            p.0 = [0, 0, 0, 0];
            continue;
        }
        for c in 0..3 {
            p.0[c] = (((p.0[c] as u32 * 255) + a / 2) / a).min(255) as u8;
        }
    }
    scaled
}

fn encode_png(image: &image::RgbaImage, size: u32) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::new();
    image::codecs::png::PngEncoder::new(&mut buffer)
        .write_image(image.as_raw(), size, size, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(buffer)
}

/// 32 位 BGRA 的 DIB，外加 1 位 AND 掩码，都是自下而上。
///
/// 现代 Windows 用 alpha 通道，但不认 alpha 的外壳会把透明的四角画成黑色，所以
/// 掩码还是要写对。
fn encode_bmp(image: &image::RgbaImage, size: u32) -> Vec<u8> {
    let mut out = Vec::new();
    // BITMAPINFOHEADER：高度写两倍，因为 DIB 里图像和掩码是摞在一起的
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]); // compression..colours used/important

    for y in (0..size).rev() {
        for x in 0..size {
            let p = image.get_pixel(x, y).0;
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    let stride = size.div_ceil(32) * 4;
    for y in (0..size).rev() {
        let mut row = vec![0u8; stride as usize];
        for x in 0..size {
            if image.get_pixel(x, y).0[3] < 128 {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

use image::ImageEncoder;
