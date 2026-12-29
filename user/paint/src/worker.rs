//! Non-blocking background I/O worker for opening and atomically saving images.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use fe_image::{Format, Image, JpegOptions, Limits, PngCompression, Subsampling};
use fe_ui::Proxy;
use fe_ulib::fs;
use fe_ulib::io::{Read, Write};
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};

/// Maximum encoded file size accepted when opening an image (64 MiB).
pub const MAX_OPEN_FILE_BYTES: u64 = 64 * 1024 * 1024;

static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Follow-up UI action to perform once a save completes for the current document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveFollowUp {
    None,
    NewDoc,
    OpenDialog,
    CloseWindow,
}

/// Background I/O request submitted by the UI thread.
pub enum IoTask {
    /// Reads and decodes an image file from disk.
    Open { path: String, open_gen: u64 },
    /// Encodes and atomically saves an image to disk.
    Save {
        path: String,
        format: Format,
        jpeg_quality: u8,
        image: Image,
        doc_gen: u64,
        edit_gen: u64,
        follow_up: SaveFollowUp,
    },
}

/// Decoded image returned on successful load.
pub struct OpenedImage {
    pub path: String,
    pub format: Format,
    pub image: Image,
    pub truncated: bool,
}

/// Background I/O result polled by the UI thread.
pub enum IoOutcome {
    /// Result of an `IoTask::Open`.
    Opened {
        open_gen: u64,
        result: Result<OpenedImage, String>,
    },
    /// Result of an `IoTask::Save`.
    Saved {
        path: String,
        format: Format,
        doc_gen: u64,
        edit_gen: u64,
        follow_up: SaveFollowUp,
        result: Result<(), String>,
    },
}

struct SharedState {
    tasks: VecDeque<IoTask>,
    outcomes: VecDeque<IoOutcome>,
    shutdown: bool,
    busy: bool,
}

/// Single background worker thread keeping disk I/O and image codecs off the UI thread.
pub struct PaintWorker {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    proxy: Option<Proxy>,
}

impl PaintWorker {
    /// Spawns the background I/O worker thread.
    pub fn spawn(proxy: Option<Proxy>) -> Self {
        let shared = Arc::new((
            Mutex::new(SharedState {
                tasks: VecDeque::new(),
                outcomes: VecDeque::new(),
                shutdown: false,
                busy: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let worker_proxy = proxy.clone();
        let handle = thread::Builder::new()
            .name(String::from("paint-io"))
            .stack_size(256 * 1024)
            .spawn(move || worker_loop(worker_shared, worker_proxy))
            .ok();
        Self {
            shared,
            handle,
            proxy,
        }
    }

    /// Enqueues an I/O task. If the worker thread failed to spawn, reports an immediate error outcome.
    pub fn submit(&self, task: IoTask) {
        if self.handle.is_none() {
            let err = String::from("Background file worker could not be started.");
            let outcome = match task {
                IoTask::Open { open_gen, .. } => IoOutcome::Opened {
                    open_gen,
                    result: Err(err),
                },
                IoTask::Save {
                    path,
                    format,
                    doc_gen,
                    edit_gen,
                    follow_up,
                    ..
                } => IoOutcome::Saved {
                    path,
                    format,
                    doc_gen,
                    edit_gen,
                    follow_up,
                    result: Err(err),
                },
            };
            let mut guard = match self.shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.outcomes.push_back(outcome);
            guard.busy = false;
            drop(guard);
            if let Some(p) = &self.proxy {
                p.wake();
            }
            return;
        }
        let mut guard = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.tasks.push_back(task);
        guard.busy = true;
        self.shared.1.notify_one();
    }

    /// Drains all completed outcomes ready for the UI thread.
    pub fn drain_outcomes(&self) -> Vec<IoOutcome> {
        let mut guard = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.outcomes.drain(..).collect()
    }

    /// Returns true while a task is queued or actively running.
    pub fn is_busy(&self) -> bool {
        let guard = match self.shared.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.busy || !guard.tasks.is_empty()
    }
}

impl Drop for PaintWorker {
    fn drop(&mut self) {
        {
            let mut guard = match self.shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.shutdown = true;
            // Drop pending Open tasks on shutdown, but keep queued Save tasks so closing
            // immediately after saving never loses user work.
            guard.tasks.retain(|t| matches!(t, IoTask::Save { .. }));
            self.shared.1.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn worker_loop(shared: Arc<(Mutex<SharedState>, Condvar)>, proxy: Option<Proxy>) {
    loop {
        let task = {
            let mut guard = match shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if let Some(t) = guard.tasks.pop_front() {
                    if guard.shutdown && !matches!(t, IoTask::Save { .. }) {
                        continue;
                    }
                    guard.busy = true;
                    break t;
                }
                if guard.shutdown {
                    guard.busy = false;
                    return;
                }
                guard.busy = false;
                guard = match shared.1.wait(guard) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };

        let outcome = match task {
            IoTask::Open { path, open_gen } => IoOutcome::Opened {
                open_gen,
                result: open_image_blocking(&path),
            },
            IoTask::Save {
                path,
                format,
                jpeg_quality,
                image,
                doc_gen,
                edit_gen,
                follow_up,
            } => {
                let res = save_image_atomic(&path, &image, format, jpeg_quality);
                IoOutcome::Saved {
                    path,
                    format,
                    doc_gen,
                    edit_gen,
                    follow_up,
                    result: res,
                }
            }
        };

        {
            let mut guard = match shared.0.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.outcomes.push_back(outcome);
            if guard.tasks.is_empty() {
                guard.busy = false;
            }
        }
        if let Some(p) = &proxy {
            p.wake();
        }
    }
}

/// Reads up to `max_bytes` from a regular file, avoiding TOCTOU unbounded allocations and special files.
pub fn read_bounded_regular_file(path: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    let mut file = fs::File::open(path).map_err(|_| format!("Could not open '{}'.", path))?;
    let meta = file
        .metadata()
        .map_err(|_| format!("Could not inspect '{}'.", path))?;
    if meta.is_dir() {
        return Err(format!("'{}' is a folder, not an image file.", path));
    }
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular image file.", path));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "'{}' is too large to open (limit is {} MiB).",
            path,
            max_bytes / (1024 * 1024)
        ));
    }
    let cap = (meta.len() as usize)
        .min(max_bytes as usize)
        .min(16 * 1024 * 1024);
    let mut out = Vec::with_capacity(cap);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if (out.len() as u64).saturating_add(n as u64) > max_bytes {
                    return Err(format!(
                        "'{}' is too large to open (limit is {} MiB).",
                        path,
                        max_bytes / (1024 * 1024)
                    ));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(_) => return Err(format!("Could not read '{}'.", path)),
        }
    }
    if out.is_empty() {
        return Err(format!("'{}' is empty.", path));
    }
    Ok(out)
}

/// Loads and decodes an image file synchronously (called on the worker thread).
pub fn open_image_blocking(path: &str) -> Result<OpenedImage, String> {
    let raw = read_bounded_regular_file(path, MAX_OPEN_FILE_BYTES)?;
    let limits = Limits {
        max_width: crate::canvas::MAX_CANVAS_SIDE,
        max_height: crate::canvas::MAX_CANVAS_SIDE,
        max_pixels: crate::canvas::MAX_CANVAS_PIXELS as u64,
        max_frames: 64,
        max_memory: 256 * 1024 * 1024,
    };
    let decoded = fe_image::decode(&raw, &limits).map_err(friendly_image_error)?;
    Ok(OpenedImage {
        path: String::from(path),
        format: decoded.format,
        image: decoded.image,
        truncated: decoded.truncated,
    })
}

/// Encodes and atomically saves `image` to `path` in `format` (PNG, JPEG, BMP, or QOI).
pub fn save_image_atomic(
    path: &str,
    image: &Image,
    format: Format,
    jpeg_quality: u8,
) -> Result<(), String> {
    let encoded = match format {
        Format::Png => {
            fe_image::encode_png(image, PngCompression::Default).map_err(friendly_image_error)?
        }
        Format::Jpeg => {
            let opts = JpegOptions {
                quality: jpeg_quality.clamp(40, 100),
                subsampling: Subsampling::Auto,
            };
            fe_image::encode_jpeg(image, &opts).map_err(friendly_image_error)?
        }
        Format::Bmp => fe_image::encode_bmp(image).map_err(friendly_image_error)?,
        Format::Qoi => fe_image::encode_qoi(image).map_err(friendly_image_error)?,
        _ => {
            return Err(String::from(
                "Saving is supported for PNG, JPEG, BMP, and QOI files.",
            ));
        }
    };

    let parent_dir = match path.rsplit_once('/') {
        Some((p, _)) if !p.is_empty() => {
            let _ = fs::create_dir_all(p);
            p
        }
        Some(_) => "/",
        None => ".",
    };

    let pid = fe_ulib::process::id();
    let mut opened = None;
    for _ in 0..64 {
        let n = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = format!("{path}.paint_tmp.{pid}.{n}");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&candidate)
        {
            Ok(f) => {
                opened = Some((candidate, f));
                break;
            }
            Err(fe_abi::Errno::EEXIST) => continue,
            Err(_) => {
                return Err(format!(
                    "Could not create '{}'. Check folder permissions.",
                    path
                ));
            }
        }
    }
    let (tmp, mut f) =
        opened.ok_or_else(|| format!("Could not create '{}'. Check folder permissions.", path))?;
    if f.write_all(&encoded).is_err() || f.sync_all().is_err() {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not write all bytes to '{}'.", path));
    }
    drop(f);
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        format!("Could not replace '{}'.", path)
    })?;
    if let Ok(dir) = fs::File::open(parent_dir) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Resolves an export format from file extension, defaulting to PNG.
pub fn format_from_path(path: &str) -> Format {
    match Format::from_file_name(path) {
        Some(f) if f.can_encode() => f,
        _ => Format::Png,
    }
}

fn friendly_image_error(err: fe_image::Error) -> String {
    match err {
        fe_image::Error::UnknownFormat => {
            String::from("This file is not a supported image (PNG, JPEG, BMP, QOI, GIF, or PPM).")
        }
        fe_image::Error::Damaged(msg) => {
            format!("This image file appears damaged and could not be decoded ({msg}).")
        }
        fe_image::Error::Unsupported(msg) => {
            format!("This image uses an unsupported feature ({msg}).")
        }
        fe_image::Error::TooLarge => {
            String::from("This image exceeds the maximum size supported by paint.")
        }
        fe_image::Error::OutOfMemory => {
            String::from("Not enough memory to decode or encode this image.")
        }
        fe_image::Error::Truncated => {
            String::from("This image file ended unexpectedly before finishing.")
        }
        fe_image::Error::InvalidArgument(msg) => {
            format!("Invalid image dimensions or encoding options ({msg}).")
        }
    }
}
