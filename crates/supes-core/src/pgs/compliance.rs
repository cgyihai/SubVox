// SPDX-License-Identifier: GPL-3.0-or-later
//! PGS 流合规性校验模块。
//!
//! 本模块实现蓝光 PGS 规范的合规性检查：PTS/DTS 时序合理性
//! （`check_pts_dts_sanity`）、DisplaySet 结构与解码器语义
//! （`is_compliant`）以及传输负载（`transfer_load`）。
//!
//! 主要功能：
//! - **PTS/DTS 时序校验**（`check_pts_dts_sanity`）：
//!   - 段级 DTS 全局单调递增（跨 DS、跨 Epoch）
//!   - 所有段 PTS <= PCS PTS、DTS >= PCS DTS、PTS >= DTS
//!   - WDS 需与上一 DS 间隔窗口重绘裕量，且 DTS != PTS、解码耗时 ≤ 两倍全帧擦除
//!   - 调色板更新（无 WDS 的 DS）与上一 DS 至少相隔一帧
//!   - PDS 段 PTS == DTS；ODS 段 PTS != DTS
//!   - 段 lifetime < 1 秒（解码窗口）
//!   - 新 Epoch 的 EpochStart DTS 不早于上一 Epoch 末 PTS，且 PTS-DTS 差足以擦除全帧
//! - **DisplaySet 结构 + 解码器语义校验**（`is_compliant`）：
//!   - 以 PCS 起始、以 END 结束；段顺序合法；ODS SEQUENCE_FIRST/LAST 配对
//!   - PCS 合成号按 1 递增；Epoch 中途不得出现 EpochStart
//!   - PCS 引用的调色板必须已在解码器中定义
//!   - WDS 窗口不得中途变更；双窗口不得相互重叠
//!   - PDS 版本按 1 递增；YCrCb 限幅（Y 16-235、Cb/Cr 16-240）；索引 0xFF 必须透明
//!   - ODS 版本按 1 递增（碟机靠它判断要不要重载位图，不递增会沿用旧图而闪烁）
//!   - ODS 尺寸 8..=4096；对象缓冲 ≤ 4MiB；编码缓冲区 ≤ 1MiB；对象链一致；
//!     位图不得引用未定义调色板条目（需解码 RLE）
//!   - 合成对象必须已定义（ODS 已发送）且位于其窗口内
//! - **传输负载**（`transfer_load`）：
//!   - 1 MiB 编码数据缓冲下按时送达所需的最低传输率，
//!     与商业零售碟实测的范围比较（见 [`TransferReport`]）

use crate::pgs::segment::{DisplaySet, Epoch, PaletteEntry, SegmentType};
use crate::pgs::timecode::MPEGTS_FREQ;

/// 1 秒对应的 90kHz tick 数。
const ONE_SECOND_TICKS: u32 = 90000;
/// 32 位时间戳差的"前进/回退"分界线（2^32 的一半）。
///
/// PGS 的时间戳是 32 位、会在约 13.25 小时处回绕，所以不能直接用 `<` 比大小。
/// 统一改用 `wrap_diff(a, b)` 的**环上距离**判断：
///   · `wrap_diff(a, b) < PTS_DIFF_BOUND` → a 在 b **之后**（正常前进）
///   · `wrap_diff(a, b) > PTS_DIFF_BOUND` → a 在 b **之前**（回退）
/// 本文件里满屏的 `wrap_diff(x, y) > PTS_DIFF_BOUND` 读作"x 早于 y"。
const PTS_DIFF_BOUND: u32 = 0x7FFF_FFFF;
/// 图形平面拷贝速率（蓝光 PG 解码器模型，像素/秒）。
const RC: i64 = 32_000_000;

/// 32 位时间戳的环上距离：从 `b` 前进多少 tick 能到 `a`。
///
/// 结果要配合 [`PTS_DIFF_BOUND`] 解读——小于它表示 a 确实在 b 之后，
/// 大于它表示这是一次回退（绕了大半圈）。直接用 `a - b` 会在回绕处溢出，
/// 用 `a < b` 又会在回绕处判反，所以全文统一走这个函数。
fn wrap_diff(a: u32, b: u32) -> u32 {
    a.wrapping_sub(b)
}

/// 图形平面拷贝耗时（ticks，向上取整）。
fn copy_gp_ticks(area: i64) -> i64 {
    (area * MPEGTS_FREQ as i64 + RC - 1) / RC
}

/// PCS 段头部元数据（用于段级合规检查）。
struct PcsMeta {
    width: u16,
    height: u16,
    composition_number: u16,
    state: u8,
    pal_flag: bool,
    pal_id: u8,
    /// (object_id, window_id, flags, h_pos, v_pos)
    cobjects: Vec<(u16, u8, u8, u16, u16)>,
}

/// 解析 PCS payload（视频尺寸 + 合成状态 + 合成对象列表）。
fn parse_pcs(payload: &[u8]) -> Option<PcsMeta> {
    if payload.len() < 11 {
        return None;
    }
    let width = u16::from_be_bytes([payload[0], payload[1]]);
    let height = u16::from_be_bytes([payload[2], payload[3]]);
    let composition_number = u16::from_be_bytes([payload[5], payload[6]]);
    let state = payload[7];
    let pal_flag = payload[8] & 0x80 != 0;
    let pal_id = payload[9];
    let n_obj = payload[10] as usize;
    let mut cobjects = Vec::with_capacity(n_obj);
    let mut off = 11usize;
    for _ in 0..n_obj {
        if off + 8 > payload.len() {
            return None;
        }
        let o_id = u16::from_be_bytes([payload[off], payload[off + 1]]);
        let w_id = payload[off + 2];
        let flags = payload[off + 3];
        let h_pos = u16::from_be_bytes([payload[off + 4], payload[off + 5]]);
        let v_pos = u16::from_be_bytes([payload[off + 6], payload[off + 7]]);
        cobjects.push((o_id, w_id, flags, h_pos, v_pos));
        // bit7 = object_cropped_flag：带裁剪参数时多 8 字节
        off += if flags & 0x80 != 0 { 16 } else { 8 };
    }
    Some(PcsMeta {
        width,
        height,
        composition_number,
        state,
        pal_flag,
        pal_id,
        cobjects,
    })
}

/// 解析 WDS payload → (window_id, h_pos, v_pos, width, height)。
fn parse_wds_windows(payload: &[u8]) -> Vec<(u8, u16, u16, u16, u16)> {
    let mut out = Vec::new();
    if payload.is_empty() {
        return out;
    }
    let n = payload[0] as usize;
    for i in 0..n {
        let off = 1 + i * 9;
        if off + 9 > payload.len() {
            break;
        }
        out.push((
            payload[off],
            u16::from_be_bytes([payload[off + 1], payload[off + 2]]),
            u16::from_be_bytes([payload[off + 3], payload[off + 4]]),
            u16::from_be_bytes([payload[off + 5], payload[off + 6]]),
            u16::from_be_bytes([payload[off + 7], payload[off + 8]]),
        ));
    }
    out
}

/// 解析 ODS payload（首段带尺寸）→ (o_id, o_vn, flags, Option<(width, height)>)。
#[allow(clippy::type_complexity)]
fn parse_ods(payload: &[u8]) -> Option<(u16, u8, u8, Option<(u16, u16)>)> {
    // 需要读到 payload[3]（序列标志），故最少 4 字节
    if payload.len() < 4 {
        return None;
    }
    let o_id = u16::from_be_bytes([payload[0], payload[1]]);
    let o_vn = payload[2];
    let flags = payload[3];
    let dims = if flags & 0x80 != 0 && payload.len() >= 11 {
        Some((
            u16::from_be_bytes([payload[7], payload[8]]),
            u16::from_be_bytes([payload[9], payload[10]]),
        ))
    } else {
        None
    };
    Some((o_id, o_vn, flags, dims))
}

/// 解析 PDS payload → (pal_id, pal_vn, [(index, entry); n])。
#[allow(clippy::type_complexity)]
fn parse_pds(payload: &[u8]) -> Option<(u8, u8, Vec<(u8, PaletteEntry)>)> {
    if payload.len() < 2 {
        return None;
    }
    let pal_id = payload[0];
    let pal_vn = payload[1];
    let mut entries = Vec::with_capacity(payload.len() / 5);
    let mut off = 2usize;
    while off + 5 <= payload.len() {
        let idx = payload[off];
        let e = PaletteEntry::new(
            payload[off + 1],
            payload[off + 2],
            payload[off + 3],
            payload[off + 4],
        );
        entries.push((idx, e));
        off += 5;
    }
    Some((pal_id, pal_vn, entries))
}

/// 合规性检查结果。
#[derive(Debug, Clone)]
pub struct ComplianceReport {
    /// 是否完全合规。
    pub is_compliant: bool,
    /// 发现的问题列表（空表示无问题）。
    pub issues: Vec<ComplianceIssue>,
    /// 码率与传输负载统计，供调用方记录日志。
    pub transfer: Option<TransferReport>,
}

impl ComplianceReport {
    fn new() -> Self {
        Self {
            is_compliant: true,
            issues: Vec::new(),
            transfer: None,
        }
    }

    fn add(&mut self, severity: IssueSeverity, message: String) {
        if severity == IssueSeverity::Error {
            self.is_compliant = false;
        }
        self.issues.push(ComplianceIssue { severity, message });
    }

    fn add_error(&mut self, msg: impl Into<String>) {
        self.add(IssueSeverity::Error, msg.into());
    }

    fn add_warning(&mut self, msg: impl Into<String>) {
        self.add(IssueSeverity::Warning, msg.into());
    }
}

/// 问题严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueSeverity {
    /// 错误：不合规，商业软件会拒绝导入。
    Error,
    /// 警告：合规但不理想，可能影响解码兼容性。
    Warning,
}

/// 单个合规性问题。
#[derive(Debug, Clone)]
pub struct ComplianceIssue {
    pub severity: IssueSeverity,
    pub message: String,
}

/// 窗口相关的时序检查（WDS 裕量、提前量、解码耗时、DTS≠PTS）。
///
/// 不带 WDS 的 DS（纯调色板更新）走另一条：只要求与上一 DS 至少隔一帧。
#[allow(clippy::too_many_arguments)]
fn check_window_timing(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    has_wds: bool,
    pcs_pts: u32,
    pcs_dts: u32,
    prev_pts: Option<u32>,
    pts_delta: u32,
    frame_wipe: u32,
    frame_duration: u32,
) {
    // WDS：需与上一 DS 间隔 pts_delta（窗口重绘耗时），且 WDS 自身时序必须真实
    if has_wds {
        let wds_pts = ds
            .segments
            .iter()
            .find(|s| s.segment_type == SegmentType::Wds)
            .map(|w| w.pts_ticks)
            .unwrap_or(pcs_pts);
        let wds_dts = ds
            .segments
            .iter()
            .find(|s| s.segment_type == SegmentType::Wds)
            .map(|w| w.dts_ticks)
            .unwrap_or(pcs_dts);
        if let Some(p_pts) = prev_pts {
            let diff = wrap_diff(pcs_pts, p_pts);
            if !(diff > pts_delta && diff < PTS_DIFF_BOUND) {
                report.add_warning(format!(
                        // 窗口重绘与前一屏显示重叠。正确样本 6317 个带 WDS 的 DS 里
                        // 有 358 处如此，仍是合规可 MUX 的蓝光字幕——重绘由解码器
                        // 余量吸收。按此判据丢弃反而造成大量丢帧，故降为提示。

                        "Epoch {} DS {}: 带 WDS 的 DS 与上一 DS 仅相隔 {} ticks（需 > 窗口重绘 {} ticks）",
                        epoch_idx, ds_idx, diff, pts_delta
                    ));
            }
        }
        // WDS 时间戳必须接近最终 PTS（提前量不超过一次窗口重绘）
        let wds_advance = wrap_diff(pcs_pts, wds_pts);
        if wds_advance > pts_delta {
            report.add_error(format!(
                "Epoch {} DS {}: WDS 提前 PCS 过多（{} ticks > {}）",
                epoch_idx, ds_idx, wds_advance, pts_delta
            ));
        }
        // WDS 解码耗时偏大：降级为警告。
        //
        // "≤ 两倍全帧擦除"是从正确样本归纳的启发式（该样本 WDS 解码耗时
        // 最大 6520，PCS 解码窗口最大 10696，从不越过），**没有 Scenarist
        // 侧的证据**。而 `PCS.DTS(n) > END.PTS(n-1)` 是 Scenarist 实测确认
        // 的硬规则。两者冲突时后者优先：`enforce_decode_order` 兜不住时会
        // 放开窗口上限硬压，此处便会偏大。宁可偏大，也不能产出被拒的流。
        let wds_decode = wrap_diff(wds_pts, wds_dts);
        if wds_decode > frame_wipe * 2 {
            report.add_warning(format!(
                    "Epoch {} DS {}: WDS 解码耗时 {} ticks 超过两倍全帧擦除 {}（为满足解码顺序而前压所致）",
                    epoch_idx, ds_idx, wds_decode, frame_wipe * 2
                ));
        }
        // WDS 必须 DTS != PTS（需要实际解码时间）
        if wds_pts == wds_dts {
            report.add_error(format!(
                "Epoch {} DS {}: WDS 段 PTS == DTS（{}），违反 WDS 需要解码时间的要求",
                epoch_idx, ds_idx, wds_pts
            ));
        }
    } else if let Some(p_pts) = prev_pts {
        // 非 WDS（调色板更新等）：需与上一 DS 至少相隔一帧
        let diff = wrap_diff(pcs_pts, p_pts);
        if diff < frame_duration {
            report.add_error(format!(
                "Epoch {} DS {}: 调色板更新与上一 DS 仅相隔 {} ticks（需 ≥ 一帧 {}）",
                epoch_idx, ds_idx, diff, frame_duration
            ));
        }
    }
}

/// DS 内逐段的时间戳检查。
///
/// 不变量：所有段的 `PCS DTS ≤ DTS ≤ PTS ≤ PCS PTS`；PDS 瞬时加载
/// （`PTS == DTS`）、ODS 必须有解码耗时（`PTS != DTS`）。
fn check_segment_timing(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    pcs_pts: u32,
    pcs_dts: u32,
    prev_dts: Option<u32>,
) {
    // 逐段检查（PCS 自身跳过 vs PCS 的比较）
    let mut seg_prev_dts: Option<u32> = prev_dts;
    for (seg_idx, seg) in ds.segments.iter().enumerate() {
        let seg_pts = seg.pts_ticks;
        let seg_dts = seg.dts_ticks;

        // 所有 PTS <= PCS PTS
        if wrap_diff(pcs_pts, seg_pts) > PTS_DIFF_BOUND {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: PTS({}) 晚于 PCS PTS({})",
                epoch_idx, ds_idx, seg_idx, seg_pts, pcs_pts
            ));
        }
        // 所有 DTS >= PCS DTS
        if wrap_diff(seg_dts, pcs_dts) > PTS_DIFF_BOUND {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: DTS({}) 早于 PCS DTS({})",
                epoch_idx, ds_idx, seg_idx, seg_dts, pcs_dts
            ));
        }
        // 所有 PTS >= PCS DTS
        if wrap_diff(seg_pts, pcs_dts) > PTS_DIFF_BOUND {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: PTS({}) 早于 PCS DTS({})",
                epoch_idx, ds_idx, seg_idx, seg_pts, pcs_dts
            ));
        }
        // 所有 PTS >= DTS
        if wrap_diff(seg_pts, seg_dts) > PTS_DIFF_BOUND {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: PTS({}) 早于 DTS({})（解码晚于显示）",
                epoch_idx, ds_idx, seg_idx, seg_pts, seg_dts
            ));
        }

        // 段级 DTS 回退：同上，小幅是解码重叠，大幅才是错乱
        if let Some(p_dts) = seg_prev_dts {
            let back = wrap_diff(p_dts, seg_dts);
            if back > MPEGTS_FREQ as u32 && back < PTS_DIFF_BOUND {
                report.add_error(format!(
                        "Epoch {} DS {} 段 {}: DTS({}) 比上一段 DTS({}) 早 {} ticks（> 1 秒），                             时间戳错乱",
                        epoch_idx, ds_idx, seg_idx, seg_dts, p_dts, back
                    ));
            }
        }
        // 段 lifetime（解码窗口）< 1 秒
        let lifetime = wrap_diff(seg_pts, seg_dts);
        if (ONE_SECOND_TICKS..PTS_DIFF_BOUND).contains(&lifetime) {
            report.add_warning(format!(
                "Epoch {} DS {} 段 {}: 解码窗口 {} ticks ≥ 1 秒，可能超出解码器缓冲",
                epoch_idx, ds_idx, seg_idx, lifetime
            ));
        }

        // PDS 必须 PTS == DTS（调色板瞬时加载）
        if seg.segment_type == SegmentType::Pds && seg_pts != seg_dts {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: PDS 段 PTS({}) != DTS({})，调色板须瞬时加载",
                epoch_idx, ds_idx, seg_idx, seg_pts, seg_dts
            ));
        }
        // ODS 必须 PTS != DTS（对象解码需要时间）
        if seg.segment_type == SegmentType::Ods && seg_pts == seg_dts {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: ODS 段 PTS == DTS({})，对象解码必须有耗时",
                epoch_idx, ds_idx, seg_idx, seg_pts
            ));
        }

        seg_prev_dts = Some(seg_dts);
    }
}

/// 跨 Epoch 边界检查：EpochStart 的解码期不得与上一个 Epoch 的显示期重叠，
/// 且 `PTS − DTS` 要够擦除整个图形平面。
///
/// EpochStart 要清空整块图形平面（1080p 约 64.8 ms）。一旦它的解码期压到前一
/// 屏的显示期上，正在显示的字幕会被提前抹掉——这是肉眼可见的闪断。
///
/// 返回本 Epoch 的全帧擦除耗时（后续 WDS 检查的基准）。
fn check_epoch_boundary(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    epoch: &Epoch,
    video_w: u16,
    video_h: u16,
    prev_pts: Option<u32>,
) -> u32 {
    // 调用方按视频参数算出的全帧擦除耗时，PCS 解析失败时回退到它
    let wipe_duration: u32 = copy_gp_ticks(video_w as i64 * video_h as i64) as u32;
    // EpochStart 跨边界检查：DTS 必须在上一 Epoch 末 DS PTS 之后；
    // PTS-DTS 差必须足够擦除整个图形平面（以 PCS 声明的视频尺寸为准）
    let first_ds = &epoch.display_sets[0];
    let es_pts = first_ds.pts_ticks();
    let es_dts = first_ds.dts_ticks();
    // 全帧擦除耗时（取 PCS 声明尺寸；解析失败回退到调用方视频参数）
    let frame_wipe: u32 = first_ds
        .segments
        .first()
        .and_then(|s| parse_pcs(&s.payload))
        .map(|m| copy_gp_ticks(m.width as i64 * m.height as i64) as u32)
        .unwrap_or(wipe_duration);
    let es_wipe_ok = wrap_diff(es_pts, es_dts) > frame_wipe;
    if !es_wipe_ok {
        report.add_error(format!(
            "Epoch {}: EpochStart PTS-DTS 差 {} ticks 不足以擦除整个图形平面（需 > {}）",
            epoch_idx,
            wrap_diff(es_pts, es_dts),
            frame_wipe
        ));
    }
    if let Some(p_pts) = prev_pts {
        let diff = wrap_diff(es_dts, p_pts);
        let ok = diff > 0 && diff < PTS_DIFF_BOUND;
        if !ok {
            report.add_error(format!(
                "Epoch {}: EpochStart DTS 早于上一 Epoch 末 PTS（dts={}, prev_pts={}），解码冲突",
                epoch_idx, es_dts, p_pts
            ));
        }
    }
    frame_wipe
}

/// 相邻 DS 之间的时序顺序检查。
///
/// 三条判据，来历各不相同，别混为一谈：
/// 1. **解码顺序** `PCS.DTS(n) ≥ END.PTS(n-1)` —— Scenarist 实测确认的硬规则；
/// 2. **DTS 大幅回退** —— MUI 的 33 位扩展会把它误判成回绕；小幅回退是正常的
///    解码期重叠，只提示；
/// 3. **PTS 单调** —— 显示时刻必须递增。
fn check_ds_ordering(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    pcs_pts: u32,
    pcs_dts: u32,
    prev_pts: Option<u32>,
    prev_dts: Option<u32>,
    prev_end_pts: Option<u32>,
) {
    // 每个 DisplaySet 必须落在**各自独立**的视频帧上。
    //
    // Scenarist 的 MUX 按 `floor(PTS / 精确帧长)` 反算帧号，两个 DS
    // 归到同一帧就整个丢弃：
    //   "The Time from StartTime of previous DisplaySet to StartTime
    //    is too close. *** this DisplaySet will be discarded ***"
    // 起因是 PTS 用四舍五入换算——非整数帧率下（23.976 = 3753.75 tick）
    // 约 1/4 的帧会落到精确帧边界下方，被归进前一帧。timecode.rs 改成
    // 向上取整后不再发生，这里加检查防回归。
    // 这里曾有两条判据，都是从 Scenarist 报错反推的，实测都推错了：
    //   · 相邻 DisplaySet 间隔 ≥ ceil(90k/fps)
    //   · DTS(n) ≥ 上一个 DS 的 PTS
    // 拿商业级正确样本核对：6396 个相邻 DS 里分别有 1098 处和 1722 处
    // 违反，而该样本是完全合规、可 MUX 的蓝光字幕，且一帧不丢。
    // 按那两条判据编码会逼出大量丢弃（实测 001HDR 丢 3932 帧、最长连续
    // 118 帧）或 PTS 顺延（整段滞后数秒），两者都比重叠严重得多。
    // 真正要守的只有 DTS 单调，见下。

    // Scenarist 的解码顺序判据：`PCS.DTS(n) >= END.PTS(n-1)`。
    //
    // 实测得来，不是推的。Scenarist UHD/BD 导入 001HDR.pes 报：
    //   "DTS of ICS(or PCS) is less than PTS of previous END."
    // 并指向 ES 偏移 0x8DAB8C，该处 PCS.DTS 比上一 END.PTS 早 263 tick。
    // 含义：解码器必须解完上一个 DS 的全部对象才能开始本 DS。
    //
    // 注意别拿"正确样本"证伪这条——它违反 985 次。那是从碟上 demux 的
    // 成品流，只证明碟机能播；Scenarist 的导入校验比碟上实际流更严。
    // 编码侧由 `enforce_decode_order` 靠**前移上一个 DS 的 DTS**满足
    // （不丢帧、不滞后）；压不动时才会走到这里报错。
    if let Some(pe) = prev_end_pts {
        let back = wrap_diff(pe, pcs_dts);
        if back > 0 && back < PTS_DIFF_BOUND {
            report.add_error(format!(
                    "Epoch {} DS {}: PCS DTS({}) 早于上一 DS 的 END PTS({}) {} ticks（{:.1}ms），                         Scenarist 导入会报 \"DTS of ICS(or PCS) is less than PTS of previous END\"",
                    epoch_idx,
                    ds_idx,
                    pcs_dts,
                    pe,
                    back,
                    back as f64 * 1000.0 / MPEGTS_FREQ as f64
                ));
        }
    }

    // DS 级 DTS 回退：小幅回退是**解码期重叠**，不是缺陷。
    //
    // 一个 DS 的解码期与前一个重叠时，其 PCS DTS 必然早于前一 DS 的末段
    // DTS。商业级正确样本 6396 个相邻 DS 里就有 985 处这种重叠，仍是完全
    // 合规、可 MUX 的蓝光字幕——PG 解码器的对象缓冲与图形平面是两级流水，
    // 重叠由解码器余量吸收。
    //
    // 真正会出事的是**大幅回退**：MUI 的 33 位时间戳扩展靠"向后跳变超过
    // 2^31"判定回绕，大幅回退会被误判成回绕，Scenarist 直接拒绝导入。
    if let Some(p_dts) = prev_dts {
        let back = wrap_diff(p_dts, pcs_dts);
        if back > 0 && back < PTS_DIFF_BOUND {
            if back > MPEGTS_FREQ as u32 {
                // 回退超过 1 秒：不可能是解码重叠，必是时间戳错乱
                report.add_error(format!(
                        "Epoch {} DS {}: PCS DTS({}) 比上一段 DTS({}) 早 {} ticks（> 1 秒），                             时间戳错乱",
                        epoch_idx, ds_idx, pcs_dts, p_dts, back
                    ));
            } else {
                report.add_warning(format!(
                        "Epoch {} DS {}: 解码期与前一 DS 重叠 {} ticks（{:.1}ms），                             由解码器余量吸收",
                        epoch_idx,
                        ds_idx,
                        back,
                        back as f64 * 1000.0 / MPEGTS_FREQ as f64
                    ));
            }
        }
    }
    if let Some(p_pts) = prev_pts
        && wrap_diff(pcs_pts, p_pts) > PTS_DIFF_BOUND
    {
        report.add_error(format!(
            "Epoch {} DS {}: PCS PTS({}) < 上一 DS PTS({})，PTS 非单调递增",
            epoch_idx, ds_idx, pcs_pts, p_pts
        ));
    }
}

/// 检查 PTS/DTS 时序合理性。
///
/// 按蓝光 PG 解码器模型与规范要求逐段校验时间戳语义。
///
/// PGS 规范要求：
/// 1. 段级 DTS 全局单调递增（跨 DS、跨 Epoch）
/// 2. 所有段的 PTS <= 所属 DS 的 PCS PTS；DTS >= PCS DTS；PTS >= DTS
/// 3. WDS 携带需在上一个 DS 之后留出 pts_delta（窗口重绘耗时）的裕量；
///    WDS 的 DTS != PTS，且解码耗时不得超过两倍全帧擦除
/// 4. 非 WDS 的 DS（调色板更新）需与上一 DS 至少相隔一帧
/// 5. PDS 段必须 PTS == DTS；ODS 段必须 PTS != DTS（解码需要时间）
/// 6. 单个段 lifetime（PTS - DTS）< 1 秒
/// 7. 新 Epoch 的 EpochStart DTS 不得早于上一 Epoch 的末 DS PTS
pub fn check_pts_dts_sanity(
    epochs: &[Epoch],
    video_w: u16,
    video_h: u16,
    fps_grid: crate::pgs::timecode::Fps,
) -> ComplianceReport {
    let fps = fps_grid.exact();
    let mut report = ComplianceReport::new();

    let frame_duration: u32 = if fps > 0.0 {
        (MPEGTS_FREQ as f64 / fps).floor() as u32
    } else {
        0
    };

    // 跨 Epoch 全局跟踪上一 DS 的 PTS / 上一段的 DTS
    let mut prev_pts: Option<u32> = None;
    let mut prev_dts: Option<u32> = None;
    // 上一个 DS 的 END 段 PTS —— Scenarist 的解码顺序判据要用
    let mut prev_end_pts: Option<u32> = None;

    for (epoch_idx, epoch) in epochs.iter().enumerate() {
        if epoch.display_sets.is_empty() {
            continue;
        }
        // 本 Epoch 首个 DS 的窗口重绘总耗时（WDS 裕量基准）
        let pts_delta: u32 = epoch.display_sets[0]
            .segments
            .iter()
            .find(|s| s.segment_type == SegmentType::Wds)
            .map(|w| {
                parse_wds_windows(&w.payload)
                    .iter()
                    .map(|(_, _, _, w, h)| copy_gp_ticks((*w as i64) * (*h as i64)) as u32)
                    .sum()
            })
            .unwrap_or(0);

        let frame_wipe =
            check_epoch_boundary(&mut report, epoch_idx, epoch, video_w, video_h, prev_pts);
        for (ds_idx, ds) in epoch.display_sets.iter().enumerate() {
            let Some(_pcs_meta) = ds
                .segments
                .iter()
                .find(|s| s.segment_type == SegmentType::Pcs)
                .and_then(|s| parse_pcs(&s.payload))
            else {
                report.add_error(format!(
                    "Epoch {} DS {}: 缺少可解析的 PCS",
                    epoch_idx, ds_idx
                ));
                continue;
            };
            let pcs_pts = ds.pts_ticks();
            let pcs_dts = ds.dts_ticks();
            let has_wds = ds
                .segments
                .iter()
                .any(|s| s.segment_type == SegmentType::Wds);

            check_ds_ordering(
                &mut report,
                epoch_idx,
                ds_idx,
                pcs_pts,
                pcs_dts,
                prev_pts,
                prev_dts,
                prev_end_pts,
            );

            check_window_timing(
                &mut report,
                epoch_idx,
                ds_idx,
                ds,
                has_wds,
                pcs_pts,
                pcs_dts,
                prev_pts,
                pts_delta,
                frame_wipe,
                frame_duration,
            );

            check_segment_timing(
                &mut report,
                epoch_idx,
                ds_idx,
                ds,
                pcs_pts,
                pcs_dts,
                prev_dts,
            );

            prev_pts = Some(pcs_pts);
            prev_dts = Some(ds.segments.last().map(|s| s.dts_ticks).unwrap_or(pcs_dts));
            prev_end_pts = Some(ds.segments.last().map(|s| s.pts_ticks).unwrap_or(pcs_pts));
        }
    }

    report
}

/// WDS 检查：窗口在 Epoch 内不得中途变更，双窗口不得重叠。
///
/// PGS 的窗口是 Epoch 级的——解码器按首次 WDS 分配图形平面区域，
/// 中途改尺寸会让它按旧几何做平面拷贝。
fn check_window_definitions(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    windows: &mut [Option<(u16, u16, u16, u16)>],
) {
    // WDS：窗口不得中途变更；双窗口不得重叠
    if let Some(wds) = ds
        .segments
        .iter()
        .find(|s| s.segment_type == SegmentType::Wds)
    {
        let wd = parse_wds_windows(&wds.payload);
        if windows.iter().all(|w| w.is_none()) {
            for (id, x, y, w, h) in &wd {
                windows[*id as usize] = Some((*x, *y, *w, *h));
            }
            // 双窗口重叠检查（交集 = min(右缘) - max(左缘)）
            if wd.len() == 2 && wd[0].3 != 0 && wd[1].3 != 0 {
                let (x0, y0, w0, h0) = (wd[0].1, wd[0].2, wd[0].3, wd[0].4);
                let (x1, y1, w1, h1) = (wd[1].1, wd[1].2, wd[1].3, wd[1].4);
                let ix = (x0 + w0).min(x1 + w1).saturating_sub(x0.max(x1));
                let iy = (y0 + h0).min(y1 + h1).saturating_sub(y0.max(y1));
                if ix.saturating_mul(iy) > 0 {
                    report.add_error(format!(
                        "Epoch {} DS {}: 双窗口相互重叠（{}x{}），蓝光规范禁止",
                        epoch_idx, ds_idx, ix, iy
                    ));
                }
            }
        } else {
            for (id, x, y, w, h) in &wd {
                if windows[*id as usize] != Some((*x, *y, *w, *h)) {
                    report.add_error(format!(
                        "Epoch {} DS {}: 窗口 {} 中途变更（({},{}) {}x{}），蓝光规范严格禁止",
                        epoch_idx, ds_idx, id, x, y, w, h
                    ));
                }
            }
        }
    }
}

/// PDS 检查：版本号递增、条目限幅、0xFF 必须透明。
///
/// `pals[id]` 记录该调色板槽已定义的条目，供后续校验
/// “引用了未定义的调色板条目”。
fn check_palette_definitions(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    pds_vn: &mut [i32; 8],
    pals: &mut [std::collections::HashSet<u8>],
    // is_dupe：本 DS 与上一个逐字节相同（仅时间戳/合成状态不同）。
    // 重复 DS 沿用上一个的调色板版本号，不应按"未递增"报警。
    is_dupe: bool,
) {
    // PDS：版本递增 / 限幅 / 0xFF 透明
    for pds_seg in ds
        .segments
        .iter()
        .filter(|s| s.segment_type == SegmentType::Pds)
    {
        let Some((p_id, p_vn, entries)) = parse_pds(&pds_seg.payload) else {
            continue;
        };
        let pid = p_id as usize;
        if pid >= 8 {
            continue;
        }
        if pds_vn[pid] >= 0 && (pds_vn[pid] as u8).wrapping_add(1) != p_vn && !is_dupe {
            report.add_warning(format!(
                "Epoch {} DS {}: 调色板 {} 版本 {} 未按 1 递增（上一 {}），解码器可能丢弃",
                epoch_idx, ds_idx, p_id, p_vn, pds_vn[pid]
            ));
        }
        pds_vn[pid] = p_vn as i32;
        for (idx, e) in &entries {
            pals[pid].insert(*idx);
            // YCrCb 限幅（BT.709/2020 有限范围）
            if !(16 <= e.y && e.y <= 235 && 16 <= e.cb && e.cb <= 240 && 16 <= e.cr && e.cr <= 240)
            {
                report.add_warning(format!(
                    "Epoch {} DS {}: 调色板 {} 条目 {:#04X} YCrCb=({},{},{}) 超出有限范围",
                    epoch_idx, ds_idx, p_id, idx, e.y, e.cr, e.cb
                ));
            }
            // 索引 0xFF 必须透明（PGS 保留索引）
            if *idx == 0xFF && e.alpha != 0 {
                report.add_error(format!(
                    "Epoch {} DS {}: 调色板条目 0xFF alpha={} 非透明，违反 PGS 保留约定",
                    epoch_idx, ds_idx, e.alpha
                ));
            }
        }
    }
}

/// ODS 检查：尺寸合法、对象缓冲与编码缓冲不超限、分片链一致、
/// 不引用未定义的调色板条目。
///
/// 这是解码器侧最容易被撑爆的一环——对象缓冲 4 MB、编码缓冲 1 MB 都是
/// 规范硬上限，超了就是真解码错误。
#[allow(clippy::too_many_arguments)]
fn check_object_definitions(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    pcs: &PcsMeta,
    ods_vn: &mut std::collections::HashMap<u16, u8>,
    ods_filled: &mut std::collections::HashSet<u16>,
    buffer: &mut [Option<(u16, u16)>],
    buffer_area: &mut usize,
    cumulated_ods_size: &mut usize,
    ods_chain: &mut Option<(u16, u8)>,
    pals: &[std::collections::HashSet<u8>],
    // 与 PDS 版本检查同义：逐字节相同的重复 DS 沿用上一个的版本号，不算未递增。
    is_dupe: bool,
) {
    // ODS：尺寸 / 对象缓冲 / 编码缓冲 / 链一致 / 未定义调色板条目
    let mut chain_rle: Vec<u8> = Vec::new();
    let mut chain_dims: Option<(u16, u16)> = None;
    for ods_seg in ds
        .segments
        .iter()
        .filter(|s| s.segment_type == SegmentType::Ods)
    {
        let Some((o_id, o_vn, flags, dims)) = parse_ods(&ods_seg.payload) else {
            continue;
        };
        let oi = o_id as usize;
        if flags & 0x80 != 0 {
            // SEQUENCE_FIRST
            let (ow, oh) = dims.unwrap_or((0, 0));
            if ow.min(oh) < 8 || ow.max(oh) > 4096 {
                report.add_error(format!(
                    "Epoch {} DS {}: 对象 {} 非法尺寸 {}x{}（PGS 要求 8..=4096）",
                    epoch_idx, ds_idx, o_id, ow, oh
                ));
                continue;
            }
            match buffer.get(oi) {
                Some(Some((sw, sh))) => {
                    if *sw != ow || *sh != oh {
                        report.add_error(format!(
                            "Epoch {} DS {}: 对象 {} 缓冲槽尺寸不匹配（槽 {}x{}，实际 {}x{}）",
                            epoch_idx, ds_idx, o_id, sw, sh, ow, oh
                        ));
                    }
                }
                Some(None) => {
                    if (*buffer_area) + (ow as usize) * (oh as usize) > OBJECT_BUFFER_MAX {
                        report.add_error(format!(
                            "Epoch {} DS {}: 对象缓冲溢出（面积超过 4MiB），解码器将崩溃",
                            epoch_idx, ds_idx
                        ));
                    } else {
                        buffer[oi] = Some((ow, oh));
                        (*buffer_area) += (ow as usize) * (oh as usize);
                    }
                }
                None => {
                    report.add_error(format!(
                        "Epoch {} DS {}: 对象 ID {} 超出缓冲槽范围（> 63）",
                        epoch_idx, ds_idx, o_id
                    ));
                }
            }
            if (*cumulated_ods_size) > 0 {
                report.add_error(format!(
                    "Epoch {} DS {}: 上一 ODS 链未以 SEQUENCE_LAST 结束（流损坏）",
                    epoch_idx, ds_idx
                ));
            }
            (*ods_chain) = Some((o_id, o_vn));
            chain_rle.clear();
            chain_dims = dims;
            // 首段负载：object_id(2) + vn(1) + flags(1) + len(3) + w(2) + h(2) + data
            if ods_seg.payload.len() > 11 {
                chain_rle.extend_from_slice(&ods_seg.payload[11..]);
            }
        } else {
            // SEQUENCE_MIDDLE / SEQUENCE_LAST
            if (*ods_chain) != Some((o_id, o_vn)) {
                report.add_error(format!(
                    "Epoch {} DS {}: ODS 链对象头不匹配（链 {:?}，段 {}/{}）",
                    epoch_idx,
                    ds_idx,
                    (*ods_chain),
                    o_id,
                    o_vn
                ));
            }
            // 续段负载：object_id(2) + vn(1) + flags(1) + data
            if ods_seg.payload.len() > 4 {
                chain_rle.extend_from_slice(&ods_seg.payload[4..]);
            }
        }
        (*cumulated_ods_size) += ods_seg.byte_size();

        if flags & 0x40 != 0 {
            // SEQUENCE_LAST
            if (*cumulated_ods_size) >= CODED_BUF_SIZE - 16 * 9 {
                report.add_error(format!(
                    "Epoch {} DS {}: 编码缓冲区溢出（累积 {} 字节 ≥ 1MiB - 144）",
                    epoch_idx,
                    ds_idx,
                    (*cumulated_ods_size)
                ));
            }
            (*cumulated_ods_size) = 0;
            ods_filled.insert(o_id);
            // object_version_number 必须按 object_id 各自 +1。
            //
            // 版本号是碟机判断"要不要重新载入这个对象"的唯一依据：版本跟上次
            // 一样它就继续用缓冲里那张旧位图。逐帧特效里位图变了而版本没变，
            // 画面就在新旧两帧之间来回跳——这就是碟机上的闪烁。**PC 播放器不看
            // 版本号、每次都重载，所以这类缺陷在电脑上完全看不出来**，只能靠
            // 这里盯住。与下方 PDS 版本检查同一条规则。
            //
            // 严格取 +1：商业级正确样本 5412/5435 次重发**全部**是 +1，本编码器
            // 亦然，没有一例例外，所以不必放宽成"变了就行"。
            if let Some(&prev) = ods_vn.get(&o_id)
                && prev.wrapping_add(1) != o_vn
                && !is_dupe
            {
                report.add_warning(format!(
                    "Epoch {} DS {}: 对象 {} 版本 {} 未按 1 递增（上一 {}），碟机可能沿用旧位图",
                    epoch_idx, ds_idx, o_id, o_vn, prev
                ));
            }
            ods_vn.insert(o_id, o_vn);
            // 位图引用未定义调色板条目检查（需解码 RLE）
            if let Some((ow, oh)) = chain_dims {
                let pal_id = pcs.pal_id as usize;
                match crate::pgs::rle::decode_rle(&chain_rle, ow as usize, oh as usize) {
                    Ok(bitmap) => {
                        for pe in bitmap.iter().copied() {
                            if pe != 0xFF && !pals[pal_id].contains(&pe) {
                                report.add_warning(format!(
                                        "Epoch {} DS {}: 对象 {} 位图引用未定义调色板条目 {:#04X}，部分像素无法显示",
                                        epoch_idx, ds_idx, o_id, pe
                                    ));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        report.add_warning(format!(
                            "Epoch {} DS {}: 对象 {} RLE 解码异常：{}",
                            epoch_idx, ds_idx, o_id, e
                        ));
                    }
                }
            }
        }
    }
}

/// PCS 的 composition object 检查：引用的对象必须已完整定义，
/// 且落在它所属窗口内。
fn check_composition_objects(
    report: &mut ComplianceReport,
    epoch_idx: usize,
    ds_idx: usize,
    ds: &DisplaySet,
    pcs: &PcsMeta,
    ods_filled: &std::collections::HashSet<u16>,
    buffer: &[Option<(u16, u16)>],
) {
    // cobj：引用对象已定义 + 位于窗口内
    let wds_seg = ds
        .segments
        .iter()
        .find(|s| s.segment_type == SegmentType::Wds);
    let wd = wds_seg
        .map(|w| parse_wds_windows(&w.payload))
        .unwrap_or_default();
    for (o_id, w_id, _flags, h_pos, v_pos) in &pcs.cobjects {
        if !ods_filled.contains(o_id) {
            report.add_error(format!(
                "Epoch {} DS {}: 合成对象 {} 引用未定义的对象（ODS 未发送或已被清除）",
                epoch_idx, ds_idx, o_id
            ));
        }
        let (ow, oh) = buffer
            .get(*o_id as usize)
            .and_then(|s| *s)
            .unwrap_or((0, 0));
        // 对象必须**整个**落在其窗口内：四条边都要查。早先只查了右边和下边，
        // 对象若锚在窗口左侧或上方（位置早于窗口原点）会被放过。
        //
        // 显示尺寸按对象全尺寸算。带裁剪的合成对象（flags bit7）显示的是裁剪
        // 区域，本编码器从不产出裁剪，这里按全尺寸查只会更严、不会漏。
        if let Some((wx, wy, ww, wh)) = wd
            .iter()
            .find(|(id, _, _, _, _)| id == w_id)
            .map(|(_, x, y, w, h)| (*x, *y, *w, *h))
        {
            let (disp_w, disp_h) = (ow, oh);
            if *h_pos < wx
                || *v_pos < wy
                || h_pos.saturating_add(disp_w) > wx.saturating_add(ww)
                || v_pos.saturating_add(disp_h) > wy.saturating_add(wh)
            {
                report.add_error(format!(
                    "Epoch {} DS {}: 对象 {} 位置 ({},{}) {}x{} 越出窗口 {} ({},{}) {}x{}",
                    epoch_idx, ds_idx, o_id, h_pos, v_pos, disp_w, disp_h, w_id, wx, wy, ww, wh
                ));
            }
        }
    }
}

/// 检查 DisplaySet 结构合规性。
///
/// 按蓝光 PGS 规范校验段结构、对象缓冲与调色板语义。
///
/// 在段结构检查（`check_ds_structure`）之上，增加解码器语义级检查：
/// - 首个 DS 必须为 EpochStart；Epoch 中途不得再出现 EpochStart
/// - PCS 合成号按 1 递增（重复 DS 除外）
/// - PCS 引用的调色板必须在解码器中已定义（PDS 已发送）
/// - WDS：窗口不得中途变更；双窗口不得相互重叠
/// - PDS：版本号按 1 递增；YCrCb 限幅（Y 16-235、Cb/Cr 16-240）；索引 0xFF 必须透明
/// - ODS：尺寸 8..=4096；对象缓冲槽尺寸一致；编码缓冲区 ≤ 1MiB；
///   对象链（object_id/version）一致；位图不得引用未定义调色板条目
/// - cobj：引用对象必须已定义；对象必须位于其窗口内
pub fn is_compliant(epochs: &[Epoch], video_w: u16, video_h: u16) -> ComplianceReport {
    use std::collections::{HashMap, HashSet};

    let mut report = ComplianceReport::new();
    let mut prev_pcs_id: u16 = 0xFFFF;

    for (epoch_idx, epoch) in epochs.iter().enumerate() {
        if epoch.display_sets.is_empty() {
            report.add_error(format!("Epoch {}: 空 Epoch（无 DisplaySet）", epoch_idx));
            continue;
        }

        // Epoch 局部解码器状态（每个 Epoch 重置）
        let mut windows: Vec<Option<(u16, u16, u16, u16)>> = vec![None; 8];
        let mut ods_vn: HashMap<u16, u8> = HashMap::new();
        let mut ods_filled: HashSet<u16> = HashSet::new();
        let mut pds_vn: [i32; 8] = [-1; 8];
        let mut pals: Vec<HashSet<u8>> = (0..8).map(|_| HashSet::new()).collect();
        // 对象缓冲槽（o_id → (w, h)）与已用面积（4MB 上限 / 64 槽）
        let mut buffer: Vec<Option<(u16, u16)>> = vec![None; 64];
        let mut buffer_area: usize = 0;
        let mut cumulated_ods_size: usize = 0;
        let mut ods_chain: Option<(u16, u8)> = None;
        let mut last_ds_bytes: Option<Vec<u8>> = None;

        // 检查首个 DS 必须是 EpochStart
        let first_ds = &epoch.display_sets[0];
        let first_state = get_pcs_state(first_ds);
        if first_state != Some(0x80) {
            report.add_error(format!(
                "Epoch {}: 首个 DS 的 PCS 状态为 {:?}，应为 EpochStart(0x80)",
                epoch_idx, first_state
            ));
        }
        // 首个 WDS 的窗口必须在视频帧内
        if let Some(wds) = first_ds
            .segments
            .iter()
            .find(|s| s.segment_type == SegmentType::Wds)
        {
            for (_, x, y, w, h) in parse_wds_windows(&wds.payload) {
                if x.saturating_add(w) > video_w || y.saturating_add(h) > video_h {
                    report.add_error(format!(
                        "Epoch {}: 窗口 ({},{}) {}x{} 超出视频帧 {}x{}",
                        epoch_idx, x, y, w, h, video_w, video_h
                    ));
                }
            }
        }

        for (ds_idx, ds) in epoch.display_sets.iter().enumerate() {
            check_ds_structure(&mut report, ds, epoch_idx, ds_idx, video_w, video_h);

            let Some(pcs) = ds
                .segments
                .first()
                .filter(|s| s.segment_type == SegmentType::Pcs)
                .and_then(|s| parse_pcs(&s.payload))
            else {
                continue;
            };

            // Epoch 中途出现 EpochStart 禁止
            if ds_idx > 0 && pcs.state & 0x80 != 0 {
                report.add_error(format!(
                    "Epoch {} DS {}: 中途出现 EpochStart（{:#04x}），一个 Epoch 只能有一个 EpochStart",
                    epoch_idx, ds_idx, pcs.state
                ));
            }

            // 重复 DS 检测：忽略时间戳与合成状态后字节完全相同
            let is_dupe = is_dupe_ds(ds, &last_ds_bytes, prev_pcs_id);

            // 合成号按 1 递增（EpochStart 与重复 DS 豁免）
            if !is_dupe
                && pcs.state & 0x80 == 0
                && pcs.composition_number != prev_pcs_id.wrapping_add(1)
            {
                report.add_warning(format!(
                    "Epoch {} DS {}: 合成号 {} 未按 1 递增（上一 {:#06X}），部分解码器可能丢弃",
                    epoch_idx, ds_idx, pcs.composition_number, prev_pcs_id
                ));
            }
            prev_pcs_id = pcs.composition_number;

            // Acquisition / EpochStart：过去定义的调色板与对象不得再被访问
            if pcs.state != 0 {
                ods_filled.clear();
                for pal in pals.iter_mut() {
                    pal.clear();
                }
            }

            // PCS 引用的调色板必须已定义：之前已发送 PDS，或本 DS 自带 PDS
            // 定义该调色板（palette 动画标准用法：PDS 在本 DS 内、PTS 之前
            // 生效，PCS 的 palette_id_ref 只是声明引用，不要求先于 PCS 到达）。
            if pcs.pal_flag && pds_vn[pcs.pal_id as usize] < 0 {
                let defined_in_ds = ds.segments.iter().any(|s| {
                    s.segment_type == SegmentType::Pds
                        && parse_pds(&s.payload)
                            .map(|(pid, _, _)| pid as usize == pcs.pal_id as usize)
                            .unwrap_or(false)
                });
                if !defined_in_ds {
                    report.add_error(format!(
                        "Epoch {} DS {}: PCS 引用未定义的调色板 {}（无 PDS 先行发送）",
                        epoch_idx, ds_idx, pcs.pal_id
                    ));
                }
            }

            check_window_definitions(&mut report, epoch_idx, ds_idx, ds, &mut windows);

            check_palette_definitions(
                &mut report,
                epoch_idx,
                ds_idx,
                ds,
                &mut pds_vn,
                &mut pals,
                is_dupe,
            );

            check_object_definitions(
                &mut report,
                epoch_idx,
                ds_idx,
                ds,
                &pcs,
                &mut ods_vn,
                &mut ods_filled,
                &mut buffer,
                &mut buffer_area,
                &mut cumulated_ods_size,
                &mut ods_chain,
                &pals,
                is_dupe,
            );

            check_composition_objects(
                &mut report,
                epoch_idx,
                ds_idx,
                ds,
                &pcs,
                &ods_filled,
                &buffer,
            );

            // 记录本 DS 字节（重复检测用；忽略时间戳与合成状态）
            last_ds_bytes = Some(normalized_ds_bytes(ds));
        }
    }

    report
}

/// 对象缓冲面积上限（PGS 规范 4 MiB）。
const OBJECT_BUFFER_MAX: usize = 4_000_000;
/// 编码缓冲区（Coded Object Buffer）上限（约 1 MiB PES 数据）。
const CODED_BUF_SIZE: usize = 1 << 20;

/// 序列化 DS，忽略段时间戳与合成状态字节（用于重复检测）。
fn normalized_ds_bytes(ds: &DisplaySet) -> Vec<u8> {
    let mut out = Vec::new();
    for seg in &ds.segments {
        out.push(seg.segment_type as u8);
        out.extend_from_slice(&(seg.payload.len() as u16).to_be_bytes());
        if seg.segment_type == SegmentType::Pcs && seg.payload.len() >= 8 {
            // 跳过 PCS 状态字节（offset 7）——EpochStart/Acquisition 可归一为同一形态
            out.extend_from_slice(&seg.payload[..7]);
            out.push(0);
            out.extend_from_slice(&seg.payload[8..]);
        } else {
            out.extend_from_slice(&seg.payload);
        }
    }
    out
}

/// 重复 DS 检测：与上一 DS 长度相同、合成号相同，且归一化后字节完全相同。
fn is_dupe_ds(ds: &DisplaySet, last_ds: &Option<Vec<u8>>, prev_pcs_id: u16) -> bool {
    let Some(last) = last_ds else {
        return false;
    };
    if ds.segments.is_empty() {
        return false;
    }
    let Some(pcs) = ds.segments.first().and_then(|s| parse_pcs(&s.payload)) else {
        return false;
    };
    if pcs.composition_number != prev_pcs_id || pcs.state & 0x40 == 0 {
        return false;
    }
    normalized_ds_bytes(ds) == *last
}

/// 检查单个 DisplaySet 的段结构。
fn check_ds_structure(
    report: &mut ComplianceReport,
    ds: &DisplaySet,
    epoch_idx: usize,
    ds_idx: usize,
    video_w: u16,
    video_h: u16,
) {
    if ds.segments.is_empty() {
        report.add_error(format!(
            "Epoch {} DS {}: 空 DisplaySet（无段）",
            epoch_idx, ds_idx
        ));
        return;
    }

    // 检查首段为 PCS
    if ds.segments[0].segment_type != SegmentType::Pcs {
        report.add_error(format!(
            "Epoch {} DS {}: 首段类型为 {:?}，应为 PCS",
            epoch_idx, ds_idx, ds.segments[0].segment_type
        ));
    }

    // 检查末段为 END
    if ds.segments.last().unwrap().segment_type != SegmentType::End {
        report.add_error(format!(
            "Epoch {} DS {}: 末段类型为 {:?}，应为 END",
            epoch_idx,
            ds_idx,
            ds.segments.last().unwrap().segment_type
        ));
    }

    // 检查段顺序合法性：PCS → WDS? → PDS? → ODS* → END
    let mut expect = SegmentType::Pcs;
    let mut ods_first_pending = false;

    for (seg_idx, seg) in ds.segments.iter().enumerate() {
        match seg.segment_type {
            SegmentType::Pcs => {
                if seg_idx != 0 {
                    report.add_error(format!(
                        "Epoch {} DS {} 段 {}: PCS 不在首位",
                        epoch_idx, ds_idx, seg_idx
                    ));
                }
                expect = SegmentType::Wds;
            }
            SegmentType::Wds => {
                if expect != SegmentType::Wds && expect != SegmentType::Pds {
                    report.add_error(format!(
                        "Epoch {} DS {} 段 {}: WDS 出现在 unexpected 位置（expect {:?}）",
                        epoch_idx, ds_idx, seg_idx, expect
                    ));
                }
                // 检查 WDS 窗口数量（在 payload 中）
                if !seg.payload.is_empty() {
                    let num_windows = seg.payload[0];
                    if !(1..=2).contains(&num_windows) {
                        report.add_warning(format!(
                            "Epoch {} DS {} 段 {}: WDS 窗口数 {}，建议 1-2 个",
                            epoch_idx, ds_idx, seg_idx, num_windows
                        ));
                    }
                    // 检查窗口在视频帧内
                    check_windows_in_frame(
                        report,
                        &seg.payload,
                        video_w,
                        video_h,
                        epoch_idx,
                        ds_idx,
                        seg_idx,
                    );
                }
                expect = SegmentType::Pds;
            }
            SegmentType::Pds => {
                // WDS 可选：调色板更新 DS 为 PCS → PDS → END（无 WDS）
                if expect != SegmentType::Wds
                    && expect != SegmentType::Pds
                    && expect != SegmentType::Ods
                {
                    report.add_error(format!(
                        "Epoch {} DS {} 段 {}: PDS 出现在 unexpected 位置",
                        epoch_idx, ds_idx, seg_idx
                    ));
                }
                // 检查 palette_id < 8
                if !seg.payload.is_empty() {
                    let pal_id = seg.payload[0];
                    if pal_id > 7 {
                        report.add_error(format!(
                            "Epoch {} DS {} 段 {}: palette_id={} > 7",
                            epoch_idx, ds_idx, seg_idx, pal_id
                        ));
                    }
                }
                expect = SegmentType::Ods;
            }
            SegmentType::Ods => {
                if expect != SegmentType::Ods && expect != SegmentType::End {
                    report.add_error(format!(
                        "Epoch {} DS {} 段 {}: ODS 出现在 unexpected 位置",
                        epoch_idx, ds_idx, seg_idx
                    ));
                }
                // 检查 ODS SEQUENCE 标志（payload[3]）
                if seg.payload.len() >= 4 {
                    let flags = seg.payload[3];
                    let is_first = (flags & 0x80) != 0;
                    let is_last = (flags & 0x40) != 0;
                    if is_first {
                        if ods_first_pending {
                            report.add_error(format!(
                                "Epoch {} DS {} 段 {}: ODS SEQUENCE_FIRST 未配对 LAST",
                                epoch_idx, ds_idx, seg_idx
                            ));
                        }
                        ods_first_pending = !is_last;
                    } else if is_last {
                        if !ods_first_pending {
                            report.add_error(format!(
                                "Epoch {} DS {} 段 {}: ODS SEQUENCE_LAST 无匹配 FIRST",
                                epoch_idx, ds_idx, seg_idx
                            ));
                        }
                        ods_first_pending = false;
                    }
                }
                expect = SegmentType::End;
            }
            SegmentType::End => {
                if seg_idx != ds.segments.len() - 1 {
                    report.add_error(format!(
                        "Epoch {} DS {} 段 {}: END 不在末位",
                        epoch_idx, ds_idx, seg_idx
                    ));
                }
            }
        }
    }

    // 检查 ODS FIRST 未配对
    if ods_first_pending {
        report.add_error(format!(
            "Epoch {} DS {}: ODS SEQUENCE_FIRST 未以 LAST 结束",
            epoch_idx, ds_idx
        ));
    }
}

/// 从 PCS 段 payload 提取合成状态字节。
fn get_pcs_state(ds: &DisplaySet) -> Option<u8> {
    let pcs = ds
        .segments
        .iter()
        .find(|s| s.segment_type == SegmentType::Pcs)?;
    // PCS payload: width(2) + height(2) + fps(1) + comp_num(2) + state(1) + ...
    pcs.payload.get(7).copied()
}

/// 检查 WDS 窗口是否在视频帧内。
fn check_windows_in_frame(
    report: &mut ComplianceReport,
    payload: &[u8],
    video_w: u16,
    video_h: u16,
    epoch_idx: usize,
    ds_idx: usize,
    seg_idx: usize,
) {
    if payload.is_empty() {
        return;
    }
    let num = payload[0] as usize;
    let expected_len = 1 + num * 9; // 每窗口 9 字节
    if payload.len() < expected_len {
        report.add_warning(format!(
            "Epoch {} DS {} 段 {}: WDS payload 长度不足",
            epoch_idx, ds_idx, seg_idx
        ));
        return;
    }
    for i in 0..num {
        let off = 1 + i * 9;
        let win_id = payload[off];
        let h_pos = u16::from_be_bytes([payload[off + 1], payload[off + 2]]);
        let v_pos = u16::from_be_bytes([payload[off + 3], payload[off + 4]]);
        let width = u16::from_be_bytes([payload[off + 5], payload[off + 6]]);
        let height = u16::from_be_bytes([payload[off + 7], payload[off + 8]]);

        let right = h_pos.saturating_add(width);
        let bottom = v_pos.saturating_add(height);
        if right > video_w || bottom > video_h {
            report.add_error(format!(
                "Epoch {} DS {} 段 {}: 窗口{} ({},{}) {}x{} 超出视频帧 {}x{}",
                epoch_idx, ds_idx, seg_idx, win_id, h_pos, v_pos, width, height, video_w, video_h
            ));
        }
    }
}

/// 传输负载：数据要按时（在各段的 DTS 之前）送进 **1 MiB 编码数据缓冲**，
/// 最少需要多快的传输率。
///
/// # 为什么不再是"2 Mbps 漏桶"
///
/// 这里原先是一只 2 Mbps、容量 2 Mbit（约 244 KiB）的漏桶，超了就报"溢出"。
/// 拿同一部片的商业零售碟一量，它照样"溢出"——而且不是一点点：
///
/// | 商业零售碟（59.94fps） | 1 秒峰值码率 | 10 秒峰值码率 | 装进 1 MiB 缓冲所需传输率 |
/// |---|---|---|---|
/// | GUOPEI.FT / .JT | 19.7 Mbps | 12.6 Mbps | **14.4 Mbps** |
/// | chseng.FT | 21.7 Mbps | 14.3 Mbps | **18.2 Mbps** |
/// | chseng.JT | — | — | **17.5 Mbps** |
///
/// 也就是说 2 Mbps 这个数和碟机的实际传输能力差了一个数量级，按它报出来的
/// "溢出"对任何一部有特效的片子都成立，等于一条永远亮着的警告——用户很快就
/// 学会无视它，真出问题时也就没人看了。
///
/// 现在换成一个**有物理意义**、又能和商业碟直接比的量：给定 1 MiB 缓冲，
/// 数据全部按时送达所需的最低传输率。它只取决于流本身，与播放器无关；
/// 超出 [`TRANSFER_ENVELOPE_BPS`]（商业碟实测最坏值）才告警。
#[derive(Debug, Clone)]
pub struct TransferReport {
    /// 所有 DisplaySet 的字节总长度。
    pub total_bytes: usize,
    /// 流时间跨度（秒），从首段 DTS 到末个 DS 的 PTS。
    pub duration_secs: f64,
    /// 平均码率（bit/s）。
    pub average_bitrate: f64,
    /// 任意 1 秒内送达的数据量折算的峰值码率（bit/s）。
    pub peak_1s_bitrate: f64,
    /// 1 MiB 编码数据缓冲下、全部段按时送达所需的最低传输率（bit/s）。
    pub required_rate: f64,
}

/// 传输率的告警线：商业零售碟在同类素材（59.94fps 逐帧特效）上实测的最坏值。
/// 见 [`TransferReport`] 的实测表。低于它的流，传输负载就在商业碟的范围之内。
pub const TRANSFER_ENVELOPE_BPS: f64 = 18_300_000.0;

/// PG 编码数据缓冲（EB）容量。
const EB_BYTES: f64 = (1u64 << 20) as f64;

/// 计算整条流的传输负载。
pub fn transfer_load(epochs: &[Epoch]) -> TransferReport {
    // 段按 DTS 到达解码器（在那一刻从缓冲里取走），还原成单调时间轴：
    // 32 位时间戳约 13.25 小时回绕一次，倒退超过半程就是回绕
    let mut segs: Vec<(i64, usize)> = Vec::new();
    let mut total_bytes = 0usize;
    let (mut carry, mut prev): (i64, Option<u32>) = (0, None);
    let mut last_pts: i64 = 0;
    for ds in epochs.iter().flat_map(|e| e.display_sets.iter()) {
        for seg in &ds.segments {
            if let Some(p) = prev
                && p > seg.dts_ticks
                && p - seg.dts_ticks > PTS_DIFF_BOUND
            {
                carry += 1i64 << 32;
            }
            prev = Some(seg.dts_ticks);
            segs.push((carry + seg.dts_ticks as i64, seg.byte_size()));
            total_bytes += seg.byte_size();
        }
        last_pts = carry + ds.pts_ticks() as i64;
    }
    segs.sort_by_key(|&(t, _)| t);

    let freq = MPEGTS_FREQ as f64;
    let duration_secs = match segs.first() {
        Some(&(t0, _)) if last_pts > t0 => (last_pts - t0) as f64 / freq,
        _ => 0.0,
    };
    let average_bitrate = if duration_secs > 0.0 {
        total_bytes as f64 * 8.0 / duration_secs
    } else {
        0.0
    };

    // 1 秒滑动窗口峰值（双指针）
    let mut peak_1s = 0usize;
    let (mut lo, mut sum) = (0usize, 0usize);
    for hi in 0..segs.len() {
        sum += segs[hi].1;
        while segs[hi].0 - segs[lo].0 >= MPEGTS_FREQ as i64 {
            sum -= segs[lo].1;
            lo += 1;
        }
        peak_1s = peak_1s.max(sum);
    }

    // 给定传输率时缓冲的峰值占用：到达即入队、按传输率排空的队列积压
    // （Lindley 递推）。积压的峰值与"需要提前多少送进缓冲"是同一个量。
    let backlog_peak = |rate_bps: f64| -> f64 {
        let drain = rate_bps / 8.0 / freq; // 字节/tick
        let (mut q, mut peak, mut last) = (0.0f64, 0.0f64, None::<i64>);
        for &(t, n) in &segs {
            if let Some(l) = last {
                q = (q - (t - l) as f64 * drain).max(0.0);
            }
            q += n as f64;
            last = Some(t);
            peak = peak.max(q);
        }
        peak
    };
    // 积压峰值随传输率单调下降，二分即可。上限 1 Gbps 还放不下，说明同一时刻
    // 到达的数据本身就超过缓冲——多快都送不进去
    const MAX_RATE: f64 = 1.0e9;
    let required_rate = if backlog_peak(MAX_RATE) > EB_BYTES {
        f64::INFINITY
    } else {
        let (mut lo_r, mut hi_r) = (0.0f64, MAX_RATE);
        for _ in 0..40 {
            let mid = (lo_r + hi_r) / 2.0;
            if backlog_peak(mid) <= EB_BYTES {
                hi_r = mid;
            } else {
                lo_r = mid;
            }
        }
        hi_r
    };

    TransferReport {
        total_bytes,
        duration_secs,
        average_bitrate,
        peak_1s_bitrate: peak_1s as f64 * 8.0,
        required_rate,
    }
}

/// 综合合规性检查：PTS/DTS 合理性 + DisplaySet 结构 + 传输负载。
///
/// 这是编码后的最终校验，确保输出流可被商业蓝光制作软件（Scenarist 等）接受。
/// `fps_grid` 用于帧时长裕量校验与帧网格对齐校验（精确分数，不用浮点）。
pub fn full_compliance_check(
    epochs: &[Epoch],
    video_w: u16,
    video_h: u16,
    fps_grid: crate::pgs::timecode::Fps,
) -> ComplianceReport {
    let mut report = ComplianceReport::new();

    // 1. PTS/DTS 合理性（含段级时序）
    let timing = check_pts_dts_sanity(epochs, video_w, video_h, fps_grid);
    for issue in timing.issues {
        report.issues.push(issue);
    }
    if !timing.is_compliant {
        report.is_compliant = false;
    }

    // 2. DisplaySet 结构（含对象/调色板语义）
    let structure = is_compliant(epochs, video_w, video_h);
    for issue in structure.issues {
        report.issues.push(issue);
    }
    if !structure.is_compliant {
        report.is_compliant = false;
    }

    // 3. 传输负载：只在超出商业碟实测范围时告警（见 [`TransferReport`]）
    let transfer = transfer_load(epochs);
    if transfer.required_rate > TRANSFER_ENVELOPE_BPS {
        report.add_warning(format!(
            "传输负载偏高：1 MiB 编码缓冲下需要 {:.1} Mbps 才能按时送达，\
             高于商业零售碟实测的最坏值 {:.1} Mbps，部分碟机可能在高峰处卡顿",
            transfer.required_rate / 1e6,
            TRANSFER_ENVELOPE_BPS / 1e6
        ));
    }
    report.transfer = Some(transfer);

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgs::segment::{
        CompositionObject, CompositionState, PaletteEntry, Segment, WindowDefinition,
    };

    // 窗口 50x30 的重绘耗时（ceil(1500*90000/32e6)=5）与对象解码耗时（ceil(1500*90000/16e6)=9）
    const WINDOW_WIPE: u32 = 5;
    const OBJ_DECODE: u32 = 9;

    /// 构造时序真实（段级 PTS/DTS 满足 PGS 解码器模型）的 EpochStart DS。
    fn make_valid_epoch_start_ds(pts: u32, dts: u32) -> DisplaySet {
        let window = WindowDefinition::new(0, 100, 200, 50, 30);
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let bitmap = vec![0u8; 50 * 30]; // 全透明索引 0
        let rle = crate::pgs::rle::encode_rle(&bitmap, 50, 30);
        let ods_pts = dts + OBJ_DECODE;
        let segments = vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                pts,
                dts,
            ),
            Segment::wds(&[window], pts - WINDOW_WIPE, dts),
            Segment::pds(
                0,
                1,
                &[(0, PaletteEntry::new(128, 128, 128, 255))],
                dts,
                dts,
            ),
            Segment::ods_sequence(0, 1, 50, 30, &rle, ods_pts, dts)
                .into_iter()
                .next()
                .unwrap(),
            Segment::end(ods_pts, ods_pts),
        ];
        DisplaySet::new(segments)
    }

    fn make_normal_ds(pts: u32, dts: u32, comp_num: u16) -> DisplaySet {
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let segments = vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                comp_num,
                CompositionState::Normal,
                false,
                0,
                &[co],
                pts,
                dts,
            ),
            Segment::end(pts, dts),
        ];
        DisplaySet::new(segments)
    }

    #[test]
    fn test_sanity_ok() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(101_250, 90000),
            make_normal_ds(198_750, 150000, 1),
        ]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(report.is_compliant, "应为合规：{:?}", report.issues);
    }

    #[test]
    fn test_sanity_segment_dts_backward() {
        // 小幅 DTS 回退 = 解码期重叠：正确样本本身就有 985 处，不是错误
        let overlap = Epoch::new(vec![
            make_valid_epoch_start_ds(198_750, 100_000),
            make_normal_ds(210_000, 50_000, 1), // 比上一 END dts 早约 0.56 秒
        ]);
        let r1 = check_pts_dts_sanity(
            &[overlap],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(
            r1.issues
                .iter()
                .any(|i| i.message.contains("解码期与前一 DS 重叠")),
            "小幅回退应报为重叠警告"
        );

        // 大幅回退（> 1 秒）不可能是重叠，必是时间戳错乱，仍报错误
        let broken = Epoch::new(vec![
            make_valid_epoch_start_ds(900_000, 800_000),
            make_normal_ds(910_000, 500_000, 1), // 比上一 END dts 早约 3.3 秒
        ]);
        let r2 = check_pts_dts_sanity(
            &[broken],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!r2.is_compliant, "大幅 DTS 回退应判为错误");
        assert!(r2.issues.iter().any(|i| i.message.contains("时间戳错乱")));
    }
    #[test]
    fn test_sanity_dts_after_pts() {
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[],
                100000,
                200000,
            ),
            Segment::end(100000, 200000),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(
            !report.is_compliant,
            "应检测到 PTS 早于 DTS（解码晚于显示）"
        );
    }

    #[test]
    fn test_sanity_pts_not_monotonic() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(198_750, 100000),
            make_normal_ds(150000, 140000, 1), // PTS < prev PTS
        ]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!report.is_compliant, "应检测到 PTS 非单调");
    }

    #[test]
    fn test_sanity_decode_window_too_long() {
        // PTS - DTS > 1 秒（90000 ticks）→ 解码窗口警告
        let epoch = Epoch::new(vec![make_valid_epoch_start_ds(198_750, 100000)]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.severity == IssueSeverity::Warning)
        );
    }

    #[test]
    fn test_sanity_wds_pts_eq_dts() {
        // WDS 段 PTS == DTS → 错误（窗口重绘必须耗时）
        let window = WindowDefinition::new(0, 100, 200, 50, 30);
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                101_250,
                90000,
            ),
            Segment::wds(&[window], 90000, 90000), // PTS == DTS
            Segment::end(90000, 90000),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!report.is_compliant, "应检测到 WDS PTS == DTS");
    }

    #[test]
    fn test_sanity_ods_pts_eq_dts() {
        // ODS 段 PTS == DTS → 错误（对象解码必须耗时）
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[],
                101_250,
                90000,
            ),
            Segment::ods_sequence(0, 1, 50, 30, &[0x00, 0x00], 90000, 90000)
                .into_iter()
                .next()
                .unwrap(),
            Segment::end(90000, 90000),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = check_pts_dts_sanity(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!report.is_compliant, "应检测到 ODS PTS == DTS");
    }

    #[test]
    fn test_sanity_cross_epoch_es_dts_before_prev_pts() {
        // 第二 Epoch 的 EpochStart DTS 早于第一 Epoch 末 PTS → 跨 Epoch 解码冲突
        let e1 = Epoch::new(vec![make_valid_epoch_start_ds(101_250, 90000)]);
        let e2 = Epoch::new(vec![make_valid_epoch_start_ds(105_000, 50000)]); // dts 50000 < prev pts 100000
        let report = check_pts_dts_sanity(
            &[e1, e2],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!report.is_compliant, "应检测到跨 Epoch DTS 冲突");
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("EpochStart DTS 早于"))
        );
    }

    #[test]
    fn test_is_compliant_valid() {
        let epoch = Epoch::new(vec![make_valid_epoch_start_ds(101_250, 90000)]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(report.is_compliant, "应为合规：{:?}", report.issues);
    }

    #[test]
    fn test_is_compliant_missing_pcs() {
        let ds = DisplaySet::new(vec![Segment::wds(&[], 100, 100), Segment::end(100, 100)]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
    }

    #[test]
    fn test_is_compliant_missing_end() {
        let ds = DisplaySet::new(vec![Segment::pcs(
            1920,
            1080,
            0x20,
            0,
            CompositionState::EpochStart,
            false,
            0,
            &[],
            100,
            100,
        )]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
    }

    #[test]
    fn test_is_compliant_window_out_of_frame() {
        // 窗口超出视频帧
        let window = WindowDefinition::new(0, 1900, 1000, 100, 100); // 1900+100 > 1920
        let co = CompositionObject::new(0, 0, 1900, 1000, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::wds(&[window], 100, 100),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("超出视频帧"))
        );
    }

    #[test]
    fn test_is_compliant_first_ds_not_epoch_start() {
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::Normal,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("EpochStart"))
        );
    }

    #[test]
    fn test_is_compliant_palette_undefined() {
        // PCS 设置 palette_update_flag 但解码器中从未定义该调色板 → 错误
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                true,
                3,
                &[co],
                100,
                100,
            ),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("未定义的调色板"))
        );
    }

    #[test]
    fn test_is_compliant_palette_defined_in_same_ds() {
        // palette 动画标准用法：PCS 引用 palette 1，本 DS 自带 PDS 定义
        // palette 1（PDS 在本 DS 内、PTS 之前生效）→ 不报"未定义调色板"
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let pal: Vec<(u8, PaletteEntry)> = (0..8)
            .map(|k| (k, PaletteEntry::new(16, 128, 128, 255)))
            .collect();
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::Normal,
                true,
                1,
                &[co],
                100,
                100,
            ),
            Segment::pds(1, 5, &pal, 100, 100),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(
            !report
                .issues
                .iter()
                .any(|i| i.message.contains("未定义的调色板")),
            "同帧 PDS 定义的调色板不应报错：{:?}",
            report.issues.iter().map(|i| &i.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_is_compliant_object_undefined() {
        // cobj 引用从未发送 ODS 的对象 → 错误
        let co = CompositionObject::new(7, 0, 100, 200, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("未定义的对象"))
        );
    }

    #[test]
    fn test_is_compliant_object_out_of_window() {
        // cobj 位置越出窗口边界 → 错误
        let window = WindowDefinition::new(0, 100, 200, 50, 30);
        let co = CompositionObject::new(0, 0, 140, 200, false); // 140 + 50 > 150
        let bitmap = vec![0u8; 50 * 30];
        let rle = crate::pgs::rle::encode_rle(&bitmap, 50, 30);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                1000,
                900,
            ),
            Segment::wds(&[window], 1000, 900),
            Segment::pds(
                0,
                1,
                &[(0, PaletteEntry::new(128, 128, 128, 255))],
                900,
                900,
            ),
            Segment::ods_sequence(0, 1, 50, 30, &rle, 909, 900)
                .into_iter()
                .next()
                .unwrap(),
            Segment::end(909, 909),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(report.issues.iter().any(|i| i.message.contains("越出窗口")));
    }

    /// 锚在窗口**左侧**或**上方**的对象同样越界——早先只查右边和下边，这两种会被放过。
    #[test]
    fn test_is_compliant_object_left_or_above_window() {
        for (x, y) in [(90u16, 200u16), (100, 190)] {
            let window = WindowDefinition::new(0, 100, 200, 50, 30);
            let co = CompositionObject::new(0, 0, x, y, false);
            let rle = crate::pgs::rle::encode_rle(&[0u8; 20 * 10], 20, 10);
            let ds = DisplaySet::new(vec![
                Segment::pcs(
                    1920,
                    1080,
                    0x20,
                    0,
                    CompositionState::EpochStart,
                    false,
                    0,
                    &[co],
                    1000,
                    900,
                ),
                Segment::wds(&[window], 1000, 900),
                Segment::pds(
                    0,
                    1,
                    &[(0, PaletteEntry::new(128, 128, 128, 255))],
                    900,
                    900,
                ),
                Segment::ods_sequence(0, 1, 20, 10, &rle, 909, 900)
                    .into_iter()
                    .next()
                    .unwrap(),
                Segment::end(909, 909),
            ]);
            let report = is_compliant(&[Epoch::new(vec![ds])], 1920, 1080);
            assert!(
                report.issues.iter().any(|i| i.message.contains("越出窗口")),
                "对象 ({x},{y}) 在窗口 (100,200) 之外却没报：{:?}",
                report.issues
            );
        }
    }

    #[test]
    fn test_is_compliant_palette_ff_not_transparent() {
        // 调色板条目 0xFF alpha != 0 → 错误
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::pds(
                0,
                1,
                &[(0xFF, PaletteEntry::new(128, 128, 128, 255))],
                100,
                100,
            ),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("0xFF alpha"))
        );
    }

    #[test]
    fn test_is_compliant_palette_version_gap() {
        // 调色板版本从 1 跳到 3 → 警告
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let mut segs = vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::pds(
                0,
                1,
                &[(0, PaletteEntry::new(128, 128, 128, 255))],
                100,
                100,
            ),
            Segment::end(100, 100),
        ];
        segs.push(Segment::pds(
            0,
            3,
            &[(0, PaletteEntry::new(128, 128, 128, 255))],
            200,
            200,
        ));
        let ds = DisplaySet::new(segs);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("未按 1 递增")),
            "应警告版本跳变：{:?}",
            report.issues
        );
    }

    /// 对象位图重发时 `object_version_number` 必须递进——否则碟机沿用旧位图。
    ///
    /// 这类缺陷在 PC 播放器上**完全看不出来**（它不看版本号、每次都重载），
    /// 只有上碟机才暴露成逐帧闪烁，所以必须由校验器盯住。
    #[test]
    fn test_is_compliant_object_version_not_incremented() {
        let window = WindowDefinition::new(0, 100, 200, 50, 30);
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let pal = [(0u8, PaletteEntry::new(128, 128, 128, 255))];
        let rle_a = crate::pgs::rle::encode_rle(&vec![0u8; 50 * 30], 50, 30);
        let mut bmp_b = vec![0u8; 50 * 30];
        bmp_b[10] = 0; // 内容不同即可，索引仍须已定义
        let rle_b = crate::pgs::rle::encode_rle(&bmp_b, 50, 30);
        let one = |v: u8, rle: &[u8], t: u32| {
            Segment::ods_sequence(0, v, 50, 30, rle, t + 9, t)
                .into_iter()
                .next()
                .unwrap()
        };
        let mk = |v: u8, rle: &[u8], t: u32, st| {
            DisplaySet::new(vec![
                Segment::pcs(1920, 1080, 0x20, 0, st, false, 0, &[co], t + 100, t),
                Segment::wds(&[window], t + 100, t),
                Segment::pds(0, v, &pal, t, t),
                one(v, rle, t),
                Segment::end(t + 9, t + 9),
            ])
        };
        // 第二个 DS 换了位图却仍用 version 0
        let epoch = Epoch::new(vec![
            mk(0, &rle_a, 1000, CompositionState::EpochStart),
            mk(0, &rle_b, 2000, CompositionState::Normal),
        ]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("碟机可能沿用旧位图")),
            "位图变了而版本没变，应当报警：{:?}",
            report.issues
        );
    }

    #[test]
    fn test_is_compliant_undefined_palette_entry_used() {
        // ODS 位图引用调色板中未定义的索引 5 → 警告
        let window = WindowDefinition::new(0, 100, 200, 50, 30);
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let bitmap = vec![5u8; 50 * 30]; // 全部索引 5
        let rle = crate::pgs::rle::encode_rle(&bitmap, 50, 30);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                1000,
                900,
            ),
            Segment::wds(&[window], 1000, 900),
            Segment::pds(
                0,
                1,
                &[(0, PaletteEntry::new(128, 128, 128, 255))],
                900,
                900,
            ),
            Segment::ods_sequence(0, 1, 50, 30, &rle, 909, 900)
                .into_iter()
                .next()
                .unwrap(),
            Segment::end(909, 909),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.message.contains("未定义调色板条目")),
            "应警告未定义条目：{:?}",
            report.issues
        );
    }

    #[test]
    fn test_is_compliant_ods_illegal_dimensions() {
        // ODS 尺寸 4x4（< 8）→ 错误
        let co = CompositionObject::new(0, 0, 0, 0, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::ods_sequence(0, 1, 4, 4, &[0x00, 0x00], 100, 100)
                .into_iter()
                .next()
                .unwrap(),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(report.issues.iter().any(|i| i.message.contains("非法尺寸")));
    }

    #[test]
    fn test_is_compliant_window_change_mid_epoch() {
        // Epoch 中途 WDS 变更窗口尺寸 → 错误
        let w1 = WindowDefinition::new(0, 100, 200, 50, 30);
        let w2 = WindowDefinition::new(0, 100, 200, 80, 30);
        let co = CompositionObject::new(0, 0, 100, 200, false);
        let e = Epoch::new(vec![
            DisplaySet::new(vec![
                Segment::pcs(
                    1920,
                    1080,
                    0x20,
                    0,
                    CompositionState::EpochStart,
                    false,
                    0,
                    &[co],
                    100,
                    100,
                ),
                Segment::wds(&[w1], 100, 100),
                Segment::end(100, 100),
            ]),
            DisplaySet::new(vec![
                Segment::pcs(
                    1920,
                    1080,
                    0x20,
                    1,
                    CompositionState::Acquisition,
                    false,
                    0,
                    &[co],
                    200,
                    200,
                ),
                Segment::wds(&[w2], 200, 200),
                Segment::end(200, 200),
            ]),
        ]);
        let report = is_compliant(&[e], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(report.issues.iter().any(|i| i.message.contains("中途变更")));
    }

    #[test]
    fn test_is_compliant_overlapping_windows() {
        // 双窗口相互重叠 → 错误
        let w1 = WindowDefinition::new(0, 0, 0, 100, 100);
        let w2 = WindowDefinition::new(1, 50, 50, 100, 100); // 与 w1 重叠
        let co = CompositionObject::new(0, 0, 0, 0, false);
        let ds = DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                100,
                100,
            ),
            Segment::wds(&[w1, w2], 100, 100),
            Segment::end(100, 100),
        ]);
        let epoch = Epoch::new(vec![ds]);
        let report = is_compliant(&[epoch], 1920, 1080);
        assert!(!report.is_compliant);
        assert!(report.issues.iter().any(|i| i.message.contains("相互重叠")));
    }

    /// 小流：传输需求远低于告警线。
    #[test]
    fn test_transfer_load_small_stream() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(90000, 0),
            make_normal_ds(180000, 90000, 1), // 间隔 1 秒
        ]);
        let r = transfer_load(&[epoch]);
        assert!(r.total_bytes > 0);
        assert!(
            (r.duration_secs - 2.0).abs() < 0.01,
            "时长应为 2 秒，实际 {}",
            r.duration_secs
        );
        assert!(
            r.required_rate < 1.0e6,
            "几十字节的流不该需要 1 Mbps：{}",
            r.required_rate
        );
    }

    fn big_ds(pts: u32, dts: u32, n: usize) -> DisplaySet {
        let rle = vec![0u8; n];
        let window = WindowDefinition::new(0, 0, 0, 1920, 1080);
        let co = CompositionObject::new(0, 0, 0, 0, false);
        let mut segs = vec![
            Segment::pcs(
                1920,
                1080,
                0x20,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                pts,
                dts,
            ),
            Segment::wds(&[window], pts, dts),
        ];
        segs.extend(Segment::ods_sequence(0, 0, 1920, 1080, &rle, pts, dts));
        segs.push(Segment::end(pts, dts));
        DisplaySet::new(segs)
    }

    /// 所需传输率的定义：以它排空，缓冲峰值**正好**卡在 1 MiB。
    /// 0 秒与 0.25 秒各到 0.75 MiB：第二批到达时缓冲里最多还能剩 0.25 MiB，
    /// 也就是 0.25 秒内得先送走 0.5 MiB → 2 MiB/秒。
    #[test]
    fn test_transfer_load_required_rate_matches_hand_calculation() {
        let part = 3 * (1 << 20) / 4;
        let e = Epoch::new(vec![big_ds(10, 0, part), big_ds(22_510, 22_500, part)]);
        let r = transfer_load(&[e]);
        let expect = 2.0 * EB_BYTES * 8.0;
        assert!(
            (r.required_rate - expect).abs() / expect < 0.02,
            "所需传输率 {:.2} Mbps，手算 {:.2} Mbps",
            r.required_rate / 1e6,
            expect / 1e6
        );
    }

    /// 同一时刻到达的数据本身就超过 1 MiB：多快都送不进去，如实报无穷大。
    #[test]
    fn test_transfer_load_single_burst_over_buffer_is_infinite() {
        let e = Epoch::new(vec![big_ds(90000, 0, 1 << 21)]);
        assert!(transfer_load(&[e]).required_rate.is_infinite());
    }

    #[test]
    fn test_full_compliance_check_ok() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(101_250, 90000),
            make_normal_ds(198_750, 150000, 1),
        ]);
        let report = full_compliance_check(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(report.is_compliant, "应为合规：{:?}", report.issues);
    }

    #[test]
    fn test_full_compliance_check_fail() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(198_750, 100000),
            make_normal_ds(200100, 50000, 1), // 段级 DTS 回退
        ]);
        let report = full_compliance_check(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert!(!report.is_compliant);
    }

    /// byte_size() 必须与 to_bytes().len() 一致
    #[test]
    fn test_byte_size_matches_to_bytes() {
        // 传输负载按段的 byte_size() 计量，它必须与真正写出的字节数一致
        for ds in [
            make_valid_epoch_start_ds(90000, 0),
            make_normal_ds(180000, 90000, 1),
        ] {
            let sum: usize = ds.segments.iter().map(|s| s.byte_size()).sum();
            assert_eq!(sum, ds.to_bytes().len());
        }
    }

    /// 综合检查要把传输负载一并带回给调用方（main 据此打印码率统计）。
    #[test]
    fn test_full_compliance_check_attaches_transfer_report() {
        let epoch = Epoch::new(vec![
            make_valid_epoch_start_ds(90000, 0),
            make_normal_ds(180000, 90000, 1),
        ]);
        let direct = transfer_load(std::slice::from_ref(&epoch)).total_bytes;
        let comp = full_compliance_check(
            &[epoch],
            1920,
            1080,
            crate::pgs::timecode::Fps::from_bdn(24.0).unwrap(),
        );
        assert_eq!(comp.transfer.expect("应包含传输负载").total_bytes, direct);
    }
}
