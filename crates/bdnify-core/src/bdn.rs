use std::{
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

use crate::png_writer::{write_cropped_png, write_png};
use crate::{
    CoreError, Crop, Event, FrameRate, FrameView, RenderOptions, RenderResult, RenderSink, Result,
    StreamRenderSummary, Timecode,
};

/// Pixel raster each BDN `VideoFormat` name stands for.
///
/// BDN 0.93 names a fixed set of broadcast rasters, and the declared name is
/// the only size information the document carries: an authoring tool lays the
/// graphics onto exactly this canvas. A document whose PNGs were rendered
/// against some other size therefore places every subtitle wrong — a 640x360
/// render declared `1080p` ends up crammed into the top-left corner — so the
/// canvas and the name must always be resolved from one place.
pub const VIDEO_FORMAT_RASTERS: [(&str, u32, u32); 8] = [
    ("480i", 720, 480),
    ("480p", 720, 480),
    ("576i", 720, 576),
    ("576p", 720, 576),
    ("720p", 1_280, 720),
    ("1080i", 1_920, 1_080),
    ("1080p", 1_920, 1_080),
    ("2160p", 3_840, 2_160),
];

/// The raster `name` denotes, or `None` if it is not a BDN video format.
pub fn video_format_raster(name: &str) -> Option<(u32, u32)> {
    VIDEO_FORMAT_RASTERS
        .iter()
        .find(|(format, _, _)| format.eq_ignore_ascii_case(name))
        .map(|&(_, width, height)| (width, height))
}

/// The video format names that denote exactly `width` x `height`.
pub fn video_formats_for_raster(width: u32, height: u32) -> Vec<&'static str> {
    VIDEO_FORMAT_RASTERS
        .iter()
        .filter(|&&(_, w, h)| w == width && h == height)
        .map(|&(format, _, _)| format)
        .collect()
}

/// Colour space the document is explicitly authored for, written as
/// `colorSpace` on `<Format>` when one is present.
///
/// BDN 0.93 itself carries no colour-space field — Scenarist picks the
/// RGB→YCbCr matrix in its import dialog and infers the default from the
/// canvas height. But the attribute is safe to declare when the caller made
/// an explicit choice: the importer reads `<Format>` through a plain
/// `XmlDocument` and ignores attributes it does not know, Scenarist's own
/// Designer XML writes `colorSpace="BT.xxx"` with exactly this spelling, and
/// downstream encoders (SUPes `--bt auto`, pgs-writer `ColorMatrix::Auto`)
/// consume it as an authored declaration. Automatic mode intentionally omits
/// it so downstream auto-detection can inspect the graphics instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    /// BT.601, standard definition (480/576-line rasters).
    Bt601,
    /// BT.709, HD.
    Bt709,
    /// BT.2020, UHD.
    Bt2020,
}

impl ColorSpace {
    /// The spelling Scenarist writes in `colorSpace="..."`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bt601 => "BT.601",
            Self::Bt709 => "BT.709",
            Self::Bt2020 => "BT.2020",
        }
    }

    /// The colour space a canvas of `height` scan lines is expected to use
    /// when no content probe is available: SD up to 576 lines is BT.601, HD
    /// up to 1080 is BT.709, anything taller is BT.2020.
    pub fn for_height(height: u32) -> Self {
        match height {
            0..=576 => Self::Bt601,
            577..=1080 => Self::Bt709,
            _ => Self::Bt2020,
        }
    }

    /// Tolerant parse of `colorSpace` spellings: "BT.709", "bt-709", "709".
    pub fn parse(value: &str) -> Option<Self> {
        let normalized: String = value
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match normalized.as_str() {
            "bt601" | "601" => Some(Self::Bt601),
            "bt709" | "709" => Some(Self::Bt709),
            "bt2020" | "2020" => Some(Self::Bt2020),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BdnMetadata {
    pub track_name: String,
    pub language: String,
    pub video_format: String,
    pub frame_rate: FrameRate,
    /// Written as `<Format colorSpace="...">` when present; see [`ColorSpace`].
    /// `None` omits the non-standard annotation so downstream `auto` matrix
    /// selection can inspect the rendered graphics instead of trusting a
    /// height-only guess.
    pub color_space: Option<ColorSpace>,
    pub palette_png: bool,
}

impl Default for BdnMetadata {
    fn default() -> Self {
        Self {
            track_name: "Undefined".to_owned(),
            language: "und".to_owned(),
            video_format: "1080p".to_owned(),
            frame_rate: FrameRate::new(24_000, 1_001, 24),
            color_space: Some(ColorSpace::Bt709),
            palette_png: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BdnDocument {
    pub metadata: BdnMetadata,
    pub result: RenderResult,
    pub options: RenderOptions,
}

/// A BDN event whose PNG graphics have already been rendered into a staging
/// directory. This is used by frontends that coordinate several isolated
/// renderer processes and then publish one atomic BDN result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBdnEvent {
    pub forced: bool,
    pub in_tc: String,
    pub out_tc: String,
    pub graphics: Vec<PreparedBdnGraphic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBdnGraphic {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    /// File name only, relative to the BDN XML file.
    pub filename: String,
}

/// Metadata for an already-rendered set of BDN events. The named PNG files
/// must exist in the stage directory supplied to [`finish_prepared_bdn`].
#[derive(Debug, Clone)]
pub struct PreparedBdnDocument {
    pub metadata: BdnMetadata,
    pub content_out_tc: Timecode,
    pub allow_empty_xml: bool,
    pub overwrite: bool,
    pub events: Vec<PreparedBdnEvent>,
}

/// Allocate an output-directory staging folder. Callers can copy already
/// rendered images into it before atomically publishing with
/// [`finish_prepared_bdn`].
pub fn begin_bdn_stage(xml_path: &Path) -> Result<PathBuf> {
    let output_dir = xml_path.parent().ok_or(CoreError::OutputHasNoParent)?;
    fs::create_dir_all(output_dir)?;
    new_stage_dir(output_dir, xml_path)
}

/// Write an XML manifest for PNGs already present in `stage_dir` and atomically
/// move precisely the referenced files into the BDN output directory.
pub fn finish_prepared_bdn(
    stage_dir: &Path,
    xml_path: &Path,
    document: &PreparedBdnDocument,
) -> Result<()> {
    let result = finish_prepared_bdn_inner(stage_dir, xml_path, document);
    if result.is_err() {
        let _ = fs::remove_dir_all(stage_dir);
    }
    result
}

fn finish_prepared_bdn_inner(
    stage_dir: &Path,
    xml_path: &Path,
    document: &PreparedBdnDocument,
) -> Result<()> {
    if document.events.is_empty() && !document.allow_empty_xml {
        return Err(CoreError::NoEvents);
    }

    let mut names = Vec::new();
    for event in &document.events {
        for graphic in &event.graphics {
            let filename = Path::new(&graphic.filename);
            if filename.file_name() != Some(filename.as_os_str()) {
                return Err(CoreError::FrameSource(format!(
                    "prepared BDN graphic is not a file name: {}",
                    graphic.filename
                )));
            }
            if !stage_dir.join(filename).is_file() {
                return Err(CoreError::FrameSource(format!(
                    "prepared BDN graphic is missing from staging: {}",
                    graphic.filename
                )));
            }
            if !names.contains(&graphic.filename) {
                names.push(graphic.filename.clone());
            }
        }
    }

    let xml_name = xml_file_name(xml_path)?.to_owned();
    let mut file = BufWriter::new(fs::File::create(stage_dir.join(&xml_name))?);
    write_prepared_xml(&mut file, document)?;
    file.flush()?;
    names.push(xml_name);
    commit_staged_names(stage_dir, xml_path, &names, document.overwrite)
}

/// Disk-backed BDN writer used by the streaming render path. PNG files are
/// written to a same-volume staging directory as soon as a distinct subtitle
/// bitmap is observed; only the currently active source frame stays in memory.
#[derive(Debug)]
pub struct StreamingBdnWriter {
    stage_dir: PathBuf,
    xml_path: PathBuf,
    metadata: BdnMetadata,
    options: RenderOptions,
    event_fragment: Option<BufWriter<fs::File>>,
    event_fragment_path: PathBuf,
    names: Vec<String>,
    first_event: Option<u64>,
    last_event: Option<u64>,
    event_count: usize,
}

/// Direct-to-output streaming writer. PNG files become visible in the final
/// output directory as soon as they are observed. Closed event fragments are
/// appended to `<name>.xml.partial`; the complete XML manifest is published
/// only after a successful render.
#[derive(Debug)]
pub struct DirectStreamingBdnWriter {
    png_writer: DirectPngWriter,
    xml_path: PathBuf,
    partial_path: PathBuf,
    metadata: BdnMetadata,
    options: RenderOptions,
    event_fragment: Option<BufWriter<fs::File>>,
    first_event: Option<u64>,
    last_event: Option<u64>,
    event_count: usize,
    /// Optional bounded post-process pool. When attached, quantization and PNG
    /// encoding run on the pool's threads while this writer keeps receiving
    /// frames; `finish` waits for the pool to drain first.
    post: Option<PngPostProcessSender>,
}

/// Writes subtitle PNG graphics directly to their final directory. This is
/// intentionally separate from XML emission so isolated renderer processes
/// can publish unique source-frame graphics without sharing an XML writer.
#[derive(Debug, Clone)]
pub struct DirectPngWriter {
    output_dir: PathBuf,
    palette_png: bool,
    overwrite: bool,
    /// Write each graphic straight under its final name rather than to a
    /// pending file that is then renamed into place. See [`Self::staging`].
    in_place: bool,
}

impl DirectPngWriter {
    pub fn new(output_dir: &Path, palette_png: bool, overwrite: bool) -> Result<Self> {
        fs::create_dir_all(output_dir)?;
        Ok(Self {
            output_dir: output_dir.to_path_buf(),
            palette_png,
            overwrite,
            in_place: false,
        })
    }

    /// A writer for a private staging directory that nothing reads until the
    /// render that owns it has finished.
    ///
    /// The pending-file-and-rename dance exists so a user-visible directory
    /// never shows a half-written PNG. Staging has no such reader: the merge
    /// validates every staged graphic only after its task reported success,
    /// and a task that fails takes the whole render down with its staging. So
    /// here each graphic is written in place, which saves an existence check
    /// and a rename per graphic -- file-system calls that, on a render
    /// service's single post-process thread, were what the render loop ended
    /// up waiting on.
    pub fn staging(stage_dir: &Path, palette_png: bool) -> Result<Self> {
        Ok(Self {
            in_place: true,
            ..Self::new(stage_dir, palette_png, true)?
        })
    }

    pub fn write_images(
        &self,
        frame_number: u64,
        image: FrameView<'_>,
        crops: &[Crop],
    ) -> Result<()> {
        for (graphic, crop) in crops.iter().enumerate() {
            self.write_cropped_graphic(
                frame_number,
                graphic,
                crop.extract_rgba(image),
                crop.width,
                crop.height,
            )?;
        }
        Ok(())
    }

    /// Write one already-cropped graphic. The render worker extracts and owns
    /// the tight subtitle region, so a post-processing thread can quantize and
    /// encode it without borrowing or cloning the full source frame: the owned
    /// buffer is moved straight into the quantizer/encoder.
    pub fn write_cropped_graphic(
        &self,
        frame_number: u64,
        graphic: usize,
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let name = graphic_name(frame_number, graphic);
        let target = self.output_dir.join(&name);
        if self.in_place {
            return write_cropped_png(&target, pixels, width, height, self.palette_png);
        }
        if target.exists() && !self.overwrite {
            return Err(CoreError::OutputExists(target.display().to_string()));
        }
        let pending = self
            .output_dir
            .join(format!(".{name}.pending-{}", std::process::id()));
        write_cropped_png(&pending, pixels, width, height, self.palette_png)?;
        if target.exists() {
            fs::remove_file(&target)?;
        }
        fs::rename(pending, target)?;
        Ok(())
    }
}

/// One quantize-and-encode request moved off a render worker and into the
/// bounded post-process queue. The worker extracts the tight crop (a cheap
/// copy) and transfers ownership of that small owned buffer, so the full source
/// frame is never retained while palette search and PNG flate run elsewhere.
struct PngJob {
    writer: DirectPngWriter,
    frame_number: u64,
    graphic: usize,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
}

/// Bounded post-processing queue that keeps quantization and PNG encoding off
/// the render workers. A fixed number of threads drain a bounded channel, so a
/// burst of high-colour animated crops applies backpressure rather than growing
/// memory without limit, and one slow crop can never hold up frame acquisition
/// on the worker that produced it.
#[derive(Debug)]
pub struct PngPostProcessPool {
    sender: Option<SyncSender<PngJob>>,
    threads: Vec<thread::JoinHandle<()>>,
    error: Arc<Mutex<Option<CoreError>>>,
}

/// Cheap cloneable submission handle for [`PngPostProcessPool`]. The render
/// worker keeps one per task stage directory while the pool itself lives for
/// the whole resident service lifetime. A handle may also close the pool once
/// every handle has been dropped or `finish` has been called.
#[derive(Clone, Debug)]
pub struct PngPostProcessSender {
    sender: SyncSender<PngJob>,
    error: Arc<Mutex<Option<CoreError>>>,
}

impl PngPostProcessPool {
    pub fn new(jobs: usize, bound: usize) -> Self {
        let (sender, receiver) = sync_channel(bound.max(1));
        let error = Arc::new(Mutex::new(None));
        let receiver = Arc::new(Mutex::new(receiver));
        let threads = (0..jobs.max(1))
            .map(|_| {
                let receiver = Arc::clone(&receiver);
                let error = Arc::clone(&error);
                thread::Builder::new()
                    .name("png-post-process".to_owned())
                    .spawn(move || drain_png_jobs(receiver, error))
                    .expect("failed to spawn PNG post-process thread")
            })
            .collect();
        Self {
            sender: Some(sender),
            threads,
            error,
        }
    }

    pub fn handle(&self) -> PngPostProcessSender {
        PngPostProcessSender {
            sender: self
                .sender
                .clone()
                .expect("post-process pool is open until finish"),
            error: Arc::clone(&self.error),
        }
    }

    /// Stop accepting work, drain the queue and surface the first worker error.
    /// Faulting consumers keep draining (discarding) rather than stopping, so a
    /// disk error can never leave the render worker blocked on a full channel.
    pub fn finish(mut self) -> Result<()> {
        drop(self.sender.take());
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        match self.error.lock() {
            Ok(mut slot) => slot.take().map_or(Ok(()), Err),
            Err(_) => Err(CoreError::FrameSource(
                "PNG post-process error state was poisoned".to_owned(),
            )),
        }
    }
}

fn drain_png_jobs(receiver: Arc<Mutex<Receiver<PngJob>>>, error: Arc<Mutex<Option<CoreError>>>) {
    loop {
        let job = match receiver.lock() {
            Ok(receiver) => match receiver.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
            Err(_) => return,
        };
        if error.lock().is_ok_and(|slot| slot.is_some()) {
            continue;
        }
        if let Err(cause) = job.writer.write_cropped_graphic(
            job.frame_number,
            job.graphic,
            job.pixels,
            job.width,
            job.height,
        ) {
            if let Ok(mut slot) = error.lock() {
                slot.get_or_insert(cause);
            }
        }
    }
}

impl PngPostProcessSender {
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &self,
        writer: DirectPngWriter,
        frame_number: u64,
        graphic: usize,
        pixels: Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<()> {
        self.sender
            .send(PngJob {
                writer,
                frame_number,
                graphic,
                pixels,
                width,
                height,
            })
            .map_err(|_| {
                CoreError::FrameSource(
                    "PNG post-process queue closed before it was drained".to_owned(),
                )
            })
    }

    /// Take the first failure recorded by the pool's drain threads without
    /// draining the queue. Callers that also own the pool should prefer
    /// `PngPostProcessPool::finish`, which waits for all submitted work.
    pub fn first_error(&self) -> Result<()> {
        match self.error.lock() {
            // Taking (not cloning) the first failure keeps `CoreError` free
            // of a `Clone` bound; later observers see `Ok` after the failure
            // was already surfaced once, and the pool's own `finish` reports
            // any failure it captured before this call.
            Ok(mut slot) => slot.take().map_or(Ok(()), Err),
            Err(_) => Err(CoreError::FrameSource(
                "PNG post-process error state was poisoned".to_owned(),
            )),
        }
    }
}

impl DirectStreamingBdnWriter {
    pub fn begin(xml_path: &Path, metadata: BdnMetadata, options: RenderOptions) -> Result<Self> {
        let output_dir = xml_path.parent().ok_or(CoreError::OutputHasNoParent)?;
        let png_writer = DirectPngWriter::new(output_dir, metadata.palette_png, options.overwrite)?;
        if xml_path.exists() && !options.overwrite {
            return Err(CoreError::OutputExists(xml_path.display().to_string()));
        }
        let xml_name = xml_file_name(xml_path)?;
        let partial_path = output_dir.join(format!(".{xml_name}.partial"));
        if partial_path.exists() && !options.overwrite {
            return Err(CoreError::OutputExists(partial_path.display().to_string()));
        }
        let event_fragment = BufWriter::new(fs::File::create(&partial_path)?);
        Ok(Self {
            png_writer,
            xml_path: xml_path.to_path_buf(),
            partial_path,
            metadata,
            options,
            event_fragment: Some(event_fragment),
            first_event: None,
            last_event: None,
            event_count: 0,
            post: None,
        })
    }

    pub fn event_count(&self) -> usize {
        self.event_count
    }

    /// Let the direct writer hand its quantize/encode work to a bounded
    /// post-process pool instead of doing it inline in `on_image`. The pool
    /// itself stays with the caller: after rendering, the caller takes this
    /// handle back and drains the pool, and only then calls `finish`, so the
    /// XML is published after every graphic is safely on disk.
    pub fn attach_post_process(&mut self, post: PngPostProcessSender) {
        self.post = Some(post);
    }

    /// Take the pool handle back. The handle's `SyncSender` clone keeps the
    /// pool's channel open, so the pool owner must call this (and drop the
    /// returned handle) before `PngPostProcessPool::finish` can drain.
    pub fn take_post_process(&mut self) -> Option<PngPostProcessSender> {
        self.post.take()
    }

    /// Surface the first failure already recorded by an attached pool. The
    /// pool owner performs the real drain; this only lets the writer fail
    /// early while rendering is still in progress.
    pub fn post_process_first_error(&self) -> Result<()> {
        self.post
            .as_ref()
            .map_or(Ok(()), PngPostProcessSender::first_error)
    }

    /// Leaves the partial fragment in place if final publication fails, so an
    /// interrupted render never masquerades as a complete BDN XML file.
    pub fn finish(mut self, summary: StreamRenderSummary) -> Result<()> {
        let mut fragment = self
            .event_fragment
            .take()
            .expect("direct writer is finished once");
        fragment.flush()?;
        drop(fragment);
        if self.event_count == 0 && !self.options.allow_empty_xml {
            return Err(CoreError::NoEvents);
        }

        let xml_name = xml_file_name(&self.xml_path)?;
        let pending_path = self
            .png_writer
            .output_dir
            .join(format!(".{xml_name}.pending"));
        let mut file = BufWriter::new(fs::File::create(&pending_path)?);
        let first = self.first_event.unwrap_or(summary.processed_start);
        let last = self.last_event.unwrap_or(summary.processed_start);
        write_xml_header(
            &mut file,
            &self.metadata,
            &self.options,
            first,
            last,
            summary.total_frames,
            self.event_count,
        )?;
        let fragment = fs::read(&self.partial_path)?;
        file.write_all(&fragment)?;
        writeln!(file, "</Events>\n</BDN>")?;
        file.flush()?;
        drop(file);
        if self.xml_path.exists() {
            fs::remove_file(&self.xml_path)?;
        }
        fs::rename(&pending_path, &self.xml_path)?;
        fs::remove_file(&self.partial_path)?;
        Ok(())
    }

    pub fn abort(mut self) {
        if let Some(mut fragment) = self.event_fragment.take() {
            let _ = fragment.flush();
        }
    }
}

impl StreamingBdnWriter {
    pub fn begin(xml_path: &Path, metadata: BdnMetadata, options: RenderOptions) -> Result<Self> {
        let output_dir = xml_path.parent().ok_or(CoreError::OutputHasNoParent)?;
        fs::create_dir_all(output_dir)?;
        let stage_dir = new_stage_dir(output_dir, xml_path)?;
        let event_fragment_path = stage_dir.join(".events.fragment.xml");
        let event_fragment = match fs::File::create(&event_fragment_path) {
            Ok(file) => BufWriter::new(file),
            Err(error) => {
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(error.into());
            }
        };
        Ok(Self {
            stage_dir,
            xml_path: xml_path.to_path_buf(),
            metadata,
            options,
            event_fragment: Some(event_fragment),
            event_fragment_path,
            names: Vec::new(),
            first_event: None,
            last_event: None,
            event_count: 0,
        })
    }

    pub fn event_count(&self) -> usize {
        self.event_count
    }

    pub fn finish(mut self, summary: StreamRenderSummary) -> Result<()> {
        let result = self.finish_inner(summary);
        if result.is_err() {
            let _ = fs::remove_dir_all(&self.stage_dir);
        }
        result
    }

    pub fn abort(self) {
        let _ = fs::remove_dir_all(&self.stage_dir);
    }

    fn finish_inner(&mut self, summary: StreamRenderSummary) -> Result<()> {
        let mut fragment = self
            .event_fragment
            .take()
            .expect("streaming writer is finished once");
        fragment.flush()?;
        drop(fragment);
        if self.event_count == 0 && !self.options.allow_empty_xml {
            return Err(CoreError::NoEvents);
        }

        let xml_name = xml_file_name(&self.xml_path)?.to_owned();
        let mut file = BufWriter::new(fs::File::create(self.stage_dir.join(&xml_name))?);
        let first = self.first_event.unwrap_or(summary.processed_start);
        let last = self.last_event.unwrap_or(summary.processed_start);
        write_xml_header(
            &mut file,
            &self.metadata,
            &self.options,
            first,
            last,
            summary.total_frames,
            self.event_count,
        )?;
        let fragment = fs::read(&self.event_fragment_path)?;
        file.write_all(&fragment)?;
        writeln!(file, "</Events>\n</BDN>")?;
        file.flush()?;
        self.names.push(xml_name);
        commit_staged_names(
            &self.stage_dir,
            &self.xml_path,
            &self.names,
            self.options.overwrite,
        )
    }
}

impl RenderSink for StreamingBdnWriter {
    fn on_image(&mut self, frame_number: u64, image: FrameView<'_>, crops: &[Crop]) -> Result<()> {
        for (graphic, crop) in crops.iter().enumerate() {
            let name = graphic_name(frame_number, graphic);
            write_cropped_png(
                &self.stage_dir.join(&name),
                crop.extract_rgba(image),
                crop.width,
                crop.height,
                self.metadata.palette_png,
            )?;
            self.names.push(name);
        }
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> Result<()> {
        let rate = self.metadata.frame_rate;
        let options = &self.options;
        let fragment = self
            .event_fragment
            .as_mut()
            .expect("streaming writer is open until finish");
        write_event_xml(fragment, &event, rate, options)?;
        self.first_event = Some(
            self.first_event
                .map_or(event.start_frame, |first| first.min(event.start_frame)),
        );
        self.last_event = Some(
            self.last_event
                .map_or(event.end_frame, |last| last.max(event.end_frame)),
        );
        self.event_count += 1;
        Ok(())
    }
}

impl RenderSink for DirectStreamingBdnWriter {
    fn on_image(&mut self, frame_number: u64, image: FrameView<'_>, crops: &[Crop]) -> Result<()> {
        match self.post.as_ref() {
            // Pool attached: only the tight crop copy happens here; palette
            // search and PNG flate run on the pool's threads. The bounded
            // channel applies backpressure when encoding falls behind.
            Some(post) => {
                for (graphic, crop) in crops.iter().enumerate() {
                    post.submit(
                        self.png_writer.clone(),
                        frame_number,
                        graphic,
                        crop.extract_rgba(image),
                        crop.width,
                        crop.height,
                    )?;
                }
                Ok(())
            }
            None => self.png_writer.write_images(frame_number, image, crops),
        }
    }

    fn on_event(&mut self, event: Event) -> Result<()> {
        let fragment = self
            .event_fragment
            .as_mut()
            .expect("direct writer is open until finish");
        write_event_xml(fragment, &event, self.metadata.frame_rate, &self.options)?;
        fragment.flush()?;
        self.first_event = Some(
            self.first_event
                .map_or(event.start_frame, |first| first.min(event.start_frame)),
        );
        self.last_event = Some(
            self.last_event
                .map_or(event.end_frame, |last| last.max(event.end_frame)),
        );
        self.event_count += 1;
        Ok(())
    }
}

pub fn write_bdn(xml_path: &Path, document: &BdnDocument) -> Result<()> {
    if document.result.events.is_empty() && !document.options.allow_empty_xml {
        return Err(CoreError::NoEvents);
    }
    let output_dir = xml_path.parent().ok_or(CoreError::OutputHasNoParent)?;
    fs::create_dir_all(output_dir)?;
    let stage_dir = new_stage_dir(output_dir, xml_path)?;
    let write_result = write_staged(&stage_dir, xml_path, document);
    if let Err(error) = write_result {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(error);
    }
    commit_staged(&stage_dir, xml_path, document)?;
    Ok(())
}

fn write_staged(stage_dir: &Path, xml_path: &Path, document: &BdnDocument) -> Result<()> {
    for image in &document.result.images {
        for (graphic, crop) in image.crops.iter().enumerate() {
            let name = graphic_name(image.frame_number, graphic);
            write_png(
                &stage_dir.join(name),
                &image.pixels,
                document.result.width,
                *crop,
                document.metadata.palette_png,
            )?;
        }
    }

    let first = document
        .result
        .events
        .first()
        .map(|event| event.start_frame)
        .unwrap_or(document.result.processed_start);
    let last = document
        .result
        .events
        .last()
        .map(|event| event.end_frame)
        .unwrap_or(document.result.processed_start);
    let rate = document.metadata.frame_rate;
    let mut file = fs::File::create(stage_dir.join(xml_file_name(xml_path)?))?;
    writeln!(file, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        file,
        "<BDN Version=\"0.93\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:noNamespaceSchemaLocation=\"BD-03-006-0093b BDN File Format.xsd\">"
    )?;
    writeln!(file, "<Description>")?;
    writeln!(
        file,
        "<Name Title=\"{}\" Content=\"\"/>",
        xml_escape(&document.metadata.track_name)
    )?;
    writeln!(
        file,
        "<Language Code=\"{}\"/>",
        xml_escape(&document.metadata.language)
    )?;
    write_format_element(
        &mut file,
        &document.metadata.video_format,
        rate.bdn_label(),
        document.metadata.color_space,
    )?;
    writeln!(
        file,
        "<Events LastEventOutTC=\"{}\" FirstEventInTC=\"{}\" ContentInTC=\"00:00:00:00\" ContentOutTC=\"{}\" NumberofEvents=\"{}\" Type=\"Graphic\"/>",
        timecode_with_offset(last, rate, document.options.time_offset)?,
        timecode_with_offset(first, rate, document.options.time_offset)?,
        timecode_with_offset(
            document.result.total_frames,
            rate,
            document.options.time_offset
        )?,
        document.result.events.len()
    )?;
    writeln!(file, "</Description>\n<Events>")?;
    for event in &document.result.events {
        writeln!(
            file,
            "<Event Forced=\"{}\" InTC=\"{}\" OutTC=\"{}\">",
            if event.forced { "True" } else { "False" },
            timecode_with_offset(event.start_frame, rate, document.options.time_offset)?,
            timecode_with_offset(event.end_frame, rate, document.options.time_offset)?
        )?;
        for (graphic, crop) in event.crops.iter().enumerate() {
            let (x, y) =
                shifted_origin(crop, document.options.x_offset, document.options.y_offset)?;
            writeln!(
                file,
                "<Graphic Width=\"{}\" Height=\"{}\" X=\"{x}\" Y=\"{y}\">{:08}_{graphic}.png</Graphic>",
                crop.width, crop.height, event.image_frame
            )?;
        }
        writeln!(file, "</Event>")?;
    }
    writeln!(file, "</Events>\n</BDN>")?;
    Ok(())
}

fn write_format_element<W: Write>(
    file: &mut W,
    video_format: &str,
    frame_rate: &str,
    color_space: Option<ColorSpace>,
) -> Result<()> {
    let video_format = xml_escape(video_format);
    if let Some(color_space) = color_space {
        writeln!(
            file,
            "<Format VideoFormat=\"{}\" FrameRate=\"{}\" DropFrame=\"False\" colorSpace=\"{}\"/>",
            video_format,
            frame_rate,
            color_space.label()
        )?;
    } else {
        writeln!(
            file,
            "<Format VideoFormat=\"{}\" FrameRate=\"{}\" DropFrame=\"False\"/>",
            video_format, frame_rate
        )?;
    }
    Ok(())
}

fn write_xml_header<W: Write>(
    file: &mut W,
    metadata: &BdnMetadata,
    options: &RenderOptions,
    first: u64,
    last: u64,
    total_frames: u64,
    event_count: usize,
) -> Result<()> {
    let rate = metadata.frame_rate;
    writeln!(file, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        file,
        "<BDN Version=\"0.93\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:noNamespaceSchemaLocation=\"BD-03-006-0093b BDN File Format.xsd\">"
    )?;
    writeln!(file, "<Description>")?;
    writeln!(
        file,
        "<Name Title=\"{}\" Content=\"\"/>",
        xml_escape(&metadata.track_name)
    )?;
    writeln!(
        file,
        "<Language Code=\"{}\"/>",
        xml_escape(&metadata.language)
    )?;
    write_format_element(
        file,
        &metadata.video_format,
        rate.bdn_label(),
        metadata.color_space,
    )?;
    writeln!(
        file,
        "<Events LastEventOutTC=\"{}\" FirstEventInTC=\"{}\" ContentInTC=\"00:00:00:00\" ContentOutTC=\"{}\" NumberofEvents=\"{}\" Type=\"Graphic\"/>",
        timecode_with_offset(last, rate, options.time_offset)?,
        timecode_with_offset(first, rate, options.time_offset)?,
        timecode_with_offset(total_frames, rate, options.time_offset)?,
        event_count
    )?;
    writeln!(file, "</Description>\n<Events>")?;
    Ok(())
}

fn write_prepared_xml<W: Write>(file: &mut W, document: &PreparedBdnDocument) -> Result<()> {
    let first = document
        .events
        .first()
        .map(|event| event.in_tc.as_str())
        .unwrap_or("00:00:00:00");
    let last = document
        .events
        .last()
        .map(|event| event.out_tc.as_str())
        .unwrap_or("00:00:00:00");
    writeln!(file, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        file,
        "<BDN Version=\"0.93\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:noNamespaceSchemaLocation=\"BD-03-006-0093b BDN File Format.xsd\">"
    )?;
    writeln!(file, "<Description>")?;
    writeln!(
        file,
        "<Name Title=\"{}\" Content=\"\"/>",
        xml_escape(&document.metadata.track_name)
    )?;
    writeln!(
        file,
        "<Language Code=\"{}\"/>",
        xml_escape(&document.metadata.language)
    )?;
    write_format_element(
        file,
        &document.metadata.video_format,
        document.metadata.frame_rate.bdn_label(),
        document.metadata.color_space,
    )?;
    writeln!(
        file,
        "<Events LastEventOutTC=\"{}\" FirstEventInTC=\"{}\" ContentInTC=\"00:00:00:00\" ContentOutTC=\"{}\" NumberofEvents=\"{}\" Type=\"Graphic\"/>",
        last,
        first,
        document.content_out_tc,
        document.events.len()
    )?;
    writeln!(file, "</Description>\n<Events>")?;
    for event in &document.events {
        writeln!(
            file,
            "<Event Forced=\"{}\" InTC=\"{}\" OutTC=\"{}\">",
            if event.forced { "True" } else { "False" },
            event.in_tc,
            event.out_tc
        )?;
        for graphic in &event.graphics {
            writeln!(
                file,
                "<Graphic Width=\"{}\" Height=\"{}\" X=\"{}\" Y=\"{}\">{}</Graphic>",
                graphic.width,
                graphic.height,
                graphic.x,
                graphic.y,
                xml_escape(&graphic.filename)
            )?;
        }
        writeln!(file, "</Event>")?;
    }
    writeln!(file, "</Events>\n</BDN>")?;
    Ok(())
}

fn write_event_xml<W: Write>(
    file: &mut W,
    event: &Event,
    rate: FrameRate,
    options: &RenderOptions,
) -> Result<()> {
    writeln!(
        file,
        "<Event Forced=\"{}\" InTC=\"{}\" OutTC=\"{}\">",
        if event.forced { "True" } else { "False" },
        timecode_with_offset(event.start_frame, rate, options.time_offset)?,
        timecode_with_offset(event.end_frame, rate, options.time_offset)?
    )?;
    for (graphic, crop) in event.crops.iter().enumerate() {
        let (x, y) = shifted_origin(crop, options.x_offset, options.y_offset)?;
        writeln!(
            file,
            "<Graphic Width=\"{}\" Height=\"{}\" X=\"{x}\" Y=\"{y}\">{:08}_{graphic}.png</Graphic>",
            crop.width, crop.height, event.image_frame
        )?;
    }
    writeln!(file, "</Event>")?;
    Ok(())
}

fn commit_staged(stage_dir: &Path, xml_path: &Path, document: &BdnDocument) -> Result<()> {
    let xml_name = xml_file_name(xml_path)?;
    let mut names = document
        .result
        .images
        .iter()
        .flat_map(|image| {
            image
                .crops
                .iter()
                .enumerate()
                .map(move |(graphic, _)| graphic_name(image.frame_number, graphic))
        })
        .collect::<Vec<_>>();
    names.push(xml_name.to_owned());

    commit_staged_names(stage_dir, xml_path, &names, document.options.overwrite)
}

fn commit_staged_names(
    stage_dir: &Path,
    xml_path: &Path,
    names: &[String],
    overwrite: bool,
) -> Result<()> {
    let output_dir = xml_path.parent().ok_or(CoreError::OutputHasNoParent)?;

    let existing = names
        .iter()
        .filter(|name| output_dir.join(name).exists())
        .cloned()
        .collect::<Vec<_>>();
    if !overwrite && !existing.is_empty() {
        let _ = fs::remove_dir_all(stage_dir);
        return Err(CoreError::OutputExists(
            output_dir.join(&existing[0]).display().to_string(),
        ));
    }

    let backup_dir = stage_dir.join("previous-output");
    if !existing.is_empty() {
        fs::create_dir(&backup_dir)?;
    }
    let mut backed_up = Vec::new();
    for name in &existing {
        let target = output_dir.join(name);
        let backup = backup_dir.join(name);
        if let Err(error) = fs::rename(&target, &backup) {
            restore_backups(output_dir, &backup_dir, &backed_up);
            let _ = fs::remove_dir_all(stage_dir);
            return Err(error.into());
        }
        backed_up.push(name.clone());
    }

    let mut committed = Vec::new();
    for name in names {
        let staged = stage_dir.join(name);
        let target = output_dir.join(name);
        if let Err(error) = fs::rename(&staged, &target) {
            for written in &committed {
                let _ = fs::remove_file(output_dir.join(written));
            }
            restore_backups(output_dir, &backup_dir, &backed_up);
            let _ = fs::remove_dir_all(stage_dir);
            return Err(error.into());
        }
        committed.push(name.clone());
    }
    fs::remove_dir_all(stage_dir)?;
    Ok(())
}

fn restore_backups(output_dir: &Path, backup_dir: &Path, names: &[String]) {
    for name in names.iter().rev() {
        let _ = fs::rename(backup_dir.join(name), output_dir.join(name));
    }
}

fn xml_file_name(xml_path: &Path) -> Result<&str> {
    xml_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(CoreError::OutputHasNoParent)
}

fn graphic_name(frame_number: u64, graphic: usize) -> String {
    format!("{frame_number:08}_{graphic}.png")
}

fn new_stage_dir(output_dir: &Path, xml_path: &Path) -> Result<PathBuf> {
    static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);
    let file_name = xml_file_name(xml_path)?;
    for _ in 0..100 {
        let suffix = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let candidate = output_dir.join(format!(
            ".{file_name}.bdnify-stage-{}-{suffix}",
            std::process::id()
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(CoreError::FrameSource(
        "could not allocate a unique output staging directory".to_owned(),
    ))
}

/// 把裁剪框按 `-x/-y` 平移，并拒绝移出画布左上角的结果。
///
/// BDN 的 `Graphic` 坐标是画布上的无符号位置，负值不是"偏左一点"，而是一份
/// 没有软件能读的文档：我们自己的审计会判它不合规，PGS 编码器解析时直接报
/// `invalid digit found in string`。以前这里把 `i64` 原样写出去，于是一个负偏移
/// 就能悄悄产出一份坏文件。
///
/// 这里选择报错而不是钳到 0：钳位会把字幕挪到作者没有指定的位置，而这个项目
/// 从头到尾的立场都是宁可停下也不悄悄改动内容。
fn shifted_origin(crop: &Crop, x_offset: i32, y_offset: i32) -> Result<(u32, u32)> {
    let x = i64::from(crop.x) + i64::from(x_offset);
    let y = i64::from(crop.y) + i64::from(y_offset);
    match (u32::try_from(x), u32::try_from(y)) {
        (Ok(x), Ok(y)) => Ok((x, y)),
        _ => Err(CoreError::FrameSource(format!(
            "offset moves a graphic off the canvas to {x},{y}; BDN positions cannot be negative"
        ))),
    }
}

fn timecode_with_offset(frame: u64, rate: FrameRate, offset: i64) -> Result<Timecode> {
    let adjusted = i128::from(frame) + i128::from(offset);
    let frame =
        u64::try_from(adjusted).map_err(|_| CoreError::NegativeTimecode { frame: adjusted })?;
    Ok(Timecode::from_frame(frame, rate))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod video_format_tests {
    use super::*;

    /// Every format the audit and the renderer accept must resolve, and must
    /// resolve to the same raster in both directions. A name that resolves one
    /// way but not the other would let a document declare a canvas nothing
    /// renders against.
    #[test]
    fn every_format_round_trips_through_its_raster() {
        for &(name, width, height) in VIDEO_FORMAT_RASTERS.iter() {
            assert_eq!(video_format_raster(name), Some((width, height)));
            assert!(
                video_formats_for_raster(width, height).contains(&name),
                "{name} missing from the reverse lookup for {width}x{height}"
            );
        }
    }

    #[test]
    fn format_names_are_matched_case_insensitively() {
        assert_eq!(video_format_raster("1080P"), Some((1_920, 1_080)));
        assert_eq!(video_format_raster("2160p"), Some((3_840, 2_160)));
    }

    /// The ASS authoring resolution is not a video format. Treating a PlayRes
    /// of 640x360 as a canvas is exactly the mismatch this table exists to
    /// prevent, so it must have no name at all.
    #[test]
    fn a_non_broadcast_raster_has_no_format_name() {
        assert!(video_formats_for_raster(640, 360).is_empty());
        assert_eq!(video_format_raster("360p"), None);
    }

    /// Interlaced and progressive names share a raster; both must be offered
    /// so the suggestion in the mismatch error is never empty for a valid size.
    #[test]
    fn shared_rasters_list_both_names() {
        assert_eq!(
            video_formats_for_raster(1_920, 1_080),
            vec!["1080i", "1080p"]
        );
    }
}

#[cfg(test)]
mod offset_tests {
    use super::*;

    fn crop(x: u32, y: u32) -> Crop {
        Crop {
            x,
            y,
            width: 10,
            height: 10,
        }
    }

    #[test]
    fn positive_and_zero_offsets_shift_normally() {
        assert_eq!(shifted_origin(&crop(100, 50), 0, 0).unwrap(), (100, 50));
        assert_eq!(shifted_origin(&crop(100, 50), 20, -10).unwrap(), (120, 40));
        // 正好落到原点是合法的
        assert_eq!(shifted_origin(&crop(5, 5), -5, -5).unwrap(), (0, 0));
    }

    /// 负坐标写进 BDN 就是一份没人能读的文档：审计判它不合规，PGS 编码器解析
    /// 时直接失败。必须在写出之前就停下。
    #[test]
    fn an_offset_that_would_go_negative_is_refused() {
        for (dx, dy) in [(-6, 0), (0, -6), (-100, -100)] {
            let error = shifted_origin(&crop(5, 5), dx, dy).unwrap_err();
            assert!(
                error.to_string().contains("cannot be negative"),
                "{error} 应当说明原因"
            );
        }
    }
}
