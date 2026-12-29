//! Background image decoding, folder preloading, thumbnails, and file actions worker thread.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use fe_image::{Format, Frame, Image, Limits};
use fe_ui::Proxy;
use fe_ulib::sync::{Condvar, Mutex};
use fe_ulib::thread::{self, JoinHandle};

use crate::ops::{
    MAX_IMAGE_DIM, MAX_IMAGE_FILE_BYTES, Orientation, THUMB_H, THUMB_W, describe_decode_error,
    make_thumbnail, move_to_trash, read_bounded_file, save_image_as, set_as_wallpaper,
};

/// A fully decoded still image or GIF animation.
#[derive(Clone, Debug)]
pub struct DecodedMedia {
    /// Source path on disk.
    pub path: String,
    /// Detected image format.
    pub format: Format,
    /// File size in bytes.
    pub file_bytes: u64,
    /// Animation frames (length 1 for still images, >= 1 for GIFs).
    pub frames: Vec<Frame>,
    /// True if the input file was truncated (partial decode).
    pub truncated: bool,
    /// True if every pixel in the first frame is opaque.
    pub opaque: bool,
}

impl DecodedMedia {
    /// Width of the decoded image in pixels.
    pub fn width(&self) -> u32 {
        self.frames.first().map(|f| f.image.width).unwrap_or(0)
    }

    /// Height of the decoded image in pixels.
    pub fn height(&self) -> u32 {
        self.frames.first().map(|f| f.image.height).unwrap_or(0)
    }

    /// Approximate pixel memory usage in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.frames
            .iter()
            .map(|f| f.image.pixels.len().saturating_mul(4))
            .sum()
    }
}

/// Request sent to the background decoder and file-action thread.
#[derive(Clone, Debug)]
pub enum DecodeRequest {
    /// Decode a full image (still or GIF animation) for viewing or preloading.
    Full {
        /// Monotonic generation to drop stale work.
        generation: u64,
        /// Target file path.
        path: String,
        /// High priority (active image) vs background preload.
        priority: bool,
    },
    /// Decode and scale a thumbnail for the strip.
    Thumbnail {
        /// Monotonic generation to drop stale work.
        generation: u64,
        /// Target file path.
        path: String,
    },
    /// Orient, encode, and atomically write an image to `dst_path`.
    SaveAs {
        /// Source decoded image frame.
        image: Image,
        /// Active rotation and flip orientation.
        orient: Orientation,
        /// Destination file path.
        dst_path: String,
        /// Output format.
        format: Format,
        /// JPEG quality (40..=100).
        jpeg_quality: u8,
    },
    /// Move `path` to FreeDesktop Trash under `home_dir`.
    Trash {
        /// Source file path.
        path: String,
        /// Active user home directory.
        home_dir: String,
    },
    /// Atomically set `path` as desktop wallpaper in `appearance.conf`.
    SetWallpaper {
        /// Source file path.
        path: String,
        /// Active user home directory.
        home_dir: String,
    },
}

impl DecodeRequest {
    fn is_mutation(&self) -> bool {
        matches!(
            self,
            DecodeRequest::SaveAs { .. }
                | DecodeRequest::Trash { .. }
                | DecodeRequest::SetWallpaper { .. }
        )
    }
}

/// Result returned from the background decoder and file-action thread.
#[derive(Clone, Debug)]
pub enum DecodeEvent {
    /// Full image decoded successfully.
    Loaded {
        /// Request generation.
        generation: u64,
        /// Decoded media.
        media: DecodedMedia,
    },
    /// Full image failed to open or decode.
    Failed {
        /// Request generation.
        generation: u64,
        /// Target file path.
        path: String,
        /// Plain-language error message.
        error: String,
    },
    /// Thumbnail decoded (or `None` if file is unreadable/damaged).
    Thumbnail {
        /// Request generation.
        generation: u64,
        /// Target file path.
        path: String,
        /// Scaled thumbnail image.
        image: Option<Image>,
    },
    /// Asynchronous Save As completed.
    Saved {
        /// Destination file path.
        dst_path: String,
        /// Output format.
        format: Format,
        /// Result of encoding and atomic write.
        result: Result<(), String>,
    },
    /// Asynchronous Trash move completed.
    Trashed {
        /// Original source path.
        source_path: String,
        /// Trashed path or plain-English error.
        result: Result<String, String>,
    },
    /// Asynchronous wallpaper update completed.
    WallpaperSet {
        /// Source image path.
        source_path: String,
        /// Updated appearance.conf path or plain-English error.
        result: Result<String, String>,
    },
}

struct SharedQueue {
    high: VecDeque<DecodeRequest>,
    low: VecDeque<DecodeRequest>,
    out: VecDeque<DecodeEvent>,
    in_flight: usize,
    shutdown: bool,
}

/// Single background thread handling decoding, preloading, thumbnails, and disk actions.
pub struct DecodeWorker {
    state: Arc<(Mutex<SharedQueue>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl DecodeWorker {
    /// Spawns the background decode worker, optionally waking `proxy` on completed events.
    pub fn spawn(proxy: Option<Proxy>) -> Self {
        let state = Arc::new((
            Mutex::new(SharedQueue {
                high: VecDeque::new(),
                low: VecDeque::new(),
                out: VecDeque::new(),
                in_flight: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let handle = thread::Builder::new()
            .name(String::from("viewer-decode"))
            .stack_size(256 * 1024)
            .spawn(move || worker_loop(worker_state, proxy))
            .ok();
        Self { state, handle }
    }

    /// Submits a decode, thumbnail, or file-action request.
    ///
    /// If the background thread failed to spawn, executes synchronously so callers
    /// never hang waiting for an unreachable worker.
    pub fn submit(&self, req: DecodeRequest) {
        if self.handle.is_none() {
            let ev = execute_request(req);
            let (lock, _) = &*self.state;
            let mut q = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            q.out.push_back(ev);
            return;
        }
        let (lock, cv) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if q.shutdown {
            return;
        }
        match &req {
            DecodeRequest::Full { priority: true, .. }
            | DecodeRequest::SaveAs { .. }
            | DecodeRequest::Trash { .. }
            | DecodeRequest::SetWallpaper { .. } => q.high.push_back(req),
            _ => q.low.push_back(req),
        }
        cv.notify_one();
    }

    /// Clears queued low-priority decode/thumbnail requests (e.g., on folder navigation).
    pub fn clear_low_priority(&self) {
        let (lock, _) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.low.clear();
    }

    /// Clears stale queued high-priority `Full` decodes while preserving file mutations.
    pub fn clear_stale_decodes(&self) {
        let (lock, _) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.high.retain(DecodeRequest::is_mutation);
        q.low.clear();
    }

    /// Drains all completed events without blocking.
    pub fn poll_events(&self) -> Vec<DecodeEvent> {
        let (lock, _) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.out.drain(..).collect()
    }

    /// True if any work is queued or actively executing in the worker.
    pub fn has_pending(&self) -> bool {
        let (lock, _) = &*self.state;
        let q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        q.in_flight > 0 || !q.high.is_empty() || !q.low.is_empty()
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut q = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            q.shutdown = true;
            // Drop read-only decodes/thumbnails, but let queued mutations finish cleanly.
            q.high.retain(DecodeRequest::is_mutation);
            q.low.clear();
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn worker_loop(state: Arc<(Mutex<SharedQueue>, Condvar)>, proxy: Option<Proxy>) {
    loop {
        let req = {
            let (lock, cv) = &*state;
            let mut q = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if let Some(r) = q.high.pop_front() {
                    q.in_flight += 1;
                    break r;
                }
                if q.shutdown {
                    return;
                }
                if let Some(r) = q.low.pop_front() {
                    q.in_flight += 1;
                    break r;
                }
                q = match cv.wait(q) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };

        let event = execute_request(req);

        {
            let (lock, _) = &*state;
            let mut q = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            q.in_flight = q.in_flight.saturating_sub(1);
            q.out.push_back(event);
        }
        if let Some(ref p) = proxy {
            p.wake();
        }
    }
}

fn execute_request(req: DecodeRequest) -> DecodeEvent {
    match req {
        DecodeRequest::Full {
            generation, path, ..
        } => match decode_full_file(&path) {
            Ok(media) => DecodeEvent::Loaded { generation, media },
            Err(error) => DecodeEvent::Failed {
                generation,
                path,
                error,
            },
        },
        DecodeRequest::Thumbnail { generation, path } => {
            let image = decode_thumbnail_file(&path);
            DecodeEvent::Thumbnail {
                generation,
                path,
                image,
            }
        }
        DecodeRequest::SaveAs {
            image,
            orient,
            dst_path,
            format,
            jpeg_quality,
        } => {
            let result = save_image_as(&image, orient, &dst_path, format, jpeg_quality);
            DecodeEvent::Saved {
                dst_path,
                format,
                result,
            }
        }
        DecodeRequest::Trash { path, home_dir } => {
            let result = move_to_trash(&path, &home_dir);
            DecodeEvent::Trashed {
                source_path: path,
                result,
            }
        }
        DecodeRequest::SetWallpaper { path, home_dir } => {
            let result = set_as_wallpaper(&path, &home_dir);
            DecodeEvent::WallpaperSet {
                source_path: path,
                result,
            }
        }
    }
}

/// Decodes a still image or animated GIF with bounded memory limits.
pub fn decode_full_file(path: &str) -> Result<DecodedMedia, String> {
    let bytes = read_bounded_file(path, MAX_IMAGE_FILE_BYTES)?;
    let file_bytes = bytes.len() as u64;
    let limits = Limits {
        max_width: MAX_IMAGE_DIM,
        max_height: MAX_IMAGE_DIM,
        max_pixels: 64 * 1024 * 1024,
        max_frames: 256,
        max_memory: 256 * 1024 * 1024,
    };

    let format = fe_image::detect(&bytes)
        .ok_or_else(|| describe_decode_error(&fe_image::Error::UnknownFormat))?;

    if format == Format::Gif {
        let anim =
            fe_image::decode_animation(&bytes, &limits).map_err(|e| describe_decode_error(&e))?;
        if anim.frames.is_empty() {
            return Err(describe_decode_error(&fe_image::Error::Damaged(
                "GIF contains no image frames",
            )));
        }
        let opaque = anim.frames[0]
            .image
            .pixels
            .iter()
            .all(|&px| (px >> 24) == 0xFF);
        return Ok(DecodedMedia {
            path: String::from(path),
            format,
            file_bytes,
            frames: anim.frames,
            truncated: anim.truncated,
            opaque,
        });
    }

    let decoded = fe_image::decode(&bytes, &limits).map_err(|e| describe_decode_error(&e))?;
    let opaque = decoded.image.pixels.iter().all(|&px| (px >> 24) == 0xFF);
    let frame = Frame {
        image: decoded.image,
        delay_ms: 0,
    };
    Ok(DecodedMedia {
        path: String::from(path),
        format: decoded.format,
        file_bytes,
        frames: vec![frame],
        truncated: decoded.truncated,
        opaque,
    })
}

fn decode_thumbnail_file(path: &str) -> Option<Image> {
    let bytes = read_bounded_file(path, MAX_IMAGE_FILE_BYTES).ok()?;
    let limits = Limits {
        max_width: MAX_IMAGE_DIM,
        max_height: MAX_IMAGE_DIM,
        max_pixels: 64 * 1024 * 1024,
        max_frames: 1,
        max_memory: 128 * 1024 * 1024,
    };
    let decoded = fe_image::decode(&bytes, &limits).ok()?;
    Some(make_thumbnail(&decoded.image, THUMB_W, THUMB_H))
}
