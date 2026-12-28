#!/usr/bin/env bash
# Runs the real OpenSSH client against the host_server example.
#
#   source ../../../env.sh <name>
#   cargo build --release -p fe-ssh --example host_server
#   ./openssh_test.sh [path to the built host_server]
#
# Everything, including all keys and known_hosts, lives in a fresh temporary
# directory. The user's own SSH files and agent are never used.

set -u

server_bin=${1:-${CARGO_TARGET_DIR:?set it or pass the binary}/release/examples/host_server}
[ -x "$server_bin" ] || { echo "no server binary at $server_bin" >&2; exit 2; }

base=${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}}/tmp
mkdir -p "$base"
work=$(mktemp -d "$base/ssh-test.XXXXXX")
pids=()
failures=0

cleanup() {
    for pid in "${pids[@]:-}"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null
    done
    wait 2>/dev/null
    if [ "$failures" -eq 0 ]; then
        rm -rf "$work"
    else
        echo "logs are kept in $work"
    fi
}
trap cleanup EXIT

pass() { printf 'PASS  %s\n' "$1"; }
fail() { printf 'FAIL  %s\n' "$1"; failures=$((failures + 1)); }
check() { # description, command...
    local what=$1
    shift
    if "$@"; then pass "$what"; else fail "$what"; fi
}

unset SSH_AUTH_SOCK
for type in ed25519 ecdsa rsa; do
    ssh-keygen -q -t "$type" -N '' -C "test-$type" -f "$work/id_$type"
done
ssh-keygen -q -t ed25519 -N '' -C stranger -f "$work/id_stranger"
ssh-keygen -q -t ed25519 -N '' -C forced -f "$work/id_forced"
{
    cat "$work/id_ed25519.pub" "$work/id_ecdsa.pub" "$work/id_rsa.pub"
    printf 'restrict,command="echo forced $SSH_ORIGINAL_COMMAND" %s\n' "$(cat "$work/id_forced.pub")"
} >"$work/authorized_keys"

password='correct horse battery'
printf '#!/bin/sh\nprintf "%%s\\n" "$TEST_PASSWORD"\n' >"$work/askpass"
chmod 700 "$work/askpass"

start_server() { # log name, extra arguments...
    local log=$work/$1
    shift
    rm -f "$work/port"
    # A script starts background jobs with interrupts ignored, which programs
    # under the server would inherit. Ctrl-C has to work in them.
    FE_SSH_PASSWORD=$password env --default-signal=INT,QUIT "$server_bin" --user tester \
        --authorized-keys "$work/authorized_keys" --port-file "$work/port" \
        --lifetime 900 "$@" >"$log.out" 2>"$log.err" &
    server_pid=$!
    pids+=("$server_pid")
    for _ in $(seq 100); do
        [ -s "$work/port" ] && break
        sleep 0.05
    done
    port=$(cat "$work/port")
    printf '[127.0.0.1]:%s %s\n' "$port" "$(sed -n 's/^host key: //p' "$log.out")" >"$work/known_hosts"
    opts=(-F /dev/null -p "$port" -o "UserKnownHostsFile=$work/known_hosts"
        -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes
        -o IdentitiesOnly=yes -o IdentityAgent=none -o ConnectTimeout=10)
    # For background use, so that $! is a process that passes signals on to ssh.
    client=(timeout 120 ssh "${opts[@]}" -i "$work/id_ed25519" -o BatchMode=yes)
}

run() { # ssh with the ed25519 key
    "${client[@]}" "$@"
}

start_server main

# Host key file interchange with ssh-keygen.
ssh-keygen -lf "$work/known_hosts" >/dev/null 2>&1
check "ssh-keygen reads the host key line" test $? -eq 0

# Password.
out=$(TEST_PASSWORD=$password SSH_ASKPASS=$work/askpass SSH_ASKPASS_REQUIRE=force \
    timeout 30 ssh "${opts[@]}" -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password tester@127.0.0.1 echo hello 2>"$work/pw.err" </dev/null)
check "password login" test "$out" = hello
TEST_PASSWORD=wrong SSH_ASKPASS=$work/askpass SSH_ASKPASS_REQUIRE=force \
    timeout 30 ssh "${opts[@]}" -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password tester@127.0.0.1 true >/dev/null 2>"$work/pw2.err" </dev/null
check "wrong password is refused" grep -q 'Permission denied' "$work/pw2.err"
TEST_PASSWORD=$password SSH_ASKPASS=$work/askpass SSH_ASKPASS_REQUIRE=force \
    timeout 30 ssh "${opts[@]}" -o PubkeyAuthentication=no \
    -o PreferredAuthentications=password nobody@127.0.0.1 true >/dev/null 2>"$work/pw3.err" </dev/null
check "unknown user is refused" grep -q 'Permission denied (publickey,password)' "$work/pw3.err"

# Public keys.
for algorithm in ssh-ed25519:ed25519 ecdsa-sha2-nistp256:ecdsa rsa-sha2-256:rsa rsa-sha2-512:rsa; do
    name=${algorithm%:*}
    out=$(timeout 30 ssh "${opts[@]}" -i "$work/id_${algorithm#*:}" -o BatchMode=yes \
        -o "PubkeyAcceptedAlgorithms=$name" tester@127.0.0.1 echo ok 2>"$work/pk.err" </dev/null)
    check "public key login with $name" test "$out" = ok
done
timeout 30 ssh "${opts[@]}" -i "$work/id_stranger" -o BatchMode=yes tester@127.0.0.1 true \
    >/dev/null 2>"$work/stranger.err" </dev/null
check "unknown key is refused" grep -q 'Permission denied' "$work/stranger.err"
out=$(timeout 30 ssh "${opts[@]}" -i "$work/id_forced" -o BatchMode=yes tester@127.0.0.1 \
    rm -rf nothing 2>/dev/null </dev/null)
check "forced command replaces the request" test "$out" = "forced rm -rf nothing"
timeout 30 ssh "${opts[@]}" -i "$work/id_forced" -o BatchMode=yes -o ExitOnForwardFailure=yes \
    -R 0:127.0.0.1:1 tester@127.0.0.1 true >/dev/null 2>"$work/restrict.err" </dev/null
check "restrict forbids forwarding" grep -qi 'forwarding failed' "$work/restrict.err"

# Nothing to complain about with default settings.
run -vvv tester@127.0.0.1 true </dev/null >/dev/null 2>"$work/default.log"
check "default negotiation is post-quantum" grep -q 'kex: algorithm: mlkem768x25519-sha256' "$work/default.log"
check "strict key exchange is used" grep -q 'will use strict KEX ordering' "$work/default.log"
if grep -qi '^warning\|post-quantum\|store now' "$work/default.log"; then
    fail "no warnings from the client"
else
    pass "no warnings from the client"
fi

# Every cipher and every key exchange.
head -c 3000000 /dev/urandom >"$work/blob"
sum=$(sha256sum <"$work/blob")
for cipher in chacha20-poly1305@openssh.com aes256-gcm@openssh.com aes128-gcm@openssh.com aes256-ctr; do
    got=$(run -v -o "Ciphers=$cipher" -o MACs=hmac-sha2-256-etm@openssh.com \
        tester@127.0.0.1 cat <"$work/blob" 2>"$work/cipher.log" | sha256sum)
    if [ "$got" = "$sum" ] && grep -q "server->client cipher: $cipher" "$work/cipher.log" &&
        grep -q "client->server cipher: $cipher" "$work/cipher.log"; then
        pass "cipher $cipher"
    else
        fail "cipher $cipher"
    fi
done
for kex in mlkem768x25519-sha256 curve25519-sha256 curve25519-sha256@libssh.org; do
    got=$(run -v -o "KexAlgorithms=$kex" tester@127.0.0.1 echo "$kex" 2>"$work/kex.log" </dev/null)
    if [ "$got" = "$kex" ] && grep -q "kex: algorithm: $kex" "$work/kex.log"; then
        pass "key exchange $kex"
    else
        fail "key exchange $kex"
    fi
done

# Exit codes, signals and standard error.
for code in 0 1 7 130; do
    run tester@127.0.0.1 "exit $code" </dev/null
    check "exit status $code" test $? -eq "$code"
done
run -v tester@127.0.0.1 'kill -KILL $$' </dev/null 2>"$work/signal.log"
check "exit by signal is reported" grep -q 'rtype exit-signal' "$work/signal.log"
run tester@127.0.0.1 'echo out; echo err >&2' </dev/null >"$work/o" 2>"$work/e"
check "standard output and error are separate" test "$(cat "$work/o")/$(cat "$work/e")" = out/err
out=$(printf 'echo from-shell\nexit 4\n' | run -T tester@127.0.0.1)
status=$?
check "shell on standard input" test "$out/$status" = from-shell/4
# The example has no terminals. OpenSSH gives up on the whole session then.
run -tt tester@127.0.0.1 true >/dev/null 2>"$work/tty.log" </dev/null
check "a refused terminal is reported" grep -q 'PTY allocation request failed' "$work/tty.log"

# 100 MB in both directions.
head -c 104857600 /dev/urandom >"$work/big"
big=$(sha256sum <"$work/big")
start=$(date +%s.%N)
got=$(run tester@127.0.0.1 'sha256sum' <"$work/big")
middle=$(date +%s.%N)
check "100 MB to the server" test "$got" = "$big"
got=$(run tester@127.0.0.1 "cat '$work/big'" </dev/null | sha256sum)
end=$(date +%s.%N)
check "100 MB from the server" test "$got" = "$big"
printf '      upload %.1f s, download %.1f s\n' "$(echo "$middle - $start" | bc)" "$(echo "$end - $middle" | bc)"
got=$(run tester@127.0.0.1 cat <"$work/big" | sha256sum)
check "100 MB through cat and back" test "$got" = "$big"
for cipher in aes256-gcm@openssh.com aes128-gcm@openssh.com aes256-ctr; do
    start=$(date +%s.%N)
    got=$(run -o "Ciphers=$cipher" tester@127.0.0.1 cat <"$work/big" | sha256sum)
    end=$(date +%s.%N)
    check "100 MB echo with $cipher" test "$got" = "$big"
    printf '      %.1f s\n' "$(echo "$end - $start" | bc)"
done

# Rekeying started by the client.
got=$(run -v -o RekeyLimit=1M tester@127.0.0.1 cat <"$work/blob" 2>"$work/rekey.log" | sha256sum)
count=$(grep -c 'SSH2_MSG_NEWKEYS received' "$work/rekey.log")
if [ "$got" = "$sum" ] && [ "$count" -ge 4 ]; then
    pass "client rekeys every megabyte ($count exchanges)"
else
    fail "client rekeys every megabyte ($count exchanges)"
fi
head -c 20000000 "$work/big" >"$work/medium"
medium=$(sha256sum <"$work/medium")
for kex in mlkem768x25519-sha256 curve25519-sha256; do
    for cipher in chacha20-poly1305@openssh.com aes128-gcm@openssh.com aes256-ctr; do
        got=$(run -o RekeyLimit=1M -o "KexAlgorithms=$kex" -o "Ciphers=$cipher" \
            tester@127.0.0.1 cat <"$work/medium" 2>/dev/null | sha256sum)
        check "rekeying with $kex and $cipher" test "$got" = "$medium"
    done
done

# Several channels on one connection.
control=$work/control
"${client[@]}" -o ControlMaster=yes -o "ControlPath=$control" -o ControlPersist=no -N tester@127.0.0.1 </dev/null &
master=$!
pids+=("$master")
for _ in $(seq 100); do
    [ -S "$control" ] && break
    sleep 0.05
done
run -o "ControlPath=$control" tester@127.0.0.1 'sleep 1; cat' <"$work/blob" >"$work/first" &
first=$!
run -o "ControlPath=$control" tester@127.0.0.1 cat <"$work/medium" >"$work/second" &
second=$!
wait $first $second
check "two channels at once, first" test "$(sha256sum <"$work/first")" = "$sum"
check "two channels at once, second" test "$(sha256sum <"$work/second")" = "$medium"
for i in $(seq 8); do
    run -o "ControlPath=$control" tester@127.0.0.1 "sleep 0.2; echo $i" >"$work/multi.$i" </dev/null &
done
for _ in $(seq 100); do
    [ "$(cat "$work"/multi.* 2>/dev/null | wc -l)" -ge 8 ] && break
    sleep 0.1
done
check "eight channels at once" test "$(cat "$work"/multi.* | sort | tr -d '\n')" = 12345678
kill "$master" 2>/dev/null
wait "$master" 2>/dev/null

# Forwarding in both directions, against an echo server.
cat >"$work/echo.py" <<'PY'
import socket, sys, threading

def serve(c):
    while True:
        data = c.recv(65536)
        if not data:
            break
        c.sendall(data)
    c.shutdown(socket.SHUT_WR)
    c.close()

s = socket.create_server(("127.0.0.1", 0))
print(s.getsockname()[1], flush=True)
while True:
    threading.Thread(target=serve, args=(s.accept()[0],), daemon=True).start()
PY
cat >"$work/push.py" <<'PY'
import socket, sys, threading, hashlib

data = open(sys.argv[2], "rb").read()
c = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=60)

def send():
    c.sendall(data)
    c.shutdown(socket.SHUT_WR)

threading.Thread(target=send, daemon=True).start()
h = hashlib.sha256()
while True:
    part = c.recv(65536)
    if not part:
        break
    h.update(part)
print(h.hexdigest() + "  -")
PY
python3 -I "$work/echo.py" >"$work/echo.port" &
pids+=("$!")
sleep 0.5
echo_port=$(cat "$work/echo.port")
free_port() { python3 -I -c 'import socket; s=socket.create_server(("127.0.0.1",0)); print(s.getsockname()[1])'; }

local_port=$(free_port)
"${client[@]}" -o ExitOnForwardFailure=yes -N -L "127.0.0.1:$local_port:127.0.0.1:$echo_port" \
    tester@127.0.0.1 </dev/null 2>"$work/l.err" &
tunnel=$!
pids+=("$tunnel")
sleep 1
got=$(timeout 90 python3 -I "$work/push.py" "$local_port" "$work/medium")
check "ssh -L carries 20 MB each way" test "$got" = "$medium"
got=$(timeout 90 python3 -I "$work/push.py" "$local_port" "$work/blob")
check "ssh -L takes a second connection" test "$got" = "$sum"
kill "$tunnel" 2>/dev/null
wait "$tunnel" 2>/dev/null

"${client[@]}" -v -o ExitOnForwardFailure=yes -N -R "0:127.0.0.1:$echo_port" tester@127.0.0.1 \
    </dev/null 2>"$work/r.err" &
tunnel=$!
pids+=("$tunnel")
for _ in $(seq 100); do
    grep -q '^Allocated port' "$work/r.err" && break
    sleep 0.05
done
remote_port=$(sed -n 's/^Allocated port \([0-9]*\) .*/\1/p' "$work/r.err")
got=$(timeout 90 python3 -I "$work/push.py" "${remote_port:-1}" "$work/medium")
check "ssh -R carries 20 MB each way" test "$got" = "$medium"
got=$(timeout 90 python3 -I "$work/push.py" "${remote_port:-1}" "$work/blob")
check "ssh -R takes a second connection" test "$got" = "$sum"
kill "$tunnel" 2>/dev/null
wait "$tunnel" 2>/dev/null

run -W "127.0.0.1:1" tester@127.0.0.1 </dev/null >/dev/null 2>"$work/w.err"
check "a failed forward is reported" grep -qi 'open failed\|stdio forwarding failed' "$work/w.err"

# Subsystem, when the system has an SFTP server to stand behind it.
if [ -x /usr/lib/openssh/sftp-server ]; then
    scp_opts=(-F /dev/null -P "$port" -o "UserKnownHostsFile=$work/known_hosts"
        -o GlobalKnownHostsFile=/dev/null -o IdentitiesOnly=yes -o IdentityAgent=none
        -o BatchMode=yes -i "$work/id_ed25519" -q)
    timeout 120 scp "${scp_opts[@]}" "$work/medium" "tester@127.0.0.1:$work/uploaded" </dev/null &&
        timeout 120 scp "${scp_opts[@]}" "tester@127.0.0.1:$work/uploaded" "$work/returned" </dev/null
    check "scp over the sftp subsystem" test "$(sha256sum <"$work/returned")" = "$medium"
fi

kill "$server_pid" 2>/dev/null
wait "$server_pid" 2>/dev/null

# Terminals, environment, banner, keepalives and the host key file.
start_server features --pty yes --banner 'Test banner line' --keepalive 1 \
    --host-key "$work/server_key"
ssh-keygen -y -f "$work/server_key" >"$work/server_key.pub" 2>/dev/null
check "ssh-keygen reads the written host key" test \
    "$(cut -d' ' -f1,2 <"$work/server_key.pub")" = "$(sed -n 's/^host key: //p' "$work/features.out" | cut -d' ' -f1,2)"
got=$(run tester@127.0.0.1 true </dev/null 2>&1)
check "banner is shown" test "${got%$'\r'}" = 'Test banner line'
got=$(run -o LogLevel=ERROR -o SetEnv=LC_FERRITE=on tester@127.0.0.1 'echo "$LC_FERRITE"' </dev/null)
check "environment variable arrives" test "$got" = on
run -v tester@127.0.0.1 'sleep 3.5' </dev/null 2>"$work/alive.log"
check "server keepalives are answered" test \
    "$(grep -c '^keepalive, 0 unanswered' "$work/features.err")" -ge 3
if grep -q '^keepalive, [1-9]' "$work/features.err"; then
    fail "no keepalive is left unanswered"
else
    pass "no keepalive is left unanswered"
fi
got=$(run -o ServerAliveInterval=1 -o ServerAliveCountMax=2 tester@127.0.0.1 'sleep 3.5; echo alive' </dev/null 2>/dev/null)
check "client keepalives are answered" test "$got" = alive

# An interactive session in a real terminal on the client side.
if command -v script >/dev/null; then
    cat >"$work/tty.py" <<'PY'
import fcntl, os, pty, select, signal, struct, sys, termios, time

def size(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

pid, fd = pty.fork()
if pid == 0:
    size(0, 33, 101)
    os.environ["TERM"] = "xterm-256color"
    os.execvp(sys.argv[1], sys.argv[1:])

seen = bytearray()

def expect(text, seconds=15):
    end = time.time() + seconds
    while text not in seen:
        if time.time() > end:
            sys.exit("missing %r in %r" % (text, bytes(seen[-400:])))
        if select.select([fd], [], [], 0.1)[0]:
            try:
                seen.extend(os.read(fd, 4096))
            except OSError:
                sys.exit("closed before %r: %r" % (text, bytes(seen[-400:])))
    del seen[: seen.index(text) + len(text)]

def type_line(text):
    # One key at a time, so that the client hides the timing with pings.
    for key in text + "\r":
        os.write(fd, key.encode())
        time.sleep(0.01)

expect(b"$ ")
type_line("stty size; echo term=$TERM")
expect(b"33 101")
expect(b"term=xterm-256color")
size(fd, 40, 120)
time.sleep(0.5)
type_line("sleep 30; echo not-interrupted")
time.sleep(0.5)
os.write(fd, b"\x03")
type_line("echo back-$((6*7))")
expect(b"back-42")
type_line("exit 9")
_, status = os.waitpid(pid, 0)
print("status", os.waitstatus_to_exitcode(status))
PY
    got=$(timeout 60 python3 -I "$work/tty.py" ssh "${opts[@]}" -i "$work/id_ed25519" \
        -o BatchMode=yes tester@127.0.0.1 2>&1)
    check "interactive shell with a terminal and Ctrl-C" test "$got" = "status 9"
    [ "$got" = "status 9" ] || echo "      $got"
    check "terminal request is parsed" grep -q '^terminal "xterm-256color" 101x33 with [1-9]' "$work/features.err"
    check "window change arrives" grep -q '^window change 120x40' "$work/features.err"
fi

# from= in authorized_keys.
ssh-keygen -q -t ed25519 -N '' -C from -f "$work/id_from"
printf 'from="192.0.2.0/24" %s\n' "$(cat "$work/id_from.pub")" >>"$work/authorized_keys"
timeout 30 ssh "${opts[@]}" -i "$work/id_from" -o BatchMode=yes tester@127.0.0.1 true \
    >/dev/null 2>"$work/from.err" </dev/null
check "from= refuses another address" grep -q 'Permission denied' "$work/from.err"
printf 'from="127.0.0.0/8" %s\n' "$(cat "$work/id_from.pub")" >>"$work/authorized_keys"
got=$(timeout 30 ssh "${opts[@]}" -i "$work/id_from" -o BatchMode=yes -o LogLevel=ERROR \
    tester@127.0.0.1 echo from-ok 2>/dev/null </dev/null)
check "from= allows a matching address" test "$got" = from-ok

# Adding and cancelling forwards on a running connection.
control=$work/control2
"${client[@]}" -o ControlMaster=yes -o "ControlPath=$control" -o ControlPersist=no -N tester@127.0.0.1 </dev/null 2>/dev/null &
master=$!
pids+=("$master")
for _ in $(seq 100); do
    [ -S "$control" ] && break
    sleep 0.05
done
remote_port=$(run -o "ControlPath=$control" -O forward -R "0:127.0.0.1:$echo_port" tester@127.0.0.1)
got=$(timeout 60 python3 -I "$work/push.py" "${remote_port:-1}" "$work/blob" 2>/dev/null)
check "forward added to a running connection" test "$got" = "$sum"
run -o "ControlPath=$control" -O cancel -R "0:127.0.0.1:$echo_port" tester@127.0.0.1 >/dev/null 2>&1
sleep 0.5
if timeout 10 python3 -I "$work/push.py" "${remote_port:-1}" "$work/blob" >/dev/null 2>&1; then
    fail "cancelled forward stops listening"
else
    pass "cancelled forward stops listening"
fi
check "cancel reaches the server" grep -q "^forward on port ${remote_port:-none} cancelled" "$work/features.err"
kill "$master" 2>/dev/null
wait "$master" 2>/dev/null
kill "$server_pid" 2>/dev/null
wait "$server_pid" 2>/dev/null

# A host key made by ssh-keygen.
ssh-keygen -q -t ed25519 -N '' -C made-elsewhere -f "$work/made_key"
start_server imported --host-key "$work/made_key"
check "host key of ssh-keygen is loaded" test \
    "$(sed -n 's/^host key: //p' "$work/imported.out" | cut -d' ' -f1,2)" = "$(cut -d' ' -f1,2 <"$work/made_key.pub")"
got=$(run -o LogLevel=ERROR tester@127.0.0.1 echo imported </dev/null)
check "login with that host key" test "$got" = imported
kill "$server_pid" 2>/dev/null
wait "$server_pid" 2>/dev/null

# Other clients, when the machine has them.
if command -v plink >/dev/null && command -v puttygen >/dev/null; then
    start_server putty
    fingerprint=$(ssh-keygen -lf "$work/known_hosts" | awk '{print $2}')
    for type in ed25519 ecdsa rsa; do
        puttygen "$work/id_$type" -O private -o "$work/$type.ppk" 2>/dev/null
        got=$(HOME=$work timeout 30 plink -batch -noagent -P "$port" -hostkey "$fingerprint" \
            -i "$work/$type.ppk" tester@127.0.0.1 "echo putty" 2>/dev/null </dev/null)
        check "PuTTY login with $type" test "$got" = putty
    done
    got=$(HOME=$work timeout 90 plink -batch -noagent -P "$port" -hostkey "$fingerprint" \
        -i "$work/ed25519.ppk" tester@127.0.0.1 cat <"$work/medium" 2>/dev/null | sha256sum)
    check "PuTTY moves 20 MB each way" test "$got" = "$medium"
    kill "$server_pid" 2>/dev/null
    wait "$server_pid" 2>/dev/null
fi

# Rekeying started by the server.
start_server rekeying --rekey-bytes 1048576
got=$(run -v tester@127.0.0.1 cat <"$work/medium" 2>"$work/server-rekey.log" | sha256sum)
count=$(grep -c 'SSH2_MSG_NEWKEYS received' "$work/server-rekey.log")
if [ "$got" = "$medium" ] && [ "$count" -ge 10 ]; then
    pass "server rekeys every megabyte ($count exchanges)"
else
    fail "server rekeys every megabyte ($count exchanges)"
fi
for cipher in aes256-gcm@openssh.com aes256-ctr; do
    got=$(run -o "Ciphers=$cipher" -o RekeyLimit=1M tester@127.0.0.1 cat <"$work/medium" 2>/dev/null | sha256sum)
    check "both sides rekey at once with $cipher" test "$got" = "$medium"
done
kill "$server_pid" 2>/dev/null
wait "$server_pid" 2>/dev/null

echo
if [ "$failures" -eq 0 ]; then
    echo "all checks passed"
else
    echo "$failures checks failed"
fi
exit "$((failures > 0))"
