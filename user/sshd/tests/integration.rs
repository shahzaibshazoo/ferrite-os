//! End-to-end host integration tests driving `sshd` and `sftp-server` with the
//! real OpenSSH client (`ssh`, `sftp`, `scp`, `ssh-keygen`).
//!
//! Every test runs against a private temporary root directory, binds only to
//! `127.0.0.1` on an ephemeral port, uses `-F /dev/null` with temporary keys
//! and known_hosts files, and stops all spawned processes on drop.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use fe_ssh::{AuthorizedKeys, HostKey};
use fe_users::{Database, NewUser};

const SSHD_BIN: &str = env!("CARGO_BIN_EXE_sshd");
const SFTP_BIN: &str = env!("CARGO_BIN_EXE_sftp-server");

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TestHarness {
    dir: PathBuf,
    root: PathBuf,
    client_dir: PathBuf,
    host_key_path: PathBuf,
    known_hosts_path: PathBuf,
    user_key_path: PathBuf,
    user_pub_line: String,
    port: u16,
    daemon: Option<Child>,
}

impl TestHarness {
    fn start(tag: &str, extra_config: &str) -> Self {
        Self::start_with_env(tag, extra_config, &[])
    }

    fn start_with_env(tag: &str, extra_config: &str, extra_env: &[(&str, &str)]) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!(
            "/tmp/ferrite-sshd-it-{}-{}-{}",
            std::process::id(),
            tag,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let client_dir = dir.join("client");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&client_dir).unwrap();

        let db = Database::at(root.to_str().unwrap());
        db.init().unwrap();

        let mut alice = NewUser::new("alice");
        alice.password = Some(b"alice-secret-pass-42");
        alice.shell = "/bin/sh";
        alice.create_home = true;
        db.add_user(&alice).unwrap();

        let mut bob = NewUser::new("bob");
        bob.password = Some(b"bob-secret-pass-99");
        bob.shell = "/bin/sh";
        bob.create_home = true;
        db.add_user(&bob).unwrap();

        // Generate a temporary Ed25519 client keypair via ssh-keygen.
        let user_key_path = client_dir.join("id_ed25519");
        let keygen = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "alice@ferrite-test",
                "-f",
                user_key_path.to_str().unwrap(),
            ])
            .output()
            .expect("ssh-keygen must be installed");
        assert!(
            keygen.status.success(),
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&keygen.stderr)
        );
        let user_pub_line = fs::read_to_string(client_dir.join("id_ed25519.pub"))
            .unwrap()
            .trim()
            .to_string();

        // Install alice authorized_keys with strict permissions.
        let alice_home = root.join("home/alice");
        let alice_ssh = alice_home.join(".ssh");
        fs::create_dir_all(&alice_ssh).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(root.join("home"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&alice_home, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&alice_ssh, fs::Permissions::from_mode(0o700)).unwrap();
        let auth_keys = alice_ssh.join("authorized_keys");
        fs::write(&auth_keys, format!("{user_pub_line}\n")).unwrap();
        fs::set_permissions(&auth_keys, fs::Permissions::from_mode(0o600)).unwrap();

        // Also install root authorized_keys to verify root login is still refused.
        let root_ssh = root.join("root/.ssh");
        fs::create_dir_all(&root_ssh).unwrap();
        fs::set_permissions(root.join("root"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&root_ssh, fs::Permissions::from_mode(0o700)).unwrap();
        let root_auth = root_ssh.join("authorized_keys");
        fs::write(&root_auth, format!("{user_pub_line}\n")).unwrap();
        fs::set_permissions(&root_auth, fs::Permissions::from_mode(0o600)).unwrap();

        let conf_path = dir.join("sshd.conf");
        let host_key_path = root.join("etc/ssh/host_ed25519");
        let port_file = dir.join("sshd.port");

        let config_text = format!(
            "listen_address = 127.0.0.1\n\
                          host_key = /etc/ssh/host_ed25519\n\
             password_auth = yes\n\
             publickey_auth = yes\n\
             allow_forwarding = yes\n\
             sftp_server = {SFTP_BIN}\n\
             {extra_config}\n"
        );
        fs::write(&conf_path, config_text).unwrap();

        let mut cmd = Command::new(SSHD_BIN);
        cmd.args([
            "--config",
            conf_path.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            "0",
            "--port-file",
            port_file.to_str().unwrap(),
            "--no-switch-user",
            "--no-auth-delay",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut daemon = cmd.spawn().expect("failed to spawn sshd");

        // Wait for port file to appear and contain a bound port.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut port = 0u16;
        while Instant::now() < deadline {
            if let Ok(text) = fs::read_to_string(&port_file)
                && let Ok(p) = text.trim().parse::<u16>()
                && p > 0
            {
                port = p;
                break;
            }
            if let Some(status) = daemon.try_wait().unwrap() {
                let mut err = String::new();
                if let Some(mut se) = daemon.stderr.take() {
                    let _ = se.read_to_string(&mut err);
                }
                panic!("sshd exited early ({status}): {err}");
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(port > 0, "sshd did not write listening port within 10s");

        // Build temporary known_hosts from the newly generated Ed25519 host key.
        let host_key_text = fs::read_to_string(&host_key_path).expect("host key should be created");
        let host_key = HostKey::from_openssh(&host_key_text).expect("valid OpenSSH host key");
        let pub_wire = host_key.public().to_line("ferrite-test");
        let known_hosts_path = client_dir.join("known_hosts");
        fs::write(
            &known_hosts_path,
            format!("[127.0.0.1]:{port} {pub_wire}\n"),
        )
        .unwrap();

        Self {
            dir,
            root,
            client_dir,
            host_key_path,
            known_hosts_path,
            user_key_path,
            user_pub_line,
            port,
            daemon: Some(daemon),
        }
    }

    fn alice_home(&self) -> PathBuf {
        self.root.join("home/alice")
    }

    fn alice_auth_keys(&self) -> PathBuf {
        self.root.join("home/alice/.ssh/authorized_keys")
    }

    fn auth_log(&self) -> String {
        fs::read_to_string(self.root.join("var/log/auth.log")).unwrap_or_default()
    }

    fn ssh_base_args(&self) -> Vec<String> {
        vec![
            "-F".into(),
            "/dev/null".into(),
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
            "-o".into(),
            format!("UserKnownHostsFile={}", self.known_hosts_path.display()),
            "-o".into(),
            "GlobalKnownHostsFile=/dev/null".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
            "-o".into(),
            "IdentitiesOnly=yes".into(),
        ]
    }

    fn ssh_pubkey(&self, user: &str, remote_cmd: &str) -> Output {
        let mut cmd = Command::new("ssh");
        cmd.args(self.ssh_base_args())
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "PasswordAuthentication=no",
                "-i",
                self.user_key_path.to_str().unwrap(),
                "-p",
                &self.port.to_string(),
                &format!("{user}@127.0.0.1"),
                remote_cmd,
            ])
            .stdin(Stdio::null());
        cmd.output().expect("failed to execute ssh")
    }

    fn ssh_password(&self, user: &str, password: &str, remote_cmd: &str) -> Output {
        let askpass = self.client_dir.join(format!(
            "askpass_{}.sh",
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let escaped = password.replace('\'', "'\\''");
        fs::write(&askpass, format!("#!/bin/sh\nprintf '%s\\n' '{escaped}'\n")).unwrap();
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700)).unwrap();

        let mut cmd = Command::new("ssh");
        cmd.args(self.ssh_base_args())
            .args([
                "-o",
                "PubkeyAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
                "-o",
                "PreferredAuthentications=password",
                "-o",
                "NumberOfPasswordPrompts=1",
                "-p",
                &self.port.to_string(),
                &format!("{user}@127.0.0.1"),
                remote_cmd,
            ])
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", "none")
            .stdin(Stdio::null());
        cmd.output().expect("failed to execute ssh")
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let pid = child.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                thread::sleep(Duration::from_millis(25));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn sha256_file(path: &Path) -> String {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .expect("sha256sum must be installed");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

fn find_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn spawn_echo_server() -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        if let Ok((mut conn, _)) = listener.accept() {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
            let mut buf = [0u8; 8192];
            loop {
                match conn.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if conn.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });
    (port, handle)
}

#[test]
fn sshd_test_mode_validates_and_rejects_configs() {
    let dir = PathBuf::from(format!("/tmp/ferrite-sshd-cfgtest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let valid = dir.join("valid.conf");
    fs::write(
        &valid,
        "port = 2222\nlisten_address = 127.0.0.1\npassword_auth = no\npublickey_auth = yes\nallowed_users = alice bob\n",
    )
    .unwrap();
    let ok = Command::new(SSHD_BIN)
        .args(["--test", "--config", valid.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "valid config failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let bad_root = dir.join("bad_root.conf");
    fs::write(&bad_root, "permit_root_login = yes\n").unwrap();
    let res = Command::new(SSHD_BIN)
        .args(["--test", "--config", bad_root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!res.status.success(), "permit_root_login = yes must fail");

    let bad_allowed = dir.join("bad_allowed.conf");
    fs::write(&bad_allowed, "allowed_users = alice root\n").unwrap();
    let res = Command::new(SSHD_BIN)
        .args(["--test", "--config", bad_allowed.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!res.status.success(), "allowed_users root must fail");

    let bad_key = dir.join("bad_opt.conf");
    fs::write(&bad_key, "nonexistent_option = 1\n").unwrap();
    let res = Command::new(SSHD_BIN)
        .args(["--test", "--config", bad_key.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!res.status.success(), "unknown option must fail");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn host_key_creation_mode_600_and_auth_log_fingerprint() {
    let harness = TestHarness::start("hostkey", "");
    let meta = fs::metadata(&harness.host_key_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    let key_text = fs::read_to_string(&harness.host_key_path).unwrap();
    let key = HostKey::from_openssh(&key_text).unwrap();
    let fp = key.public().fingerprint();
    assert!(fp.starts_with("SHA256:"));

    let log = harness.auth_log();
    assert!(
        log.contains(&fp),
        "auth.log missing host key fingerprint: {log}"
    );
    assert!(
        log.contains(&format!("127.0.0.1:{}", harness.port)),
        "auth.log missing listening address: {log}"
    );
}

#[test]
fn publickey_auth_exec_exit_codes_env_and_stdin_eof() {
    let harness = TestHarness::start("pubkey", "");

    // Stdout, stderr, non-zero exit code, and SSH environment variables.
    let out = harness.ssh_pubkey(
        "alice",
        "printf 'OUT:%s:%s\\n' \"$USER\" \"$SSH_CONNECTION\"; printf 'ERR-LINE\\n' >&2; exit 42",
    );
    assert_eq!(out.status.code(), Some(42));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.starts_with("OUT:alice:127.0.0.1 "),
        "unexpected stdout: {stdout:?} stderr: {stderr:?}"
    );
    assert!(
        stdout.contains(&format!(" 127.0.0.1 {}\n", harness.port)),
        "SSH_CONNECTION missing local endpoint: {stdout:?}"
    );
    assert!(stderr.contains("ERR-LINE"), "missing stderr: {stderr:?}");

    // Bidirectional pipe with client EOF propagation.
    let payload: Vec<u8> = (0..131_072u32)
        .map(|i| ((i * 31 + 7) & 0xff) as u8)
        .collect();
    let mut child = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "alice@127.0.0.1",
            "cat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let payload_clone = payload.clone();
    let writer = thread::spawn(move || {
        stdin.write_all(&payload_clone).unwrap();
        drop(stdin);
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(
        output.status.success(),
        "cat failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, payload);

    // Check auth.log recorded fingerprint and user.
    let parsed_keys = AuthorizedKeys::parse(&harness.user_pub_line);
    let fp = parsed_keys.entries()[0].key.fingerprint();
    let log = harness.auth_log();
    assert!(log.contains("Accepted publickey for alice"));
    assert!(log.contains(&fp));
}

#[test]
fn password_auth_wrong_password_root_refusal_and_allowed_users() {
    let harness = TestHarness::start("passwd", "allowed_users = alice");

    // Valid password for allowed user alice.
    let ok = harness.ssh_password("alice", "alice-secret-pass-42", "echo PASS-OK");
    assert!(
        ok.status.success(),
        "valid password login failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), "PASS-OK");

    // Wrong password for alice must fail.
    let bad = harness.ssh_password("alice", "wrong-password", "echo NOPE");
    assert!(!bad.status.success(), "wrong password must be rejected");

    // Root login must be unconditionally refused with both password and pubkey.
    let root_pw = harness.ssh_password("root", "anything", "echo ROOT");
    assert!(!root_pw.status.success(), "root password login must fail");
    let root_pk = harness.ssh_pubkey("root", "echo ROOT");
    assert!(!root_pk.status.success(), "root publickey login must fail");

    // Non-allowed user bob must be refused even with valid password.
    let bob_pw = harness.ssh_password("bob", "bob-secret-pass-99", "echo BOB");
    assert!(!bob_pw.status.success(), "disallowed user bob must fail");

    let log = harness.auth_log();
    assert!(log.contains("Accepted password for alice"));
    assert!(log.contains("Failed password for alice"));
    assert!(log.contains("Refused root"));
}

#[test]
fn authorized_keys_strict_permissions_forced_command_and_from_filter() {
    let harness = TestHarness::start("authkeys", "password_auth = no");

    // Group-writable authorized_keys must be rejected.
    fs::set_permissions(harness.alice_auth_keys(), fs::Permissions::from_mode(0o660)).unwrap();
    let bad_mode = harness.ssh_pubkey("alice", "echo SHOULD-FAIL");
    assert!(
        !bad_mode.status.success(),
        "mode 0660 authorized_keys must fail"
    );

    // Restore 0600 -> login succeeds.
    fs::set_permissions(harness.alice_auth_keys(), fs::Permissions::from_mode(0o600)).unwrap();
    let ok = harness.ssh_pubkey("alice", "echo MODE-OK");
    assert!(ok.status.success());
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), "MODE-OK");

    // from= rejecting 127.0.0.1 must refuse login.
    fs::write(
        harness.alice_auth_keys(),
        format!("from=\"10.0.0.0/8\" {}\n", harness.user_pub_line),
    )
    .unwrap();
    let bad_from = harness.ssh_pubkey("alice", "echo SHOULD-FAIL");
    assert!(!bad_from.status.success(), "non-matching from= must fail");

    // from= matching 127.0.0.0/8 plus forced command must run forced command and set SSH_ORIGINAL_COMMAND.
    fs::write(
        harness.alice_auth_keys(),
        format!(
            "from=\"127.0.0.0/8\",command=\"echo FORCED:$SSH_ORIGINAL_COMMAND\" {}\n",
            harness.user_pub_line
        ),
    )
    .unwrap();
    let forced = harness.ssh_pubkey("alice", "requested-arg");
    assert!(
        forced.status.success(),
        "forced command failed: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&forced.stdout).trim(),
        "FORCED:requested-arg"
    );
}

#[test]
fn interactive_pty_shell_window_resize_and_ctrl_c() {
    let harness = TestHarness::start("pty", "");

    let py_script = r#"
import fcntl, os, pty, select, signal, struct, subprocess, sys, termios, time

port, key, known_hosts = sys.argv[1], sys.argv[2], sys.argv[3]
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))

env = dict(os.environ)
env["TERM"] = "xterm-256color"

proc = subprocess.Popen(
    [
        "ssh", "-F", "/dev/null", "-tt",
        "-o", "StrictHostKeyChecking=yes",
        "-o", f"UserKnownHostsFile={known_hosts}",
        "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", "BatchMode=yes",
        "-o", "PasswordAuthentication=no",
        "-o", "IdentitiesOnly=yes",
        "-i", key,
        "-p", port,
        "alice@127.0.0.1",
    ],
    stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True,
)
os.close(slave)

buf = bytearray()
def read_until(marker, timeout=8.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if marker in buf:
            return True
        r, _, _ = select.select([master], [], [], 0.1)
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf.extend(chunk)
    return marker in buf

os.write(master, b"printf 'INIT:%s:%s:%s\\n' \"$TERM\" \"$SSH_TTY\" \"$(stty size)\"\n")
assert read_until(b"INIT:xterm-256color:"), f"missing INIT in {buf!r}"
assert b"30 100" in buf, f"initial stty size 30 100 not found in {buf!r}"

# Resize the PTY and notify ssh via SIGWINCH.
fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 44, 132, 0, 0))
proc.send_signal(signal.SIGWINCH)
time.sleep(0.25)
os.write(master, b"printf 'RESIZED:%s\\n' \"$(stty size)\"\n")
assert read_until(b"RESIZED:44 132"), f"resized stty size 44 132 not found in {buf!r}"

# Start a blocking sleep and interrupt it with Ctrl-C, then exit with code 7.
os.write(master, b"sleep 30; echo AFTER-INT\n")
time.sleep(0.3)
os.write(master, b"\x03")
assert read_until(b"AFTER-INT"), f"Ctrl-C did not interrupt sleep in {buf!r}"

os.write(master, b"exit 7\n")
rc = proc.wait(timeout=8.0)
os.close(master)
assert rc == 7, f"expected exit code 7, got {rc} (buf={buf!r})"
print("PTY-OK")
"#;

    let out = Command::new("python3")
        .args([
            "-I",
            "-c",
            py_script,
            &harness.port.to_string(),
            harness.user_key_path.to_str().unwrap(),
            harness.known_hosts_path.to_str().unwrap(),
        ])
        .output()
        .expect("python3 must be installed");
    assert!(
        out.status.success(),
        "PTY test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PTY-OK"));
}

#[test]
fn sftp_and_scp_operations_checksums_and_large_transfer() {
    let harness = TestHarness::start("sftp", "");

    // Create a local sample file and run full SFTP batch operations.
    let small_src = harness.client_dir.join("small.bin");
    let small_data: Vec<u8> = (0..65_536u32)
        .map(|i| ((i * 17 + 3) & 0xff) as u8)
        .collect();
    fs::write(&small_src, &small_data).unwrap();
    let small_hash = sha256_file(&small_src);

    let small_dl = harness.client_dir.join("small_dl.bin");
    let batch = harness.client_dir.join("sftp_batch.txt");
    fs::write(
        &batch,
        format!(
            "mkdir sub\n\
             put {} sub/upload.bin\n\
             ls -la sub\n\
             rename sub/upload.bin sub/renamed.bin\n\
             ln -s renamed.bin sub/sym.bin\n\
             ln sub/renamed.bin sub/hard.bin\n\
             chmod 640 sub/renamed.bin\n\
             df .\n\
             get sub/hard.bin {}\n\
             rm sub/sym.bin\n\
             rm sub/hard.bin\n\
             rm sub/renamed.bin\n\
             rmdir sub\n",
            small_src.display(),
            small_dl.display()
        ),
    )
    .unwrap();

    let sftp_out = Command::new("sftp")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-P",
            &harness.port.to_string(),
            "-b",
            batch.to_str().unwrap(),
            "alice@127.0.0.1",
        ])
        .output()
        .expect("sftp must be installed");
    assert!(
        sftp_out.status.success(),
        "sftp batch failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sftp_out.stdout),
        String::from_utf8_lossy(&sftp_out.stderr)
    );
    assert_eq!(sha256_file(&small_dl), small_hash);

    // Test scp upload and download with a 32 MiB binary file and verify exact checksum & throughput.
    let large_src = harness.client_dir.join("large.bin");
    let large_size_mb: usize = 32;
    {
        let mut f = File::create(&large_src).unwrap();
        let mut block = vec![0u8; 1024 * 1024];
        for (i, b) in block.iter_mut().enumerate() {
            *b = ((i * 131 + 19) & 0xff) as u8;
        }
        for round in 0..large_size_mb {
            block[0] = round as u8;
            f.write_all(&block).unwrap();
        }
    }
    let large_hash = sha256_file(&large_src);

    let t0 = Instant::now();
    let scp_up = Command::new("scp")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-P",
            &harness.port.to_string(),
            large_src.to_str().unwrap(),
            "alice@127.0.0.1:large_remote.bin",
        ])
        .output()
        .expect("scp must be installed");
    assert!(
        scp_up.status.success(),
        "scp upload failed: {}",
        String::from_utf8_lossy(&scp_up.stderr)
    );
    let up_elapsed = t0.elapsed();
    let remote_file = harness.alice_home().join("large_remote.bin");
    assert_eq!(sha256_file(&remote_file), large_hash);

    let large_dl = harness.client_dir.join("large_dl.bin");
    let t1 = Instant::now();
    let scp_down = Command::new("scp")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-P",
            &harness.port.to_string(),
            "alice@127.0.0.1:large_remote.bin",
            large_dl.to_str().unwrap(),
        ])
        .output()
        .expect("scp must be installed");
    assert!(
        scp_down.status.success(),
        "scp download failed: {}",
        String::from_utf8_lossy(&scp_down.stderr)
    );
    let down_elapsed = t1.elapsed();
    assert_eq!(sha256_file(&large_dl), large_hash);

    let up_mbps = (large_size_mb as f64) / up_elapsed.as_secs_f64().max(0.001);
    let down_mbps = (large_size_mb as f64) / down_elapsed.as_secs_f64().max(0.001);
    eprintln!(
        "scp {} MiB throughput: upload {:.1} MiB/s ({:.2}s), download {:.1} MiB/s ({:.2}s)",
        large_size_mb,
        up_mbps,
        up_elapsed.as_secs_f64(),
        down_mbps,
        down_elapsed.as_secs_f64()
    );
}

#[test]
fn port_forwarding_local_and_remote() {
    let harness = TestHarness::start("forward", "");

    // Local forwarding (-L).
    let (echo_port_l, echo_l) = spawn_echo_server();
    let local_fwd_port = find_free_port();
    let mut ssh_l = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "-L",
            &format!("127.0.0.1:{local_fwd_port}:127.0.0.1:{echo_port_l}"),
            "alice@127.0.0.1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut conn_l = None;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", local_fwd_port)) {
            conn_l = Some(s);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut s = conn_l.expect("local forward port did not open");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let msg_l = b"ferrite-local-forward-roundtrip-check-0123456789";
    s.write_all(msg_l).unwrap();
    let mut got_l = vec![0u8; msg_l.len()];
    s.read_exact(&mut got_l).unwrap();
    assert_eq!(&got_l, msg_l);
    drop(s);
    let _ = ssh_l.kill();
    let _ = ssh_l.wait();
    let _ = echo_l.join();

    // Remote forwarding (-R).
    let (echo_port_r, echo_r) = spawn_echo_server();
    let remote_fwd_port = find_free_port();
    let mut ssh_r = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "-R",
            &format!("127.0.0.1:{remote_fwd_port}:127.0.0.1:{echo_port_r}"),
            "alice@127.0.0.1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut conn_r = None;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", remote_fwd_port)) {
            conn_r = Some(s);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut sr = conn_r.expect("remote forward port did not open");
    sr.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let msg_r = b"ferrite-remote-forward-roundtrip-check-9876543210";
    sr.write_all(msg_r).unwrap();
    let mut got_r = vec![0u8; msg_r.len()];
    sr.read_exact(&mut got_r).unwrap();
    assert_eq!(&got_r, msg_r);
    drop(sr);
    let _ = ssh_r.kill();
    let _ = ssh_r.wait();
    let _ = echo_r.join();
}

#[test]
fn five_parallel_sessions() {
    let harness = TestHarness::start(
        "parallel",
        "max_startups = 10\nmax_startups_per_addr = 6\nmax_connections = 16",
    );

    // Five parallel sessions running simultaneously.
    let mut handles = Vec::new();
    for i in 0..5 {
        let port = harness.port;
        let key = harness.user_key_path.clone();
        let kh = harness.known_hosts_path.clone();
        handles.push(thread::spawn(move || {
            let out = Command::new("ssh")
                .args([
                    "-F",
                    "/dev/null",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    &format!("UserKnownHostsFile={}", kh.display()),
                    "-o",
                    "GlobalKnownHostsFile=/dev/null",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "PasswordAuthentication=no",
                    "-o",
                    "IdentitiesOnly=yes",
                    "-i",
                    key.to_str().unwrap(),
                    "-p",
                    &port.to_string(),
                    "alice@127.0.0.1",
                    &format!("sleep 0.2; echo SESSION-{i}"),
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "parallel session {i} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                format!("SESSION-{i}")
            );
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[test]
fn startup_limits_and_killed_client_cleanup() {
    let harness = TestHarness::start(
        "limits",
        "max_startups = 4\nmax_startups_per_addr = 2\nmax_connections = 16",
    );

    // 1. Startup per-address limit: hold 2 unauthenticated sockets, 3rd must close immediately.
    let mut hold1 = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    let mut hold2 = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    hold1
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    hold2
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    // Wait until both have received the server SSH banner so we know both sessions spawned.
    let mut b1 = [0u8; 32];
    let mut b2 = [0u8; 32];
    let n1 = hold1.read(&mut b1).unwrap();
    let n2 = hold2.read(&mut b2).unwrap();
    assert!(b1[..n1].starts_with(b"SSH-2.0-"));
    assert!(b2[..n2].starts_with(b"SSH-2.0-"));

    let mut third = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    third
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut b3 = [0u8; 32];
    let r3 = third.read(&mut b3);
    assert!(
        matches!(r3, Ok(0) | Err(_)),
        "3rd unauthenticated socket should be closed immediately, got {r3:?}"
    );
    drop(third);
    drop(hold1);
    drop(hold2);
    thread::sleep(Duration::from_millis(200));

    // After releasing idle sockets, new logins succeed again.
    let recovered = harness.ssh_pubkey("alice", "echo RECOVERED");
    assert!(recovered.status.success());
    assert_eq!(
        String::from_utf8_lossy(&recovered.stdout).trim(),
        "RECOVERED"
    );

    // 3. Killed client leaves no orphan remote process behind.
    let pid_file = harness.alice_home().join("sleep.pid");
    let mut sleeper_ssh = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "alice@127.0.0.1",
            &format!("echo $$ > {}; exec sleep 60", pid_file.display()),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut remote_pid: Option<i32> = None;
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(p) = text.trim().parse::<i32>()
        {
            remote_pid = Some(p);
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let remote_pid = remote_pid.expect("remote sleep did not write its PID");

    // Hard-kill the client with SIGKILL.
    let _ = sleeper_ssh.kill();
    let _ = sleeper_ssh.wait();

    // Wait for sshd --session to detect peer close and terminate the remote process.
    let cleanup_deadline = Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    while Instant::now() < cleanup_deadline {
        let alive = Command::new("kill")
            .args(["-0", &remote_pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !alive {
            gone = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        gone,
        "remote process {remote_pid} survived after SSH client was killed"
    );
}

#[test]
fn login_grace_time_disconnects_idle_unauthenticated_peer() {
    let harness = TestHarness::start("grace", "login_grace_time = 5");

    let mut sock = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(9))).unwrap();
    let mut banner = [0u8; 64];
    let n = sock.read(&mut banner).unwrap();
    assert!(banner[..n].starts_with(b"SSH-2.0-"));

    // Do not authenticate; the server must close the connection after 5s.
    let mut buf = [0u8; 64];
    let closed = loop {
        match sock.read(&mut buf) {
            Ok(0) => break true,
            Ok(_) => continue,
            Err(_) => break false,
        }
    };
    assert!(
        closed,
        "server did not close idle unauthenticated peer within login_grace_time"
    );

    // Wait briefly for auth.log flush.
    thread::sleep(Duration::from_millis(100));
    let log = harness.auth_log();
    assert!(
        log.contains("Login grace time exceeded"),
        "auth.log missing login grace time message: {log}"
    );
}

#[test]
fn max_auth_tries_and_disabled_forwarding_policy() {
    let harness = TestHarness::start("policy", "max_auth_tries = 3\nallow_forwarding = no");

    // Ask OpenSSH to attempt up to 6 wrong passwords; server must terminate at 3.
    let askpass = harness.client_dir.join("bad_askpass.sh");
    fs::write(&askpass, "#!/bin/sh\nprintf 'wrong-pass\\n'\n").unwrap();
    fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700)).unwrap();

    let res = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "KbdInteractiveAuthentication=no",
            "-o",
            "PreferredAuthentications=password",
            "-o",
            "NumberOfPasswordPrompts=6",
            "-p",
            &harness.port.to_string(),
            "alice@127.0.0.1",
            "echo NO",
        ])
        .env("SSH_ASKPASS", &askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("DISPLAY", "none")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!res.status.success());

    let log = harness.auth_log();
    let fail_count = log.matches("Failed password for alice").count();
    assert!(
        (1..=3).contains(&fail_count),
        "expected between 1 and 3 failed password attempts, got {fail_count} in log:\n{log}"
    );

    // Remote forwarding must be refused when allow_forwarding = no.
    let remote_port = find_free_port();
    let fwd_r = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "-R",
            &format!("127.0.0.1:{remote_port}:127.0.0.1:1"),
            "alice@127.0.0.1",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !fwd_r.status.success(),
        "remote forwarding should fail when allow_forwarding = no"
    );

    // Local forwarding must reject direct-tcpip channel open when allow_forwarding = no.
    let (echo_port, _echo) = spawn_echo_server();
    let local_port = find_free_port();
    let mut ssh_l = Command::new("ssh")
        .args(harness.ssh_base_args())
        .args([
            "-N",
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-p",
            &harness.port.to_string(),
            "-L",
            &format!("127.0.0.1:{local_port}:127.0.0.1:{echo_port}"),
            "alice@127.0.0.1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut connected = None;
    while Instant::now() < deadline {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", local_port)) {
            connected = Some(s);
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    if let Some(mut s) = connected {
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = s.write_all(b"probe");
        let mut buf = [0u8; 16];
        let r = s.read(&mut buf);
        assert!(
            matches!(r, Ok(0) | Err(_)),
            "local forward tunnel should be rejected when allow_forwarding = no, got {r:?}"
        );
    }
    let _ = ssh_l.kill();
    let _ = ssh_l.wait();
}

#[test]
fn large_200_mib_transfer_checksum_and_speed() {
    let harness = TestHarness::start("200mb", "");

    let size_mib: usize = 200;
    let src = harness.client_dir.join("payload_200m.bin");
    {
        let mut f = File::create(&src).unwrap();
        let mut block = vec![0u8; 1024 * 1024];
        for (i, b) in block.iter_mut().enumerate() {
            *b = ((i * 73 + 11) & 0xff) as u8;
        }
        for round in 0..size_mib {
            block[0] = round as u8;
            block[4095] = (round.wrapping_mul(37)) as u8;
            f.write_all(&block).unwrap();
        }
    }
    let expected_hash = sha256_file(&src);

    let t0 = Instant::now();
    let up = Command::new("scp")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-P",
            &harness.port.to_string(),
            src.to_str().unwrap(),
            "alice@127.0.0.1:payload_200m.bin",
        ])
        .output()
        .expect("scp must be installed");
    assert!(
        up.status.success(),
        "200 MiB scp upload failed: {}",
        String::from_utf8_lossy(&up.stderr)
    );
    let up_secs = t0.elapsed().as_secs_f64();
    let remote = harness.alice_home().join("payload_200m.bin");
    assert_eq!(sha256_file(&remote), expected_hash);

    let dl = harness.client_dir.join("payload_200m_dl.bin");
    let t1 = Instant::now();
    let down = Command::new("scp")
        .args(harness.ssh_base_args())
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-i",
            harness.user_key_path.to_str().unwrap(),
            "-P",
            &harness.port.to_string(),
            "alice@127.0.0.1:payload_200m.bin",
            dl.to_str().unwrap(),
        ])
        .output()
        .expect("scp must be installed");
    assert!(
        down.status.success(),
        "200 MiB scp download failed: {}",
        String::from_utf8_lossy(&down.stderr)
    );
    let down_secs = t1.elapsed().as_secs_f64();
    assert_eq!(sha256_file(&dl), expected_hash);

    eprintln!(
        "scp 200 MiB verified: upload {:.1} MiB/s ({:.2}s), download {:.1} MiB/s ({:.2}s)",
        (size_mib as f64) / up_secs.max(0.001),
        up_secs,
        (size_mib as f64) / down_secs.max(0.001),
        down_secs
    );
}

#[test]
fn env_isolation_and_root_no_switch_user_refusal() {
    let harness = TestHarness::start_with_env(
        "env-iso",
        "",
        &[
            ("FE_SSHD_CANARY", "must-not-leak-to-session"),
            ("FE_SSHD_NO_SWITCH_USER", "1"),
        ],
    );

    let out = harness.ssh_pubkey("alice", "env");
    assert!(
        out.status.success(),
        "ssh env failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout.contains("FE_SSHD_CANARY"),
        "parent env var leaked into session child: {stdout}"
    );
    assert!(
        !stdout.contains("FE_SSHD_NO_SWITCH_USER"),
        "FE_SSHD_NO_SWITCH_USER leaked into session child: {stdout}"
    );

    // FE_SSHD_* environment variables must be ignored by sshd CLI parsing.
    let conf_path = harness.dir.join("sshd.conf");
    let test_env = Command::new(SSHD_BIN)
        .args(["-t", "--config", conf_path.to_str().unwrap()])
        .env("FE_SSHD_ROOT", "/nonexistent-ignored-root")
        .env("FE_SSHD_PORT_FILE", "/nonexistent/port.file")
        .output()
        .expect("spawn sshd -t");
    assert!(
        test_env.status.success(),
        "sshd -t should ignore FE_SSHD_* env vars: {}",
        String::from_utf8_lossy(&test_env.stderr)
    );

    // As root (uid 0), --no-switch-user against default system root "/" must fail.
    if fe_ulib::process::getuid() == 0 || fe_ulib::process::getruid() == 0 {
        let refused = Command::new(SSHD_BIN)
            .args([
                "-t",
                "--config",
                conf_path.to_str().unwrap(),
                "--no-switch-user",
            ])
            .output()
            .expect("spawn sshd -t --no-switch-user");
        assert!(
            !refused.status.success(),
            "root --no-switch-user on system root must be refused"
        );
    }
}

#[test]
fn authorized_keys_rejects_writable_ancestor_directory() {
    let harness = TestHarness::start(
        "ancestor-perms",
        "password_auth = no
",
    );

    // Baseline succeeds with 0755 /home.
    let ok = harness.ssh_pubkey("alice", "echo ok");
    assert!(
        ok.status.success(),
        "baseline pubkey failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    // Making /home group-writable must cause strict ancestor validation to reject.
    let home_dir = harness.root.join("home");
    fs::set_permissions(&home_dir, fs::Permissions::from_mode(0o775)).unwrap();
    let denied = harness.ssh_pubkey("alice", "echo should-fail");
    assert!(
        !denied.status.success(),
        "pubkey auth must be rejected when ancestor /home is group-writable"
    );

    // Restoring 0755 restores access.
    fs::set_permissions(&home_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let ok_again = harness.ssh_pubkey("alice", "echo restored");
    assert!(
        ok_again.status.success(),
        "pubkey auth should succeed once /home is 0755: {}",
        String::from_utf8_lossy(&ok_again.stderr)
    );
}

#[test]
fn post_disconnect_drains_promptly_under_peer_flood() {
    let harness = TestHarness::start("close-drain", "");
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(1)))
        .unwrap();

    // Send an invalid protocol banner so sshd transitions immediately to closed.
    stream
        .write_all(
            b"NOT-SSH-GARBAGE-BANNER
",
        )
        .unwrap();
    let _ = stream.write_all(&vec![b'X'; 4096]);

    // Read until EOF: server must close promptly without lingering on flooded input.
    let start = Instant::now();
    let mut buf = [0u8; 512];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {
                // Keep poking the socket while draining to ensure POLLIN is ignored.
                let _ = stream.write(&[b'Y'; 64]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => panic!("unexpected read error waiting for disconnect EOF: {e}"),
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "sshd did not close disconnected session promptly"
        );
    }
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "post-disconnect drain took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn real_privilege_drop_logs_accepted_and_records_lastlog() {
    if fe_ulib::process::getuid() != 0 || fe_ulib::process::getruid() != 0 {
        eprintln!("skipping real_privilege_drop_logs_accepted_and_records_lastlog: requires uid 0");
        return;
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(format!(
        "/tmp/ferrite-sshd-privdrop-{}-{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("root");
    let client_dir = dir.join("client");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&client_dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();

    let db = Database::at(root.to_str().unwrap());
    db.init().unwrap();

    let mut nobody = NewUser::new("nobody");
    nobody.uid = Some(65534);
    nobody.shell = "/bin/sh";
    nobody.create_home = true;
    db.add_user(&nobody).unwrap();

    let user_key_path = client_dir.join("id_ed25519");
    let keygen = Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "nobody@ferrite-privdrop",
            "-f",
            user_key_path.to_str().unwrap(),
        ])
        .output()
        .expect("ssh-keygen must be installed");
    assert!(keygen.status.success());
    let user_pub_line = fs::read_to_string(client_dir.join("id_ed25519.pub"))
        .unwrap()
        .trim()
        .to_string();

    let nobody_home = root.join("home/nobody");
    let nobody_ssh = nobody_home.join(".ssh");
    fs::create_dir_all(&nobody_ssh).unwrap();
    fs::set_permissions(root.join("home"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&nobody_home, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&nobody_ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let auth_keys = nobody_ssh.join("authorized_keys");
    fs::write(&auth_keys, format!("{user_pub_line}\n")).unwrap();
    fs::set_permissions(&auth_keys, fs::Permissions::from_mode(0o600)).unwrap();

    // Ensure root-only /var/log/auth.log and /var/log/lastlog exist as root-owned
    // so an unprivileged post-setuid session worker cannot write them directly.
    let var_log = root.join("var/log");
    fs::create_dir_all(&var_log).unwrap();
    fs::set_permissions(&var_log, fs::Permissions::from_mode(0o755)).unwrap();
    let lastlog_dir = var_log.join("lastlog");
    fs::create_dir_all(&lastlog_dir).unwrap();
    fs::set_permissions(&lastlog_dir, fs::Permissions::from_mode(0o755)).unwrap();

    let conf_path = dir.join("sshd.conf");
    let host_key_path = root.join("etc/ssh/host_ed25519");
    let port_file = dir.join("sshd.port");
    let config_text = format!(
        "listen_address = 127.0.0.1\n\
         host_key = /etc/ssh/host_ed25519\n\
         password_auth = no\n\
         publickey_auth = yes\n\
         sftp_server = {SFTP_BIN}\n"
    );
    fs::write(&conf_path, config_text).unwrap();

    // Launch sshd WITHOUT --no-switch-user so real setuid(65534, 65534) runs.
    let mut daemon = Command::new(SSHD_BIN)
        .args([
            "--config",
            conf_path.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--port",
            "0",
            "--port-file",
            port_file.to_str().unwrap(),
            "--no-auth-delay",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn privileged sshd");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut port = 0u16;
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&port_file)
            && let Ok(p) = text.trim().parse::<u16>()
            && p > 0
        {
            port = p;
            break;
        }
        if let Some(status) = daemon.try_wait().unwrap() {
            let mut err = String::new();
            if let Some(mut se) = daemon.stderr.take() {
                let _ = se.read_to_string(&mut err);
            }
            panic!("privileged sshd exited early ({status}): {err}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(port > 0, "privileged sshd did not bind port");

    let host_key_text = fs::read_to_string(&host_key_path).expect("host key created");
    let host_key = HostKey::from_openssh(&host_key_text).expect("valid host key");
    let pub_wire = host_key.public().to_line("ferrite-privdrop");
    let known_hosts_path = client_dir.join("known_hosts");
    fs::write(
        &known_hosts_path,
        format!("[127.0.0.1]:{port} {pub_wire}\n"),
    )
    .unwrap();

    let out = Command::new("ssh")
        .args([
            "-F",
            "/dev/null",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            &format!("UserKnownHostsFile={}", known_hosts_path.display()),
            "-o",
            "BatchMode=yes",
            "-o",
            "PasswordAuthentication=no",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            user_key_path.to_str().unwrap(),
            "-p",
            &port.to_string(),
            "nobody@127.0.0.1",
            "id -u; id -g",
        ])
        .output()
        .expect("ssh must be installed");

    assert!(
        out.status.success(),
        "privileged-drop ssh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let id_out = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        id_out.lines().collect::<Vec<_>>(),
        vec!["65534", "65534"],
        "session did not drop privileges to uid/gid 65534: {id_out:?}"
    );

    // Poll briefly for the master listener to flush Accepted + lastlog from auth_pipe.
    let auth_log_path = root.join("var/log/auth.log");
    let lastlog_file = root.join("var/log/lastlog/nobody");
    let log_deadline = Instant::now() + Duration::from_secs(3);
    let mut auth_log = String::new();
    while Instant::now() < log_deadline {
        auth_log = fs::read_to_string(&auth_log_path).unwrap_or_default();
        if auth_log.contains("Accepted publickey for nobody") && lastlog_file.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let _ = daemon.kill();
    let _ = daemon.wait();

    assert!(
        auth_log.contains("Accepted publickey for nobody"),
        "expected Accepted line in /var/log/auth.log after real privilege drop, got: {auth_log:?}"
    );
    assert!(
        lastlog_file.exists(),
        "expected /var/log/lastlog/nobody to be created by privileged master listener"
    );
    let last = db
        .last_login("nobody")
        .expect("last_login(nobody) should be populated");
    assert_eq!(last.from, "127.0.0.1");

    let _ = fs::remove_dir_all(&dir);
}
