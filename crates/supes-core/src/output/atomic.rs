// SPDX-License-Identifier: GPL-3.0-or-later
//! "写完才出现"的输出文件。
//!
//! 产物先写进同目录下的 `<文件名>.partial`，全部写完、刷到磁盘之后才改名成
//! 正式文件名。
//!
//! 直接往正式文件名里写的问题在于：中途被打断（GUI 里点「终止编码」就是直接
//! 杀进程，磁盘写满、断电同理），留下的是一个**名字完全正确、内容只有一半**的
//! `.sup` / `.pes`。它看起来和成品一模一样，要到封装或上碟机才露馅。改名是
//! 原子操作：正式文件名要么是上一次的完整产物，要么是这一次的完整产物，
//! 不会有第三种状态。
//!
//! 被强杀时 `.partial` 会留在原地——名字本身就说明它是残件，下次运行直接覆盖。

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

pub struct AtomicFile {
    dst: PathBuf,
    tmp: PathBuf,
    /// `None` = 已提交（或已放弃）
    writer: Option<BufWriter<File>>,
}

impl AtomicFile {
    pub fn create(dst: &Path) -> Result<Self> {
        let mut name = dst
            .file_name()
            .with_context(|| format!("输出路径没有文件名: {}", dst.display()))?
            .to_os_string();
        name.push(".partial");
        let tmp = dst.with_file_name(name);
        let file =
            File::create(&tmp).with_context(|| format!("无法创建文件: {}", tmp.display()))?;
        Ok(Self {
            dst: dst.to_path_buf(),
            tmp,
            writer: Some(BufWriter::new(file)),
        })
    }

    /// 刷盘并改名成正式文件名。只有走到这一步，正式文件才会出现（或被替换）。
    pub fn commit(mut self) -> Result<()> {
        let w = self.writer.take().expect("commit 只会调用一次");
        let file = w
            .into_inner()
            .map_err(|e| e.into_error())
            .with_context(|| format!("写入失败: {}", self.tmp.display()))?;
        // 先落盘再改名：否则断电后可能得到"改名生效、数据没到"的空文件
        file.sync_all()
            .with_context(|| format!("刷盘失败: {}", self.tmp.display()))?;
        drop(file);
        std::fs::rename(&self.tmp, &self.dst).with_context(|| {
            format!(
                "无法把 {} 改名为 {}",
                self.tmp.display(),
                self.dst.display()
            )
        })
    }
}

impl Write for AtomicFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writer
            .as_mut()
            .expect("已提交的文件不能再写")
            .write(buf)
    }
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.writer
            .as_mut()
            .expect("已提交的文件不能再写")
            .write_all(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.as_mut().map_or(Ok(()), |w| w.flush())
    }
}

impl Drop for AtomicFile {
    /// 没提交就被丢弃（出错提前返回）：删掉半截的临时文件，正式文件不受影响。
    fn drop(&mut self) {
        if self.writer.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("supes_atomic_{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_file_appears_only_on_commit() {
        let d = dir("commit");
        let dst = d.join("片名.sup");
        let mut f = AtomicFile::create(&dst).unwrap();
        f.write_all(b"PG....").unwrap();
        assert!(!dst.exists(), "提交之前正式文件不该出现");
        f.commit().unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"PG....");
        assert!(
            !d.join("片名.sup.partial").exists(),
            "提交后不该留下临时文件"
        );
    }

    /// 半路放弃（出错返回）时，上一次的完整产物必须原样保留。
    #[test]
    fn test_abandoned_write_keeps_previous_output() {
        let d = dir("abandon");
        let dst = d.join("out.sup");
        std::fs::write(&dst, b"OLD COMPLETE FILE").unwrap();
        {
            let mut f = AtomicFile::create(&dst).unwrap();
            f.write_all(b"half").unwrap();
            // 不 commit，直接丢弃
        }
        assert_eq!(std::fs::read(&dst).unwrap(), b"OLD COMPLETE FILE");
        assert!(!d.join("out.sup.partial").exists());
    }

    #[test]
    fn test_commit_replaces_existing_file() {
        let d = dir("replace");
        let dst = d.join("out.pes");
        std::fs::write(&dst, b"OLD").unwrap();
        let mut f = AtomicFile::create(&dst).unwrap();
        f.write_all(b"NEW").unwrap();
        f.commit().unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"NEW");
    }
}
