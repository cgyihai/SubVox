use bdnify_core::{
    Crop, Event, Frame, FrameRate, FrameRun, FrameRunKind, FrameSource, PixelFormat, RenderOptions,
    RenderSink, render_frames, render_frames_to_sink_with_active_ranges,
    render_frames_to_sink_with_frame_runs,
};

struct MemoryFrames(Vec<Frame>);

impl FrameSource for MemoryFrames {
    fn dimensions(&self) -> (u32, u32) {
        (self.0[0].width, self.0[0].height)
    }
    fn frame_count(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_frame(&mut self, index: u64) -> bdnify_core::Result<Frame> {
        Ok(self.0[index as usize].clone())
    }
}

fn frame(width: u32, height: u32, opaque: &[(u32, u32)]) -> Frame {
    let mut pixels = vec![0; (width * height * 4) as usize];
    for &(x, y) in opaque {
        let offset = ((y * width + x) * 4) as usize;
        pixels[offset..offset + 4].copy_from_slice(&[0, 0, 255, 255]); // BGRA input
    }
    Frame::new(width, height, PixelFormat::Bgra, pixels).unwrap()
}

#[test]
fn merges_identical_frames_and_closes_at_change() {
    let transparent = frame(8, 8, &[]);
    let subtitle = frame(8, 8, &[(3, 3)]);
    let changed = frame(8, 8, &[(4, 3)]);
    let mut source = MemoryFrames(vec![
        transparent.clone(),
        subtitle.clone(),
        subtitle,
        changed,
        transparent,
    ]);
    let result = render_frames(&mut source, &RenderOptions::default()).unwrap();
    assert_eq!(result.events.len(), 2);
    assert_eq!(
        (result.events[0].start_frame, result.events[0].end_frame),
        (1, 3)
    );
    assert_eq!(
        (result.events[1].start_frame, result.events[1].end_frame),
        (3, 4)
    );
    assert_eq!(
        result.events[0].crops,
        vec![Crop {
            x: 0,
            y: 0,
            width: 8,
            height: 8
        }]
    );
}

#[test]
fn supports_two_separated_regions() {
    let options = RenderOptions {
        buffer_optimization: true,
        ..RenderOptions::default()
    };
    let mut source = MemoryFrames(vec![frame(32, 8, &[(1, 3), (30, 3)])]);
    let result = render_frames(&mut source, &options).unwrap();
    assert_eq!(result.events[0].crops.len(), 2);
}

#[test]
fn splits_widely_separated_top_and_bottom_text_bands() {
    let options = RenderOptions {
        buffer_optimization: true,
        ..RenderOptions::default()
    };
    // Multiple disconnected glyph-like components per line previously caused
    // greedy component grouping to merge the two lines into one large crop.
    let mut source = MemoryFrames(vec![frame(
        100,
        80,
        &[(20, 8), (28, 8), (36, 8), (24, 66), (32, 66), (40, 66)],
    )]);
    let result = render_frames(&mut source, &options).unwrap();
    let crops = &result.events[0].crops;
    assert_eq!(crops.len(), 2);
    assert!(crops.iter().any(|crop| crop.y < 20));
    assert!(crops.iter().any(|crop| crop.y > 50));
}

#[test]
fn parses_supported_rate() {
    assert_eq!("24000/1001".parse::<FrameRate>().unwrap().nominal_fps(), 24);
}

#[test]
fn respects_seek_count_and_splits_long_events() {
    let subtitle = frame(8, 8, &[(3, 3)]);
    let mut source = MemoryFrames(vec![
        frame(8, 8, &[]),
        subtitle.clone(),
        subtitle.clone(),
        subtitle.clone(),
        subtitle,
        frame(8, 8, &[]),
    ]);
    let options = RenderOptions {
        seek: 1,
        count: Some(4),
        split_at: 2,
        min_split: 1,
        ..RenderOptions::default()
    };
    let result = render_frames(&mut source, &options).unwrap();
    assert_eq!(result.processed_start, 1);
    assert_eq!(result.processed_end, 5);
    assert_eq!(result.events.len(), 2);
    assert_eq!(
        (result.events[0].start_frame, result.events[0].end_frame),
        (1, 3)
    );
    assert_eq!(
        (result.events[1].start_frame, result.events[1].end_frame),
        (3, 5)
    );
    assert!(result.events.iter().all(|event| event.image_frame == 1));
}

#[test]
fn multiple_jobs_preserve_order_and_output() {
    let frames = vec![
        frame(8, 8, &[]),
        frame(8, 8, &[(1, 1)]),
        frame(8, 8, &[(1, 1)]),
        frame(8, 8, &[(2, 1)]),
        frame(8, 8, &[]),
    ];
    let mut single_source = MemoryFrames(frames.clone());
    let mut multi_source = MemoryFrames(frames);
    let single = render_frames(&mut single_source, &RenderOptions::default()).unwrap();
    let multi = render_frames(
        &mut multi_source,
        &RenderOptions {
            jobs: 3,
            ..RenderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(single.events.len(), multi.events.len());
    assert_eq!(single.images.len(), multi.images.len());
    for (left, right) in single.events.iter().zip(&multi.events) {
        assert_eq!(left.start_frame, right.start_frame);
        assert_eq!(left.end_frame, right.end_frame);
        assert_eq!(left.crops, right.crops);
    }
}

#[derive(Default)]
struct EventSink(Vec<Event>);

impl RenderSink for EventSink {
    fn on_image(
        &mut self,
        _frame_number: u64,
        _image: bdnify_core::FrameView<'_>,
        _crops: &[Crop],
    ) -> bdnify_core::Result<()> {
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> bdnify_core::Result<()> {
        self.0.push(event);
        Ok(())
    }
}

struct CountingFrames {
    frames: Vec<Frame>,
    reads: Vec<u64>,
}

impl FrameSource for CountingFrames {
    fn dimensions(&self) -> (u32, u32) {
        (self.frames[0].width, self.frames[0].height)
    }
    fn frame_count(&self) -> u64 {
        self.frames.len() as u64
    }
    fn read_frame(&mut self, index: u64) -> bdnify_core::Result<Frame> {
        self.reads.push(index);
        Ok(self.frames[index as usize].clone())
    }
}

#[test]
fn active_ranges_skip_source_reads_but_close_events_at_the_gap() {
    let subtitle = frame(8, 8, &[(3, 3)]);
    let mut source = CountingFrames {
        frames: vec![
            frame(8, 8, &[]),
            frame(8, 8, &[]),
            subtitle.clone(),
            subtitle,
            frame(8, 8, &[]),
        ],
        reads: Vec::new(),
    };
    let mut sink = EventSink::default();
    let summary = render_frames_to_sink_with_active_ranges(
        &mut source,
        &RenderOptions::default(),
        &mut sink,
        Some(&[(2, 4)]),
        |_| {},
    )
    .unwrap();
    assert_eq!(source.reads, vec![2, 3]);
    assert_eq!(summary.skipped_source_frames, 3);
    assert_eq!(sink.0.len(), 1);
    assert_eq!((sink.0[0].start_frame, sink.0[0].end_frame), (2, 4));
}

/// A `Render` run must request every one of its frames. A plan is built from
/// ASS timestamps alone, so it can only prove that a span is empty; it can
/// never prove that a span's bitmap stays constant. Holding a bitmap across a
/// span silently dropped every static subtitle whose span began one padding
/// frame before the text actually appeared.
#[test]
fn render_runs_request_every_frame_and_never_hold_a_bitmap() {
    let subtitle = frame(8, 8, &[(3, 3)]);
    let mut source = CountingFrames {
        frames: vec![
            frame(8, 8, &[]),
            frame(8, 8, &[]),
            subtitle.clone(),
            subtitle,
            frame(8, 8, &[]),
        ],
        reads: Vec::new(),
    };
    // The Render run starts one frame before the subtitle appears, exactly as
    // the CLI's conservative timestamp padding does.
    let plan = [
        FrameRun {
            start: 0,
            end: 1,
            kind: FrameRunKind::Transparent,
        },
        FrameRun {
            start: 1,
            end: 5,
            kind: FrameRunKind::Render,
        },
    ];
    let mut sink = EventSink::default();
    let summary = render_frames_to_sink_with_frame_runs(
        &mut source,
        &RenderOptions::default(),
        &mut sink,
        Some(&plan),
        |_| {},
    )
    .unwrap();
    assert_eq!(source.reads, vec![1, 2, 3, 4]);
    assert_eq!(summary.skipped_source_frames, 1);
    assert_eq!(sink.0.len(), 1);
    assert_eq!((sink.0[0].start_frame, sink.0[0].end_frame), (2, 4));
}

/// Events from rendering every frame -- the ground truth a plan must match.
fn every_frame(frames: &[Frame]) -> Vec<(u64, u64, u64)> {
    let mut source = MemoryFrames(frames.to_vec());
    let mut sink = EventSink::default();
    render_frames_to_sink_with_frame_runs(
        &mut source,
        &RenderOptions::default(),
        &mut sink,
        None,
        |_| {},
    )
    .unwrap();
    sink.0
        .iter()
        .map(|e| (e.image_frame, e.start_frame, e.end_frame))
        .collect()
}

/// The same frames through a plan that renders frame `span_start` and holds
/// the rest of `span_start..end` as proven static.
fn planned(frames: &[Frame], span_start: u64) -> Vec<(u64, u64, u64)> {
    let total = frames.len() as u64;
    let runs = [
        FrameRun {
            start: 0,
            end: span_start + 1,
            kind: FrameRunKind::Render,
        },
        FrameRun {
            start: span_start + 1,
            end: total,
            kind: FrameRunKind::Reuse,
        },
    ];
    let mut source = MemoryFrames(frames.to_vec());
    let mut sink = EventSink::default();
    render_frames_to_sink_with_frame_runs(
        &mut source,
        &RenderOptions::default(),
        &mut sink,
        Some(&runs),
        |_| {},
    )
    .unwrap();
    sink.0
        .iter()
        .map(|e| (e.image_frame, e.start_frame, e.end_frame))
        .collect()
}

/// A "static" span whose first frame or two do not show what the rest does --
/// a fade starting fully transparent, a line the renderer starts a frame late,
/// a line it ends a frame late. Holding the span's first frame would drop or
/// ghost a line for the whole span; the plan must instead agree with
/// rendering every frame.
#[test]
fn a_static_span_whose_first_frames_differ_is_never_held_wrongly() {
    let empty = frame(8, 8, &[]);
    let a = frame(8, 8, &[(1, 1)]);
    let a_and_b = frame(8, 8, &[(1, 1), (5, 5)]);
    let cases: Vec<(&str, Vec<Frame>)> = vec![
        (
            "first frame empty (fade-in)",
            vec![
                empty.clone(),
                empty.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
            ],
        ),
        (
            "first two frames empty",
            vec![
                empty.clone(),
                empty.clone(),
                empty.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
            ],
        ),
        (
            "new line one frame late",
            vec![
                a.clone(),
                a.clone(),
                a_and_b.clone(),
                a_and_b.clone(),
                a_and_b.clone(),
                a_and_b.clone(),
            ],
        ),
        (
            "old line one frame late",
            vec![
                a_and_b.clone(),
                a_and_b.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
            ],
        ),
        (
            "truly static",
            vec![
                empty.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
                a.clone(),
            ],
        ),
    ];
    for (name, frames) in cases {
        assert_eq!(planned(&frames, 1), every_frame(&frames), "{name}");
    }
}
