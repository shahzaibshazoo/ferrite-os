# sh

The Ferrite OS command shell (`/bin/sh`), written in `no_std` Rust on top of `fe-ulib` and `fe-util`.

## Usage

```rust
use sh::{Shell, parse};

let mut shell = Shell::new("sh".into());
let program = parse::parse("echo hello").unwrap();
let _ = shell.run_program(&program);
```

## Module boundaries

- Shared core: `lib.rs`, `main.rs`, `ast.rs`, `parse.rs`, `expand.rs`, `arith.rs`, `pattern.rs`, `escape.rs`, `vars.rs`, `wire.rs`, `os.rs`, `shell.rs`
- Track 5: `exec.rs`, `jobs.rs`, `trap.rs`
- Track 6: `builtins/mod.rs` and submodules under `builtins/`
- Track 7: `interactive/mod.rs`, `interactive/history.rs`, and submodules under `interactive/`

## Current limits

Execution, job control, traps, builtins, and interactive editing are defined as explicit error-returning stubs until Tracks 5, 6, and 7 are implemented.
