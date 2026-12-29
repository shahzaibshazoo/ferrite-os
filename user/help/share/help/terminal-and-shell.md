# Terminal & Shell

The **Terminal** app gives you full interactive access to `sh`, the Ferrite OS POSIX-compatible command shell.

## Terminal Features

- **Tabs**: Open multiple shells in one window and switch between them.
- **Scrollback & Search**: Scroll through command output and copy/paste text.
- **Themes**: Follows your active system theme or lets you pick a dedicated terminal colour scheme and font size.

## Shell Basics (`sh`)

Combine commands with pipes (`|`), redirect output (`>`, `>>`, `2>&1`), and chain commands conditionally (`&&`, `||`):

```
ps aux | grep sshd
dmesg > /tmp/boot.log
mkdir -p ~/projects && cd ~/projects
```

## Variables, Scripts, and Jobs

- Set environment variables with `export NAME=value` and print them with `echo "$NAME"`.
- Run scripts with `sh script.sh` or make them executable with `chmod +x script.sh`.
- Run a command in the background by ending the line with `&`, list background jobs with `jobs`, and bring a job back with `fg` or `bg`.

## Essential Built-in Commands

`cd`, `pwd`, `export`, `unset`, `alias`, `unalias`, `source` (or `.`), `history`, `jobs`, `fg`, `bg`, `wait`, `read`, `set`, `shopt`, `trap`, `umask`, `type`, `command`, `eval`, `exec`, `exit`.

See [Commands: Shell & Scripting](cmd-shell.md) for the complete scripting reference.
