// SPDX-License-Identifier: GPL-3.0-or-later
//! SUPes 转换/编码命令行的可嵌入入口。
//!
//! `supes` 二进制只是这里的薄壳；SubVox 的内部工作进程也复用同一入口，
//! 参数解析、进度协议、失败收尾因而只有一份。

use crate::{cli, convert, progress};

use anyhow::{Result, bail};
use clap::Parser;
use std::process::ExitCode;
use std::time::Instant;

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// 真实进程入口。
pub fn entry() -> ExitCode {
    entry_from(std::env::args_os())
}

/// 可嵌入入口：`args` 与进程 argv 同形，argv[0] 只用于帮助文本显示。
pub fn entry_from<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let args = cli::Cli::parse_from(args);
    run_entry(&args)
}

/// 已解析参数的执行入口。分离出来是为了统一 CLI 将来做外包装时不必再解析一次。
pub fn run_entry(args: &cli::Cli) -> ExitCode {
    let Some(pmode) = progress::ProgressMode::parse(&args.progress) else {
        eprintln!(
            "无法识别的 --progress 取值 \"{}\"，可选：auto / bar / json / none",
            args.progress
        );
        return ExitCode::from(2);
    };
    let level = if args.verbose {
        log::LevelFilter::Debug
    } else if args.quiet {
        log::LevelFilter::Warn
    } else {
        log::LevelFilter::Info
    };
    progress::init(pmode, level);
    install_panic_hook();

    let outcome = std::panic::catch_unwind(|| run(args));
    match outcome {
        Ok(Ok(())) => {
            progress::reporter().finish(true);
            ExitCode::SUCCESS
        }
        Ok(Err(e)) => {
            log::error!("{e:#}");
            progress::reporter().finish(false);
            ExitCode::FAILURE
        }
        Err(_) => {
            progress::reporter().finish(false);
            ExitCode::from(101)
        }
    }
}

/// 不退出进程的参数解析（GUI 内嵌执行用）。`args` 与 argv 同形。
pub fn try_parse<I, T>(args: I) -> std::result::Result<cli::Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    cli::Cli::try_parse_from(args)
}

/// 在调用方线程内执行已解析的编码/转换任务。
///
/// 这不是 CLI 入口：不安装全局 logger、不把退出码语义带进库调用。调用方负责
/// 初始化 [`crate::progress`]、捕获 panic，并在结束时调用 `reporter().finish`。
pub fn run_direct(args: &cli::Cli) -> Result<()> {
    run(args)
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "未知 panic".into());
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        log::error!("内部错误（程序缺陷，请把这条信息反馈给作者）：{msg} @ {at}");
    }));
}

fn run(args: &cli::Cli) -> Result<()> {
    log::info!(
        "SUPes {} - subtitle renderer, PGS encoder & converter",
        VERSION
    );
    log::info!("作者：LINMENG");

    let start_time = Instant::now();

    if !args.redraw_period.is_finite() || args.redraw_period < 0.0 {
        bail!(
            "--redraw-period 取值无效（{}），应为 0（关闭）或不小于 1 的秒数",
            args.redraw_period
        );
    }
    if args.redraw_period > 0.0 && args.redraw_period < 1.0 {
        bail!(
            "--redraw-period 太小（{}s），建议 5-10 秒；0 表示关闭",
            args.redraw_period
        );
    }
    let tone = convert::tone::ToneRequest::from_args(args)?;
    let split = convert::split::load(args)?;

    match convert::InputKind::detect(&args.input) {
        convert::InputKind::Bdn => convert::bdn::run(args, tone, split.as_ref())?,
        kind => convert::stream::run(args, kind, tone, split.as_ref())?,
    }

    let elapsed = start_time.elapsed();
    log::info!("全部完成，耗时 {:.2}s", elapsed.as_secs_f64());
    Ok(())
}
