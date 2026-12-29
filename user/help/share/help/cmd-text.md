# Commands: Text & Inspection

Filter, compare, transform, and verify text or binary files directly from the command line.

## Viewing & Slicing Text

| Command | Summary |
| --- | --- |
| `cat` / `tac` | Print files top-to-bottom or bottom-to-top |
| `head` / `tail` | Show the first or last lines (`tail -f` follows growth) |
| `less` | Interactive pager with forward/backward search |
| `nl` | Number lines of input |
| `wc` | Count lines, words, and bytes (`wc -l`) |
| `cut` / `paste` | Extract columns or merge files side by side |
| `column` / `fmt` / `fold` | Align tables or wrap long lines |

## Searching, Editing, and Sorting

| Command | Summary |
| --- | --- |
| `grep` | Match lines by literal text or regular expression (`grep -rn`) |
| `sed` | Stream editor for scripted search-and-replace |
| `sort` / `uniq` | Sort lines and collapse or count duplicates |
| `tr` / `rev` | Translate or delete characters; reverse each line |
| `diff` / `cmp` | Compare text files line by line or binary files byte by byte |
| `tee` | Copy standard input to both standard output and a file |
| `split` | Break a large file into fixed-size chunks |

## Binary Inspection & Checksums

| Command | Summary |
| --- | --- |
| `hexdump` / `od` | Display hexadecimal or octal byte dumps |
| `strings` | Extract printable ASCII strings from binary files |
| `base64` | Encode or decode Base64 data |
| `md5sum` / `sha1sum` | Compute legacy MD5 or SHA-1 digests |
| `sha256sum` / `sha512sum` | Compute SHA-256 or SHA-512 verification checksums |

Example pipeline:

```
grep -i error /var/log/init.log | tail -n 20
sha256sum /boot/kernel8.img /boot/system.img
```
