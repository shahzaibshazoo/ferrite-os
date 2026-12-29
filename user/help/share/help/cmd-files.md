# Commands: Files & Directories

These commands come from `coreutils`. Run `COMMAND --help` for full flags on any command.

## Listing & Inspecting

| Command | Summary |
| --- | --- |
| `ls` | List directory contents (`ls -la` for details and hidden files) |
| `tree` | Display a directory hierarchy as an indented tree |
| `stat` | Show exact file size, permissions, owner, and timestamps |
| `file` | Identify file type from magic headers |
| `find` | Search directory trees by name, type, or size |
| `readlink` / `realpath` | Resolve symbolic links and canonical paths |
| `basename` / `dirname` | Extract filename or parent directory from a path |

## Creating, Copying, Moving, and Removing

| Command | Summary |
| --- | --- |
| `cp` | Copy files or directories (`cp -r` for directories) |
| `mv` | Move or rename files and directories |
| `rm` | Remove files (`rm -r` for directories) |
| `mkdir` / `rmdir` | Create directories (`mkdir -p`) or remove empty ones |
| `ln` | Create hard links or symbolic links (`ln -s target link`) |
| `touch` | Create an empty file or update its modification time |
| `mktemp` | Safely create a unique temporary file or directory |
| `truncate` | Shrink or extend a file to a specified byte size |

## Permissions, Archives, and Raw Disks

| Command | Summary |
| --- | --- |
| `chmod` | Change file mode bits (e.g. `chmod 755 script.sh`) |
| `chown` | Change file owner and group (requires `sudo`) |
| `tar` | Create, list, or extract `.tar` / `.tar.gz` archives |
| `gzip` / `gunzip` / `zcat` | Compress, decompress, or stream `.gz` files |
| `dd` | Copy raw byte blocks between files or devices |
| `sync` | Flush dirty filesystem buffers to storage |

Example archive workflow:

```
tar -czf backup.tar.gz ~/Documents
tar -tzf backup.tar.gz
```
