//! Program entry and exit.
//!
//! Programs use the [`entry!`](crate::entry) macro. Everything else in this
//! module is support for it and not meant to be called by hand.

/// What `main` may return: `()` or an exit code.
pub trait Termination {
    /// The exit code this value stands for.
    fn report(self) -> i32;
}

impl Termination for () {
    fn report(self) -> i32 {
        0
    }
}

impl Termination for i32 {
    fn report(self) -> i32 {
        self
    }
}

/// Connects a program's `main` function to the runtime.
///
/// `main` returns `()` or `i32`. Standard output is flushed when it returns.
///
/// A program starts with these lines:
///
/// ```ignore
/// #![no_std]
/// #![cfg_attr(not(test), no_main)]
///
/// use fe_ulib::prelude::*;
///
/// fe_ulib::entry!(main);
/// ```
///
/// Both attributes apply on the laptop as well as on Ferrite:
///
/// * `no_std`: with `std` in scope, `println!` from the prelude and the one of
///   `std` collide ("`println` is ambiguous"). Without it there is only ours.
/// * `no_main`: Rust does not accept a `main` that returns a number as the
///   entry of a program. Without the line the build fails with "entry symbol
///   `main` declared multiple times" or "`main` has invalid return type".
///
/// A function with another name, such as `entry!(run)`, needs no `no_main` on
/// the laptop: `#![cfg_attr(target_os = "none", no_std, no_main)]` works then,
/// provided the macros are imported by name in every module that uses them:
/// `use fe_ulib::{eprint, eprintln, print, println};`.
#[macro_export]
macro_rules! entry {
    (main) => {
        #[cfg(target_os = "none")]
        #[unsafe(no_mangle)]
        fn __fe_main() -> i32 {
            $crate::rt::Termination::report(main())
        }

        #[cfg(all(not(target_os = "none"), not(test)))]
        #[unsafe(export_name = "main")]
        extern "C" fn __fe_host_main(_argc: i32, _argv: *const *const u8) -> i32 {
            $crate::rt::run_host(main)
        }
    };
    ($function:path) => {
        #[cfg(target_os = "none")]
        #[unsafe(no_mangle)]
        fn __fe_main() -> i32 {
            $crate::rt::Termination::report($function())
        }

        #[cfg(not(target_os = "none"))]
        #[allow(dead_code)]
        fn main() {
            let code = $crate::rt::run_host($function);
            $crate::process::exit_without_cleanup(code);
        }
    };
}

/// The laptop side of [`entry!`](crate::entry): run `main`, flush and report
/// the exit code. A panic becomes exit code 101, as on Ferrite.
#[cfg(not(target_os = "none"))]
pub fn run_host<T: Termination>(main: fn() -> T) -> i32 {
    crate::back::prepare_runtime();
    crate::exit::register();
    match std::panic::catch_unwind(move || main().report()) {
        Ok(code) => crate::exit::finish(code),
        Err(_) => {
            // As on Ferrite: a closed pipe does not change the code of a panic.
            crate::io::stdio::flush_after_panic();
            crate::exit::cleanup();
            101
        }
    }
}

#[cfg(target_os = "none")]
mod start {
    use core::fmt::Write;
    use core::sync::atomic::{AtomicBool, Ordering};

    use crate::abi::process::{SIG_IGNORE, SIGPIPE, StartInfo};
    use crate::back;

    unsafe extern "Rust" {
        /// Defined by `entry!` in the program.
        fn __fe_main() -> i32;
    }

    // The kernel enters here with x0 pointing at the StartInfo. The frame
    // pointer and link register are cleared so that a backtrace ends here, and
    // the stack is aligned even if the kernel did not do it.
    core::arch::global_asm!(
        ".section .text._start,\"ax\"",
        ".global _start",
        ".type _start,%function",
        "_start:",
        "mov x29, #0",
        "mov x30, #0",
        // Tells the first thread apart from the others, see `thread_token`.
        "msr tpidr_el0, xzr",
        "mov x9, sp",
        "and x9, x9, #0xfffffffffffffff0",
        "mov sp, x9",
        "bl {start}",
        "brk #1",
        ".size _start, . - _start",
        start = sym start,
    );

    extern "C" fn start(info: *const StartInfo) -> ! {
        back::set_start_info(info);
        // A closed pipe is reported as EPIPE, the same as in Rust's std.
        // Failing here only means the default action stays.
        let _ = back::sigaction(SIGPIPE, SIG_IGNORE);
        // SAFETY: `entry!` defines the function with exactly this signature.
        let code = unsafe { __fe_main() };
        back::exit(crate::exit::finish(code))
    }

    /// Collects a panic message without using the heap, which may be the
    /// thing that just failed.
    struct Message {
        text: [u8; 512],
        len: usize,
    }

    impl Write for Message {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            // The last byte stays free for the newline.
            let room = self.text.len() - 1 - self.len;
            let mut n = s.len().min(room);
            while !s.is_char_boundary(n) {
                n -= 1;
            }
            self.text[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }

    #[panic_handler]
    fn panic(info: &core::panic::PanicInfo) -> ! {
        static PANICKING: AtomicBool = AtomicBool::new(false);
        // A second panic, from the message itself or from the cleanup, or one
        // in another thread at the same time, just ends the process.
        if PANICKING.swap(true, Ordering::SeqCst) {
            // Time for another thread to get its message out first.
            let _ = back::sleep_ns(100_000_000);
            back::exit(101);
        }
        let mut message = Message {
            text: [0; 512],
            len: 0,
        };
        let name = back::program_name();
        // Writing into the fixed buffer cannot fail, long text is cut.
        let _ = write!(message, "{name}: panicked");
        if let Some(at) = info.location() {
            let _ = write!(message, " at {at}");
        }
        let _ = write!(message, ": {}", info.message());
        message.text[message.len] = b'\n';
        crate::io::stdio::flush_after_panic();
        let _ = back::write(2, &message.text[..message.len + 1]);
        crate::exit::cleanup();
        back::exit(101)
    }
}
