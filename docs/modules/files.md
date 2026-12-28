# files, the file manager

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/files`
* Builds on: [ui](ui.md)

## Task

Sidebar with places (home, documents, downloads, pictures, music, videos, disks, trash) and free space, breadcrumb bar that turns into a text field with Ctrl+L, back and forward, list view with sortable columns and icon view with picture thumbnails made in the background, hidden files toggle, selection with mouse, keyboard and rubber band, inline rename, new folder and new file, cut, copy, paste, duplicate, drag and drop inside the window, trash following the usual layout in ~/.local/share/Trash with restore, permanent delete with question, progress for long operations with cancel and conflict questions (replace, keep both, skip, for all), search below the folder by name while typing, properties dialog with permissions editor, open with the handler program "open", context menus, status bar, live refresh when the folder changes (poll the modification time), folders with 20000 entries stay smooth. File operations live in their own tested module and never lose data: copy then verify size, rename when possible, keep times and modes.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.
