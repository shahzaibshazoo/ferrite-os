# files, the file manager

* State on 29 December 2026: **implemented and tested on host and aarch64 release target (ready to merge)**
* Paths: `user/files`
* Builds on: [ui](ui.md)

## Task

Sidebar with places (home, documents, downloads, pictures, music, videos, disks, trash) and free space, breadcrumb bar that turns into a text field with Ctrl+L, back and forward, list view with sortable columns and icon view with picture thumbnails made in the background, hidden files toggle, selection with mouse, keyboard and rubber band, inline rename, new folder and new file, cut, copy, paste, duplicate, drag and drop inside the window, trash following the usual layout in ~/.local/share/Trash with restore, permanent delete with question, progress for long operations with cancel and conflict questions (replace, keep both, skip, for all), search below the folder by name while typing, properties dialog with permissions editor, open with the handler program "open", context menus, status bar, live refresh when the folder changes (poll the modification time), folders with 20000 entries stay smooth. File operations live in their own tested module and never lose data: copy then verify size, rename when possible, keep times and modes.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.

## Implementation Notes

- Pure Rust `#![no_std]` (`alloc`), `#![forbid(unsafe_code)]`, `#![warn(missing_docs)]` built on `fe-ui`, `fe-ulib`, `fe-image`, and `fe-theme`.
- Modular layout:
  - `src/config.rs`: persistent window geometry, view mode, sort column/direction, sidebar width, and hidden-files preference in `~/.config/files/config.conf` via atomic temp-file + rename writes, plus CLI `LaunchArgs`.
  - `src/ops.rs`: standalone file-operations engine with verified copy (size verification, mode/mtime preservation), rename-when-possible move, FreeDesktop-style `~/.local/share/Trash/{files,info}` move/restore/empty, background worker thread with progress, cancel, and conflict resolution (`Replace`, `KeepBoth`, `Skip`, plus Apply-to-All), and human-readable error formatting.
  - `src/model.rs`: directory scanning, sorting, breadcrumb splitting, symlink metadata, recursive background search, and storage-space helpers.
  - `src/thumbs.rs`: background image thumbnail worker decoding PNG/JPEG/BMP/GIF/WebP via `fe-image` with bounded LRU cache and safe decoding limits.
  - `src/app.rs`: `fe-ui::App` with places sidebar and free-space meter, Ctrl+L breadcrumb/path bar, back/forward/up history, virtualized list and icon views (tested smooth at 20,000 entries), keyboard/mouse/rubber-band selection, inline rename, new folder/file, clipboard cut/copy/paste/duplicate, in-window drag-and-drop, properties and permissions dialog, context menus, `open` handler launch, status bar, and directory mtime live refresh.
- Verification: unit and end-to-end headless GUI tests (`tests/files_ops.rs` and `tests/files_ui.rs`), Light/Dark and 1.5x scale screenshot verification, host and `aarch64-unknown-none` `clippy -D warnings`, `aarch64-unknown-none --release` build, and `cargo check --locked`.

## Hardening & Performance Notes
- Selection state pairs `selected_paths` with a `BTreeSet<String>` and cached `selected_bytes` so 20,000-entry directories remain smooth even when all entries are selected (`Ctrl+A`), and status-bar free-space queries are cached per folder refresh.
- Text inputs bind focus using `fe-ui`'s actual `("text_field", label)` widget IDs so `Ctrl+F`, `Ctrl+L`, inline rename, and create dialogs focus cleanly and isolate `Backspace`/`Delete` from folder navigation and Trash shortcuts.
- File/folder/symlink replacements stage existing targets into collision-free sibling backups before replacing and roll back on failure or cancellation without overwriting already-committed cross-device copies.
- Trash `.trashinfo` slots are reserved atomically via `O_CREAT | O_EXCL` (`0o600`), Trash names and decoded restore paths reject traversal, NUL bytes, missing `[Trash Info]` headers, and self-referential Trash targets, and permanent Trash deletion runs asynchronously via `OpManager::start_delete_from_trash` with `Drop` / `shutdown_and_join` cleanup.
