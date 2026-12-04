// SPDX-License-Identifier: GPL-3.0-or-later
//! BDN+XML → 蓝光 PGS 的库入口。
//!
//! 这份封装原先作为 bdnify 的 `pgs-writer` 存在；合并后它直接落在 SUPes
//! 核心库里，编码模块只有一份，CLI 与 GUI 共用同一个实现。

use crate::{bdn, core, image, output, pgs, pgs_color, progress};

pub use crate::core::OnInfeasible;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Colour matrix used to convert RGB graphics to the YCrCb the format stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    /// Follow the document's `colorSpace` declaration when present, otherwise
    /// infer the matrix from canvas height and the rendered body white.
    Auto,
    /// SD. Default for 480/576 sources.
    Bt601,
    /// HD. Default for 720/1080 sources.
    Bt709,
    /// UHD. Default for 2160 sources.
    Bt2020,
}

impl ColorMatrix {
    /// Pick the matrix the format expects from the canvas height.
    pub fn for_height(height: u32) -> Self {
        match height {
            0..=576 => Self::Bt601,
            577..=1080 => Self::Bt709,
            _ => Self::Bt2020,
        }
    }

    /// Resolve `Auto` against the document being encoded when no content
    /// probe is involved.
    ///
    /// Deliberately keyed off the parsed document rather than anything the
    /// caller tracks separately: the stream's matrix has to match the canvas
    /// the stream actually declares, and a caller passing, say, the source
    /// subtitle's authoring resolution would silently pick BT.601 for an HD
    /// document and shift every saturated colour.
    fn resolve(self, declared_height: u32) -> Self {
        match self {
            Self::Auto => Self::for_height(declared_height),
            other => other,
        }
    }

    fn to_internal(self) -> image::ColorMatrix {
        match self {
            // Resolved before this point; BT.709 is the safe HD default.
            Self::Auto | Self::Bt709 => image::ColorMatrix::Bt709,
            Self::Bt601 => image::ColorMatrix::Bt601,
            Self::Bt2020 => image::ColorMatrix::Bt2020,
        }
    }
}

/// Which streams to produce, and therefore which compliance mode applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Targets {
    /// `.sup` only, relaxed timing. For MKV/tsMuxeR.
    SupOnly,
    /// `.pes` + `.mui` only, strict timing.
    PesOnly,
    /// Both, strict timing. For Blu-ray authoring.
    SupAndPes,
}

impl Targets {
    const fn wants_sup(self) -> bool {
        matches!(self, Self::SupOnly | Self::SupAndPes)
    }
    const fn wants_pes(self) -> bool {
        matches!(self, Self::PesOnly | Self::SupAndPes)
    }
    /// Upstream's rule: anything that emits PES must be shaped strictly,
    /// because that is what the authoring importer validates.
    const fn strict(self) -> bool {
        self.wants_pes()
    }
}

/// Encoder inputs. `bdn_xml` must already exist on disk.
#[derive(Debug, Clone)]
pub struct EncodeRequest {
    /// Published BDN XML document. Its directory supplies the PNG graphics.
    pub bdn_xml: PathBuf,
    /// Stem for the generated streams; extensions are appended per target.
    pub output_stem: PathBuf,
    pub targets: Targets,
    pub color_matrix: ColorMatrix,
    /// Seconds between forced redraws; `0.0` disables.
    pub redraw_period: f64,
    /// Worker threads; `0` selects automatically.
    pub threads: usize,
    /// What to do when a display set cannot fit the PG decoder model.
    /// `Drop` matches SUPes' default and keeps authoring output importable.
    pub on_infeasible: OnInfeasible,
}

/// What the encoder produced, and what the compliance pass thought of it.
#[derive(Debug, Clone, Default)]
pub struct EncodeOutcome {
    pub sup: Option<PathBuf>,
    pub pes: Option<PathBuf>,
    pub mui: Option<PathBuf>,
    pub epochs: usize,
    /// True when the compliance pass raised no error-severity issue.
    pub compliant: bool,
    /// Whether strict shaping was applied.
    pub strict: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Average bitrate and 1-second peak bitrate from the PG transfer-load model.
    pub average_bitrate: f64,
    pub peak_bitrate: f64,
    /// Minimum sustained rate needed to deliver every segment on time through
    /// the format's 1 MiB encoded-data buffer. This is the hardware-transfer
    /// pressure figure SUPes compares against retail-disc envelopes.
    pub required_bitrate: f64,
}

/// Turn on the encoder's own progress reporting.
///
/// The encoder already reports progress — a per-event pre-analysis pass over
/// the whole document, then the epoch work — through the `progress` module. We
/// were never switching it on, so [`encode`] ran completely silent: on a long
/// subtitle that is several minutes in which the XML and every PNG are already
/// on disk and the front end has nothing left to show, which reads exactly like
/// "finished" (or worse, "hung").
///
/// `json` picks the wire format: line-delimited JSON on stderr for a front end,
/// a terminal progress bar for a person. Both go to stderr, so our own JSON
/// protocol on stdout is untouched.
///
/// Call once per process; it also installs the `log` bridge.
pub fn install_progress(json: bool) {
    let mode = if json {
        progress::ProgressMode::Json
    } else {
        progress::ProgressMode::Bar
    };
    progress::init(mode, log::LevelFilter::Info);
}

/// Encode a published BDN document into the requested Blu-ray streams.
/// Reject a redraw period the encoder cannot use.
///
/// Exposed separately so a caller can validate up front rather than after a
/// long render has already run.
pub fn validate_redraw_period(period: f64) -> Result<()> {
    if period < 0.0 || !period.is_finite() {
        bail!("--pgs-redraw-period must be a finite, non-negative number of seconds");
    }
    if period > 0.0 && period < 1.0 {
        bail!("--pgs-redraw-period {period}s is too small; use 5-10 seconds, or 0 to disable");
    }
    Ok(())
}

pub fn encode(request: &EncodeRequest) -> Result<EncodeOutcome> {
    validate_redraw_period(request.redraw_period)?;
    let document = bdn::BdnDocument::parse(&request.bdn_xml)
        .with_context(|| format!("cannot parse {}", request.bdn_xml.display()))?;
    if document.events.is_empty() {
        bail!(
            "{} declares no usable event; nothing to encode",
            request.bdn_xml.display()
        );
    }
    let (width, height) = (document.format.width as u16, document.format.height as u16);

    // A `colorSpace` the document itself declares wins over the height/HDR
    // inference for `auto`; an explicit request always wins over both. The
    // inference mirrors SUPes: UHD subtitle planes are often still 1080 lines,
    // so body-white sampling decides HDR versus SDR when the document does not
    // annotate its intent.
    let color_matrix = match request.color_matrix {
        ColorMatrix::Auto => document.color_space.unwrap_or_else(|| {
            let probe = (document.format.height > 576)
                .then(|| sample_white_probe(&document, request.threads))
                .flatten();
            let hdr = document.format.height >= 2160 || probe.as_ref().is_some_and(probe_looks_hdr);
            auto_matrix(document.format.height, hdr)
        }),
        explicit => explicit.resolve(document.format.height).to_internal(),
    };
    let config = core::EpochEncoderConfig {
        color_matrix,
        redraw_period: request.redraw_period,
        threads: request.threads,
        strict: request.targets.strict(),
        on_infeasible: request.on_infeasible,
    };
    let epochs = core::encode_document(&document, &config).context("PGS encoding failed")?;

    let report = pgs::compliance::full_compliance_check(&epochs, width, height, document.fps);
    let mut outcome = EncodeOutcome {
        epochs: epochs.len(),
        compliant: report.is_compliant,
        strict: config.strict,
        ..EncodeOutcome::default()
    };
    for issue in &report.issues {
        match issue.severity {
            pgs::compliance::IssueSeverity::Error => outcome.errors.push(issue.message.clone()),
            pgs::compliance::IssueSeverity::Warning => outcome.warnings.push(issue.message.clone()),
        }
    }
    if let Some(transfer) = report.transfer.as_ref() {
        outcome.average_bitrate = transfer.average_bitrate;
        outcome.peak_bitrate = transfer.peak_1s_bitrate;
        outcome.required_bitrate = transfer.required_rate;
    }

    let base = strip_xml_extension(&request.output_stem);
    if request.targets.wants_sup() {
        let path = append_extension(&base, "sup");
        output::SupWriter::write(&path, &epochs)
            .with_context(|| format!("cannot write {}", path.display()))?;
        outcome.sup = Some(path);
    }
    if request.targets.wants_pes() {
        let pes = append_extension(&base, "pes");
        // ScenariStream names the index after the stream it indexes:
        // `001HDR.pes` pairs with `001HDR.pes.mui`. An importer looks for
        // exactly that name, so this is a compliance rule, not a preference.
        let mui = append_extension(&pes, "mui");
        output::PesMuiWriter::write(&pes, &mui, &epochs)
            .with_context(|| format!("cannot write {}", pes.display()))?;
        outcome.pes = Some(pes);
        outcome.mui = Some(mui);
    }
    Ok(outcome)
}

/// Pick the matrix SUPes would infer for an unannotated document.
fn auto_matrix(height: u32, hdr: bool) -> image::ColorMatrix {
    if height <= 576 {
        image::ColorMatrix::Bt601
    } else if hdr {
        image::ColorMatrix::Bt2020
    } else {
        image::ColorMatrix::Bt709
    }
}

/// Whether the sampled body text looks like an HDR/PQ signal. Unreliable
/// samples conservatively count as SDR, matching SUPes.
fn probe_looks_hdr(probe: &pgs_color::white::WhiteProbe) -> bool {
    probe.looks_hdr().unwrap_or(false)
}

/// Sample roughly 200 unique PNGs and measure their neutral body white. Bad or
/// missing files produce no inference here; the encoder itself reports those
/// files when it actually decodes the events.
fn sample_white_probe(
    document: &bdn::BdnDocument,
    threads: usize,
) -> Option<pgs_color::white::WhiteProbe> {
    let mut unique = std::collections::BTreeMap::new();
    for graphic in document
        .events
        .iter()
        .flat_map(|event| event.graphics.iter())
    {
        unique
            .entry(graphic.png_path.clone())
            .or_insert_with(|| document.base_dir.join(&graphic.png_path));
    }
    let all: Vec<PathBuf> = unique.into_values().collect();
    if all.is_empty() {
        return None;
    }
    let step = (all.len() / 200).max(1);
    let sample: Vec<PathBuf> = all.into_iter().step_by(step).collect();
    probe_pngs(&sample, threads).ok()
}

fn probe_pngs(paths: &[PathBuf], threads: usize) -> Result<pgs_color::white::WhiteProbe> {
    if paths.is_empty() {
        return Ok(pgs_color::white::WhiteProbe::default());
    }
    let workers = if threads == 0 {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    } else {
        threads
    }
    .max(1);
    let per = paths.len().div_ceil(workers).max(1);
    let parts: Vec<Result<pgs_color::white::WhiteProbe>> = std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .chunks(per)
            .map(|chunk| {
                scope.spawn(move || -> Result<pgs_color::white::WhiteProbe> {
                    let mut probe = pgs_color::white::WhiteProbe::default();
                    for path in chunk {
                        let image = ::image::open(path)
                            .with_context(|| format!("cannot read image {}", path.display()))?
                            .to_rgba8();
                        for pixel in image.pixels() {
                            probe.add_rgba8(pixel.0);
                        }
                    }
                    Ok(probe)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("white-probe worker panicked")))
            })
            .collect()
    });
    let mut all = pgs_color::white::WhiteProbe::default();
    for part in parts {
        all.merge(&part?);
    }
    Ok(all)
}

/// Drop a trailing `.xml`, leaving every other dot in the name alone.
///
/// Appending rather than replacing matters: `movie.chs.xml` and
/// `movie.eng.xml` must not both collapse onto `movie.sup`.
fn strip_xml_extension(path: &Path) -> PathBuf {
    let is_xml = path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("xml"));
    if is_xml {
        path.with_extension("")
    } else {
        path.to_path_buf()
    }
}

/// Append `.<extension>`, preserving any extension already present.
fn append_extension(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraw_period_rejects_values_the_encoder_cannot_use() {
        assert!(validate_redraw_period(0.0).is_ok());
        assert!(validate_redraw_period(5.0).is_ok());
        assert!(validate_redraw_period(0.5).is_err());
        assert!(validate_redraw_period(-1.0).is_err());
        assert!(validate_redraw_period(f64::NAN).is_err());
    }

    #[test]
    fn only_pes_targets_request_strict_shaping() {
        assert!(!Targets::SupOnly.strict());
        assert!(Targets::PesOnly.strict());
        assert!(Targets::SupAndPes.strict());
    }

    #[test]
    fn targets_select_the_right_streams() {
        assert!(Targets::SupOnly.wants_sup() && !Targets::SupOnly.wants_pes());
        assert!(!Targets::PesOnly.wants_sup() && Targets::PesOnly.wants_pes());
        assert!(Targets::SupAndPes.wants_sup() && Targets::SupAndPes.wants_pes());
    }

    #[test]
    fn colour_matrix_follows_the_canvas_height() {
        assert_eq!(ColorMatrix::for_height(480), ColorMatrix::Bt601);
        assert_eq!(ColorMatrix::for_height(576), ColorMatrix::Bt601);
        assert_eq!(ColorMatrix::for_height(720), ColorMatrix::Bt709);
        assert_eq!(ColorMatrix::for_height(1080), ColorMatrix::Bt709);
        assert_eq!(ColorMatrix::for_height(2160), ColorMatrix::Bt2020);
    }

    /// A language suffix is part of the base name, not an extension to
    /// replace, or two tracks would overwrite each other's streams.
    #[test]
    fn language_suffixes_survive_stream_naming() {
        let base = strip_xml_extension(Path::new("out/movie.chs.xml"));
        assert_eq!(base, PathBuf::from("out/movie.chs"));
        assert_eq!(
            append_extension(&base, "sup"),
            PathBuf::from("out/movie.chs.sup")
        );
        assert_ne!(
            append_extension(&strip_xml_extension(Path::new("out/movie.eng.xml")), "sup"),
            append_extension(&base, "sup")
        );
    }

    /// ScenariStream pairs `NAME.pes` with `NAME.pes.mui`.
    #[test]
    fn mui_is_named_after_the_pes_stream() {
        let base = strip_xml_extension(Path::new("out/001HDR.xml"));
        let pes = append_extension(&base, "pes");
        assert_eq!(pes, PathBuf::from("out/001HDR.pes"));
        assert_eq!(
            append_extension(&pes, "mui"),
            PathBuf::from("out/001HDR.pes.mui")
        );
    }

    #[test]
    fn a_stem_without_xml_keeps_its_whole_name() {
        assert_eq!(
            strip_xml_extension(Path::new("out/track")),
            PathBuf::from("out/track")
        );
    }
}
