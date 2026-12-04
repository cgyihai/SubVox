use crate::{FrameView, PixelFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub fn alpha_bounds(pixels: &[u8], width: u32, height: u32) -> Option<Self> {
        let mut min_x = width;
        let mut min_y = height;
        let mut max_x = 0;
        let mut max_y = 0;
        let mut found = false;
        for y in 0..height {
            for x in 0..width {
                let index = ((y * width + x) * 4 + 3) as usize;
                if pixels[index] != 0 {
                    found = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }
        found.then(|| {
            Self::with_minimum_size(
                min_x,
                min_y,
                max_x - min_x + 1,
                max_y - min_y + 1,
                width,
                height,
            )
        })
    }

    pub fn with_minimum_size(
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        frame_width: u32,
        frame_height: u32,
    ) -> Self {
        let target_width = width.max(8).min(frame_width);
        let target_height = height.max(8).min(frame_height);
        Self {
            x: x.min(frame_width - target_width),
            y: y.min(frame_height - target_height),
            width: target_width,
            height: target_height,
        }
    }

    /// Copy this crop's tightly bounded RGBA region out of a full-frame buffer
    /// whose pixel stride is `frame_width * 4`. This is the only frame data the
    /// disk/quantize stage needs, so callers can move these small owned buffers
    /// into a post-processing thread instead of shipping whole frames.
    pub fn extract(self, pixels: &[u8], frame_width: u32) -> Vec<u8> {
        let stride = frame_width as usize * 4;
        let start_x = self.x as usize * 4;
        let byte_width = self.width as usize * 4;
        let mut output = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        for y in self.y..self.bottom() {
            let offset = y as usize * stride + start_x;
            output.extend_from_slice(&pixels[offset..offset + byte_width]);
        }
        output
    }

    /// Copy this crop out of `image` as RGBA. A BGRA frame has blue and red
    /// swapped on the way out, so only the crop is ever converted -- the same
    /// bytes a whole-frame swap followed by [`Crop::extract`] would give.
    pub fn extract_rgba(self, image: FrameView<'_>) -> Vec<u8> {
        let mut output = self.extract(image.pixels, image.width);
        if image.format == PixelFormat::Bgra {
            for pixel in output.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        output
    }

    pub const fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }
    pub const fn right(self) -> u32 {
        self.x + self.width
    }
    pub const fn bottom(self) -> u32 {
        self.y + self.height
    }

    pub fn merge(self, other: Self, frame_width: u32, frame_height: u32) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::with_minimum_size(x, y, right - x, bottom - y, frame_width, frame_height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Frame;

    #[test]
    fn extract_rgba_matches_a_whole_frame_swap() {
        let (width, height) = (7_u32, 5_u32);
        let pixels: Vec<u8> = (0..width * height * 4)
            .map(|i| (i * 37 % 251) as u8)
            .collect();
        let bgra = Frame::new(width, height, PixelFormat::Bgra, pixels.clone()).unwrap();
        let rgba = bgra.clone().swap_to_rgba();
        let crop = Crop {
            x: 2,
            y: 1,
            width: 4,
            height: 3,
        };
        assert_eq!(
            crop.extract_rgba(bgra.view()),
            crop.extract(&rgba.pixels, width)
        );
        // An RGBA frame comes out untouched.
        assert_eq!(
            crop.extract_rgba(rgba.view()),
            crop.extract(&rgba.pixels, width)
        );
    }
}
