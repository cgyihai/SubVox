// SPDX-License-Identifier: GPL-3.0-or-later
//! BDNXML 文档解析器。
//!
//! 用 quick-xml 流式解析，提取视频格式、帧率与事件列表。流式（而非 DOM）是
//! 必要的：一部电影的 BDNXML 有数千个事件，全量建树没有意义。
//!
//! ## 状态机
//!
//! `<Event>` 与 `<Graphic>` 的属性在 Start 事件到达时先暂存
//! （`current_event_attrs` / `current_graphic_attrs`），PNG 文件名在其后的
//! Text 事件里，要到 End 事件才凑齐一条记录——所以三者必须分开缓存，
//! 不能在 Start 时就构造 `BdnEvent`。
//!
//! ## 多 `<Graphic>` 事件
//!
//! 一个 `<Event>` 可以带多张图（分层字幕）。它们被合成为**一张**图：事件的
//! 位置与尺寸取所有图的并集包围盒，各图在加载时按各自偏移叠加上去
//! （见 `BdnEvent::load_composited_image`）。PGS 的一个合成对象只能引用一张
//! 位图，分层必须在进入编码器之前压平。
//!
//! ## 帧率与 DropFrame
//!
//! 帧率取自 `<Format FrameRate=...>`，只接受蓝光合法值；`DropFrame` 标志要
//! 一路传给时码解析——DF 时码跳过帧号，同一串 `HH:MM:SS:FF` 对应的真实帧数
//! 与 NDF 不同（见 `timecode::parse_with_df`）。

use crate::bdn::effect::{Anchor, CropRect, Effect, EffectKind};
use crate::bdn::event::{BdnEvent, BdnFormat, ColorFactor, GraphicSpec};
use crate::pgs::timecode::{Fps, Timecode};
use anyhow::{Context, Result, bail};
use quick_xml::Reader;
use quick_xml::events::Event;
use quick_xml::events::attributes::Attribute;
use std::collections::HashMap;
use std::path::PathBuf;

/// 解析后的 BDNXML 文档。
pub struct BdnDocument {
    /// 视频格式（宽×高）。
    pub format: BdnFormat,
    /// 视频帧率。
    pub fps: Fps,
    /// 是否为 DropFrame 时码（仅 NTSC 相关）。
    #[allow(dead_code)]
    /// 事件列表（按时间升序）。
    pub events: Vec<BdnEvent>,
    /// BDNXML 文件所在目录（用于解析 PNG 相对路径）。
    pub base_dir: PathBuf,
    /// `<Format colorSpace="BT.xxx">` 里声明的色彩矩阵。
    ///
    /// 非标准 BDN 属性——bdnify 与 Scenarist Designer XML 都这么写；
    /// `None` 表示文件没标注，交给按高度/HDR 的自动推断。
    pub color_space: Option<crate::image::ColorMatrix>,
}

impl BdnDocument {
    /// 从文件路径解析 BDNXML。
    pub fn parse(path: &std::path::Path) -> Result<Self> {
        // 上下文里不再带路径：调用方（main）已经在最外层写了一次
        let raw = std::fs::read(path).context("无法读取文件")?;
        let content = decode_xml(&raw).context("无法识别文件编码")?;
        let base_dir = path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        Self::parse_content(&content, base_dir)
    }

    fn parse_content(content: &str, base_dir: PathBuf) -> Result<Self> {
        let mut reader = Reader::from_str(content);
        reader.config_mut().trim_text(true);

        let mut format: Option<BdnFormat> = None;
        let mut fps: Option<Fps> = None;
        let mut drop_frame = false;
        let mut color_space: Option<crate::image::ColorMatrix> = None;
        let mut events: Vec<BdnEvent> = Vec::new();

        // 当前事件的累积状态
        let mut current_event_attrs: Option<EventAttrs> = None;
        let mut current_graphics: Vec<GraphicSpec> = Vec::new();
        let mut in_graphic = false;
        let mut graphic_text = String::new();
        let mut current_graphic_attrs: Option<GraphicAttrs> = None;

        // 特效状态：全局 <Effects> 表 + 当前事件挂的效果
        let mut global_effects: HashMap<String, Effect> = HashMap::new();
        let mut in_effects_node = false;
        // <Palettes>：调色板定义（可选；图形字幕少见，但颜色效果可能引用）
        let mut palettes: HashMap<u32, crate::bdn::palette::SharedPalette> = HashMap::new();
        let mut pal_builder: Option<(u32, crate::bdn::palette::Palette)> = None;
        // 当前 `<Event>` 上的效果：BDN 的 `<Effect>` 是 **`<Event>` 的子元素**，
        // 作用于该事件里的**每一个** `<Graphic>`（对应 Scenarist
        // `BdnReadDom.readInlineEffect` 里的 `for i < eve.NumberOfObjects`）。
        // 极少数文件把它写进 `<Graphic>` 里，那条路也一并收下。
        let mut event_effects: Vec<Effect> = Vec::new();
        let mut current_effects: Vec<Effect> = Vec::new();
        let mut effect_builder: Option<EffectBuilder> = None;
        // 出现过的 <Effect> 总数，用来判断"有特效但一个都没生效"这类异常
        let mut effect_seen = 0usize;

        let mut buf = Vec::new();

        loop {
            let evt = reader.read_event_into(&mut buf);
            // 自闭合标签与普通起始标签走同一套属性处理，但 `<Effect EffectID="x"/>`
            // 这种"纯引用"只可能是自闭合的，需要区分
            let is_empty_tag = matches!(&evt, Ok(Event::Empty(_)));
            match evt {
                Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                    match e.name().as_ref() {
                        b"Format" => {
                            // <Format VideoFormat="1080p" FrameRate="23.976" DropFrame="False"/>
                            let mut vf = None;
                            let mut fr = None;
                            let mut df = false;
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    b"VideoFormat" => vf = Some(attr.value.clone()),
                                    b"FrameRate" => fr = Some(attr.value.clone()),
                                    b"DropFrame" => {
                                        df = attr.value.eq_ignore_ascii_case(b"true");
                                    }
                                    b"colorSpace" => {
                                        color_space = crate::image::ColorMatrix::parse(
                                            &String::from_utf8_lossy(&attr.value),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                            let vf_str = vf
                                .and_then(|v| String::from_utf8(v.to_vec()).ok())
                                .context("缺少 VideoFormat")?;
                            format = Some(BdnFormat::from_video_format(&vf_str)?);
                            let fr_str = fr
                                .and_then(|v| String::from_utf8(v.to_vec()).ok())
                                .context("缺少 FrameRate")?;
                            let fr_val: f64 = fr_str
                                .trim()
                                .parse()
                                .with_context(|| format!("无法识别的 FrameRate \"{fr_str}\""))?;
                            fps = Some(Fps::from_bdn(fr_val)?);
                            drop_frame = df;
                        }
                        b"Event" => {
                            // 开始新事件
                            let mut attrs = EventAttrs::default();
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    b"InTC" => {
                                        attrs.in_tc =
                                            Some(String::from_utf8_lossy(&attr.value).to_string())
                                    }
                                    b"OutTC" => {
                                        attrs.out_tc =
                                            Some(String::from_utf8_lossy(&attr.value).to_string())
                                    }
                                    b"Forced" => {
                                        attrs.forced = attr.value.eq_ignore_ascii_case(b"true")
                                    }
                                    _ => {}
                                }
                            }
                            current_event_attrs = Some(attrs);
                            current_graphics.clear();
                            event_effects.clear();
                        }
                        b"Palettes" => {}
                        b"Palette" => {
                            // 两个出处：<Palettes> 下的定义，和 <Color> 下的引用。
                            if let Some(b) = effect_builder.as_mut() {
                                if b.color_pending {
                                    for attr in e.attributes().flatten() {
                                        if attr.key.as_ref() == b"PaletteID" {
                                            b.color_palette =
                                                Some(parse_attr_u32(&attr).context("PaletteID")?);
                                        }
                                    }
                                }
                            } else if !is_empty_tag {
                                let mut id = None;
                                let mut mode = None;
                                for attr in e.attributes().flatten() {
                                    match attr.key.as_ref() {
                                        b"PaletteID" => {
                                            id = Some(parse_attr_u32(&attr).context("PaletteID")?)
                                        }
                                        b"ColorMode" => {
                                            let v = String::from_utf8_lossy(&attr.value);
                                            mode = Some(
                                                crate::bdn::palette::ColorMode::parse(&v)
                                                    .with_context(|| {
                                                        format!("无法识别的 ColorMode \"{v}\"")
                                                    })?,
                                            );
                                        }
                                        _ => {}
                                    }
                                }
                                let id = id.context("<Palette> 缺少 PaletteID 属性")?;
                                let mode = mode.context("<Palette> 缺少 ColorMode 属性")?;
                                pal_builder = Some((id, crate::bdn::palette::Palette::new(mode)));
                            }
                        }
                        b"Entry" => {
                            let Some((_, p)) = pal_builder.as_mut() else {
                                continue;
                            };
                            let (mut idx, mut c0, mut c1, mut c2) = (None, None, None, None);
                            let mut alpha = 255u8;
                            for attr in e.attributes().flatten() {
                                let key = attr.key.as_ref();
                                let val = String::from_utf8_lossy(&attr.value);
                                let num = |what: &str| -> Result<u8> {
                                    val.trim()
                                        .parse::<u8>()
                                        .with_context(|| format!("Entry {what} 不是 0..255：{val}"))
                                };
                                match key {
                                    b"Index" => idx = Some(parse_attr_u32(&attr)? as u8),
                                    // 两种写法按**分量**对齐：`G_Cr`/`Cr_B` 都是 Cr。
                                    b"R_Y" | b"Y_R" => c0 = Some(num("R_Y")?),
                                    b"G_Cr" | b"Cr_B" => c1 = Some(num("G_Cr")?),
                                    b"B_Cb" | b"Cb_G" => c2 = Some(num("B_Cb")?),
                                    b"A_T" | b"T_A" => alpha = num("A_T")?,
                                    _ => {}
                                }
                            }
                            let idx = idx.context("<Entry> 缺少 Index 属性")?;
                            p.set(
                                idx,
                                crate::bdn::palette::Entry {
                                    c0: c0.context("<Entry> 缺少 R_Y 属性")?,
                                    c1: c1.context("<Entry> 缺少 G_Cr 属性")?,
                                    c2: c2.context("<Entry> 缺少 B_Cb 属性")?,
                                    alpha,
                                },
                            );
                        }
                        b"Graphic" => {
                            // 开始 Graphic 元素
                            let mut gattrs = GraphicAttrs::default();
                            for attr in e.attributes().flatten() {
                                match attr.key.as_ref() {
                                    b"X" => {
                                        gattrs.x =
                                            parse_attr_u32(&attr).context("Graphic X 属性错误")?
                                    }
                                    b"Y" => {
                                        gattrs.y =
                                            parse_attr_u32(&attr).context("Graphic Y 属性错误")?
                                    }
                                    b"Width" => {
                                        gattrs.width =
                                            parse_attr_u32(&attr).context("Graphic Width 错误")?
                                    }
                                    b"Height" => {
                                        gattrs.height =
                                            parse_attr_u32(&attr).context("Graphic Height 错误")?
                                    }
                                    b"PaletteID" => {
                                        gattrs.palette_id = Some(
                                            parse_attr_u32(&attr)
                                                .context("Graphic PaletteID 错误")?,
                                        )
                                    }
                                    _ => {}
                                }
                            }
                            current_graphic_attrs = Some(gattrs);
                            graphic_text.clear();
                            current_effects.clear();
                            in_graphic = true;
                        }
                        b"Effects" => {
                            in_effects_node = true;
                        }
                        b"Effect" => {
                            let mut b = EffectBuilder::default();
                            let mut ref_id: Option<String> = None;
                            for attr in e.attributes().flatten() {
                                let key = attr.key.as_ref();
                                let val = String::from_utf8_lossy(&attr.value).trim().to_string();
                                match key {
                                    b"EffectID" => {
                                        ref_id = Some(val.clone());
                                        b.effect_id = Some(val);
                                    }
                                    b"Type" => b.type_name = Some(val),
                                    b"Duration" => b.duration_tc = Some(val),
                                    b"Anchor" => b.anchor = Some(val),
                                    b"Inclusive" => {
                                        b.inclusive =
                                            !val.eq_ignore_ascii_case("false") && val != "0"
                                    }
                                    b"Steps" => {
                                        b.steps = Some(val.parse::<i64>().with_context(|| {
                                            format!("Effect Steps 不是整数：{val}")
                                        })?)
                                    }
                                    b"OffsetStartTC" => b.offset_start_tc = Some(val),
                                    b"OffsetEndTC" => b.offset_end_tc = Some(val),
                                    _ => {}
                                }
                            }

                            // `<Effect EffectID="x"/>` 只有引用、没有内联定义：直接查表
                            let is_ref_only =
                                is_empty_tag && b.type_name.is_none() && ref_id.is_some();
                            if is_ref_only {
                                let id = ref_id.expect("is_ref_only 已保证 ref_id 存在");
                                match global_effects.get(&id) {
                                    // 定义节点里的重复声明：忽略
                                    Some(_) if in_effects_node => {}
                                    // 挂在 Graphic 里 → 只影响这张图
                                    Some(fx) if in_graphic => current_effects.push(fx.clone()),
                                    // 挂在 Event 里 → 影响该事件的所有图
                                    Some(fx) => event_effects.push(fx.clone()),
                                    None => {
                                        bail!("<Effect EffectID=\"{id}\"> 引用了未定义的全局效果")
                                    }
                                }
                            } else if is_empty_tag {
                                // 带 Type 又自闭合：没有 <Fade>/<Position>/<Crop>/<Color>
                                // 可用，不可能是一条完整的效果。必须在这里报出来——
                                // 留在 builder 里会被下一个 <Effect> 覆盖掉，错误就永远
                                // 不出现了，特效也随着静默消失
                                bail!(
                                    "<Effect Type=\"{}\"> 是自闭合的，缺少定义参数\
                                     （Fade / Position / Crop / Color 子元素）",
                                    b.type_name.as_deref().unwrap_or("")
                                );
                            } else {
                                // 只给真正的内联定义编号：报错时说的"第 N 个"要跟
                                // 人在 XML 里数到的一致，纯引用不该占号
                                effect_seen += 1;
                                effect_builder = Some(b);
                            }
                        }
                        b"Fade" => {
                            if let Some(b) = effect_builder.as_mut() {
                                let mut fade_in = true;
                                for attr in e.attributes().flatten() {
                                    if attr.key.as_ref() == b"FadeType" {
                                        let v = String::from_utf8_lossy(&attr.value).to_lowercase();
                                        fade_in = match v.as_str() {
                                            "fadein" => true,
                                            "fadeout" => false,
                                            other => bail!("无法识别的 FadeType \"{other}\""),
                                        };
                                    }
                                }
                                b.kind = Some(EffectKind::Fade { fade_in });
                            }
                        }
                        b"Position" => {
                            if let Some(b) = effect_builder.as_mut() {
                                let mut x = 0i32;
                                let mut y = 0i32;
                                let mut is_delta = false;
                                let mut is_relative = false;
                                for attr in e.attributes().flatten() {
                                    let key = attr.key.as_ref();
                                    let val = String::from_utf8_lossy(&attr.value);
                                    match key {
                                        b"X" => x = val.trim().parse().context("Position X")?,
                                        b"Y" => y = val.trim().parse().context("Position Y")?,
                                        b"IsDelta" => {
                                            is_delta = val.eq_ignore_ascii_case("true");
                                        }
                                        b"IsRelative" => {
                                            is_relative = val.eq_ignore_ascii_case("true");
                                        }
                                        _ => {}
                                    }
                                }
                                b.kind = Some(EffectKind::Position {
                                    x,
                                    y,
                                    is_delta,
                                    is_relative,
                                });
                            }
                        }
                        b"Crop" => {
                            if let Some(b) = effect_builder.as_mut() {
                                let mut rect = CropRect::default();
                                let mut is_rect = false;
                                let mut is_relative = false;
                                for attr in e.attributes().flatten() {
                                    let key = attr.key.as_ref();
                                    let val = String::from_utf8_lossy(&attr.value);
                                    let num = |k: &str| -> Result<i32> {
                                        val.trim()
                                            .parse()
                                            .with_context(|| format!("Crop {k} 不是整数：{val}"))
                                    };
                                    match key {
                                        b"X_Left" => rect.x_left = num("X_Left")?,
                                        b"Y_Top" => rect.y_top = num("Y_Top")?,
                                        b"Width_Right" => rect.width = num("Width_Right")?,
                                        b"Height_Bottom" => rect.height = num("Height_Bottom")?,
                                        b"IsRect" => is_rect = val.eq_ignore_ascii_case("true"),
                                        b"IsRelative" => {
                                            is_relative = val.eq_ignore_ascii_case("true");
                                        }
                                        _ => {}
                                    }
                                }
                                b.kind = Some(EffectKind::Crop {
                                    rect,
                                    is_rect,
                                    is_relative,
                                });
                            }
                        }
                        b"Color" => {
                            // <Color IsRelative=".."><Factor .../></Color>
                            // Palette 引用形式需要读全局调色板表，本程序不解析 <Palette>，
                            // 遇到时明确报出来而不是静默按"无色"处理
                            if let Some(b) = effect_builder.as_mut() {
                                b.color_pending = true;
                            }
                        }
                        b"Factor" => {
                            if let Some(b) = effect_builder.as_mut() {
                                let mut f = ColorFactor {
                                    y_r: 1.0,
                                    cb_g: 1.0,
                                    cr_b: 1.0,
                                    t_a: 1.0,
                                    ycbcr: false,
                                };
                                for attr in e.attributes().flatten() {
                                    let key = attr.key.as_ref();
                                    let val = String::from_utf8_lossy(&attr.value);
                                    let v = || -> Result<f32> {
                                        Ok(val.trim().parse::<f32>().with_context(|| {
                                            format!("Factor 系数不是数字：{val}")
                                        })?)
                                    };
                                    match key {
                                        b"Y_R" | b"R_Y" => f.y_r = v()?,
                                        b"Cb_G" | b"G_Cr" => f.cb_g = v()?,
                                        b"Cr_B" | b"B_Cb" => f.cr_b = v()?,
                                        b"T_A" | b"A_T" => f.t_a = v()?,
                                        b"ColorMode" => f.ycbcr = val.eq_ignore_ascii_case("YCrCb"),
                                        _ => {}
                                    }
                                }
                                b.kind = Some(EffectKind::Color { factor: f });
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Event::End(ref e)) => {
                    match e.name().as_ref() {
                        b"Palette" => {
                            if let Some((id, p)) = pal_builder.take() {
                                if p.is_empty() {
                                    log::warn!("<Palette PaletteID=\"{id}\"> 没有任何 <Entry>");
                                }
                                palettes.insert(id, std::sync::Arc::new(p));
                            }
                        }
                        b"Effects" => {
                            in_effects_node = false;
                        }
                        b"Effect" => {
                            // 结束一个 <Effect>：全局表里登记，或挂到当前 Graphic
                            if let Some(b) = effect_builder.take() {
                                let fps_now = fps.context("特效出现在 <Format> 之前")?;
                                let parsed = b
                                    .finish(fps_now, drop_frame, &palettes)
                                    .with_context(|| {
                                        format!("解析 <Effect> 失败（本文件第 {effect_seen} 个）")
                                    })?;
                                if let Some(fx) = parsed {
                                    if in_effects_node {
                                        match fx.effect_id.clone() {
                                            Some(id) => {
                                                global_effects.insert(id, fx);
                                            }
                                            None => {
                                                bail!("<Effects> 里的 <Effect> 缺少 EffectID")
                                            }
                                        }
                                    } else if in_graphic {
                                        current_effects.push(fx);
                                    } else {
                                        event_effects.push(fx);
                                    }
                                }
                            }
                        }
                        b"Graphic" => {
                            // 结束 Graphic 元素
                            let gattrs =
                                current_graphic_attrs.take().context("Graphic 结束无属性")?;
                            let png_name = graphic_text.trim().to_string();
                            if !png_name.is_empty() {
                                let palette = gattrs.palette_id.and_then(|id| {
                                    let p = palettes.get(&id).cloned();
                                    if p.is_none() {
                                        log::warn!(
                                            "<Graphic PaletteID=\"{id}\"> 引用的调色板不存在，\
                                             按 PNG 自带调色板处理"
                                        );
                                    }
                                    p
                                });
                                current_graphics.push(GraphicSpec {
                                    png_path: PathBuf::from(png_name),
                                    x: gattrs.x,
                                    y: gattrs.y,
                                    width: gattrs.width,
                                    height: gattrs.height,
                                    effects: std::mem::take(&mut current_effects),
                                    fx: None,
                                    palette,
                                });
                            }
                            in_graphic = false;
                        }
                        b"Event" => {
                            // 结束 Event 元素，构造 BdnEvent
                            let attrs = current_event_attrs.take().context("Event 结束但无属性")?;
                            let fps = fps.context("FPS 未解析")?;
                            // DropFrame 时码按 SMPTE 12M-1 解析（仅 NTSC 有效）
                            let in_tc = Timecode::parse_with_df(
                                attrs.in_tc.as_deref().context("缺少 InTC")?,
                                fps,
                                drop_frame,
                            )?;
                            let out_tc = Timecode::parse_with_df(
                                attrs.out_tc.as_deref().context("缺少 OutTC")?,
                                fps,
                                drop_frame,
                            )?;

                            if current_graphics.is_empty() {
                                bail!("事件缺少 <Graphic> 元素");
                            }

                            // 事件级效果（`<Effect>` 直接挂在 `<Event>` 下）作用于该
                            // 事件里的每一张图——与 Scenarist 的 readInlineEffect 一致。
                            // 放在这里而不是 Graphic 解析时做，是因为 BDN 允许
                            // `<Effect>` 写在 `<Graphic>` 之前或之后。
                            if !event_effects.is_empty() {
                                for g in &mut current_graphics {
                                    g.effects.extend(event_effects.iter().cloned());
                                }
                            }

                            // 多张图合成一张：事件的位置/尺寸取并集包围盒。
                            // 各图的原始偏移保留在 GraphicSpec 里，加载时再按
                            // 偏移叠加——PGS 的合成对象只能引用一张位图。
                            let first = &current_graphics[0];
                            let mut min_x = first.x;
                            let mut min_y = first.y;
                            let mut max_x = first.x + first.width;
                            let mut max_y = first.y + first.height;
                            for g in &current_graphics[1..] {
                                min_x = min_x.min(g.x);
                                min_y = min_y.min(g.y);
                                max_x = max_x.max(g.x + g.width);
                                max_y = max_y.max(g.y + g.height);
                            }

                            if current_graphics.len() > 1 {
                                log::debug!(
                                    "事件 {} 含 {} 个 <Graphic>，将合成为单张图像",
                                    in_tc,
                                    current_graphics.len()
                                );
                            }

                            if out_tc <= in_tc {
                                log::warn!("事件 {} 持续时间为 0，已跳过", in_tc);
                            } else {
                                events.push(BdnEvent {
                                    tc_in: in_tc,
                                    tc_out: out_tc,
                                    graphics: std::mem::take(&mut current_graphics),
                                    x: min_x,
                                    y: min_y,
                                    width: max_x - min_x,
                                    height: max_y - min_y,
                                    forced: attrs.forced,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Event::Text(ref e)) if in_graphic => {
                    graphic_text.push_str(&e.unescape()?);
                }
                Ok(Event::Eof) => break,
                Ok(_) => {}
                Err(e) => bail!("XML 解析错误: {}", e),
            }
            buf.clear();
        }

        let format = format.context("缺少 <Format> 元素")?;
        let fps = fps.context("缺少 <Format FrameRate>")?;

        // 按时间升序排序。
        //
        // 这里**不再拒绝**时间重叠的事件：BDN 本身允许重叠（标牌横跨多句对白、
        // 强制字幕叠在普通字幕上），Scenarist 也是先接受再切分。归一化交给
        // `bdn::overlap::merge_overlaps`——它按所有事件的入/出点把时间轴切成
        // 互斥区段，每段合并成一屏（超过 2 个事件同时在场才报错）。
        events.sort_by_key(|e| e.tc_in.frames);

        Ok(Self {
            format,
            fps,
            events,
            base_dir,
            color_space,
        })
    }
}

/// 把 BDNXML 的原始字节解成文本。
///
/// 以前这里是 `read_to_string`，只认 UTF-8。可 XML 规范里 UTF-16 是**必须支持**
/// 的另一种，Scenarist 一类的 Windows 授权工具就按 UTF-16 LE 存盘；Windows 上的
/// 编辑器还爱给 UTF-8 文件加 BOM，那三个字节会变成文档开头的一个字符，quick-xml
/// 看到根元素之前有东西同样解析不了。两种文件本身都合法，却都被挡在门外，报的还
/// 是一句看不出所以然的"无法读取"。
///
/// 判据只用 BOM：声明里的 `encoding=` 自己也是用那个编码写的，得先解开才读得到
/// ——循环依赖。没有 BOM 就按 UTF-8，这既是 XML 规范的默认，也是绝大多数工具
/// （avs2bdnxml、SUBView）的产出。其余编码解不了，但错误信息会把文件声明的那个
/// 名字说出来，用户知道该往哪改。
pub(crate) fn decode_xml(raw: &[u8]) -> Result<String> {
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, false);
    }
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, true);
    }
    // UTF-8 BOM 去掉再解析：留着它就是正文的第一个字符
    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    String::from_utf8(body.to_vec()).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        match declared_encoding(body) {
            Some(enc) => anyhow::anyhow!(
                "内容不是 UTF-8（第 {at} 字节处断开），文件头声明的编码是 {enc}。\
                 本程序支持 UTF-8 和带 BOM 的 UTF-16，请先用编辑器另存为 UTF-8。"
            ),
            None => anyhow::anyhow!(
                "内容不是 UTF-8（第 {at} 字节处断开），也没有 BOM 或编码声明可依据。\
                 请先用编辑器另存为 UTF-8。"
            ),
        }
    })
}

/// UTF-16 → `String`，`be` 为真时按大端。
fn decode_utf16(rest: &[u8], be: bool) -> Result<String> {
    if !rest.len().is_multiple_of(2) {
        bail!("文件带 UTF-16 的 BOM，但字节数是奇数——文件不完整");
    }
    let units: Vec<u16> = rest
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            if be {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    String::from_utf16(&units).context("UTF-16 内容里有不成对的代理项")
}

/// 从 XML 声明里抠出 `encoding="..."`，**只为把错误信息说清楚**。
///
/// 走到这里文件已经确定不是 UTF-8 了，所以只扫开头一小段、只认其中的 ASCII：
/// 声明本身按规范必须是 ASCII 可读的，够用了。
fn declared_encoding(body: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&body[..body.len().min(200)]);
    let after = &head[head.find("encoding")? + "encoding".len()..];
    let after = after.trim_start().strip_prefix('=')?.trim_start();
    let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let value = &after[1..];
    Some(value[..value.find(quote)?].to_string())
}

fn parse_attr_u32(attr: &Attribute) -> Result<u32> {
    let s = String::from_utf8_lossy(&attr.value);
    Ok(s.parse()?)
}

#[derive(Default)]
struct EventAttrs {
    in_tc: Option<String>,
    out_tc: Option<String>,
    forced: bool,
}

#[derive(Default)]
struct GraphicAttrs {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// `<Graphic PaletteID="N">`：像素索引按 BDN 调色板 N 解释。
    palette_id: Option<u32>,
}

/// `<Effect>` 的解析中间态。
///
/// 属性散在起始标签上、类型细节在子元素里（`<Fade>`/`<Position>`/`<Crop>`/`<Color>`），
/// 时码要到 `<Format>` 解析出帧率之后才能换算成帧号——所以先攒在这里，等 `</Effect>`
/// 才做换算与校验。
struct EffectBuilder {
    type_name: Option<String>,
    effect_id: Option<String>,
    duration_tc: Option<String>,
    offset_start_tc: Option<String>,
    offset_end_tc: Option<String>,
    anchor: Option<String>,
    /// BDN 的 `Inclusive` 默认是 true（`Inclusive="false"` 才反转）。
    inclusive: bool,
    steps: Option<i64>,
    kind: Option<EffectKind>,
    /// 出现过 `<Color>` 但没有 `<Factor>`：多半是 Palette 引用形式。
    color_pending: bool,
    /// `<Color><Palette PaletteID="N"/></Color>` 的目标调色板 ID。
    color_palette: Option<u32>,
}

impl Default for EffectBuilder {
    fn default() -> Self {
        Self {
            type_name: None,
            effect_id: None,
            duration_tc: None,
            offset_start_tc: None,
            offset_end_tc: None,
            anchor: None,
            inclusive: true,
            steps: None,
            kind: None,
            color_pending: false,
            color_palette: None,
        }
    }
}

impl EffectBuilder {
    /// 换算成可用的 [`Effect`]。
    ///
    /// 返回 `Ok(None)` 表示"这条效果无法表达、已告警并跳过"——只有 `color` 的
    /// Palette 引用形式会走到这里。其余一律报错：宁可停下让人看清是哪条素材
    /// 有问题，也不要默默产出一份缺了特效的成品。
    fn finish(
        self,
        fps: Fps,
        drop_frame: bool,
        palettes: &HashMap<u32, crate::bdn::palette::SharedPalette>,
    ) -> Result<Option<Effect>> {
        // `<Color><Palette PaletteID="N"/>`：把 ID 解析成调色板（不存在就告警跳过）
        let color_pal: Option<crate::bdn::palette::SharedPalette> =
            self.color_palette.and_then(|id| {
                let p = palettes.get(&id).cloned();
                if p.is_none() {
                    log::warn!(
                        "<Color><Palette PaletteID=\"{id}\"/> 引用的调色板不存在，\
                         这条颜色效果将被跳过（其余效果不受影响）"
                    );
                }
                p
            });
        let type_lc = self.type_name.as_deref().unwrap_or("").to_ascii_lowercase();
        let kind = match (type_lc.as_str(), self.kind) {
            ("fade", Some(k @ EffectKind::Fade { .. })) => k,
            ("position", Some(k @ EffectKind::Position { .. })) => k,
            ("crop", Some(k @ EffectKind::Crop { .. })) => k,
            ("color", Some(k @ EffectKind::Color { .. })) => k,
            ("color", None) => {
                if color_pal.is_some() {
                    // 引用形式：系数不用，逐帧按调色板插值
                    EffectKind::Color {
                        factor: ColorFactor {
                            y_r: 1.0,
                            cb_g: 1.0,
                            cr_b: 1.0,
                            t_a: 1.0,
                            ycbcr: false,
                        },
                    }
                } else if self.color_pending {
                    log::warn!(
                        "<Effect Type=\"color\"> 里既没有 <Factor>，<Palette> 也解析不到，\
                         这条颜色效果将被跳过（其余效果不受影响）"
                    );
                    return Ok(None);
                } else {
                    log::warn!(
                        "<Effect Type=\"color\"> 缺少 <Color> 子元素，效果将被跳过\
                         （其余效果不受影响）"
                    );
                    return Ok(None);
                }
            }
            (t, Some(k)) => bail!("<Effect Type=\"{t}\"> 的子元素与类型不符：{k:?}"),
            (t, None) => {
                bail!("<Effect Type=\"{t}\"> 缺少必需的子元素（Fade / Position / Crop / Color）")
            }
        };

        let to_frames = |s: &str| -> Result<i64> {
            Ok(Timecode::parse_with_df(s, fps, drop_frame)?.frames as i64)
        };
        let duration_given = self.duration_tc.as_deref().map(to_frames).transpose()?;
        let off_start = self.offset_start_tc.as_deref().map(to_frames).transpose()?;
        let off_end = self.offset_end_tc.as_deref().map(to_frames).transpose()?;

        // 锚定方式：显式给了就以它为准；否则有 Duration 视为"从事件起点开始"，
        // 只有 offset 时按 offset 定位。Scenarist 在两者都给/都不给时会报错，
        // 这里取更宽容的默认——实际素材里 `<Effect type="fade" duration="…"/>`
        // 不写 Anchor 是常态。
        let anchor = match self.anchor.as_deref().map(|s| s.to_ascii_lowercase()) {
            Some(s) if s == "start" => Anchor::Start,
            Some(s) if s == "end" => Anchor::End,
            Some(other) => bail!("无法识别的 Effect Anchor \"{other}\""),
            None => {
                if duration_given.is_some() {
                    Anchor::Start
                } else {
                    Anchor::Offset
                }
            }
        };

        let (duration, offset_start, offset_end) = match anchor {
            Anchor::Offset => {
                let (a, b) = match (off_start, off_end) {
                    (Some(a), Some(b)) => (a, b),
                    _ => bail!(
                        "Anchor 缺省的 <Effect> 必须同时给出 OffsetStartTC 与 OffsetEndTC\
                         （或改用 Anchor + Duration）"
                    ),
                };
                if b <= a {
                    bail!("OffsetEndTC 必须晚于 OffsetStartTC（{a} → {b}）");
                }
                (b - a, a, b)
            }
            Anchor::Start | Anchor::End => {
                let d = duration_given.context("Anchor 指定了起始/结束位置，但缺少 Duration")?;
                if d <= 0 {
                    bail!("Effect Duration 必须为正，得到 {d} 帧");
                }
                (d, 0, d)
            }
        };

        Ok(Some(Effect {
            kind,
            anchor,
            inclusive: self.inclusive,
            duration,
            offset_start,
            offset_end,
            steps: self.steps,
            effect_id: self.effect_id,
            color_palette: color_pal,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_parsing() {
        assert_eq!(
            BdnFormat::from_video_format("1080p").unwrap(),
            BdnFormat::new(1920, 1080)
        );
        assert_eq!(
            BdnFormat::from_video_format("720p").unwrap(),
            BdnFormat::new(1280, 720)
        );
        assert_eq!(
            BdnFormat::from_video_format("576p").unwrap(),
            BdnFormat::new(720, 576)
        );
        assert_eq!(
            BdnFormat::from_video_format("1920x1080").unwrap(),
            BdnFormat::new(1920, 1080)
        );
    }

    /// `<Palettes>` + `<Graphic PaletteID>` 要挂到 GraphicSpec 上，
    /// `<Color><Palette>` 要挂到 Effect 上。
    #[test]
    fn test_palette_table_is_parsed_and_referenced() {
        let xml = r#"<?xml version="1.0"?>
<BDN>
  <Description>
    <VideoFormat><Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/></VideoFormat>
  </Description>
  <Palettes>
    <Palette PaletteID="3" ColorMode="ycrcb">
      <Entry Index="0" R_Y="16" G_Cr="128" B_Cb="128" A_T="0"/>
      <Entry Index="1" R_Y="235" G_Cr="128" B_Cb="128" A_T="255"/>
    </Palette>
  </Palettes>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Graphic Width="10" Height="10" X="0" Y="0" PaletteID="3">a.png
        <Effect Type="color" Anchor="start" Duration="00:00:01:00">
          <Color><Palette PaletteID="3"/></Color>
        </Effect>
      </Graphic>
    </Event>
  </Events>
</BDN>"#;
        let doc = BdnDocument::parse_content(xml, PathBuf::from(".")).unwrap();
        let g = &doc.events[0].graphics[0];
        let pal = g.palette.as_ref().expect("Graphic 应挂上调色板 3");
        assert_eq!(pal.len(), 2);
        // ycrcb 模式：Y=16 → 接近黑；Y=235 → 接近白
        let black = pal.rgba(0, crate::image::palette::ColorMatrix::Bt709);
        let white = pal.rgba(1, crate::image::palette::ColorMatrix::Bt709);
        assert!(
            black[0] < 8 && black[3] == 0,
            "索引 0 应为透明黑：{black:?}"
        );
        assert!(
            white[0] > 240 && white[3] == 255,
            "索引 1 应接近白：{white:?}"
        );
        // 颜色效果引用了调色板
        assert!(
            g.effects.iter().any(|e| e.color_palette.is_some()),
            "颜色效果应带上目标调色板"
        );
    }

    #[test]
    fn test_parse_simple_bdn() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN>
  <Description>
    <VideoFormat>
      <Format VideoFormat="1080p" FrameRate="23.976" DropFrame="False"/>
    </VideoFormat>
  </Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:03:00" Forced="False">
      <Graphic X="100" Y="200" Width="800" Height="100">img0001.png</Graphic>
    </Event>
    <Event InTC="00:00:04:00" OutTC="00:00:06:00" Forced="True">
      <Graphic X="200" Y="300" Width="600" Height="80">img0002.png</Graphic>
    </Event>
  </Events>
</BDN>"#;
        let doc = BdnDocument::parse_content(xml, PathBuf::from(".")).unwrap();
        assert_eq!(doc.format, BdnFormat::new(1920, 1080));
        assert!((doc.fps.exact() - 24000.0 / 1001.0).abs() < 1e-6);
        assert_eq!(doc.events.len(), 2);
        assert_eq!(doc.events[0].x, 100);
        assert!(!doc.events[0].forced);
        assert!(doc.events[1].forced);
        // 验证 Graphic 字段
        assert_eq!(doc.events[0].graphics.len(), 1);
        assert_eq!(doc.events[0].graphics[0].x, 100);
        assert_eq!(doc.events[0].graphics[0].width, 800);
    }

    #[test]
    fn test_parse_multi_graphic_bdn() {
        // 验证多 Graphic 合成：包围盒应覆盖所有 Graphic
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN>
  <Description>
    <VideoFormat>
      <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    </VideoFormat>
  </Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:03:00" Forced="False">
      <Graphic X="100" Y="200" Width="800" Height="100">img0001.png</Graphic>
      <Graphic X="500" Y="400" Width="600" Height="80">img0002.png</Graphic>
    </Event>
  </Events>
</BDN>"#;
        let doc = BdnDocument::parse_content(xml, PathBuf::from(".")).unwrap();
        assert_eq!(doc.events.len(), 1);
        let ev = &doc.events[0];
        assert_eq!(ev.graphics.len(), 2);
        // 包围盒：(100, 200) → (1100, 480)
        assert_eq!(ev.x, 100);
        assert_eq!(ev.y, 200);
        assert_eq!(ev.width, 1000); // max(100+800, 500+600) - 100 = 1100 - 100
        assert_eq!(ev.height, 280); // max(200+100, 400+80) - 200 = 480 - 200
    }

    // ---------- 编码兼容 ----------

    /// PNG 文件名是各国文字的样本。四种编码下解出来的必须是**同一份**内容。
    fn sample() -> &'static str {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN>
  <Description>
    <VideoFormat>
      <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    </VideoFormat>
  </Description>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:03:00" Forced="False">
      <Graphic X="10" Y="20" Width="800" Height="100">字幕_第一帧.png</Graphic>
    </Event>
  </Events>
</BDN>"#
    }

    fn to_utf16(s: &str, be: bool) -> Vec<u8> {
        let mut out = if be {
            vec![0xFE, 0xFF]
        } else {
            vec![0xFF, 0xFE]
        };
        for u in s.encode_utf16() {
            out.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
        }
        out
    }

    /// 裸 UTF-8、带 BOM 的 UTF-8、UTF-16 LE/BE —— 四种都得解得出来，且结果一致。
    /// 这四种真实存在：avs2bdnxml 出裸 UTF-8，Windows 编辑器爱加 BOM，
    /// Scenarist 一类的授权工具按 UTF-16 LE 存盘。
    #[test]
    fn test_all_four_encodings_parse_to_the_same_document() {
        let s = sample();
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(s.as_bytes());

        let variants: [(&str, Vec<u8>); 4] = [
            ("裸 UTF-8", s.as_bytes().to_vec()),
            ("UTF-8 + BOM", with_bom),
            ("UTF-16 LE", to_utf16(s, false)),
            ("UTF-16 BE", to_utf16(s, true)),
        ];
        for (name, raw) in variants {
            let text = decode_xml(&raw).unwrap_or_else(|e| panic!("{name} 解码失败：{e:#}"));
            let doc = BdnDocument::parse_content(&text, PathBuf::from("."))
                .unwrap_or_else(|e| panic!("{name} 解析失败：{e:#}"));
            assert_eq!(doc.events.len(), 1, "{name}");
            assert_eq!(
                doc.events[0].graphics[0].png_path,
                PathBuf::from("字幕_第一帧.png"),
                "{name} 的 PNG 文件名被改坏了"
            );
        }
    }

    /// 解不了的编码要**把文件声明的那个名字说出来**，用户才知道该改什么。
    /// 光说一句"读取失败"等于让人去猜。
    #[test]
    fn test_unsupported_encoding_names_itself_in_the_error() {
        // GBK 的「字幕」，配一句声明自己是 GBK 的 XML 头
        let mut raw = br#"<?xml version="1.0" encoding="GBK"?><BDN><T>"#.to_vec();
        raw.extend_from_slice(&[0xD7, 0xD6, 0xC4, 0xBB]);
        raw.extend_from_slice(b"</T></BDN>");

        let err = decode_xml(&raw).unwrap_err().to_string();
        assert!(err.contains("GBK"), "错误信息没提到声明的编码：{err}");
        assert!(err.contains("UTF-8"), "错误信息没说该改成什么：{err}");
    }

    /// 单引号的声明、以及根本没有声明，`declared_encoding` 都不能 panic。
    #[test]
    fn test_declared_encoding_is_lenient() {
        assert_eq!(
            declared_encoding(br#"<?xml version='1.0' encoding='Shift_JIS'?>"#).as_deref(),
            Some("Shift_JIS")
        );
        assert_eq!(
            declared_encoding(br#"<?xml version="1.0" encoding = "big5" ?>"#).as_deref(),
            Some("big5")
        );
        assert_eq!(declared_encoding(b"<BDN/>"), None);
        assert_eq!(declared_encoding(b"encoding"), None, "声明被截断时不能崩");
        assert_eq!(declared_encoding(b"encoding=\"unterminated"), None);
    }

    /// 奇数字节的 UTF-16 是坏文件，要报错而不是 panic 在 `chunks_exact` 上。
    #[test]
    fn test_truncated_utf16_is_an_error_not_a_panic() {
        let raw = vec![0xFF, 0xFE, 0x3C, 0x00, 0x42];
        assert!(decode_xml(&raw).is_err());
    }

    // ---------- <Effect> 特效 ----------

    /// 套一层合法的 BDN 外壳，只换 `<Events>` 里的内容。
    fn wrap(events_inner: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN>
  <Description>
    <VideoFormat>
      <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    </VideoFormat>
  </Description>
  <Events>
{events_inner}
  </Events>
</BDN>"#
        )
    }

    /// `<Effect>` 挂在 `<Event>` 下时，作用于该事件的**每一张** Graphic。
    /// 这一点照抄 Scenarist 的 `readInlineEffect`（`for i < eve.NumberOfObjects`）——
    /// 只挂第一张会让分层字幕里上层不动、下层在动。
    #[test]
    fn test_event_level_effect_applies_to_every_graphic() {
        let xml = wrap(
            r#"    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Effect Type="fade" Duration="00:00:00:12" Anchor="Start" Inclusive="True">
        <Fade FadeType="FadeIn"/>
      </Effect>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
      <Graphic X="600" Y="200" Width="200" Height="100">b.png</Graphic>
    </Event>"#,
        );
        let doc = BdnDocument::parse_content(&xml, PathBuf::from(".")).unwrap();
        let ev = &doc.events[0];
        assert_eq!(ev.graphics.len(), 2);
        for g in &ev.graphics {
            assert_eq!(g.effects.len(), 1, "两张图都该拿到这条效果");
            assert!(matches!(
                g.effects[0].kind,
                EffectKind::Fade { fade_in: true }
            ));
            assert_eq!(g.effects[0].duration, 12, "12 帧 @24fps");
            assert_eq!(g.effects[0].anchor, Anchor::Start);
            assert!(g.effects[0].inclusive);
        }
    }

    /// 全局 `<Effects>` 表 + `<Effect EffectID="…"/>` 引用。
    /// 引用是自闭合的，不能因为它没有 `Type` 就被当成"缺参数"。
    #[test]
    fn test_global_effect_reference_resolves() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN>
  <Description>
    <VideoFormat>
      <Format VideoFormat="1080p" FrameRate="24" DropFrame="False"/>
    </VideoFormat>
  </Description>
  <Effects>
    <Effect EffectID="fadeout1" Type="fade" Duration="00:00:00:06" Anchor="End">
      <Fade FadeType="FadeOut"/>
    </Effect>
  </Effects>
  <Events>
    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Effect EffectID="fadeout1"/>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>
  </Events>
</BDN>"#;
        let doc = BdnDocument::parse_content(xml, PathBuf::from(".")).unwrap();
        let fx = &doc.events[0].graphics[0].effects;
        assert_eq!(fx.len(), 1);
        assert!(matches!(fx[0].kind, EffectKind::Fade { fade_in: false }));
        assert_eq!(fx[0].anchor, Anchor::End);
        assert_eq!(fx[0].duration, 6);
    }

    /// 引用了不存在的 EffectID：必须报错。静默忽略等于悄悄丢特效。
    #[test]
    fn test_undefined_effect_reference_is_an_error() {
        let xml = wrap(
            r#"    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Effect EffectID="nope"/>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#,
        );
        let err = BdnDocument::parse_content(&xml, PathBuf::from("."))
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("nope"), "错误里要点出是哪个 ID：{err}");
    }

    /// 带 Type 的自闭合 `<Effect>` 缺参数：必须报错，不能静默丢弃。
    #[test]
    fn test_self_closing_typed_effect_is_an_error() {
        let xml = wrap(
            r#"    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Effect Type="position" Duration="00:00:00:06"/>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#,
        );
        let err = BdnDocument::parse_content(&xml, PathBuf::from("."))
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("position"), "错误里要点出类型：{err}");
    }

    /// Position / Crop / Color 三种子元素的属性都要落到结构体上。
    #[test]
    fn test_position_crop_color_attributes() {
        let xml = wrap(
            r#"    <Event InTC="00:00:01:00" OutTC="00:00:02:00" Forced="False">
      <Effect Type="position" Duration="00:00:00:12">
        <Position X="500" Y="300" IsDelta="True"/>
      </Effect>
      <Effect Type="crop" Duration="00:00:00:12">
        <Crop X_Left="10" Y_Top="20" Width_Right="300" Height_Bottom="80" IsRect="True"/>
      </Effect>
      <Effect Type="color" Duration="00:00:00:12">
        <Color>
          <Factor R_Y="0.5" G_Cr="0.25" B_Cb="0.75" A_T="1.0" ColorMode="YCrCb"/>
        </Color>
      </Effect>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#,
        );
        let doc = BdnDocument::parse_content(&xml, PathBuf::from(".")).unwrap();
        let fx = &doc.events[0].graphics[0].effects;
        assert_eq!(fx.len(), 3);

        match fx[0].kind {
            EffectKind::Position {
                x,
                y,
                is_delta,
                is_relative,
            } => {
                assert_eq!((x, y), (500, 300));
                assert!(is_delta);
                assert!(!is_relative);
            }
            other => panic!("第 1 条应是 position，得 {other:?}"),
        }

        match fx[1].kind {
            EffectKind::Crop {
                rect,
                is_rect,
                is_relative,
            } => {
                assert_eq!(rect.x_left, 10);
                assert_eq!(rect.y_top, 20);
                assert_eq!(rect.width, 300);
                assert_eq!(rect.height, 80);
                assert!(is_rect);
                assert!(!is_relative);
            }
            other => panic!("第 2 条应是 crop，得 {other:?}"),
        }

        match fx[2].kind {
            EffectKind::Color { factor } => {
                assert!((factor.y_r - 0.5).abs() < 1e-6);
                assert!((factor.cb_g - 0.25).abs() < 1e-6);
                assert!((factor.cr_b - 0.75).abs() < 1e-6);
                assert!((factor.t_a - 1.0).abs() < 1e-6);
                assert!(factor.ycbcr);
            }
            other => panic!("第 3 条应是 color，得 {other:?}"),
        }
    }

    /// `Anchor` 与 `Inclusive` 的四种组合 → 效果窗口。这四条公式是照
    /// Scenarist `BdnEffect.GetEffectTime` 反推的，写错一条就会让动画整体
    /// 偏移一个 Duration。
    #[test]
    fn test_anchor_inclusive_windows() {
        let cases = [
            ("Start", "True", (100i64, 112i64)), // 入场：[In, In+Dur]
            ("Start", "False", (88, 100)),       // 入场前做完：[In-Dur, In]
            ("End", "True", (108, 120)),         // 出场：[Out-Dur, Out]
            ("End", "False", (120, 132)),        // 出场后继续：[Out, Out+Dur]
        ];
        for (anchor, inclusive, want) in cases {
            let xml = wrap(&format!(
                r#"    <Event InTC="00:00:04:00" OutTC="00:00:05:00" Forced="False">
      <Effect Type="fade" Duration="00:00:00:12" Anchor="{anchor}" Inclusive="{inclusive}">
        <Fade FadeType="FadeIn"/>
      </Effect>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#
            ));
            let doc = BdnDocument::parse_content(&xml, PathBuf::from(".")).unwrap();
            let fx = &doc.events[0].graphics[0].effects[0];
            let got = fx.window(100, 120);
            assert_eq!(got, want, "{anchor}/{inclusive} 的窗口算错了");
        }
    }

    /// 不写 Anchor 时按 Duration 推断为"从事件起点开始"，这是实际素材的常态。
    #[test]
    fn test_missing_anchor_defaults_to_event_start() {
        let xml = wrap(
            r#"    <Event InTC="00:00:04:00" OutTC="00:00:05:00" Forced="False">
      <Effect Type="fade" Duration="00:00:00:12">
        <Fade FadeType="FadeIn"/>
      </Effect>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#,
        );
        let doc = BdnDocument::parse_content(&xml, PathBuf::from(".")).unwrap();
        let fx = &doc.events[0].graphics[0].effects[0];
        assert_eq!(fx.anchor, Anchor::Start);
        assert_eq!(fx.window(100, 120), (100, 112));
    }

    /// 只有 offset 时按 offset 定位。
    #[test]
    fn test_offset_only_effect() {
        let xml = wrap(
            r#"    <Event InTC="00:00:04:00" OutTC="00:00:05:00" Forced="False">
      <Effect Type="fade" OffsetStartTC="00:00:00:06" OffsetEndTC="00:00:00:18">
        <Fade FadeType="FadeOut"/>
      </Effect>
      <Graphic X="100" Y="200" Width="400" Height="100">a.png</Graphic>
    </Event>"#,
        );
        let doc = BdnDocument::parse_content(&xml, PathBuf::from(".")).unwrap();
        let fx = &doc.events[0].graphics[0].effects[0];
        assert_eq!(fx.anchor, Anchor::Offset);
        assert_eq!(fx.window(100, 120), (106, 118));
    }
}
