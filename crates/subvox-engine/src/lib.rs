mod console;
mod cost;
mod plan;
mod process;
mod progress;
mod worker_protocol;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use bdnify_core::{
    BdnMetadata, ColorSpace, Crop, DirectPngWriter, DirectStreamingBdnWriter, Event, FrameRate,
    FrameRun, FrameRunKind, FrameSource, FrameView, PngPostProcessPool, PngPostProcessSender,
    RenderOptions, RenderProgress, RenderSink, StreamRenderSummary,
    render_frames_to_sink_with_frame_runs,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use frame_source_csri::{CsriSource, CsriSourceSpec};
use plan::{SubtitleFormat, subtitle_frame_runs};
use progress::{Phase, PhaseTimings, ProgressReporter, ProgressSnapshot};
use supes_core::encoder as pgs_writer;
use worker_protocol::{FrameState, ManifestCrop, ManifestImage, WorkerManifest};

/// `--version` / `-V` output. The first line is what a caller (the GUI status
/// bar) reads; the author line follows so a single flag shows both.
const VERSION_INFO: &str = concat!("v", env!("CARGO_PKG_VERSION"), "\nAuthor: LINMENG");

#[derive(Debug, Parser)]
#[command(
    name = "bdnify",
    version = VERSION_INFO,
    author = "LINMENG",
    about = "ASS/SSA/SRT -> BDN XML + PNG renderer",
    after_help = "Author: LINMENG\n\nUse '<command> --help' to view parameters for an individual command."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Render a subtitle (.ass/.ssa/.srt) through VSFilterMod's CSRI interface.
    /// Also reachable as `render`.
    #[command(alias = "render")]
    RenderAss(RenderAssArgs),
    /// Compare BDN XML event geometry and decoded PNG pixels.
    BdnDiff(BdnDiffArgs),
    /// Private persistent VSFilterMod render service used by the stable
    /// dynamic scheduler. It only speaks a binary parent protocol on stdout.
    #[command(hide = true)]
    InternalDllServer(InternalDllServerArgs),
    /// Private parent-side worker manifest merger; it validates every PNG before XML publication.
    #[command(hide = true)]
    InternalMerge(InternalMergeArgs),
}

#[derive(Debug, Args)]
struct RenderAssArgs {
    /// Input subtitle file: `.ass`, `.ssa` or `.srt`.
    ///
    /// Whichever it is, it goes to VSFilterMod as-is. An SRT is not converted
    /// to ASS on the way in: that would mean inventing a style, and the result
    /// would stop matching what a player shows for the same file.
    input: PathBuf,
    /// Output XML path. When omitted, writes `<ASS directory>/<ASS name>/<ASS name>.xml`.
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// The VSFilterMod build that renders the subtitle, loaded through its CSRI
    /// interface. Defaults to the module in the executable's `csri` folder,
    /// with the legacy beside-executable location kept for development.
    #[arg(hide = true, long)]
    vsfiltermod_dll: Option<PathBuf>,
    /// Scheduling mode. `0` (default) is persistent dynamic scheduling: several
    /// isolated VSFilterMod services, sized automatically from the workload and
    /// the CPU count, fed from one shared task queue. `1` is single scheduling:
    /// one service rendering the timeline in order, like the original
    /// bdnify -- slower, and kept as the reference both modes must match.
    /// Any other number fixes the service count.
    #[arg(long, default_value_t = 0)]
    render_workers: usize,
    #[command(flatten)]
    render: RenderOptionsArgs,
}

#[derive(Debug, Args)]
struct BdnDiffArgs {
    /// Reference BDN XML file.
    left: PathBuf,
    /// Candidate BDN XML file.
    right: PathBuf,
    /// Maximum allowed absolute difference for a single RGBA channel.
    #[arg(long, default_value_t = 0)]
    pixel_tolerance: u8,
}

#[derive(Debug, Args)]
struct InternalDllServerArgs {
    /// The VSFilterMod build, the subtitle it renders, and the canvas.
    #[arg(long)]
    csri_plugin: PathBuf,
    #[arg(long)]
    csri_subtitle: PathBuf,
    #[arg(long)]
    width: u32,
    #[arg(long)]
    height: u32,
    #[arg(long)]
    ass: PathBuf,
    #[arg(long)]
    stage_root: PathBuf,
    #[arg(long)]
    worker_id: usize,
    #[arg(long, default_value = "24000/1001")]
    fps: String,
    #[arg(hide = true, long)]
    frames: u64,
    #[arg(long, value_enum, default_value_t = ImageMode::DualWindow)]
    image_mode: ImageMode,
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    palette: bool,
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    skip_inactive: bool,
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    static_reuse: bool,
    /// Report the service's size after each task so the parent can replace it
    /// once it grows past this many megabytes. `0` never replaces it.
    #[arg(long, default_value_t = 0)]
    memory_budget_mb: u64,
}

#[derive(Debug, Args)]
struct InternalMergeArgs {
    #[arg(long, required = true, num_args = 1..)]
    manifests: Vec<PathBuf>,
    #[arg(long, required = true, num_args = 1..)]
    stage_dirs: Vec<PathBuf>,
    #[arg(long)]
    output: PathBuf,
    #[arg(long, default_value = "24000/1001")]
    fps: String,
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    palette: bool,
    #[arg(long, default_value_t = false)]
    overwrite: bool,
    #[arg(hide = true, long, default_value = "und")]
    language: String,
    #[arg(long, default_value = "1080p")]
    video_format: String,
    /// `<Name Title>` for the merged document; empty falls back to the
    /// output file name. Resolved by the parent so every render route
    /// names the track the same way.
    #[arg(hide = true, long)]
    name: Option<String>,
    /// `colorSpace` label for `<Format>` ("BT.601" / "BT.709" / "BT.2020");
    /// empty leaves the automatic document unannotated.
    #[arg(hide = true, long)]
    color_space: Option<String>,
}

/// Resolved output path plus render options. Built internally by `render-ass`;
/// no longer a command-line group of its own.
#[derive(Debug, Clone)]
struct OutputArgs {
    output: PathBuf,
    render: RenderOptionsArgs,
}

#[derive(Debug, Clone, Args)]
struct RenderOptionsArgs {
    #[arg(short = 'f', long, default_value = "24000/1001")]
    fps: String,
    #[arg(hide = true, short = 'l', long, default_value = "und")]
    language: String,
    #[arg(short = 'v', long, default_value = "1080p")]
    video_format: String,
    /// Title written to `<Name Title="...">`. Scenarist names the imported
    /// asset after it (appending `_<language>`), so it should identify the
    /// track rather than a generic placeholder. Defaults to the output
    /// file name.
    #[arg(short = 'n', long)]
    name: Option<String>,
    /// Blu-ray streams to encode alongside the BDN XML, which is always
    /// written first and is never affected by this setting.
    #[arg(long, value_enum, default_value_t = PgsTarget::Sup)]
    pgs: PgsTarget,
    /// Colour matrix for the PGS palette. An explicit choice is also written
    /// to the BDN document as `<Format colorSpace="BT.xxx">`; `auto` leaves
    /// the document unannotated so the encoder inspects the rendered graphics
    /// and follows SUPes' height plus body-white HDR/SDR inference.
    #[arg(long, value_enum, default_value_t = PgsMatrix::Auto)]
    pgs_matrix: PgsMatrix,
    /// What to do when a display set physically cannot fit the PG decoder model.
    /// `drop` keeps Blu-ray authoring output importable; `keep` preserves every
    /// effect frame but may fail authoring validation; `fail` aborts instead.
    #[arg(long, value_enum, default_value_t = PgsInfeasible::Drop)]
    pgs_on_infeasible: PgsInfeasible,
    #[arg(hide = true, short = 'p', long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    palette: bool,
    /// Bitmap layout: `dual-window` crops to at most two separated graphics;
    /// `full-frame` writes one canvas-sized graphic per distinct bitmap.
    #[arg(long, value_enum, default_value_t = ImageMode::DualWindow)]
    image_mode: ImageMode,
    /// For `render-ass`, skip VSFilterMod calls in timeline regions where no
    /// ASS Dialogue can be active. Disable only when diagnosing a filter bug.
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    skip_inactive: bool,
    /// For `render-ass`, hold one rendered bitmap across a span whose Dialogue
    /// set is unchanging and carries no time-varying tag or effect. This is the
    /// main speed-up on ordinary dialogue; disable it to render every active
    /// frame when diagnosing a suspected reuse artefact.
    #[arg(hide = true, long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    static_reuse: bool,
    /// Render progress display. `auto` prints live progress; `off` silences it.
    #[arg(long, value_enum, default_value_t = ProgressMode::Auto)]
    progress: ProgressMode,
    /// Progress/log protocol: `text` for terminals, `json` for GUI integration.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
    /// Replace final XML/PNG files from this render; each PNG is published immediately.
    #[arg(long, default_value_t = false)]
    overwrite: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum ProgressMode {
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum LogFormat {
    Text,
    Json,
}

/// Where frames come from: a subtitle rendered by a VSFilterMod build through
/// its CSRI interface. Plain data, so the parent can hand it to render services
/// on their command line.
///
/// There used to be a second route: generate an AVS script calling
/// `MaskSubMod` and import it through AviSynth+. AviSynth only ever hosted the
/// plugin -- it added no pixels -- and the two routes were measured
/// byte-identical: every fixture serial and parallel, in both image modes, and a
/// two-hour image-sequence track (11 659 PNGs, the XML and the SUP). CSRI was
/// also 20% faster on that track. So the route, the generated `.avs` script, and the
/// AviSynth+ install it needed are gone.
#[derive(Debug, Clone)]
struct SourceSpec(CsriSourceSpec);

impl SourceSpec {
    fn open(&self) -> Result<CsriSource> {
        CsriSource::open(&self.0)
            .with_context(|| format!("cannot open {} through CSRI", self.0.plugin.display()))
    }

    fn describe(&self) -> String {
        format!(
            "{} <- {}",
            self.0.plugin.display(),
            self.0.subtitle.display()
        )
    }

    /// Arguments that recreate this spec inside an `internal-dll-server`.
    fn service_args(&self) -> Vec<std::ffi::OsString> {
        vec![
            "--csri-plugin".into(),
            (&self.0.plugin).into(),
            "--csri-subtitle".into(),
            (&self.0.subtitle).into(),
            "--width".into(),
            self.0.width.to_string().into(),
            "--height".into(),
            self.0.height.to_string().into(),
        ]
    }
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum ImageMode {
    /// Default: crop to at most two separated BDN Graphics.
    DualWindow,
    /// Write one full canvas-sized graphic per distinct subtitle bitmap.
    FullFrame,
}

/// Which Blu-ray streams to produce next to the BDN XML.
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum PgsTarget {
    /// BDN XML + PNG only.
    Off,
    /// Default. Adds `.sup`, encoded in relaxed mode: original timecodes, no
    /// PTS deferral, nothing dropped that a decoder could present. Carries the
    /// subtitle exactly as authored and suits MKV/tsMuxeR muxing, but is not
    /// guaranteed to satisfy Blu-ray authoring constraints.
    Sup,
    /// Adds `.pes` + `.mui`, encoded strictly to the PG decoder model.
    Pes,
    /// Adds `.sup` and `.pes` + `.mui`. Both are shaped strictly, so the SUP is
    /// authoring-compliant too. Use this for Blu-ray.
    All,
}

/// Colour matrix for the PGS palette.
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum PgsMatrix {
    Auto,
    #[value(name = "601")]
    Bt601,
    #[value(name = "709")]
    Bt709,
    #[value(name = "2020")]
    Bt2020,
}

impl PgsMatrix {
    /// `Auto` stays unresolved here on purpose: the encoder settles it from the
    /// canvas the BDN document declares, which is the only height the stream
    /// is actually composited against.
    fn to_writer(self) -> pgs_writer::ColorMatrix {
        match self {
            Self::Auto => pgs_writer::ColorMatrix::Auto,
            Self::Bt601 => pgs_writer::ColorMatrix::Bt601,
            Self::Bt709 => pgs_writer::ColorMatrix::Bt709,
            Self::Bt2020 => pgs_writer::ColorMatrix::Bt2020,
        }
    }
}

/// Decoder-infeasible display-set policy, mirroring SUPes.
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum PgsInfeasible {
    /// Drop only the frame that cannot be decoded in time; output remains
    /// suitable for Blu-ray authoring. This is SUPes' default.
    Drop,
    /// Keep every frame even when the stream will fail strict validation.
    Keep,
    /// Abort encoding when any display set is physically infeasible.
    Fail,
}

impl PgsInfeasible {
    fn to_writer(self) -> pgs_writer::OnInfeasible {
        match self {
            Self::Drop => pgs_writer::OnInfeasible::Drop,
            Self::Keep => pgs_writer::OnInfeasible::Keep,
            Self::Fail => pgs_writer::OnInfeasible::Fail,
        }
    }
}

/// 统一 SUPes 渲染入口：解析真实命令行并跑完一个子命令。
pub fn entry() -> std::process::ExitCode {
    entry_from(std::env::args_os())
}

/// 嵌入宿主（如 VoxSub）的入口：宿主把自己的 argv 原样传进来——
/// argv[0] 是宿主 exe 路径、argv[1] 起是 bdnify 子命令。clap 的
/// `parse_from` 只拿 argv[0] 做显示名，子命令解析不受影响。
pub fn entry_from<I, T>(args: I) -> std::process::ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    match run(args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("\n[error] {error:#}");
            eprintln!("[hint] Run 'supes <command> --help' for parameter help.");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    match Cli::parse_from(args).command {
        Command::RenderAss(args) => render_ass(args),
        Command::BdnDiff(args) => bdn_diff(args),
        Command::InternalDllServer(args) => internal_dll_server(args),
        Command::InternalMerge(args) => internal_merge(args, None, None).map(|_| ()),
    }
}

/// One request issued by the parent scheduler to a long-lived, isolated
/// VSFilterMod render process. Keeping this protocol deliberately tiny
/// makes its ownership and failure handling auditable: a task owns exactly
/// one non-overlapping source-frame interval and one private manifest.
#[derive(Clone, Copy, Debug)]
struct DllServerTask {
    id: u64,
    start: u64,
    end: u64,
}

const DLL_SERVER_TASK: [u8; 4] = *b"TASK";
const DLL_SERVER_DONE: [u8; 4] = *b"DONE";
const DLL_SERVER_FAIL: [u8; 4] = *b"FAIL";
const DLL_SERVER_STOP: [u8; 4] = *b"STOP";
/// Child -> parent progress tick: task id and frames completed within that
/// task so far. Sent on the same pipe as DONE/FAIL so the parent sees an
/// ordered stream and never has to poll.
const DLL_SERVER_PROGRESS: [u8; 4] = *b"PROG";

/// Per-service post-process queue sizing. The bound stays small so a burst of
/// animated crops applies backpressure instead of growing memory without
/// limit.
const PNG_POST_PROCESS_BOUND: usize = 4;

/// Resident render services keep one dedicated post-process thread each, which
/// already saturates alongside their render loop. Pure serial routes have
/// idle cores, so they scale the pool with the machine (at least one thread,
/// at most the parallel render-service cap).
fn png_post_process_jobs() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .saturating_sub(1)
        .clamp(1, 8)
}

/// The child side of the dynamic scheduling route. It opens the renderer once,
/// then serves many frame ranges from the same isolated process. `stdout` is
/// binary protocol only; diagnostics remain on `stderr` for GUI/terminal logs.
fn internal_dll_server(args: InternalDllServerArgs) -> Result<()> {
    // A faulting service must die at once rather than sit behind a Windows
    // error dialog holding its pipe open; see `process` for why that matters.
    process::die_without_dialogs();
    let rate = FrameRate::from_str(&args.fps)?;
    let spec = SourceSpec(CsriSourceSpec {
        plugin: args.csri_plugin.clone(),
        subtitle: args.csri_subtitle.clone(),
        width: args.width,
        height: args.height,
        fps_numerator: rate.numerator(),
        fps_denominator: rate.denominator(),
        frame_count: args.frames,
    });
    let mut source = spec.open().with_context(|| {
        format!(
            "DLL render service {} cannot open {}",
            args.worker_id,
            spec.describe()
        )
    })?;
    if source.frame_count() != args.frames {
        bail!(
            "DLL render service {} observed {} frames, expected {}",
            args.worker_id,
            source.frame_count(),
            args.frames
        );
    }
    let frame_runs = (args.skip_inactive)
        .then(|| subtitle_frame_runs(&args.ass, rate, args.frames, args.static_reuse))
        .transpose()?;
    let (auto_crop, buffer_optimization, allow_ugly_split) = image_mode_options(args.image_mode);
    let worker_root = args
        .stage_root
        .join(format!("worker-{:02}", args.worker_id));
    fs::create_dir_all(&worker_root).with_context(|| {
        format!(
            "cannot create DLL render service directory {}",
            worker_root.display()
        )
    })?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    loop {
        let mut command = [0_u8; 4];
        match input.read_exact(&mut command) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error).context("cannot read DLL render-service command"),
        }
        if command == DLL_SERVER_STOP {
            return Ok(());
        }
        if command != DLL_SERVER_TASK {
            bail!("DLL render service received an unknown command");
        }
        let task = DllServerTask {
            id: read_u64_protocol(&mut input)?,
            start: read_u64_protocol(&mut input)?,
            end: read_u64_protocol(&mut input)?,
        };
        if task.start >= task.end || task.end > args.frames {
            output.write_all(&DLL_SERVER_FAIL)?;
            write_u64_protocol(&mut output, task.id)?;
            output.flush()?;
            bail!("DLL render service received an invalid task range");
        }
        let task_dir = worker_root.join(format!("task-{:04}", task.id));
        let manifest_path = task_dir.join("manifest.bin");
        let mut images_written = 0_u64;
        let result = (|| -> Result<()> {
            fs::create_dir_all(&task_dir).with_context(|| {
                format!("cannot create DLL task directory {}", task_dir.display())
            })?;
            let options = RenderOptions {
                frame_rate: rate,
                seek: task.start,
                count: Some(task.end - task.start),
                overwrite: true,
                auto_crop,
                buffer_optimization,
                allow_ugly_split,
                ..RenderOptions::default()
            };
            // One post-process thread beside the render loop: resident
            // services run several loops at once, and more encoder threads
            // would oversubscribe the machine. One pool per task, because a
            // task is not done until its graphics are: see below.
            let post = PngPostProcessPool::new(1, PNG_POST_PROCESS_BOUND);
            let mut sink =
                WorkerSink::new(task.start, task.end, &task_dir, args.palette, post.handle())?;
            let mut last_reported = 0_u64;
            let mut reported_at = Instant::now();
            render_frames_to_sink_with_frame_runs(
                &mut source,
                &options,
                &mut sink,
                frame_runs.as_deref(),
                |current| {
                    // Coalesce ticks: the parent only needs enough resolution
                    // to move a bar, and every tick costs a pipe write that
                    // the render loop would otherwise block on.
                    if current.processed_frames == last_reported
                        || reported_at.elapsed() < Duration::from_millis(100)
                    {
                        return;
                    }
                    last_reported = current.processed_frames;
                    reported_at = Instant::now();
                    let mut out = std::io::stdout().lock();
                    if out.write_all(&DLL_SERVER_PROGRESS).is_ok() {
                        let _ = write_u64_protocol(&mut out, task.id);
                        let _ = write_u64_protocol(&mut out, current.processed_frames);
                        let _ = write_u64_protocol(&mut out, current.reused_frames);
                        let _ = out.flush();
                    }
                },
            )?;
            let manifest = sink.finish()?;
            // DONE promises the parent that every graphic of this task is
            // fully written: the parent may start publishing them at once.
            // `sink.finish` dropped the sink's handle, so this drains the
            // queue and surfaces any write error as this task's failure.
            post.finish()?;
            images_written = manifest.images.len() as u64;
            manifest.write_to(&manifest_path)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                output.write_all(&DLL_SERVER_DONE)?;
                write_u64_protocol(&mut output, task.id)?;
                // 这个任务真正写出的位图张数。没有它，并行渲染的进度里"图"一栏
                // 永远是 0——计数器建了、传了，却没有人往里加过。
                write_u64_protocol(&mut output, images_written)?;
                // How large this process has grown. VSFilterMod never releases
                // a bitmap it has loaded, and tearing the renderer down inside
                // the process does not reclaim it (measured under the former
                // AviSynth host: ~20 MB back out of gigabytes), so only exiting
                // frees it. The parent decides when
                // that is worth doing; the service just reports.
                let working_set_mb =
                    process::working_set_bytes().map_or(0, |bytes| bytes / (1024 * 1024));
                write_u64_protocol(&mut output, working_set_mb)?;
                output.flush()?;
            }
            Err(error) => {
                output.write_all(&DLL_SERVER_FAIL)?;
                write_u64_protocol(&mut output, task.id)?;
                output.flush()?;
                return Err(error).with_context(|| format!("DLL render task {} failed", task.id));
            }
        }
    }
}

/// Publish an aggregated parallel-render tick. The reporter throttles, so a
/// burst from several services costs little; a poisoned lock only means the
/// bar stops moving, never that the render fails.
/// Estimated work, and how much of it the render services have done; see
/// `cost`. Progress is reported in it so the bar moves with the work rather
/// than the frame count.
struct WorkMeter {
    model: cost::CostModel,
    done: AtomicU64,
}

fn publish_parallel_progress(
    reporter: &Arc<Mutex<ProgressReporter>>,
    completed_frames: &Arc<AtomicU64>,
    reused_frames: &Arc<AtomicU64>,
    completed_images: &Arc<AtomicUsize>,
    total_frames: u64,
    work: &WorkMeter,
) {
    let processed = completed_frames.load(Ordering::Relaxed).min(total_frames);
    let reused = reused_frames.load(Ordering::Relaxed);
    if let Ok(mut reporter) = reporter.lock() {
        reporter.report(ProgressSnapshot {
            processed_frames: processed,
            total_frames,
            rendered_frames: processed.saturating_sub(reused),
            reused_frames: reused,
            skipped_frames: 0,
            image_count: completed_images.load(Ordering::Relaxed),
            closed_event_count: 0,
            work_done: work.done.load(Ordering::Relaxed),
            work_total: work.model.total(),
        });
    }
}

/// Map a bitmap layout to the core's crop options.
///
/// `ugly` is deliberately *not* implied by `dual-window`. The original's
/// `-b1` (buffer optimisation) and `-u1` (allow low-gain splits) are separate
/// switches, and `-b1 -u0` is its documented default pair. Folding `ugly` into
/// `dual-window` made every separated region split unconditionally, which is
/// how an ordinary one-line subtitle ended up cut at a word gap.
/// `--image-mode` 是裁剪策略的唯一来源。
///
/// 返回 `(auto_crop, buffer_optimization, allow_ugly_split)`。`auto_crop` 恒为
/// `false`：单窗口裁剪那条路随 `single-window` 模式一起移除了，双窗口有自己的
/// 裁剪，全屏帧则根本不裁。
fn image_mode_options(image_mode: ImageMode) -> (bool, bool, bool) {
    match image_mode {
        ImageMode::DualWindow => (false, true, false),
        ImageMode::FullFrame => (false, false, false),
    }
}

fn read_u64_protocol(reader: &mut impl Read) -> Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn write_u64_protocol(writer: &mut impl Write, value: u64) -> Result<()> {
    writer.write_all(&value.to_le_bytes())?;
    Ok(())
}

struct WorkerSink {
    start_frame: u64,
    states: Vec<FrameState>,
    image_hashes: BTreeMap<u64, u64>,
    images: Vec<ManifestImage>,
    png_writer: DirectPngWriter,
    post: PngPostProcessSender,
}

impl WorkerSink {
    fn new(
        start_frame: u64,
        end_frame: u64,
        stage_dir: &Path,
        palette: bool,
        post: PngPostProcessSender,
    ) -> Result<Self> {
        let count = usize::try_from(end_frame - start_frame)
            .context("render task range is too large for this platform")?;
        Ok(Self {
            start_frame,
            states: vec![
                FrameState {
                    image_frame: None,
                    pixel_hash: 0,
                };
                count
            ],
            image_hashes: BTreeMap::new(),
            images: Vec::new(),
            png_writer: DirectPngWriter::staging(stage_dir, palette)?,
            post,
        })
    }

    fn finish(self) -> Result<WorkerManifest> {
        let end_frame = self.start_frame + self.states.len() as u64;
        let manifest = WorkerManifest {
            start_frame: self.start_frame,
            end_frame,
            states: self.states,
            images: self.images,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

impl RenderSink for WorkerSink {
    fn on_image(
        &mut self,
        frame_number: u64,
        image: FrameView<'_>,
        crops: &[Crop],
    ) -> bdnify_core::Result<()> {
        // Hashed in the source's pixel order: every service sees the same
        // order, which is all the merge's pre-filter needs.
        let pixel_hash = hash_worker_image(image.pixels, image.width, crops);
        for (graphic, crop) in crops.iter().enumerate() {
            self.post.submit(
                self.png_writer.clone(),
                frame_number,
                graphic,
                crop.extract_rgba(image),
                crop.width,
                crop.height,
            )?;
        }
        self.image_hashes.insert(frame_number, pixel_hash);
        self.images.push(ManifestImage {
            frame_number,
            pixel_hash,
            crops: crops
                .iter()
                .map(|crop| ManifestCrop {
                    x: crop.x,
                    y: crop.y,
                    width: crop.width,
                    height: crop.height,
                })
                .collect(),
        });
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> bdnify_core::Result<()> {
        let hash = *self.image_hashes.get(&event.image_frame).ok_or_else(|| {
            bdnify_core::CoreError::FrameSource(
                "render task received an event before its image".to_owned(),
            )
        })?;
        let start = event.start_frame.max(self.start_frame);
        let end = event
            .end_frame
            .min(self.start_frame + self.states.len() as u64);
        for source_frame in start..end {
            self.states[(source_frame - self.start_frame) as usize] = FrameState {
                image_frame: Some(event.image_frame),
                pixel_hash: hash,
            };
        }
        Ok(())
    }
}

/// A fingerprint of what an image publishes: each crop's geometry and the
/// pixels inside it.
///
/// The merge only uses it as a pre-filter -- equal hashes are always confirmed
/// by comparing the PNGs -- so all it must guarantee is that identical images
/// hash equal. They do: the crops are a function of the pixels, and nothing
/// outside them reaches a PNG. Hashing just the crops, eight bytes at a time,
/// costs microseconds; hashing the whole 1080p frame byte by byte cost ~10 ms
/// per image, more than VSFilterMod took to render most of them.
fn hash_worker_image(pixels: &[u8], frame_width: u32, crops: &[Crop]) -> u64 {
    const MULTIPLIER: u64 = 0x517c_c1b7_2722_0a95;
    let mix = |hash: u64, value: u64| (hash.rotate_left(5) ^ value).wrapping_mul(MULTIPLIER);
    let stride = frame_width as usize * 4;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for crop in crops {
        for value in [crop.x, crop.y, crop.width, crop.height] {
            hash = mix(hash, u64::from(value));
        }
        let row_bytes = crop.width as usize * 4;
        for row in 0..crop.height as usize {
            let start = (crop.y as usize + row) * stride + crop.x as usize * 4;
            let mut words = pixels[start..start + row_bytes].chunks_exact(8);
            for word in &mut words {
                hash = mix(
                    hash,
                    u64::from_le_bytes(word.try_into().expect("eight bytes")),
                );
            }
            let rest = words.remainder();
            if !rest.is_empty() {
                let mut word = [0_u8; 8];
                word[..rest.len()].copy_from_slice(rest);
                hash = mix(hash, u64::from_le_bytes(word));
            }
        }
    }
    hash
}

/// Whether the state `next` continues the event showing `active`: the merge's
/// rule, and the early publisher's, which must agree with it exactly.
fn continues_event(
    active: Option<&ResolvedManifestImage>,
    next: Option<&ResolvedManifestImage>,
) -> Result<bool> {
    Ok(match (active, next) {
        // Overwhelmingly the common case: the state machine is still sitting
        // on the very same image. Comparing it with itself would decode two
        // PNGs per source frame.
        (Some(previous), Some(current))
            if previous.image.frame_number == current.image.frame_number =>
        {
            true
        }
        // A real task boundary. Never merge on the hash alone.
        (Some(previous), Some(current))
            if previous.image.pixel_hash == current.image.pixel_hash =>
        {
            manifest_images_match(previous, current)?
        }
        (None, None) => true,
        _ => false,
    })
}

#[derive(Clone)]
struct ResolvedManifestImage {
    image: ManifestImage,
    /// Where the image's graphics are now: its task's staging directory, or
    /// the output directory once the early publisher has moved them.
    stage_dir: PathBuf,
}

/// Result of merging worker manifests into the published BDN document.
#[derive(Debug, Clone, Copy)]
struct MergeOutcome {
    image_count: usize,
    event_count: usize,
}

/// 合并期的进度回调：`(已完成, 总量)`。
///
/// 合并在一部两小时的字幕上要跑好几分钟，期间界面上的进度条停在 100% 不动、
/// 目录里一个文件都没有——看着和卡死一模一样。这个回调就是为了让那几分钟有东西
/// 可看；`None` 表示调用方不关心（`internal-merge` 子命令自己跑时就是这样）。
type MergeProgress<'a> = &'a (dyn Fn(u64, u64) + Sync);

/// Run `job` on every item from several threads, and return the error of the
/// earliest item that failed, if any.
///
/// For per-file work that only reads -- opening PNG headers -- where each call
/// is mostly waiting on the file system (and on whatever scanner filters it),
/// so the calls overlap well. Not for renames into one directory: those
/// serialise on the directory, and eight threads contending for it measured
/// nine times slower than one. A failure stops further items from being
/// started; which error is reported does not depend on thread timing.
fn for_each_in_parallel<T: Sync>(
    items: &[T],
    on_progress: &(dyn Fn(u64) + Sync),
    job: &(dyn Fn(&T) -> Result<()> + Sync),
) -> Result<()> {
    const MAX_THREADS: usize = 8;
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .clamp(1, MAX_THREADS)
        .min(items.len());
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    let failure = Mutex::new(None::<(usize, anyhow::Error)>);
    let failed = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while !failed.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else { break };
                    if let Err(error) = job(item) {
                        failed.store(true, Ordering::Relaxed);
                        let mut slot = failure
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if slot.as_ref().is_none_or(|(earliest, _)| index < *earliest) {
                            *slot = Some((index, error));
                        }
                        break;
                    }
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if finished % 256 == 0 {
                        on_progress(finished);
                    }
                }
            });
        }
    });
    match failure
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        Some((_, error)) => Err(error),
        None => Ok(()),
    }
}

/// `early` is what an [`EarlyPublisher`] already did during the render: those
/// tasks need no second validation, and those images are already in place.
fn internal_merge(
    args: InternalMergeArgs,
    progress: Option<MergeProgress<'_>>,
    early: Option<&EarlyPublished>,
) -> Result<MergeOutcome> {
    use worker_protocol::validate_complete_coverage;

    // 三段的工作量：校验每张图、走完时间线、发布每张图。总量用来算百分比。
    let report = |done: u64, total: u64| {
        if let Some(progress) = progress {
            progress(done, total.max(1));
        }
    };

    if args.manifests.len() != args.stage_dirs.len() {
        bail!("--manifests and --stage-dirs must contain the same number of paths");
    }
    let mut workers = args
        .manifests
        .iter()
        .zip(&args.stage_dirs)
        .map(|(manifest, stage_dir)| Ok((WorkerManifest::read_from(manifest)?, stage_dir.clone())))
        .collect::<std::io::Result<Vec<_>>>()?;
    workers.sort_by_key(|(manifest, _)| manifest.start_frame);
    let first = workers
        .first()
        .context("no worker manifests were supplied")?
        .0
        .start_frame;
    let end = workers
        .last()
        .context("no worker manifests were supplied")?
        .0
        .end_frame;
    let manifests = workers
        .iter()
        .map(|(manifest, _)| manifest.clone())
        .collect::<Vec<_>>();
    validate_complete_coverage(&manifests, first, end)?;

    let total_images: u64 = workers
        .iter()
        .map(|(manifest, _)| manifest.images.len() as u64)
        .sum();
    // 校验占前三分之一，走时间线占中间三分之一，发布占最后三分之一
    let stage = total_images.max(1);
    let total_units = stage * 3;
    let output_dir = args
        .output
        .parent()
        .context("output XML path has no parent directory")?;
    let validated_early =
        |stage_dir: &PathBuf| early.is_some_and(|early| early.validated.contains(stage_dir));
    let published_early = |frame: u64| early.is_some_and(|early| early.published.contains(&frame));
    let mut images = BTreeMap::<u64, ResolvedManifestImage>::new();
    let mut staged = Vec::new();
    for (manifest, stage_dir) in &workers {
        for image in &manifest.images {
            let location = if published_early(image.frame_number) {
                output_dir.to_path_buf()
            } else {
                stage_dir.clone()
            };
            if images
                .insert(
                    image.frame_number,
                    ResolvedManifestImage {
                        image: image.clone(),
                        stage_dir: location,
                    },
                )
                .is_some()
            {
                bail!(
                    "worker manifests reuse image source frame {}",
                    image.frame_number
                );
            }
            if !validated_early(stage_dir) {
                staged.push((image, stage_dir));
            }
        }
    }
    for_each_in_parallel(
        &staged,
        &|validated| report(validated, total_units),
        &|(image, stage_dir)| validate_staged_graphics(image, stage_dir),
    )?;
    report(stage, total_units);

    let rate = FrameRate::from_str(&args.fps)?;
    let options = RenderOptions {
        frame_rate: rate,
        seek: first,
        count: Some(end - first),
        overwrite: args.overwrite,
        ..RenderOptions::default()
    };
    let color_space = match args.color_space.as_deref() {
        Some(value) => Some(
            ColorSpace::parse(value)
                .with_context(|| format!("unrecognised --color-space \"{value}\""))?,
        ),
        None => None,
    };
    let metadata = BdnMetadata {
        track_name: track_name(args.name.as_deref(), &args.output),
        language: args.language,
        video_format: args.video_format.clone(),
        frame_rate: rate,
        color_space,
        palette_png: args.palette,
    };
    // Resolve events first, reading candidate bitmaps from worker staging.
    // Only the images an event actually references are published, so bitmaps
    // that two adjacent tasks rendered identically do not litter the output
    // directory with files no `<Graphic>` ever names.
    let mut events = Vec::new();
    let mut active: Option<(u64, ResolvedManifestImage)> = None;
    let mut event_count = 0usize;
    let mut walked = 0_u64;
    let total_frames = end.saturating_sub(first).max(1);
    for (manifest, _) in &workers {
        for (offset, state) in manifest.states.iter().enumerate() {
            let source_frame = manifest.start_frame + offset as u64;
            walked += 1;
            if walked % 4_096 == 0 {
                report(stage + stage * walked / total_frames, total_units);
            }
            let next = state
                .image_frame
                .map(|frame| {
                    images
                        .get(&frame)
                        .cloned()
                        .context("worker manifest references an unavailable image")
                })
                .transpose()?;
            if continues_event(active.as_ref().map(|(_, image)| image), next.as_ref())? {
                continue;
            }
            if let Some((start, previous)) = active.take() {
                events.push((
                    previous,
                    Event {
                        image_frame: 0,
                        start_frame: start,
                        end_frame: source_frame,
                        crops: Vec::new(),
                        forced: options.forced,
                    },
                ));
                event_count += 1;
            }
            active = next.map(|image| (source_frame, image));
        }
    }
    if let Some((start, image)) = active {
        events.push((
            image,
            Event {
                image_frame: 0,
                start_frame: start,
                end_frame: end,
                crops: Vec::new(),
                forced: options.forced,
            },
        ));
        event_count += 1;
    }

    report(stage * 2, total_units);

    let mut published = BTreeSet::new();
    let to_publish: Vec<&ResolvedManifestImage> = events
        .iter()
        .filter(|(resolved, _)| published.insert(resolved.image.frame_number))
        .map(|(resolved, _)| resolved)
        .collect();
    // One listing of the output directory answers "is this name taken?" for
    // every graphic, instead of a metadata call per file. Renames stay on
    // this thread: see `for_each_in_parallel`.
    let taken = existing_names(output_dir)?;
    // Refuse before moving anything, rather than on the first clash part-way
    // through, so a refused render leaves the directory as it found it (the
    // caller takes back what the early publisher moved).
    if !args.overwrite {
        for resolved in to_publish
            .iter()
            .filter(|resolved| !published_early(resolved.image.frame_number))
        {
            for graphic in 0..resolved.image.crops.len() {
                let name = staged_graphic_name(resolved.image.frame_number, graphic);
                if taken.contains(&name.to_lowercase()) {
                    bail!(
                        "refusing to overwrite existing output PNG {}",
                        output_dir.join(&name).display()
                    );
                }
            }
        }
    }
    let publish_count = to_publish.len().max(1) as u64;
    for (index, resolved) in to_publish.iter().enumerate() {
        if !published_early(resolved.image.frame_number) {
            publish_staged_graphics(resolved, output_dir, args.overwrite, &taken)?;
        }
        if index % 256 == 0 {
            report(
                stage * 2 + stage * index as u64 / publish_count,
                total_units,
            );
        }
    }
    // The early publisher only moves images this walk publishes (see
    // `publish_finished_task`). Should one ever not be, it must not stay
    // behind as a file no `<Graphic>` names.
    if let Some(early) = early {
        for frame in early.published.difference(&published) {
            if let Some(resolved) = images.get(frame) {
                for graphic in 0..resolved.image.crops.len() {
                    let path = output_dir.join(staged_graphic_name(*frame, graphic));
                    fs::remove_file(&path).with_context(|| {
                        format!("cannot remove unreferenced {}", path.display())
                    })?;
                }
            }
        }
    }
    report(total_units, total_units);

    // Every referenced graphic is now in the output directory, so the XML may
    // be written and published.
    let mut writer = DirectStreamingBdnWriter::begin(&args.output, metadata, options.clone())?;
    for (resolved, event) in events {
        writer.on_event(Event {
            image_frame: resolved.image.frame_number,
            crops: manifest_crops(&resolved.image),
            ..event
        })?;
    }
    let (width, height) = bdn_video_format_raster(&args.video_format)?;
    writer.finish(StreamRenderSummary {
        width,
        height,
        total_frames: end,
        processed_start: first,
        processed_end: end,
        image_count: published.len(),
        event_count,
        skipped_source_frames: 0,
        reused_source_frames: 0,
        timing: Default::default(),
    })?;
    Ok(MergeOutcome {
        image_count: published.len(),
        event_count,
    })
}

fn manifest_crops(image: &ManifestImage) -> Vec<Crop> {
    image
        .crops
        .iter()
        .map(|crop| Crop {
            x: crop.x,
            y: crop.y,
            width: crop.width,
            height: crop.height,
        })
        .collect()
}

fn staged_graphic_name(frame: u64, graphic: usize) -> String {
    format!("{frame:08}_{graphic}.png")
}

fn validate_staged_graphics(image: &ManifestImage, stage_dir: &Path) -> Result<()> {
    for (graphic, crop) in image.crops.iter().enumerate() {
        let path = stage_dir.join(staged_graphic_name(image.frame_number, graphic));
        // Only the header is needed to confirm the graphic matches its
        // manifest entry. Decoding every full-frame bitmap here cost more than
        // the render itself on a long subtitle.
        let (width, height) = png_dimensions(&path)?;
        if width != crop.width || height != crop.height {
            bail!(
                "worker PNG geometry does not match its manifest: {}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Read `width` and `height` from a PNG's IHDR without decoding pixel data.
/// A malformed or truncated file is an error, so this stays a real check.
fn png_dimensions(path: &Path) -> Result<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut file =
        fs::File::open(path).with_context(|| format!("cannot open PNG {}", path.display()))?;
    let mut header = [0_u8; 24];
    file.read_exact(&mut header)
        .with_context(|| format!("cannot read PNG header {}", path.display()))?;
    if header[..8] != SIGNATURE || &header[12..16] != b"IHDR" {
        bail!("not a PNG file: {}", path.display());
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    if width == 0 || height == 0 {
        bail!("PNG reports an empty canvas: {}", path.display());
    }
    Ok((width, height))
}

/// Lower-cased names of everything in `directory`. Lower-cased because the
/// file systems this runs on mostly ignore case, as `Path::exists` does.
fn existing_names(directory: &Path) -> Result<std::collections::HashSet<String>> {
    let mut names = std::collections::HashSet::new();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("cannot list output directory {}", directory.display()))?
    {
        let entry = entry
            .with_context(|| format!("cannot list output directory {}", directory.display()))?;
        names.insert(entry.file_name().to_string_lossy().to_lowercase());
    }
    Ok(names)
}

fn publish_staged_graphics(
    image: &ResolvedManifestImage,
    output_dir: &Path,
    overwrite: bool,
    taken: &std::collections::HashSet<String>,
) -> Result<()> {
    for graphic in 0..image.image.crops.len() {
        let name = staged_graphic_name(image.image.frame_number, graphic);
        let source = image.stage_dir.join(&name);
        let destination = output_dir.join(&name);
        if taken.contains(&name.to_lowercase()) {
            if !overwrite {
                bail!(
                    "refusing to overwrite existing output PNG {}",
                    destination.display()
                );
            }
            fs::remove_file(&destination)?;
        }
        // Staging is created inside the output directory, so this is a
        // same-volume rename: no second copy of every full-frame bitmap.
        // Fall back to copying if the platform refuses the rename anyway.
        if fs::rename(&source, &destination).is_err() {
            fs::copy(&source, &destination).with_context(|| {
                format!(
                    "cannot publish {} to {}",
                    source.display(),
                    destination.display()
                )
            })?;
        }
    }
    Ok(())
}

/// What the early publisher did while the render services were still running.
#[derive(Debug, Default)]
struct EarlyPublished {
    /// Staging directories of the tasks whose graphics were all validated.
    validated: BTreeSet<PathBuf>,
    /// Images, by source frame, whose graphics are already in the output
    /// directory.
    published: BTreeSet<u64>,
    /// Every output file it was about to create, so a failed render can take
    /// them all back out. Never a file that existed before the render: those
    /// names are left for the merge and its `--overwrite` rule.
    created: Vec<PathBuf>,
    /// Why it stopped, if it did.
    error: Option<anyhow::Error>,
}

impl EarlyPublished {
    fn remove_created(&self) {
        for path in &self.created {
            let _ = fs::remove_file(path);
        }
    }
}

/// Moves finished tasks' graphics into the output directory while the
/// services keep rendering, so the merge is left with little to publish.
///
/// One thread, fed as tasks finish: renames into one directory do not overlap
/// (see `for_each_in_parallel`), but they do overlap with rendering, which is
/// what this is for. The output is exactly the merge's: see
/// [`publish_finished_task`] for which graphics it moves and why that is
/// always a subset of what the merge publishes.
struct EarlyPublisher {
    sender: std::sync::mpsc::Sender<DllTaskResult>,
    thread: std::thread::JoinHandle<EarlyPublished>,
}

impl EarlyPublisher {
    fn start(output_dir: &Path) -> Result<Self> {
        // What exists before the render is never touched here.
        let taken = existing_names(output_dir)?;
        let output_dir = output_dir.to_path_buf();
        let (sender, receiver) = std::sync::mpsc::channel::<DllTaskResult>();
        let thread = std::thread::Builder::new()
            .name("early-publisher".to_owned())
            .spawn(move || {
                let mut done = EarlyPublished::default();
                for task in receiver {
                    if let Err(error) = publish_finished_task(&task, &output_dir, &taken, &mut done)
                    {
                        done.error = Some(error.context(format!(
                            "cannot publish the graphics of render task {}",
                            task.task.id
                        )));
                        break;
                    }
                }
                done
            })
            .context("cannot start the early publisher thread")?;
        Ok(Self { sender, thread })
    }

    fn sender(&self) -> std::sync::mpsc::Sender<DllTaskResult> {
        self.sender.clone()
    }

    /// Wait for everything already sent, then report.
    fn finish(self) -> EarlyPublished {
        drop(self.sender);
        self.thread.join().unwrap_or_else(|_| EarlyPublished {
            error: Some(anyhow::anyhow!("the early publisher thread panicked")),
            ..EarlyPublished::default()
        })
    }
}

/// Validate one finished task's graphics, then publish the ones the merge is
/// certain to publish.
///
/// The merge walks the whole timeline and publishes the image of every event
/// it starts. Inside one task, every such decision after the task's first
/// frame depends only on that task: the event active at its first frame is
/// either that frame's image or an earlier one the merge found identical to it
/// -- same hash, same crops, same decoded pixels -- and any later image
/// compares the same against either. So the images starting an event at any
/// later frame of the task are exactly the ones the merge will publish there;
/// only the first frame's image waits for the merge, since whether it
/// continues the previous task's event is not yet known. A graphic whose name
/// already existed in the output directory is left for the merge too, so the
/// `--overwrite` rule stays the merge's alone.
fn publish_finished_task(
    task: &DllTaskResult,
    output_dir: &Path,
    taken: &std::collections::HashSet<String>,
    done: &mut EarlyPublished,
) -> Result<()> {
    let manifest = WorkerManifest::read_from(&task.manifest)
        .with_context(|| format!("cannot read {}", task.manifest.display()))?;
    for image in &manifest.images {
        validate_staged_graphics(image, &task.stage_dir)?;
    }
    done.validated.insert(task.stage_dir.clone());

    let images: BTreeMap<u64, ResolvedManifestImage> = manifest
        .images
        .iter()
        .map(|image| {
            (
                image.frame_number,
                ResolvedManifestImage {
                    image: image.clone(),
                    stage_dir: task.stage_dir.clone(),
                },
            )
        })
        .collect();
    // The merge's walk, run over this task alone. Decide everything before
    // moving anything: comparisons read the graphics from staging.
    let mut active: Option<&ResolvedManifestImage> = None;
    let mut certain = Vec::new();
    for (offset, state) in manifest.states.iter().enumerate() {
        let next = state
            .image_frame
            .map(|frame| {
                images
                    .get(&frame)
                    .context("worker manifest references an unavailable image")
            })
            .transpose()?;
        if offset > 0 {
            if continues_event(active, next)? {
                continue;
            }
            certain.extend(next);
        }
        active = next;
    }

    for image in certain {
        let names: Vec<String> = (0..image.image.crops.len())
            .map(|graphic| staged_graphic_name(image.image.frame_number, graphic))
            .collect();
        if names
            .iter()
            .any(|name| taken.contains(&name.to_lowercase()))
        {
            continue;
        }
        // Recorded before the move, so a failure half-way still cleans up.
        done.created
            .extend(names.iter().map(|name| output_dir.join(name)));
        publish_staged_graphics(image, output_dir, false, taken)?;
        done.published.insert(image.image.frame_number);
    }
    Ok(())
}

/// Compare two task-boundary images. Equal hashes are never enough on their own
/// to merge two events — a collision would silently drop a subtitle — so this
/// proves the pixels are the same.
///
/// **The encoded bytes are checked first.** Every staged PNG comes out of the
/// same encoder with the same settings, so identical pixels produce an
/// identical file; equal bytes are therefore proof, and cost one small read
/// instead of two full decodes. Only when the bytes differ does this fall back
/// to decoding — two encodings *can* differ while the pixels agree.
///
/// This is not a micro-optimisation. On a two-hour image-sequence track the
/// merge spent 374 s here: 7 751 duplicate bitmaps at task boundaries, each
/// decoding two 1080p full-frame PNGs. The comparisons are unavoidable, the
/// decodes were not.
///
/// No pixel cache: caching full-frame bitmaps would risk gigabytes of memory on
/// a long subtitle, and with the byte path in front there is nothing left to
/// win.
fn manifest_images_match(
    left: &ResolvedManifestImage,
    right: &ResolvedManifestImage,
) -> Result<bool> {
    if left.image.crops != right.image.crops {
        return Ok(false);
    }
    for graphic in 0..left.image.crops.len() {
        let left_path = left
            .stage_dir
            .join(staged_graphic_name(left.image.frame_number, graphic));
        let right_path = right
            .stage_dir
            .join(staged_graphic_name(right.image.frame_number, graphic));
        if files_are_identical(&left_path, &right_path)? {
            continue;
        }
        let left_png = decode_png(&left_path)?;
        let right_png = decode_png(&right_path)?;
        if left_png.width != right_png.width
            || left_png.height != right_png.height
            || left_png.pixels != right_png.pixels
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether two files hold exactly the same bytes.
///
/// Size first: two different bitmaps almost never encode to the same length, so
/// this settles the common "not a duplicate" case with two metadata reads.
fn files_are_identical(left: &Path, right: &Path) -> Result<bool> {
    let left_size = fs::metadata(left)
        .with_context(|| format!("cannot stat {}", left.display()))?
        .len();
    let right_size = fs::metadata(right)
        .with_context(|| format!("cannot stat {}", right.display()))?
        .len();
    if left_size != right_size {
        return Ok(false);
    }
    let left_bytes = fs::read(left).with_context(|| format!("cannot read {}", left.display()))?;
    let right_bytes =
        fs::read(right).with_context(|| format!("cannot read {}", right.display()))?;
    Ok(left_bytes == right_bytes)
}

fn render_with_frame_runs(
    input: &SourceSpec,
    output: &OutputArgs,
    frame_runs: Option<&[FrameRun]>,
    parse_seconds: Duration,
) -> Result<()> {
    let rate = FrameRate::from_str(&output.render.fps)?;
    eprintln!("[render] Opening {}", input.describe());
    let mut source = input.open()?;
    let (width, height) = source.dimensions();
    eprintln!(
        "[render] Input ready: {}x{}, {} frames, serial VSFilterMod",
        width,
        height,
        source.frame_count(),
    );
    // Progress by estimated work, as the parallel route reports it. Only a
    // display aid: a subtitle the planner cannot read just reports frames.
    let model = plan::schedule_spans(&input.0.subtitle, rate, source.frame_count())
        .ok()
        .map(|spans| cost::CostModel::new(source.frame_count(), frame_runs, &spans.images));
    render_source_with_frame_runs(
        &mut source,
        output,
        rate,
        frame_runs,
        model.as_ref(),
        "dll",
        parse_seconds,
    )
}

/// Default acceleration route. Each child owns its own VSFilterMod address
/// space, but stays alive for multiple timeline tasks.
/// This avoids VSFilterMod's cross-thread global-state hazards while letting
/// the parent continuously give the next task to whichever service finishes.
#[allow(clippy::too_many_arguments)]
fn render_with_dynamic_scheduler(
    source: &SourceSpec,
    ass: &Path,
    output: &OutputArgs,
    rate: FrameRate,
    frames: u64,
    // The timeline plan, when there is one. It sizes and cuts the task split:
    // see `split_dynamic_tasks`. `None` means every frame renders.
    frame_runs: Option<&[FrameRun]>,
    // Frames the plan will actually render (Render runs). Sizes both the
    // service count and the task count.
    workload: u64,
    requested_workers: usize,
    // Whether the subtitle draws external bitmaps, which is what makes a
    // service's memory grow and therefore how finely the timeline is split.
    external_bitmaps: bool,
    // Whether child services may run the ASS timeline prepass. The caller
    // must clear this for VFR input: `subtitle_frame_runs` maps timestamps with
    // constant-frame-rate math, which is exactly why the serial route logs
    // "disabled for VFR timing". Children recompute the plan themselves, so
    // the gate has to travel with the service arguments.
    prepass: bool,
    parse_seconds: Duration,
) -> Result<()> {
    let workers = resolve_render_workers(requested_workers, workload);
    let memory_budget_mb = service_memory_budget_mb(workers);
    let task_count = resolve_render_tasks(workers, workload, memory_budget_mb, external_bitmaps);
    let spans = plan::schedule_spans(ass, rate, frames)?;
    let model = cost::CostModel::new(frames, frame_runs, &spans.images);
    // Tasks carry equal estimated work, and may only begin where
    // VSFilterMod's collision layout has nothing to remember; see
    // `ScheduleSpans::layout_unsafe`.
    let tasks = snap_task_boundaries(
        split_dynamic_tasks(frames, &model, task_count),
        &spans.layout_unsafe,
        frames,
    );
    if workers < 2 || tasks.len() < 2 {
        return render_with_frame_runs(
            source,
            output,
            (output.render.skip_inactive)
                .then(|| subtitle_frame_runs(ass, rate, frames, output.render.static_reuse))
                .transpose()?
                .as_deref(),
            parse_seconds,
        );
    }
    let task_count = tasks.len();
    let output_dir = output
        .output
        .parent()
        .context("output XML path has no parent directory")?;
    fs::create_dir_all(output_dir)
        .with_context(|| format!("cannot create output directory {}", output_dir.display()))?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock precedes the Unix epoch")?
        .as_nanos();
    let staging_root = output_dir.join(format!(".bdnify-dll-{nonce}"));
    fs::create_dir(&staging_root).with_context(|| {
        format!(
            "cannot create private DLL scheduler directory {}",
            staging_root.display()
        )
    })?;
    // Scratch, not output: keep it out of the folder the user is watching.
    process::hide_from_explorer(&staging_root);
    if output.render.log_format == LogFormat::Text {
        eprintln!(
            "[parallel] {workers} persistent isolated VSFilterMod service(s), {} dynamic task(s)",
            tasks.len()
        );
    }
    // Heaviest first. Snapping makes tasks uneven, and the estimate is only
    // an estimate; started first, a heavy task overlaps everything after it
    // instead of running alone at the end while the other services idle.
    let mut ordered = tasks;
    ordered.sort_by_key(|task| std::cmp::Reverse(model.between(task.start, task.end)));
    let work = Arc::new(WorkMeter {
        model,
        done: AtomicU64::new(0),
    });
    let queue = Arc::new(Mutex::new(VecDeque::from(ordered)));
    let completed_tasks = Arc::new(AtomicUsize::new(0));
    let completed_frames = Arc::new(AtomicU64::new(0));
    let reused_frames = Arc::new(AtomicU64::new(0));
    let completed_images = Arc::new(AtomicUsize::new(0));
    let reporter = Arc::new(Mutex::new(ProgressReporter::new(
        output.render.progress,
        output.render.log_format,
    )));
    reporter
        .lock()
        .map_err(|_| anyhow::anyhow!("progress reporter was poisoned"))?
        .begin_phase(Phase::Render);
    let executable =
        std::env::current_exe().context("cannot find current executable for DLL services")?;
    let publisher = EarlyPublisher::start(output_dir)?;
    let mut threads = Vec::with_capacity(workers);
    for worker_id in 0..workers {
        let queue = Arc::clone(&queue);
        let executable = executable.clone();
        let source = source.clone();
        let ass = ass.to_path_buf();
        let staging_root = staging_root.clone();
        let render = output.render.clone();
        let completed_tasks = Arc::clone(&completed_tasks);
        let completed_frames = Arc::clone(&completed_frames);
        let reused_frames = Arc::clone(&reused_frames);
        let completed_images = Arc::clone(&completed_images);
        let reporter = Arc::clone(&reporter);
        let early = publisher.sender();
        let work = Arc::clone(&work);
        threads.push(
            std::thread::Builder::new()
                .name(format!("dll-service-{worker_id}"))
                .spawn(move || {
                    let abandon = Arc::clone(&queue);
                    let result = run_dll_service_client(
                        &executable,
                        &source,
                        &ass,
                        &staging_root,
                        worker_id,
                        rate,
                        frames,
                        &render,
                        memory_budget_mb,
                        queue,
                        task_count,
                        completed_tasks,
                        completed_frames,
                        reused_frames,
                        completed_images,
                        reporter,
                        prepass,
                        &early,
                        work,
                    );
                    // A failed service fails the render: let the others stop
                    // after their current task instead of draining the queue.
                    if result.is_err() {
                        if let Ok(mut queue) = abandon.lock() {
                            queue.clear();
                        }
                    }
                    result
                })
                .with_context(|| format!("cannot start DLL scheduler thread {worker_id}"))?,
        );
    }
    let started = Instant::now();
    let mut completed = Vec::new();
    let mut failure = None;
    for (worker_id, thread) in threads.into_iter().enumerate() {
        match thread.join() {
            Ok(Ok(mut worker_results)) => completed.append(&mut worker_results),
            Ok(Err(error)) => {
                failure
                    .get_or_insert(error.context(format!("DLL render service {worker_id} failed")));
            }
            Err(_) => {
                failure.get_or_insert(anyhow::anyhow!("DLL scheduler thread {worker_id} panicked"));
            }
        }
    }
    // Every task result has been sent by now; this waits for the last ones.
    let mut early = publisher.finish();
    if failure.is_none() && completed.len() != task_count {
        failure = Some(anyhow::anyhow!(
            "DLL scheduler completed {} of {task_count} dynamic tasks",
            completed.len()
        ));
    }
    if let Some(error) = failure.or_else(|| early.error.take()) {
        // Nothing of a failed render may stay in the output directory.
        early.remove_created();
        return Err(error);
    }
    completed.sort_by_key(|result: &DllTaskResult| result.task.start);
    let render_seconds = {
        let mut reporter = reporter
            .lock()
            .map_err(|_| anyhow::anyhow!("progress reporter was poisoned"))?;
        let reused = reused_frames.load(Ordering::Relaxed);
        reporter.finish_phase(ProgressSnapshot {
            processed_frames: frames,
            total_frames: frames,
            rendered_frames: frames.saturating_sub(reused),
            reused_frames: reused,
            skipped_frames: 0,
            image_count: completed_images.load(Ordering::Relaxed),
            closed_event_count: 0,
            ..ProgressSnapshot::default()
        });
        reporter.begin_phase(Phase::Merge)
    };
    let merge_started = Instant::now();
    // 合并期的进度照样发出去，界面才不会在 100% 上停几分钟
    let merge_reporter = Arc::clone(&reporter);
    let on_merge_progress = move |done: u64, total: u64| {
        if let Ok(mut reporter) = merge_reporter.lock() {
            reporter.report(ProgressSnapshot {
                processed_frames: done,
                total_frames: total,
                rendered_frames: 0,
                reused_frames: 0,
                skipped_frames: 0,
                image_count: 0,
                closed_event_count: 0,
                ..ProgressSnapshot::default()
            });
        }
    };
    let merged = internal_merge(
        InternalMergeArgs {
            manifests: completed
                .iter()
                .map(|result| result.manifest.clone())
                .collect(),
            stage_dirs: completed
                .iter()
                .map(|result| result.stage_dir.clone())
                .collect(),
            output: output.output.clone(),
            fps: format!("{}/{}", rate.numerator(), rate.denominator()),
            palette: output.render.palette,
            overwrite: output.render.overwrite,
            language: output.render.language.clone(),
            video_format: output.render.video_format.clone(),
            name: output.render.name.clone(),
            color_space: document_color_space(&output.render)?
                .map(|space| space.label().to_string()),
        },
        Some(&on_merge_progress),
        Some(&early),
    );
    let merge_seconds = merge_started.elapsed();
    let events = merged.inspect_err(|_| early.remove_created())?;
    fs::remove_dir_all(&staging_root).with_context(|| {
        format!(
            "render succeeded but cannot remove {}",
            staging_root.display()
        )
    })?;
    let mut reporter = reporter
        .lock()
        .map_err(|_| anyhow::anyhow!("progress reporter was poisoned"))?;
    let reused = reused_frames.load(Ordering::Relaxed);
    let snapshot = ProgressSnapshot {
        processed_frames: frames,
        total_frames: frames,
        rendered_frames: frames.saturating_sub(reused),
        reused_frames: reused,
        skipped_frames: 0,
        image_count: events.image_count,
        closed_event_count: events.event_count,
        ..ProgressSnapshot::default()
    };
    let timings = PhaseTimings {
        parse: parse_seconds,
        render: render_seconds,
        merge: merge_seconds,
        ..PhaseTimings::default()
    };
    let _ = started;
    reporter.summary(
        "parallel",
        snapshot,
        timings,
        workers,
        task_count,
        &output.output,
    );
    Ok(())
}

#[derive(Clone, Debug)]
struct DllTaskResult {
    task: DllServerTask,
    manifest: PathBuf,
    stage_dir: PathBuf,
}

#[allow(clippy::too_many_arguments)]
fn run_dll_service_client(
    executable: &Path,
    source: &SourceSpec,
    ass: &Path,
    staging_root: &Path,
    worker_id: usize,
    rate: FrameRate,
    frames: u64,
    render: &RenderOptionsArgs,
    memory_budget_mb: u64,
    queue: Arc<Mutex<VecDeque<DllServerTask>>>,
    total_tasks: usize,
    completed_tasks: Arc<AtomicUsize>,
    completed_frames: Arc<AtomicU64>,
    reused_frames: Arc<AtomicU64>,
    completed_images: Arc<AtomicUsize>,
    reporter: Arc<Mutex<ProgressReporter>>,
    prepass: bool,
    early: &std::sync::mpsc::Sender<DllTaskResult>,
    work: Arc<WorkMeter>,
) -> Result<Vec<DllTaskResult>> {
    let spawn = || -> Result<std::process::Child> {
        ProcessCommand::new(executable)
            .arg("internal-dll-server")
            .args(source.service_args())
            .arg("--ass")
            .arg(ass)
            .arg("--stage-root")
            .arg(staging_root)
            .arg("--worker-id")
            .arg(worker_id.to_string())
            .arg("--fps")
            .arg(format!("{}/{}", rate.numerator(), rate.denominator()))
            .arg("--frames")
            .arg(frames.to_string())
            .arg("--image-mode")
            .arg(match render.image_mode {
                ImageMode::DualWindow => "dual-window",
                ImageMode::FullFrame => "full-frame",
            })
            .arg("--palette")
            .arg(render.palette.to_string())
            .arg("--skip-inactive")
            .arg(prepass.to_string())
            .arg("--static-reuse")
            .arg(render.static_reuse.to_string())
            .arg("--memory-budget-mb")
            .arg(memory_budget_mb.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("cannot start isolated DLL service {worker_id}"))
    };
    let take_pipes = |child: &mut std::process::Child| -> Result<(std::process::ChildStdin, std::process::ChildStdout)> {
        let input = child.stdin.take().context("DLL service has no stdin pipe")?;
        let output = child.stdout.take().context("DLL service has no stdout pipe")?;
        Ok((input, output))
    };
    let mut child = spawn()?;
    let (mut input, mut output) = take_pipes(&mut child)?;
    let mut results = Vec::new();
    loop {
        let task = queue
            .lock()
            .map_err(|_| anyhow::anyhow!("DLL scheduler task queue was poisoned"))?
            .pop_front();
        let Some(task) = task else { break };
        input.write_all(&DLL_SERVER_TASK)?;
        write_u64_protocol(&mut input, task.id)?;
        write_u64_protocol(&mut input, task.start)?;
        write_u64_protocol(&mut input, task.end)?;
        input.flush()?;
        // Drain progress ticks until this task reports DONE. Each tick is an
        // absolute count within the task, so only the delta is published.
        let mut task_rendered = 0_u64;
        let mut task_reused = 0_u64;
        let mut task_work = 0_u64;
        let task_frames = task.end - task.start;
        let service_mb;
        loop {
            let mut response = [0_u8; 4];
            output.read_exact(&mut response).with_context(|| {
                format!(
                    "DLL service {worker_id} stopped while processing task {}",
                    task.id
                )
            })?;
            let response_id = read_u64_protocol(&mut output)?;
            if response == DLL_SERVER_PROGRESS {
                let processed = read_u64_protocol(&mut output)?;
                let reused = read_u64_protocol(&mut output)?;
                if response_id == task.id {
                    let processed_delta = processed.saturating_sub(task_rendered + task_reused);
                    let reused_delta = reused.saturating_sub(task_reused);
                    task_reused = reused;
                    task_rendered = processed.saturating_sub(reused);
                    completed_frames.fetch_add(processed_delta, Ordering::Relaxed);
                    reused_frames.fetch_add(reused_delta, Ordering::Relaxed);
                    // A service works through its task in frame order, so the
                    // work behind it is the model's cost up to there.
                    let reached = work
                        .model
                        .between(task.start, task.start + processed.min(task_frames));
                    work.done
                        .fetch_add(reached.saturating_sub(task_work), Ordering::Relaxed);
                    task_work = task_work.max(reached);
                    publish_parallel_progress(
                        &reporter,
                        &completed_frames,
                        &reused_frames,
                        &completed_images,
                        frames,
                        &work,
                    );
                }
                continue;
            }
            if response != DLL_SERVER_DONE || response_id != task.id {
                bail!(
                    "DLL service {worker_id} rejected task {} (response {:?}, id {response_id})",
                    task.id,
                    response
                );
            }
            let task_images = read_u64_protocol(&mut output)?;
            completed_images.fetch_add(
                usize::try_from(task_images).unwrap_or(usize::MAX),
                Ordering::Relaxed,
            );
            service_mb = read_u64_protocol(&mut output)?;
            // Account for whatever the final tick did not cover.
            completed_frames.fetch_add(
                task_frames.saturating_sub(task_rendered + task_reused),
                Ordering::Relaxed,
            );
            work.done.fetch_add(
                work.model
                    .between(task.start, task.end)
                    .saturating_sub(task_work),
                Ordering::Relaxed,
            );
            break;
        }
        let stage_dir = staging_root
            .join(format!("worker-{worker_id:02}"))
            .join(format!("task-{:04}", task.id));
        let result = DllTaskResult {
            task,
            manifest: stage_dir.join("manifest.bin"),
            stage_dir,
        };
        // Its graphics can start moving into place while rendering goes on.
        // A publisher that has stopped is reported when it is joined.
        let _ = early.send(result.clone());
        results.push(result);
        let _ = completed_tasks.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = total_tasks;
        publish_parallel_progress(
            &reporter,
            &completed_frames,
            &reused_frames,
            &completed_images,
            frames,
            &work,
        );

        // Replace a service that has outgrown its budget.
        //
        // VSFilterMod holds every bitmap an image-tag subtitle loads for the
        // life of the process; one real track references 19 064 distinct 1080p
        // images and a service was measured at 27 GB before the allocator
        // killed it, taking the render down at 97%. Nothing short of process
        // exit gives that memory back, so the service is retired here, between
        // tasks — the one boundary the parent already splits the timeline on,
        // and which the merge is built to reconcile, so the output is
        // unchanged. The queue is shared, so the replacement simply carries on.
        if memory_budget_mb > 0 && service_mb > memory_budget_mb {
            input.write_all(&DLL_SERVER_STOP)?;
            input.flush()?;
            drop(input);
            drop(output);
            let status = child.wait()?;
            if !status.success() {
                bail!("DLL service {worker_id} exited with {status} while being recycled");
            }
            if render.log_format == LogFormat::Text {
                eprintln!(
                    "[parallel] service {worker_id} restarted at {service_mb} MB                      (budget {memory_budget_mb} MB)"
                );
            }
            child = spawn()?;
            let pipes = take_pipes(&mut child)?;
            input = pipes.0;
            output = pipes.1;
        }
    }
    input.write_all(&DLL_SERVER_STOP)?;
    input.flush()?;
    drop(input);
    // 先放掉读端再等它退出。留着一个没人读的管道，子进程只要还想写一个字节就会
    // 卡在写上，而父进程正卡在 wait 上——两边互相等。回收那条路本来就是这么做的。
    drop(output);
    let status = child.wait()?;
    if !status.success() {
        bail!("DLL service {worker_id} exited with {status}");
    }
    Ok(results)
}

/// Choose how many persistent render services to spawn.
///
/// `workload` is the number of frames that will actually be handed to
/// VSFilterMod — i.e. the plan's Render frames, not the whole timeline. Static
/// reuse and transparent skipping can cut that far below the frame count, and
/// sizing off the frame count then over-provisions: on a mostly-static track
/// eight services spent more on startup and merge than they saved, and ran
/// slower than four. Each service pays a real VSFilterMod startup, so a
/// service earns its place only once it owns a few hundred renders.
fn resolve_render_workers(requested: usize, workload: u64) -> usize {
    let detected = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let preferred = detected.saturating_sub(1).clamp(1, 8);
    let selected = if requested == 0 {
        // Renders/service before another service is worth its ~2 s startup.
        //
        // A render costs anywhere from ~12 ms (sparse text) to ~35 ms (dense
        // overlapping lines at 1080p), and the plan cannot know which it is
        // facing. The errors are asymmetric: over-provisioning a cheap workload
        // measured ~13% slower, while under-provisioning a dense one measured
        // over 2x slower. So lean low, and let genuinely tiny jobs stay serial.
        let useful_parallelism = usize::try_from(workload.saturating_add(63) / 64)
            .unwrap_or(usize::MAX)
            .max(1);
        preferred.min(useful_parallelism)
    } else {
        requested.clamp(1, 8)
    };
    selected.min(usize::try_from(workload.max(1)).unwrap_or(usize::MAX))
}

/// Megabytes one render service may reach before it is replaced.
///
/// VSFilterMod never frees an external bitmap it has loaded, so on a subtitle
/// built from an image sequence a service grows until the allocator kills it —
/// one was measured at 27 GB. Tearing the renderer down in-process does not help
/// (under the former AviSynth host it gave back ~20 MB of gigabytes), so the
/// service is replaced
/// outright; the only question is how often to pay the ~2 s that restart costs.
///
/// Services share one machine, so the budget is a share of installed RAM rather
/// than a fixed number. A service can also overshoot by up to one task's worth
/// before anyone looks, and `resolve_render_tasks` sizes a task at roughly one
/// budget, so the real peak is about twice this. A quarter of RAM each
/// therefore lands the whole set near half the machine.
fn service_memory_budget_mb(workers: usize) -> u64 {
    const FLOOR_MB: u64 = 512;
    const CEILING_MB: u64 = 2_048;
    let Some(total) = process::total_physical_memory_bytes() else {
        return FLOOR_MB;
    };
    let share = total / 4 / (workers.max(1) as u64) / (1024 * 1024);
    share.clamp(FLOOR_MB, CEILING_MB)
}

/// How many dynamic tasks to split the timeline into.
///
/// Not a knob: five tasks per service keeps the queue balanced without paying
/// for extra staging I/O, and the memory rule below can only raise that.
///
/// `workload` is the plan's **render** frames, not the timeline length. Memory
/// grows when VSFilterMod is actually asked for a frame; transparent and reused
/// frames cost nothing and must not inflate the task count. Counting the whole
/// timeline here is what produced 1 735 tasks for a job needing ~86, and every
/// extra boundary costs a duplicate bitmap the merge then has to reconcile.
fn resolve_render_tasks(
    workers: usize,
    workload: u64,
    budget_mb: u64,
    external_bitmaps: bool,
) -> usize {
    const TASKS_PER_SERVICE: usize = 5;
    let mut tasks = workers.saturating_mul(TASKS_PER_SERVICE).clamp(workers, 64);

    // A service is only checked against its budget between tasks, so a task is
    // also the longest it can run unwatched. That is fine for a text subtitle,
    // where memory is flat, but a subtitle drawing external bitmaps adds up to
    // one 1080p image per rendered frame — about 8 MB — and a coarse task can
    // take a service gigabytes past its budget before anyone looks. Where that
    // is possible, make tasks short enough that a single one cannot.
    if external_bitmaps && budget_mb > 0 {
        const MB_PER_FRAME: u64 = 9;
        let renders_per_task = (budget_mb / MB_PER_FRAME).max(1);
        let needed = workload.div_ceil(renders_per_task);
        tasks = tasks.max(usize::try_from(needed).unwrap_or(usize::MAX));
    }
    tasks.min(usize::try_from(workload.max(1)).unwrap_or(usize::MAX))
}

/// Move every task boundary forward, out of any span where beginning a task
/// would change what VSFilterMod lays out (see `ScheduleSpans::layout_unsafe`,
/// sorted and merged). Boundaries that collide or run off the
/// end are dropped, so there may be fewer tasks than asked for -- one, if the
/// whole timeline is unsafe.
fn snap_task_boundaries(
    tasks: Vec<DllServerTask>,
    unsafe_spans: &[(u64, u64)],
    frames: u64,
) -> Vec<DllServerTask> {
    let mut starts = vec![0_u64];
    for task in tasks.iter().skip(1) {
        let mut cut = task.start;
        // The last span starting at or before the cut is the only one that
        // can contain it.
        let index = unsafe_spans.partition_point(|&(start, _)| start <= cut);
        if let Some(&(_, end)) = index.checked_sub(1).map(|i| &unsafe_spans[i]) {
            if cut < end {
                cut = end;
            }
        }
        if cut < frames && starts.last().is_some_and(|&last| cut > last) {
            starts.push(cut);
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(id, &start)| DllServerTask {
            id: id as u64,
            start,
            end: starts.get(id + 1).copied().unwrap_or(frames),
        })
        .collect()
}

/// Cut the timeline into tasks carrying **equal amounts of estimated work**
/// (see `cost`), for the scheduler to hand out heaviest first.
///
/// Counting timeline frames gets this badly wrong, and so does counting
/// rendered frames, though less so:
///
/// * **Memory.** A service is only checked against its budget between tasks,
///   so a task is the longest it can run unwatched. Sized by timeline frames,
///   a dense block once put 227 renders in one task and services peaked at
///   3.7 GB against a 2 GB budget.
/// * **Merge cost.** Every boundary inside a static span makes the two
///   neighbouring tasks render the same bitmap, which the merge must prove
///   identical; a timeline-frame split produced 1 735 tasks and 7 751
///   duplicate bitmaps for a job that needs ~86.
/// * **The tail.** A film's image-sequence credits cost ~12 rendered frames'
///   work each and sit at the very end. Split by rendered frames, they filled
///   the last few tasks, which ran alone while the other services sat idle:
///   the last tenth of the progress took two thirds of the time.
///
/// Each cut lands right after the frame that fills its share; the frames up
/// to the next render ride along with the next task, at no cost.
fn split_dynamic_tasks(
    frames: u64,
    model: &cost::CostModel,
    task_count: usize,
) -> Vec<DllServerTask> {
    let task_count = task_count.max(1) as u64;
    let total = model.total();
    let mut starts = vec![0_u64];
    if total > 0 {
        for share in 1..task_count {
            let cut = model.frame_reaching((total * share).div_ceil(task_count));
            if cut < frames && starts.last().is_some_and(|&last| cut > last) {
                starts.push(cut);
            }
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(id, &start)| DllServerTask {
            id: id as u64,
            start,
            end: starts.get(id + 1).copied().unwrap_or(frames),
        })
        .collect()
}

fn render_source_with_frame_runs<S: FrameSource>(
    source: &mut S,
    output: &OutputArgs,
    rate: FrameRate,
    frame_runs: Option<&[FrameRun]>,
    model: Option<&cost::CostModel>,
    renderer: &str,
    parse_seconds: Duration,
) -> Result<()> {
    validate_output_extension(&output.output)?;
    let options = render_options(&output.render, rate)?;
    let mut reporter = ProgressReporter::new(output.render.progress, output.render.log_format);
    reporter.begin_phase(Phase::Render);
    let metadata = BdnMetadata {
        track_name: track_name(output.render.name.as_deref(), &output.output),
        language: output.render.language.clone(),
        video_format: output.render.video_format.clone(),
        frame_rate: rate,
        color_space: document_color_space(&output.render)?,
        palette_png: output.render.palette,
    };
    let mut writer = DirectStreamingBdnWriter::begin(&output.output, metadata, options.clone())?;
    // Serial routes have idle cores: offload quantize/encode to a bounded pool
    // so the render loop only pays the cheap tight-crop copy per bitmap. The
    // pool is drained before the XML is published, keeping output identical.
    let pool = PngPostProcessPool::new(png_post_process_jobs(), PNG_POST_PROCESS_BOUND);
    writer.attach_post_process(pool.handle());
    let summary = match render_frames_to_sink_with_frame_runs(
        source,
        &options,
        &mut writer,
        frame_runs,
        |current| {
            let mut snapshot = snapshot_from_progress(current);
            if let Some(model) = model {
                snapshot.work_done = model.before(current.source_frame + 1);
                snapshot.work_total = model.total();
            }
            reporter.report(snapshot)
        },
    ) {
        Ok(summary) => summary,
        Err(error) => {
            reporter.clear_line();
            writer.abort();
            return Err(error.into());
        }
    };
    if let Err(error) = writer.post_process_first_error() {
        reporter.clear_line();
        writer.abort();
        return Err(error.into());
    }
    let mut snapshot = snapshot_from_summary(&summary);
    reporter.finish_phase(snapshot);
    let render_seconds = reporter.begin_phase(Phase::Bdn);
    // Drain the pool first: `finish` publishes the XML manifest, which must
    // not reference a graphic that a drain thread is still encoding. The
    // writer's handle keeps the channel open, so take it back before joining.
    drop(writer.take_post_process());
    pool.finish()?;
    snapshot.closed_event_count = writer.event_count();
    writer.finish(summary)?;
    let timings = PhaseTimings {
        parse: parse_seconds,
        render: render_seconds,
        png: summary.timing.processing_and_output,
        bdn: reporter.phase_elapsed(),
        ..PhaseTimings::default()
    };
    reporter.summary(renderer, snapshot, timings, 1, 1, &output.output);
    Ok(())
}

fn snapshot_from_progress(current: RenderProgress) -> ProgressSnapshot {
    ProgressSnapshot {
        processed_frames: current.processed_frames,
        total_frames: current.total_frames,
        rendered_frames: current
            .processed_frames
            .saturating_sub(current.reused_frames),
        reused_frames: current.reused_frames,
        skipped_frames: 0,
        image_count: current.image_count,
        closed_event_count: current.closed_event_count,
        ..ProgressSnapshot::default()
    }
}

fn snapshot_from_summary(summary: &StreamRenderSummary) -> ProgressSnapshot {
    let processed = summary.processed_end - summary.processed_start;
    ProgressSnapshot {
        processed_frames: processed,
        total_frames: processed,
        rendered_frames: processed
            .saturating_sub(summary.reused_source_frames)
            .saturating_sub(summary.skipped_source_frames),
        reused_frames: summary.reused_source_frames,
        skipped_frames: summary.skipped_source_frames,
        image_count: summary.image_count,
        closed_event_count: summary.event_count,
        ..ProgressSnapshot::default()
    }
}

fn render_ass(args: RenderAssArgs) -> Result<()> {
    let output = OutputArgs {
        output: args
            .output
            .clone()
            .unwrap_or_else(|| default_ass_output_path(&args.input)),
        render: args.render.clone(),
    };
    validate_output_extension(&output.output)?;
    let rate = FrameRate::from_str(&output.render.fps)?;
    let metadata = inspect_subtitle(&args.input)?;
    // The canvas is the declared video format's raster, not the ASS PlayRes.
    // PlayRes is only the coordinate space the subtitle was authored in;
    // VSFilterMod scales it to the frame it is handed, exactly as it does when
    // the same file is played over the video. Rendering at PlayRes instead
    // would emit, say, a 640x360 canvas inside a document declaring `1080p`.
    let (width, height) = bdn_video_format_raster(&output.render.video_format)?;
    let frames = frames_for_subtitle(metadata.latest_end_seconds, rate)?;
    validate_canvas(width, height, frames)?;
    let parse_started = Instant::now();
    let frame_runs = (args.render.skip_inactive)
        .then(|| {
            subtitle_frame_runs(
                &args.input,
                rate,
                u64::from(frames),
                args.render.static_reuse,
            )
        })
        .transpose()?;
    let parse_seconds = parse_started.elapsed();
    let text_logs = args.render.log_format == LogFormat::Text;
    if text_logs {
        // Name the scaling when it happens, so a 640x360-authored subtitle
        // rendered onto a 1080p canvas does not look like a mistake.
        let scaling = match (metadata.width, metadata.height) {
            (Some(w), Some(h)) if (w, h) != (width, height) => {
                format!(" (PlayRes {w}x{h}, scaled)")
            }
            _ => String::new(),
        };
        eprintln!(
            "[parse] {} | {}x{}{scaling} | {} cue(s) | {:.2}s -> {frames} frames | {:.0} fps",
            metadata.format.name(),
            width,
            height,
            metadata.dialogue_count,
            metadata.latest_end_seconds,
            f64::from(rate.numerator()) / f64::from(rate.denominator()),
        );
    }
    if let Some(runs) = frame_runs.as_deref() {
        let count = |kind| {
            runs.iter()
                .filter(|run| run.kind == kind)
                .map(|run| run.end - run.start)
                .sum::<u64>()
        };
        let rendered = count(FrameRunKind::Render);
        let reused = count(FrameRunKind::Reuse);
        let transparent = count(FrameRunKind::Transparent);
        if text_logs {
            eprintln!(
                "[parse] plan: {rendered} rendered, {reused} reused, {transparent} transparent of {frames} frame(s) | {:.2}s",
                parse_seconds.as_secs_f64()
            );
        } else {
            println!(
                "{{\"type\":\"plan\",\"total_frames\":{frames},\"render_frames\":{rendered},\"reuse_frames\":{reused},\"transparent_frames\":{transparent},\"parse_seconds\":{:.3}}}",
                parse_seconds.as_secs_f64()
            );
        }
    }
    let plugin = match args.vsfiltermod_dll {
        Some(path) => path,
        None => default_vsfiltermod_dll()?,
    };
    if !plugin.is_file() {
        bail!(
            "VSFilterMod not found at {}; put it in the program's csri folder or pass --vsfiltermod-dll",
            plugin.display()
        );
    }
    report_subtitle_encoding(&args.input, text_logs)?;
    report_subtitle_images(&args.input)?;
    let source = SourceSpec(CsriSourceSpec {
        plugin,
        subtitle: args.input.clone(),
        width,
        height,
        fps_numerator: rate.numerator(),
        fps_denominator: rate.denominator(),
        frame_count: u64::from(frames),
    });
    // The render workload is the plan's Render frames when a plan exists; with
    // no plan (VFR, or skip-inactive off) every frame is rendered.
    let workload = frame_runs
        .as_deref()
        .map(|runs| {
            runs.iter()
                .filter(|run| run.kind == FrameRunKind::Render)
                .map(|run| run.end - run.start)
                .sum::<u64>()
        })
        .unwrap_or_else(|| u64::from(frames));
    let workers = resolve_render_workers(args.render_workers, workload);
    if workers > 1 {
        render_with_dynamic_scheduler(
            &source,
            &args.input,
            &output,
            rate,
            u64::from(frames),
            frame_runs.as_deref(),
            workload,
            args.render_workers,
            metadata.uses_external_bitmaps,
            args.render.skip_inactive,
            parse_seconds,
        )?;
    } else {
        render_with_frame_runs(&source, &output, frame_runs.as_deref(), parse_seconds)?;
    }
    // The BDN document is now published. Anything below is additive: if it
    // fails, the XML and its graphics still stand on their own.
    encode_pgs_streams(
        &output.output,
        args.render.pgs,
        args.render.pgs_matrix,
        args.render.pgs_on_infeasible,
        output.render.log_format,
    )
    .inspect_err(|_| {
        eprintln!(
            "[pgs] stream encoding failed; the BDN XML at {} is complete and unaffected",
            output.output.display()
        );
    })
}

/// Encode the published BDN document into Blu-ray streams.
///
/// Deliberately called only *after* the XML and every PNG are on disk and
/// published. The BDN document is the primary deliverable: it must survive any
/// failure in here, so this reports the error and returns it separately rather
/// than aborting the render that already succeeded.
fn encode_pgs_streams(
    xml: &Path,
    target: PgsTarget,
    matrix: PgsMatrix,
    on_infeasible: PgsInfeasible,
    log_format: LogFormat,
) -> Result<()> {
    let targets = match target {
        PgsTarget::Off => return Ok(()),
        PgsTarget::Sup => pgs_writer::Targets::SupOnly,
        PgsTarget::Pes => pgs_writer::Targets::PesOnly,
        PgsTarget::All => pgs_writer::Targets::SupAndPes,
    };
    // 打开编码器自己的进度上报。不打开的话这一步是完全静默的——XML 和全部 PNG
    // 都已经落盘，前端却还有好几分钟没有任何动静，看着就像"跑完了"。
    pgs_writer::install_progress(log_format == LogFormat::Json);
    let request = pgs_writer::EncodeRequest {
        bdn_xml: xml.to_path_buf(),
        output_stem: xml.to_path_buf(),
        targets,
        color_matrix: matrix.to_writer(),
        // Periodic redraw off, encoder threads automatic. Neither is an
        // option: a forced redraw only helps a player that starts mid-event,
        // and it costs a re-sent bitmap on every long line; the thread count
        // has no effect on the bytes produced, only on how fast they appear.
        redraw_period: 0.0,
        threads: 0,
        on_infeasible: on_infeasible.to_writer(),
    };
    let outcome = pgs_writer::encode(&request)?;

    // The encoder's compliance report is written in Chinese, and this is the
    // only non-ASCII output the CLI produces. Switch the console to UTF-8 for
    // just this report: see `console` for why it must not be held any wider.
    let _utf8_console = console::Utf8Output::install();
    let produced = |path: &Option<PathBuf>| {
        path.as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    };
    match log_format {
        LogFormat::Json => println!(
            "{{\"type\":\"pgs\",\"mode\":\"{}\",\"epochs\":{},\"compliant\":{},\"errors\":{},\"warnings\":{},\"average_bitrate\":{:.0},\"peak_bitrate\":{:.0},\"required_bitrate\":{:.0},\"sup\":{},\"pes\":{},\"mui\":{}}}",
            if outcome.strict { "strict" } else { "relaxed" },
            outcome.epochs,
            outcome.compliant,
            outcome.errors.len(),
            outcome.warnings.len(),
            outcome.average_bitrate,
            outcome.peak_bitrate,
            outcome.required_bitrate,
            progress::json_string(&produced(&outcome.sup)),
            progress::json_string(&produced(&outcome.pes)),
            progress::json_string(&produced(&outcome.mui)),
        ),
        LogFormat::Text => {
            eprintln!(
                "[pgs] {} mode | {} epoch(s) | {} | avg {:.0} kbps, peak {:.0} kbps, required {:.0} kbps",
                if outcome.strict { "strict" } else { "relaxed" },
                outcome.epochs,
                if outcome.compliant {
                    "compliance OK".to_owned()
                } else {
                    format!(
                        "{} error(s), {} warning(s)",
                        outcome.errors.len(),
                        outcome.warnings.len()
                    )
                },
                outcome.average_bitrate / 1000.0,
                outcome.peak_bitrate / 1000.0,
                outcome.required_bitrate / 1000.0,
            );
            for message in outcome.errors.iter().take(10) {
                eprintln!("[pgs]   error: {message}");
            }
            for message in outcome.warnings.iter().take(5) {
                eprintln!("[pgs]   warning: {message}");
            }
            for path in [&outcome.sup, &outcome.pes, &outcome.mui]
                .into_iter()
                .flatten()
            {
                eprintln!("[pgs] wrote {}", path.display());
            }
            if !outcome.strict {
                eprintln!(
                    "[pgs] relaxed SUP keeps the subtitle exactly as authored; mux it with tsMuxeR/mkvmerge. For Blu-ray authoring use --pgs all."
                );
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BdnEvent {
    forced: String,
    in_tc: String,
    out_tc: String,
    graphics: Vec<BdnGraphic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BdnGraphic {
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    filename: String,
}

fn bdn_diff(args: BdnDiffArgs) -> Result<()> {
    let left = parse_bdn(&args.left)?;
    let right = parse_bdn(&args.right)?;
    let mut differences = 0usize;
    if left.len() != right.len() {
        eprintln!(
            "[diff] Event count differs: reference={} candidate={}",
            left.len(),
            right.len()
        );
        differences += 1;
    }
    let left_dir = args
        .left
        .parent()
        .context("reference XML has no parent directory")?;
    let right_dir = args
        .right
        .parent()
        .context("candidate XML has no parent directory")?;
    for (index, (reference, candidate)) in left.iter().zip(&right).enumerate() {
        let display_index = index + 1;
        if (
            reference.forced.as_str(),
            reference.in_tc.as_str(),
            reference.out_tc.as_str(),
        ) != (
            candidate.forced.as_str(),
            candidate.in_tc.as_str(),
            candidate.out_tc.as_str(),
        ) {
            eprintln!(
                "[diff] Event {display_index} timing differs: reference={}..{} forced={}, candidate={}..{} forced={}",
                reference.in_tc,
                reference.out_tc,
                reference.forced,
                candidate.in_tc,
                candidate.out_tc,
                candidate.forced
            );
            differences += 1;
        }
        if reference.graphics.len() != candidate.graphics.len() {
            eprintln!(
                "[diff] Event {display_index} graphic count differs: reference={} candidate={}",
                reference.graphics.len(),
                candidate.graphics.len()
            );
            differences += 1;
        }
        let reference_pixels = composite_event(left_dir, reference)?;
        let candidate_pixels = composite_event(right_dir, candidate)?;
        let pixel_diff =
            compare_composited_pixels(&reference_pixels, &candidate_pixels, args.pixel_tolerance);
        if pixel_diff.different_pixels > 0 {
            eprintln!(
                "[diff] Event {display_index} pixels differ: {} coordinates, max RGBA channel delta={}",
                pixel_diff.different_pixels, pixel_diff.max_channel_delta
            );
            differences += 1;
        }
    }
    if differences == 0 {
        eprintln!("[diff] Equal: event timing, geometry and decoded PNG pixels match.");
        return Ok(());
    }
    bail!("BDN comparison found {differences} difference group(s)")
}

fn parse_bdn(path: &Path) -> Result<Vec<BdnEvent>> {
    let xml =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut events = Vec::new();
    let mut remainder = xml.as_str();
    while let Some(start) = remainder.find("<Event ") {
        remainder = &remainder[start..];
        let open_end = remainder.find('>').context("unterminated Event tag")?;
        let attributes = parse_xml_attributes(&remainder[..=open_end])?;
        let body_end = remainder
            .find("</Event>")
            .context("unterminated Event body")?;
        let body = &remainder[open_end + 1..body_end];
        let mut graphics = Vec::new();
        let mut graphic_remainder = body;
        while let Some(graphic_start) = graphic_remainder.find("<Graphic ") {
            graphic_remainder = &graphic_remainder[graphic_start..];
            let graphic_open_end = graphic_remainder
                .find('>')
                .context("unterminated Graphic tag")?;
            let graphic_attributes = parse_xml_attributes(&graphic_remainder[..=graphic_open_end])?;
            let graphic_close = graphic_remainder
                .find("</Graphic>")
                .context("unterminated Graphic body")?;
            let filename = graphic_remainder[graphic_open_end + 1..graphic_close]
                .trim()
                .to_owned();
            graphics.push(BdnGraphic {
                width: required_xml_attribute(&graphic_attributes, "Width")?.parse()?,
                height: required_xml_attribute(&graphic_attributes, "Height")?.parse()?,
                x: required_xml_attribute(&graphic_attributes, "X")?.parse()?,
                y: required_xml_attribute(&graphic_attributes, "Y")?.parse()?,
                filename,
            });
            graphic_remainder = &graphic_remainder[graphic_close + "</Graphic>".len()..];
        }
        events.push(BdnEvent {
            forced: required_xml_attribute(&attributes, "Forced")?.to_owned(),
            in_tc: required_xml_attribute(&attributes, "InTC")?.to_owned(),
            out_tc: required_xml_attribute(&attributes, "OutTC")?.to_owned(),
            graphics,
        });
        remainder = &remainder[body_end + "</Event>".len()..];
    }
    Ok(events)
}

fn parse_xml_attributes(tag: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    let mut input = tag
        .trim_start_matches('<')
        .split_once(char::is_whitespace)
        .map(|(_, remaining)| remaining)
        .unwrap_or_default()
        .trim_end_matches('>')
        .trim();
    while !input.is_empty() {
        let key_end = input
            .find('=')
            .context("XML attribute has no '=' separator")?;
        let key = input[..key_end].trim();
        let value_start = input[key_end + 1..].trim_start();
        let quoted = value_start
            .strip_prefix('"')
            .context("XML attribute value is not quoted")?;
        let value_end = quoted
            .find('"')
            .context("unterminated XML attribute value")?;
        values.insert(key.to_owned(), quoted[..value_end].to_owned());
        input = quoted[value_end + 1..].trim_start();
    }
    Ok(values)
}

fn required_xml_attribute<'a>(
    attributes: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str> {
    attributes
        .get(name)
        .map(String::as_str)
        .with_context(|| format!("missing XML attribute {name}"))
}

fn composite_event(directory: &Path, event: &BdnEvent) -> Result<BTreeMap<(i32, i32), [u8; 4]>> {
    let mut pixels = BTreeMap::new();
    for graphic in &event.graphics {
        let decoded = decode_png(&directory.join(&graphic.filename))?;
        if (decoded.width, decoded.height) != (graphic.width, graphic.height) {
            bail!(
                "PNG dimensions do not match BDN Graphic for {}: PNG={}x{}, XML={}x{}",
                graphic.filename,
                decoded.width,
                decoded.height,
                graphic.width,
                graphic.height
            );
        }
        for y in 0..graphic.height {
            for x in 0..graphic.width {
                let offset = ((y * graphic.width + x) * 4) as usize;
                let pixel: [u8; 4] = decoded.pixels[offset..offset + 4]
                    .try_into()
                    .expect("PNG pixel slice has four bytes");
                if pixel[3] != 0 {
                    pixels.insert((graphic.x + x as i32, graphic.y + y as i32), pixel);
                }
            }
        }
    }
    Ok(pixels)
}

#[derive(Debug)]
struct DecodedPng {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

fn decode_png(path: &Path) -> Result<DecodedPng> {
    let file =
        fs::File::open(path).with_context(|| format!("cannot open PNG {}", path.display()))?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .with_context(|| format!("cannot decode PNG header {}", path.display()))?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buffer)
        .with_context(|| format!("cannot decode PNG pixels {}", path.display()))?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        bail!("PNG did not decode to RGBA8: {}", path.display());
    }
    buffer.truncate(info.buffer_size());
    Ok(DecodedPng {
        width: info.width,
        height: info.height,
        pixels: buffer,
    })
}

#[derive(Debug, Default)]
struct PixelDifference {
    different_pixels: usize,
    max_channel_delta: u8,
}

fn compare_composited_pixels(
    reference: &BTreeMap<(i32, i32), [u8; 4]>,
    candidate: &BTreeMap<(i32, i32), [u8; 4]>,
    tolerance: u8,
) -> PixelDifference {
    let mut difference = PixelDifference::default();
    let coordinates = reference
        .keys()
        .chain(candidate.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for coordinate in coordinates {
        let left = reference.get(&coordinate).copied().unwrap_or([0; 4]);
        let right = candidate.get(&coordinate).copied().unwrap_or([0; 4]);
        let delta = left
            .into_iter()
            .zip(right)
            .map(|(left, right)| left.abs_diff(right))
            .max()
            .expect("RGBA has four channels");
        if delta > tolerance {
            difference.different_pixels += 1;
            difference.max_channel_delta = difference.max_channel_delta.max(delta);
        }
    }
    difference
}

fn render_options(args: &RenderOptionsArgs, rate: FrameRate) -> Result<RenderOptions> {
    let (auto_crop, buffer_optimization, allow_ugly_split) = image_mode_options(args.image_mode);
    Ok(RenderOptions {
        frame_rate: rate,
        overwrite: args.overwrite,
        jobs: 1,
        auto_crop,
        buffer_optimization,
        allow_ugly_split,
        ..RenderOptions::default()
    })
}

#[cfg(test)]
fn parse_bdn_timecode(value: &str, rate: FrameRate) -> Result<u64> {
    let values = value
        .split(':')
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("invalid BDN timecode '{value}'"))?;
    let [hours, minutes, seconds, frames]: [u64; 4] = values
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid BDN timecode '{value}'"))?;
    if minutes >= 60 || seconds >= 60 || frames >= u64::from(rate.nominal_fps()) {
        bail!("BDN timecode fields are out of range: '{value}'");
    }
    hours
        .checked_mul(3_600)
        .and_then(|value| value.checked_add(minutes * 60))
        .and_then(|value| value.checked_add(seconds))
        .and_then(|value| value.checked_mul(u64::from(rate.nominal_fps())))
        .and_then(|value| value.checked_add(frames))
        .context("BDN timecode is outside the supported range")
}

/// `Name Title` in the BDN document's Description.
///
/// Not an option. Blu-ray authoring tools read the track name from their own
/// project, not from the BDN, so this string only ever travelled from one of
/// our own fields into an attribute nobody consumes.
const BDN_TRACK_NAME: &str = "Undefined";

/// Reject an output path this build cannot actually produce.
///
/// The original bdnify switches to its PGS writer on a `.sup` extension.
/// This build has no PGS writer, and silently writing a BDN XML document into a
/// file named `.sup` would hand the user something that looks like a subtitle
/// stream and is not one. Fail loudly instead.
fn validate_output_extension(output: &Path) -> Result<()> {
    let extension = output
        .extension()
        .map(|value| value.to_string_lossy().to_ascii_lowercase());
    match extension.as_deref() {
        Some("sup") | Some("pes") => bail!(
            "PGS/SUP output is not implemented; {} would receive a BDN XML document. Write a .xml output and convert it with a PGS muxer instead",
            output.display()
        ),
        _ => Ok(()),
    }
}

/// Resolve a `--video-format` name to the canvas it denotes.
fn bdn_video_format_raster(name: &str) -> Result<(u32, u32)> {
    bdnify_core::video_format_raster(name).with_context(|| {
        format!(
            "unknown --video-format {name}; expected one of {}",
            bdnify_core::VIDEO_FORMAT_RASTERS
                .iter()
                .map(|&(format, _, _)| format)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

/// Title for `<Name Title>`: `--name` when given, else the output file
/// name — the same fallback Scenarist applies when the element is absent,
/// so the document and the imported asset always carry the same name
/// instead of "Undefined".
fn track_name(name: Option<&str>, output: &Path) -> String {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            output
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| BDN_TRACK_NAME.to_owned())
}

/// The colour-space declaration to write in `colorSpace`. Only an explicit
/// `--pgs-matrix` choice is an authored declaration; `auto` returns `None`
/// so the encoder's content-aware inference is not pre-empted by a guess.
fn document_color_space(render: &RenderOptionsArgs) -> Result<Option<ColorSpace>> {
    bdn_video_format_raster(&render.video_format)?;
    Ok(match render.pgs_matrix {
        // `auto` is not an authored colour-space declaration. Leave the
        // non-standard annotation out so the encoder and downstream SUPes
        // both inspect the rendered graphics instead of freezing a
        // height-only guess into the document.
        PgsMatrix::Auto => None,
        PgsMatrix::Bt601 => Some(ColorSpace::Bt601),
        PgsMatrix::Bt709 => Some(ColorSpace::Bt709),
        PgsMatrix::Bt2020 => Some(ColorSpace::Bt2020),
    })
}

fn validate_canvas(width: u32, height: u32, frames: u32) -> Result<()> {
    if width < 8 || height < 8 {
        bail!("width and height must be at least 8");
    }
    if frames == 0 {
        bail!("frames must be greater than zero");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SubtitleMetadata {
    format: SubtitleFormat,
    /// Authoring resolution. ASS declares it as `PlayRes`; SRT has no such
    /// notion, so it stays `None` and the canvas is simply `--video-format`.
    width: Option<u32>,
    height: Option<u32>,
    dialogue_count: u32,
    latest_end_seconds: f64,
    /// Whether any line draws an external bitmap through VSFilterMod's
    /// image tag. Those bitmaps make a render service grow without bound, so
    /// their presence changes how the timeline is divided between tasks.
    uses_external_bitmaps: bool,
}

/// Read the header facts the render needs: how long the subtitle runs, how many
/// lines it has, and what it was authored against.
fn inspect_subtitle(path: &Path) -> Result<SubtitleMetadata> {
    let format = SubtitleFormat::of(path).with_context(|| {
        format!(
            "{} is not a subtitle this tool renders; expected one of {}",
            path.display(),
            SubtitleFormat::EXTENSIONS
                .map(|e| format!(".{e}"))
                .join(", ")
        )
    })?;
    let bytes = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    let mut metadata = SubtitleMetadata {
        format,
        width: None,
        height: None,
        dialogue_count: 0,
        latest_end_seconds: 0.0,
        uses_external_bitmaps: frame_source_csri::images::mentions_images(text),
    };
    match format {
        SubtitleFormat::Ass => inspect_ass_body(text, &mut metadata)?,
        SubtitleFormat::Srt => inspect_srt_body(text, &mut metadata)?,
    }
    if metadata.dialogue_count == 0 {
        bail!(
            "{} contains no {} cues to render",
            path.display(),
            format.name()
        );
    }
    Ok(metadata)
}

fn inspect_ass_body(text: &str, metadata: &mut SubtitleMetadata) -> Result<()> {
    for raw in text.lines() {
        let line = raw.trim();
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("PlayResX") {
            metadata.width = Some(parse_ass_dimension(value, "PlayResX")?);
        } else if name.trim().eq_ignore_ascii_case("PlayResY") {
            metadata.height = Some(parse_ass_dimension(value, "PlayResY")?);
        } else if name.trim().eq_ignore_ascii_case("Dialogue") {
            let mut values = value.splitn(4, ',');
            let _layer = values.next();
            let _start = values.next();
            let end = values.next().context("ASS Dialogue line has no end time")?;
            metadata.dialogue_count += 1;
            metadata.latest_end_seconds = metadata
                .latest_end_seconds
                .max(parse_ass_timestamp(end.trim())?);
        }
    }
    Ok(())
}

/// SubRip: every cue is a `-->` line. Counting those is enough here; the
/// planner does the careful parse.
fn inspect_srt_body(text: &str, metadata: &mut SubtitleMetadata) -> Result<()> {
    for raw in text.lines() {
        let Some((_, right)) = raw.split_once("-->") else {
            continue;
        };
        let end = right
            .split_whitespace()
            .next()
            .context("SRT cue has no end time")?;
        metadata.dialogue_count += 1;
        metadata.latest_end_seconds = metadata.latest_end_seconds.max(parse_srt_timestamp(end)?);
    }
    Ok(())
}

fn parse_srt_timestamp(value: &str) -> Result<f64> {
    let value = value.trim();
    let (clock, fraction) = value.rsplit_once([',', '.']).unwrap_or((value, "0"));
    let parts = clock.split(':').collect::<Vec<_>>();
    if parts.len() != 3 {
        bail!("invalid SRT timestamp '{value}', expected HH:MM:SS,mmm");
    }
    let hours = parts[0].trim().parse::<u64>()?;
    let minutes = parts[1].trim().parse::<u64>()?;
    let seconds = parts[2].trim().parse::<u64>()?;
    let milliseconds = format!("0.{fraction}")
        .parse::<f64>()
        .with_context(|| format!("invalid SRT timestamp '{value}'"))?;
    if minutes >= 60 || seconds >= 60 {
        bail!("SRT timestamp fields are out of range: '{value}'");
    }
    Ok(hours as f64 * 3_600.0 + minutes as f64 * 60.0 + seconds as f64 + milliseconds)
}

fn parse_ass_dimension(value: &str, name: &str) -> Result<u32> {
    value
        .trim()
        .parse::<u32>()
        .with_context(|| format!("invalid {name} in ASS Script Info"))
}

fn parse_ass_timestamp(value: &str) -> Result<f64> {
    let parts = value.trim().split(':').collect::<Vec<_>>();
    if parts.len() != 3 {
        bail!("invalid ASS timestamp '{value}', expected H:MM:SS.CC");
    }
    let hours = parts[0].parse::<u64>()?;
    let minutes = parts[1].parse::<u64>()?;
    let seconds = parts[2]
        .parse::<f64>()
        .with_context(|| format!("invalid ASS timestamp '{value}'"))?;
    if minutes >= 60 || !(0.0..60.0).contains(&seconds) {
        bail!("ASS timestamp fields are out of range: '{value}'");
    }
    Ok(hours as f64 * 3_600.0 + minutes as f64 * 60.0 + seconds)
}

fn frames_for_subtitle(latest_end_seconds: f64, rate: FrameRate) -> Result<u32> {
    let frames = (latest_end_seconds * f64::from(rate.numerator()) / f64::from(rate.denominator()))
        .ceil()
        + 1.0;
    u32::try_from(frames as u64)
        .context("subtitle duration is too long to express as a frame count")
}

/// Names a VSFilterMod build goes by on this platform, most expected first.
///
/// Upstream ships `VSFilterMod.dll` (Windows only). The cross-platform build is
/// a Meson `shared_module`, which is `vsfiltermod.so` / `.dylib` with no `lib`
/// prefix; the prefixed forms cover a build made as an ordinary shared library.
/// Windows file names are case-insensitive, so one spelling covers both.
fn renderer_plugin_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["VSFilterMod.dll"]
    } else if cfg!(target_os = "macos") {
        &["vsfiltermod.dylib", "libvsfiltermod.dylib"]
    } else {
        &["vsfiltermod.so", "libvsfiltermod.so"]
    }
}

/// Directories searched for a VSFilterMod module, most specific first.
///
/// Portable packages keep the renderer in a visible `csri` directory. Inside a
/// macOS `.app` that directory lives in `Contents/Resources/csri`; elsewhere it
/// is simply beside the executable. The legacy beside-executable location is
/// still accepted so existing development layouts do not break.
fn renderer_search_dirs(executable_dir: &std::path::Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    if executable_dir
        .file_name()
        .is_some_and(|name| name == "MacOS")
    {
        if let Some(contents) = executable_dir
            .parent()
            .filter(|p| p.file_name().is_some_and(|name| name == "Contents"))
        {
            dirs.push(contents.join("Resources").join("csri"));
        }
    }
    dirs.push(executable_dir.join("csri"));
    dirs.push(executable_dir.to_path_buf());
    dirs
}

/// The VSFilterMod build to use when `--vsfiltermod-dll` was not given.
///
/// Release packages use `csri/VSFilterMod.*`; returning that canonical path in
/// the not-found case makes the error tell the user exactly where it belongs.
fn default_vsfiltermod_dll() -> Result<PathBuf> {
    let executable = std::env::current_exe().context("cannot determine executable location")?;
    let directory = executable
        .parent()
        .context("executable has no parent directory")?;
    let names = renderer_plugin_names();
    let dirs = renderer_search_dirs(directory);
    for dir in &dirs {
        if let Some(path) = names
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
        {
            return Ok(path);
        }
    }
    Ok(dirs[0].join(names[0]))
}

/// Say what the renderer will be handed, when that differs from the file.
///
/// The conversion itself happens inside the CSRI source, in every process that
/// opens the subtitle (see `frame_source_csri::encoding`): VSFilterMod only ever
/// receives UTF-8 with a byte-order mark. This reads the file once more in the
/// parent purely so the log says so -- a legacy file silently re-decoded would
/// be a confusing thing to discover later.
fn report_subtitle_encoding(input: &Path, text_logs: bool) -> Result<()> {
    use frame_source_csri::encoding::{self, CodePageSource, Normalisation};

    let bytes = fs::read(input).with_context(|| format!("cannot read {}", input.display()))?;
    let (_, what) = encoding::normalise(bytes);
    let message = match what {
        Normalisation::Unchanged | Normalisation::BomAdded => return Ok(()),
        Normalisation::Transcoded {
            code_page,
            source,
            replaced,
        } => {
            let from = match source {
                CodePageSource::ScriptCharset(charset) => {
                    format!("the charset its styles declare ({charset})")
                }
                CodePageSource::System => "the system code page".to_string(),
            };
            let lost = if replaced == 0 {
                String::new()
            } else {
                format!("; {replaced} byte sequence(s) did not decode and became U+FFFD")
            };
            format!(
                "[parse] subtitle is not UTF-8; decoded as code page {code_page}, from {from}{lost}"
            )
        }
        Normalisation::Undecodable => {
            "[parse] warning: subtitle is neither UTF-8 nor decodable on this platform;
             it goes to the renderer unchanged. Re-save it as UTF-8 if the text comes out wrong"
                .to_string()
        }
    };
    if text_logs {
        eprintln!("{message}");
    }
    Ok(())
}

/// Say where the images that `\1img`..`\4img` name were found.
///
/// Like the encoding, the paths are resolved inside the CSRI source, in every
/// process that opens the subtitle (see `frame_source_csri::images`); this
/// resolves them once more in the parent so the log says which images were
/// found away from the path written, and which were not found at all. Printed
/// in both log formats: a missing image is not skipped by the renderer -- the
/// shape it was to texture is filled with the plain style colour, typically a
/// full-frame block -- and the GUI shows plain stderr lines.
fn report_subtitle_images(input: &Path) -> Result<()> {
    use frame_source_csri::{encoding, images};

    const LISTED: usize = 10;

    let bytes = fs::read(input).with_context(|| format!("cannot read {}", input.display()))?;
    let (script, _) = encoding::normalise(bytes);
    let (_, report) = images::relink(&script, input);
    if report.referenced == 0 {
        return Ok(());
    }
    let found = report.referenced - report.missing.len();
    let mut summary = format!(
        "[parse] images: {} referenced, {found} found",
        report.referenced
    );
    if !report.relinked.is_empty() {
        summary.push_str(&format!(
            " ({} relative to the subtitle's folder, e.g. {} -> {})",
            report.relinked.len(),
            report.relinked[0].0,
            report.relinked[0].1.display()
        ));
    }
    eprintln!("{summary}");
    if !report.missing.is_empty() {
        eprintln!(
            "[parse] warning: {} image(s) not found, neither as written nor relative to {}; \
             VSFilterMod fills those shapes with the plain style colour instead (often a full-screen block):",
            report.missing.len(),
            input
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .display()
        );
        for path in report.missing.iter().take(LISTED) {
            eprintln!("[parse] warning:   {path}");
        }
        if report.missing.len() > LISTED {
            eprintln!(
                "[parse] warning:   ... and {} more",
                report.missing.len() - LISTED
            );
        }
    }
    Ok(())
}

/// Where a render writes when `-o` is not given: a folder beside the subtitle,
/// named after it, holding the XML and every PNG.
fn default_ass_output_path(input: &Path) -> PathBuf {
    let directory = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input.file_stem().unwrap_or(input.as_os_str());
    let mut xml_name = PathBuf::from(stem);
    xml_name.set_extension("xml");
    directory.join(stem).join(xml_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_boundaries_move_out_of_unsafe_spans() {
        let task = |id, start, end| DllServerTask { id, start, end };
        let tasks = vec![
            task(0, 0, 100),
            task(1, 100, 200),
            task(2, 200, 300),
            task(3, 300, 400),
        ];
        // 100 is safe; 200 sits in 150..260 and moves to 260; 300 sits in
        // 280..450, past the end, and is dropped.
        let snapped = snap_task_boundaries(tasks, &[(150, 260), (280, 450)], 400);
        let bounds: Vec<(u64, u64, u64)> = snapped.iter().map(|t| (t.id, t.start, t.end)).collect();
        assert_eq!(bounds, vec![(0, 0, 100), (1, 100, 260), (2, 260, 400)]);
        // Everything unsafe: one task.
        let one = snap_task_boundaries(vec![task(0, 0, 50), task(1, 50, 100)], &[(0, 100)], 100);
        assert_eq!(one.len(), 1);
        assert_eq!((one[0].start, one[0].end), (0, 100));
    }

    #[test]
    fn parallel_file_work_runs_everything_once_and_reports_the_earliest_failure() {
        let items: Vec<u32> = (0..5_000).collect();
        let seen: Vec<AtomicUsize> = items.iter().map(|_| AtomicUsize::new(0)).collect();
        for_each_in_parallel(&items, &|_| {}, &|&item| {
            seen[item as usize].fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        assert!(seen.iter().all(|count| count.load(Ordering::Relaxed) == 1));

        for _ in 0..20 {
            let error = for_each_in_parallel(&items, &|_| {}, &|&item| {
                if item == 1_234 || item == 4_000 {
                    bail!("item {item}");
                }
                Ok(())
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "item 1234");
        }
    }

    #[test]
    fn worker_hash_covers_exactly_what_the_crops_publish() {
        let (width, height) = (16_u32, 8_u32);
        let mut frame = vec![0_u8; (width * height * 4) as usize];
        let crops = [Crop {
            x: 3,
            y: 2,
            width: 5,
            height: 3,
        }];
        let at = |x: u32, y: u32| ((y * width + x) * 4) as usize;
        frame[at(4, 3)..at(4, 3) + 4].copy_from_slice(&[10, 20, 30, 255]);
        let base = hash_worker_image(&frame, width, &crops);
        assert_eq!(base, hash_worker_image(&frame.clone(), width, &crops));

        let mut outside = frame.clone();
        outside[at(0, 0) + 1] = 99;
        assert_eq!(base, hash_worker_image(&outside, width, &crops));

        let mut inside = frame.clone();
        inside[at(7, 4) + 2] = 1;
        assert_ne!(base, hash_worker_image(&inside, width, &crops));

        let moved = [Crop {
            x: 2,
            y: 2,
            width: 5,
            height: 3,
        }];
        assert_ne!(base, hash_worker_image(&frame, width, &moved));
    }

    #[test]
    fn reads_case_insensitive_ass_metadata_and_latest_end() {
        let path =
            std::env::temp_dir().join(format!("bdnify-ass-metadata-{}.ass", std::process::id()));
        fs::write(
            &path,
            "[Script Info]\nplayresx: 1280\nPLAYRESY: 720\n[Events]\nDialogue: 0,0:00:01.20,0:00:02.50,Default,,0,0,0,,one\nDialogue: 0,0:01:00.00,0:01:02.75,Default,,0,0,0,,two\n",
        )
        .unwrap();
        let metadata = inspect_subtitle(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(metadata.width, Some(1280));
        assert_eq!(metadata.height, Some(720));
        assert_eq!(metadata.dialogue_count, 2);
        assert!((metadata.latest_end_seconds - 62.75).abs() < f64::EPSILON);
    }

    fn temp_file(name: &str, contents: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "bdnify-{}-{:?}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn reads_srt_cue_count_and_latest_end() {
        let path = temp_file(
            "cues.srt",
            b"1\r\n00:00:01,200 --> 00:00:02,500\r\none\r\n\r\n2\r\n00:01:00,000 --> 00:01:02,750\r\ntwo\r\n",
        );
        let metadata = inspect_subtitle(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(metadata.format, SubtitleFormat::Srt);
        assert_eq!(metadata.dialogue_count, 2);
        assert!((metadata.latest_end_seconds - 62.75).abs() < 1e-9);
        // SubRip declares no authoring resolution; the canvas is --video-format.
        assert_eq!((metadata.width, metadata.height), (None, None));
    }

    #[test]
    fn rejects_files_that_are_not_subtitles_this_tool_renders() {
        let path = temp_file("notes.txt", b"hello");
        let error = inspect_subtitle(&path).unwrap_err().to_string();
        fs::remove_file(&path).unwrap();
        assert!(error.contains(".srt"), "{error}");
    }

    #[test]
    fn calculates_one_frame_of_padding_after_ass_end() {
        let rate = FrameRate::new(24, 1, 24);
        assert_eq!(frames_for_subtitle(2.0, rate).unwrap(), 49);
        assert_eq!(frames_for_subtitle(2.01, rate).unwrap(), 50);
    }

    #[test]
    fn rejects_output_extensions_this_build_cannot_produce() {
        for name in ["out.sup", "out.SUP", "out.pes", "sub.Sup"] {
            assert!(
                validate_output_extension(Path::new(name)).is_err(),
                "{name} must be rejected"
            );
        }
        for name in ["out.xml", "out.XML", "out", "sub.xml.bak"] {
            assert!(
                validate_output_extension(Path::new(name)).is_ok(),
                "{name} must be accepted"
            );
        }
    }

    #[test]
    fn rejects_invalid_ass_timestamp() {
        assert!(parse_ass_timestamp("0:61:00.00").is_err());
        assert!(parse_ass_timestamp("not-a-time").is_err());
    }

    fn render_ass_render_options(extra: &[&str]) -> RenderOptionsArgs {
        let mut argv = vec!["bdnify", "render-ass", "subtitle.ass"];
        argv.extend_from_slice(extra);
        let cli = Cli::try_parse_from(argv).expect("render-ass should parse");
        let Command::RenderAss(args) = cli.command else {
            panic!("render-ass command should parse");
        };
        args.render
    }

    #[test]
    fn accepts_boolean_options_as_explicit_values() {
        let render = render_ass_render_options(&["--palette", "false"]);
        assert!(!render.palette);
    }

    #[test]
    fn parses_pgs_infeasible_policy() {
        assert_eq!(
            render_ass_render_options(&[]).pgs_on_infeasible,
            PgsInfeasible::Drop
        );
        for (value, expected) in [
            ("drop", PgsInfeasible::Drop),
            ("keep", PgsInfeasible::Keep),
            ("fail", PgsInfeasible::Fail),
        ] {
            assert_eq!(
                render_ass_render_options(&["--pgs-on-infeasible", value]).pgs_on_infeasible,
                expected
            );
        }
    }

    #[test]
    fn auto_matrix_leaves_color_space_unannotated() {
        assert_eq!(
            document_color_space(&render_ass_render_options(&[])).unwrap(),
            None
        );
        for (value, expected) in [
            ("601", Some(ColorSpace::Bt601)),
            ("709", Some(ColorSpace::Bt709)),
            ("2020", Some(ColorSpace::Bt2020)),
        ] {
            assert_eq!(
                document_color_space(&render_ass_render_options(&["--pgs-matrix", value])).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn defaults_to_dual_window_layout() {
        let render = render_ass_render_options(&[]);
        assert_eq!(render.image_mode, ImageMode::DualWindow);
    }

    /// 位图模式是裁剪策略的唯一来源。返回 `(auto_crop, buffer_optimization,
    /// allow_ugly_split)`：双窗口自己裁，全屏帧不裁，`auto_crop` 那条单窗口
    /// 旧路已随 `single-window` 一起移除，所以恒为 false。
    #[test]
    fn image_mode_maps_to_layout() {
        let rate = FrameRate::new(24, 1, 24);
        for (value, expected) in [
            ("dual-window", (false, true, false)),
            ("full-frame", (false, false, false)),
        ] {
            let render = render_ass_render_options(&["--image-mode", value]);
            let options = render_options(&render, rate).unwrap();
            assert_eq!(
                (
                    options.auto_crop,
                    options.buffer_optimization,
                    options.allow_ugly_split
                ),
                expected,
                "image mode {value}"
            );
        }
    }

    #[test]
    fn parses_bdn_timecode_at_nominal_frame_rate() {
        assert_eq!(
            parse_bdn_timecode("01:02:03:04", FrameRate::new(24, 1, 24)).unwrap(),
            ((3_600 + 120 + 3) * 24 + 4) as u64
        );
    }

    #[test]
    fn defaults_ass_output_to_a_sibling_directory_named_after_the_ass() {
        assert_eq!(
            default_ass_output_path(Path::new(r"D:\Subs\episode.ass")),
            PathBuf::from(r"D:\Subs\episode\episode.xml")
        );
    }

    #[test]
    fn render_ass_allows_its_default_output_path() {
        let cli = Cli::try_parse_from(["bdnify", "render-ass", "subtitle.ass"])
            .expect("render-ass should not require --output");
        let Command::RenderAss(args) = cli.command else {
            panic!("render-ass command should parse");
        };
        assert!(args.output.is_none());
    }
}
