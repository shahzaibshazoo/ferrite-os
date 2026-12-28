# remoted, the remote desktop server

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/remoted`
* Builds on: [display](display.md)

## Task

Shows the screen of the Pi on another computer with any VNC viewer. The laptop connects through SSH, for example "vncviewer -via user@pi localhost:0". RFB protocol 3.8, and 3.3 and 3.7 clients.
- Listens on 127.0.0.1:5900 by default, address and port in /etc/remoted.conf. Security type None is offered only on the loopback address, any other address is refused at start with an explanation. Accept a connection only when the process that owns the other end belongs to root or to the owner of the session (look the peer port up in socket_list and compare the uid from the process list).
- Uses Capture and Inject of the fe-display protocol. Sends only changed areas, combines damage while the client is slow, never builds up a queue. Encodings Raw, CopyRect when cheap to detect, Hextile, Zlib or ZRLE and Tight without JPEG if time allows, chosen from the client's list, pixel format conversion for 8, 16 and 32 bit in both byte orders. Pseudo encodings Cursor, DesktopSize, ExtendedDesktopSize (screen only), LastRect, and extended clipboard or cut text for UTF-8 text in both directions.
- Input: pointer with buttons and wheel, X11 key symbols mapped to evdev codes and text, releases all keys when a client leaves. Several viewers at once with a limit of 4, view only option.
- A local web page is not wanted. Hostile clients cannot crash it or use unbounded memory.
Tests: a small RFB client in the tests that decodes every encoding and compares the picture with the source, random and truncated client messages, key symbol table. On the laptop with the headless compositor when it is ready (user/compositor), otherwise with a fake display server in the test. /usr/bin/vncviewer exists, but there is no spare screen, so rely on your own client. Report bandwidth and frame rate for typing, scrolling and window moving at 1280 x 720.
