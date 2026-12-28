# Inside the kernel

For people who work on the kernel. `DESIGN.md` in the project root describes the system around it, `crates/fe-abi` the
system calls. Where this file and the code disagree, the code is right and this file needs a fix.

## Map

| Path | What it does |
|---|---|
| `arch/` | Start code, exception vectors, thread switch, floating point registers, GIC, timer, other cores, cache and barrier helpers. The only place with assembly |
| `mm/` | `frame` physical pages (buddy), `heap` kernel heap, `dma` uncached memory for devices, `paging` translation tables, `space` address spaces of processes |
| `sync/` | `SpinLock`, `SleepLock`, `WaitQueue`, `PollSet`, `Once` |
| `sched/` | Threads and the scheduler |
| `user/` | Processes: `table` relations and wait, `exec` program loader, `signal`, `futex`, `memory`, `shm`, `info`, `calls` the system call dispatcher |
| `file/` | Descriptors, `calls` on files, `tree` mounts, `pipe`, `proc` |
| `dev/` | `/dev`: registry in `mod`, `memory` (null, random, kmsg), `tty`, `screen`, `board` (firmware, temperature, clock), `power`, `block`, `input` |
| `net/` | Sockets: `calls`, `local`, `inet` |
| `boot`, `main` | Device tree, order of the start |
| `log`, `panic`, `uart`, `irq`, `time`, `random`, `env` | What the names say. `env` implements `fe_hal::Env` for the driver crates |
| `selftest` | Tests that run inside the kernel |

## Where code runs

| | thread | interrupt handler | panic |
|---|---|---|---|
| may sleep, take a `SleepLock`, touch user memory | yes, unless it holds a spin lock | no | no |
| may take a `SpinLock` | yes | yes | no |
| may allocate | yes | yes, but better not | no |

- Interrupts are off while a spin lock is held and in every handler. Keep both short, below 100 microseconds.
- Kernel code is preempted at any point where interrupts are on.
- The kernel is compiled without floating point. User registers are saved when threads switch.
- Kernel stacks have 32 KiB. No large arrays on the stack, 1 KiB is plenty.

## Rules

1. **Order of locks.** A sleeping lock may be held while taking a spin lock, never the reverse. Among spin locks: thread list, then process
   table. Futex bucket, then `inner` of the address space. List of a wait queue, then scheduler. The frame buffer has its own order: `SCREEN`, then `layout` of the
   address space (sleeping), then `inner` (spin). Page faults and copies to and from programs never take `layout`. A new lock that is held while calling another part of the kernel needs a
   comment that says so.
2. **Dropping can sleep.** The last `Arc` of a file, a process, an address space or shared memory closes things. Never drop one under a spin lock. Take it out of
   the structure, release the lock, then drop.
3. **User memory** is reached only through `AddressSpace::{read, write, get, put, read_vec, read_string}`. They check every page and return EFAULT. Read a value
   once and work with the copy, because another thread can change it at any time.
4. **Programs are not trusted.** Check every length, offset and number that comes from them, use checked arithmetic, and limit what they can make the kernel allocate.
   Use `try_reserve` for sizes a program chooses. No program may cause a panic.
5. **Neither are devices, disks and the network.** Every wait on hardware ends after a time.
6. Hand devices only memory from `Env::dma_alloc`. The caches are not coherent with devices.
7. `unsafe` needs a `// SAFETY:` comment that says why it holds, not what it does.
8. A panic is for a broken promise inside the kernel. Everything else returns an `Errno` or logs an error and goes on.
9. No stubs that pretend. What is missing returns ENOSYS, ENODEV or EAFNOSUPPORT.

## Memory

- An address space has two locks. `layout` is a sleeping lock and held during the whole of `map`, `unmap` and `protect`. `inner` is a spin lock for one step of
  at most 64 pages, so that interrupts are never off for long.
- The last 2048 free pages belong to the kernel. Memory for programs comes from `frame::alloc_user` or `alloc_for_program`, which fail before that. The kernel heap uses
  `frame::alloc`, which does not. So data whose size a program chooses must not sit in the heap without a limit.
- When programs get no more memory, `user/memory.rs` ends the one that uses most. Pid 1 is never chosen, programs with a negative nice value come last.
- A program can have 16384 areas, there can be 4096 threads, 1024 processes and 400 processes per user.

## Scheduler

Two classes: realtime, and fair with nice values. The tick is 4 ms. A thread that slept gets at most 6 ms of credit, one that ran alone owes the others at most 50 ms,
and a new one starts 1 ms behind its creator. The fair queue and the timers are heaps of fixed size, the realtime queue is a linked list, so a wake-up never allocates.

## Waiting and waking

```rust
static ARRIVED: WaitQueue = WaitQueue::new();

// The closure runs before every sleep and must not sleep itself.
let packet = ARRIVED.wait_io(how, || LIST.lock().pop_front())?;

// First change the state, then wake.
LIST.lock().push_back(packet);
ARRIVED.wake_one();
```

`Sleep` says how long: `FOREVER`, `INTERRUPTIBLE` (a signal gives EINTR), `NOT` (do not wait), `until(deadline)`. Everything that waits for another program or for the
network is interruptible. The system call layer restarts calls that ended with EINTR when no signal has to be reported.

## Recipes

**A thread:** `sched::spawn("[name]", Class::Fair, || loop { .. })`. `Class::Realtime` only for short reactions to hardware.

**An interrupt:** `irq::register(line, cpu, || ..)`. The line is the GIC number (SPI + 32). Quiet the device in the handler, wake a thread, return.

**A device in /dev:** `dev::add("name", Perm::new(0o600), |flags| Ok(Arc::new(MyFile)))` with a type that implements `file::File`. `dev::remove` takes it out again.

**A file object:** implement `file::File`. Streams ignore the position. After every change of what `poll` returns, wake a queue from `queues`. Closing is `Drop`.

**A socket:** implement `File` and `net::Socket` on the same type and return `Some(self)` from `File::socket`.

**A file in /proc:** `proc.add("name", Perm::new(0o444), Entry::file(|| Ok(text.into_bytes())))` in `file/proc.rs`.

**A system call:** the number and the comment in `fe-abi` are the contract. The dispatcher is `user/calls.rs`, every implementation has the form `fn(&Call) -> Result<usize>`.

## Log

`info!`, `warn!`, `error!`, `debug!`, lower case, starting with the part it is about: `info!("usb: new keyboard")`. Not from code that programs can run in a loop.

## Build and test

The short way is `kernel/tools/test.sh`, which builds everything and runs all groups, or `kernel/tools/test.sh <group>`. By hand:

```
source env.sh kernel
kernel/tools/mk.sh                               # build kernel8.img
kernel/tools/run.sh selftest 60                  # tests inside the kernel, ends by itself
kernel/tools/img.sh                              # test.img with the example programs of fe-ulib
kernel/tools/run.sh "init=/bin/selftest" 60 -initrd $CARGO_TARGET_DIR/test.img
kernel/tools/run.sh "panic=0 mem=384 init=/bin/ktest -- tcp" 60 -initrd $CARGO_TARGET_DIR/test.img -nic user
```

The last line runs one check from a program. These checks are in `user/ktest`, `kernel/tools/test.sh` has the names of all of them in its groups. A new one runs only when its name is added there.

Kernel arguments: `init=/path` first program, `selftest` for all tests inside the kernel or `selftest=<word>` for those with the word in their name, `panic=<seconds>` until the restart after a panic, `video=1280x720`, `mem=256` uses only the first 256 MiB (at least 192), `profile=1000` samples a second (see `tools/profile.py`). Words after `--` are arguments of the first program.
The emulator has no caches and no real timing. What works there can still be wrong on the board, so barriers, cache maintenance and reset times need reading, not only testing.
