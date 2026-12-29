# viewer and paint, images

* State on 29 December 2026: **implemented and tested on host and aarch64-unknown-none, awaiting independent review**
* Paths: `user/viewer`, `user/paint`
* Builds on: [ui](ui.md), [image](image.md)

## Task

viewer: opens PNG, JPEG, GIF with animation, BMP, QOI and PPM, fit and actual size, smooth zoom at the pointer, panning, rotate and flip, previous and next picture of the folder with preloading, thumbnail strip, full screen, slide show, information panel, delete to trash, set as wallpaper, save as another format, decoding in a thread, clear messages for damaged files.
paint: canvas with pencil, brush with soft edge and size, eraser, line, rectangle, ellipse, rounded rectangle, polygon, bucket fill with tolerance, text, colour picker, selection with move, copy, paste and crop, primary and secondary colour, palette and colour dialog, zoom from 25 % to 1600 % with pixel grid, undo and redo with bounded memory, resize canvas and image, rotate, flip, invert, open and save PNG, JPEG, BMP and QOI, transparent background. Drawing feels immediate: only the changed area is processed.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.

## Architecture and implementation

### `user/viewer`
- `#![no_std]` and `#![forbid(unsafe_code)]`, workspace-only dependencies (`fe-abi`, `fe-display`, `fe-font`, `fe-gfx`, `fe-image`, `fe-theme`, `fe-ui`, `fe-ulib`, `fe-util`).
- `config.rs`: persistent preferences in `~/.config/viewer.conf` (window size, info panel toggle, thumbnail strip toggle, slideshow delay).
- `ops.rs`: folder enumeration with true numeric natural sorting (`img2.png` < `img10.png`), collision-safe Trash move (`~/.local/share/Trash/files` and `info/*.trashinfo`), wallpaper configuration update (`~/.config/appearance.conf`, preserving desktop shell keys), bounded regular-file reads, and symlink-safe exclusive (`create_new`) atomic cross-format save (PNG, JPEG, BMP, QOI).
- `worker.rs`: background worker thread for decoding still images and animated GIF frames (`fe_image::decode` / `decode_animation`), folder neighbor preloading, thumbnail generation, and asynchronous save/trash/wallpaper actions without blocking UI redraws.
- `app.rs`: fit-to-window and 100% actual size modes, pointer-anchored smooth zoom, drag panning, 90-degree rotation and horizontal/vertical flip, animated GIF frame playback, toggleable right-hand metadata inspector, toggleable bottom thumbnail filmstrip, fullscreen and slideshow modes, keyboard and mouse shortcuts, and clear error cards for damaged or unsupported files.

### `user/paint`
- `#![no_std]` and `#![forbid(unsafe_code)]`, workspace-only dependencies (`fe-abi`, `fe-display`, `fe-font`, `fe-gfx`, `fe-image`, `fe-theme`, `fe-ui`, `fe-ulib`, `fe-util`).
- `config.rs`: persistent settings in `~/.config/paint/config.conf` (window size, default canvas size, transparent background preference, brush size/softness, fill tolerance, corner radius, text size, grid toggle, primary/secondary and recent colors) plus CLI parsing (`--width`, `--height`, `--transparent`, file path).
- `canvas.rs`: straight-alpha pixel canvas with incremental dirty-rectangle tracking (`RectI`), 64x64 tile-backed live stroke snapshots trimmed to exact dirty bounding boxes on stroke commit, bounded-memory patch undo/redo history (`DEFAULT_HISTORY_BUDGET = 32 MiB`, retaining at least one undo step for large whole-canvas transforms up to 64 MiB), all 12 drawing and editing tools (pencil, soft brush, eraser, tolerance bucket fill, line, rectangle, SDF rounded rectangle, SDF ellipse, even-odd scanline polygon, `fe-font` anti-aliased text via `MaskTarget`, eyedropper color picker, and floating selection with move, copy, paste, delete, and crop), transforms (resize canvas with anchor, nearest/bilinear image resample, rotate 90 CW/CCW, flip H/V, invert), and incremental `ViewportCache` partial re-rasterization with nearest-neighbor scaling, transparency checkerboard, and pixel grid at `>= 400%` zoom.
- `worker.rs`: background worker thread (256 KiB stack) for non-blocking bounded regular-file decode (up to 64 MiB), generation-guarded open/save outcomes, queued-save preservation on drop, and symlink-safe exclusive (`create_new`) atomic temp-file + rename + directory sync encoding to PNG, JPEG (configurable quality), BMP, and QOI with plain-English error messages.
- `app.rs`: toolbar, contextual tool options bar, 12-tool rail with overlapping primary/secondary swatches, 24-color palette + `fe-ui` color picker dialog, resize/open/save/unsaved-changes modal dialogs, status bar with pointer coordinates and history memory usage, and full keyboard/mouse control.

## Verification

Host Linux (`x86_64-unknown-linux-gnu`) and bare-metal target (`aarch64-unknown-none`) checks (not yet run on physical Raspberry Pi 4 hardware):
- `cargo fmt -p viewer -p paint -- --check`: passed.
- `cargo test -p viewer`: 4/4 integration tests passed (Core Light, Core Dark, 1024x600 at scale 1.5, error card, animated GIF, folder navigation, natural numeric sorting, async trash with collision safety, async wallpaper to `~/.config/appearance.conf`, bounded reads, and async multi-format export).
- `cargo test -p paint`: 4/4 integration tests passed (all 12 tools, incremental dirty-rect viewport sync, bounded-memory undo/redo eviction, single-step selection move undo/redo, stroke resize safety, exact text undo, modal chrome blocking, extension replacement, bounded regular-file reads, transforms, PNG/QOI/BMP/JPEG async roundtrips, damaged file error handling, shortcuts, and screenshots in Core Light, Core Dark, 1024x600 at scale 1.5, and 800% zoom grid).
- `cargo clippy -p viewer -p paint --all-targets -- -D warnings`: passed with zero warnings.
- `cargo clippy -p viewer -p paint --target aarch64-unknown-none -- -D warnings`: passed with zero warnings.
- `cargo build -p viewer -p paint --release --target aarch64-unknown-none`: built standalone binaries cleanly.
