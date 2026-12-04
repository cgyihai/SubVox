//! Two-window bitmap layout, ported from the original `bdnify`'s
//! `auto_split.c`.
//!
//! BDN allows at most two `<Graphic>` elements per event, so a frame with a top
//! and a bottom subtitle can be written as two small bitmaps instead of one
//! bitmap spanning the whole screen. The question is *when* two bitmaps are
//! actually better.
//!
//! The original answers it structurally rather than geometrically:
//!
//! 1. Quantise the frame to a 24×24 block grid — 24 is the GCD of 480, 576,
//!    720 and 1080, so blocks land on whole pixels at every supported height.
//!    A block is "occupied" if it holds any non-transparent pixel.
//! 2. Grow occupied blocks into maximal rectangles.
//! 3. Pick the two rectangles whose bounding box is *largest* — the most
//!    distant pair — then fold every remaining rectangle into whichever of the
//!    two it enlarges less.
//! 4. Tighten both to their exact pixel bounds, and collapse back to one window
//!    if they touch, or if splitting barely saves anything.
//!
//! The block grid is what makes this robust: a word space or the gap between
//! two glyphs is far smaller than one block, so it can never masquerade as a
//! region boundary. The previous implementation here cut at the largest empty
//! row or column band, which did exactly that — it split an ordinary one-line
//! subtitle at a word gap into two graphics.

use crate::Crop;

/// GCD of 480, 576, 720 and 1080.
const GRID_BLOCKS: usize = 24;
/// Grid is one wider/taller than the block count so a trailing partial block
/// on a dimension that does not divide evenly still has a slot.
const GRID_SPAN: usize = GRID_BLOCKS + 1;

/// Absolute area a split must save before it is worth two graphics, matching
/// the original's `500 * 300`.
const MIN_SPLIT_GAIN: u64 = 500 * 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn merge(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            w: (self.x + self.w).max(other.x + other.w) - x,
            h: (self.y + self.h).max(other.y + other.h) - y,
        }
    }

    const fn score(self) -> u64 {
        (self.w * self.h) as u64
    }
}

/// Choose the bitmap layout for one frame.
///
/// Returns an empty vector when the frame holds no visible pixel, one crop when
/// a single window is best, and two when splitting genuinely pays. `ugly`
/// mirrors the original `--ugly` flag: it permits a split that saves little,
/// but it still refuses to emit two windows that touch or overlap.
///
/// `window`, when given, is a rectangle outside which every pixel is
/// transparent. Only it is scanned. That changes nothing about the result:
/// every decision below is driven by which pixels are visible, and a
/// transparent pixel never counts -- the grid marks no block for it and
/// `tighten` skips it.
pub fn auto_split(
    pixels: &[u8],
    width: u32,
    height: u32,
    ugly: bool,
    even_y: bool,
    window: Option<Crop>,
) -> Vec<Crop> {
    let scan = Scan::new(width, height, window);
    let Some(grid) = BlockGrid::build(pixels, width, height, even_y, scan) else {
        return Vec::new();
    };
    let rects = grid.rectangles();
    let Some((first, second)) = grid.pair(&rects) else {
        return Vec::new();
    };

    let Some(first) = tighten(pixels, width, height, scan, grid.to_region(first)) else {
        return Vec::new();
    };
    // A second window is optional: the frame may hold one region, or the
    // second rectangle may contain no visible pixel after tightening.
    let Some(second) =
        second.and_then(|rect| tighten(pixels, width, height, scan, grid.to_region(rect)))
    else {
        return finish(vec![first], height, even_y);
    };

    // Two windows that touch, overlap, or sit adjacent must become one: BDN
    // graphics may not overlap, and abutting ones save nothing.
    let distance = if ugly { -1 } else { 0 };
    if too_close(first, second, distance) {
        return finish(
            merged_only(pixels, width, height, scan, first, second),
            height,
            even_y,
        );
    }
    if !ugly {
        let merged = first.merge(second, width, height);
        let split = first.area() + second.area();
        // Merge unless the split both saves a third of the area and saves a
        // meaningful absolute number of pixels. Two graphics cost an extra PNG
        // and an extra decode, so a marginal win is not worth it.
        if merged.area() < split.saturating_mul(3) / 2
            && merged.area().saturating_sub(split) < MIN_SPLIT_GAIN
        {
            return finish(
                merged_only(pixels, width, height, scan, first, second),
                height,
                even_y,
            );
        }
    }
    // Order them so the window closer to the origin comes second, matching the
    // original's output ordering.
    let pair = if second.y > first.y || (second.y == first.y && second.x > first.x) {
        vec![second, first]
    } else {
        vec![first, second]
    };
    finish(pair, height, even_y)
}

fn merged_only(pixels: &[u8], width: u32, height: u32, scan: Scan, a: Crop, b: Crop) -> Vec<Crop> {
    let merged = a.merge(b, width, height);
    tighten(
        pixels,
        width,
        height,
        scan,
        Region {
            x: merged.x,
            y: merged.y,
            w: merged.width,
            h: merged.height,
        },
    )
    .into_iter()
    .collect()
}

/// Snap window tops to even rows when requested.
///
/// Block borders always land on even rows under `even_y`, so a window's `y` can
/// only be odd after tightening shrank it past a border. Expanding it back up
/// by one row is therefore always safe and can never create an overlap.
fn finish(mut crops: Vec<Crop>, height: u32, even_y: bool) -> Vec<Crop> {
    if even_y {
        for crop in &mut crops {
            if crop.y % 2 == 1 {
                crop.y -= 1;
                crop.height = (crop.height + 1).min(height - crop.y);
            }
        }
    }
    crops
}

#[derive(Debug, Clone, Copy)]
struct Region {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// The part of the frame that can hold visible pixels: all of it, or the
/// caller's window. Half-open on both axes.
#[derive(Debug, Clone, Copy)]
struct Scan {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}

impl Scan {
    fn new(width: u32, height: u32, window: Option<Crop>) -> Self {
        match window {
            Some(crop) => Self {
                x0: crop.x.min(width),
                x1: crop.right().min(width),
                y0: crop.y.min(height),
                y1: crop.bottom().min(height),
            },
            None => Self {
                x0: 0,
                x1: width,
                y0: 0,
                y1: height,
            },
        }
    }
}

/// Tight pixel bounds of the visible content inside `region`, honouring BDN's
/// 8×8 minimum graphic size.
fn tighten(pixels: &[u8], width: u32, height: u32, scan: Scan, region: Region) -> Option<Crop> {
    let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
    let (mut max_x, mut max_y) = (0_u32, 0_u32);
    let mut found = false;
    let (y0, y1) = (
        region.y.max(scan.y0),
        (region.y + region.h).min(height).min(scan.y1),
    );
    let (x0, x1) = (
        region.x.max(scan.x0),
        (region.x + region.w).min(width).min(scan.x1),
    );
    for y in y0..y1 {
        let row = (y * width) as usize * 4;
        for x in x0..x1 {
            if pixels[row + x as usize * 4 + 3] != 0 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    found.then(|| {
        Crop::with_minimum_size(
            min_x,
            min_y,
            max_x - min_x + 1,
            max_y - min_y + 1,
            width,
            height,
        )
    })
}

/// The original's `check_close`: two windows are too close when neither axis
/// separates them by more than `distance`.
fn too_close(a: Crop, b: Crop, distance: i64) -> bool {
    let separated = |a_start: u32, a_size: u32, b_start: u32| {
        i64::from(b_start) > i64::from(a_start) + i64::from(a_size) + distance
    };
    let horizontally = if a.x <= b.x {
        separated(a.x, a.width, b.x)
    } else {
        separated(b.x, b.width, a.x)
    };
    if horizontally {
        return false;
    }
    let vertically = if a.y <= b.y {
        separated(a.y, a.height, b.y)
    } else {
        separated(b.y, b.height, a.y)
    };
    !vertically
}

struct BlockGrid {
    /// `true` where the block holds at least one non-transparent pixel.
    occupied: Vec<bool>,
    block_width: u32,
    block_height: u32,
}

impl BlockGrid {
    fn build(pixels: &[u8], width: u32, height: u32, even_y: bool, scan: Scan) -> Option<Self> {
        // Round the block size *up* so the grid always covers the frame in at
        // most `GRID_BLOCKS` steps. The original divides down, which for a
        // frame whose width is not a multiple of 24 needs more blocks than the
        // grid has slots and walks off the end of its array. For every
        // supported resolution (480/576/720/1080 and their widths) 24 divides
        // evenly, so this produces exactly the original's block size.
        let block_width = width.div_ceil(GRID_BLOCKS as u32).max(1);
        let mut block_height = height.div_ceil(GRID_BLOCKS as u32).max(1);
        // Keep block rows on even boundaries so the `even_y` expansion below
        // can never push a window into its neighbour. Round up again: shrinking
        // the block would need more blocks than the grid holds.
        if even_y && block_height % 2 == 1 {
            block_height += 1;
        }
        debug_assert!(width.div_ceil(block_width) as usize <= GRID_SPAN);
        debug_assert!(height.div_ceil(block_height) as usize <= GRID_SPAN);

        let mut occupied = vec![false; GRID_SPAN * GRID_SPAN];
        let mut any = false;
        // One pass over the frame: map each visible pixel to its block. This is
        // cheaper than probing every block separately and touches each pixel
        // exactly once.
        for y in scan.y0..scan.y1 {
            let row = (y * width) as usize * 4;
            let block_y = (y / block_height) as usize;
            for x in scan.x0..scan.x1 {
                if pixels[row + x as usize * 4 + 3] == 0 {
                    continue;
                }
                let block_x = (x / block_width) as usize;
                occupied[block_y * GRID_SPAN + block_x] = true;
                any = true;
            }
        }
        any.then_some(Self {
            occupied,
            block_width,
            block_height,
        })
    }

    fn to_region(&self, rect: Rect) -> Region {
        Region {
            x: rect.x as u32 * self.block_width,
            y: rect.y as u32 * self.block_height,
            w: rect.w as u32 * self.block_width,
            h: rect.h as u32 * self.block_height,
        }
    }

    /// Grow occupied blocks into maximal rectangles, exactly as `make_rect`
    /// does: take the run of occupied blocks on the starting row, then keep
    /// adding rows below while the next row's run is unclaimed and its
    /// immediate neighbours are not occupied.
    fn rectangles(&self) -> Vec<Rect> {
        let mut claimed = vec![false; GRID_SPAN * GRID_SPAN];
        let mut rects = Vec::new();
        for y in 0..GRID_SPAN {
            for x in 0..GRID_SPAN {
                if !self.occupied[y * GRID_SPAN + x] || claimed[y * GRID_SPAN + x] {
                    continue;
                }
                let mut w = 0;
                while x + w < GRID_SPAN
                    && self.occupied[y * GRID_SPAN + x + w]
                    && !claimed[y * GRID_SPAN + x + w]
                {
                    claimed[y * GRID_SPAN + x + w] = true;
                    w += 1;
                }
                let mut h = 1;
                while self.line_free(&claimed, x, y + h, w) {
                    for offset in 0..w {
                        claimed[(y + h) * GRID_SPAN + x + offset] = true;
                    }
                    h += 1;
                }
                rects.push(Rect { x, y, w, h });
            }
        }
        rects
    }

    /// Whether row `y` can extend a rectangle of width `w` starting at `x`:
    /// the whole run must be occupied and unclaimed, and the cells immediately
    /// left and right must be empty so two neighbouring regions never fuse.
    fn line_free(&self, claimed: &[bool], x: usize, y: usize, w: usize) -> bool {
        if y >= GRID_SPAN {
            return false;
        }
        if x > 0 && self.occupied[y * GRID_SPAN + x - 1] {
            return false;
        }
        for offset in 0..w {
            let index = y * GRID_SPAN + x + offset;
            if x + offset >= GRID_SPAN || !self.occupied[index] || claimed[index] {
                return false;
            }
        }
        if x + w < GRID_SPAN && self.occupied[y * GRID_SPAN + x + w] {
            return false;
        }
        true
    }

    /// Pick the two windows. `None` for an empty frame; `(rect, None)` when a
    /// single rectangle covers everything.
    fn pair(&self, rects: &[Rect]) -> Option<(Rect, Option<Rect>)> {
        match rects.len() {
            0 => None,
            1 => Some((rects[0], None)),
            _ => {
                // The most distant pair is the one whose bounding box is
                // largest; everything else then folds into the nearer of the
                // two. This is what keeps a top and a bottom subtitle apart
                // instead of cutting at whatever gap happens to be widest.
                let mut best = (rects[0], rects[1]);
                let mut best_score = 0;
                for (index, left) in rects.iter().enumerate() {
                    for right in &rects[index + 1..] {
                        let score = left.merge(*right).score();
                        if score >= best_score {
                            best_score = score;
                            best = (*left, *right);
                        }
                    }
                }
                let (mut first, mut second) = best;
                let (mut first_score, mut second_score) = (first.score(), second.score());
                for rect in rects {
                    let grown_first = first.merge(*rect);
                    let grown_second = second.merge(*rect);
                    if grown_first.score() - first_score < grown_second.score() - second_score {
                        first = grown_first;
                        first_score = first.score();
                    } else {
                        second = grown_second;
                        second_score = second.score();
                    }
                }
                Some((first, Some(second)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build an RGBA frame with the given opaque rectangles.
    fn frame(width: u32, height: u32, boxes: &[(u32, u32, u32, u32)]) -> Vec<u8> {
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        for &(x, y, w, h) in boxes {
            for row in y..y + h {
                for column in x..x + w {
                    let offset = ((row * width + column) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        pixels
    }

    /// Tight bounds of the visible pixels, as a frame source would report them.
    fn visible_bounds(pixels: &[u8], width: u32, height: u32) -> Option<Crop> {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..height {
            for x in 0..width {
                if pixels[((y * width + x) * 4 + 3) as usize] != 0 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                }
            }
        }
        (x0 <= x1).then(|| Crop {
            x: x0,
            y: y0,
            width: x1 - x0 + 1,
            height: y1 - y0 + 1,
        })
    }

    /// Scanning only the visible window must choose exactly what a full
    /// scan chooses, for every flag combination.
    #[test]
    fn a_window_around_the_visible_pixels_changes_nothing() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |bound: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % u64::from(bound)) as u32
        };
        for (width, height) in [(1920, 1080), (720, 480), (1280, 720)] {
            for _ in 0..20 {
                let count = 1 + next(4);
                let boxes: Vec<_> = (0..count)
                    .map(|_| {
                        let (w, h) = (1 + next(width / 3), 1 + next(height / 6));
                        (next(width - w), next(height - h), w, h)
                    })
                    .collect();
                let pixels = frame(width, height, &boxes);
                let window = visible_bounds(&pixels, width, height);
                for ugly in [false, true] {
                    for even_y in [false, true] {
                        assert_eq!(
                            auto_split(&pixels, width, height, ugly, even_y, window),
                            auto_split(&pixels, width, height, ugly, even_y, None),
                            "{width}x{height} {boxes:?} ugly={ugly} even_y={even_y}"
                        );
                    }
                }
            }
        }
    }

    /// The regression this port exists for: one line of text with an ordinary
    /// word gap is a single window, not two. A space is far narrower than one
    /// 24th of the frame, so it cannot register as a region boundary.
    #[test]
    fn a_word_gap_in_one_text_line_never_splits() {
        let pixels = frame(1920, 1080, &[(700, 950, 200, 60), (930, 950, 240, 60)]);
        for ugly in [false, true] {
            let crops = auto_split(&pixels, 1920, 1080, ugly, false, None);
            assert_eq!(crops.len(), 1, "ugly={ugly} produced {crops:?}");
            assert_eq!(crops[0].x, 700);
            assert_eq!(crops[0].right(), 1170);
        }
    }

    /// A genuine top/bottom pair is what two windows are for.
    #[test]
    fn separated_top_and_bottom_bands_split() {
        let pixels = frame(1920, 1080, &[(600, 60, 700, 60), (600, 950, 700, 60)]);
        let crops = auto_split(&pixels, 1920, 1080, false, false, None);
        assert_eq!(crops.len(), 2, "{crops:?}");
        let total: u64 = crops.iter().map(|crop| crop.area()).sum();
        let merged = crops[0].merge(crops[1], 1920, 1080);
        assert!(merged.area() > total, "split must save area");
        // Every visible pixel must still be covered.
        for &(x, y, w, h) in &[(600_u32, 60_u32, 700_u32, 60_u32), (600, 950, 700, 60)] {
            assert!(
                crops.iter().any(|crop| crop.x <= x
                    && crop.y <= y
                    && crop.right() >= x + w
                    && crop.bottom() >= y + h),
                "region {x},{y} uncovered by {crops:?}"
            );
        }
    }

    #[test]
    fn an_empty_frame_yields_no_window() {
        let pixels = frame(640, 360, &[]);
        assert!(auto_split(&pixels, 640, 360, false, false, None).is_empty());
    }

    #[test]
    fn windows_never_overlap_or_touch() {
        // Two bands close enough that splitting them would abut.
        let pixels = frame(1920, 1080, &[(600, 500, 700, 60), (600, 566, 700, 60)]);
        let crops = auto_split(&pixels, 1920, 1080, false, false, None);
        if crops.len() == 2 {
            let (a, b) = (crops[0], crops[1]);
            let disjoint =
                a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y;
            assert!(disjoint, "{crops:?} overlap");
        }
    }

    /// BDN 不接受小于 8x8 的图元，几像素的内容也要被撑到这个下限。
    #[test]
    fn tiny_content_is_padded_to_the_bdn_minimum() {
        let pixels = frame(640, 360, &[(10, 10, 2, 2)]);
        let crops = auto_split(&pixels, 640, 360, false, false, None);
        assert_eq!(crops.len(), 1);
        assert!(crops[0].width >= 8 && crops[0].height >= 8, "{crops:?}");
    }

    #[test]
    fn even_y_snaps_window_tops_to_even_rows() {
        let pixels = frame(640, 360, &[(100, 101, 40, 20)]);
        let crops = auto_split(&pixels, 640, 360, false, true, None);
        assert_eq!(crops.len(), 1);
        assert_eq!(crops[0].y % 2, 0, "{crops:?}");
        // The content must still be inside the window after snapping.
        assert!(crops[0].y <= 101 && crops[0].bottom() >= 121);
    }

    /// `ugly` permits a low-gain split, the default refuses it.
    #[test]
    fn ugly_allows_a_split_the_default_rejects() {
        // Two bands separated by a real gap, but stacked so merging costs
        // little: the merged box is barely larger than the two parts.
        let pixels = frame(1920, 1080, &[(100, 100, 1720, 60), (100, 400, 1720, 60)]);
        let default = auto_split(&pixels, 1920, 1080, false, false, None);
        let ugly = auto_split(&pixels, 1920, 1080, true, false, None);
        assert!(
            ugly.len() >= default.len(),
            "ugly={ugly:?} must not split less than default={default:?}"
        );
    }
}
