//! Private, versioned on-disk protocol between the scheduler parent and its
//! isolated VSFilterMod render services. PNG pixels stay in private worker
//! staging until the parent has validated every graphic.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};

const MAGIC: [u8; 8] = *b"AVSBDNWP";
const VERSION: u32 = 2;
const TRANSPARENT: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FrameState {
    /// Source frame containing the bitmap currently visible for this frame.
    /// `None` means transparent.
    pub image_frame: Option<u64>,
    /// Digest of the canonical BGRA bitmap for this source frame. Transparent
    /// frames always use zero.
    pub pixel_hash: u64,
}

/// One PNG group emitted by a worker for a distinct subtitle bitmap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ManifestImage {
    pub frame_number: u64,
    pub pixel_hash: u64,
    pub crops: Vec<ManifestCrop>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ManifestCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkerManifest {
    /// Inclusive source-frame start.
    pub start_frame: u64,
    /// Exclusive source-frame end.
    pub end_frame: u64,
    /// Exactly one state for every source frame in `[start_frame, end_frame)`.
    pub states: Vec<FrameState>,
    /// Metadata for every image source referenced by `states`.
    pub images: Vec<ManifestImage>,
}

impl WorkerManifest {
    pub fn validate(&self) -> io::Result<()> {
        let expected = self
            .end_frame
            .checked_sub(self.start_frame)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest end frame precedes start frame",
                )
            })?;
        if usize::try_from(expected).ok() != Some(self.states.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest does not contain exactly one state per source frame",
            ));
        }
        for (offset, state) in self.states.iter().enumerate() {
            let source_frame = self.start_frame + offset as u64;
            match state.image_frame {
                None if state.pixel_hash != 0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "transparent worker-manifest state has a non-zero hash",
                    ));
                }
                Some(image_frame) if image_frame > source_frame => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "worker manifest references an image from a future frame",
                    ));
                }
                _ => {}
            }
        }
        let mut image_frames = std::collections::BTreeSet::new();
        for image in &self.images {
            if image.frame_number < self.start_frame || image.frame_number >= self.end_frame {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest image source is outside its worker range",
                ));
            }
            if image.crops.is_empty()
                || image
                    .crops
                    .iter()
                    .any(|crop| crop.width == 0 || crop.height == 0)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest image has no valid graphics",
                ));
            }
            if !image_frames.insert(image.frame_number) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest contains duplicate image source frames",
                ));
            }
        }
        for state in &self.states {
            if let Some(image_frame) = state.image_frame {
                let image = self
                    .images
                    .iter()
                    .find(|image| image.frame_number == image_frame)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "worker manifest state refers to an image that was not emitted",
                        )
                    })?;
                if image.pixel_hash != state.pixel_hash {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "worker manifest state hash disagrees with its source image",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn write_to(&self, path: &Path) -> io::Result<()> {
        self.validate()?;
        // Buffered: the fields go out a word at a time, and a two-hour track
        // has a state per frame -- unbuffered, that was a system call each.
        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(&MAGIC)?;
        write_u32(&mut file, VERSION)?;
        write_u64(&mut file, self.start_frame)?;
        write_u64(&mut file, self.end_frame)?;
        write_u64(&mut file, self.states.len() as u64)?;
        write_u64(&mut file, self.images.len() as u64)?;
        for state in &self.states {
            write_u64(&mut file, state.image_frame.unwrap_or(TRANSPARENT))?;
            write_u64(&mut file, state.pixel_hash)?;
        }
        for image in &self.images {
            write_u64(&mut file, image.frame_number)?;
            write_u64(&mut file, image.pixel_hash)?;
            write_u32(&mut file, image.crops.len() as u32)?;
            for crop in &image.crops {
                write_u32(&mut file, crop.x)?;
                write_u32(&mut file, crop.y)?;
                write_u32(&mut file, crop.width)?;
                write_u32(&mut file, crop.height)?;
            }
        }
        file.into_inner()
            .map_err(io::IntoInnerError::into_error)?
            .sync_all()
    }

    pub fn read_from(path: &Path) -> io::Result<Self> {
        let mut file = BufReader::new(File::open(path)?);
        let mut magic = [0_u8; 8];
        file.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest has an unknown file signature",
            ));
        }
        if read_u32(&mut file)? != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest protocol version is unsupported",
            ));
        }
        let start_frame = read_u64(&mut file)?;
        let end_frame = read_u64(&mut file)?;
        let count = usize::try_from(read_u64(&mut file)?).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest state count cannot fit this platform",
            )
        })?;
        let image_count = usize::try_from(read_u64(&mut file)?).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest image count cannot fit this platform",
            )
        })?;
        let mut states = Vec::new();
        states.try_reserve_exact(count).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest state count is too large",
            )
        })?;
        for _ in 0..count {
            let image_frame = match read_u64(&mut file)? {
                TRANSPARENT => None,
                frame => Some(frame),
            };
            states.push(FrameState {
                image_frame,
                pixel_hash: read_u64(&mut file)?,
            });
        }
        let mut images = Vec::new();
        images.try_reserve_exact(image_count).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "worker manifest image count is too large",
            )
        })?;
        for _ in 0..image_count {
            let frame_number = read_u64(&mut file)?;
            let pixel_hash = read_u64(&mut file)?;
            let crop_count = usize::try_from(read_u32(&mut file)?).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest crop count cannot fit this platform",
                )
            })?;
            let mut crops = Vec::new();
            crops.try_reserve_exact(crop_count).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker manifest crop count is too large",
                )
            })?;
            for _ in 0..crop_count {
                crops.push(ManifestCrop {
                    x: read_u32(&mut file)?,
                    y: read_u32(&mut file)?,
                    width: read_u32(&mut file)?,
                    height: read_u32(&mut file)?,
                });
            }
            images.push(ManifestImage {
                frame_number,
                pixel_hash,
                crops,
            });
        }
        let manifest = Self {
            start_frame,
            end_frame,
            states,
            images,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Reject missing, overlapping, or out-of-order worker ranges before a parent
/// starts moving any staged PNG into the user-visible output directory.
pub(crate) fn validate_complete_coverage(
    manifests: &[WorkerManifest],
    expected_start: u64,
    expected_end: u64,
) -> io::Result<()> {
    let mut expected_next = expected_start;
    for manifest in manifests {
        manifest.validate()?;
        if manifest.start_frame != expected_next {
            let kind = if manifest.start_frame < expected_next {
                "overlaps a preceding worker range"
            } else {
                "leaves a gap after a preceding worker range"
            };
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "worker manifest {}: expected frame {}, got {}",
                    kind, expected_next, manifest.start_frame
                ),
            ));
        }
        expected_next = manifest.end_frame;
    }
    if expected_next != expected_end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("worker manifests end at frame {expected_next}, expected {expected_end}"),
        ));
    }
    Ok(())
}

fn write_u32(writer: &mut impl Write, value: u32) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}
fn write_u64(writer: &mut impl Write, value: u64) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}
fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}
fn read_u64(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_manifest_path() -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("bdnify-worker-manifest-{nonce}.bin"))
    }

    #[test]
    fn manifest_round_trip_preserves_every_frame_state() {
        let image = ManifestImage {
            frame_number: 51,
            pixel_hash: 0x1234,
            crops: vec![ManifestCrop {
                x: 1,
                y: 2,
                width: 8,
                height: 8,
            }],
        };
        let manifest = WorkerManifest {
            start_frame: 50,
            end_frame: 54,
            states: vec![
                FrameState {
                    image_frame: None,
                    pixel_hash: 0,
                },
                FrameState {
                    image_frame: Some(51),
                    pixel_hash: 0x1234,
                },
                FrameState {
                    image_frame: Some(51),
                    pixel_hash: 0x1234,
                },
                FrameState {
                    image_frame: None,
                    pixel_hash: 0,
                },
            ],
            images: vec![image],
        };
        let path = temporary_manifest_path();
        manifest.write_to(&path).unwrap();
        assert_eq!(WorkerManifest::read_from(&path).unwrap(), manifest);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn manifest_rejects_missing_source_frame_states() {
        let manifest = WorkerManifest {
            start_frame: 20,
            end_frame: 22,
            states: vec![FrameState {
                image_frame: None,
                pixel_hash: 0,
            }],
            images: vec![],
        };
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn manifest_rejects_a_future_image_reference() {
        let manifest = WorkerManifest {
            start_frame: 20,
            end_frame: 21,
            states: vec![FrameState {
                image_frame: Some(21),
                pixel_hash: 1,
            }],
            images: vec![],
        };
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn coverage_requires_a_contiguous_complete_partition() {
        let state = FrameState {
            image_frame: None,
            pixel_hash: 0,
        };
        let first = WorkerManifest {
            start_frame: 10,
            end_frame: 12,
            states: vec![state; 2],
            images: vec![],
        };
        let second = WorkerManifest {
            start_frame: 12,
            end_frame: 15,
            states: vec![state; 3],
            images: vec![],
        };
        assert!(validate_complete_coverage(&[first.clone(), second], 10, 15).is_ok());

        let gap = WorkerManifest {
            start_frame: 13,
            end_frame: 15,
            states: vec![state; 2],
            images: vec![],
        };
        assert!(validate_complete_coverage(&[first.clone(), gap], 10, 15).is_err());

        let overlap = WorkerManifest {
            start_frame: 11,
            end_frame: 15,
            states: vec![state; 4],
            images: vec![],
        };
        assert!(validate_complete_coverage(&[first, overlap], 10, 15).is_err());
    }
}
