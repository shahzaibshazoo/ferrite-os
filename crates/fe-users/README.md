# fe-users

User accounts, groups, password hashing, authentication throttling, audit logging and login session
setup for Ferrite OS. `no_std` with `alloc`, `#![forbid(unsafe_code)]` on Ferrite (`target_os = "none"`), built on `fe-ulib` and
`fe-util`.

Everything operates through a `Database` rooted at `/` on a running system or at any temporary
directory for host tests and image building.

## What it provides

| item | what it does |
|---|---|
| `Database` | read and atomically modify `/etc/passwd`, `/etc/group` and `/etc/shadow` under `/etc/.accounts.lock` |
| `NewUser`, `UserChange`, `Removal` | create users with private `0700` home directories from `/usr/share/defaults/home`, update fields and groups, remove users safely |
| `check_new_password`, `validate_password_hash`, `strength` | enforce plain password rules, strictly validate finished Argon2id PHC hashes and estimate strength |
| `Session` | build a clean session environment (`HOME`, `LOGNAME`, `PATH`, `SHELL`, `TERM`, `USER`), working directory, uid, gid and group list |
| `Throttle` | persistent exponential backoff in `/run/auth` after failed password checks |
| `state::StateDir` | root-owned `0700` directory with verified `0600` state files for `sudo` tickets and throttling |
| `Database::log`, `last_login`, `record_login` | append sanitized lines to `/var/log/auth.log` (mode `0600`, rotated at 512 KiB) and track `/var/log/lastlog` |

## Example

```rust
use fe_users::{Database, NewUser, Secret, Zeroizing};

let db = Database::at("/tmp/ferrite-root");
db.init()?;

let secret: Secret = Zeroizing::new(b"seven copper kettles".to_vec());
let added = db.add_user(&NewUser {
    full_name: "Ada Lovelace",
    password: Some(&secret),
    admin: true,
    ..NewUser::new("ada")
})?;

if let Some(user) = db.authenticate("ada", &secret)? {
    let session = db.session(&user, Some("xterm-256color"))?;
    let mut shell = session.shell_command();
    let _ = shell.spawn()?;
}
# Ok::<(), fe_users::Error>(())
```

## Security and format rules

* Account and group names must match `[a-z][a-z0-9_-]{0,31}`. Reserved system names (`root`, `admin`, `video`) are rejected for new user creation. New user and group numbers start at
  1000 and climb upward so removed numbers are not immediately reused.
* Passwords are stored as Argon2id PHC strings (`m=19456,t=2,p=1`, 16-byte random salt, 32-byte
  tag) in `/etc/shadow` with mode `0600`. Precomputed hashes from `/boot/setup.conf` can be
  validated with `validate_password_hash` and stored via `Database::add_user_with_hash` or
  `Database::set_password_hash`.
* `Database::authenticate` runs the same Argon2id work and constant-time comparison for unknown
  users, locked accounts, damaged hashes and wrong passwords.
* Account files are replaced atomically under `/etc/.accounts.lock`. Lock reads use `O_NOFOLLOW | O_NONBLOCK`, locks held by a living process are never stolen regardless of age, zombie PIDs are treated as dead, and stale-lock recovery is serialized behind an auxiliary `.break` lock without moving live locks aside. Damaged lines are skipped on
  lookup and preserved unchanged on write.
* Home directories are created with mode `0700` and chowned last. Removal refuses symbolic links
  and paths outside `/home/<name>`, moving the tree into a private staging directory before
  deletion.
* Removing or demoting the last administrator with a set password is refused unless forced.

## Limits

* Account files larger than 1 MiB and lines longer than 4096 bytes are rejected or treated as
  damaged.
* Stored and precomputed Argon2id parameters must stay within `m=8192..=65536`, `t=2..=8` and `p=1..=4` so neither weak hashes nor memory-exhausting entries are accepted.
* Passwords are limited to `MAX_PASSWORD` (512 bytes) and at least `MIN_PASSWORD` (8 characters).
* The Ferrite kernel tracks only the primary group of a process, so supplementary groups are
  queried from `/etc/group` via `Database::group_ids` and `Session::groups`.

## Tests

```sh
cargo test -p fe-users
cargo build --release --target aarch64-unknown-none -p fe-users
```
