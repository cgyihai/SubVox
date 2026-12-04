// SPDX-License-Identifier: GPL-3.0-or-later
//! SUPes：统一字幕工具命令行。
//!
//! 两种输入共用同一个二进制：
//! * `supes -i a.xml -o out …`：BDN+XML / SUP / PES+MUI 编码与转换（原 SUPes 语法）
//! * `supes render-ass a.ass …`：ASS/SSA/SRT 经 VSFilterMod 渲染为 BDN+XML，并可继续编码 PGS
//!
//! `encode` 只是显式别名；省略它时保持原 SUPes 调用方式兼容。

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if args.len() > 1 {
        let first = args[1].to_string_lossy();
        match first.as_ref() {
            // 渲染与渲染器内部服务仍沿用 bdnify 时代已经验证过的子命令协议。
            "render-ass" | "render" | "bdn-diff" | "internal-dll-server" | "internal-merge" => {
                return subvox_engine::entry_from(args);
            }
            // 显式 encode 只是别名：剥掉这个单词后就是原 SUPes 参数表。
            "encode" => {
                args.remove(1);
                return supes_core::cli_runner::entry_from(args);
            }
            _ => {}
        }
    }
    supes_core::cli_runner::entry_from(args)
}
