//! Tell the Windows console that our output is UTF-8.
//!
//! Rust string literals are UTF-8 and `eprintln!` writes those bytes straight
//! out, but a Windows console decodes them with its own code page — 936 on a
//! Chinese system. The PGS compliance report the encoder produces is written in
//! Chinese, so without this every one of its messages reaches the user as
//! mojibake (`鏃╀簬` instead of `早于`).
//!
//! The code page is console state, not process state: it outlives us and would
//! then garble the *next* program's non-UTF-8 output. So [`Utf8Output`] restores
//! whatever was there when it is dropped.
//!
//! **The guard stays narrow: only around the PGS report**, the sole non-ASCII
//! output, which runs after every render service has finished. When the
//! renderer was hosted by AviSynth, VSFilterMod resolved the subtitle *path*
//! against the console's code page, and a process-wide guard made it fail with
//! `Can't open` on any non-ASCII path — measured on
//! `D:\APP\bdnify\测试ass\001HDR.ass`. The subtitle now reaches VSFilterMod
//! as bytes, so that failure cannot recur, but there is still no reason for
//! console state to differ while a third-party renderer is running.
//!
//! This module is the one place in the CLI that needs FFI, and it needs two
//! calls that take no pointers and own no memory; the workspace's `unsafe_code`
//! ban is lifted here alone rather than for the crate.
#![allow(unsafe_code)]

#[cfg(windows)]
use windows_sys::Win32::Globalization::CP_UTF8;
#[cfg(windows)]
use windows_sys::Win32::System::Console::{GetConsoleOutputCP, SetConsoleOutputCP};

/// Switches the console to UTF-8 for as long as it is held.
#[derive(Debug)]
pub struct Utf8Output {
    #[cfg_attr(not(windows), allow(dead_code))]
    previous: Option<u32>,
}

/// Terminals outside Windows already take UTF-8; there is nothing to switch.
#[cfg(not(windows))]
impl Utf8Output {
    pub fn install() -> Self {
        Self { previous: None }
    }
}

#[cfg(windows)]
impl Utf8Output {
    /// Switch to UTF-8, remembering the code page to put back.
    ///
    /// Does nothing when there is no console (output redirected to a file or a
    /// pipe), where the bytes are already consumed verbatim, and nothing when
    /// the console is UTF-8 already.
    pub fn install() -> Self {
        // SAFETY: neither call takes or returns a pointer. `GetConsoleOutputCP`
        // returns 0 when the process has no console attached, which is the
        // documented way to detect that case.
        let previous = unsafe {
            let current = GetConsoleOutputCP();
            if current == 0 || current == CP_UTF8 {
                None
            } else if SetConsoleOutputCP(CP_UTF8) == 0 {
                // A console that refuses UTF-8 is not worth failing over: the
                // render is what matters and the log is still readable ASCII.
                None
            } else {
                Some(current)
            }
        };
        Self { previous }
    }
}

#[cfg(windows)]
impl Drop for Utf8Output {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            // SAFETY: as above; `previous` is the code page this console
            // reported moments ago.
            unsafe {
                SetConsoleOutputCP(previous);
            }
        }
    }
}
