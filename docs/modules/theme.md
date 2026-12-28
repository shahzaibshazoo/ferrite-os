# fe-theme, colours, icons, logo and wallpapers

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-theme`
* Builds on: [gfx](gfx.md), [font](font.md)

## Task

This crate decides how the system looks. Follow the visual language in DESIGN.md exactly and give it your best design work. It should look like one careful designer made everything.
- Theme with all colour roles of the table plus derived ones (hover, pressed, selection, focus ring, scrollbar, title bar active and inactive, shadow parameters, 16 terminal colours that fit the theme, syntax colours for the editors), metrics (spacing, radii, control heights, font sizes) and font styles. Themes: Core Light, Core Dark, Basalt, Paper, Moss, High contrast. Accents: Enamel, Copper, Cobalt, Plum, Amber, Steel, each adapted to light and dark so that the contrast rules hold. load(name, accent, font size), list of names, tests that check the contrast of every text and background pair in every combination.
- Icons as path data on a 24 pixel grid, 1.75 pixel strokes, round ends, consistent optical size: at least 90 symbols for file types, folders (home, documents, downloads, pictures, music, videos), actions (new, open, save, copy, cut, paste, delete, rename, undo, redo, search, settings, refresh, share, print, zoom in and out, rotate, play, pause, stop), navigation (chevrons, arrows, menu, close, minimise, maximise, restore), status (ethernet connected and disconnected, network activity, volume, bell, lock, power, restart, sleep, user, users, clock, calendar, sun, moon, temperature, processor, memory, disk, usb, warning, error, information, check), editing and drawing tools (pencil, brush, eraser, bucket, line, rectangle, ellipse, text, picker, crop). draw_icon(canvas, name, rect, color), crisp at 16, 20 and 24.
- Application icons for terminal, files, textedit, settings, monitor, calculator, clock, viewer, paint, mines, snake, blocks, help and a generic one, sizes 20 to 96.
- The logo (ring with a wire) as outline and flat version, with the word mark.
- Pointer shapes with outline and small shadow at 1x and 2x with hot spots: arrow, text, hand, move, resize in four directions, wait, crosshair, not allowed.
- Wallpapers Core plane, Field lines, Domains and Strata, each light and dark, computed for any size and also as thumbnails, deterministic. They have to be beautiful and calm enough to sit behind windows: fine line work, restrained contrast, no banding (dither). Core plane shows rings with convincing form threaded by wires that pass over and under. A 1920 x 1080 wallpaper must be computed in less than about 1.5 seconds on the laptop, report the time.
Render contact sheets for everything (all icons at 16, 20, 24 and 48, all application icons, palettes, pointers, every wallpaper at 1280 x 720) to PNG in examples, look at them, and improve them several times. Compare icons for equal visual weight and alignment. Be a harsh judge.

## Notes for users of this module

Theme: Theme::load(name, accent, font_size) -> Result<Theme, LoadError>, load_or_default(..), new(ThemeId, Accent, u32). Ids: core-light, core-dark, basalt, paper, moss, high-contrast. Enamel, copper, cobalt, plum, amber, steel. theme_names(), accent_names(), Accent::color_in(ThemeId). Fields: colors, metrics, fonts (fe_font::TextStyle, logical px. Use scaled(style, scale)), shadows (window, window_inactive, popup, dialog), terminal (foreground, background, cursor, cursor_text, selection, ansi[16]), syntax. motion::{FAST_MS, NORMAL_MS, ease_out}. Skip with reduce_motion.

Colours: small coloured text uses accent_text, copper_text, ok_text, warn_text, danger_text, info_text. accent/ok/warn/etc are for fills, icons, large text. Text on fills: on_accent, on_danger etc. Selected rows: selection. text3 only for placeholder/disabled.

Drawing (logical rects): draw_icon(canvas, name, rect, color) -> bool (false draws a placeholder), has_icon, icon_names, icon_for_file(file_name, is_dir). Window buttons: minimise, maximise, restore, close. draw_app_icon(canvas, name, rect) -> bool (terminal, files, textedit, settings, monitor, calculator, clock, viewer, paint, mines, snake, blocks, help, generic). draw_logo(canvas, rect, LogoStyle::{Flat,Outline}, LogoColors::from_theme(&t)), draw_wordmark(canvas, x, y, cap_height, color), wordmark_width, draw_logo_lockup.

pointer(PointerShape, scale, phase) -> Pointer{image: Surface, hot_x, hot_y}. Image is 32*scale square, scale 1..4. Phase animates Wait only. PointerShape::from_name.

Wallpaper::{CorePlane, FieldLines, Domains, Strata}, from_name(id), render(&mut surface, &WallpaperColors::for_theme(&theme)) or light()/dark(), to_surface(w, h, &colors) for thumbnails, painter(w, h, &colors).paint(&mut band, first_row) for threads. Render once and cache.

## Known gaps

* Never run on the Pi or in QEMU. Only host tests and bare metal compilation.
* Wallpaper speed on the Cortex-A72 is unmeasured. Expect several times the laptop figures on one core, so the desktop should paint once, cache, and preferably use painter() on several threads.
* Visual quality was judged by me from PNGs, not on a real screen. Wallpapers were viewed in full at 1280x720 and 1024x600, at 1920x1080 only as pixel crops.
* Not yet used by fe-ui, the compositor or any program, so metrics and derived colours are untested in real widgets.
* No fonts are bundled. The theme only gives fe_font::TextStyle values. The word mark is drawn as paths and only says Ferrite.
* Icons parse their path data on every draw and draw_logo allocates a temporary surface on every call. No caching.
* In High contrast the wallpapers are deliberately very dim on black.
* Core plane and domains dominate wallpaper time and were not optimised further.

## Remarks on the contract

* DESIGN.md table, Core Light: copper #B4532A, warn #9A6200, ok #1F7A3D and accent #0B7358 do not all reach 4.5:1 as small text off the window body (copper 4.35 and warn 4.45 on surface2, ok 4.27 on surface3, accent 4.17 on desktop). The table values are kept exactly. Widgets must use the derived *_text colours for small coloured text.
* fe-gfx: Surface::blur always makes the area opaque, so it cannot blur a shadow with transparency. fe-theme has its own small alpha blur for pointers.
* fe-abi has no pointer shape type and fe-display was still a stub. The display protocol needs shape numbers that map to fe_theme::PointerShape.
* DESIGN.md does not say what values appearance.conf keys take. fe-theme accepts ids (core-light, enamel, core-plane) and display names.
* DESIGN.md puts wallpapers and icons in /usr/share. Both are computed in code here, so system.img needs no files for them.
* crates/fe-theme/Cargo.toml gained a dev-dependency on fe-image (PNG output of the sheets example), which cargo recorded in Cargo.lock.
