// SPDX-License-Identifier: GPL-3.0-or-later
//! 便携部署验证：`subvox`、统一 CLI `supes` 与 `csri/` 渲染器目录放在同一目录即可使用。
//!
//! 这是"拷给别人也能直接跑"的唯一前提。查找逻辑在 `avs::runner::locate` 与
//! `supes::runner::locate`，这里验的是 `dist/` 这份发布目录本身是否自洽。

use std::path::PathBuf;

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

#[test]
fn test_dist_layout_is_self_contained() {
    let dist = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("dist");
    if !dist.join(exe("subvox")).is_file() {
        eprintln!("跳过：dist 里还没有 subvox（release 构建后拷进去即可）");
        return;
    }
    let cli = exe("supes");
    assert!(
        dist.join(&cli).is_file(),
        "dist 里缺少 {cli}——命令行用户将无法使用统一 CLI"
    );
    // 渲染器库：各平台文件名不同（与 CLI 查找的顺序一致）
    let renderers: &[&str] = if cfg!(windows) {
        &["VSFilterMod.dll"]
    } else if cfg!(target_os = "macos") {
        &["vsfiltermod.dylib", "libvsfiltermod.dylib"]
    } else {
        &["vsfiltermod.so", "libvsfiltermod.so"]
    };
    let csri = dist.join("csri");
    assert!(
        renderers.iter().any(|n| csri.join(n).is_file()),
        "dist/csri 里缺少渲染器库 {renderers:?}——字幕渲染会因为找不到渲染器而失败"
    );

    // CLI 确实可执行，且是统一后的 SUPes
    let out = std::process::Command::new(dist.join(&cli))
        .arg("--version")
        .output()
        .unwrap_or_else(|e| panic!("无法执行 dist 里的 {cli}：{e}"));
    let s =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        s.to_lowercase().contains("supes"),
        "{cli} --version 输出不像 SUPes：{}",
        s.trim()
    );
}
