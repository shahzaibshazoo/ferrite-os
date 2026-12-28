#!/usr/bin/env python3
"""Reads the log of a kernel started with profile=1000 and names the places.
usage: profile.py <log> <kernel.elf> [program.elf]"""
import bisect, collections, os, re, subprocess, sys, glob

def symbols(elf):
    nm = glob.glob(os.environ["RUSTUP_HOME"] + "/toolchains/*/lib/rustlib/*/bin/llvm-nm")[0]
    out = subprocess.run([nm, "-C", "--defined-only", "-n", elf], capture_output=True, text=True).stdout
    table = []
    for line in out.splitlines():
        part = line.split(" ", 2)
        if len(part) == 3 and part[1] in "tTwW" and not part[2].startswith("$"):
            name = re.sub(r"::h[0-9a-f]{16}$", "", part[2])
            table.append((int(part[0], 16), name))
    return [a for a, _ in table], [n for _, n in table]

kernel = symbols(sys.argv[2])
program = symbols(sys.argv[3]) if len(sys.argv) > 3 else ([], [])

def name(pc):
    user = pc >> 63 == 0
    at, names = program if user else kernel
    i = bisect.bisect_right(at, pc) - 1
    return ("user: " if user else "") + (names[i] if i >= 0 else hex(pc))

current, lines = None, []
for line in open(sys.argv[1], errors="replace"):
    line = line.strip("\r\n")
    if line.startswith("[profile of "):
        current, lines = line[12:-1], []
    elif line == "[end of profile]" and current:
        own, chains, total = collections.Counter(), collections.Counter(), 0
        for l in lines:
            part = l.split()
            if not part or not part[0].isdigit() or not all(re.fullmatch("[0-9a-f]+", p) for p in part[1:]):
                continue
            n, pcs = int(part[0]), [int(p, 16) for p in part[1:]]
            if not pcs:
                continue
            names = [name(p) for p in pcs]
            total += n
            own[names[0]] += n
            chains[" < ".join(names[:5])] += n
        print(f"== {current}: {total} samples")
        for what, n in own.most_common(18):
            print(f"  {100 * n / max(total, 1):5.1f}%  {what}")
        print("  with callers:")
        for what, n in chains.most_common(14):
            print(f"  {100 * n / max(total, 1):5.1f}%  {what}")
        current = None
    elif current:
        lines.append(line)
