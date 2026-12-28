# fe-users and accounts, user database, login, passwd, sudo

* State on 28 December 2026: **written and tested on the host, target release builds clean**
* Paths: `crates/fe-users`, `user/accounts`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

- crates/fe-users: read and change /etc/passwd, /etc/group and /etc/shadow (root directory can be changed for tests and for building images on the laptop). Lookup by name and id, group membership, add, change and remove users and groups, free ids from 1000, names checked against [a-z][a-z0-9_-]{0,31}. Passwords as argon2id in PHC format (19456 KiB, 2 passes, 1 lane, 16 byte salt), verification takes the same time for unknown users and locked accounts, minimum length 8, simple strength estimate. Writes are atomic with a lock file, mode 0600 for shadow, a damaged line never breaks the rest. Creating a user makes the home directory 0700 with the skeleton from /usr/share/defaults/home and the usual folders. Functions to start a login session (environment, working directory, uid, gid, groups).
- user/accounts: one binary with links login, passwd, sudo, su, useradd, userdel, usermod, groups, id, whoami, checkpass. login asks for name and password on a terminal, shows /etc/motd and the last login, starts the shell of the user in a new session with the terminal as controlling terminal, delays after failures, times out. sudo runs with the set-user-id bit (real uid from getruid), needs the admin group, asks for the user's own password, remembers success for 5 minutes per terminal in /run/sudo with checks that nobody can forge it, resets the environment, supports -i, -u, -k, and writes to /var/log/auth.log. passwd changes the own password after asking for the old one, root can change others. checkpass reads a password from standard input for the calling real uid and limits guessing.
- Programs that run with the set-user-id bit treat arguments, environment, descriptors and limits as hostile. Never print or log a password, wipe buffers.
Tests on the laptop with temporary root directories, including concurrent changes, damaged files and timing of verification. The programs must also build for aarch64-unknown-none.

## Notes for users of this module

See `crates/fe-users/README.md` for the library API and limits.

- `Database::system()` operates on `/` and `Database::at(root)` operates on a test or image root.
- `Database::init()`, `add_user()`, `add_user_with_hash()`, `remove_user()`, `update_user()`, `add_group()`, `remove_group()`, `set_password()`, `set_password_hash()`, `lock_password()`, `unlock_password()`, `authenticate()`, `password_state()`, `validate_password_hash()`, `session()`, `throttle()`, `log()`, `last_login()` and `record_login()` cover all account operations.
- First-boot provisioning (`init`) can validate precomputed Argon2id PHC strings from `/boot/setup.conf` with `fe_users::validate_password_hash(hash: &str) -> Result<()>` and store them via `Database::add_user_with_hash(&self, new: &NewUser, password_hash: &str) -> Result<Added>` or `Database::set_password_hash(&self, name: &str, password_hash: &str) -> Result<()>` under `/etc/.accounts.lock` with `/etc/shadow` mode `0600`.
- `accounts --list` prints the 11 symlink command names one per line (`login`, `passwd`, `sudo`, `su`, `useradd`, `userdel`, `usermod`, `groups`, `id`, `whoami`, `checkpass`) for `xtask` image assembly. `accounts --help` prints usage and every command supports `--help`.
- Setuid hardening: `accounts` opens `/dev/null` on any closed standard descriptor (0, 1, 2) and clears nonblocking mode, resets `SIGCHLD` to default, drops privileges before `groups`, `id`, `whoami`, `--list`, `--help` and non-root refusals, reads piped stdin via descriptor 0 duplication rather than `/dev/stdin`, keeps passwords in pre-allocated `Zeroizing<Vec<u8>>` buffers, binds `/run/sudo` tickets to `(uid, session, leader start_ns, tty ino/ctime)` inside a root-owned `0700` `StateDir` with `0600` files, sanitizes `TERM` and log messages, assumes full root credentials (`setuid(0, 0)`) and ignores terminal stop signals in `passwd` before opening `/etc/shadow` or locking `/etc/.accounts.lock`, never steals a lock held by a living process regardless of age, refuses `userdel -r` (even with `-f`) while live processes of that UID exist and deletes home trees with `O_NOFOLLOW | O_DIRECTORY` and `(dev, ino)` verification without following symlinks, repairs ownership and `0700` permissions on existing non-symlink home directories (copying skeleton defaults via temp file + sync + rename), and enforces mode `0600` on `/var/log/auth.log` and lock files even under hostile `umask`.
- Host testing overrides (`FERRITE_ACCOUNTS_ROOT`, `FERRITE_ACCOUNTS_UID`, `FERRITE_ACCOUNTS_GID`, `FERRITE_ACCOUNTS_DELAY_MS`, `FERRITE_ACCOUNTS_PRIVILEGED`) are compiled out on `target_os = "none"` and ignored whenever real and effective ids differ.

## Known gaps

* Not yet exercised on QEMU or a real Raspberry Pi 4 board (only host tests and `aarch64-unknown-none` release compilation are verified).
* On host environments running as uid 0, `a_session_starts_clean` skips its uid-0 user creation case with a printed note while `session_environment_and_fallbacks_work_under_any_uid` verifies session spawning by dropping to uid 1000.
