// SPDX-License-Identifier: GPL-3.0-or-later
//! 定位 `bdnify` 可执行文件，以及它旁边的 VSFilterMod 渲染器库
//! （Windows `VSFilterMod.dll`、Linux `vsfiltermod.so`、macOS `vsfiltermod.dylib`）。
//!
//! 渲染器查找顺序：
//! 1. 用户在界面上显式指定的路径
//! 2. 规范的 `csri` 目录：Windows/Linux 在 exe 旁边的 `csri/`，macOS 在
//!    `SubVox.app/Contents/Resources/csri/`
//! 3. 旧版开发布局：动态库直接放 exe 旁边
//!
//! 引擎自身就是 GUI 进程的隐藏副本，不再依赖另一个 CLI exe。

use std::path::{Path, PathBuf};

/// CLI 可执行文件名（带平台扩展名）。
pub const EXE_NAME: &str = if cfg!(windows) { "supes.exe" } else { "supes" };

/// 渲染器库的文件名，按优先顺序；第一个是本平台的规范名。
///
/// 与 CLI 的 `renderer_plugin_names` 保持一致：CLI 默认从自己旁边按这个顺序找，
/// 所以 GUI 判断"CLI 旁边有没有渲染器"也必须用同一张表。
pub const DLL_NAMES: &[&str] = if cfg!(windows) {
    &["VSFilterMod.dll"]
} else if cfg!(target_os = "macos") {
    &["vsfiltermod.dylib", "libvsfiltermod.dylib"]
} else {
    &["vsfiltermod.so", "libvsfiltermod.so"]
};

/// 本平台渲染器库的规范文件名，用于提示文字。
pub const DLL_NAME: &str = DLL_NAMES[0];

/// 渲染器库的扩展名（不带点），用于文件对话框的筛选。
pub const DLL_EXTENSION: &str = if cfg!(windows) {
    "dll"
} else if cfg!(target_os = "macos") {
    "dylib"
} else {
    "so"
};

/// GUI 自身所在目录。
pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 开发期的候选目录：从 GUI 所在目录起，向上若干层找 CLI 的构建产物。
///
/// `cargo run` 时 GUI 在 `SubVox/target/release/`，而 CLI 在
/// `avs2bdnxml/bdnify/target/release/`（旧版工程名 `avs2bdnxml`，CLI 已改名 bdnify）。列出这些候选是为了开发时不必每次
/// 手动指定；发布时第 2 条（同目录）就命中了，这里不会被用到。
#[allow(dead_code)]
fn dev_candidates(base: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let mut dir = Some(base.to_path_buf());
    for _ in 0..4 {
        let Some(d) = dir else { break };
        for rel in [
            "target/release",
            "target/debug",
            "bdnify/target/release",
            "bdnify/target/debug",
            "avs2bdnxml/bdnify/target/release",
            "avs2bdnxml/bdnify/target/debug",
        ] {
            v.push(d.join(rel).join(EXE_NAME));
        }
        dir = d.parent().map(|p| p.to_path_buf());
    }
    v
}

#[allow(dead_code)]
fn from_path_env() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(EXE_NAME))
        .find(|p| p.is_file())
}

/// 找出执行引擎。合并后它就是 GUI 自己：核心库已静态链接进本进程，
/// 渲染时由本 exe 的隐藏副本承担 VSFilterMod 隔离工作进程。
pub fn find_cli(_manual: Option<&Path>) -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// CLI 旁边有没有渲染器库。
///
/// 没有并不阻止启动——用户可以用"渲染器 DLL"那一栏指到别处——但必须提前说，
/// 否则要等 CLI 开跑之后报"找不到渲染器"才知道。
pub fn dll_beside(cli: &Path) -> Option<PathBuf> {
    let dir = cli.parent()?;
    renderer_dirs(dir)
        .into_iter()
        .flat_map(|dir| DLL_NAMES.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

/// 渲染器搜索目录：macOS bundle 的 Resources/csri 优先，其次是通用 csri，
/// 最后兼容旧版 exe 旁直放动态库的开发布局。
fn renderer_dirs(exe_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    if exe_dir.file_name().is_some_and(|name| name == "MacOS") {
        if let Some(contents) = exe_dir
            .parent()
            .filter(|p| p.file_name().is_some_and(|name| name == "Contents"))
        {
            dirs.push(contents.join("Resources").join("csri"));
        }
    }
    dirs.push(exe_dir.join("csri"));
    dirs.push(exe_dir.to_path_buf());
    dirs
}

/// 可供选择的渲染器 DLL。
///
/// 只扫两个目录：CLI 所在目录与 GUI 所在目录。渲染器必须是 64 位的 VSFilterMod，
/// 随便哪个动态库都列出来只会诱导人选错，所以按文件名筛一道
/// （`VSFilterMod.dll`、`VSFilterMod_x64.dll`、`libvsfiltermod.so` 这类）。
///
/// 返回的路径都确实存在，界面据此列下拉项；空表示一个都没找到，那时渲染必然
/// 失败，得早点说。
pub fn dll_candidates(cli: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = cli.and_then(|p| p.parent()) {
        dirs.extend(renderer_dirs(dir));
    }
    let app = app_dir();
    for dir in renderer_dirs(&app) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }

    let mut found: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut here: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && looks_like_renderer(p))
            .collect();
        here.sort();
        for p in here {
            if !found.contains(&p) {
                found.push(p);
            }
        }
    }
    found
}

fn looks_like_renderer(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.ends_with(&format!(".{DLL_EXTENSION}")) && name.contains("vsfilter")
}

/// 读回用户手动指定过的 CLI 路径（`subvox.ini` 里的 `avs_cli`）。
///
/// 配置文件由 [`crate::config`] 统一读写：SubVox 的外观设置也存在同一个文件里，
/// 这里只认自己那一个键，不会把别人的键冲掉。
pub fn load_manual_cli() -> Option<PathBuf> {
    crate::config::get(MANUAL_CLI_KEY).map(PathBuf::from)
}

/// 记住用户手动指定的 CLI 路径。
pub fn save_manual_cli(path: &Path) {
    crate::config::set(MANUAL_CLI_KEY, &path.display().to_string());
}

/// 手动 CLI 路径在 `subvox.ini` 里的键名（沿用旧名，已有的配置照样读得回来）。
const MANUAL_CLI_KEY: &str = "avs_cli";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exe_name_has_the_platform_extension() {
        #[cfg(windows)]
        assert_eq!(EXE_NAME, "supes.exe");
        #[cfg(not(windows))]
        assert_eq!(EXE_NAME, "supes");
    }

    /// 手动指定的路径不存在时不能直接采信，要继续往下找。
    #[test]
    fn test_missing_manual_path_falls_through() {
        let bogus = PathBuf::from("Z:/definitely/not/here/bdnify.exe");
        let found = find_cli(Some(&bogus));
        assert_ne!(found, Some(bogus));
    }

    /// 渲染器下拉只该收本平台的 VSFilterMod，别的库选了必然加载失败。
    #[test]
    fn test_only_vsfiltermod_libraries_are_offered() {
        let ext = DLL_EXTENSION;
        assert!(looks_like_renderer(Path::new(&format!(
            "/x/VSFilterMod.{ext}"
        ))));
        assert!(looks_like_renderer(Path::new(&format!(
            "/x/libvsfiltermod_x64.{ext}"
        ))));
        assert!(!looks_like_renderer(Path::new(&format!(
            "/x/avisynth.{ext}"
        ))));
        assert!(!looks_like_renderer(Path::new("/x/VSFilterMod.txt")));
        // 别的平台的库在这里加载不了，列出来只会误导
        for other in ["dll", "so", "dylib"].into_iter().filter(|e| *e != ext) {
            assert!(!looks_like_renderer(Path::new(&format!(
                "/x/VSFilterMod.{other}"
            ))));
        }
    }

    #[test]
    fn test_canonical_name_is_first_and_has_the_platform_extension() {
        assert_eq!(DLL_NAME, DLL_NAMES[0]);
        assert!(
            DLL_NAMES
                .iter()
                .all(|n| n.ends_with(&format!(".{DLL_EXTENSION}")))
        );
    }

    #[test]
    fn test_dev_candidates_walk_upwards() {
        let v = dev_candidates(Path::new("D:/a/b/c"));
        assert!(
            v.iter()
                .any(|p| p.ends_with(Path::new("target/release").join(EXE_NAME)))
        );
        assert!(v.iter().any(|p| p.to_string_lossy().contains("supes")));
    }
}
