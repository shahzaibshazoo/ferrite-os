# viewer and paint, images

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/viewer`, `user/paint`
* Builds on: [ui](ui.md), [image](image.md)

## Task

viewer: opens PNG, JPEG, GIF with animation, BMP, QOI and PPM, fit and actual size, smooth zoom at the pointer, panning, rotate and flip, previous and next picture of the folder with preloading, thumbnail strip, full screen, slide show, information panel, delete to trash, set as wallpaper, save as another format, decoding in a thread, clear messages for damaged files.
paint: canvas with pencil, brush with soft edge and size, eraser, line, rectangle, ellipse, rounded rectangle, polygon, bucket fill with tolerance, text, colour picker, selection with move, copy, paste and crop, primary and secondary colour, palette and colour dialog, zoom from 25 % to 1600 % with pixel grid, undo and redo with bounded memory, resize canvas and image, rotate, flip, invert, open and save PNG, JPEG, BMP and QOI, transparent background. Drawing feels immediate: only the changed area is processed.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.
