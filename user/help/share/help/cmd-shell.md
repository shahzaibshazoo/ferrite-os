# Commands: Shell & Scripting

Tools for shell scripts, automation, timing, and terminal control.

## Printing, Evaluation, and Logic

| Command | Summary |
| --- | --- |
| `echo` / `printf` | Write text or formatted strings to standard output |
| `test` / `[` | Evaluate file, string, and integer conditions |
| `true` / `false` | Return exit status `0` or `1` |
| `expr` | Evaluate integer arithmetic or string expressions |
| `seq` | Print a sequence of numbers (`seq 1 10`) |
| `yes` | Repeatedly print a line until stopped |

## Environment, Execution, and Timing

| Command | Summary |
| --- | --- |
| `env` / `printenv` | Print environment variables or run with modified env |
| `which` | Locate an executable in `PATH` |
| `xargs` | Build and execute command lines from standard input |
| `sleep` | Pause for a given number of seconds |
| `time` | Measure real, user, and system runtime of a command |
| `timeout` | Stop a command automatically if it exceeds a time limit |
| `nohup` | Run a command immune to hangup signals |
| `watch` | Re-run a command periodically and display its output |

## Terminal & Calendar Utilities

| Command | Summary |
| --- | --- |
| `clear` / `reset` | Clear the terminal screen or reset terminal state |
| `tty` / `stty` | Print terminal device name or configure line settings |
| `date` | Show current date and time (or format with `+...`) |
| `cal` | Print a monthly calendar in the terminal |

Example timed check:

```
timeout 5 ping -c 3 192.168.1.1
watch -n 2 temp
```
