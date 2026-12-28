# fe-theme

How Ferrite looks: themes, colours, sizes and text styles, line icons,
application icons, the logo, pointer shapes and computed wallpapers. `no_std`
with `alloc`, draws through `fe-gfx`.

## Example

```rust
use fe_gfx::{Rect, Surface};
use fe_theme::{Theme, Wallpaper, WallpaperColors, draw_app_icon, draw_icon, scaled};

// The names are those of appearance.conf. A damaged file still gives a theme.
let theme = Theme::load_or_default("core-dark", "enamel", 13);

let mut screen = Surface::new(640, 360);
Wallpaper::CorePlane.render(&mut screen, &WallpaperColors::for_theme(&theme));

let mut canvas = screen.canvas();
canvas.fill_round_rect(
    Rect::new(40, 40, 240, 120),
    theme.metrics.radius_window,
    theme.colors.surface,
);
draw_app_icon(&mut canvas, "files", Rect::new(56, 56, 48, 48));
draw_icon(&mut canvas, "search", Rect::new(120, 72, 16, 16), theme.colors.text2);

// Text styles hold logical sizes, scale them for the display.
let style = scaled(theme.fonts.body, 1.25);
assert_eq!(style.size, 16.25);
```

## What is where

| Item | Use |
|---|---|
| `Theme` | `colors`, `metrics`, `fonts`, `shadows`, `terminal`, `syntax`. `load`, `load_or_default`, `new` |
| `ThemeId`, `Accent`, `theme_names`, `accent_names` | the 6 themes and 6 accents, for choosers |
| `motion` | 120 and 160 ms and the ease out curve. Skip motion when `reduce_motion` is set |
| `draw_icon`, `has_icon`, `icon_names`, `icon_for_file` | about 150 line icons |
| `draw_app_icon`, `app_icon_names`, `app_icon_color` | application icons |
| `draw_logo`, `draw_wordmark`, `draw_logo_lockup` | the mark, flat or outline, and the word |
| `pointer` | pointer images with hot spots |
| `Wallpaper` | `render`, `to_surface` (also thumbnails), `painter` for bands |
| `readable_on`, `text_on` | keep text readable on colours of your own |

## Colours

Text goes on backgrounds like this, and a test checks every pair in every theme
with every accent:

* `text` and `text2` on everything: surfaces, hover, selection, soft colours.
* Small coloured text uses `accent_text`, `copper_text`, `ok_text`,
  `warn_text`, `danger_text`, `info_text`.
* `accent`, `copper`, `ok`, `warn`, `danger`, `info` are for fills, icons,
  borders and large text. They reach 4.5 to 1 only on `surface`, elsewhere
  3 to 1.
* Text on such a fill uses `on_accent`, `on_copper`, `on_ok` and so on.
* `text3` is for placeholders and disabled things. It is exempt.

The focus ring is `focus_ring`, `metrics.focus_width` wide,
`metrics.focus_gap` outside the control.

## Icon names

Files: `file`, `file-text`, `file-code`, `file-image`, `file-audio`,
`file-video`, `file-archive`, `file-pdf`, `file-program`, `file-config`,
`file-font`, `file-link`, `file-unknown`. `icon_names()` lists the rest.
Window buttons are `minimise`, `maximise`, `restore` and `close`. A few other
spellings work too, such as `trash` and `minimize`.

## Limits

* Wallpapers are computed pixel by pixel on one core: about 0.2 to 0.9 s for
  1920 by 1080 on a laptop, several times that on the Pi. Draw once, keep the
  surface. `painter` can spread the work over threads.
* `draw_icon` and the others parse their path data on each call. That is small
  next to the drawing, but icons that are drawn every frame can be cached.
* `draw_logo` makes a temporary surface for each call.
* The word mark is its own lettering and only says "Ferrite".

## Contact sheets

```text
cargo run --release -p fe-theme --example sheets -- [directory] [icons apps logo pointers palettes walls]
```
