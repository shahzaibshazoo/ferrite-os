# fe-tty

The terminal line discipline and pseudo terminals of Ferrite: the logic between a
terminal and the programs that run in it. It is `no_std` with `alloc`, made of
plain state machines that never wait or lock. The kernel keeps each object behind
its own lock and does the waiting.

* `Tty` is the line discipline: canonical editing, raw mode, echo, signal
  characters, flow control, job control and window size. The serial console is a
  `Tty` on its own.
* `Pty` is a `Tty` with a master end and a terminal end that can be closed.

## Use

```rust
use fe_tty::{Pty, ReadOp, ReadStep};

let mut pty = Pty::new()?;
pty.open_terminal()?;

// The terminal emulator types, with one correction.
let typed = pty.master_write(b"lt\x7fs\r")?;
assert!(typed.effects.terminal_readable);

// The program gets the finished line.
let mut buf = [0; 64];
let mut op = ReadOp::new(false);
let read = pty.terminal_read(&mut op, &mut buf, 0)?;
assert_eq!(read.value, ReadStep::Done(3));
assert_eq!(&buf[..3], b"ls\n");

// The screen gets the echo.
let shown = pty.master_read(&mut buf)?;
assert_eq!(&buf[..shown.value], b"lt\x08 \x08s\r\n");
# Ok::<(), fe_abi::Errno>(())
```

## Rules for the caller

* Every operation returns `Effects`. Release the lock, then send the signals to
  their process groups and wake the waiters.
* `EAGAIN` means "wait and try again", on a non blocking descriptor pass it on.
  A read is different: it returns `ReadStep::Wait` with an optional deadline.
  Keep the same `ReadOp` for all attempts of one call.
* When a signal ends the wait of a read, ask `read_interrupted` first (on a pty
  `terminal_read_interrupted`).
* Call `open_terminal` for every open of the terminal end and `close_terminal`
  when the last descriptor of that open goes. Call `close_master` when the last
  descriptor of the master goes.
* Before every attempt to read or write, and before a change of modes or of the
  foreground group, ask `check_read`, `check_write` or `check_change`.
* The driver of the serial port passes received bytes to `input` and sends what
  `output` returns. It holds back while `is_stopped` is true. Bytes that `input`
  does not accept are the driver's to keep or drop.

## Limits

| what | limit |
|---|---|
| input waiting to be read | `INPUT_MAX` 8192 bytes, then the writer waits |
| one canonical line | `LINE_MAX` 4096 bytes with newline, the rest is dropped |
| lines waiting in canonical mode | `LINES_MAX` 1024 |
| program output waiting | `OUTPUT_MAX` 16384 bytes, then the program waits |
| extra room for echo | `ECHO_RESERVE` 4096 bytes, then echo is dropped |

All buffers, about 38 KiB per terminal, are reserved when it is made. Text is
taken to be UTF-8, a byte that is not counts as one column.

## Differences from Linux

* Erasing a wide character removes both of its columns, and combining marks are
  erased together with the character below them. Linux counts one column for any
  character.
* Colour codes and window titles in a prompt take no column when a tab is erased.
* After the master has closed, lines that were already entered can still be read.
  Linux drops them.
* A signal character keeps echo that is already on its way to the screen.
* An end of file that was typed and not read disappears on a switch to raw mode.

## Not there

* The control character set has no `VEOL`, `VLNEXT` (Ctrl-V), `VREPRINT`
  (Ctrl-R), and `VSTART` and `VSTOP` are fixed to Ctrl-Q and Ctrl-S.
* No flags beyond those in `fe_abi::tty`: visual erase is always on, and input is
  always flushed by a signal character (no `NOFLSH`).
* `TOSTOP` is offered by this crate but is not part of `fe-abi` yet.
* Erasing does not move back up over a line that has wrapped at the right edge,
  as on other Unix terminals.
