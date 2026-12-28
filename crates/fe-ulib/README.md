# fe-ulib

The standard library of Ferrite programs. Names and behaviour follow Rust's `std`.
Programs run on Ferrite through system calls and on the laptop through Linux, with
the same interface.

## A program

```rust
#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::prelude::*;
use fe_ulib::{env, fs};

fe_ulib::entry!(main);

fn main() -> i32 {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: show file");
        return 2;
    };
    match fs::read_to_string(&path) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(e) => {
            eprintln!("show: {path}: {e}");
            1
        }
    }
}
```

Both attribute lines apply on the laptop too:

- `#![no_std]`: with `std` in scope, the prelude's `println!` and the one of `std`
  collide and the build stops with "`println` is ambiguous".
- `no_main`: Rust does not accept a `main` that returns a number as a program's
  entry. Unit tests still work, which is why it says `not(test)`.

A program that has a `[dependencies]` entry for this crate needs no panic handler
and no allocator of its own, both come from here.

Put `use fe_ulib::prelude::*;` into every module that prints or uses `vec!` and
`format!`.

## Modules

`io` `fs` `path` `env` `process` `thread` `sync` (with `mpsc`) `time` `net` `poll`
`signal` `shm` `term` `sys` `rand` `display` `collections` and `heap`, the
allocator.

## How it differs from std

- Errors are `Errno` everywhere. There is no `ErrorKind`: match on the number.
  A time limit that runs out is `EAGAIN` for socket reads and writes and
  `ETIMEDOUT` for connecting.
- Paths and names are `&str` and `String`.
- Locks never poison. `lock()` still returns a `Result` so that `std` code compiles.
- Signals have no handlers, see `signal`. A signal that is ignored stays ignored
  in children, one that is set to notify goes back to its default there. A shell
  therefore uses `notify` for the signals its commands should still receive.
- `thread::scope` and `HashMap` are not provided. Use `BTreeMap`.
- On Ferrite a panic in any thread ends the program with code 101.
- There are no thread local variables, and no thread names on Ferrite.
- IPv4 only.

## On the laptop

Local sockets live in `/tmp/ferrite-<uid>/` or `$FERRITE_RUNTIME`, shared memory
in `/dev/shm`. Changes to the machine (power, clock, host name, mounts, network
settings) are refused, and there is no frame buffer or input device (`ENODEV`).

## Tests

`cargo test -p fe-ulib` on the laptop. On Ferrite run the `selftest` example:
`cargo build --release -p fe-ulib --target aarch64-unknown-none --examples`.
The host tests cover the Linux back end and everything above both back ends.
`selftest` is what checks the system calls.

## Limits

- `fs::remove_dir_all` walks by path. Do not run it as root on a tree that
  another user can change at the same time.
- The allocator keeps the pages of small blocks for later use and never returns
  them to the system. Each size in use reserves 64 KiB of address space, of
  which only the touched pages take memory.
- `net::lookup_host` asks for IPv4 addresses only and keeps no cache.
