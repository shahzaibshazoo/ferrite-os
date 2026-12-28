# fe-users and accounts, user database, login, passwd, sudo

* State on 29 December 2026: **started, not finished**
* Paths: `crates/fe-users`, `user/accounts`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

- crates/fe-users: read and change /etc/passwd, /etc/group and /etc/shadow (root directory can be changed for tests and for building images on the laptop). Lookup by name and id, group membership, add, change and remove users and groups, free ids from 1000, names checked against [a-z][a-z0-9_-]{0,31}. Passwords as argon2id in PHC format (19456 KiB, 2 passes, 1 lane, 16 byte salt), verification takes the same time for unknown users and locked accounts, minimum length 8, simple strength estimate. Writes are atomic with a lock file, mode 0600 for shadow, a damaged line never breaks the rest. Creating a user makes the home directory 0700 with the skeleton from /usr/share/defaults/home and the usual folders. Functions to start a login session (environment, working directory, uid, gid, groups).
- user/accounts: one binary with links login, passwd, sudo, su, useradd, userdel, usermod, groups, id, whoami, checkpass. login asks for name and password on a terminal, shows /etc/motd and the last login, starts the shell of the user in a new session with the terminal as controlling terminal, delays after failures, times out. sudo runs with the set-user-id bit (real uid from getruid), needs the admin group, asks for the user's own password, remembers success for 5 minutes per terminal in /run/sudo with checks that nobody can forge it, resets the environment, supports -i, -u, -k, and writes to /var/log/auth.log. passwd changes the own password after asking for the old one, root can change others. checkpass reads a password from standard input for the calling real uid and limits guessing.
- Programs that run with the set-user-id bit treat arguments, environment, descriptors and limits as hostile. Never print or log a password, wipe buffers.
Tests on the laptop with temporary root directories, including concurrent changes, damaged files and timing of verification. The programs must also build for aarch64-unknown-none.
