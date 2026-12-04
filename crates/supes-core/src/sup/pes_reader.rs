// SPDX-License-Identifier: GPL-3.0-or-later
//! 读 PES+MUI（Scenarist 导入格式）：与 [`crate::output::PesMuiWriter`] 互逆。
//!
//! PES 里是段本体（`type(1) + length(2) + payload`），时间戳全在 MUI 里
//! （每段一条 14 字节记录，`type(1) + block_length(4) + TSPair(9)`）。
//! 两者按顺序一一对应，这里把它们拼回带 PTS/DTS 的 PGS 段流，再交给
//! [`super::parse::parse_sup`]——SUP 与 PES 走同一条解析与校验。
//!
//! 与 SubView 的同名解析器相比多了一条：PES 与 MUI 的段数对不上时**报错**，
//! 而不是给缺时间戳的段填 0。时间戳为 0 的段会把整条时间轴搅乱，而且不会有
//! 任何提示。

use super::parse::{SupStream, parse_sup};
use anyhow::{Context, Result, bail, ensure};
use std::path::{Path, PathBuf};

/// MUI 时间戳偏移（90 kHz），与写出器一致。
const TS_OFFSET_MUIES: i64 = 54_000_000;

/// PES 对应的 MUI 路径：约定是 `x.pes.mui`。
pub fn mui_path_of(pes: &Path) -> PathBuf {
    let mut s = pes.as_os_str().to_os_string();
    s.push(".mui");
    PathBuf::from(s)
}

pub fn read_pes_mui(pes_path: &Path) -> Result<SupStream> {
    let mui_path = mui_path_of(pes_path);
    let pes = std::fs::read(pes_path).context("无法读取 PES 文件")?;
    let mui = std::fs::read(&mui_path).with_context(|| {
        format!(
            "找不到配套的 MUI 文件 {}（PES 的时间戳都在它里面）",
            mui_path.display()
        )
    })?;
    parse_sup(&to_sup_bytes(&pes, &mui)?)
}

/// PES + MUI → PGS 段流（SUP 字节）。
fn to_sup_bytes(pes: &[u8], mui: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        mui.len() >= 4 && mui[..4] == [0x00, 0x00, 0x00, 0x03],
        "MUI 文件头不对（应为 00 00 00 03，Graphics 类型）"
    );
    let stamps: Vec<(u32, u32)> = mui[4..]
        .as_chunks::<14>()
        .0
        .iter()
        .take_while(|r| r[0] != 0xFF) // 0xFF 开头的是尾记录
        .map(|r| {
            let (dts, pts) = decode_ts_pair(&r[5..14]);
            (pts as u32, dts as u32) // 截回 32 位：PGS 段头就是 32 位
        })
        .collect();

    let mut out = Vec::with_capacity(pes.len() + stamps.len() * 10);
    let (mut pos, mut k) = (0usize, 0usize);
    while pos < pes.len() {
        ensure!(
            pos + 3 <= pes.len(),
            "PES 末尾有 {} 字节不足一个段头",
            pes.len() - pos
        );
        let len = u16::from_be_bytes([pes[pos + 1], pes[pos + 2]]) as usize;
        let end = pos + 3 + len;
        ensure!(
            end <= pes.len(),
            "PES 偏移 {pos:#X} 处的段长度越界（{len} 字节）"
        );
        let Some(&(pts, dts)) = stamps.get(k) else {
            bail!(
                "PES 的段比 MUI 的时间戳记录多（MUI 只有 {} 条）",
                stamps.len()
            );
        };
        out.extend_from_slice(b"PG");
        out.extend_from_slice(&pts.to_be_bytes());
        out.extend_from_slice(&dts.to_be_bytes());
        out.extend_from_slice(&pes[pos..end]); // type + length + payload
        pos = end;
        k += 1;
    }
    ensure!(
        k == stamps.len(),
        "MUI 的时间戳记录（{} 条）比 PES 的段（{k} 个）多，两个文件不配套",
        stamps.len()
    );
    Ok(out)
}

/// 9 字节 TSPair → (dts, pts)，已去掉 54e6 偏移。
fn decode_ts_pair(ts: &[u8]) -> (i64, i64) {
    let dts_high = u32::from_be_bytes([ts[0], ts[1], ts[2], ts[3]]) as u64;
    let dts = (dts_high << 1) | (ts[4] >> 7) as u64;
    let mut b = [0u8; 8];
    b[3..8].copy_from_slice(&ts[4..9]);
    b[3] &= 0x7F; // 清掉 DTS 的最低位
    let pts = u64::from_be_bytes(b) >> 6;
    (dts as i64 - TS_OFFSET_MUIES, pts as i64 - TS_OFFSET_MUIES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::PesMuiWriter;
    use crate::pgs::Epoch;
    use crate::pgs::segment::{
        CompositionObject, CompositionState, DisplaySet, Segment, WindowDefinition,
    };

    fn ds(state: CompositionState, pts: u32) -> DisplaySet {
        let co = CompositionObject::new(0, 0, 10, 20, false);
        DisplaySet::new(vec![
            Segment::pcs(1920, 1080, 0x10, 0, state, false, 0, &[co], pts, pts - 3000),
            Segment::wds(
                &[WindowDefinition::new(0, 10, 20, 100, 50)],
                pts,
                pts - 3000,
            ),
            Segment::end(pts - 100, pts - 100),
        ])
    }

    /// 写出器写的 PES+MUI 读回来，与原来的段流逐字节相同（时间戳一个不差）。
    #[test]
    fn test_reads_back_what_the_writer_wrote() {
        let dir = std::env::temp_dir().join("supes_pes_reader 测试");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = vec![
            Epoch::new(vec![
                ds(CompositionState::EpochStart, 90_000),
                ds(CompositionState::Normal, 93_754),
            ]),
            Epoch::new(vec![ds(CompositionState::EpochStart, 5_000_000)]),
        ];
        let pes = dir.join("片名.pes");
        PesMuiWriter::write(&pes, &mui_path_of(&pes), &src).unwrap();
        let back = read_pes_mui(&pes).unwrap();
        let bytes = |e: &[Epoch]| e.iter().flat_map(|x| x.to_bytes()).collect::<Vec<u8>>();
        assert_eq!(bytes(&back.epochs), bytes(&src));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PES 与 MUI 不配套要报错，不能给缺的时间戳填 0。
    #[test]
    fn test_mismatched_pair_is_an_error() {
        let mut mui = vec![0, 0, 0, 3];
        mui.extend_from_slice(&[0x16, 0, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        mui.extend_from_slice(&[0xFF; 1]);
        mui.extend_from_slice(&[0; 13]);
        let pes = [0x16u8, 0, 0, 0x80, 0, 0]; // 两个空段
        assert!(to_sup_bytes(&pes, &mui).is_err());
    }
}
