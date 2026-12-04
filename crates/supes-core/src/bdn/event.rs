// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN 事件数据结构。

use crate::image::composite::composite_px;
use crate::pgs::timecode::Timecode;
use anyhow::{Context, Result};
use image::{ImageBuffer, Rgba, RgbaImage};
use std::path::{Path, PathBuf};

/// BDN 视频格式（宽×高）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BdnFormat {
    pub width: u32,
    pub height: u32,
}

impl BdnFormat {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// 从 BDNXML 的 VideoFormat 字符串解析。
    /// 支持两种格式：
    /// - "1080p" / "1080i" / "720p" / "576p" / "480p" 等高度+扫描方式
    /// - "1920x1080" 等显式宽高
    pub fn from_video_format(s: &str) -> Result<Self> {
        // 大小写与首尾空白都不影响含义（有的工具写 "1080P"、"1920X1080"）
        let lower = s.trim().to_ascii_lowercase();
        let s = lower.as_str();
        // 尝试 "WIDTHxHEIGHT" 格式
        if let Some((w, h)) = s.split_once('x').and_then(|(w, h)| {
            let w: u32 = w.parse().ok()?;
            let h: u32 = h.parse().ok()?;
            Some((w, h))
        }) {
            return Ok(Self::new(w, h));
        }

        // 否则按高度+扫描方式解析（默认 16:9 宽高比，480/576 为 4:3）
        let last_char = s.chars().last();
        let digits = if matches!(last_char, Some('p') | Some('i')) {
            &s[..s.len() - 1]
        } else {
            s
        };
        let height: u32 = digits
            .parse()
            .with_context(|| format!("无法识别的 VideoFormat \"{s}\""))?;
        let width = match height {
            1080 | 720 => height * 16 / 9,
            576 | 480 => 720, // SD 标准宽度（非方形像素）
            2160 => 3840,
            _ => height * 16 / 9, // 默认 16:9
        };
        Ok(Self::new(width, height))
    }
}

/// 单个 <Graphic> 元素的规格。
#[derive(Debug, Clone)]
pub struct GraphicSpec {
    /// PNG 文件路径（相对于 BDNXML 所在目录）。
    pub png_path: PathBuf,
    /// 图像在屏幕中的水平位置（左上角 X）。
    pub x: u32,
    /// 图像在屏幕中的垂直位置（左上角 Y）。
    pub y: u32,
    /// 图像宽度。
    pub width: u32,
    /// 图像高度。
    pub height: u32,
    /// 该 `<Graphic>` 上声明的 `<Effect>` 列表（原始声明，展开前）。
    ///
    /// 展开后的事件里这个字段仍保留原样——它记录"这张图曾经要做什么"，
    /// 而实际的逐帧参数在 [`Self::fx`] 里。
    pub effects: Vec<crate::bdn::effect::Effect>,
    /// 特效展开后的**本帧**参数（`None` = 无特效，按原样绘制）。
    pub fx: Option<FxFrame>,
    /// `<Graphic PaletteID="N">` 引用的 BDN 调色板。
    ///
    /// 给了它，PNG 的像素索引就按这张表解释（而不是 PNG 自带的调色板）——
    /// 有些工作流把真彩写进 BDN，PNG 里只放一张占位调色板。
    pub palette: Option<crate::bdn::palette::SharedPalette>,
}

/// 颜色效果的两种表达。
#[derive(Debug, Clone)]
pub enum ColorFx {
    /// 乘性系数（`<Factor>` 形式）：直接作用于 RGB。
    Factor(ColorFactor),
    /// `<Color><Palette PaletteID="N"/></Color>`：按像素索引把颜色从源调色板
    /// 插值到目标调色板的同号条目。`progress` 是本帧在该效果中的进度 0..1。
    Palette {
        target: crate::bdn::palette::SharedPalette,
        progress: f32,
    },
}

/// 特效在某一帧上的具体参数。
///
/// 解析阶段只产出"效果声明"，编码前由 [`crate::bdn::effect::expand_events`]
/// 把它折算成逐帧的这份结构——PGS 的每一帧只认最终像素，不认动画。
#[derive(Debug, Clone)]
pub struct FxFrame {
    /// alpha 缩放（0.0 = 全透明，1.0 = 原样）。fade 效果产出。
    pub alpha: f32,
    /// 可见矩形（屏幕坐标）。crop 效果产出；`None` = 整个对象可见。
    pub clip: Option<ClipRect>,
    /// 颜色变化。color 效果产出；`None` = 不改色。
    pub color: Option<ColorFx>,
}

impl Default for FxFrame {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            clip: None,
            color: None,
        }
    }
}

impl FxFrame {
    /// 是否等于"什么都不做"——是则绘制时走快路径。
    pub fn is_identity(&self) -> bool {
        self.alpha >= 1.0 && self.clip.is_none() && self.color.is_none()
    }
}

/// 裁剪矩形（**屏幕坐标**，不是对象坐标）。
///
/// 之所以存屏幕坐标：`position` 效果会让对象在屏幕上移动，裁剪要跟着它走；
/// 折算一次比在绘制时再算一遍位置更不容易错。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 颜色系数（BDN `<Effect Type="color"><Factor …/></Effect>`）。
///
/// 四个系数是**乘性**的：1.0 = 不变，0.0 = 该通道归零。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorFactor {
    pub y_r: f32,
    pub cb_g: f32,
    pub cr_b: f32,
    pub t_a: f32,
    /// 源数据是否按 YCrCb 给出（否则按 R/G/B 通道顺序理解）。
    pub ycbcr: bool,
}

/// 一个 BDN 事件：在 [tc_in, tc_out) 时间段内显示一张（或多张合并的）PNG。
#[derive(Debug, Clone)]
pub struct BdnEvent {
    /// 事件起始时码（含帧率信息）。
    pub tc_in: Timecode,
    /// 事件结束时码。
    pub tc_out: Timecode,
    /// 该事件的所有 <Graphic> 规格（可能为多个，需合成）。
    pub graphics: Vec<GraphicSpec>,
    /// 包围盒在屏幕中的水平位置（左上角 X）。
    pub x: u32,
    /// 包围盒在屏幕中的垂直位置（左上角 Y）。
    pub y: u32,
    /// 包围盒总宽度。
    pub width: u32,
    /// 包围盒总高度。
    pub height: u32,
    /// 是否为强制显示（forced）。
    pub forced: bool,
}

impl BdnEvent {
    /// 加载并合成所有 Graphic 为单张 RGBA 图像。
    ///
    /// 多图策略：按包围盒创建透明画布，将各 PNG 按其 (x, y) 偏移绘制到画布上。
    /// 返回的图像尺寸等于事件的包围盒尺寸 (width × height)。
    ///
    /// `ignore_alpha` 为 true 时**不施加逐帧 alpha**（保留 PNG 自带的 alpha）。
    /// 用于位移+淡入的链首：位图必须按"满 alpha"量化，之后每帧用调色板缩放
    /// alpha；否则从接近全透明的锚点往上放大时，量化误差会被一起放大。
    ///
    /// 带特效的帧（[`GraphicSpec::fx`] 非空）在这里把逐帧参数落到像素上：
    /// 裁剪先作用于每张图（[`ClipRect`] 是屏幕坐标，绘制时按图的位置换算），
    /// 颜色与 alpha 再作用于**各自的图**——重叠事件合并后一屏里可能一条在淡入、
    /// 另一条是静态字幕，按整张画布乘 alpha 会把静态那条也一起淡掉。
    pub fn load_composited_image(
        &self,
        base_dir: &Path,
        ignore_alpha: bool,
        matrix: crate::image::palette::ColorMatrix,
    ) -> Result<RgbaImage> {
        if self.graphics.is_empty() {
            anyhow::bail!("事件缺少 <Graphic> 元素");
        }

        // 快路径：单图、无特效、也不涉及 BDN 调色板（绝大多数事件走这里）
        if self.graphics.len() == 1
            && self.graphics[0].palette.is_none()
            && self.graphics[0].fx.as_ref().is_none_or(|f| f.is_identity())
        {
            let full_path = base_dir.join(&self.graphics[0].png_path);
            return Ok(open_png(&full_path)?.to_rgba8());
        }

        // 多图情况：创建透明画布，依次绘制
        log::debug!(
            "合成 {} 张 PNG 为单张图像（包围盒 {}x{}）",
            self.graphics.len(),
            self.width,
            self.height
        );

        let mut canvas: RgbaImage =
            ImageBuffer::from_pixel(self.width, self.height, Rgba([0, 0, 0, 0]));

        for g in &self.graphics {
            let mut rgba = load_graphic_rgba(g, base_dir, matrix)?;
            let fx = g.fx.clone().unwrap_or_default();
            let clip = fx.clip;

            // 颜色与 alpha 必须**作用在这一张图上**，不能在所有图合成完之后
            // 对整张画布做一次：重叠事件合并后，同一屏里可能一条在淡入、
            // 另一条是静态字幕，按整张画布乘 alpha 会把静态那条也一起淡掉。
            // 直通 alpha 的 src-over 下，先乘 alpha 再合成与"先合成再乘"不等价，
            // 但前者才是 BDN 的语义（每个 <Graphic> 带自己的效果）。
            //
            // 调色板形式（`<Color><Palette>`）已经在 `load_graphic_rgba` 里
            // 按像素索引插值完，这里只剩系数形式。
            if let Some(ColorFx::Factor(cf)) = &fx.color {
                apply_color(&mut rgba, *cf);
            }
            // 位移+淡入的链首按"满 alpha"量化，逐帧 alpha 交给调色板表达。
            let a = if ignore_alpha { 1.0 } else { fx.alpha };
            if a < 1.0 {
                apply_alpha(&mut rgba, a);
            }

            // 计算 Graphic 在画布中的偏移（相对于包围盒左上角）
            let offset_x = g.x.saturating_sub(self.x);
            let offset_y = g.y.saturating_sub(self.y);

            for y in 0..rgba.height() {
                let sy = g.y as i32 + y as i32;
                // 裁剪按屏幕坐标判定：位置效果会让图移动，裁剪必须跟着走
                if let Some(c) = clip
                    && (sy < c.y || sy >= c.y.saturating_add(c.h))
                {
                    continue;
                }
                for x in 0..rgba.width() {
                    let sx = g.x as i32 + x as i32;
                    if let Some(c) = clip
                        && (sx < c.x || sx >= c.x.saturating_add(c.w))
                    {
                        continue;
                    }
                    let dst_x = offset_x + x;
                    let dst_y = offset_y + y;
                    if dst_x < canvas.width() && dst_y < canvas.height() {
                        let src_pixel = *rgba.get_pixel(x, y);
                        let dst_pixel = canvas.get_pixel_mut(dst_x, dst_y);
                        // 简单 Alpha 混合：src over dst
                        *dst_pixel = Rgba(composite_px(dst_pixel.0, src_pixel.0));
                    }
                }
            }
        }

        Ok(canvas)
    }

    /// 判断两个事件的内容是否相同（PNG + 位置 + forced）。
    /// 用于重复事件去重：内容相同的事件可合并为一个长事件。
    ///
    /// 几何一致而**文件名不同**时，回退到比对 PNG 的字节。BDNXML 常常逐帧导出
    /// 独立文件，名字各不相同、内容却一模一样（滚动字幕里静止的那几帧尤其多），
    /// 只比路径会把这些全都漏掉，解码器于是每帧重解同一张位图，白吃解码预算。
    /// 字节比对不需要解码 PNG，只在几何完全一致时才触发，代价可忽略；读不到
    /// 文件就当作不同（去重是优化，不是正确性依赖，宁可不合并）。
    ///
    /// `base_dir` 是 BDNXML 所在目录：`png_path` 是**相对它**的路径。早先直接
    /// 若 `self` 与 `other` 是**同一份内容、只是整体平移**，返回该偏移 `(dx, dy)`。
    ///
    /// 判据比 [`Self::is_same_content`] 宽一格：位置可以不同（整体平移一致的量），
    /// 但尺寸、图形数量、每张图的字节、以及**逐帧特效参数**必须完全相同。
    ///
    /// 为什么要求特效参数是"什么都不做"：本函数服务的是「不重发 ODS、只改合成
    /// 对象的位置」这条路径（见 `core::epoch_encoder`）。淡入淡出、裁剪、变色
    /// 都会改变像素或可见范围，那样的帧不能靠移动合成对象复现，必须重新编码位图；
    /// 把它们放进来会直接产出错误画面。
    ///
    /// 返回 `None` 表示"不是纯平移"，调用方应走常规的整帧重编码路径。
    pub fn translation_from(&self, other: &BdnEvent, base_dir: &Path) -> Option<(i32, i32)> {
        if self.graphics.is_empty() || self.graphics.len() != other.graphics.len() {
            return None;
        }
        if self.forced != other.forced {
            return None;
        }
        // 包围盒尺寸必须一致：同一内容整体移动，尺寸不变。
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let dx = self.x as i32 - other.x as i32;
        let dy = self.y as i32 - other.y as i32;
        if dx == 0 && dy == 0 {
            // 完全没动：那是重复事件，交给 `optim::remove_dupes`，不走这条路径。
            return None;
        }
        for (a, b) in self.graphics.iter().zip(other.graphics.iter()) {
            if a.width != b.width || a.height != b.height {
                return None;
            }
            // 每张图的位移必须与整体位移一致，否则是"内容在变大/变形"，不是平移。
            if a.x as i32 - b.x as i32 != dx || a.y as i32 - b.y as i32 != dy {
                return None;
            }
            if !a.fx.as_ref().is_none_or(|f| f.is_identity())
                || !b.fx.as_ref().is_none_or(|f| f.is_identity())
            {
                return None;
            }
            if !(a.png_path == b.png_path || same_file_bytes(base_dir, a, b)) {
                return None;
            }
        }
        Some((dx, dy))
    }

    /// 该事件所有 `<Graphic>` 的逐帧 alpha 是否一致；一致时返回该值。
    ///
    /// 位移+淡入的复用要求"整块一起变透明"，多个 Graphic 各自不同 alpha 时没法
    /// 用一张调色板表达，直接返回 `None` 让它走常规路径。
    pub fn shared_alpha(&self) -> Option<f32> {
        let mut it = self
            .graphics
            .iter()
            .map(|g| g.fx.as_ref().map_or(1.0, |f| f.alpha));
        let first = it.next()?;
        if it.all(|a| a.to_bits() == first.to_bits()) {
            Some(first)
        } else {
            None
        }
    }

    /// 同 [`Self::translation_from`]，但**允许逐帧 alpha 不同**（位移 + 淡入/淡出）。
    ///
    /// 返回 `(位移, alpha 比例 α_self / α_other)`。调用方据此把驻留对象那张位图
    /// 的调色板整体乘上比例——PGS 里 alpha 只存在于调色板，位图索引不需要动。
    ///
    /// 颜色效果（`color`）不在此列：它改的是 RGB，不是等比缩放能表达的。
    /// 裁剪矩形要求两边相同（不同就走 crop 那条路径）。
    pub fn translation_with_alpha(
        &self,
        other: &BdnEvent,
        base_dir: &Path,
    ) -> Option<((i32, i32), f32)> {
        if self.graphics.is_empty() || self.graphics.len() != other.graphics.len() {
            return None;
        }
        if self.forced != other.forced {
            return None;
        }
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let dx = self.x as i32 - other.x as i32;
        let dy = self.y as i32 - other.y as i32;
        if dx == 0 && dy == 0 {
            return None;
        }
        let a_other = other.shared_alpha()?;
        let a_self = self.shared_alpha()?;
        if a_other <= 0.0 || a_self <= 0.0 {
            return None;
        }
        for (a, b) in self.graphics.iter().zip(other.graphics.iter()) {
            if a.width != b.width || a.height != b.height {
                return None;
            }
            if a.x as i32 - b.x as i32 != dx || a.y as i32 - b.y as i32 != dy {
                return None;
            }
            if !(a.png_path == b.png_path || same_file_bytes(base_dir, a, b)) {
                return None;
            }
            let (fa, fb) = (
                a.fx.clone().unwrap_or(FxFrame {
                    alpha: 1.0,
                    clip: None,
                    color: None,
                }),
                b.fx.clone().unwrap_or(FxFrame {
                    alpha: 1.0,
                    clip: None,
                    color: None,
                }),
            );
            // 颜色效果改 RGB，等比 alpha 表达不了
            if fa.color.is_some() || fb.color.is_some() {
                return None;
            }
            if fa.clip != fb.clip {
                return None;
            }
        }
        Some(((dx, dy), a_self / a_other))
    }

    ///
    /// `other` 必须是"未裁剪"的那一帧（crop 效果的起点）：它的可见范围要覆盖
    /// 整张图，否则它编出来的 ODS 本身就已经被裁掉一块，后续帧再裁只会更小。
    ///
    /// 返回 `Some(rect)` 时调用方可以只改 PCS 里的 `object_cropping_*`，
    /// 不必重发 ODS——这正是 Scenarist 对 crop 效果的编码方式。
    pub fn crop_from(&self, other: &BdnEvent, base_dir: &Path) -> Option<ClipRect> {
        if self.graphics.len() != 1 || other.graphics.len() != 1 || self.forced != other.forced {
            return None;
        }
        let (a, b) = (&self.graphics[0], &other.graphics[0]);
        if a.x != b.x || a.y != b.y || a.width != b.width || a.height != b.height {
            return None;
        }
        if !(a.png_path == b.png_path || same_file_bytes(base_dir, a, b)) {
            return None;
        }
        let (fa, fb) = (a.fx.clone()?, b.fx.clone()?);
        if fa.alpha.to_bits() != fb.alpha.to_bits()
            || !color_same(fa.color.as_ref(), fb.color.as_ref())
        {
            return None;
        }
        // 基准帧的可见范围必须覆盖整张图（见上面的说明）。
        if let Some(cb) = fb.clip
            && !(cb.x <= b.x as i32
                && cb.y <= b.y as i32
                && cb.x + cb.w >= (b.x + b.width) as i32
                && cb.y + cb.h >= (b.y + b.height) as i32)
        {
            return None;
        }
        let ca = fa.clip?;
        if Some(ca) == fb.clip {
            return None;
        }
        Some(ca)
    }

    /// 判断两个事件的内容是否相同（PNG + 位置 + forced）。
    /// 用于重复事件去重：内容相同的事件可合并为一个长事件。
    ///
    /// 几何一致而**文件名不同**时，回退到比对 PNG 的字节。BDNXML 常常逐帧导出
    /// 独立文件，名字各不相同、内容却一模一样（滚动字幕里静止的那几帧尤其多），
    /// 只比路径会把这些全都漏掉，解码器于是每帧重解同一张位图，白吃解码预算。
    /// 字节比对不需要解码 PNG，只在几何完全一致时才触发，代价可忽略；读不到
    /// 文件就当作不同（去重是优化，不是正确性依赖，宁可不合并）。
    ///
    /// `base_dir` 是 BDNXML 所在目录：`png_path` 是**相对它**的路径。早先直接
    /// `fs::read(png_path)`，相对的是进程的工作目录——只要不是在 XML 目录里启动
    /// （GUI 调用时从来不是），两边都读不到、一律判"不同"，这条去重实际上从未
    /// 生效过。单测用的是绝对路径，所以一直没露出来。
    pub fn is_same_content(&self, other: &BdnEvent, base_dir: &Path) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.width == other.width
            && self.height == other.height
            && self.forced == other.forced
            && self.graphics.len() == other.graphics.len()
            && self
                .graphics
                .iter()
                .zip(other.graphics.iter())
                .all(|(a, b)| {
                    a.x == b.x
                        && a.y == b.y
                        && a.width == b.width
                        && a.height == b.height
                        // 特效逐帧参数必须一并比较：淡入的 12 帧 PNG 与几何完全相同，
                        // 只有 alpha 在变。漏比这一项，整段动画会被合并成一条静止事件，
                        // 字幕就直接"跳"出来了——这正是特效保留不住的最隐蔽的一种坏法。
                        && fx_same(a.fx.as_ref(), b.fx.as_ref())
                        && (a.png_path == b.png_path || same_file_bytes(base_dir, a, b))
                })
    }
}

/// 打开一张 PNG，出错时把**哪一张**写进错误里——缺图、坏图时用户要找的就是它。
fn open_png(path: &Path) -> Result<image::DynamicImage> {
    image::open(path).with_context(|| format!("无法读取图像 {}", path.display()))
}

/// 渲染一张 Graphic：涉及 BDN 调色板时按像素索引取色，否则走普通解码。
///
/// 两种情况需要索引：
/// 1. `<Graphic PaletteID="N">`——颜色由 BDN 调色板决定，PNG 自带的调色板只是占位；
/// 2. `<Color><Palette PaletteID="N"/>`——按索引把颜色从源调色板插值到目标调色板。
fn load_graphic_rgba(
    g: &GraphicSpec,
    base_dir: &Path,
    matrix: crate::image::palette::ColorMatrix,
) -> Result<RgbaImage> {
    let path = base_dir.join(&g.png_path);
    let target = match g.fx.as_ref().and_then(|f| f.color.as_ref()) {
        Some(ColorFx::Palette { target, progress }) => Some((target.clone(), *progress)),
        _ => None,
    };
    if g.palette.is_none() && target.is_none() {
        return Ok(open_png(&path)?.to_rgba8());
    }
    let Some((idx, w, h, png_pal)) = crate::bdn::palette::decode_indexed(&path)? else {
        // 不是索引 PNG：没有索引就无法按调色板取色，明确告警后按自带颜色处理。
        // 同一张图每帧都会走到这里，告警只打一次（否则一部片能刷上千行）。
        warn_once(
            &path,
            &format!(
                "{} 不是索引 PNG，<Palette> / <Color><Palette> 无法生效，按 PNG 自带颜色处理",
                path.display()
            ),
        );
        return Ok(open_png(&path)?.to_rgba8());
    };
    let src = g
        .palette
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(png_pal));
    let mut img = RgbaImage::new(w as u32, h as u32);
    for (i, px) in img.pixels_mut().enumerate() {
        let mut c = src.rgba(idx[i], matrix);
        if let Some((t, p)) = &target {
            c = lerp_rgba(c, t.rgba(idx[i], matrix), *p);
        }
        px.0 = c;
    }
    Ok(img)
}

/// 同一路径的告警只打一次（逐帧调用点不能每次都刷屏）。
fn warn_once(path: &Path, msg: &str) {
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<std::collections::HashSet<std::path::PathBuf>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    if seen.lock().unwrap().insert(path.to_path_buf()) {
        log::warn!("{msg}");
    }
}

/// 两条 RGBA 之间按进度线性插值（含 alpha）。
fn lerp_rgba(a: [u8; 4], b: [u8; 4], p: f32) -> [u8; 4] {
    let p = p.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * p)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}

/// 两帧的特效参数是否等价。
///
/// 用 `to_bits` 精确比较而不是 epsilon：两帧的 alpha 若在浮点上"几乎相等"，
/// 说明它们是同一条插值公式算出来的同一点，本就该判等；用 epsilon 反而会让
/// 相邻但确有差别的两帧（长动画的末段）被误并。
fn fx_same(a: Option<&FxFrame>, b: Option<&FxFrame>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.alpha.to_bits() == y.alpha.to_bits()
                && clip_same(x.clip, y.clip)
                && color_same(x.color.as_ref(), y.color.as_ref())
        }
        _ => false,
    }
}

fn clip_same(a: Option<ClipRect>, b: Option<ClipRect>) -> bool {
    a == b
}

fn color_same(a: Option<&ColorFx>, b: Option<&ColorFx>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ColorFx::Factor(x)), Some(ColorFx::Factor(y))) => {
            x.y_r.to_bits() == y.y_r.to_bits()
                && x.cb_g.to_bits() == y.cb_g.to_bits()
                && x.cr_b.to_bits() == y.cr_b.to_bits()
                && x.t_a.to_bits() == y.t_a.to_bits()
                && x.ycbcr == y.ycbcr
        }
        (
            Some(ColorFx::Palette {
                target: t1,
                progress: p1,
            }),
            Some(ColorFx::Palette {
                target: t2,
                progress: p2,
            }),
        ) => std::sync::Arc::ptr_eq(t1, t2) && p1.to_bits() == p2.to_bits(),
        _ => false,
    }
}

/// alpha 按**非预乘**方式整体缩放：只动 A 通道，RGB 保持原值。
///
/// 不预乘是有意的——下游量化器按 A 通道判定透明像素并丢弃其 RGB，
/// 预乘反而会让半透明像素的颜色被提前压暗，量化时选错调色板条目。
fn apply_alpha(img: &mut RgbaImage, alpha: f32) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    for px in img.pixels_mut() {
        let na = (px.0[3] as u32 * a + 127) / 255;
        px.0[3] = na as u8;
        // 全透明像素的 RGB 归零：留着会被量化器当成有效颜色占槽位
        if na == 0 {
            px.0[0] = 0;
            px.0[1] = 0;
            px.0[2] = 0;
        }
    }
}

/// 颜色系数按通道相乘。
///
/// `ycbcr` 的系数在 BDN 里是 Y/Cb/Cr 三通道的乘性关系，这里统一在 RGB 空间
/// 施加（三个系数依次对 R/G/B）。不做 RGB→YCbCr→RGB 往返的理由：字幕最终要
/// 由本程序重新量化并转成 PGS 的 YCrCb，多一次往返只会引入舍入损失，而
/// `color` 效果在实盘素材里极罕见、且多为"整体压暗/提亮"这类通道无关的用法。
fn apply_color(img: &mut RgbaImage, cf: ColorFactor) {
    let scale = |v: u8, k: f32| -> u8 { (v as f32 * k).clamp(0.0, 255.0).round() as u8 };
    for px in img.pixels_mut() {
        px.0[0] = scale(px.0[0], cf.y_r);
        px.0[1] = scale(px.0[1], cf.cb_g);
        px.0[2] = scale(px.0[2], cf.cr_b);
        px.0[3] = scale(px.0[3], cf.t_a);
    }
}

/// 两张 PNG 的字节是否完全相同（路径相对 `base_dir` 解析）。
fn same_file_bytes(base_dir: &Path, a: &GraphicSpec, b: &GraphicSpec) -> bool {
    let (pa, pb) = (base_dir.join(&a.png_path), base_dir.join(&b.png_path));
    // 先比大小：绝大多数不同的图在这一步就分出来了，不必把两张都读进内存
    match (std::fs::metadata(&pa), std::fs::metadata(&pb)) {
        (Ok(ma), Ok(mb)) if ma.len() == mb.len() => {}
        _ => return false,
    }
    match (std::fs::read(&pa), std::fs::read(&pb)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
mod translation_tests {
    use super::*;
    use crate::pgs::timecode::Fps;

    fn ev(x: u32, y: u32, png: &str, fx: Option<FxFrame>) -> BdnEvent {
        BdnEvent {
            tc_in: Timecode::parse("00:00:01:00", Fps::from_bdn(24.0).unwrap()).unwrap(),
            tc_out: Timecode::parse("00:00:02:00", Fps::from_bdn(24.0).unwrap()).unwrap(),
            graphics: vec![GraphicSpec {
                png_path: PathBuf::from(png),
                x,
                y,
                width: 800,
                height: 120,
                effects: Vec::new(),
                fx,
                palette: None,
            }],
            x,
            y,
            width: 800,
            height: 120,
            forced: false,
        }
    }

    #[test]
    fn test_pure_translation_is_detected() {
        let a = ev(560, 900, "a.png", None);
        let b = ev(100, 900, "a.png", None);
        assert_eq!(b.translation_from(&a, Path::new(".")), Some((-460, 0)));
        // 同位置不算平移（那是重复事件，交给去重）
        assert_eq!(a.translation_from(&a, Path::new(".")), None);
    }

    #[test]
    fn test_different_image_is_not_a_translation() {
        let a = ev(560, 900, "a.png", None);
        let b = ev(100, 900, "b.png", None);
        assert_eq!(b.translation_from(&a, Path::new(".")), None);
    }

    #[test]
    fn test_effect_frame_is_not_a_translation() {
        let a = ev(560, 900, "a.png", None);
        let faded = FxFrame {
            alpha: 0.5,
            ..Default::default()
        };
        let b = ev(100, 900, "a.png", Some(faded));
        assert_eq!(
            b.translation_from(&a, Path::new(".")),
            None,
            "半透明帧不能靠移动合成对象复现"
        );
        // 两边都是 identity 的 fx 可以
        let c = ev(100, 900, "a.png", Some(FxFrame::default()));
        assert_eq!(c.translation_from(&a, Path::new(".")), Some((-460, 0)));
    }

    #[test]
    fn test_size_change_is_not_a_translation() {
        let a = ev(560, 900, "a.png", None);
        let mut b = ev(100, 900, "a.png", None);
        b.width = 801;
        assert_eq!(b.translation_from(&a, Path::new(".")), None);
    }
}
