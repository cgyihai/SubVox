// SPDX-License-Identifier: GPL-3.0-or-later
//! 进程内编码执行器的端到端验证。
//!
//! GUI 不再依赖外部 `supes` 二进制：这条测试直接启动 GUI 数据层里的 Runner，
//! 确认核心库事件能实时回来、产物真实落盘。

mod fixture;

use std::path::PathBuf;
use std::time::Duration;
use subvox::supes::model::options::Options;
use subvox::supes::runner::process::{JobOutcome, RunMsg, Runner};

#[test]
fn test_in_process_encoder_produces_events_and_outputs() {
    let dir = std::env::temp_dir().join(format!("subvox-direct-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let xml = fixture::make_bdn(&dir);
    let out_base = dir.join("out");
    let runner = Runner::spawn(
        PathBuf::from("unused-in-process"),
        Options::default(),
        vec![(0, xml, out_base.clone())],
        || {},
    );

    let mut events = 0;
    let mut outcome = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while outcome.is_none() && std::time::Instant::now() < deadline {
        match runner.rx.recv_timeout(Duration::from_secs(1)) {
            Ok(RunMsg::JobEvent { .. }) => events += 1,
            Ok(RunMsg::JobEnd { outcome: o, .. }) => outcome = Some(o),
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    assert_eq!(outcome, Some(JobOutcome::Ok), "进程内编码没有成功");
    assert!(events > 0, "没有收到任何核心库进度/日志事件");
    for ext in ["sup", "pes", "pes.mui"] {
        let p = out_base.with_extension(ext);
        assert!(
            p.is_file() && std::fs::metadata(&p).unwrap().len() > 0,
            "{} 未生成",
            p.display()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
