//! Background image decoding, folder preloading, and thumbnail worker thread.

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
    MAX_IMAGE_DIM, MAX_IMAGE_FILE_BYTES, THUMB_H, THUMB_W, describe_decode_error, make_thumbnail,
    read_bounded_file,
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

/// Request sent to the background decoder thread.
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
}

/// Result returned from the background decoder thread.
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
}

struct SharedQueue {
    high: VecDeque<DecodeRequest>,
    low: VecDeque<DecodeRequest>,
    out: VecDeque<DecodeEvent>,
    shutdown: bool,
}

/// Single background thread handling image decoding, neighbor preloading, and thumbnails.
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

    /// Submits a decode or thumbnail request.
    pub fn submit(&self, req: DecodeRequest) {
        let (lock, cv) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if q.shutdown {
            return;
        }
        match &req {
            DecodeRequest::Full { priority: true, .. } => q.high.push_back(req),
            _ => q.low.push_back(req),
        }
        cv.notify_one();
    }

    /// Clears queued low-priority requests (e.g., on rapid folder navigation).
    pub fn clear_low_priority(&self) {
        let (lock, _) = &*self.state;
        let mut q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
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

    /// True if any work is still queued in the worker.
    pub fn has_pending(&self) -> bool {
        let (lock, _) = &*self.state;
        let q = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        !q.high.is_empty() || !q.low.is_empty()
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
            q.high.clear();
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
                if q.shutdown {
                    return;
                }
                if let Some(r) = q.high.pop_front() {
                    break r;
                }
                if let Some(r) = q.low.pop_front() {
                    break r;
                }
                q = match cv.wait(q) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };

        let ev = match req {
            DecodeRequest::Full {
                generation, path, ..
            } => match decode_media_file(&path) {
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
        };

        {
            let (lock, _) = &*state;
            let mut q = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if q.shutdown {
                return;
            }
            q.out.push_back(ev);
        }
        if let Some(ref p) = proxy {
            p.wake();
        }
    }
}

/// Decodes a still image or animated GIF from disk with safe memory limits.
pub fn decode_media_file(path: &str) -> Result<DecodedMedia, String> {
    let bytes = read_bounded_file(path, MAX_IMAGE_FILE_BYTES)?;
    let file_bytes = bytes.len() as u64;
    let limits = Limits {
        max_width: MAX_IMAGE_DIM,
        max_height: MAX_IMAGE_DIM,
        max_pixels: u64::from(MAX_IMAGE_DIM) * u64::from(MAX_IMAGE_DIM),
        max_frames: 256,
        max_memory: 256 * 1024 * 1024,
    };

    let format = fe_image::detect(&bytes)
        .ok_or_else(|| describe_decode_error(&fe_image::Error::UnknownFormat))?;

    if format == Format::Gif {
        match fe_image::decode_animation(&bytes, &limits) {
            Ok(anim) if !anim.frames.is_empty() => {
                let opaque = anim.frames[0].image.is_opaque();
                return Ok(DecodedMedia {
                    path: String::from(path),
                    format,
                    file_bytes,
                    frames: anim.frames,
                    truncated: false,
                    opaque,
                });
            }
            Ok(_) => {
                return Err(String::from(
                    "This GIF file contains no readable animation frames.",
                ));
            }
            Err(_) => {
                // Fall back to single-frame decode to surface partial/truncated GIFs cleanly.
            }
        }
    }

    let decoded = fe_image::decode(&bytes, &limits).map_err(|e| describe_decode_error(&e))?;
    let opaque = decoded.image.is_opaque();
    Ok(DecodedMedia {
        path: String::from(path),
        format: decoded.format,
        file_bytes,
        frames: vec![Frame {
            image: decoded.image,
            delay_ms: 0,
        }],
        truncated: decoded.truncated,
        opaque,
    })
}

fn decode_thumbnail_file(path: &str) -> Option<Image> {
    let bytes = read_bounded_file(path, MAX_IMAGE_FILE_BYTES).ok()?;
    let limits = Limits {
        max_width: MAX_IMAGE_DIM,
        max_height: MAX_IMAGE_DIM,
        max_pixels: u64::from(MAX_IMAGE_DIM) * u64::from(MAX_IMAGE_DIM),
        max_frames: 1,
        max_memory: 64 * 1024 * 1024,
    };
    let decoded = fe_image::decode(&bytes, &limits).ok()?;
    Some(make_thumbnail(&decoded.image, THUMB_W, THUMB_H))
}
