// SPDX-License-Identifier: GPL-3.0-or-later
//! 主题：中文字体、间距、深浅两套配色、卡片与按钮样式、拖入处理。
//!
//! 外观与 SubView（`SUBView_GUI`）同一套：现代 Web 控制台的路子——近黑底、稍亮
//! 一档的卡片、一像素淡边框、8 点圆角、白底黑字的主按钮。几个程序放在一起用，
//! 长得应该像一家人。配色值与 SubView 的 `ui/theme.rs` 逐一对应，改一处时另外
//! 几处也要跟着改。
//!
//! ## 三条硬规矩
//!
//! **一、深浅两套一起定。** 用 `style_mut_of` 分别写进 egui 的深色、浅色样式槽，
//! 之后切主题只需 `ctx.set_theme`，egui 自己取对应那套——包括「跟随系统」时系统
//! 在白天黑夜之间切换的情形。`ctx.set_style` 只作用于**当前**主题，切一次就丢。
//!
//! **二、配色走 egui 的语义色**（`error_fg_color` / `warn_fg_color` /
//! `selection.bg_fill` / `faint_bg_color`），只在 egui 确实没有对应语义时才自定义。
//!
//! **三、卡片只套一层。** 文件列表、参数、日志各是一张卡片；卡片里不再套带边框的
//! 框——卡片套卡片只会让边框线打架。控件高度只有一个值（[`CONTROL_H`]）。
//!
//! 中文字体必须显式装载——egui 自带字体没有 CJK 字形，不装满屏方框。
//! 三大平台各给一串候选，挑不到也不让程序起不来。

use egui::{Color32, FontData, FontDefinitions, FontFamily, Response, Ui, Vec2, Widget};

/// 所有交互控件的统一高度（逻辑点）。也是 `interact_size.y`。
///
/// 按钮、下拉、输入框、进度条全部走它，配合 [`sized`] 使用。高度不统一是
/// "界面没整理过"最直观的信号——一行里 30 高的按钮配 26 高的下拉，边就是斜的。
pub const CONTROL_H: f32 = 28.0;

/// bdnify 参数面板里每个控件（下拉 / 输入框）的宽度。**所有项全都是这一个值**，
/// 不按各自列里剩多少空间各长各的——宽度参差是"没对齐"最直接的来源。
///
/// 172 来自最初四列布局在最窄页面下的预算；现在高级项移除后只剩三列，这个宽度
/// 仍然保守适用。窗口再宽，列会变宽而控件不变，视觉上仍是整齐的竖线。
pub const FIELD_W: f32 = 172.0;

/// 卡片 / 模块的圆角：与 Win11 窗口的圆角一致（8），窗口角和卡片角是同一条弧。
pub const CARD_RADIUS: u8 = 8;

/// 按钮、下拉、输入框的圆角。
pub const WIDGET_RADIUS: u8 = 6;

/// 卡片之间的缝。
pub const GAP: i8 = 8;

/// 页面内容离左右边缘的安全距离。三页（渲染、编码、设置）同一个值，切页时
/// 模块的左右边缘不跳。
pub const PAGE_MARGIN: i8 = 28;

/// 页面内容离左侧导航的距离。比右侧的 [`PAGE_MARGIN`] 窄：导航项自己右边已经
/// 留了一段空白，两段叠起来页面就离导航太远。
pub const PAGE_LEFT: i8 = 14;

/// 页面左上角的大标题（三页同一个位置、同一个字号）：粗体 23，与 DTS-HD Encoder
/// 的页面标题一致。
///
/// 独立成一个顶栏面板，放在各页其余面板之前声明，所以永远在最上面。
pub fn page_header(ctx: &egui::Context, id: &str, title: &str) {
    egui::TopBottomPanel::top(egui::Id::new(("page_header", id)))
        .show_separator_line(false)
        .frame(gap(PAGE_LEFT, PAGE_MARGIN, 2, 12))
        .show(ctx, |ui| {
            let color = palette(ui.visuals().dark_mode).text_strong;
            crate::ui::anim::enter(ui, |ui| {
                ui.label(egui::RichText::new(title).font(bold(23.0)).color(color));
            });
        });
}

/// 卡片左上角的小标题（「调用参数」「日志」……）：16 号、最亮的字色，与
/// DTS-HD Encoder 的卡片标题一致。
pub fn card_title(ui: &mut Ui, text: &str) -> Response {
    let color = palette(ui.visuals().dark_mode).text_strong;
    ui.label(egui::RichText::new(text).size(16.0).strong().color(color))
}

/// 把控件按统一高度放进界面。
pub fn sized(ui: &mut Ui, width: f32, widget: impl Widget) -> Response {
    ui.add_sized(Vec2::new(width, CONTROL_H), widget)
}

/// 单行输入框：统一高度，**并且文字在框里居中**。
///
/// `TextEdit` 默认把文字对齐到内框顶部。框自己按字号定高时看不出来，但这里所有
/// 控件都被拉到 [`CONTROL_H`] 那么高，多出来的高度就全落在文字下面——一行字贴着
/// 上边缘，旁边的按钮和下拉却是居中的，同一行看过去高低不齐。
///
/// 所有单行输入框都该走这里。
pub fn text_edit(ui: &mut Ui, width: f32, edit: egui::TextEdit<'_>) -> Response {
    sized(ui, width, edit.vertical_align(egui::Align::Center))
}

/// "成功"的绿色，也是「开始」的底色。egui 的语义色里没有这个。
/// 深浅色下都够分辨，所以不分主题。
pub const OK_COLOR: Color32 = Color32::from_rgb(0x3E, 0x9E, 0x4E);
/// 有更新可用等待用户处理的提醒黄（齿轮圆点、更新按钮）。
pub const WARN_COLOR: Color32 = Color32::from_rgb(0xE6, 0xA8, 0x17);

/// 「终止」的红。和绿色一样，两种主题下都够分辨，所以不分主题。
pub const STOP_COLOR: Color32 = Color32::from_rgb(0xC0, 0x39, 0x2B);

/// 文件名的强调色。一屏列表里要先被看到的就是它。
pub fn accent(dark: bool) -> Color32 {
    // Claude 客户端的陶土色（clay），与 SubView 的强调色同一个
    palette(dark).accent
}

/// 列表行底色：选中 > 悬停 > 隔行。
///
/// 三档都取自 egui 的语义色，不自造新色调——`faint_bg_color` 就是 egui 专门为
/// 隔行底纹准备的那一档。
pub fn row_fill(ui: &Ui, index: usize, selected: bool, hovered: bool) -> Option<Color32> {
    let p = palette(ui.visuals().dark_mode);
    if selected {
        Some(p.sel_bg)
    } else if hovered {
        Some(p.ctrl_hover)
    } else if index % 2 == 1 {
        Some(p.inset)
    } else {
        None
    }
}

/// 三大平台的中文字体候选。
fn cjk_font_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[
            "C:/Windows/Fonts/msyh.ttc", // 微软雅黑
            "C:/Windows/Fonts/msyhl.ttc",
            "C:/Windows/Fonts/simhei.ttf", // 黑体
            "C:/Windows/Fonts/simsun.ttc", // 宋体（很老的系统也有）
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
            "/Library/Fonts/Arial Unicode.ttf",
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        // Linux 各发行版的字体路径差异很大，把常见的都列上
        &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/arphic/uming.ttc",
        ]
    }
}

/// 三大平台的**粗体**中文字体候选（标题用，见 [`bold`]）。
///
/// 系统自带的粗体而不是打包一份：Noto Sans SC Bold 一份就 8 MB 多，exe 会翻几倍。
/// 一个也找不到时 [`BOLD`] 字体族回落到常规字重，标题照样显示，只是不加粗。
fn cjk_bold_candidates() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &[
            "C:/Windows/Fonts/msyhbd.ttc", // 微软雅黑 Bold
            "C:/Windows/Fonts/simhei.ttf", // 黑体：只有一种字重，但本身就粗
        ]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/System/Library/Fonts/Supplemental/Songti.ttc",
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Bold.otf",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
        ]
    }
}

/// 粗体字体族的名字（见 [`bold`]）。
const BOLD: &str = "bold";

/// 粗体字：页面大标题、品牌名、卡片标题、弹窗标题。
///
/// egui 的比例字体只有一种字重，`.strong()` 只换颜色不加粗，所以另装一个字体族。
pub fn bold(size: f32) -> egui::FontId {
    egui::FontId::new(size, FontFamily::Name(BOLD.into()))
}

/// 界面字体：把行距的一半挪到文字上方。
///
/// egui 的行高是 `ascent + descent + lineGap`，但基线固定在 ascent 处——整条
/// `lineGap` 都落在文字下面。按钮把这一整行垂直居中时，等于把一块只存在于文字
/// 下方的空白也一起居中了，字形便看起来贴着控件上沿。微软雅黑的 `lineGap` 是 0，
/// 所以 Windows 不偏；苹方、冬青等 macOS 中文字体带着明显行距，偏上就在那里最显眼。
///
/// `y_offset_factor` 只移动字形，不改行高与基线布局，正适合补偿这一半行距。
fn interface_font_data(bytes: Vec<u8>) -> FontData {
    let mut data = FontData::from_owned(bytes);
    data.tweak.y_offset_factor = half_leading_offset(&data.font, data.index);
    data
}

/// 字体行距的一半，以 em 为单位；读不出或没有行距时就是不补偿。
fn half_leading_offset(bytes: &[u8], index: u32) -> f32 {
    use ab_glyph::Font as _;

    let Ok(font) = ab_glyph::FontRef::try_from_slice_and_index(bytes, index) else {
        return 0.0;
    };
    half_leading_factor(font.line_gap_unscaled(), font.units_per_em().unwrap_or(0.0))
}

fn half_leading_factor(line_gap: f32, units_per_em: f32) -> f32 {
    if !line_gap.is_finite() || !units_per_em.is_finite() || line_gap <= 0.0 || units_per_em <= 0.0
    {
        return 0.0;
    }
    line_gap / units_per_em * 0.5
}

/// 安装字体与间距。**在两套主题上都生效。**
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    if let Some(bytes) = cjk_font_candidates()
        .iter()
        .find_map(|p| std::fs::read(p).ok())
    {
        fonts
            .font_data
            .insert("cjk".into(), interface_font_data(bytes).into());
        // 插到最前：CJK 字体同时含拉丁字形，顺序反了会让中英混排跳字体
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(fam)
                .or_default()
                .insert(0, "cjk".into());
        }
    }
    // 粗体字体族：粗体在前，缺字时回落到常规的那一串（字体族必须存在，否则 egui
    // 一用就 panic，所以找不到粗体也照样登记）
    let mut bold_family = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = cjk_bold_candidates()
        .iter()
        .find_map(|p| std::fs::read(p).ok())
    {
        fonts
            .font_data
            .insert("cjk-bold".into(), interface_font_data(bytes).into());
        bold_family.insert(0, "cjk-bold".into());
    }
    fonts
        .families
        .insert(FontFamily::Name(BOLD.into()), bold_family);
    // 日志用的等宽字体族（英文 Hack、中文回落到 cjk），见 `log_console`
    crate::ui::log_console::install_font(&mut fonts, "cjk");
    ctx.set_fonts(fonts);

    apply_styles(ctx);
}

/// 应用深色 / 浅色 / 跟随系统。
///
/// 两套样式在 [`install`] 里已经分别写进 egui 的深色、浅色槽，这里只换槽位。
/// 「跟随系统」时系统在程序运行期间翻脸，egui 自己换一套，也不必再调一次。
pub fn apply(ctx: &egui::Context, preference: egui::ThemePreference) {
    ctx.set_theme(preference);
}

/// 一套配色。字段按「从底到面、从静到动」排。值与 SubView 的 `ui/theme.rs` 相同。
#[derive(Clone, Copy)]
struct Palette {
    dark: bool,
    /// 窗口底色：卡片之间露出来的那层，也是标题栏、底栏的底
    bg: Color32,
    /// 卡片
    surface: Color32,
    /// 卡片里的条纹行
    inset: Color32,
    /// 输入框
    field: Color32,
    /// 按钮静息 / 悬停 / 按下
    ctrl: Color32,
    ctrl_hover: Color32,
    ctrl_active: Color32,
    /// 分隔线、卡片边框
    border: Color32,
    /// 按钮边框（比分隔线实一点，按钮才像能按）
    border_ctrl: Color32,
    border_hover: Color32,
    border_active: Color32,
    text: Color32,
    text_strong: Color32,
    text_muted: Color32,
    /// 选中底色：强调色调淡，字压在上面仍用中性色
    sel_bg: Color32,
    /// 强调色：文件名、链接。不用蓝色，取 Claude 客户端的陶土色
    accent: Color32,
    shadow: Color32,
    /// 下拉列表、右键菜单、弹窗、悬停提示的底。平时与卡片同色；开了云母时卡片是
    /// 半透明的，浮层却必须是实的（见 [`mica_layers`]）
    popup: Color32,
}

/// 深色一律是**纯中性灰**（R=G=B）。早先取的是 zinc 色系，每一档蓝色都比红绿高
/// 2~9 级，单看一块不明显，整片界面叠起来就偏紫。强调色另算。
///
/// 取值与 DTS-HD Encoder 一致，也就是 WinUI 3 深色的那一套：窗口底 #202020、
/// 卡片 #323232、描边 #3A3A3A、控件 #3E3E3E。比早先的近黑底柔和，卡片也更分明。
const DARK: Palette = Palette {
    dark: true,
    bg: Color32::from_rgb(0x20, 0x20, 0x20),
    surface: Color32::from_rgb(0x32, 0x32, 0x32),
    inset: Color32::from_rgb(0x38, 0x38, 0x38),
    // 输入框比卡片**低**一档：凹下去的槽，与凸起的按钮分开
    field: Color32::from_rgb(0x2A, 0x2A, 0x2A),
    ctrl: Color32::from_rgb(0x3E, 0x3E, 0x3E),
    ctrl_hover: Color32::from_rgb(0x48, 0x48, 0x48),
    ctrl_active: Color32::from_rgb(0x36, 0x36, 0x36),
    border: Color32::from_rgb(0x3A, 0x3A, 0x3A),
    border_ctrl: Color32::from_rgb(0x4A, 0x4A, 0x4A),
    border_hover: Color32::from_rgb(0x5A, 0x5A, 0x5A),
    border_active: Color32::from_rgb(0x6A, 0x6A, 0x6A),
    // #F2F2F2 衬卡片 #323232：对比度约 11:1
    text: Color32::from_rgb(0xF2, 0xF2, 0xF2),
    text_strong: Color32::from_rgb(0xFA, 0xFA, 0xFA),
    // #B0B0B0 衬卡片：约 5.6:1
    text_muted: Color32::from_rgb(0xB0, 0xB0, 0xB0),
    // 陶土色按 25% 叠在卡片 #323232 上
    sel_bg: Color32::from_rgb(0x5C, 0x43, 0x3B),
    // Claude 的 clay
    accent: Color32::from_rgb(0xD9, 0x77, 0x57),
    shadow: Color32::from_black_alpha(150),
    // 浮层（下拉、菜单、提示）：WinUI 亚克力在不透明回退时的颜色
    popup: Color32::from_rgb(0x2C, 0x2C, 0x2C),
};

const LIGHT: Palette = Palette {
    dark: false,
    bg: Color32::from_rgb(0xF2, 0xF2, 0xF4),
    surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    inset: Color32::from_rgb(0xF6, 0xF6, 0xF8),
    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    ctrl: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    ctrl_hover: Color32::from_rgb(0xF3, 0xF3, 0xF5),
    ctrl_active: Color32::from_rgb(0xE7, 0xE7, 0xEA),
    border: Color32::from_rgb(0xE4, 0xE4, 0xE7),
    border_ctrl: Color32::from_rgb(0xD4, 0xD4, 0xD8),
    border_hover: Color32::from_rgb(0xB8, 0xB8, 0xC0),
    border_active: Color32::from_rgb(0x9A, 0x9A, 0xA3),
    // #27272A 衬白：对比度约 15:1
    text: Color32::from_rgb(0x27, 0x27, 0x2A),
    text_strong: Color32::from_rgb(0x09, 0x09, 0x0B),
    // #5F5F66 衬白：约 6:1
    text_muted: Color32::from_rgb(0x5F, 0x5F, 0x66),
    // 陶土色按 18% 叠在白底上
    sel_bg: Color32::from_rgb(0xF8, 0xE7, 0xE1),
    // clay 压深一档：原色衬白只有约 3.4:1，当字用读不清；这一档约 5:1
    accent: Color32::from_rgb(0xB4, 0x53, 0x2F),
    shadow: Color32::from_black_alpha(40),
    popup: Color32::from_rgb(0xFF, 0xFF, 0xFF),
};

/// 当前生效的一套配色：底子是 [`DARK`] / [`LIGHT`]，强调色与选中底按
/// [`current_accent`] 换掉。
fn palette(dark: bool) -> Palette {
    let mut p = if dark { DARK } else { LIGHT };
    let a = current_accent();
    if a != Accent::Amber {
        let (accent, sel) = a.colors(dark, p.surface);
        p.accent = accent;
        p.sel_bg = sel;
    }
    if MICA.load(std::sync::atomic::Ordering::Relaxed) {
        mica_layers(&mut p, dark);
    }
    p
}

/// 云母开着时，卡片、输入框、按钮、选中底都换成**半透明的层**，让底下的云母透上来。
///
/// 数值与 DTS-HD Encoder 相同（出自 WinUI 3 的 Fluent 主题资源）：深色下卡片 8% 的白、
/// 描边 11% 的白、悬停 8% 的白；浅色下卡片 70% 的白、描边 6% 的黑。字色不变——半透明层叠在调过亮度的云母
/// 上，对比度与实色时相当。
fn mica_layers(p: &mut Palette, dark: bool) {
    // 直接写预乘后的字节。不能用 `from_white_alpha` / `from_rgba_unmultiplied`：
    // ecolor 在**线性**空间里预乘再换回 gamma，5% 的白会变成 RGB 63——叠上去是明显
    // 加亮，而不是 WinUI 那种薄薄一层纱。帧缓冲是 gamma 空间混合的，按字节写才对得上
    let w = |a: f32| {
        let v = (a * 255.0).round() as u8;
        Color32::from_rgba_premultiplied(v, v, v, v)
    };
    let b = |a: f32| Color32::from_rgba_premultiplied(0, 0, 0, (a * 255.0).round() as u8);
    if dark {
        p.surface = w(0.08);
        p.inset = w(0.04);
        p.field = b(0.18);
        p.ctrl = w(0.08);
        p.ctrl_hover = w(0.11);
        p.ctrl_active = w(0.05);
        p.border = w(0.11);
        p.border_ctrl = w(0.14);
        p.border_hover = w(0.20);
        p.border_active = w(0.26);
    } else {
        p.surface = w(0.70);
        p.inset = w(0.45);
        p.field = w(0.80);
        p.ctrl = w(0.70);
        // 浅色下悬停 / 按下是"压暗一点点"（WinUI 的 Subtle Fill 就是黑色的薄纱）；
        // 悬停色同时是滑块轨道的颜色，白纱叠在白卡片上会整条看不见
        p.ctrl_hover = b(0.06);
        p.ctrl_active = b(0.04);
        p.border = b(0.06);
        p.border_ctrl = b(0.10);
        p.border_hover = b(0.16);
        p.border_active = b(0.22);
    }
    // 选中底：强调色的一层薄纱，而不是混好的实色
    p.sel_bg = p.accent.gamma_multiply(if dark { 0.22 } else { 0.16 });
    // 浮层（下拉、菜单、弹窗）用**实色**。WinUI 的浮层是亚克力——把身后的内容模糊
    // 掉再盖一层——而这里没法模糊窗口自己的内容，半透明只会让底下的控件和文字透上来
    // 搅成一团。取 WinUI 亚克力在不透明回退时的颜色
    p.popup = if dark {
        Color32::from_rgb(0x2C, 0x2C, 0x2C)
    } else {
        Color32::from_rgb(0xF9, 0xF9, 0xF9)
    };
}

/// 云母是否开着（日志控制台等自带底色的部件据此换成半透明的层）。
pub fn mica_on() -> bool {
    MICA.load(std::sync::atomic::Ordering::Relaxed)
}

/// 把两套样式（深 / 浅）按当前配色写进 egui 的两个样式槽。
fn apply_styles(ctx: &egui::Context) {
    for (theme, dark) in [(egui::Theme::Dark, true), (egui::Theme::Light, false)] {
        let p = palette(dark);
        ctx.style_mut_of(theme, |s| style(s, &p));
    }
}

/// 强调色：选中项的底色与竖条、文件名、链接都用它。
///
/// 出厂是**灰色**——中性、不抢内容；原来的陶土色（琥珀）作为预设之一保留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accent {
    Gray,
    Amber,
    Blue,
    Green,
    Purple,
    Rose,
    /// 用户在色环上取的颜色（见 [`custom_color`]）。
    Custom,
}

impl Accent {
    pub const ALL: [Self; 6] = [
        Self::Gray,
        Self::Amber,
        Self::Blue,
        Self::Green,
        Self::Purple,
        Self::Rose,
    ];

    pub fn name(self) -> &'static str {
        use subvox::i18n::t;
        match self {
            Self::Gray => t("灰色", "Gray"),
            Self::Amber => t("琥珀", "Amber"),
            Self::Blue => t("蓝色", "Blue"),
            Self::Green => t("绿色", "Green"),
            Self::Purple => t("紫色", "Purple"),
            Self::Rose => t("玫红", "Rose"),
            Self::Custom => t("自定义", "Custom"),
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Gray => "gray",
            Self::Amber => "amber",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Purple => "purple",
            Self::Rose => "rose",
            Self::Custom => "custom",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        let s = s.trim();
        if s == "custom" {
            return Some(Self::Custom);
        }
        Self::ALL.into_iter().find(|a| a.as_key() == s)
    }

    /// 强调色本身（深色主题要亮一些，浅色主题压深一档，当字用才读得清）。
    pub fn swatch(self, dark: bool) -> Color32 {
        // 自定义色两种主题都用同一个颜色：那是用户亲手挑的
        if self == Self::Custom {
            return custom_color();
        }
        let (d, l) = match self {
            Self::Custom => unreachable!(),
            Self::Gray => ([0xC8, 0xC8, 0xC8], [0x52, 0x52, 0x5B]),
            Self::Amber => ([0xD9, 0x77, 0x57], [0xB4, 0x53, 0x2F]),
            Self::Blue => ([0x60, 0xA5, 0xFA], [0x25, 0x63, 0xEB]),
            Self::Green => ([0x4A, 0xC2, 0x6B], [0x15, 0x80, 0x3D]),
            Self::Purple => ([0xA7, 0x8B, 0xFA], [0x7C, 0x3A, 0xED]),
            Self::Rose => ([0xF4, 0x72, 0xB6], [0xDB, 0x27, 0x77]),
        };
        let c = if dark { d } else { l };
        Color32::from_rgb(c[0], c[1], c[2])
    }

    /// `(强调色, 选中底)`：选中底是强调色按一定比例叠在卡片色上。
    fn colors(self, dark: bool, surface: Color32) -> (Color32, Color32) {
        let a = self.swatch(dark);
        let k = match (self, dark) {
            (Self::Gray, true) => 0.14,
            (Self::Gray, false) => 0.12,
            (_, true) => 0.25,
            (_, false) => 0.16,
        };
        let mix = |x: u8, y: u8| (x as f32 * k + y as f32 * (1.0 - k)).round() as u8;
        let sel = Color32::from_rgb(
            mix(a.r(), surface.r()),
            mix(a.g(), surface.g()),
            mix(a.b(), surface.b()),
        );
        (a, sel)
    }
}

/// 当前强调色的编号：`ALL` 里的下标，`CUSTOM_INDEX` 表示自定义。
static ACCENT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
const CUSTOM_INDEX: u8 = u8::MAX;
/// 自定义强调色（`0xRRGGBB`）。出厂给一个中等亮度的青色，第一次打开色环时有个起点。
static CUSTOM_RGB: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3AA7C9);

/// 当前强调色。
pub fn current_accent() -> Accent {
    match ACCENT.load(std::sync::atomic::Ordering::Relaxed) {
        CUSTOM_INDEX => Accent::Custom,
        i => Accent::ALL[i as usize % Accent::ALL.len()],
    }
}

/// 换强调色并立即重写两套样式。
pub fn set_accent(ctx: &egui::Context, a: Accent) {
    let i = match a {
        Accent::Custom => CUSTOM_INDEX,
        a => Accent::ALL.iter().position(|x| *x == a).unwrap_or(0) as u8,
    };
    ACCENT.store(i, std::sync::atomic::Ordering::Relaxed);
    apply_styles(ctx);
}

/// 自定义强调色。
pub fn custom_color() -> Color32 {
    let v = CUSTOM_RGB.load(std::sync::atomic::Ordering::Relaxed);
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// 设定自定义强调色；当前正用着自定义色时立即重写样式。
pub fn set_custom_color(ctx: &egui::Context, c: Color32) {
    let v = ((c.r() as u32) << 16) | ((c.g() as u32) << 8) | c.b() as u32;
    CUSTOM_RGB.store(v, std::sync::atomic::Ordering::Relaxed);
    if current_accent() == Accent::Custom {
        apply_styles(ctx);
    }
}

/// `#RRGGBB` ↔ 颜色（配置文件与色环里的十六进制输入框用）。
pub fn to_hex(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

pub fn from_hex(s: &str) -> Option<Color32> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// 把一套配色写进一个样式槽。
fn style(s: &mut egui::Style, p: &Palette) {
    let v = &mut s.visuals;
    *v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.popup;
    v.window_stroke = egui::Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = egui::CornerRadius::same(CARD_RADIUS);
    v.window_shadow = egui::Shadow {
        offset: [0, 12],
        blur: 32,
        spread: 0,
        color: p.shadow,
    };
    v.menu_corner_radius = egui::CornerRadius::same(WIDGET_RADIUS + 2);
    v.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: p.shadow,
    };
    v.faint_bg_color = p.inset;
    v.extreme_bg_color = p.field;
    v.code_bg_color = p.inset;
    v.selection.bg_fill = p.sel_bg;
    // egui 拿 `selection.stroke` 的颜色当选中项的**字色**（也是输入框聚焦时的边框），
    // 所以这里给中性的最亮字色：选中是一层陶土色底 + 正常的字，不是一行橙字
    v.selection.stroke = egui::Stroke::new(1.0_f32, p.text_strong);
    v.hyperlink_color = p.accent;
    // 可点的东西给小手光标：一眼分清能点和不能点
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let r = egui::CornerRadius::same(WIDGET_RADIUS);
    let w = &mut v.widgets;
    // 静态元素：分隔线、标签文字
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    w.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, p.text);
    w.noninteractive.corner_radius = r;
    // 按钮三态。悬停与按下**不放大**（egui 默认外扩 1 点）：
    // 靠底色和边框变化给反馈，尺寸一动整行都在抖
    for (st, fill, stroke, fg) in [
        (&mut w.inactive, p.ctrl, p.border_ctrl, p.text),
        (&mut w.hovered, p.ctrl_hover, p.border_hover, p.text_strong),
        (&mut w.active, p.ctrl_active, p.border_active, p.text_strong),
        (&mut w.open, p.ctrl_hover, p.border_hover, p.text_strong),
    ] {
        st.weak_bg_fill = fill;
        st.bg_fill = fill;
        st.bg_stroke = egui::Stroke::new(1.0_f32, stroke);
        st.fg_stroke = egui::Stroke::new(1.0_f32, fg);
        st.corner_radius = r;
        st.expansion = 0.0;
    }
    // 复选框、滑块轨道这类用 bg_fill 画的小件，静息时要能从卡片上分出来
    w.inactive.bg_fill = p.ctrl_hover;

    let sp = &mut s.spacing;
    sp.item_spacing = egui::vec2(8.0, 6.0);
    sp.button_padding = egui::vec2(12.0, 6.0);
    sp.interact_size.y = CONTROL_H;
    sp.combo_width = 0.0; // 由各处显式指定宽度
    sp.combo_height = 320.0;
    sp.indent = 14.0;
    sp.window_margin = egui::Margin::same(16);
    sp.menu_margin = egui::Margin::same(6);
    // 状态过渡 120ms：够看出变化，又不拖慢操作
    s.animation_time = 0.12;
}

/// 模块外框：卡片底色 + 一像素淡边框 + 8 点圆角。所有模块统一用它。
pub fn card(ui: &egui::Ui) -> egui::Frame {
    let p = palette(ui.visuals().dark_mode);
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(egui::Stroke::new(1.0_f32, p.border))
        .corner_radius(egui::CornerRadius::same(CARD_RADIUS))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// 内容区（日志）用的块。与卡片同一个样式，只是内边距更紧。
pub fn well(ui: &egui::Ui) -> egui::Frame {
    card(ui).inner_margin(egui::Margin::symmetric(12, 8))
}

/// 面板的外框：透明，只留出卡片之间的缝。卡片由各模块自己画。
pub fn gap(left: i8, right: i8, top: i8, bottom: i8) -> egui::Frame {
    egui::Frame::NONE.inner_margin(egui::Margin {
        left,
        right,
        top,
        bottom,
    })
}

/// 标题栏、侧栏：直接落在窗口底色上，不做成卡片。开了云母时不铺底色，
/// 让底下的云母透上来（见 [`crate::ui::mica`]）。
pub fn chrome(ctx: &egui::Context) -> egui::Frame {
    if MICA.load(std::sync::atomic::Ordering::Relaxed) {
        egui::Frame::NONE
    } else {
        egui::Frame::NONE.fill(palette(ctx.style().visuals.dark_mode).bg)
    }
}

/// 云母背景是否开着。开着时窗口底色层（标题栏、侧栏）不再铺实色。
static MICA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 开关云母，并重写两套样式（卡片、控件在云母下是半透明的层，见 [`mica_layers`]）。
pub fn set_mica(ctx: &egui::Context, on: bool) {
    MICA.store(on, std::sync::atomic::Ordering::Relaxed);
    apply_styles(ctx);
}

/// 窗口清屏色 = 当前主题的底色。卡片之间露出来的缝就是它。
///
/// eframe 默认用固定的深灰清屏，浅色主题下卡片缝会是一道道黑线。
pub fn clear_color(v: &egui::Visuals) -> [f32; 4] {
    palette(v.dark_mode).bg.to_normalized_gamma_f32()
}

/// 次要说明文字的颜色。
///
/// 不用 egui 的 `.weak()`：它是把正文色与卡片底色对半混出来的，在卡片上只有
/// 约 3:1，小字读不清。
pub fn muted(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).text_muted
}

/// 标题栏上按钮的悬停 / 按下底色。
///
/// 不能沿用普通按钮的悬停色：那是相对**卡片**定的，而标题栏落在窗口**底色**上。
/// 浅色主题下普通悬停色衬底色只差一级灰，等于没有反馈。
pub fn chrome_hover(v: &egui::Visuals, pressed: bool) -> Color32 {
    let p = palette(v.dark_mode);
    if mica_on() {
        return if pressed { p.ctrl_active } else { p.ctrl_hover };
    }
    match (p.dark, pressed) {
        (true, false) => Color32::from_rgb(0x2D, 0x2D, 0x2D),
        (true, true) => Color32::from_rgb(0x29, 0x29, 0x29),
        (false, false) => Color32::from_rgb(0xE3, 0xE3, 0xE7),
        (false, true) => Color32::from_rgb(0xD4, 0xD4, 0xD8),
    }
}

/// 落在窗口**底色**上的进度条轨道色。
///
/// egui 的进度条轨道用的是 `extreme_bg_color`（输入框底色），那一档是相对卡片定的；
/// 底栏直接落在窗口底色上，两者几乎同色，轨道整个看不见，0% 时只剩左端一小团
/// 填充色，像是卡在了某个进度上。
pub fn track(v: &egui::Visuals) -> Color32 {
    if v.dark_mode {
        Color32::from_rgb(0x33, 0x33, 0x33)
    } else {
        Color32::from_rgb(0xE2, 0xE2, 0xE6)
    }
}

/// 主操作按钮：实心反色（深色主题白底黑字、浅色主题黑底白字）。
/// 一屏只该有一个——它回答「下一步点哪个」。
pub fn primary(v: &egui::Visuals, text: &str) -> egui::Button<'static> {
    let p = palette(v.dark_mode);
    egui::Button::new(egui::RichText::new(text.to_owned()).color(p.bg).strong())
        .fill(p.text_strong)
        .stroke(egui::Stroke::new(1.0_f32, p.text_strong))
}

/// 危险操作按钮：实心红底白字（终止这类会打断工作的操作）。
pub fn destructive(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.to_owned())
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(STOP_COLOR)
    .stroke(egui::Stroke::new(1.0_f32, STOP_COLOR))
}

/// 拖入悬停时的提示：整窗压暗，正中一句话说明松手会发生什么。
pub fn drop_hint(ctx: &egui::Context, text: &str) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("drop_hint"),
    ));
    let r = ctx.screen_rect();
    painter.rect_filled(r, 0.0, Color32::from_black_alpha(160));
    painter.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(20.0),
        Color32::WHITE,
    );
}

/// 卡片底色。给外壳（侧栏、设置页）用。
pub fn surface(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).surface
}

/// 分隔线 / 卡片边框色。
pub fn border(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).border
}

/// 最亮一档的字色（标题、选中项）。
pub fn text_strong(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).text_strong
}

/// 选中底色：强调色调淡。
/// 按钮 / 小胶囊的底色（开了云母时是半透明的层）。
pub fn ctrl_fill(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).ctrl
}

pub fn sel_bg(v: &egui::Visuals) -> Color32 {
    palette(v.dark_mode).sel_bg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_font_candidates_are_absolute_paths() {
        for p in cjk_font_candidates().iter().chain(cjk_bold_candidates()) {
            assert!(
                std::path::Path::new(p).is_absolute(),
                "{p} 不是绝对路径，换台机器工作目录一变就找不到"
            );
        }
    }

    /// 半个行距才是控件里"向下偏多少"的补偿量。macOS 冬青黑体的行距约为
    /// 0.5 em，对应向下 0.25 em；没有行距的字体（微软雅黑）必须保持不动。
    #[test]
    fn test_half_leading_is_half_the_font_line_gap() {
        assert_eq!(half_leading_factor(500.0, 1000.0), 0.25);
        assert_eq!(half_leading_factor(0.0, 2048.0), 0.0);
        assert_eq!(half_leading_factor(-10.0, 1000.0), 0.0);
        assert_eq!(half_leading_factor(500.0, 0.0), 0.0);
        assert_eq!(half_leading_factor(f32::NAN, 1000.0), 0.0);
    }

    /// 当前机器若存在候选字体，补偿量必须真的能读出来且不越界。没有这些字体的
    /// 精简 Linux CI 容器也不许因此变红。
    #[test]
    fn test_interface_font_metrics_are_read_when_a_candidate_exists() {
        for path in cjk_font_candidates().iter().chain(cjk_bold_candidates()) {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let offset = half_leading_offset(&bytes, 0);
            assert!(
                (0.0..=0.5).contains(&offset),
                "{path} 的行距补偿 {offset} 不合理"
            );
        }
    }

    /// 控件高度是统一视觉的唯一依据，不该是个随手写的数。
    #[test]
    fn test_control_height_is_usable() {
        assert!((22.0..=34.0).contains(&CONTROL_H), "CONTROL_H={CONTROL_H}");
    }

    /// 卡片在两套主题下都必须能从窗口底色上分出来，而且带一道看得见的边框。
    ///
    /// 早先的设计是「卡片 = 面板上叠一层黑」，这条测试当时锁的是叠黑。换成与
    /// SubView 同一套外观后，卡片是不透明的一档、靠底色落差加边框与窗口底色分开，
    /// 这里守的是新设计的同一个意图：卡片看得出是一块。
    #[test]
    fn test_cards_stand_out_from_the_window_background() {
        for p in [&DARK, &LIGHT] {
            let name = if p.dark { "深色" } else { "浅色" };
            let bg_gap = (luma(p.surface) - luma(p.bg)).abs();
            assert!(bg_gap >= 8.0, "{name}：卡片与窗口底色只差 {bg_gap:.1}");
            let edge_gap = (luma(p.border) - luma(p.surface)).abs();
            assert!(
                edge_gap >= 8.0,
                "{name}：卡片边框与卡片只差 {edge_gap:.1}，看不出边"
            );
        }
    }

    /// 参数区现在是自适应流式排列：窗口窄了按项换行。这意味着换行布局成立的
    /// 前提是**最宽的一组**（标签 + 间距 + 控件）在最窄的窗口里也单独摆得开，
    /// 否则它自己一项就要溢出。窗口下限或控件宽度一动，这里会红。
    #[test]
    fn test_the_widest_field_group_fits_the_narrowest_window() {
        // 见 main.rs 的 PAGE_SIZE：页面（窗口减去侧栏）下限
        const WINDOW_W: f32 = crate::PAGE_SIZE[0];
        // 面板两侧各留一道卡片缝（`GAP`），卡片左右内边距各 12（见 `card`）
        const PANEL_MARGIN: f32 = PAGE_MARGIN as f32 + PAGE_LEFT as f32;
        const CARD_MARGIN: f32 = 12.0 * 2.0;
        const LABEL: f32 = 64.0; // 最长标签 `PNG 格式` / 四个汉字
        const LABEL_GAP: f32 = 8.0;
        // 「蓝光流」最长选项的实测外宽，比 FIELD_W 宽出一截，是最宽的一组
        const PGS_COMBO_W: f32 = 212.0;

        let usable = WINDOW_W - PANEL_MARGIN - CARD_MARGIN;
        assert!(
            LABEL + LABEL_GAP + PGS_COMBO_W <= usable,
            "一行只有 {usable:.0}，装不下最宽的一组：标签 {LABEL} + 间距 {LABEL_GAP} + 控件 {PGS_COMBO_W}"
        );
        assert!(
            LABEL + LABEL_GAP + FIELD_W <= usable,
            "一行只有 {usable:.0}，装不下普通组：标签 {LABEL} + 间距 {LABEL_GAP} + 控件 {FIELD_W}"
        );
    }

    /// 控件圆角要比卡片小：模块是背景，圆角一大就显得发胀。
    #[test]
    fn test_widget_corners_are_tighter_than_cards() {
        const { assert!(WIDGET_RADIUS < CARD_RADIUS) };
    }

    /// 控件必须和它脚下的卡片分得开，两套主题都要。
    ///
    /// 这条盯的是一个真出过的问题：控件底色跟着面板底色调，而控件画在比面板更暗
    /// 的卡片上，结果按钮和下拉整个糊进背景里。
    ///
    /// 现在的外观是 Web 控制台那一路：浅色主题下按钮与卡片同为白底，靠一圈边框
    /// 分开。所以判据是**底色或边框，至少一个**和卡片拉得开——两个都贴着卡片，
    /// 才是真的糊在一起。
    #[test]
    fn test_widgets_stand_out_from_the_card_they_sit_on() {
        let ctx = egui::Context::default();
        install(&ctx);
        for preference in [egui::ThemePreference::Dark, egui::ThemePreference::Light] {
            let dark = preference == egui::ThemePreference::Dark;
            apply(&ctx, preference);
            let (idle, stroke) = ctx.style().visuals.clone().pipe(|v| {
                (
                    v.widgets.inactive.weak_bg_fill,
                    v.widgets.inactive.bg_stroke.color,
                )
            });
            let card = palette(dark).surface;
            let fill_gap = (luma(idle) - luma(card)).abs();
            let edge_gap = (luma(stroke) - luma(card)).abs();
            assert!(
                fill_gap.max(edge_gap) >= 20.0,
                "{}：控件底色 {idle:?} 与卡片 {card:?} 差 {fill_gap:.1}、边框差 {edge_gap:.1}，会糊在一起",
                if dark { "深色" } else { "浅色" }
            );
            assert!(stroke.a() > 0, "控件要有描边才看得出能按");
        }
    }

    fn luma(c: Color32) -> f32 {
        0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32
    }

    /// 只为让上面那条测试读起来顺一点。
    trait Pipe: Sized {
        fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
    }
    impl<T> Pipe for T {}
}
