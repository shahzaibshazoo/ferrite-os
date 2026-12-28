# fe-term

The model behind the Ferrite terminal window: an emulator state machine that is compatible with
`xterm-256color`. It keeps the screen and the scrollback and encodes input. It draws nothing and does no
input or output. `no_std` with `alloc`.

## Use

```rust
use fe_term::{Event, Terminal};

let mut term = Terminal::new(24, 80);

// Output of the program, split anywhere.
term.feed(&from_pty);
to_pty.write(&term.take_replies());
for event in term.take_events() {
    match event {
        Event::Title(title) => window.set_title(&title),
        Event::Bell => window.ring(),
        _ => {}
    }
}

// Draw only what changed.
let palette = term.palette().clone();
for range in term.take_damage() {
    for y in range {
        let line = term.view_row(y);
        let selected = term.selected_columns(y);
        for (x, cell) in line.cells().iter().enumerate() {
            if cell.is_spacer() {
                continue;
            }
            let (fg, bg) = palette.resolve(&cell.style, term.modes().reverse_screen, false);
            // draw cell.ch and line.marks(x), two columns wide if cell.is_wide()
        }
    }
}
if let Some(cursor) = term.cursor() { /* draw it */ }

// Input.
term.scroll_to_bottom();
to_pty.write(&term.encode_key(key, mods, text));
to_pty.write(&term.encode_mouse(mouse_event));
to_pty.write(&term.encode_paste(&clipboard));
to_pty.write(&term.encode_focus(true));
```

## What the window has to do itself

- Send `take_replies` to the program, and tell the pseudo terminal the new size after `resize`.
- Call `end_synchronized_update` when `synchronized` has been true for about 150 ms.
- Blink the cursor and blinking text.
- Keep the mouse for itself while Shift is held, for selecting in programs that use the mouse.
- Ask before pasting when `paste_runs_commands` is true.
- Set the theme colours with `set_palette` and the cell size with `set_cell_pixels`.

## Lines and positions

Every line has a number that stays the same while it moves into the scrollback (`line_number`, `line`,
`line_numbers`). Selections and search results use these numbers. A change of width wraps the text again
and gives the lines new numbers. The selection moves with its text, but search results must be found again.

## Limits

- Size 1 to 1000 lines and columns. Scrollback 10000 lines and 32 MiB by default.
- 8 combining marks per cell, 4096 hyperlinks, operating system commands up to 16 KiB (about 1 MiB of
  clipboard text when clipboard writing is allowed).
- Widths follow Unicode 16. Emoji joined with a zero width joiner take the columns of their parts, as
  `wcwidth` based programs expect.
- Search and word selection follow one wrapped line for at most 10000 screen lines.
- Not implemented: sixel and other graphics, left and right margins, rectangle operations, the kitty
  keyboard protocol, `modifyOtherKeys`, DECRQSS and XTGETTCAP (device control strings are ignored),
  double width and double height lines, 132 column mode, reporting the title.

## Tests

`cargo test -p fe-term`. `tests/recordings` holds the output of real programs with the screens another
terminal showed for them. `cargo run -p fe-term --example replay -- file rows cols` prints the screen for
a recording, `cargo run --release -p fe-term --example bench` measures the speed.
