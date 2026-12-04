// SPDX-License-Identifier: GPL-3.0-or-later
//! Epoch 编码器：BDN 事件 → PGS DisplaySet 的主编码器。
//!
//! 编码流水线：
//! 1. 预处理：去重、过滤全透明事件、计算内容包围盒
//! 2. Epoch 分组 + 窗口布局（layout.rs）
//! 3. 逐窗口帧融合分析（analyzer.rs）→ ProspectiveObject 链
//! 4. 流编排：确定 EpochStart / Acquisition / 调色板更新，
//!    按解码器模型验证时序，丢弃物理上不可解码的事件
//! 5. 调色板动画求解（optimise.rs）：一张位图 + 每帧 PDS 差分
//! 6. 生成 DisplaySet，按解码器模型计算逐段 PTS/DTS（dsnode.rs）
//!
//! 与旧编码器（每事件一个 EpochStart）的本质区别：
//! 动画帧不再重发 ODS，硬件解码器只需每帧处理几百字节的 PDS，
//! 特效字幕在碟机上不再丢帧。

use crate::bdn::{BdnDocument, BdnEvent};
use crate::core::analyzer::WindowAnalyzer;
use crate::core::dsnode::{
    DSNode, DsTimingInput, PGDecoderModel, set_pts_dts_sc, ticks_to_u32, u32_to_ticks,
};
use crate::core::geometry::Rect;
use crate::core::layout::{EpochContext, EventMeta, find_epoch_contexts};
use crate::core::oid::OidAllocator;
use crate::core::optimise::{TRANSPARENT_INDEX, solve_and_remap};
use crate::core::pal::{PalMap, PaletteManager, pal_or};
use crate::core::pgobject::{PGObjectBuffer, ProspectiveObject};
use crate::core::plane::Plane;
use crate::image::ColorMatrix;
use crate::pgs::rle;
use crate::pgs::segment::{
    CompositionObject, CompositionState, DisplaySet, Epoch, PaletteEntry, Segment, WindowDefinition,
};
use anyhow::{Context, Result};

mod assembly;
mod shaping;

/// 调色板动画链允许的最大重建误差（0-255，各通道最大绝对差的 P99）。
///
/// 超过就把链断开、改发整帧位图。取 8（约 3%）：实测 001HDR 的 4740 条链中
/// 98.6% 的误差为 0，越过 8 的那 1.4% 正是边缘被合并掉的坏链。
pub(crate) const CHAIN_ERR_LIMIT: u8 = 8;

/// 编码器内部的固定参数。
///
/// 这些数以前是 `EpochEncoderConfig` 的字段，但 CLI 从不暴露、也从未被设成
/// 默认值以外的任何值——等于假的可配置性：读代码的人会去找"它什么时候会变"，
/// 而答案是"永远不会"。既然不打算加开关（多余的参数只会让用户面对自己无从
/// 判断的选项），就把它们写成常量，含义直接写在定义处。
mod tuning {
    /// Acquisition 判定阈值（压缩系数）。越大越倾向于延长调色板链。
    pub const QUALITY_FACTOR: f64 = 0.8;
    /// 阈值衰减系数：链越长，触发 Acquisition 的门槛越低。
    pub const DQUALITY_FACTOR: f64 = 0.035;
    /// Acquisition 频率系数（drought 累加步长）。
    pub const REFRESH_RATE: f64 = 1.0;
    /// 总是写完整调色板。PES 输出必须如此，SUP 也一并统一。
    pub const FULL_PALETTE: bool = true;
    /// 长调色板链后追加加固 Acquisition 的门限（0 = 关闭）。
    /// 播放器从中途跳入长链时，靠它尽快拿到完整位图。
    pub const INSERT_ACQUISITIONS: usize = 2;
    /// SSIM 灵敏度偏移（[-1, 1]）。0 = 按分辨率插值出的默认阈值。
    pub const SSIM_TOL: f64 = 0.0;
    /// 调色板最大颜色数（不含透明）。恒为最高画质的 255——实测 RLE 体积
    /// 不随色数显著变化（编的是游程不是颜色），降色只损画质不省码率。
    pub const MAX_COLORS: usize = 255;
}

/// 解码器物理上放不下某个 DisplaySet 时怎么办。
///
/// PGS 的解码预算是硬的：一帧（23.976fps ≈ 41.7 ms）只够解约 667k 像素。
/// 逐帧重发大对象的特效段（整屏淡入是最典型的）必然超预算，此时只有三条路。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnInfeasible {
    /// 丢掉放不下的那一个 DS：画面停在上一帧，时码不动，只损失该特效段的
    /// 时间分辨率。输出可被 Scenarist UHD 导入（**默认**）。
    #[default]
    Drop,
    /// 一个都不丢：特效的每一帧都留在流里，但解码器跟不上，Scenarist 导入
    /// 校验会报错。只在"先看效果、后调素材"时用。
    Keep,
    /// 一旦有放不下的 DS 就报错退出，附带数量与成因，让你回去改素材
    /// （降帧率、缩窗口、或在特效段中间留空档）。
    Fail,
}

/// Epoch 编码器配置：只放**真正随调用变化**的东西。
#[derive(Debug, Clone)]
pub struct EpochEncoderConfig {
    pub color_matrix: ColorMatrix,
    /// 周期重绘间隔（秒，0 = 关闭）。长事件按此周期切分并强制重发位图，
    /// 让播放器从中途跳转进入时最多等待该时长即可恢复字幕显示。
    pub redraw_period: f64,
    /// 并行编码线程数（0 = 自动）。Epoch 之间相互独立，可并行编码。
    pub threads: usize,
    /// 严格模式：满足 Scenarist UHD / BD 导入的全部附加约束。
    ///
    /// 输出含 PES+MUI 时必须为 true。仅输出 SUP（走 tsMuxeR 封装、只在蓝光机上
    /// 播放）时可设为 false：此时保留每个 DS 的原始时码，不强制最小间隔。
    pub strict: bool,
    /// 解码不可行时的处置策略（见 [`OnInfeasible`]）。
    pub on_infeasible: OnInfeasible,
}

impl Default for EpochEncoderConfig {
    fn default() -> Self {
        Self {
            color_matrix: ColorMatrix::Bt709,
            redraw_period: 0.0,
            threads: 0,
            strict: true,
            on_infeasible: OnInfeasible::Drop,
        }
    }
}

/// 内部事件视图。
struct EvItem<'a> {
    tc_in_ticks: i64,
    tc_out_ticks: i64,
    tc_in_str: String,
    tc_out_str: String,
    in_frames: i64,
    out_frames: i64,
    x: i32,
    y: i32,
    forced: bool,
    /// 周期重绘标志：为 true 时强制窗口分析器在此开启新对象。
    redraw: bool,
    event: &'a BdnEvent,
}

/// 单事件图像缓存（LRU-1）。
///
/// `ignore_alpha` 是 key 的一部分：同一事件在"预分析"和"满 alpha 锚定"两种
/// 语境下解出来的像素不同，只按 idx 命中会把带 alpha 的那份喂给锚定路径。
struct ImageCache {
    idx: Option<usize>,
    ignore_alpha: bool,
    plane: Plane,
}

impl ImageCache {
    fn new() -> Self {
        Self {
            idx: None,
            ignore_alpha: false,
            plane: Plane::new(0, 0),
        }
    }
}

/// 编码整个 BDN 文档（新流水线入口）。
pub fn encode_document(doc: &BdnDocument, cfg: &EpochEncoderConfig) -> Result<Vec<Epoch>> {
    // 步骤 1：把 BDN `<Effect>` 折成逐帧事件。
    //
    // **必须在 remove_dupes 之前**：PGS 没有动画概念，淡入的 12 帧是 12 条
    // 内容几乎相同、只有 alpha 在变的事件；展开后 `is_same_content` 会靠
    // `fx` 把它们区分开。顺序若反了，去重阶段看到的是一堆几何与 PNG 完全相同
    // 的事件，会被并成一条静止字幕——特效就这么无声无息地没了。
    let (events, fx_stats) =
        crate::bdn::effect::expand_events_in(doc.events.clone(), &doc.base_dir);
    // 展开结果过一道合法性检查：alpha 必须在 0..1、事件时长必须为正。
    // 这两条由本模块的公式保证，但检查写在展开处，任何将来改动都会先被它拦住。
    crate::bdn::effect::validate(&events, doc.fps.exact())?;
    if fx_stats.events > 0 {
        log::info!(
            "特效展开：{} 个事件带 <Effect>（fade {} / position {} / crop {} / color {}），\
             折成逐帧事件后共 {} 条",
            fx_stats.events,
            fx_stats.fade,
            fx_stats.position,
            fx_stats.crop,
            fx_stats.color,
            events.len()
        );
        if fx_stats.clipped_out > 0 {
            log::warn!(
                "{} 个特效的时间窗口整个落在事件区间之外，已按边界值定格（通常意味着 \
                 BDN 导出的时码有误，值得回头查一下）",
                fx_stats.clipped_out
            );
        }
    }

    // 步骤 2：合并时间重叠的事件。
    //
    // 必须在特效展开**之后**：展开把每个效果折成逐帧事件，重叠区段因此天然落在
    // 帧边界上，切分不需要再动任何效果参数（Scenarist 是在展开前按 `GetEffect`
    // 截断效果窗口的，两条路等价，这条更不容易算错）。
    //
    // 也必须在 `remove_dupes` **之前**：切分产生的相邻同内容片段需要被并回去。
    let events = crate::bdn::overlap::merge_overlaps(events)?;

    // 步骤 3：合并连续相同事件。
    let events = crate::core::optim::remove_dupes(events, &doc.base_dir);
    let (events, redraw_flags) =
        crate::core::optim::add_periodic_refreshes(events, doc.fps.exact(), cfg.redraw_period);
    let video_w = doc.format.width as i32;
    let video_h = doc.format.height as i32;
    let screen = Rect::new(0, 0, video_w, video_h);
    let fps = doc.fps.exact();

    // 预处理：加载图像计算内容包围盒，过滤全透明事件。
    //
    // 每个事件的解码与包围盒计算彼此独立，按事件并行（对单 Epoch 的
    // 长特效序列尤其有效——这类文件的时间大头就在逐帧 PNG 解码上）。
    let n_ev = events.len();

    // 全屏画布检测：有些渲染器把每帧导出成整屏 PNG（而非贴合字幕的小图）。
    // 两种输入走同一条流水线——内容区域始终由 alpha 通道扫描得出（见
    // row_band_boxes），无需预先转换；但整屏输入每帧要多解码上百万像素，
    // 耗时显著更长，这里明确告知用户，避免误以为程序卡住。
    let full_screen_cnt = events
        .iter()
        .filter(|ev| {
            ev.graphics.iter().any(|g| {
                g.x == 0 && g.y == 0 && g.width >= doc.format.width && g.height >= doc.format.height
            })
        })
        .count();
    if full_screen_cnt * 2 > n_ev.max(1) {
        log::info!(
            "检测到全屏画布型 BDN：{}/{} 个事件的图像是 {}x{} 整屏 PNG",
            full_screen_cnt,
            n_ev,
            doc.format.width,
            doc.format.height
        );
        log::info!("  · 字幕区域会自动按 alpha 内容裁出，无需预先转换成非全屏素材");
        log::info!("  · 但逐帧解码整屏图像耗时显著更长，请以进度条为准");
    }

    log::info!("预分析 {} 个事件（计算内容包围盒）...", n_ev);
    let prog = crate::progress::reporter();
    prog.begin("preanalyze", "预分析事件", n_ev);
    let pre_threads = if cfg.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    } else {
        cfg.threads
    }
    .clamp(1, n_ev.max(1));

    // 每个事件的预处理产物：（内容盒, 各 Graphic 的内容框），屏幕绝对坐标。None = 该事件应跳过
    #[allow(clippy::type_complexity)]
    let pre: Vec<std::sync::Mutex<Option<Result<Option<(Vec<Rect>, Vec<Rect>)>>>>> =
        (0..n_ev).map(|_| std::sync::Mutex::new(None)).collect();
    {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let base_dir = &doc.base_dir;
        std::thread::scope(|scope| {
            for _ in 0..pre_threads {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= n_ev {
                            break;
                        }
                        let ev = &events[i];
                        let r = (|| -> Result<Option<(Vec<Rect>, Vec<Rect>)>> {
                            let img = ev
                                .load_composited_image(base_dir, false, cfg.color_matrix)
                                .with_context(|| format!("加载事件图像失败: {}", ev.tc_in))?;
                            let plane = plane_from_image(&img);
                            if plane.content_bbox().is_none() {
                                return Ok(None);
                            }
                            // 二维贪婪分解（近似像素级布局引擎）：把内容切成最多 4 个
                            // 贴合矩形，布局阶段才能据此拆出上下或左右两个窗口
                            let boxes: Vec<Rect> = row_band_boxes(&plane)
                                .into_iter()
                                .map(|b| Rect::new(ev.x as i32 + b.x, ev.y as i32 + b.y, b.w, b.h))
                                .map(|b| Rect::intersect(b, screen))
                                .filter(|b| b.w > 0 && b.h > 0)
                                .collect();
                            if boxes.is_empty() {
                                return Ok(None);
                            }
                            let gboxes = graphic_boxes(ev, &plane, screen);
                            Ok(Some((boxes, gboxes)))
                        })();
                        *pre[i].lock().unwrap() = Some(r);
                        prog.inc(1);
                    }
                });
            }
        });
    }

    prog.end();

    let mut items: Vec<EvItem> = Vec::with_capacity(n_ev);
    let mut metas: Vec<EventMeta> = Vec::with_capacity(n_ev);
    for (i, (ev, &redraw)) in events.iter().zip(redraw_flags.iter()).enumerate() {
        let Some((abs_boxes, gboxes)) = pre[i].lock().unwrap().take().expect("预处理结果缺失")?
        else {
            // 淡入的第一帧 alpha 恰好为 0，画面上本来就什么都没有——这是特效
            // 的正常产物，不是素材有问题。报成 WARN 会让每个带淡入的字幕都
            // 冒一条警告，把真正的"空事件"淹掉。
            let from_fade = ev
                .graphics
                .iter()
                .all(|g| g.fx.as_ref().is_some_and(|f| f.alpha <= 0.0));
            if from_fade {
                log::debug!("事件 {} 是淡入的起始帧（alpha=0），跳过", ev.tc_in);
            } else {
                log::warn!("事件 {} 无可见内容（全透明或完全在屏幕外），跳过", ev.tc_in);
            }
            continue;
        };
        metas.push(EventMeta {
            tc_in_ticks: ev.tc_in.to_pts_ticks() as i64,
            tc_out_ticks: ev.tc_out.to_pts_ticks() as i64,
            content_boxes: abs_boxes,
            graphic_boxes: gboxes,
        });
        items.push(EvItem {
            tc_in_ticks: ev.tc_in.to_pts_ticks() as i64,
            tc_out_ticks: ev.tc_out.to_pts_ticks() as i64,
            tc_in_str: format!("{}", ev.tc_in),
            tc_out_str: format!("{}", ev.tc_out),
            in_frames: ev.tc_in.frames as i64,
            out_frames: ev.tc_out.frames as i64,
            x: ev.x as i32,
            y: ev.y as i32,
            forced: ev.forced,
            redraw,
            event: ev,
        });
    }
    if items.is_empty() {
        anyhow::bail!("没有可编码的事件（全部为空或屏幕外）");
    }

    // Epoch 分组与窗口布局
    let contexts = find_epoch_contexts(&metas, screen, fps);
    log::info!("划分为 {} 个 Epoch", contexts.len());

    // 对象缓冲预检：窗口一旦超出解码器的 4 MB 对象缓冲，这个 Epoch 在 PGS 里
    // 根本无法表达。以前到 `set_pts_dts_sc` 才 `assert!("对象缓冲溢出")` 崩掉，
    // 用户只看到一行 panic。这里提前判定并给出可执行的提示。
    //
    // 预算按**双缓冲**算：同一窗口尺寸变化时 OidAllocator 会交替用两个槽
    // （PGS 要求同一 object_id 的尺寸不可变），所以峰值占用是两倍窗口面积。
    check_object_buffer(&contexts, &items)?;

    // ---- 并行编码：Epoch 之间相互独立（各自 EpochStart 重置解码器状态）----
    //
    // 两处跨 Epoch 的串行依赖用「先并行、后串行修正」处理：
    //   1. 合成号（composition_number）：并行时各自从 0 起编，事后统一重编号
    //   2. 跨 Epoch DTS 单调性：并行时按无前驱编码，事后逐个校验；
    //      若某 Epoch 的首个 DTS 早于前一 Epoch 的解码结束，则串行重编该 Epoch
    //      （Epoch 划分本就要求间隔 ≥ 全屏擦除时间，此路径实际极少触发）
    let n_ep = contexts.len();
    let n_threads = if cfg.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    } else {
        cfg.threads
    }
    .clamp(1, n_ep.max(1));

    /// (DisplaySet 序列, 首个 PCS 的 DTS)
    type EpochOut = (Vec<DisplaySet>, Option<i64>);
    let slots: Vec<std::sync::Mutex<Option<Result<EpochOut>>>> =
        (0..n_ep).map(|_| std::sync::Mutex::new(None)).collect();

    if n_threads > 1 {
        log::info!("并行编码 {} 个 Epoch（{} 线程）", n_ep, n_threads);
    }
    prog.begin("encode", "编码 Epoch", n_ep);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..n_threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n_ep {
                        break;
                    }
                    let ctx = &contexts[i];
                    let mut enc =
                        EpochEncoder::new(doc, cfg, &items[ctx.ev_start..ctx.ev_end], ctx, 0, None);
                    let r = enc.encode().map(|(ds, _)| (ds, enc.first_pcs_dts()));
                    *slots[i].lock().unwrap() = Some(r);
                    prog.inc(1);
                }
            });
        }
    });

    prog.end();

    // ---- 串行修正：校验跨 Epoch DTS、统一重编合成号 ----
    let mut epochs: Vec<Epoch> = Vec::with_capacity(n_ep);
    let mut pcs_id: u16 = 0;
    // 上一个 Epoch 的末 PTS：下一个 Epoch 的解码期下界（见下方校验的注释）
    let mut prev_epoch_end_pts: Option<i64> = None;
    for (ei, ctx) in contexts.iter().enumerate() {
        log::debug!(
            "编码 Epoch {}/{}：{} -> {}，{} 个事件，{} 个窗口",
            ei + 1,
            n_ep,
            items[ctx.ev_start].tc_in_str,
            items[ctx.ev_end - 1].tc_out_str,
            ctx.ev_end - ctx.ev_start,
            ctx.windows.len()
        );
        let (mut display_sets, first_dts) = slots[ei]
            .lock()
            .unwrap()
            .take()
            .expect("Epoch 编码结果缺失")?;

        // 跨 Epoch 解码期校验：并行编码时假设无前驱，此处补上。
        //
        // 参照必须是上一个 Epoch 的**末 PTS**，不是它 END 段的 DTS。
        // EpochStart 要擦除整个图形平面（1080p 64.8ms），一旦它的解码期
        // 与前一屏的显示期重叠，正在显示的字幕会被提前抹掉。END 段的 DTS
        // 早于末 PTS，用它做参照会漏判——实测漏掉 Epoch 2016 一处，
        // 合规校验报 "EpochStart DTS 早于上一 Epoch 末 PTS，解码冲突"。
        let violates = match (prev_epoch_end_pts, first_dts) {
            (Some(prev_pts), Some(first)) => first <= prev_pts,
            _ => false,
        };
        if violates {
            log::debug!("Epoch {} 与前一 Epoch 解码期重叠，串行重编码", ei + 1);
            let mut enc = EpochEncoder::new(
                doc,
                cfg,
                &items[ctx.ev_start..ctx.ev_end],
                ctx,
                0,
                prev_epoch_end_pts,
            );
            let (ds, _) = enc.encode()?;
            display_sets = ds;
        }
        // 记录本 Epoch 的末 PTS，作为下一个 Epoch 的解码期下界
        prev_epoch_end_pts = display_sets
            .last()
            .and_then(|ds| ds.segments.iter().map(|s| s.pts_ticks as i64).max());

        epochs.push(Epoch::new(display_sets));
    }

    // 图形平面的约束只跟 PCS.PTS 有关，与 DTS 怎么排无关，所以**先**跑它。
    //
    // 顺序反过来的代价是实打实的：解码顺序钳制会拼命前压 DTS 去保住某个 DS，
    // 而平面这一关随后又把它丢掉——白压。实测 chseng 33 秒处因此出现解码窗口
    // 中位 178 ms、最大 362 ms、相邻 DS 只剩 1 tick 余量的紧贴排布，碟机在那
    // 一段本就吃力。先做平面节流，解码顺序要安排的 DS 更少，前压自然更温和。
    //
    // `Keep` 策略下两道节流都只做前压、不做丢弃——保留每一帧特效是它的全部
    // 目的，丢了就自相矛盾了。
    let allow_drop = cfg.on_infeasible != OnInfeasible::Keep;
    let plane_dropped =
        enforce_plane_budget(&mut epochs, doc.fps.ticks_per_frame() as i64, allow_drop);
    // 解码顺序必须在重编合成号**之前**处理：它可能丢弃 DS，合成号要连续。
    let (_pulled, dropped, failed) = enforce_decode_order(&mut epochs, cfg.strict, allow_drop);

    if cfg.on_infeasible == OnInfeasible::Fail {
        let total = plane_dropped + dropped + failed;
        if total > 0 {
            anyhow::bail!(
                "解码器放不下 {total} 个 DisplaySet（其中 {} 个是对象解码超预算、\
                 {} 个是图形平面重绘超预算、{} 个不可丢弃），已按 --on-infeasible=fail 中止。\n\
                 成因几乎总是特效段逐帧重发大对象：一帧只够解约 667k 像素，整屏淡入\
                 在 23.976fps 下必然超预算。可选：\n\
                 · 该段改用更小的字幕区域（缩小 PNG 尺寸而非整屏）\n\
                 · 用 --on-infeasible=drop 让放不下的帧被丢掉（画面停在上一帧）\n\
                 · 用 --on-infeasible=keep 保留全部帧但接受 Scenarist 导入报错",
                dropped,
                plane_dropped,
                failed
            );
        }
    }

    // 丢弃过 DS 之后版本号会断档，必须补回来。见 [`renumber_versions`]。
    let revised = renumber_versions(&mut epochs);
    if revised > 0 {
        log::debug!(
            "丢弃 DS 后重排了 {} 处 PDS/ODS 版本号，序列重新连续",
            revised
        );
    }

    // 统一重编合成号（PCS 负载偏移 5..7：width2+height2+fps1 之后）
    for ep in epochs.iter_mut() {
        for ds in ep.display_sets.iter_mut() {
            if let Some(pcs) = ds.segments.first_mut() {
                debug_assert!(pcs.payload.len() >= 7);
                pcs.payload[5..7].copy_from_slice(&pcs_id.to_be_bytes());
            }
            pcs_id = pcs_id.wrapping_add(1);
        }
    }
    epochs.retain(|e| !e.display_sets.is_empty());
    Ok(epochs)
}

/// 把 PDS / ODS 的版本号重新排成连续序列，返回改动处数。
///
/// # 为什么必须有这一遍
///
/// `version_number` 是**碟机判断要不要重新载入**这份调色板/位图的唯一依据。
/// 前面两道节流（[`enforce_plane_budget`]、[`enforce_decode_order`]）会整个
/// 丢掉 DS，被丢掉的那些 DS 里的 PDS/ODS 也跟着没了——留下来的版本号于是
/// 从 5 直接跳到 7。合成号（composition_number）早就在丢弃之后统一重编了，
/// 版本号却一直没人管。
///
/// 后果只在碟机上：合规校验自己就会报「调色板 N 版本 X 未按 1 递增，解码器
/// 可能丢弃」。PDS 被丢弃 = 这一屏沿用上一份调色板 = 颜色错、闪一下。而
/// **PC 播放器根本不看版本号、每次都重载，所以这类缺陷在电脑上完全看不出来**，
/// 只在碟机上冒出来，还未必每次都冒——"有时候好有时候不好"的来历之一。
///
/// 丢弃只发生在逐帧特效那种密集段落，帧率越高越容易丢，所以 59.94fps 的特效
/// 字幕首当其冲。
///
/// # 重排规则：只补断档，不改语义
///
/// 版本号**变没变**是有意义的：没变代表内容没变、碟机可以继续用缓冲里那份。
/// 所以这里不是无脑 +1，而是照着原序列的"变/没变"走——原来变了就 +1，原来
/// 没变就沿用。断档补上了，编码器本来的意图一个字节都没改。
///
/// 版本号是 Epoch 内的状态（EpochStart 重置解码器），故逐 Epoch 独立处理。
fn renumber_versions(epochs: &mut [Epoch]) -> usize {
    use crate::pgs::segment::SegmentType;

    /// 原版本号 → 重排后版本号。原来变了就 +1，原来没变就沿用。
    fn next_of(prev: Option<(u8, u8)>, old: u8) -> u8 {
        match prev {
            Some((prev_old, prev_new)) if prev_old == old => prev_new,
            Some((_, prev_new)) => prev_new.wrapping_add(1),
            None => old, // 本 Epoch 首次出现，沿用原值
        }
    }

    let mut revised = 0usize;
    for ep in epochs.iter_mut() {
        // palette_id / object_id → (上一次的原版本号, 重排后的版本号)
        let mut pal: [Option<(u8, u8)>; 8] = [None; 8];
        let mut obj: std::collections::HashMap<u16, (u8, u8)> = std::collections::HashMap::new();

        for ds in ep.display_sets.iter_mut() {
            // 先把旧值读全再统一改写：一个对象在同一个 DS 里可能拆成多段
            // （SEQUENCE_FIRST/LAST），它们共用一个版本号，只能算一次。
            let mut pal_old: [Option<u8>; 8] = [None; 8];
            let mut obj_old: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
            for seg in ds.segments.iter() {
                match seg.segment_type {
                    // PDS 负载：palette_id(1) + palette_version_number(1) + 条目
                    SegmentType::Pds if seg.payload.len() >= 2 => {
                        let pid = seg.payload[0] as usize;
                        if pid < 8 && pal_old[pid].is_none() {
                            pal_old[pid] = Some(seg.payload[1]);
                        }
                    }
                    // ODS 负载：object_id(2) + object_version_number(1) + flags(1) + …
                    SegmentType::Ods if seg.payload.len() >= 3 => {
                        let oid = u16::from_be_bytes([seg.payload[0], seg.payload[1]]);
                        obj_old.entry(oid).or_insert(seg.payload[2]);
                    }
                    _ => {}
                }
            }

            let mut pal_new: [Option<u8>; 8] = [None; 8];
            for i in 0..8 {
                pal_new[i] = pal_old[i].map(|old| next_of(pal[i], old));
            }
            let obj_new: std::collections::HashMap<u16, u8> = obj_old
                .iter()
                .map(|(&oid, &old)| (oid, next_of(obj.get(&oid).copied(), old)))
                .collect();

            for seg in ds.segments.iter_mut() {
                match seg.segment_type {
                    SegmentType::Pds if seg.payload.len() >= 2 => {
                        let pid = seg.payload[0] as usize;
                        if let Some(n) = pal_new.get(pid).copied().flatten()
                            && seg.payload[1] != n
                        {
                            seg.payload[1] = n;
                            revised += 1;
                        }
                    }
                    SegmentType::Ods if seg.payload.len() >= 3 => {
                        let oid = u16::from_be_bytes([seg.payload[0], seg.payload[1]]);
                        if let Some(&n) = obj_new.get(&oid)
                            && seg.payload[2] != n
                        {
                            seg.payload[2] = n;
                            revised += 1;
                        }
                    }
                    _ => {}
                }
            }

            for i in 0..8 {
                if let (Some(old), Some(n)) = (pal_old[i], pal_new[i]) {
                    pal[i] = Some((old, n));
                }
            }
            for (oid, old) in obj_old {
                obj.insert(oid, (old, obj_new[&oid]));
            }
        }
    }
    revised
}

/// 对象缓冲预检：窗口面积（按双缓冲计）不得超过解码器的对象缓冲。
///
/// PG 解码器的对象缓冲是 4 MB；位图是 8 位索引，所以上限约等于 4 M 像素。
/// 一个 Epoch 的窗口是尺寸固定的，对象最大就是整个窗口，因此窗口面积直接
/// 决定能否装下。1080p 全屏才 2.07 M 像素，怎么放都够；4K 全屏 8.29 M 像素，
/// 单个窗口超过屏幕的一半就装不下了。
///
/// 这不是本编码器的限制，是规范的硬上限——任何 PGS 编码器都表达不了。
/// 所以这里如实报错并指出怎么改素材，而不是悄悄裁掉内容。
fn check_object_buffer(contexts: &[EpochContext], items: &[EvItem]) -> Result<()> {
    // 双缓冲：同一窗口尺寸变化时要两个槽并存（同 object_id 尺寸不可变）
    let budget = PGObjectBuffer::DECODED_BUF_SIZE;
    for ctx in contexts {
        let total: usize = ctx
            .windows
            .iter()
            .map(|w| 2 * (w.w as usize) * (w.h as usize))
            .sum();
        if total <= budget {
            continue;
        }
        let tc_in = items
            .get(ctx.ev_start)
            .map(|e| e.tc_in_str.as_str())
            .unwrap_or("?");
        let tc_out = items
            .get(ctx.ev_end.saturating_sub(1))
            .map(|e| e.tc_out_str.as_str())
            .unwrap_or("?");
        let dims: Vec<String> = ctx
            .windows
            .iter()
            .map(|w| format!("{}x{}", w.w, w.h))
            .collect();
        anyhow::bail!(
            "{} ~ {} 这段字幕的窗口（{}）需要 {:.1} MB 对象缓冲，超过 PG 解码器的 {:.0} MB 上限。
             这是蓝光规范的硬限制，任何 PGS 编码器都表达不了。请在素材侧处理：
             　· 缩小这段字幕图像的覆盖范围（窗口必须覆盖该段内所有帧内容的并集）；
             　· 或把这段特效拆成几段、彼此留出空档，让编码器能分成多个 Epoch 各自缩小窗口。",
            tc_in,
            tc_out,
            dims.join(" + "),
            total as f64 / (1024.0 * 1024.0),
            budget as f64 / (1024.0 * 1024.0),
        );
    }
    Ok(())
}

/// 单个 DS 的解码窗口（PTS − DTS）上限：两倍全屏擦除时间。
///
/// 1080p 为 2 × 5832 = 11664 tick（130 ms）。这个界不是拍的：
///   · 商业零售碟的 PCS 解码窗口最大 95.9 ms（GUOPEI / chseng），从不越过它；
///   · 合规校验里"WDS 解码耗时 ≤ 两倍全帧擦除"用的也是同一个数，
///     而 WDS 解码耗时 = 解码窗口 − 窗口擦除，所以卡住解码窗口即自动满足。
///
/// # 为什么只有这一级，不再往上放宽
///
/// 这里曾经有过三级阶梯：常规上限 → 1 秒 → 1.25 秒，理由是"前压是零损失的，
/// 放宽窗口比丢 DS 划算"。逻辑上没错，但那只看了编码器这一侧。前压把 DTS 往前
/// 搬，就意味着这份数据要**提前那么久送进解码器**：编码数据缓冲会被撑爆，对象
/// 槽也会在上一个引用它的画面显示之前被改写。同一份素材（GUOPEI.JT，59.94fps）
/// 实测：
///
/// | 窗口上限 | 保留 DS | 在途峰值 | 对 1 MiB | >100ms 对象改写 |
/// |---|---|---|---|---|
/// | 1.25 秒（三级阶梯） | 13008 | **2216 KB** | **216% ✗** | **254 处** |
/// | 400 ms | 12995 | 782 KB | 76% ✓ | 154 处 |
/// | 300 ms | 12991 | 654 KB | 64% ✓ | 121 处 |
/// | **130 ms（现行）** | **12985** | **306 KB** | **30% ✓** | **0 处** |
///
/// 三级阶梯多留 23 个 DS（0.18%），代价是缓冲超标一倍多、外加 254 处深达一秒
/// 的对象改写，碟机上是**字幕撕裂、像素丢失，并连视频一起卡顿**。这个交换不值。
fn max_decode_window(video_w: i64, video_h: i64) -> i64 {
    2 * PGDecoderModel::copy_gp_ticks(video_w * video_h)
}

/// 强制 Scenarist 的解码顺序约束：`PCS.DTS(n) > END.PTS(n-1)`。
///
/// # 这条判据是 Scenarist 实测给出的，不是推的
///
/// Scenarist UHD/BD 导入 001HDR.pes 时报：
/// `DTS of ICS(or PCS) is less than PTS of previous END.`
/// 并指向 ES 偏移 0x8DAB8C。逐段核对该处：
/// ```text
/// #2029 END  PTS=4285714
/// #2030 PCS  DTS=4285451   ← 比上一个 END 的 PTS 早 263 tick
/// ```
/// 而该文件里**第一处**违反本条的位置正是 0x8DAB8C（共 276 处），
/// 偏移逐字节吻合。含义很直白：解码器必须解完第 n-1 个 DS 的全部对象，
/// 才能开始第 n 个。
///
/// # 参考样本定义"能播"，Scenarist 定义"能导入"
///
/// 商业零售碟违反这条成千上万次（GUOPEI.FT 3665 次）照样能播：那是从碟上
/// demux 下来的**成品流**，Scenarist 的**导入校验比碟上实际流更严**。早先把
/// 参考样本当成合规上限，正是这条判据被误删的原因。
///
/// # 两步处理
///
/// **一、把上一个 DS 的 DTS 往前压。** 一个 DS 内除 PCS PTS 与 WDS PTS 锚定
/// 显示时刻外，其余时间戳全是 `DTS + 常量偏移`——END.PTS 也是。所以整体前移 δ
/// 后约束即被满足，而 PCS PTS 不变（**零滞后**）、所有段 PTS 只减不增
/// （"段 PTS ≤ PCS PTS" 仍成立）、PDS 的 `PTS == DTS` 仍成立。前压的额度封在
/// [`max_decode_window`]，理由见那里的实测表。
///
/// **二、压到头还是放不下，才丢弃那一个 DS（仅严格模式）。** 前压只能搬运欠账，
/// 不能消除它。一帧（23.976fps = 3754 tick）只够解 `3754 × 16e6 / 90000 ≈ 667k`
/// 像素；对象更大、又逐帧重发时，欠账每帧累积。前后没有空档摊掉，唯一的出路就是
/// 少发一帧位图：画面停留在上一帧，**时码一个不动，零滞后**，只损失该特效段的
/// 时间分辨率。丢弃逐个判断（丢一个腾出时间，下一个往往就赶得上），所以散成
/// 隔帧，不会连成一段冻结。
///
/// 丢弃有两条安全线：EpochStart 不能丢（Epoch 靠它建立）；本 DS 或下一个 DS 是
/// 纯调色板更新的也不能丢（调色板更新引用的是前面 Acquisition 送出的对象）。
///
/// 正向钳制做不到：把 DTS 往后抬会让 DS 内的 ODS 段链越过 PCS PTS，产出畸形
/// DS；后移 PTS 会滞后。实测靠这两者满足时序要付 3932 帧的代价。
///
/// # `strict = false`（仅输出 SUP）走商业碟的时序剖面
///
/// 这条判据是 Scenarist 的**导入**检查，不是播放要求。仅输出 SUP（tsMuxeR 封装、
/// 只在碟机上播）时按商业碟来：
///
/// * **不丢 DS**：压不下去就留着违规；
/// * **前压不越过"改写下限"**（见 [`overwrite_floors`]）：不为了少一处解码期重叠
///   而让对象槽被提前改写。
///
/// 实测（GUOPEI.FT，与同一部片的商业零售碟对照）：
///
/// | | 商业零售碟 | 宽松（无改写下限） | 宽松（现行） |
/// |---|---|---|---|
/// | 源帧全部有更新 | 11720/11720 | 11720/11720 | 11720/11720 |
/// | 解码期重叠（本条违例） | 3665 | 273 | 278 |
/// | PCS 解码窗口最大 | 95.9 ms | 129.6 ms | **94.1 ms** |
/// | 对象改写提前 >34 / >60 ms | 1353 / 0 | 931 / 719 | **0 / 0** |
///
/// 代价是这个 SUP 不保证能被 Scenarist 导入——本来就不是给它用的。
///
/// 返回 (前移的 DS 数, 丢弃的 DS 数, 仍违规的 DS 数)。
fn enforce_decode_order(
    epochs: &mut [Epoch],
    strict: bool,
    allow_drop: bool,
) -> (usize, usize, usize) {
    use crate::pgs::segment::SegmentType;

    // 丢不丢是两级开关：宽松模式（仅 SUP）本来就不丢；`Keep` 策略也不丢。
    let may_drop = strict && allow_drop;

    /// 重压的最大轮数。每轮至少丢掉一个 DS（否则就收敛退出），正常几轮就收敛。
    const MAX_ROUNDS: usize = 64;

    // 视频尺寸取自首个 PCS 负载（width2 + height2）
    let max_window = epochs
        .iter()
        .flat_map(|e| e.display_sets.iter())
        .find_map(|ds| {
            let p = &ds.segments.first()?.payload;
            (p.len() >= 4).then(|| {
                let w = u16::from_be_bytes([p[0], p[1]]) as i64;
                let h = u16::from_be_bytes([p[2], p[3]]) as i64;
                max_decode_window(w, h)
            })
        })
        .unwrap_or_else(|| max_decode_window(1920, 1080));

    let mut pulled = 0usize;
    let mut dropped = 0usize;
    let mut total_shift: i64 = 0;
    let mut worst: i64 = 0;
    let mut failed = 0usize;

    for _round in 0..MAX_ROUNDS {
        // ---- 一级：反向前压 ----
        {
            // 宽松模式的前压不许越过"改写下限"（见 [`overwrite_floors`]）。
            //
            // 宽松模式前压只是为了少一些解码期重叠，而那条规则本来就是
            // Scenarist 的导入判据、宽松模式并不需要；为它把 DTS 往前搬，却会让
            // 对象槽在上一个用它的画面显示之前就被改写。实测（GUOPEI.FT）不设
            // 这道下限时，改写提前量超过 60 ms 的有 719 处、最深 96 ms——恰好是
            // "窗口上限 129.6 ms − 两帧"；同一部片的商业碟一处都没有超过 60 ms。
            // 两害相权：解码期重叠商业碟自己就有 3665 处照样能播，对象被提前改写
            // 却是撕裂的直接来源。
            //
            // 严格模式不设下限：Scenarist 判据是硬性的，压不够就只能丢帧。
            let ow_floor = if strict {
                Vec::new()
            } else {
                overwrite_floors(epochs)
            };
            let mut all: Vec<&mut DisplaySet> = Vec::new();
            for ep in epochs.iter_mut() {
                all.extend(ep.display_sets.iter_mut());
            }
            // floor = 下一个 DS 的 PCS DTS，本 DS 的 END.PTS 必须严格小于它
            let mut floor: Option<i64> = None;
            for (k, ds) in all.iter_mut().enumerate().rev() {
                let (Some(pcs), Some(end)) = (ds.segments.first(), ds.segments.last()) else {
                    continue;
                };
                // u32 → 有符号还原。码流字段是无符号的，但这里的算术必须有符号：
                // 不还原的话，一个回绕成 42 亿的负 DTS 会被当成"极晚的时刻"，
                // 算出几十亿 tick 的 shift 把整条段链挪乱。
                let pcs_pts = u32_to_ticks(pcs.pts_ticks);
                let dts = u32_to_ticks(pcs.dts_ticks);
                let end_pts = u32_to_ticks(end.pts_ticks);
                // 还原后仍非法的（DTS 晚于 PTS、或负值）说明是上游缺陷留下的坏 DS。
                // 前压帮不了它——照原样放过，让合规校验如实报出来，别在这里放大。
                if !(0..=pcs_pts).contains(&dts) {
                    floor = Some(dts);
                    continue;
                }
                let cur = match floor {
                    Some(f) if end_pts >= f => {
                        // 取严格小于：Scenarist 的文案是 "less than"，等号本应合法，
                        // 但多让 1 tick 的成本可忽略，换掉判据边界上的不确定性。
                        let want = end_pts - f + 1;
                        // 前压后解码窗口不得超过本级上限，也不得把 DTS 压成负数
                        let mut room = max_window.saturating_sub(pcs_pts - dts).max(0);
                        if let Some(&Some(ow)) = ow_floor.get(k) {
                            room = room.min((dts - ow).max(0));
                        }
                        let shift = want.min(room).min(dts);
                        if shift > 0 {
                            for seg in ds.segments.iter_mut() {
                                seg.dts_ticks = ticks_to_u32(u32_to_ticks(seg.dts_ticks) - shift);
                                // PCS/WDS 的 PTS 锚定显示时刻，不能动
                                if !matches!(seg.segment_type, SegmentType::Pcs | SegmentType::Wds)
                                {
                                    seg.pts_ticks =
                                        ticks_to_u32(u32_to_ticks(seg.pts_ticks) - shift);
                                }
                            }
                            pulled += 1;
                            total_shift += shift;
                            worst = worst.max(shift);
                        }
                        dts - shift
                    }
                    _ => dts,
                };
                floor = Some(cur);
            }
        }

        // ---- 二级：仍违规处丢弃"挡路"的那个 DS ----
        //
        // 扁平索引 → (epoch, ds)，方便定位前驱并做安全性判断。
        let flat: Vec<(usize, usize)> = epochs
            .iter()
            .enumerate()
            .flat_map(|(ei, ep)| (0..ep.display_sets.len()).map(move |di| (ei, di)))
            .collect();
        fn get<'e>(e: &'e [Epoch], flat: &[(usize, usize)], k: usize) -> &'e DisplaySet {
            let (ei, di) = flat[k];
            &e[ei].display_sets[di]
        }

        // 前向模拟解码器：`free` = 最后一个**保留下来**的 DS 解完对象的时刻。
        //
        // 早先的写法是"凡违规就标记它的前驱"，一整串连续违规会被**一次性**全部
        // 标记——实测 001HDR 因此出现 13 段最长 47 帧（2 秒）的画面冻结。
        // 正确的做法是逐个判断：丢掉一个之后解码器就腾出了时间，下一个通常就
        // 赶得上，丢弃自然散成隔帧，观感从"冻结两秒"变成"该特效段帧率减半"。
        let mut victims: Vec<usize> = Vec::new();
        let mut free: Option<i64> = None;
        // 上一个保留下来的 DS，以及把它计入之前解码器的空闲时刻（"先删清屏"用）
        let mut prev_kept: Option<usize> = None;
        let mut free_before_prev: Option<i64> = None;
        for k in 0..flat.len() {
            let cur = get(epochs, &flat, k);
            let (Some(c_pcs), Some(c_end)) = (cur.segments.first(), cur.segments.last()) else {
                continue;
            };
            // 与一级同样按有符号还原：回绕值在这里会被误判成"很晚的 DTS"，
            // 进而把后面一串 DS 全判成赶不上、成批丢弃。
            let dts = u32_to_ticks(c_pcs.dts_ticks);
            let end_pts = u32_to_ticks(c_end.pts_ticks);
            let pcs_pts = u32_to_ticks(c_pcs.pts_ticks);
            // 先删清屏（Scenarist 的做法）：本 DS 赶不上、而紧挨在前的是一个纯清屏时，
            // 删掉那个清屏——上一句多停几帧、直接被这一句替换——而不是丢掉这一句。
            // 删清屏只是让旧字幕晚走一会儿；丢内容帧是画面真没了。
            if may_drop
                && free.is_some_and(|f| dts < f)
                && let Some(p) = prev_kept
                && clear_can_yield(get(epochs, &flat, p), cur, pcs_pts, max_window)
                && free_before_prev.is_none_or(|f| dts >= f)
            {
                victims.push(p);
                free = Some(end_pts);
                prev_kept = Some(k);
                // free_before_prev 不变：删掉清屏后，本 DS 之前的解码器状态就是它
                continue;
            }
            match free {
                // 解码器还没空出来，本 DS 赶不上
                Some(f) if dts < f => {
                    let next_is_pu =
                        k + 1 < flat.len() && is_palette_update(get(epochs, &flat, k + 1));
                    // EpochStart 是 Epoch 的锚点；纯调色板更新的 PDS 是相对上一帧的
                    // 差分，丢了后续颜色全错；下一个 DS 若是调色板更新，它要引用本
                    // DS 送出的对象，本 DS 也不能丢。
                    // 宽松模式一个都不丢：留着违规才是商业碟的做法
                    if !may_drop || is_epoch_start(cur) || is_palette_update(cur) || next_is_pu {
                        failed += 1;
                        free_before_prev = free;
                        prev_kept = Some(k);
                        free = Some(end_pts); // 丢不掉只能接受，继续往后推
                    } else {
                        victims.push(k); // 丢掉它，`free` 不变 → 下一个 DS 时间更宽裕
                    }
                }
                _ => {
                    free_before_prev = free;
                    prev_kept = Some(k);
                    free = Some(end_pts);
                }
            }
        }
        // 宽松模式到此为止：不丢弃；丢不动了也到此为止
        if !may_drop || victims.is_empty() {
            break;
        }
        failed = 0; // 本轮先靠丢弃解决，违规计数下一轮重算

        let kill: std::collections::HashSet<(usize, usize)> =
            victims.iter().map(|&k| flat[k]).collect();
        for (ei, ep) in epochs.iter_mut().enumerate() {
            let mut di = 0usize;
            ep.display_sets.retain(|_| {
                let keep = !kill.contains(&(ei, di));
                di += 1;
                keep
            });
        }
        dropped += kill.len();
        // 丢弃后时间线变宽，回到一级重压
    }

    if pulled > 0 {
        log::info!(
            "解码顺序钳制：前移 {} 次（平均 {:.0} tick，最大 {} tick = {:.1} ms），PTS 未变",
            pulled,
            total_shift as f64 / pulled as f64,
            worst,
            worst as f64 / 90.0
        );
    }
    if dropped > 0 {
        log::warn!(
            "解码工作量超预算，丢弃 {} 个 DS（对象逐帧重发超过解码器 {} Mpx/s 的预算；\
             时码未动、无滞后，仅该处时间分辨率下降）",
            dropped,
            PGDecoderModel::RD / 1_000_000
        );
    }
    if failed > 0 {
        if strict {
            log::warn!(
                "{} 处解码顺序无法满足且不可丢弃（EpochStart 或调色板链依赖），\
                 Scenarist 导入可能在此报 \"DTS of ICS(or PCS) is less than PTS of previous END\"",
                failed
            );
        } else {
            // 宽松模式下这不是缺陷，是刻意选择：商业零售碟在同一部片上违反
            // 985 次，换来的是解码窗口不超过一档、对象缓冲零深度重叠
            log::info!(
                "{} 处保留解码顺序违规（与商业碟同一做法：不深压 DTS，换取碟机不撕裂）；\
                 该 SUP 不保证能被 Scenarist 导入",
                failed
            );
        }
    }
    (pulled, dropped, failed)
}

/// 图形平面负载的容限倍数（相对 `RC = 32 Mpx/s` 的每帧预算）。
///
/// # 这个数是逆向"正确样本"实测出来的，不是估的
///
/// 以"一帧的全部平面工作量 / RC"为占用率：
///
/// | 素材 | 帧率 | 单帧峰值 | 1 秒滚动峰值 | 丢帧 |
/// |---|---|---|---|---|
/// | `测试/正确/001HDR`（成熟软件） | 23.976 | 111.2% | 109.0% | **0** |
/// | `测试/正确/003HDR`（成熟软件） | 23.976 | 116.0% | 113.7% | **0** |
/// | `参考样本/正确/GUOPEI.FT`（成熟软件） | 59.94 | 186.4% | 185.0% | **0** |
/// | `参考样本/正确/chseng.FT`（成熟软件） | 59.94 | 194.3% | 192.8% | **0** |
/// | 本编码器（放宽前） | 59.94 | 153.1% | 101.5% | 136 个 DS |
///
/// 也就是说成熟商业软件**把平面负载开到 RC 的近两倍**，一帧都不丢，碟机
/// 照样流畅播放。原因很直白：`RC = 32 Mpx/s` 是规范要求解码器**至少**达到的
/// 下限（32 Mpx × 4 B ≈ 128 MB/s），不是硬件的吞吐上限——1920×1080×4 B×60fps
/// ≈ 0.5 GB/s 对任何现代解码芯片都是小量。拿"规范下限"当"硬件天花板"去卡，
/// 就会把商业碟天天在做的事判成违规，并为此丢掉本来完全能显示的帧。
///
/// 所以闸门取 **2.0**：比成熟软件实测的最坏值（194.3%）还高，留出余量。
/// 含义是"只有比商业零售碟更极端的负载才动手"——真实素材不会碰到它。
/// 这条线只在结构性异常（窗口面积远超内容、DS 密度又持续爆表）时才起作用，
/// 超出时丢掉的 DS 会在日志里如实报出，见 [`enforce_plane_budget`]。
pub(crate) const PLANE_LOAD_ENVELOPE: i64 = 2;

/// 强制图形平面的重绘节流：**碟机流畅播放的软约束**。
///
/// # 为什么 `enforce_decode_order` 管不住这件事
///
/// PG 解码器有两条速率不同、彼此独立的流水线：
///
/// * `RD = 16 Mpx/s` —— 对象解码（RLE → 位图，写进对象缓冲）
/// * `RC = 32 Mpx/s` —— 图形平面拷贝（对象缓冲 → 平面，含窗口擦除）
///
/// [`enforce_decode_order`] 约束的是第一条：`PCS.DTS(n) ≥ END.PTS(n-1)`，
/// 而 END.PTS = DTS + Σ对象解码，**不含平面拷贝**。这没写错——对象缓冲与平面
/// 确实是两级流水，拷贝可以和下一个 DS 的解码并行。
///
/// 但**平面只有一块**，而且它锚在显示时刻上：第 n 帧的重绘必须在第 n+1 帧的
/// 重绘开始前做完，不像解码可以靠前压去借前面的空闲。借不到就只能拖着。
///
/// # 判据：模拟平面，且只在**确认持续超载**的地方动手
///
/// 判据经过三轮碟机实测才收敛，走过的弯路都记在这里：
///
/// **错误一：不管。** chseng 59.94fps 31 秒处平面占用 139%，碟机可见卡顿。
/// （注：那次实测用的流同时带着解码顺序违规与 PTS 累积滞后两个独立缺陷，
/// 无法把这笔账单独记在平面负载上。）
///
/// **错误二：按窗口大小排整帧格点。** 想法是"一次重绘要 k 帧，合成就隔 k 帧"，
/// 图个间隔均匀。但它只看窗口尺寸、不看 DS 的实际密度——窗口偏大而 DS 本来
/// 就稀疏的地方照样被强行降速，碟机上看就是"抽帧"。
///
/// **错误三：只看瞬时滞后。** 短促爆发后面的空档本来就能追回来，白丢。
///
/// 所以最终判据（模拟平面 + 持续超载）保留，只把**门限**按逆向结果重标定。
///
/// # 门限的两次修正
///
/// 第一版门限是"一秒窗口内的平面工作量 > 1 秒"（即 100%）。那是把
/// `RC = 32 Mpx/s` 这个**规范标称值**当成了硬件天花板。逆向成熟软件后确认
/// 不是（见 [`PLANE_LOAD_ENVELOPE`] 的实测表）：
///
/// | 同一部片 | 一秒窗口平面峰值 | 单帧峰值 | 丢帧 |
/// |---|---|---|---|
/// | 商业零售碟 GOUPEI.FT（59.94fps） | **185.0%** | 186.4% | **0** |
/// | 商业零售碟 chseng.FT（59.94fps） | **192.8%** | 194.3% | **0** |
/// | 本编码器（放宽前） | 101.5% | 153.1% | **136 个 DS** |
///
/// 也就是说按 100% 卡，等于把商业碟天天在做的事判成违规，并为此丢掉本来
/// 完全能显示的帧。闸门抬到 [`PLANE_LOAD_ENVELOPE`]（= 2.0，高于成熟软件
/// 实测最坏值 194.3%）。
///
/// 曾经担心"跨帧率外推经验值"：早先按 23.976fps 商业碟的 107%/111% 外推到
/// 59.94fps（容限 125%）时，chseng 上碟机实测出现"字幕与视频同时卡顿"
/// （一秒峰值 118%、最大滞后 373 ms）。但同一条结论现在被更强的证据推翻：
/// **同一部 chseng 的商业零售碟实测一秒峰值 192.8%、单帧 194.3%，一帧不丢，
/// 碟机正常播放**。118% 会卡、192.8% 不卡，只能说明当年那次卡顿的成因不在
/// 平面负载（那版流另有解码顺序违规与 PTS 累积滞后）。因此不再按帧率外推，
/// 直接取成熟软件实测包络。
///
/// 真实素材（001~004HDR、GOUPEI.FT、chseng.FT）在新门限下都是**零丢弃**：
/// 实测的平面峰值 95%~153%，全在包络之内。
///
/// 纯调色板更新只换 CLUT、不碰平面，成本为 0，也永远不被丢——调色板动画那
/// 部分始终是满帧率的。
///
/// 返回丢弃的 DS 数。
fn enforce_plane_budget(epochs: &mut [Epoch], frame_ticks: i64, allow_drop: bool) -> usize {
    if !allow_drop {
        // `Keep` 策略：只做窗口摊平分析之外的事，一个 DS 都不丢
        return 0;
    }
    let n = plane_throttle_pass(epochs, frame_ticks.max(1));
    if n > 0 {
        log::warn!(
            "图形平面重绘超预算，丢弃 {} 个 DS（窗口逐帧重绘超过解码器 {} Mpx/s 平面速率的 {} 倍，\
             已高于成熟商业软件实测的最坏值 194.3%，属结构性异常；时码未动、无滞后）",
            n,
            PGDecoderModel::RC / 1_000_000,
            PLANE_LOAD_ENVELOPE,
        );
    }
    n
}

/// 跑一趟平面节流，返回丢弃的 DS 数。
fn plane_throttle_pass(epochs: &mut [Epoch], frame_ticks: i64) -> usize {
    // 一次全窗口重绘的耗时，逐 DS 摊平（窗口是 Epoch 级的，WDS 只在首个 DS 出现）
    let mut flat: Vec<(usize, usize, i64, i64)> = Vec::new(); // (ei, di, pts, cost)
    for (ei, ep) in epochs.iter().enumerate() {
        let mut win_ticks: i64 = 0;
        for (di, ds) in ep.display_sets.iter().enumerate() {
            let area: i64 = ds
                .segments
                .iter()
                .filter(|s| s.segment_type == crate::pgs::segment::SegmentType::Wds)
                .map(|s| window_areas(&s.payload))
                .sum();
            if area > 0 {
                win_ticks = PGDecoderModel::copy_gp_ticks(area);
            }
            let Some(pcs) = ds.segments.first() else {
                continue;
            };
            // 纯调色板更新不碰平面
            if is_palette_update(ds) {
                continue;
            }
            flat.push((ei, di, u32_to_ticks(pcs.pts_ticks), win_ticks));
        }
    }

    // 一秒窗口内的平面负载。前缀和 + 二分，避免逐点重扫成 O(n²)。
    let mut prefix: Vec<i64> = Vec::with_capacity(flat.len() + 1);
    prefix.push(0);
    for &(_, _, _, w) in &flat {
        prefix.push(prefix.last().unwrap() + w);
    }
    let times: Vec<i64> = flat.iter().map(|&(_, _, t, _)| t).collect();
    // 门限是 `PLANE_LOAD_ENVELOPE` 倍而不是 1 倍：成熟商业软件实测到 192.8% 仍
    // 一帧不丢，按 100% 卡等于把商业碟的日常判成违规（见 [`PLANE_LOAD_ENVELOPE`]）。
    let sustained_over = |idx: usize| -> bool {
        let pts = times[idx];
        let half = PGDecoderModel::FREQ / 2;
        let lo = times.partition_point(|&t| t < pts - half);
        let hi = times.partition_point(|&t| t <= pts + half);
        prefix[hi] - prefix[lo] > PGDecoderModel::FREQ * PLANE_LOAD_ENVELOPE
    };

    let mut kill: Vec<(usize, usize)> = Vec::new();
    let mut free: Option<i64> = None;
    for idx in 0..flat.len() {
        let (ei, di, deadline, win_ticks) = flat[idx];
        let ds = &epochs[ei].display_sets[di];
        // 重绘尽量晚开始（正好赶上显示），但不能早于平面空出来的时刻
        let start = free.map_or(deadline - win_ticks, |f| f.max(deadline - win_ticks));
        let finish = start + win_ticks;
        let hot = sustained_over(idx);
        if finish - deadline > frame_ticks * PLANE_LOAD_ENVELOPE && hot && !is_epoch_start(ds) {
            // 下一个 DS 是纯调色板更新的话，它要靠本 DS 摆好的画面
            let next_is_pu = epochs[ei]
                .display_sets
                .get(di + 1)
                .is_some_and(is_palette_update);
            if !next_is_pu {
                kill.push((ei, di)); // 少发这一帧合成，`free` 不变 → 下一帧更宽裕
                continue;
            }
        }
        // 不热的地方不许把欠账背走：这一段既然一秒内装得下，平面就会在接下来的
        // 空档里追平。继续累积只会把债带进下一个热区，到那里一次性爆发成连续
        // 丢弃——实测出现过 5 帧连丢（83 ms 冻结），比分散的单帧难看得多。
        free = Some(if hot {
            finish
        } else {
            finish.min(deadline + frame_ticks * PLANE_LOAD_ENVELOPE)
        });
    }

    if kill.is_empty() {
        return 0;
    }
    let dropped = kill.len();
    let doomed: std::collections::HashSet<(usize, usize)> = kill.into_iter().collect();
    for (ei, ep) in epochs.iter_mut().enumerate() {
        let mut di = 0usize;
        ep.display_sets.retain(|_| {
            let keep = !doomed.contains(&(ei, di));
            di += 1;
            keep
        });
    }
    dropped
}

/// WDS 负载里所有窗口的面积之和。
///
/// 布局：`number_of_windows(1)` 后每个窗口 9 字节
/// （`id(1) + x(2) + y(2) + w(2) + h(2)`）。
fn window_areas(payload: &[u8]) -> i64 {
    let Some(&n) = payload.first() else {
        return 0;
    };
    let mut total = 0i64;
    for i in 0..n as usize {
        let k = 1 + i * 9;
        if payload.len() < k + 9 {
            break;
        }
        let w = u16::from_be_bytes([payload[k + 5], payload[k + 6]]) as i64;
        let h = u16::from_be_bytes([payload[k + 7], payload[k + 8]]) as i64;
        total += w * h;
    }
    total
}

/// 该 DS 是否为 EpochStart（PCS 负载偏移 7 = composition_state）。
/// "先删清屏"的条件：`clear` 是紧挨在 `cur` 前面的纯清屏，删掉它画面上不会出错。
///
/// * `clear` 不显示任何对象，也不是 EpochStart / 纯调色板更新（那两种有别的职责）；
/// * `cur` 要显示对象，并且会重绘窗口（带 WDS，或本身就是 EpochStart 清整屏）——
///   旧字幕由它完整替换，不会残留在没被重画的窗口里；
/// * 旧字幕因此多停留的时间不超过解码窗口上限（约 3 帧）：这种冲突只出现在两句之间
///   的空档短于解码时间时，停得更久就不是这条规则该管的了。
fn clear_can_yield(clear: &DisplaySet, cur: &DisplaySet, cur_pts: i64, max_window: i64) -> bool {
    use crate::pgs::segment::SegmentType;
    let Some(clear_pcs) = clear.segments.first() else {
        return false;
    };
    let n_objects = |ds: &DisplaySet| ds.segments.first().and_then(|s| s.payload.get(10)).copied();
    let refreshes = is_epoch_start(cur)
        || cur
            .segments
            .iter()
            .any(|s| s.segment_type == SegmentType::Wds);
    n_objects(clear) == Some(0)
        && !is_epoch_start(clear)
        && !is_palette_update(clear)
        && n_objects(cur).is_some_and(|n| n > 0)
        && !is_palette_update(cur)
        && refreshes
        && cur_pts - u32_to_ticks(clear_pcs.pts_ticks) <= max_window
}

fn is_epoch_start(ds: &DisplaySet) -> bool {
    ds.segments
        .first()
        .and_then(|s| s.payload.get(7))
        .is_some_and(|&v| v == 0x80)
}

/// 每个 DS 的"改写下限"：它的 ODS 要写入的对象槽，上一次被哪个 DS 用来合成、
/// 那个 DS 的显示时刻（PCS PTS）。没有这种前驱（槽在本 Epoch 里第一次用）时为 `None`。
///
/// 解码早于这个时刻开始，就意味着对象槽在**上一个用它的画面显示之前**就被
/// 改写了——那一屏合成时读到的是新内容或写了一半的内容，碟机上表现为撕裂、
/// 像素缺失或提前闪出下一帧。按 [`crate::core::oid`] 的双缓冲交替，这个前驱
/// 通常是往前第二个 DS。
///
/// 顺序与 `epochs` 展平后的 DS 顺序一致。EpochStart 清空对象缓冲，前驱不跨 Epoch。
fn overwrite_floors(epochs: &[Epoch]) -> Vec<Option<i64>> {
    use crate::pgs::segment::SegmentType;
    let mut out = Vec::new();
    for ep in epochs {
        // object_id → 最近一个合成它的 DS 的 PTS
        let mut last_use: std::collections::HashMap<u16, i64> = std::collections::HashMap::new();
        for ds in &ep.display_sets {
            let floor = ds
                .segments
                .iter()
                .filter(|s| s.segment_type == SegmentType::Ods && s.payload.len() >= 4)
                .filter(|s| s.payload[3] & 0x80 != 0) // 只看首片：一个对象一次
                .filter_map(|s| last_use.get(&u16::from_be_bytes([s.payload[0], s.payload[1]])))
                .copied()
                .max();
            out.push(floor);
            if let Some(pcs) = ds.segments.first() {
                let pts = u32_to_ticks(pcs.pts_ticks);
                for oid in composed_objects(&pcs.payload) {
                    last_use.insert(oid, pts);
                }
            }
        }
    }
    out
}

/// PCS 负载里合成的全部 object_id（负载布局见 `Segment::pcs`）。
fn composed_objects(pcs: &[u8]) -> Vec<u16> {
    let n = pcs.get(10).copied().unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(n);
    let mut off = 11usize;
    for _ in 0..n {
        let Some(obj) = pcs.get(off..off + 8) else {
            break;
        };
        out.push(u16::from_be_bytes([obj[0], obj[1]]));
        // bit7 = object_cropped_flag：带裁剪参数时多 8 字节
        off += if obj[3] & 0x80 != 0 { 16 } else { 8 };
    }
    out
}

/// 该 DS 是否为纯调色板更新（PCS 负载偏移 8 = palette_update_flag）。
fn is_palette_update(ds: &DisplaySet) -> bool {
    ds.segments
        .first()
        .and_then(|s| s.payload.get(8))
        .is_some_and(|&v| v != 0)
}

/// 每个 `<Graphic>` 各自的内容框（屏幕绝对坐标，按 alpha 裁过）。
///
/// 相当于 Scenarist 导入 BDN 时的"自动裁切"：它以每个 Graphic 为单位定窗口
/// （见 `layout::scenarist_split`）。`plane` 是事件合成图（原点在事件包围盒左上角）。
/// 单个 Graphic 就是整张图的内容框；Graphic 互相重叠时取到的是合成后的像素，
/// 重叠的两个框本来也分不开，不影响结果。
fn graphic_boxes(ev: &crate::bdn::BdnEvent, plane: &Plane, screen: Rect) -> Vec<Rect> {
    let to_screen = |b: Rect, ox: i32, oy: i32| {
        Rect::intersect(
            Rect::new(ev.x as i32 + ox + b.x, ev.y as i32 + oy + b.y, b.w, b.h),
            screen,
        )
    };
    if ev.graphics.len() <= 1 {
        return plane
            .content_bbox()
            .map(|b| to_screen(b, 0, 0))
            .filter(|b| b.w > 0 && b.h > 0)
            .into_iter()
            .collect();
    }
    ev.graphics
        .iter()
        .filter_map(|g| {
            let (ox, oy) = (g.x as i32 - ev.x as i32, g.y as i32 - ev.y as i32);
            let region = Rect::new(ox, oy, g.width as i32, g.height as i32);
            let b = plane.crop(region).content_bbox()?;
            Some(to_screen(b, ox.max(0), oy.max(0)))
        })
        .filter(|b| b.w > 0 && b.h > 0)
        .collect()
}

/// 把一帧的内容分解为最多 4 个贴合的矩形（近似像素级布局引擎）。
///
/// 布局引擎只能看到这里给出的盒子，所以分解质量直接决定窗口能不能拆好。
/// 早期实现按空行间隙切"行带"、每带取全带 x 跨度，有两个盲区：
///   · 同一行范围内左右分列的内容（左右分栏、角标+对白）被并成一个横贯宽盒，
///     垂直分割线因此永远无解；
///   · L 形内容（右上竖条 + 底部横条）在 y 方向连续、列投影又被占满，
///     整个 L 被并成一个大矩形，两个方向都看不出可拆。
///
/// 改为二维贪婪分解：从内容包围盒出发，反复挑收益最大的一刀（行或列）
/// 切成两个贴合子盒，直到盒数用尽或再切也省不下面积。行、列对称处理，
/// 因此上下与左右布局同等对待。
fn row_band_boxes(plane: &Plane) -> Vec<Rect> {
    /// 盒数上限：布局搜索是 O(盒数 × 候选切点)，4 个足以覆盖实际字幕形态。
    const MAX_BOXES: usize = 4;
    /// 面积节省下限：省得太少不值得多一个窗口/对象（多一个盒要多一次解码）。
    const MIN_SAVING: i64 = 4096;

    let Some(root) = plane.content_bbox() else {
        return Vec::new();
    };
    let mut boxes = vec![root];
    while boxes.len() < MAX_BOXES {
        let mut best: Option<(usize, Rect, Rect, i64)> = None;
        for (i, b) in boxes.iter().enumerate() {
            let Some((p1, p2, saving)) = best_split(plane, *b) else {
                continue;
            };
            if saving >= MIN_SAVING && best.as_ref().is_none_or(|x| saving > x.3) {
                best = Some((i, p1, p2, saving));
            }
        }
        let Some((i, p1, p2, _)) = best else { break };
        boxes[i] = p1;
        boxes.push(p2);
    }
    boxes
}

/// 求一个盒的最优一刀（行或列），返回两个贴合子盒与省下的面积。
///
/// `b` 必须已是其区域的紧包围盒；返回 `None` 表示无处可切或切了不省。
fn best_split(plane: &Plane, b: Rect) -> Option<(Rect, Rect, i64)> {
    let (x0, x1) = (b.x.max(0) as usize, (b.x2().max(0) as usize).min(plane.w));
    let (y0, y1) = (b.y.max(0) as usize, (b.y2().max(0) as usize).min(plane.h));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (w, h) = (x1 - x0, y1 - y0);

    // 每行/每列在盒内的内容跨度
    let mut row_span: Vec<Option<(usize, usize)>> = vec![None; h];
    let mut col_span: Vec<Option<(usize, usize)>> = vec![None; w];
    for y in y0..y1 {
        let row = &plane.data[y * plane.w + x0..y * plane.w + x1];
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for (i, p) in row.iter().enumerate() {
            if p[3] != 0 {
                if i < lo {
                    lo = i;
                }
                hi = i;
                let c = &mut col_span[i];
                *c = Some(match *c {
                    Some((a, _)) => (a, y - y0),
                    None => (y - y0, y - y0),
                });
            }
        }
        if lo != usize::MAX {
            row_span[y - y0] = Some((lo, hi));
        }
    }

    // 沿一个方向扫描，求"前 k 段"与"后 n-k 段"各自的紧包围盒面积之和
    let scan = |span: &[Option<(usize, usize)>]| -> Option<(usize, i64)> {
        let n = span.len();
        // pre[k] = 前 k 段的 (主轴长度, 副轴 lo, 副轴 hi)
        let mut pre = vec![None::<(usize, usize, usize, usize)>; n + 1];
        let mut acc: Option<(usize, usize, usize, usize)> = None;
        for k in 0..n {
            if let Some((lo, hi)) = span[k] {
                acc = Some(match acc {
                    Some((s, _, l, hh)) => (s, k, l.min(lo), hh.max(hi)),
                    None => (k, k, lo, hi),
                });
            }
            pre[k + 1] = acc;
        }
        let mut suf = vec![None::<(usize, usize, usize, usize)>; n + 1];
        let mut acc: Option<(usize, usize, usize, usize)> = None;
        for k in (0..n).rev() {
            if let Some((lo, hi)) = span[k] {
                acc = Some(match acc {
                    Some((_, e, l, hh)) => (k, e, l.min(lo), hh.max(hi)),
                    None => (k, k, lo, hi),
                });
            }
            suf[k] = acc;
        }
        let area = |t: Option<(usize, usize, usize, usize)>| -> i64 {
            t.map_or(0, |(s, e, l, hh)| ((e - s + 1) * (hh - l + 1)) as i64)
        };
        let mut best: Option<(usize, i64)> = None;
        for k in 1..n {
            let (a, c) = (pre[k], suf[k]);
            if a.is_none() || c.is_none() {
                continue;
            }
            let tot = area(a) + area(c);
            if best.is_none_or(|x| tot < x.1) {
                best = Some((k, tot));
            }
        }
        best
    };

    let base = b.area();
    let mut out: Option<(Rect, Rect, i64)> = None;
    // 行切（水平分割线）
    if let Some((k, tot)) = scan(&row_span)
        && base - tot > out.as_ref().map_or(0, |x| x.2)
    {
        let mk = |lo: usize, hi: usize| -> Option<Rect> {
            let (mut xl, mut xh) = (usize::MAX, 0usize);
            let (mut yl, mut yh) = (usize::MAX, 0usize);
            for y in lo..=hi {
                if let Some((a, c)) = row_span[y] {
                    xl = xl.min(a);
                    xh = xh.max(c);
                    yl = yl.min(y);
                    yh = yh.max(y);
                }
            }
            (xl != usize::MAX).then(|| {
                Rect::from_coords(
                    (x0 + xl) as i32,
                    (y0 + yl) as i32,
                    (x0 + xh + 1) as i32,
                    (y0 + yh + 1) as i32,
                )
            })
        };
        if let (Some(p1), Some(p2)) = (mk(0, k - 1), mk(k, h - 1)) {
            out = Some((p1, p2, base - tot));
        }
    }
    // 列切（垂直分割线）
    if let Some((k, tot)) = scan(&col_span)
        && base - tot > out.as_ref().map_or(0, |x| x.2)
    {
        let mk = |lo: usize, hi: usize| -> Option<Rect> {
            let (mut xl, mut xh) = (usize::MAX, 0usize);
            let (mut yl, mut yh) = (usize::MAX, 0usize);
            for x in lo..=hi {
                if let Some((a, c)) = col_span[x] {
                    yl = yl.min(a);
                    yh = yh.max(c);
                    xl = xl.min(x);
                    xh = xh.max(x);
                }
            }
            (xl != usize::MAX).then(|| {
                Rect::from_coords(
                    (x0 + xl) as i32,
                    (y0 + yl) as i32,
                    (x0 + xh + 1) as i32,
                    (y0 + yh + 1) as i32,
                )
            })
        };
        if let (Some(p1), Some(p2)) = (mk(0, k - 1), mk(k, w - 1)) {
            out = Some((p1, p2, base - tot));
        }
    }
    out.filter(|x| x.2 > 0)
}

fn plane_from_image(img: &image::RgbaImage) -> Plane {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let mut p = Plane::new(w, h);
    for (i, px) in img.pixels().enumerate() {
        p.data[i] = px.0;
    }
    p
}

/// ODS 数据（时间戳延迟指定）。
struct OdsData {
    o_id: u16,
    o_vn: u8,
    w: u16,
    h: u16,
    rle: Vec<u8>,
}

/// 编排状态。
type State = CompositionState;

fn is_refresh(s: State) -> bool {
    !matches!(s, State::Normal)
}

struct EpochEncoder<'a> {
    cfg: &'a EpochEncoderConfig,
    events: &'a [EvItem<'a>],
    /// 窗口（相对 bbox）。
    windows: Vec<Rect>,
    /// 窗口（绝对坐标）。
    windows_abs: Vec<Rect>,
    #[allow(dead_code)]
    bbox: Rect,
    max_pts_ticks: i64,
    buffer: PGObjectBuffer,
    pcs_id: u16,
    fps: f64,
    fps_byte: u8,
    ticks_per_frame: i64,
    video_w: u16,
    video_h: u16,
    base_dir: std::path::PathBuf,
    cache: ImageCache,
    ssim_threshold: f64,
    ssim_offset: f64,
    /// 对象 ID 分配器（per-Acquisition 精确缓冲槽）。
    oid_alloc: OidAllocator,
    /// 前一 DS 的 END 段 DTS（跨 Epoch 全局，DTS 单调性修复）。
    last_end_dts: Option<i64>,
    /// 本 Epoch 首个 DS 的 PCS DTS（并行编码后校验跨 Epoch 单调性用）。
    first_pcs_dts: Option<i64>,
    /// 上一个 DS 实际使用的 PCS PTS，供 `shift_pts` 保证最小间隔。
    last_ds_pts: Option<i64>,
    /// 帧率网格：相邻 DisplaySet 的最小间隔按它换算（ceil(90k/fps)）。
    fps_grid: crate::pgs::timecode::Fps,
    /// 本次 Acquisition 是否按「满 alpha」量化（位移+淡入的链首）。
    ///
    /// 为 true 时 `load_event` 会忽略逐帧 alpha，改用 PNG 自带 alpha；
    /// 链首自己那一帧由调用方把调色板乘回 α₀。
    anchor_alpha: bool,
}

impl<'a> EpochEncoder<'a> {
    fn new(
        doc: &'a BdnDocument,
        cfg: &'a EpochEncoderConfig,
        events: &'a [EvItem<'a>],
        ctx: &EpochContext,
        pcs_id: u16,
        last_end_dts: Option<i64>,
    ) -> Self {
        let windows_abs: Vec<Rect> = ctx
            .windows
            .iter()
            .map(|w| Rect::new(w.x + ctx.bbox.x, w.y + ctx.bbox.y, w.w, w.h))
            .collect();
        let h = doc.format.height as f64;
        let ssim_threshold = (0.9608 + h * (0.986 - 0.972) / (1080.0 - 480.0)).min(0.9999);
        Self {
            cfg,
            events,
            windows: ctx.windows.clone(),
            windows_abs,
            bbox: ctx.bbox,
            max_pts_ticks: ctx.max_pts_ticks,
            buffer: PGObjectBuffer::new(),
            pcs_id,
            fps: doc.fps.exact(),
            fps_byte: doc.fps.pcs_byte,
            ticks_per_frame: doc.fps.ticks_per_frame() as i64,
            video_w: doc.format.width as u16,
            video_h: doc.format.height as u16,
            base_dir: doc.base_dir.clone(),
            cache: ImageCache::new(),
            ssim_threshold,
            ssim_offset: 0.014 * tuning::SSIM_TOL.clamp(-1.0, 1.0),
            oid_alloc: OidAllocator::new(ctx.windows.len()),
            last_end_dts,
            first_pcs_dts: None,
            last_ds_pts: None,
            fps_grid: doc.fps,
            anchor_alpha: false,
        }
    }

    /// 本 Epoch 首个 DS 的 PCS DTS（i64，未回绕），供跨 Epoch 单调性校验。
    pub fn first_pcs_dts(&self) -> Option<i64> {
        self.first_pcs_dts
    }

    /// 把事件的原始时码换算成本 DS 实际使用的 PCS PTS。
    ///
    /// 严格模式下只做一件事：把相邻 DisplaySet 的间隔抬到至少 `ceil(90k/fps)`。
    ///
    /// 非整数帧率下真实帧长不是整数（23.976fps = 3753.75 tick），逐帧事件的间隔
    /// 必然在 3753/3754 之间交替，而 Scenarist 的 MUX 要求 **≥ 3754**——实测
    /// 001HDR 被拒的 DisplaySet 间隔全是 3753、通过的全是 3754，DS 编号与时码
    /// 逐一吻合。（参考实现 SUPer 用 floor，所以它放行了这些流，Scenarist 比它严。）
    ///
    /// 代价可忽略：密集段每帧多 0.25 tick，连续 1000 帧才累积 2.8 ms；事件之间
    /// 一有空档 `input_pts` 就重新占优，不会跨段累积。
    ///
    /// **不做的事**：绝不把顺延量累加传播。旧实现把顺延存进 `pal_delay` 并叠加
    /// 到之后每个 DS，逐帧连续的特效段没有空档回吐，单次 10 ms 一路累积——实测
    /// 一段字幕滞后 134 帧（5.6 秒）。滞后比丢帧严重得多，该字段已整个删除。
    ///
    /// 宽松模式（仅 SUP）直接返回原始时码，连最小间隔都不强制。
    fn shift_pts(&mut self, input_pts: i64) -> i64 {
        // 宽松模式（仅 SUP）：不顺延、不强制最小间隔，显示时刻即原始时码
        if !self.cfg.strict {
            return input_pts;
        }
        // 注意**不能**再往帧边界上吸附：抬到 prev+3754 后往往落在帧边界之上
        // 1 tick，吸附会把它推到下一帧，白白跳掉一帧内容。
        let min_pts = self
            .last_ds_pts
            .map(|p| p + self.fps_grid.ticks_per_frame() as i64)
            .unwrap_or(input_pts);
        input_pts.max(min_pts)
    }

    /// 记录本 DS 实际使用的 PCS PTS，供下一个 DS 的最小间隔判据参照。
    fn note_ds_pts(&mut self, actual_pts: i64) {
        self.last_ds_pts = Some(actual_pts);
    }

    /// 取 DS 的 PCS PTS（i64，段内无 2^32 回绕）。
    fn ds_pcs_pts(ds: &DisplaySet) -> i64 {
        ds.segments[0].pts_ticks as i64
    }

    /// 加载事件图像（LRU-1 缓存）。
    fn load_event(&mut self, idx: usize) -> Result<&Plane> {
        if self.cache.idx != Some(idx) || self.cache.ignore_alpha != self.anchor_alpha {
            let ev = &self.events[idx];
            let img = ev
                .event
                .load_composited_image(&self.base_dir, self.anchor_alpha, self.cfg.color_matrix)
                .with_context(|| format!("加载事件图像失败: {}", ev.tc_in_str))?;
            self.cache.plane = plane_from_image(&img);
            self.cache.idx = Some(idx);
            self.cache.ignore_alpha = self.anchor_alpha;
        }
        Ok(&self.cache.plane)
    }

    /// 把事件图像投影到窗口平面。
    fn mask_event(&mut self, wid: usize, ev_idx: usize) -> Result<Plane> {
        let win_abs = self.windows_abs[wid];
        let ev = &self.events[ev_idx];
        let (ex, ey) = (ev.x, ev.y);
        let img = self.load_event(ev_idx)?;
        let bev = Rect::new(ex, ey, img.w as i32, img.h as i32);
        let inter = Rect::intersect(bev, win_abs);
        let mut plane = Plane::new(win_abs.w as usize, win_abs.h as usize);
        if inter.w > 0 && inter.h > 0 {
            let img = &self.cache.plane;
            for y in 0..inter.h as usize {
                let src_y = (inter.y - ey) as usize + y;
                let dst_y = (inter.y - win_abs.y) as usize + y;
                let src_x = (inter.x - ex) as usize;
                let dst_x = (inter.x - win_abs.x) as usize;
                let n = inter.w as usize;
                let src_off = src_y * img.w + src_x;
                let dst_off = dst_y * plane.w + dst_x;
                plane.data[dst_off..dst_off + n].copy_from_slice(&img.data[src_off..src_off + n]);
            }
        }
        Ok(plane)
    }

    /// 主编码流程。
    fn encode(&mut self) -> Result<(Vec<DisplaySet>, u16)> {
        let n_windows = self.windows.len();

        // 1. 逐窗口帧融合分析
        let mut analyzers: Vec<WindowAnalyzer> = (0..n_windows)
            .map(|_| WindowAnalyzer::new(self.ssim_threshold, self.ssim_offset))
            .collect();
        let mut pgobjs: Vec<Vec<ProspectiveObject>> = vec![Vec::new(); n_windows];
        for j in 0..self.events.len() {
            for wid in 0..n_windows {
                let plane = self.mask_event(wid, j)?;
                let rflag = self.events[j].redraw;
                if let Some(pgo) = analyzers[wid].push(Some(&plane), rflag) {
                    pgobjs[wid].push(pgo);
                }
            }
        }
        for (wid, wa) in analyzers.iter_mut().enumerate() {
            if let Some(pgo) = wa.push(None, false) {
                pgobjs[wid].push(pgo);
            }
        }
        for (wid, objs) in pgobjs.iter().enumerate() {
            log::debug!(
                "窗口 {}：{} 个对象（链长 {:?}）",
                wid,
                objs.len(),
                objs.iter().map(|o| o.mask.len()).collect::<Vec<_>>()
            );
        }

        // 2. 时长与节点
        let (durs, mut nodes) = self.get_durations();

        // 3. 流编排
        let (mut states, mut flags, _cboxes) = self.shape_stream(&durs, &mut nodes, &mut pgobjs)?;

        // 4. 对象扩展可见期
        self.set_pgobjects_extended_visibilities(&nodes, &mut pgobjs);

        // 5. 卷动到事件索引
        let dropped = flags.iter().filter(|&&f| f < 0).count();
        if dropped > 0 {
            log::warn!(
                "Epoch 内 {}/{} 个事件被丢弃（解码窗口冲突或时序校验失败），会导致字幕丢帧；大特效建议降低图像尺寸或减少每帧内容",
                dropped,
                self.events.len()
            );
        }
        let (mut r_states, r_durs, mut r_nodes, r_flags) =
            self.roll_nodes(&mut nodes, &durs, &mut flags, &mut states);

        // 6. 生成 DisplaySet
        self.convert(&mut r_states, &pgobjs, &r_durs, &r_flags, &mut r_nodes)
    }

    /// 判断对象在事件区间内是否有效。
    ///
    /// `ev_flags`：事件索引 → flag。
    fn object_is_relevant(
        pgo: Option<&ProspectiveObject>,
        ev_flags: &[i32],
        ev_start: usize,
        ev_stop: usize,
    ) -> bool {
        let Some(pgo) = pgo else {
            return false;
        };
        for j in ev_start..ev_stop {
            if j >= pgo.f
                && j < pgo.f + pgo.mask.len()
                && pgo.mask[j - pgo.f]
                && ev_flags.get(j).copied().unwrap_or(-1) >= 0
            {
                return true;
            }
        }
        false
    }

    /// 节点 flags → 事件 flags 视图。
    fn event_flags(nodes: &[DSNode], flags: &[i32], n_events: usize) -> Vec<i32> {
        let mut ev_flags = vec![-1i32; n_events];
        for (n, node) in nodes.iter().enumerate() {
            if node.idx >= 0 {
                ev_flags[node.idx as usize] = flags[n];
            }
        }
        ev_flags
    }

    /// 帧 frame 时各窗口的活动对象。
    fn get_obj(&self, frame: usize, pgobjs: &[Vec<ProspectiveObject>]) -> Vec<Option<usize>> {
        pgobjs
            .iter()
            .map(|objs| objs.iter().position(|o| o.is_active(frame)))
            .collect()
    }
}

/// 从窗口位图裁剪出缓冲槽矩形。
fn crop_bitmap(
    window_bitmap: &[u8],
    win_w: usize,
    oxl: usize,
    oyl: usize,
    slot_w: usize,
    slot_h: usize,
) -> Vec<u8> {
    let mut out = vec![TRANSPARENT_INDEX; slot_w * slot_h];
    for y in 0..slot_h {
        let src = (oyl + y) * win_w + oxl;
        let dst = y * slot_w;
        out[dst..dst + slot_w].copy_from_slice(&window_bitmap[src..src + slot_w]);
    }
    out
}

#[cfg(test)]
mod dts_monotonic_tests {
    use super::*;
    use crate::pgs::segment::SegmentType;

    /// 造一个 DS：PCS(pts,dts) + PDS(dts,dts) + ODS(dts+dec, dts) + END。
    /// 结构与 `set_pts_dts_sc` 的产出一致：除 PCS PTS 外全部锚在 DTS 上。
    fn ds(pts: i64, dts: i64, dec: i64) -> DisplaySet {
        let p = ticks_to_u32(pts);
        let d = ticks_to_u32(dts);
        let od = ticks_to_u32(dts + dec);
        let seg = |t: SegmentType, pts: u32, dts: u32, n: usize| Segment {
            pts_ticks: pts,
            dts_ticks: dts,
            segment_type: t,
            payload: vec![0u8; n],
        };
        let mut pcs = seg(SegmentType::Pcs, p, d, 11);
        // PCS 负载头四字节是 width2 + height2，解码窗口上限要从这里取
        pcs.payload[0..2].copy_from_slice(&1920u16.to_be_bytes());
        pcs.payload[2..4].copy_from_slice(&1080u16.to_be_bytes());
        DisplaySet::new(vec![
            pcs,
            seg(SegmentType::Pds, d, d, 2),
            seg(SegmentType::Ods, od, d, 11),
            Segment::end(od, od),
        ])
    }

    /// 带 WDS 的 DS，用于图形平面预算测试。`win_px` 是全部窗口的面积之和。
    fn ds_with_window(pts: i64, win_px: i64) -> DisplaySet {
        let p = ticks_to_u32(pts);
        let d = ticks_to_u32(pts - 200);
        let mut pcs = Segment {
            pts_ticks: p,
            dts_ticks: d,
            segment_type: SegmentType::Pcs,
            payload: vec![0u8; 11],
        };
        pcs.payload[0..2].copy_from_slice(&1920u16.to_be_bytes());
        pcs.payload[2..4].copy_from_slice(&1080u16.to_be_bytes());
        // WDS：1 个窗口，高固定 1000，宽由面积反推
        let mut wds = Segment {
            pts_ticks: p,
            dts_ticks: d,
            segment_type: SegmentType::Wds,
            payload: vec![0u8; 10],
        };
        wds.payload[0] = 1;
        wds.payload[6..8].copy_from_slice(&((win_px / 1000) as u16).to_be_bytes());
        wds.payload[8..10].copy_from_slice(&1000u16.to_be_bytes());
        DisplaySet::new(vec![pcs, wds, Segment::end(p, p)])
    }

    /// 图形平面装得下就一个 DS 都不丢。
    ///
    /// 300k px 的窗口在 32 Mpx/s 下重绘要 844 tick，59.94fps 的帧长 1502 tick，
    /// 占用 56%——绰绰有余。
    #[test]
    fn test_plane_budget_keeps_everything_when_it_fits() {
        let f = 1502i64;
        let mut eps = vec![Epoch::new(
            (0..60)
                .map(|i| ds_with_window(900_000 + i * f, 300_000))
                .collect(),
        )];
        assert_eq!(enforce_plane_budget(&mut eps, f, true), 0);
        assert_eq!(eps[0].display_sets.len(), 60);
    }

    /// 持续越过 **包络** 的超载必须限流，而且**只限超载的地方**。
    ///
    /// 场景刻意取得比任何真实素材都极端：1,700,000 px 的窗口一次重绘要 4782
    /// tick ≈ 3.2 帧，59.94fps 又逐帧来一个 DS，一秒窗口的平面工作量就是
    /// **318%**——远超 [`PLANE_LOAD_ENVELOPE`]（200%，成熟商业软件实测最坏
    /// 192.8%，见该常量的实测表）。真实素材（001~004HDR、GUOPEI、chseng）最坏
    /// 153%，整条都在包络内，一个 DS 都不该丢。
    ///
    /// 这里真正咬合的约束是**单 DS 滞后上限**（`finish - deadline ≤ 2 帧`）：
    /// 包络只放行"平面一秒干两秒的活"，而重绘锚在显示时刻上，攒债攒到两帧
    /// 就得停下来等平面——所以本例的保留率会落到平面算力允许的下限附近，
    /// 而不是包络的理论上限。两条断言分别锁住上界（不许仍超包络）与下界
    /// （不许比平面算力还保守）。
    #[test]
    fn test_plane_budget_throttles_sustained_overload() {
        let f = 1502i64;
        // 至少三秒：一秒窗口的负载判据要在**中段**看到完整的持续超载，
        // 素材只有一秒的话两头是半截窗口，判据本就不该开火。
        let n = 180i64;
        let win_px = 1_700_000i64;
        let mut eps = vec![Epoch::new(
            (0..n)
                .map(|i| ds_with_window(900_000 + i * f, win_px))
                .collect(),
        )];
        assert!(
            enforce_plane_budget(&mut eps, f, true) > 0,
            "持续超载必须限流"
        );
        let w = PGDecoderModel::copy_gp_ticks(win_px);
        // 中间那一秒必须已经被压回包络以内
        let mid = 900_000 + n / 2 * f;
        let inner = eps[0]
            .display_sets
            .iter()
            .filter(|d| {
                let t = d.segments[0].pts_ticks as i64;
                (mid - 45_000..mid + 45_000).contains(&t)
            })
            .count() as i64;
        assert!(
            inner * w <= PGDecoderModel::FREQ * PLANE_LOAD_ENVELOPE + f,
            "限流后中段仍超包络：{} tick 的重绘塞进 1 秒（包络 {} tick）",
            inner * w,
            PGDecoderModel::FREQ * PLANE_LOAD_ENVELOPE
        );
        // 也不能矫枉过正：平面一秒画得完 `FREQ / w` 次重绘（本例 18 次，
        // 三秒 54 次），硬件画得下多少就该保留多少，不许再往下砍。
        let kept = eps[0].display_sets.len() as i64;
        let per_sec = PGDecoderModel::FREQ / w;
        assert!(
            kept >= per_sec * 3,
            "丢得太狠，三秒只剩 {} 个（平面算力允许 {}/秒，三秒约 {}）",
            kept,
            per_sec,
            per_sec * 3
        );
    }

    /// **不超载就一个都不许丢**——哪怕单个窗口偏大、哪怕瞬时落后。
    ///
    /// 两条回归都锁在这里：
    ///
    /// * 曾经按"一次重绘要 k 帧就隔 k 帧"排整帧格点，只看窗口尺寸、不看 DS
    ///   密度——chseng 13 秒（平面占用仅 69%）被砍 13 个、20:33（92%）被砍
    ///   41 个，碟机上看就是抽帧；
    /// * 曾经只看瞬时滞后，127 处丢弃里有 36 处的局部负载还不到 100%——
    ///   那只是短促爆发，后面的空档本来就能追回来。
    ///
    /// 这里的窗口单次重绘超过一帧，但 DS 隔 3 帧才来一个，平面占用只有 51%
    /// ——一个都不该丢。
    #[test]
    fn test_plane_budget_leaves_sparse_but_large_windows_alone() {
        let f = 1502i64;
        let mut eps = vec![Epoch::new(
            (0..40)
                .map(|i| ds_with_window(900_000 + i * 3 * f, 817_000))
                .collect(),
        )];
        assert_eq!(enforce_plane_budget(&mut eps, f, true), 0, "没超载就不许丢");
        assert_eq!(eps[0].display_sets.len(), 40);
    }

    /// 窗口装得进一帧（`k = 1`）时一个 DS 都不丢——绝大多数素材走这条路。
    #[test]
    fn test_plane_budget_is_inert_when_window_fits_a_frame() {
        // 23.976fps 帧长 3754 tick，1.0 Mpx 窗口重绘 2813 tick，k = 1
        let f = 3754i64;
        let mut eps = vec![Epoch::new(
            (0..60)
                .map(|i| ds_with_window(900_000 + i * f, 1_000_000))
                .collect(),
        )];
        assert_eq!(enforce_plane_budget(&mut eps, f, true), 0);
        assert_eq!(eps[0].display_sets.len(), 60, "装得下就一帧都不许丢");
    }

    /// 纯调色板更新只换 CLUT、不碰平面，永远不该被这一关丢掉。
    #[test]
    fn test_plane_budget_never_drops_palette_updates() {
        let f = 1502i64;
        let mut eps = vec![Epoch::new(
            (0..40)
                .map(|i| {
                    let mut d = ds_with_window(900_000 + i * f, 900_000);
                    if i % 2 == 1 {
                        d.segments[0].payload[8] = 0x80; // palette_update_flag
                    }
                    d
                })
                .collect(),
        )];
        enforce_plane_budget(&mut eps, f, true);
        let pu = eps[0]
            .display_sets
            .iter()
            .filter(|d| is_palette_update(d))
            .count();
        assert_eq!(pu, 20, "20 个调色板更新必须全部留下");
    }

    /// EpochStart 是 Epoch 的锚点，平面再忙也不能丢。
    #[test]
    fn test_plane_budget_never_drops_epoch_start() {
        let f = 1502i64;
        let mut eps = vec![Epoch::new(
            (0..40)
                .map(|i| {
                    let mut d = ds_with_window(900_000 + i * f, 900_000);
                    if i == 0 {
                        d.segments[0].payload[7] = 0x80;
                    }
                    d
                })
                .collect(),
        )];
        enforce_plane_budget(&mut eps, f, true);
        assert!(
            is_epoch_start(&eps[0].display_sets[0]),
            "EpochStart 必须留下"
        );
    }

    /// WDS 负载解析：多窗口面积求和，畸形负载不得 panic。
    #[test]
    fn test_window_areas_sums_all_windows() {
        let mut p = vec![0u8; 1 + 2 * 9];
        p[0] = 2;
        p[6..8].copy_from_slice(&100u16.to_be_bytes());
        p[8..10].copy_from_slice(&50u16.to_be_bytes());
        p[15..17].copy_from_slice(&200u16.to_be_bytes());
        p[17..19].copy_from_slice(&30u16.to_be_bytes());
        assert_eq!(window_areas(&p), 100 * 50 + 200 * 30);
        assert_eq!(window_areas(&[]), 0, "空负载不该 panic");
        assert_eq!(window_areas(&[5]), 0, "声明了窗口却没有数据也不该 panic");
    }

    fn pcs_dts(ds: &DisplaySet) -> i64 {
        ds.segments[0].dts_ticks as i64
    }
    fn end_pts(ds: &DisplaySet) -> i64 {
        ds.segments.last().unwrap().pts_ticks as i64
    }

    /// 全流必须满足 Scenarist 的判据：`PCS.DTS(n) > END.PTS(n-1)`。
    fn assert_decode_order(eps: &[Epoch]) {
        let all: Vec<&DisplaySet> = eps.iter().flat_map(|e| e.display_sets.iter()).collect();
        for w in all.windows(2) {
            assert!(
                pcs_dts(w[1]) > end_pts(w[0]),
                "PCS.DTS {} 不得早于上一 END.PTS {}",
                pcs_dts(w[1]),
                end_pts(w[0])
            );
        }
    }

    /// DS 内部必须自洽：段 PTS ≤ PCS PTS，DTS ≤ PTS，PDS 的 PTS == DTS。
    fn assert_ds_consistent(ds: &DisplaySet) {
        let pcs_pts = ds.segments[0].pts_ticks as i64;
        for s in &ds.segments {
            assert!(s.dts_ticks as i64 <= s.pts_ticks as i64, "DTS 不得晚于 PTS");
            assert!(s.pts_ticks as i64 <= pcs_pts, "段 PTS 不得晚于 PCS PTS");
            if s.segment_type == SegmentType::Pds {
                assert_eq!(s.pts_ticks, s.dts_ticks, "PDS 的 PTS 必须等于 DTS");
            }
        }
    }

    /// 带一个真实合成对象的 DS：PCS 合成 `oid`，ODS（首片）写入 `oid`。
    /// 用来测对象槽的改写时序；其余同 [`ds`]。
    fn ds_obj(pts: i64, dts: i64, dec: i64, oid: u16) -> DisplaySet {
        let mut d = ds(pts, dts, dec);
        let pcs = &mut d.segments[0].payload;
        pcs[10] = 1; // number_of_composition_objects
        let mut obj = vec![0u8; 8];
        obj[0..2].copy_from_slice(&oid.to_be_bytes());
        pcs.extend_from_slice(&obj);
        let ods = &mut d.segments[2].payload;
        ods[0..2].copy_from_slice(&oid.to_be_bytes());
        ods[3] = 0xC0; // SEQUENCE_FIRST | SEQUENCE_LAST
        d
    }

    /// 双缓冲 A/B/A/B：第 4 个 DS 挡了第 3 个的道，要前压第 3 个。
    /// 第 3 个写的是槽 A，而槽 A 上一次被第 1 个 DS 用来合成、那一屏要到
    /// 900000 才显示——前压越过这个时刻，第 1 屏合成时读到的就是被改写的 A。
    ///
    /// * 宽松模式：前压停在 900000，剩下的解码期重叠如实留着（商业碟的做法）；
    /// * 严格模式：Scenarist 判据是硬性的，照压不误。
    #[test]
    fn test_loose_pull_never_overwrites_an_object_before_it_is_shown() {
        let f = 1501i64; // 59.94fps 一帧
        let p0 = 900_000i64;
        let stream = || {
            vec![Epoch::new(vec![
                ds_obj(p0, p0 - 3000, 1000, 0),                 // A，900000 显示
                ds_obj(p0 + f, p0 + f - 1500, 500, 1),          // B
                ds_obj(p0 + 2 * f, p0 + 2 * f - 2000, 1500, 0), // A，END.PTS = 902502
                ds_obj(p0 + 3 * f, 900_600, 500, 1),            // B，DTS 早于上一 END.PTS
            ])]
        };

        let mut loose = stream();
        let (_, dropped, failed) = enforce_decode_order(&mut loose, false, false);
        let third = pcs_dts(&loose[0].display_sets[2]);
        assert!(
            third >= p0,
            "宽松模式把槽 A 的改写提前到了第 1 屏显示之前：DTS {third} < {p0}"
        );
        assert_eq!(dropped, 0, "宽松模式不丢 DS");
        assert_eq!(failed, 1, "压不下去的那一处要如实留着");
        let floors = overwrite_floors(&loose);
        assert_eq!(
            floors[2],
            Some(p0),
            "改写下限就是上一个用槽 A 的画面的显示时刻"
        );
        assert_eq!(floors[0], None, "槽第一次用，没有下限");

        let mut strict = stream();
        let (_, _, failed) = enforce_decode_order(&mut strict, true, true);
        assert_eq!(failed, 0);
        assert_decode_order(&strict);
        assert!(
            pcs_dts(&strict[0].display_sets[2]) < p0,
            "严格模式要满足 Scenarist，照压不误"
        );
        for e in [&loose, &strict] {
            e[0].display_sets.iter().for_each(assert_ds_consistent);
        }
    }

    /// 先删清屏（Scenarist 的做法）：下一句赶不上、而前面紧挨着上一句的清屏时，
    /// 删掉清屏——上一句多停一会儿、被下一句直接替换——而不是丢掉下一句。
    ///
    /// 三个 DS 都已压到解码窗口上限，一级前压无能为力；改前丢的是第 3 个（有内容），
    /// 改后丢的是第 2 个（清屏），两句字幕都保住。
    #[test]
    fn test_clear_is_dropped_before_content() {
        let mw = max_decode_window(1920, 1080);
        let p0 = 1_000_000i64;
        let p1 = p0 + 3754; // 清屏：下一帧
        let p2 = p1 + 1500; // 下一句：离清屏不到一帧
        let mut first = ds_obj(p0, p0 - mw, 1000, 0);
        first.segments[0].payload[7] = 0x80; // EpochStart
        let clear = ds(p1, p1 - mw, 2000); // 0 个对象；END.PTS 晚于下一句的 DTS
        let mut next = ds_obj(p2, p2 - mw, 1000, 1);
        next.segments[0].payload[7] = 0x40; // Acquisition
        // 下一句会重绘窗口（带 WDS）
        let wds = Segment {
            pts_ticks: next.segments[0].pts_ticks,
            dts_ticks: next.segments[0].dts_ticks,
            segment_type: SegmentType::Wds,
            payload: vec![0u8; 10],
        };
        next.segments.insert(1, wds);
        assert!(pcs_dts(&next) < end_pts(&clear), "前提：下一句赶不上");
        assert!(pcs_dts(&next) >= end_pts(&first), "前提：删掉清屏就赶得上");

        let mut eps = vec![Epoch::new(vec![first, clear, next])];
        let (_, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!((dropped, failed), (1, 0));
        let kept = &eps[0].display_sets;
        assert_eq!(kept.len(), 2);
        assert!(
            kept.iter().all(|d| d.segments[0].payload[10] > 0),
            "丢掉的应当是清屏，两句字幕都要保住"
        );
        assert_decode_order(&eps);
    }

    /// 清屏后面跟的是另一个清屏、或下一句不重绘窗口时，不删清屏（照旧丢赶不上的那个）。
    #[test]
    fn test_clear_is_kept_when_replacement_is_unsafe() {
        let mw = max_decode_window(1920, 1080);
        let p0 = 1_000_000i64;
        let p1 = p0 + 3754;
        let p2 = p1 + 1500;
        let mut first = ds_obj(p0, p0 - mw, 1000, 0);
        first.segments[0].payload[7] = 0x80;
        let clear = ds(p1, p1 - mw, 2000);
        // 下一句不带 WDS：旧字幕所在窗口不会被重画，删清屏会让它残留
        let mut next = ds_obj(p2, p2 - mw, 1000, 1);
        next.segments[0].payload[7] = 0x40;
        let mut eps = vec![Epoch::new(vec![first, clear, next])];
        let (_, dropped, _) = enforce_decode_order(&mut eps, true, true);
        assert_eq!(dropped, 1);
        let kept = &eps[0].display_sets;
        assert_eq!(
            kept[1].segments[0].payload[10], 0,
            "清屏保留，丢的是赶不上的那句"
        );
    }

    /// Scenarist 实测拒绝的那个形态：本 DS 的 DTS 落在上一 DS 的 END.PTS 之前。
    ///
    /// 数值取自实际被拒的 001HDR.pes 偏移 0x8DAB8C 附近（差 263 tick）。
    #[test]
    fn test_scenarist_decode_order_is_enforced_and_pts_never_moves() {
        let (pts_a, pts_b) = (4_286_789i64, 4_290_543i64);
        let mut eps = vec![Epoch::new(vec![
            ds(pts_a, pts_a - 5092, 4017), // END.PTS = 4285714
            ds(pts_b, pts_b - 5092, 1870), // PCS.DTS = 4285451 → 早 263 tick
        ])];
        assert!(pcs_dts(&eps[0].display_sets[1]) < end_pts(&eps[0].display_sets[0]));

        let (adj, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!((adj, dropped, failed), (1, 0, 0));
        assert_decode_order(&eps);

        let d = &eps[0].display_sets;
        // **PTS 一动不动**：零滞后是这个 pass 的前提
        assert_eq!(d[0].segments[0].pts_ticks as i64, pts_a);
        assert_eq!(d[1].segments[0].pts_ticks as i64, pts_b);
        // 被压的是前一个 DS
        assert!(pcs_dts(&d[0]) < pts_a - 5092);
        d.iter().for_each(assert_ds_consistent);
    }

    /// 连锁：压前一个 DS 可能把更早的也顶成违规，反向 pass 必须一路传播。
    #[test]
    fn test_cascade_propagates_backwards() {
        let mut eps = vec![Epoch::new(vec![
            ds(900_000, 899_000, 900),
            ds(903_754, 899_500, 900),
            ds(907_508, 899_800, 900),
        ])];
        let (adj, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!((dropped, failed), (0, 0));
        assert!(adj >= 2, "至少要压两个 DS，实际 {adj}");
        assert_decode_order(&eps);
        eps[0].display_sets.iter().for_each(assert_ds_consistent);
    }

    /// 约束必须跨 Epoch 成立。
    #[test]
    fn test_decode_order_across_epoch_boundary() {
        let mut eps = vec![
            Epoch::new(vec![ds(900_000, 899_000, 900)]),
            Epoch::new(vec![ds(903_754, 899_500, 900)]),
        ];
        let (adj, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!((adj, dropped, failed), (1, 0, 0));
        assert_decode_order(&eps);
    }

    /// 本就合规的流一个字节都不该动。
    #[test]
    fn test_already_compliant_is_untouched() {
        let mut eps = vec![Epoch::new(vec![
            ds(900_000, 899_000, 100),
            ds(903_754, 902_000, 100),
        ])];
        let snap = |e: &Epoch| -> Vec<Vec<(u32, u32)>> {
            e.display_sets
                .iter()
                .map(|d| {
                    d.segments
                        .iter()
                        .map(|s| (s.pts_ticks, s.dts_ticks))
                        .collect()
                })
                .collect()
        };
        let before = snap(&eps[0]);
        assert_eq!(enforce_decode_order(&mut eps, true, true), (0, 0, 0));
        assert_eq!(before, snap(&eps[0]));
    }

    /// 幅度异常（>1 秒）不掩盖：如实报 failed，交给合规校验，不硬压。
    #[test]
    fn test_absurd_gap_is_reported_not_masked() {
        let mut eps = vec![Epoch::new(vec![
            ds(900_000, 899_000, 100),
            ds(903_754, 500_000, 100),
        ])];
        // 差距过大且前一个 DS 可丢 → 走二级丢弃，违规清零
        let (_, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!((dropped, failed), (1, 0));
    }

    /// 本条是 PCS 级 DTS 单调性的**加强版**：满足它即自动满足单调。
    #[test]
    fn test_decode_order_implies_pcs_dts_monotonic() {
        let mut eps = vec![Epoch::new(vec![
            ds(900_000, 897_000, 2500),
            ds(903_754, 896_500, 2500),
            ds(907_508, 898_000, 2500),
        ])];
        let (_, _, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!(failed, 0);
        let d = &eps[0].display_sets;
        for w in d.windows(2) {
            assert!(pcs_dts(&w[1]) > pcs_dts(&w[0]), "PCS DTS 必须严格递增");
        }
    }

    /// 超预算爆发**不许靠放宽解码窗口掩盖**：窗口封在常规上限，填不平就丢。
    ///
    /// 这条测试原本断言的是相反的事——"短爆发靠放宽窗口吸收，一个 DS 都不该
    /// 丢"。那个意图只算了编码器这一侧的账。前压意味着数据要提前那么久送进
    /// 解码器，实测把编码数据缓冲撑到 1 MiB 的 216%、并留下 254 处深达一秒的
    /// 对象改写，碟机上字幕撕裂、像素丢失、连视频一起卡顿。多留的那 23 个 DS
    /// （0.18%）抵不上这个代价。详见 [`max_decode_window`] 的对照表。
    ///
    /// 所以现在守的是：**每个活下来的 DS，解码窗口都不得越过常规上限**。
    /// 填不平的部分照实丢弃——时码一个不动，只是少发一帧位图。
    #[test]
    fn test_over_budget_burst_is_not_masked_by_wider_window() {
        let f = 3754i64;
        let mut eps = vec![Epoch::new(
            (0..16)
                .map(|i| {
                    let pts = 900_000 + i * f;
                    ds(pts, pts - 7000, 6191)
                })
                .collect(),
        )];
        let (_, _dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!(failed, 0, "丢弃之后解码顺序必须完全满足");
        assert_decode_order(&eps);
        let base = max_decode_window(1920, 1080);
        for d in &eps[0].display_sets {
            let pts = d.segments[0].pts_ticks as i64;
            assert_eq!((pts - 900_000) % f, 0, "PTS 必须仍落在原帧网格上");
            let win = pts - d.segments[0].dts_ticks as i64;
            assert!(
                win <= base,
                "解码窗口 {win} 越过常规上限 {base}——深压会撑爆编码数据缓冲"
            );
        }
    }

    /// 欠账前压填不平时照实丢弃：时码一个不动，只少发一帧位图。
    ///
    /// 盯的是"填不平就丢"这个意图——不许用更宽的解码窗口去掩盖真欠账
    /// （那样会撑爆编码数据缓冲，见 [`max_decode_window`]）。
    #[test]
    fn test_sustained_over_budget_still_drops() {
        // 80 帧 × 2437 tick 欠账 ≈ 195 k tick，常规上限远远填不平。
        let f = 3754i64;
        let mut eps = vec![Epoch::new(
            (0..80)
                .map(|i| {
                    let pts = 900_000 + i * f;
                    ds(pts, pts - 7000, 6191)
                })
                .collect(),
        )];
        let (_, dropped, failed) = enforce_decode_order(&mut eps, true, true);
        assert!(dropped > 0, "填不平时应当丢弃超预算的 DS");
        assert_eq!(failed, 0, "丢弃后不应再有违规");
        assert_decode_order(&eps);
        // 活下来的 DS 时码必须与原值一致（零滞后）
        for d in &eps[0].display_sets {
            let pts = d.segments[0].pts_ticks as i64;
            assert_eq!((pts - 900_000) % f, 0, "PTS 必须仍落在原帧网格上");
            let win = pts - d.segments[0].dts_ticks as i64;
            let base = max_decode_window(1920, 1080);
            assert!(win <= base, "解码窗口 {win} 越过常规上限 {base}");
        }
    }

    /// EpochStart 不能丢——Epoch 靠它建立。赶不上的是它后面那个，丢后者。
    #[test]
    fn test_epoch_start_is_never_dropped() {
        let mut first = ds(900_000, 880_000, 6191);
        first.segments[0].payload[7] = 0x80; // composition_state = EpochStart
        let mut eps = vec![Epoch::new(vec![
            first,
            ds(903_754, 883_000, 6191),
            ds(907_508, 886_000, 100),
        ])];
        let (_, _, failed) = enforce_decode_order(&mut eps, true, true);
        assert_eq!(failed, 0);
        assert!(
            is_epoch_start(&eps[0].display_sets[0]),
            "EpochStart 必须留下"
        );
        assert_decode_order(&eps);
    }

    /// 纯调色板更新的 DS 引用前一个 DS 送出的对象，前者不可被丢。
    #[test]
    fn test_palette_chain_dependency_blocks_drop() {
        let head = ds(900_000, 880_000, 6191);
        let mut pu = ds(903_754, 883_000, 6191);
        pu.segments[0].payload[8] = 0x80; // palette_update_flag
        let mut eps = vec![Epoch::new(vec![head, pu])];
        let (_, dropped, _) = enforce_decode_order(&mut eps, true, true);
        assert_eq!(dropped, 0, "调色板链的链首不得被丢弃");
    }

    /// 对象缓冲预检：窗口超出 4 MB 对象缓冲时必须**报错**，不能 panic。
    ///
    /// 4K 素材容易撞上：3840x2160 全屏是 8.29 M 像素，而 8 位索引位图的缓冲
    /// 上限约 4 M 像素。以前一路走到 `set_pts_dts_sc` 才 `assert!` 崩掉，
    /// 用户只看到一行 panic，不知道该改什么。
    #[test]
    fn test_oversized_window_reports_error_instead_of_panicking() {
        use crate::core::layout::EpochContext;
        let ctx = |w: i32, h: i32| EpochContext {
            bbox: Rect::new(0, 0, w, h),
            windows: vec![Rect::new(0, 0, w, h)],
            ev_start: 0,
            ev_end: 0,
            min_dts_ticks: i64::MIN,
            max_pts_ticks: i64::MAX,
        };
        // 1080p 全屏：2.07 M 像素 ×2（双缓冲）= 4.15 M 字节，刚好在 4 MB 内
        assert!(check_object_buffer(&[ctx(1920, 1080)], &[]).is_ok());
        // 4K 全屏：8.29 M 像素 ×2 远超上限 → 必须是 Err，不是 panic
        let err = check_object_buffer(&[ctx(3840, 2160)], &[]).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("对象缓冲"), "报错要说清是缓冲超限：{msg}");
        assert!(msg.contains("3840x2160"), "报错要带上窗口尺寸：{msg}");
    }
}
