//! Subtitle timeline prepass.
//!
//! The plan decides, per source frame, whether VSFilterMod must be asked for
//! pixels. It is built from the subtitle timestamps alone, so it may only make
//! claims it can prove:
//!
//! * a span covered by no cue cannot draw anything → `Transparent`;
//! * a span covered by an unchanging set of lines, none of which carries a
//!   time-varying override tag or effect, cannot change → its first frame is
//!   rendered and the rest `Reuse` that bitmap;
//! * everything else, including anything that fails to parse → `Render`.
//!
//! Two rules keep this safe, and both were missing from the version that
//! silently dropped every static subtitle:
//!
//! 1. **Exact boundaries.** A span starts at the exact frame the line set
//!    changes, `ceil(t * fps)`, so the frame whose bitmap gets held is the one
//!    the span actually begins with. The old planner widened spans by one frame
//!    for safety and then held *that* frame — which is transparent by
//!    construction, because the widening exists precisely to cover the frame
//!    before the subtitle appears.
//! 2. **Guard frames are rendered, never held.** The one-frame widening on each
//!    side of every line is still applied, but as `Render` frames. That absorbs
//!    any disagreement between this integer frame math and VSFilterMod's own
//!    rounding without ever feeding a guard frame into a `Reuse` span.
//!
//! ## Two formats, one planner
//!
//! ASS and SRT differ only in how a cue is written down. Both reduce to
//! `(start, end, can this change while it is on screen?)`, and everything after
//! that point — the difference arrays, the guards, the static subdivision — is
//! the same code. Parsing is therefore the only per-format part, and each
//! parser answers `None` for anything it is not sure of, which renders every
//! frame.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result};
use bdnify_core::{FrameRate, FrameRun, FrameRunKind};
use frame_source_csri::{masksub_fps, masksub_timestamp};

/// Upper bound on how many pieces one proven-static span is cut into. Each
/// piece re-renders its own first frame, so a mis-detected "static" line can
/// only hold a stale bitmap for one piece rather than the whole span.
const STATIC_PIECES: u64 = 10;

/// Minimum frames per static piece.
///
/// Subdividing a static span only guards against a line the tag scanner wrongly
/// judged static, and it costs one extra VSFilterMod render plus one full-frame
/// compare per piece. Ordinary dialogue (a couple of seconds each) must render
/// its bitmap once, not ten times — the previous unconditional 10-way split
/// re-rendered short static spans an order of magnitude more than needed. Only
/// spans long enough to hold this many frames per piece are subdivided, so the
/// sampling exists for genuinely long holds and disappears for normal lines.
/// At 24 fps this is roughly ten seconds per piece.
const MIN_STATIC_PIECE_FRAMES: u64 = 240;

/// Override tags whose rendered result depends on the current timestamp, besides
/// `\t`. Matched against the start of a tag's name, after lowercasing, so `\K`,
/// `\kf`, `\ko` and `\kt` are all caught by `k`, `\move`, `\mover`, `\moves3`,
/// `\moves4` and `\movevc` by `mov`, and `\fade` by `fad`.
const DYNAMIC_TAGS: [&str; 5] = ["mov", "fad", "k", "jitter", "rnd"];

/// Effect-column values that animate on their own, independent of any override
/// tag. VSFilterMod implements these as `EF_BANNER` / `EF_SCROLL`.
const DYNAMIC_EFFECTS: [&str; 3] = ["banner;", "scroll up;", "scroll down;"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameClass {
    Transparent,
    Static,
    Render,
}

/// One subtitle cue, reduced to everything the plan needs from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cue {
    start_ms: u64,
    end_ms: u64,
    /// Whether its bitmap may change while it is on screen.
    dynamic: bool,
    /// Whether it places itself (`\pos`, `\move`, `\org`, or a banner or
    /// scroll effect), and so stays out of VSFilterMod's collision layout.
    positioned: bool,
    /// Whether it draws an external bitmap (`\1img`..`\4img`).
    draws_image: bool,
}

/// Subtitle formats this tool renders.
///
/// Both go to VSFilterMod unchanged — an SRT is *not* converted to ASS on the
/// way in. Converting would mean inventing a style, and the result would stop
/// matching what a player shows for the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    Ass,
    Srt,
}

impl SubtitleFormat {
    /// Extensions accepted on the command line, in the order they are offered.
    pub const EXTENSIONS: [&'static str; 3] = ["ass", "ssa", "srt"];

    /// Which format a path claims to be, by extension. `None` means "not a
    /// subtitle this tool renders".
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("ass") || extension.eq_ignore_ascii_case("ssa") {
            Some(Self::Ass)
        } else if extension.eq_ignore_ascii_case("srt") {
            Some(Self::Srt)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ass => "ASS/SSA",
            Self::Srt => "SRT",
        }
    }
}

/// Build the frame plan. `static_reuse` disables the `Reuse` class only; the
/// transparent-gap skipping stays, because that one needs no assumption about
/// bitmap stability.
pub fn subtitle_frame_runs(
    path: &Path,
    rate: FrameRate,
    total_frames: u64,
    static_reuse: bool,
) -> Result<Vec<FrameRun>> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');

    if total_frames == 0 {
        return Ok(Vec::new());
    }
    let render_everything = vec![FrameRun {
        start: 0,
        end: total_frames,
        kind: FrameRunKind::Render,
    }];

    let cues = match SubtitleFormat::of(path) {
        Some(SubtitleFormat::Srt) => parse_srt_cues(text),
        // Unknown extensions are read as ASS: that is what the renderer will
        // try too, and a wrong guess only costs a full render.
        _ => parse_ass_cues(text),
    };
    // No cues, or anything the parser could not vouch for: render every frame.
    let Some(cues) = cues.filter(|cues| !cues.is_empty()) else {
        return Ok(render_everything);
    };

    Ok(plan_from_cues(&cues, rate, total_frames, static_reuse))
}

/// Turn cues into frame runs. Format-agnostic: everything specific to ASS or
/// SRT has already been resolved into [`Cue`]s by this point.
fn plan_from_cues(
    cues: &[Cue],
    rate: FrameRate,
    total_frames: u64,
    static_reuse: bool,
) -> Vec<FrameRun> {
    // Difference arrays over exact frame boundaries: one counts cues that may
    // animate, one counts cues proven static. A frame is Render if any dynamic
    // cue covers it, Static if only static ones do, Transparent if none do.
    let mut dynamic_changes = BTreeMap::<u64, i32>::new();
    let mut static_changes = BTreeMap::<u64, i32>::new();
    // Frames adjacent to a cue boundary. Always rendered, never held.
    let mut guard_frames = Vec::<u64>::new();
    // Frames where some cue starts or ends; a Reuse run may never cross one.
    let mut line_edges = BTreeSet::<u64>::new();

    for cue in cues {
        if cue.end_ms <= cue.start_ms {
            continue;
        }
        let start_boundary = renderer_boundary(cue.start_ms, rate, total_frames);
        let end_boundary = renderer_boundary(cue.end_ms, rate, total_frames);
        let (start, end) = (start_boundary.frame, end_boundary.frame);
        if start >= end {
            continue;
        }

        // Where a frame's clock lands within a hair of the boundary, render
        // the frames on both sides rather than trust the arithmetic to the
        // last 100 ns. See `renderer_boundary`.
        for boundary in [start_boundary, end_boundary] {
            if boundary.near {
                for frame in [boundary.frame.saturating_sub(1), boundary.frame] {
                    if frame < total_frames {
                        guard_frames.push(frame);
                    }
                }
            }
        }

        let changes = if cue.dynamic {
            &mut dynamic_changes
        } else {
            &mut static_changes
        };
        *changes.entry(start).or_default() += 1;
        *changes.entry(end).or_default() -= 1;
        // A held bitmap is only valid while the covering set of cues does not
        // change, so both edges are hard span boundaries.
        line_edges.insert(start);
        line_edges.insert(end);
    }

    let classes = classify_frames(
        total_frames,
        &dynamic_changes,
        &static_changes,
        &guard_frames,
    );
    runs_from_classes(&classes, &line_edges, static_reuse)
}

/// ASS/SSA `Dialogue` lines. `None` means "do not trust this plan".
fn parse_ass_cues(text: &str) -> Option<Vec<Cue>> {
    let mut cues = Vec::new();
    let mut in_events = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events
            || !line
                .get(.."Dialogue:".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Dialogue:"))
        {
            continue;
        }
        // `splitn(10, ',')` keeps the free-form Text field intact even when it
        // contains commas; only the fixed layout fields are split apart.
        let fields = line["Dialogue:".len()..]
            .splitn(10, ',')
            .map(str::trim)
            .collect::<Vec<_>>();
        if fields.len() < 10 {
            return None;
        }
        cues.push(Cue {
            start_ms: parse_ass_milliseconds(fields[1])?,
            end_ms: parse_ass_milliseconds(fields[2])?,
            dynamic: line_is_dynamic(fields[8], fields[9]),
            positioned: line_is_positioned(fields[8], fields[9]),
            draws_image: line_draws_image(fields[9]),
        });
    }
    Some(cues)
}

/// SubRip cues. `None` means "do not trust this plan".
///
/// Driven off the `-->` line rather than off block structure: the index line is
/// optional in practice, blank lines turn up inside cue text, and files arrive
/// with either line ending. Everything between one timing line and the next is
/// that cue's text.
///
/// An SRT has no override tags of its own, so a cue is static — *unless* the
/// text carries ASS tags, which VSFilter honours inside SRT as well. Those go
/// through the same scanner ASS uses, which errs towards "dynamic".
fn parse_srt_cues(text: &str) -> Option<Vec<Cue>> {
    let mut cues: Vec<Cue> = Vec::new();
    let mut pending: Option<(u64, u64)> = None;
    let mut body = String::new();

    let flush = |timing: Option<(u64, u64)>, body: &mut String, cues: &mut Vec<Cue>| {
        if let Some((start_ms, end_ms)) = timing {
            cues.push(Cue {
                start_ms,
                end_ms,
                dynamic: line_is_dynamic("", body),
                positioned: line_is_positioned("", body),
                draws_image: line_draws_image(body),
            });
        }
        body.clear();
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some((left, right)) = line.split_once("-->") else {
            if pending.is_some() && !line.is_empty() {
                body.push('\n');
                body.push_str(line);
            }
            continue;
        };
        flush(pending.take(), &mut body, &mut cues);
        let start_ms = parse_srt_milliseconds(left)?;
        // Some files append position data after the end time
        // (`... --> 00:00:03,000 X1:0 X2:720 Y1:0 Y2:576`); take the first
        // whitespace-delimited word and ignore the rest.
        let end_ms = parse_srt_milliseconds(right.split_whitespace().next()?)?;
        pending = Some((start_ms, end_ms));
    }
    flush(pending.take(), &mut body, &mut cues);

    Some(cues)
}

/// `HH:MM:SS,mmm` into whole milliseconds. A dot is accepted in place of the
/// comma: plenty of files in the wild use one, and every player takes both.
fn parse_srt_milliseconds(value: &str) -> Option<u64> {
    let value = value.trim();
    let (clock, fraction) = match value.rsplit_once([',', '.']) {
        Some((clock, fraction)) => (clock, fraction),
        None => (value, ""),
    };
    if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut fields = clock.split(':');
    let hours = fields.next()?.trim().parse::<u64>().ok()?;
    let minutes = fields.next()?.trim().parse::<u64>().ok()?;
    let seconds = fields.next()?.trim().parse::<u64>().ok()?;
    if fields.next().is_some() || minutes >= 60 || seconds >= 60 {
        return None;
    }
    let milliseconds = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u64>().ok()? * 100,
        2 => fraction.parse::<u64>().ok()? * 10,
        _ => fraction.parse::<u64>().ok()?,
    };
    hours
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000)?
        .checked_add(seconds * 1_000)?
        .checked_add(milliseconds)
}

/// Resolve every frame to one of the three classes. Guard frames override
/// Transparent and Static; they are never held or skipped.
fn classify_frames(
    total_frames: u64,
    dynamic_changes: &BTreeMap<u64, i32>,
    static_changes: &BTreeMap<u64, i32>,
    guard_frames: &[u64],
) -> Vec<FrameClass> {
    let length = usize::try_from(total_frames).unwrap_or(usize::MAX);
    let mut classes = Vec::with_capacity(length);
    let mut dynamic_active = 0_i32;
    let mut static_active = 0_i32;
    for frame in 0..total_frames {
        dynamic_active += dynamic_changes.get(&frame).copied().unwrap_or(0);
        static_active += static_changes.get(&frame).copied().unwrap_or(0);
        classes.push(if dynamic_active > 0 {
            FrameClass::Render
        } else if static_active > 0 {
            FrameClass::Static
        } else {
            FrameClass::Transparent
        });
    }
    for &frame in guard_frames {
        if let Some(slot) = classes.get_mut(usize::try_from(frame).unwrap_or(usize::MAX)) {
            *slot = FrameClass::Render;
        }
    }
    classes
}

/// Coalesce equal classes into runs, cutting each static span into
/// `STATIC_PIECES` pieces that each render their own first frame.
///
/// `line_edges` holds every frame where a Dialogue starts or ends. Two adjacent
/// frames can both be "static" while being covered by completely different
/// lines, so a run must never span one of these edges — doing so would hold one
/// line's bitmap over the next line and silently drop its text.
fn runs_from_classes(
    classes: &[FrameClass],
    line_edges: &BTreeSet<u64>,
    static_reuse: bool,
) -> Vec<FrameRun> {
    let mut runs: Vec<FrameRun> = Vec::new();
    let mut push = |start: u64, end: u64, kind: FrameRunKind| {
        if start >= end {
            return;
        }
        // Merge with the previous run when the kind matches, so a plan stays as
        // few ranges as possible for the scheduler to hand out.
        match runs.last_mut() {
            Some(last) if last.kind == kind && last.end == start => last.end = end,
            _ => runs.push(FrameRun { start, end, kind }),
        }
    };

    let mut index = 0_u64;
    let total = classes.len() as u64;
    while index < total {
        let class = classes[index as usize];
        let mut end = index + 1;
        while end < total && classes[end as usize] == class && !line_edges.contains(&end) {
            end += 1;
        }
        match class {
            FrameClass::Render => push(index, end, FrameRunKind::Render),
            FrameClass::Transparent => push(index, end, FrameRunKind::Transparent),
            FrameClass::Static if !static_reuse => push(index, end, FrameRunKind::Render),
            FrameClass::Static => {
                let length = end - index;
                // One piece unless the span is long enough that each piece
                // still holds MIN_STATIC_PIECE_FRAMES; then split up to the cap.
                let pieces = (length / MIN_STATIC_PIECE_FRAMES).clamp(1, STATIC_PIECES);
                for piece in 0..pieces {
                    let piece_start = index + length * piece / pieces;
                    let piece_end = index + length * (piece + 1) / pieces;
                    // The piece's own first frame is rendered; only what
                    // follows it inside the same proven-static piece is held.
                    push(piece_start, piece_start + 1, FrameRunKind::Render);
                    push(piece_start + 1, piece_end, FrameRunKind::Reuse);
                }
            }
        }
        index = end;
    }
    runs
}

/// How close a frame's clock may land to a boundary, either side, before the
/// frames on both sides of it are guarded: 1 ms, in the clock's 100 ns units.
///
/// `renderer_boundary` reproduces VSFilterMod's decision exactly, so this is
/// insurance against anything it has not modelled -- and cheap insurance:
/// boundaries sit on a 10 ms grid against a ~42 ms frame, so few land this
/// close to a frame.
const NEAR_BOUNDARY: i64 = 10_000;

/// Where VSFilterMod puts a line boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Boundary {
    /// The first frame at or after the boundary: a line's first frame for its
    /// start, its first frame gone for its end.
    frame: u64,
    /// Whether the frame on either side lands within [`NEAR_BOUNDARY`] of it.
    near: bool,
}

/// The frame at which VSFilterMod crosses `milliseconds`, decided the way it
/// decides it.
///
/// `RTS::Render` turns the frame's timestamp into whole milliseconds,
/// `(int)(rt / 10000)`, and shows a line while `start <= t < end`; the
/// timestamp is MaskSubMod's single-precision clock, which the CSRI source
/// reproduces (`masksub_timestamp`). So a line starting at `ms` first shows
/// on the first frame whose clock reaches `ms * 10000`.
///
/// Exact arithmetic gets this wrong late in a long timeline: the clock's
/// single-precision error grows with the frame number -- about 0.27 ms two
/// hours in at 23.976 fps -- and a boundary falling inside that error is
/// crossed one frame later than exact arithmetic says. Planning with exact
/// arithmetic, a two-hour film was measured ending six events one frame
/// early.
fn renderer_boundary(milliseconds: u64, rate: FrameRate, total_frames: u64) -> Boundary {
    let fps = masksub_fps(rate.numerator(), rate.denominator());
    let target = i64::try_from(milliseconds).map_or(i64::MAX, |ms| ms.saturating_mul(10_000));
    let clock = |frame: u64| masksub_timestamp(frame, fps);
    // The clock stays within a frame or two of exact arithmetic, so start
    // from the exact answer and step to the renderer's. It only increases.
    let mut frame = exact_frame(milliseconds, rate, u64::MAX);
    while frame > 0 && clock(frame - 1) >= target {
        frame -= 1;
    }
    while clock(frame) < target {
        frame += 1;
    }
    let near = clock(frame) - target < NEAR_BOUNDARY
        || (frame > 0 && target - clock(frame - 1) <= NEAR_BOUNDARY);
    Boundary {
        frame: frame.min(total_frames),
        near,
    }
}

/// `ceil(ms * fps / 1000)` in integers: where exact arithmetic puts a
/// boundary. Only a starting point for [`renderer_boundary`].
fn exact_frame(milliseconds: u64, rate: FrameRate, total_frames: u64) -> u64 {
    let numerator = u128::from(milliseconds) * u128::from(rate.numerator());
    let denominator = u128::from(rate.denominator()) * 1_000;
    let frame = numerator.div_ceil(denominator);
    u64::try_from(frame).unwrap_or(u64::MAX).min(total_frames)
}

/// Parse `H:MM:SS.cc` into whole milliseconds. Returns `None` for anything the
/// caller should not make assumptions about; the caller then renders every
/// frame.
fn parse_ass_milliseconds(value: &str) -> Option<u64> {
    let mut fields = value.trim().split(':');
    let hours = fields.next()?.trim().parse::<u64>().ok()?;
    let minutes = fields.next()?.trim().parse::<u64>().ok()?;
    let seconds_field = fields.next()?.trim();
    if fields.next().is_some() || minutes >= 60 {
        return None;
    }
    let (seconds, fraction) = seconds_field.split_once('.').unwrap_or((seconds_field, ""));
    let seconds = seconds.parse::<u64>().ok()?;
    if seconds >= 60 || fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let fraction = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u64>().ok()? * 100,
        2 => fraction.parse::<u64>().ok()? * 10,
        _ => fraction.parse::<u64>().ok()?,
    };
    hours
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000)?
        .checked_add(seconds * 1_000)?
        .checked_add(fraction)
}

/// Whether a Dialogue may change from frame to frame.
///
/// Deliberately one-sided: anything unrecognised counts as dynamic. Being wrong
/// here in the "static" direction corrupts output, while being wrong in the
/// "dynamic" direction only costs render time.
/// Whether a line places itself, keeping out of VSFilterMod's collision
/// layout: `RTS::Render` only stacks a line that has no `\pos`, `\move` or
/// `\org` of its own and is not a banner or scroll. Errs towards `false`,
/// which only ever makes the caller more careful.
fn line_is_positioned(effect: &str, text: &str) -> bool {
    let effect = effect.trim().to_ascii_lowercase();
    if DYNAMIC_EFFECTS
        .iter()
        .any(|animated| effect.starts_with(animated))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    for block in lower.split('{').skip(1) {
        let tags = block.split_once('}').map_or(block, |(tags, _)| tags);
        for token in tags.split('\\').skip(1) {
            let mut parts = token.splitn(2, '(');
            let name = parts.next().unwrap_or_default().trim();
            if parts.next().is_some() && matches!(name, "pos" | "move" | "org") {
                return true;
            }
        }
    }
    false
}

/// What the scheduler needs from the subtitle besides the plan, as sorted,
/// merged, half-open frame spans.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduleSpans {
    /// Frames a parallel render must not begin a task in.
    ///
    /// VSFilterMod lays out unpositioned lines with memory: a line pushed
    /// aside by another keeps that place for as long as it stays on screen,
    /// even after the other has gone (`CScreenLayoutAllocator` carries a
    /// line's rectangle from one segment into the next). A render service
    /// starting a task cold has no such memory and lays the same line out
    /// afresh, somewhere else. So a task may only begin where no such line
    /// carries over from the frame before: never inside an unpositioned line,
    /// with a frame's margin either side. Anything the parser cannot vouch for
    /// makes the whole timeline unsafe, which leaves one task -- as slow as
    /// serial, and as right.
    pub layout_unsafe: Vec<(u64, u64)>,
    /// Frames on which some line draws an external bitmap. VSFilterMod decodes
    /// and samples a whole image there, which costs an order of magnitude
    /// more than drawing text.
    pub images: Vec<(u64, u64)>,
}

/// Read [`ScheduleSpans`] from the subtitle.
pub fn schedule_spans(path: &Path, rate: FrameRate, total_frames: u64) -> Result<ScheduleSpans> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    let cues = match SubtitleFormat::of(path) {
        Some(SubtitleFormat::Srt) => parse_srt_cues(text),
        _ => parse_ass_cues(text),
    };
    let Some(cues) = cues else {
        return Ok(ScheduleSpans {
            layout_unsafe: vec![(0, total_frames)],
            images: Vec::new(),
        });
    };
    let frames_of = |cue: &Cue| {
        (
            renderer_boundary(cue.start_ms, rate, total_frames).frame,
            renderer_boundary(cue.end_ms, rate, total_frames).frame,
        )
    };
    let layout_unsafe = merge_spans(
        cues.iter()
            .filter(|cue| !cue.positioned && cue.end_ms > cue.start_ms)
            .map(|cue| {
                // A cut at frame f splits the line when it shows on both f - 1
                // and f, i.e. start < f < end; widened by a frame each way.
                let (start, end) = frames_of(cue);
                (start, end.saturating_add(1).min(total_frames))
            })
            .collect(),
    );
    let images = merge_spans(
        cues.iter()
            .filter(|cue| cue.draws_image && cue.end_ms > cue.start_ms)
            .map(frames_of)
            .collect(),
    );
    Ok(ScheduleSpans {
        layout_unsafe,
        images,
    })
}

/// Sort half-open spans and merge the ones that overlap or touch; drop empty ones.
fn merge_spans(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.retain(|(start, end)| start < end);
    spans.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Whether a line draws an external bitmap. VSFilterMod matches the tag name
/// exactly, so a plain substring test is the same test.
fn line_draws_image(text: &str) -> bool {
    [r"\1img(", r"\2img(", r"\3img(", r"\4img("]
        .iter()
        .any(|tag| text.contains(tag))
}

fn line_is_dynamic(effect: &str, text: &str) -> bool {
    let effect = effect.trim().to_ascii_lowercase();
    if DYNAMIC_EFFECTS
        .iter()
        .any(|animated| effect.starts_with(animated))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    // Only override blocks matter; ordinary text cannot animate. A block that
    // is never closed is treated as covering the rest of the line.
    for block in lower.split('{').skip(1) {
        let tags = block.split_once('}').map_or(block, |(tags, _)| tags);
        // Split on the escape character so a tag name is matched at its start
        // rather than anywhere inside the block. `\t(` inside a transform's
        // own argument list is still a transform, which is what we want.
        for token in tags.split('\\').skip(1) {
            // The tag's name as VSFilterMod reads it: up to the parenthesis,
            // whitespace trimmed both sides. So `\t (0,500,\alpha&HFF&)` is a
            // transform to the renderer, and must be one here too.
            let name = token.split('(').next().unwrap_or_default().trim();
            if name == "t" || DYNAMIC_TAGS.iter().any(|tag| name.starts_with(tag)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const NTSC: fn() -> FrameRate = || FrameRate::new(24_000, 1_001, 24);
    static NEXT_TEMP_FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn write_subtitle(extension: &str, body: &str) -> std::path::PathBuf {
        // Windows 的系统时钟粒度远大于并发测试创建文件的速度；只用时间戳时两个
        // 线程会拿到同一个临时文件名，进而读到彼此的字幕内容。进程内单调序号
        // 才是不依赖时钟分辨率的唯一性来源。
        let serial = NEXT_TEMP_FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "bdnify-plan-{}-{serial}.{extension}",
            std::process::id()
        ));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn srt_plan(body: &str, total: u64, reuse: bool) -> Vec<FrameRun> {
        let path = write_subtitle("srt", body);
        let runs = subtitle_frame_runs(&path, NTSC(), total, reuse).unwrap();
        std::fs::remove_file(&path).unwrap();
        runs
    }

    #[test]
    fn format_follows_the_extension_case_insensitively() {
        use std::path::Path;
        assert_eq!(
            SubtitleFormat::of(Path::new("a.ass")),
            Some(SubtitleFormat::Ass)
        );
        assert_eq!(
            SubtitleFormat::of(Path::new("a.SSA")),
            Some(SubtitleFormat::Ass)
        );
        assert_eq!(
            SubtitleFormat::of(Path::new("a.Srt")),
            Some(SubtitleFormat::Srt)
        );
        assert_eq!(SubtitleFormat::of(Path::new("a.sub")), None);
        assert_eq!(SubtitleFormat::of(Path::new("a")), None);
    }

    /// The ordinary SubRip shape: index line, timing, one or more text lines,
    /// blank separator. Carriage returns included, because that is how they
    /// arrive.
    #[test]
    fn srt_cues_drive_the_same_plan_as_ass_ones() {
        let runs = srt_plan(
            "1\r\n00:00:00,200 --> 00:00:02,000\r\nHello\r\n\r\n",
            49,
            true,
        );
        // Identical to the ASS case: blank until frame 5, render 5, then hold.
        assert_eq!(runs[0].kind, FrameRunKind::Transparent);
        assert_eq!(runs[0].end, 5);
        assert_eq!(runs[1].kind, FrameRunKind::Render);
        assert_eq!(runs[1].start, 5);
        assert_eq!(runs[2].kind, FrameRunKind::Reuse);
    }

    /// SubRip has no animation of its own, so plain cues must reach `Reuse` —
    /// that is the whole speed-up. Every frame `Render` would mean the format
    /// is "supported" but ten times slower than it needs to be.
    #[test]
    fn plain_srt_text_is_static() {
        let cues =
            parse_srt_cues("1\n00:00:01,000 --> 00:00:09,000\n<i>italic</i> & <b>bold</b>\n")
                .expect("plain SubRip must parse");
        assert_eq!(cues.len(), 1);
        assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 9_000));
        assert!(!cues[0].dynamic);
    }

    /// VSFilter honours ASS override tags inside SRT text, so an animated one
    /// must be caught here too — holding a bitmap across a `\t()` would freeze
    /// the animation.
    #[test]
    fn ass_tags_inside_srt_make_a_cue_dynamic() {
        let cues =
            parse_srt_cues("1\n00:00:01,000 --> 00:00:09,000\n{\\move(0,0,9,9)}sliding\n").unwrap();
        assert!(cues[0].dynamic);
    }

    /// Two shapes that turn up constantly: a dot instead of the comma, and
    /// SubRip's position extension trailing the end time.
    #[test]
    fn srt_accepts_dot_separators_and_trailing_position_data() {
        let cues =
            parse_srt_cues("00:00:01.500 --> 00:00:02.750 X1:0 X2:720 Y1:0 Y2:576\nplaced\n")
                .unwrap();
        assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_500, 2_750));
    }

    /// Multi-line cues, a missing index line, and blank lines inside the file
    /// must not merge or drop cues.
    #[test]
    fn srt_counts_every_cue_with_or_without_index_lines() {
        let cues = parse_srt_cues(
            "00:00:01,000 --> 00:00:02,000\nfirst line\nsecond line\n\n\
             7\n00:00:03,000 --> 00:00:04,000\nnext\n\n\
             00:00:05,000 --> 00:00:06,000\nlast\n",
        )
        .unwrap();
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[2].start_ms, 5_000);
    }

    /// A timing line that does not parse means the plan cannot be trusted:
    /// render everything rather than guess.
    #[test]
    fn unparseable_srt_timing_falls_back_to_rendering_everything() {
        assert!(parse_srt_cues("1\nnot-a-time --> 00:00:02,000\nx\n").is_none());
        let runs = srt_plan("1\n00:00:xx,000 --> 00:00:02,000\nx\n", 60, true);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, FrameRunKind::Render);
        assert_eq!((runs[0].start, runs[0].end), (0, 60));
    }

    /// A file with no cues at all (an empty SRT, or something that is not one)
    /// must not silently plan a fully transparent render.
    #[test]
    fn an_srt_without_cues_renders_every_frame() {
        let runs = srt_plan("这不是一个字幕文件\n", 30, true);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, FrameRunKind::Render);
    }

    #[test]
    fn srt_timestamp_fields_are_range_checked() {
        assert_eq!(parse_srt_milliseconds("01:02:03,004"), Some(3_723_004));
        assert_eq!(parse_srt_milliseconds("00:00:00,5"), Some(500));
        assert_eq!(parse_srt_milliseconds("00:60:00,000"), None);
        assert_eq!(parse_srt_milliseconds("00:00:60,000"), None);
        assert_eq!(parse_srt_milliseconds("00:00:01,0000"), None);
        assert_eq!(parse_srt_milliseconds("0:00:01"), Some(1_000));
    }

    fn plan(body: &str, total: u64, reuse: bool) -> Vec<FrameRun> {
        let path = write_subtitle("ass", &format!("[Events]\n{body}"));
        let runs = subtitle_frame_runs(&path, NTSC(), total, reuse).unwrap();
        std::fs::remove_file(&path).unwrap();
        runs
    }

    /// `0.20s * 24000/1001 = 4.795`, so the subtitle first exists on frame 5.
    /// That boundary sits far from a frame tie, so no guard is needed and the
    /// transparent run must run right up to frame 5 — the first held bitmap
    /// comes from frame 5, never from an earlier, still-blank frame.
    #[test]
    fn static_span_starts_on_the_exact_first_visible_frame() {
        let runs = plan(
            "Dialogue: 0,0:00:00.20,0:00:02.00,Default,,0,0,0,,Basic subtitle\n",
            49,
            true,
        );
        assert_eq!(runs[0].kind, FrameRunKind::Transparent);
        assert_eq!(runs[0].start, 0);
        assert_eq!(runs[0].end, 5);
        assert_eq!(runs[1].kind, FrameRunKind::Render);
        assert_eq!(runs[1].start, 5);
        assert!(runs[1].end >= 6, "frame 5 must be rendered, got {runs:?}");
        assert_eq!(runs[2].kind, FrameRunKind::Reuse);
        assert_eq!(runs[2].start, runs[1].end);
    }

    /// `10.01s` is an exact tie at 24000/1001: frame 240 starts on precisely
    /// that instant, which is where a renderer using floating point could round
    /// either way. There a guard frame *is* emitted, so the frame before the
    /// boundary is rendered rather than assumed blank.
    #[test]
    fn an_exact_frame_tie_still_gets_its_guard_frame() {
        assert!(renderer_boundary(10_010, NTSC(), 300).near);
        assert!(!renderer_boundary(200, NTSC(), 300).near);

        let runs = plan(
            "Dialogue: 0,0:00:10.01,0:00:12.00,Default,,0,0,0,,Tie subtitle\n",
            300,
            true,
        );
        assert_eq!(runs[0].kind, FrameRunKind::Transparent);
        assert_eq!(runs[0].end, 239, "frame 239 must be guarded, got {runs:?}");
        assert_eq!(runs[1].kind, FrameRunKind::Render);
        assert_eq!(runs[1].start, 239);
    }

    /// Measured on a real two-hour subtitle: a line starting 28 minutes in at
    /// 0:28:25.12 is first drawn on frame 40 883, one frame after exact
    /// arithmetic's 40 882, because MaskSubMod's single-precision clock has
    /// fallen just short of the boundary by then. The plan must follow the
    /// renderer.
    #[test]
    fn late_boundaries_follow_the_renderers_clock() {
        let ms = ((28 * 60) + 25) * 1_000 + 120;
        assert_eq!(exact_frame(ms, NTSC(), u64::MAX), 40_882);
        assert_eq!(renderer_boundary(ms, NTSC(), u64::MAX).frame, 40_883);
        // Early on the clock is exact and the two agree.
        assert_eq!(
            renderer_boundary(1_000, NTSC(), u64::MAX).frame,
            exact_frame(1_000, NTSC(), u64::MAX)
        );
    }

    /// The renderer's frame for a boundary is, by definition, the first frame
    /// whose clock reaches it -- checked against a brute-force search across a
    /// long timeline at every rate the tool supports.
    #[test]
    fn renderer_boundary_is_the_first_frame_whose_clock_reaches_it() {
        for (num, den) in [
            (24_000, 1_001),
            (24, 1),
            (25, 1),
            (30_000, 1_001),
            (50, 1),
            (60_000, 1_001),
        ] {
            let rate = FrameRate::new(num, den, 24);
            let fps = masksub_fps(num, den);
            let mut frame = 0_u64;
            // Every 10 ms boundary across three hours.
            for ms in (0..3 * 3_600_000_u64).step_by(10) {
                while masksub_timestamp(frame, fps) < ms as i64 * 10_000 {
                    frame += 1;
                }
                assert_eq!(
                    renderer_boundary(ms, rate, u64::MAX).frame,
                    frame,
                    "{num}/{den} at {ms} ms"
                );
            }
        }
    }

    #[test]
    fn every_frame_is_covered_exactly_once_and_in_order() {
        for reuse in [true, false] {
            let runs = plan(
                "Dialogue: 0,0:00:00.20,0:00:02.00,Default,,0,0,0,,one\n\
                 Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\move(0,0,9,9)}two\n",
                90,
                reuse,
            );
            let mut cursor = 0;
            for run in &runs {
                assert_eq!(run.start, cursor, "gap or overlap in {runs:?}");
                assert!(run.end > run.start);
                cursor = run.end;
            }
            assert_eq!(cursor, 90);
        }
    }

    /// A reuse run may never be the first frame of a static span, at any
    /// subdivision boundary.
    #[test]
    fn no_reuse_run_ever_starts_a_static_piece() {
        let runs = plan(
            "Dialogue: 0,0:00:01.00,0:01:01.00,Default,,0,0,0,,long static line\n",
            1_500,
            true,
        );
        for pair in runs.windows(2) {
            if pair[1].kind == FrameRunKind::Reuse {
                assert_eq!(
                    pair[0].kind,
                    FrameRunKind::Render,
                    "a Reuse run must be seeded by a Render run: {runs:?}"
                );
            }
        }
        let rendered: u64 = runs
            .iter()
            .filter(|run| run.kind == FrameRunKind::Render)
            .map(|run| run.end - run.start)
            .sum();
        // One guard frame each side plus one render per static piece.
        assert!(
            (2..=STATIC_PIECES + 4).contains(&rendered),
            "expected roughly {STATIC_PIECES} renders, got {rendered}"
        );
    }

    #[test]
    fn disabling_reuse_still_skips_proven_empty_gaps() {
        let runs = plan(
            "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,line\n",
            200,
            false,
        );
        assert!(runs.iter().all(|run| run.kind != FrameRunKind::Reuse));
        assert!(
            runs.iter()
                .any(|run| run.kind == FrameRunKind::Transparent && run.end - run.start > 100)
        );
    }

    #[test]
    fn detects_every_vsfiltermod_time_varying_tag() {
        for text in [
            r"{\t(0,500,\frz30)}spin",
            r"{\move(0,0,100,100)}slide",
            r"{\mover(1,2,3,4,5)}radial",
            r"{\moves3(1,2,3,4,5,6)}spline",
            r"{\movevc(1,2,3,4)}clip",
            r"{\fad(200,200)}fade",
            r"{\fade(255,0,255,0,500,1000,1500)}fade7",
            r"{\k50}kara",
            r"{\K50}kara",
            r"{\kf50}kara",
            r"{\ko50}kara",
            r"{\kt100}kara",
            r"{\jitter(2,2,2,2,10)}shake",
            r"{\rnd4}random",
            r"{\rndx4}random",
            r"{\rnds8}random",
            r"{\an7\pos(0,0)\t(\fscx120)}nested",
            // VSFilterMod trims a tag's name, so whitespace does not hide it.
            r"{\t (0,500,\alpha&HFF&)}spaced fade",
            r"{\ t(\fscx120)}spaced transform",
            r"{\T(0,300,\1a&HFF&)}upper",
            r"{\fad (300,300)}spaced fad",
        ] {
            assert!(line_is_dynamic("", text), "should be dynamic: {text}");
        }
    }

    #[test]
    fn plain_and_statically_styled_lines_are_static() {
        for text in [
            "plain text",
            r"{\an8}top",
            r"{\pos(100,200)\fscx120\fscy120\bord3\shad2\blur1}styled",
            r"{\frz45\fax0.5\clip(0,0,100,100)}rotated",
            r"{\1c&HFFFFFF&\3c&H000000&}coloured",
            r"line with \N break",
        ] {
            assert!(!line_is_dynamic("", text), "should be static: {text}");
        }
    }

    #[test]
    fn only_self_placed_lines_are_out_of_collision_layout() {
        for text in [
            r"{\pos(10,20)}a",
            r"{\an7\move(0,0,9,9)}b",
            r"{\org(5,5)\frz10}c",
            r"{\ pos (1,2)}d",
        ] {
            assert!(line_is_positioned("", text), "positioned: {text}");
        }
        for text in [
            "plain",
            r"{\an8}top",
            r"{\fad(100,100)}fade",
            r"{\position}not a tag",
        ] {
            assert!(!line_is_positioned("", text), "not positioned: {text}");
        }
        assert!(line_is_positioned("Banner;30", "x"));
    }

    #[test]
    fn layout_unsafe_spans_cover_unpositioned_lines_with_a_margin() {
        let path = std::env::temp_dir().join(format!("bdnify-unsafe-{}.ass", std::process::id()));
        std::fs::write(
            &path,
            concat!(
                "[Events]\n",
                "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,stacked\n",
                "Dialogue: 0,0:00:01.50,0:00:03.00,Default,,0,0,0,,stacked too\n",
                r"Dialogue: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,{\pos(1,1)}placed",
                "\n",
            ),
        )
        .unwrap();
        let spans = schedule_spans(&path, NTSC(), 1_000).unwrap().layout_unsafe;
        let _ = std::fs::remove_file(&path);
        // 1.00s..3.00s at 23.976 is frames 24..72, merged and widened by one.
        assert_eq!(spans, vec![(24, 73)]);
    }

    #[test]
    fn banner_and_scroll_effects_are_dynamic() {
        for effect in [
            "Banner;30",
            "banner;30;1;0",
            "Scroll up;0;1080;30",
            "Scroll down;0;1080;30;10",
        ] {
            assert!(
                line_is_dynamic(effect, "plain"),
                "should be dynamic: {effect}"
            );
        }
        assert!(!line_is_dynamic("", "plain"));
    }

    #[test]
    fn exact_frame_matches_ceiling_of_the_frame_clock() {
        let rate = NTSC();
        // 0.200s * 23.976 = 4.795 -> 5; 1.000s -> 23.976 -> 24; 2.000s -> 47.95 -> 48
        assert_eq!(exact_frame(200, rate, 10_000), 5);
        assert_eq!(exact_frame(1_000, rate, 10_000), 24);
        assert_eq!(exact_frame(2_000, rate, 10_000), 48);
        // An exact multiple must not round up past itself.
        assert_eq!(exact_frame(0, rate, 10_000), 0);
        assert_eq!(
            exact_frame(1_001, FrameRate::new(1_000, 1_001, 1), 10_000),
            1
        );
    }

    #[test]
    fn unparseable_timing_falls_back_to_rendering_everything() {
        let runs = plan(
            "Dialogue: 0,not-a-time,0:00:02.00,Default,,0,0,0,,line\n",
            60,
            true,
        );
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].kind, FrameRunKind::Render);
        assert_eq!((runs[0].start, runs[0].end), (0, 60));
    }
}
