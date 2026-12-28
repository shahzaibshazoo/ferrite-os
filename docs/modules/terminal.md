# terminal, the terminal window

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/terminal`
* Builds on: [ui](ui.md), [term](term.md)

## Task

Terminal emulator on fe-term with a pseudo terminal from fe-ulib that runs the user's shell. Tabs, scrollback with scrollbar, selection (character, word, line, block), copy and paste with Ctrl+Shift+C and V and middle click, context menu, search bar, clickable links with Ctrl, zoom with Ctrl plus and minus, colours from the theme and a few extra schemes, cursor shapes and blinking, bell as a short flash, title from the program, box drawing without gaps, bold and italic, 256 and true colours, correct cell geometry at every scale, resize reflow, question when closing with a running program, "terminal -e COMMAND". Drawing must be fast: only changed lines, "yes" and "cat bigfile" stay responsive with at most 60 updates per second while the output is read as fast as possible. Measure it.
The application uses fe-ui only (read its README.md and the gallery example first) and follows the visual language. Keyboard and mouse both work fully. It starts at once, remembers its window size and settings in ~/.config, never blocks the window while it works (threads for slow work), and explains errors in plain words. Try it at 1280 x 720 and 1024 x 600 and with scale 1.5. Write tests with the testing module of fe-ui: scripts of clicks and keys with assertions, and pictures in Core Light and Core Dark for each important state. Look at the pictures and refine them until the program looks finished: alignment, spacing, empty states, long texts, error states. Also build it for aarch64-unknown-none.
