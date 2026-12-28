# coreutils, file and text commands

* State on 29 December 2026: **started, not finished**
* Paths: `user/coreutils`
* Builds on: [ulib](ulib.md), [util](util.md)

## Task

One binary with links for each command (name taken from argv[0], or "coreutils NAME args"). Behaviour and options follow the common GNU usage closely enough for everyday scripts.
- Files: ls (-l -a -A -h -R -t -S -r -1 -d -i -F, columns for the terminal width, colours by type, natural sort), cp (-r -p -f -i -n -u -v), mv, rm (-r -f -i -v, refuses /), mkdir -p, rmdir, touch, ln -s, readlink -f, realpath, basename, dirname, stat, chmod (octal and symbolic, -R), chown -R, du (-s -h -d), df -h, find (name, iname, path, type, size, mtime, newer, maxdepth, mindepth, empty, exec with + and ;, print0, delete, and, or, not), tree, file (by content), mktemp, sync, dd, truncate, split, cmp, diff -u, tar (create, extract, list, gzip with miniz_oxide, safe against paths that leave the directory), gzip, gunzip, zcat.
- Text: cat -n, head, tail (-n -c -f), wc, sort (-n -r -u -k -t -h), uniq (-c -d -u), cut, paste, tr, tee, nl, rev, tac, fold, fmt, column -t, seq, yes, echo, printf, grep (-i -v -n -r -l -c -o -w -x -E -F -A -B -C, colours) with the regex engine of fe-util, sed (s with flags, d, p, a, i, c, y, addresses, ranges, -n, -i, -e), awk is not needed, xargs (-0 -n -I -P), od, hexdump -C, strings, base64, md5sum, sha1sum, sha256sum and sha512sum (with -c, crates from RustCrypto), less (search with highlight, line numbers, follow mode, colours passed through, handles files of 1 GB without loading them), clear, reset, true, false, test, expr, sleep, date (format, set with -s, -u, time zone from /etc/ferrite.conf), cal, env, printenv, pwd, which, tty, stty (common settings), time, timeout, nohup, watch.
- Streams everything, never loads whole files without need. Continues after errors on single files and returns 1. Works with file names that contain spaces, newlines and invalid options. Stops quietly when the output pipe closes.
Tests on the laptop: compare with the GNU tools for several hundred command lines on generated trees and files (skip a comparison when the tool is missing), interactive programs through a pseudo terminal, large files.
