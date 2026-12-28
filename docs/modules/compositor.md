# compositor, the display server, and the uictl tool

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/compositor`
* Builds on: [ui](ui.md)

## Task

The program that owns screen and input. It runs as its own process and serves clients with the fe-display protocol. The library part goes into src/lib.rs so that it can be tested, src/main.rs is the program, src/bin/uictl.rs the control tool.
- Output: Framebuffer from fe-ulib on the target, a memory buffer when there is no screen device or with --headless WIDTHxHEIGHT. Compose into a normal memory buffer and copy only finished areas to the screen. Damage tracking per window, skip what is covered by opaque windows, at most 60 frames per second, no work when idle. Measure and log frame times with --stats.
- Windows: stacking order with layers (background, normal, bar, overlay, notification, lock), server side frames drawn with fe-theme (title bar 34 high with icon, title, minimise, maximise and close buttons with hover and pressed states, one pixel outline, rounded corners at the top, soft shadow, clear difference between active and inactive), dialogs centred over their parent and kept above it, placement of new windows that avoids covering others completely, minimum sizes, everything stays reachable on the screen, reserved space for the bar.
- Interaction: focus on click, move by title bar, resize at all edges and corners with matching pointer shapes, double click on the title toggles maximise, dragging to the top maximises and to a side fills half of the screen with a preview, Alt+Tab switcher with icons and titles, Super+arrow keys for halves and maximise, Alt+F4 closes, Super+D shows the desktop, Super+L locks, Super alone opens the launcher (sent to the desktop client), Print saves a screenshot. Pointer acceleration for mice, absolute positions for tablets and the emulator, key repeat, keyboard layouts, click counting. Popups close when the user clicks elsewhere. While locked only the lock window receives input and nothing else is visible, also for captures and injected input.
- Short open, close, minimise and snap animations of 120 to 160 ms that respect reduced motion and stay cheap.
- Robust against clients that crash, hang, send nonsense, exhaust windows or memory. Shared memory is checked against the announced size. A client that does not answer a close request within 5 seconds can be ended by the user.
- Rights: privileged requests only from root or the uid of the session owner, set with --session-uid.
- Capture and Inject for the remote desktop and for tests, clipboard, notifications passed on to the desktop client, appearance changes for all clients.
- uictl: shot FILE.png, windows, activate, close, move X Y, click [X Y] [right|double], drag, key NAME, type TEXT, wheel, wait-window TITLE [seconds], theme NAME, size. It is used for tests over SSH, so exit codes and output must be reliable.
Test the whole thing on the laptop: start the compositor headless with its own FERRITE_RUNTIME directory, start small test clients and the gallery of fe-ui as real processes, drive them with uictl, take pictures and look at them. Check window frames, shadows, overlapping, the switcher, snapping, a client that is killed, and the frame time of moving a window at 1920 x 1080. Pixel comparisons between damage based and full composition with random scenes. Stop all processes at the end.
