//! Windows platform calls the CLI needs and `std` does not expose.
//!
//! Three things are needed and none of them is in `std`:
//!
//! * **How large the machine is.** The render services share it, so the memory
//!   budget each may reach before it is replaced is a share of
//!   installed RAM rather than a number guessed in advance.
//!
//! * **How to die quietly.** When a service faults, Windows Error Reporting
//!   pops a modal "已停止工作" box and *keeps the process alive* behind it. Its
//!   stdout pipe therefore never closes, so the parent waits for a reply that
//!   will never come: the render appears to hang at some percentage with no
//!   error, which is exactly what a caller sees today. Turning the dialog off
//!   makes a fault terminate the process, close the pipe, and surface as the
//!   error the parent already knows how to report.
//!
//! * **How to keep scratch out of sight.** A parallel render stages its work in
//!   a directory beside the output, one subdirectory per service. The name
//!   starts with a dot, which hides it on Unix and means nothing on Windows, so
//!   Explorer shows the user a pile of `worker-00`... folders next to their
//!   subtitles for the duration of the render. Marking it hidden is what
//!   actually hides it here.
//!
//! The workspace's `unsafe_code` ban is lifted for this module alone; every
//! call here is a plain Win32 call with no pointer ownership.
#![allow(unsafe_code)]

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
#[cfg(windows)]
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// Physical RAM installed in the machine, in bytes: `MemTotal` from
/// `/proc/meminfo`.
#[cfg(target_os = "linux")]
pub fn total_physical_memory_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// Physical RAM installed in the machine, in bytes: `sysctl hw.memsize`,
/// asked through the command rather than adding a libc binding for one number.
#[cfg(target_os = "macos")]
pub fn total_physical_memory_bytes() -> Option<u64> {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn total_physical_memory_bytes() -> Option<u64> {
    None
}

/// This process's resident memory, in bytes.
///
/// Render services report it after every task, and the parent replaces a
/// service that has outgrown its budget: VSFilterMod never frees a bitmap an
/// image-tag subtitle has loaded, and nothing short of process exit gives that
/// memory back. A platform that answers `None` here therefore never recycles,
/// and a long image-sequence track grows until the allocator kills it -- the
/// crash at 97% this mechanism exists to prevent. Every supported platform
/// answers.
#[cfg(windows)]
pub fn working_set_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `counters` is a correctly sized, initialised struct owned by this
    // frame; `GetCurrentProcess` returns a pseudo-handle that needs no closing.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    (ok != 0).then_some(counters.WorkingSetSize as u64)
}

/// `VmRSS` from `/proc/self/status`.
#[cfg(target_os = "linux")]
pub fn working_set_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// Resident set from `ps`, asked through the command rather than adding a
/// Mach binding for one number. It runs once per task, which lasts seconds, so
/// the cost of a process spawn is noise.
#[cfg(target_os = "macos")]
pub fn working_set_bytes() -> Option<u64> {
    let pid = std::process::id().to_string();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    let kib: u64 = String::from_utf8(out.stdout).ok()?.trim().parse().ok()?;
    Some(kib * 1024)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn working_set_bytes() -> Option<u64> {
    None
}

/// Nothing to hide from outside Windows: there is no Explorer, and renaming to
/// a dotfile would change a path other code is about to use.
#[cfg(not(windows))]
pub fn hide_from_explorer(_path: &Path) {}

/// Outside Windows a faulting process is not held open behind a dialog.
#[cfg(not(windows))]
pub fn die_without_dialogs() {}

/// Physical RAM installed in the machine, in bytes.
#[cfg(windows)]
pub fn total_physical_memory_bytes() -> Option<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `status` is a correctly sized, initialised struct owned by this
    // frame; the call only fills it in.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    (ok != 0).then_some(status.ullTotalPhys)
}

/// Mark a path hidden, so Explorer leaves it out of the user's view.
///
/// Best effort: failing to hide scratch is not a reason to fail a render.
#[cfg(windows)]
pub fn hide_from_explorer(path: &Path) {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call,
    // which only reads it.
    unsafe {
        SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN);
    }
}

/// Stop Windows from holding a faulting process open behind a modal dialog.
///
/// Called by render services, never by the process the user is looking at: a
/// service that faults should die at once so the parent sees a closed pipe and
/// reports it, rather than both processes waiting on a box nobody will click.
#[cfg(windows)]
pub fn die_without_dialogs() {
    // SAFETY: `SetErrorMode` only reads the flags it is given and returns the
    // previous mode, which we have no use for.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This must work, or every service falls back to the floor budget and
    /// rebuilds its renderer far more often than the machine requires.
    #[test]
    fn the_machine_reports_its_memory() {
        let total = total_physical_memory_bytes().expect("physical memory unavailable");
        assert!(total > 256 * 1024 * 1024, "implausible total {total}");
    }
}
