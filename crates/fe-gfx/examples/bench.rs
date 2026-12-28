//! Prints how many million pixels per second the common operations reach.
//!
//! `cargo run --release -p fe-gfx --example bench`

use fe_gfx::{
    Color, FillRule, LinearGradient, Mask, Path, Rect, Shadow, ShadowCache, Stroke, Surface,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

const W: i32 = 1280;
const H: i32 = 720;

/// Runs `f`, which touches `pixels` pixels, for about a third of a second.
fn measure(name: &str, pixels: u64, mut f: impl FnMut()) {
    f();
    let start = Instant::now();
    let mut runs = 0u64;
    while start.elapsed() < Duration::from_millis(300) {
        f();
        runs += 1;
    }
    let seconds = start.elapsed().as_secs_f64();
    let mpx = (runs * pixels) as f64 / seconds / 1.0e6;
    let each = seconds * 1000.0 / runs as f64;
    println!("{name:<38} {mpx:>9.0} Mpx/s {each:>9.3} ms per run");
}

fn main() {
    let full = Rect::new(0, 0, W, H);
    let pixels = (W * H) as u64;
    let mut screen = Surface::new(W, H);
    let color = Color::rgb(11, 115, 88);

    let mut opaque = Surface::new(W, H);
    opaque.clear(Color::hex(0xF7F9FB));
    let mut translucent = Surface::new(W, H);
    translucent.clear(color.with_alpha(128));
    let mut window = Surface::new(W, H);
    window.clear(Color::hex(0xF7F9FB));
    for y in (0..H).step_by(20) {
        window.fill_rect(Rect::new(20, y, 600, 8), Color::TRANSPARENT);
    }

    measure("fill, opaque", pixels, || {
        screen.canvas().fill_rect(full, black_box(color));
    });
    measure("blend colour, alpha 128", pixels, || {
        screen
            .canvas()
            .fill_rect(full, black_box(color.with_alpha(128)));
    });
    measure("blit opaque image", pixels, || {
        screen.canvas().blit(black_box(&opaque.image()), 0.0, 0.0);
    });
    measure("blit image with holes", pixels, || {
        screen.canvas().blit(black_box(&window.image()), 0.0, 0.0);
    });
    measure("blit translucent image", pixels, || {
        screen
            .canvas()
            .blit(black_box(&translucent.image()), 0.0, 0.0);
    });
    measure("blit with opacity 128", pixels, || {
        screen
            .canvas()
            .blit_opacity(black_box(&opaque.image()), 0.0, 0.0, 128);
    });
    measure("copy_from (compositor)", pixels, || {
        screen.copy_from(black_box(&opaque.image()), full, 0, 0);
    });

    let mut half = Surface::new(W / 2, H / 2);
    half.clear(color);
    measure("scaled blit, 640x360 to 1280x720", pixels, || {
        screen.canvas().draw_image(black_box(&half.image()), full);
    });
    let mut double = Surface::new(W * 2, H * 2);
    double.clear(color);
    measure("scaled blit, 2560x1440 to 1280x720", pixels, || {
        screen.canvas().draw_image(black_box(&double.image()), full);
    });

    measure("rounded rectangle, 1280x720", pixels, || {
        screen
            .canvas()
            .fill_round_rect(full, 10.0, black_box(color));
    });
    measure("rounded rectangle, 120x30 buttons", 120 * 30 * 100, || {
        let mut c = screen.canvas();
        for i in 0..100 {
            c.fill_round_rect(
                Rect::new(i % 10 * 125, i / 10 * 40, 120, 30),
                6.0,
                black_box(color),
            );
        }
    });
    measure("rounded border, 120x30 buttons", 120 * 30 * 100, || {
        let mut c = screen.canvas();
        for i in 0..100 {
            c.stroke_round_rect(
                Rect::new(i % 10 * 125, i / 10 * 40, 120, 30),
                6.0,
                1.0,
                black_box(color),
            );
        }
    });

    let mut cache = ShadowCache::new();
    let shadow = Shadow::new(Color::rgba(0, 0, 0, 90), 0.0, 8.0, 24.0, 0.0);
    let window_rect = Rect::new(100, 60, 800, 560);
    // Only the fringe is painted, the pixel count is that of the fringe.
    let fringe = (848 * 608 - 800 * 560) as u64;
    measure("shadow of an 800x560 window, cached", fringe, || {
        screen
            .canvas()
            .shadow(window_rect, 10.0, black_box(&shadow), &mut cache);
    });
    measure("shadow, tile rendered anew", fringe, || {
        cache.clear();
        screen
            .canvas()
            .shadow(window_rect, 10.0, black_box(&shadow), &mut cache);
    });

    let gradient = LinearGradient::new(
        (0.0, 0.0),
        (W as f32, H as f32),
        &[(0.0, Color::hex(0x0D1014)), (1.0, Color::hex(0x29303A))],
    );
    measure("linear gradient", pixels, || {
        screen.canvas().fill_rect(full, black_box(&gradient));
    });

    let glyph = vec![180u8; 8 * 14];
    let mask = Mask::new(&glyph, 8, 14, 8).expect("mask");
    measure("text masks, 8x14, 4000 glyphs", 4000 * 8 * 14, || {
        let mut c = screen.canvas();
        for i in 0..4000 {
            let (x, y) = ((i % 150) as f32 * 8.0, (i / 150) as f32 * 18.0);
            c.draw_mask(black_box(&mask), x, y, color);
        }
    });

    let mut circle = Path::new();
    circle.circle(360.0, 360.0, 350.0);
    measure("circle path, radius 350", 384_845, || {
        screen
            .canvas()
            .fill_path(black_box(&circle), FillRule::NonZero, color);
    });
    let icon = Path::from_svg("M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM3 7h18M3 17h18").expect("icon");
    measure("stroked 24 px icon, 100 times", 100 * 24 * 24, || {
        let mut c = screen.canvas();
        for i in 0..100 {
            c.save();
            c.translate((i % 25) as f32 * 30.0, (i / 25) as f32 * 30.0);
            c.stroke_path(black_box(&icon), &Stroke::round(1.75), color);
            c.restore();
        }
    });
    measure("box blur, 320x180, radius 8, 3 passes", 320 * 180, || {
        screen.blur(Rect::new(0, 0, 320, 180), black_box(8), 3);
    });
    black_box(screen.pixels());
}
