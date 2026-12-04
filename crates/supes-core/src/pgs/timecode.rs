// SPDX-License-Identifier: GPL-3.0-or-later
//! 时码（Timecode）与 PTS/DTS 转换。
//!
//! 蓝光 PGS 使用 90kHz 的 MPEG-TS 时钟（`MPEGTS_FREQ = 90000`）。
//! BDNXML 中的时码格式为 `HH:MM:SS:FF`（最后一项为帧号）。
//!
//! ## NTSC 分数帧率的精确处理
//!
//! 对于 NTSC 分数帧率（23.976 / 29.97 / 59.94），真实帧率是
//! `24000/1001`、`30000/1001`、`60000/1001`。
//!
//! 本模块使用**纯整数运算**计算 PTS，避免浮点累积误差：
//! ```text
//! pts_ticks = frames * MPEGTS_FREQ * denominator / numerator
//! ```
//! 例如 23.976 fps 第 1 帧：`1 * 90000 * 1001 / 24000 = 3753.75`。
//!
//! 除不尽时**向上取整**，不能四舍五入：下游（Scenarist MUX、播放器）按
//! `floor(PTS / 帧长)` 反算帧号，PTS 落到精确帧边界下方就会被归进前一帧，
//! 同一帧出现两个 DisplaySet 而被整个丢弃。详见 `to_pts_ticks`。
//!
//! ## DropFrame 时码
//!
//! NTSC 29.97/59.94 的 DropFrame（DF）时码按 SMPTE 12M-1 标准：
//! 每分钟丢弃 2 帧（除第 10 的倍数分钟），以保持时码与真实时间同步。
//! 解析时先将 DF 时码转为真实帧号，再按 NDF 计算 PTS。

use anyhow::{Result, bail};
use std::fmt;

/// MPEG-TS 系统时钟频率（90 kHz），PTS/DTS 的基本单位。
pub const MPEGTS_FREQ: u64 = 90_000;

/// 蓝光支持的视频帧率。
///
/// 使用 `numerator / denominator` 精确分数表示真实帧率，
/// 避免 `f64` 浮点运算的累积误差。
///
/// - 整数帧率（24/25/30/50/60）：`denominator = 1`
/// - NTSC 帧率（23.976/29.97/59.94）：`denominator = 1001`
#[derive(Debug, Clone, Copy)]
pub struct Fps {
    /// 名义帧率（用于显示，如 23.976）。仅用于显示，不参与相等比较。
    pub nominal: f64,
    /// 真实帧率分子（如 24000）。
    pub numerator: u64,
    /// 真实帧率分母（如 1001）。
    pub denominator: u64,
    /// 是否为 NTSC 分数帧率。
    pub is_ntsc: bool,
    /// PCS 段中的 FPS 编码字节。
    pub pcs_byte: u8,
}

impl PartialEq for Fps {
    fn eq(&self, other: &Self) -> bool {
        self.numerator == other.numerator
            && self.denominator == other.denominator
            && self.is_ntsc == other.is_ntsc
            && self.pcs_byte == other.pcs_byte
    }
}

impl Eq for Fps {}

impl PartialOrd for Fps {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Fps {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.numerator
            .cmp(&other.numerator)
            .then(self.denominator.cmp(&other.denominator))
    }
}

impl Fps {
    /// 从 BDNXML 的 FrameRate 属性构造 Fps。
    ///
    /// 只接受蓝光（BDA / HDMV）规定的 7 种合法帧率——每一种在 PCS 段的
    /// frame_rate 字段都有专属编码：
    ///
    /// | 帧率 | 精确值 | PCS 字节 |
    /// |---|---|---|
    /// | 23.976 | 24000/1001 | 0x10 |
    /// | 24 | 24 | 0x20 |
    /// | 25 | 25 | 0x30 |
    /// | 29.97 | 30000/1001 | 0x40 |
    /// | 50 | 50 | 0x60 |
    /// | 59.94 | 60000/1001 | 0x70 |
    /// | 60 | 60 | 0x80 |
    ///
    /// **30 / 48 / 100 / 120 等一律拒绝**：PCS 没有对应编码。曾经把 30 映射
    /// 到 0x40（29.97 的编码）——PTS 按精确 30fps 计算、流里却声明 29.97，
    /// 播放器按 29.97 解释，每小时漂移 3.6 秒。宁可报错也不能猜。
    pub fn from_bdn(frame_rate: f64) -> Result<Self> {
        // (名义值, 分子, 分母, is_ntsc, pcs_byte)
        const CANDIDATES: [(f64, u64, u64, bool, u8); 7] = [
            (23.976, 24_000, 1001, true, 0x10),
            (24.0, 24, 1, false, 0x20),
            (25.0, 25, 1, false, 0x30),
            (29.97, 30_000, 1001, true, 0x40),
            (50.0, 50, 1, false, 0x60),
            (59.94, 60_000, 1001, true, 0x70),
            (60.0, 60, 1, false, 0x80),
        ];

        // 取**最接近**的候选而非第一个落入容差的：23.99 距 24 更近（0.01）
        // 却也落在 23.976 的容差内（0.014），按顺序匹配会选错。
        // 容差 0.02 用于容纳 23.98 / 29.970 这类书写差异，同时保证
        // 23.976 与 24（相差 0.024）不会混淆。
        let best = CANDIDATES
            .iter()
            .map(|c| ((frame_rate - c.0).abs(), c))
            .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        if let Some((diff, &(nominal, num, den, is_ntsc, pcs_byte))) = best
            && diff < 0.02
        {
            return Ok(Self {
                nominal,
                numerator: num,
                denominator: den,
                is_ntsc,
                pcs_byte,
            });
        }
        bail!(
            "BDNXML 声明的帧率 {} 不是合法的蓝光帧率。合法值：\
             23.976 / 24 / 25 / 29.97 / 50 / 59.94 / 60。\
             注意 30 不合法（PGS 无对应编码）——若源片实为 NTSC 请写 29.97。\
             用错帧率会让字幕与画面逐渐错位，故此处不做猜测。",
            frame_rate
        );
    }

    /// 从 PCS 段的 FPS 字节反查 Fps（用于 SUP 解析）。
    pub fn from_pcs_byte(byte: u8) -> Result<Self> {
        match byte {
            0x10 => Self::from_bdn(23.976),
            0x20 => Self::from_bdn(24.0),
            0x30 => Self::from_bdn(25.0),
            0x40 => Self::from_bdn(29.97),
            0x60 => Self::from_bdn(50.0),
            0x70 => Self::from_bdn(59.94),
            0x80 => Self::from_bdn(60.0),
            _ => bail!("未知的 PCS FPS 字节: 0x{:02X}", byte),
        }
    }

    /// 真实帧率（浮点，仅用于显示和日志）。
    pub fn exact(&self) -> f64 {
        self.numerator as f64 / self.denominator as f64
    }

    /// 每帧对应的 PTS tick 数（向上取整）。
    pub fn ticks_per_frame(&self) -> u64 {
        (MPEGTS_FREQ * self.denominator).div_ceil(self.numerator)
    }
}

impl fmt::Display for Fps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.nominal.fract() == 0.0 {
            write!(f, "{}", self.nominal as u64)
        } else {
            write!(f, "{:.3}", self.nominal)
        }
    }
}

/// BDNXML 时码（HH:MM:SS:FF）。
///
/// 内部以"帧数"为基本表示。对于 NTSC 分数帧率，帧号按名义帧率计数
/// （如 23.976 fps 的 BDNXML 实际以 24 fps 计数帧号），真实时间通过
/// 精确分数运算换算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    /// 总帧数（从 0 开始计数，已按 NDF 解释）。
    pub frames: u64,
    /// 帧率。
    pub fps: Fps,
}

impl PartialOrd for Timecode {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Timecode {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.frames.cmp(&other.frames)
    }
}

impl Timecode {
    /// 从 BDNXML 文本格式 `HH:MM:SS:FF` 解析（NDF 模式）。
    ///
    /// 等价于 `parse_with_df(text, fps, false)`。
    #[allow(dead_code)]
    pub fn parse(text: &str, fps: Fps) -> Result<Self> {
        Self::parse_with_df(text, fps, false)
    }

    /// DropFrame 每分钟跳过的帧号数（SMPTE 12M-1）。
    ///
    /// DF 的目的是让时码贴合挂钟：NTSC 帧率比名义值慢 1000/1001，每分钟慢
    /// 约 `名义帧率 × 60 / 1001` 帧，取整后就是要跳过的标号数——
    ///   · 30/1.001（29.97）→ 30×60/1001 ≈ 1.8 → **2**
    ///   · 60/1.001（59.94）→ 60×60/1001 ≈ 3.6 → **4**
    /// 每逢 10 的分钟不跳，用以抵消取整带来的过冲。
    ///
    /// 其余帧率（23.976 等）SMPTE **没有定义** DF 计数，返回 `None`。
    /// 早先这里对所有 NTSC 帧率一律按 2 计算，59.94 的 DF 源每小时会少算
    /// 108 帧（约 1.8 秒）。
    fn df_skips_per_minute(nominal_fps: u64) -> Option<u64> {
        match nominal_fps {
            30 => Some(2),
            60 => Some(4),
            _ => None,
        }
    }

    /// 从 BDNXML 文本格式解析，可指定 DropFrame 模式。
    pub fn parse_with_df(text: &str, fps: Fps, drop_frame: bool) -> Result<Self> {
        let parts: Vec<&str> = text.trim().split(':').collect();
        if parts.len() != 4 {
            bail!("时码格式错误，应为 HH:MM:SS:FF: {}", text);
        }
        let h: u64 = parts[0].parse()?;
        let m: u64 = parts[1].parse()?;
        let s: u64 = parts[2].parse()?;
        let f: u64 = parts[3].parse()?;

        // 名义帧率用于将 HH:MM:SS:FF 折算为帧号
        let nominal_fps = fps.nominal.round() as u64;

        if drop_frame && fps.is_ntsc {
            // DropFrame 解析（SMPTE 12M-1）。
            //
            // DF 时码**跳过帧号**：除每逢 10 的分钟外，每分钟开头的若干个标号
            // 不存在。因此同一串 HH:MM:SS:FF 在 DF 下对应的真实帧数比按名义
            // 帧率直算的结果**少** `每分钟跳过数 × (总分钟数 - 总分钟数/10)`。
            //
            // 每分钟跳过数由帧率决定，见 [`Self::df_skips_per_minute`]。
            //
            // 校验（29.97）：01:00:00:00 DF → 108000 - 108 = 107892 帧，
            //   107892 × 1001/30000 ≈ 3600.0 秒，与挂钟一致（DF 的设计目的）。
            //   若符号取反会得到 3607.2 秒，每小时偏 7.2 秒。
            let Some(skips) = Self::df_skips_per_minute(nominal_fps) else {
                // SMPTE 12M-1 只为 30/1.001 与 60/1.001 定义了 DF 计数，
                // 23.976 等没有定义。硬套 29.97 的规则会凭空少算帧数，
                // 所以按 NDF 解释并提示一次，不静默出错。
                log::warn!(
                    "{} fps 没有 SMPTE 定义的 DropFrame 计数规则，时码 {} 按 NDF 解释",
                    fps.nominal,
                    text
                );
                let total_frames = ((h * 3600 + m * 60 + s) * nominal_fps) + f;
                return Ok(Self {
                    frames: total_frames,
                    fps,
                });
            };
            let total_minutes = h * 60 + m;
            let dropped_frames = skips * (total_minutes - total_minutes / 10);
            let naive = (h * 3600 + m * 60 + s) * nominal_fps + f;
            let total_frames = naive.checked_sub(dropped_frames).ok_or_else(|| {
                anyhow::anyhow!("非法的 DropFrame 时码（丢弃帧数超过总帧数）: {}", text)
            })?;
            Ok(Self {
                frames: total_frames,
                fps,
            })
        } else {
            // NDF 解析：直接折算
            let total_frames = ((h * 3600 + m * 60 + s) * nominal_fps) + f;
            Ok(Self {
                frames: total_frames,
                fps,
            })
        }
    }

    /// 转换为 PTS tick（90kHz 整数），纯整数运算无累积误差。
    ///
    /// 公式：`frames * MPEGTS_FREQ * denominator / numerator`
    /// 使用 u128 中间运算防止溢出（最长视频约 13 小时 = 46800s，
    /// 23.976fps 约 1123200 帧，1123200 * 90000 * 1001 ≈ 1.01e14 < u128::MAX）。
    pub fn to_pts_ticks(&self) -> u64 {
        let num = self.frames as u128 * MPEGTS_FREQ as u128 * self.fps.denominator as u128;
        let den = self.fps.numerator as u128;
        // **向上取整**，不能四舍五入。
        //
        // 非整数帧率下一帧不是整数 tick（23.976fps = 3753.75 tick），四舍五入会让
        // 约四分之一的帧落到精确帧边界**下方**。下游按 `floor(PTS / 帧长)` 反算
        // 帧号时，这些就被归进前一帧，于是同一帧上出现两个 DisplaySet。
        //
        // Scenarist 的 MUX 正是这么判的，实测报错：
        //   `[Epoch#3, DisplaySet#8 StartTime=00:00:31:07] *** this DisplaySet
        //    will be discarded ***. The Time from StartTime of previous
        //    DisplaySet to StartTime is too close.`
        // 该文件 9395 个 DS 里有 1164 个（12.4%）间隔只有 3753 tick 而非 3754，
        // 被拒的时码与它们逐一吻合。
        //
        // 向上取整后 `floor(PTS / 帧长)` 恒等于原帧号：帧长的小数部分被补满，
        // PTS 始终落在帧边界之上、下一帧边界之下。相邻间隔仍是 3753/3754 交替
        // （平均必须等于 3753.75，这是帧率决定的，不可能全取 3754 而不漂移），
        // 但不会再有两个 DS 落进同一帧。
        num.div_ceil(den) as u64
    }

    /// 转换为 PTS（秒，浮点数）。当前仅测试使用——生产路径一律走
    /// `to_pts_ticks()` 的整数运算，避免浮点误差进入时间戳。
    #[cfg(test)]
    pub fn to_pts(&self) -> f64 {
        self.to_pts_ticks() as f64 / MPEGTS_FREQ as f64
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let nominal_fps = self.fps.nominal.round() as u64;
        let total_frames = self.frames;
        let h = total_frames / (3600 * nominal_fps);
        let rem = total_frames % (3600 * nominal_fps);
        let m = rem / (60 * nominal_fps);
        let rem = rem % (60 * nominal_fps);
        let s = rem / nominal_fps;
        let frame = rem % nominal_fps;
        write!(f, "{:02}:{:02}:{:02}:{:02}", h, m, s, frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 帧号 → PTS 必须**可逆**：按精确帧长反算回来要得到同一个帧号。
    ///
    /// 这是 Scenarist MUX 能否通过的关键。四舍五入会让约 1/4 的帧落到精确
    /// 帧边界下方，`floor(PTS / 帧长)` 因此归进前一帧，同一帧上出现两个
    /// DisplaySet，Scenarist 报 "The Time from StartTime of previous
    /// DisplaySet to StartTime is too close" 并整个丢弃。
    #[test]
    fn test_pts_ticks_round_trips_to_same_frame_all_rates() {
        for rate in [23.976, 24.0, 25.0, 29.97, 50.0, 59.94, 60.0] {
            let fps = Fps::from_bdn(rate).expect("合法帧率");
            let frame_ticks = MPEGTS_FREQ as f64 * fps.denominator as f64 / fps.numerator as f64;
            let mut prev_idx: Option<u64> = None;
            // 覆盖两小时以上，确保非整数帧长的相位循环被走遍
            for f in (0..600_000u64).step_by(7) {
                let tc = Timecode { frames: f, fps };
                let ticks = tc.to_pts_ticks();
                let idx = (ticks as f64 / frame_ticks).floor() as u64;
                assert_eq!(
                    idx, f,
                    "{} fps：帧 {} 的 PTS {} 反算成帧 {}",
                    rate, f, ticks, idx
                );
                if let Some(p) = prev_idx {
                    assert!(idx > p, "{} fps：帧号未严格递增", rate);
                }
                prev_idx = Some(idx);
            }
        }
    }

    /// 相邻 DisplaySet 的最小间隔必须用 **ceil(90000/fps)**。
    ///
    /// Scenarist 的 MUX 按这个判，不足就整个丢弃该 DisplaySet。参考实现
    /// SUPer 用的是 floor（pgstream.py:411），对 NTSC 分数帧率会少 1 tick，
    /// 因而放行了 Scenarist 会拒的流——实测 001HDR 被拒的间隔全是 3753、
    /// 通过的全是 3754。这个常数错一个 tick 就整盘 MUX 不过，锁死。
    #[test]
    fn test_ticks_per_frame_is_ceil_not_floor() {
        let expect: [(f64, u64); 7] = [
            (23.976, 3754),
            (24.0, 3750),
            (25.0, 3600),
            (29.97, 3003),
            (50.0, 1800),
            (59.94, 1502),
            (60.0, 1500),
        ];
        for (rate, want) in expect {
            let fps = Fps::from_bdn(rate).expect("合法帧率");
            assert_eq!(fps.ticks_per_frame(), want, "{} fps 的最小间隔", rate);
            // 非整数帧率下必须严格大于 floor，否则等价于回到 SUPer 的判据
            let exact = MPEGTS_FREQ as f64 * fps.denominator as f64 / fps.numerator as f64;
            assert!(
                (fps.ticks_per_frame() as f64) >= exact,
                "{} fps：最小间隔 {} 小于真实帧长 {}",
                rate,
                fps.ticks_per_frame(),
                exact
            );
            // 只有真实帧长非整数时 ceil 才与 floor 有别。
            // 23.976 = 3753.75、59.94 = 1501.5 属此列；
            // 29.97 = 3003.0 恰好整除，两者相同。
            if exact.fract() != 0.0 {
                assert!(
                    fps.ticks_per_frame() > exact.floor() as u64,
                    "{} fps：帧长非整数（{}），最小间隔必须比 floor 大 1 tick",
                    rate,
                    exact
                );
            }
        }
    }

    /// 逐帧连续的事件，任意相邻两帧不得落进同一个视频帧。
    #[test]
    fn test_consecutive_frames_never_collide() {
        for rate in [23.976, 29.97, 59.94] {
            let fps = Fps::from_bdn(rate).expect("合法帧率");
            let frame_ticks = MPEGTS_FREQ as f64 * fps.denominator as f64 / fps.numerator as f64;
            for f in 0..200_000u64 {
                let a = Timecode { frames: f, fps }.to_pts_ticks();
                let b = Timecode { frames: f + 1, fps }.to_pts_ticks();
                let (ia, ib) = (
                    (a as f64 / frame_ticks).floor() as u64,
                    (b as f64 / frame_ticks).floor() as u64,
                );
                assert!(
                    ib > ia,
                    "{} fps：帧 {} 与 {} 的 PTS（{}, {}）落进同一帧 {}",
                    rate,
                    f,
                    f + 1,
                    a,
                    b,
                    ia
                );
            }
        }
    }

    #[test]
    fn test_fps_from_bdn() {
        let fps = Fps::from_bdn(23.976).unwrap();
        assert!(fps.is_ntsc);
        assert_eq!(fps.pcs_byte, 0x10);
        assert_eq!(fps.numerator, 24_000);
        assert_eq!(fps.denominator, 1001);

        let fps = Fps::from_bdn(24.0).unwrap();
        assert!(!fps.is_ntsc);
        assert_eq!(fps.pcs_byte, 0x20);
        assert_eq!(fps.numerator, 24);
        assert_eq!(fps.denominator, 1);
    }

    #[test]
    fn test_timecode_parse_and_pts() {
        let fps = Fps::from_bdn(24.0).unwrap();
        let tc = Timecode::parse("01:00:00:00", fps).unwrap();
        assert_eq!(tc.frames, 86400); // 1h * 3600s * 24fps
        // 1 hour = 3600 seconds = 324000000 ticks
        assert_eq!(tc.to_pts_ticks(), 86400 * 90000 / 24);
        assert!((tc.to_pts() - 3600.0).abs() < 1e-3);
    }

    #[test]
    fn test_timecode_ntsc_pts_integer() {
        // NTSC 23.976: 1 hour = 86400 frames (counted as 24fps)
        // 真实时间 = 86400 * 1001 / 24000 = 3603.6 seconds
        let fps = Fps::from_bdn(23.976).unwrap();
        let tc = Timecode::parse("01:00:00:00", fps).unwrap();
        let pts_ticks = tc.to_pts_ticks();
        // 精确整数：86400 * 90000 * 1001 / 24000 = 324324000
        assert_eq!(pts_ticks, 86400 * 90000 * 1001 / 24000);
        let pts_secs = pts_ticks as f64 / 90000.0;
        assert!((pts_secs - 3603.6).abs() < 0.01);
    }

    #[test]
    fn test_ntsc_no_accumulation_error() {
        // 验证 NTSC 长视频无累积误差
        let fps = Fps::from_bdn(29.97).unwrap();
        // 10 小时 = 36000s * 30fps = 1080000 frames
        let tc = Timecode {
            frames: 1_080_000,
            fps,
        };
        let pts_ticks = tc.to_pts_ticks();
        // 精确值：1080000 * 90000 * 1001 / 30000 = 3243240000
        let expected = 1_080_000u128 * 90_000 * 1001 / 30_000;
        assert_eq!(pts_ticks as u128, expected);
    }

    /// BDA / HDMV 只定义 7 种帧率，每种在 PCS 有专属编码。
    #[test]
    fn test_only_bluray_frame_rates_accepted() {
        let legal = [
            (23.976, 0x10u8, 24_000u64, 1001u64),
            (24.0, 0x20, 24, 1),
            (25.0, 0x30, 25, 1),
            (29.97, 0x40, 30_000, 1001),
            (50.0, 0x60, 50, 1),
            (59.94, 0x70, 60_000, 1001),
            (60.0, 0x80, 60, 1),
        ];
        for (rate, pcs, num, den) in legal {
            let f = Fps::from_bdn(rate).unwrap_or_else(|e| panic!("{} 应合法: {}", rate, e));
            assert_eq!(f.pcs_byte, pcs, "{} 的 PCS 字节", rate);
            assert_eq!(
                (f.numerator, f.denominator),
                (num, den),
                "{} 的精确分数",
                rate
            );
        }
    }

    /// 30 不是蓝光帧率（PCS 无编码）。曾被错误映射到 0x40（29.97），
    /// 导致按 30fps 算 PTS 却声明 29.97，每小时漂移 3.6 秒。
    #[test]
    fn test_illegal_frame_rates_rejected() {
        for bad in [30.0, 48.0, 100.0, 120.0, 15.0, 0.0] {
            assert!(
                Fps::from_bdn(bad).is_err(),
                "{} 不是合法蓝光帧率，必须拒绝而非猜测",
                bad
            );
        }
    }

    /// 每种帧率的 PCS 字节必须唯一——两种帧率共用一个编码，
    /// 就意味着其中一种在流里被声明成了另一种。
    #[test]
    fn test_pcs_bytes_are_unique() {
        let rates = [23.976, 24.0, 25.0, 29.97, 50.0, 59.94, 60.0];
        let mut seen = std::collections::BTreeMap::new();
        for r in rates {
            let f = Fps::from_bdn(r).unwrap();
            if let Some(prev) = seen.insert(f.pcs_byte, r) {
                panic!("帧率 {} 与 {} 共用 PCS 字节 0x{:02X}", r, prev, f.pcs_byte);
            }
        }
        assert_eq!(seen.len(), 7);
    }

    /// 容差内取**最接近**的候选，而非第一个落入容差的。
    #[test]
    fn test_nearest_candidate_wins() {
        // 23.99 距 24 更近（0.01），但也落在 23.976 的容差内（0.014）
        assert_eq!(Fps::from_bdn(23.99).unwrap().pcs_byte, 0x20);
        // 书写差异应被容纳
        assert_eq!(Fps::from_bdn(23.976).unwrap().pcs_byte, 0x10);
        assert_eq!(Fps::from_bdn(23.98).unwrap().pcs_byte, 0x10);
        assert_eq!(Fps::from_bdn(29.970).unwrap().pcs_byte, 0x40);
        assert_eq!(Fps::from_bdn(59.940).unwrap().pcs_byte, 0x70);
    }

    /// PCS 字节 → 帧率的反查必须与正向映射自洽。
    #[test]
    fn test_pcs_byte_roundtrip() {
        for r in [23.976, 24.0, 25.0, 29.97, 50.0, 59.94, 60.0] {
            let f = Fps::from_bdn(r).unwrap();
            let back = Fps::from_pcs_byte(f.pcs_byte).unwrap();
            assert_eq!(f, back, "{} 的 PCS 往返不自洽", r);
        }
        // 0x50 未分配
        assert!(Fps::from_pcs_byte(0x50).is_err());
    }

    /// 每分钟跳过的帧号数必须随帧率变化：59.94 是 4 不是 2。
    ///
    /// 早先对所有 NTSC 帧率一律按 2 计算，59.94 的 DF 源每小时少算 108 帧
    /// （≈1.8 秒）——整条字幕越到后面越偏。
    #[test]
    fn test_dropframe_skip_count_follows_frame_rate() {
        let f30 = Fps::from_bdn(29.97).unwrap();
        let f60 = Fps::from_bdn(59.94).unwrap();

        // 第 1 分钟：29.97 跳 2，59.94 跳 4
        for (fps, skip) in [(f30, 2u64), (f60, 4u64)] {
            let df = Timecode::parse_with_df("00:01:00:00", fps, true).unwrap();
            let ndf = Timecode::parse_with_df("00:01:00:00", fps, false).unwrap();
            assert_eq!(
                df.frames,
                ndf.frames - skip,
                "{} fps 每分钟应跳 {} 个帧号",
                fps.nominal,
                skip
            );
        }

        // DF 的存在意义：1 小时处时码 ≈ 挂钟。两种帧率都要成立。
        for (fps, num) in [(f30, 30000.0), (f60, 60000.0)] {
            let df = Timecode::parse_with_df("01:00:00:00", fps, true).unwrap();
            let secs = df.frames as f64 * 1001.0 / num;
            assert!(
                (secs - 3600.0).abs() < 0.1,
                "{} fps 的 01:00:00:00 DF 应约等于 3600 秒，实际 {:.2}",
                fps.nominal,
                secs
            );
        }
        // 59.94 的准确值：216000 - 4×(60-6) = 215784
        let df60 = Timecode::parse_with_df("01:00:00:00", f60, true).unwrap();
        assert_eq!(df60.frames, 215784);
    }

    /// SMPTE 没有为 23.976 定义 DF 计数——必须按 NDF 解释，不能硬套 29.97 的规则。
    #[test]
    fn test_dropframe_undefined_rate_falls_back_to_ndf() {
        let fps = Fps::from_bdn(23.976).unwrap();
        let df = Timecode::parse_with_df("01:00:00:00", fps, true).unwrap();
        let ndf = Timecode::parse_with_df("01:00:00:00", fps, false).unwrap();
        assert_eq!(df.frames, ndf.frames, "23.976 的 DF 标志应被忽略");
    }

    #[test]
    fn test_dropframe_parsing() {
        // DropFrame 测试：29.97 DF
        let fps = Fps::from_bdn(29.97).unwrap();

        // DF 跳过帧号，故同一串时码对应的真实帧数比 NDF **少**
        let df_tc = Timecode::parse_with_df("00:01:00:00", fps, true).unwrap();
        let ndf_tc = Timecode::parse_with_df("00:01:00:00", fps, false).unwrap();
        assert_eq!(df_tc.frames, ndf_tc.frames - 2, "第 1 分钟跳过 2 个帧号");

        // 00:10:00:00：第 1..9 分钟各跳 2 个，第 10 分钟不跳 → 共 18 个
        let df_10 = Timecode::parse_with_df("00:10:00:00", fps, true).unwrap();
        let ndf_10 = Timecode::parse_with_df("00:10:00:00", fps, false).unwrap();
        assert_eq!(df_10.frames, ndf_10.frames - 18);

        // DF 的存在意义：时码 ≈ 挂钟时间。1 小时处误差应 < 0.1 秒
        let df_1h = Timecode::parse_with_df("01:00:00:00", fps, true).unwrap();
        assert_eq!(df_1h.frames, 107892);
        let secs = df_1h.frames as f64 * 1001.0 / 30000.0;
        assert!(
            (secs - 3600.0).abs() < 0.1,
            "01:00:00:00 DF 应约等于 3600 秒，实际 {:.2}",
            secs
        );

        // 00:00:00:00 不应下溢
        let zero = Timecode::parse_with_df("00:00:00:00", fps, true).unwrap();
        assert_eq!(zero.frames, 0);
    }

    #[test]
    fn test_integer_fps_exact() {
        // 整数帧率应完全精确
        let fps = Fps::from_bdn(25.0).unwrap();
        let tc = Timecode::parse("00:00:01:00", fps).unwrap();
        // 25 frames = 1 second = 90000 ticks
        assert_eq!(tc.to_pts_ticks(), 90000);
    }

    #[test]
    fn test_ticks_per_frame() {
        let fps = Fps::from_bdn(24.0).unwrap();
        assert_eq!(fps.ticks_per_frame(), 3750); // 90000/24 = 3750

        let fps = Fps::from_bdn(25.0).unwrap();
        assert_eq!(fps.ticks_per_frame(), 3600); // 90000/25 = 3600
    }
}
