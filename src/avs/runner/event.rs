// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI 的 `--log-format json` 协议。
//!
//! 与 SUPes 不同，bdnify 把 **JSON 记录写在 stdout**，把人读的日志和错误
//! 留在 stderr。两条流都要收：进度从 stdout 来，`[error]` 从 stderr 来。
//!
//! stdout 是行分隔 JSON，每行一个对象，都带 `type`：
//!
//! ```text
//! {"type":"plan","total_frames":49,"render_frames":43,"reuse_frames":0,...}
//! {"type":"progress","phase":"render","percent":22,"processed_frames":11,
//!  "total_frames":49,"rendered_frames":11,"reused_frames":0,"skipped_frames":0,
//!  "images":6,"closed_events":5,"fps":149.59,"elapsed_seconds":0.074,"eta_seconds":0.254}
//! {"type":"summary","mode":"dll","workers":1,"tasks":1,...,"output":"out/sub.xml"}
//! {"type":"pgs","mode":"strict","epochs":1,"compliant":true,"errors":0,"warnings":19,...}
//! ```
//!
//! 这里手写一个**极简取值器**而不是引 serde_json：要读的字段固定就那些，且必须
//! 容忍 CLI 将来新增字段。整行认不出来时退回当作日志原样展示——宁可多显示一行，
//! 也不要把用户可能需要的信息吞掉。

/// 从 CLI 收到的一条消息。
#[derive(Debug, Clone, PartialEq)]
pub enum CliEvent {
    /// 时间线计划：渲染 / 复用 / 透明各多少帧。渲染开始前发一次。
    Plan {
        total_frames: u64,
        render_frames: u64,
        reuse_frames: u64,
        transparent_frames: u64,
    },
    /// 阶段内进度。
    Progress {
        phase: String,
        percent: u32,
        processed: u64,
        total: u64,
        images: u64,
        events: u64,
        fps: f64,
        elapsed: f64,
        /// 剩余秒数；CLI 认为无法估计时为 `None`（JSON 里是 `null`）。
        eta: Option<f64>,
    },
    /// 渲染收尾汇总。
    Summary {
        mode: String,
        workers: u64,
        tasks: u64,
        images: u64,
        events: u64,
        total_seconds: f64,
        output: String,
    },
    /// 蓝光流编码结果。
    Pgs {
        mode: String,
        epochs: u64,
        compliant: bool,
        errors: u64,
        warnings: u64,
        sup: String,
        pes: String,
        mui: String,
    },
    /// 蓝光流编码阶段的进度。
    ///
    /// 这一条不来自我们自己的协议，而来自 **PGS 编码器自己的上报**（走 stderr 的
    /// 行分隔 JSON）。渲染结束、XML 与 PNG 全部落盘之后还有几分钟在编码 SUP /
    /// PES+MUI，没有它界面就一动不动，看着像跑完了。
    PgsProgress {
        /// 阶段键：`preanalyze` / `encode` / …。
        key: String,
        /// 阶段中文名，只有 `begin` 那一行带；其余为空，由界面沿用上一次的。
        label: String,
        done: u64,
        total: u64,
    },
    /// 一条日志（stderr 的文本行，或认不出来的 stdout 行）。
    Log { level: String, msg: String },
}

/// 解析 stdout 的一行 JSON。
pub fn parse_stdout(line: &str) -> Option<CliEvent> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    if !t.starts_with('{') {
        return Some(raw(t));
    }
    Some(match field(t, "type").as_deref() {
        Some("plan") => CliEvent::Plan {
            total_frames: uint(t, "total_frames"),
            render_frames: uint(t, "render_frames"),
            reuse_frames: uint(t, "reuse_frames"),
            transparent_frames: uint(t, "transparent_frames"),
        },
        Some("progress") => CliEvent::Progress {
            phase: field(t, "phase").unwrap_or_default(),
            percent: uint(t, "percent") as u32,
            processed: uint(t, "processed_frames"),
            total: uint(t, "total_frames"),
            images: uint(t, "images"),
            events: uint(t, "closed_events"),
            fps: num(t, "fps").unwrap_or(0.0),
            elapsed: num(t, "elapsed_seconds").unwrap_or(0.0),
            // `"eta_seconds":null` 是合法的，别把它当成 0——那会让界面显示
            // "剩余 0 秒"然后一直不结束。
            eta: num(t, "eta_seconds"),
        },
        Some("summary") => CliEvent::Summary {
            mode: field(t, "mode").unwrap_or_default(),
            workers: uint(t, "workers"),
            tasks: uint(t, "tasks"),
            images: uint(t, "images"),
            events: uint(t, "events"),
            total_seconds: num(t, "total_seconds").unwrap_or(0.0),
            output: field(t, "output").unwrap_or_default(),
        },
        Some("pgs") => CliEvent::Pgs {
            mode: field(t, "mode").unwrap_or_default(),
            epochs: uint(t, "epochs"),
            compliant: t.contains("\"compliant\":true"),
            errors: uint(t, "errors"),
            warnings: uint(t, "warnings"),
            sup: field(t, "sup").unwrap_or_default(),
            pes: field(t, "pes").unwrap_or_default(),
            mui: field(t, "mui").unwrap_or_default(),
        },
        _ => raw(t),
    })
}

/// CLI 在渲染前报告 `\1img`～`\4img` 挂图时，找不到的那一行：
/// `[parse] warning: 2 image(s) not found, neither as written nor relative to …`。
/// 返回缺失的张数。
///
/// 这不是普通警告：VSFilterMod 遇到找不到的挂图不会跳过，而是用样式纯色填满
/// 那个图形——片头那种整屏绘图就成了整屏色块。所以界面要把它挂在任务上，
/// 不能只让它淹没在日志里。
pub fn missing_images(msg: &str) -> Option<usize> {
    let rest = msg.trim().strip_prefix("[parse] warning: ")?;
    let (count, tail) = rest.split_once(' ')?;
    tail.starts_with("image(s) not found")
        .then(|| count.parse().ok())
        .flatten()
}

/// 解析 stderr 的一行文本。
///
/// CLI 的人读日志形如 `[parse] ...`、`[error] ...`、`[pgs]   warning: ...`。
/// 级别从这些标记推出来，日志面板据此上色。
pub fn parse_stderr(line: &str) -> Option<CliEvent> {
    let t = line.trim_end();
    if t.trim().is_empty() {
        return None;
    }
    // PGS 编码器把自己的进度与日志按行分隔 JSON 写在 stderr 上。原样塞进日志面板
    // 就是一屏 JSON，所以在这里翻成事件。
    if t.trim_start().starts_with('{') {
        return parse_encoder_json(t.trim());
    }
    let lower = t.to_ascii_lowercase();
    let level = if lower.contains("[error]") || lower.contains(" error:") {
        "ERROR"
    } else if lower.contains("warning:") || lower.contains("[hint]") {
        "WARN"
    } else if lower.contains("restarted at") {
        // 服务按内存预算轮换是正常运转，不是故障，但值得让用户看见。
        "STEP"
    } else {
        "INFO"
    };
    Some(CliEvent::Log {
        level: level.into(),
        msg: t.trim().to_string(),
    })
}

/// PGS 编码器的一行 JSON。认不出来的形状按原样当日志，不吞。
fn parse_encoder_json(t: &str) -> Option<CliEvent> {
    match field(t, "type").as_deref() {
        Some("phase") => {
            // `state:"end"` 没有进度可言，忽略；`begin` 把阶段名和总量带出来
            if field(t, "state").as_deref() != Some("begin") {
                return None;
            }
            Some(CliEvent::PgsProgress {
                key: field(t, "phase").unwrap_or_default(),
                label: field(t, "label").unwrap_or_default(),
                done: 0,
                total: uint(t, "total"),
            })
        }
        Some("progress") => Some(CliEvent::PgsProgress {
            key: field(t, "phase").unwrap_or_default(),
            label: String::new(),
            done: uint(t, "done"),
            total: uint(t, "total"),
        }),
        // 编码器自己的 INFO/WARN——以前一条都到不了界面上
        Some("log") => Some(CliEvent::Log {
            level: field(t, "level").unwrap_or_else(|| "INFO".into()),
            msg: field(t, "msg").unwrap_or_default(),
        }),
        // `done` 是编码器的收尾，我们自己的 `[pgs]` 汇总说得更全，不重复
        Some("done") => None,
        _ => Some(raw(t)),
    }
}

fn raw(t: &str) -> CliEvent {
    CliEvent::Log {
        level: "RAW".into(),
        msg: t.to_string(),
    }
}

/// 取字符串字段 `"key":"value"`，处理 `\" \\ \n \t` 转义。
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

/// 取数值字段 `"key":123.4`。`null` 返回 `None`。
fn num(s: &str, key: &str) -> Option<f64> {
    let pat = format!("\"{key}\":");
    let start = s.find(&pat)? + pat.len();
    let rest = &s[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn uint(s: &str, key: &str) -> u64 {
    num(s, key).filter(|v| *v >= 0.0).unwrap_or(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_missing_images_line_is_recognised() {
        let line = "[parse] warning: 2 image(s) not found, neither as written nor relative to E:/x; \
                    VSFilterMod fills those shapes with the plain style colour instead (often a full-screen block):";
        assert_eq!(missing_images(line), Some(2));
        // 后面逐条列出的路径行、其它警告、汇总行都不算
        assert_eq!(
            missing_images(r"[parse] warning:   \proj\logo\001.png"),
            None
        );
        assert_eq!(
            missing_images("[parse] images: 40 referenced, 38 found"),
            None
        );
        assert_eq!(missing_images("[pgs]   warning: something"), None);
        // 它本身照常按警告上色
        assert!(matches!(parse_stderr(line), Some(CliEvent::Log { level, .. }) if level == "WARN"));
    }

    const PROGRESS: &str = r#"{"type":"progress","phase":"render","percent":22,"processed_frames":11,"total_frames":49,"rendered_frames":11,"reused_frames":0,"skipped_frames":0,"images":6,"closed_events":5,"fps":149.59,"elapsed_seconds":0.074,"eta_seconds":0.254}"#;

    /// PGS 编码器自己的上报走 stderr 的 JSON。原样塞进日志面板就是一屏 JSON，
    /// 所以这里必须翻成事件——渲染完那几分钟的蓝光流编码全靠它才看得见。
    #[test]
    fn test_encoder_json_on_stderr_becomes_progress() {
        let begin = r#"{"type":"phase","phase":"preanalyze","label":"预分析事件","state":"begin","total":11215}"#;
        match parse_stderr(begin) {
            Some(CliEvent::PgsProgress {
                key,
                label,
                done,
                total,
            }) => {
                assert_eq!(key, "preanalyze");
                assert_eq!(label, "预分析事件");
                assert_eq!((done, total), (0, 11215));
            }
            other => panic!("阶段开始没被认出来：{other:?}"),
        }

        let tick = r#"{"type":"progress","phase":"preanalyze","done":5843,"total":11215,"percent":52.1,"elapsed":4.8,"eta":4.4}"#;
        match parse_stderr(tick) {
            // 进度行只带键不带名字，界面沿用上一次的
            Some(CliEvent::PgsProgress {
                key,
                label,
                done,
                total,
            }) => {
                assert_eq!(key, "preanalyze");
                assert!(label.is_empty());
                assert_eq!((done, total), (5843, 11215));
            }
            other => panic!("进度没被认出来：{other:?}"),
        }

        // 编码器自己的日志要当日志，不能当进度
        match parse_stderr(r#"{"type":"log","level":"WARN","msg":"划分为 1044 个 Epoch"}"#) {
            Some(CliEvent::Log { level, msg }) => {
                assert_eq!(level, "WARN");
                assert_eq!(msg, "划分为 1044 个 Epoch");
            }
            other => panic!("日志没被认出来：{other:?}"),
        }

        // 阶段结束与编码器的收尾都不产生事件——我们自己的 [pgs] 汇总说得更全
        assert!(
            parse_stderr(r#"{"type":"phase","phase":"encode","state":"end","elapsed":9.2}"#)
                .is_none()
        );
        assert!(parse_stderr(r#"{"type":"done","ok":true,"elapsed":140.2}"#).is_none());
    }

    /// 认不出来的 JSON 不能被吞掉：宁可在日志里显示成一行原文。
    #[test]
    fn test_unknown_encoder_json_is_kept_as_a_log_line() {
        match parse_stderr(r#"{"type":"什么东西","x":1}"#) {
            Some(CliEvent::Log { level, .. }) => assert_eq!(level, "RAW"),
            other => panic!("不该被吞掉：{other:?}"),
        }
    }

    #[test]
    fn test_progress_fields() {
        match parse_stdout(PROGRESS).unwrap() {
            CliEvent::Progress {
                phase,
                percent,
                processed,
                total,
                images,
                events,
                fps,
                eta,
                ..
            } => {
                assert_eq!(phase, "render");
                assert_eq!((percent, processed, total), (22, 11, 49));
                assert_eq!((images, events), (6, 5));
                assert!((fps - 149.59).abs() < 0.01);
                assert!((eta.unwrap() - 0.254).abs() < 0.001);
            }
            other => panic!("解析成了 {other:?}"),
        }
    }

    /// `eta_seconds` 可以是 null。当成 0 会让界面一直显示"剩余 0 秒"。
    #[test]
    fn test_null_eta_is_unknown_not_zero() {
        let line = r#"{"type":"progress","phase":"render","percent":1,"processed_frames":1,"total_frames":100,"images":0,"closed_events":0,"fps":0.00,"elapsed_seconds":0.001,"eta_seconds":null}"#;
        match parse_stdout(line).unwrap() {
            CliEvent::Progress { eta, .. } => assert_eq!(eta, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn test_plan_summary_and_pgs() {
        match parse_stdout(
            r#"{"type":"plan","total_frames":49,"render_frames":43,"reuse_frames":2,"transparent_frames":4,"parse_seconds":0.000}"#,
        )
        .unwrap()
        {
            CliEvent::Plan {
                total_frames,
                render_frames,
                reuse_frames,
                transparent_frames,
            } => assert_eq!((total_frames, render_frames, reuse_frames, transparent_frames), (49, 43, 2, 4)),
            other => panic!("{other:?}"),
        }

        match parse_stdout(
            r#"{"type":"summary","mode":"parallel","renderer":"dll","workers":8,"tasks":40,"total_frames":49,"rendered_frames":43,"reused_frames":0,"skipped_frames":6,"images":43,"events":43,"total_seconds":0.467,"output":"out/sub.xml"}"#,
        )
        .unwrap()
        {
            CliEvent::Summary { mode, workers, tasks, events, output, .. } => {
                assert_eq!(mode, "parallel");
                assert_eq!((workers, tasks, events), (8, 40, 43));
                assert_eq!(output, "out/sub.xml");
            }
            other => panic!("{other:?}"),
        }

        match parse_stdout(
            r#"{"type":"pgs","mode":"strict","epochs":1,"compliant":true,"errors":0,"warnings":19,"average_bitrate":3703490,"peak_bitrate":23786819,"sup":"a.sup","pes":"a.pes","mui":"a.pes.mui"}"#,
        )
        .unwrap()
        {
            CliEvent::Pgs { mode, compliant, warnings, mui, .. } => {
                assert_eq!(mode, "strict");
                assert!(compliant);
                assert_eq!(warnings, 19);
                assert_eq!(mui, "a.pes.mui");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn test_compliant_false_is_not_read_as_true() {
        let line = r#"{"type":"pgs","mode":"relaxed","epochs":2,"compliant":false,"errors":5,"warnings":1,"sup":"a.sup","pes":"","mui":""}"#;
        match parse_stdout(line).unwrap() {
            CliEvent::Pgs {
                compliant, errors, ..
            } => {
                assert!(!compliant);
                assert_eq!(errors, 5);
            }
            other => panic!("{other:?}"),
        }
    }

    /// 非 JSON 行（panic 回溯等）必须原样保留，不能吞掉。
    #[test]
    fn test_non_json_stdout_is_kept() {
        match parse_stdout("thread 'main' panicked at x.rs:1:1").unwrap() {
            CliEvent::Log { level, msg } => {
                assert_eq!(level, "RAW");
                assert!(msg.contains("panicked"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(parse_stdout("   "), None);
    }

    /// CLI 将来加字段不能把解析打挂。
    #[test]
    fn test_unknown_fields_are_tolerated() {
        let line = r#"{"type":"progress","phase":"x","percent":50,"processed_frames":1,"total_frames":2,"images":0,"closed_events":0,"fps":1.0,"elapsed_seconds":1.0,"eta_seconds":1.0,"新字段":"值"}"#;
        assert!(matches!(
            parse_stdout(line),
            Some(CliEvent::Progress { percent: 50, .. })
        ));
    }

    #[test]
    fn test_stderr_levels() {
        let cases = [
            ("[error] cannot read a.ass", "ERROR"),
            ("[pgs]   error: Epoch 1 DS 2", "ERROR"),
            ("[pgs]   warning: 缓冲区溢出", "WARN"),
            ("[hint] Run 'bdnify --help'", "WARN"),
            ("[parallel] service 3 restarted at 2308 MB", "STEP"),
            ("[parse] 1920x1080 | 8519 Dialogue line(s)", "INFO"),
        ];
        for (line, want) in cases {
            match parse_stderr(line).unwrap() {
                CliEvent::Log { level, .. } => assert_eq!(level, want, "{line}"),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(parse_stderr("  "), None);
    }
}
