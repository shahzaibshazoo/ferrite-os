//! Background image thumbnail decoder and bounded LRU cache for icon view.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use fe_image::{Image, Limits};
use fe_ui::Proxy;
use fe_ulib::fs;
use fe_ulib::io::Read;
use fe_ulib::sync::{Condvar, Mutex, MutexGuard};
use fe_ulib::thread::{self, JoinHandle};

/// Maximum source image file size decoded for thumbnails (16 MiB).
pub const MAX_THUMB_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of decoded thumbnails kept in memory.
pub const MAX_CACHED_THUMBS: usize = 192;
/// Maximum number of pending background thumbnail decode requests.
pub const MAX_PENDING_JOBS: usize = 64;

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cache key identifying a specific version of an image file at a target box size.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ThumbKey {
    path: String,
    modified_secs: i64,
    size: u64,
    max_edge: u32,
}

#[derive(Clone)]
enum ThumbSlot {
    Ready(Arc<Image>),
    Failed,
}

struct CacheItem {
    key: ThumbKey,
    slot: ThumbSlot,
    tick: u64,
}

struct ThumbShared {
    queue: VecDeque<ThumbKey>,
    in_flight: Option<ThumbKey>,
    cache: Vec<CacheItem>,
    tick: u64,
    shutdown: bool,
}

/// Asynchronous image thumbnail cache backed by a single worker thread.
pub struct ThumbCache {
    shared: Arc<(Mutex<ThumbShared>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ThumbCache {
    /// Creates a new thumbnail cache and spawns its background decode worker.
    pub fn new(proxy: Option<Proxy>) -> ThumbCache {
        let shared = Arc::new((
            Mutex::new(ThumbShared {
                queue: VecDeque::new(),
                in_flight: None,
                cache: Vec::new(),
                tick: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name(String::from("files-thumbs"))
            .spawn(move || thumb_worker_loop(bg, proxy))
            .ok();
        ThumbCache { shared, handle }
    }

    /// Returns a cached thumbnail if ready, or queues a background decode without blocking.
    pub fn get_or_request(
        &self,
        path: &str,
        modified_secs: i64,
        size: u64,
        max_edge: u32,
    ) -> Option<Arc<Image>> {
        if size == 0 || size > MAX_THUMB_FILE_BYTES || max_edge == 0 {
            return None;
        }
        let key = ThumbKey {
            path: String::from(path),
            modified_secs,
            size,
            max_edge,
        };
        let (lock, cvar) = &*self.shared;
        let mut guard = lock_unpoison(lock);
        guard.tick = guard.tick.wrapping_add(1);
        let now_tick = guard.tick;

        if let Some(item) = guard.cache.iter_mut().find(|it| it.key == key) {
            item.tick = now_tick;
            return match &item.slot {
                ThumbSlot::Ready(img) => Some(Arc::clone(img)),
                ThumbSlot::Failed => None,
            };
        }

        if guard.in_flight.as_ref() != Some(&key) && !guard.queue.iter().any(|k| k == &key) {
            if guard.queue.len() >= MAX_PENDING_JOBS {
                guard.queue.pop_back();
            }
            // Push front so currently visible icon cells decode first.
            guard.queue.push_front(key);
            cvar.notify_one();
        }
        None
    }

    /// Clears pending decode jobs (for example when switching folders).
    pub fn clear_pending(&self) {
        let (lock, _) = &*self.shared;
        lock_unpoison(lock).queue.clear();
    }

    /// Returns the number of cached entries (ready plus failed markers).
    pub fn cached_count(&self) -> usize {
        let (lock, _) = &*self.shared;
        lock_unpoison(lock).cache.len()
    }

    /// Returns the number of queued background decode requests.
    pub fn pending_count(&self) -> usize {
        let (lock, _) = &*self.shared;
        lock_unpoison(lock).queue.len()
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock_unpoison(lock);
            guard.shutdown = true;
            guard.queue.clear();
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn thumb_worker_loop(shared: Arc<(Mutex<ThumbShared>, Condvar)>, proxy: Option<Proxy>) {
    let (lock, cvar) = &*shared;
    loop {
        let key = {
            let mut guard = lock_unpoison(lock);
            while !guard.shutdown && guard.queue.is_empty() {
                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.shutdown {
                return;
            }
            let popped = guard.queue.pop_front();
            guard.in_flight = popped.clone();
            popped
        };
        let Some(key) = key else { continue };

        let slot = match decode_thumbnail(&key.path, key.max_edge) {
            Some(img) => ThumbSlot::Ready(Arc::new(img)),
            None => ThumbSlot::Failed,
        };

        let mut guard = lock_unpoison(lock);
        guard.in_flight = None;
        if guard.shutdown {
            return;
        }
        guard.tick = guard.tick.wrapping_add(1);
        let tick = guard.tick;
        if let Some(existing) = guard.cache.iter_mut().find(|it| it.key == key) {
            existing.slot = slot;
            existing.tick = tick;
        } else {
            if guard.cache.len() >= MAX_CACHED_THUMBS
                && let Some((oldest_idx, _)) =
                    guard.cache.iter().enumerate().min_by_key(|(_, it)| it.tick)
            {
                guard.cache.swap_remove(oldest_idx);
            }
            guard.cache.push(CacheItem { key, slot, tick });
        }
        drop(guard);

        if let Some(ref p) = proxy {
            p.wake();
        }
    }
}

/// Synchronously reads, decodes, and downscales an image file to fit inside `max_edge x max_edge`.
pub fn decode_thumbnail(path: &str, max_edge: u32) -> Option<Image> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_THUMB_FILE_BYTES {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(256 * 1024));
    let mut buf = [0u8; 16 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if bytes.len().saturating_add(n) > MAX_THUMB_FILE_BYTES as usize {
                    return None;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            Err(_) => return None,
        }
    }

    let limits = Limits {
        max_width: 4096,
        max_height: 4096,
        max_pixels: 8 * 1024 * 1024,
        max_memory: 32 * 1024 * 1024,
        max_frames: 1,
    };
    let decoded = fe_image::decode(&bytes, &limits).ok()?;
    Some(downscale_aspect_fit(&decoded.image, max_edge))
}

/// Downscales an [`Image`] to fit within `max_edge x max_edge` while preserving aspect ratio.
pub fn downscale_aspect_fit(src: &Image, max_edge: u32) -> Image {
    let sw = src.width;
    let sh = src.height;
    if sw == 0 || sh == 0 || max_edge == 0 {
        return src.clone();
    }
    if sw <= max_edge && sh <= max_edge {
        return src.clone();
    }
    let (dw, dh) = if sw >= sh {
        let dh = ((sh as u64 * max_edge as u64) / sw as u64).max(1) as u32;
        (max_edge, dh)
    } else {
        let dw = ((sw as u64 * max_edge as u64) / sh as u64).max(1) as u32;
        (dw, max_edge)
    };

    let mut pixels = vec![0u32; (dw as usize).saturating_mul(dh as usize)];
    let src_px = &src.pixels;

    for dy in 0..dh {
        let y0 = ((dy as u64 * sh as u64) / dh as u64) as u32;
        let y1 = ((((dy + 1) as u64 * sh as u64) / dh as u64) as u32)
            .max(y0 + 1)
            .min(sh);
        for dx in 0..dw {
            let x0 = ((dx as u64 * sw as u64) / dw as u64) as u32;
            let x1 = ((((dx + 1) as u64 * sw as u64) / dw as u64) as u32)
                .max(x0 + 1)
                .min(sw);
            let mut sum_a = 0u64;
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = sy as usize * sw as usize;
                for sx in x0..x1 {
                    let p = src_px[row + sx as usize];
                    sum_a += ((p >> 24) & 0xFF) as u64;
                    sum_r += ((p >> 16) & 0xFF) as u64;
                    sum_g += ((p >> 8) & 0xFF) as u64;
                    sum_b += (p & 0xFF) as u64;
                    count += 1;
                }
            }
            let denom = count.max(1);
            let a = ((sum_a + denom / 2) / denom) as u32;
            let r = ((sum_r + denom / 2) / denom) as u32;
            let g = ((sum_g + denom / 2) / denom) as u32;
            let b = ((sum_b + denom / 2) / denom) as u32;
            pixels[dy as usize * dw as usize + dx as usize] = (a << 24) | (r << 16) | (g << 8) | b;
        }
    }

    Image::from_pixels(dw, dh, pixels).unwrap_or_else(|_| src.clone())
}
