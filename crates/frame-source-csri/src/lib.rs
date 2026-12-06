//! CSRI frame source.
//!
//! Renders a subtitle through a CSRI plugin -- the interface Aegisub uses to
//! load VSFilter-family renderers -- without AviSynth. It works with upstream
//! `VSFilterMod.dll` and with the cross-platform VSFilterMod build
//! (`vsfiltermod.dll` / `.so` / `.dylib`), and on Linux and macOS, where
//! AviSynth is not normally available.
//!
//! The frames it returns are the frames upstream's `MaskSubMod` would hand
//! AviSynth, not merely similar ones:
//!
//! - **Clock.** `MaskSubMod` renders frame `n` at
//!   `(REFERENCE_TIME)(10000000i64 * n / fps)` with `fps` a C `float`, which by
//!   C++'s usual arithmetic conversions is a single-precision division. The
//!   error is tiny -- about 0.1 ms an hour in -- but it decides boundary
//!   frames: at 24000/1001 every 240th frame starts exactly on a centisecond,
//!   the resolution of ASS times, and the float timestamp usually lands just
//!   short of it, so a line starting there shows up one frame later than exact
//!   arithmetic predicts. [`masksub_timestamp`] reproduces it.
//!   The value reaches the plugin through `csri_render`'s `double` seconds and
//!   is converted back with `(REFERENCE_TIME)(time * 10000000)`, so half a unit
//!   is added on the way in to make that round trip exact.
//! - **Pixels.** The plugin draws its native surface: colour premultiplied by
//!   coverage and alpha inverted, onto a canvas pre-filled with `0xFF000000`
//!   (fully transparent). [`masksub_pixel`] then applies `MaskSubMod`'s own
//!   conversion from `CMemSubPic::AlphaBlt` -- divide by `A + 1`, truncate, no
//!   clamp -- so the bytes match what AviSynth delivers, in BGRA order.
//! - **Frame rate given to the renderer.** CSRI plugins pass 25.0 to the
//!   renderer, which is also what `MaskSubMod`'s subpicture queue passed
//!   (it never set its own rate). Only frame-timed formats notice.
//!
//! One difference is inherent: `MaskSubMod` composites only the bounding box
//! the renderer reports, whereas CSRI renders straight into the frame. They
//! agree whenever the renderer's bounding box covers everything it drew.

pub mod encoding;
pub mod images;

use std::{ffi::c_void, fmt, fs, path::PathBuf, ptr, sync::OnceLock};

use bdnify_core::{Bounds, CoreError, Crop, Frame, FrameSource, FrameView, PixelFormat, Result};
use libloading::Library;

/// `CSRI_F_BGR_`: packed 32-bit, B G R X in memory. What Aegisub requests.
const CSRI_F_BGR_: i32 = 0x102;

/// The rasterizer's "nothing here" value: alpha is inverted, so 0xFF means
/// fully transparent, and colour is premultiplied, so it is zero.
const TRANSPARENT: u32 = 0xFF00_0000;

#[repr(C)]
struct CsriFmt {
    pixfmt: i32,
    width: u32,
    height: u32,
}

/// `struct csri_frame`. `strides` is `ptrdiff_t` in csri.h: 64-bit on x64,
/// including Windows, where `long` would be 32.
#[repr(C)]
struct CsriFrame {
    pixfmt: i32,
    planes: [*mut u8; 4],
    strides: [isize; 4],
}

type RendererDefault = unsafe extern "C" fn() -> *mut c_void;
type OpenMem = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_void) -> *mut c_void;
type RequestFmt = unsafe extern "C" fn(*mut c_void, *const CsriFmt) -> i32;
type Render = unsafe extern "C" fn(*mut c_void, *mut CsriFrame, f64);
type Close = unsafe extern "C" fn(*mut c_void);

/// Load the plugin in a way that also finds its private companion libraries.
///
/// Windows' default dependent-DLL search does not include the directory of a
/// plugin loaded by absolute path; it starts at the host executable instead.
/// That makes a VSFilterMod build with sibling `freetype-6.dll` / `png16-16.dll`
/// impossible to load once the plugin itself lives in a separate csri directory. `LOAD_WITH_ALTERED_SEARCH_PATH` puts the plugin's own directory first,
/// while keeping the rest of the standard search order for system libraries.
fn load_plugin_library(path: &PathBuf) -> std::result::Result<Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows as os;
        let flags = if path.is_absolute() {
            os::LOAD_WITH_ALTERED_SEARCH_PATH
        } else {
            0
        };
        // SAFETY: loading a library runs its initialisers. The caller has
        // deliberately selected this renderer plugin.
        return unsafe { os::Library::load_with_flags(path, flags) }.map(Library::from);
    }
    #[cfg(not(windows))]
    {
        // SAFETY: as above; Unix loaders already search the loaded object's
        // runpath/dependencies according to the platform rules.
        unsafe { Library::new(path) }
    }
}

/// Upstream `MaskSubMod`'s timestamp for frame `n`, in 100 ns units.
///
/// `(REFERENCE_TIME)(10000000i64 * n / fps)`: the `i64` is converted to
/// `float` and divided in single precision, then truncated.
#[must_use]
pub fn masksub_timestamp(n: u64, fps: f32) -> i64 {
    let numerator = (10_000_000_i64.saturating_mul(n as i64)) as f32;
    (numerator / fps) as i64
}

/// The frame rate `MaskSubMod` is clocked at for a clip of `numerator /
/// denominator` frames per second: the script passes it as a float, and the
/// filter stores it as one.
#[must_use]
pub fn masksub_fps(numerator: u32, denominator: u32) -> f32 {
    numerator as f32 / denominator as f32
}

/// One native pixel converted exactly as upstream `MaskSubMod` does
/// (`CMemSubPic::AlphaBlt`, `MSP_RGBA`). Returns the BGRA value, which is
/// little-endian `[B, G, R, A]` in memory.
///
/// Note it divides by `A + 1` rather than `A`, truncates, and does not clamp:
/// a channel that computes to 256 carries into its neighbour through the OR.
/// A tidier un-premultiply would differ by one on most semi-transparent edge
/// pixels.
#[must_use]
pub fn masksub_pixel(src: u32) -> u32 {
    let inverted_alpha = src >> 24;
    if inverted_alpha >= 0xFF {
        // Never written by MaskSubMod: the Blackness clip's zero shows through.
        return 0;
    }
    let bd = 0x100 - inverted_alpha;
    let b = ((src & 0x0000_00FF) << 8) / bd;
    let g = ((src & 0x0000_FF00) / bd) << 8;
    let r = (((src & 0x00FF_0000) >> 8) / bd) << 16;
    b | g | r | ((0xFF00_0000 - (src & 0xFF00_0000)) & 0xFF00_0000)
}

/// [`masksub_pixel`]'s division, `(c << 8) / (0x100 - inverted_alpha)`, for
/// every channel value `c` and every inverted alpha that reaches it (below
/// `0xFF`). Indexed `[inverted_alpha][c]`; quotients reach 32 640, so `u16`.
/// Three divisions per visible pixel become three loads from 130 KB.
fn masksub_quotients() -> &'static [[u16; 256]] {
    static TABLE: OnceLock<Vec<[u16; 256]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..0xFF_u32)
            .map(|inverted_alpha| {
                let bd = 0x100 - inverted_alpha;
                std::array::from_fn(|c| ((c as u32) << 8) / bd)
                    .map(|quotient: u32| u16::try_from(quotient).expect("quotient fits u16"))
            })
            .collect()
    })
}

/// [`masksub_pixel`] with the divisions looked up in [`masksub_quotients`].
/// Same expression otherwise, carries included: blue is `(B << 8) / bd`,
/// green `((G << 8) / bd) << 8`, red `((R << 8) / bd) << 16`, ORed together.
#[inline]
fn masksub_pixel_table(src: u32, quotients: &[[u16; 256]]) -> u32 {
    let inverted_alpha = src >> 24;
    if inverted_alpha >= 0xFF {
        return 0;
    }
    let row = &quotients[inverted_alpha as usize];
    let b = u32::from(row[(src & 0xFF) as usize]);
    let g = u32::from(row[(src >> 8 & 0xFF) as usize]) << 8;
    let r = u32::from(row[(src >> 16 & 0xFF) as usize]) << 16;
    b | g | r | ((0xFF00_0000 - (src & 0xFF00_0000)) & 0xFF00_0000)
}

/// Renders through a CSRI plugin, returning `MaskSubMod`-identical frames.
pub struct CsriSource {
    // Declared (and therefore dropped) after `Drop` has closed the instance.
    instance: *mut c_void,
    render: Render,
    close: Close,
    _library: Library,
    width: u32,
    height: u32,
    frame_count: u64,
    fps: f32,
    canvas: Vec<u32>,
    /// Where the last render left anything other than [`TRANSPARENT`] on the
    /// canvas; the only part the next render has to reset.
    touched: Option<Area>,
    /// One word per canvas row, reused by [`scan_canvas`].
    row_marks: Vec<u32>,
    /// A frame buffer handed back by the pipeline, and where its content is:
    /// everything outside those bounds is already zero.
    spare: Option<(Vec<u8>, Bounds)>,
}

impl fmt::Debug for CsriSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsriSource")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("frame_count", &self.frame_count)
            .field("fps", &self.fps)
            .finish_non_exhaustive()
    }
}

/// Everything needed to open a [`CsriSource`]. Kept as a plain value so a
/// parent process can hand it to render services on their command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsriSourceSpec {
    /// The CSRI plugin: a VSFilterMod build, or upstream `VSFilterMod.dll`.
    pub plugin: PathBuf,
    /// The subtitle. The plugin gets its text as UTF-8 (see `encoding`) with
    /// image paths resolved against its location (see `images`).
    pub subtitle: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps_numerator: u32,
    pub fps_denominator: u32,
    pub frame_count: u64,
}

impl CsriSource {
    /// Loads the plugin, parses the subtitle and prepares a canvas.
    ///
    /// # Errors
    /// Fails if the plugin cannot be loaded or lacks the CSRI entry points,
    /// if the subtitle cannot be read or parsed, or if the plugin rejects the
    /// frame size.
    pub fn open(spec: &CsriSourceSpec) -> Result<Self> {
        if spec.width == 0 || spec.height == 0 {
            return Err(CoreError::FrameSource(
                "CSRI canvas must not be empty".to_owned(),
            ));
        }
        if spec.fps_numerator == 0 || spec.fps_denominator == 0 {
            return Err(CoreError::FrameSource(
                "CSRI frame rate must be positive".to_owned(),
            ));
        }

        let script = fs::read(&spec.subtitle).map_err(|error| {
            CoreError::FrameSource(format!("read {}: {error}", spec.subtitle.display()))
        })?;
        // Only ever UTF-8 with a BOM reaches the renderer; see `encoding`.
        let (script, _) = encoding::normalise(script);
        // Image tags find their files relative to the subtitle; see `images`.
        let script = images::relink(&script, &spec.subtitle).0.unwrap_or(script);

        let library = load_plugin_library(&spec.plugin).map_err(|error| {
            CoreError::FrameSource(format!(
                "load CSRI plugin {}: {error}",
                spec.plugin.display()
            ))
        })?;

        // SAFETY: each symbol is part of the CSRI ABI and typed as csri.h
        // declares it; the copies do not outlive `library`, which `Self` owns.
        let (renderer_default, open_mem, request_fmt, render, close) = unsafe {
            (
                symbol::<RendererDefault>(&library, b"csri_renderer_default\0")?,
                symbol::<OpenMem>(&library, b"csri_open_mem\0")?,
                symbol::<RequestFmt>(&library, b"csri_request_fmt\0")?,
                symbol::<Render>(&library, b"csri_render\0")?,
                symbol::<Close>(&library, b"csri_close\0")?,
            )
        };

        // SAFETY: CSRI calls with valid arguments; `script` outlives open_mem,
        // and CSRI does not retain the buffer past the call.
        let instance = unsafe {
            let renderer = renderer_default();
            if renderer.is_null() {
                return Err(CoreError::FrameSource(
                    "CSRI plugin reports no renderer".to_owned(),
                ));
            }
            open_mem(
                renderer,
                script.as_ptr().cast(),
                script.len(),
                ptr::null_mut(),
            )
        };
        if instance.is_null() {
            return Err(CoreError::FrameSource(format!(
                "CSRI plugin could not parse {}",
                spec.subtitle.display()
            )));
        }

        let format = CsriFmt {
            pixfmt: CSRI_F_BGR_,
            width: spec.width,
            height: spec.height,
        };
        // SAFETY: `instance` came from open_mem above.
        if unsafe { request_fmt(instance, &format) } != 0 {
            // SAFETY: as above; closed exactly once on this path.
            unsafe { close(instance) };
            return Err(CoreError::FrameSource(format!(
                "CSRI plugin rejected a {}x{} BGR canvas",
                spec.width, spec.height
            )));
        }

        let pixels = usize::try_from(u64::from(spec.width) * u64::from(spec.height))
            .map_err(|_| CoreError::FrameSource("CSRI canvas is too large".to_owned()))?;

        Ok(Self {
            instance,
            render,
            close,
            _library: library,
            width: spec.width,
            height: spec.height,
            frame_count: spec.frame_count,
            fps: masksub_fps(spec.fps_numerator, spec.fps_denominator),
            canvas: vec![TRANSPARENT; pixels],
            touched: None,
            row_marks: Vec::new(),
            spare: None,
        })
    }

    /// Draws frame `index` into the canvas, in the renderer's native format.
    fn draw(&mut self, index: u64) {
        // The renderer blends onto what it is given, so it must be given a
        // canvas that is transparent everywhere. Only where the last render
        // drew can be anything else.
        if let Some(area) = self.touched.take() {
            let width = self.width as usize;
            for y in area.y0..area.y1 {
                self.canvas[y * width + area.x0..y * width + area.x1].fill(TRANSPARENT);
            }
        }

        let rt = masksub_timestamp(index, self.fps);
        // csri_render converts back with (REFERENCE_TIME)(time * 1e7); the
        // extra half unit makes that truncation land on `rt` exactly.
        let seconds = (rt as f64 + 0.5) / 10_000_000.0;

        let mut frame = CsriFrame {
            pixfmt: CSRI_F_BGR_,
            planes: [
                self.canvas.as_mut_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            strides: [self.width as isize * 4, 0, 0, 0],
        };
        // SAFETY: the canvas is width*height u32s, matching the stride and the
        // format requested in `open`, and lives for the duration of the call.
        unsafe { (self.render)(self.instance, &mut frame, seconds) };
    }

    /// Converts the canvas to MaskSubMod's bytes, reusing a recycled buffer,
    /// and says where the frame's content is.
    ///
    /// Byte for byte what converting every pixel gives: [`masksub_pixel`] maps
    /// a pixel to zero exactly when its inverted alpha is `0xFF`, so outside
    /// the visible area -- which [`scan_canvas`] draws tightly around every
    /// other pixel -- the frame is zero, and only the inside is computed.
    fn convert(&mut self) -> (Vec<u8>, Bounds) {
        let width = self.width as usize;
        let scan = scan_canvas(&self.canvas, width, &mut self.row_marks);
        self.touched = scan.touched;

        let length = self.canvas.len() * 4;
        let (mut out, stale) = match self.spare.take() {
            Some((buffer, bounds)) if buffer.len() == length => (buffer, bounds),
            // Freshly zeroed memory is the cheapest buffer there is.
            _ => (vec![0; length], Bounds::Empty),
        };
        let bounds = convert_canvas(&self.canvas, width, scan.visible, &mut out, stale);
        (out, bounds)
    }
}

/// Write the MaskSubMod bytes of `canvas` into `out`, which is zero outside
/// `stale`, touching only `stale` and `visible`; returns the frame's bounds.
fn convert_canvas(
    canvas: &[u32],
    width: usize,
    visible: Option<Area>,
    out: &mut [u8],
    stale: Bounds,
) -> Bounds {
    match stale {
        Bounds::Empty => {}
        Bounds::Tight(crop) => {
            let (left, right) = (crop.x as usize * 4, crop.right() as usize * 4);
            for y in crop.y as usize..crop.bottom() as usize {
                out[y * width * 4 + left..y * width * 4 + right].fill(0);
            }
        }
        Bounds::Unknown => out.fill(0),
    }
    let Some(visible) = visible else {
        return Bounds::Empty;
    };
    let quotients = masksub_quotients();
    for y in visible.y0..visible.y1 {
        let source = &canvas[y * width + visible.x0..y * width + visible.x1];
        let target = &mut out[(y * width + visible.x0) * 4..(y * width + visible.x1) * 4];
        for (pixel, bytes) in source.iter().zip(target.chunks_exact_mut(4)) {
            bytes.copy_from_slice(&masksub_pixel_table(*pixel, quotients).to_le_bytes());
        }
    }
    Bounds::Tight(Crop {
        x: visible.x0 as u32,
        y: visible.y0 as u32,
        width: (visible.x1 - visible.x0) as u32,
        height: (visible.y1 - visible.y0) as u32,
    })
}

/// A half-open rectangle of canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
}

/// What one pass over a rendered canvas finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanvasScan {
    /// Bounds of every pixel that is not [`TRANSPARENT`]: what the next render
    /// must reset.
    touched: Option<Area>,
    /// Tight bounds of every pixel whose inverted alpha is below `0xFF`: the
    /// pixels [`masksub_pixel`] does not map to zero.
    visible: Option<Area>,
}

/// Find both areas in one read of the canvas. The per-row pass ORs each
/// pixel's difference from [`TRANSPARENT`] -- branch-free, so it vectorises --
/// and only the rows it marks are searched for their edges.
fn scan_canvas(canvas: &[u32], width: usize, row_marks: &mut Vec<u32>) -> CanvasScan {
    row_marks.clear();
    row_marks.extend(canvas.chunks_exact(width).map(|row| {
        row.iter()
            .fold(0, |mark, &pixel| mark | (pixel ^ TRANSPARENT))
    }));
    // A pixel is visible when its alpha byte differs from TRANSPARENT's.
    const ALPHA: u32 = 0xFF00_0000;
    let touched = edges(
        canvas,
        width,
        row_marks,
        |mark| mark != 0,
        |pixel| pixel != TRANSPARENT,
    );
    let visible = touched.and_then(|_| {
        edges(
            canvas,
            width,
            row_marks,
            |mark| mark & ALPHA != 0,
            |pixel| (pixel ^ TRANSPARENT) & ALPHA != 0,
        )
    });
    CanvasScan { touched, visible }
}

/// Tight bounds of the pixels matching `hit`, among the rows whose mark
/// matches `row_hit`.
fn edges(
    canvas: &[u32],
    width: usize,
    row_marks: &[u32],
    row_hit: impl Fn(u32) -> bool,
    hit: impl Fn(u32) -> bool,
) -> Option<Area> {
    let y0 = row_marks.iter().position(|&mark| row_hit(mark))?;
    let y1 = row_marks.iter().rposition(|&mark| row_hit(mark))? + 1;
    let (mut x0, mut x1) = (width, 0);
    for y in y0..y1 {
        if !row_hit(row_marks[y]) {
            continue;
        }
        let row = &canvas[y * width..(y + 1) * width];
        // Only a pixel left of the current left edge can move it, and the
        // same on the right, so each search stops where the last one did.
        if let Some(x) = row[..x0].iter().position(|&pixel| hit(pixel)) {
            x0 = x;
        }
        if let Some(x) = row[x1..].iter().rposition(|&pixel| hit(pixel)) {
            x1 = x1 + x + 1;
        }
    }
    Some(Area { x0, x1, y0, y1 })
}

impl FrameSource for CsriSource {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn frame_count(&self) -> u64 {
        self.frame_count
    }

    fn read_frame(&mut self, index: u64) -> Result<Frame> {
        if index >= self.frame_count {
            return Err(CoreError::FrameSource(format!(
                "frame {index} is past the end ({} frames)",
                self.frame_count
            )));
        }
        self.draw(index);
        let (pixels, bounds) = self.convert();
        Ok(Frame::new(self.width, self.height, PixelFormat::Bgra, pixels)?.with_bounds(bounds))
    }

    /// [`masksub_pixel`] returns all zeros for a fully transparent pixel and a
    /// non-zero alpha for every other one (a carry out of red only adds alpha
    /// bits), so no transparent pixel ever has RGB left in it.
    fn transparent_pixels_are_zero(&self) -> bool {
        true
    }

    fn recycle_frame(&mut self, frame: Frame) {
        self.spare = Some((frame.pixels, frame.bounds));
    }

    fn with_frame<T, F>(&mut self, index: u64, consume: F) -> Result<T>
    where
        F: FnOnce(FrameView<'_>) -> Result<T>,
    {
        let frame = self.read_frame(index)?;
        let result = consume(frame.view());
        self.recycle_frame(frame);
        result
    }
}

impl Drop for CsriSource {
    fn drop(&mut self) {
        if !self.instance.is_null() {
            // SAFETY: the instance came from csri_open_mem and is closed once.
            unsafe { (self.close)(self.instance) };
            self.instance = ptr::null_mut();
        }
    }
}

unsafe fn symbol<T: Copy>(library: &Library, name: &[u8]) -> Result<T> {
    // SAFETY: forwarded; the caller supplies the correct type for `name`.
    let value = unsafe { library.get::<T>(name) }.map_err(|error| {
        CoreError::FrameSource(format!(
            "CSRI plugin lacks {}: {error}",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        ))
    })?;
    Ok(*value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_is_single_precision_like_upstream() {
        let fps = masksub_fps(24000, 1001);
        assert_eq!(masksub_timestamp(24, fps), 10_010_000);

        // Frame 1680 starts exactly at 70.07 s. Exact arithmetic puts it on
        // 70070 ms; the float falls 32 units short, RTS truncates that to
        // 70069 ms, and a line starting at 0:01:10.07 therefore begins on the
        // next frame -- which is what bdnify's output shows.
        let exact: i64 = 700_700_000;
        let float = masksub_timestamp(1680, fps);
        assert_eq!(float, exact - 32);
        assert_eq!(float / 10_000, 70_069);
        assert_eq!(exact / 10_000, 70_070);
    }

    #[test]
    fn masksub_pixel_matches_alphablt() {
        // Untouched canvas: stays Blackness' zero.
        assert_eq!(masksub_pixel(TRANSPARENT), 0);
        // Fully opaque white: invA = 0, premultiplied colour 255.
        assert_eq!(masksub_pixel(0x00FF_FFFF), 0xFFFF_FFFF);
        // Half coverage: invA 0x80 -> A = 0x7F, bd = 0x80; C = 0x40*256/128 = 0x80.
        assert_eq!(masksub_pixel(0x8040_4040), 0x7F80_8080);
        // Truncation, not rounding: 0x3F*256/128 = 126.
        assert_eq!(masksub_pixel(0x803F_3F3F) & 0xFF, 0x7E);
    }

    #[test]
    fn masksub_pixel_carries_like_upstream() {
        // invA 0xFE -> bd 2; B 2 -> 2*256/2 = 256, which carries into green.
        assert_eq!(masksub_pixel(0xFE00_0002), 0x0100_0100);
    }

    /// Deterministic canvases: transparent, with a few rectangles of visible
    /// pixels and of "touched but invisible" ones (inverted alpha 0xFF with
    /// colour left in it), which convert to zero yet must still be reset.
    fn random_canvases(width: usize, height: usize, count: usize) -> Vec<Vec<u32>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        (0..count)
            .map(|_| {
                let mut canvas = vec![TRANSPARENT; width * height];
                for _ in 0..next(4) {
                    let (w, h) = (1 + next(width / 2), 1 + next(height / 2));
                    let (x, y) = (next(width - w + 1), next(height - h + 1));
                    let invisible = next(3) == 0;
                    for row in y..y + h {
                        for column in x..x + w {
                            let colour = (next(1 << 24)) as u32;
                            let inverted_alpha = if invisible { 0xFF } else { next(0xFF) as u32 };
                            canvas[row * width + column] = inverted_alpha << 24 | colour;
                        }
                    }
                }
                canvas
            })
            .collect()
    }

    fn brute_area(canvas: &[u32], width: usize, hit: impl Fn(u32) -> bool) -> Option<Area> {
        let mut area: Option<Area> = None;
        for (index, &pixel) in canvas.iter().enumerate() {
            if hit(pixel) {
                let (x, y) = (index % width, index / width);
                area = Some(match area {
                    None => Area {
                        x0: x,
                        x1: x + 1,
                        y0: y,
                        y1: y + 1,
                    },
                    Some(a) => Area {
                        x0: a.x0.min(x),
                        x1: a.x1.max(x + 1),
                        y0: a.y0.min(y),
                        y1: a.y1.max(y + 1),
                    },
                });
            }
        }
        area
    }

    #[test]
    fn scan_finds_exact_touched_and_visible_areas() {
        let (width, height) = (37, 23);
        let mut marks = Vec::new();
        for canvas in random_canvases(width, height, 400) {
            let scan = scan_canvas(&canvas, width, &mut marks);
            assert_eq!(
                scan.touched,
                brute_area(&canvas, width, |p| p != TRANSPARENT)
            );
            assert_eq!(
                scan.visible,
                brute_area(&canvas, width, |p| p >> 24 != 0xFF)
            );
        }
    }

    /// The bounded conversion, fed the buffers the pipeline recycles, must
    /// give exactly the bytes converting every pixel gives.
    #[test]
    fn bounded_conversion_matches_converting_every_pixel() {
        let (width, height) = (41, 19);
        let mut marks = Vec::new();
        let mut recycled: Option<(Vec<u8>, Bounds)> = None;
        for canvas in random_canvases(width, height, 400) {
            let expected: Vec<u8> = canvas
                .iter()
                .flat_map(|&p| masksub_pixel(p).to_le_bytes())
                .collect();
            let scan = scan_canvas(&canvas, width, &mut marks);
            let (mut out, stale) = recycled
                .take()
                .unwrap_or_else(|| (vec![0; width * height * 4], Bounds::Empty));
            let bounds = convert_canvas(&canvas, width, scan.visible, &mut out, stale);
            assert_eq!(out, expected);
            match bounds {
                Bounds::Empty => assert!(expected.iter().all(|&b| b == 0)),
                Bounds::Tight(crop) => {
                    let area = brute_area(&canvas, width, |p| masksub_pixel(p) != 0).unwrap();
                    assert_eq!((crop.x as usize, crop.right() as usize), (area.x0, area.x1));
                    assert_eq!(
                        (crop.y as usize, crop.bottom() as usize),
                        (area.y0, area.y1)
                    );
                }
                Bounds::Unknown => panic!("the CSRI source always knows its bounds"),
            }
            recycled = Some((out, bounds));
        }
    }

    /// The table lookup is the division, for every input that matters: each
    /// channel value at every inverted alpha, in each channel's position,
    /// beside both quiet and saturated neighbours so every carry is covered.
    #[test]
    fn table_conversion_matches_masksub_pixel_exactly() {
        let quotients = masksub_quotients();
        for inverted_alpha in 0..=0xFF_u32 {
            for value in 0..=0xFF_u32 {
                for neighbours in [0, 0x00FF_FFFF, 0x0080_4020] {
                    for shift in [0, 8, 16] {
                        let rgb = (neighbours & !(0xFF << shift)) | value << shift;
                        let src = inverted_alpha << 24 | rgb;
                        assert_eq!(
                            masksub_pixel_table(src, quotients),
                            masksub_pixel(src),
                            "{src:#010x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn transparent_output_is_all_zero_bytes() {
        // What `transparent_pixels_are_zero` promises. Each channel converts on
        // its own and a carry only moves upwards, so every inverted alpha with
        // every channel value, alone and alongside saturated neighbours, covers
        // each way an output alpha of zero could arise.
        for inverted_alpha in 0..=0xFF_u32 {
            for value in 0..=0xFF_u32 {
                for rgb in [
                    value,
                    value << 8,
                    value << 16,
                    value | value << 8 | value << 16,
                    value | 0x00FF_FF00,
                    value << 16 | 0x0000_FFFF,
                ] {
                    let out = masksub_pixel(inverted_alpha << 24 | rgb);
                    if out & 0xFF00_0000 == 0 {
                        assert_eq!(out, 0, "inverted alpha {inverted_alpha:#x}, rgb {rgb:#08x}");
                    }
                }
            }
        }
    }

    #[test]
    fn frame_layout_matches_csri_h() {
        // pixfmt (4) + padding (4) + 4 pointers + 4 ptrdiff_t, on 64-bit.
        if cfg!(target_pointer_width = "64") {
            assert_eq!(std::mem::size_of::<CsriFrame>(), 8 + 32 + 32);
        }
    }
}
