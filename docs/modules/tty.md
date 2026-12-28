# fe-tty, terminal line discipline and pseudo terminals

* State on 29 December 2026: **written, review not finished**
* Paths: `crates/fe-tty`

## Task

The logic between a terminal and the programs running in it, used by the kernel for pseudo terminals and the serial console. no_std with alloc, pure state machines without waiting or locking, the kernel adds that.
- Tty with Termios and WinSize from fe-abi. Input side: canonical mode with line editing (erase by character including UTF-8 sequences and wide characters, word erase, kill line, end of file, correct visible echo for all of them, ^X echo for control characters), raw mode with VMIN and VTIME semantics exposed so that the kernel can wait correctly, ICRNL, IXON flow control, ISIG that returns signals for the foreground process group, limits on the length of a line and on buffered data.
- Output side: ONLCR, column tracking for tab and erase, back pressure when the reader of the master is slow.
- Pty: master and terminal ends with read, write, readiness as POLL bits for both, hang-up in both directions (data written before the close can still be read, then end of file or EIO as Linux does), packet boundaries of canonical reads, switching between modes with data waiting.
- Foreground process group and session bookkeeping, rules for background reads and writes (SIGTTIN, SIGTTOU), window size changes that ask for SIGWINCH.
- Every operation returns what the kernel must do next: signals to send, whether readers or writers should be woken.
Tests for each rule, sequences typed by a person, compared where useful with a real pseudo terminal of the laptop (openpty through python3 -I) for the same input bytes, random operations never panic or lose data.

## Notes for users of this module

`Tty::new()`/`Pty::new() -> Result` reserve all buffers (~38 KiB). `Outcome<T>{value, effects}`; `Effects{terminal_readable, terminal_writable, master_readable, master_writable, signals() -> &[Signal{group,signo}]}`. Act on effects after unlocking.

Pty: `open_terminal()` for every open of the terminal end, INCLUDING OPENPTY's own. `close_terminal()` when that open drops. `close_master()` once. `is_closed()`. `master_read/master_write/terminal_write` return `Result<Outcome<usize>>`, EAGAIN = wait. `master_poll()`, `terminal_poll()`, `master_bytes_ready()`, `tty().bytes_ready()`.

Read: one `ReadOp::new(nonblocking)` per syscall. `terminal_read(&mut op, buf, now_ns)` gives `ReadStep::Done(n)` or `Wait{deadline: Option<u64>}`. Sleep on terminal_readable until the deadline, call again. The deadline is only known after an attempt. On a signal try `terminal_read_interrupted(buf)` before returning EINTR.

Jobs: `check_read/check_write/check_change(&Caller{session,group,ignores_ttin,ignores_ttou,orphaned}) -> Access::{Allowed, Stop(Signal), Refused(Errno)}`; ignored includes blocked. Call before every attempt. Stop: signal the group, return EINTR. `acquire/release/foreground/set_foreground` match `file::Terminal`. Kernel must validate that a new foreground group is in the session.

Serial console: a bare `Tty`: `input(bytes).value` = accepted count (drop or keep the rest), `output(buf)` drains, hold while `is_stopped()`; `read`, `write`, `poll`, `output_len`, `input_room`.

`set_termios`, `set_winsize` return `Effects`.

Pitfalls: `master_write` may accept part of the data. Erasing a tab costs up to one line length, so under a spin lock feed input in chunks of about 256 bytes.

## Known gaps

* Not run in the kernel, in QEMU, on the board, or against fe-term as the screen.
* SIGTTIN, SIGTTOU, SIGHUP on master close and SIGWINCH follow my knowledge of Linux and have unit tests only, no live comparison. Hang-up, readiness, Ctrl-S and signal-flush behaviour was probed once by hand on a real pty and is not automated, apart from flow control echo cases.
* The automated Linux comparison leaves out wide characters and combining marks (deliberately different), signal characters with echo on, and end of file across mode switches. It is skipped with a message if python3 is missing.
* Deliberate differences from Linux: wide characters erase two columns and marks go with their base. Escape sequences in prompts take no column. Entered lines stay readable after the master closes (Linux drops them, the task asked for readable). Echo already queued survives a signal character. An unread end of file disappears on a switch to raw mode.
* Not implemented: Ctrl-V, Ctrl-R, VEOL, configurable VSTART/VSTOP, NOFLSH, tcflush.
* Erase does not move back up over a wrapped line. Column tracking ignores cursor positioning sequences.
* Echo is dropped once output holds OUTPUT_MAX + ECHO_RESERVE (20 KiB) unread bytes. Input is never dropped for that reason.

## Remarks on the contract

* fe-abi tty has no TOSTOP, so background writes can never raise SIGTTOU through the ABI as it stands. fe-tty honours lflag bit 16, exported as fe_tty::TOSTOP (off by default). Please add TOSTOP = 16 to fe-abi or choose another value and tell fe-tty.
* Termios::default() in fe-abi has IXON off, so Ctrl-S and Ctrl-Q do nothing until a program turns it on. Linux has it on by default. Consider adding IXON to the default.
* fe-abi has no request for flushing or draining (TCSETSF, TCSADRAIN, tcflush).
* fe-util and fe-term have separate character width tables that differ for a few Arabic and Syriac prepended marks (U+0600 to U+0605, U+06DD, U+070F, U+0890, U+0891): fe-util gives 0, fe-term 1. One shared table would be better.
* kernel/src/dev/tty.rs (kernel owner): the console bypasses any line discipline and OPENPTY returns ENOSYS. It needs to be wired to fe_tty::Tty and Pty.
