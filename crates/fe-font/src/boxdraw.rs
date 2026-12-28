//! Box drawing (U+2500 to U+257F) and block elements (U+2580 to U+259F).
//!
//! All shapes are computed from the cell size alone, so that lines of
//! neighbouring cells meet exactly.

use crate::symbols::Canvas;

/// Arm weights of U+2500 to U+257F, two bits each for left, right, up and
/// down: 0 none, 1 light, 2 heavy, 3 double. Derived from the Unicode names.
/// Dashes, arcs and diagonals are zero and handled by code.
const ARMS: [u8; 128] = [
    0x05, // 2500 light horizontal
    0x0A, // 2501 heavy horizontal
    0x50, // 2502 light vertical
    0xA0, // 2503 heavy vertical
    0x00, // 2504 light triple dash horizontal
    0x00, // 2505 heavy triple dash horizontal
    0x00, // 2506 light triple dash vertical
    0x00, // 2507 heavy triple dash vertical
    0x00, // 2508 light quadruple dash horizontal
    0x00, // 2509 heavy quadruple dash horizontal
    0x00, // 250A light quadruple dash vertical
    0x00, // 250B heavy quadruple dash vertical
    0x44, // 250C light down and right
    0x48, // 250D down light and right heavy
    0x84, // 250E down heavy and right light
    0x88, // 250F heavy down and right
    0x41, // 2510 light down and left
    0x42, // 2511 down light and left heavy
    0x81, // 2512 down heavy and left light
    0x82, // 2513 heavy down and left
    0x14, // 2514 light up and right
    0x18, // 2515 up light and right heavy
    0x24, // 2516 up heavy and right light
    0x28, // 2517 heavy up and right
    0x11, // 2518 light up and left
    0x12, // 2519 up light and left heavy
    0x21, // 251A up heavy and left light
    0x22, // 251B heavy up and left
    0x54, // 251C light vertical and right
    0x58, // 251D vertical light and right heavy
    0x64, // 251E up heavy and right down light
    0x94, // 251F down heavy and right up light
    0xA4, // 2520 vertical heavy and right light
    0x68, // 2521 down light and right up heavy
    0x98, // 2522 up light and right down heavy
    0xA8, // 2523 heavy vertical and right
    0x51, // 2524 light vertical and left
    0x52, // 2525 vertical light and left heavy
    0x61, // 2526 up heavy and left down light
    0x91, // 2527 down heavy and left up light
    0xA1, // 2528 vertical heavy and left light
    0x62, // 2529 down light and left up heavy
    0x92, // 252A up light and left down heavy
    0xA2, // 252B heavy vertical and left
    0x45, // 252C light down and horizontal
    0x46, // 252D left heavy and right down light
    0x49, // 252E right heavy and left down light
    0x4A, // 252F down light and horizontal heavy
    0x85, // 2530 down heavy and horizontal light
    0x86, // 2531 right light and left down heavy
    0x89, // 2532 left light and right down heavy
    0x8A, // 2533 heavy down and horizontal
    0x15, // 2534 light up and horizontal
    0x16, // 2535 left heavy and right up light
    0x19, // 2536 right heavy and left up light
    0x1A, // 2537 up light and horizontal heavy
    0x25, // 2538 up heavy and horizontal light
    0x26, // 2539 right light and left up heavy
    0x29, // 253A left light and right up heavy
    0x2A, // 253B heavy up and horizontal
    0x55, // 253C light vertical and horizontal
    0x56, // 253D left heavy and right vertical light
    0x59, // 253E right heavy and left vertical light
    0x5A, // 253F vertical light and horizontal heavy
    0x65, // 2540 up heavy and down horizontal light
    0x95, // 2541 down heavy and up horizontal light
    0xA5, // 2542 vertical heavy and horizontal light
    0x66, // 2543 left up heavy and right down light
    0x69, // 2544 right up heavy and left down light
    0x96, // 2545 left down heavy and right up light
    0x99, // 2546 right down heavy and left up light
    0x6A, // 2547 down light and up horizontal heavy
    0x9A, // 2548 up light and down horizontal heavy
    0xA6, // 2549 right light and left vertical heavy
    0xA9, // 254A left light and right vertical heavy
    0xAA, // 254B heavy vertical and horizontal
    0x00, // 254C light double dash horizontal
    0x00, // 254D heavy double dash horizontal
    0x00, // 254E light double dash vertical
    0x00, // 254F heavy double dash vertical
    0x0F, // 2550 double horizontal
    0xF0, // 2551 double vertical
    0x4C, // 2552 down single and right double
    0xC4, // 2553 down double and right single
    0xCC, // 2554 double down and right
    0x43, // 2555 down single and left double
    0xC1, // 2556 down double and left single
    0xC3, // 2557 double down and left
    0x1C, // 2558 up single and right double
    0x34, // 2559 up double and right single
    0x3C, // 255A double up and right
    0x13, // 255B up single and left double
    0x31, // 255C up double and left single
    0x33, // 255D double up and left
    0x5C, // 255E vertical single and right double
    0xF4, // 255F vertical double and right single
    0xFC, // 2560 double vertical and right
    0x53, // 2561 vertical single and left double
    0xF1, // 2562 vertical double and left single
    0xF3, // 2563 double vertical and left
    0x4F, // 2564 down single and horizontal double
    0xC5, // 2565 down double and horizontal single
    0xCF, // 2566 double down and horizontal
    0x1F, // 2567 up single and horizontal double
    0x35, // 2568 up double and horizontal single
    0x3F, // 2569 double up and horizontal
    0x5F, // 256A vertical single and horizontal double
    0xF5, // 256B vertical double and horizontal single
    0xFF, // 256C double vertical and horizontal
    0x00, // 256D light arc down and right
    0x00, // 256E light arc down and left
    0x00, // 256F light arc up and left
    0x00, // 2570 light arc up and right
    0x00, // 2571 light diagonal upper right to lower left
    0x00, // 2572 light diagonal upper left to lower right
    0x00, // 2573 light diagonal cross
    0x01, // 2574 light left
    0x10, // 2575 light up
    0x04, // 2576 light right
    0x40, // 2577 light down
    0x02, // 2578 heavy left
    0x20, // 2579 heavy up
    0x08, // 257A heavy right
    0x80, // 257B heavy down
    0x09, // 257C light left and heavy right
    0x90, // 257D light up and heavy down
    0x06, // 257E heavy left and light right
    0x60, // 257F heavy up and light down
];

const LIGHT: u8 = 1;
const HEAVY: u8 = 2;
const DOUBLE: u8 = 3;

/// Stroke positions shared by all characters of one cell size.
struct Grid {
    w: i32,
    h: i32,
    /// Light and heavy thickness.
    t: i32,
    heavy: i32,
    /// Left and top edge of a light stroke.
    x: i32,
    y: i32,
    /// Left and top edge of a heavy stroke.
    hx: i32,
    hy: i32,
}

impl Grid {
    fn new(w: i32, h: i32) -> Grid {
        let t = ((w + 4) / 8).max(1);
        let heavy = ((w + 2) / 4).max(t + 1);
        Grid {
            w,
            h,
            t,
            heavy,
            x: (w - t) / 2,
            y: (h - t) / 2,
            hx: (w - heavy) / 2,
            hy: (h - heavy) / 2,
        }
    }
}

/// Draw a character of U+2500 to U+259F. Returns false for other characters.
pub(crate) fn draw(canvas: &mut Canvas, c: char) -> bool {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let code = u32::from(c);
    let g = Grid::new(w, h);
    match code {
        0x2504..=0x250B => {
            let n = if code < 0x2508 { 3 } else { 4 };
            let k = code - 0x2504;
            dashes(canvas, &g, n, k % 2 == 1, k % 4 >= 2);
        }
        0x254C..=0x254F => {
            let k = code - 0x254C;
            dashes(canvas, &g, 2, k % 2 == 1, k >= 2);
        }
        0x256D..=0x2570 => {
            // Down and right, down and left, up and left, up and right.
            let (right, down) = [(true, true), (false, true), (false, false), (true, false)]
                [(code - 0x256D) as usize];
            arc(canvas, &g, right, down);
        }
        0x2571..=0x2573 => {
            if code != 0x2572 {
                diagonal(canvas, &g, (w as f32, 0.0), (0.0, h as f32));
            }
            if code != 0x2571 {
                diagonal(canvas, &g, (0.0, 0.0), (w as f32, h as f32));
            }
        }
        0x2500..=0x257F => arms(canvas, &g, ARMS[(code - 0x2500) as usize]),
        0x2580..=0x259F => block(canvas, code),
        _ => return false,
    }
    true
}

/// Lines from the centre to the sides.
fn arms(canvas: &mut Canvas, g: &Grid, packed: u8) {
    let [left, right, up, down] = [0, 2, 4, 6].map(|s| (packed >> s) & 3);
    let both_double = |a: u8, b: u8| a == DOUBLE && b == DOUBLE;
    let any_double = |a: u8, b: u8| a == DOUBLE || b == DOUBLE;

    // Double lines first: two outer edges with the space between them cut out,
    // which makes every kind of junction come out right.
    let horizontal_from = if any_double(up, down) { g.x - g.t } else { g.x };
    let horizontal_to = if any_double(up, down) {
        g.x + 2 * g.t
    } else {
        g.x + g.t
    };
    let vertical_from = if any_double(left, right) {
        g.y - g.t
    } else {
        g.y
    };
    let vertical_to = if any_double(left, right) {
        g.y + 2 * g.t
    } else {
        g.y + g.t
    };
    if left == DOUBLE {
        canvas.fill(0, g.y - g.t, horizontal_to, g.y + 2 * g.t, 255);
    }
    if right == DOUBLE {
        canvas.fill(horizontal_from, g.y - g.t, g.w, g.y + 2 * g.t, 255);
    }
    if up == DOUBLE {
        canvas.fill(g.x - g.t, 0, g.x + 2 * g.t, vertical_to, 255);
    }
    if down == DOUBLE {
        canvas.fill(g.x - g.t, vertical_from, g.x + 2 * g.t, g.h, 255);
    }
    if left == DOUBLE {
        canvas.fill(0, g.y, g.x + g.t, g.y + g.t, 0);
    }
    if right == DOUBLE {
        canvas.fill(g.x, g.y, g.w, g.y + g.t, 0);
    }
    if up == DOUBLE {
        canvas.fill(g.x, 0, g.x + g.t, g.y + g.t, 0);
    }
    if down == DOUBLE {
        canvas.fill(g.x, g.y, g.x + g.t, g.h, 0);
    }

    // Where a single arm ends. It covers the single lines it meets, and stops
    // at or crosses double lines depending on the shape of the junction.
    // Returns the span (start, end) of the joint along the arm's axis.
    let joint = |a: u8, b: u8, opposite: u8, centre: i32, heavy_start: i32| -> (i32, i32) {
        if both_double(a, b) {
            if opposite == 0 {
                // A tee into a double line stops at the near line.
                (centre + g.t, centre)
            } else {
                (centre, centre + g.t)
            }
        } else if any_double(a, b) {
            // A corner reaches the far line.
            (centre - g.t, centre + 2 * g.t)
        } else if a == HEAVY || b == HEAVY {
            (heavy_start, heavy_start + g.heavy)
        } else {
            (centre, centre + g.t)
        }
    };
    let row = |weight: u8| match weight {
        LIGHT => Some((g.y, g.y + g.t)),
        HEAVY => Some((g.hy, g.hy + g.heavy)),
        _ => None,
    };
    let column = |weight: u8| match weight {
        LIGHT => Some((g.x, g.x + g.t)),
        HEAVY => Some((g.hx, g.hx + g.heavy)),
        _ => None,
    };
    // Half lines without a partner stop just past the centre.
    let own_column = |arm: u8| if arm == HEAVY { g.hx } else { g.x };
    let own_row = |arm: u8| if arm == HEAVY { g.hy } else { g.y };

    if let Some((y0, y1)) = row(left) {
        let end = if up == 0 && down == 0 {
            own_column(left) + if left == HEAVY { g.heavy } else { g.t }
        } else {
            joint(up, down, right, g.x, g.hx).1
        };
        canvas.fill(0, y0, end, y1, 255);
    }
    if let Some((y0, y1)) = row(right) {
        let start = if up == 0 && down == 0 {
            own_column(right)
        } else {
            joint(up, down, left, g.x, g.hx).0
        };
        canvas.fill(start, y0, g.w, y1, 255);
    }
    if let Some((x0, x1)) = column(up) {
        let end = if left == 0 && right == 0 {
            own_row(up) + if up == HEAVY { g.heavy } else { g.t }
        } else {
            joint(left, right, down, g.y, g.hy).1
        };
        canvas.fill(x0, 0, x1, end, 255);
    }
    if let Some((x0, x1)) = column(down) {
        let start = if left == 0 && right == 0 {
            own_row(down)
        } else {
            joint(left, right, up, g.y, g.hy).0
        };
        canvas.fill(x0, start, x1, g.h, 255);
    }
}

/// A broken line with `n` dashes. The gaps are split between both ends, so the
/// rhythm continues into the next cell.
fn dashes(canvas: &mut Canvas, g: &Grid, n: i32, heavy: bool, vertical: bool) {
    let length = if vertical { g.h } else { g.w };
    let gap = (length / (n * 3)).max(1);
    let thick = if heavy { g.heavy } else { g.t };
    for i in 0..n {
        let from = i * length / n + gap / 2;
        let to = ((i + 1) * length / n - (gap - gap / 2)).max(from + 1);
        if vertical {
            let x = if heavy { g.hx } else { g.x };
            canvas.fill(x, from, x + thick, to, 255);
        } else {
            let y = if heavy { g.hy } else { g.y };
            canvas.fill(from, y, to, y + thick, 255);
        }
    }
}

/// A rounded corner joining the middle of two sides.
fn arc(canvas: &mut Canvas, g: &Grid, right: bool, down: bool) {
    const STEPS: usize = 12;
    let half = g.t as f32 * 0.5;
    // Centre lines of the strokes.
    let mx = g.x as f32 + half;
    let my = g.y as f32 + half;
    // One pixel stays straight at each end, so the arc meets lines cleanly.
    let room = mx.min(g.w as f32 - mx).min(my).min(g.h as f32 - my);
    let radius = (room - 1.0).max(half);
    // Work in coordinates that grow from the corner towards the two arms.
    let sx = if right { 1.0 } else { -1.0 };
    let sy = if down { 1.0 } else { -1.0 };
    let end_x = if right { g.w as f32 - mx } else { mx };
    let end_y = if down { g.h as f32 - my } else { my };
    let at = |u: f32, v: f32| (mx + sx * u, my + sy * v);

    let mut points = [(0.0, 0.0); 2 * (STEPS + 1) + 4];
    let mut n = 0;
    let mut push = |p: (f32, f32)| {
        points[n] = p;
        n += 1;
    };
    let turn = |i: usize, r: f32| {
        let a = core::f32::consts::FRAC_PI_2 * i as f32 / STEPS as f32;
        at(radius - r * libm::cosf(a), radius - r * libm::sinf(a))
    };
    // Outer side from the vertical arm to the horizontal one, then back.
    push(at(-half, end_y));
    for i in 0..=STEPS {
        push(turn(i, radius + half));
    }
    push(at(end_x, -half));
    push(at(end_x, half));
    for i in (0..=STEPS).rev() {
        push(turn(i, radius - half));
    }
    push(at(half, end_y));
    canvas.polygon(&points);
}

fn diagonal(canvas: &mut Canvas, g: &Grid, a: (f32, f32), b: (f32, f32)) {
    canvas.stroke(&[a, b], g.t as f32);
}

/// `k` eighths of `length`, rounded, at least one pixel.
fn eighths(length: i32, k: i32) -> i32 {
    ((length * k + 4) / 8).max(1)
}

fn block(canvas: &mut Canvas, code: u32) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    // Halves split at the same pixel as the matching eighths.
    let mid_x = eighths(w, 4);
    let mid_y = h - eighths(h, 4);
    let k = |base: u32| (code - base) as i32;
    match code {
        0x2580 => canvas.fill(0, 0, w, mid_y, 255),
        0x2581..=0x2588 => canvas.fill(0, h - eighths(h, k(0x2580)), w, h, 255),
        0x2589..=0x258F => canvas.fill(0, 0, eighths(w, 8 - k(0x2588)), h, 255),
        0x2590 => canvas.fill(mid_x, 0, w, h, 255),
        0x2591..=0x2593 => canvas.fill(0, 0, w, h, [64, 128, 192][k(0x2591) as usize]),
        0x2594 => canvas.fill(0, 0, w, eighths(h, 1), 255),
        0x2595 => canvas.fill(w - eighths(w, 1), 0, w, h, 255),
        _ => {
            // Quadrants: upper left 1, upper right 2, lower left 4, lower
            // right 8, for U+2596 to U+259F.
            const QUADRANTS: [u8; 10] = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14];
            let q = QUADRANTS[k(0x2596) as usize];
            if q & 1 != 0 {
                canvas.fill(0, 0, mid_x, mid_y, 255);
            }
            if q & 2 != 0 {
                canvas.fill(mid_x, 0, w, mid_y, 255);
            }
            if q & 4 != 0 {
                canvas.fill(0, mid_y, mid_x, h, 255);
            }
            if q & 8 != 0 {
                canvas.fill(mid_x, mid_y, w, h, 255);
            }
        }
    }
}
