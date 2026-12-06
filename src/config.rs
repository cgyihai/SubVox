// SPDX-License-Identifier: GPL-3.0-or-later
//! 配置：便携版放在 exe 旁边的 `subvox.ini`；macOS `.app` 放在用户配置目录。
//!
//! 放在 exe 旁边而不是用户目录：Windows / Linux 便携包整个文件夹拷走就是一套
//! 完整环境，连同深浅色、语言、缩放一起。macOS 的 `.app` 是一个签名包，往
//! `Contents/MacOS` 里写 ini 会破坏包内容；从 bundle 启动时改用
//! `~/Library/Application Support/SubVox/subvox.ini`。
//!
//! 格式是最朴素的 `键=值`，一行一项：配置只有几项，引一个 ini 库不值得，
//! 而且纯文本用户自己也能改。
//!
//! **写的时候只改自己那一个键**：外观设置和 bdnify 的手动 CLI 路径共用这个
//! 文件，整文件覆盖会把别人的键冲掉。
//!
//! exe 所在目录不可写（比如放进了 Program Files）时读写都静默失败，程序照常用
//! 默认值跑——设置记不住，总比起不来好。

use std::path::PathBuf;

/// 配置文件名。
pub const FILE_NAME: &str = "subvox.ini";

/// 配置文件路径：便携版与 exe 同目录；`.app` 写在用户配置目录。
pub fn path() -> PathBuf {
    let exe = std::env::current_exe().ok();
    #[cfg(target_os = "macos")]
    if let Some(bundle_config) = exe
        .as_deref()
        .filter(|exe| inside_app_bundle(exe))
        .and_then(|_| macos_support_dir())
    {
        return bundle_config.join(FILE_NAME);
    }
    exe.and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(FILE_NAME)
}

/// macOS bundle 形式：`.../SubVox.app/Contents/MacOS/subvox`。
#[cfg(target_os = "macos")]
fn inside_app_bundle(exe: &std::path::Path) -> bool {
    exe.ancestors()
        .any(|p| p.extension().is_some_and(|ext| ext == "app"))
}

#[cfg(target_os = "macos")]
fn macos_support_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)?;
    Some(
        home.join("Library")
            .join("Application Support")
            .join("SubVox"),
    )
}

/// 读一个键。空值等于没设置。
pub fn get(key: &str) -> Option<String> {
    read_value(&std::fs::read_to_string(path()).ok()?, key)
}

/// 写一个键，其余的键原样保留。
pub fn set(key: &str, value: &str) {
    let p = path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let _ = std::fs::write(&p, with_value(&text, key, value));
}

fn read_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 把 `key` 的值换成 `value`（没有就追加），其余行一字不动。
fn with_value(text: &str, key: &str, value: &str) -> String {
    let mut out = String::new();
    let mut found = false;
    for line in text.lines() {
        match line.split_once('=') {
            Some((k, _)) if k.trim() == key => {
                if !found {
                    out.push_str(&format!("{key}={value}\n"));
                    found = true;
                }
            }
            _ => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if !found {
        out.push_str(&format!("{key}={value}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_value() {
        let text = "avs_cli=D:\\tools\\bdnify.exe\nother=1\n";
        assert_eq!(
            read_value(text, "avs_cli").as_deref(),
            Some("D:\\tools\\bdnify.exe")
        );
        assert_eq!(read_value(text, "missing"), None);
        // 空值等于没设置，否则会拿着空路径去启动
        assert_eq!(read_value("avs_cli=\n", "avs_cli"), None);
    }

    /// 写一个键不能冲掉别的键——外观设置和 CLI 路径共用这个文件。
    #[test]
    fn test_set_keeps_other_keys() {
        let text = "theme=dark\navs_cli=D:/a.exe\n";
        let out = with_value(text, "theme", "light");
        assert_eq!(read_value(&out, "theme").as_deref(), Some("light"));
        assert_eq!(read_value(&out, "avs_cli").as_deref(), Some("D:/a.exe"));

        let out = with_value(&out, "zoom", "1.25");
        assert_eq!(read_value(&out, "zoom").as_deref(), Some("1.25"));
        assert_eq!(out.matches("theme=").count(), 1);
    }
}
