use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use bdnify_core::{
    BdnDocument, BdnMetadata, ColorSpace, CoreError, Crop, DirectStreamingBdnWriter, Frame,
    FrameRate, FrameSource, PixelFormat, PngPostProcessPool, RenderOptions, RenderSink,
    render_frames, write_bdn,
};

#[derive(Debug)]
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

fn frame(opaque: bool) -> Frame {
    let (width, height) = (16, 8);
    let mut pixels = vec![0; (width * height * 4) as usize];
    if opaque {
        let offset = ((3 * width + 5) * 4) as usize;
        pixels[offset..offset + 4].copy_from_slice(&[0, 0, 255, 255]); // BGRA red
    }
    Frame::new(width, height, PixelFormat::Bgra, pixels).unwrap()
}

fn unique_dir(test_name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "bdnify-core-{test_name}-{}-{id}",
        std::process::id()
    ));
    fs::create_dir(&path).unwrap();
    path
}

fn document(source: &mut MemoryFrames, options: RenderOptions) -> BdnDocument {
    let result = render_frames(source, &options).unwrap();
    BdnDocument {
        metadata: BdnMetadata {
            frame_rate: FrameRate::new(24, 1, 24),
            ..BdnMetadata::default()
        },
        result,
        options,
    }
}

#[test]
fn color_space_annotation_is_written_only_when_present() {
    let directory = unique_dir("color-space");
    let xml_path = directory.join("subtitle.xml");
    let mut source = MemoryFrames(vec![frame(false), frame(true)]);
    let options = RenderOptions {
        frame_rate: FrameRate::new(24, 1, 24),
        overwrite: true,
        ..RenderOptions::default()
    };
    let mut document = document(&mut source, options);

    document.metadata.color_space = None;
    write_bdn(&xml_path, &document).unwrap();
    let xml = fs::read_to_string(&xml_path).unwrap();
    assert!(!xml.contains("colorSpace="), "{xml}");

    document.metadata.color_space = Some(ColorSpace::Bt2020);
    write_bdn(&xml_path, &document).unwrap();
    let xml = fs::read_to_string(&xml_path).unwrap();
    assert!(xml.contains("colorSpace=\"BT.2020\""), "{xml}");

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn writes_parseable_xml_and_indexed_png_with_offset() {
    let directory = unique_dir("xml-png");
    let xml_path = directory.join("subtitle.xml");
    let mut source = MemoryFrames(vec![frame(false), frame(true), frame(true)]);
    let options = RenderOptions {
        frame_rate: FrameRate::new(24, 1, 24),
        time_offset: 24,
        ..RenderOptions::default()
    };
    write_bdn(&xml_path, &document(&mut source, options)).unwrap();

    let xml = fs::read_to_string(&xml_path).unwrap();
    assert!(xml.contains("NumberofEvents=\"1\""));
    assert!(xml.contains("InTC=\"00:00:01:01\" OutTC=\"00:00:01:03\""));
    assert!(xml.contains(">00000001_0.png</Graphic>"));

    let decoder = png::Decoder::new(fs::File::open(directory.join("00000001_0.png")).unwrap());
    let reader = decoder.read_info().unwrap();
    let info = reader.info();
    assert_eq!((info.width, info.height), (8, 8));
    assert_eq!(info.color_type, png::ColorType::Indexed);
    assert!(
        info.palette
            .as_ref()
            .is_some_and(|palette| palette.contains(&255))
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn empty_xml_requires_explicit_opt_in() {
    let directory = unique_dir("empty");
    let xml_path = directory.join("subtitle.xml");
    let mut source = MemoryFrames(vec![frame(false)]);
    let empty_document = document(&mut source, RenderOptions::default());
    assert!(matches!(
        write_bdn(&xml_path, &empty_document),
        Err(CoreError::NoEvents)
    ));
    assert!(!xml_path.exists());

    let mut source = MemoryFrames(vec![frame(false)]);
    let document = document(
        &mut source,
        RenderOptions {
            allow_empty_xml: true,
            ..RenderOptions::default()
        },
    );
    write_bdn(&xml_path, &document).unwrap();
    assert!(
        fs::read_to_string(&xml_path)
            .unwrap()
            .contains("NumberofEvents=\"0\"")
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn protects_existing_output_unless_overwrite_is_explicit() {
    let directory = unique_dir("overwrite");
    let xml_path = directory.join("subtitle.xml");
    let mut source = MemoryFrames(vec![frame(true)]);
    let document = document(&mut source, RenderOptions::default());
    write_bdn(&xml_path, &document).unwrap();
    let original = fs::read(&xml_path).unwrap();

    assert!(matches!(
        write_bdn(&xml_path, &document),
        Err(CoreError::OutputExists(_))
    ));
    assert_eq!(fs::read(&xml_path).unwrap(), original);

    let mut overwriting = document.clone();
    overwriting.options.overwrite = true;
    write_bdn(&xml_path, &overwriting).unwrap();
    assert!(xml_path.exists());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn direct_writer_publishes_png_before_final_xml() {
    let directory = unique_dir("direct-stream");
    let xml_path = directory.join("subtitle.xml");
    let source_frame = frame(true);
    let mut writer = DirectStreamingBdnWriter::begin(
        &xml_path,
        BdnMetadata::default(),
        RenderOptions::default(),
    )
    .unwrap();

    writer
        .on_image(
            7,
            source_frame.view(),
            &[Crop::full(source_frame.width, source_frame.height)],
        )
        .unwrap();

    assert!(directory.join("00000007_0.png").exists());
    assert!(!xml_path.exists());
    writer.abort();
    assert!(directory.join(".subtitle.xml.partial").exists());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn post_process_pool_writes_identical_output_and_defers_xml() {
    let directory = unique_dir("post-process");
    let xml_path = directory.join("subtitle.xml");
    let source_frame = frame(true);
    let mut writer = DirectStreamingBdnWriter::begin(
        &xml_path,
        BdnMetadata::default(),
        RenderOptions {
            allow_empty_xml: true,
            ..RenderOptions::default()
        },
    )
    .unwrap();
    let pool = PngPostProcessPool::new(2, 4);
    writer.attach_post_process(pool.handle());

    writer
        .on_image(
            3,
            source_frame.view(),
            &[Crop::full(source_frame.width, source_frame.height)],
        )
        .unwrap();

    // The graphics may still be inside the pool, so the XML must not exist
    // yet: callers drain the pool before finishing the writer. The writer's
    // handle keeps the channel open; taking it back lets the pool join.
    assert!(!xml_path.exists());
    writer.post_process_first_error().unwrap();
    drop(writer.take_post_process());
    pool.finish().unwrap();
    let png_path = directory.join("00000003_0.png");
    assert!(png_path.exists());

    let summary = bdnify_core::StreamRenderSummary {
        width: source_frame.width,
        height: source_frame.height,
        total_frames: 4,
        processed_start: 0,
        processed_end: 4,
        image_count: 1,
        event_count: 0,
        skipped_source_frames: 0,
        reused_source_frames: 0,
        timing: Default::default(),
    };
    writer.finish(summary).unwrap();
    assert!(xml_path.exists());

    // The pooled PNG must be byte-identical to the inline path.
    let inline_dir = unique_dir("post-process-inline");
    let inline_path = inline_dir.join("subtitle.xml");
    let mut inline = DirectStreamingBdnWriter::begin(
        &inline_path,
        BdnMetadata::default(),
        RenderOptions::default(),
    )
    .unwrap();
    inline
        .on_image(
            3,
            source_frame.view(),
            &[Crop::full(source_frame.width, source_frame.height)],
        )
        .unwrap();
    inline.abort();
    assert_eq!(
        fs::read(&png_path).unwrap(),
        fs::read(inline_dir.join("00000003_0.png")).unwrap()
    );
    fs::remove_dir_all(inline_dir).unwrap();
    fs::remove_dir_all(directory).unwrap();
}
