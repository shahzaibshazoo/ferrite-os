//! Terminals. Requests for `IOCTL`, the third argument is a pointer.

/// *mut WinSize
pub const IOCTL_GET_WINSIZE: usize = 1;
/// *const WinSize. Sends SIGWINCH to the foreground group.
pub const IOCTL_SET_WINSIZE: usize = 2;
/// *mut Termios
pub const IOCTL_GET_TERMIOS: usize = 3;
/// *const Termios
pub const IOCTL_SET_TERMIOS: usize = 4;
/// *mut i32
pub const IOCTL_GET_FOREGROUND: usize = 5;
/// *const i32
pub const IOCTL_SET_FOREGROUND: usize = 6;
/// *mut u32, bytes that can be read without blocking
pub const IOCTL_BYTES_READY: usize = 7;
/// *mut u32, number N of a pseudo terminal, named /dev/pts/N
pub const IOCTL_GET_PTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct WinSize {
    pub rows: u16,
    pub cols: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

impl Default for WinSize {
    fn default() -> Self {
        WinSize {
            rows: 24,
            cols: 80,
            xpixel: 0,
            ypixel: 0,
        }
    }
}

/// Input: turn carriage return into newline.
pub const ICRNL: u32 = 1;
/// Input: honour Ctrl-S and Ctrl-Q.
pub const IXON: u32 = 2;
/// Output: turn newline into carriage return plus newline.
pub const ONLCR: u32 = 1;
/// Local: collect whole lines with editing.
pub const ICANON: u32 = 1;
pub const ECHO: u32 = 2;
/// Local: control characters send signals.
pub const ISIG: u32 = 4;
/// Local: echo control characters as ^X.
pub const ECHOCTL: u32 = 8;

pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VSUSP: usize = 5;
pub const VWERASE: usize = 6;
/// Raw mode: minimum bytes for a read to return.
pub const VMIN: usize = 7;
/// Raw mode: wait at most this many tenths of a second, 0 waits for ever.
pub const VTIME: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub lflag: u32,
    pub cc: [u8; 12],
}

impl Default for Termios {
    /// Cooked mode with echo.
    fn default() -> Self {
        Termios {
            iflag: ICRNL,
            oflag: ONLCR,
            lflag: ICANON | ECHO | ISIG | ECHOCTL,
            //   ^C ^\  DEL  ^U  ^D ^Z  ^W  MIN TIME
            cc: [3, 28, 127, 21, 4, 26, 23, 1, 0, 0, 0, 0],
        }
    }
}

impl Termios {
    /// Raw mode: every byte goes straight through.
    pub fn raw() -> Self {
        Termios {
            iflag: 0,
            oflag: 0,
            lflag: 0,
            ..Termios::default()
        }
    }
}
