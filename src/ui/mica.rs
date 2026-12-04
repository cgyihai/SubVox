// SPDX-License-Identifier: GPL-3.0-or-later
//! 云母（Mica）背景：Windows 11 / WinUI 3 那种透出桌面壁纸颜色的窗口底。
//!
//! ## 为什么自己画，不用系统的
//!
//! 系统的 Mica（`DWMWA_SYSTEMBACKDROP_TYPE`）画在窗口**后面**，要透出来，窗口自己的
//! 画面必须是半透明的。而 wgpu 24 的 DX12 交换链只支持不透明输出（`Opaque`），
//! 画面一交上去就把 Mica 整个盖住。换回 OpenGL 虽然能透明，但启动慢一倍、帧率也
//! 不再跟随显示器，得不偿失。
//!
//! 好在 Mica 本身并不神秘：它**不是**对窗口后面的内容做实时模糊，而是对**桌面
//! 壁纸**做一次重度模糊、再按主题色调暗 / 调亮，然后按窗口在屏幕上的位置取对应那一块
//! ——所以拖动窗口时，背景像"钉在桌面上"一样跟着位置变化。这里照这个定义做：
//!
//! 1. 后台线程读当前壁纸（`SystemParametersInfo(SPI_GETDESKWALLPAPER)`），缩小、
//!    多次盒式模糊（等效于大半径高斯），深浅两套各按主题底色混一遍；
//! 2. 每帧用 Win32 取窗口客户区与所在显示器的屏幕坐标，按壁纸「填充」方式算出
//!    这一块在壁纸上的 UV，画在最底层；
//! 3. 窗口失去焦点时**不**淡回纯色：云母常驻，点到别的窗口上也照样透着壁纸。
//!
//! 弹窗（模态对话框）身后再铺一块同样的云母：[`modal_sample`] 按弹窗的矩形从同一张
//! 纹理里裁出对应的那一块，弹窗的半透明底叠在上面。
//!
//! 卡片、控件换成半透明的层（见 `theme::mica_layers`），云母从底下透上来。

use egui::{Color32, ColorImage, Context, Rect, TextureHandle};
use std::sync::{Arc, Mutex};

/// 模糊后的壁纸缩到这么宽。Mica 的模糊非常重（只剩大块的色调），缩得小一些再
/// 模糊，等效半径更大，处理也更快；显示时 GPU 线性插值放大，不会出块。
const WIDTH: u32 = 160;

/// 每隔这么多秒看一眼壁纸换没换。
const WALLPAPER_CHECK: f64 = 2.0;

/// 这一帧铺在窗口底下的那一块云母：哪张纹理、铺在哪、取的是纹理的哪一块。
#[derive(Clone, Copy)]
struct BackdropSample {
    texture: egui::TextureId,
    viewport: Rect,
    uv: Rect,
}

fn backdrop_id() -> egui::Id {
    egui::Id::new("mica_modal_backdrop")
}

/// 窗口里 `rect` 这一块正好对着的云母：`(纹理, UV)`。云母没开（或还没准备好）时
/// 为 `None`。
///
/// 给弹窗用：弹窗身后有一层压暗的遮罩，弹窗自己再从同一张纹理里裁出对应位置的
/// 那一块铺在身后——弹窗就像一块透着壁纸的玻璃，与窗口底下的云母严丝合缝。
pub fn modal_sample(ctx: &Context, rect: Rect) -> Option<(egui::TextureId, Rect)> {
    let s = ctx.data(|d| d.get_temp::<BackdropSample>(backdrop_id()))?;
    let size = s.viewport.size();
    if size.x <= 0.0 || size.y <= 0.0 {
        return None;
    }
    let uv_at = |p: egui::Pos2| s.uv.min + (p - s.viewport.min) / size * s.uv.size();
    Some((
        s.texture,
        Rect::from_min_max(uv_at(rect.min), uv_at(rect.max)),
    ))
}

/// 处理好的一张壁纸：原始宽高比 + 深浅两套已调好色的小图。
struct Prepared {
    key: String,
    aspect: f32,
    dark: ColorImage,
    light: ColorImage,
}

#[derive(Default)]
pub struct Mica {
    /// 后台线程的产出
    pending: Arc<Mutex<Option<Prepared>>>,
    /// 正在后台准备的壁纸标识（路径 + 修改时间），防止重复准备
    loading: Option<String>,
    /// 当前壁纸的标识
    key: Option<String>,
    aspect: f32,
    dark: Option<TextureHandle>,
    light: Option<TextureHandle>,
    /// 上一次看壁纸换没换的时刻（egui 时间，秒）
    last_check: f64,
    /// 已经接过 [`preload`] 的结果了
    took_preload: bool,
    /// 当前画出来的 UV。窗口挪了位置时不直接跳到新 UV，而是平滑滑过去（见 `paint`）
    shown_uv: Option<Rect>,
}

/// 启动预读的结果：`None` = 还没做完；`Some(None)` = 做不了（没有壁纸等）。
type Slot = (Mutex<Option<Option<Prepared>>>, std::sync::Condvar);
static PRELOAD: std::sync::OnceLock<Arc<Slot>> = std::sync::OnceLock::new();

/// 启动时**立即**在后台准备云母（`main` 一开始、开了云母时调用）。
///
/// 读壁纸、解码一张 4K 的 JPEG、模糊，要一两百毫秒。等到第一帧才开始做的话，
/// 窗口出来时还是纯色，过一会儿云母才"浮"上来。而从 `main` 到第一帧之间本来就有
/// 显卡初始化这 0.6 秒左右的空当——在这段时间里并行做完，第一帧就是云母。
pub fn preload() {
    if !Mica::SUPPORTED {
        return;
    }
    let slot: Arc<Slot> = Arc::new((Mutex::new(None), std::sync::Condvar::new()));
    if PRELOAD.set(slot.clone()).is_err() {
        return;
    }
    std::thread::spawn(move || {
        let result = wallpaper().and_then(|(path, key)| prepare(&path, key));
        if let Ok(mut g) = slot.0.lock() {
            *g = Some(result);
        }
        slot.1.notify_all();
    });
}

impl Mica {
    /// 当前平台能不能做云母。
    pub const SUPPORTED: bool = cfg!(windows);

    /// 每帧调用：收后台结果、必要时开始（重新）准备壁纸，然后画在最底层。
    ///
    /// `enabled` 为假时什么都不画（也不读壁纸）。
    ///
    /// 云母**常驻**：窗口失去焦点（点到别的程序上）也照样显示，不淡回纯色。
    pub fn paint(&mut self, ctx: &Context, enabled: bool) {
        if !enabled || !Self::SUPPORTED {
            ctx.data_mut(|d| d.remove::<BackdropSample>(backdrop_id()));
            return;
        }
        self.take_preload(ctx);
        // 每隔 2 秒看一眼壁纸换没换（只是一次系统调用 + 一次读文件属性）。程序闲着
        // 时也按这个间隔醒一下，换了壁纸不必等鼠标挪进窗口才跟上
        let now = ctx.input(|i| i.time);
        if self.key.is_none() || now - self.last_check >= WALLPAPER_CHECK {
            self.last_check = now;
            self.refresh(ctx);
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(WALLPAPER_CHECK));
        self.receive(ctx);

        let dark = ctx.style().visuals.dark_mode;
        let tex = if dark { &self.dark } else { &self.light };
        let Some(tex) = tex else { return };
        let Some(target) = window_uv(self.aspect) else {
            return;
        };
        // 拖动窗口的过程中不重绘（重绘的画面总比窗口位置慢一两帧，边拖边画整个界面
        // 会跟着抖，见 `window_chrome::move_hook`），所以云母在拖动时停在原处；松手后
        // 这里把它从旧位置平滑地滑到新位置（约 0.15 秒），而不是"咔"地一下跳过去
        let uv = match self.shown_uv {
            // 只在"纯移动"（大小没变）时滑；缩放窗口时本来就逐帧重绘，直接跟上
            Some(cur)
                if (cur.min - target.min).length() > 1e-4
                    && (cur.size() - target.size()).length() < 1e-5 =>
            {
                let dt = ctx.input(|i| i.stable_dt).min(0.05);
                let k = 1.0 - (-dt / 0.05).exp();
                let next = Rect::from_min_max(
                    cur.min + (target.min - cur.min) * k,
                    cur.max + (target.max - cur.max) * k,
                );
                ctx.request_repaint();
                next
            }
            _ => target,
        };
        self.shown_uv = Some(uv);
        let viewport = ctx.screen_rect();
        // 弹窗要在自己身后再铺一块同样的云母（见 [`modal_sample`]），记下这一帧的取样
        let sample = BackdropSample {
            texture: tex.id(),
            viewport,
            uv,
        };
        ctx.data_mut(|d| d.insert_temp(backdrop_id(), sample));
        ctx.layer_painter(egui::LayerId::background()).image(
            tex.id(),
            viewport,
            uv,
            Color32::WHITE,
        );
    }

    /// 接过启动预读的结果。第一次调用时（第一帧）若还没做完，最多等 0.4 秒——窗口
    /// 在第一帧画完之前本来就不显示，这点等待看不见，换来的是第一眼就是云母。
    fn take_preload(&mut self, ctx: &Context) {
        if self.took_preload {
            return;
        }
        self.took_preload = true;
        let Some(slot) = PRELOAD.get() else { return };
        let Ok(guard) = slot.0.lock() else { return };
        let (mut guard, _) =
            match slot
                .1
                .wait_timeout_while(guard, std::time::Duration::from_millis(400), |r| {
                    r.is_none()
                }) {
                Ok(g) => g,
                Err(_) => return,
            };
        match guard.take() {
            Some(Some(p)) => {
                if let Ok(mut pending) = self.pending.lock() {
                    *pending = Some(p);
                }
                self.receive(ctx);
            }
            // 做不了（没有壁纸）或超时：照常走下面按需准备的那条路
            _ => {}
        }
    }

    /// 看一眼当前壁纸；与已有的不同（或还没有）就在后台准备一份。
    fn refresh(&mut self, ctx: &Context) {
        let Some((path, key)) = wallpaper() else {
            return;
        };
        if self.key.as_deref() == Some(&key) || self.loading.as_deref() == Some(&key) {
            return;
        }
        self.loading = Some(key.clone());
        let out = self.pending.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            if let Some(p) = prepare(&path, key) {
                if let Ok(mut slot) = out.lock() {
                    *slot = Some(p);
                }
                ctx.request_repaint();
            }
        });
    }

    fn receive(&mut self, ctx: &Context) {
        let Some(p) = self.pending.lock().ok().and_then(|mut s| s.take()) else {
            return;
        };
        let opts = egui::TextureOptions::LINEAR;
        self.dark = Some(ctx.load_texture("mica_dark", p.dark, opts));
        self.light = Some(ctx.load_texture("mica_light", p.light, opts));
        self.aspect = p.aspect;
        self.key = Some(p.key);
        self.loading = None;
    }
}

/// 读壁纸、缩小、模糊、深浅两套调色。
fn prepare(path: &std::path::Path, key: String) -> Option<Prepared> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgb8();
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 {
        return None;
    }
    let h = ((WIDTH as f32 * ih as f32 / iw as f32).round() as u32).max(1);
    let small = image::imageops::resize(&img, WIDTH, h, image::imageops::FilterType::Triangle);
    let blurred = blur(&small, 12, 4);
    Some(Prepared {
        key,
        aspect: iw as f32 / ih as f32,
        // 深色：亮度约 #202020 那一档；浅色：约 #F0F0F0。色彩保留比例取自对照
        // Windows 11 设置窗口的实测观感
        // 色彩保留得克制：系统 Mica 只是"带一点"壁纸的色调，远没有壁纸本身那么艳
        dark: tint(&blurred, 34.0, 0.32, 0.15),
        light: tint(&blurred, 238.0, 0.38, 0.15),
    })
}

/// 盒式模糊 `passes` 遍（三遍盒式 ≈ 高斯）。边缘按夹取处理，四周不会发黑。
fn blur(img: &image::RgbImage, radius: i32, passes: usize) -> Vec<[f32; 3]> {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut buf: Vec<[f32; 3]> = img
        .pixels()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    let mut tmp = buf.clone();
    let n = (2 * radius + 1) as f32;
    for _ in 0..passes {
        // 横向
        for y in 0..h {
            for x in 0..w {
                let mut s = [0.0f32; 3];
                for k in -radius..=radius {
                    let xx = (x + k).clamp(0, w - 1);
                    let p = buf[(y * w + xx) as usize];
                    s[0] += p[0];
                    s[1] += p[1];
                    s[2] += p[2];
                }
                tmp[(y * w + x) as usize] = [s[0] / n, s[1] / n, s[2] / n];
            }
        }
        // 纵向
        for y in 0..h {
            for x in 0..w {
                let mut s = [0.0f32; 3];
                for k in -radius..=radius {
                    let yy = (y + k).clamp(0, h - 1);
                    let p = tmp[(yy * w + x) as usize];
                    s[0] += p[0];
                    s[1] += p[1];
                    s[2] += p[2];
                }
                buf[(y * w + x) as usize] = [s[0] / n, s[1] / n, s[2] / n];
            }
        }
    }
    let _ = (w, h);
    buf.push([img.width() as f32, img.height() as f32, 0.0]); // 尺寸随数据带走
    buf
}

/// 把模糊后的壁纸调成云母：**保留色相与饱和度，亮度压到主题的那一档**。
///
/// 这是 Mica 的做法（亮度混合，luminosity blend）：壁纸只贡献"颜色倾向"，明暗
/// 全由主题决定——所以深色主题下不管壁纸多亮，窗口都是暗的，只是带着壁纸的色调；
/// 浅色同理。之前的做法是把壁纸与底色直接按比例混，结果要么颜色被冲淡，要么
/// 壁纸的明暗透出来显得脏。
///
/// `lum` 是目标亮度（0..255），`chroma` 是保留多少色彩（0..1），最后再与纯底色按
/// `base_mix` 混一点，让大面积纯色的壁纸也不会过艳。
fn tint(blurred: &[[f32; 3]], lum: f32, chroma: f32, base_mix: f32) -> ColorImage {
    let (&[w, h, _], pixels) = blurred.split_last().expect("blur 总会带上尺寸");
    let px: Vec<Color32> = pixels
        .iter()
        .map(|p| {
            let y = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
            let c = |v: f32| {
                let tinted = lum + (v - y) * chroma;
                (tinted * (1.0 - base_mix) + lum * base_mix)
                    .clamp(0.0, 255.0)
                    .round() as u8
            };
            Color32::from_rgb(c(p[0]), c(p[1]), c(p[2]))
        })
        .collect();
    ColorImage {
        size: [w as usize, h as usize],
        pixels: px,
    }
}

// ---------------------------------------------------------------------------
// Windows：壁纸路径与窗口在壁纸上的位置
// ---------------------------------------------------------------------------

/// 当前壁纸：`(路径, 标识)`，标识 = 路径 + 修改时间，换了壁纸就会变。
#[cfg(windows)]
fn wallpaper() -> Option<(std::path::PathBuf, String)> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut u16, win_ini: u32) -> i32;
    }
    const SPI_GETDESKWALLPAPER: u32 = 0x0073;
    let mut buf = [0u16; 1024];
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, buf.as_mut_ptr(), 0)
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    let mut path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
    // 幻灯片、Windows 聚焦等情况下这里可能是空的或文件已不在；系统总会把当前壁纸
    // 转存一份到 TranscodedWallpaper
    if ok == 0 || len == 0 || !path.is_file() {
        path = std::path::PathBuf::from(std::env::var_os("APPDATA")?)
            .join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
    }
    let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
    let key = format!("{}|{:?}", path.display(), modified);
    Some((path, key))
}

#[cfg(not(windows))]
fn wallpaper() -> Option<(std::path::PathBuf, String)> {
    None
}

/// 窗口客户区对应壁纸的哪一块（UV）。壁纸按「填充」方式铺在窗口所在的显示器上：
/// 等比放大到盖满整块屏，居中裁掉多出的部分。
#[cfg(windows)]
fn window_uv(aspect: f32) -> Option<Rect> {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct R {
        l: i32,
        t: i32,
        r: i32,
        b: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: R,
        work: R,
        flags: u32,
    }
    #[repr(C)]
    struct Pt {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetClientRect(hwnd: isize, r: *mut R) -> i32;
        fn ClientToScreen(hwnd: isize, p: *mut Pt) -> i32;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    }
    let hwnd = crate::ui::window_chrome::hwnd();
    if hwnd == 0 {
        return None;
    }
    let mut client = R::default();
    let mut origin = Pt { x: 0, y: 0 };
    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: R::default(),
        work: R::default(),
        flags: 0,
    };
    unsafe {
        if GetClientRect(hwnd, &mut client) == 0 || ClientToScreen(hwnd, &mut origin) == 0 {
            return None;
        }
        let mon = MonitorFromWindow(hwnd, 2); // MONITOR_DEFAULTTONEAREST
        if GetMonitorInfoW(mon, &mut info) == 0 {
            return None;
        }
    }
    let m = info.monitor;
    let (mw, mh) = ((m.r - m.l) as f32, (m.b - m.t) as f32);
    if mw <= 0.0 || mh <= 0.0 || aspect <= 0.0 {
        return None;
    }
    // 「填充」：盖满整块屏，多出的居中裁掉
    let (dw, dh) = if mw / mh > aspect {
        (mw, mw / aspect)
    } else {
        (mh * aspect, mh)
    };
    let (ox, oy) = (m.l as f32 + (mw - dw) / 2.0, m.t as f32 + (mh - dh) / 2.0);
    let (cw, ch) = ((client.r - client.l) as f32, (client.b - client.t) as f32);
    let u0 = (origin.x as f32 - ox) / dw;
    let v0 = (origin.y as f32 - oy) / dh;
    Some(Rect::from_min_max(
        egui::Pos2::new(u0, v0),
        egui::Pos2::new(u0 + cw / dw, v0 + ch / dh),
    ))
}

#[cfg(not(windows))]
fn window_uv(_aspect: f32) -> Option<Rect> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 模糊 + 调色之后尺寸不变、颜色落在底色附近。
    #[test]
    fn test_prepare_pipeline_keeps_size_and_tints() {
        let img = image::RgbImage::from_fn(40, 20, |x, _| {
            if x < 20 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let b = blur(&img, 3, 2);
        let t = tint(&b, 34.0, 0.32, 0.15);
        assert_eq!(t.size, [40, 20]);
        // 亮度被压到目标那一档：纯红、纯蓝的原图亮度差很多，调完后都在 34 附近
        let luma =
            |p: &Color32| 0.2126 * p.r() as f32 + 0.7152 * p.g() as f32 + 0.0722 * p.b() as f32;
        assert!(t.pixels.iter().all(|p| (luma(p) - 34.0).abs() < 12.0));
        // 色相保留：左半偏红、右半偏蓝
        let (left, right) = (t.pixels[10 * 40 + 2], t.pixels[10 * 40 + 37]);
        assert!(left.r() > left.b(), "{left:?}");
        assert!(right.b() > right.r(), "{right:?}");
    }
}
