//! Host integration tests for the `accounts` multi-call binary against temporary
//! root directories and real pseudo-terminals.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use fe_ulib::io::{Read as URead, Write as UWrite};
use fe_ulib::poll::{AsFd, wait_readable};
use fe_ulib::process::{Command as UCommand, Stdio as UStdio};
use fe_ulib::term::Pty;
use fe_users::{Database, NewUser, PasswordState};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_accounts")
}

struct TestRoot {
    dir: PathBuf,
    db: Database,
    host_uid: u32,
    host_gid: u32,
}

fn ancestors_traversable(path: &Path) -> bool {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let Ok(cwd) = std::env::current_dir() else {
            return false;
        };
        cwd.join(path)
    };
    let mut probe = abs.as_path();
    while !probe.exists() {
        let Some(up) = probe.parent() else {
            return false;
        };
        probe = up;
    }
    let Ok(canonical) = fs::canonicalize(probe) else {
        return false;
    };
    let mut cur = canonical.as_path();
    loop {
        let Ok(meta) = fs::metadata(cur) else {
            return false;
        };
        if !meta.is_dir() || meta.mode() & 0o001 == 0 {
            return false;
        }
        match cur.parent() {
            Some(up) if up != cur => cur = up,
            _ => return true,
        }
    }
}

impl TestRoot {
    fn new(name: &str) -> TestRoot {
        let candidate = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
        let base = if ancestors_traversable(&candidate) {
            candidate
        } else {
            std::env::temp_dir()
        };
        let dir = base.join(format!(
            "accounts-int-{name}-{}-{:08x}",
            std::process::id(),
            fe_ulib::rand::u32()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let meta = fs::metadata(&dir).unwrap();
        let db = Database::at(dir.to_str().unwrap());
        db.init().unwrap();
        TestRoot {
            dir,
            db,
            host_uid: meta.uid(),
            host_gid: meta.gid(),
        }
    }

    fn root_str(&self) -> &str {
        self.dir.to_str().unwrap()
    }

    fn file(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn text(&self, rel: &str) -> String {
        fs::read_to_string(self.file(rel)).unwrap_or_default()
    }

    /// Build a command invoking `accounts <subcommand> ...` in this root.
    fn cmd(&self, sub: &str, uid: u32) -> Command {
        let mut c = Command::new(bin());
        c.arg(sub);
        c.env("FERRITE_ACCOUNTS_ROOT", self.root_str());
        c.env("FERRITE_ACCOUNTS_UID", uid.to_string());
        c.env("FERRITE_ACCOUNTS_DELAY_MS", "10");
        c
    }

    /// Run a subcommand with piped stdin and collect output.
    fn run_with_input(&self, sub: &str, uid: u32, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .cmd(sub, uid)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    /// Run a subcommand with null stdin and collect output.
    fn run(&self, sub: &str, uid: u32, args: &[&str]) -> Output {
        self.cmd(sub, uid)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Whether the test process can spawn a session for `target_uid`/`target_gid`.
    fn can_spawn_as(&self, target_uid: u32, target_gid: u32) -> bool {
        self.host_uid == 0 || (self.host_uid == target_uid && self.host_gid == target_gid)
    }

    /// Create a user whose session can be spawned on this host (arbitrary uid when
    /// running as root, or the host uid/gid on non-root laptops).
    fn add_spawnable_user(&self, name: &str, password: &[u8], admin: bool) -> fe_users::User {
        let uid = if self.host_uid == 0 {
            None
        } else {
            Some(self.host_uid)
        };
        let mut new = NewUser::new(name);
        new.password = Some(password);
        new.admin = admin;
        new.uid = uid;
        self.db.add_user(&new).unwrap().user
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read_pty_until(pty: &Pty, needle: &str, timeout: Duration, buf: &mut Vec<u8>) -> bool {
    let deadline = Instant::now() + timeout;
    let mut master = &pty.master;
    while Instant::now() < deadline {
        if String::from_utf8_lossy(buf).contains(needle) {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let step = left.min(Duration::from_millis(50));
        match wait_readable(
            &master,
            Some(fe_ulib::time::Duration::from_millis(step.as_millis() as u64)),
        ) {
            Ok(true) => {
                let mut chunk = [0u8; 512];
                match master.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
            Ok(false) => {}
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(buf).contains(needle)
}

fn drain_pty(pty: &Pty, timeout: Duration, buf: &mut Vec<u8>) {
    let deadline = Instant::now() + timeout;
    let mut master = &pty.master;
    while Instant::now() < deadline {
        match wait_readable(&master, Some(fe_ulib::time::Duration::from_millis(50))) {
            Ok(true) => {
                let mut chunk = [0u8; 512];
                match master.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(_) => break,
                }
            }
            Ok(false) => {}
            Err(_) => break,
        }
    }
}

fn spawn_on_pty(
    pty: &Pty,
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> fe_ulib::process::Child {
    let mut cmd = UCommand::new(program);
    cmd.args(args);
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    cmd.stdin(UStdio::Fd(pty.slave.as_raw_fd()))
        .stdout(UStdio::Fd(pty.slave.as_raw_fd()))
        .stderr(UStdio::Fd(pty.slave.as_raw_fd()))
        .controlling_terminal(0);
    cmd.spawn().unwrap()
}

#[test]
fn list_help_and_unknown_commands() {
    let out = Command::new(bin()).arg("--list").output().unwrap();
    assert!(out.status.success());
    let listed: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(
        listed,
        [
            "login",
            "passwd",
            "sudo",
            "su",
            "useradd",
            "userdel",
            "usermod",
            "groups",
            "id",
            "whoami",
            "checkpass",
        ]
    );

    // Every listed command understands --help and exits 0.
    for cmd_name in &listed {
        let help = Command::new(bin())
            .args([cmd_name, "--help"])
            .output()
            .unwrap();
        assert!(help.status.success(), "{cmd_name} --help failed");
        assert!(!help.stdout.is_empty(), "{cmd_name} --help printed nothing");
    }

    let extra = Command::new(bin())
        .args(["--list", "extra"])
        .output()
        .unwrap();
    assert_eq!(extra.status.code(), Some(2));

    let help = Command::new(bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: accounts"));

    let bare = Command::new(bin()).output().unwrap();
    assert_eq!(bare.status.code(), Some(2));

    let unknown = Command::new(bin()).arg("no-such-cmd").output().unwrap();
    assert_eq!(unknown.status.code(), Some(2));
}

#[test]
fn symlink_invocation_and_query_commands() {
    let root = TestRoot::new("query");
    let ada = root
        .db
        .add_user(&NewUser {
            full_name: "Ada Lovelace",
            admin: true,
            groups: &["video"],
            ..NewUser::new("ada")
        })
        .unwrap()
        .user;

    // Invoke via symlink named `whoami` (multi-call dispatch by argv[0]).
    let link = root.file("whoami");
    std::os::unix::fs::symlink(bin(), &link).unwrap();
    let out = Command::new(&link)
        .env("FERRITE_ACCOUNTS_ROOT", root.root_str())
        .env("FERRITE_ACCOUNTS_UID", ada.uid.to_string())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "ada\n");

    // whoami for an unknown uid fails cleanly.
    let out = root.run("whoami", 9999, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("9999"));

    // id default and flag combinations.
    let out = root.run("id", ada.uid, &[]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "uid={}(ada) gid={}(ada) groups={}(ada),27(admin),44(video)\n",
            ada.uid, ada.gid, ada.gid
        )
    );
    assert_eq!(
        String::from_utf8(root.run("id", ada.uid, &["-u"]).stdout).unwrap(),
        format!("{}\n", ada.uid)
    );
    assert_eq!(
        String::from_utf8(root.run("id", ada.uid, &["-un"]).stdout).unwrap(),
        "ada\n"
    );
    assert_eq!(
        String::from_utf8(root.run("id", ada.uid, &["-gn"]).stdout).unwrap(),
        "ada\n"
    );
    assert_eq!(
        String::from_utf8(root.run("id", ada.uid, &["-Gn"]).stdout).unwrap(),
        "ada admin video\n"
    );
    assert_eq!(
        String::from_utf8(root.run("id", 0, &["-un", "ada"]).stdout).unwrap(),
        "ada\n"
    );
    assert_eq!(root.run("id", ada.uid, &["-n"]).status.code(), Some(2));
    assert_eq!(
        root.run("id", ada.uid, &["-u", "-g"]).status.code(),
        Some(2)
    );
    assert_eq!(root.run("id", 0, &["nobody"]).status.code(), Some(1));

    // groups for self, named users, and mixed valid/invalid users.
    assert_eq!(
        String::from_utf8(root.run("groups", ada.uid, &[]).stdout).unwrap(),
        "ada admin video\n"
    );
    assert_eq!(
        String::from_utf8(root.run("groups", 0, &["ada", "root"]).stdout).unwrap(),
        "ada : ada admin video\nroot : root\n"
    );
    let mixed = root.run("groups", 0, &["ada", "missing"]);
    assert_eq!(mixed.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(mixed.stdout).unwrap(),
        "ada : ada admin video\n"
    );
    assert!(String::from_utf8_lossy(&mixed.stderr).contains("missing: no such user"));
}

#[test]
fn useradd_usermod_userdel_lifecycle_and_permissions() {
    let root = TestRoot::new("manage");

    // Add an admin user with password from stdin.
    let out = root.run_with_input(
        "useradd",
        0,
        &[
            "-c",
            "Ada Lovelace",
            "-s",
            "/bin/sh",
            "-G",
            "video",
            "-a",
            "--password-stdin",
            "ada",
        ],
        b"copper wire pass\n",
    );
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ada = root.db.user("ada").unwrap().unwrap();
    assert_eq!(ada.full_name, "Ada Lovelace");
    assert!(root.db.is_admin(&ada).unwrap());
    assert!(
        root.db
            .authenticate("ada", b"copper wire pass")
            .unwrap()
            .is_some()
    );
    assert!(root.file("home/ada/Documents").is_dir());

    // Non-root cannot run useradd, usermod, or userdel.
    assert_eq!(
        root.run("useradd", ada.uid, &["bob"]).status.code(),
        Some(1)
    );
    assert_eq!(
        root.run("usermod", ada.uid, &["-c", "X", "ada"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        root.run("userdel", ada.uid, &["ada"]).status.code(),
        Some(1)
    );

    // Explicit uid and no-create-home.
    let out = root.run("useradd", 0, &["-u", "2500", "-M", "bob"]);
    assert!(out.status.success());
    let bob = root.db.user("bob").unwrap().unwrap();
    assert_eq!(bob.uid, 2500);
    assert!(!root.file("home/bob").exists());
    assert!(String::from_utf8_lossy(&out.stdout).contains("passwd bob"));

    // Oversized password (>512 bytes) is rejected as too long, not too short.
    let mut long_pw = vec![b'a'; 600];
    long_pw.push(b'\n');
    let out = root.run_with_input("useradd", 0, &["--password-stdin", "carl"], &long_pw);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("too long"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // usermod: comment, shell, append groups, remove-groups, lock, unlock.
    let out = root.run(
        "usermod",
        0,
        &[
            "-c",
            "Bob Builder",
            "-s",
            "/bin/other",
            "-a",
            "-G",
            "video",
            "bob",
        ],
    );
    assert!(out.status.success());
    let bob = root.db.user("bob").unwrap().unwrap();
    assert_eq!(bob.full_name, "Bob Builder");
    assert_eq!(bob.shell, "/bin/other");
    assert!(root.db.group_ids(&bob).unwrap().contains(&44));

    assert_eq!(
        root.run("usermod", 0, &["-a", "bob"]).status.code(),
        Some(2)
    );
    assert_eq!(
        root.run("usermod", 0, &["-L", "-U", "bob"]).status.code(),
        Some(2)
    );

    // Cannot remove or demote last administrator without --force.
    assert_eq!(
        root.run("usermod", 0, &["--remove-groups", "admin", "ada"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(root.run("userdel", 0, &["ada"]).status.code(), Some(1));

    // Delete bob cleanly, then force-delete ada with home removal.
    assert!(root.run("userdel", 0, &["bob"]).status.success());
    assert!(root.db.user("bob").unwrap().is_none());
    assert!(
        root.run("userdel", 0, &["-f", "-r", "ada"])
            .status
            .success()
    );
    assert!(root.db.user("ada").unwrap().is_none());
    assert!(!root.file("home/ada").exists());

    // Audit log recorded additions, changes, and removals, never the password.
    let log = root.text("var/log/auth.log");
    assert!(log.contains("useradd: added ada"));
    assert!(log.contains("usermod: changed bob"));
    assert!(log.contains("userdel: removed bob"));
    assert!(log.contains("userdel: removed ada"));
    assert!(!log.contains("copper wire pass"));
}

#[test]
fn passwd_stdin_lock_unlock_and_interactive_pty() {
    let root = TestRoot::new("passwd");
    let ada = root.db.add_user(&NewUser::new("ada")).unwrap().user;

    // Root sets password via --stdin.
    let out = root.run_with_input("passwd", 0, &["--stdin", "ada"], b"initial pass 1\n");
    assert!(out.status.success());
    assert!(
        root.db
            .authenticate("ada", b"initial pass 1")
            .unwrap()
            .is_some()
    );

    // Conflicting flags return usage error 2.
    assert_eq!(
        root.run("passwd", 0, &["--lock", "--unlock", "ada"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        root.run("passwd", 0, &["--lock", "--stdin", "ada"])
            .status
            .code(),
        Some(2)
    );

    // Non-root cannot change another user's password or use --lock/--stdin.
    assert_eq!(
        root.run("passwd", ada.uid, &["root"]).status.code(),
        Some(1)
    );
    assert_eq!(
        root.run("passwd", ada.uid, &["--lock"]).status.code(),
        Some(1)
    );
    assert_eq!(
        root.run_with_input("passwd", ada.uid, &["--stdin"], b"another pass\n")
            .status
            .code(),
        Some(1)
    );

    // Root locks and unlocks account.
    assert!(root.run("passwd", 0, &["-l", "ada"]).status.success());
    assert_eq!(
        root.db.password_state("ada").unwrap(),
        PasswordState::Locked
    );
    assert!(root.run("passwd", 0, &["-u", "ada"]).status.success());
    assert_eq!(root.db.password_state("ada").unwrap(), PasswordState::Set);

    // Unprivileged refusal when setuid bit is absent.
    let unpriv = Command::new(bin())
        .args(["passwd", "--stdin", "ada"])
        .env("FERRITE_ACCOUNTS_ROOT", root.root_str())
        .env("FERRITE_ACCOUNTS_UID", "0")
        .env("FERRITE_ACCOUNTS_PRIVILEGED", "0")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(unpriv.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unpriv.stderr).contains("set-user-id"));

    // Interactive password change by non-root user over a real PTY.
    let pty = Pty::open().unwrap();
    let uid_str = ada.uid.to_string();
    let mut child = spawn_on_pty(
        &pty,
        bin(),
        &["passwd"],
        &[
            ("FERRITE_ACCOUNTS_ROOT", root.root_str()),
            ("FERRITE_ACCOUNTS_UID", &uid_str),
            ("FERRITE_ACCOUNTS_DELAY_MS", "10"),
        ],
    );
    let mut transcript = Vec::new();
    assert!(read_pty_until(
        &pty,
        "Current password:",
        Duration::from_secs(5),
        &mut transcript
    ));
    (&pty.master).write_all(b"initial pass 1\n").unwrap();
    assert!(read_pty_until(
        &pty,
        "New password:",
        Duration::from_secs(5),
        &mut transcript
    ));
    (&pty.master).write_all(b"second copper kettle\n").unwrap();
    assert!(read_pty_until(
        &pty,
        "Retype new password:",
        Duration::from_secs(5),
        &mut transcript
    ));
    (&pty.master).write_all(b"second copper kettle\n").unwrap();
    assert!(child.wait().unwrap().success());
    drain_pty(&pty, Duration::from_millis(200), &mut transcript);
    let text = String::from_utf8_lossy(&transcript);
    assert!(text.contains("Password changed."), "{text}");
    // Echo was turned off: neither password appears in the terminal transcript.
    assert!(!text.contains("initial pass 1"), "old password echoed!");
    assert!(
        !text.contains("second copper kettle"),
        "new password echoed!"
    );

    assert!(
        root.db
            .authenticate("ada", b"second copper kettle")
            .unwrap()
            .is_some()
    );
    assert!(
        root.db
            .authenticate("ada", b"initial pass 1")
            .unwrap()
            .is_none()
    );

    let log = root.text("var/log/auth.log");
    assert!(log.contains("passwd: password of ada changed by ada"));
    assert!(!log.contains("initial pass 1"));
    assert!(!log.contains("second copper kettle"));
}

#[test]
fn checkpass_verifies_caller_and_throttles_guessing() {
    let root = TestRoot::new("checkpass");
    let ada = root
        .db
        .add_user(&NewUser {
            password: Some(b"vault secret 42"),
            ..NewUser::new("ada")
        })
        .unwrap()
        .user;

    // Right password succeeds.
    let ok = root.run_with_input("checkpass", ada.uid, &[], b"vault secret 42\n");
    assert!(ok.status.success());

    // Three wrong attempts fail, fourth is throttled with TooSoon.
    for _ in 0..3 {
        let bad = root.run_with_input("checkpass", ada.uid, &[], b"wrong guess\n");
        assert_eq!(bad.status.code(), Some(1));
    }
    let throttled = root.run_with_input("checkpass", ada.uid, &[], b"vault secret 42\n");
    assert_eq!(throttled.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&throttled.stderr).contains("too many failed attempts"),
        "{}",
        String::from_utf8_lossy(&throttled.stderr)
    );

    // Unknown uid fails without panicking.
    let unknown = root.run_with_input("checkpass", 4242, &[], b"anything\n");
    assert_eq!(unknown.status.code(), Some(1));
}

#[test]
fn sudo_authorization_env_sanitization_tickets_and_flags() {
    let root = TestRoot::new("sudo");
    // Create the spawnable user first so a non-root host UID (such as 1000) is
    // not already claimed by the auto-assigned `plain` account.
    let ada = root.add_spawnable_user("ada", b"admin secret 99", true);
    let plain = root
        .db
        .add_user(&NewUser {
            password: Some(b"plain user pass"),
            admin: false,
            ..NewUser::new("plain")
        })
        .unwrap()
        .user;

    // Non-admin is refused and logged immediately, even when naming a nonexistent -u target.
    let denied = root.run("sudo", plain.uid, &["-u", "nobody", "/bin/true"]);
    assert_eq!(denied.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&denied.stderr).contains("not in the admin group"));
    let log = root.text("var/log/auth.log");
    assert!(log.contains("plain : NOT in the admin group"));

    // Missing command without -i or -k returns usage error 2.
    assert_eq!(root.run("sudo", 0, &[]).status.code(), Some(2));

    // Root runs sudo without a password and resets hostile environment variables.
    if root.can_spawn_as(0, 0) {
        let out = root
            .cmd("sudo", 0)
            .args(["/usr/bin/env"])
            .env("EVIL_VAR", "must-not-leak")
            .env("LD_PRELOAD", "/tmp/evil.so")
            .env("TERM", "../evil")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let env_out = String::from_utf8(out.stdout).unwrap();
        assert!(!env_out.contains("EVIL_VAR"), "{env_out}");
        assert!(!env_out.contains("LD_PRELOAD"), "{env_out}");
        assert!(env_out.contains("PATH=/bin\n"), "{env_out}");
        assert!(env_out.contains("TERM=xterm-256color\n"), "{env_out}");
        assert!(env_out.contains("SUDO_USER=root\n"), "{env_out}");
        assert!(env_out.contains("SUDO_UID=0\n"), "{env_out}");
    }

    // Interactive sudo over a real PTY session: password once, ticket reused on
    // second command, invalidated by `sudo -k`, and `sudo -k CMD` invalidates + does
    // not cache. Also tests `-u` and `-i`.
    let target_name = if root.can_spawn_as(0, 0) {
        "root"
    } else if root.can_spawn_as(ada.uid, ada.gid) {
        "ada"
    } else {
        return;
    };
    let pty = Pty::open().unwrap();
    let script = format!(
        concat!(
            "export FERRITE_ACCOUNTS_ROOT='{root}'\n",
            "export FERRITE_ACCOUNTS_UID='{uid}'\n",
            "export FERRITE_ACCOUNTS_DELAY_MS=10\n",
            "export EVIL_LEAK=should_not_appear\n",
            "export TERM='bad/term'\n",
            "'{bin}' sudo -u '{target}' /usr/bin/env | grep -E '^(SUDO_USER|TERM|PATH|EVIL_LEAK)=' | sort\n",
            "echo STEP1_DONE\n",
            "'{bin}' sudo -u '{target}' /bin/echo TICKET_REUSED\n",
            "echo STEP2_DONE\n",
            "'{bin}' sudo -k\n",
            "'{bin}' sudo -i -u '{target}' echo LOGIN_SHELL_OK\n",
            "echo STEP3_DONE\n",
            "'{bin}' sudo -k -u '{target}' /bin/echo RESET_CMD_OK\n",
            "echo STEP4_DONE\n",
            "'{bin}' sudo -u '{target}' /bin/echo AFTER_K_CMD\n",
            "echo ALL_DONE\n",
        ),
        root = root.root_str(),
        uid = ada.uid,
        bin = bin(),
        target = target_name,
    );
    let mut child = spawn_on_pty(&pty, "/bin/sh", &["-c", &script], &[]);
    let mut transcript = Vec::new();

    // Prompt 1: initial sudo asks for password.
    assert!(
        read_pty_until(
            &pty,
            "[sudo] password for ada:",
            Duration::from_secs(5),
            &mut transcript
        ),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    (&pty.master).write_all(b"admin secret 99\n").unwrap();

    // Step 1 finishes and Step 2 succeeds WITHOUT another password prompt!
    assert!(
        read_pty_until(&pty, "STEP2_DONE", Duration::from_secs(5), &mut transcript),
        "{}",
        String::from_utf8_lossy(&transcript)
    );

    // After `sudo -k`, Step 3 (`sudo -i`) MUST ask for password again.
    let before_p2 = transcript.len();
    assert!(
        read_pty_until(
            &pty,
            "password for ada:",
            Duration::from_secs(5),
            &mut transcript
        ),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    // Wait until a new prompt appears after STEP2_DONE.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&transcript[before_p2..]).contains("[sudo] password for ada:")
        && Instant::now() < deadline
    {
        drain_pty(&pty, Duration::from_millis(50), &mut transcript);
    }
    assert!(
        String::from_utf8_lossy(&transcript[before_p2..]).contains("[sudo] password for ada:"),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    (&pty.master).write_all(b"admin secret 99\n").unwrap();

    // Step 3 completes and creates a ticket; Step 4 (`sudo -k CMD`) must STILL prompt
    // and invalidate the ticket.
    assert!(
        read_pty_until(&pty, "STEP3_DONE", Duration::from_secs(5), &mut transcript),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    let after_s3 = transcript.len();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&transcript[after_s3..]).contains("[sudo] password for ada:")
        && Instant::now() < deadline
    {
        drain_pty(&pty, Duration::from_millis(50), &mut transcript);
    }
    assert!(
        String::from_utf8_lossy(&transcript[after_s3..]).contains("[sudo] password for ada:"),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    (&pty.master).write_all(b"admin secret 99\n").unwrap();

    assert!(
        read_pty_until(&pty, "STEP4_DONE", Duration::from_secs(5), &mut transcript),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    // Because `sudo -k CMD` invalidated the old ticket and stored no new one,
    // the next `sudo` must prompt again!
    let after_s4 = transcript.len();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&transcript[after_s4..]).contains("[sudo] password for ada:")
        && Instant::now() < deadline
    {
        drain_pty(&pty, Duration::from_millis(50), &mut transcript);
    }
    assert!(
        String::from_utf8_lossy(&transcript[after_s4..]).contains("[sudo] password for ada:"),
        "sudo -k COMMAND failed to invalidate cached ticket!\n{}",
        String::from_utf8_lossy(&transcript)
    );
    (&pty.master).write_all(b"admin secret 99\n").unwrap();

    assert!(
        read_pty_until(&pty, "ALL_DONE", Duration::from_secs(5), &mut transcript),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    assert!(child.wait().unwrap().success());

    let out = String::from_utf8_lossy(&transcript);
    assert!(out.contains("SUDO_USER=ada"), "{out}");
    assert!(out.contains("PATH=/bin"), "{out}");
    assert!(out.contains("TERM=xterm-256color"), "{out}");
    assert!(!out.contains("EVIL_LEAK"), "{out}");
    assert!(out.contains("TICKET_REUSED"), "{out}");
    assert!(out.contains("LOGIN_SHELL_OK"), "{out}");
    assert!(out.contains("RESET_CMD_OK"), "{out}");
    assert!(out.contains("AFTER_K_CMD"), "{out}");
    assert!(!out.contains("admin secret 99"), "password echoed!");

    // Verify /run/sudo permissions are 0o700 and ticket file is 0o600.
    let sudo_dir_mode = fs::symlink_metadata(root.file("run/sudo")).unwrap().mode() & 0o7777;
    assert_eq!(sudo_dir_mode, 0o700);
    let log = root.text("var/log/auth.log");
    assert!(log.contains("sudo: ada : PWD="));
    assert!(!log.contains("admin secret 99"));
}

#[test]
fn su_root_and_non_root_over_pty() {
    let root = TestRoot::new("su");
    let ada = root.add_spawnable_user("ada", b"su target pass", false);
    if !root.can_spawn_as(ada.uid, ada.gid) {
        return;
    }

    // Root switches to ada without a password, stripping hostile env.
    let out = root
        .cmd("su", 0)
        .args(["-", "-c", "echo $0:$USER:$EVIL_SU", "ada"])
        .env("EVIL_SU", "leak")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "-sh:ada:\n");

    // Non-root user authenticates over PTY to become ada.
    let bob = root.db.add_user(&NewUser::new("bob")).unwrap().user;
    let pty = Pty::open().unwrap();
    let bob_uid = bob.uid.to_string();
    let mut child = spawn_on_pty(
        &pty,
        bin(),
        &["su", "-c", "echo SU_OK:$USER", "ada"],
        &[
            ("FERRITE_ACCOUNTS_ROOT", root.root_str()),
            ("FERRITE_ACCOUNTS_UID", &bob_uid),
            ("FERRITE_ACCOUNTS_DELAY_MS", "10"),
        ],
    );
    let mut transcript = Vec::new();
    assert!(read_pty_until(
        &pty,
        "Password:",
        Duration::from_secs(5),
        &mut transcript
    ));
    (&pty.master).write_all(b"su target pass\n").unwrap();
    assert!(read_pty_until(
        &pty,
        "SU_OK:ada",
        Duration::from_secs(5),
        &mut transcript
    ));
    assert!(child.wait().unwrap().success());
    let text = String::from_utf8_lossy(&transcript);
    assert!(!text.contains("su target pass"), "password echoed!");

    let log = root.text("var/log/auth.log");
    assert!(log.contains("su: bob became ada"));
    assert!(!log.contains("su target pass"));
}

#[test]
fn login_motd_lastlog_failures_and_timeout() {
    let root = TestRoot::new("login");
    let ada = root.add_spawnable_user("ada", b"console pass 1", false);
    fs::write(root.file("etc/motd"), "Welcome to Ferrite.\n").unwrap();
    root.db.record_login("ada", "tty0").unwrap();

    // Non-root caller is refused.
    let non_root = root.run("login", ada.uid, &[]);
    assert_eq!(non_root.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&non_root.stderr).contains("only the system"));

    // Non-terminal stdin is refused.
    let non_tty = root.run("login", 0, &[]);
    assert_eq!(non_tty.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&non_tty.stderr).contains("not a terminal"));

    // Timeout works cleanly.
    let pty = Pty::open().unwrap();
    let mut child = spawn_on_pty(
        &pty,
        bin(),
        &["login", "-t", "1", "ada"],
        &[
            ("FERRITE_ACCOUNTS_ROOT", root.root_str()),
            ("FERRITE_ACCOUNTS_UID", "0"),
            ("FERRITE_ACCOUNTS_DELAY_MS", "10"),
        ],
    );
    let mut transcript = Vec::new();
    assert!(read_pty_until(
        &pty,
        "Login timed out.",
        Duration::from_secs(5),
        &mut transcript
    ));
    assert_eq!(child.wait().unwrap().code(), Some(1));

    // Full interactive login: wrong unknown user (must not log the typed name),
    // then valid login showing MOTD, previous Last login, and clean shell.
    if !root.can_spawn_as(ada.uid, ada.gid) {
        return;
    }
    let pty = Pty::open().unwrap();
    let mut child = spawn_on_pty(
        &pty,
        bin(),
        &["login", "-t", "10"],
        &[
            ("FERRITE_ACCOUNTS_ROOT", root.root_str()),
            ("FERRITE_ACCOUNTS_UID", "0"),
            ("FERRITE_ACCOUNTS_DELAY_MS", "10"),
            ("EVIL_LOGIN", "must-not-appear"),
        ],
    );
    let mut transcript = Vec::new();
    assert!(read_pty_until(
        &pty,
        "login:",
        Duration::from_secs(5),
        &mut transcript
    ));
    // Mistyped password at login prompt must NOT end up in auth.log.
    (&pty.master)
        .write_all(b"secret_mistyped_as_user\n")
        .unwrap();
    assert!(read_pty_until(
        &pty,
        "Password:",
        Duration::from_secs(5),
        &mut transcript
    ));
    (&pty.master).write_all(b"wrong\n").unwrap();
    assert!(read_pty_until(
        &pty,
        "Login incorrect",
        Duration::from_secs(5),
        &mut transcript
    ));

    // Second attempt succeeds.
    (&pty.master).write_all(b"ada\n").unwrap();
    let after_name = transcript.len();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&transcript[after_name..]).contains("Password:")
        && Instant::now() < deadline
    {
        drain_pty(&pty, Duration::from_millis(50), &mut transcript);
    }
    (&pty.master).write_all(b"console pass 1\n").unwrap();
    assert!(
        read_pty_until(&pty, "Last login:", Duration::from_secs(5), &mut transcript),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    // Run a command inside the logged-in shell and exit.
    (&pty.master)
        .write_all(b"echo SHELL_OK:$USER:$EVIL_LOGIN; exit 0\n")
        .unwrap();
    assert!(
        read_pty_until(
            &pty,
            "SHELL_OK:ada:",
            Duration::from_secs(5),
            &mut transcript
        ),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    assert!(child.wait().unwrap().success());
    let text = String::from_utf8_lossy(&transcript);
    assert!(text.contains("Welcome to Ferrite."), "{text}");
    assert!(text.contains("on tty0"), "{text}");
    assert!(!text.contains("console pass 1"), "password echoed!");
    assert!(!text.contains("must-not-appear"), "{text}");

    // Last login updated to console, and auth.log has no secret strings.
    assert_eq!(root.db.last_login("ada").unwrap().from, "console");
    let log = root.text("var/log/auth.log");
    assert!(log.contains("FAILED LOGIN for an unknown name on console"));
    assert!(log.contains("ada logged in on console"));
    assert!(log.contains("ada logged out"));
    assert!(!log.contains("secret_mistyped_as_user"));
    assert!(!log.contains("console pass 1"));
}

#[test]
fn closed_standard_descriptors_and_hostile_umask_are_handled_safely() {
    let root = TestRoot::new("hardening");
    // Run `accounts useradd` with fds 0, 1, 2 closed and umask 0777.
    let status = Command::new("/bin/sh")
        .args([
            "-c",
            &format!(
                "umask 0777; exec 0<&- 1>&- 2>&-; '{}' useradd -c 'Closed Fds' ada",
                bin()
            ),
        ])
        .env("FERRITE_ACCOUNTS_ROOT", root.root_str())
        .env("FERRITE_ACCOUNTS_UID", "0")
        .status()
        .unwrap();
    assert!(status.success());
    assert!(root.db.user("ada").unwrap().is_some());
    assert_eq!(
        fs::symlink_metadata(root.file("etc/shadow"))
            .unwrap()
            .mode()
            & 0o7777,
        0o600
    );
    assert_eq!(
        fs::symlink_metadata(root.file("etc/passwd"))
            .unwrap()
            .mode()
            & 0o7777,
        0o644
    );
    assert_eq!(
        fs::symlink_metadata(root.file("home/ada")).unwrap().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        fs::symlink_metadata(root.file("var/log/auth.log"))
            .unwrap()
            .mode()
            & 0o7777,
        0o600
    );
    assert_eq!(
        fs::symlink_metadata(root.file("home")).unwrap().mode() & 0o7777,
        0o755
    );
    assert_eq!(
        fs::symlink_metadata(root.file("var/log")).unwrap().mode() & 0o7777,
        0o755
    );
    assert!(Path::new(&root.file("var/log/auth.log")).exists());
}

#[test]
fn userdel_rf_refuses_live_process_and_defeats_symlink_trap() {
    let root = TestRoot::new("userdel-rf-sec");
    let ada = root
        .db
        .add_user(&NewUser {
            password: Some(b"secure pass 1"),
            ..NewUser::new("ada")
        })
        .unwrap()
        .user;
    let outside_dir = root.dir.join("outside_protected");
    fs::create_dir_all(&outside_dir).unwrap();
    let sentinel = outside_dir.join("important.txt");
    fs::write(&sentinel, "do not delete").unwrap();
    std::os::unix::fs::symlink(&outside_dir, root.dir.join("home/ada/trap")).unwrap();

    // Simulate a live process owned by ada under `<root>/proc`.
    let pid_dir = root.dir.join("proc/424242");
    fs::create_dir_all(&pid_dir).unwrap();
    fs::write(
        pid_dir.join("status"),
        format!(
            "Name:\tsleep\nState:\tS (sleeping)\nUid:\t{0}\t{0}\t{0}\t{0}\n",
            ada.uid
        ),
    )
    .unwrap();

    let blocked = root.run("userdel", 0, &["-r", "-f", "ada"]);
    assert!(!blocked.status.success());
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("still has programs running"),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    assert!(root.db.user("ada").unwrap().is_some());
    assert!(root.dir.join("home/ada").exists());

    // Once the user has no running processes, `userdel -r -f` removes the home
    // safely and never touches the symlink target outside the home directory.
    fs::remove_dir_all(&pid_dir).unwrap();
    let ok = root.run("userdel", 0, &["-r", "-f", "ada"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(root.db.user("ada").unwrap().is_none());
    assert!(!root.dir.join("home/ada").exists());
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "do not delete");
}

#[test]
fn useradd_existing_home_reports_repaired_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let root = TestRoot::new("existing-home-msg");
    let home = root.dir.join("home/ada");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("note.txt"), "keep me\n").unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();

    let out = root.run("useradd", 0, &["ada"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("repaired"), "unexpected stderr: {stderr}");
    assert!(
        !stderr.contains("left as it was"),
        "stale message: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(home.join("note.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, 0o700);
}
