#![forbid(unsafe_code)]

mod bdn;
mod crop;
mod error;
mod frame;
mod pipeline;
mod pixel;
mod png_writer;
mod split;
mod timecode;

pub use bdn::{
    BdnDocument, BdnMetadata, ColorSpace, DirectPngWriter, DirectStreamingBdnWriter,
    PngPostProcessPool, PngPostProcessSender, PreparedBdnDocument, PreparedBdnEvent,
    PreparedBdnGraphic, StreamingBdnWriter, VIDEO_FORMAT_RASTERS, begin_bdn_stage,
    finish_prepared_bdn, video_format_raster, video_formats_for_raster, write_bdn,
};
pub use crop::Crop;
pub use error::{CoreError, Result};
pub use frame::{Bounds, Frame, FrameView, PixelFormat};
pub use pipeline::{
    Event, FrameRun, FrameRunKind, FrameSource, RenderOptions, RenderProgress, RenderResult,
    RenderSink, RenderTiming, StreamRenderSummary, render_frames, render_frames_to_sink,
    render_frames_to_sink_with_active_ranges, render_frames_to_sink_with_frame_runs,
    render_frames_with_progress,
};
pub use timecode::{FrameRate, Timecode};
