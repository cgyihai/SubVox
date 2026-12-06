// SPDX-License-Identifier: GPL-3.0-or-later
//! 后台静默检查 GitHub 更新，以及应用内下载、替换与重启。
//!
//! 常规 GitHub 桌面软件的做法：启动后在后台线程查询一次 releases/latest，
//! 不弹窗、不打扰；只有发现更新版本时才在界面上露出来——设置齿轮加黄点、
//! 「关于」行出现更新按钮。检查失败（断网、限流）与没有更新一样完全无感。
//!
//! 自动替换不能由正在运行的 GUI 自己完成：Windows 会锁住运行中的 exe，macOS
//! 要替换的是整个 `.app` 目录。这里复用当前 exe 的**临时副本**作为更新器——它
//! 与 GUI 是同一个二进制，但以隐藏的 `internal-self-update` 参数启动，只执行文件
//! 替换、启动新版，然后退出；正式发布包因此不需要多带一个 updater.exe。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use subvox::tr;

/// 发现的新版本。
#[derive(Debug, Clone)]
pub struct Update {
    /// 不带 v 前缀的版本号。
    pub version: String,
    /// release 页面（手动下载入口）。
    pub url: String,
    /// 当前平台对应的 GUI zip。
    pub asset_name: String,
    /// zip 的直接下载地址。
    pub asset_url: String,
    /// GitHub 报告的 zip 字节数。
    pub asset_size: u64,
    /// GitHub 资产摘要（通常是 `sha256:…`；旧 API/代理可能没有）。
    pub asset_digest: Option<String>,
}

fn slot() -> &'static Mutex<Option<Update>> {
    static SLOT: OnceLock<Mutex<Option<Update>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 当前已知有更新时返回更新信息；未检查完、无更新、检查失败都是 None。
pub fn available() -> Option<Update> {
    slot().lock().ok()?.as_ref().cloned()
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
        #[serde(default)]
        assets: Vec<Asset>,
    }
    #[derive(serde::Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        digest: Option<String>,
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
    if !newer(latest, env!("CARGO_PKG_VERSION")) {
        return None;
    }
    let asset_name = gui_asset_name()?;
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == asset_name)?;
    Some(Update {
        version: latest.to_string(),
        url: release.html_url,
        asset_name,
        asset_url: asset.browser_download_url,
        asset_size: asset.size,
        asset_digest: asset.digest,
    })
}

/// 当前平台在 release 里对应的 GUI 包名。发行矩阵之外的架构不假装能更新。
fn gui_asset_name() -> Option<String> {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        return None;
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        return None;
    };
    Some(format!("SubVox-GUI-{os}-{arch}.zip"))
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

// ---------------------------------------------------------------------------
// 应用内下载与暂存
// ---------------------------------------------------------------------------

/// 下载/暂存阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Downloading,
    Verifying,
    Extracting,
    /// 已经下载并解压完，下一次界面帧会启动外部更新器并退出本程序。
    Ready,
    Failed,
    Cancelled,
}

/// 给界面看的瞬时状态。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub stage: Stage,
    pub downloaded: u64,
    pub total: u64,
    pub error: String,
}

impl Snapshot {
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.downloaded as f32 / self.total as f32).clamp(0.0, 1.0))
    }
}

#[derive(Debug, Clone)]
enum Payload {
    /// Windows/Linux 便携目录：zip 根下就是 exe、csri/、说明文档。
    Portable { root: PathBuf, exe_name: String },
    /// macOS：zip 根下的 `.app`，替换用户机器上整个同名 bundle。
    Bundle { app: PathBuf },
}

struct State {
    stage: Stage,
    downloaded: u64,
    total: u64,
    error: String,
    payload: Option<Payload>,
}

impl State {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            stage: self.stage,
            downloaded: self.downloaded,
            total: self.total,
            error: self.error.clone(),
        }
    }
}

/// 一次应用内更新下载。界面持有它轮询进度；后台线程持有另一份引用写状态。
pub struct Download {
    pub update: Update,
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
}

impl Download {
    /// 开始下载。下载只由用户点击触发，不在后台自动进行。
    pub fn start(update: Update) -> Self {
        let state = Arc::new(Mutex::new(State {
            stage: Stage::Downloading,
            downloaded: 0,
            total: update.asset_size,
            error: String::new(),
            payload: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_cancel = Arc::clone(&cancel);
        let thread_update = update.clone();
        let spawned = std::thread::Builder::new()
            .name("update-download".into())
            .spawn(move || download_and_stage(thread_update, thread_state, thread_cancel));
        if spawned.is_err()
            && let Ok(mut state) = state.lock()
        {
            state.stage = Stage::Failed;
            state.error =
                tr!("无法启动下载线程", "Could not start the download thread").to_string();
        }
        Self {
            update,
            state,
            cancel,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .map(|state| state.snapshot())
            .unwrap_or(Snapshot {
                stage: Stage::Failed,
                downloaded: 0,
                total: self.update.asset_size,
                error: tr!("更新状态不可用", "Update state is unavailable").to_string(),
            })
    }

    /// 取消仍在进行的下载；已经 Ready 时无效（界面随即会退出）。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Ok(mut state) = self.state.lock()
            && matches!(
                state.stage,
                Stage::Downloading | Stage::Verifying | Stage::Extracting
            )
        {
            state.stage = Stage::Cancelled;
        }
    }

    /// 启动临时更新器。调用成功后 GUI 必须立刻退出；失败会把状态置为 Failed。
    pub fn launch(&self) -> Result<(), String> {
        let payload = {
            let state = self
                .state
                .lock()
                .map_err(|_| tr!("更新状态不可用", "Update state is unavailable").to_string())?;
            if state.stage != Stage::Ready {
                return Err(
                    tr!("更新文件还没有准备好", "The update files are not ready yet").into(),
                );
            }
            state.payload.clone().ok_or_else(|| {
                tr!("更新文件还没有准备好", "The update files are not ready yet").to_string()
            })?
        };
        match spawn_helper(payload) {
            Ok(()) => Ok(()),
            Err(err) => {
                if let Ok(mut state) = self.state.lock() {
                    state.stage = Stage::Failed;
                    state.error = err.clone();
                }
                Err(err)
            }
        }
    }
}

fn download_and_stage(update: Update, state: Arc<Mutex<State>>, cancel: Arc<AtomicBool>) {
    let mut work: Option<PathBuf> = None;
    let result = (|| -> Result<Payload, String> {
        let dir = unique_temp_dir("subvox-update")?;
        work = Some(dir.clone());
        let zip_path = dir.join("download.zip");
        let unpack = dir.join("unpacked");
        std::fs::create_dir_all(&unpack).map_err(err_string)?;
        download_zip(&update, &zip_path, &state, &cancel)?;
        set_stage(&state, Stage::Verifying);
        verify_zip(&update, &zip_path)?;
        set_stage(&state, Stage::Extracting);
        let file = std::fs::File::open(&zip_path).map_err(err_string)?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| {
            format!(
                "{}: {e}",
                tr!("更新包无法读取", "Could not read the update package")
            )
        })?;
        archive.extract(&unpack).map_err(|e| {
            format!(
                "{}: {e}",
                tr!("更新包解压失败", "Could not extract the update package")
            )
        })?;
        validate_payload(&unpack)
    })();

    let cancelled = cancel.load(Ordering::Relaxed);
    if let Ok(mut state) = state.lock() {
        match result {
            Ok(payload) if !cancelled => {
                state.payload = Some(payload);
                state.stage = Stage::Ready;
                return;
            }
            Ok(_) => state.stage = Stage::Cancelled,
            Err(err) if cancelled || err.is_empty() => state.stage = Stage::Cancelled,
            Err(err) => {
                state.stage = Stage::Failed;
                state.error = err;
            }
        }
    }
    // 没进入 Ready 的暂存目录不再有用了；Ready 的目录要留给更新器。
    if let Some(work) = work {
        let _ = std::fs::remove_dir_all(work);
    }
}

fn set_stage(state: &Arc<Mutex<State>>, stage: Stage) {
    if let Ok(mut state) = state.lock()
        && !matches!(state.stage, Stage::Cancelled | Stage::Failed)
    {
        state.stage = stage;
    }
}

fn set_progress(state: &Arc<Mutex<State>>, downloaded: u64) {
    if let Ok(mut state) = state.lock() {
        state.downloaded = downloaded;
    }
}

fn download_zip(
    update: &Update,
    zip_path: &Path,
    state: &Arc<Mutex<State>>,
    cancel: &Arc<AtomicBool>,
) -> Result<(), String> {
    // 不能用 ureq 的整体 timeout：慢网用户下载整个 zip 可能超过一两分钟。
    // 这里限制的是连接与单次读写的无响应时间，不限制总下载时长。
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(10))
        .timeout_read(std::time::Duration::from_secs(30))
        .timeout_write(std::time::Duration::from_secs(30))
        .build();
    let response = agent
        .get(&update.asset_url)
        .set("User-Agent", concat!("SubVox/", env!("CARGO_PKG_VERSION")))
        .set("Accept", "application/octet-stream")
        .call()
        .map_err(|e| {
            format!(
                "{}: {e}",
                tr!("下载更新失败", "Could not download the update")
            )
        })?;
    let mut reader = response.into_reader();
    let mut output = std::io::BufWriter::new(std::fs::File::create(zip_path).map_err(|e| {
        format!(
            "{}: {e}",
            tr!("无法创建更新缓存", "Could not create the update cache")
        )
    })?);
    let mut downloaded = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(String::new());
        }
        let n = reader.read(&mut buffer).map_err(|e| {
            format!(
                "{}: {e}",
                tr!("下载更新失败", "Could not download the update")
            )
        })?;
        if n == 0 {
            break;
        }
        output.write_all(&buffer[..n]).map_err(|e| {
            format!(
                "{}: {e}",
                tr!("无法写入更新缓存", "Could not write the update cache")
            )
        })?;
        downloaded += n as u64;
        set_progress(state, downloaded);
    }
    output.flush().map_err(|e| {
        format!(
            "{}: {e}",
            tr!("无法写入更新缓存", "Could not write the update cache")
        )
    })?;
    if update.asset_size > 0 && downloaded != update.asset_size {
        return Err(tr!(
            "更新包下载不完整（{downloaded}/{total} 字节）",
            "Incomplete update download ({downloaded}/{total} bytes)",
            downloaded = downloaded,
            total = update.asset_size
        )
        .to_string());
    }
    Ok(())
}

fn verify_zip(update: &Update, zip_path: &Path) -> Result<(), String> {
    let Some(digest) = update.asset_digest.as_deref() else {
        return Ok(());
    };
    let Some(expected) = digest.strip_prefix("sha256:") else {
        return Ok(());
    };
    use sha2::{Digest, Sha256};
    let mut input = std::io::BufReader::new(std::fs::File::open(zip_path).map_err(|e| {
        format!(
            "{}: {e}",
            tr!("更新包无法读取", "Could not read the update package")
        )
    })?);
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let n = input.read(&mut buffer).map_err(|e| {
            format!(
                "{}: {e}",
                tr!("更新包无法读取", "Could not read the update package")
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        return Err(tr!(
            "更新包校验失败，请重新下载",
            "The update package failed integrity verification; please download it again"
        )
        .to_string());
    }
    Ok(())
}

fn validate_payload(unpack: &Path) -> Result<Payload, String> {
    if cfg!(target_os = "macos") {
        let app = std::fs::read_dir(unpack)
            .map_err(err_string)?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.is_dir() && path.extension().is_some_and(|ext| ext == "app"))
            .ok_or_else(|| {
                tr!(
                    "更新包里找不到 SubVox.app",
                    "SubVox.app was not found in the update package"
                )
                .to_string()
            })?;
        if !app.join("Contents/MacOS/subvox").is_file() {
            return Err(tr!(
                "更新包里的 SubVox.app 不完整",
                "SubVox.app in the update package is incomplete"
            )
            .into());
        }
        return Ok(Payload::Bundle { app });
    }

    let exe_name = if cfg!(windows) {
        "subvox.exe"
    } else {
        "subvox"
    };
    if !unpack.join(exe_name).is_file() {
        return Err(tr!(
            "更新包里找不到主程序",
            "The application executable was not found in the update package"
        )
        .to_string());
    }
    if !unpack.join("csri").is_dir() {
        return Err(tr!(
            "更新包里找不到 csri 渲染器目录",
            "The csri renderer folder was not found in the update package"
        )
        .to_string());
    }
    Ok(Payload::Portable {
        root: unpack.to_path_buf(),
        exe_name: exe_name.to_string(),
    })
}

fn err_string(e: std::io::Error) -> String {
    e.to_string()
}

fn unique_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(err_string)?;
    Ok(dir)
}

// ---------------------------------------------------------------------------
// 外部更新器（仍是同一个 exe 的临时副本）
// ---------------------------------------------------------------------------

/// 隐藏的更新器进程入口。正常用户参数永远走不到这里。
pub fn helper_entry() -> Option<std::process::ExitCode> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).and_then(|arg| arg.to_str()) != Some("internal-self-update") {
        return None;
    }
    let result = run_helper(&args[2..]);
    match &result {
        Ok(()) => helper_log("update finished"),
        Err(err) => helper_log(&format!("update failed: {err}")),
    }
    Some(if result.is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

fn spawn_helper(payload: Payload) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| {
        format!(
            "{}: {e}",
            tr!(
                "找不到当前程序路径",
                "Could not locate the current executable"
            )
        )
    })?;
    let helper_dir = unique_temp_dir("subvox-update-helper")?;
    let helper_name = if cfg!(windows) {
        "subvox-update-helper.exe"
    } else {
        "subvox-update-helper"
    };
    let helper = helper_dir.join(helper_name);
    std::fs::copy(&current, &helper).map_err(|e| {
        format!(
            "{}: {e}",
            tr!("无法准备更新器", "Could not prepare the updater")
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755));
    }

    let mut command = std::process::Command::new(&helper);
    command.arg("internal-self-update");
    match payload {
        Payload::Portable { root, exe_name } => {
            let install = current.parent().ok_or_else(|| {
                tr!(
                    "找不到程序安装目录",
                    "Could not locate the installation folder"
                )
                .to_string()
            })?;
            ensure_writable_dir(install)?;
            command.arg("portable").arg(root).arg(install).arg(exe_name);
        }
        Payload::Bundle { app } => {
            let target = current
                .ancestors()
                .find(|path| path.extension().is_some_and(|ext| ext == "app"))
                .ok_or_else(|| {
                    tr!(
                        "当前程序不在 SubVox.app 中，无法自动替换",
                        "The running program is not inside SubVox.app, so it cannot be replaced automatically"
                    )
                    .to_string()
                })?;
            if let Some(parent) = target.parent() {
                ensure_writable_dir(parent)?;
            }
            command.arg("bundle").arg(app).arg(target);
        }
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // GUI 为了清理渲染 worker 放在 Kill-on-close Job 里；更新器必须脱离这个 Job，
        // 否则 GUI 一退出它也会一起被杀掉，替换永远不会发生。
        command.creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
    }
    command.spawn().map_err(|e| {
        format!(
            "{}: {e}",
            tr!("无法启动更新器", "Could not start the updater")
        )
    })?;
    Ok(())
}

fn ensure_writable_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".subvox-write-test-{}", std::process::id()));
    let result = std::fs::File::create(&probe).and_then(|file| {
        drop(file);
        std::fs::remove_file(&probe)
    });
    result.map_err(|e| {
        format!(
            "{}: {e}",
            tr!(
                "程序目录不可写，请使用手动下载更新",
                "The program folder is not writable; please use the manual download instead"
            )
        )
    })
}

fn run_helper(args: &[std::ffi::OsString]) -> Result<(), String> {
    helper_log("updater started");
    match args.first().and_then(|arg| arg.to_str()) {
        Some("portable") if args.len() == 4 => install_portable(
            Path::new(&args[1]),
            Path::new(&args[2]),
            args[3].to_str().ok_or("invalid exe name")?,
        ),
        Some("bundle") if args.len() == 3 => {
            install_bundle(Path::new(&args[1]), Path::new(&args[2]))
        }
        _ => Err("invalid updater arguments".to_string()),
    }
}

fn install_portable(staged: &Path, install: &Path, exe_name: &str) -> Result<(), String> {
    // GUI 在启动更新器后马上退出；渲染 worker 也随 Job 被收掉。这里仍以重试等待
    // Windows 释放 exe/插件文件锁，避免把成败押在精确的进程退出时序上。
    let backup = PortableBackup::prepare(install, exe_name)?;
    let result = copy_portable_payload(staged, install, exe_name).and_then(|()| {
        let exe = install.join(exe_name);
        restart_executable(&exe, install)
    });
    match result {
        Ok(()) => {
            backup.discard();
            cleanup_staging(staged);
            Ok(())
        }
        Err(err) => {
            let restore = backup.restore();
            match restore {
                Ok(()) => {
                    // 替换没成功至少把旧版拉回来，不让用户面对“软件只是消失了”。
                    let _ = restart_executable(&install.join(exe_name), install);
                    Err(err)
                }
                Err(restore_err) => Err(format!("{err}; rollback failed: {restore_err}")),
            }
        }
    }
}

fn copy_portable_payload(staged: &Path, install: &Path, exe_name: &str) -> Result<(), String> {
    let entries: Vec<_> = std::fs::read_dir(staged)
        .map_err(err_string)?
        .flatten()
        .collect();
    for entry in entries {
        let target = install.join(entry.file_name());
        copy_recursive(&entry.path(), &target)?;
    }
    // 用户可能重命名过主程序。发行包里永远是 canonical 的 subvox/subvox.exe；
    // 先让包按原样落盘，再把 canonical 副本覆盖到当前使用的文件名，保持用户的快捷方式可用。
    let packaged_exe = install.join(if cfg!(windows) {
        "subvox.exe"
    } else {
        "subvox"
    });
    let exe = install.join(exe_name);
    if exe != packaged_exe {
        copy_file_with_retry(&packaged_exe, &exe)?;
        let _ = std::fs::remove_file(&packaged_exe);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

/// 便携安装里真正不能混版本的两部分：主程序与 csri 渲染器。覆盖前先移到旁边，
/// 任一步失败就放回去；说明文档这类非关键文件仍按普通覆盖处理。
struct PortableBackup {
    root: PathBuf,
    install: PathBuf,
    exe_name: String,
    canonical_name: String,
}

impl PortableBackup {
    fn prepare(install: &Path, exe_name: &str) -> Result<Self, String> {
        let root = install.join(".subvox-update-backup");
        if root.exists() {
            remove_with_retry(&root)?;
        }
        std::fs::create_dir_all(&root).map_err(err_string)?;
        let canonical_name = if cfg!(windows) {
            "subvox.exe"
        } else {
            "subvox"
        }
        .to_string();
        let backup = Self {
            root,
            install: install.to_path_buf(),
            exe_name: exe_name.to_string(),
            canonical_name,
        };
        let exe_name = backup.exe_name.clone();
        backup.move_aside(&exe_name)?;
        if backup.exe_name != backup.canonical_name {
            let canonical_name = backup.canonical_name.clone();
            backup.move_aside(&canonical_name)?;
        }
        backup.move_aside("csri")?;
        Ok(backup)
    }

    fn move_aside(&self, name: &str) -> Result<(), String> {
        let source = self.install.join(name);
        if source.exists() {
            rename_with_retry(&source, &self.root.join(name))?;
        }
        Ok(())
    }

    fn restore(&self) -> Result<(), String> {
        let mut first_error = None;
        for name in self.restore_names() {
            let backup_path = self.root.join(&name);
            let target = self.install.join(&name);
            if target.exists() {
                let _ = remove_with_retry(&target);
            }
            if backup_path.exists()
                && let Err(err) = std::fs::rename(&backup_path, &target)
            {
                first_error.get_or_insert_with(|| err.to_string());
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
        match first_error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn restore_names(&self) -> Vec<String> {
        let mut names = vec![self.exe_name.clone(), "csri".to_string()];
        if self.exe_name != self.canonical_name {
            names.push(self.canonical_name.clone());
        }
        names
    }

    fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(target_os = "macos")]
fn open_bundle(target_app: &Path) {
    let _ = std::process::Command::new("open")
        .arg("-n")
        .arg(target_app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(not(target_os = "macos"))]
fn open_bundle(_target_app: &Path) {}

fn install_bundle(staged_app: &Path, target_app: &Path) -> Result<(), String> {
    let parent = target_app
        .parent()
        .ok_or_else(|| "invalid app bundle path".to_string())?;
    let backup = parent.join("SubVox.app.update-backup");
    if backup.exists() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    std::fs::rename(target_app, &backup).map_err(err_string)?;
    if let Err(err) = copy_recursive(staged_app, target_app) {
        let _ = std::fs::remove_dir_all(target_app);
        if std::fs::rename(&backup, target_app).is_ok() {
            open_bundle(target_app);
        }
        return Err(err);
    }
    let _ = std::fs::remove_dir_all(&backup);
    open_bundle(target_app);
    cleanup_staging(staged_app);
    Ok(())
}

fn copy_recursive(source: &Path, target: &Path) -> Result<(), String> {
    if source.is_dir() {
        if target.is_file() {
            remove_with_retry(target)?;
        }
        std::fs::create_dir_all(target).map_err(err_string)?;
        for entry in std::fs::read_dir(source).map_err(err_string)?.flatten() {
            copy_recursive(&entry.path(), &target.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if target.is_dir() {
        remove_with_retry(target)?;
    }
    copy_file_with_retry(source, target)
}

fn rename_with_retry(source: &Path, target: &Path) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..60 {
        match std::fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    Err(format!(
        "{}: {last}",
        tr!("无法移开旧文件", "Could not move the old files aside")
    ))
}

fn copy_file_with_retry(source: &Path, target: &Path) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..60 {
        match std::fs::copy(source, target) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    Err(format!(
        "{}: {last}",
        tr!("替换文件失败", "Could not replace a file")
    ))
}

fn remove_with_retry(path: &Path) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..60 {
        let result = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match result {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    Err(format!(
        "{}: {last}",
        tr!("无法移除旧文件", "Could not remove the old files")
    ))
}

fn restart_executable(exe: &Path, install: &Path) -> Result<(), String> {
    let mut command = std::process::Command::new(exe);
    command
        .current_dir(install)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // 杀毒软件常在文件刚落盘时扫描新 exe；此时立即启动可能碰到短暂的共享/权限错误。
    let mut last = String::new();
    for _ in 0..10 {
        match command.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => {
                last = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    Err(last)
}

fn cleanup_staging(path: &Path) {
    // staged 通常是 work/unpacked（macOS 传入其下面的 .app）；删掉整个 work。
    let root = if path.file_name().is_some_and(|name| name == "unpacked") {
        path.parent().unwrap_or(path)
    } else {
        path.ancestors()
            .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "unpacked"))
            .and_then(Path::parent)
            .unwrap_or(path)
    };
    let _ = std::fs::remove_dir_all(root);
}

fn helper_log(message: &str) {
    let path = std::env::temp_dir().join("subvox-update-helper.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(file, "{millis} {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::{Payload, gui_asset_name, newer, unique_temp_dir, validate_payload, verify_zip};
    use std::io::Write;
    use std::path::Path;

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

    #[test]
    fn asset_name_matches_release_matrix() {
        let name = gui_asset_name().unwrap();
        assert!(name.starts_with("SubVox-GUI-"));
        assert!(name.ends_with(".zip"));
        if cfg!(target_os = "windows") {
            assert!(name.contains("windows"));
        } else if cfg!(target_os = "linux") {
            assert!(name.contains("linux"));
        } else if cfg!(target_os = "macos") {
            assert!(name.contains("macos"));
        }
    }

    #[test]
    fn payload_validation_accepts_release_layout() {
        let work = unique_temp_dir("subvox-update-test").unwrap();
        let unpack = work.join("unpacked");
        if cfg!(target_os = "macos") {
            let exe = unpack.join("SubVox.app/Contents/MacOS/subvox");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(exe, b"exe").unwrap();
        } else {
            std::fs::create_dir_all(unpack.join("csri")).unwrap();
            std::fs::write(
                unpack.join(if cfg!(windows) {
                    "subvox.exe"
                } else {
                    "subvox"
                }),
                b"exe",
            )
            .unwrap();
        }
        let payload = validate_payload(&unpack).unwrap();
        if cfg!(target_os = "macos") {
            assert!(matches!(payload, Payload::Bundle { .. }));
        } else {
            assert!(matches!(payload, Payload::Portable { .. }));
        }
        let _ = std::fs::remove_dir_all(work);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn payload_validation_requires_renderer_folder() {
        let work = unique_temp_dir("subvox-update-test").unwrap();
        let unpack = work.join("unpacked");
        std::fs::create_dir_all(&unpack).unwrap();
        std::fs::write(
            unpack.join(if cfg!(windows) {
                "subvox.exe"
            } else {
                "subvox"
            }),
            b"exe",
        )
        .unwrap();
        assert!(validate_payload(&unpack).is_err());
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn sha256_verification_accepts_matching_digest() {
        let work = unique_temp_dir("subvox-update-test").unwrap();
        let file = work.join("download.zip");
        std::fs::write(&file, b"abc").unwrap();
        let mut update = dummy_update();
        update.asset_digest =
            Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into());
        assert!(verify_zip(&update, &file).is_ok());
        update.asset_digest = Some(format!("sha256:{}", "0".repeat(64)));
        assert!(verify_zip(&update, &file).is_err());
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn zip_extracts_deflated_entries() {
        let work = unique_temp_dir("subvox-update-test").unwrap();
        let zip_path = work.join("download.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("subvox.exe", options).unwrap();
        writer.write_all(b"exe").unwrap();
        writer.add_directory("csri/", options).unwrap();
        writer.start_file("csri/VSFilterMod.dll", options).unwrap();
        writer.write_all(b"plugin").unwrap();
        writer.finish().unwrap();

        let unpack = work.join("unpacked");
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        archive.extract(&unpack).unwrap();
        assert_eq!(
            std::fs::read(unpack.join("csri/VSFilterMod.dll")).unwrap(),
            b"plugin"
        );
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn download_stages_zip_with_progress() {
        use sha2::{Digest, Sha256};

        let zip_bytes = test_package_zip();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/update.zip", listener.local_addr().unwrap());
        let body = zip_bytes.clone();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = std::io::Read::read(&mut stream, &mut buf).unwrap();
                if n == 0 {
                    return;
                }
                request.extend_from_slice(&buf[..n]);
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            std::io::Write::write_all(&mut stream, head.as_bytes()).unwrap();
            std::io::Write::write_all(&mut stream, &body).unwrap();
        });

        let mut update = dummy_update();
        update.asset_url = url;
        update.asset_size = zip_bytes.len() as u64;
        update.asset_digest = Some(format!("sha256:{:x}", Sha256::digest(&zip_bytes)));
        let download = super::Download::start(update);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let snapshot = download.snapshot();
            if snapshot.stage == super::Stage::Ready {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "download did not finish: {snapshot:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let snapshot = download.snapshot();
        assert_eq!(snapshot.downloaded, zip_bytes.len() as u64);
        let state = download.state.lock().unwrap();
        let work = match state.payload.as_ref().unwrap() {
            Payload::Portable { root, .. } => root.parent().unwrap().to_path_buf(),
            Payload::Bundle { app } => app
                .ancestors()
                .find(|path| path.file_name().is_some_and(|name| name == "unpacked"))
                .and_then(Path::parent)
                .unwrap()
                .to_path_buf(),
        };
        drop(state);
        assert!(work.exists());
        let _ = std::fs::remove_dir_all(work);
    }

    fn test_package_zip() -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            if cfg!(target_os = "macos") {
                writer
                    .start_file("SubVox.app/Contents/MacOS/subvox", options)
                    .unwrap();
                writer.write_all(b"exe").unwrap();
            } else {
                let exe = if cfg!(windows) {
                    "subvox.exe"
                } else {
                    "subvox"
                };
                writer.start_file(exe, options).unwrap();
                writer.write_all(b"exe").unwrap();
                writer.add_directory("csri/", options).unwrap();
                writer.start_file("csri/VSFilterMod.dll", options).unwrap();
                writer.write_all(b"plugin").unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn dummy_update() -> super::Update {
        super::Update {
            version: "9.9.9".into(),
            url: String::new(),
            asset_name: String::new(),
            asset_url: String::new(),
            asset_size: 0,
            asset_digest: None,
        }
    }
}
