// SPDX-License-Identifier: GPL-3.0-or-later
//! 子进程驱动：启动 CLI、同时读两条流、把事件送回界面。
//!
//! 设计要点：
//! * **一次只跑一个字幕**。CLI 自己已经用多个常驻渲染服务吃满 CPU，GUI 再并发
//!   跑多个文件只会互相抢核，总时长不降反升，日志还会交织成一团。
//! * **stdout 与 stderr 各占一个线程**。CLI 把 JSON 写 stdout、把人读日志写
//!   stderr，两条都是管道。只读一条会让另一条写满管道缓冲区后阻塞，渲染就会卡
//!   死在半路——这是子进程驱动最经典的死法。
//! * 事件经 `mpsc` 送回界面线程，界面只读不阻塞：渲染一部电影要几分钟，这期间
//!   界面必须仍能滚动日志、终止任务。
//! * 终止用**杀进程**而不是设标志位：CLI 是外部程序，没有协作式取消的通道。
//!   CLI 的渲染服务是它自己的子进程，父进程被杀后它们会因为管道关闭而退出。
//! * 两条流都按**字节**读、有损解码，绝不用 `lines()`。`BufRead::lines` 碰到不是
//!   UTF-8 的字节会返回 `Err`，配上 `map_while(Result::ok)` 就是悄悄结束循环、
//!   丢掉读端——CLI 下一次写就撞上关闭的管道，报 `os error 232`，而另一条流的
//!   读取线程还阻塞着，界面就永远停在"渲染中"。VSFilterMod 在 CLI 的渲染服务里
//!   运行、继承了 CLI 的 stderr，它完全可能直接吐 ANSI 字节，所以这不是假想的情况。

use crate::avs::runner::event::{CliEvent, parse_stderr, parse_stdout};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// 用户终止时 `JobEnd.detail` 的取值。界面拿它判断"终止"还是"失败"，
/// 不随界面语言变，显示给人看的文字由界面自己翻译。
pub const CANCELLED: &str = "已终止";

/// 送回界面的消息。
#[derive(Debug)]
pub enum RunMsg {
    /// 第 `idx` 个任务开始了
    JobStart { idx: usize },
    /// 第 `idx` 个任务的一条 CLI 事件
    JobEvent { idx: usize, event: CliEvent },
    /// 第 `idx` 个任务结束
    JobEnd {
        idx: usize,
        ok: bool,
        detail: String,
        elapsed: f64,
    },
    /// 整批结束
    AllDone,
}

/// 构造一个不弹控制台窗口的 `Command`。
///
/// Windows 下从 GUI 进程启动控制台程序会闪一个黑窗口，`CREATE_NO_WINDOW`
/// 抑制它。非 Windows 无此问题。
pub fn command(exe: &Path) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// 一批任务要跑的东西。
#[derive(Debug, Clone)]
pub struct Task {
    pub idx: usize,
    /// 已经拼好的完整参数表（含子命令），来自 [`Options`]。
    pub args: Vec<String>,
}

/// 一批任务的执行句柄。
pub struct Runner {
    pub rx: Receiver<RunMsg>,
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Runner {
    /// 顺序执行 `tasks`。
    pub fn spawn(
        exe: PathBuf,
        tasks: Vec<Task>,
        // 界面需要在事件到达时立刻重绘，否则进度条要等下一次鼠标移动才更新
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let (c2, ch2) = (cancel.clone(), child.clone());
        std::thread::spawn(move || {
            let repaint = Arc::new(repaint);
            for task in tasks {
                if c2.load(Ordering::Relaxed) {
                    break;
                }
                let _ = tx.send(RunMsg::JobStart { idx: task.idx });
                repaint();
                run_one(&exe, &task, &tx, &c2, &ch2, &repaint);
            }
            let _ = tx.send(RunMsg::AllDone);
            repaint();
        });
        Self { rx, cancel, child }
    }

    /// 终止：先置标志（阻止启动后续文件），再杀掉当前子进程。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Ok(mut g) = self.child.lock() {
            if let Some(c) = g.as_mut() {
                let _ = c.kill();
            }
        }
    }
}

/// 逐行读一条流，把每行交给 `on_line`。
///
/// 用 `read_until` 而不是 `lines()`：非 UTF-8 的字节按有损解码顶过去，读取循环
/// 不会因为一行坏字节就提前结束。返回时流才真的到了 EOF。
fn read_lines(stream: impl Read, mut on_line: impl FnMut(&str)) {
    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => return,
            Ok(_) => {
                while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                    buffer.pop();
                }
                on_line(&String::from_utf8_lossy(&buffer));
            }
            Err(_) => return,
        }
    }
}

fn run_one(
    exe: &Path,
    task: &Task,
    tx: &Sender<RunMsg>,
    cancel: &AtomicBool,
    slot: &Mutex<Option<Child>>,
    repaint: &Arc<impl Fn() + Send + Sync + 'static>,
) {
    let started = std::time::Instant::now();

    let mut cmd = command(exe);
    cmd.args(&task.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(RunMsg::JobEnd {
                idx: task.idx,
                ok: false,
                detail: crate::tr!("无法启动 {}：{e}", "Cannot start {}: {e}", exe.display()),
                elapsed: 0.0,
            });
            repaint();
            return;
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    if let Ok(mut g) = slot.lock() {
        *g = Some(child);
    }

    // stderr 交给一个线程，stdout 留在本线程：两条都必须被持续读走，
    // 否则写满管道的那一条会把 CLI 阻塞住。
    let last_error = Arc::new(Mutex::new(String::new()));
    let err_thread = stderr.map(|s| {
        let (tx, idx) = (tx.clone(), task.idx);
        let (repaint, last_error) = (Arc::clone(repaint), Arc::clone(&last_error));
        std::thread::spawn(move || {
            read_lines(s, |line| {
                let Some(ev) = parse_stderr(line) else { return };
                if let CliEvent::Log { level, msg } = &ev {
                    if level == "ERROR" {
                        if let Ok(mut g) = last_error.lock() {
                            *g = msg.clone();
                        }
                    }
                }
                let _ = tx.send(RunMsg::JobEvent { idx, event: ev });
                repaint();
            });
        })
    });

    if let Some(s) = stdout {
        read_lines(s, |line| {
            let Some(ev) = parse_stdout(line) else { return };
            let _ = tx.send(RunMsg::JobEvent {
                idx: task.idx,
                event: ev,
            });
            repaint();
        });
    }
    if let Some(t) = err_thread {
        let _ = t.join();
    }

    // 取回子进程收尸；退出码是最终裁决。
    let status = slot
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .map(|mut c| c.wait());
    let code_ok = matches!(status, Some(Ok(st)) if st.success());
    let cancelled = cancel.load(Ordering::Relaxed);
    let detail = last_error.lock().map(|g| g.clone()).unwrap_or_default();

    let (ok, detail) = if cancelled {
        (false, CANCELLED.to_string())
    } else if code_ok {
        (true, String::new())
    } else if detail.is_empty() {
        (
            false,
            crate::i18n::t("渲染失败（详见日志）", "Rendering failed (see log)").to_string(),
        )
    } else {
        (false, detail)
    };
    let _ = tx.send(RunMsg::JobEnd {
        idx: task.idx,
        ok,
        detail,
        elapsed: started.elapsed().as_secs_f64(),
    });
    repaint();
}

/// 在资源管理器 / Finder 里定位一个路径。
///
/// 文件不存在时退而打开它所在的目录——跑完想去看产物，目录打开就够了。
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        if path.is_dir() {
            let _ = Command::new("explorer").arg(path).spawn();
            return;
        }
        if path.exists() {
            // explorer 的 /select 必须与路径连成**一个**参数，分开传会被忽略
            let _ = Command::new("explorer")
                .arg(format!("/select,{}", path.display()))
                .spawn();
            return;
        }
        if let Some(d) = path.parent().filter(|d| d.exists()) {
            let _ = Command::new("explorer").arg(d).spawn();
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = Command::new("open");
        if path.exists() && !path.is_dir() {
            c.arg("-R");
        }
        let _ = c.arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_dir() {
            Some(path.to_path_buf())
        } else {
            path.parent().map(|d| d.to_path_buf())
        };
        if let Some(t) = target {
            let _ = Command::new("xdg-open").arg(t).spawn();
        }
    }
}

/// 问 CLI 要版本号，用来在状态栏显示"连上了哪一个 CLI"。
///
/// 顺带是一次连通性检查：拿不到版本就说明这个 exe 跑不起来（缺 DLL、架构不
/// 对、被杀软拦了），早说总好过等用户点了"开始"再失败。
pub fn probe_version(exe: &Path) -> Option<String> {
    let out = command(exe).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(text.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::avs::model::options::Options;

    /// 一行坏字节不能让读取循环提前结束。
    ///
    /// 这是真出过的事故：早先用 `lines().map_while(Result::ok)`，当时的渲染宿主
    /// AviSynth 直接吐了 ANSI 字节，读端被丢掉，CLI 下一次写就撞上关闭的管道报
    /// `os error 232`，另一条流的线程还阻塞着，界面永远停在"渲染中"。
    #[test]
    fn test_invalid_utf8_does_not_end_the_stream() {
        let mut data = Vec::new();
        data.extend_from_slice("第一行\n".as_bytes());
        data.extend_from_slice(&[0xB2, 0xE2, 0xCA, 0xD4, b'\n']); // GBK 的“测试”
        data.extend_from_slice("最后一行\n".as_bytes());

        let mut seen = Vec::new();
        read_lines(std::io::Cursor::new(data), |line| {
            seen.push(line.to_string())
        });

        assert_eq!(seen.len(), 3, "坏字节之后的行被吞了：{seen:?}");
        assert_eq!(seen[0], "第一行");
        assert_eq!(seen[2], "最后一行");
        // 坏的那行以替换字符出现，不是消失
        assert!(!seen[1].is_empty());
    }

    /// CRLF 与 LF 都要剥干净，否则日志里每行都拖一个回车符。
    #[test]
    fn test_line_endings_are_stripped() {
        let data = b"alpha\r\nbeta\ngamma".to_vec();
        let mut seen = Vec::new();
        read_lines(std::io::Cursor::new(data), |line| {
            seen.push(line.to_string())
        });
        assert_eq!(seen, vec!["alpha", "beta", "gamma"]);
    }

    /// Runner 执行的参数必须原样来自 Options，中间不能再加工——否则预览框里的
    /// 命令又会和真正跑的那条不一致。
    #[test]
    fn test_task_args_come_straight_from_options() {
        let opts = Options::default();
        let args = opts.to_args(Path::new("a.ass"));
        let task = Task {
            idx: 0,
            args: args.clone(),
        };
        assert_eq!(task.args, args);
        assert_eq!(task.args[0], "render-ass");
    }

    #[test]
    fn test_command_is_built_for_the_given_exe() {
        let c = command(Path::new("some/bdnify.exe"));
        assert_eq!(c.get_program(), std::ffi::OsStr::new("some/bdnify.exe"));
    }
}
