// SPDX-License-Identifier: GPL-3.0-or-later
//! PES+MUI 文件写出器。
//!
//! 此格式用于导入 Scenarist UHD、Scenarist BD、KITe UHD Authoring Suite 等
//! 商业蓝光制作软件。
//!
//! ## 文件结构
//!
//! ### MUI 文件（元数据索引）
//! ```text
//! [头 4 字节]      : 0x00 0x00 0x00 0x03 (Graphics 类型)
//! [段记录 × N]     : 每条 14 字节 = type(1) + block_length(4) + TSPair(9)
//! [尾 14 字节]     : 0xFF + 0x00 × 13
//! ```
//!
//! ### PES 文件（实际段数据）
//! ```text
//! [段数据 × N]     : 每条 = type(1) + length(2) + payload
//! ```
//! 即 PGS 段去掉前 10 字节（"PG" + PTS + DTS）后的内容。
//!
//! ## TSPair 编码（9 字节）
//! - DTS：33 位，加 54e6 偏移（TSOffset.MUIES）
//!   - bytes 0-3: DTS >> 1（高 32 位）
//!   - byte 4 bit 7: DTS & 1（最低位）
//! - PTS：33 位，加 54e6 偏移
//!   - byte 4 bits 6-0 + bytes 5-8: PTS << 6（39 位编码，高 7 位在 byte 4）
//!
//! ## 时间戳上下文（TSContext）
//! PGS 段的 PTS/DTS 是 32 位 u32，会在约 13 小时后回绕。MUI 需要连续的
//! 33 位时间戳。TSContext 跟踪回绕并扩展位数，同时处理首个 DTS 为负的情况
//! （当 PTS < decode_duration 时，DTS 会回绕为接近 u32::MAX 的大数）。

use super::atomic::AtomicFile;
use crate::pgs::Epoch;
use anyhow::{Context, Result};
use std::io::Write;
use std::path::Path;

/// MUI 类型：Graphics（PGS 字幕）。
const MUI_TYPE_GRAPHICS: u8 = 0x03;

/// MUI 时间戳偏移（90kHz tick）。54e6 tick = 600 秒，确保负 DTS 偏移后为正。
const TS_OFFSET_MUIES: i64 = 54_000_000;

/// MPEG-TS 系统时钟频率（90 kHz）。
const MPEGTS_FREQ: i64 = 90_000;

/// 32 位掩码（RAWES 格式 PTS/DTS 位宽）。
const TS_MASK_RAWES: i64 = (1i64 << 32) - 1;

/// 33 位掩码（MUI 格式 PTS/DTS 位宽）。
const TS_MASK_MPEGTS: i64 = (1i64 << 33) - 1;

/// PES+MUI 写出器。
pub struct PesMuiWriter;

impl PesMuiWriter {
    /// 将 Epoch 列表写为 PES + MUI 两个文件。
    ///
    /// `pes_path` 为 PES 文件路径，`mui_path` 为 MUI 文件路径。
    /// 两个文件同时写入，段按顺序处理。
    pub fn write(pes_path: &Path, mui_path: &Path, epochs: &[Epoch]) -> Result<()> {
        if epochs.is_empty() {
            anyhow::bail!("没有可写出的 Epoch");
        }

        let mut pes_w = AtomicFile::create(pes_path)?;
        let mut mui_w = AtomicFile::create(mui_path)?;

        // 计算首个 DTS（秒，可能为负），用于初始化 TSContext
        let first_dts_secs = compute_first_dts_secs(epochs);
        let mut ctx = TsContext::new(first_dts_secs);

        // 写 MUI 头
        mui_w
            .write_all(&[0x00, 0x00, 0x00, MUI_TYPE_GRAPHICS])
            .context("写入 MUI 头失败")?;

        // 逐段写出
        let mut total_segments = 0usize;
        let mut total_pes_bytes = 0usize;
        for epoch in epochs {
            for ds in &epoch.display_sets {
                for seg in &ds.segments {
                    let bytes = seg.to_bytes();
                    write_segment(&mut pes_w, &mut mui_w, &bytes, &mut ctx)?;
                    total_segments += 1;
                    total_pes_bytes += bytes.len() - 10;
                }
            }
        }

        // 写 MUI 尾
        mui_w
            .write_all(&[
                0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ])
            .context("写入 MUI 尾失败")?;

        // 两个都写完才提交：PES 与 MUI 必须成对，不能一个新一个旧
        pes_w.commit()?;
        mui_w.commit()?;

        log::info!(
            "PES+MUI 写出完成：{} 个段，PES {} 字节（{} KB）",
            total_segments,
            total_pes_bytes,
            total_pes_bytes / 1024
        );
        Ok(())
    }
}

/// 计算首个段的 DTS（秒，可能为负）。
///
/// 首个段的 PTS/DTS 都是 u32。若 DTS > PTS，说明 DTS 回绕了（原值为负）。
/// 此函数还原真实 DTS（可能为负）。
fn compute_first_dts_secs(epochs: &[Epoch]) -> f64 {
    let first_seg = epochs
        .first()
        .and_then(|e| e.display_sets.first())
        .and_then(|ds| ds.segments.first());

    match first_seg {
        Some(seg) => {
            let pts = seg.pts_ticks as i64;
            let dts = seg.dts_ticks as i64;
            // decode_duration = (pts - dts) mod 2^32
            let decode_duration = (pts - dts) & TS_MASK_RAWES;
            // 真实 DTS = PTS - decode_duration（可能为负）
            let real_dts = pts - decode_duration;
            real_dts as f64 / MPEGTS_FREQ as f64
        }
        None => -1.0,
    }
}

/// 写出单个段到 PES 和 MUI。
fn write_segment<W1: Write, W2: Write>(
    pes_w: &mut W1,
    mui_w: &mut W2,
    seg_bytes: &[u8],
    ctx: &mut TsContext,
) -> Result<()> {
    // PGS 段布局：PG(2) + PTS(4) + DTS(4) + type(1) + length(2) + payload
    // PES：写入 type(1) + length(2) + payload（即 seg_bytes[10..]）
    pes_w
        .write_all(&seg_bytes[10..])
        .context("写入 PES 段失败")?;

    // MUI：type(1) + block_length(4) + TSPair(9)
    // type
    mui_w
        .write_all(&seg_bytes[10..11])
        .context("写入 MUI type 失败")?;
    // block_length = payload_len + 3（type + length + payload）
    let payload_len = u16::from_be_bytes([seg_bytes[11], seg_bytes[12]]) as u32;
    let block_length = payload_len + 3;
    mui_w
        .write_all(&block_length.to_be_bytes())
        .context("写入 MUI length 失败")?;

    // TSPair：从 seg_bytes[2..10] 读取 PTS(4) + DTS(4)，扩展为 33 位
    let pts_u32 = u32::from_be_bytes([seg_bytes[2], seg_bytes[3], seg_bytes[4], seg_bytes[5]]);
    let dts_u32 = u32::from_be_bytes([seg_bytes[6], seg_bytes[7], seg_bytes[8], seg_bytes[9]]);
    let (dts_full, pts_full) = ctx.get_full_range(pts_u32, dts_u32);
    let ts_pair = encode_ts_pair(dts_full, pts_full);
    mui_w.write_all(&ts_pair).context("写入 MUI TSPair 失败")?;

    Ok(())
}

/// 时间戳上下文：将 32 位 PTS/DTS 扩展为连续的 33 位值。
///
/// 跟踪两类情况：
/// 1. 首段 DTS 为负（PTS < decode_duration 时 DTS 回绕到 u32::MAX 附近）
/// 2. 长视频回绕（PTS 超过 2^32 tick ≈ 13 小时后回绕）
struct TsContext {
    /// 高位进位（33 位的高 1 位）。
    carry: i64,
    /// 时钟偏移（用于比较，恒为 90kHz）。
    offset: i64,
    /// 前一段的 DTS（连续 33 位值），用于检测回绕。
    prev_dts: i64,
    /// 首段 DTS 是否可能为负。
    negative_possible: bool,
}

impl TsContext {
    /// 根据首段 DTS（秒，可能为负）初始化上下文。
    fn new(first_dts_secs: f64) -> Self {
        // carry = floor(max(first_dts, 0) * 90000 / 2^32)
        // 对于典型字幕（DTS 在 ±1 秒内），carry = 0
        let first_dts_ticks = (first_dts_secs.max(0.0) * MPEGTS_FREQ as f64).round() as i64;
        let carry = first_dts_ticks / (TS_MASK_RAWES + 1);
        Self {
            carry,
            offset: MPEGTS_FREQ,
            prev_dts: -MPEGTS_FREQ, // 初始化为 -1 秒，确保首段不会误判为回绕
            negative_possible: first_dts_secs < 0.0,
        }
    }

    /// 将 32 位 (pts, dts) 扩展为 33 位连续值 (dts_full, pts_full)。
    fn get_full_range(&mut self, pts_u32: u32, dts_u32: u32) -> (i64, i64) {
        let pts = pts_u32 as i64;
        let dts = dts_u32 as i64;

        // 检测 32 位回绕：只有当 DTS 从接近 2^32 跳回接近 0 时才是真回绕。
        //
        // 原实现写作 `prev_dts + offset > dts + offset`——两侧偏移相消，
        // 等价于 `prev_dts > dts`，于是**任何一 tick 的 DTS 倒退**都会给后续
        // 全部 MUI 时间戳注入 2^32 tick（约 13.25 小时），正是 Scenarist
        // 导入失败的典型症状。真回绕的倒退幅度必然接近 2^32，用半程
        // （2^31）作阈值即可区分回绕与异常倒退。
        let backward = self.prev_dts - dts;
        if backward > (TS_MASK_RAWES + 1) / 2 {
            self.carry += 1;
        } else if backward > 0 {
            // 非回绕的倒退：不进位（进位会造成 13 小时级跳变）。
            //
            // 段级 DTS 小幅倒退是 PG 解码器模型的正常产物，不是编排错误：
            // 相邻 DS 的解码窗口长度不同，后一个 DS 的段链就可能落到前一个的
            // 末段之前。商业级正确样本 001HDR 在 6396 个相邻 DS 里有 985 处
            // （最大 4598 tick），仍可正常 MUX。PCS 级的 DTS 单调性由
            // `enforce_pcs_dts_monotonic` 保证，那才是要守的不变量。
            //
            // 因此降为 debug：只要不当成回绕处理，MUI 的 33 位扩展就是对的。
            log::debug!(
                "MUI 段级 DTS 倒退 {} tick（{} → {}），按非回绕处理（解码窗口跳变，正常）",
                backward,
                self.prev_dts,
                dts
            );
        }

        let mut pts = pts;
        let mut dts = dts;

        if self.negative_possible && dts > TS_MASK_RAWES - self.offset {
            // DTS 回绕（原值为负），还原为负数
            dts = -(-dts & TS_MASK_RAWES);
            if pts > TS_MASK_RAWES - self.offset {
                // PTS 同样回绕
                pts = -(-pts & TS_MASK_RAWES);
            }
        } else if pts > dts {
            // PTS > DTS 且未触发负值分支，说明首段 DTS 已为正，关闭负值检测
            self.negative_possible = false;
        }

        self.prev_dts = dts;

        // PTS < DTS（且非负值情况）时，PTS 在下一个 2^32 周期
        if !self.negative_possible && pts < dts {
            pts += TS_MASK_RAWES + 1;
        }

        let full_dts = self.carry * (TS_MASK_RAWES + 1) + dts;
        let full_pts = pts + self.carry * (TS_MASK_RAWES + 1);
        (full_dts, full_pts)
    }
}

/// 将 33 位 (dts, pts) 编码为 9 字节 MUI TSPair。
///
/// 编码规则（参考 ScenariStream TSPair.to_mui）：
/// 1. 加 54e6 偏移，掩码到 33 位
/// 2. bytes 0-3: DTS >> 1（高 32 位）
/// 3. byte 4 bit 7: DTS & 1（最低位）
/// 4. byte 4 bits 6-0 + bytes 5-8: PTS << 6（39 位编码）
fn encode_ts_pair(dts: i64, pts: i64) -> [u8; 9] {
    // 加偏移并掩码到 33 位
    let dts_mui = ((dts + TS_OFFSET_MUIES) & TS_MASK_MPEGTS) as u64;
    let pts_mui = ((pts + TS_OFFSET_MUIES) & TS_MASK_MPEGTS) as u64;

    let mut payload = [0u8; 9];

    // DTS 高 32 位 → bytes 0-3
    let dts_high = (dts_mui >> 1) as u32;
    payload[0..4].copy_from_slice(&dts_high.to_be_bytes());

    // PTS 39 位编码：PTS << 6（保留 6 位空位便于拆分）
    let pts_39 = (pts_mui << 6) & ((1u64 << 39) - 1);
    let pts_bytes = pts_39.to_be_bytes(); // 8 字节大端
    // 取低 5 字节（39 位 = 5 字节减 1 位，最高位为 0）
    payload[4..9].copy_from_slice(&pts_bytes[3..8]);

    // DTS 最低位写入 byte 4 的 bit 7
    payload[4] |= ((dts_mui & 0x1) as u8) << 7;

    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgs::segment::{Segment, SegmentType};

    #[test]
    fn test_ts_context_basic() {
        // 首段 DTS = 0（非负），PTS = 90（1ms）
        let mut ctx = TsContext::new(0.0);
        let (dts, pts) = ctx.get_full_range(90, 0);
        assert_eq!(dts, 0);
        assert_eq!(pts, 90);
    }

    #[test]
    fn test_ts_context_negative_first_dts() {
        // 首段 DTS = -1000 ticks（PTS=0, decode_duration=1000）
        // 编码后 dts = u32::MAX - 999 = 4294966295
        let mut ctx = TsContext::new(-1000.0 / MPEGTS_FREQ as f64);
        let pts_u32 = 0u32;
        let dts_u32 = (0u64).wrapping_sub(1000) as u32; // 4294966295
        let (dts, pts) = ctx.get_full_range(pts_u32, dts_u32);
        // 应还原为 DTS = -1000, PTS = 0
        assert_eq!(dts, -1000);
        assert_eq!(pts, 0);
    }

    #[test]
    fn test_ts_context_wrap_around() {
        // 模拟长视频回绕：首段 DTS 在 2^32 - 100 附近，下一段 DTS 在 100 附近
        let mut ctx = TsContext::new((TS_MASK_RAWES as f64) / MPEGTS_FREQ as f64);
        // 首段
        let _ = ctx.get_full_range(TS_MASK_RAWES as u32, (TS_MASK_RAWES - 50) as u32);
        // 次段：DTS 从 4294967245 跳到 50，应触发 carry+1
        let (dts2, _pts2) = ctx.get_full_range(100u32, 50u32);
        // 50 + 1 * 2^32
        assert_eq!(dts2, 50 + (TS_MASK_RAWES + 1));
    }

    #[test]
    fn test_ts_context_multi_event_no_false_wrap() {
        // 模拟两个连续事件的 DisplaySet：
        // 事件1: PCS(DTS=1454354, PTS=1460209), END(DTS=1454354, PTS=1460209)
        // 事件2: PCS(DTS=1458107, PTS=1463963)
        // 若 END 的 DTS 错误设为 PTS(1460209)，会导致 prev_dts=1460209 > 1458107，
        // 触发 carry+1，产生 47738 秒的无效时间戳。
        // 修复后 END 的 DTS = PCS 的 DTS(1454354)，不会误触发 carry。
        let first_dts_secs = 1454354.0 / MPEGTS_FREQ as f64;
        let mut ctx = TsContext::new(first_dts_secs);

        // 事件1: PCS
        let (dts1, pts1) = ctx.get_full_range(1460209, 1454354);
        assert_eq!(dts1, 1454354);
        assert_eq!(pts1, 1460209);
        // 事件1: END（DTS = PCS DTS = 1454354，正确行为）
        let (dts_end, _pts_end) = ctx.get_full_range(1460209, 1454354);
        assert_eq!(dts_end, 1454354);

        // 事件2: PCS（DTS=1458107 > 事件1 END 的 DTS=1454354，不应触发 carry）
        let (dts2, pts2) = ctx.get_full_range(1463963, 1458107);
        assert_eq!(dts2, 1458107); // 不应有 carry
        assert_eq!(pts2, 1463963);
    }

    #[test]
    fn test_encode_ts_pair_basic() {
        // DTS = 0, PTS = 0 → 加 54e6 偏移后均为 54e6
        let payload = encode_ts_pair(0, 0);
        let dts_mui = 54_000_000u64;
        let pts_mui = 54_000_000u64;

        // 验证 DTS 高 32 位
        let dts_high = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
        assert_eq!(dts_high as u64, dts_mui >> 1);

        // 验证 DTS 最低位
        assert_eq!((payload[4] >> 7) & 1, (dts_mui & 1) as u8);

        // 验证 PTS（39 位）
        // payload[4] 的高 7 位是 PTS 的 bit 38-32，bit 7 是 DTS LSB
        // payload[5..9] 是 PTS 的 bit 31-0
        let mut pts_39_bytes = [0u8; 8];
        pts_39_bytes[3..8].copy_from_slice(&payload[4..9]);
        pts_39_bytes[3] &= 0x7F; // 清除 DTS LSB（位于 payload[4] = pts_39_bytes[3] 的 bit 7）
        let pts_39 = u64::from_be_bytes(pts_39_bytes);
        assert_eq!(pts_39, pts_mui << 6);
    }

    #[test]
    fn test_encode_ts_pair_roundtrip() {
        // 测试多个值的编码
        for dts in [0i64, 1000, 90000, 54_000_000, 1_000_000] {
            for pts in [dts, dts + 100, dts + 90000] {
                let payload = encode_ts_pair(dts, pts);
                // 解码验证
                let dts_mui = ((dts + TS_OFFSET_MUIES) & TS_MASK_MPEGTS) as u64;
                let pts_mui = ((pts + TS_OFFSET_MUIES) & TS_MASK_MPEGTS) as u64;

                // 解码 DTS
                let dts_high =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as u64;
                let dts_lsb = ((payload[4] >> 7) & 1) as u64;
                let dts_decoded = (dts_high << 1) | dts_lsb;
                assert_eq!(dts_decoded, dts_mui, "DTS mismatch for dts={}", dts);

                // 解码 PTS
                let mut pts_bytes = [0u8; 8];
                pts_bytes[3..8].copy_from_slice(&payload[4..9]);
                pts_bytes[3] &= 0x7F; // 清除 DTS LSB（位于 pts_bytes[3] 的 bit 7）
                let pts_39 = u64::from_be_bytes(pts_bytes);
                let pts_decoded = pts_39 >> 6;
                assert_eq!(pts_decoded, pts_mui, "PTS mismatch for pts={}", pts);
            }
        }
    }

    // ---------- 整文件字节级回归 ----------

    /// MUI 的 TSPair 解码（`encode_ts_pair` 的逆）。
    fn decode_ts_pair(b: &[u8]) -> (u64, u64) {
        assert_eq!(b.len(), 9);
        let dts_high = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
        let dts_lsb = ((b[4] >> 7) & 1) as u64;
        let dts = (dts_high << 1) | dts_lsb;
        let mut pts_bytes = [0u8; 8];
        pts_bytes[3..8].copy_from_slice(&b[4..9]);
        pts_bytes[3] &= 0x7F;
        let pts = u64::from_be_bytes(pts_bytes) >> 6;
        (dts, pts)
    }

    fn seg(seg_type: SegmentType, pts: u32, dts: u32, payload: &[u8]) -> Segment {
        Segment {
            pts_ticks: pts,
            dts_ticks: dts,
            segment_type: seg_type,
            payload: payload.to_vec(),
        }
    }

    /// 整份 MUI 的字节布局：4 字节头 + N×14 字节记录 + 14 字节尾。
    ///
    /// 格式是 **Scenarist UHD 导入时的判据**，一个字都不能错，所以这里逐字节
    /// 钉死而不是只验"能读出时间戳"：
    ///
    /// ```text
    /// 00 00 00 03                    头：3 = Graphic（4 = TextST）
    /// 每个段 14 字节：
    ///   [0]    段类型 0x14/0x15/0x16/0x17/0x80
    ///   [1..5] block_length（BE u32）= 负载长度 + 3（类型 1 + 长度 2）
    ///   [5..14] TSPair 9 字节（DTS 33 位 + PTS 33 位，含 54e6 tick 偏移）
    /// FF + 00×13                     尾
    /// ```
    ///
    /// 少一个字节、多一个字节、偏移量写错，Scenarist 都会在导入时判定文件损坏，
    /// 而 PC 上的 SUP 播放器根本不看 MUI——这类错误只有商业软件会告诉你。
    #[test]
    fn test_mui_file_byte_layout_is_exact() {
        use crate::pgs::segment::{DisplaySet, Epoch, SegmentType};

        let pcs_payload = [0u8; 11];
        let epoch = Epoch::new(vec![DisplaySet::new(vec![
            // PCS：PTS=90000（1 秒），DTS=80000（解码耗时 10000 tick）
            seg(SegmentType::Pcs, 90_000, 80_000, &pcs_payload),
            // END：空负载
            seg(SegmentType::End, 90_000, 80_000, &[]),
        ])]);

        let dir = std::env::temp_dir().join(format!("supes_mui_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pes_path = dir.join("t.pes");
        let mui_path = dir.join("t.pes.mui");
        PesMuiWriter::write(&pes_path, &mui_path, &[epoch]).unwrap();
        let mui = std::fs::read(&mui_path).unwrap();
        let pes = std::fs::read(&pes_path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // 1) 头
        assert_eq!(
            &mui[..4],
            &[0x00, 0x00, 0x00, 0x03],
            "MUI 头必须是 00 00 00 03"
        );

        // 2) 总长：4 + 2×14 + 14
        assert_eq!(mui.len(), 4 + 2 * 14 + 14);

        // 3) 记录 1：PCS
        let r0 = &mui[4..18];
        assert_eq!(r0[0], 0x16, "段类型 PCS");
        assert_eq!(
            u32::from_be_bytes([r0[1], r0[2], r0[3], r0[4]]) as usize,
            pcs_payload.len() + 3,
            "block_length = 负载长度 + 3"
        );
        let (dts0, pts0) = decode_ts_pair(&r0[5..14]);
        assert_eq!(
            dts0,
            80_000 + TS_OFFSET_MUIES as u64,
            "54e6 tick 偏移没加上"
        );
        assert_eq!(pts0, 90_000 + TS_OFFSET_MUIES as u64);

        // 4) 记录 2：END，空负载 → block_length = 3
        let r1 = &mui[18..32];
        assert_eq!(r1[0], 0x80, "段类型 END");
        assert_eq!(u32::from_be_bytes([r1[1], r1[2], r1[3], r1[4]]), 3);

        // 5) 尾：FF + 13 个 00
        assert_eq!(mui[32], 0xFF, "MUI 尾必须以 FF 开头");
        assert!(
            mui[33..].iter().all(|&b| b == 0),
            "MUI 尾 FF 之后必须全是 00"
        );

        // 6) 同一批段写进 PES 的是 **去掉 10 字节 PG+时间戳头** 的原始段：
        //    type(1) + length(2 BE) + payload，没有 PES packet header，
        //    也没有 "PG" 魔法——那是 MUX 阶段由复用器加的。
        assert_eq!(pes.len(), (pcs_payload.len() + 3) + (0 + 3));
        assert_eq!(pes[0], 0x16);
        assert_eq!(&pes[1..3], &[0x00, pcs_payload.len() as u8]);
        assert_eq!(
            &pes[3 + pcs_payload.len()..],
            &[0x80, 0x00, 0x00],
            "PES 里的第二段应是 END"
        );
    }
}
