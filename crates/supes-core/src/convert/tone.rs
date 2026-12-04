// SPDX-License-Identifier: GPL-3.0-or-later
//! SDR ↔ HDR 字幕互转（`--tone`）。换算本身在共享色彩库 [`crate::pgs_color::tone`]；
//! 这里负责三件事：定白点、套到调色板或 PNG 上、把结果如实报出来。
//!
//! * SUP / PES+MUI：**只改 PDS 调色板项**。位图、时码、窗口、版本号一个字节不动，
//!   Scenarist 的合规性因此不受影响。
//! * BDN+XML：逐像素换 PNG（透明像素原样保留），XML 原样。

use crate::cli::Cli;
use crate::image::ColorMatrix;
use crate::pgs::Epoch;
use crate::pgs::segment::SegmentType;
use crate::pgs_color::tone::{Direction, ToneMap};
use crate::pgs_color::white::WhiteProbe;
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::Path;

/// 白点：字幕正文的白在 HDR 里是多少尼特（与 SDR 的满幅白互相对应）。
#[derive(Debug, Clone, Copy)]
enum WhiteSpec {
    /// 从源字幕测（只用于 HDR→SDR）
    Auto,
    Nits(f64),
}

/// 一次 `--tone` 请求。
#[derive(Debug, Clone, Copy)]
pub struct ToneRequest {
    pub direction: Direction,
    white: WhiteSpec,
}

/// 换算统计。
#[derive(Debug, Default, Clone, Copy)]
pub struct ToneReport {
    /// 换过的调色板项（SUP / PES）或像素（PNG）
    pub converted: u64,
    /// 屏幕上可见的像素总数
    pub pixels: u64,
    /// 越界像素之一：近中性色、比正文白更亮（片头、强调字等）——收成白，
    /// 这是 SDR 本来的样子
    pub brighter_pixels: u64,
    /// 越界像素之二：真的彩色、SDR 装不下——色相不变，色度能保就只降亮度，
    /// 色度出了 709 才让出饱和度
    pub gamut_pixels: u64,
}

impl ToneReport {
    fn count_clipped(&mut self, near_neutral: bool, n: u64) {
        if near_neutral {
            self.brighter_pixels += n;
        } else {
            self.gamut_pixels += n;
        }
    }
}

impl std::ops::AddAssign for ToneReport {
    fn add_assign(&mut self, o: Self) {
        self.converted += o.converted;
        self.pixels += o.pixels;
        self.brighter_pixels += o.brighter_pixels;
        self.gamut_pixels += o.gamut_pixels;
    }
}

/// 越界统计里的"近中性色"：色度只差几码（HDR 字幕的白普遍带 ±1–2 码）。
fn near_neutral_ycc(cb: u8, cr: u8) -> bool {
    cb.abs_diff(128) <= 3 && cr.abs_diff(128) <= 3
}

fn near_neutral_rgb(p: [u8; 3]) -> bool {
    p.iter().max().unwrap() - p.iter().min().unwrap() <= 6
}

/// 每个调色板项 (Y, Cr, Cb, A) 在屏幕上露出的像素数（见
/// [`crate::sup::render::pixel_usage`]）。
pub type Usage = HashMap<[u8; 4], u64>;

impl ToneRequest {
    pub fn from_args(args: &Cli) -> Result<Option<Self>> {
        let Some(dir) = args.tone.as_deref() else {
            if args.hdr_white.is_some() {
                bail!("--hdr-white 只配合 --tone 使用");
            }
            return Ok(None);
        };
        let direction = match dir {
            "sdr2hdr" => Direction::SdrToHdr,
            _ => Direction::HdrToSdr,
        };
        let white = match args.hdr_white.as_deref() {
            None if direction == Direction::SdrToHdr => WhiteSpec::Nits(100.0),
            None | Some("auto") if direction == Direction::HdrToSdr => WhiteSpec::Auto,
            Some("auto") => bail!(
                "SDR→HDR 需要指定白点的尼特数（--hdr-white 100 / 203 …）；auto 只用于 HDR→SDR"
            ),
            Some(v) => {
                let n: f64 = v.parse().with_context(|| {
                    format!("--hdr-white 取值无效：{v}（应为 10–10000 的尼特数或 auto）")
                })?;
                if !(10.0..=10_000.0).contains(&n) {
                    bail!("--hdr-white {n} 超出范围（10–10000 尼特）");
                }
                WhiteSpec::Nits(n)
            }
            None => unreachable!(),
        };
        Ok(Some(Self { direction, white }))
    }

    pub fn label(&self) -> &'static str {
        match self.direction {
            Direction::SdrToHdr => "SDR→HDR",
            Direction::HdrToSdr => "HDR→SDR",
        }
    }

    /// 定下白点，得到换算器。`probe` 是源字幕的白点统计。
    ///
    /// 规则（正文白的定义、默认值、方向核对）与 SubView 共用，见
    /// [`crate::pgs_color::plan`]；这里只把说明写进日志。HDR 一侧恒为 2020。
    pub fn build(&self, sdr_matrix: ColorMatrix, probe: &WhiteProbe) -> Result<ToneMap> {
        let white = match self.white {
            WhiteSpec::Auto => None,
            WhiteSpec::Nits(n) => Some(n),
        };
        let planned = crate::pgs_color::plan::plan(
            self.direction,
            white,
            probe,
            sdr_matrix.to_pgs(),
            crate::pgs_color::Matrix::Bt2020,
        )
        .map_err(anyhow::Error::msg)?;
        for m in &planned.info {
            log::info!("{m}");
        }
        for m in &planned.warnings {
            log::warn!("{m}");
        }
        Ok(planned.map)
    }
}

/// 整条流的白点统计，按每个调色板项在屏幕上露出的像素数加权。
pub fn probe_usage(usage: &Usage) -> WhiteProbe {
    let mut p = WhiteProbe::default();
    for (&[y, cr, cb, a], &n) in usage {
        p.add_ycbcr(y, cb, cr, a, n);
    }
    p
}

/// (Y, Cb, Cr)
type Ycc = (u8, u8, u8);

/// 把整条流的调色板换到目标域。只动 PDS 调色板项（`id, Y, Cr, Cb, A`），
/// 全透明的项不动。`usage` 用来按屏幕面积统计钳位。
pub fn apply_to_epochs(epochs: &mut [Epoch], tm: &ToneMap, usage: &Usage) -> ToneReport {
    let mut report = ToneReport::default();
    // 同一个颜色在上万个 PDS 里反复出现，换一次记下来
    let mut memo: HashMap<Ycc, (Ycc, bool)> = HashMap::new();
    for seg in epochs
        .iter_mut()
        .flat_map(|e| e.display_sets.iter_mut())
        .flat_map(|d| d.segments.iter_mut())
    {
        if seg.segment_type != SegmentType::Pds || seg.payload.len() < 2 {
            continue;
        }
        for e in seg.payload[2..].as_chunks_mut::<5>().0 {
            if e[4] == 0 {
                continue;
            }
            let ((y, cb, cr), _) = *memo
                .entry((e[1], e[3], e[2]))
                .or_insert_with(|| tm.map_ycbcr(e[1], e[3], e[2]));
            (e[1], e[2], e[3]) = (y, cr, cb);
            report.converted += 1;
        }
    }
    let mut worst: Vec<([u8; 4], u64)> = Vec::new();
    for (&[y, cr, cb, a], &n) in usage {
        report.pixels += n;
        if memo.get(&(y, cb, cr)).is_some_and(|m| m.1) {
            report.count_clipped(near_neutral_ycc(cb, cr), n);
            worst.push(([y, cb, cr, a], n));
        }
    }
    // -v 时列出被收得最多的颜色，便于核对是哪类内容越界
    worst.sort_by_key(|w| std::cmp::Reverse(w.1));
    for ([y, cb, cr, a], n) in worst.into_iter().take(12) {
        let (o, _) = memo[&(y, cb, cr)];
        log::debug!(
            "越界：Y{y} Cb{cb} Cr{cr} A{a} → Y{} Cb{} Cr{}，{:.3}% 像素",
            o.0,
            o.1,
            o.2,
            n as f64 / report.pixels.max(1) as f64 * 100.0
        );
    }
    report
}

/// 一批 PNG 的白点统计（并行）。
pub fn probe_pngs(paths: &[std::path::PathBuf], threads: usize) -> Result<WhiteProbe> {
    let per = paths.len().div_ceil(threads.max(1)).max(1);
    let parts: Vec<Result<WhiteProbe>> = std::thread::scope(|s| {
        let hs: Vec<_> = paths
            .chunks(per)
            .map(|chunk| {
                s.spawn(move || -> Result<WhiteProbe> {
                    let mut p = WhiteProbe::default();
                    for path in chunk {
                        let img = image::open(path)
                            .with_context(|| format!("无法读取图像 {}", path.display()))?
                            .to_rgba8();
                        img.pixels().for_each(|px| p.add_rgba8(px.0));
                    }
                    Ok(p)
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("读取 PNG 的线程崩溃")))
            })
            .collect()
    });
    let mut all = WhiteProbe::default();
    for p in parts {
        all.merge(&p?);
    }
    Ok(all)
}

/// 换一张 PNG 的颜色写到 `dst`（透明像素原样保留）。
pub fn convert_png(src: &Path, dst: &Path, tm: &ToneMap) -> Result<ToneReport> {
    let mut img = image::open(src)
        .with_context(|| format!("无法读取图像 {}", src.display()))?
        .to_rgba8();
    let mut memo: HashMap<[u8; 3], ([u8; 3], bool)> = HashMap::new();
    let mut report = ToneReport::default();
    for px in img.pixels_mut() {
        if px.0[3] == 0 {
            continue;
        }
        let rgb = [px.0[0], px.0[1], px.0[2]];
        let (out, clipped) = *memo.entry(rgb).or_insert_with(|| tm.map_rgb8(rgb));
        px.0[..3].copy_from_slice(&out);
        report.converted += 1;
        report.pixels += 1;
        if clipped {
            report.count_clipped(near_neutral_rgb(rgb), 1);
        }
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    img.save(dst)
        .with_context(|| format!("写 PNG 失败：{}", dst.display()))?;
    Ok(report)
}

/// 把换算统计写进日志。
pub fn log_report(req: &ToneRequest, what: &str, r: &ToneReport) {
    log::info!("{}：换算了 {} 个{what}", req.label(), r.converted);
    let pct = |n: u64| n as f64 / r.pixels.max(1) as f64 * 100.0;
    if r.brighter_pixels > 0 {
        log::info!(
            "{}：{:.2}% 的可见像素比正文白更亮（片头、强调字等），在 SDR 里收成白",
            req.label(),
            pct(r.brighter_pixels)
        );
    }
    if r.gamut_pixels > 0 {
        let msg = format!(
            "{}：{:.2}% 的可见像素是 SDR 装不下的彩色（太亮或超出 BT.709），色相不变、只让出装不下的那部分亮度或饱和度",
            req.label(),
            pct(r.gamut_pixels)
        );
        // 零星几个像素属正常；成片出现说明源里有大量广色域的彩色字幕
        if pct(r.gamut_pixels) >= 1.0 {
            log::warn!("{msg}");
        } else {
            log::info!("{msg}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pgs::segment::{
        CompositionObject, CompositionState, DisplaySet, PaletteEntry, Segment,
    };

    fn epoch_with_palette(entries: &[(u8, PaletteEntry)]) -> Epoch {
        let co = CompositionObject::new(0, 0, 0, 0, false);
        Epoch::new(vec![DisplaySet::new(vec![
            Segment::pcs(
                1920,
                1080,
                0x10,
                0,
                CompositionState::EpochStart,
                false,
                0,
                &[co],
                10,
                5,
            ),
            Segment::pds(0, 0, entries, 5, 5),
            Segment::end(5, 5),
        ])])
    }

    /// 调色板换算只动 PDS 的颜色：白按 100 尼特落到 Y 127；透明项、alpha、
    /// 其它段一个字节不动。
    #[test]
    fn test_palette_only_changes_colours() {
        let white = PaletteEntry::new(235, 128, 128, 255);
        let clear = PaletteEntry::new(235, 128, 128, 0);
        let mut eps = vec![epoch_with_palette(&[(1, white), (0xFF, clear)])];
        let before = eps[0].to_bytes();
        let tm = ToneMap::new(Direction::SdrToHdr, 100.0, crate::pgs_color::Matrix::Bt709);
        let r = apply_to_epochs(&mut eps, &tm, &Usage::new());
        assert_eq!(r.converted, 1);
        let after = eps[0].to_bytes();
        assert_eq!(before.len(), after.len());
        let pds = &eps[0].display_sets[0].segments[1].payload;
        assert_eq!(
            &pds[2..7],
            &[1, 127, 128, 128, 255],
            "白 → Y 127，alpha 不变"
        );
        assert_eq!(&pds[7..12], &[0xFF, 235, 128, 128, 0], "透明项原样");
        // 只有那 3 个字节（Y、Cr、Cb）变了
        let diff = before.iter().zip(&after).filter(|(a, b)| a != b).count();
        assert_eq!(diff, 1, "只有白的 Y 从 235 变 127");
    }

    /// HDR→SDR 的白点从源里测、按像素面积：正文 Y 132 白正好回到 235；
    /// 调色板里出现得多、屏幕上几乎没用的亮项（真实碟上见过）不能抢走白点。
    #[test]
    fn test_hdr_to_sdr_auto_white() {
        let usage = Usage::from([
            ([132, 128, 128, 255], 400_000),
            ([16, 128, 128, 255], 300_000),
            ([142, 127, 130, 255], 20),
        ]);
        let req = ToneRequest {
            direction: Direction::HdrToSdr,
            white: WhiteSpec::Auto,
        };
        let tm = req.build(ColorMatrix::Bt709, &probe_usage(&usage)).unwrap();
        assert_eq!(tm.map_ycbcr(132, 128, 128).0, (235, 128, 128));
    }

    /// SDR→HDR：--hdr-white 指正文白。实测某 SDR 碟正文是 Y192，按 100 尼特换算后
    /// 正文正好落在 Y127（100 尼特的 PQ 码值），满幅白随之更亮；没有中性正文时退回
    /// "满幅白 = 100 尼特"。
    #[test]
    fn test_sdr_to_hdr_puts_body_white_at_target() {
        let req = ToneRequest {
            direction: Direction::SdrToHdr,
            white: WhiteSpec::Nits(100.0),
        };
        let usage = Usage::from([
            ([192, 128, 128, 255], 500_000),
            ([16, 128, 128, 255], 400_000),
        ]);
        let tm = req.build(ColorMatrix::Bt709, &probe_usage(&usage)).unwrap();
        assert_eq!(tm.map_ycbcr(192, 128, 128).0, (127, 128, 128));
        assert!(tm.map_ycbcr(235, 128, 128).0.0 > 127);

        let yellow_only = Usage::from([([210, 16, 146, 255], 500_000)]);
        let tm = req
            .build(ColorMatrix::Bt709, &probe_usage(&yellow_only))
            .unwrap();
        assert_eq!(tm.map_ycbcr(235, 128, 128).0, (127, 128, 128));
    }

    /// 拿 SDR 字幕做 HDR→SDR：测出的白点上千尼特，要报错而不是转出一片黑。
    #[test]
    fn test_wrong_direction_is_refused() {
        let usage = Usage::from([([235, 128, 128, 255], 1000)]);
        let req = ToneRequest {
            direction: Direction::HdrToSdr,
            white: WhiteSpec::Auto,
        };
        let err = req
            .build(ColorMatrix::Bt709, &probe_usage(&usage))
            .unwrap_err();
        assert!(err.to_string().contains("SDR"), "{err}");
    }
}
