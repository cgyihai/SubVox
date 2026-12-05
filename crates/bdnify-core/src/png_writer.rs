use std::{collections::HashMap, fs::File, io::BufWriter, path::Path};

use png::{BitDepth, ColorType};

use crate::{CoreError, Crop, Result};

pub fn write_png(
    path: &Path,
    pixels: &[u8],
    frame_width: u32,
    crop: Crop,
    palette: bool,
) -> Result<()> {
    write_cropped_png(
        path,
        crop_rgba(pixels, frame_width, crop),
        crop.width,
        crop.height,
        palette,
    )
}

/// Write an already-cropped RGBA buffer. The caller owns the tight subtitle
/// region, so no further crop copy is performed; the buffer is moved straight
/// into the quantizer or the PNG encoder. This lets a post-processing thread
/// quantize/encode without holding the full source frame.
pub fn write_cropped_png(
    path: &Path,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    palette: bool,
) -> Result<()> {
    let file = BufWriter::new(File::create(path)?);
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_depth(BitDepth::Eight);
    if palette {
        let indexed = quantize_indexed(pixels, width, height)?;
        encoder.set_color(ColorType::Indexed);
        encoder.set_palette(indexed.palette);
        encoder.set_trns(indexed.transparency);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&indexed.indices)?;
    } else {
        encoder.set_color(ColorType::Rgba);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
    }
    Ok(())
}

struct IndexedImage {
    palette: Vec<u8>,
    transparency: Vec<u8>,
    indices: Vec<u8>,
}

/// Build an 8-bit palette for an already-cropped RGBA buffer. A palette that
/// already fits exactly is used verbatim; high-colour crops fall through to
/// libimagequant's perceptual search.
fn quantize_indexed(source: Vec<u8>, width: u32, height: u32) -> Result<IndexedImage> {
    let mut exact_histogram: HashMap<[u8; 4], u32> = HashMap::new();
    for pixel in source.chunks_exact(4) {
        if pixel[3] != 0 {
            *exact_histogram
                .entry(pixel.try_into().expect("RGBA pixel has four bytes"))
                .or_default() += 1;
        }
    }
    if exact_histogram.len() <= 255 {
        return Ok(indexed_exact(source, exact_histogram));
    }
    indexed_imagequant(source, width, height)
}

/// Quantize high-color subtitle crops with libimagequant's perceptual palette
/// search and error-diffusion remapping. This is intentionally only used after
/// the exact-color path: a palette that already fits must never be made lossy.
fn indexed_imagequant(source: Vec<u8>, width: u32, height: u32) -> Result<IndexedImage> {
    let rgba = source
        .chunks_exact(4)
        .map(|pixel| imagequant::RGBA::new(pixel[0], pixel[1], pixel[2], pixel[3]))
        .collect::<Vec<_>>();
    let mut attributes = imagequant::new();
    // 255, not 256: Scenarist treats a *full* 256-entry palette specially —
    // it force-expands every palette to 256 entries with entry 255
    // transparent, and warns ("the 256th palette entry is not a transparent
    // colour") when a full palette ends in an opaque colour. Quantizer
    // output does not guarantee that slot stays transparent, so stay under
    // 256 and the check can never trigger; one palette slot is invisible
    // next to the perceptual error this path already accepts.
    attributes
        .set_max_colors(255)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    // Speed 3 keeps the stronger refinement passes; libimagequant internally
    // uses Rayon for the expensive parts when more than one CPU is available.
    attributes
        .set_speed(3)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    attributes
        .set_quality(0, 100)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    let mut image = attributes
        .new_image(
            rgba,
            usize::try_from(width).expect("width fits usize"),
            usize::try_from(height).expect("height fits usize"),
            0.0,
        )
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    // Reserve a fully transparent entry, so transparent padding remains
    // transparent even when the visible subtitle uses all 255 other entries.
    image
        .add_fixed_color(imagequant::RGBA::new(0, 0, 0, 0))
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    let mut quantized = attributes
        .quantize(&mut image)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    quantized
        .set_dithering_level(1.0)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    let (colors, indices) = quantized
        .remapped(&mut image)
        .map_err(|error| CoreError::Quantization(error.to_string()))?;
    let mut palette = Vec::with_capacity(colors.len() * 3);
    let mut transparency = Vec::with_capacity(colors.len());
    for color in colors {
        palette.extend_from_slice(&[color.r, color.g, color.b]);
        transparency.push(color.a);
    }
    Ok(IndexedImage {
        palette,
        transparency,
        indices,
    })
}

fn indexed_exact(source: Vec<u8>, histogram: HashMap<[u8; 4], u32>) -> IndexedImage {
    let mut colors = histogram.into_iter().collect::<Vec<_>>();
    colors.sort_by(|(left_color, left_count), (right_color, right_count)| {
        right_count
            .cmp(left_count)
            .then(left_color.cmp(right_color))
    });
    // The transparent entry goes last, not first. Scenarist force-expands
    // every imported palette to 256 entries with entry 255 transparent and
    // warns when a full 256-entry palette ends in an opaque colour ("the
    // 256th palette entry is not a transparent colour"). With the
    // transparent entry at the tail, a 255-colour bitmap — the worst case —
    // produces exactly 256 entries whose last one is transparent.
    let transparent_index = u8::try_from(colors.len()).expect("palette fits u8");
    let mut palette = Vec::with_capacity((colors.len() + 1) * 3);
    let mut transparency = Vec::with_capacity(colors.len() + 1);
    let mut mapping = HashMap::new();
    for (index, (color, _)) in colors.into_iter().enumerate() {
        palette.extend_from_slice(&color[..3]);
        transparency.push(color[3]);
        mapping.insert(color, u8::try_from(index).expect("palette fits u8"));
    }
    palette.extend_from_slice(&[0, 0, 0]);
    transparency.push(0);
    let indices = source
        .chunks_exact(4)
        .map(|pixel| {
            if pixel[3] == 0 {
                transparent_index
            } else {
                let color: [u8; 4] = pixel.try_into().expect("RGBA pixel has four bytes");
                mapping[&color]
            }
        })
        .collect();
    IndexedImage {
        palette,
        transparency,
        indices,
    }
}

fn crop_rgba(pixels: &[u8], frame_width: u32, crop: Crop) -> Vec<u8> {
    crop.extract(pixels, frame_width)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexed(pixels: &[u8], frame_width: u32, crop: Crop) -> IndexedImage {
        quantize_indexed(
            crop_rgba(pixels, frame_width, crop),
            crop.width,
            crop.height,
        )
        .unwrap()
    }

    #[test]
    fn indexed_png_preserves_exact_colors_when_palette_fits() {
        let source = vec![
            10, 20, 30, 255, 40, 50, 60, 128, 0, 0, 0, 0, 10, 20, 30, 255,
        ];
        let image = indexed(
            &source,
            2,
            Crop {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
        );
        let decoded = image
            .indices
            .iter()
            .flat_map(|index| {
                let offset = usize::from(*index) * 3;
                [
                    image.palette[offset],
                    image.palette[offset + 1],
                    image.palette[offset + 2],
                    image.transparency[usize::from(*index)],
                ]
            })
            .collect::<Vec<_>>();
        assert_eq!(decoded, source);
    }

    #[test]
    fn indexed_png_stays_within_the_png_palette_limit() {
        let mut source = Vec::new();
        for value in 0..256u16 {
            source.extend_from_slice(&[value as u8, (value >> 1) as u8, (255 - value) as u8, 255]);
        }
        let image = indexed(
            &source,
            16,
            Crop {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
        );
        assert!(image.transparency.len() <= 256);
        assert_eq!(image.indices.len(), 256);
    }

    /// Scenarist warns on a full 256-entry palette whose last entry is not
    /// transparent. 255 opaque colours + the reserved transparent entry is
    /// exactly that worst case: the last entry must be alpha 0.
    #[test]
    fn full_palette_ends_with_a_transparent_entry() {
        let mut source = vec![0, 0, 0, 0];
        for value in 0..255u16 {
            source.extend_from_slice(&[value as u8, (value >> 1) as u8, (255 - value) as u8, 255]);
        }
        let image = indexed(
            &source,
            16,
            Crop {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
        );
        assert_eq!(image.transparency.len(), 256);
        assert_eq!(*image.transparency.last().unwrap(), 0);
        // The transparent pixel must reference that last, transparent entry,
        // and every opaque colour must survive the palette round-trip intact.
        for (pixel, &index) in source.chunks_exact(4).zip(image.indices.iter()) {
            let entry = usize::from(index);
            if pixel[3] == 0 {
                assert_eq!(index, 255);
            } else {
                assert_eq!(&image.palette[entry * 3..entry * 3 + 3], &pixel[..3]);
            }
            assert_eq!(image.transparency[entry], pixel[3]);
        }
    }
}

#[cfg(test)]
mod gradient_regression {
    use super::*;
    use std::collections::HashSet;

    /// A dense 256-step red-to-blue gradient must survive 8-bit quantisation:
    /// the palette spreads across the range and reconstruction stays within
    /// a couple of LSBs per channel. Regression guard for gradient loss in
    /// palette-mode PNG output.
    #[test]
    fn dense_gradient_survives_quantization() {
        let w = 256usize;
        let h = 64usize;
        let mut src = Vec::with_capacity(w * h * 4);
        for _y in 0..h {
            for x in 0..w {
                src.extend_from_slice(&[(255 - x) as u8, 0, x as u8, 255]);
            }
        }
        let image = quantize_indexed(src, w as u32, h as u32).unwrap();
        let used: HashSet<u8> = image.indices.iter().copied().collect();
        assert!(
            used.len() >= 100,
            "gradient collapsed to {} colours",
            used.len()
        );
        for x in 0..w {
            let entry = usize::from(image.indices[x]);
            let r = i32::from(image.palette[entry * 3]);
            let b = i32::from(image.palette[entry * 3 + 2]);
            let err = (r - (255 - x) as i32).abs().max((b - x as i32).abs());
            assert!(err <= 2, "x={x} reconstructed with error {err}");
        }
    }

    /// A realistic sparse subtitle glyph — transparent padding, a horizontal
    /// white-to-cyan gradient body and semi-transparent anti-aliased edges —
    /// keeps both its interior gradient and its edge alpha after quantising.
    #[test]
    fn sparse_subtitle_gradient_survives_quantization() {
        let w = 300usize;
        let h = 80usize;
        let mut src = vec![0u8; w * h * 4];
        for y in 20..60usize {
            for x in 10..290usize {
                let t = (x - 10) as f32 / 280.0;
                let edge = y < 22 || y >= 58 || x < 12 || x >= 288;
                let o = (y * w + x) * 4;
                src[o] = (255.0 * (1.0 - t)) as u8;
                src[o + 1] = 255;
                src[o + 2] = (128.0 + 127.0 * t) as u8;
                src[o + 3] = if edge { 128 } else { 255 };
            }
        }
        let image = quantize_indexed(src, w as u32, h as u32).unwrap();
        let y = 40usize;
        for &x in &[12usize, 80, 150, 220, 287] {
            let entry = usize::from(image.indices[y * w + x]);
            let t = (x - 10) as f32 / 280.0;
            let want_r = (255.0 * (1.0 - t)) as i32;
            let want_b = (128.0 + 127.0 * t) as i32;
            let got_r = i32::from(image.palette[entry * 3]);
            let got_b = i32::from(image.palette[entry * 3 + 2]);
            assert!(
                (got_r - want_r).abs() <= 2 && (got_b - want_b).abs() <= 2,
                "x={x}: want r{want_r} b{want_b}, got r{got_r} b{got_b}"
            );
        }
    }
}
