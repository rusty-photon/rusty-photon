//! The night's video (docs/services/pier-cam.md § Video and § Retention).
//!
//! Once the night's dawn has stopped the capture loop, every frame of the
//! night's `frames/`, in time order, is read back from its JPEG, turned into
//! BT.709 `Y'CbCr` 4:2:0, and handed to the service's [`Encoder`],
//! `rusty_h264`'s H.264 at the constant QP `video.qp` ([`h264::H264`]), one
//! frame at a time: no more than one decoded frame is held, and the encoded
//! samples are. `muxide` muxes them, at `video.fps`, into a fast-start MP4,
//! its `moov` box ahead of its `mdat`, staged in the night's directory and
//! renamed into place as `<night>.mp4`, so a partial video is never served.
//!
//! A night with fewer than two frames has no video, and neither has a night
//! whose encode fails, which is logged at `warn!`: each is marked done in its
//! `video.json`, with the reason, so no start takes it up again. [`Videos`]
//! makes the videos one at a time on tokio's blocking pool, beside the night
//! clock and the capture loop: at start, every past night's whose video is
//! still to be made, oldest first, then each night the capture loop hands
//! over once its dawn has stopped it. Retention sweeps at start and after
//! each video.

pub mod h264;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use muxide::api::{Muxer, MuxerBuilder, MuxerError, VideoCodec};
use num_traits::ToPrimitive;
use rusty_photon_atomic_file::AtomicWrite;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::config::VideoConfig;
use crate::frames::{frame_time, FRAMES_DIR};
use crate::night::{night_dir, read_window};
use crate::retention::{self, video_file, Retention, VIDEO_MARK};
use crate::status::Board;
use crate::time::Clock;

/// The weights of R', G' and B' in BT.709's luma.
const KR: f32 = 0.2126;
const KG: f32 = 0.7152;
const KB: f32 = 0.0722;

/// How many days a night's date lies behind the present UTC date once its
/// dawn has surely passed, for a night whose `night.json` does not read. A
/// night's dawn comes before the local noon after it, which is at most two
/// days after its date's UTC midnight at any longitude, and the dawn offset
/// moves it by at most 6 h.
const SURELY_PAST: i64 = 3;

/// A frame in BT.709 `Y'CbCr` at video range, its chroma 4:2:0.
///
/// Luma runs from 16 to 235, and chroma from 16 to 240 about 128: one sample
/// of Cb and one of Cr for each 2 × 2 block of luma, their mean. Its width
/// and height are even.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// `width` × `height` luma samples, row by row.
    pub y: Vec<u8>,
    /// `width / 2` × `height / 2` samples of each colour difference.
    pub cb: Vec<u8>,
    pub cr: Vec<u8>,
}

/// One encoded picture, as the video's track holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    pub data: Vec<u8>,
    /// Whether a decoder can start at it.
    pub keyframe: bool,
}

/// The service's video encoder: what turns a night's pictures into the
/// samples of its video's one track. The service's is [`h264::H264`].
pub trait Encoder: Send + Sync + 'static {
    /// One video's encoding.
    type Stream: EncodeStream;

    /// The codec of its samples, as the muxer names it.
    const CODEC: VideoCodec;

    /// An encoding of `width` × `height` pictures, both even, at `video`'s
    /// frame rate and quantiser.
    ///
    /// # Errors
    ///
    /// A message when the encoder cannot encode such pictures.
    fn start(
        &self,
        width: usize,
        height: usize,
        video: VideoConfig,
    ) -> Result<Self::Stream, String>;
}

/// One video's encoding: its pictures in, in time order, and its samples
/// out, in decode order, one for each picture.
pub trait EncodeStream {
    /// Encode `picture`: the samples it completes, which may be none while
    /// the encoder holds pictures back.
    ///
    /// # Errors
    ///
    /// A message when the picture does not encode.
    fn encode(&mut self, picture: Picture) -> Result<Vec<Sample>, String>;

    /// The samples of the pictures still held.
    ///
    /// # Errors
    ///
    /// A message when they do not encode.
    fn finish(self) -> Result<Vec<Sample>, String>;
}

/// `n` less one when it is odd.
const fn even(n: usize) -> usize {
    n & !1
}

/// Y' of R'G'B', each from 0 to 1.
fn luma([red, green, blue]: [f32; 3]) -> f32 {
    KR.mul_add(red, KG.mul_add(green, KB * blue))
}

/// Eight-bit R'G'B' from 0 to 1.
fn unit(pixel: [u8; 3]) -> [f32; 3] {
    pixel.map(|value| f32::from(value) / 255.0)
}

/// A luma from 0 to 1 at video range.
fn video_luma(luma: f32) -> u8 {
    219.0_f32
        .mul_add(luma, 16.0)
        .round()
        .clamp(0.0, 255.0)
        .to_u8()
        .unwrap_or(u8::MAX)
}

/// A colour difference from −0.5 to 0.5 at video range.
fn video_chroma(difference: f32) -> u8 {
    224.0_f32
        .mul_add(difference, 128.0)
        .round()
        .clamp(0.0, 255.0)
        .to_u8()
        .unwrap_or(u8::MAX)
}

/// The picture of eight-bit R'G'B' pixels, `width` × `height` of them.
///
/// The pixels run row by row; an odd last column or row is dropped. `None`
/// when the pixels do not fill the frame or no pixel is left.
#[must_use]
pub fn from_rgb(rgb: &[u8], width: usize, height: usize) -> Option<Picture> {
    let row = width.checked_mul(3)?;
    let (out_width, out_height) = (even(width), even(height));
    if out_width == 0 || out_height == 0 || rgb.len() < row.checked_mul(height)? {
        return None;
    }
    let mut y = Vec::with_capacity(out_width.checked_mul(out_height)?);
    let chroma = (out_width / 2).checked_mul(out_height / 2)?;
    let (mut cb, mut cr) = (Vec::with_capacity(chroma), Vec::with_capacity(chroma));
    // Two rows at a time, two pixels across: each 2 × 2 block gives its four
    // luma samples and the mean of its four colour differences.
    let mut bottom_luma = Vec::with_capacity(out_width);
    for rows in rgb.chunks_exact(row.checked_mul(2)?).take(out_height / 2) {
        let (top, bottom) = rows.split_at(row);
        bottom_luma.clear();
        let (top, bottom) = (top.as_chunks::<6>().0, bottom.as_chunks::<6>().0);
        for (&[r0, g0, b0, r1, g1, b1], &[r2, g2, b2, r3, g3, b3]) in top.iter().zip(bottom) {
            let pixels = [[r0, g0, b0], [r1, g1, b1], [r2, g2, b2], [r3, g3, b3]].map(unit);
            let lumas = pixels.map(luma);
            let [top_left, top_right, bottom_left, bottom_right] = lumas.map(video_luma);
            y.extend([top_left, top_right]);
            bottom_luma.extend([bottom_left, bottom_right]);
            let (blue, red) = pixels.iter().zip(lumas).fold(
                (0.0_f32, 0.0_f32),
                |(blue, red), (&[r, _, b], value)| {
                    (blue + (b - value) / 1.8556, red + (r - value) / 1.5748)
                },
            );
            cb.push(video_chroma(blue / 4.0));
            cr.push(video_chroma(red / 4.0));
        }
        y.extend_from_slice(&bottom_luma);
    }
    Some(Picture {
        width: out_width,
        height: out_height,
        y,
        cb,
        cr,
    })
}

/// The picture of eight-bit grey pixels: their luma, and neutral chroma.
///
/// The `width` × `height` pixels run row by row; an odd last column or row is
/// dropped. `None` when the pixels do not fill the frame or no pixel is left.
#[must_use]
pub fn from_grey(grey: &[u8], width: usize, height: usize) -> Option<Picture> {
    let (out_width, out_height) = (even(width), even(height));
    if out_width == 0 || out_height == 0 || grey.len() < width.checked_mul(height)? {
        return None;
    }
    let y = grey
        .chunks_exact(width)
        .take(out_height)
        .flat_map(|row| row.iter().take(out_width))
        .map(|value| video_luma(f32::from(*value) / 255.0))
        .collect();
    let chroma = (out_width / 2).checked_mul(out_height / 2)?;
    Some(Picture {
        width: out_width,
        height: out_height,
        y,
        cb: vec![128; chroma],
        cr: vec![128; chroma],
    })
}

/// The frame at `path`, read back from its JPEG: a grey JPEG gives its
/// luma, with neutral chroma.
///
/// # Errors
///
/// A message when the file does not read or does not decode.
pub fn read_frame(path: &Path) -> Result<Picture, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("it does not read: {e}"))?;
    let mut decoder = JpegDecoder::new(ZCursor::new(&bytes));
    decoder
        .decode_headers()
        .map_err(|e| format!("it is not a JPEG: {e}"))?;
    let grey = decoder.input_colorspace() == Some(ColorSpace::Luma);
    let out = if grey {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    decoder.set_options(DecoderOptions::default().jpeg_set_out_colorspace(out));
    let pixels = decoder
        .decode()
        .map_err(|e| format!("it does not decode: {e}"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| "it has no size".to_owned())?;
    let picture = if grey {
        from_grey(&pixels, width, height)
    } else {
        from_rgb(&pixels, width, height)
    };
    picture.ok_or_else(|| format!("its {width} × {height} pixels make no picture"))
}

/// The frames of the night whose directory is `night_dir`, in time order:
/// the files of its `frames/` named as a frame is.
///
/// # Errors
///
/// The I/O error of reading `frames/`; a night with no `frames/` has none.
pub fn frames(night_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(night_dir.join(FRAMES_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name().to_str().and_then(frame_time).is_some()
        {
            files.push(entry.path());
        }
    }
    // The names sort in time order.
    files.sort();
    Ok(files)
}

/// A video made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made {
    /// The frames it holds.
    pub frames: u32,
    /// The night's frames left out of it: those that do not read, or whose
    /// size is not its first frame's.
    pub left_out: usize,
    /// The MP4's size.
    pub bytes: u64,
}

/// Why a night has no video.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unmade {
    /// The night has fewer than two frames.
    #[error("the night has {0} frame(s), and a video needs at least two")]
    TooFew(usize),
    /// The video failed in a way another try meets again; the reason.
    #[error("{0}")]
    Failed(String),
    /// Listing the night's frames, or writing its video, failed, as on a
    /// full disk; the reason. Another try may not meet it, so the night is
    /// left for the next pass.
    #[error("{0}")]
    Unwritten(String),
    /// The service stopped first; the next start makes it.
    #[error("the service stopped before the video was made")]
    Stopped,
}

impl From<std::io::Error> for Unmade {
    fn from(error: std::io::Error) -> Self {
        Self::Unwritten(format!("writing the video failed: {error}"))
    }
}

/// The muxer's `error` in `what`: its I/O error as the video unwritten,
/// any other as the video failed.
fn muxing(error: MuxerError, what: &str) -> Unmade {
    match error {
        MuxerError::Io(error) => Unmade::Unwritten(format!("{what}: {error}")),
        error => Unmade::Failed(format!("{what}: {error}")),
    }
}

/// Write the video of `files`, a night's frames in time order, to `path`.
///
/// The frames are encoded by `encoder` as `video` says. The video is staged
/// beside `path` and renamed into place once it is whole; a failure, and a
/// stop, leave nothing.
///
/// # Errors
///
/// [`Unmade::Failed`] when the night has fewer than two frames that read,
/// or the encode or the mux fails, [`Unmade::Unwritten`] when writing the
/// video fails, and [`Unmade::Stopped`] when `stop` is cancelled first.
pub fn write<E: Encoder>(
    encoder: &E,
    path: &Path,
    files: &[PathBuf],
    video: VideoConfig,
    stop: &CancellationToken,
) -> Result<Made, Unmade> {
    let mut made = None;
    AtomicWrite::new().write_with(path, |out| {
        made = Some(mux(encoder, files, video, stop, out)?);
        Ok::<(), Unmade>(())
    })?;
    // The write calls the closure before it renames the video into place.
    made.ok_or_else(|| Unmade::Failed("the video was never encoded".to_owned()))
}

/// Whether `stop` is cancelled.
fn stopped(stop: &CancellationToken) -> Result<(), Unmade> {
    if stop.is_cancelled() {
        Err(Unmade::Stopped)
    } else {
        Ok(())
    }
}

/// Mux `samples` into `muxer` at `fps`, the next of them the video's
/// `written`th frame.
fn put<W: Write>(
    muxer: &mut Muxer<W>,
    fps: u32,
    written: &mut u32,
    samples: Vec<Sample>,
) -> Result<(), Unmade> {
    for sample in samples {
        let pts = f64::from(*written) / f64::from(fps);
        muxer
            .write_video(pts, &sample.data, sample.keyframe)
            .map_err(|e| muxing(e, &format!("muxing frame {written} failed")))?;
        *written = written.saturating_add(1);
    }
    Ok(())
}

/// The night's video of `files` muxed into `out`.
fn mux<E: Encoder>(
    encoder: &E,
    files: &[PathBuf],
    video: VideoConfig,
    stop: &CancellationToken,
    out: &mut dyn Write,
) -> Result<Made, Unmade> {
    let fps = video.fps.get();
    let mut left_out = 0_usize;
    let mut leave_out = |file: &Path, reason: &str| {
        left_out = left_out.saturating_add(1);
        debug!(file = %file.display(), reason, "a frame is left out of the night's video");
    };
    let mut rest = files.iter();
    // The first frame that reads sets the video's size.
    let first = loop {
        stopped(stop)?;
        let Some(file) = rest.next() else {
            return Err(Unmade::Failed(format!(
                "none of the night's {} frames reads",
                files.len()
            )));
        };
        match read_frame(file) {
            Ok(picture) => break picture,
            Err(reason) => leave_out(file, &reason),
        }
    };
    let (width, height) = (first.width, first.height);
    let (Ok(track_width), Ok(track_height)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err(Unmade::Failed(format!(
            "a frame of {width} × {height} is too large"
        )));
    };
    let mut stream = encoder
        .start(width, height, video)
        .map_err(Unmade::Failed)?;
    let mut muxer = MuxerBuilder::new(out)
        .video(E::CODEC, track_width, track_height, f64::from(fps))
        .with_fast_start(true)
        .build()
        .map_err(|e| muxing(e, "the muxer refused the video"))?;
    let mut written = 0_u32;
    let samples = stream.encode(first).map_err(Unmade::Failed)?;
    put(&mut muxer, fps, &mut written, samples)?;
    for file in rest {
        stopped(stop)?;
        let picture = match read_frame(file) {
            Ok(picture) if (picture.width, picture.height) == (width, height) => picture,
            Ok(picture) => {
                leave_out(
                    file,
                    &format!(
                        "its {} × {} is not the video's {width} × {height}",
                        picture.width, picture.height
                    ),
                );
                continue;
            }
            Err(reason) => {
                leave_out(file, &reason);
                continue;
            }
        };
        let samples = stream.encode(picture).map_err(Unmade::Failed)?;
        put(&mut muxer, fps, &mut written, samples)?;
    }
    let samples = stream.finish().map_err(Unmade::Failed)?;
    put(&mut muxer, fps, &mut written, samples)?;
    if written < 2 {
        return Err(Unmade::Failed(format!(
            "{written} of the night's {} frames read, and a video needs at least two",
            files.len()
        )));
    }
    let stats = muxer
        .finish_with_stats()
        .map_err(|e| muxing(e, "finishing the MP4 failed"))?;
    Ok(Made {
        frames: written,
        left_out,
        bytes: stats.bytes_written,
    })
}

/// What a night's `video.json` holds: why the night has no video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub reason: String,
}

/// Mark the night whose directory is `night_dir` done without a video, for
/// `reason`.
///
/// # Errors
///
/// The serialization or I/O error.
pub fn write_mark(night_dir: &Path, reason: &str) -> std::io::Result<()> {
    let mark = Mark {
        reason: reason.to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&mark).map_err(std::io::Error::other)?;
    rusty_photon_atomic_file::write(&night_dir.join(VIDEO_MARK), &bytes)
}

/// What [`Videos`] is made of.
pub struct VideosParts<E, K> {
    pub encoder: E,
    pub data_dir: PathBuf,
    pub video: VideoConfig,
    pub retention: Retention,
    pub board: Board,
    pub clock: K,
}

/// The nights' videos, made one at a time.
pub struct Videos<E, K> {
    encoder: Arc<E>,
    data_dir: PathBuf,
    video: VideoConfig,
    retention: Retention,
    board: Board,
    clock: K,
    /// The nights the capture loop hands over at their dawn.
    ended: mpsc::UnboundedReceiver<Date>,
}

impl<E: Encoder, K: Clock> Videos<E, K> {
    /// The videos of the nights under `data_dir`, and where the capture loop
    /// hands over each night once its dawn has stopped it.
    #[must_use]
    pub fn new(parts: VideosParts<E, K>) -> (Self, mpsc::UnboundedSender<Date>) {
        let VideosParts {
            encoder,
            data_dir,
            video,
            retention,
            board,
            clock,
        } = parts;
        let (sender, ended) = mpsc::unbounded_channel();
        (
            Self {
                encoder: Arc::new(encoder),
                data_dir,
                video,
                retention,
                board,
                clock,
                ended,
            },
            sender,
        )
    }

    /// Run until `stop`: retention, and every past night's video still to be
    /// made, at start; then the video of each night handed over. A video in
    /// the making when `stop` comes is left for the next start.
    pub async fn run(mut self, stop: CancellationToken) {
        self.retention.sweep(self.clock.now()).await;
        self.pass(None, &stop).await;
        loop {
            let ended = tokio::select! {
                () = stop.cancelled() => break,
                ended = self.ended.recv() => ended,
            };
            let Some(ended) = ended else {
                debug!("the capture loop has ended; no night is handed over any more");
                break;
            };
            debug!(night = %ended, "the night is handed over for its video");
            self.pass(Some(ended), &stop).await;
        }
        debug!("videos stopped");
    }

    /// Make the video of `ended`, unless it is done, and of every past night
    /// with frames whose video is still to be made, oldest first.
    async fn pass(&self, ended: Option<Date>, stop: &CancellationToken) {
        for night in self.to_make(ended).await {
            if stop.is_cancelled() || self.make(night, stop).await.is_err() {
                return;
            }
        }
    }

    /// The nights whose video is to be made, oldest first: `ended`, whose
    /// directory holds no video and no mark, and every night with frames,
    /// no video and no mark whose dawn has passed. A night's directory is
    /// one retention takes for a night's.
    async fn to_make(&self, ended: Option<Date>) -> Vec<Date> {
        let data_dir = self.data_dir.clone();
        let nights = match tokio::task::spawn_blocking(move || retention::survey(&data_dir)).await {
            Ok(Ok(nights)) => nights,
            Ok(Err(error)) => {
                warn!(path = %self.data_dir.display(), %error, "data_dir does not read: no video is made until it does");
                return Vec::new();
            }
            Err(error) => {
                warn!(%error, "the survey of data_dir ended");
                return Vec::new();
            }
        };
        let now = self.clock.now();
        let mut to_make = Vec::new();
        for dir in nights {
            if dir.video_done {
                continue;
            }
            if Some(dir.night) == ended || (dir.frames && self.past(dir.night, now).await) {
                to_make.push(dir.night);
            }
        }
        to_make
    }

    /// Whether `night`'s dawn has passed at `now`, as its `night.json` says;
    /// for a `night.json` that does not read, once its date is
    /// [`SURELY_PAST`] days behind the present UTC date.
    async fn past(&self, night: Date, now: Timestamp) -> bool {
        read_window(&self.data_dir, night).await.map_or_else(
            || {
                night
                    .checked_add(Span::new().days(SURELY_PAST))
                    .is_ok_and(|date| date <= Offset::UTC.to_datetime(now).date())
            },
            |window| window.dawn <= now,
        )
    }

    /// Make `night`'s video, or mark the night done without one, and sweep.
    /// `Err` when `stop` came first.
    async fn make(&self, night: Date, stop: &CancellationToken) -> Result<(), Unmade> {
        let dir = night_dir(&self.data_dir, night);
        let listing = dir.clone();
        let files = tokio::task::spawn_blocking(move || frames(&listing))
            .await
            .map_err(|e| format!("listing the night's frames ended: {e}"))
            .and_then(|listed| listed.map_err(|e| format!("the night's frames do not read: {e}")));
        let made = match files {
            Err(reason) => Err(Unmade::Unwritten(reason)),
            Ok(files) if files.len() < 2 => Err(Unmade::TooFew(files.len())),
            Ok(files) => self.encode(night, &dir, files, stop).await,
        };
        match made {
            Ok(made) => {
                info!(
                    %night,
                    frames = made.frames,
                    bytes = made.bytes,
                    "the night's video is made"
                );
                if made.left_out > 0 {
                    warn!(
                        %night,
                        left_out = made.left_out,
                        "frames of the night that do not read, or whose size is not its first frame's, are left out of its video"
                    );
                }
            }
            Err(Unmade::Stopped) => {
                debug!(%night, "stopped before the night's video was made; the next start makes it");
                return Err(Unmade::Stopped);
            }
            Err(unmade @ Unmade::TooFew(_)) => {
                info!(%night, "the night has no video: {unmade}");
                self.mark(night, dir, unmade.to_string()).await;
            }
            Err(Unmade::Failed(reason)) => {
                warn!(%night, reason, "the night's video failed; the night is marked done without one");
                self.mark(night, dir, reason).await;
            }
            Err(Unmade::Unwritten(reason)) => {
                warn!(%night, reason, "the night's video was not written; the next dawn's videos or the next start take the night up again");
            }
        }
        self.retention.sweep(self.clock.now()).await;
        Ok(())
    }

    /// Encode `files`, the frames of `night` in its directory `dir`, into
    /// its video on the blocking pool, reporting the night as encoding
    /// meanwhile.
    async fn encode(
        &self,
        night: Date,
        dir: &Path,
        files: Vec<PathBuf>,
        stop: &CancellationToken,
    ) -> Result<Made, Unmade> {
        self.board.update(|status| status.encoding = Some(night));
        debug!(%night, frames = files.len(), "making the night's video");
        let started = Instant::now();
        let encoder = Arc::clone(&self.encoder);
        let path = dir.join(video_file(night));
        let video = self.video;
        let stop = stop.clone();
        let made = tokio::task::spawn_blocking(move || {
            write(encoder.as_ref(), &path, &files, video, &stop)
        })
        .await
        .unwrap_or_else(|error| Err(Unmade::Failed(format!("the encode ended: {error}"))));
        self.board.update(|status| status.encoding = None);
        debug!(%night, elapsed = ?started.elapsed(), "the night's encode ended");
        made
    }

    /// Write `night`'s mark, in its directory `dir`, with `reason`.
    async fn mark(&self, night: Date, dir: PathBuf, reason: String) {
        match tokio::task::spawn_blocking(move || write_mark(&dir, &reason)).await {
            Ok(Ok(())) => debug!(%night, "video.json written"),
            Ok(Err(error)) => {
                warn!(%night, %error, "cannot write video.json; the next start takes the night up again");
            }
            Err(error) => warn!(%night, %error, "writing video.json ended"),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
