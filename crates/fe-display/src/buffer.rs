//! The pixels of one window on the client side.

use fe_ulib::prelude::*;
use fe_ulib::shm::SharedMemory;
use fe_ulib::{Errno, Result};

use crate::request::kind;
use crate::{BufferSpec, Connection, Event, MAX_RECTS, MAX_SIDE, Rect, Request, WindowId};

/// Memory smaller than this is not given back when a window shrinks.
const KEEP_BYTES: usize = 1024 * 1024;

/// The pixels to draw one frame into, from [`WindowBuffer::frame`].
pub struct Frame<'a> {
    /// `width * height` pixels, line after line, 0xAARRGGBB with
    /// premultiplied alpha.
    pub pixels: &'a mut [u32],
    /// Pixels in a line, also the stride.
    pub width: u32,
    /// Lines.
    pub height: u32,
    /// The pixels do not hold the last committed frame, because the window is
    /// new or has another size: draw all of it. Otherwise only what changed
    /// needs to be drawn.
    pub fresh: bool,
}

/// Manages the shared memory of a window and keeps the client from drawing
/// into it while the compositor is copying.
///
/// The order of things is: [`resize`](WindowBuffer::resize) when the window is
/// configured, [`frame`](WindowBuffer::frame) to get the pixels, draw,
/// [`commit`](WindowBuffer::commit), and pass every event to
/// [`handle_event`](WindowBuffer::handle_event), which notices the
/// `FrameDone` that frees the buffer again.
pub struct WindowBuffer {
    window: WindowId,
    width: u32,
    height: u32,
    memory: Option<SharedMemory>,
    /// The size handed out by the last `frame`.
    drawn: Option<(u32, u32)>,
    /// The size of the frame the memory holds, once committed.
    committed: Option<(u32, u32)>,
    /// What the server was told to use: memory, width, height.
    attached: Option<(u64, u32, u32)>,
    /// The serial of the commit that is not done yet.
    pending: Option<u32>,
    serial: u32,
}

impl WindowBuffer {
    /// A buffer without a size for the window.
    pub fn new(window: WindowId) -> WindowBuffer {
        WindowBuffer {
            window,
            width: 0,
            height: 0,
            memory: None,
            drawn: None,
            committed: None,
            attached: None,
            pending: None,
            serial: 0,
        }
    }

    /// The window the buffer belongs to.
    pub fn window(&self) -> WindowId {
        self.window
    }

    /// The width set by [`WindowBuffer::resize`], 0 before that.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height set by [`WindowBuffer::resize`], 0 before that.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether a commit is still waiting for its `FrameDone`.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Set the size of the frames to come, in pixels. It may be called at any
    /// time, also while a frame is pending. `EINVAL` for a side of 0 or above
    /// [`MAX_SIDE`].
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let side = |v| (1..=MAX_SIDE).contains(&v);
        if !side(width) || !side(height) {
            return Err(Errno::EINVAL);
        }
        if (width, height) != (self.width, self.height) {
            (self.width, self.height) = (width, height);
            self.drawn = None;
        }
        Ok(())
    }

    /// The pixels to draw into, or `None` while the last frame is pending or
    /// no size is set. Shared memory is made or replaced here when needed,
    /// `ENOMEM` and the like report that this failed.
    pub fn frame(&mut self) -> Result<Option<Frame<'_>>> {
        if self.pending.is_some() || self.width == 0 {
            return Ok(None);
        }
        let count = self.width as usize * self.height as usize;
        let bytes = count * 4;
        let fits = self
            .memory
            .as_ref()
            .is_some_and(|m| m.len() >= bytes && (m.len() <= KEEP_BYTES || m.len() / 4 <= bytes));
        if !fits {
            // Room to spare when growing, so that dragging an edge does not
            // make new memory for every step.
            let spare = match &self.memory {
                Some(m) if m.len() < bytes => bytes / 4,
                _ => 0,
            };
            self.memory = Some(SharedMemory::create(bytes + spare)?);
            self.committed = None;
        }
        let size = (self.width, self.height);
        let fresh = self.committed != Some(size);
        if fresh {
            // What is drawn now writes over the last frame.
            self.committed = None;
        }
        let memory = self.memory.as_mut().ok_or(Errno::ENOMEM)?;
        let pixels = memory
            .as_u32_mut_slice()
            .get_mut(..count)
            .ok_or(Errno::ENOMEM)?;
        self.drawn = Some(size);
        Ok(Some(Frame {
            pixels,
            width: size.0,
            height: size.1,
            fresh,
        }))
    }

    /// Show what was drawn. `damage` lists what changed since the last commit;
    /// parts outside the window are cut off, and a fresh frame counts as
    /// changed everywhere whatever the list says. Returns the serial.
    ///
    /// `EBUSY` while the last frame is pending, `EINVAL` when
    /// [`frame`](WindowBuffer::frame) was not called since the size changed.
    pub fn commit(&mut self, conn: &mut Connection, damage: &[Rect]) -> Result<u32> {
        if self.pending.is_some() {
            return Err(Errno::EBUSY);
        }
        let size = (self.width, self.height);
        let id = match &self.memory {
            Some(m) if self.drawn == Some(size) => m.id(),
            _ => return Err(Errno::EINVAL),
        };
        let damage = if self.committed == Some(size) {
            clip(damage, self.width, self.height)
        } else {
            vec![Rect {
                x: 0,
                y: 0,
                w: self.width as i32,
                h: self.height as i32,
            }]
        };
        // The memory is announced only now, together with its first frame.
        // So it is never replaced before the server had a chance to open it.
        if self.attached != Some((id, self.width, self.height)) {
            conn.send(&Request::Attach {
                window: self.window,
                buffer: BufferSpec {
                    shm: id,
                    width: self.width,
                    height: self.height,
                    stride_pixels: self.width,
                },
            })?;
            self.attached = Some((id, self.width, self.height));
        }
        let serial = self.serial.wrapping_add(1);
        conn.send(&Request::Commit {
            window: self.window,
            serial,
            damage,
        })?;
        self.serial = serial;
        self.pending = Some(serial);
        self.committed = Some(size);
        Ok(serial)
    }

    /// Take note of an event. True when it ended the wait for a frame, so
    /// that [`frame`](WindowBuffer::frame) gives pixels again. Events of other
    /// windows are ignored.
    pub fn handle_event(&mut self, event: &Event) -> bool {
        match *event {
            Event::FrameDone { window, serial }
                if window == self.window && self.pending == Some(serial) =>
            {
                self.pending = None;
                true
            }
            // The server could not use the memory or the frame. Announce the
            // memory again and draw everything next time. An error about the
            // memory is followed by the answer to the commit, an error about
            // the commit is that answer.
            Event::Error {
                window: Some(window),
                request: refused @ (kind::ATTACH | kind::COMMIT),
                ..
            } if window == self.window => {
                self.attached = None;
                self.committed = None;
                refused == kind::COMMIT && self.pending.take().is_some()
            }
            _ => false,
        }
    }
}

impl core::fmt::Debug for WindowBuffer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("WindowBuffer")
            .field("window", &self.window)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

/// The parts of the rectangles inside the window, at most [`MAX_RECTS`] of
/// them. Too many become the one rectangle around them all.
fn clip(damage: &[Rect], width: u32, height: u32) -> Vec<Rect> {
    let (width, height) = (width as i32, height as i32);
    let inside = damage.iter().filter_map(|r| {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = r.x.saturating_add(r.w).min(width);
        let y1 = r.y.saturating_add(r.h).min(height);
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    });
    let rect = |(x0, y0, x1, y1): (i32, i32, i32, i32)| Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    };
    if inside.clone().count() <= MAX_RECTS {
        return inside.map(rect).collect();
    }
    inside
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
        .map(rect)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn damage_is_cut_to_the_window() {
        let got = clip(
            &[
                r(-5, -5, 10, 10),
                r(95, 40, 100, 100),
                r(200, 0, 5, 5),
                r(3, 3, 0, 4),
                r(3, 3, -2, 4),
                r(i32::MAX, i32::MAX, i32::MAX, i32::MAX),
                r(i32::MIN, 0, i32::MAX, 5),
            ],
            100,
            50,
        );
        assert_eq!(got, [r(0, 0, 5, 5), r(95, 40, 5, 10)]);
    }

    #[test]
    fn too_much_damage_becomes_one_rectangle() {
        let many: Vec<Rect> = (0..MAX_RECTS as i32 + 1).map(|i| r(i, i, 1, 1)).collect();
        assert_eq!(clip(&many, 1000, 1000), [r(0, 0, 257, 257)]);
        assert_eq!(clip(&many[..MAX_RECTS], 1000, 1000).len(), MAX_RECTS);
    }

    #[test]
    fn memory_follows_the_size() {
        let mut buffer = WindowBuffer::new(1);
        assert!(buffer.frame().unwrap().is_none());
        assert_eq!(buffer.resize(0, 5), Err(Errno::EINVAL));
        assert_eq!(buffer.resize(5, MAX_SIDE + 1), Err(Errno::EINVAL));
        let mut len_of = |w: u32, h: u32| {
            buffer.resize(w, h).unwrap();
            let frame = buffer.frame().unwrap().unwrap();
            assert_eq!(frame.pixels.len(), w as usize * h as usize);
            assert!(frame.fresh, "nothing was committed yet");
            buffer.memory.as_ref().unwrap().len()
        };
        let first = len_of(600, 600);
        assert_eq!(first, 600 * 600 * 4);
        // A little larger makes new memory with room to spare, which then
        // serves the next steps.
        let grown = len_of(610, 600);
        assert_eq!(grown, 610 * 600 * 4 * 5 / 4);
        assert_eq!(len_of(640, 600), grown);
        assert_eq!(len_of(500, 500), grown);
        // Much smaller gives memory back.
        assert_eq!(len_of(100, 100), 100 * 100 * 4);
    }

    #[test]
    fn a_frame_of_another_size_spoils_the_last_one() {
        let mut buffer = WindowBuffer::new(1);
        buffer.resize(20, 20).unwrap();
        buffer.frame().unwrap().unwrap();
        // As after a commit.
        buffer.committed = Some((20, 20));
        assert!(!buffer.frame().unwrap().unwrap().fresh);
        // Another size and back without drawing loses nothing.
        buffer.resize(10, 10).unwrap();
        buffer.resize(20, 20).unwrap();
        assert!(!buffer.frame().unwrap().unwrap().fresh);
        // Drawing at the other size writes over the pixels.
        buffer.resize(10, 10).unwrap();
        buffer.frame().unwrap().unwrap().pixels.fill(1);
        buffer.resize(20, 20).unwrap();
        assert!(buffer.frame().unwrap().unwrap().fresh);
    }
}
