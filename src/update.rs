// SPDX-License-Identifier: GPL-3.0-or-later
//! 后台静默检查 GitHub 更新。
//!
//! 常规 GitHub 桌面软件的做法：启动后在后台线程查询一次 releases/latest，
//! 不弹窗、不打扰；只有发现更新版本时才在界面上露出来——设置齿轮加黄点、
//! 「关于」行出现下载按钮。检查失败（断网、限流）与没有更新一样完全无感。

use std::sync::{Mutex, OnceLock};

/// 发现的新版本：`version` 是不带 v 前缀的版本号，`url` 是 release 页面。
pub struct Update {
    pub version: String,
    pub url: String,
}

fn slot() -> &'static Mutex<Option<Update>> {
    static SLOT: OnceLock<Mutex<Option<Update>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 当前已知有更新时返回版本与链接；未检查完、无更新、检查失败都是 None。
pub fn available() -> Option<(String, String)> {
    let guard = slot().lock().ok()?;
    guard
        .as_ref()
        .map(|update| (update.version.clone(), update.url.clone()))
}

/// 启动后调用一次：后台线程查询 GitHub latest release，完成后唤醒界面重绘。
/// 重复调用只会起一个检查线程。
pub fn spawn(ctx: egui::Context) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            if let Some(update) = check() {
                if let Ok(mut guard) = slot().lock() {
                    *guard = Some(update);
                }
                ctx.request_repaint();
            }
        })
        .ok();
}

/// 用系统默认浏览器打开链接（Windows/macOS/Linux 各自的打开方式）。
pub fn open_url(url: &str) {
    let result = if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    drop(result);
}

fn check() -> Option<Update> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
        html_url: String,
    }
    let release: Release = ureq::get("https://api.github.com/repos/cgyihai/SubVox/releases/latest")
        .set("User-Agent", concat!("SubVox/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call()
        .ok()?
        .into_json()
        .ok()?;
    let latest = release.tag_name.trim_start_matches('v');
    if newer(latest, env!("CARGO_PKG_VERSION")) {
        Some(Update {
            version: latest.to_string(),
            url: release.html_url,
        })
    } else {
        None
    }
}

/// 宽松的三段数字版本比较：pre-release 后缀与缺失段都按零处理，
/// 解析不出来就当作不更新（宁可漏报不可误报）。
fn newer(latest: &str, current: &str) -> bool {
    fn parts(version: &str) -> Option<(u64, u64, u64)> {
        let core = version.split(['-', '+']).next()?;
        let mut fields = core.split('.');
        let mut take = || fields.next()?.parse::<u64>().ok();
        Some((take()?, take().unwrap_or(0), take().unwrap_or(0)))
    }
    match (parts(latest), parts(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn version_comparison() {
        assert!(newer("1.0.1", "1.0.0"));
        assert!(newer("1.1.0", "1.0.9"));
        assert!(newer("2.0.0", "1.99.99"));
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("1.0.0", "1.0.1"));
        assert!(!newer("0.9.9", "1.0.0"));
        assert!(!newer("garbage", "1.0.0"));
        assert!(!newer("1.0.0", "garbage"));
        assert!(newer("1.1", "1.0.9"));
    }
}
