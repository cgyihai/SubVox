use std::{io, num::ParseIntError};

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid frame rate '{0}', expected INTEGER or NUMERATOR/DENOMINATOR")]
    InvalidFrameRate(String),
    #[error("frame dimensions must be at least 8x8, got {width}x{height}")]
    FrameTooSmall { width: u32, height: u32 },
    #[error("frame data length is {actual}, expected {expected}")]
    InvalidFrameLength { actual: usize, expected: usize },
    #[error(
        "frame {index} dimensions {actual_width}x{actual_height} differ from {expected_width}x{expected_height}"
    )]
    FrameDimensionsChanged {
        index: u64,
        actual_width: u32,
        actual_height: u32,
        expected_width: u32,
        expected_height: u32,
    },
    #[error("no frames were supplied")]
    EmptyInput,
    #[error("no subtitle events detected")]
    NoEvents,
    #[error("the selected frame range is empty")]
    EmptyFrameRange,
    #[error("timecode offset makes frame {frame} negative")]
    NegativeTimecode { frame: i128 },
    #[error("output path has no parent directory")]
    OutputHasNoParent,
    #[error("refusing to overwrite existing output: {0}")]
    OutputExists(String),
    #[error("frame source error: {0}")]
    FrameSource(String),
    #[error("indexed PNG quantization failed: {0}")]
    Quantization(String),
    #[error("integer conversion failed: {0}")]
    ParseInt(#[from] ParseIntError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Png(#[from] png::EncodingError),
}

pub type Result<T> = std::result::Result<T, CoreError>;
