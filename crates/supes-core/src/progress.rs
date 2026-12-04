// SPDX-License-Identifier: GPL-3.0-or-later
//! 进度与日志上报。
//!
//! 同时服务两类使用者：
//! - **人**：终端里的进度条（`--progress bar`），日志与进度条互不干扰
//! - **程序**（GUI / 脚本）：行分隔 JSON（`--progress json`），一条流里同时
//!   拿到进度、阶段切换与全部日志，逐行 `JSON.parse` 即可
//!
//! 所有输出走 **stderr**，stdout 保持干净。
//!
//! ## JSON 事件格式（每行一个对象，均含 `type` 字段）
//!
//! ```json
//! {"type":"phase","phase":"preanalyze","label":"预分析事件","state":"begin","total":11215}
//! {"type":"progress","phase":"preanalyze","done":5843,"total":11215,"percent":52.1,"elapsed":4.8,"eta":4.4}
//! {"type":"phase","phase":"preanalyze","state":"end","elapsed":9.2}
//! {"type":"log","level":"INFO","msg":"划分为 1044 个 Epoch"}
//! {"type":"done","ok":true,"elapsed":140.2}
//! ```

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// 进度输出模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressMode {
    /// 自动：stderr 是终端则用进度条，否则关闭（管道/重定向场景）。
    Auto,
    /// 终端进度条。
    Bar,
    /// 行分隔 JSON（供 GUI / 脚本读取）。
    Json,
    /// 关闭。
    None,
}

impl ProgressMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "bar" => Some(Self::Bar),
            "json" => Some(Self::Json),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    fn resolve(self) -> Self {
        match self {
            Self::Auto => {
                if std::io::stderr().is_terminal() {
                    Self::Bar
                } else {
                    Self::None
                }
            }
            other => other,
        }
    }
}

struct Phase {
    key: &'static str,
    label: String,
    total: usize,
    start: Instant,
}

/// 全局上报器。日志与进度共用，保证进度条不被日志打断。
pub struct Reporter {
    mode: ProgressMode,
    started: Mutex<Instant>,
    phase: Mutex<Option<Phase>>,
    done: AtomicUsize,
    /// 上次绘制时刻（自 `started` 起的毫秒），用于节流。
    last_draw_ms: AtomicU64,
    /// 终端上当前是否有一条未换行的进度条。
    bar_on_screen: AtomicBool,
    /// JSON 事件的出口。CLI 写 stderr；嵌入 GUI 时送往界面的事件通道。
    emit: Box<dyn Fn(&str) + Send + Sync>,
}

static REPORTER: OnceLock<&'static Reporter> = OnceLock::new();

/// 取锁时无视"中毒"。某个工作线程 panic 时若恰好持有阶段锁，标准库会把锁
/// 标成中毒，此后每一次 `lock().unwrap()` 都跟着 panic——包括 main 里收尾用的
/// 那一次，于是本该报出的错误信息反被一串连锁 panic 淹没。阶段信息只是进度
/// 显示用的，里面的数据不会因为中途 panic 变得不可用。
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 取全局上报器（未初始化时返回关闭态的静态实例）。
pub fn reporter() -> &'static Reporter {
    REPORTER.get().copied().unwrap_or_else(|| {
        static OFF: OnceLock<Reporter> = OnceLock::new();
        OFF.get_or_init(|| Reporter::new(ProgressMode::None))
    })
}

impl Reporter {
    fn new(mode: ProgressMode) -> Self {
        Self::with_emitter(
            mode,
            Box::new(|line| {
                let mut err = std::io::stderr().lock();
                let _ = writeln!(err, "{}", line);
                let _ = err.flush();
            }),
        )
    }

    fn with_emitter(mode: ProgressMode, emit: Box<dyn Fn(&str) + Send + Sync>) -> Self {
        Self {
            mode,
            started: Mutex::new(Instant::now()),
            phase: Mutex::new(None),
            done: AtomicUsize::new(0),
            last_draw_ms: AtomicU64::new(0),
            bar_on_screen: AtomicBool::new(false),
            emit,
        }
    }

    /// 重新开始一次独立任务的总计时（GUI 在同一进程内顺序跑多个任务）。
    pub fn restart(&self) {
        *lock(&self.started) = Instant::now();
        self.done.store(0, Ordering::Relaxed);
        self.last_draw_ms.store(0, Ordering::Relaxed);
    }

    /// 开始一个阶段。`key` 供程序识别，`label` 供人阅读。
    pub fn begin(&self, key: &'static str, label: impl Into<String>, total: usize) {
        let label = label.into();
        self.clear_bar();
        self.done.store(0, Ordering::Relaxed);
        self.last_draw_ms.store(0, Ordering::Relaxed);
        match self.mode {
            ProgressMode::Json => self.emit_json(&format!(
                r#"{{"type":"phase","phase":"{}","label":"{}","state":"begin","total":{}}}"#,
                key,
                json_escape(&label),
                total
            )),
            ProgressMode::Bar => {}
            _ => {}
        }
        *lock(&self.phase) = Some(Phase {
            key,
            label,
            total,
            start: Instant::now(),
        });
        self.draw(true);
    }

    /// 完成计数 +n（可从多个线程调用）。
    pub fn inc(&self, n: usize) {
        // GUI 内嵌执行没有"杀子进程"可用；进度计数是编码管线最稳定的协作点。
        // panic_any 由直接调用方 catch，不会作为缺陷报告出来。
        if cancellation_requested() {
            std::panic::panic_any(EncodeCancelled);
        }
        self.done.fetch_add(n, Ordering::Relaxed);
        self.draw(false);
    }

    /// 结束当前阶段。
    pub fn end(&self) {
        let ph = lock(&self.phase).take();
        let Some(ph) = ph else { return };
        let elapsed = ph.start.elapsed().as_secs_f64();
        match self.mode {
            ProgressMode::Bar => {
                self.clear_bar();
            }
            ProgressMode::Json => self.emit_json(&format!(
                r#"{{"type":"phase","phase":"{}","state":"end","elapsed":{:.2}}}"#,
                ph.key, elapsed
            )),
            _ => {}
        }
    }

    /// 全部完成。
    pub fn finish(&self, ok: bool) {
        self.clear_bar();
        if self.mode == ProgressMode::Json {
            self.emit_json(&format!(
                r#"{{"type":"done","ok":{},"elapsed":{:.2}}}"#,
                ok,
                lock(&self.started).elapsed().as_secs_f64()
            ));
        }
    }

    /// 输出一条日志（由日志桥接调用）。
    fn write_log(&self, level: log::Level, msg: &str) {
        match self.mode {
            ProgressMode::Json => {
                self.emit_json(&format!(
                    r#"{{"type":"log","level":"{}","msg":"{}"}}"#,
                    level,
                    json_escape(msg)
                ));
            }
            _ => {
                // 先清掉进度条那一行，打完日志再把进度条画回来
                self.clear_bar();
                let tag = match level {
                    log::Level::Error => "[错误]",
                    log::Level::Warn => "[警告]",
                    log::Level::Info => "[信息]",
                    log::Level::Debug => "[调试]",
                    log::Level::Trace => "[追踪]",
                };
                let mut err = std::io::stderr().lock();
                let _ = writeln!(err, "{} {}", tag, msg);
                let _ = err.flush();
                drop(err);
                self.draw(true);
            }
        }
    }

    /// 绘制进度（`force` 跳过节流）。
    fn draw(&self, force: bool) {
        if self.mode == ProgressMode::None {
            return;
        }
        let elapsed_ms = lock(&self.started).elapsed().as_millis() as u64;
        if !force {
            let last = self.last_draw_ms.load(Ordering::Relaxed);
            // 节流：终端 100ms、JSON 250ms，避免刷屏与 IO 抢占
            let interval = if self.mode == ProgressMode::Json {
                250
            } else {
                100
            };
            if elapsed_ms < last + interval {
                return;
            }
            if self
                .last_draw_ms
                .compare_exchange(last, elapsed_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                return; // 其他线程正在画
            }
        } else {
            self.last_draw_ms.store(elapsed_ms, Ordering::Relaxed);
        }

        let guard = lock(&self.phase);
        let Some(ph) = guard.as_ref() else { return };
        let done = self.done.load(Ordering::Relaxed).min(ph.total);
        let total = ph.total.max(1);
        let pct = done as f64 * 100.0 / total as f64;
        let el = ph.start.elapsed().as_secs_f64();
        let eta = if done > 0 && done < total {
            el / done as f64 * (total - done) as f64
        } else {
            0.0
        };

        match self.mode {
            ProgressMode::Json => {
                self.emit_json(&format!(
                    r#"{{"type":"progress","phase":"{}","done":{},"total":{},"percent":{:.1},"elapsed":{:.2},"eta":{:.2}}}"#,
                    ph.key, done, ph.total, pct, el, eta
                ));
            }
            ProgressMode::Bar => {
                const W: usize = 28;
                let filled = (pct / 100.0 * W as f64).round() as usize;
                let bar: String = "█".repeat(filled) + &"░".repeat(W - filled);
                let rate = if el > 0.0 { done as f64 / el } else { 0.0 };
                let line = format!(
                    "\r{:<12} [{}] {:>5.1}%  {}/{}  {:.0}/s  剩余 {}",
                    ph.label,
                    bar,
                    pct,
                    done,
                    ph.total,
                    rate,
                    fmt_dur(eta)
                );
                let mut err = std::io::stderr().lock();
                let _ = write!(err, "{}\x1b[K", line);
                let _ = err.flush();
                self.bar_on_screen.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// 抹掉终端上那条进度条（若有）。
    fn clear_bar(&self) {
        if self.mode == ProgressMode::Bar && self.bar_on_screen.swap(false, Ordering::Relaxed) {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[K");
            let _ = err.flush();
        }
    }

    fn emit_json(&self, line: &str) {
        (self.emit)(line);
    }
}

fn fmt_dur(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "--:--".into();
    }
    let s = secs.round() as u64;
    format!("{:02}:{:02}", s / 60, s % 60)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// GUI 请求终止编码时使用的协作式取消标记。
///
/// 它不是程序缺陷；`catch_unwind` 一侧按载荷类型识别它， panic 钩子因此保持安静。
pub struct EncodeCancelled;

static DIRECT_EVENTS: Mutex<Option<Sender<String>>> = Mutex::new(None);
static CANCEL_TOKEN: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn lock_ignore_poison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 更换 GUI 当前接收编码事件的通道。一次只跑一个编码任务；任务之间替换通道即可。
pub fn set_event_sender(tx: Option<Sender<String>>) {
    *lock_ignore_poison(&DIRECT_EVENTS) = tx;
}

/// 设置 / 清除当前内嵌编码任务的取消令牌。
pub fn set_cancel_token(token: Option<Arc<AtomicBool>>) {
    *lock_ignore_poison(&CANCEL_TOKEN) = token;
}

fn cancellation_requested() -> bool {
    lock_ignore_poison(&CANCEL_TOKEN)
        .as_ref()
        .is_some_and(|t| t.load(Ordering::Relaxed))
}

/// panic 钩子：协作式取消不是崩溃，交给调用方收尾；其它 panic 仍走原来的默认钩子。
pub fn install_direct_panic_hook() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<EncodeCancelled>().is_none() {
                previous(info);
            }
        }));
    });
}

/// 初始化进程内嵌执行所需的 JSON 上报。事件不再写 stderr，而是发给 GUI 注册的通道。
///
/// `log` 的全局 logger 一个进程只能装一次；GUI 在第一次启动编码任务时调用本函数，
/// 之后每个任务只更换 [`set_event_sender`] 与日志级别。
pub fn init_direct(level: log::LevelFilter) {
    let rep: &'static Reporter = Box::leak(Box::new(Reporter::with_emitter(
        ProgressMode::Json,
        Box::new(|line| {
            let tx = lock_ignore_poison(&DIRECT_EVENTS).clone();
            if let Some(tx) = tx {
                let _ = tx.send(line.to_string());
            }
        }),
    )));
    let _ = REPORTER.set(rep);
    let logger: &'static LoggerBridge = Box::leak(Box::new(LoggerBridge {
        // 让 log::set_max_level 做逐任务过滤；桥本身不加第二道固定上限。
        level: log::LevelFilter::Trace,
    }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
    install_direct_panic_hook();
}

/// 日志桥接：把 `log` 宏的记录交给上报器统一输出。
struct LoggerBridge {
    level: log::LevelFilter,
}

impl log::Log for LoggerBridge {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.level
    }
    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        reporter().write_log(record.level(), &record.args().to_string());
    }
    fn flush(&self) {
        let _ = std::io::stderr().flush();
    }
}

/// 初始化日志与进度上报（进程内只应调用一次）。
pub fn init(mode: ProgressMode, level: log::LevelFilter) {
    let resolved = mode.resolve();
    let rep: &'static Reporter = Box::leak(Box::new(Reporter::new(resolved)));
    let _ = REPORTER.set(rep);
    let logger: &'static LoggerBridge = Box::leak(Box::new(LoggerBridge { level }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mode_parse() {
        assert_eq!(ProgressMode::parse("bar"), Some(ProgressMode::Bar));
        assert_eq!(ProgressMode::parse("JSON"), Some(ProgressMode::Json));
        assert_eq!(ProgressMode::parse("off"), Some(ProgressMode::None));
        assert_eq!(ProgressMode::parse("nope"), None);
    }

    #[test]
    fn test_json_escape() {
        assert_eq!(json_escape(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(json_escape("行1\n行2"), "行1\\n行2");
    }

    #[test]
    fn test_fmt_dur() {
        assert_eq!(fmt_dur(0.0), "--:--");
        assert_eq!(fmt_dur(65.0), "01:05");
        assert_eq!(fmt_dur(3.4), "00:03");
    }

    #[test]
    fn test_reporter_counts() {
        let r = Reporter::new(ProgressMode::None);
        r.begin("t", "测试", 10);
        r.inc(3);
        r.inc(4);
        assert_eq!(r.done.load(Ordering::Relaxed), 7);
        r.end();
    }
}
