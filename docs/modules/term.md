# fe-term, terminal emulator state machine

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-term`

## Task

The model behind the terminal window, compatible with xterm-256color. no_std with alloc, no drawing.
- Parser following the well known DEC state diagram, with UTF-8, C0 and C1 controls, CSI, ESC, OSC, DCS (ignored safely). Input may arrive split at any byte.
- Screen: cells with character, combining marks, wide characters, foreground, background (default, 256 palette, true colour), bold, dim, italic, underline (single, double, curly) with colour, blink, inverse, hidden, strike. Main and alternate screen, scrollback with a configurable limit stored compactly, scroll regions, origin mode, autowrap with pending wrap, insert and replace mode, tab stops, save and restore cursor, all erase, insert, delete and repeat functions, soft reset and full reset, line drawing character set.
- Modes: application cursor keys and keypad, bracketed paste, focus events, mouse reporting 1000, 1002, 1003 with SGR encoding 1006, cursor visibility and shape (DECSCUSR), synchronised output 2026, alternate screen 47, 1047, 1049.
- Replies: device attributes, cursor position, status, window size, colour queries. OSC 0, 2 title, 4, 10, 11, 12 colours, 7 working directory, 8 hyperlinks, 52 clipboard write (reported as an event, off by default).
- Resize with reflow of wrapped lines including scrollback, the cursor stays on its text.
- Damage as a list of changed line ranges, view offset into the scrollback, selection by character, word, line and block with correct text extraction across wrapped lines, search in screen and scrollback.
- Key encoder: from a key name, modifiers and text to the bytes xterm sends, taking the modes into account. Mouse encoder. Paste encoder that removes dangerous control characters.
- Efficient: at least 50 megabytes per second of plain text on the laptop, long lines and huge scrollback do not slow it down.
Tests in the style of vttest and esctest for every function, recorded output of real programs (run ls --color, htop or top, less and nano or vim with script on the laptop when installed) replayed without errors, random bytes never panic, equal results for any chunking of the same input. Provide a text dump of the screen for tests.

## Notes for users of this module

Make: Terminal::new(rows, cols) or with_config(Config). Loop: feed(&[u8]). Send take_replies() to the pty. Handle take_events() (Bell, Title, WorkingDirectory, ClipboardWrite{primary,text}, ColorsChanged). Redraw the view rows in take_damage() -> Vec<Range<usize>>.

Draw: view_row(y) -> Cow<Row> (cells(), marks(col), text()). Cell{ch, style{fg,bg,underline_color,attrs,link}}. Cursor() -> Option<CursorView>. Palette().resolve(&style, modes().reverse_screen, bold_is_bright) -> (Rgb, Rgb). Set_palette, set_cell_pixels, hyperlink(link), title(), modes().

Scroll, select, search: scroll_view(isize), scroll_to_bottom(), scroll_to_line(u64), select_start/select_extend(row, col, SelectMode), clear_selection, selected_columns(y), selection_text(), search(needle, case_sensitive, limit) -> Vec<Match>. Lines have u64 numbers: line_number(y), line(n), line_numbers().

Input: encode_key(Key, Mods, text), encode_mouse(MouseEvent) (&mut), encode_paste, paste_runs_commands, encode_focus, all returning Vec<u8>. Key::from_name, Key::from_evdev (non-text keys only).

Pitfalls:
- Draw nothing for is_spacer() cells. Is_wide() cells are two columns.
- With NumLock on, pass keypad digits as Key::Char with text. Key::Keypad means NumLock off.
- Call scroll_to_bottom() on typing. Output does not move a scrolled view.
- take_damage() is empty while synchronized(). Call end_synchronized_update() after about 150 ms.
- view_row panics if y >= rows().
- Search results are invalid after a width change.
- Shift+mouse should stay with the window.
- Clipboard writing is off unless Config::allow_clipboard_write.
- After resize(), set the pty window size.

## Known gaps

* Not tested against real xterm, vttest or esctest: none is installed. Tests follow their style, and xterm behaviour where it differs from tmux comes from my knowledge of it, not from a run.
* Not integrated with user/terminal and not run in QEMU or on the board. Speed on the Cortex-A72 is unmeasured and will be much lower than on the laptop.
* Plain text is above 50 MB/s on the laptop, but very short lines (22 to 32 MB/s), coloured output, unicode and cursor movement can be below it under load.
* Recordings cover ls --color, top, less, nano, vim, whiptail and tmux. htop is not installed. Digits in the top recording were replaced to hide the laptop's load and memory figures.
* Not implemented: sixel and graphics, left and right margins, rectangle operations, kitty keyboard protocol, modifyOtherKeys, DECRQSS and XTGETTCAP (all DCS ignored), mouse modes 1005, 1015 and 1016, double width or height lines, 132 column mode, XTSAVE/XTRESTORE of private modes, title reporting.
* Secondary device attributes claim xterm patch 354, so a program may assume features listed above. Unknown sequences are ignored.
* Search and word selection follow one wrapped line for at most 10000 rows, so a match across such a chunk boundary is missed.
* A width change rewraps the whole scrollback in one call, about 340 ms on the laptop for 100000 lines of 400 characters.

## Remarks on the contract

* DESIGN.md allows no Unicode width crate, so fe-term has its own tables from Unicode 16.0 and exports char_width(). Other modules that need column widths should use it so they agree.
* fe-ui is still a stub with no key type, so fe-term defines Key and Mods. The integrator or user/terminal has to map fe-ui key events to them.
* Cargo warns about unused entries in the root [workspace.dependencies] while their users do not exist yet. This is not from fe-term.
