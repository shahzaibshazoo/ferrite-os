# sshd, the SSH server with SFTP

* State on 29 December 2026: **not started, only a placeholder**
* Paths: `user/sshd`
* Builds on: [ssh](ssh.md), [users](users.md), [sh](sh.md)

## Task

The network login of the system. Uses fe-ssh for the protocol, fe-users for accounts, fe-ulib for everything else.
- Listener on port 22 from /etc/sshd.conf (port, address, password login yes or no, root login is always refused, allowed users, idle limits). One process per connection ("sshd --session" with the socket as a descriptor), at most 10 connections that are not logged in and 3 per address, 60 seconds to log in, 6 attempts, growing delay per address after failures, log lines in /var/log/auth.log with address, user and fingerprint.
- Host key in /etc/ssh/host_ed25519 (0600), created on the first start from kernel random numbers, fingerprint in the log.
- Public keys from ~/.ssh/authorized_keys with the strict ownership and permission checks of OpenSSH. Passwords through fe-users.
- After login: pseudo terminal with size, terminal modes and TERM, login shell in a new session with the right environment, exec, window changes, signals, exit status and exit signal, end of file in both directions, large transfers at full speed without unbounded buffers, port forwarding with -L and -R within the limits of the user (after login the session process gives up root and runs as the user, so that sockets belong to the user), agent forwarding is not needed.
- SFTP subsystem version 3 as its own program user/sshd/src/bin/sftp-server.rs with extensions posix-rename, statvfs, fsync, hardlink and limits, all operations, many requests in flight, correct attributes and long names, works with scp and sftp of OpenSSH, sshfs and graphical clients. Paths from the client are handled with the rights of the user.
- A command "ssh-keygen-host" is not needed. "sshd --test" checks the configuration.
Test on the laptop as the current user with the real OpenSSH 10.6 client on a free high port (an option or environment variable for tests that skips changing the user and uses a temporary account database): interactive shell with a pseudo terminal through python3 -I pty or script, exec, exit codes, scp and sftp in both directions with checksums, directories, renames, 200 MB files with speed, ssh -L and -R, wrong passwords, limits, 5 parallel sessions, killed clients leave nothing behind. Use -F /dev/null, temporary known_hosts and keys, never the user's own files. Stop everything at the end.
