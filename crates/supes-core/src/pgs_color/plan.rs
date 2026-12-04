// SPDX-License-Identifier: GPL-3.0-or-later
//! 一次字幕 SDR ↔ HDR 转换的白点怎么定：两个前端（SUPes CLI、SubView）共用
//! 同一套规则与同一套说明文字。
//!
//! **白点**指字幕**正文白**在 HDR 里的尼特数，两个方向同一个意思，正文白与 SDR 的
//! 满幅白互相对应：
//!
//! * HDR→SDR：默认从字幕本身按屏幕面积测出正文白（[`crate::pgs_color::white`]），它就是
//!   SDR 的满幅白；也可以手动给尼特数。
//! * SDR→HDR：SDR 字幕的正文白落到给定的尼特数（默认 100）。SDR 碟的正文常常
//!   不是满幅白（实测 Y181–234）：按"满幅白 = 100 尼特"换，Y192 的正文在 HDR 里
//!   只有 58 尼特，比所有实测 HDR 碟（82–476）都暗。没有白色正文时退回满幅白。
//!
//! 方向核对：拿 SDR 字幕做 HDR→SDR，测出的"白点"上千尼特，转出来整片发黑——
//! 直接拒绝；SDR→HDR 的源若已经像 HDR，给警告（灰一点的 SDR 字幕也是有的）。

use crate::pgs_color::Matrix;
use crate::pgs_color::tone::{Direction, ToneMap};
use crate::pgs_color::transfer::{nits_to_pq, pq_to_nits, sdr_to_linear};
use crate::pgs_color::white::{RELIABLE_SHARE, WhiteProbe};

/// SDR→HDR 不指定白点时正文白的尼特数。多数 UHD 碟在 100–140；ITU BT.2408 推荐 203。
pub const DEFAULT_SDR_TO_HDR_NITS: f64 = 100.0;

/// 定好的一次转换：换算器 + 给人看的说明。
#[derive(Debug, Clone)]
pub struct Planned {
    pub map: ToneMap,
    /// 定白点的依据（正常信息）。
    pub info: Vec<String>,
    /// 值得用户注意的情况（白点可能测不准、方向可疑）。
    pub warnings: Vec<String>,
}

fn y_of(signal: f64) -> f64 {
    16.0 + 219.0 * signal
}

/// 按规则定白点、得到换算器。
///
/// * `white_nits`：用户给的正文白尼特数；`None` = 默认（SDR→HDR 100，HDR→SDR 自动测）。
/// * `probe`：源字幕的正文白统计（按屏幕面积加权）。
/// * `sdr_matrix` / `hdr_matrix`：两侧的 Y'CbCr 矩阵（只影响调色板的彩色项）。
///
/// 出错（测不出白点、方向反了）返回给人看的原因。
pub fn plan(
    direction: Direction,
    white_nits: Option<f64>,
    probe: &WhiteProbe,
    sdr_matrix: Matrix,
    hdr_matrix: Matrix,
) -> Result<Planned, String> {
    let (mut info, mut warnings) = (Vec::new(), Vec::new());
    let signal = probe.white_signal();
    let share = probe.white_share();
    let reliable = share >= RELIABLE_SHARE;
    let reference = match direction {
        Direction::SdrToHdr => {
            let n = white_nits.unwrap_or(DEFAULT_SDR_TO_HDR_NITS);
            let y_hdr = y_of(nits_to_pq(n));
            match signal.filter(|_| reliable) {
                Some(e) => {
                    if e < 0.62 {
                        warnings.push(format!(
                            "源字幕正文白只有 Y≈{:.0}（SDR 字幕通常在 180–235），它可能已经是 HDR 字幕——请确认转换方向",
                            y_of(e)
                        ));
                    }
                    let r = n / sdr_to_linear(e);
                    info.push(format!(
                        "SDR→HDR：正文白 Y≈{:.0}（占不透明中性色像素的 {:.0}%）→ {n} 尼特（HDR 调色板 Y≈{y_hdr:.0}）；SDR 满幅白相应为 {r:.0} 尼特",
                        y_of(e),
                        share * 100.0
                    ));
                    r
                }
                None => {
                    warnings.push(format!(
                        "字幕里白色正文很少（彩色字幕？），按 SDR 满幅白 = {n} 尼特换算（HDR 调色板 Y≈{y_hdr:.0}）"
                    ));
                    n
                }
            }
        }
        Direction::HdrToSdr => match white_nits {
            Some(n) => {
                info.push(format!(
                    "HDR→SDR：正文白按 {n} 尼特对到 SDR 的白（手动指定）"
                ));
                n
            }
            None => {
                let e = signal.ok_or_else(|| {
                    "源字幕里没有白色正文（彩色字幕？），测不出白点；请手动指定正文白的尼特数\
                     （命令行 --hdr-white，界面里的「白点」），商业 UHD 碟多在 100–140"
                        .to_string()
                })?;
                let n = pq_to_nits(e);
                if e > 0.80 {
                    return Err(format!(
                        "源字幕的正文白测得 {n:.0} 尼特（Y≈{:.0}），远高于 HDR 字幕的常见范围（82–476 尼特）——\
                         它多半本来就是 SDR 字幕。若确定是 HDR，请手动指定正文白的尼特数",
                        y_of(e)
                    ));
                }
                info.push(format!(
                    "HDR→SDR：正文白测得 {n:.1} 尼特（Y≈{:.0}，占不透明中性色像素的 {:.0}%），对到 SDR 的白",
                    y_of(e),
                    share * 100.0
                ));
                if !reliable {
                    warnings.push(
                        "字幕里白色正文很少（彩色字幕？），测出的白点未必是创作者的白；\
                         转出来偏暗或过亮时请手动指定正文白的尼特数"
                            .to_string(),
                    );
                }
                n
            }
        },
    };
    Ok(Planned {
        map: ToneMap::new(direction, reference, sdr_matrix).with_hdr_matrix(hdr_matrix),
        info,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(y: u8) -> WhiteProbe {
        let mut p = WhiteProbe::default();
        p.add_ycbcr(y, 128, 128, 255, 500_000);
        p.add_ycbcr(16, 128, 128, 255, 400_000);
        p
    }

    /// HDR→SDR 自动：正文白 Y132 正好回到 235。
    #[test]
    fn test_hdr_to_sdr_auto_white() {
        let p = plan(
            Direction::HdrToSdr,
            None,
            &probe(132),
            Matrix::Bt709,
            Matrix::Bt2020,
        )
        .unwrap();
        assert_eq!(p.map.map_ycbcr(132, 128, 128).0, (235, 128, 128));
        assert!(p.warnings.is_empty());
    }

    /// SDR→HDR：实测某 SDR 碟正文是 Y192，按 100 尼特换算后正文正好落在 Y127。
    #[test]
    fn test_sdr_to_hdr_puts_body_white_at_target() {
        let p = plan(
            Direction::SdrToHdr,
            None,
            &probe(192),
            Matrix::Bt709,
            Matrix::Bt2020,
        )
        .unwrap();
        assert_eq!(p.map.map_ycbcr(192, 128, 128).0, (127, 128, 128));
        // 没有白色正文：退回"满幅白 = 100 尼特"，并提醒
        let mut yellow = WhiteProbe::default();
        yellow.add_ycbcr(210, 16, 146, 255, 500_000);
        let p = plan(
            Direction::SdrToHdr,
            None,
            &yellow,
            Matrix::Bt709,
            Matrix::Bt2020,
        )
        .unwrap();
        assert_eq!(p.map.map_ycbcr(235, 128, 128).0, (127, 128, 128));
        assert_eq!(p.warnings.len(), 1);
    }

    /// 方向反了（SDR 字幕做 HDR→SDR）要拒绝；测不出白点要请用户指定。
    #[test]
    fn test_refusals() {
        let e = plan(
            Direction::HdrToSdr,
            None,
            &probe(235),
            Matrix::Bt709,
            Matrix::Bt2020,
        );
        assert!(e.unwrap_err().contains("SDR"));
        let e = plan(
            Direction::HdrToSdr,
            None,
            &WhiteProbe::default(),
            Matrix::Bt709,
            Matrix::Bt2020,
        );
        assert!(e.unwrap_err().contains("测不出白点"));
        // 手动给了白点就照办
        assert!(
            plan(
                Direction::HdrToSdr,
                Some(100.0),
                &WhiteProbe::default(),
                Matrix::Bt709,
                Matrix::Bt2020
            )
            .is_ok()
        );
    }

    /// 两侧矩阵照传：HDR 一侧可以不是 2020。
    #[test]
    fn test_matrices_are_passed_through() {
        let p = plan(
            Direction::HdrToSdr,
            Some(100.0),
            &probe(132),
            Matrix::Bt601,
            Matrix::Bt709,
        )
        .unwrap();
        assert_eq!(p.map.source_matrix(), Matrix::Bt709);
        assert_eq!(p.map.target_matrix(), Matrix::Bt601);
    }
}
