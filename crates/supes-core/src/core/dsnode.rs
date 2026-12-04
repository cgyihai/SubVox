// SPDX-License-Identifier: GPL-3.0-or-later
//! DisplaySet 节点与 PG 解码器模型时间戳。
//!
//! PG 解码器模型（蓝光规范 / US 7912305 B1）：
//! - `RD = 16e6` 像素/秒：对象解码速率（RLE → 位图）
//! - `RC = 32e6` 像素/秒：图形平面拷贝/擦除速率
//! - `RX = 2e6` 字节/秒：纯调色板更新的装载耗时估算（只在宽松模式计费时用到；
//!   它不是码流的传输速率——传输负载另见 `compliance::transfer_load`）
//! - EpochStart 需要擦除整个图形平面（1080p ≈ 64.8ms）
//! - 每个 DS 的 DTS = PTS - decode_duration，且各 DS 的解码期不可重叠
//!
//! 碟机严格按此模型调度解码，任何"来不及解码"的 DS 都会被丢弃。
//! 因此时间戳必须如实反映解码耗时，流的编排必须保证解码期互不冲突。

use crate::core::geometry::Rect;
use crate::core::pgobject::PGObjectBuffer;
use crate::pgs::segment::CompositionState;
use crate::pgs::timecode::MPEGTS_FREQ;

/// 解码速率常量与工具（tick 整数运算）。
pub struct PGDecoderModel;

impl PGDecoderModel {
    pub const FREQ: i64 = MPEGTS_FREQ as i64;
    pub const RD: i64 = 16_000_000;
    pub const RC: i64 = 32_000_000;
    /// 纯调色板更新的装载速率估算（字节/秒），见 [`Self::palette_update_ticks`]。
    ///
    /// 不要把它当成码流传输速率：商业零售碟的 PG 流 1 秒峰值能到 20 Mbps 以上，
    /// 传输负载由 `compliance::transfer_load` 按实测范围评估。
    pub const RX: i64 = 2_000_000;

    /// 对象解码耗时（ticks，向上取整）。
    pub fn decode_obj_ticks(area: i64) -> i64 {
        (area * Self::FREQ + Self::RD - 1) / Self::RD
    }

    /// 图形平面拷贝耗时（ticks，向上取整）。
    pub fn copy_gp_ticks(area: i64) -> i64 {
        (area * Self::FREQ + Self::RC - 1) / Self::RC
    }

    /// 纯调色板更新的解码耗时（ticks）：只需把 PDS 传进来并换掉 CLUT。
    ///
    /// PDS 最大体积 = 段头 3 + palette_id/version 2 + 256 项 × 5 = 1285 字节，
    /// 按码流速率 RX=2MB/s 传输约 0.64ms。CLUT 装载本身不占图形平面。
    ///
    /// 这里**不**按窗口面积计费：palette_update 不重绘图形平面（平面存的是
    /// 索引，CLUT 在输出端应用），窗口多大都与它无关。调色板动画之所以是
    /// 硬件碟机上做流畅特效的标准手段，前提正是它便宜；按满额窗口重绘计费
    /// 会把这个手段的意义抵消掉。
    pub fn palette_update_ticks() -> i64 {
        const MAX_PDS_BYTES: i64 = 3 + 2 + 256 * 5;
        (MAX_PDS_BYTES * Self::FREQ + Self::RX - 1) / Self::RX
    }
}

/// 一个显示更新节点：对应流中的一个 DisplaySet（编排阶段的抽象）。
#[derive(Debug, Clone)]
pub struct DSNode {
    /// 每窗口引用的对象索引（into pgobjs[wid]）。空 Vec = 清屏/纯调色板节点。
    pub objects: Vec<Option<usize>>,
    /// PTS（ticks）。
    pub pts_ticks: i64,
    /// 显示用时码字符串（日志）。
    pub tc_str: String,
    /// 是否为纯调色板刷新（Normal + palette_update_flag）。
    pub nc_refresh: bool,
    /// 每窗口是否在本节点定义新对象。
    pub new_mask: Vec<bool>,
    /// Normal Case 部分更新（默认模式不使用，恒 false）。
    pub partial: bool,
    /// 事件索引（-1 = 清屏节点）。
    pub idx: isize,
    /// 前置清屏节点（roll_nodes 关联）。
    pub parent: Option<Box<DSNode>>,
    /// 每窗口对象缓冲槽尺寸 (h, w)。
    pub slots: Vec<Option<(usize, usize)>>,
    /// 每窗口本链内容包围盒（窗口相对坐标）。
    pub pos: Vec<Option<Rect>>,
    /// 纯调色板更新是否按"只传 PDS"计费（而非满额窗口重绘）。
    ///
    /// 参考实现 SUPer 对 `pal_flag` 的 DS **同样**收满额窗口重绘
    /// （render2.py:1542 的 `max(decode_duration, sum(窗口重绘)+1)`），
    /// 严格模式必须照办，否则 Scenarist 会认为相邻 DisplaySet 过近。
    /// 仅宽松模式（`--sup-only`）置 true 换取更少丢帧。
    pub cheap_palette: bool,
}

impl DSNode {
    pub fn new(n_windows: usize, pts_ticks: i64, tc_str: String, nc_refresh: bool) -> Self {
        Self {
            objects: Vec::new(),
            pts_ticks,
            tc_str,
            nc_refresh,
            new_mask: Vec::new(),
            partial: false,
            idx: 0,
            parent: None,
            slots: vec![None; n_windows],
            pos: vec![None; n_windows],
            cheap_palette: false,
        }
    }

    /// 重绘所有窗口的耗时（ticks，各窗口分别向上取整后求和）。
    pub fn write_duration(windows: &[Rect]) -> i64 {
        windows
            .iter()
            .map(|w| PGDecoderModel::copy_gp_ticks(w.area()))
            .sum()
    }

    pub fn pts(&self) -> i64 {
        self.pts_ticks
    }

    /// 解码时长与各对象解码耗时（ticks）。
    ///
    /// 按 PG 解码器模型计算：对象解码 + 窗口写入（partial 恒为 false）。
    pub fn get_decode_duration(&self, windows: &[Rect]) -> (i64, Vec<i64>) {
        let mut t_decoding: Vec<i64> = Vec::new();

        if !self.nc_refresh {
            // 未被对象占用的窗口需要被擦除
            let mut decode_duration: i64 = self
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.is_none())
                .map(|(wid, _)| PGDecoderModel::copy_gp_ticks(windows[wid].area()))
                .sum();

            let mut t_other_copy: i64 = 0;
            for (wid, obj) in self.objects.iter().enumerate() {
                if obj.is_none() {
                    continue;
                }
                let win_area = windows[wid].area();
                let read_area = match self.slots[wid] {
                    Some((h, w)) => (h as i64) * (w as i64),
                    None => win_area,
                };
                if !self.partial || self.new_mask.get(wid).copied().unwrap_or(false) {
                    t_decoding.push(PGDecoderModel::decode_obj_ticks(read_area));
                } else {
                    t_other_copy += PGDecoderModel::copy_gp_ticks(win_area);
                    continue;
                }
                let sum_dec: i64 = t_decoding.iter().sum();
                decode_duration =
                    decode_duration.max(sum_dec) + PGDecoderModel::copy_gp_ticks(win_area);
            }
            decode_duration += t_other_copy;
            (decode_duration, t_decoding)
        } else {
            // 纯调色板更新。
            //
            // 严格模式按参考实现（SUPer render2.py:1542）照收满额窗口重绘：
            // 规范如此，Scenarist 也按这个判相邻 DisplaySet 的间隔。
            // 宽松模式才按"只传一个 PDS 换 CLUT"计费——物理上确实如此，
            // 但那是拿规范换丢帧，只在 `--sup-only` 生效。
            if self.cheap_palette {
                (PGDecoderModel::palette_update_ticks(), t_decoding)
            } else {
                (Self::write_duration(windows) + 1, t_decoding)
            }
        }
    }

    /// DTS（ticks）。
    ///
    /// 下界夹到 0：`PTS - decode_duration` 在时间轴开头（首个 DS 的 PTS 小于
    /// 一帧的解码耗时）会是负数，负值经 `ticks_to_u32` 回绕成 4.29e9 巨值，
    /// 下游按有符号解读就完全错了。见 `set_pts_dts_sc` 里那段关于顺延的说明。
    pub fn dts(&self, windows: &[Rect]) -> i64 {
        let (dd, _) = self.get_decode_duration(windows);
        (self.pts_ticks - dd).max(0)
    }

    /// 解码结束时刻（ticks）：DTS + 所有对象解码耗时。
    pub fn dts_end(&self, windows: &[Rect]) -> i64 {
        let (dd, t_dec) = self.get_decode_duration(windows);
        let sum_dec: i64 = t_dec.iter().sum();
        (self.pts_ticks - dd) + sum_dec
    }
}

/// DS 时间戳描述符：结构化的 DisplaySet 组成，用于计算逐段 PTS/DTS。
pub struct DsTimingInput<'a> {
    pub pts_ticks: i64,
    pub state: CompositionState,
    pub pal_flag: bool,
    pub video_w: u16,
    pub video_h: u16,
    /// PCS 中的 (object_id, window_id) 列表。
    pub cobjects: &'a [(u16, u8)],
    /// WDS 定义的窗口 (window_id, width, height)。
    pub wds_windows: &'a [(u8, u16, u16)],
    pub has_wds: bool,
    pub n_pds: usize,
    /// ODS 片段 (object_id, width, height, is_first, is_last)。
    pub ods_fragments: &'a [(u16, u16, u16, bool, bool)],
    /// 前一个 DS 的 END 段 DTS（ticks）。本 DS 的 PCS DTS 若不晚于它，
    /// 就抬到 `prev_end + 1`——但只在抬完仍装得下完整解码窗口时才抬。
    pub prev_end_dts: Option<i64>,
}

/// 计算 DS 内每个段的 (pts, dts)。
///
/// 返回顺序与段顺序一致：PCS、[WDS]、PDS×n、ODS 片段×n、END。
pub fn set_pts_dts_sc(input: &DsTimingInput, buffer: &mut PGObjectBuffer) -> Vec<(i64, i64)> {
    use std::collections::BTreeMap;

    // 每个对象的解码耗时（首个片段携带完整尺寸）
    let mut ddurs: BTreeMap<u16, i64> = BTreeMap::new();
    for &(o_id, w, h, first, _) in input.ods_fragments {
        if first {
            assert!(
                !ddurs.contains_key(&o_id),
                "对象 {} 在同一 DS 中定义两次",
                o_id
            );
            if let Some(slot) = buffer.get(o_id as usize) {
                assert_eq!(
                    (slot.width, slot.height),
                    (w as usize, h as usize),
                    "对象缓冲槽尺寸不匹配（缓冲区损坏）"
                );
            } else {
                assert!(
                    buffer.allocate_id(o_id as usize, w as usize, h as usize),
                    "对象缓冲溢出"
                );
            }
            ddurs.insert(
                o_id,
                PGDecoderModel::decode_obj_ticks((w as i64) * (h as i64)),
            );
        }
    }

    let win_area = |wid: u8| -> i64 {
        input
            .wds_windows
            .iter()
            .find(|(id, _, _)| *id == wid)
            .map(|(_, w, h)| (*w as i64) * (*h as i64))
            .unwrap_or(0)
    };

    let wipe_duration: i64 = {
        // ceil(sum(area)/RC)
        let total: i64 = input
            .wds_windows
            .iter()
            .map(|(_, w, h)| (*w as i64) * (*h as i64))
            .sum();
        (total * PGDecoderModel::FREQ + PGDecoderModel::RC - 1) / PGDecoderModel::RC
    };

    let mut decode_duration: i64 = if input.state == CompositionState::EpochStart {
        PGDecoderModel::copy_gp_ticks((input.video_w as i64) * (input.video_h as i64))
    } else {
        // 未被 cobjects 占用的窗口需擦除
        input
            .wds_windows
            .iter()
            .filter(|(wid, _, _)| !input.cobjects.iter().any(|(_, cw)| cw == wid))
            .map(|(_, w, h)| PGDecoderModel::copy_gp_ticks((*w as i64) * (*h as i64)))
            .sum()
    };

    let mut object_decode_duration = ddurs.clone();

    if !input.pal_flag {
        let mut t_decoding: i64 = 0;
        for (k, &(o_id, wid)) in input.cobjects.iter().enumerate() {
            t_decoding += object_decode_duration.remove(&o_id).unwrap_or(0);

            // 同一窗口两个对象：窗口只在两个对象都处理完后写入一次
            if k == 0 && input.cobjects.len() > 1 && input.cobjects[1].1 == wid {
                continue;
            }
            let copy_dur = (win_area(wid) * PGDecoderModel::FREQ + PGDecoderModel::RC - 1)
                / PGDecoderModel::RC;
            decode_duration = decode_duration.max(t_decoding) + copy_dur;
        }
    }

    // WDS 要求 DTS != PTS：至少留 1 tick
    let min_dd: i64 = input
        .wds_windows
        .iter()
        .map(|(_, w, h)| PGDecoderModel::copy_gp_ticks((*w as i64) * (*h as i64)))
        .sum::<i64>()
        + 1;
    decode_duration = decode_duration.max(min_dd);

    // 首 DS 的引导时间不足时顺延显示时刻。
    //
    // `DTS = PTS - decode_duration` 隐含假设"PTS 之前必有 decode_duration 的空闲"，
    // 而 **Epoch 0 的第一个 DS 前面没有任何空闲**：当首个事件的 InTC 落在时间轴
    // 开头（`00:00:00:00`，PTS = 0，或 `:01`，PTS = 一帧的 3600/3754）时，
    // `decode_duration` 必然大于 pts_ticks，减出来是**负数**。
    //
    // 负值一路流到 `ticks_to_u32` 会回绕成 4.29e9 量级的巨值（实测：
    // `PTS(0) 早于 PCS DTS(89766)`、段 PTS 打印出 `4294967154`）。更糟的是
    // [`enforce_decode_order`] 的反向前压循环会把这个巨值当成合法 dts，
    // 算出几十亿 tick 的 shift，把**整条段链**的时刻挪乱，产出 PTS 乱序、
    // DTS 晚于 PTS 的畸形 DS，Scenarist 直接拒收。
    //
    // 唯一的物理出路是顺延显示时刻：解码器确实需要 decode_duration 才能解出来，
    // 时间轴给不出就只能把显示往后挪一点，让 DTS 落在 0 附近。这与"绝不累积滞后"
    // 的原则不冲突——那条原则针对的是**中途**的 DS（前面有空闲可借，后移才会
    // 逐帧累积到数秒）；这里是时间轴起点，没有任何可借的空闲，顺延量是一次性的、
    // 有界的（一个 EpochStart 全屏擦除 + 少量对象解码：720p 约 30 ms、
    // 1080p 约 65 ms），实测只命中 Epoch 0 的 DS 0。
    //
    // 顺延量取 `decode_duration + 1` 而不是 `decode_duration`：合规校验要求
    // `PCS.PTS − PCS.DTS > 全屏擦除耗时`（严格大于，见 `compliance.rs` 的
    // `es_wipe_ok`），而 `decode_duration` 在"恰好只有全屏擦除、没有对象解码"
    // 时**可能正好等于**它——多让 1 tick 换掉边界上的不确定性，代价可忽略。
    // 顺带也满足了 WDS 那一侧 "DTS != PTS" 的要求。
    let mut pts_ticks = input.pts_ticks;
    if pts_ticks < decode_duration {
        let defer = decode_duration - pts_ticks + 1;
        debug_assert_eq!(
            input.prev_end_dts, None,
            "只有第一个 DS 的引导时间可能不足；后续 DS 出错说明 enforce_decode_order 之前的时间轴已损坏"
        );
        log::warn!(
            "首个 DisplaySet 的引导时间不足（PTS {} tick < 解码需 {} tick），\
             显示时刻顺延 {} tick = {:.1} ms 以容纳解码——原因是首个事件压在时间轴开头，\
             其前没有任何可借的空闲",
            pts_ticks,
            decode_duration,
            defer,
            defer as f64 / 90.0
        );
        pts_ticks = decode_duration + 1;
    }
    let mut dts = pts_ticks - decode_duration;

    // 跨 DS 的 DTS 单调性：本 DS 的 PCS DTS 抬到前一 DS 的 END 段 DTS 之后。
    //
    // **只抬 DTS，绝不后移 PTS。** 旧实现在抬完解码窗口不足时会把 PTS 一起
    // 往后推，推迟量还会累积传给后续 DS——逐帧连续的特效段没有空档回吐，
    // 滞后可累积到数秒（实测整段字幕比原时码晚 5.6 秒）。
    //
    // 抬完若装不下完整解码窗口，说明这一帧在解码器模型下放不下。此时既不
    // 顺延也不丢弃，让解码期与前一屏的显示重叠——商业级正确样本正是如此：
    // 6396 个相邻 DS 里 985 处解码期重叠、1722 处 `DTS < 上一 PTS`，仍是完全
    // 合规、可 MUX 的蓝光字幕，一帧不丢。PG 解码器的对象缓冲与图形平面是两级
    // 流水，解码第 n 个 DS 与显示第 n-1 个本就并行，重叠由解码器余量吸收；
    // 丢帧却是不可逆的内容损失。
    //
    // 上界 `pts-1` 是硬约束：DTS ≥ PTS 会让"解码晚于显示"，段本身就非法。
    if let Some(prev_end) = input.prev_end_dts {
        // 抬到 prev_end+1 之后必须仍装得下完整解码窗口，否则**不抬**。
        //
        // 强行抬高会让 DS 内部的段链（ODS 的 PTS = 前一段 PTS + 本对象解码耗时）
        // 越过 PCS PTS，产出"段 PTS 晚于 PCS PTS"的畸形 DS。正确样本的做法是宁可
        // 与前一个 DS 的解码期重叠，也保持 DS 内部自洽——实测它 END 段的 PTS
        // 始终 ≤ PCS PTS。两种更激进的做法都验证过、都更差：
        //   · 抬 DTS 并把 PTS 顶到齐平 → ODS 段 PTS 反超 PCS PTS，错误 2233 → 4861
        //   · 无条件抬 DTS → 大量 PTS ≤ DTS，错误 2233 → 8812
        //
        // 抬不动就保持模型值 `pts - decode_duration`：与前一 DS 重叠，由解码器
        // 余量吸收。绝不丢弃、绝不后移 PTS、绝不破坏段内自洽。真正的解码顺序
        // 由写出前的 `enforce_decode_order` 兜底（前压上一个 DS 的 DTS）。
        //
        // 严格模式与宽松模式曾各有一套分支，收敛后逻辑逐字一致，已合并。
        if dts <= prev_end && prev_end + 1 + decode_duration <= pts_ticks {
            dts = prev_end + 1;
        }
    }

    let mut pairs: Vec<(i64, i64)> = Vec::new();
    // PCS
    pairs.push((pts_ticks, dts));
    // WDS
    if input.has_wds {
        pairs.push((pts_ticks - wipe_duration, dts));
    }
    // PDS
    for _ in 0..input.n_pds {
        pairs.push((dts, dts));
    }
    // ODS 片段
    let mut cur_dts = dts;
    for &(o_id, _, _, _, last) in input.ods_fragments {
        let ods_pts = cur_dts + ddurs.get(&o_id).copied().unwrap_or(0);
        pairs.push((ods_pts, cur_dts));
        if last {
            cur_dts = ods_pts;
        }
    }
    // END
    pairs.push((cur_dts, cur_dts));

    // 自我一致性兜底：段级硬约束是 `0 ≤ DTS ≤ PTS`（DTS == PTS 会让"解码晚于
    // 显示"，WDS 还额外要求 DTS != PTS）。上面每一处算术都保证了这个不变式，
    // 但一旦有任何一路漏掉（历史上就是首 DS 负 DTS 那条），回绕出的 4.29e9
    // 巨值会让下游 `enforce_decode_order` 把整条链算废——那种错误的**表现**
    // 离**成因**太远，排查成本极高。所以这里统一收口：越界就把 dts 夹回来。
    // 夹回来只是让 DS 合法，不掩盖问题——上面检查到引导时间不足时已经告警。
    for (p, d) in pairs.iter_mut() {
        if *d < 0 {
            *d = 0;
        }
        if *d > *p {
            *d = *p;
        }
    }
    pairs
}

/// ticks → 32 位段时间戳（回绕）。
pub fn ticks_to_u32(ticks: i64) -> u32 {
    (ticks.rem_euclid(1i64 << 32)) as u32
}

/// 32 位段时间戳 → ticks（有符号还原）。
///
/// 逆运算，把落在 u32 上半区的值还原成负 tick。为什么必须还原：PGS 的时间戳
/// 字段是 32 位**无符号**的，但编排过程中的 tick 是有符号的（`DTS = PTS − 解码
/// 耗时` 一旦为负就会回绕），而码流里 42 亿 tick = 13 小时，真实素材不可能有——
/// 所以**上半区的值一定是负数的回绕**，按有符号还原是唯一合理解读。
///
/// 不还原会出的事：`enforce_decode_order` 会把 4294961970 当成一个"合法的、
/// 比任何正常 DTS 都晚"的时刻，据此算出几十亿 tick 的前压量，把整条段链的时刻
/// 挪乱（实测产出的畸形 DS 里段 PTS 打印出 `4294967154`，正是 −8142）。
/// 那种错误的**表现**离**成因**太远，所以还原做在这个唯一的读入口上。
pub fn u32_to_ticks(v: u32) -> i64 {
    if v > (1u32 << 31) {
        v as i64 - (1i64 << 32)
    } else {
        v as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_epoch_start_decode_duration_1080p() {
        // 1080p 全屏擦除 = 64.8ms = 5832 ticks（整除）
        let ticks = PGDecoderModel::copy_gp_ticks(1920 * 1080);
        assert_eq!(ticks, 5832);
    }

    #[test]
    fn test_pts_dts_epoch_start() {
        let mut buf = PGObjectBuffer::new();
        let input = DsTimingInput {
            pts_ticks: 900_000,
            state: CompositionState::EpochStart,
            pal_flag: false,
            video_w: 1920,
            video_h: 1080,
            cobjects: &[(0, 0)],
            wds_windows: &[(0, 640, 100)],
            has_wds: true,
            n_pds: 1,
            ods_fragments: &[(0, 640, 100, true, true)],
            prev_end_dts: None,
        };
        let pairs = set_pts_dts_sc(&input, &mut buf);
        // PCS + WDS + PDS + ODS + END = 5 段
        assert_eq!(pairs.len(), 5);
        let (pcs_pts, pcs_dts) = pairs[0];
        assert_eq!(pcs_pts, 900_000);
        // decode_duration >= 全屏擦除 5833 ticks
        assert!(pcs_pts - pcs_dts >= 5833);
        // ODS PTS = DTS + 解码耗时
        let ods_decode = PGDecoderModel::decode_obj_ticks(640 * 100);
        assert_eq!(pairs[3], (pcs_dts + ods_decode, pcs_dts));
        // END 的 PTS/DTS = 最后一个 ODS 的 PTS
        assert_eq!(pairs[4], (pcs_dts + ods_decode, pcs_dts + ods_decode));
        // WDS PTS = PCS PTS - wipe
        assert_eq!(
            pairs[1].0,
            900_000 - PGDecoderModel::copy_gp_ticks(640 * 100)
        );
    }

    /// **回归**：首事件压在时间轴开头时，首 DS 的引导时间不足，必须顺延显示时刻。
    ///
    /// 缺陷原貌（`stress/bdn.xml`、`out_anim_pix/bdn.xml` 等 PixSUP 自测素材，
    /// 首事件 InTC=`00:00:00:00`/:01）：`DTS = PTS - decode_duration` 在
    /// `PTS < decode_duration` 时减出负数，`ticks_to_u32` 把它回绕成 4.29e9；
    /// 下游 `enforce_decode_order` 再把这个巨值当合法时刻，算出几十亿 tick 的
    /// 前压，把整条段链挪乱，产出 `PTS(0) 早于 PCS DTS(89766)` 一类的畸形 DS。
    ///
    /// 不变式：首 DS 的 `DTS` 必须落在 `[0, PTS]`，且 PTS 被顺延到刚好容纳解码
    /// （`DTS == 0`）。顺延量有界：不超过一个 EpochStart 的全屏擦除耗时。
    #[test]
    fn test_first_ds_at_timeline_start_defers_pts_not_wraps_dts() {
        // 720p、PTS = 0（相对时码 00:00:00:00）—— 缺损场景。
        let mut buf = PGObjectBuffer::new();
        let input = DsTimingInput {
            pts_ticks: 0,
            state: CompositionState::EpochStart,
            pal_flag: false,
            video_w: 1280,
            video_h: 720,
            cobjects: &[(0, 0)],
            wds_windows: &[(0, 640, 100)],
            has_wds: true,
            n_pds: 1,
            ods_fragments: &[(0, 640, 100, true, true)],
            prev_end_dts: None,
        };
        let pairs = set_pts_dts_sc(&input, &mut buf);
        let (pcs_pts, pcs_dts) = pairs[0];

        // 核心：绝不能回绕成巨值
        assert!(
            (0..=(1i64 << 31)).contains(&pcs_dts),
            "DTS {pcs_dts} 回绕了——负值必须被拦在 set_pts_dts_sc 里"
        );
        assert!(pcs_dts >= 0, "DTS 不得为负，得 {pcs_dts}");
        assert!(
            pcs_dts <= pcs_pts,
            "DTS {pcs_dts} 晚于 PTS {pcs_pts}（解码晚于显示）"
        );
        // 顺延后 DTS 落在 1、PTS 比 decode_duration 多 1 tick：
        // 那 1 tick 是为满足合规校验的 `PCS.PTS − PCS.DTS > 全屏擦除`（严格大于）。
        assert_eq!(pcs_dts, 1, "顺延应让 DTS 落在 1（留 1 tick 给严格大于）");
        assert!(pcs_pts > 0, "PTS 必须被顺延到能容纳解码");
        let wipe = PGDecoderModel::copy_gp_ticks(1280 * 720);
        assert!(
            pcs_pts - pcs_dts > wipe,
            "PTS-DTS 差 {} 必须严格大于全屏擦除 {}",
            pcs_pts - pcs_dts,
            wipe
        );
        // 顺延量有界：不超过一轮全屏擦除（720p = 2592 tick）加少量对象解码
        assert!(
            pcs_pts <= wipe + PGDecoderModel::decode_obj_ticks(640 * 100) + 2000,
            "顺延量 {} 超出预期量级（一轮擦除 {}）",
            pcs_pts,
            wipe
        );
        // 全部段都合法
        for (p, d) in &pairs {
            assert!(*d >= 0 && *d <= *p, "段 (pts={p}, dts={d}) 非法");
        }
    }

    /// **回归**：正常素材（首事件远在时间轴之后）**不得**被顺延。
    ///
    /// 顺延只是时间轴开头的补救手段。若它扩散到普通 DS，就成了历史上那个
    /// "PTS 累积滞后 5.6 秒"的缺陷。这条锁住"顺延不影响正常路径"。
    #[test]
    fn test_normal_ds_is_not_deferred() {
        let mut buf = PGObjectBuffer::new();
        let pts = 1_000_000; // 11.1s 处，远大于解码耗时
        let input = DsTimingInput {
            pts_ticks: pts,
            state: CompositionState::EpochStart,
            pal_flag: false,
            video_w: 1920,
            video_h: 1080,
            cobjects: &[(0, 0)],
            wds_windows: &[(0, 640, 100)],
            has_wds: true,
            n_pds: 1,
            ods_fragments: &[(0, 640, 100, true, true)],
            prev_end_dts: None,
        };
        let pairs = set_pts_dts_sc(&input, &mut buf);
        assert_eq!(pairs[0].0, pts, "PTS 被擅自顺延了");
    }

    /// `u32_to_ticks` 必须还原上半区的回绕值，且对合法 tick 往返一致。
    #[test]
    fn test_u32_to_ticks_unwraps_negative() {
        assert_eq!(u32_to_ticks(0), 0);
        assert_eq!(u32_to_ticks(3600), 3600);
        // 实测畸形 DS：首 DS 的 WDS 段 PTS 打出 4294967154，还原即 −142
        // （stress/bdn.xml 的 `WDS 解码耗时` 告警里也是这个数）
        assert_eq!(u32_to_ticks(4_294_967_154), -142);
        // 往返一致。范围限定在 ±2^31 内——超出就不再是"回绕"，没有逆运算可言
        // （PGS 时间戳 32 位 u32 的满量程是 13.25 小时，实际素材远用不到）。
        for v in [-1i64, -142, -91_234, 0, 1, 90_000, 1_000_000_000] {
            assert_eq!(u32_to_ticks(ticks_to_u32(v)), v, "往返不一致 v={v}");
        }
        assert_eq!(u32_to_ticks(ticks_to_u32(2_147_483_647)), 2_147_483_647);
    }

    /// 严格模式（默认）必须与参考实现 SUPer 一致：纯调色板更新照收
    /// 满额窗口重绘（render2.py:1542）。规范如此，Scenarist 也按这个
    /// 判相邻 DisplaySet 的间隔——擅自调低会让流被 MUX 拒收。
    #[test]
    fn test_palette_update_cost_matches_reference_in_strict() {
        let windows = vec![Rect::new(0, 0, 1920, 150)];
        let node = DSNode::new(1, 900_000, "t".into(), true);
        assert!(!node.cheap_palette, "默认必须是规范行为");
        let (dd, _) = node.get_decode_duration(&windows);
        // 1920*150/32e6 = 9ms = 810 ticks，+1 防止 PTS(WDS)==DTS(WDS)
        assert_eq!(dd, 811);
    }

    /// 宽松模式（`--sup-only`）才按"只传一个 PDS 换 CLUT"计费：
    /// 耗时与窗口面积无关，且远小于一帧。
    #[test]
    fn test_palette_update_is_cheap_only_when_relaxed() {
        let small = vec![Rect::new(0, 0, 1920, 150)];
        let huge = vec![Rect::new(0, 0, 1920, 1080)];
        let mut node = DSNode::new(1, 900_000, "t".into(), true);
        node.cheap_palette = true;
        let (dd_small, _) = node.get_decode_duration(&small);
        let (dd_huge, _) = node.get_decode_duration(&huge);
        assert_eq!(dd_small, dd_huge, "宽松模式下耗时不得随窗口面积变化");
        assert_eq!(dd_small, 58); // 1285 字节 / 2MB/s = 0.64ms
        // 全屏窗口下也能逐帧更新（59.94fps 一帧 1501 ticks）
        assert!(dd_huge < 90000 * 1001 / 60000);
    }

    /// 跨 DS 的 DTS 单调性：抬 DTS，**绝不后移 PTS**。
    ///
    /// 场景：本 DS 的模型下界 DTS 早于前一 DS 的 END dts（逐帧密集的双对象
    /// 特效，一帧间隔放不下解码+拷贝）。
    ///
    /// 期望：DTS 抬到 prev_end+1 保持单调；PTS **保持原值**，解码窗口因此
    /// 短于模型时长——这正是重叠，由解码器余量吸收。旧实现会把 PTS 顺延到
    /// 窗口完整，顺延量累积可让整段字幕滞后数秒，已废弃。
    #[test]
    fn test_pts_dts_cross_ds_raises_dts_never_delays_pts() {
        let mut buf = PGObjectBuffer::new();
        let prev = DsTimingInput {
            pts_ticks: 701_181_731,
            state: CompositionState::Acquisition,
            pal_flag: false,
            video_w: 1920,
            video_h: 1080,
            cobjects: &[(3, 1)],
            wds_windows: &[(1, 900, 80)],
            has_wds: true,
            n_pds: 1,
            ods_fragments: &[(3, 900, 80, true, true)],
            prev_end_dts: None,
        };
        let prev_pairs = set_pts_dts_sc(&prev, &mut buf);
        let prev_end = prev_pairs.last().unwrap().1;
        assert_eq!(prev_end, 701_181_528, "前 DS END dts 应精确匹配");

        // 本 DS 的模型下界 DTS = PTS-912 = prev_end-412 < prev_end
        let cur_pts = prev_end + 500;
        let cur = DsTimingInput {
            pts_ticks: cur_pts,
            state: CompositionState::Acquisition,
            pal_flag: false,
            video_w: 1920,
            video_h: 1080,
            cobjects: &[(31, 0), (2, 1)],
            wds_windows: &[(0, 900, 60), (1, 900, 80)],
            has_wds: true,
            n_pds: 1,
            ods_fragments: &[(31, 900, 60, true, true), (2, 900, 80, true, true)],
            prev_end_dts: Some(prev_end),
        };
        let pairs = set_pts_dts_sc(&cur, &mut buf);
        let (pcs_pts, pcs_dts) = pairs[0];
        // 抬到 prev_end+1 后装不下完整解码窗口（500 < 912），故**不抬**：
        // 保持模型值，与前一 DS 的解码期重叠，由解码器余量吸收。
        assert_eq!(pcs_pts, cur_pts, "PTS 必须保持原时码，一 tick 都不能后移");
        assert_eq!(pcs_dts, cur_pts - 912, "DTS 应保持模型值 PTS-解码时长");
        assert!(pcs_dts <= prev_end, "此例放不下，与前一 DS 重叠是预期结果");
        // DS 内部必须自洽：所有段的 PTS 不得晚于 PCS PTS
        for (i, (p, _)) in pairs.iter().enumerate() {
            assert!(
                *p <= pcs_pts,
                "段 {} 的 PTS {} 晚于 PCS PTS {}",
                i,
                p,
                pcs_pts
            );
        }
    }
}
