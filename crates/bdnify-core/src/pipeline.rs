use std::time::{Duration, Instant};

use crate::pixel::{clear_transparent_u32, match_and_clear_u32};
use crate::{Bounds, CoreError, Crop, Frame, FrameRate, FrameView, Result};

pub trait FrameSource {
    fn dimensions(&self) -> (u32, u32);
    fn frame_count(&self) -> u64;
    fn read_frame(&mut self, index: u64) -> Result<Frame>;

    /// Return a source frame after the pipeline has consumed it.  Ordinary
    /// decoders can use the default drop behavior; sources that own a mutable
    /// native canvas may retain one buffer and refill it for the next frame.
    /// This keeps long dynamic 1080p renders bounded instead of repeatedly
    /// asking the system allocator for a new full-frame block.
    fn recycle_frame(&mut self, _frame: Frame) {}

    /// Whether every fully transparent pixel this source returns is already
    /// all zero bytes. The pipeline then skips its own clearing pass and
    /// compares frames with a plain `memcmp`; both give exactly what clearing
    /// first would, since clearing such a frame changes nothing. Say `true`
    /// only when it holds for every frame.
    fn transparent_pixels_are_zero(&self) -> bool {
        false
    }

    fn with_frame<T, F>(&mut self, index: u64, consume: F) -> Result<T>
    where
        F: FnOnce(FrameView<'_>) -> Result<T>,
    {
        let frame = self.read_frame(index)?;
        consume(frame.view())
    }
}

/// How a contiguous source-frame range is advanced by the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRunKind {
    /// Request every frame from the backing renderer.
    Render,
    /// Advance as transparent without requesting source pixels.
    Transparent,
    /// Hold the currently active bitmap without requesting source pixels.
    ///
    /// The planner may only emit this for a span it has proven cannot change:
    /// a constant set of subtitle lines, none of which carries a time-varying
    /// override tag or effect. The span's own first frame is never part of a
    /// `Reuse` run — the planner renders it — so the held bitmap is always the
    /// one the span actually starts with. A worker that begins *inside* a
    /// `Reuse` run has no active bitmap yet, so it seeds itself by rendering
    /// that run's first frame before holding it.
    Reuse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRun {
    pub start: u64,
    pub end: u64,
    pub kind: FrameRunKind,
}

/// Receives each distinct subtitle bitmap and its completed BDN events in
/// source-frame order. A disk-backed implementation can write PNGs immediately
/// and avoid retaining every bitmap until the end of a long render.
pub trait RenderSink {
    /// `image` is the whole frame in the source's own pixel order, with the
    /// RGB of fully transparent pixels already zeroed. Sinks take what they
    /// publish with [`Crop::extract_rgba`], which converts only the crop.
    fn on_image(&mut self, frame_number: u64, image: FrameView<'_>, crops: &[Crop]) -> Result<()>;
    fn on_event(&mut self, event: Event) -> Result<()>;
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub frame_rate: FrameRate,
    /// First source frame to process.  Event frame numbers remain in source
    /// coordinates, which keeps XML/PNG references stable for partial runs.
    pub seek: u64,
    /// Number of frames to process; `None` means through the end of input.
    pub count: Option<u64>,
    /// Split a long BDN event into continuous segments; zero disables it.
    pub split_at: u64,
    /// Do not leave a tail shorter than this when splitting an event.
    pub min_split: u64,
    /// Offset applied only while writing BDN timecodes.
    pub time_offset: i64,
    /// Permit a syntactically valid BDN document when no events are found.
    pub allow_empty_xml: bool,
    /// Permit replacement of existing final XML/PNG files for this render.
    pub overwrite: bool,
    /// CPU workers used for frame normalization. Frame acquisition is
    /// intentionally single-threaded because the third-party renderer is not
    /// safe to call concurrently.
    pub jobs: usize,
    pub auto_crop: bool,
    pub buffer_optimization: bool,
    /// Prefer two regions even for low-area savings, matching `--ugly 1`.
    pub allow_ugly_split: bool,
    pub even_y: bool,
    pub x_offset: i32,
    pub y_offset: i32,
    pub forced: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            frame_rate: FrameRate::new(24_000, 1_001, 24),
            seek: 0,
            count: None,
            split_at: 0,
            min_split: 3,
            time_offset: 0,
            allow_empty_xml: false,
            overwrite: false,
            jobs: 1,
            auto_crop: true,
            // BDN permits two Graphics per Event. Prefer automatically
            // splitting genuinely separated subtitle regions; callers can
            // request one bitmap explicitly with --buffer-opt false.
            buffer_optimization: true,
            allow_ugly_split: false,
            even_y: false,
            x_offset: 0,
            y_offset: 0,
            forced: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GraphicImage {
    pub frame_number: u64,
    pub pixels: Vec<u8>,
    pub crops: Vec<Crop>,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub image_frame: u64,
    pub start_frame: u64,
    /// Exclusive end; this directly maps to BDN OutTC.
    pub end_frame: u64,
    pub crops: Vec<Crop>,
    pub forced: bool,
}

#[derive(Debug, Clone)]
pub struct RenderResult {
    pub width: u32,
    pub height: u32,
    /// Total source frames, not just the selected range.
    pub total_frames: u64,
    pub processed_start: u64,
    pub processed_end: u64,
    pub images: Vec<GraphicImage>,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, Copy)]
pub struct StreamRenderSummary {
    pub width: u32,
    pub height: u32,
    pub total_frames: u64,
    pub processed_start: u64,
    pub processed_end: u64,
    pub image_count: usize,
    pub event_count: usize,
    /// Frames known to contain no subtitle and therefore not requested from
    /// the backing renderer (for example VSFilterMod).
    pub skipped_source_frames: u64,
    /// Frames advanced by holding a proven-static bitmap instead of rendering.
    pub reused_source_frames: u64,
    pub timing: RenderTiming,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTiming {
    /// Time spent asking the frame source for frame bytes.
    pub source_read: Duration,
    /// Time spent converting BGRA to RGBA and clearing transparent RGB.
    pub normalization: Duration,
    /// Time spent comparing frames, selecting crops and sending PNG/event data to the sink.
    pub processing_and_output: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderProgress {
    /// Source frame that was just processed.
    pub source_frame: u64,
    /// Frames processed inside the selected seek/count range.
    pub processed_frames: u64,
    /// Total frames in the selected seek/count range.
    pub total_frames: u64,
    /// Distinct subtitle bitmaps detected so far.
    pub image_count: usize,
    /// Events already closed so far; the currently active event is not counted.
    pub closed_event_count: usize,
    /// Source frames advanced by holding a proven-static bitmap so far.
    pub reused_frames: u64,
}

#[derive(Debug)]
struct ActiveImage {
    start_frame: u64,
    /// The frame this image was first seen in, cleared, in the source's own
    /// pixel order: the baseline the following frames are compared with. It
    /// is the frame buffer itself, moved rather than copied, and goes back to
    /// the source for reuse once a new image replaces it.
    pixels: Vec<u8>,
    /// Where the baseline's content is, as its source reported it.
    bounds: Bounds,
    crops: Vec<Crop>,
}

struct RenderAccumulator<'a> {
    width: u32,
    height: u32,
    options: &'a RenderOptions,
    image_count: usize,
    closed_event_count: usize,
    active: Option<ActiveImage>,
    /// The source's [`FrameSource::transparent_pixels_are_zero`].
    clean_source: bool,
}

impl RenderAccumulator<'_> {
    fn process<S: RenderSink>(&mut self, index: u64, frame: Frame, sink: &mut S) -> Result<Frame> {
        if frame.width != self.width || frame.height != self.height {
            return Err(CoreError::FrameDimensionsChanged {
                index,
                actual_width: frame.width,
                actual_height: frame.height,
                expected_width: self.width,
                expected_height: self.height,
            });
        }
        let mut frame = frame;
        if let Some(active) = self.active.as_ref() {
            let same = if self.clean_source {
                same_clean_pixels(&frame, active, self.width)
            } else {
                match_and_clear_u32(&mut frame.pixels, &active.pixels)
            };
            if same {
                return Ok(frame);
            }
        }
        let retired = match self.active.take() {
            Some(previous) => Some(self.close_event(previous, index, sink)?),
            None => None,
        };
        let transparent = match (self.clean_source, frame.bounds) {
            // All zero bytes is transparent from any source.
            (_, Bounds::Empty) => true,
            // A clean source's content is exactly its visible pixels.
            (true, Bounds::Tight(_)) => false,
            _ => frame.is_transparent(),
        };
        if transparent {
            return Ok(frame);
        }

        // Clear undefined RGB once; the cleared frame is both what the sink
        // publishes from and the next-frame comparison baseline. It stays in
        // the source's pixel order: the crops are chosen from alpha alone,
        // which sits in the same byte in BGRA and RGBA, and the sink converts
        // only the crops it extracts.
        if !self.clean_source {
            clear_transparent_u32(&mut frame.pixels);
        }
        // Outside a clean frame's bounds every pixel is transparent, so the
        // crop search need not look there.
        let window = match (self.clean_source, frame.bounds) {
            (true, Bounds::Tight(crop)) => Some(crop),
            _ => None,
        };
        let crops = choose_crops(&frame.pixels, self.width, self.height, self.options, window);
        sink.on_image(index, frame.view(), &crops)?;
        self.image_count += 1;
        let Frame {
            width,
            height,
            format,
            pixels,
            bounds,
        } = frame;
        self.active = Some(ActiveImage {
            start_frame: index,
            pixels,
            bounds,
            crops,
        });
        // Hand the source the baseline this image replaced, so steady state
        // allocates no frame buffers at all. Without one, an empty buffer
        // tells the source to allocate its next frame afresh.
        let (pixels, bounds) = retired.unwrap_or_default();
        Ok(Frame {
            width,
            height,
            format,
            pixels,
            bounds,
        })
    }

    /// Emit the events of an image that has ended, and return its baseline
    /// buffer, and where that buffer's content is, for reuse.
    fn close_event<S: RenderSink>(
        &mut self,
        mut previous: ActiveImage,
        end_frame: u64,
        sink: &mut S,
    ) -> Result<(Vec<u8>, Bounds)> {
        let pixels = std::mem::take(&mut previous.pixels);
        let bounds = previous.bounds;
        let mut events = Vec::new();
        add_events(&mut events, previous, end_frame, self.options);
        self.closed_event_count += events.len();
        for event in events {
            sink.on_event(event)?;
        }
        Ok((pixels, bounds))
    }

    /// Which image the active event shows, by the frame it first appeared in;
    /// `None` while nothing is shown. Unchanged across a render exactly when
    /// that frame matched the one before it.
    fn active_identity(&self) -> Option<u64> {
        self.active.as_ref().map(|active| active.start_frame)
    }

    /// Advance over a frame which the caller has established is transparent
    /// without allocating a canvas or asking the source filter for it.
    fn process_transparent<S: RenderSink>(&mut self, index: u64, sink: &mut S) -> Result<()> {
        if let Some(previous) = self.active.take() {
            self.close_event(previous, index, sink)?;
        }
        Ok(())
    }
}

pub fn render_frames<S: FrameSource>(
    source: &mut S,
    options: &RenderOptions,
) -> Result<RenderResult> {
    render_frames_with_progress(source, options, |_| {})
}

pub fn render_frames_with_progress<S: FrameSource, F: FnMut(RenderProgress)>(
    source: &mut S,
    options: &RenderOptions,
    on_progress: F,
) -> Result<RenderResult> {
    let mut sink = InMemorySink::default();
    let summary = render_frames_to_sink(source, options, &mut sink, on_progress)?;
    Ok(RenderResult {
        width: summary.width,
        height: summary.height,
        total_frames: summary.total_frames,
        processed_start: summary.processed_start,
        processed_end: summary.processed_end,
        images: sink.images,
        events: sink.events,
    })
}

/// Process frames in bounded memory. The source reader remains serialized, but
/// callers may use a disk-backed sink to persist each distinct graphic while
/// the source continues rendering subsequent frames.
pub fn render_frames_to_sink<S: FrameSource, R: RenderSink, F: FnMut(RenderProgress)>(
    source: &mut S,
    options: &RenderOptions,
    sink: &mut R,
    on_progress: F,
) -> Result<StreamRenderSummary> {
    render_frames_to_sink_with_active_ranges(source, options, sink, None, on_progress)
}

/// Like [`render_frames_to_sink`], with optional source-frame ranges known to
/// be potentially non-transparent. Frames outside the supplied ranges are
/// advanced as transparent in constant memory and are never requested from
/// `source`. Ranges are clipped and merged defensively, so callers may pass
/// conservative or overlapping intervals.
pub fn render_frames_to_sink_with_active_ranges<
    S: FrameSource,
    R: RenderSink,
    F: FnMut(RenderProgress),
>(
    source: &mut S,
    options: &RenderOptions,
    sink: &mut R,
    active_ranges: Option<&[(u64, u64)]>,
    on_progress: F,
) -> Result<StreamRenderSummary> {
    let total = source.frame_count();
    let start = options.seek;
    let end = options
        .count
        .map(|count| start.saturating_add(count).min(total))
        .unwrap_or(total);
    let runs = active_ranges.map(|ranges| active_ranges_to_runs(ranges, start, end));
    render_frames_to_sink_with_frame_runs(source, options, sink, runs.as_deref(), on_progress)
}

/// Process an explicit, complete run plan. This is used by ASS time-line
/// analysis to distinguish definitely transparent gaps from proven-static
/// bitmap spans without weakening rendering for dynamic effects.
pub fn render_frames_to_sink_with_frame_runs<
    S: FrameSource,
    R: RenderSink,
    F: FnMut(RenderProgress),
>(
    source: &mut S,
    options: &RenderOptions,
    sink: &mut R,
    frame_runs: Option<&[FrameRun]>,
    mut on_progress: F,
) -> Result<StreamRenderSummary> {
    let (width, height) = source.dimensions();
    if width < 8 || height < 8 {
        return Err(CoreError::FrameTooSmall { width, height });
    }
    let total_frames = source.frame_count();
    if total_frames == 0 {
        return Err(CoreError::EmptyInput);
    }

    let mut accumulator = RenderAccumulator {
        width,
        height,
        options,
        image_count: 0,
        closed_event_count: 0,
        active: None,
        clean_source: source.transparent_pixels_are_zero(),
    };

    let processed_start = options.seek;
    if processed_start >= total_frames {
        return Err(CoreError::EmptyFrameRange);
    }
    let processed_end = options
        .count
        .map(|count| processed_start.saturating_add(count).min(total_frames))
        .unwrap_or(total_frames);
    if processed_end <= processed_start {
        return Err(CoreError::EmptyFrameRange);
    }

    let runs = frame_runs
        .map(|runs| normalize_runs(runs, processed_start, processed_end))
        .transpose()?
        .unwrap_or_else(|| {
            vec![FrameRun {
                start: processed_start,
                end: processed_end,
                kind: FrameRunKind::Render,
            }]
        });

    let mut timing = RenderTiming::default();
    let mut rendered_source_frames = 0_u64;
    let mut reused_source_frames = 0_u64;
    // The last frame actually rendered, so a reuse span can tell whether the
    // frame before it is one it can compare with.
    let mut last_rendered: Option<u64> = None;
    for run in runs {
        match run.kind {
            FrameRunKind::Transparent => {
                accumulator.process_transparent(run.start, sink)?;
                on_progress(RenderProgress {
                    source_frame: run.end - 1,
                    processed_frames: run.end - processed_start,
                    total_frames: processed_end - processed_start,
                    image_count: accumulator.image_count,
                    closed_event_count: accumulator.closed_event_count,
                    reused_frames: reused_source_frames,
                });
                continue;
            }
            FrameRunKind::Reuse => {
                // Hold a bitmap only once two consecutive renders inside the
                // span agree on it. The planner proves the span cannot change,
                // but a span's first frame can still differ from the rest: a
                // line the renderer starts a frame later than planned, or one
                // ending a frame later, or a fade the tag scan missed. Holding
                // that first frame would drop a line -- or keep a dead one --
                // for the whole span. So the frame before the run (the span's
                // first, rendered by the plan) is compared with the run's own
                // first frame, and rendering continues until a pair agrees on
                // a visible image. Two empty frames never settle it: a span
                // holds subtitle lines, so emptiness there is what a fade-in
                // or a late start looks like, and holding it would lose the
                // line outright. A worker starting inside the run renders a
                // pair of its own. Costs one render per span when the plan is
                // right; renders the span frame by frame when it is not, or
                // when its lines draw nothing at all.
                let mut index = run.start;
                loop {
                    if index >= run.end {
                        break;
                    }
                    let identity = accumulator.active_identity();
                    let follows =
                        index > run.start || last_rendered.is_some_and(|last| last + 1 == index);
                    render_one(source, &mut accumulator, sink, index, &mut timing)?;
                    rendered_source_frames += 1;
                    last_rendered = Some(index);
                    index += 1;
                    if follows && identity.is_some() && accumulator.active_identity() == identity {
                        break;
                    }
                }
                reused_source_frames += run.end - index;
                on_progress(RenderProgress {
                    source_frame: run.end - 1,
                    processed_frames: run.end - processed_start,
                    total_frames: processed_end - processed_start,
                    image_count: accumulator.image_count,
                    closed_event_count: accumulator.closed_event_count,
                    reused_frames: reused_source_frames,
                });
                continue;
            }
            FrameRunKind::Render => {}
        }
        for index in run.start..run.end {
            render_one(source, &mut accumulator, sink, index, &mut timing)?;
            rendered_source_frames += 1;
            last_rendered = Some(index);
            on_progress(RenderProgress {
                source_frame: index,
                processed_frames: index - processed_start + 1,
                total_frames: processed_end - processed_start,
                image_count: accumulator.image_count,
                closed_event_count: accumulator.closed_event_count,
                reused_frames: reused_source_frames,
            });
        }
    }

    if let Some(previous) = accumulator.active.take() {
        accumulator.close_event(previous, processed_end, sink)?;
    }

    Ok(StreamRenderSummary {
        width,
        height,
        total_frames,
        processed_start,
        processed_end,
        image_count: accumulator.image_count,
        event_count: accumulator.closed_event_count,
        skipped_source_frames: (processed_end - processed_start)
            .saturating_sub(rendered_source_frames + reused_source_frames),
        reused_source_frames,
        timing,
    })
}

fn active_ranges_to_runs(ranges: &[(u64, u64)], start: u64, end: u64) -> Vec<FrameRun> {
    let mut active = ranges
        .iter()
        .filter_map(|&(range_start, range_end)| {
            let start = range_start.max(start);
            let end = range_end.min(end);
            (start < end).then_some((start, end))
        })
        .collect::<Vec<_>>();
    active.sort_unstable();
    let mut runs = Vec::new();
    let mut cursor = start;
    for (range_start, range_end) in active {
        if range_start > cursor {
            runs.push(FrameRun {
                start: cursor,
                end: range_start,
                kind: FrameRunKind::Transparent,
            });
        }
        let range_start = range_start.max(cursor);
        if range_start < range_end {
            runs.push(FrameRun {
                start: range_start,
                end: range_end,
                kind: FrameRunKind::Render,
            });
            cursor = range_end;
        }
    }
    if cursor < end {
        runs.push(FrameRun {
            start: cursor,
            end,
            kind: FrameRunKind::Transparent,
        });
    }
    runs
}

fn normalize_runs(runs: &[FrameRun], start: u64, end: u64) -> Result<Vec<FrameRun>> {
    let mut normalized = Vec::new();
    let mut cursor = start;
    for run in runs {
        let run_start = run.start.max(start);
        let run_end = run.end.min(end);
        if run_start >= run_end {
            continue;
        }
        if run_start < cursor {
            return Err(CoreError::FrameSource(
                "frame plan contains overlapping runs".to_owned(),
            ));
        }
        if cursor < run_start {
            normalized.push(FrameRun {
                start: cursor,
                end: run_start,
                kind: FrameRunKind::Transparent,
            });
        }
        normalized.push(FrameRun {
            start: run_start,
            end: run_end,
            kind: run.kind,
        });
        cursor = run_end;
    }
    if cursor < end {
        normalized.push(FrameRun {
            start: cursor,
            end,
            kind: FrameRunKind::Transparent,
        });
    }
    Ok(normalized)
}

#[derive(Default)]
struct InMemorySink {
    images: Vec<GraphicImage>,
    events: Vec<Event>,
}

impl RenderSink for InMemorySink {
    fn on_image(&mut self, frame_number: u64, image: FrameView<'_>, crops: &[Crop]) -> Result<()> {
        // `GraphicImage` holds whole RGBA frames.
        let mut pixels = image.pixels.to_vec();
        if image.format == crate::PixelFormat::Bgra {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        self.images.push(GraphicImage {
            frame_number,
            pixels,
            crops: crops.to_vec(),
        });
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> Result<()> {
        self.events.push(event);
        Ok(())
    }
}

/// Render frame `index` and feed it to the accumulator.
fn render_one<S: FrameSource, R: RenderSink>(
    source: &mut S,
    accumulator: &mut RenderAccumulator<'_>,
    sink: &mut R,
    index: u64,
    timing: &mut RenderTiming,
) -> Result<()> {
    let read_started = Instant::now();
    let frame = source.read_frame(index)?;
    timing.source_read += read_started.elapsed();
    let processing_started = Instant::now();
    let frame = accumulator.process(index, frame, sink)?;
    timing.processing_and_output += processing_started.elapsed();
    source.recycle_frame(frame);
    Ok(())
}

/// Whether a clean frame equals the active baseline, looking only where
/// their content is. Bounds are tight, so equal frames have equal bounds,
/// and outside them both are all zero bytes: comparing the rows inside is
/// the whole comparison. Unknown bounds fall back to comparing everything.
fn same_clean_pixels(frame: &Frame, active: &ActiveImage, width: u32) -> bool {
    match (frame.bounds, active.bounds) {
        (Bounds::Tight(a), Bounds::Tight(b)) => {
            if a != b {
                return false;
            }
            let stride = width as usize * 4;
            let (left, right) = (a.x as usize * 4, a.right() as usize * 4);
            (a.y..a.bottom()).all(|y| {
                let row = y as usize * stride;
                frame.pixels[row + left..row + right] == active.pixels[row + left..row + right]
            })
        }
        (Bounds::Empty, Bounds::Empty) => true,
        (Bounds::Empty, Bounds::Tight(_)) | (Bounds::Tight(_), Bounds::Empty) => false,
        _ => frame.pixels == active.pixels,
    }
}

fn add_events(
    events: &mut Vec<Event>,
    previous: ActiveImage,
    end_frame: u64,
    options: &RenderOptions,
) {
    let mut start_frame = previous.start_frame;
    let mut remaining = end_frame - start_frame;
    if options.split_at == 0 {
        remaining = 0;
    } else {
        let min_split = options.min_split.max(1);
        while remaining >= options.split_at.saturating_add(min_split) {
            events.push(Event {
                image_frame: previous.start_frame,
                start_frame,
                end_frame: start_frame + options.split_at,
                crops: previous.crops.clone(),
                forced: options.forced,
            });
            start_frame += options.split_at;
            remaining -= options.split_at;
        }
    }
    let final_end = if options.split_at == 0 {
        end_frame
    } else {
        start_frame + remaining
    };
    if final_end > start_frame {
        events.push(Event {
            image_frame: previous.start_frame,
            start_frame,
            end_frame: final_end,
            crops: previous.crops,
            forced: options.forced,
        });
    }
}

/// 一帧画面变成哪些 BDN 图元，完全由 `--image-mode` 决定。
///
/// 只有两条路：双窗口走 `auto_split` 自己裁，全屏帧整张画布不裁。以前还有第三
/// 条"单窗口裁剪"，它随 `--image-mode single-window` 一起移除了。
fn choose_crops(
    pixels: &[u8],
    width: u32,
    height: u32,
    options: &RenderOptions,
    window: Option<Crop>,
) -> Vec<Crop> {
    if options.buffer_optimization {
        // Two-window layout, ported from the original `auto_split`.
        return crate::split::auto_split(
            pixels,
            width,
            height,
            options.allow_ugly_split,
            options.even_y,
            window,
        );
    }
    vec![Crop::full(width, height)]
}
