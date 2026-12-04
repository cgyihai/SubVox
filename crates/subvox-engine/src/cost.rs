//! Estimated rendering work across the timeline.
//!
//! Frames are not equal. A transparent frame is never rendered; a held frame
//! of a static span costs nothing past the span's probe; a frame drawing text
//! costs a few milliseconds; a frame on which VSFilterMod draws an external
//! bitmap costs an order of magnitude more -- it decodes a 1080p PNG and
//! samples it pixel by pixel. Image-sequence titles cluster, usually at the
//! start and the end of a film, so counting frames misjudges work badly
//! there: tasks cut by frame count put all the expensive work into a few
//! tasks at the end, and a frame-count progress bar races through the cheap
//! middle and crawls through the credits.
//!
//! The model here is piecewise constant: each frame costs what its run kind
//! and image coverage say. It decides where tasks are cut, which run first,
//! and how far along a render is.

use bdnify_core::{FrameRun, FrameRunKind};

/// What a frame drawing an external bitmap costs, in plain rendered frames.
/// Measured on a film's image-sequence credits: 66 ms a frame, against about
/// 5 ms for a frame of dialogue.
pub const IMAGE_FRAME_COST: u64 = 12;

/// Per-frame cost over `0..frames`, as segments of constant cost.
#[derive(Debug, Clone)]
pub struct CostModel {
    /// Segment start frames, ascending; the first is 0.
    starts: Vec<u64>,
    /// Cost of each frame in the segment.
    costs: Vec<u64>,
    /// Total cost before each segment.
    before: Vec<u64>,
    frames: u64,
}

impl CostModel {
    /// `runs` is the plan (`None`: every frame renders); `images` the sorted,
    /// merged spans of frames that draw external bitmaps.
    pub fn new(frames: u64, runs: Option<&[FrameRun]>, images: &[(u64, u64)]) -> Self {
        let everything = [FrameRun {
            start: 0,
            end: frames,
            kind: FrameRunKind::Render,
        }];
        let runs = runs.unwrap_or(&everything);

        // Every point where the per-frame cost may change.
        let mut cuts = vec![0, frames];
        for run in runs {
            cuts.extend([run.start, run.end]);
            if run.kind == FrameRunKind::Reuse {
                // A reuse span renders its first frame (or two) to check it.
                cuts.push(run.start + 1);
            }
        }
        for &(start, end) in images {
            cuts.extend([start, end]);
        }
        cuts.retain(|&frame| frame <= frames);
        cuts.sort_unstable();
        cuts.dedup();

        let mut model = Self {
            starts: Vec::new(),
            costs: Vec::new(),
            before: Vec::new(),
            frames,
        };
        let mut total = 0_u64;
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let run = runs[runs
                .partition_point(|run| run.end <= start)
                .min(runs.len() - 1)];
            let base = match run.kind {
                FrameRunKind::Render => 1,
                FrameRunKind::Reuse if start == run.start => 1,
                FrameRunKind::Reuse | FrameRunKind::Transparent => 0,
            };
            let in_image = images
                .get(images.partition_point(|&(_, image_end)| image_end <= start))
                .is_some_and(|&(image_start, _)| image_start <= start);
            let cost = if in_image {
                base * IMAGE_FRAME_COST
            } else {
                base
            };
            model.starts.push(start);
            model.costs.push(cost);
            model.before.push(total);
            total += cost * (end - start);
        }
        if model.starts.is_empty() {
            model.starts.push(0);
            model.costs.push(0);
            model.before.push(0);
        }
        model
    }

    /// Cost of frames `0..frame`.
    pub fn before(&self, frame: u64) -> u64 {
        let frame = frame.min(self.frames);
        let segment = self
            .starts
            .partition_point(|&start| start <= frame)
            .saturating_sub(1);
        self.before[segment] + self.costs[segment] * (frame - self.starts[segment])
    }

    /// Cost of frames `start..end`.
    pub fn between(&self, start: u64, end: u64) -> u64 {
        self.before(end).saturating_sub(self.before(start))
    }

    pub fn total(&self) -> u64 {
        self.before(self.frames)
    }

    /// The first frame by which `work` has been done: the smallest `f` with
    /// `before(f) >= work`.
    pub fn frame_reaching(&self, work: u64) -> u64 {
        let (mut low, mut high) = (0, self.frames);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.before(middle) >= work {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: u64, end: u64, kind: FrameRunKind) -> FrameRun {
        FrameRun { start, end, kind }
    }

    #[test]
    fn frames_cost_what_their_run_and_images_say() {
        let runs = [
            run(0, 10, FrameRunKind::Transparent),
            run(10, 20, FrameRunKind::Render),
            run(20, 30, FrameRunKind::Reuse),
            run(30, 40, FrameRunKind::Render),
        ];
        let model = CostModel::new(40, Some(&runs), &[(35, 40)]);
        assert_eq!(model.between(0, 10), 0, "transparent");
        assert_eq!(model.between(10, 20), 10, "rendered");
        assert_eq!(model.between(20, 30), 1, "reuse: only its probe");
        assert_eq!(model.between(30, 35), 5);
        assert_eq!(model.between(35, 40), 5 * IMAGE_FRAME_COST, "images");
        assert_eq!(model.total(), 16 + 5 * IMAGE_FRAME_COST);
        // `before` is the prefix sum of the per-frame costs.
        let brute: Vec<u64> = (0..=40).map(|f| model.between(0, f)).collect();
        for f in 0..=40 {
            assert_eq!(model.before(f), brute[f as usize]);
        }
    }

    #[test]
    fn frame_reaching_inverts_the_prefix_cost() {
        let model = CostModel::new(100, None, &[(50, 60)]);
        for work in 0..=model.total() {
            let frame = model.frame_reaching(work);
            assert!(model.before(frame) >= work);
            assert!(frame == 0 || model.before(frame - 1) < work);
        }
    }

    #[test]
    fn no_plan_means_every_frame_renders() {
        let model = CostModel::new(10, None, &[]);
        assert_eq!(model.total(), 10);
    }
}
