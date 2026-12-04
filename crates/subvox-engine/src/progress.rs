//! Progress, phase timing and machine-readable reporting.
//!
//! Two consumers, one source of truth:
//!
//! * `--log-format text` draws a single self-erasing terminal line with a bar,
//!   throughput, elapsed time and ETA. It is written to stderr so redirecting
//!   stdout never mixes it into machine output.
//! * `--log-format json` writes one JSON object per line to stdout. Every
//!   `progress` record carries the same numbers the bar shows, so a GUI never
//!   has to parse or re-derive anything from the human text.
//!
//! ETA is deliberately computed from the *whole run so far* rather than an
//! instantaneous rate. Reuse and transparent skipping make per-frame cost wildly
//! uneven — a burst of skipped frames would otherwise predict an ETA of zero.

use std::{
    fmt::Write as _,
    io::{IsTerminal as _, Write as _},
    time::{Duration, Instant},
};

use crate::{LogFormat, ProgressMode};

/// Named stage of a render, reported as `phase` in JSON and as the bar's label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Asking VSFilterMod for pixels and detecting subtitle events.
    Render,
    /// Parent-side validation and merging of worker manifests.
    Merge,
    /// Publishing the BDN XML document.
    Bdn,
}

impl Phase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Render => "render",
            Self::Merge => "merge",
            Self::Bdn => "bdn",
        }
    }
}

/// Wall-clock spent in each phase, reported once at the end.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhaseTimings {
    pub parse: Duration,
    pub render: Duration,
    pub png: Duration,
    pub merge: Duration,
    pub bdn: Duration,
}

impl PhaseTimings {
    fn to_json_fields(self) -> String {
        format!(
            "\"parse_seconds\":{:.3},\"render_seconds\":{:.3},\"png_seconds\":{:.3},\"merge_seconds\":{:.3},\"bdn_seconds\":{:.3}",
            self.parse.as_secs_f64(),
            self.render.as_secs_f64(),
            self.png.as_secs_f64(),
            self.merge.as_secs_f64(),
            self.bdn.as_secs_f64(),
        )
    }

    fn to_text_fields(self) -> String {
        format!(
            "parse {:.2}s | render {:.2}s | png {:.2}s | merge {:.2}s | bdn {:.2}s",
            self.parse.as_secs_f64(),
            self.render.as_secs_f64(),
            self.png.as_secs_f64(),
            self.merge.as_secs_f64(),
            self.bdn.as_secs_f64(),
        )
    }
}

/// A snapshot handed to the reporter. Everything is a running total.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProgressSnapshot {
    pub processed_frames: u64,
    pub total_frames: u64,
    /// Frames actually pulled from VSFilterMod.
    pub rendered_frames: u64,
    /// Frames advanced by holding a proven-static bitmap.
    pub reused_frames: u64,
    /// Frames advanced as transparent without a render.
    pub skipped_frames: u64,
    pub image_count: usize,
    pub closed_event_count: usize,
    /// Estimated work done and in all, in the units of `cost::CostModel`.
    /// When `work_total` is set, the percentage and the ETA follow work
    /// rather than frames: frames are far from equal, and a bar counting them
    /// races through cheap stretches and crawls through image sequences.
    pub work_done: u64,
    pub work_total: u64,
}

impl ProgressSnapshot {
    /// Done and total in whichever unit measures progress best.
    fn progress_units(&self) -> (u64, u64) {
        if self.work_total > 0 {
            (self.work_done.min(self.work_total), self.work_total)
        } else {
            (self.processed_frames, self.total_frames)
        }
    }
}

#[derive(Debug)]
pub struct ProgressReporter {
    mode: ProgressMode,
    log_format: LogFormat,
    phase: Phase,
    started: Instant,
    phase_started: Instant,
    last_draw: Instant,
    last_percent: u64,
    drew_line: bool,
    /// Terminal width used for the bar, resolved once.
    bar_width: usize,
}

/// Redraw at most this often, so a fast render does not spend its time
/// formatting escape sequences.
const MIN_REDRAW: Duration = Duration::from_millis(80);

impl ProgressReporter {
    pub fn new(mode: ProgressMode, log_format: LogFormat) -> Self {
        let now = Instant::now();
        // `auto` means "draw the bar for a human". Redirecting stderr to a file
        // or a pipe would otherwise fill it with thousands of carriage-return
        // redraws. JSON output is machine-facing and always emitted.
        let mode = if mode == ProgressMode::Auto
            && log_format == LogFormat::Text
            && !std::io::stderr().is_terminal()
        {
            ProgressMode::Off
        } else {
            mode
        };
        Self {
            mode,
            log_format,
            phase: Phase::Render,
            started: now,
            phase_started: now,
            last_draw: now.checked_sub(MIN_REDRAW * 2).unwrap_or(now),
            last_percent: u64::MAX,
            drew_line: false,
            bar_width: 24,
        }
    }

    /// Enter a phase. Returns how long the previous phase lasted.
    pub fn begin_phase(&mut self, phase: Phase) -> Duration {
        self.clear_line();
        let previous = self.phase_started.elapsed();
        self.phase = phase;
        self.phase_started = Instant::now();
        self.last_percent = u64::MAX;
        previous
    }

    pub fn phase_elapsed(&self) -> Duration {
        self.phase_started.elapsed()
    }

    /// Report progress. Cheap to call per frame: it throttles internally.
    pub fn report(&mut self, snapshot: ProgressSnapshot) {
        if self.mode == ProgressMode::Off || snapshot.total_frames == 0 {
            return;
        }
        let (done, total) = snapshot.progress_units();
        let finished = snapshot.processed_frames >= snapshot.total_frames;
        let percent = if finished {
            100
        } else {
            done.saturating_mul(100)
                .checked_div(total)
                .unwrap_or(0)
                .min(99)
        };
        if !finished && percent == self.last_percent && self.last_draw.elapsed() < MIN_REDRAW {
            return;
        }
        self.last_percent = percent;
        self.last_draw = Instant::now();
        match self.log_format {
            LogFormat::Text => self.draw_bar(snapshot, percent),
            LogFormat::Json => self.emit_json(snapshot, percent),
        }
    }

    fn rate_and_eta(&self, snapshot: ProgressSnapshot) -> (f64, Option<Duration>) {
        let elapsed = self.phase_started.elapsed().as_secs_f64();
        if elapsed <= 0.0 || snapshot.processed_frames == 0 {
            return (0.0, None);
        }
        // The displayed rate stays in frames; the ETA follows the work.
        let rate = snapshot.processed_frames as f64 / elapsed;
        if snapshot.processed_frames >= snapshot.total_frames {
            return (rate, Some(Duration::ZERO));
        }
        let (done, total) = snapshot.progress_units();
        if done == 0 {
            return (rate, None);
        }
        let seconds = total.saturating_sub(done) as f64 / (done as f64 / elapsed);
        // A pathological rate would overflow `from_secs_f64`; clamp instead of
        // reporting nonsense or panicking mid-render.
        if seconds.is_finite() {
            (
                rate,
                Some(Duration::from_secs_f64(seconds.clamp(0.0, 86_400.0))),
            )
        } else {
            (rate, None)
        }
    }

    fn draw_bar(&mut self, snapshot: ProgressSnapshot, percent: u64) {
        let (rate, eta) = self.rate_and_eta(snapshot);
        let filled = (self.bar_width as u64 * percent / 100) as usize;
        let mut line = String::with_capacity(160);
        let _ = write!(line, "\r[{}] ", self.phase.as_str());
        line.push('|');
        for slot in 0..self.bar_width {
            line.push(if slot < filled { '#' } else { '-' });
        }
        let _ = write!(
            line,
            "| {percent:>3}% {}/{} frames",
            snapshot.processed_frames, snapshot.total_frames
        );
        if snapshot.reused_frames > 0 || snapshot.skipped_frames > 0 {
            let _ = write!(
                line,
                " (render {} reuse {} skip {})",
                snapshot.rendered_frames, snapshot.reused_frames, snapshot.skipped_frames
            );
        }
        let _ = write!(
            line,
            " | {} img {} ev | {rate:.0} fps | {} | ETA {}",
            snapshot.image_count,
            snapshot.closed_event_count,
            format_clock(self.phase_started.elapsed()),
            eta.map_or_else(|| "--:--".to_owned(), format_clock),
        );
        // Pad over whatever the previous, possibly longer, line left behind.
        let mut stderr = std::io::stderr().lock();
        let _ = write!(stderr, "{line:<140}");
        let _ = stderr.flush();
        self.drew_line = true;
    }

    fn emit_json(&self, snapshot: ProgressSnapshot, percent: u64) {
        let (rate, eta) = self.rate_and_eta(snapshot);
        println!(
            "{{\"type\":\"progress\",\"phase\":\"{}\",\"percent\":{percent},\
\"processed_frames\":{},\"total_frames\":{},\
\"rendered_frames\":{},\"reused_frames\":{},\"skipped_frames\":{},\
\"images\":{},\"closed_events\":{},\
\"fps\":{rate:.2},\"elapsed_seconds\":{:.3},\"eta_seconds\":{}}}",
            self.phase.as_str(),
            snapshot.processed_frames,
            snapshot.total_frames,
            snapshot.rendered_frames,
            snapshot.reused_frames,
            snapshot.skipped_frames,
            snapshot.image_count,
            snapshot.closed_event_count,
            self.phase_started.elapsed().as_secs_f64(),
            eta.map_or_else(
                || "null".to_owned(),
                |eta| format!("{:.3}", eta.as_secs_f64())
            ),
        );
    }

    /// Erase the in-place bar so ordinary log lines start on a clean row.
    pub fn clear_line(&mut self) {
        if self.drew_line && self.log_format == LogFormat::Text {
            let mut stderr = std::io::stderr().lock();
            let _ = write!(stderr, "\r{:<140}\r", "");
            let _ = stderr.flush();
            self.drew_line = false;
        }
    }

    /// Final one-line result for the phase, kept on screen.
    pub fn finish_phase(&mut self, snapshot: ProgressSnapshot) {
        if self.mode == ProgressMode::Off || self.log_format != LogFormat::Text {
            return;
        }
        self.clear_line();
        let elapsed = self.phase_started.elapsed();
        let rate = if elapsed.as_secs_f64() > 0.0 {
            snapshot.processed_frames as f64 / elapsed.as_secs_f64()
        } else {
            0.0
        };
        eprintln!(
            "[{}] done: {} frames (render {} reuse {} skip {}) | {} img {} ev | {rate:.0} fps | {}",
            self.phase.as_str(),
            snapshot.processed_frames,
            snapshot.rendered_frames,
            snapshot.reused_frames,
            snapshot.skipped_frames,
            snapshot.image_count,
            snapshot.closed_event_count,
            format_clock(elapsed),
        );
    }

    /// Terminal summary line, or the JSON `summary` record.
    #[allow(clippy::too_many_arguments)]
    pub fn summary(
        &mut self,
        mode: &str,
        snapshot: ProgressSnapshot,
        timings: PhaseTimings,
        workers: usize,
        tasks: usize,
        output: &std::path::Path,
    ) {
        self.clear_line();
        let total = self.started.elapsed();
        match self.log_format {
            LogFormat::Json => println!(
                "{{\"type\":\"summary\",\"mode\":\"{mode}\",\"renderer\":\"dll\",\
\"workers\":{workers},\"tasks\":{tasks},\
\"total_frames\":{},\"rendered_frames\":{},\"reused_frames\":{},\"skipped_frames\":{},\
\"images\":{},\"events\":{},{},\"total_seconds\":{:.3},\"output\":{}}}",
                snapshot.total_frames,
                snapshot.rendered_frames,
                snapshot.reused_frames,
                snapshot.skipped_frames,
                snapshot.image_count,
                snapshot.closed_event_count,
                timings.to_json_fields(),
                total.as_secs_f64(),
                json_string(&output.display().to_string()),
            ),
            LogFormat::Text => {
                eprintln!("[time] {}", timings.to_text_fields());
                eprintln!(
                    "[done] {} event(s), {} image(s) in {} -> {}",
                    snapshot.closed_event_count,
                    snapshot.image_count,
                    format_clock(total),
                    output.display()
                );
            }
        }
    }
}

/// `MM:SS` below an hour, `H:MM:SS` above it.
fn format_clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes, seconds) = (seconds / 3_600, seconds % 3_600 / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Minimal JSON string escaping. Windows paths carry backslashes, which would
/// otherwise produce a document no strict parser accepts.
pub fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if control < ' ' => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_switches_to_hours_only_when_needed() {
        assert_eq!(format_clock(Duration::from_secs(0)), "00:00");
        assert_eq!(format_clock(Duration::from_secs(65)), "01:05");
        assert_eq!(format_clock(Duration::from_secs(3_599)), "59:59");
        assert_eq!(format_clock(Duration::from_secs(3_600)), "1:00:00");
        assert_eq!(format_clock(Duration::from_secs(7_385)), "2:03:05");
    }

    #[test]
    fn windows_paths_survive_json_escaping() {
        assert_eq!(
            json_string(r"D:\Subs\ep 01\out.xml"),
            "\"D:\\\\Subs\\\\ep 01\\\\out.xml\""
        );
        assert_eq!(json_string("tab\there"), "\"tab\\there\"");
    }

    #[test]
    fn eta_is_none_before_any_frame_and_zero_at_the_end() {
        let reporter = ProgressReporter::new(ProgressMode::Auto, LogFormat::Json);
        let (_, eta) = reporter.rate_and_eta(ProgressSnapshot {
            processed_frames: 0,
            total_frames: 100,
            ..ProgressSnapshot::default()
        });
        assert!(eta.is_none());
        let (_, eta) = reporter.rate_and_eta(ProgressSnapshot {
            processed_frames: 100,
            total_frames: 100,
            ..ProgressSnapshot::default()
        });
        assert_eq!(eta, Some(Duration::ZERO));
    }
}
