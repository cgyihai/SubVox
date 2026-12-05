// SPDX-License-Identifier: GPL-3.0-or-later
//! 图标：Microsoft Fluent UI System Icons（MIT 许可，见 `assets/icon/fluent/LICENSE`）。
//!
//! 全部 SVG 拷在源码目录 `assets/icon/fluent/` 下，用 `include_bytes!` 编进程序——运行时
//! 不找任何文件，只拷 exe 也有图标。
//!
//! ## 清晰度
//!
//! SVG 是矢量的，所以**不预先做位图**：每个图标按它在屏幕上的**实际像素尺寸**
//! （逻辑尺寸 × 缩放倍率）现场用 resvg 光栅化一次，贴图时对齐到整像素，一个纹素
//! 对一个屏幕像素。换了界面缩放、挪到别的 DPI 的屏，会按新尺寸再做一张。纹理按
//! （图标, 像素尺寸）缓存在 egui 的临时数据里，每种只做一次。
//!
//! ## 深浅色
//!
//! Fluent 的 SVG 自带颜色（`#212121`）。这里只取它的**形状**：光栅化后把 RGB 全换成
//! 白色、保留 alpha，贴图时再乘上调用方给的颜色。于是同一张纹理在深色主题下是浅色
//! 字色、浅色主题下是深色字色、选中时是强调色，都由调用方按当前主题决定。
//!
//! ## 选了哪些
//!
//! 20px 档用于导航与设置行（Fluent 为 20px 专门调过笔画），16px 档用于标题栏上的
//! 小按钮。全部用 `regular` 变体：WinUI 3 的 NavigationView 选中时不换图标，靠左侧
//! 的强调色胶囊区分。

use egui::{Color32, Context, Painter, Pos2, Rect, TextureHandle, vec2};

/// 一个内嵌的 SVG 图标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Svg {
    Subtitles,
    ClosedCaption,
    Settings,
    Navigation,
    LocalLanguage,
    DarkTheme,
    Color,
    ZoomIn,
    Folder,
    Open,
    WeatherMoon,
    WeatherSunny,
    Blur,
    ChevronDown,
    Subtract,
    Maximize,
    SquareMultiple,
    Dismiss,
    Heart,
}

macro_rules! fluent {
    ($file:literal) => {
        include_bytes!(concat!("../../assets/icon/fluent/", $file))
    };
}

impl Svg {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Subtitles => fluent!("ic_fluent_subtitles_20_regular.svg"),
            Self::ClosedCaption => fluent!("ic_fluent_closed_caption_20_regular.svg"),
            Self::Settings => fluent!("ic_fluent_settings_20_regular.svg"),
            Self::Navigation => fluent!("ic_fluent_navigation_20_regular.svg"),
            Self::LocalLanguage => fluent!("ic_fluent_local_language_20_regular.svg"),
            Self::DarkTheme => fluent!("ic_fluent_dark_theme_20_regular.svg"),
            Self::Color => fluent!("ic_fluent_color_20_regular.svg"),
            Self::ZoomIn => fluent!("ic_fluent_zoom_in_20_regular.svg"),
            Self::Folder => fluent!("ic_fluent_folder_20_regular.svg"),
            Self::Open => fluent!("ic_fluent_open_20_regular.svg"),
            Self::WeatherMoon => fluent!("ic_fluent_weather_moon_20_regular.svg"),
            Self::WeatherSunny => fluent!("ic_fluent_weather_sunny_20_regular.svg"),
            Self::Blur => fluent!("ic_fluent_blur_20_regular.svg"),
            Self::ChevronDown => fluent!("ic_fluent_chevron_down_16_regular.svg"),
            Self::Subtract => fluent!("ic_fluent_subtract_16_regular.svg"),
            Self::Maximize => fluent!("ic_fluent_maximize_16_regular.svg"),
            Self::SquareMultiple => fluent!("ic_fluent_square_multiple_16_regular.svg"),
            Self::Dismiss => fluent!("ic_fluent_dismiss_16_regular.svg"),
            Self::Heart => fluent!("ic_fluent_heart_20_regular.svg"),
        }
    }
}

/// 在 `r` 这个方框里画图标（取短边为边长、居中），颜色 `c`。
pub fn paint(p: &Painter, r: Rect, icon: Svg, c: Color32) {
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let side = r.width().min(r.height());
    let px = (side * ppp).round().max(1.0) as u32;
    let Some(tex) = texture(ctx, icon, px) else {
        return;
    };
    // 对齐到整像素：纹素与屏幕像素一一对应才不糊
    let size = px as f32 / ppp;
    let min = r.center() - vec2(size, size) / 2.0;
    let min = Pos2::new((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp);
    p.image(
        tex.id(),
        Rect::from_min_size(min, vec2(size, size)),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        c,
    );
}

/// 画一个缩放、旋转过的图标：纹理仍按 `r` 的实际像素做（静止时与 [`paint`]
/// 同一张、同样清晰），再由显卡绕中心放大 `scale` 倍、转 `angle` 弧度。
///
/// 只给过渡动画用（收起按钮按下时的回弹、设置齿轮的转动）：动画那几帧糊一点
/// 看不出来，却不必为每个中间尺寸都现做一张纹理。
pub fn paint_transformed(p: &Painter, r: Rect, icon: Svg, c: Color32, scale: f32, angle: f32) {
    if (scale - 1.0).abs() < 1e-3 && angle.abs() < 1e-4 {
        paint(p, r, icon, c);
        return;
    }
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let side = r.width().min(r.height());
    let px = (side * ppp).round().max(1.0) as u32;
    let Some(tex) = texture(ctx, icon, px) else {
        return;
    };
    let size = px as f32 / ppp * scale;
    let center = r.center();
    let mut mesh = egui::Mesh::with_texture(tex.id());
    mesh.add_rect_with_uv(
        Rect::from_center_size(center, vec2(size, size)),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        c,
    );
    if angle.abs() >= 1e-4 {
        mesh.rotate(egui::emath::Rot2::from_angle(angle), center);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// 取（必要时现做）某个图标在某个像素尺寸下的纹理。
fn texture(ctx: &Context, icon: Svg, px: u32) -> Option<TextureHandle> {
    let id = egui::Id::new(("fluent_icon", icon, px));
    if let Some(t) = ctx.data_mut(|d| d.get_temp::<TextureHandle>(id)) {
        return Some(t);
    }
    let img = rasterize(icon.bytes(), px)?;
    let t = ctx.load_texture(
        format!("fluent_{icon:?}_{px}"),
        img,
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    Some(t)
}

/// SVG → `px × px` 的白色蒙版（预乘 alpha：RGB = alpha）。
fn rasterize(svg: &[u8], px: u32) -> Option<egui::ColorImage> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let size = tree.size();
    let scale = px as f32 / size.width().max(size.height());
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba: Vec<u8> = pixmap
        .data()
        .chunks_exact(4)
        .flat_map(|p| [p[3], p[3], p[3], p[3]])
        .collect();
    Some(egui::ColorImage::from_rgba_premultiplied(
        [px as usize, px as usize],
        &rgba,
    ))
}

// ---- 以下是按用途起名的快捷函数，签名统一为 `fn(&Painter, Rect, Color32)`，
// ---- 可以直接当函数指针传（设置页的每一行就是这么用的）。

macro_rules! shortcut {
    ($($(#[$doc:meta])* $name:ident => $svg:ident;)*) => {
        $(
            $(#[$doc])*
            pub fn $name(p: &Painter, r: Rect, c: Color32) {
                paint(p, r, Svg::$svg, c);
            }
        )*
    };
}

shortcut! {
    /// 字幕渲染（Fluent `Subtitles`）。
    captions => Subtitles;
    /// 字幕编码（Fluent `Closed Caption`）。
    closed_caption => ClosedCaption;
    /// 界面语言。
    languages => LocalLanguage;
    /// 显示主题；也是标题栏「跟随系统」那一档。
    contrast => DarkTheme;
    /// 强调色。
    palette => Color;
    /// 界面缩放。
    zoom_in => ZoomIn;
    /// 文件夹。
    folder => Folder;
    /// 外链（「打开文件夹 ↗」）。
    external => Open;
    /// 标题栏：固定深色。
    moon => WeatherMoon;
    /// 标题栏：固定浅色。
    sunny => WeatherSunny;
    /// 设置：云母效果。
    mica => Blur;
    /// 下拉箭头。
    chevron_down => ChevronDown;
    /// 窗口按钮：最小化。
    minimize => Subtract;
    /// 窗口按钮：最大化。
    maximize => Maximize;
    /// 窗口按钮：向下还原。
    restore => SquareMultiple;
    /// 窗口按钮：关闭。
    close => Dismiss;
    /// 捐赠弹窗的标题。
    heart => Heart;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个内嵌的 SVG 都要解析得了、画得出东西——换了文件或者拷漏了，这里会红。
    #[test]
    fn test_every_icon_rasterizes() {
        use Svg::*;
        for icon in [
            Subtitles,
            ClosedCaption,
            Settings,
            Navigation,
            LocalLanguage,
            DarkTheme,
            Color,
            ZoomIn,
            Folder,
            Open,
            WeatherMoon,
            WeatherSunny,
            Blur,
            ChevronDown,
            Subtract,
            Maximize,
            SquareMultiple,
            Dismiss,
            Heart,
        ] {
            let img = rasterize(icon.bytes(), 30).unwrap_or_else(|| panic!("{icon:?} 解析失败"));
            assert_eq!(img.size, [30, 30]);
            let inked = img.pixels.iter().filter(|p| p.a() > 0).count();
            assert!(inked > 20, "{icon:?} 几乎是空的：只有 {inked} 个像素有颜色");
            // 蒙版必须是纯白（预乘下 RGB = alpha），否则乘上主题色会偏色
            assert!(img.pixels.iter().all(|p| p.r() == p.a() && p.g() == p.a()));
        }
    }
}
