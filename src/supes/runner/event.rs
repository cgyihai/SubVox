// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI 的 `--progress json` 协议。
//!
//! CLI 以**行分隔 JSON**（stderr，每行一个对象，均含 `type` 字段）上报进度、
//! 阶段切换与全部日志：
//!
//! ```text
//! {"type":"phase","phase":"preanalyze","label":"预分析事件","state":"begin","total":11215}
//! {"type":"progress","phase":"preanalyze","done":5843,"total":11215,"percent":52.1,...}
//! {"type":"phase","phase":"preanalyze","state":"end","elapsed":9.2}
//! {"type":"log","level":"INFO","msg":"划分为 1044 个 Epoch"}
//! {"type":"done","ok":true,"elapsed":140.2}
//! ```
//!
//! 这里手写一个**极简取值器**而不是引 serde_json：要读的字段固定就那几个，
//! 且必须容忍 CLI 将来新增字段。整行解析失败时退回当作普通日志展示——
//! 宁可多显示一行原文，也不要把用户可能需要的信息吞掉。

/// 从 CLI 收到的一条消息。
#[derive(Debug, Clone)]
pub enum CliEvent {
    /// 阶段开始（`total == 0` 表示总量未知）
    PhaseBegin { label: String, total: u64 },
    /// 阶段内进度
    Progress { done: u64, total: u64, percent: f32 },
    /// 阶段结束
    PhaseEnd,
    /// 一条日志
    Log { level: String, msg: String },
    /// 整体结束
    Done { ok: bool, elapsed: f64 },
}

/// 解析一行 JSON；无法识别时当作 `INFO` 日志原样返回。
pub fn parse_line(line: &str) -> Option<CliEvent> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    if !t.starts_with('{') {
        // CLI 在 `--progress json` 下不该输出非 JSON 行，但 panic 信息、
        // 链接器警告等都可能混进 stderr。原样展示，别丢。
        return Some(CliEvent::Log {
            level: "RAW".into(),
            msg: t.to_string(),
        });
    }
    Some(match field(t, "type").as_deref() {
        Some("phase") => match field(t, "state").as_deref() {
            Some("begin") => CliEvent::PhaseBegin {
                label: field(t, "label").unwrap_or_default(),
                total: num(t, "total").unwrap_or(0.0) as u64,
            },
            _ => CliEvent::PhaseEnd,
        },
        Some("progress") => CliEvent::Progress {
            done: num(t, "done").unwrap_or(0.0) as u64,
            total: num(t, "total").unwrap_or(0.0) as u64,
            percent: num(t, "percent").unwrap_or(0.0) as f32,
        },
        Some("log") => CliEvent::Log {
            level: field(t, "level").unwrap_or_else(|| "INFO".into()),
            msg: field(t, "msg").unwrap_or_default(),
        },
        Some("done") => CliEvent::Done {
            ok: t.contains("\"ok\":true"),
            elapsed: num(t, "elapsed").unwrap_or(0.0),
        },
        _ => CliEvent::Log {
            level: "RAW".into(),
            msg: t.to_string(),
        },
    })
}

/// 取字符串字段 `"key":"value"`，处理 `\" \\ \n` 三种转义（CLI 只产生这三种）。
fn field(s: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let start = s.find(&pat)? + pat.len();
    let mut out = String::new();
    let mut it = s[start..].chars();
    while let Some(c) = it.next() {
        match c {
            '"' => return Some(out),
            '\\' => match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => break,
            },
            c => out.push(c),
        }
    }
    Some(out)
}

/// 取数值字段 `"key":123.4`。
fn num(s: &str, key: &str) -> Option<f64> {
    let pat = format!("\"{key}\":");
    let start = s.find(&pat)? + pat.len();
    let rest = &s[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase_begin() {
        let e = parse_line(
            r#"{"type":"phase","phase":"preanalyze","label":"预分析事件","state":"begin","total":11215}"#,
        )
        .unwrap();
        match e {
            CliEvent::PhaseBegin { label, total } => {
                assert_eq!(label, "预分析事件");
                assert_eq!(total, 11215);
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    #[test]
    fn test_progress_and_done() {
        match parse_line(
            r#"{"type":"progress","phase":"encode","done":5843,"total":11215,"percent":52.1,"elapsed":4.8,"eta":4.4}"#,
        )
        .unwrap()
        {
            CliEvent::Progress { done, total, percent } => {
                assert_eq!((done, total), (5843, 11215));
                assert!((percent - 52.1).abs() < 0.01);
            }
            other => panic!("{other:?}"),
        }
        match parse_line(r#"{"type":"done","ok":true,"elapsed":140.2}"#).unwrap() {
            CliEvent::Done { ok, elapsed } => {
                assert!(ok);
                assert!((elapsed - 140.2).abs() < 0.01);
            }
            other => panic!("{other:?}"),
        }
        match parse_line(r#"{"type":"done","ok":false,"elapsed":1.0}"#).unwrap() {
            CliEvent::Done { ok, .. } => assert!(!ok),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn test_log_unescapes() {
        match parse_line(r#"{"type":"log","level":"WARN","msg":"行1\n行2 引号\" 反斜杠\\"}"#)
            .unwrap()
        {
            CliEvent::Log { level, msg } => {
                assert_eq!(level, "WARN");
                assert_eq!(msg, "行1\n行2 引号\" 反斜杠\\");
            }
            other => panic!("{other:?}"),
        }
    }

    /// 非 JSON 行（panic 回溯等）必须原样保留，不能吞掉。
    #[test]
    fn test_non_json_is_kept_as_raw_log() {
        match parse_line("thread 'main' panicked at src/x.rs:1:1").unwrap() {
            CliEvent::Log { level, msg } => {
                assert_eq!(level, "RAW");
                assert!(msg.contains("panicked"));
            }
            other => panic!("{other:?}"),
        }
        assert!(parse_line("   ").is_none());
    }

    /// CLI 将来加字段不能把解析打挂。
    #[test]
    fn test_unknown_fields_are_tolerated() {
        let e = parse_line(
            r#"{"type":"progress","phase":"x","done":1,"total":2,"percent":50.0,"新字段":"值"}"#,
        )
        .unwrap();
        assert!(matches!(
            e,
            CliEvent::Progress {
                done: 1,
                total: 2,
                ..
            }
        ));
    }
}
