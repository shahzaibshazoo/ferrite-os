# fe-ulib, the standard library of all programs

* State on 29 December 2026: **written and reviewed**
* Paths: `crates/fe-ulib`

## Task

Almost every other module waits for this one, so get the interface right and keep names and behaviour as close to Rust's std as possible. Two back ends behind one interface: src/sys/ferrite.rs (system calls with inline assembly, target_os = "none") and src/sys/host.rs (Rust std, plus the libc crate as a dependency only for cfg(not(target_os = "none"))). On the target the crate is no_std with alloc. Errors are fe_abi::Errno everywhere, with io::Error and io::Result as aliases.

Modules and minimum content:
- Runtime: macro entry!(main) where main returns i32 or (). On the target: _start in global_asm (x0 = *const StartInfo, 16 byte aligned stack, calls Rust), a panic handler that prints program name, message and location to standard error and exits with 101, and a thread safe global allocator (size classes on top of MMAP, large blocks mapped directly and returned with MUNMAP). On the host: an ordinary main that passes on the exit code.
- prelude: Vec, String, ToString, ToOwned, Box, Arc, Rc, format!, vec!, print!, println!, eprint!, eprintln!, the io traits, Duration. Writing to a closed pipe must end the program quietly with code 141, never panic.
- io: Read, Write, Seek, BufRead, BufReader, BufWriter, LineWriter, stdin/stdout/stderr (stdout is line buffered on a terminal and block buffered otherwise, flushed at exit), copy, read_to_string, pipe().
- fs: File, OpenOptions, Metadata, metadata, symlink_metadata, read, read_to_string, write, write_atomic (temporary file, fsync, rename), read_dir, create_dir, create_dir_all, remove_file, remove_dir, remove_dir_all, rename, copy, set_permissions, chown, symlink, read_link, hard_link, canonicalize, set_times, statfs, sync, mount, umount. Paths are &str. Module path: join, parent, file_name, file_stem, extension, normalize, is_absolute.
- env: args, var, vars, set_var, current_dir, set_current_dir, home_dir.
- process: Command (PATH lookup, args, env, current_dir, stdin/stdout/stderr with Stdio Inherit, Null, Piped, Fd, extra descriptors by number, uid/gid, new_session with a controlling terminal, process_group, foreground), Child (id, wait, try_wait, kill, wait_with_output), ExitStatus (code, signal), exit, id, kill, getuid, getgid, getruid, setuid, wait_any.
- thread: spawn with JoinHandle and results, sleep, yield_now, Builder with name and stack size. sync: Mutex, RwLock, Condvar with timeouts, OnceLock, LazyLock, mpsc channels, all on FUTEX on the target.
- time: Instant, SystemTime with now, set and nanoseconds since 1970.
- net: TcpStream, TcpListener, UdpSocket (broadcast, join_multicast), PingSocket, LocalStream and LocalListener (by name, peer_uid), read and write timeouts, set_nonblocking, set_nodelay, shutdown, lookup_host(name) -> Vec<Ipv4Addr> which reads /etc/hosts, asks the DNS servers of the interface with retries and random ids over UDP, and asks 224.0.0.251:5353 for names ending in .local. The DNS parser treats every answer as hostile. interfaces(), configure(), socket_list(). Use core::net address types.
- poll: poll(&mut [PollFd], Option<Duration>), trait AsFd with the raw descriptor number, OwnedFd.
- signal: notify, ignore, default, take. shm: SharedMemory create, open, id, slices. term: is_terminal, size, set_size, RawMode guard that restores the mode on drop, foreground group, Pty::open, on the host through openpty.
- sys: info, processes, kernel_log, uname, hostname, set_hostname, power, rand::fill, rand::u64. display: Framebuffer (open, info, map, flush, set_mode) and InputDevice (read events, inject), which return ENODEV on the host.
- On the host local sockets live in /tmp/ferrite-<uid>/ (or $FERRITE_RUNTIME), shared memory in /dev/shm.

Tests on the host for every module, including pipes between processes, threads with contention, buffered reading at odd sizes, DNS parsing of truncated and looping packets, and the allocator (test it on the host through its own interface with a mock page source). Write examples/hello.rs style small programs only if they help. Check that a trivial program built for aarch64-unknown-none links with user/user.ld and look at its size and program headers.

## Notes for users of this module

Program skeleton (DESIGN.md section 6 form does not compile on the laptop):
#![no_std]
#![cfg_attr(not(test), no_main)]
use fe_ulib::prelude::*.
Fe_ulib::entry!(main).   // fn main() -> i32 or ()
Add fe-ulib = { workspace = true } and delete the stub's panic_handler. Import the prelude in every module that prints or uses vec!/format!. See crates/fe-ulib/README.md.

Errors: Errno everywhere, io::Error = Errno, no ErrorKind. Socket time limit: EAGAIN. Connect: ETIMEDOUT.
Paths are &str: path::join -> String. Parent/file_name/extension -> Option<&str>.
env::args() yields String. Env::var(n) -> Result<String>.
fs: read_to_string, write_atomic(p, data), write_atomic_mode(p, data, 0o600).
process::Command: fd(n, &x), uid, gid, controlling_terminal(0), process_group(0), foreground(true). Waitpid(pid, WNOHANG|WUNTRACED) -> Result<Option<(u32, ExitStatus)>>.
poll::poll(&mut [PollFd], Option<Duration>), poll::pollfd(&x, POLLIN).
signal::notify/ignore/default(sig), take() -> Option<i32>.
net: LocalListener::bind("display"), accept() -> (LocalStream, SockAddr), peer_uid(). Lookup_host(name) -> Result<Vec<Ipv4Addr>>. UdpSocket::bind_reuse.
shm::SharedMemory::create(len) / open(id) / id() / as_u32_mut_slice().
term::Pty::open() gives master and slave Files. RawMode::enable(&fd).
display::Framebuffer::open(), map() -> &mut [u32] (use stride_pixels()), flush(&[Rect]). InputDevice::read_events / inject.
sys::info, processes, kernel_log, power(Power::Off). Rand::fill, rand::u64.

Pitfalls: stdout is buffered, flush prompts. Ignored signals are inherited by children, notified ones reset, so shells should use notify. Accept and connect retry through signals: poll first. No thread::scope, HashMap or IPv6. mount, power, clock, hostname and network changes are refused on the laptop.

## Known gaps

* Never run on the Ferrite kernel. Run the selftest example there: cargo build --release -p fe-ulib --target aarch64-unknown-none --examples
* Ferrite back end calls for files, directories, pipes, poll, spawn/wait, sockets, terminals, shared memory, mounts, system lists, framebuffer and input are compiled but never executed
* Host tests do not cover Framebuffer map/flush/set_mode or InputDevice reads (ENODEV on the laptop)
* lookup_host is tested against loopback fake servers only, not a real DNS server or mDNS multicast
* The ping socket test returns early if the laptop forbids ping sockets
* remove_dir_all walks by path and is unsafe as root on a tree another user can change (the ABI has no openat)
* The allocator never returns small-block chunks to the kernel
* Not provided: thread::scope, thread locals, HashMap, IPv6, io::ErrorKind

## Remarks on the contract

* DESIGN.md section 6 example fails on the laptop: E0659 'println is ambiguous' and E0277 'main has invalid return type i32' (verified). The macro cannot fix E0277. Replace it with #![no_std] + #![cfg_attr(not(test), no_main)], or entry!(run) with #![cfg_attr(target_os = "none", no_std, no_main)] plus explicit use fe_ulib::{println, ...}. Other program authors need to know this now
* The .cargo/config.toml target aarch64-unknown-none should add -C link-arg=-zmax-page-size=4096: stripped hello shrinks from 102912 to 41472 bytes
* Kernel must allow a thread to MUNMAP its own stack and then call THREAD_EXIT(0) without touching the user stack in between
* Kernel must accept a page-rounded length in MUNMAP for shared memory and framebuffer mappings
* GETRANDOM has no documented result: ulib accepts 0 (all filled) or a byte count
* KLOG_READ: ulib assumes the offset counts from the start of the retained log and 0 means end
* NETIF_LIST, PROC_LIST, SOCKET_LIST: ulib grows the buffer while the returned count >= max (up to 16384 entries), so either total or written count works
* Nonblocking CONNECT is assumed to return EINPROGRESS, then POLLOUT and SO_ERROR give the result
* ACCEPT and PIPE flags are assumed to take fs::open flags. Ulib passes CLOEXEC
* Very long timeouts reach SLEEP, FUTEX and POLL as u64::MAX-1, so the kernel must add them to the clock with saturation
* Every fe-ulib program sets SIGPIPE to ignore at start, which its children inherit
* DNS servers are taken from NetIf.dns of interfaces with NETIF_UP, so netd or the kernel must fill them
* chmod and chown on FAT: ulib tolerates EOPNOTSUPP in write_atomic and copy

## Found in review and still open

* major, DESIGN.md section 6 (not this module's file): The program example does not build on the laptop (E0659 println is ambiguous, E0277 main returns i32), although it builds for aarch64. Use #![no_std] plus #![cfg_attr(not(test), no_main)] as in the fe-ulib README, which builds on both.
* minor, .cargo/config.toml (not this module's file): User programs are linked with 64 KiB page alignment. Stripped hello is 102912 bytes. The author measured 41472 with -C link-arg=-zmax-page-size=4096, which I did not re-measure.
* minor, crates/fe-ulib/src/fs.rs (remove_dir_all): Walks by path, so a root process removing a tree that another user can change could be led through a swapped symlink. Documented in the README. Fixing it likely needs directory relative system calls, which I did not find in use in this crate.
* minor, crates/fe-ulib/src/io/buffered.rs (LineWriter::write): Can return an error after part of the data was already buffered, so a caller retrying after EAGAIN could send it twice.

## Remarks of the review

* Nothing was run on real Raspberry Pi hardware, only QEMU.
* Not run on the Ferrite kernel: mount and umount, power, setting the clock or host name, network configure, UDP broadcast and multicast, PingSocket, DNS and mDNS lookup, and spawning with another uid or gid. The self-test runs as root, so non-root permission paths are untested.
* The framebuffer check only proves that map, flush and set_mode succeed, not that pixels appear. Input was only injected, not read from a real device.
* DNS was tested on the host against loopback fake servers only.
* Not provided: thread::scope, thread locals, HashMap, IPv6, io::ErrorKind. The allocator never returns small block chunks to the system.
* cargo test --test runtime on its own runs whatever example binaries already exist, so it can test a stale selftest. The full cargo test -p fe-ulib rebuilds them.
* For the integrator: fix the DESIGN.md section 6 example and consider -zmax-page-size=4096 in .cargo/config.toml.
* The kernel was being edited by its author while I tested against it, so the QEMU results apply to the tree as built on 2026-12-28 in the evening.
