// SPDX-License-Identifier: GPL-3.0-or-later
//! 从用户给的路径建立分割时间轴。
//!
//! 接受：
//! - 一个 `.mpls`：就用这个播放列表；
//! - 原盘根目录 / `BDMV` / `PLAYLIST` 目录：在所有播放列表里认出正片；
//! - 若干 `.m2ts` / `.clpi`：取各片段的 CLPI 时间（没有 CLPI 就扫 m2ts 的视频
//!   时间戳）。盘上有播放列表、且某个播放列表恰好由这些片段组成时，顺序按播放
//!   列表；否则按给定顺序。
//!
//! # 认正片
//!
//! 肉酱盘常带诱饵播放列表：同一个几秒的片段重复几百次，拼出比正片还长的"正片"；
//! 或者只有两三个片段、没有字幕流。按以下次序排（前者优先）：
//! 1. 没有重复片段且带 PG 字幕流（正片一定有字幕流，诱饵常常没有）；
//! 2. 带 PG 字幕流；
//! 3. 时长更长；
//! 4. 名字更小（`00001` 先于 `00125`：时长相同的几个版本里默认取编号最小的）。

use std::path::{Path, PathBuf};

use crate::bdmv::clpi::ClipInfo;
use crate::bdmv::mpls::Playlist;
use crate::bdmv::timeline::{FrameRate, Segmentation, Source, Span};

/// 一个候选播放列表。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub playlist: Playlist,
    /// 同一个片段出现不止一次
    pub repeats: bool,
    pub pg_streams: usize,
    /// 看起来像正片（无重复片段、有字幕流）
    pub plausible: bool,
}

impl Candidate {
    fn new(playlist: Playlist) -> Self {
        let repeats = playlist.has_repeated_clips();
        let pg_streams = playlist.pg_streams();
        Self {
            plausible: !repeats && pg_streams > 0,
            repeats,
            pg_streams,
            playlist,
        }
    }

    pub fn name(&self) -> &str {
        &self.playlist.name
    }

    /// 时长（秒）。
    pub fn seconds(&self) -> f64 {
        self.playlist.duration() as f64 / 45_000.0
    }

    /// 一行描述：`00001.mpls  101:52  79 段  5 条字幕  37 章`。
    pub fn describe(&self) -> String {
        let s = self.seconds().round() as u64;
        let mut line = format!(
            "{}.mpls  {}:{:02}  {} 段  {} 条字幕  {} 章",
            self.name(),
            s / 60,
            s % 60,
            self.playlist.items.len(),
            self.pg_streams,
            self.playlist.chapters()
        );
        if self.repeats {
            line.push_str("  （片段重复，疑似诱饵）");
        } else if self.pg_streams == 0 {
            line.push_str("  （无字幕流）");
        }
        line
    }
}

/// 建好的时间轴与识别过程的说明。
#[derive(Debug, Clone)]
pub struct Loaded {
    /// 所在的 BDMV 目录（找得到的话）
    pub bdmv: Option<PathBuf>,
    pub segmentation: Segmentation,
    /// 盘上按正片可能性排好的播放列表（从目录识别时才有）
    pub candidates: Vec<Candidate>,
    /// 给用户看的说明（选了哪个、还有哪些同长的版本等）
    pub notes: Vec<String>,
}

fn ext_is(p: &Path, ext: &str) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn name_is(p: &Path, name: &str) -> bool {
    p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name))
}

fn is_bdmv(dir: &Path) -> bool {
    ["PLAYLIST", "CLIPINF", "STREAM"]
        .iter()
        .any(|d| dir.join(d).is_dir())
}

/// 由任意路径找到 BDMV 目录：`.mpls` / `.m2ts` / `.clpi` 文件、`PLAYLIST` 等子目录、
/// `BDMV` 本身或原盘根目录。
pub fn find_bdmv(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_file() {
        path.parent()?.parent()?.to_path_buf()
    } else if ["PLAYLIST", "CLIPINF", "STREAM"]
        .iter()
        .any(|n| name_is(path, n))
    {
        path.parent()?.to_path_buf()
    } else if path.join("BDMV").is_dir() {
        path.join("BDMV")
    } else {
        path.to_path_buf()
    };
    is_bdmv(&dir).then_some(dir)
}

/// 读出盘上所有播放列表，按正片可能性排序（见模块说明）。读不了的跳过。
pub fn candidates(bdmv: &Path) -> Result<Vec<Candidate>, String> {
    let dir = bdmv.join("PLAYLIST");
    let entries =
        std::fs::read_dir(&dir).map_err(|e| format!("无法读取 {}：{e}", dir.display()))?;
    let mut out: Vec<Candidate> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| ext_is(p, "mpls"))
        .filter_map(|p| Playlist::read(&p).ok())
        .filter(|pl| !pl.items.is_empty())
        .map(Candidate::new)
        .collect();
    out.sort_by(|a, b| {
        b.plausible
            .cmp(&a.plausible)
            .then((b.pg_streams > 0).cmp(&(a.pg_streams > 0)))
            .then(b.playlist.duration().cmp(&a.playlist.duration()))
            .then(a.name().cmp(b.name()))
    });
    Ok(out)
}

/// 由用户给的路径建立时间轴。`playlist` 指定播放列表名（`00001` 或
/// `00001.mpls`），只在给的是目录时有意义。
pub fn load(paths: &[PathBuf], playlist: Option<&str>) -> Result<Loaded, String> {
    let first = paths.first().ok_or("没有给出播放列表或原盘路径")?;
    if !first.exists() {
        return Err(format!("找不到 {}", first.display()));
    }
    if paths.len() == 1 && ext_is(first, "mpls") {
        let pl = Playlist::read(first)?;
        let mut notes = Vec::new();
        let c = Candidate::new(pl.clone());
        if !c.plausible {
            notes.push(format!("注意：{}", c.describe()));
        }
        return Ok(Loaded {
            bdmv: find_bdmv(first),
            segmentation: Segmentation::from_playlist(&pl)?,
            candidates: Vec::new(),
            notes,
        });
    }
    if paths.len() == 1 && first.is_dir() {
        return load_disc(first, playlist);
    }
    load_clips(paths)
}

fn load_disc(dir: &Path, wanted: Option<&str>) -> Result<Loaded, String> {
    let bdmv =
        find_bdmv(dir).ok_or_else(|| format!("{} 不是原盘目录（找不到 BDMV）", dir.display()))?;
    let cands = candidates(&bdmv)?;
    if cands.is_empty() {
        return Err(format!("{} 里没有可用的播放列表", bdmv.display()));
    }
    let mut notes = Vec::new();
    let chosen = match wanted {
        Some(name) => {
            let name = name.trim_end_matches(".mpls").trim_end_matches(".MPLS");
            let c = cands
                .iter()
                .find(|c| c.name().eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("盘上没有播放列表 {name}.mpls"))?;
            if !c.plausible {
                notes.push(format!("注意：{}", c.describe()));
            }
            c
        }
        None => {
            let c = &cands[0];
            if !c.plausible {
                return Err(format!(
                    "认不出正片：没有既无重复片段又带字幕流的播放列表。最长的是 {}——请直接指定播放列表",
                    c.describe()
                ));
            }
            notes.push(format!("识别为正片：{}", c.describe()));
            // 时长相同的其他版本（导演剪辑 / 不同语言的片头片尾等）：片段不同，
            // 字幕要是对应那一版，得手动指定
            for other in cands[1..].iter().filter(|o| o.plausible) {
                if other.playlist.duration() != c.playlist.duration() {
                    continue;
                }
                let differ = c
                    .playlist
                    .items
                    .iter()
                    .zip(&other.playlist.items)
                    .filter(|(a, b)| a.clip != b.clip)
                    .count()
                    + c.playlist.items.len().abs_diff(other.playlist.items.len());
                if differ > 0 {
                    notes.push(format!(
                        "另有同长的 {}.mpls（{differ} 段片段不同）——字幕若对应那一版，请改选它",
                        other.name()
                    ));
                }
            }
            c
        }
    };
    Ok(Loaded {
        bdmv: Some(bdmv),
        segmentation: Segmentation::from_playlist(&chosen.playlist)?,
        candidates: cands.clone(),
        notes,
    })
}

/// 片段名：`01088.m2ts` → `01088`。
fn clip_name(p: &Path) -> Option<String> {
    let stem = p.file_stem()?.to_string_lossy();
    (ext_is(p, "m2ts") || ext_is(p, "clpi") || ext_is(p, "mts")).then(|| stem.into_owned())
}

fn load_clips(paths: &[PathBuf]) -> Result<Loaded, String> {
    let mut names = Vec::new();
    for p in paths {
        names.push(clip_name(p).ok_or_else(|| {
            format!(
                "{}：只接受 .mpls、原盘目录或 .m2ts / .clpi 文件",
                p.display()
            )
        })?);
    }
    let bdmv = find_bdmv(&paths[0]);
    let mut notes = Vec::new();

    // 盘上有由这些片段组成的播放列表时，顺序按它
    if let Some(bdmv) = &bdmv
        && let Ok(cands) = candidates(bdmv)
    {
        let mut want: Vec<&str> = names.iter().map(String::as_str).collect();
        want.sort_unstable();
        let found = cands.iter().find(|c| {
            let mut have: Vec<&str> = c.playlist.items.iter().map(|i| i.clip.as_str()).collect();
            have.sort_unstable();
            have == want
        });
        if let Some(c) = found {
            notes.push(format!("片段顺序按播放列表 {}.mpls", c.name()));
            return Ok(Loaded {
                bdmv: Some(bdmv.clone()),
                segmentation: Segmentation::from_playlist(&c.playlist)?,
                candidates: Vec::new(),
                notes,
            });
        }
    }
    if names.len() > 1 {
        notes.push("盘上没有恰好由这些片段组成的播放列表，片段顺序按给定顺序".into());
    }

    // 各片段的时间：优先 CLPI，没有就扫 m2ts
    let mut spans = Vec::new();
    let mut rate: Option<FrameRate> = None;
    let mut from_stream = false;
    for (p, name) in paths.iter().zip(&names) {
        let clpi = bdmv
            .as_ref()
            .map(|b| b.join("CLIPINF").join(format!("{name}.clpi")))
            .filter(|c| c.is_file())
            .or_else(|| ext_is(p, "clpi").then(|| p.clone()));
        let (in_time, out_time, r) = match clpi {
            Some(c) => {
                let ci = ClipInfo::read(&c)?;
                let r = ci
                    .video
                    .and_then(|v| FrameRate::from_code(v.rate))
                    .ok_or_else(|| format!("{}：读不出视频帧率", c.display()))?;
                (ci.start, ci.end, r)
            }
            None => {
                from_stream = true;
                let m2ts = if ext_is(p, "clpi") {
                    return Err(format!("{}：CLPI 读取失败", p.display()));
                } else {
                    p
                };
                let s = crate::bdmv::stream::scan(m2ts)?;
                (s.in_time, s.out_time, s.rate)
            }
        };
        match rate {
            None => rate = Some(r),
            Some(prev) if prev != r => {
                return Err(format!("片段帧率不一致：{prev} 与 {r}（{name}）"));
            }
            _ => {}
        }
        spans.push(Span {
            clip: name.clone(),
            angles: Vec::new(),
            in_time,
            out_time,
        });
    }
    let source = if from_stream {
        Source::Stream
    } else {
        Source::ClipInfo
    };
    Ok(Loaded {
        bdmv,
        segmentation: Segmentation::from_spans(source, rate.unwrap(), spans),
        candidates: Vec::new(),
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bdmv() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/bdmv/BDMV")
    }

    /// 诱饵（片段重复 / 无字幕流）排在正片之后；同长的 00125 排在 00001 之后。
    #[test]
    fn test_feature_ranking() {
        let c = candidates(&bdmv()).unwrap();
        let names: Vec<&str> = c.iter().map(Candidate::name).collect();
        assert_eq!(&names[..2], ["00001", "00125"]);
        assert!(c[0].plausible && c[1].plausible);
        for decoy in ["00400", "00149", "01977"] {
            let d = c.iter().find(|x| x.name() == decoy).unwrap();
            assert!(!d.plausible, "{decoy}");
        }
    }

    #[test]
    fn test_load_from_any_path() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/bdmv");
        for p in [root.clone(), bdmv(), bdmv().join("PLAYLIST")] {
            let l = load(std::slice::from_ref(&p), None).unwrap();
            assert_eq!(
                l.segmentation.source,
                Source::Playlist("00001".into()),
                "{}",
                p.display()
            );
            assert_eq!(l.segmentation.segments.len(), 79);
            assert!(l.notes.iter().any(|n| n.contains("00125")), "{:?}", l.notes);
        }
        let l = load(&[bdmv().join("PLAYLIST/00125.mpls")], None).unwrap();
        assert_eq!(l.segmentation.source, Source::Playlist("00125".into()));
        let l = load(&[root], Some("00125.mpls")).unwrap();
        assert_eq!(l.segmentation.source, Source::Playlist("00125".into()));
        assert!(load(&[bdmv()], Some("99999")).is_err());
    }

    /// 只给 CLPI：时间与播放列表里的 IN / OUT 相同，帧数也就相同。
    #[test]
    fn test_load_clips() {
        let paths = [
            bdmv().join("CLIPINF/01088.clpi"),
            bdmv().join("CLIPINF/01089.clpi"),
        ];
        let l = load(&paths, None).unwrap();
        assert_eq!(l.segmentation.source, Source::ClipInfo);
        let feature = load(&[bdmv().join("PLAYLIST/00001.mpls")], None).unwrap();
        assert_eq!(
            l.segmentation.segments[..],
            feature.segmentation.segments[..2]
        );
    }
}
