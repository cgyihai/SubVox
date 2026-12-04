// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN+XML 表头嗅探。
//!
//! 只读 `<Description>` 那一小段，取出标题、分辨率、帧率、事件数，填进文件
//! 列表。**不解析事件、不碰 PNG**——一部电影的 BDNXML 有上万个 `<Event>`，
//! 导入时全量解析会让界面卡住好几秒，而列表上要显示的东西表头里全都有。
//!
//! 解析失败不是错误：文件仍然进列表，元数据留空，交给 CLI 去报真正的问题。
//! GUI 抢在前面说"这文件不行"只会平添一种与 CLI 不一致的判断。

use quick_xml::Reader;
use quick_xml::events::Event;
use std::path::Path;

/// 从 BDNXML 表头读到的元数据。
#[derive(Debug, Clone, Default)]
pub struct BdnInfo {
    pub title: String,
    /// 视频宽高（由 `VideoFormat` 推出，如 "1080p" → 1920×1080）。
    pub width: u32,
    pub height: u32,
    /// 帧率原文（如 "23.976"）。
    pub frame_rate: String,
    /// 事件数（表头的 `NumberofEvents`）。
    pub events: u32,
}

impl BdnInfo {
    pub fn resolution(&self) -> String {
        if self.width == 0 {
            String::new()
        } else {
            format!("{}×{}", self.width, self.height)
        }
    }
}

/// `VideoFormat` 字符串 → 宽高。
///
/// 与 CLI 的 `BdnFormat::from_video_format` 保持一致：SD 用 720 宽（非方形
/// 像素），其余按 16:9 推。
fn video_format_size(vf: &str) -> (u32, u32) {
    let h: u32 = vf
        .trim()
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .parse()
        .unwrap_or(0);
    let w = match h {
        1080 | 720 => h * 16 / 9,
        576 | 480 => 720,
        2160 => 3840,
        _ => 0,
    };
    (w, h)
}

/// 表头最多读这么多字节。`<Description>` 一般不到 1 KiB，留足余量；
/// 后面成千上万个 `<Event>` 一个字节都不读。
const HEAD_BYTES: u64 = 64 * 1024;

/// 把文件开头那一段按 BOM 解成文本：UTF-16 LE/BE、带或不带 BOM 的 UTF-8。
///
/// 与 CLI 的 `bdn::xml::decode_xml` 认同一套编码——CLI 能编的文件，列表里就该
/// 显示得出标题和分辨率，否则用户会以为是文件坏了。这里只为显示，所以一律
/// 有损解码、从不报错：截断处半个字符、个别坏字节都只影响那一处。
fn decode_head(raw: &[u8]) -> String {
    let utf16 = |rest: &[u8], be: bool| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter() // 截断在半个码元上时丢掉最后一个字节
            .map(|c| {
                if be {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, false);
    }
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, true);
    }
    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    String::from_utf8_lossy(body).into_owned()
}

/// 嗅探一个 SUP / PES 的表头：第一个段应当是 PCS，负载头 5 字节是宽、高、
/// 帧率编码。SUP 的段前有 10 字节 `PG` + PTS + DTS；PES 没有（时间戳在 MUI 里），
/// 段直接从类型字节开始。
///
/// 只读开头几十字节，一部电影上百 MB 的文件也是瞬间完成。事件数要扫完整个
/// 文件才知道，列表上留空。读不出来（格式不对、文件坏了）同样留空，交给 CLI
/// 去报真正的问题。
fn sniff_stream(path: &Path) -> BdnInfo {
    use std::io::Read;
    let mut info = BdnInfo::default();
    let mut head = [0u8; 18];
    let Ok(n) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else {
        return info;
    };
    let seg = if head.starts_with(b"PG") {
        &head[10..n]
    } else {
        &head[..n]
    };
    // 类型(1) + 长度(2) + 负载，类型 0x16 = PCS
    if seg.len() < 8 || seg[0] != 0x16 {
        return info;
    }
    info.width = u16::from_be_bytes([seg[3], seg[4]]) as u32;
    info.height = u16::from_be_bytes([seg[5], seg[6]]) as u32;
    info.frame_rate = match seg[7] {
        0x10 => "23.976",
        0x20 => "24",
        0x30 => "25",
        0x40 => "29.97",
        0x60 => "50",
        0x70 => "59.94",
        0x80 => "60",
        _ => "",
    }
    .to_string();
    info
}

/// 嗅探输入文件的表头：BDNXML 读 `<Description>`，SUP / PES 读第一个 PCS。
///
/// BDNXML 读到 `</Description>` 就停——后面成千上万个 `<Event>` 与本函数无关。
pub fn sniff(path: &Path) -> BdnInfo {
    use std::io::Read;
    if crate::supes::model::options::is_stream_path(path) {
        return sniff_stream(path);
    }
    let mut info = BdnInfo::default();
    let mut raw = Vec::new();
    let Ok(file) = std::fs::File::open(path) else {
        return info;
    };
    if file.take(HEAD_BYTES).read_to_end(&mut raw).is_err() {
        return info;
    }
    let text = decode_head(&raw);
    let mut rd = Reader::from_str(&text);
    rd.config_mut().trim_text(true);
    loop {
        match rd.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = e.name();
                let tag = String::from_utf8_lossy(name.as_ref()).to_string();
                for attr in e.attributes().flatten() {
                    let key = String::from_utf8_lossy(attr.key.as_ref()).to_string();
                    let val = attr.unescape_value().unwrap_or_default().to_string();
                    match (tag.as_str(), key.as_str()) {
                        ("Name", "Title") => info.title = val,
                        ("Format", "VideoFormat") => {
                            let (w, h) = video_format_size(&val);
                            info.width = w;
                            info.height = h;
                        }
                        ("Format", "FrameRate") => info.frame_rate = val,
                        ("Events", "NumberofEvents") => info.events = val.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"Description" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_video_format_sizes() {
        assert_eq!(video_format_size("1080p"), (1920, 1080));
        assert_eq!(video_format_size("1080i"), (1920, 1080));
        assert_eq!(video_format_size("720p"), (1280, 720));
        assert_eq!(video_format_size("576p"), (720, 576));
        assert_eq!(video_format_size("2160p"), (3840, 2160));
        // 未知格式不猜：宽留 0，界面显示空白而不是错误数字
        assert_eq!(video_format_size("9000p"), (0, 9000));
    }

    #[test]
    fn test_sniff_reads_header_only() {
        let dir = std::env::temp_dir().join("supes_gui_sniff_test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.xml");
        // 表头之后放一个畸形的 Events 段：嗅探必须在 </Description> 处停下，
        // 不受后面内容影响
        std::fs::write(
            &p,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<BDN Version="0.93">
<Description>
<Name Title="片名A" Content=""/>
<Language Code="zho"/>
<Format VideoFormat="1080p" FrameRate="23.976" DropFrame="False"/>
<Events LastEventOutTC="01:00:00:00" FirstEventInTC="00:00:01:00"
ContentInTC="00:00:00:00" ContentOutTC="01:00:00:00" NumberofEvents="1234" Type="Graphic"/>
</Description>
<Events><<<这里故意是坏的
"#,
        )
        .unwrap();
        let i = sniff(&p);
        assert_eq!(i.title, "片名A");
        assert_eq!((i.width, i.height), (1920, 1080));
        assert_eq!(i.frame_rate, "23.976");
        assert_eq!(i.events, 1234);
        assert_eq!(i.resolution(), "1920×1080");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// UTF-16 LE/BE 与带 BOM 的 UTF-8 都得嗅探得出来——CLI 认这几种，列表也得认。
    /// 标题里放各国文字，顺带验证非 ASCII 内容解出来原样不变。
    #[test]
    fn test_sniff_handles_bom_encodings() {
        let xml = r#"<?xml version="1.0"?>
<BDN Version="0.93"><Description>
<Name Title="片名 テスト Тест 한글" Content=""/>
<Format VideoFormat="2160p" FrameRate="59.94" DropFrame="False"/>
<Events NumberofEvents="7" Type="Graphic"/>
</Description></BDN>"#;
        let utf16 = |be: bool| {
            let mut v = if be {
                vec![0xFE, 0xFF]
            } else {
                vec![0xFF, 0xFE]
            };
            for u in xml.encode_utf16() {
                v.extend_from_slice(&if be { u.to_be_bytes() } else { u.to_le_bytes() });
            }
            v
        };
        let mut bom8 = vec![0xEF, 0xBB, 0xBF];
        bom8.extend_from_slice(xml.as_bytes());

        let dir = std::env::temp_dir().join("supes_gui_sniff_bom 测试");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, raw) in [
            ("utf8bom", bom8),
            ("utf16le", utf16(false)),
            ("utf16be", utf16(true)),
        ] {
            let p = dir.join(format!("{name} 字幕.xml"));
            std::fs::write(&p, raw).unwrap();
            let i = sniff(&p);
            assert_eq!(i.title, "片名 テスト Тест 한글", "{name}");
            assert_eq!((i.width, i.height), (3840, 2160), "{name}");
            assert_eq!(i.frame_rate, "59.94", "{name}");
            assert_eq!(i.events, 7, "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SUP 从第一个 PCS 读出分辨率与帧率；不是 SUP 的内容留空、不 panic。
    #[test]
    fn test_sniff_sup_header() {
        let dir = std::env::temp_dir().join("supes_gui_sniff_sup 测试");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("片名.sup");
        // PCS：1920x1080，帧率 0x70（59.94）
        let mut seg = b"PG".to_vec();
        seg.extend_from_slice(&[0; 8]);
        seg.extend_from_slice(&[0x16, 0x00, 0x0B]);
        seg.extend_from_slice(&[0x07, 0x80, 0x04, 0x38, 0x70, 0, 0, 0x80, 0, 0, 0]);
        std::fs::write(&p, &seg).unwrap();
        let i = sniff(&p);
        assert_eq!((i.width, i.height), (1920, 1080));
        assert_eq!(i.frame_rate, "59.94");

        // 同一个段放进 PES：没有 10 字节的 PG 头
        let pes = dir.join("片名.pes");
        std::fs::write(&pes, &seg[10..]).unwrap();
        let i = sniff(&pes);
        assert_eq!(
            (i.width, i.height, i.frame_rate.as_str()),
            (1920, 1080, "59.94")
        );

        let bad = dir.join("坏.sup");
        std::fs::write(&bad, b"not a sup at all").unwrap();
        assert_eq!(sniff(&bad).width, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 文件不存在 / 不是 XML 都不该 panic，元数据留空即可。
    #[test]
    fn test_sniff_is_lenient() {
        let i = sniff(Path::new("不存在的文件.xml"));
        assert!(i.title.is_empty() && i.width == 0);
        assert_eq!(i.resolution(), "");
    }
}
