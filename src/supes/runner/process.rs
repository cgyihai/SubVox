// SPDX-License-Identifier: GPL-3.0-or-later
//! 进程内编码执行器。
//!
//! 合并后 SUPes 的编码核心直接链接进 SubVox。这里**不再启动外部 `supes` 子进程**：
//! 参数仍由 `model::options::Options::to_args` 拼出（它也是命令预览的唯一真相源），
//! 随后在后台线程里交给 `supes_core::cli_runner::run_direct`。
//!
//! 进度与日志仍使用核心库的行分隔 JSON 协议，但不再经过 stderr 管道——
//! `supes_core::progress` 把每一条事件直接送进本执行器的通道。界面看到的事件因此
//! 与 CLI 完全一致，而少了一次进程间复制。
//!
//! 终止是协作式的：编码核心没有贯穿每一行的取消参数，GUI 不能像杀子进程那样
//! 立刻把它关掉；`progress::Reporter::inc` 是编码管线最稳定的推进点，在那里检查
//! 取消令牌并以专门的 panic 载荷展开。它由这里捕获并翻译成 `Cancelled`，不会
//! 被当成程序缺陷报告。

use crate::supes::model::options::Options;
use crate::supes::runner::event::{CliEvent, parse_line};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Once};
use supes_core::{cli_runner, progress};

/// 送回界面的消息。
#[derive(Debug)]
pub enum RunMsg {
    JobStart {
        idx: usize,
    },
    JobEvent {
        idx: usize,
        event: CliEvent,
    },
    JobEnd {
        idx: usize,
        outcome: JobOutcome,
        elapsed: f64,
    },
    AllDone,
}

/// 一个文件的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum JobOutcome {
    Ok,
    Cancelled,
    Failed(String),
}

/// 构造一个不弹控制台窗口的 `Command`。
///
/// 编码本身已经进程内化；这个帮助函数仍用于打开系统对话框、读取 `--help` 等
/// 少量确实需要进程的场合。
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

/// 一批任务的执行句柄。
pub struct Runner {
    pub rx: Receiver<RunMsg>,
    cancel: Arc<AtomicBool>,
}

impl Runner {
    /// 顺序执行 `items`（`(任务下标, 输入路径, 输出基路径)`）。
    ///
    /// `exe` 只为兼容旧调用签名保留。执行核心是进程内库调用，与外部 CLI 是否
    /// 存在无关；统一 CLI 仍单独编译给命令行用户。
    pub fn spawn(
        _exe: PathBuf,
        opts: Options,
        items: Vec<(usize, PathBuf, PathBuf)>,
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        static DIRECT_INIT: Once = Once::new();
        DIRECT_INIT.call_once(|| {
            // Trace 只让桥本身不设第二道上限；每个任务再按自己的 -v/-q 调整
            // log::set_max_level。事件出口由 init_direct 固定为 GUI 通道分发器。
            progress::init_direct(log::LevelFilter::Trace);
        });

        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(repaint);
            run_all(&opts, items, &tx, &c2, &repaint);
            let _ = tx.send(RunMsg::AllDone);
            repaint();
        });
        Self { rx, cancel }
    }

    /// 请求终止。当前任务会在编码核心下一次推进进度时协作退出；后续任务不再开始。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Runner {
    /// 关窗时请求还在跑的编码停下来。进程退出不会等后台线程；这个标志主要让
    /// 正常驻留界面时的「终止」语义与旧子进程实现一致。
    fn drop(&mut self) {
        self.cancel();
    }
}

fn run_all(
    opts: &Options,
    items: Vec<(usize, PathBuf, PathBuf)>,
    tx: &Sender<RunMsg>,
    cancel: &Arc<AtomicBool>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    for (idx, input, out_base) in items {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let _ = tx.send(RunMsg::JobStart { idx });
        repaint();
        run_one(opts, idx, &input, &out_base, tx, cancel, repaint);
    }
}

/// 执行一个文件。返回前一定会发送 `JobEnd`。
fn run_one(
    opts: &Options,
    idx: usize,
    input: &Path,
    out_base: &Path,
    tx: &Sender<RunMsg>,
    cancel: &Arc<AtomicBool>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    let started = std::time::Instant::now();
    // 输出目录可能还不存在（用户新建的路径），先建出来——否则核心会在写文件
    // 阶段才失败，白跑一两分钟。
    if let Some(d) = out_base.parent() {
        let _ = std::fs::create_dir_all(d);
    }

    // argv[0] 只是 clap 帮助文本里的程序名；真正的路径从第二个元素开始。
    let mut argv = vec![std::ffi::OsString::from("supes")];
    argv.extend(opts.to_args(input, out_base));
    let parsed = match cli_runner::try_parse(argv) {
        Ok(p) => p,
        Err(e) => {
            send_log(tx, idx, "ERROR", format!("参数无效：{e}"), repaint);
            let _ = tx.send(RunMsg::JobEnd {
                idx,
                outcome: JobOutcome::Failed(format!("参数无效：{e}")),
                elapsed: started.elapsed().as_secs_f64(),
            });
            repaint();
            return;
        }
    };

    log::set_max_level(if parsed.verbose {
        log::LevelFilter::Debug
    } else if parsed.quiet {
        log::LevelFilter::Warn
    } else {
        log::LevelFilter::Info
    });

    // 核心库事件 → 本任务的界面消息。这个转发线程必须实时跑，否则进度会攒到
    // 任务结束才一起出现。
    let (ev_tx, ev_rx) = channel::<String>();
    progress::set_event_sender(Some(ev_tx));
    progress::set_cancel_token(Some(cancel.clone()));
    progress::reporter().restart();
    let forward = {
        let tx = tx.clone();
        let repaint = Arc::clone(repaint);
        std::thread::spawn(move || {
            while let Ok(line) = ev_rx.recv() {
                if let Some(event) = parse_line(&line) {
                    let _ = tx.send(RunMsg::JobEvent { idx, event });
                    repaint();
                }
            }
        })
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cli_runner::run_direct(&parsed)
    }));

    let mut outcome = match result {
        Ok(Ok(())) => JobOutcome::Ok,
        Ok(Err(e)) => {
            let detail = format!("{e:#}");
            log::error!("{detail}");
            JobOutcome::Failed(detail)
        }
        Err(payload)
            if payload
                .downcast_ref::<progress::EncodeCancelled>()
                .is_some() =>
        {
            JobOutcome::Cancelled
        }
        Err(_) => JobOutcome::Failed(
            crate::i18n::t(
                "编码内部错误（详见日志）",
                "Internal encoding error (see log)",
            )
            .to_string(),
        ),
    };
    // 有些路径在取消请求后刚好没有再推进进度；用户既然已经明确终止，不能把
    // 恰好完成的那一瞬显示成正常完成之外的第三态以外的状态。若核心真正成功，
    // 保留 Ok；失败也保留失败原因。
    if cancel.load(Ordering::Relaxed) && outcome == JobOutcome::Ok {
        outcome = JobOutcome::Cancelled;
    }

    progress::reporter().finish(matches!(outcome, JobOutcome::Ok));
    progress::set_event_sender(None);
    progress::set_cancel_token(None);
    // 清掉全局发送端后通道即关闭；等转发线程把最后的 done 也送进界面。
    let _ = forward.join();

    let elapsed = started.elapsed().as_secs_f64();
    let _ = tx.send(RunMsg::JobEnd {
        idx,
        outcome,
        elapsed,
    });
    repaint();
}

fn send_log(
    tx: &Sender<RunMsg>,
    idx: usize,
    level: &str,
    msg: String,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    let _ = tx.send(RunMsg::JobEvent {
        idx,
        event: CliEvent::Log {
            level: level.to_string(),
            msg,
        },
    });
    repaint();
}

/// 在资源管理器 / Finder 里定位一个文件。
///
/// 文件不存在时退而打开它所在的目录——批量跑完想去看产物，目录打开就够了。
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        if path.exists() {
            // explorer 的 /select 必须与路径连成**一个**参数，分开传会被忽略。
            // 用 `OsString` 拼而不是 `format!`：后者要先把路径转成 `String`，
            // 中文名倒是没事，非 Unicode 的名字会被改坏，定位到一个不存在的文件。
            let mut arg = std::ffi::OsString::from("/select,");
            arg.push(path);
            let mut c = Command::new("explorer");
            c.arg(arg);
            let _ = c.spawn();
            return;
        }
        if let Some(d) = path.parent().filter(|d| d.exists()) {
            let _ = Command::new("explorer").arg(d).spawn();
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = Command::new("open");
        if path.exists() {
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
