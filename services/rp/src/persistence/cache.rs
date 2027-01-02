//! In-memory image cache.
//!
//! Holds the pixel buffer that `capture` already decoded so subsequent tools
//! (`measure_basic`, `measure_stars`, plugins) don't re-read and re-decode the
//! FITS file. The on-disk FITS file remains the durable source of truth — the
//! cache is strictly a hot-path optimization, with the file as fallback on
//! miss. See `docs/services/rp.md` (Image and Document Cache) for the full
//! design.
//!
//! Storage is `u16` for every consumer/prosumer astro camera (`max_adu` ≤
//! 65535); the `I32` variant holds the frames of a scientific camera whose
//! `max_adu` exceeds the 16-bit range.
//!
//! Arrays are row-major, shaped `(height, width)` and indexed `[[y, x]]`
//! — the FITS orientation `capture` transposes the Alpaca array into
//! (`docs/services/rp.md` § Capture Tool Details, "Pixel geometry"), so
//! the cached frame, the file on disk, and a disk-fallback re-read are
//! the same picture.
//!
//! Eviction is LRU with two budgets — `cache_max_mib` and `cache_max_images`
//! — whichever trips first.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ndarray::Array2;
use rp_fits::writer::Keyword;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};
use tracing::debug;

use uuid::Uuid;

use super::document::ExposureDocument;
use super::grade_cards::{self, GradeExport, HeaderStatus};
use crate::config::naming_template;

/// Pixel storage variant.
///
/// Chosen per frame from the `MaxADU` `capture` reads once the frame is
/// ready, or on a disk-fallback rehydration the one the sidecar
/// recorded: `U16` when it is at most 65535, else `I32`. It is read per
/// capture, not once per connection, because a camera can change it
/// while connected (rp.md § Storage Type Selection (u16 vs i32)).
pub enum CachedPixels {
    U16(Array2<u16>),
    I32(Array2<i32>),
}

/// Dispatch on a `&CachedPixels` and run the body once per pixel variant.
///
/// Generic image-analysis functions are statically dispatched, so the runtime
/// tag in `CachedPixels` has to be unwrapped somewhere. This macro hides the
/// two-arm match while still emitting a separate monomorphization per pixel
/// type — the body is textually duplicated by the macro expander, then the
/// compiler monomorphizes each arm with `T = u16` or `T = i32`.
///
/// Caveat: because the body is duplicated before expansion, any non-`Copy`
/// value moved by the body would only compile in one arm. Capture by reference
/// or by `Copy` value to keep both arms valid.
#[macro_export]
macro_rules! dispatch_pixels {
    ($pixels:expr, |$arr:ident| $body:expr) => {
        match $pixels {
            $crate::persistence::CachedPixels::U16(__a) => {
                let $arr = __a.view();
                $body
            }
            $crate::persistence::CachedPixels::I32(__a) => {
                let $arr = __a.view();
                $body
            }
        }
    };
}

impl CachedPixels {
    /// Memory footprint of this buffer, in bytes.
    #[must_use]
    pub fn nbytes(&self) -> usize {
        match self {
            Self::U16(a) => a.len().saturating_mul(std::mem::size_of::<u16>()),
            Self::I32(a) => a.len().saturating_mul(std::mem::size_of::<i32>()),
        }
    }

    /// Build the right pixel variant from a flat **row-major** i32 buffer
    /// (`width` pixels per row, `height` rows — FITS order) based on the
    /// camera's declared `max_adu`. Used both by capture (post-readout) and
    /// by the disk-fallback resolver. When `max_adu ≤ 65535`, narrow to
    /// `u16` clamping each pixel into `[0, max_adu]` so a buggy driver
    /// can't introduce wrap-around. Otherwise keep the i32 buffer
    /// unchanged.
    ///
    /// Returns `None` if the pixel count is not `width × height`.
    pub fn from_i32_pixels(
        pixels: Vec<i32>,
        width: usize,
        height: usize,
        max_adu: u32,
    ) -> Option<Self> {
        if u16::try_from(max_adu).is_ok() {
            let max_cached = max_adu.cast_signed();
            // Clamped into [0, max_adu] and the guard proved max_adu
            // fits u16, so the conversion cannot fail.
            let narrowed: Vec<u16> = pixels
                .into_iter()
                .map(|p| u16::try_from(p.clamp(0, max_cached)).unwrap_or(u16::MAX))
                .collect();
            Array2::from_shape_vec((height, width), narrowed)
                .ok()
                .map(Self::U16)
        } else {
            Array2::from_shape_vec((height, width), pixels)
                .ok()
                .map(Self::I32)
        }
    }

    /// Build the U16 variant directly from a flat **row-major** u16 buffer
    /// (`width` pixels per row, `height` rows). Used by the capture path
    /// when `max_adu ≤ u16::MAX` to avoid the wasted i32→u16 round trip
    /// that `from_i32_pixels` would do.
    ///
    /// Returns `None` if the pixel count is not `width × height`.
    pub fn from_u16_pixels(pixels: Vec<u16>, width: usize, height: usize) -> Option<Self> {
        Array2::from_shape_vec((height, width), pixels)
            .ok()
            .map(Self::U16)
    }
}

/// A cached image plus the metadata tools need to make sense of it.
///
/// The exposure document lives inline behind a per-entry async `RwLock` so
/// section updates (`measure_basic` writing `image_analysis`, plugins writing
/// their own sections) can mutate it without contending with any other entry.
/// `json_nbytes` is the *serialized* size of the document — the cache budget
/// includes it because `detect_stars` / `measure_stars` per-star arrays push
/// document JSON into the tens-of-KB range, which is non-negligible relative
/// to a small u16 thumbnail.
pub struct CachedImage {
    pub pixels: CachedPixels,
    pub width: u32,
    pub height: u32,
    /// Where the cache wrote or found the frame's FITS file. Section
    /// updates write the sidecar beside it; the document's own
    /// `file_path` records where the frame was written at capture
    /// (rp.md § Document Resolution).
    pub fits_path: PathBuf,
    pub max_adu: u32,
    pub document: RwLock<ExposureDocument>,
    /// Bytes returned by `serde_json::to_vec(&document)` at the last update.
    /// Updated atomically by `put_section` so the cache mutex can
    /// read it during eviction without taking the per-entry lock.
    pub json_nbytes: AtomicUsize,
}

impl CachedImage {
    /// Construct an entry, computing `json_nbytes` from the document up
    /// front. If JSON serialization fails (which would also break sidecar
    /// writes), `json_nbytes` falls back to `0` — the cache will under-bill
    /// the entry rather than refuse to insert. Surface the error elsewhere
    /// (sidecar write) so the caller can decide.
    #[must_use]
    pub fn new(
        pixels: CachedPixels,
        width: u32,
        height: u32,
        fits_path: PathBuf,
        max_adu: u32,
        document: ExposureDocument,
    ) -> Self {
        let json_nbytes = serde_json::to_vec(&document).map_or(0, |v| v.len());
        Self {
            pixels,
            width,
            height,
            fits_path,
            max_adu,
            document: RwLock::new(document),
            json_nbytes: AtomicUsize::new(json_nbytes),
        }
    }

    /// Total memory footprint counted against the cache budget: pixel bytes
    /// plus the last-known serialized document size.
    pub fn nbytes(&self) -> usize {
        self.pixels
            .nbytes()
            .saturating_add(self.json_nbytes.load(Ordering::Relaxed))
    }
}

/// A document a lookup found, with the FITS file it was confirmed against.
///
/// Consumers work on `fits_path` and the sidecar beside it, never on
/// `document.file_path`, which records where the frame was written at
/// capture, not where it is now (rp.md § Document Resolution).
#[derive(Debug, Clone)]
pub struct ResolvedDocument {
    pub document: ExposureDocument,
    pub fits_path: PathBuf,
}

/// Process-wide image cache. Cheap to clone — internally `Arc<Mutex<…>>`.
#[derive(Clone)]
pub struct ImageCache {
    inner: Arc<Mutex<CacheInner>>,
    max_bytes: usize,
    max_images: usize,
    /// Root directory to scan when an in-memory lookup misses. The
    /// disk-fallback resolver matches by the UUID-8 suffix every frame
    /// carries and confirms both files: the FITS `DOC_ID` and the
    /// sidecar's `id`.
    data_directory: PathBuf,
    /// How many directory levels below `data_directory` that scan
    /// descends — `directory_pattern`'s component count under a naming
    /// template, 0 for the flat layout — so it reaches every frame
    /// `capture` writes (rp.md § Document Resolution).
    frame_directory_depth: usize,
    /// The frames being written (rp.md § Capture Tool Details,
    /// Answering at download): a lookup of one waits for its write to
    /// end, so a caller holding a `document_id` from a capture that
    /// answered at download finds the frame.
    writing: super::writing::FramesBeingWritten,
    /// Held together by every lookup that reads a frame's files and every
    /// section update that writes one, from finding the pair to the end of
    /// the read or the write, and alone by a move of frames to other names
    /// (rp.md § Mosaics, Renaming the target's frames). So no lookup finds
    /// half a pair, and no section is written beside a name its frame has
    /// left.
    names: Arc<RwLock<()>>,
    /// Held by a grade from its look at the frame's FITS header to the end
    /// of its writes, so of two grades of one frame the document and the
    /// header keep the same one.
    grading: Arc<tokio::sync::Mutex<()>>,
}

struct CacheInner {
    images: HashMap<String, Arc<CachedImage>>,
    /// Recency: front = LRU (next to evict), back = most recently used.
    order: VecDeque<String>,
    bytes: usize,
}

impl ImageCache {
    /// `max_mib`: eviction budget in mebibytes. `max_images`: hard cap on
    /// entries — a safety net against pathological large-image streams.
    /// `data_directory`: scanned by `resolve` / `resolve_document` on a
    /// cache miss to rehydrate from disk, down to `frame_directory_depth`
    /// levels below it (the `directory_pattern` component count, or 0
    /// with no naming template). Whichever budget trips first triggers
    /// eviction.
    pub fn new(
        max_mib: usize,
        max_images: usize,
        data_directory: PathBuf,
        frame_directory_depth: usize,
    ) -> Self {
        let max_bytes = max_mib.saturating_mul(1024 * 1024);
        debug!(
            max_mib = max_mib,
            max_images = max_images,
            data_directory = %data_directory.display(),
            frame_directory_depth,
            "ImageCache constructed"
        );
        Self {
            inner: Arc::new(Mutex::new(CacheInner {
                images: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
            })),
            max_bytes,
            max_images,
            data_directory,
            frame_directory_depth,
            writing: super::writing::FramesBeingWritten::default(),
            names: Arc::default(),
            grading: Arc::default(),
        }
    }

    /// Hold every frame's name for a move of frames to other names: waits
    /// for the lookups and section updates in progress, and those that come
    /// while the guard is held wait for it. The mover calls
    /// [`forget_moved`](Self::forget_moved) before it lets go.
    pub async fn hold_names(&self) -> OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.names).write_owned().await
    }

    /// Drop the entries whose FITS file is no longer where the cache wrote
    /// or found it, so the next lookup of one finds it on disk under its new
    /// name.
    pub async fn forget_moved(&self) {
        let cached: Vec<(String, PathBuf)> = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .images
            .iter()
            .map(|(id, image)| (id.clone(), image.fits_path.clone()))
            .collect();
        let moved = tokio::task::spawn_blocking(move || {
            cached
                .into_iter()
                .filter(|(_, path)| {
                    std::fs::symlink_metadata(path)
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                })
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        for id in moved {
            self.forget(&id);
        }
    }

    /// Drop `document_id`'s entry, if it has one.
    fn forget(&self, document_id: &str) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let nbytes = inner
            .images
            .remove(document_id)
            .map_or(0, |image| image.nbytes());
        inner.bytes = inner.bytes.saturating_sub(nbytes);
        inner.order.retain(|k| k != document_id);
        drop(inner);
        debug!(document_id, "ImageCache forgot a frame that has moved");
    }

    /// The frames being written (rp.md § Capture Tool Details,
    /// Answering at download), which every lookup here waits for.
    #[must_use]
    pub const fn writing(&self) -> &super::writing::FramesBeingWritten {
        &self.writing
    }

    /// Insert an image under `document_id`. Replaces any existing entry for
    /// that id. Evicts LRU entries until both budgets are satisfied.
    pub fn insert(&self, document_id: &str, image: CachedImage) {
        let nbytes = image.nbytes();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(prev) = inner.images.remove(document_id) {
            inner.bytes = inner.bytes.saturating_sub(prev.nbytes());
            inner.order.retain(|k| k != document_id);
        }

        inner.images.insert(document_id.to_owned(), Arc::new(image));
        inner.order.push_back(document_id.to_owned());
        inner.bytes = inner.bytes.saturating_add(nbytes);

        debug!(
            document_id = %document_id,
            nbytes = nbytes,
            cache_bytes = inner.bytes,
            cache_count = inner.images.len(),
            "ImageCache inserted"
        );

        self.evict_locked(&mut inner);
    }

    /// In-memory lookup only. Returns the cached image for `document_id`
    /// if present, marking it most-recently-used. `None` on miss — for
    /// disk fallback use [`resolve`](Self::resolve).
    #[must_use]
    pub fn get(&self, document_id: &str) -> Option<Arc<CachedImage>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let image = inner.images.get(document_id).cloned()?;
        inner.order.retain(|k| k != document_id);
        inner.order.push_back(document_id.to_string());
        drop(inner);
        Some(image)
    }

    /// Resolve `document_id` to a cache entry, with on-disk rehydration
    /// on miss. On cache hit returns immediately. On miss scans
    /// `data_directory` for filenames whose suffix matches the
    /// document's UUID-8, confirms the candidate by both of its files
    /// (the FITS `DOC_ID` and the sidecar's `id` must both name the
    /// document; a FITS file without a readable `DOC_ID` is refused),
    /// reads both files, populates the cache as MRU, and returns the
    /// rehydrated entry. `None` when no candidate matches or the
    /// sidecar's `max_adu` is `null` (the cache cannot represent an
    /// image whose pixel type is unknown — callers fall back to
    /// `resolve_document` + direct FITS read for that rare case).
    pub async fn resolve(&self, document_id: &str) -> Option<Arc<CachedImage>> {
        self.writing.wait_for_document(document_id).await;
        let _names = self.names.read().await;
        if let Some(image) = self.get(document_id) {
            return Some(image);
        }
        debug!(document_id, "resolve: in-memory miss, scanning disk");
        let dir = self.data_directory.clone();
        let depth = self.frame_directory_depth;
        let id = document_id.to_string();
        let image =
            tokio::task::spawn_blocking(move || disk_resolve_to_cached_image(&dir, depth, &id))
                .await
                .ok()
                .flatten()?;
        self.insert(document_id, image);
        self.get(document_id)
    }

    /// Resolve `document_id` to its `ExposureDocument` and the FITS file
    /// it was confirmed against, with on-disk rehydration on miss. Same
    /// disk-scan algorithm as [`resolve`](Self::resolve) but returns the
    /// document even when the cache cannot hold the pixels (e.g. sidecar
    /// `max_adu == null`). Callers that need the raw FITS read
    /// [`ResolvedDocument::fits_path`].
    pub async fn resolve_document(&self, document_id: &str) -> Option<ResolvedDocument> {
        self.writing.wait_for_document(document_id).await;
        let _names = self.names.read().await;
        if let Some(image) = self.get(document_id) {
            let document = image.document.read().await.clone();
            return Some(ResolvedDocument {
                document,
                fits_path: image.fits_path.clone(),
            });
        }
        debug!(
            document_id,
            "resolve_document: in-memory miss, scanning disk"
        );
        let dir = self.data_directory.clone();
        let depth = self.frame_directory_depth;
        let id = document_id.to_string();
        tokio::task::spawn_blocking(move || disk_resolve_document(&dir, depth, &id))
            .await
            .ok()
            .flatten()
    }

    /// Resolve a FITS file path to its `ExposureDocument` by reading
    /// the sidecar beside it (`<base>.fits` → `<base>.json`). Used by
    /// the `plate_solve` MCP tool's `image_path` mode so the late-solve
    /// workflow (rp captures frame N → starts capture N+1 → solves
    /// frame N) can update the original sidecar without needing the
    /// document id threaded through the call site. The file may sit
    /// anywhere, inside the data directory or not (a session archived
    /// to a NAS).
    ///
    /// The pair is confirmed as a lookup by id confirms it: the FITS
    /// file's `DOC_ID` and the sidecar's `id` must name the same
    /// document. Returns `None` when the path is not a `.fits` path,
    /// the `DOC_ID` is missing or unreadable, the sidecar is missing or
    /// doesn't parse, or the sidecar holds another document's record.
    pub async fn resolve_document_by_path(&self, fits_path: &str) -> Option<ResolvedDocument> {
        let fits_path = PathBuf::from(fits_path);
        self.writing.wait_for_path(&fits_path).await;
        let _names = self.names.read().await;
        let lookup = fits_path.clone();
        let document = tokio::task::spawn_blocking(move || confirm_pair(&lookup, None))
            .await
            .ok()
            .flatten()?;
        Some(ResolvedDocument {
            document,
            fits_path,
        })
    }

    /// Write `value` into `sections[name]` on the document and persist
    /// the updated sidecar JSON atomically.
    ///
    /// **Cached entry path (the hot path).** The per-entry write lock
    /// is held across the sidecar write so concurrent updates
    /// serialize at the entry level. The sidecar is written beside the
    /// entry's [`CachedImage::fits_path`]. On sidecar-write failure the
    /// in-memory section is rolled back to its prior value, so the
    /// cached document never holds a section its sidecar lacks. The
    /// cache budget is updated only after a successful write.
    ///
    /// **Disk-fallback path.** When the cache entry is absent (post-
    /// eviction or a fresh `rp` restart), `put_section` finds the pair
    /// on disk the way [`resolve_document`](Self::resolve_document)
    /// does, applies the section update to its sidecar, and writes it
    /// back atomically beside the FITS file it found. The rare race
    /// between two concurrent fallback writers is benign because
    /// `write_sidecar_at` uses an atomic rename, so last writer wins
    /// with no torn state. The cache itself is left untouched on this
    /// path (no rehydration of pixels, no eviction budget shuffle); a
    /// subsequent `resolve(doc_id)` will pick up the new section the
    /// next time the document is hot.
    ///
    /// # Errors
    ///
    /// Returns the sidecar write's error on either path
    /// ([`ExposureDocument::write_sidecar_at`]); additionally
    /// [`crate::error::RpError::Imaging`] if the FITS path is not a
    /// `.fits` path, and on the disk-fallback path if the document
    /// cannot be found on disk or the blocking scan task fails to join.
    pub async fn put_section(
        &self,
        document_id: &str,
        name: &str,
        value: serde_json::Value,
    ) -> crate::error::Result<()> {
        self.writing.wait_for_document(document_id).await;
        let _names = self.names.read().await;
        if let Some(image) = self.get(document_id) {
            return self
                .put_section_cached(image, document_id, name, value, None)
                .await
                .map(|_| ());
        }
        debug!(
            document_id, section = %name,
            "put_section: cache miss, attempting disk fallback"
        );
        self.put_section_disk_fallback(document_id, name, value, None)
            .await
            .map(|_| ())
    }

    /// Write `value` into `sections[name]` as [`put_section`](Self::put_section)
    /// does, but only while the section still holds `current`, what the
    /// caller wrote there. Whether it did.
    ///
    /// # Errors
    ///
    /// As [`put_section`](Self::put_section).
    pub async fn replace_section(
        &self,
        document_id: &str,
        name: &str,
        current: &serde_json::Value,
        value: serde_json::Value,
    ) -> crate::error::Result<bool> {
        self.writing.wait_for_document(document_id).await;
        let _names = self.names.read().await;
        match self.get(document_id) {
            Some(image) => {
                self.put_section_cached(image, document_id, name, value, Some(current))
                    .await
            }
            None => {
                self.put_section_disk_fallback(document_id, name, value, Some(current))
                    .await
            }
        }
    }

    /// Write `value` into `sections[name]` of the sidecar beside
    /// `resolved`'s FITS file, without looking the document up again,
    /// so the section lands in the pair the caller worked on and not
    /// in another copy of the same frame. When the cache holds that
    /// same file, the entry is updated along with its sidecar, as
    /// [`put_section`](Self::put_section) does. Otherwise the pair is
    /// read and confirmed again at write time rather than written from
    /// `resolved`'s copy of the record, so a section another writer
    /// added in the meantime survives.
    ///
    /// # Errors
    ///
    /// As [`put_section`](Self::put_section), and
    /// [`crate::error::RpError::Imaging`] if the pair no longer confirms
    /// `resolved`'s document.
    pub async fn put_section_at(
        &self,
        resolved: &ResolvedDocument,
        name: &str,
        value: serde_json::Value,
    ) -> crate::error::Result<()> {
        let _names = self.names.read().await;
        self.put_section_beside(resolved, name, value).await
    }

    /// Store a frame's grade: `section`, with the [`HeaderStatus`] as its
    /// `fits_header`, as section `name` of `resolved`'s document, and
    /// `export` in the cards of the frame's FITS header. The status the
    /// document holds.
    ///
    /// The document is written first and is never behind the header. Where
    /// the header is to change, the document calls it behind until the
    /// write is on the disk, so whatever breaks off in between leaves a
    /// header that a later grade writes. A header that carries the grade
    /// already, or cannot take one, costs one write of the document and
    /// none of the FITS file.
    ///
    /// # Errors
    ///
    /// As [`put_section_at`](Self::put_section_at); the header is as it was
    /// then. A header that is not written is no error.
    pub async fn put_grade(
        &self,
        resolved: &ResolvedDocument,
        name: &str,
        section: &serde_json::Map<String, serde_json::Value>,
        export: &GradeExport,
    ) -> crate::error::Result<HeaderStatus> {
        let with = |status: HeaderStatus| {
            let mut section = section.clone();
            section.insert(grade_cards::HEADER_STATUS.to_owned(), status.name().into());
            serde_json::Value::Object(section)
        };
        let on_header = |work: fn(&Path, &str, &[Keyword]) -> HeaderStatus| {
            let fits_path = resolved.fits_path.clone();
            let (id, cards) = (resolved.document.id.clone(), export.cards());
            tokio::task::spawn_blocking(move || work(&fits_path, &id, &cards))
        };
        let _names = self.names.read().await;
        let _grading = self.grading.lock().await;
        let found = on_header(grade_cards::compare)
            .await
            .unwrap_or(HeaderStatus::Behind);
        self.put_section_beside(resolved, name, with(found)).await?;
        if found != HeaderStatus::Behind {
            return Ok(found);
        }
        let written = on_header(grade_cards::overwrite)
            .await
            .unwrap_or(HeaderStatus::Behind);
        if written == HeaderStatus::Behind {
            return Ok(written);
        }
        let stored = self.put_section_beside(resolved, name, with(written)).await;
        // The header has the grade and the document says it has not, which
        // the next grade sets right.
        let stored =
            stored.inspect_err(|e| debug!(error = %e, "the header's status was not stored"));
        Ok(stored.map_or(HeaderStatus::Behind, |()| written))
    }

    /// As [`put_section_at`](Self::put_section_at), for a caller that holds
    /// the frames' names.
    async fn put_section_beside(
        &self,
        resolved: &ResolvedDocument,
        name: &str,
        value: serde_json::Value,
    ) -> crate::error::Result<()> {
        let document_id = resolved.document.id.as_str();
        if let Some(image) = self.get(document_id) {
            if same_file(&image.fits_path, &resolved.fits_path).await {
                return self
                    .put_section_cached(image, document_id, name, value, None)
                    .await
                    .map(|_| ());
            }
        }
        let fits_path = resolved.fits_path.clone();
        let id = document_id.to_string();
        let document = tokio::task::spawn_blocking(move || confirm_pair(&fits_path, Some(&id)))
            .await
            .map_err(|e| {
                crate::error::RpError::Imaging(format!("put_section_at: join error: {e}"))
            })?
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!(
                    "{} no longer holds document {document_id}",
                    resolved.fits_path.display()
                ))
            })?;
        write_section_beside(&resolved.fits_path, document, name, value).await
    }

    /// `Ok(false)`, and nothing written, when the section does not hold
    /// the value `replacing` names.
    async fn put_section_cached(
        &self,
        image: Arc<CachedImage>,
        document_id: &str,
        name: &str,
        value: serde_json::Value,
        replacing: Option<&serde_json::Value>,
    ) -> crate::error::Result<bool> {
        let sidecar_path = sidecar_path_beside(&image.fits_path)?;
        let mut doc = image.document.write().await;
        if !holds(&doc, name, replacing) {
            return Ok(false);
        }
        let prior = doc.sections.insert(name.to_string(), value);
        match doc.write_sidecar_at(&sidecar_path).await {
            Ok(()) => {
                let new_json_bytes = serde_json::to_vec(&*doc).map_or(0, |v| v.len());
                let old_json_bytes = image.json_nbytes.swap(new_json_bytes, Ordering::Relaxed);
                drop(doc);
                self.adjust_bytes(
                    i64::try_from(new_json_bytes)
                        .unwrap_or(i64::MAX)
                        .saturating_sub(i64::try_from(old_json_bytes).unwrap_or(i64::MAX)),
                );
                debug!(
                    document_id = %document_id,
                    section = %name,
                    new_json_bytes,
                    old_json_bytes,
                    "ImageCache put_section (cached)"
                );
                Ok(true)
            }
            Err(e) => {
                match prior {
                    Some(v) => {
                        doc.sections.insert(name.to_string(), v);
                    }
                    None => {
                        doc.sections.remove(name);
                    }
                }
                drop(doc);
                Err(e)
            }
        }
    }

    /// As [`Self::put_section_cached`], on the pair on disk.
    async fn put_section_disk_fallback(
        &self,
        document_id: &str,
        name: &str,
        value: serde_json::Value,
        replacing: Option<&serde_json::Value>,
    ) -> crate::error::Result<bool> {
        // Same disk-scan path resolve_document uses on miss: locate
        // the pair by UUID-8 filename suffix and confirm both files.
        let dir = self.data_directory.clone();
        let depth = self.frame_directory_depth;
        let id = document_id.to_string();
        let resolved = tokio::task::spawn_blocking(move || disk_resolve_document(&dir, depth, &id))
            .await
            .map_err(|e| {
                crate::error::RpError::Imaging(format!(
                    "disk-fallback put_section: join error: {e}"
                ))
            })?
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {document_id}"))
            })?;
        if !holds(&resolved.document, name, replacing) {
            return Ok(false);
        }
        write_section_beside(&resolved.fits_path, resolved.document, name, value).await?;
        Ok(true)
    }

    /// Apply a signed delta to the running cache `bytes` total under the
    /// cache mutex, then run eviction so the budget stays honored after
    /// document growth.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "eviction runs under the same lock acquisition as the budget update; the guard is handed to evict_locked"
    )]
    fn adjust_bytes(&self, delta: i64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let magnitude = usize::try_from(delta.unsigned_abs()).unwrap_or(usize::MAX);
        if delta >= 0 {
            inner.bytes = inner.bytes.saturating_add(magnitude);
        } else {
            inner.bytes = inner.bytes.saturating_sub(magnitude);
        }
        self.evict_locked(&mut inner);
    }

    /// Number of entries currently in the cache.
    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .images
            .len()
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total bytes currently held.
    #[cfg(test)]
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bytes
    }

    fn evict_locked(&self, inner: &mut CacheInner) {
        while inner.bytes > self.max_bytes || inner.images.len() > self.max_images {
            let Some(key) = inner.order.pop_front() else {
                break;
            };
            if let Some(evicted) = inner.images.remove(&key) {
                inner.bytes = inner.bytes.saturating_sub(evicted.nbytes());
                debug!(
                    document_id = %key,
                    cache_bytes = inner.bytes,
                    cache_count = inner.images.len(),
                    "ImageCache evicted"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Disk-fallback resolution helpers
// ---------------------------------------------------------------------------

/// Find candidate FITS files whose name carries the document's UUID-8
/// (rp.md § Document Resolution): `dir` itself plus every directory
/// down to `depth` levels below it, each level searched on the way —
/// a `frame_type`-less capture sits flat in `dir` while a templated
/// frame sits `directory_pattern`-deep, and frames from an earlier,
/// shallower pattern stay reachable too. The prefilter is
/// [`naming_template::frame_name_carries_uuid8`], exact at the suffix
/// so the set the caller then disambiguates by FITS `DOC_ID` stays
/// small.
fn find_candidates_by_suffix(dir: &Path, depth: usize, full_uuid: &str) -> Vec<PathBuf> {
    // Only a UUID names a document — every id `capture` mints is one —
    // so anything else is a miss here, before the first `read_dir`,
    // rather than after a walk of the whole tree. The HTTP route
    // accepts any path segment, so a typo (or a hostile id) must cost
    // nothing.
    let Ok(document) = Uuid::parse_str(full_uuid) else {
        return Vec::new();
    };
    let uuid8 = naming_template::uuid8_of(&document);
    let uuid8 = uuid8.as_str();
    let mut out: Vec<PathBuf> = Vec::new();
    let mut frontier = vec![dir.to_path_buf()];
    for level in 0..=depth {
        let mut next = Vec::new();
        for current in frontier {
            let entries = match std::fs::read_dir(&current) {
                Ok(e) => e,
                Err(e) => {
                    debug!(
                        dir = %current.display(),
                        error = %e,
                        "find_candidates_by_suffix: read_dir failed"
                    );
                    continue;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if naming_template::frame_name_carries_uuid8(&name, uuid8) {
                    out.push(entry.path());
                } else if level < depth && entry.file_type().is_ok_and(|t| t.is_dir()) {
                    next.push(entry.path());
                }
            }
        }
        frontier = next;
    }
    out.sort();
    debug!(
        ?dir,
        depth,
        full_uuid,
        candidate_count = out.len(),
        "find_candidates_by_suffix"
    );
    out
}

/// Confirm the pair at `fits_path`: the FITS file's `DOC_ID` confirms
/// the pixels and the `id` of the sidecar beside it confirms the record,
/// so both must name the same document, and `wanted` when it is given.
/// A FITS file whose `DOC_ID` is missing or cannot be read (the file is
/// unreadable, its header corrupt, the card not a string) is refused:
/// nothing confirms its pixels (rp.md § Ground rules, rule 1). Returns
/// the parsed record on a match.
fn confirm_pair(fits_path: &Path, wanted: Option<&str>) -> Option<ExposureDocument> {
    let sidecar_path = ExposureDocument::sidecar_path_for(fits_path)?;
    let doc_id = match super::fits::read_fits_doc_id(fits_path) {
        Ok(Some(doc_id)) => doc_id,
        Ok(None) => {
            debug!(?fits_path, "confirm_pair: FITS has no DOC_ID, refused");
            return None;
        }
        Err(e) => {
            debug!(?fits_path, error = %e, "confirm_pair: DOC_ID unreadable, refused");
            return None;
        }
    };
    if wanted.is_some_and(|wanted| wanted != doc_id) {
        // Another document's frame sharing the UUID-8 suffix.
        debug!(
            ?fits_path,
            doc_id, "confirm_pair: DOC_ID names another document"
        );
        return None;
    }
    let document = match ExposureDocument::read_sidecar_sync(&sidecar_path) {
        Ok(document) => document,
        Err(e) => {
            debug!(?sidecar_path, error = %e, "confirm_pair: sidecar unreadable");
            return None;
        }
    };
    if document.id != doc_id {
        debug!(
            ?sidecar_path,
            sidecar_id = %document.id,
            doc_id,
            "confirm_pair: sidecar holds another document's record"
        );
        return None;
    }
    Some(document)
}

/// The sidecar path beside `fits_path`, or an error naming the path when
/// it is not a `.fits` path.
fn sidecar_path_beside(fits_path: &Path) -> crate::error::Result<PathBuf> {
    ExposureDocument::sidecar_path_for(fits_path).ok_or_else(|| {
        crate::error::RpError::Imaging(format!(
            "cannot derive sidecar path: not a .fits path: {}",
            fits_path.display()
        ))
    })
}

/// Whether `document`'s section `name` holds `current`; `true` when no
/// value is asked for.
fn holds(document: &ExposureDocument, name: &str, current: Option<&serde_json::Value>) -> bool {
    current.is_none_or(|current| {
        document
            .sections
            .get(name)
            .is_some_and(|section| section == current)
    })
}

/// Set `sections[name]` on `document` and write it to the sidecar beside
/// `fits_path`.
async fn write_section_beside(
    fits_path: &Path,
    mut document: ExposureDocument,
    name: &str,
    value: serde_json::Value,
) -> crate::error::Result<()> {
    let sidecar_path = sidecar_path_beside(fits_path)?;
    document.sections.insert(name.to_string(), value);
    document.write_sidecar_at(&sidecar_path).await?;
    debug!(
        document_id = %document.id,
        section = %name,
        sidecar_path = %sidecar_path.display(),
        "ImageCache put_section (on disk)"
    );
    Ok(())
}

/// Whether `a` and `b` name the same file: the same path, or paths that
/// resolve to the same file.
async fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (a, b) = (a.to_path_buf(), b.to_path_buf());
    tokio::task::spawn_blocking(move || {
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    })
    .await
    .unwrap_or(false)
}

/// Disk-resolve to a full `CachedImage`. Returns `None` when the
/// sidecar's `max_adu` is `null` (the cache cannot represent it) or
/// when no candidate matches.
fn disk_resolve_to_cached_image(dir: &Path, depth: usize, full_uuid: &str) -> Option<CachedImage> {
    for fits_path in find_candidates_by_suffix(dir, depth, full_uuid) {
        let Some(doc) = confirm_pair(&fits_path, Some(full_uuid)) else {
            continue;
        };
        let Some(max_adu) = doc.max_adu else {
            debug!(
                full_uuid,
                "disk_resolve: sidecar max_adu is null, declining cache insert"
            );
            return None;
        };
        let (pixels, width, height) = match super::fits::read_fits_pixels(&fits_path) {
            Ok(t) => t,
            Err(e) => {
                debug!(?fits_path, error = %e, "disk_resolve: FITS read failed");
                continue;
            }
        };
        // `CachedImage` reports these dimensions in the Alpaca
        // `ImageBytes` header, so they stop being buffer lengths here.
        // Checked before the narrowing pass below, which would otherwise
        // walk a frame this candidate is about to be dropped for.
        let (Ok(wire_w), Ok(wire_h)) = (u32::try_from(width), u32::try_from(height)) else {
            debug!(
                ?fits_path,
                width, height, "disk_resolve: frame too large for the ImageBytes header"
            );
            continue;
        };
        let cp = CachedPixels::from_i32_pixels(pixels, width, height, max_adu)?;
        return Some(CachedImage::new(
            cp, wire_w, wire_h, fits_path, max_adu, doc,
        ));
    }
    None
}

/// Disk-resolve to the `ExposureDocument` and the FITS file it was
/// confirmed against, without reading pixels. Used when callers need
/// only the document — e.g. routes' `GET /api/documents/{id}` — or the
/// file, for a FITS that the cache can't represent (`max_adu == null`).
fn disk_resolve_document(dir: &Path, depth: usize, full_uuid: &str) -> Option<ResolvedDocument> {
    find_candidates_by_suffix(dir, depth, full_uuid)
        .into_iter()
        .find_map(|fits_path| {
            confirm_pair(&fits_path, Some(full_uuid)).map(|document| ResolvedDocument {
                document,
                fits_path,
            })
        })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
// Slicing a literal UUID down to its 8-char disk key. There is no
// `allow-string-slice-in-tests` knob, so the exemption is scoped here.
#[allow(clippy::string_slice)]
mod tests {
    use super::*;
    use ndarray::Array2;
    use serde_json::Map;

    /// Minimal dummy document. Tests that exercise byte-budget accounting
    /// pair this with `json_nbytes = 0` so they stay focused on pixel
    /// bytes and don't depend on serde formatting choices.
    fn dummy_document(id: &str) -> ExposureDocument {
        ExposureDocument {
            binning: None,
            target: None,
            frame_type: None,
            id: id.to_string(),
            captured_at: "2026-04-30T00:00:00Z".to_string(),
            file_path: format!("/tmp/{id}.fits"),
            width: 0,
            height: 0,
            camera_id: None,
            duration: None,
            max_adu: None,
            cooler_setpoint_c: None,
            sensor_temperature_c: None,
            optics: None,
            sections: Map::new(),
            ..ExposureDocument::default()
        }
    }

    /// Pixel-only test fixture: builds a `CachedImage` with a dummy
    /// document but accounts zero JSON bytes, isolating byte-budget tests
    /// from the actual serialized doc size.
    fn u16_image(side: usize, fill: u16) -> CachedImage {
        let pixels = CachedPixels::U16(Array2::from_elem((side, side), fill));
        CachedImage {
            pixels,
            width: side as u32,
            height: side as u32,
            fits_path: PathBuf::from(format!("/tmp/{side}.fits")),
            max_adu: 65535,
            document: RwLock::new(dummy_document("doc")),
            json_nbytes: AtomicUsize::new(0),
        }
    }

    fn i32_image(side: usize, fill: i32) -> CachedImage {
        let pixels = CachedPixels::I32(Array2::from_elem((side, side), fill));
        CachedImage {
            pixels,
            width: side as u32,
            height: side as u32,
            fits_path: PathBuf::from(format!("/tmp/{side}.fits")),
            max_adu: 1 << 20,
            document: RwLock::new(dummy_document("doc")),
            json_nbytes: AtomicUsize::new(0),
        }
    }

    #[test]
    fn insert_and_get_round_trip() {
        let cache = ImageCache::new(100, 10, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-1", u16_image(4, 42));

        let got = cache.get("doc-1").unwrap();
        assert_eq!(got.width, 4);
        assert_eq!(got.height, 4);
        assert_eq!(got.max_adu, 65535);
        match &got.pixels {
            CachedPixels::U16(arr) => assert_eq!(arr[[0, 0]], 42),
            CachedPixels::I32(_) => panic!("expected u16 variant"),
        }
    }

    #[test]
    fn miss_returns_none() {
        let cache = ImageCache::new(100, 10, PathBuf::from("/nonexistent"), 0);
        assert!(cache.get("nope").is_none());
    }

    #[test]
    fn is_empty_tracks_population() {
        let cache = ImageCache::new(100, 10, PathBuf::from("/nonexistent"), 0);
        assert!(cache.is_empty());
        cache.insert("doc-1", u16_image(4, 0));
        assert!(!cache.is_empty());
    }

    #[test]
    fn replacing_same_id_does_not_double_count_bytes() {
        let cache = ImageCache::new(100, 10, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-1", u16_image(4, 1));
        let bytes_after_first = cache.bytes();
        cache.insert("doc-1", u16_image(4, 2));
        assert_eq!(cache.bytes(), bytes_after_first);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn evicts_when_image_count_exceeds_cap() {
        let cache = ImageCache::new(1024, 2, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-1", u16_image(2, 1));
        cache.insert("doc-2", u16_image(2, 2));
        cache.insert("doc-3", u16_image(2, 3));
        assert_eq!(cache.len(), 2);
        assert!(cache.get("doc-1").is_none());
        assert!(cache.get("doc-2").is_some());
        assert!(cache.get("doc-3").is_some());
    }

    #[test]
    fn evicts_when_byte_budget_exceeded() {
        // Budget: 1 MiB. Each 1024x1024 u16 = 2 MiB → only one fits.
        let cache = ImageCache::new(1, 100, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-1", u16_image(512, 1)); // 0.5 MiB
        cache.insert("doc-2", u16_image(512, 2)); // 0.5 MiB total 1 MiB
        assert_eq!(cache.len(), 2);
        cache.insert("doc-3", u16_image(512, 3)); // pushes over
        assert!(
            cache.get("doc-1").is_none(),
            "doc-1 should have been evicted"
        );
        assert!(cache.get("doc-2").is_some());
        assert!(cache.get("doc-3").is_some());
    }

    #[test]
    fn get_promotes_to_most_recently_used() {
        let cache = ImageCache::new(1024, 2, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-1", u16_image(2, 1));
        cache.insert("doc-2", u16_image(2, 2));
        // Touch doc-1 to make it MRU.
        let _ = cache.get("doc-1");
        cache.insert("doc-3", u16_image(2, 3));
        // doc-2 should now be the LRU and evicted.
        assert!(cache.get("doc-2").is_none());
        assert!(cache.get("doc-1").is_some());
        assert!(cache.get("doc-3").is_some());
    }

    #[test]
    fn i32_variant_round_trips() {
        let cache = ImageCache::new(100, 10, PathBuf::from("/nonexistent"), 0);
        cache.insert("doc-i", i32_image(4, 100_000));
        let got = cache.get("doc-i").unwrap();
        match &got.pixels {
            CachedPixels::I32(arr) => assert_eq!(arr[[0, 0]], 100_000),
            CachedPixels::U16(_) => panic!("expected i32 variant"),
        }
        assert_eq!(got.max_adu, 1 << 20);
    }

    #[test]
    fn nbytes_accounts_for_pixel_size() {
        let u16_img = u16_image(10, 0);
        let i32_img = i32_image(10, 0);
        assert_eq!(u16_img.pixels.nbytes(), 100 * 2);
        assert_eq!(i32_img.pixels.nbytes(), 100 * 4);
    }

    #[test]
    fn cached_image_new_includes_serialized_doc_in_nbytes() {
        // Pins the contract that `CachedImage::new` accounts for the
        // serialized document size: `put_section` adjusts the running
        // cache budget by the change from it after a mutation.
        let pixels = CachedPixels::U16(Array2::from_elem((4, 4), 0u16));
        let pixel_bytes = pixels.nbytes();
        let doc = dummy_document("550e8400-e29b-41d4-a716-446655440000");
        let expected_json_bytes = serde_json::to_vec(&doc).unwrap().len();
        let img = CachedImage::new(pixels, 4, 4, PathBuf::from("/tmp/x.fits"), 65535, doc);
        assert_eq!(img.json_nbytes.load(Ordering::Relaxed), expected_json_bytes);
        assert_eq!(img.nbytes(), pixel_bytes + expected_json_bytes);
    }

    #[tokio::test]
    async fn cached_image_new_round_trips_document() {
        let doc = dummy_document("doc-1");
        let pixels = CachedPixels::U16(Array2::from_elem((2, 2), 0u16));
        let img = CachedImage::new(pixels, 2, 2, PathBuf::from("/tmp/x.fits"), 65535, doc);
        let read = img.document.read().await;
        assert_eq!(read.id, "doc-1");
    }

    // ---------------------------------------------------------------
    // Disk-fallback resolution tests
    // ---------------------------------------------------------------

    /// Write a complete FITS+sidecar pair into `dir` and return the full
    /// document UUID. The sidecar carries `max_adu = Some(65535)` by
    /// default so `disk_resolve` can pick the U16 cache variant.
    async fn write_disk_pair(
        dir: &Path,
        doc_uuid: &str,
        pixels: &[u16],
        width: usize,
        height: usize,
    ) -> String {
        let uuid8 = &doc_uuid[..8];
        let fits_path = dir.join(format!("{uuid8}.fits"));
        let sidecar_path = dir.join(format!("{uuid8}.json"));
        crate::persistence::write_fits_u16(&fits_path, pixels, width, height, doc_uuid, &[])
            .await
            .unwrap();
        let mut doc = dummy_document(doc_uuid);
        doc.file_path = fits_path.to_string_lossy().into_owned();
        doc.width = u32::try_from(width).unwrap();
        doc.height = u32::try_from(height).unwrap();
        doc.max_adu = Some(65535);
        let body = serde_json::to_vec(&doc).unwrap();
        std::fs::write(&sidecar_path, body).unwrap();
        doc_uuid.to_string()
    }

    /// The flat path `write_disk_pair` puts `doc_uuid`'s FITS file at.
    fn flat_fits_path(dir: &Path, doc_uuid: &str) -> PathBuf {
        dir.join(format!("{}.fits", &doc_uuid[..8]))
    }

    /// Write `doc` as the sidecar beside `fits_path`.
    fn write_sidecar_beside(fits_path: &Path, doc: &ExposureDocument) {
        std::fs::write(
            ExposureDocument::sidecar_path_for(fits_path).unwrap(),
            serde_json::to_vec(doc).unwrap(),
        )
        .unwrap();
    }

    /// Read back the sidecar beside `fits_path`.
    fn read_sidecar_beside(fits_path: &Path) -> ExposureDocument {
        ExposureDocument::read_sidecar_sync(&ExposureDocument::sidecar_path_for(fits_path).unwrap())
            .unwrap()
    }

    #[tokio::test]
    async fn resolve_hits_disk_after_eviction() {
        // Capture-equivalent: write FITS+sidecar to disk, no in-memory
        // entry. resolve() must rehydrate from disk and a follow-up
        // get() must be an in-memory hit (no second disk scan).
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "11111111-1111-1111-1111-111111111111";
        write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);

        // Cold lookup: disk fallback fires.
        let image = cache.resolve(doc_uuid).await.expect("disk resolve");
        assert_eq!(image.width, 2);
        assert_eq!(image.height, 2);
        assert_eq!(image.max_adu, 65535);

        // Hot lookup: same entry, no disk roundtrip needed.
        let again = cache.get(doc_uuid).expect("in-memory hit after rehydrate");
        assert!(Arc::ptr_eq(&image, &again));
    }

    /// A frame moved to another name is found there again: its entry goes,
    /// and the others stay.
    #[tokio::test]
    async fn forget_moved_drops_the_entries_whose_files_have_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (moved, kept) = (
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
        );
        for doc_uuid in [moved, kept] {
            write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        }
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 1);
        let kept_image = cache.resolve(kept).await.unwrap();
        let old = cache.resolve(moved).await.unwrap().fits_path.clone();
        let bytes = cache.bytes();
        let new = dir.path().join("panel").join(old.file_name().unwrap());
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        for extension in ["fits", "json"] {
            std::fs::rename(old.with_extension(extension), new.with_extension(extension)).unwrap();
        }

        cache.forget_moved().await;

        assert!(cache.get(moved).is_none());
        assert!(Arc::ptr_eq(&cache.get(kept).unwrap(), &kept_image));
        assert_eq!(cache.bytes(), kept_image.nbytes());
        assert_eq!(cache.resolve(moved).await.unwrap().fits_path, new);
        assert_eq!(cache.bytes(), bytes);
    }

    /// A lookup, or a section written beside the frame it found, does not
    /// fall between a move's renames.
    #[tokio::test]
    async fn lookups_and_section_updates_wait_for_a_move_of_frames() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "11111111-1111-1111-1111-111111111111";
        write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        let path = flat_fits_path(dir.path(), doc_uuid);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let resolved = cache.resolve_document(doc_uuid).await.unwrap();

        // One at a time: two section writers beside each other on the disk
        // path leave the last one's section.
        for step in 0..6 {
            let moving = cache.hold_names().await;
            let (cache, resolved) = (cache.clone(), resolved.clone());
            let path = path.to_string_lossy().into_owned();
            let waiting = tokio::spawn(async move {
                let section = serde_json::json!({ "step": step });
                match step {
                    0 => cache.put_section(doc_uuid, "a", section).await.ok(),
                    1 => cache.put_section_at(&resolved, "b", section).await.ok(),
                    2 => cache.resolve_document_by_path(&path).await.map(|_| ()),
                    3 => cache.resolve_document(doc_uuid).await.map(|_| ()),
                    4 => {
                        let current = serde_json::json!({ "step": 0 });
                        cache
                            .replace_section(doc_uuid, "a", &current, section)
                            .await
                            .ok()
                            .filter(|replaced| *replaced)
                            .map(|_| ())
                    }
                    _ => cache.resolve(doc_uuid).await.map(|_| ()),
                }
                .unwrap();
            });
            for _ in 0..20 {
                assert!(!waiting.is_finished(), "step {step} ran during a move");
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            drop(moving);
            waiting.await.unwrap();
        }
        let sections = read_sidecar_beside(&path).sections;
        assert!(
            sections.contains_key("a") && sections.contains_key("b"),
            "{sections:?}"
        );
    }

    /// The disk fallback rebuilds the frame in the cache's row-major
    /// orientation: a 3-wide × 2-high FITS comes back as a `(2, 3)`
    /// array indexed `[[y, x]]`, matching what `capture` inserts.
    #[tokio::test]
    async fn resolve_from_disk_keeps_the_row_major_orientation() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "22222222-2222-2222-2222-222222222222";
        // Row 0: 1 2 3; row 1: 4 5 6.
        write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4, 5, 6], 3, 2).await;
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);

        let image = cache.resolve(doc_uuid).await.expect("disk resolve");
        assert_eq!((image.width, image.height), (3, 2));
        match &image.pixels {
            CachedPixels::U16(arr) => {
                assert_eq!(arr.dim(), (2, 3), "(height, width)");
                assert_eq!(arr[[0, 2]], 3, "y=0, x=2");
                assert_eq!(arr[[1, 0]], 4, "y=1, x=0");
            }
            CachedPixels::I32(_) => panic!("expected u16 variant"),
        }
    }

    /// `from_*_pixels` take `width, height` and shape the array
    /// `(height, width)`; a buffer that is not `width × height` is refused.
    #[test]
    fn from_pixels_shape_height_by_width() {
        let u = CachedPixels::from_u16_pixels(vec![1, 2, 3, 4, 5, 6], 3, 2).unwrap();
        let CachedPixels::U16(arr) = u else {
            panic!("expected u16 variant")
        };
        assert_eq!(arr.dim(), (2, 3));
        assert_eq!(arr[[1, 2]], 6, "y=1, x=2");

        let i = CachedPixels::from_i32_pixels(vec![1, 2, 3, 4, 5, 6], 3, 2, 1 << 20).unwrap();
        let CachedPixels::I32(arr) = i else {
            panic!("expected i32 variant")
        };
        assert_eq!(arr.dim(), (2, 3));
        assert_eq!(arr[[1, 0]], 4, "y=1, x=0");

        assert!(CachedPixels::from_u16_pixels(vec![1, 2, 3], 3, 2).is_none());
        assert!(CachedPixels::from_i32_pixels(vec![1, 2, 3], 3, 2, 65535).is_none());
    }

    #[tokio::test]
    async fn resolve_returns_none_when_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(cache
            .resolve("00000000-0000-0000-0000-000000000000")
            .await
            .is_none());
    }

    #[tokio::test]
    async fn resolve_handles_ghost_match() {
        // Two FITS+sidecar pairs whose first 8 hex chars are identical
        // but full UUIDs differ. The suffix prefilter returns both;
        // DOC_ID disambiguation must select the requested one.
        let dir = tempfile::tempdir().unwrap();
        let target_uuid = "deadbeef-1111-1111-1111-111111111111";
        let ghost_uuid = "deadbeef-2222-2222-2222-222222222222";
        // Both share the uuid8 "deadbeef". Two flat captures would both
        // be `deadbeef.fits`, which one directory cannot hold, so the
        // ghost carries the suffix after a prefix, `_<uuid8>.fits`, as a
        // templated frame does: it sits beside the target and passes
        // the same suffix prefilter.
        let target_path = dir.path().join("deadbeef.fits");
        crate::persistence::write_fits_u16(
            &target_path,
            &[10u16, 20, 30, 40],
            2,
            2,
            target_uuid,
            &[],
        )
        .await
        .unwrap();
        let mut target_doc = dummy_document(target_uuid);
        target_doc.file_path = target_path.to_string_lossy().into_owned();
        target_doc.width = 2;
        target_doc.height = 2;
        target_doc.max_adu = Some(65535);
        std::fs::write(
            dir.path().join("deadbeef.json"),
            serde_json::to_vec(&target_doc).unwrap(),
        )
        .unwrap();

        // Ghost has the suffix `_deadbeef.fits` but a different DOC_ID.
        let ghost_path = dir.path().join("legacy_deadbeef.fits");
        crate::persistence::write_fits_u16(&ghost_path, &[99u16; 4], 2, 2, ghost_uuid, &[])
            .await
            .unwrap();
        let mut ghost_doc = dummy_document(ghost_uuid);
        ghost_doc.file_path = ghost_path.to_string_lossy().into_owned();
        ghost_doc.width = 2;
        ghost_doc.height = 2;
        ghost_doc.max_adu = Some(65535);
        std::fs::write(
            dir.path().join("legacy_deadbeef.json"),
            serde_json::to_vec(&ghost_doc).unwrap(),
        )
        .unwrap();

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let image = cache.resolve(target_uuid).await.expect("resolve target");
        // The cached pixel buffer should be the target's [10, 20, 30, 40]
        // (clamped to u16, max_adu=65535), not the ghost's 99s.
        match &image.pixels {
            CachedPixels::U16(arr) => {
                assert_eq!(
                    arr.as_slice().unwrap(),
                    &[10u16, 20, 30, 40],
                    "resolved to ghost instead of target"
                );
            }
            CachedPixels::I32(_) => panic!("expected U16 variant"),
        }
    }

    #[tokio::test]
    async fn resolve_skips_when_max_adu_unknown() {
        // Sidecar `max_adu: null` → resolve must return None even though
        // the document is on disk. Callers fall back to resolve_document
        // for the rare capture-time max_adu read failure.
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "22222222-2222-2222-2222-222222222222";
        let uuid8 = &doc_uuid[..8];
        let fits_path = dir.path().join(format!("{uuid8}.fits"));
        crate::persistence::write_fits_u16(&fits_path, &[0u16; 4], 2, 2, doc_uuid, &[])
            .await
            .unwrap();
        let mut doc = dummy_document(doc_uuid);
        doc.file_path = fits_path.to_string_lossy().into_owned();
        doc.width = 2;
        doc.height = 2;
        doc.max_adu = None;
        std::fs::write(
            dir.path().join(format!("{uuid8}.json")),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);

        assert!(cache.resolve(doc_uuid).await.is_none());
        // resolve_document still returns the doc and its file — that's
        // the escape hatch for callers that read the FITS directly.
        let resolved = cache
            .resolve_document(doc_uuid)
            .await
            .expect("resolve_document despite max_adu=null");
        assert_eq!(resolved.document.id, doc_uuid);
        assert!(resolved.document.max_adu.is_none());
        assert_eq!(resolved.fits_path, fits_path);
    }

    /// Write a 2×2 frame's sidecar for a document beside the FITS file
    /// `write_fits` produces, and check that neither lookup by id finds
    /// it, however well the sidecar matches: nothing confirms the pixels
    /// (rp.md § Ground rules, rule 1).
    async fn assert_refused_by_id(write_fits: impl FnOnce(&Path)) {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "33333333-3333-3333-3333-333333333333";
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        write_fits(&fits_path);
        let mut doc = dummy_document(doc_uuid);
        doc.file_path = fits_path.to_string_lossy().into_owned();
        doc.width = 2;
        doc.height = 2;
        doc.max_adu = Some(65535);
        write_sidecar_beside(&fits_path, &doc);

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(cache.resolve(doc_uuid).await.is_none(), "resolve");
        assert!(
            cache.resolve_document(doc_uuid).await.is_none(),
            "resolve_document"
        );
    }

    #[tokio::test]
    async fn resolve_refuses_a_fits_without_doc_id() {
        assert_refused_by_id(|path| {
            let mut file = std::fs::File::create(path).unwrap();
            rp_fits::writer::write_i32_image(&mut file, &[1i32, 2, 3, 4], 2, 2, &[]).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn resolve_refuses_a_fits_whose_doc_id_is_not_a_string() {
        use rp_fits::writer::{Keyword, KeywordValue};
        assert_refused_by_id(|path| {
            let mut file = std::fs::File::create(path).unwrap();
            let kw = [Keyword::new("DOC_ID", KeywordValue::Int(42)).unwrap()];
            rp_fits::writer::write_i32_image(&mut file, &[1i32, 2, 3, 4], 2, 2, &kw).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn resolve_refuses_a_file_that_is_not_fits() {
        assert_refused_by_id(|path| std::fs::write(path, b"not a FITS file").unwrap()).await;
    }

    /// `DOC_ID` confirms the pixels, not the record: a sidecar holding
    /// another document's record, left beside the file by a rename, is
    /// refused although the FITS file's `DOC_ID` matches.
    #[tokio::test]
    async fn resolve_refuses_a_sidecar_holding_another_documents_record() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "44444444-4444-4444-4444-444444444444";
        write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let mut other = read_sidecar_beside(&fits_path);
        other.id = "99999999-9999-9999-9999-999999999999".to_string();
        write_sidecar_beside(&fits_path, &other);

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(cache.resolve(doc_uuid).await.is_none(), "resolve");
        assert!(
            cache.resolve_document(doc_uuid).await.is_none(),
            "resolve_document"
        );
    }

    /// A lookup returns the FITS file it found. The sidecar's
    /// `file_path` records where the frame was written and is never used
    /// to locate it: here it names a directory that does not exist.
    #[tokio::test]
    async fn resolve_document_returns_the_file_it_found_not_the_recorded_path() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "55555555-5555-5555-5555-555555555555";
        write_disk_pair(dir.path(), doc_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let mut doc = read_sidecar_beside(&fits_path);
        doc.file_path = "/old/location/55555555.fits".to_string();
        write_sidecar_beside(&fits_path, &doc);

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let resolved = cache
            .resolve_document(doc_uuid)
            .await
            .expect("found where it now is");
        assert_eq!(resolved.fits_path, fits_path);
        assert_eq!(resolved.document.file_path, "/old/location/55555555.fits");
    }

    /// From the cache, a lookup returns the file the entry was written
    /// or found at, not the document's recorded `file_path`.
    #[tokio::test]
    async fn resolve_document_from_the_cache_returns_the_entrys_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let pixels = CachedPixels::U16(Array2::from_elem((2, 2), 0u16));
        let entry_path = PathBuf::from("/data/now/frame.fits");
        cache.insert(
            "doc-1",
            CachedImage::new(
                pixels,
                2,
                2,
                entry_path.clone(),
                65535,
                dummy_document("doc-1"),
            ),
        );

        let resolved = cache.resolve_document("doc-1").await.expect("cache hit");
        assert_eq!(resolved.fits_path, entry_path);
    }

    // ---------------------------------------------------------------
    // put_section rollback (sidecar-write-failure path)
    // ---------------------------------------------------------------

    /// A FITS path inside a regular file, so the sidecar write beside it
    /// fails: `create_dir_all(parent)` errors with `NotADirectory` before
    /// any I/O touches disk, so the failure is deterministic and leaves
    /// no half-written state to clean up.
    fn unwriteable_fits_path(blocker: &Path) -> PathBuf {
        blocker.join("x.fits")
    }

    #[tokio::test]
    async fn put_section_rolls_back_new_section_on_sidecar_write_failure() {
        // prior == None branch: section did not exist before the call;
        // on sidecar-write failure it must not exist after either.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();

        let pixels = CachedPixels::U16(Array2::from_elem((2, 2), 0u16));
        let image = CachedImage::new(
            pixels,
            2,
            2,
            unwriteable_fits_path(&blocker),
            65535,
            dummy_document("doc-1"),
        );
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        cache.insert("doc-1", image);

        cache
            .put_section("doc-1", "image_analysis", serde_json::json!({"hfr": 1.5}))
            .await
            .expect_err("sidecar write must fail for the test premise");

        let entry = cache.get("doc-1").unwrap();
        let after = entry.document.read().await;
        assert!(
            !after.sections.contains_key("image_analysis"),
            "new section must be rolled back when sidecar write fails"
        );
    }

    #[tokio::test]
    async fn put_section_restores_prior_value_on_sidecar_write_failure() {
        // prior == Some branch: existing section value must be restored
        // verbatim after a failed sidecar write.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();

        let prior = serde_json::json!({"hfr": 1.0, "marker": "prior"});
        let mut doc = dummy_document("doc-1");
        doc.sections
            .insert("image_analysis".to_string(), prior.clone());
        let pixels = CachedPixels::U16(Array2::from_elem((2, 2), 0u16));
        let image = CachedImage::new(pixels, 2, 2, unwriteable_fits_path(&blocker), 65535, doc);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        cache.insert("doc-1", image);

        cache
            .put_section("doc-1", "image_analysis", serde_json::json!({"hfr": 9.9}))
            .await
            .expect_err("sidecar write must fail for the test premise");

        let entry = cache.get("doc-1").unwrap();
        let after = entry.document.read().await;
        let stored = after
            .sections
            .get("image_analysis")
            .expect("prior section must still be present");
        assert_eq!(stored, &prior, "prior section value must be restored");
    }

    // The suffix prefilter itself (`frame_name_carries_uuid8`) is
    // pinned beside `frame_stem` in `config::naming_template`; these
    // cover the walk that applies it.

    /// As `write_disk_pair`, but the way a templated capture lands:
    /// under `relative_dir` below `root`, named `<base>_<uuid8>.fits`.
    async fn write_templated_pair(root: &Path, relative_dir: &str, doc_uuid: &str) -> PathBuf {
        let dir = root.join(relative_dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stem =
            naming_template::frame_stem(Some("m33_Ha_1x1_0001_2m_fpos_1_-10C"), &doc_uuid[..8]);
        let fits_path = dir.join(format!("{stem}.fits"));
        crate::persistence::write_fits_u16(&fits_path, &[1u16, 2, 3, 4], 2, 2, doc_uuid, &[])
            .await
            .unwrap();
        let mut doc = dummy_document(doc_uuid);
        doc.file_path = fits_path.to_string_lossy().into_owned();
        doc.width = 2;
        doc.height = 2;
        doc.max_adu = Some(65535);
        std::fs::write(
            ExposureDocument::sidecar_path_for(&fits_path).unwrap(),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
        fits_path
    }

    /// The resolver walks as deep as `capture` writes: a templated frame
    /// sits `directory_pattern`-deep (three levels for the documented
    /// default), and only a scan bounded to that depth finds it.
    #[tokio::test]
    async fn resolve_document_walks_to_the_frame_directory_depth() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "33333333-3333-3333-3333-333333333333";
        let fits_path = write_templated_pair(dir.path(), "m33/2026-06-02/Light", doc_uuid).await;

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 3);
        let resolved = cache
            .resolve_document(doc_uuid)
            .await
            .expect("found three levels down");
        assert_eq!(resolved.fits_path, fits_path);

        let flat_only = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(
            flat_only.resolve_document(doc_uuid).await.is_none(),
            "a flat-layout scan must not descend"
        );
    }

    /// Every level on the way down is searched, not just the last: a
    /// `frame_type`-less capture lands flat beside the templated tree,
    /// and frames from an earlier, shallower `directory_pattern` are
    /// still frames.
    #[tokio::test]
    async fn resolve_document_searches_every_level_down_to_the_depth() {
        let dir = tempfile::tempdir().unwrap();
        let flat_uuid = "44444444-4444-4444-4444-444444444444";
        write_disk_pair(dir.path(), flat_uuid, &[1u16, 2, 3, 4], 2, 2).await;
        let shallow_uuid = "55555555-5555-5555-5555-555555555555";
        write_templated_pair(dir.path(), "m33", shallow_uuid).await;

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 3);
        cache
            .resolve_document(flat_uuid)
            .await
            .expect("flat frame at the root");
        cache
            .resolve_document(shallow_uuid)
            .await
            .expect("frame one level down");
    }

    /// A directory the walk cannot read — here the root itself, gone
    /// before the first miss — is skipped, not an error: the resolver
    /// answers "not found" and leaves the reason in the log.
    #[tokio::test]
    async fn resolve_document_treats_an_unreadable_directory_as_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let vanished = dir.path().join("vanished");
        let cache = ImageCache::new(64, 4, vanished, 3);
        assert!(cache
            .resolve_document("77777777-7777-7777-7777-777777777777")
            .await
            .is_none());
    }

    /// An id that is not a UUID names no document, whatever the disk
    /// holds: the resolver answers "not found" without walking. Pinned
    /// with a file that *would* match by suffix, so a regression here
    /// shows up as a found document, not as a slower miss.
    #[tokio::test]
    async fn resolve_document_refuses_a_non_uuid_id_before_touching_disk() {
        let dir = tempfile::tempdir().unwrap();
        // Eight characters: a key sliced from the id's string, rather
        // than derived from a parsed UUID, would find the pair below,
        // and its DOC_ID would confirm it.
        let not_a_uuid = "missing1";
        write_disk_pair(dir.path(), not_a_uuid, &[1u16, 2, 3, 4], 2, 2).await;

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 3);
        assert!(cache.resolve_document(not_a_uuid).await.is_none());
        assert!(cache.resolve(not_a_uuid).await.is_none());
    }

    /// `resolve` (pixels + document) walks the same tree
    /// `resolve_document` does, and what it finds is cached.
    #[tokio::test]
    async fn resolve_rehydrates_a_templated_frame_from_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "66666666-6666-6666-6666-666666666666";
        let fits_path = write_templated_pair(dir.path(), "dark/2026-06-02/Dark", doc_uuid).await;

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 3);
        let image = cache
            .resolve(doc_uuid)
            .await
            .expect("rehydrated from three levels down");
        assert_eq!(image.fits_path, fits_path);
        assert!(
            cache.get(doc_uuid).is_some(),
            "rehydration populates the cache"
        );
    }

    // ---------------------------------------------------------------
    // resolve_document_by_path
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn resolve_document_by_path_returns_doc_for_known_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let resolved = cache
            .resolve_document_by_path(&fits_path.to_string_lossy())
            .await
            .unwrap();
        assert_eq!(resolved.document.id, doc_uuid);
        assert_eq!(resolved.fits_path, fits_path);
    }

    #[tokio::test]
    async fn resolve_document_by_path_returns_none_for_external_fits() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        // Path doesn't exist on disk and has no UUID-8 suffix; the
        // late-solve workflow's "external FITS" case.
        let result = cache
            .resolve_document_by_path("/tmp/external-no-sidecar.fits")
            .await;
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn resolve_document_by_path_returns_none_for_non_fits_path() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let result = cache.resolve_document_by_path("/tmp/no-extension").await;
        assert!(result.is_none());
    }

    /// One frame's FITS file renamed over another's: the file's `DOC_ID`
    /// names one document, the sidecar beside it another, so the file
    /// has no record and nothing may be written into that sidecar.
    #[tokio::test]
    async fn resolve_document_by_path_refuses_a_sidecar_holding_another_documents_record() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let mut other = read_sidecar_beside(&fits_path);
        other.id = "ffffffff-eeee-dddd-cccc-bbbbbbbbbbbb".to_string();
        write_sidecar_beside(&fits_path, &other);

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(cache
            .resolve_document_by_path(&fits_path.to_string_lossy())
            .await
            .is_none());
    }

    /// A FITS file without `DOC_ID` has no confirmed record, whatever the
    /// sidecar beside it says.
    #[tokio::test]
    async fn resolve_document_by_path_refuses_a_fits_without_doc_id() {
        let dir = tempfile::tempdir().unwrap();
        let fits_path = dir.path().join("frame.fits");
        let mut file = std::fs::File::create(&fits_path).unwrap();
        rp_fits::writer::write_i32_image(&mut file, &[1i32, 2, 3, 4], 2, 2, &[]).unwrap();
        drop(file);
        let mut doc = dummy_document("550e8400-e29b-41d4-a716-446655440000");
        doc.file_path = fits_path.to_string_lossy().into_owned();
        write_sidecar_beside(&fits_path, &doc);

        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert!(cache
            .resolve_document_by_path(&fits_path.to_string_lossy())
            .await
            .is_none());
    }

    /// Archive workflow: the operator copied the pair to a new place
    /// outside the data directory (e.g. a NAS). The pair still confirms,
    /// and the lookup returns the file at its new place; `file_path`
    /// keeps recording where the frame was written.
    #[tokio::test]
    async fn resolve_document_by_path_finds_a_pair_outside_the_data_directory() {
        let data = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(archive.path(), doc_uuid, &[0; 4], 2, 2).await;
        let archived = flat_fits_path(archive.path(), doc_uuid);
        let mut doc = read_sidecar_beside(&archived);
        doc.file_path = "/old/location/550e8400.fits".to_string();
        write_sidecar_beside(&archived, &doc);

        let cache = ImageCache::new(64, 4, data.path().to_path_buf(), 0);
        let resolved = cache
            .resolve_document_by_path(&archived.to_string_lossy())
            .await
            .expect("an archived pair resolves where it now is");
        assert_eq!(resolved.document.id, doc_uuid);
        assert_eq!(resolved.fits_path, archived);
        assert_eq!(resolved.document.file_path, "/old/location/550e8400.fits");
    }

    // ---------------------------------------------------------------
    // put_section disk-fallback
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn put_section_falls_back_to_disk_when_cache_misses() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        // Build a fresh cache that has *not* loaded the document.
        // This simulates the post-eviction / post-restart state the
        // late-solve workflow hits.
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        assert_eq!(cache.len(), 0);

        let payload = serde_json::json!({"ra_center": 10.6848, "solver": "test"});
        cache
            .put_section(doc_uuid, "wcs", payload.clone())
            .await
            .expect("put_section disk-fallback should succeed");

        // Cache was not rehydrated — disk fallback writes the
        // sidecar without inserting into the in-memory map.
        assert_eq!(cache.len(), 0, "disk fallback must not rehydrate the cache");

        // Verify the section landed on disk by reading the sidecar
        // back via the existing helper.
        let resolved = cache
            .resolve_document(doc_uuid)
            .await
            .expect("document still resolvable from disk");
        let stored = resolved
            .document
            .sections
            .get("wcs")
            .expect("wcs section must be present after disk-fallback write");
        assert_eq!(stored, &payload);
    }

    #[tokio::test]
    async fn put_section_disk_fallback_returns_not_found_for_unknown_id() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let err = cache
            .put_section(
                "ffffffff-eeee-dddd-cccc-bbbbbbbbbbbb",
                "wcs",
                serde_json::json!({}),
            )
            .await
            .expect_err("unknown document id should error");
        assert!(err.to_string().contains("document not found"), "got: {err}");
    }

    /// A disk-fallback section update writes the sidecar beside the FITS
    /// file the lookup found, not beside the recorded `file_path`.
    #[tokio::test]
    async fn put_section_disk_fallback_writes_beside_the_file_it_found() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let mut doc = read_sidecar_beside(&fits_path);
        doc.file_path = flat_fits_path(recorded.path(), doc_uuid)
            .to_string_lossy()
            .into_owned();
        write_sidecar_beside(&fits_path, &doc);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);

        let payload = serde_json::json!({"solver": "test"});
        cache
            .put_section(doc_uuid, "wcs", payload.clone())
            .await
            .unwrap();

        assert_eq!(read_sidecar_beside(&fits_path).sections["wcs"], payload);
        assert!(
            std::fs::read_dir(recorded.path()).unwrap().next().is_none(),
            "nothing is written at the recorded path"
        );
    }

    /// A cached entry's section update writes the sidecar beside the
    /// entry's FITS file, not beside the document's recorded `file_path`.
    #[tokio::test]
    async fn put_section_writes_beside_the_cached_entrys_file() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = tempfile::tempdir().unwrap();
        let fits_path = dir.path().join("frame.fits");
        let mut doc = dummy_document("doc-1");
        doc.file_path = recorded
            .path()
            .join("frame.fits")
            .to_string_lossy()
            .into_owned();
        let pixels = CachedPixels::U16(Array2::from_elem((2, 2), 0u16));
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        cache.insert(
            "doc-1",
            CachedImage::new(pixels, 2, 2, fits_path.clone(), 65535, doc),
        );

        let payload = serde_json::json!({"solver": "test"});
        cache
            .put_section("doc-1", "wcs", payload.clone())
            .await
            .unwrap();

        assert_eq!(read_sidecar_beside(&fits_path).sections["wcs"], payload);
        assert!(
            std::fs::read_dir(recorded.path()).unwrap().next().is_none(),
            "nothing is written at the recorded path"
        );
    }

    // ---------------------------------------------------------------
    // put_section_at: the section goes into the pair a lookup found
    // ---------------------------------------------------------------

    /// When the cache holds the resolved file, the entry is updated
    /// along with its sidecar, even for a path spelled differently.
    #[tokio::test]
    async fn put_section_at_updates_the_cached_entry_for_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let image = cache.resolve(doc_uuid).await.expect("rehydrated");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let respelled = dir
            .path()
            .join("sub")
            .join("..")
            .join(fits_path.file_name().unwrap());
        let resolved = cache
            .resolve_document_by_path(&respelled.to_string_lossy())
            .await
            .unwrap();

        let payload = serde_json::json!({"solver": "test"});
        cache
            .put_section_at(&resolved, "wcs", payload.clone())
            .await
            .unwrap();

        assert_eq!(image.document.read().await.sections["wcs"], payload);
        assert_eq!(read_sidecar_beside(&fits_path).sections["wcs"], payload);
    }

    /// The cache holds the frame as captured; the solve ran on a copy
    /// archived elsewhere. The section goes into the copy's sidecar, and
    /// the cached entry and the original sidecar are left alone.
    #[tokio::test]
    async fn put_section_at_writes_the_found_pair_when_the_cache_holds_another_copy() {
        let data = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(data.path(), doc_uuid, &[0; 4], 2, 2).await;
        let original = flat_fits_path(data.path(), doc_uuid);
        let cache = ImageCache::new(64, 4, data.path().to_path_buf(), 0);
        let image = cache.resolve(doc_uuid).await.expect("rehydrated");
        let archived = flat_fits_path(archive.path(), doc_uuid);
        std::fs::copy(&original, &archived).unwrap();
        write_sidecar_beside(&archived, &read_sidecar_beside(&original));
        let resolved = cache
            .resolve_document_by_path(&archived.to_string_lossy())
            .await
            .unwrap();

        let payload = serde_json::json!({"solver": "test"});
        cache
            .put_section_at(&resolved, "wcs", payload.clone())
            .await
            .unwrap();

        assert_eq!(read_sidecar_beside(&archived).sections["wcs"], payload);
        assert!(!read_sidecar_beside(&original).sections.contains_key("wcs"));
        assert!(!image.document.read().await.sections.contains_key("wcs"));
    }

    /// The pair is read again at write time: a section another writer
    /// added after the lookup survives.
    #[tokio::test]
    async fn put_section_at_keeps_a_section_written_after_the_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let resolved = cache
            .resolve_document_by_path(&fits_path.to_string_lossy())
            .await
            .unwrap();
        let mut doc = read_sidecar_beside(&fits_path);
        doc.sections
            .insert("grading".to_string(), serde_json::json!({"hfr": 2.3}));
        write_sidecar_beside(&fits_path, &doc);

        let payload = serde_json::json!({"solver": "test"});
        cache
            .put_section_at(&resolved, "wcs", payload.clone())
            .await
            .unwrap();

        let stored = read_sidecar_beside(&fits_path);
        assert_eq!(stored.sections["wcs"], payload);
        assert_eq!(stored.sections["grading"], serde_json::json!({"hfr": 2.3}));
    }

    /// A pair that stopped confirming the document between the lookup
    /// and the write is not written.
    #[tokio::test]
    async fn put_section_at_refuses_a_pair_that_no_longer_confirms_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
        let fits_path = flat_fits_path(dir.path(), doc_uuid);
        let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
        let resolved = cache
            .resolve_document_by_path(&fits_path.to_string_lossy())
            .await
            .unwrap();
        let mut other = read_sidecar_beside(&fits_path);
        other.id = "ffffffff-eeee-dddd-cccc-bbbbbbbbbbbb".to_string();
        write_sidecar_beside(&fits_path, &other);

        let err = cache
            .put_section_at(&resolved, "wcs", serde_json::json!({}))
            .await
            .expect_err("the pair no longer holds the document");
        assert!(err.to_string().contains("no longer holds"), "got: {err}");
        assert!(!read_sidecar_beside(&fits_path).sections.contains_key("wcs"));
    }

    /// A section is replaced only while it holds what the caller wrote,
    /// with the entry cached and with the pair on disk alone.
    #[tokio::test]
    async fn replace_section_leaves_another_writer_s_value() {
        let doc_uuid = "550e8400-e29b-41d4-a716-446655440000";
        for cached in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            write_disk_pair(dir.path(), doc_uuid, &[0; 4], 2, 2).await;
            let fits_path = flat_fits_path(dir.path(), doc_uuid);
            let cache = ImageCache::new(64, 4, dir.path().to_path_buf(), 0);
            if cached {
                cache.resolve(doc_uuid).await.expect("rehydrated");
            }
            let mine = serde_json::json!({"hfr": 26.0 / 11.0, "star_count": 7});
            let theirs = serde_json::json!({"hfr": 2.4, "star_count": 7});
            let better = serde_json::json!({"hfr": 2.3, "star_count": 7});
            let stored = || read_sidecar_beside(&fits_path).sections["image_analysis"].clone();

            cache
                .put_section(doc_uuid, "image_analysis", mine.clone())
                .await
                .unwrap();
            assert!(cache
                .replace_section(doc_uuid, "image_analysis", &mine, better.clone())
                .await
                .unwrap());
            assert_eq!(stored(), better, "cached: {cached}");

            cache
                .put_section(doc_uuid, "image_analysis", theirs.clone())
                .await
                .unwrap();
            assert!(!cache
                .replace_section(doc_uuid, "image_analysis", &better, mine)
                .await
                .unwrap());
            assert_eq!(stored(), theirs, "cached: {cached}");
        }
    }
}
