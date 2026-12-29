//! Non-blocking background I/O worker for opening and atomically saving images.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use fe_image::{Format, Image, JpegOptions, Limits, PngCompression, Subsampling};
use fe_ui::Proxy;
use fe_ulib::fs;
use fe_ulib::io::Write;
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};

/// Maximum encoded file size accepted when opening an image (64 MiB).
pub const MAX_OPEN_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Background I/O request submitted by the UI thread.
pub enum IoTask {
    /// Reads and decodes an image file from disk.
    Open { path: String },
    /// Encodes and atomically saves an image to disk.
    Save {
        path: String,
        format: Format,
        jpeg_quality: u8,
        image: Image,
        close_after: bool,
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
    Opened(Result<OpenedImage, String>),
    /// Result of an `IoTask::Save`.
    Saved {
        path: String,
        format: Format,
        close_after: bool,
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
        let handle = thread::Builder::new()
            .name(String::from("paint-io"))
            .spawn(move || worker_loop(worker_shared, proxy))
            .ok();
        Self { shared, handle }
    }

    /// Enqueues an I/O task.
    pub fn submit(&self, task: IoTask) {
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
            guard.tasks.clear();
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
                if guard.shutdown {
                    return;
                }
                if let Some(t) = guard.tasks.pop_front() {
                    guard.busy = true;
                    break t;
                }
                guard.busy = false;
                guard = match shared.1.wait(guard) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };

        let outcome = match task {
            IoTask::Open { path } => IoOutcome::Opened(open_image_blocking(&path)),
            IoTask::Save {
                path,
                format,
                jpeg_quality,
                image,
                close_after,
            } => {
                let res = save_image_atomic(&path, &image, format, jpeg_quality);
                IoOutcome::Saved {
                    path,
                    format,
                    close_after,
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

/// Loads and decodes an image file synchronously (called on the worker thread).
pub fn open_image_blocking(path: &str) -> Result<OpenedImage, String> {
    let meta = fs::metadata(path).map_err(|_| format!("Could not find '{}'.", path))?;
    if meta.is_dir() {
        return Err(format!("'{}' is a folder, not an image file.", path));
    }
    if meta.len() == 0 {
        return Err(format!("'{}' is empty.", path));
    }
    if meta.len() > MAX_OPEN_FILE_BYTES {
        return Err(format!(
            "'{}' is too large to open (limit is 64 MiB).",
            path
        ));
    }
    let raw = fs::read(path).map_err(|_| format!("Could not read '{}'.", path))?;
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

    if let Some((parent, _)) = path.rsplit_once('/')
        && !parent.is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }

    let pid = fe_ulib::process::id();
    let tmp = format!("{path}.paint_tmp.{pid}");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|_| format!("Could not create '{}'. Check folder permissions.", path))?;
    if f.write_all(&encoded).is_err() || f.sync_all().is_err() {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not write all bytes to '{}'.", path));
    }
    drop(f);
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        format!("Could not replace '{}'.", path)
    })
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
