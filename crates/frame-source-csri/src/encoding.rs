//! Hand VSFilterMod a script it can only decode one way: UTF-8 with a BOM.
//!
//! # Why not let VSFilterMod decode it
//!
//! VSFilterMod's handling of a file without a byte-order mark is not a text
//! decoder. It reads an "ANSI" file byte by byte and later re-interprets each
//! line through the *style's* `Encoding` field, and the result depends on the
//! process code page as well. Measured with upstream `VSFilterMod.dll`, the
//! line `中文字幕测试` saved as GBK:
//!
//! | style `Encoding` | process code page | rendered |
//! |---|---|---|
//! | 1 or 134 | system (CP936) | `-嗶UK试` |
//! | 1 | UTF-8 | `�` for every character |
//! | 134 | UTF-8 | almost nothing |
//!
//! The same line saved as UTF-8 with a BOM renders correctly every time. So the
//! renderer only ever receives that form, and the decision about what a legacy
//! file means is made here, once, with a real decoder.
//!
//! # The rules
//!
//! 1. Already marked (UTF-8, UTF-16 LE or BE BOM): unchanged.
//! 2. Valid UTF-8 without a BOM: a BOM is prepended. This is the ordinary shape
//!    of an SRT, and upstream's `csri_open_mem` throws an unhandled C++
//!    exception on a script without one.
//! 3. Anything else is a legacy code page, decoded with, in order:
//!    - the charset the script itself declares in its styles' `Encoding`
//!      column, when that is a deliberate choice (134 = GB2312, 136 = Big5,
//!      128 = Shift-JIS, …) — not `0`/`1`, which are what editors write by
//!      default and say nothing about the bytes;
//!    - the system's ANSI code page — the machine's, not this process's,
//!      which an application manifest may have switched to UTF-8.
//!
//!    and re-encoded as UTF-8 with a BOM.

/// What [`normalise`] did, so a caller can say so in its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Normalisation {
    /// The script already carried a byte-order mark.
    Unchanged,
    /// Valid UTF-8 without a BOM; one was added.
    BomAdded,
    /// A legacy code page, decoded and re-encoded as UTF-8.
    Transcoded {
        code_page: u32,
        /// Where the code page came from, for the log.
        source: CodePageSource,
        /// Bytes that did not decode and became U+FFFD. Zero is the normal case.
        replaced: usize,
    },
    /// A legacy code page on a platform with no decoder for it. The bytes go
    /// through unchanged and VSFilterMod does what it does with them.
    Undecodable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodePageSource {
    /// A style's `Encoding` field.
    ScriptCharset(u32),
    /// The system's ANSI code page.
    System,
}

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Returns the bytes VSFilterMod should be given, and what was done.
#[must_use]
pub fn normalise(script: Vec<u8>) -> (Vec<u8>, Normalisation) {
    if script.starts_with(&UTF8_BOM)
        || script.starts_with(&[0xFF, 0xFE])
        || script.starts_with(&[0xFE, 0xFF])
    {
        return (script, Normalisation::Unchanged);
    }
    if std::str::from_utf8(&script).is_ok() {
        return (with_bom(script), Normalisation::BomAdded);
    }
    legacy(script)
}

fn with_bom(mut bytes: Vec<u8>) -> Vec<u8> {
    bytes.splice(0..0, UTF8_BOM);
    bytes
}

/// A GDI charset to its Windows code page, for the charsets that name one.
///
/// `0` (ANSI), `1` (DEFAULT), `2` (SYMBOL) and `255` (OEM) are deliberately
/// absent: the first two are what editors write when nobody chose anything,
/// and the last two do not describe text at all.
#[must_use]
pub fn charset_code_page(charset: u32) -> Option<u32> {
    Some(match charset {
        77 => 10000, // MAC
        128 => 932,  // SHIFTJIS
        129 => 949,  // HANGUL
        130 => 1361, // JOHAB
        134 => 936,  // GB2312
        136 => 950,  // CHINESEBIG5
        161 => 1253, // GREEK
        162 => 1254, // TURKISH
        163 => 1258, // VIETNAMESE
        177 => 1255, // HEBREW
        178 => 1256, // ARABIC
        186 => 1257, // BALTIC
        204 => 1251, // RUSSIAN
        222 => 874,  // THAI
        238 => 1250, // EASTEUROPE
        _ => return None,
    })
}

/// The one deliberate charset the script's styles agree on, if any.
///
/// Reads the `Encoding` column by its position in the styles section's
/// `Format:` line (the last column when there is none, as in both SSA and ASS
/// defaults). Styles that disagree among themselves give no answer: guessing
/// between two code pages is worse than deferring to the system.
#[must_use]
pub fn declared_charset(script: &[u8]) -> Option<u32> {
    // Only ASCII structure is read here, so a lossy view is exact enough.
    let text = String::from_utf8_lossy(script);
    let mut in_styles = false;
    let mut column: Option<usize> = None;
    let mut found: Option<u32> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            let section = line.to_ascii_lowercase();
            in_styles =
                section == "[v4+ styles]" || section == "[v4 styles]" || section == "[v4 styles+]";
            continue;
        }
        if !in_styles {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.eq_ignore_ascii_case("Format") {
            column = value
                .split(',')
                .position(|field| field.trim().eq_ignore_ascii_case("Encoding"));
        } else if key.eq_ignore_ascii_case("Style") {
            let fields: Vec<&str> = value.split(',').collect();
            let index = column.unwrap_or(fields.len().saturating_sub(1));
            let Some(charset) = fields.get(index).and_then(|f| f.trim().parse::<u32>().ok()) else {
                continue;
            };
            if charset_code_page(charset).is_none() {
                continue;
            }
            match found {
                None => found = Some(charset),
                Some(previous) if previous == charset => {}
                Some(_) => return None,
            }
        }
    }
    found
}

#[cfg(windows)]
fn legacy(script: Vec<u8>) -> (Vec<u8>, Normalisation) {
    let declared = declared_charset(&script);
    let mut attempts: Vec<(u32, CodePageSource)> = Vec::new();
    if let Some(charset) = declared {
        if let Some(cp) = charset_code_page(charset) {
            attempts.push((cp, CodePageSource::ScriptCharset(charset)));
        }
    }
    if let Some(cp) = win::system_ansi_code_page() {
        if attempts.iter().all(|(existing, _)| *existing != cp) {
            attempts.push((cp, CodePageSource::System));
        }
    }

    // A strict decode first: a code page that accepts every byte is the right
    // one far more often than not.
    for &(cp, source) in &attempts {
        if let Some(text) = win::decode(cp, &script, true) {
            return (
                with_bom(text.into_bytes()),
                Normalisation::Transcoded {
                    code_page: cp,
                    source,
                    replaced: 0,
                },
            );
        }
    }
    // Nothing decodes cleanly. Keep every line that does rather than refusing
    // the file: a subtitle with one bad byte should not lose all its text.
    if let Some(&(cp, source)) = attempts.first() {
        if let Some(text) = win::decode(cp, &script, false) {
            let replaced = text.chars().filter(|&c| c == '\u{FFFD}').count();
            return (
                with_bom(text.into_bytes()),
                Normalisation::Transcoded {
                    code_page: cp,
                    source,
                    replaced,
                },
            );
        }
    }
    (script, Normalisation::Undecodable)
}

#[cfg(not(windows))]
fn legacy(script: Vec<u8>) -> (Vec<u8>, Normalisation) {
    // No code-page tables without a dependency this workspace does not vendor.
    // Every modern editor writes UTF-8; this only reaches old files.
    (script, Normalisation::Undecodable)
}

#[cfg(windows)]
mod win {
    #![allow(unsafe_code)]

    use windows_sys::Win32::Globalization::{
        GetLocaleInfoEx, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_NAME_SYSTEM_DEFAULT,
        LOCALE_RETURN_NUMBER, MB_ERR_INVALID_CHARS, MultiByteToWideChar,
    };

    /// The machine's ANSI code page.
    ///
    /// Asked of the *system default locale* rather than through `GetACP()`:
    /// an application manifest with `activeCodePage` makes `GetACP()` report
    /// UTF-8 for this process, which is not what a legacy file on this machine
    /// was written in.
    pub fn system_ansi_code_page() -> Option<u32> {
        let mut value: u32 = 0;
        // SAFETY: with LOCALE_RETURN_NUMBER the call writes one DWORD, which
        // the documented `cchData` of 2 WCHARs describes exactly.
        let written = unsafe {
            GetLocaleInfoEx(
                LOCALE_NAME_SYSTEM_DEFAULT,
                LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER,
                (&raw mut value).cast(),
                (size_of::<u32>() / size_of::<u16>()) as i32,
            )
        };
        (written > 0 && value != 0).then_some(value)
    }

    /// Decodes `bytes` from `code_page`. With `strict`, any byte sequence the
    /// code page does not define fails the whole decode.
    pub fn decode(code_page: u32, bytes: &[u8], strict: bool) -> Option<String> {
        if bytes.is_empty() {
            return Some(String::new());
        }
        let len = i32::try_from(bytes.len()).ok()?;
        let flags = if strict { MB_ERR_INVALID_CHARS } else { 0 };
        // SAFETY: probing call with a null output buffer, per the API contract.
        let needed = unsafe {
            MultiByteToWideChar(
                code_page,
                flags,
                bytes.as_ptr(),
                len,
                std::ptr::null_mut(),
                0,
            )
        };
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0_u16; needed as usize];
        // SAFETY: `wide` holds exactly the `needed` units the probe reported.
        let written = unsafe {
            MultiByteToWideChar(
                code_page,
                flags,
                bytes.as_ptr(),
                len,
                wide.as_mut_ptr(),
                needed,
            )
        };
        if written <= 0 {
            return None;
        }
        wide.truncate(written as usize);
        Some(String::from_utf16_lossy(&wide))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "[Script Info]\r\nScriptType: v4.00+\r\n\r\n[V4+ Styles]\r\n\
        Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
        BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
        BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n";

    fn script(charsets: &[u32]) -> String {
        let mut s = String::from(HEADER);
        for (i, cs) in charsets.iter().enumerate() {
            s.push_str(&format!(
                "Style: S{i},Arial,20,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,\
                 100,100,0,0,1,2,0,2,10,10,10,{cs}\r\n"
            ));
        }
        s.push_str("\r\n[Events]\r\n");
        s
    }

    #[test]
    fn marked_scripts_are_left_alone() {
        for bom in [&[0xEF, 0xBB, 0xBF][..], &[0xFF, 0xFE], &[0xFE, 0xFF]] {
            let mut bytes = bom.to_vec();
            bytes.extend_from_slice(b"x");
            let (out, what) = normalise(bytes.clone());
            assert_eq!(out, bytes);
            assert_eq!(what, Normalisation::Unchanged);
        }
    }

    #[test]
    fn utf8_without_a_bom_gets_one() {
        let text = "1\n00:00:01,000 --> 00:00:02,000\n中文\n";
        let (out, what) = normalise(text.as_bytes().to_vec());
        assert_eq!(what, Normalisation::BomAdded);
        assert_eq!(&out[..3], &UTF8_BOM);
        assert_eq!(&out[3..], text.as_bytes());
    }

    #[test]
    fn a_deliberate_charset_is_read_from_the_encoding_column() {
        assert_eq!(declared_charset(script(&[134]).as_bytes()), Some(134));
        assert_eq!(declared_charset(script(&[134, 134]).as_bytes()), Some(134));
    }

    /// `0` and `1` are editor defaults, not a statement about the bytes.
    #[test]
    fn default_charsets_say_nothing() {
        assert_eq!(declared_charset(script(&[0]).as_bytes()), None);
        assert_eq!(declared_charset(script(&[1]).as_bytes()), None);
        // A default beside a deliberate one does not dilute it.
        assert_eq!(declared_charset(script(&[1, 136]).as_bytes()), Some(136));
    }

    /// Two different deliberate charsets: no guess.
    #[test]
    fn disagreeing_styles_give_no_answer() {
        assert_eq!(declared_charset(script(&[134, 136]).as_bytes()), None);
    }

    #[test]
    fn a_format_line_without_encoding_falls_back_to_the_last_column() {
        let s = "[V4+ Styles]\nStyle: A,Arial,20,&H0,&H0,&H0,&H0,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,128\n";
        assert_eq!(declared_charset(s.as_bytes()), Some(128));
    }

    /// The case that motivated all of this: a GBK file with a GB2312 style.
    #[cfg(windows)]
    #[test]
    fn a_gbk_script_is_transcoded_to_utf8_with_the_declared_code_page() {
        let mut text = script(&[134]);
        text.push_str("Dialogue: 0,0:00:00.20,0:00:01.50,S0,,0,0,0,,中文字幕测试\r\n");
        let gbk = win_encode(936, &text);
        assert!(
            std::str::from_utf8(&gbk).is_err(),
            "fixture must really be GBK"
        );

        let (out, what) = normalise(gbk);
        assert_eq!(
            what,
            Normalisation::Transcoded {
                code_page: 936,
                source: CodePageSource::ScriptCharset(134),
                replaced: 0
            }
        );
        assert_eq!(&out[..3], &UTF8_BOM);
        assert_eq!(std::str::from_utf8(&out[3..]).unwrap(), text);
    }

    /// Big5 declared by the file wins over the machine's code page.
    #[cfg(windows)]
    #[test]
    fn the_declared_charset_wins_over_the_system_code_page() {
        let mut text = script(&[136]);
        text.push_str("Dialogue: 0,0:00:00.20,0:00:01.50,S0,,0,0,0,,中文字幕測試\r\n");
        let big5 = win_encode(950, &text);
        let (out, what) = normalise(big5);
        assert!(
            matches!(what, Normalisation::Transcoded { code_page: 950, .. }),
            "{what:?}"
        );
        assert_eq!(std::str::from_utf8(&out[3..]).unwrap(), text);
    }

    #[cfg(windows)]
    #[test]
    fn the_system_code_page_is_the_machines_not_the_processes() {
        let cp = win::system_ansi_code_page().expect("every Windows has one");
        assert_ne!(
            cp, 65001,
            "must not report a manifest's UTF-8 as the system code page"
        );
    }

    #[cfg(windows)]
    fn win_encode(code_page: u32, text: &str) -> Vec<u8> {
        #![allow(unsafe_code)]
        use windows_sys::Win32::Globalization::WideCharToMultiByte;
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: probe then fill, per the API contract.
        unsafe {
            let n = WideCharToMultiByte(
                code_page,
                0,
                wide.as_ptr(),
                wide.len() as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            let mut out = vec![0_u8; n as usize];
            WideCharToMultiByte(
                code_page,
                0,
                wide.as_ptr(),
                wide.len() as i32,
                out.as_mut_ptr(),
                n,
                std::ptr::null(),
                std::ptr::null_mut(),
            );
            out
        }
    }
}
