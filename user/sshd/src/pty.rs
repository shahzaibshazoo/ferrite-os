//! Pseudo-terminal setup, window size sanitization, RFC 4254 section 8
//! terminal mode translation and SSH signal mapping.

use fe_ssh::WindowSize;
use fe_ulib::Result;
use fe_ulib::abi::tty::{
    ECHO, ECHOCTL, ICANON, ICRNL, ISIG, IXON, ONLCR, Termios, VEOF, VERASE, VINTR, VKILL, VQUIT,
    VSUSP, VWERASE, WinSize,
};
use fe_ulib::signal;
use fe_ulib::term::{self, Pty};

/// Maximum terminal columns accepted from an untrusted SSH client.
const MAX_COLS: u32 = 1000;
/// Maximum terminal rows accepted from an untrusted SSH client.
const MAX_ROWS: u32 = 500;
/// Maximum terminal pixel dimension accepted from an untrusted SSH client.
const MAX_PIXELS: u32 = 16_384;

// RFC 4254 section 8 opcodes mapped to Ferrite Termios fields.
const TTY_OP_END: u8 = 0;
const OP_VINTR: u8 = 1;
const OP_VQUIT: u8 = 2;
const OP_VERASE: u8 = 3;
const OP_VKILL: u8 = 4;
const OP_VEOF: u8 = 5;
const OP_VSUSP: u8 = 10;
const OP_VWERASE: u8 = 14;
const OP_ICRNL: u8 = 36;
const OP_IXON: u8 = 38;
const OP_ISIG: u8 = 50;
const OP_ICANON: u8 = 51;
const OP_ECHO: u8 = 53;
const OP_ECHOCTL: u8 = 61;
const OP_ONLCR: u8 = 72;

/// Clamp client-supplied window dimensions into safe `WinSize` bounds.
pub fn clamp_window_size(size: WindowSize) -> WinSize {
    let cols = if size.cols == 0 {
        80
    } else {
        size.cols.clamp(1, MAX_COLS)
    };
    let rows = if size.rows == 0 {
        24
    } else {
        size.rows.clamp(1, MAX_ROWS)
    };
    WinSize {
        rows: rows as u16,
        cols: cols as u16,
        xpixel: size.width_px.min(MAX_PIXELS) as u16,
        ypixel: size.height_px.min(MAX_PIXELS) as u16,
    }
}

/// Apply RFC 4254 section 8 terminal mode `(opcode, value)` pairs onto `termios`.
pub fn apply_ssh_modes(termios: &mut Termios, modes: &[(u8, u32)]) {
    let set_bit = |field: &mut u32, bit: u32, value: u32| {
        if value != 0 {
            *field |= bit;
        } else {
            *field &= !bit;
        }
    };
    let set_cc = |cc: &mut [u8; 12], idx: usize, value: u32| {
        cc[idx] = if value == 255 { 0 } else { value as u8 };
    };

    for &(op, val) in modes {
        if op == TTY_OP_END || op >= 160 {
            break;
        }
        match op {
            OP_VINTR => set_cc(&mut termios.cc, VINTR, val),
            OP_VQUIT => set_cc(&mut termios.cc, VQUIT, val),
            OP_VERASE => set_cc(&mut termios.cc, VERASE, val),
            OP_VKILL => set_cc(&mut termios.cc, VKILL, val),
            OP_VEOF => set_cc(&mut termios.cc, VEOF, val),
            OP_VSUSP => set_cc(&mut termios.cc, VSUSP, val),
            OP_VWERASE => set_cc(&mut termios.cc, VWERASE, val),
            OP_ICRNL => set_bit(&mut termios.iflag, ICRNL, val),
            OP_IXON => set_bit(&mut termios.iflag, IXON, val),
            OP_ISIG => set_bit(&mut termios.lflag, ISIG, val),
            OP_ICANON => set_bit(&mut termios.lflag, ICANON, val),
            OP_ECHO => set_bit(&mut termios.lflag, ECHO, val),
            OP_ECHOCTL => set_bit(&mut termios.lflag, ECHOCTL, val),
            OP_ONLCR => set_bit(&mut termios.oflag, ONLCR, val),
            _ => {}
        }
    }
}

/// Allocate and configure a pseudo-terminal from an SSH `pty-req`.
pub fn allocate_pty(size: WindowSize, modes: &[(u8, u32)]) -> Result<Pty> {
    let pty = Pty::open()?;
    let win = clamp_window_size(size);
    let _ = term::set_size(&pty.master, win);
    if !modes.is_empty()
        && let Ok(mut attrs) = term::attributes(&pty.slave)
    {
        apply_ssh_modes(&mut attrs, modes);
        let _ = term::set_attributes(&pty.slave, &attrs);
    }
    Ok(pty)
}

/// Update a PTY's window size (sending `SIGWINCH` to the foreground group).
pub fn resize_pty(pty_master: &fe_ulib::fs::File, size: WindowSize) -> Result<()> {
    term::set_size(pty_master, clamp_window_size(size))
}

/// Convert an RFC 4254 signal name (without `SIG` prefix) into a Ferrite signal number.
pub fn ssh_signal_to_num(name: &str) -> Option<i32> {
    match name {
        "ABRT" => Some(signal::SIGABRT),
        "ALRM" => Some(signal::SIGALRM),
        "BUS" => Some(signal::SIGBUS),
        "CONT" => Some(signal::SIGCONT),
        "FPE" => Some(signal::SIGFPE),
        "HUP" => Some(signal::SIGHUP),
        "ILL" => Some(signal::SIGILL),
        "INT" => Some(signal::SIGINT),
        "KILL" => Some(signal::SIGKILL),
        "PIPE" => Some(signal::SIGPIPE),
        "QUIT" => Some(signal::SIGQUIT),
        "SEGV" => Some(signal::SIGSEGV),
        "STOP" => Some(signal::SIGSTOP),
        "TERM" => Some(signal::SIGTERM),
        "TSTP" => Some(signal::SIGTSTP),
        "USR1" => Some(signal::SIGUSR1),
        "USR2" => Some(signal::SIGUSR2),
        "WINCH" => Some(signal::SIGWINCH),
        _ => None,
    }
}

/// Convert a Ferrite signal number into an RFC 4254 signal name (without `SIG`).
pub fn num_to_ssh_signal(sig: i32) -> &'static str {
    match sig {
        signal::SIGABRT => "ABRT",
        signal::SIGALRM => "ALRM",
        signal::SIGBUS => "BUS",
        signal::SIGFPE => "FPE",
        signal::SIGHUP => "HUP",
        signal::SIGILL => "ILL",
        signal::SIGINT => "INT",
        signal::SIGKILL => "KILL",
        signal::SIGPIPE => "PIPE",
        signal::SIGQUIT => "QUIT",
        signal::SIGSEGV => "SEGV",
        signal::SIGTERM => "TERM",
        signal::SIGUSR1 => "USR1",
        signal::SIGUSR2 => "USR2",
        _ => "TERM",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_untrusted_window_sizes() {
        let zero = clamp_window_size(WindowSize::default());
        assert_eq!((zero.cols, zero.rows), (80, 24));

        let huge = clamp_window_size(WindowSize {
            cols: 99_999,
            rows: 99_999,
            width_px: 1_000_000,
            height_px: 1_000_000,
        });
        assert_eq!((huge.cols, huge.rows), (1000, 500));
        assert_eq!((huge.xpixel, huge.ypixel), (16_384, 16_384));
    }

    #[test]
    fn translates_rfc4254_terminal_modes() {
        let mut t = Termios::default();
        apply_ssh_modes(
            &mut t,
            &[
                (OP_ECHO, 0),
                (OP_ICANON, 0),
                (OP_ONLCR, 0),
                (OP_VINTR, 0x03),
                (OP_VERASE, 0x08),
                (TTY_OP_END, 0),
                (OP_ECHO, 1), // after TTY_OP_END, must be ignored
            ],
        );
        assert_eq!(t.lflag & ECHO, 0);
        assert_eq!(t.lflag & ICANON, 0);
        assert_eq!(t.oflag & ONLCR, 0);
        assert_eq!(t.cc[VINTR], 0x03);
        assert_eq!(t.cc[VERASE], 0x08);
    }

    #[test]
    fn maps_signals_bidirectionally() {
        assert_eq!(ssh_signal_to_num("INT"), Some(signal::SIGINT));
        assert_eq!(ssh_signal_to_num("TERM"), Some(signal::SIGTERM));
        assert_eq!(ssh_signal_to_num("KILL"), Some(signal::SIGKILL));
        assert_eq!(ssh_signal_to_num("UNKNOWN"), None);
        assert_eq!(num_to_ssh_signal(signal::SIGKILL), "KILL");
        assert_eq!(num_to_ssh_signal(signal::SIGINT), "INT");
    }

    #[test]
    fn maps_sigbus_to_bus() {
        assert_eq!(num_to_ssh_signal(signal::SIGBUS), "BUS");
    }
}
