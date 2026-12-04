// SPDX-License-Identifier: GPL-3.0-or-later
//! 渲染出的画面 → 帧网格上的事件 → PNG + BDN XML。
//!
//! # 时间轴
//!
//! 每个 DS 的 PCS PTS 就近吸附到帧网格上作为入点；出点是**下一个** DS 的入点
//! （不论它有没有内容）。画面是渲染出来的，时间轴就是源实际显示的样子。
//!
//! # 三条规则
//!
//! * **同一帧有多个 DS，取最后一个。** PGS 的标准写法是同一时刻先发一个清屏、
//!   紧接着发一个带新位图的 Acquisition，两者 PTS 相同；按显示语义，最后执行
//!   的那个才是屏幕上的结果。（SUBView 早先取了第一个，于是那一帧成了空白。）
//! * **相邻且像素完全相同的帧合并成一个事件。** 源里为了容错每隔几秒重发一次
//!   位图、或者调色板更新后画面其实没变，逐帧各写一张 PNG 只是白白多出成千上万
//!   个文件；合并后时间轴不变、像素一个不差。
//! * **PTS 倒退的 DS 不出事件。** 那是坏流；它仍然参与解码器状态（渲染阶段），
//!   只是不能在时间轴上倒着插一个事件——BDN 的事件必须单调。
//!
//! # 内存
//!
//! 边收边处理，不把整部片的画面攒在内存里：一部电影上万帧，每帧几十 KB，
//! 全攒着就是上 GB。PNG 按批并行写出。

use super::render::{Crop, Rendered};
use crate::output::atomic::AtomicFile;
use crate::pgs::timecode::{Fps, MPEGTS_FREQ};
use anyhow::{Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 多少个事件攒一批并行写 PNG。
const BATCH: usize = 128;

/// 写出的统计。
pub struct BdnSummary {
    pub xml: PathBuf,
    pub events: usize,
    /// 与前一帧像素完全相同、并入前一个事件的 DS 数
    pub merged: usize,
    /// 与别的 DS 落在同一帧、被后来者覆盖的 DS 数
    pub collisions: usize,
    /// PTS 倒退、没有出事件的 DS 数
    pub out_of_order: usize,
}

struct Event {
    in_frame: u64,
    forced: bool,
    crop: Crop,
}

struct XmlEvent {
    in_frame: u64,
    out_frame: u64,
    png: String,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    forced: bool,
}

pub struct BdnWriter {
    dir: PathBuf,
    fps: Fps,
    threads: usize,
    /// 当前帧最后一个 DS 的结果（同一帧后来的会覆盖它）
    pending: Option<(u64, bool, Option<Crop>)>,
    /// 已经开始、出点还没确定的事件
    open: Option<Event>,
    /// 出点已定、等着写 PNG 的事件
    batch: Vec<(Event, u64)>,
    events: Vec<XmlEvent>,
    merged: usize,
    collisions: usize,
    out_of_order: usize,
}

impl BdnWriter {
    pub fn new(dir: &Path, fps: Fps, threads: usize) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("无法创建目录 {}", dir.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            fps,
            threads: threads.max(1),
            pending: None,
            open: None,
            batch: Vec::new(),
            events: Vec::new(),
            merged: 0,
            collisions: 0,
            out_of_order: 0,
        })
    }

    /// PTS（90 kHz）→ 名义帧号，就近取整。
    ///
    /// 非本编码器产出的 PTS 未必正好落在帧网格上，硬取整会系统性偏早一帧；
    /// 就近吸附对本编码器的产出（帧边界向上取整的 PTS）也总能还原出原帧号。
    fn frame_of(&self, pts: u32) -> u64 {
        let num = pts as u128 * self.fps.numerator as u128;
        let den = MPEGTS_FREQ as u128 * self.fps.denominator as u128;
        ((num + den / 2) / den) as u64
    }

    pub fn push(&mut self, r: Rendered) -> Result<()> {
        let frame = self.frame_of(r.pts);
        if let Some((pf, _, _)) = &self.pending {
            if frame == *pf {
                self.collisions += 1;
                self.pending = Some((frame, r.forced, r.image));
                return Ok(());
            }
            if frame < *pf {
                self.out_of_order += 1;
                return Ok(());
            }
        }
        if let Some(p) = self.pending.take() {
            self.settle(p)?;
        }
        self.pending = Some((frame, r.forced, r.image));
        Ok(())
    }

    /// 一帧的结果定下来了：它是上一个事件的出点，也可能是新事件的入点。
    fn settle(&mut self, (frame, forced, image): (u64, bool, Option<Crop>)) -> Result<()> {
        if let Some(open) = self.open.take() {
            if image.as_ref() == Some(&open.crop) && forced == open.forced {
                self.merged += 1;
                self.open = Some(open); // 画面没变：事件继续，出点往后推
                return Ok(());
            }
            self.batch.push((open, frame));
            if self.batch.len() >= BATCH {
                self.flush()?;
            }
        }
        if let Some(crop) = image {
            self.open = Some(Event {
                in_frame: frame,
                forced,
                crop,
            });
        }
        Ok(())
    }

    /// 并行写出这一批 PNG，并记下对应的 XML 事件。
    fn flush(&mut self) -> Result<()> {
        let batch = std::mem::take(&mut self.batch);
        let dir = &self.dir;
        let per = batch.len().div_ceil(self.threads).max(1);
        let results: Vec<Result<()>> = std::thread::scope(|s| {
            let handles: Vec<_> = batch
                .chunks(per)
                .map(|part| {
                    s.spawn(move || -> Result<()> {
                        for (ev, _) in part {
                            let path = dir.join(png_name(ev.in_frame));
                            image::RgbaImage::from_raw(ev.crop.w, ev.crop.h, ev.crop.rgba.clone())
                                .context("画面缓冲尺寸不符（程序缺陷）")?
                                .save(&path)
                                .with_context(|| format!("写 PNG 失败：{}", path.display()))?;
                        }
                        Ok(())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("写 PNG 的线程崩溃")))
                })
                .collect()
        });
        for r in results {
            r?;
        }
        for (ev, out_frame) in batch {
            self.events.push(XmlEvent {
                in_frame: ev.in_frame,
                out_frame,
                png: png_name(ev.in_frame),
                x: ev.crop.x,
                y: ev.crop.y,
                w: ev.crop.w,
                h: ev.crop.h,
                forced: ev.forced,
            });
        }
        Ok(())
    }

    /// 收尾：最后一帧的事件给一帧时长，写 XML。
    ///
    /// `matrix` 是渲染这批 PNG 时用的 RGB↔Y'CbCr 矩阵——写成
    /// `<Format colorSpace>`，让下游（Scenarist 导入、本程序的 `-b auto`）
    /// 不必再按分辨率猜一遍。
    pub fn finish(
        mut self,
        title: &str,
        video_w: u16,
        video_h: u16,
        matrix: crate::image::ColorMatrix,
    ) -> Result<BdnSummary> {
        let last = self.pending.as_ref().map(|p| p.0);
        if let Some(p) = self.pending.take() {
            self.settle(p)?;
        }
        if let Some(open) = self.open.take() {
            // 流在这里结束，没有下一个 DS 告诉我们它什么时候消失：给到最后一帧之后
            let out = last.map_or(open.in_frame + 1, |l| l.max(open.in_frame) + 1);
            self.batch.push((open, out));
        }
        self.flush()?;
        anyhow::ensure!(!self.events.is_empty(), "这条 SUP 里没有可显示的字幕内容");

        let xml = self.dir.join(format!("{}.xml", safe_file_stem(title)));
        let text = xml_text(&self.events, title, &self.fps, video_w, video_h, matrix);
        let mut f = AtomicFile::create(&xml)?;
        f.write_all(text.as_bytes()).context("写 XML 失败")?;
        f.commit()?;
        Ok(BdnSummary {
            xml,
            events: self.events.len(),
            merged: self.merged,
            collisions: self.collisions,
            out_of_order: self.out_of_order,
        })
    }
}

fn png_name(frame: u64) -> String {
    format!("{frame:08}.png")
}

/// 标题里不能进文件名的字符换成下划线（XML 文件名取自标题）。
fn safe_file_stem(title: &str) -> String {
    let s: String = title
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    if s.trim().is_empty() {
        "subtitle".into()
    } else {
        s
    }
}

/// 帧率 → BDN 的 FrameRate 字面值。
///
/// 必须按表查，不能拿浮点格式化去凑：NTSC 三档的小数位数不统一（`23.976` 三位，
/// `29.97` / `59.94` 两位），任何"统一按 N 位"的写法都会把其中一档写错，外部
/// 导入端会判为非法帧率。
fn rate_str(fps: &Fps) -> String {
    match (fps.numerator, fps.denominator) {
        (24_000, 1001) => "23.976".into(),
        (30_000, 1001) => "29.97".into(),
        (60_000, 1001) => "59.94".into(),
        (n, 1) => n.to_string(),
        (n, d) => format!("{:.3}", n as f64 / d as f64),
    }
}

/// 宽高 → BDN 的 VideoFormat 档名；认不出来的退回 `宽x高`（本程序也读得懂）。
fn video_format(w: u16, h: u16) -> String {
    match (w, h) {
        (3840, 2160) => "2160p".into(),
        (1920, 1080) => "1080p".into(),
        (1280, 720) => "720p".into(),
        (720, 576) => "576p".into(),
        (720, 480) => "480p".into(),
        _ => format!("{w}x{h}"),
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xml_text(
    evs: &[XmlEvent],
    title: &str,
    fps: &Fps,
    w: u16,
    h: u16,
    matrix: crate::image::ColorMatrix,
) -> String {
    // 时码按名义帧率（23.976 → 24）、非丢帧写：与本程序读 BDN 时的换算一致
    let nom = ((fps.numerator as f64 / fps.denominator as f64).round() as u64).max(1);
    let tc = |f: u64| {
        let (s, ff) = (f / nom, f % nom);
        let (m, s) = (s / 60, s % 60);
        format!("{:02}:{:02}:{:02}:{:02}", m / 60, m % 60, s, ff)
    };
    let first = evs.first().map_or(0, |e| e.in_frame);
    let last = evs.last().map_or(0, |e| e.out_frame);
    let mut s = String::new();
    // schema 声明两行必须有：Scenarist 一类的导入端照它校验文档
    s.push_str(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <BDN Version=\"0.93\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n\
         xsi:noNamespaceSchemaLocation=\"BD-03-006-0093b BDN File Format.xsd\">\n\
         <Description>\n",
    );
    s.push_str(&format!(
        "<Name Title=\"{}\" Content=\"\"/>\n",
        xml_escape(title)
    ));
    // 语种：SUP 流里没有这个信息，如实写「未定」，不猜
    s.push_str("<Language Code=\"und\"/>\n");
    // colorSpace 不是标准 BDN 属性：Scenarist 的 Designer XML 这么写，导入端
    // 对不认识的属性静默忽略；本程序与 bdnify 读它来决定色彩矩阵。
    s.push_str(&format!(
        "<Format VideoFormat=\"{}\" FrameRate=\"{}\" DropFrame=\"False\" colorSpace=\"{}\"/>\n",
        video_format(w, h),
        rate_str(fps),
        matrix.label()
    ));
    s.push_str(&format!(
        "<Events LastEventOutTC=\"{}\" FirstEventInTC=\"{}\" ContentInTC=\"00:00:00:00\" \
         ContentOutTC=\"{}\" NumberofEvents=\"{}\" Type=\"Graphic\"/>\n</Description>\n<Events>\n",
        tc(last),
        tc(first),
        tc(last),
        evs.len()
    ));
    for e in evs {
        s.push_str(&format!(
            "<Event Forced=\"{}\" InTC=\"{}\" OutTC=\"{}\">\n\
             <Graphic Width=\"{}\" Height=\"{}\" X=\"{}\" Y=\"{}\">{}</Graphic>\n</Event>\n",
            if e.forced { "True" } else { "False" },
            tc(e.in_frame),
            tc(e.out_frame),
            e.w,
            e.h,
            e.x,
            e.y,
            e.png
        ));
    }
    s.push_str("</Events>\n</BDN>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fps(r: f64) -> Fps {
        Fps::from_bdn(r).unwrap()
    }

    fn crop(v: u8) -> Crop {
        Crop {
            x: 10,
            y: 20,
            w: 1,
            h: 1,
            rgba: vec![v, v, v, 255],
        }
    }

    fn frame(w: &BdnWriter, f: u64) -> u32 {
        // 本编码器的 PTS：帧边界向上取整
        ((f as u128 * MPEGTS_FREQ as u128 * w.fps.denominator as u128)
            .div_ceil(w.fps.numerator as u128)) as u32
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("supes_bdn_writer_{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// 就近吸附：本编码器产出的 PTS 必须还原成原帧号，七种帧率、十万帧无一例外。
    #[test]
    fn test_frame_of_recovers_encoder_frames() {
        for r in [23.976, 24.0, 25.0, 29.97, 50.0, 59.94, 60.0] {
            let w = BdnWriter::new(&dir("snap"), fps(r), 1).unwrap();
            for f in 0..100_000u64 {
                assert_eq!(w.frame_of(frame(&w, f)), f, "{r} fps 第 {f} 帧");
            }
        }
    }

    /// 同帧取最后一个；相邻相同合并；出点是下一个 DS 的入点；清屏结束事件。
    #[test]
    fn test_events_follow_display_semantics() {
        let d = dir("events");
        let mut w = BdnWriter::new(&d, fps(24.0), 2).unwrap();
        let push = |w: &mut BdnWriter, f: u64, img: Option<Crop>| {
            let pts = frame(w, f);
            w.push(Rendered {
                pts,
                forced: false,
                image: img,
            })
            .unwrap();
        };
        push(&mut w, 10, Some(crop(1)));
        push(&mut w, 11, Some(crop(1))); // 与上一帧相同 → 合并
        push(&mut w, 12, None); // 清屏
        push(&mut w, 12, Some(crop(2))); // 同一帧后来的胜出
        push(&mut w, 20, None); // 清屏
        let s = w
            .finish("测试", 1920, 1080, crate::image::ColorMatrix::Bt709)
            .unwrap();
        assert_eq!((s.events, s.merged, s.collisions), (2, 1, 1));

        let xml = std::fs::read_to_string(&s.xml).unwrap();
        assert!(
            xml.contains("InTC=\"00:00:00:10\" OutTC=\"00:00:00:12\""),
            "{xml}"
        );
        assert!(
            xml.contains("InTC=\"00:00:00:12\" OutTC=\"00:00:00:20\""),
            "{xml}"
        );
        assert!(d.join("00000010.png").is_file() && d.join("00000012.png").is_file());
        assert!(!d.join("00000011.png").exists(), "合并掉的帧不该另写 PNG");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 写出的 XML 必须能被本程序自己的 BDN 解析器读回——这是"重新编码"那条路的前提。
    #[test]
    fn test_written_xml_parses_back() {
        let d = dir("roundtrip");
        let mut w = BdnWriter::new(&d, fps(59.94), 2).unwrap();
        for f in [100u64, 101, 102] {
            let pts = frame(&w, f);
            w.push(Rendered {
                pts,
                forced: f == 101,
                image: Some(crop(f as u8)),
            })
            .unwrap();
        }
        let s = w
            .finish("片名 テスト", 1920, 1080, crate::image::ColorMatrix::Bt709)
            .unwrap();
        let doc = crate::bdn::BdnDocument::parse(&s.xml).unwrap();
        assert_eq!(doc.events.len(), 3);
        assert_eq!(doc.fps, fps(59.94));
        assert_eq!(
            (doc.events[0].tc_in.frames, doc.events[2].tc_out.frames),
            (100, 103)
        );
        assert!(doc.events[1].forced && !doc.events[0].forced);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn test_rate_and_format_literals() {
        assert_eq!(rate_str(&fps(23.976)), "23.976");
        assert_eq!(rate_str(&fps(29.97)), "29.97");
        assert_eq!(rate_str(&fps(59.94)), "59.94");
        assert_eq!(rate_str(&fps(25.0)), "25");
        assert_eq!(video_format(1920, 1080), "1080p");
        assert_eq!(video_format(1234, 567), "1234x567");
        assert_eq!(safe_file_stem("a/b:c"), "a_b_c");
    }
}
