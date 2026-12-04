use crate::{CoreError, Crop, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra,
    Rgba,
}

/// Where a frame's content is, when its source knows. "Content" is every pixel
/// that is not all zero bytes; for a source whose transparent pixels are zero
/// (see `FrameSource::transparent_pixels_are_zero`) that is exactly the
/// visible pixels.
///
/// Lets the pipeline compare, test and crop a frame by looking only where
/// something is drawn instead of sweeping the whole canvas several times.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Bounds {
    /// Not known: every pixel has to be looked at.
    #[default]
    Unknown,
    /// Every pixel is all zero bytes.
    Empty,
    /// The tightest rectangle holding all the content; every pixel outside it
    /// is all zero bytes. Tight, so two equal frames have equal bounds.
    Tight(Crop),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
    pub bounds: Bounds,
}

/// Borrowed packed 8-bit frame pixels. Sources backed by a native decoder can
/// expose this view without first copying a full frame into a `Vec`.
#[derive(Debug, Clone, Copy)]
pub struct FrameView<'a> {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: &'a [u8],
}

impl Frame {
    pub fn new(width: u32, height: u32, format: PixelFormat, pixels: Vec<u8>) -> Result<Self> {
        let expected = usize::try_from(u64::from(width) * u64::from(height) * 4)
            .expect("usize supports u64 frame length");
        if pixels.len() != expected {
            return Err(CoreError::InvalidFrameLength {
                actual: pixels.len(),
                expected,
            });
        }
        Ok(Self {
            width,
            height,
            format,
            pixels,
            bounds: Bounds::Unknown,
        })
    }

    /// Record where the content is. The caller vouches for it: see [`Bounds`].
    #[must_use]
    pub fn with_bounds(mut self, bounds: Bounds) -> Self {
        self.bounds = bounds;
        self
    }

    /// Swap BGRA to RGBA in place. Callers that need transparent RGB cleared
    /// must clear before calling this — it only swaps the blue/red channels, so
    /// it is one pass rather than a swap plus a redundant re-clear.
    pub fn swap_to_rgba(mut self) -> Self {
        if self.format == PixelFormat::Bgra {
            for pixel in self.pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            self.format = PixelFormat::Rgba;
        }
        self
    }

    pub fn is_transparent(&self) -> bool {
        crate::pixel::all_transparent_u32(&self.pixels)
    }

    pub fn view(&self) -> FrameView<'_> {
        FrameView {
            width: self.width,
            height: self.height,
            format: self.format,
            pixels: &self.pixels,
        }
    }
}
