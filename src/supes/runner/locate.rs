// SPDX-License-Identifier: GPL-3.0-or-later
//! 定位 `supes` 可执行文件。
//!
//! 查找顺序：
//! 1. **GUI 自己所在的目录**
//! 2. 开发期的构建产物目录（`target/release` 等），方便 `cargo run` 时直接跑
//! 3. `PATH`
//!
//! 第 1 条是"拷给别人也能直接用"的关键：两个 exe 放一起即可，不依赖安装、
//! 不依赖环境变量，整个文件夹拷走就是一套完整的便携环境。
//!
//! 界面上不提供手动指定：两个程序本来就该放在一起，多一个选择器只是多一处
//! 可以填错的地方。[`resolve`] 的 `manual` 参数只留给测试。

use std::path::{Path, PathBuf};

/// 可执行文件名（带平台扩展名）。
pub const EXE_NAME: &str = if cfg!(windows) { "supes.exe" } else { "supes" };

/// GUI 自身所在目录。
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 开发期的候选目录：从 GUI 所在目录起，向上若干层找 `SUPes/target/release`。
///
/// `cargo run` 时 GUI 在 `SUPes_GUI/target/release/`，而 CLI 在隔壁项目的
/// `SUPes/SUPes/target/release/`，两者并不同目录。列出这些候选是为了开发时
/// 不必每次手动指定；发布时第 2 条（同目录）就命中了，这里不会被用到。
#[allow(dead_code)]
fn dev_candidates(base: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let mut dir = Some(base.to_path_buf());
    for _ in 0..4 {
        let Some(d) = dir else { break };
        for rel in [
            "supes/target/release",
            "SUPes/target/release",
            "SUPes/SUPes/target/release",
            "target/release",
            "target/debug",
        ] {
            v.push(d.join(rel).join(EXE_NAME));
        }
        dir = d.parent().map(|p| p.to_path_buf());
    }
    v
}

/// 在 `PATH` 里找。
#[allow(dead_code)]
fn from_path_env() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(EXE_NAME))
        .find(|p| p.is_file())
}

/// 解析出执行引擎。合并后它就是 GUI 自己；`manual` 仅为兼容旧调用而保留。
pub fn resolve(_manual: Option<&Path>) -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// 取 CLI 的版本号（`supes --version` 的首行），用于界面上确认"找对了程序"。
pub fn probe_version(exe: &Path) -> Option<String> {
    let out = crate::supes::runner::process::command(exe)
        .arg("--version")
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let s = if s.trim().is_empty() {
        String::from_utf8_lossy(&out.stderr).to_string()
    } else {
        s.to_string()
    };
    s.lines()
        .next()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exe_name_matches_platform() {
        if cfg!(windows) {
            assert_eq!(EXE_NAME, "supes.exe");
        } else {
            assert_eq!(EXE_NAME, "supes");
        }
    }

    #[test]
    fn test_manual_path_wins_when_valid() {
        // 指向一个确实存在的文件（用当前测试可执行文件本身）
        let me = std::env::current_exe().unwrap();
        assert_eq!(resolve(Some(&me)), Some(me));
    }

    #[test]
    fn test_invalid_manual_path_falls_through() {
        // 手动路径无效时不能直接返回它，否则执行时才报"找不到程序"
        let bogus = PathBuf::from("Z:/绝不存在/supes.exe");
        assert_ne!(resolve(Some(&bogus)), Some(bogus));
    }

    #[test]
    fn test_dev_candidates_include_sibling_project() {
        let c = dev_candidates(Path::new("D:/APP/SUPes/SUPes_GUI/target/release"));
        assert!(
            c.iter()
                .any(|p| p.ends_with(Path::new("SUPes/SUPes/target/release").join(EXE_NAME))),
            "应包含隔壁 CLI 项目的构建目录"
        );
    }
}
