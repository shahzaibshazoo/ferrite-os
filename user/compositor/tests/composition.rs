//! Pixel-exact equivalence tests comparing damage-based + occlusion-culled
//! composition against full-frame unculled composition, plus idle/FPS pacing
//! and 1920x1080 window-move frame time measurement.

use compositor::{Compositor, CompositorConfig, FRAME_INTERVAL, Output};
use fe_abi::input::{BTN_LEFT, KEY_LEFTALT, KEY_TAB};
use fe_display::{
    BufferSpec, Input, KeyAction, Request, Size, StateRequest, WindowId, WindowKind, WindowSpec,
};
use fe_gfx::Color;
use fe_ulib::abi::sys::Rect as AbiRect;
use fe_ulib::shm::SharedMemory;
use fe_ulib::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi - lo) as u64) as i32
    }
}

struct MockWindow {
    cid: u32,
    wid: WindowId,
    shm: SharedMemory,
    w: u32,
    h: u32,
    serial: u32,
}

fn fill_pattern(pixels: &mut [u32], w: u32, h: u32, color: Color, translucent: bool) {
    let base = color.premultiplied();
    let alt = color.darken(0.2).premultiplied();
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let checker = ((x / 16) + (y / 16)) % 2 == 0;
            let px = if checker { base } else { alt };
            if translucent && x < w / 3 {
                // Premultiplied ~50% alpha band on the left third.
                let half = Color::rgba(color.r, color.g, color.b, 128).premultiplied();
                pixels[idx] = half;
            } else {
                pixels[idx] = px;
            }
        }
    }
}

fn assert_pixels_exact(comp: &mut Compositor, now: Instant, label: &str) {
    let reference = comp.render_reference_full(now);
    let front = comp
        .output()
        .memory_surface()
        .expect("headless memory output");
    assert_eq!(front.width(), reference.width(), "{label}: width mismatch");
    assert_eq!(
        front.height(),
        reference.height(),
        "{label}: height mismatch"
    );

    let fp = front.pixels();
    let rp = reference.pixels();
    if fp != rp {
        let mut diffs = 0usize;
        let mut first = None;
        let w = front.width() as usize;
        for (i, (&a, &b)) in fp.iter().zip(rp.iter()).enumerate() {
            if a != b {
                diffs += 1;
                if first.is_none() {
                    first = Some((i % w, i / w, a, b));
                }
            }
        }
        panic!(
            "{label}: {diffs} mismatched pixels; first at {:?} (front vs ref)",
            first
        );
    }
}

#[test]
fn randomized_damage_and_occlusion_match_full_composition() {
    let themes = ["core-light", "core-dark", "high-contrast"];
    let scales = [100u32, 125u32];

    for seed in 1u64..=12 {
        let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1));
        let mut cfg = CompositorConfig {
            screen: Size::new(640, 440),
            headless: true,
            session_uid: 1000,
            ..CompositorConfig::default()
        };
        cfg.appearance.theme = themes[(seed as usize) % themes.len()].to_owned();
        cfg.appearance.scale_percent = scales[(seed as usize) % scales.len()];
        cfg.appearance.reduce_motion = true;

        let out = Output::memory(cfg.screen.width, cfg.screen.height).unwrap();
        let mut comp = Compositor::with_output(cfg, out).unwrap();
        let mut now = Instant::now();
        comp.render_if_due(now, true).unwrap();
        assert_pixels_exact(&mut comp, now, "initial empty desktop");

        let cid_priv = comp.add_client(1000, "org.ferrite.desktop").unwrap();
        let cid_app = comp.add_client(1000, "org.ferrite.demo").unwrap();

        let mut mocks: Vec<MockWindow> = Vec::new();
        let mut next_wid = 1u32;

        // Optional top bar.
        if seed % 2 == 0 {
            let wid = next_wid;
            next_wid += 1;
            let w = 640u32;
            let h = 36u32;
            let mut shm = SharedMemory::create((w * h * 4) as usize).unwrap();
            fill_pattern(
                shm.as_u32_mut_slice(),
                w,
                h,
                Color::rgba(32, 42, 56, 235),
                false,
            );
            comp.handle_request(
                cid_priv,
                Request::CreateWindow {
                    window: wid,
                    spec: WindowSpec::new(WindowKind::Bar, w, h, "Bar"),
                },
                now,
            );
            comp.handle_request(
                cid_priv,
                Request::SetReserved {
                    window: wid,
                    edge: fe_display::ScreenEdge::Top,
                    size: h,
                },
                now,
            );
            comp.handle_request(
                cid_priv,
                Request::Attach {
                    window: wid,
                    buffer: BufferSpec {
                        shm: shm.id(),
                        width: w,
                        height: h,
                        stride_pixels: w,
                    },
                },
                now,
            );
            comp.handle_request(
                cid_priv,
                Request::Commit {
                    window: wid,
                    serial: 1,
                    damage: Vec::new(),
                },
                now,
            );
            mocks.push(MockWindow {
                cid: cid_priv,
                wid,
                shm,
                w,
                h,
                serial: 1,
            });
        }

        // Spawn 4 to 6 overlapping normal/dialog/notification windows with mixed opacity.
        let win_count = rng.range(4, 7) as usize;
        for i in 0..win_count {
            let wid = next_wid;
            next_wid += 1;
            let w = rng.range(160, 300) as u32;
            let h = rng.range(100, 200) as u32;
            let translucent = i % 3 == 1;
            let partial_opaque = i % 3 == 2;
            let col = Color::rgb(
                rng.range(40, 220) as u8,
                rng.range(40, 220) as u8,
                rng.range(40, 220) as u8,
            );
            let mut shm = SharedMemory::create((w * h * 4) as usize).unwrap();
            fill_pattern(
                shm.as_u32_mut_slice(),
                w,
                h,
                col,
                translucent || partial_opaque,
            );

            let kind = if i == win_count - 1 && !mocks.is_empty() && seed % 3 == 0 {
                let parent = mocks
                    .iter()
                    .find(|m| m.cid == cid_app)
                    .map_or(wid, |m| m.wid);
                if parent != wid {
                    WindowKind::Dialog { parent }
                } else {
                    WindowKind::Normal
                }
            } else {
                WindowKind::Normal
            };
            let mut spec = WindowSpec::new(kind, w, h, &format!("Window {seed}-{i}"));
            spec.icon = ["terminal", "files", "textedit", "settings"][i % 4].to_owned();

            comp.handle_request(cid_app, Request::CreateWindow { window: wid, spec }, now);
            let opaque_rects = if !translucent && !partial_opaque {
                vec![AbiRect {
                    x: 0,
                    y: 0,
                    w: w as i32,
                    h: h as i32,
                }]
            } else if partial_opaque {
                // Right two-thirds declared opaque, left third translucent.
                vec![AbiRect {
                    x: (w / 3) as i32,
                    y: 0,
                    w: (w - w / 3) as i32,
                    h: h as i32,
                }]
            } else {
                Vec::new()
            };
            comp.handle_request(
                cid_app,
                Request::SetOpaqueRegion {
                    window: wid,
                    rects: opaque_rects,
                },
                now,
            );
            comp.handle_request(
                cid_app,
                Request::Attach {
                    window: wid,
                    buffer: BufferSpec {
                        shm: shm.id(),
                        width: w,
                        height: h,
                        stride_pixels: w,
                    },
                },
                now,
            );
            comp.handle_request(
                cid_app,
                Request::Commit {
                    window: wid,
                    serial: 1,
                    damage: Vec::new(),
                },
                now,
            );
            mocks.push(MockWindow {
                cid: cid_app,
                wid,
                shm,
                w,
                h,
                serial: 1,
            });
            now += FRAME_INTERVAL;
            comp.render_if_due(now, true).unwrap();
            assert_pixels_exact(&mut comp, now, &format!("seed={seed} create={i}"));
        }

        // Perform 25 random mutations (moves, partial damage commits, raises, title updates,
        // pointer motions, switcher toggles, maximize/restore) and verify exact pixel match.
        for step in 0..25 {
            now += FRAME_INTERVAL;
            let op = rng.range(0, 7);
            match op {
                0 => {
                    // Move a window.
                    let idx = rng.range(0, mocks.len() as i32) as usize;
                    let m = &mocks[idx];
                    if m.cid == cid_app {
                        let nx = rng.range(10, 420);
                        let ny = rng.range(45, 280);
                        comp.handle_request(
                            cid_app,
                            Request::Move {
                                window: m.wid,
                                x: nx,
                                y: ny,
                            },
                            now,
                        );
                    }
                }
                1 => {
                    // Partial damage commit inside a window buffer.
                    let idx = rng.range(0, mocks.len() as i32) as usize;
                    let m = &mut mocks[idx];
                    let rx = rng.range(0, (m.w as i32 - 20).max(1));
                    let ry = rng.range(0, (m.h as i32 - 20).max(1));
                    let rw = rng.range(10, (m.w as i32 - rx).max(11));
                    let rh = rng.range(10, (m.h as i32 - ry).max(11));
                    let patch = Color::rgb(
                        rng.range(0, 255) as u8,
                        rng.range(0, 255) as u8,
                        rng.range(0, 255) as u8,
                    )
                    .premultiplied();
                    let pixels = m.shm.as_u32_mut_slice();
                    for y in ry..(ry + rh).min(m.h as i32) {
                        for x in rx..(rx + rw).min(m.w as i32) {
                            pixels[(y as u32 * m.w + x as u32) as usize] = patch;
                        }
                    }
                    m.serial += 1;
                    comp.handle_request(
                        m.cid,
                        Request::Commit {
                            window: m.wid,
                            serial: m.serial,
                            damage: vec![AbiRect {
                                x: rx,
                                y: ry,
                                w: rw,
                                h: rh,
                            }],
                        },
                        now,
                    );
                }
                2 => {
                    // Raise a random app window.
                    let idx = rng.range(0, mocks.len() as i32) as usize;
                    let m = &mocks[idx];
                    if m.cid == cid_app {
                        comp.handle_request(cid_app, Request::Raise { window: m.wid }, now);
                    }
                }
                3 => {
                    // Move pointer across title bars and content.
                    let px = rng.range(0, 639);
                    let py = rng.range(0, 439);
                    comp.handle_injected_input(Input::PointerMotion { x: px, y: py }, now);
                }
                4 => {
                    // Update title text.
                    let idx = rng.range(0, mocks.len() as i32) as usize;
                    let m = &mocks[idx];
                    if m.cid == cid_app {
                        comp.handle_request(
                            cid_app,
                            Request::SetTitle {
                                window: m.wid,
                                title: format!("Updated #{step}"),
                            },
                            now,
                        );
                    }
                }
                5 => {
                    // Toggle Alt+Tab switcher open and closed.
                    comp.handle_injected_input(
                        Input::Key {
                            code: KEY_LEFTALT,
                            action: KeyAction::Pressed,
                        },
                        now,
                    );
                    comp.handle_injected_input(
                        Input::Key {
                            code: KEY_TAB,
                            action: KeyAction::Pressed,
                        },
                        now,
                    );
                    comp.render_if_due(now, true).unwrap();
                    assert_pixels_exact(
                        &mut comp,
                        now,
                        &format!("seed={seed} step={step} switcher"),
                    );
                    comp.handle_injected_input(
                        Input::Key {
                            code: KEY_TAB,
                            action: KeyAction::Released,
                        },
                        now,
                    );
                    comp.handle_injected_input(
                        Input::Key {
                            code: KEY_LEFTALT,
                            action: KeyAction::Released,
                        },
                        now,
                    );
                }
                _ => {
                    // Toggle maximize / restore on a random app window.
                    let idx = rng.range(0, mocks.len() as i32) as usize;
                    let m = &mocks[idx];
                    if m.cid == cid_app {
                        let req = if step % 2 == 0 {
                            StateRequest::Maximize
                        } else {
                            StateRequest::Restore
                        };
                        comp.handle_request(
                            cid_app,
                            Request::SetState {
                                window: m.wid,
                                state: req,
                            },
                            now,
                        );
                    }
                }
            }

            comp.tick(now);
            comp.render_if_due(now, true).unwrap();
            assert_pixels_exact(&mut comp, now, &format!("seed={seed} step={step} op={op}"));
        }

        // Click-drag test: drag a window title bar and check exact match mid-drag and after drop.
        if let Some(first_app) = comp.windows().iter().rev().find(|w| w.client_id == cid_app)
            && let Some(tb) = first_app.title_bar_rect(&comp.frame_metrics())
        {
            let sx = tb.x + 40;
            let sy = tb.y + tb.h / 2;
            comp.handle_injected_input(Input::PointerMotion { x: sx, y: sy }, now);
            comp.handle_injected_input(
                Input::Button {
                    button: BTN_LEFT,
                    pressed: true,
                },
                now,
            );
            comp.handle_injected_input(
                Input::PointerMotion {
                    x: sx + 30,
                    y: sy + 20,
                },
                now,
            );
            comp.render_if_due(now, true).unwrap();
            assert_pixels_exact(&mut comp, now, &format!("seed={seed} mid-drag"));
            comp.handle_injected_input(
                Input::Button {
                    button: BTN_LEFT,
                    pressed: false,
                },
                now,
            );
            comp.render_if_due(now, true).unwrap();
            assert_pixels_exact(&mut comp, now, &format!("seed={seed} post-drag"));
        }
    }
}

#[test]
fn idle_sleep_and_fps_cap() {
    let mut cfg = CompositorConfig {
        screen: Size::new(640, 480),
        headless: true,
        session_uid: 1000,
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = true;
    let out = Output::memory(640, 480).unwrap();
    let mut comp = Compositor::with_output(cfg, out).unwrap();

    let t0 = Instant::now();
    assert!(comp.render_if_due(t0, false).unwrap());
    // Immediately after presenting all damage, compositor is completely idle.
    assert!(!comp.needs_render());
    assert!(comp.next_wake(t0).is_none());
    assert!(
        !comp
            .render_if_due(t0 + Duration::from_millis(5), false)
            .unwrap()
    );

    // Trigger pointer motion: damage queued, but frame pacing blocks render before FRAME_INTERVAL.
    let t1 = t0 + Duration::from_millis(4);
    comp.handle_injected_input(Input::PointerMotion { x: 100, y: 100 }, t1);
    assert!(comp.needs_render());
    assert!(comp.next_wake(t1).is_some());
    assert!(!comp.render_if_due(t1, false).unwrap());

    // Once FRAME_INTERVAL elapses, render proceeds and compositor returns to idle.
    let t2 = t0 + FRAME_INTERVAL + Duration::from_millis(1);
    assert!(comp.render_if_due(t2, false).unwrap());
    assert!(!comp.needs_render());
    assert!(comp.next_wake(t2).is_none());
}

#[test]
fn benchmark_1920x1080_window_move_frame_time() {
    let mut cfg = CompositorConfig {
        screen: Size::new(1920, 1080),
        headless: true,
        session_uid: 1000,
        ..CompositorConfig::default()
    };
    cfg.appearance.reduce_motion = true;
    let out = Output::memory(1920, 1080).unwrap();
    let mut comp = Compositor::with_output(cfg, out).unwrap();

    let now = Instant::now();
    let cid = comp.add_client(1000, "org.ferrite.bench").unwrap();
    let mut shms = Vec::new();
    let colors = [
        Color::rgb(245, 247, 250),
        Color::rgb(30, 36, 46),
        Color::rgb(235, 240, 246),
        Color::rgb(42, 52, 66),
    ];

    for (i, &col) in colors.iter().enumerate() {
        let wid = (i + 1) as u32;
        let w = 800u32;
        let h = 520u32;
        let mut shm = SharedMemory::create((w * h * 4) as usize).unwrap();
        shm.as_u32_mut_slice().fill(col.premultiplied());
        comp.handle_request(
            cid,
            Request::CreateWindow {
                window: wid,
                spec: WindowSpec::new(WindowKind::Normal, w, h, &format!("App {i}")),
            },
            now,
        );
        comp.handle_request(
            cid,
            Request::SetOpaqueRegion {
                window: wid,
                rects: vec![AbiRect {
                    x: 0,
                    y: 0,
                    w: w as i32,
                    h: h as i32,
                }],
            },
            now,
        );
        comp.handle_request(
            cid,
            Request::Attach {
                window: wid,
                buffer: BufferSpec {
                    shm: shm.id(),
                    width: w,
                    height: h,
                    stride_pixels: w,
                },
            },
            now,
        );
        comp.handle_request(
            cid,
            Request::Commit {
                window: wid,
                serial: 1,
                damage: Vec::new(),
            },
            now,
        );
        shms.push(shm);
    }

    // Warm up caches (shadows, glyphs, wallpaper).
    comp.render_if_due(now, true).unwrap();

    // Move the top window across 30 frames at 1920x1080 and record timings.
    let mut frame_us: Vec<u64> = Vec::with_capacity(30);
    let mut x = 180;
    let mut y = 120;
    for step in 0..30 {
        x += 16;
        y += 8;
        let t = now + Duration::from_millis((step + 1) * 17);
        comp.handle_request(cid, Request::Move { window: 4, x, y }, t);
        comp.render_if_due(t, true).unwrap();
        let st = comp.stats();
        frame_us.push(st.last_compose_us + st.last_flush_us);
    }

    frame_us.sort_unstable();
    let sum: u64 = frame_us.iter().sum();
    let avg_us = sum / frame_us.len() as u64;
    let median_us = frame_us[frame_us.len() / 2];
    let max_us = *frame_us.last().unwrap();
    eprintln!(
        "1920x1080 window-move frame time (30 frames): avg={}us ({:.2}ms) median={}us ({:.2}ms) max={}us ({:.2}ms)",
        avg_us,
        avg_us as f64 / 1000.0,
        median_us,
        median_us as f64 / 1000.0,
        max_us,
        max_us as f64 / 1000.0
    );
    // Sanity bound: must stay responsive even on virtualized CPU.
    assert!(
        avg_us < 100_000,
        "average 1920x1080 window move frame exceeded 100ms: {avg_us}us"
    );
    drop(shms);
}
