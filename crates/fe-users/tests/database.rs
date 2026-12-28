//! The database against real files below a temporary root directory.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fe_users::{
    Database, Error, GID_ADMIN, GID_VIDEO, HomeStatus, NewUser, PasswordState, Removal,
    STANDARD_FOLDERS, UserChange, validate_password_hash,
};

struct Root {
    dir: PathBuf,
    db: Database,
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

impl Root {
    fn new(name: &str) -> Root {
        let candidate = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
        let base = if ancestors_traversable(&candidate) {
            candidate
        } else {
            std::env::temp_dir()
        };
        let dir = base.join(format!("fe-users-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db = Database::at(dir.to_str().unwrap());
        Root { dir, db }
    }

    fn initialised(name: &str) -> Root {
        let root = Root::new(name);
        root.db.init().unwrap();
        root
    }

    fn file(&self, path: &str) -> PathBuf {
        self.dir.join(path)
    }

    fn text(&self, path: &str) -> String {
        String::from_utf8_lossy(&fs::read(self.file(path)).unwrap()).into_owned()
    }

    fn append(&self, path: &str, bytes: &[u8]) {
        let mut all = fs::read(self.file(path)).unwrap();
        all.extend_from_slice(bytes);
        fs::write(self.file(path), all).unwrap();
    }

    fn mode(&self, path: &str) -> u32 {
        mode(&self.file(path))
    }

    fn add(&self, name: &str) -> fe_users::User {
        self.db.add_user(&NewUser::new(name)).unwrap().user
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn init_makes_a_locked_root_and_can_run_twice() {
    let root = Root::initialised("init");
    let before = (
        root.text("etc/passwd"),
        root.text("etc/group"),
        root.text("etc/shadow"),
    );
    root.db.init().unwrap();
    assert_eq!(
        before,
        (
            root.text("etc/passwd"),
            root.text("etc/group"),
            root.text("etc/shadow")
        )
    );
    assert_eq!(before.0, "root:x:0:0:root:/root:/bin/sh\n");
    assert_eq!(root.db.group("admin").unwrap().unwrap().gid, GID_ADMIN);
    assert_eq!(root.db.group("video").unwrap().unwrap().gid, GID_VIDEO);
    assert_eq!(root.mode("etc/passwd"), 0o644);
    assert_eq!(root.mode("etc/group"), 0o644);
    assert_eq!(root.mode("etc/shadow"), 0o600);
    assert_eq!(
        root.db.password_state("root").unwrap(),
        PasswordState::Locked
    );
    assert_eq!(root.db.authenticate("root", b"").unwrap(), None);
    assert!(!root.file("etc/.accounts.lock").exists());
}

#[test]
fn a_new_user_gets_an_entry_a_group_and_a_private_home() {
    let root = Root::initialised("add");
    let skeleton = root.file("usr/share/defaults/home");
    fs::create_dir_all(skeleton.join(".config")).unwrap();
    fs::write(skeleton.join(".config/appearance.conf"), "theme = x\n").unwrap();
    fs::write(skeleton.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(skeleton.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("/etc/passwd", skeleton.join("link")).unwrap();

    let new = NewUser {
        full_name: "Ada Lovelace",
        password: Some(b"difference engine"),
        admin: true,
        groups: &["video"],
        ..NewUser::new("ada")
    };
    let added = root.db.add_user(&new).unwrap();
    assert_eq!(added.home, Some(HomeStatus::Created));
    let user = added.user;
    assert_eq!((user.uid, user.gid), (1000, 1000));
    assert_eq!(user.home, "/home/ada");
    assert_eq!(root.db.user("ada").unwrap(), Some(user.clone()));
    assert_eq!(root.db.user_by_id(1000).unwrap(), Some(user.clone()));
    assert_eq!(root.db.group("ada").unwrap().unwrap().gid, 1000);
    assert_eq!(
        root.db.group_ids(&user).unwrap(),
        [1000, GID_ADMIN, GID_VIDEO]
    );
    assert!(root.db.is_admin(&user).unwrap());
    assert_eq!(
        root.db.authenticate("ada", b"difference engine").unwrap(),
        Some(user)
    );
    assert!(!root.text("etc/passwd").contains("argon"));
    assert!(
        root.text("etc/shadow")
            .contains("ada:$argon2id$v=19$m=19456,t=2,p=1$")
    );
    assert_eq!(root.mode("etc/shadow"), 0o600);

    assert_eq!(root.mode("home/ada"), 0o700);
    for folder in STANDARD_FOLDERS {
        assert_eq!(root.mode(&format!("home/ada/{folder}")), 0o700, "{folder}");
    }
    assert_eq!(root.text("home/ada/.config/appearance.conf"), "theme = x\n");
    assert_eq!(root.mode("home/ada/.config/appearance.conf"), 0o600);
    assert_eq!(root.mode("home/ada/run.sh"), 0o700);
    assert_eq!(
        fs::read_link(root.file("home/ada/link")).unwrap(),
        Path::new("/etc/passwd")
    );
}

#[test]
fn bad_requests_change_nothing() {
    let root = Root::initialised("refuse");
    root.add("ada");
    let snapshot = || {
        (
            root.text("etc/passwd"),
            root.text("etc/group"),
            root.text("etc/shadow"),
        )
    };
    let before = snapshot();
    let try_add = |new: NewUser| root.db.add_user(&new).map(|a| a.user.name);
    assert_eq!(try_add(NewUser::new("Bob")), Err(Error::InvalidName));
    assert_eq!(try_add(NewUser::new("../bob")), Err(Error::InvalidName));
    assert_eq!(try_add(NewUser::new("ada")), Err(Error::Exists));
    assert_eq!(try_add(NewUser::new("root")), Err(Error::InvalidName));
    assert_eq!(try_add(NewUser::new("admin")), Err(Error::InvalidName));
    assert_eq!(try_add(NewUser::new("video")), Err(Error::InvalidName));
    assert_eq!(
        try_add(NewUser {
            full_name: "x:0:0",
            ..NewUser::new("bob")
        }),
        Err(Error::InvalidField("full name"))
    );
    assert_eq!(
        try_add(NewUser {
            shell: "sh",
            ..NewUser::new("bob")
        }),
        Err(Error::InvalidField("shell"))
    );
    assert_eq!(
        try_add(NewUser {
            password: Some(b"short"),
            ..NewUser::new("bob")
        }),
        Err(Error::PasswordTooShort)
    );
    assert_eq!(
        try_add(NewUser {
            groups: &["nobody-here"],
            ..NewUser::new("bob")
        }),
        Err(Error::NoSuchGroup)
    );
    assert_eq!(
        try_add(NewUser {
            uid: Some(0),
            ..NewUser::new("bob")
        }),
        Err(Error::Exists)
    );
    assert_eq!(
        try_add(NewUser {
            uid: Some(u32::MAX),
            ..NewUser::new("bob")
        }),
        Err(Error::Exists)
    );
    assert_eq!(snapshot(), before);
    assert!(!root.file("home/bob").exists());
}

#[test]
fn damaged_lines_survive_every_change_and_break_nothing() {
    let root = Root::initialised("damaged");
    root.add("ada");
    let junk: &[u8] = b"garbage without colons\n\xff\xfe\x00:binary\n\n# note\ncut:x:1500\n";
    for file in ["etc/passwd", "etc/group", "etc/shadow"] {
        root.append(file, junk);
    }
    // A line that stops in the middle, without a line break.
    root.append("etc/passwd", b"half:x:20");

    let bob = root.add("bob");
    // The number on the damaged line counts as taken.
    assert_eq!(bob.uid, 1501);
    root.db.set_password("ada", b"first password").unwrap();
    root.db.set_password("bob", b"second password").unwrap();
    root.db.lock_password("bob").unwrap();
    root.db
        .remove_user(
            "bob",
            Removal {
                home: true,
                force: false,
            },
        )
        .unwrap();
    assert!(
        root.db
            .authenticate("ada", b"first password")
            .unwrap()
            .is_some()
    );
    let names: Vec<String> = root
        .db
        .users()
        .unwrap()
        .into_iter()
        .map(|u| u.name)
        .collect();
    assert_eq!(names, ["root", "ada"]);
    for file in ["etc/passwd", "etc/group", "etc/shadow"] {
        let bytes = fs::read(root.file(file)).unwrap();
        for line in junk.split(|&b| b == b'\n') {
            assert!(
                bytes.split(|&b| b == b'\n').any(|l| l == line),
                "{file} lost {:?}",
                String::from_utf8_lossy(line)
            );
        }
    }
    assert!(root.text("etc/passwd").contains("\nhalf:x:20\n"));
    // A damaged name is taken, and userdel clears it away.
    assert_eq!(
        root.db.add_user(&NewUser::new("cut")).err(),
        Some(Error::Exists)
    );
    assert_eq!(
        root.db.remove_user("cut", Removal::default()).err(),
        Some(Error::NoSuchUser)
    );
    root.add("cut");
}

#[test]
fn a_damaged_hash_locks_only_that_account() {
    let root = Root::initialised("hash");
    root.add("ada");
    root.add("bob");
    root.db.set_password("ada", b"first password").unwrap();
    root.db.set_password("bob", b"second password").unwrap();
    let shadow = root.text("etc/shadow");
    let broken: String = shadow
        .lines()
        .map(|l| {
            if l.starts_with("ada:") {
                "ada:$argon2id$v=19$m=999999999,t=2,p=1$x$y:0\n".to_string()
            } else {
                format!("{l}\n")
            }
        })
        .collect();
    fs::write(root.file("etc/shadow"), broken).unwrap();
    assert_eq!(root.db.password_state("ada").unwrap(), PasswordState::None);
    assert!(
        root.db
            .authenticate("ada", b"first password")
            .unwrap()
            .is_none()
    );
    assert!(
        root.db
            .authenticate("bob", b"second password")
            .unwrap()
            .is_some()
    );
}

#[test]
fn passwords_can_be_set_locked_and_unlocked() {
    let root = Root::initialised("password");
    root.add("ada");
    let ok = |p: &[u8]| root.db.authenticate("ada", p).unwrap().is_some();
    assert_eq!(
        root.db.password_state("ada").unwrap(),
        PasswordState::Locked
    );
    assert!(!ok(b""));
    assert!(!ok(b"!"));
    // Unlocking an account without a password must not open it.
    root.db.unlock_password("ada").unwrap();
    assert!(!ok(b""));
    assert_ne!(root.db.password_state("ada").unwrap(), PasswordState::Set);

    root.db.set_password("ada", b"open sesame").unwrap();
    assert!(ok(b"open sesame"));
    assert!(!ok(b"open sesamf"));
    root.db.lock_password("ada").unwrap();
    root.db.lock_password("ada").unwrap();
    assert!(!ok(b"open sesame"));
    assert_eq!(
        root.db.password_state("ada").unwrap(),
        PasswordState::Locked
    );
    root.db.unlock_password("ada").unwrap();
    assert!(ok(b"open sesame"));
    assert_eq!(
        root.db.set_password("nobody", b"open sesame"),
        Err(Error::NoSuchUser)
    );
    assert_eq!(
        root.db.set_password("ada", b"short"),
        Err(Error::PasswordTooShort)
    );
    assert!(ok(b"open sesame"));
}

#[test]
fn an_entry_without_a_passwd_line_cannot_log_in() {
    let root = Root::initialised("orphan");
    root.add("ada");
    root.db.set_password("ada", b"open sesame").unwrap();
    let passwd = root.text("etc/passwd");
    let without: String = passwd
        .lines()
        .filter(|l| !l.starts_with("ada:"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(root.file("etc/passwd"), without).unwrap();
    assert!(
        root.db
            .authenticate("ada", b"open sesame")
            .unwrap()
            .is_none()
    );
    // The name can be used again and the old password is gone.
    fs::remove_dir_all(root.file("home/ada")).unwrap();
    root.add("ada");
    assert!(
        root.db
            .authenticate("ada", b"open sesame")
            .unwrap()
            .is_none()
    );
}

#[test]
fn wrong_unknown_and_locked_take_the_same_time() {
    let root = Root::initialised("timing");
    root.add("ada");
    root.add("locked");
    root.db.set_password("ada", b"open sesame").unwrap();
    root.db.set_password("locked", b"open sesame").unwrap();
    root.db.lock_password("locked").unwrap();
    let cases = ["ada", "nobody", "locked", "root"];
    let mut times: Vec<Vec<Duration>> = vec![Vec::new(); cases.len()];
    // Taken in turns, so that a busy machine affects all alike.
    for _ in 0..9 {
        for (name, times) in cases.iter().zip(&mut times) {
            let start = Instant::now();
            assert!(
                root.db
                    .authenticate(name, b"wrong guess")
                    .unwrap()
                    .is_none()
            );
            times.push(start.elapsed());
        }
    }
    let median: Vec<Duration> = times
        .iter_mut()
        .map(|t| {
            t.sort();
            t[t.len() / 2]
        })
        .collect();
    for (name, m) in cases.iter().zip(&median) {
        let ratio = m.as_secs_f64() / median[0].as_secs_f64();
        assert!(
            (0.6..1.6).contains(&ratio),
            "{name}: {m:?} against {:?}",
            median[0]
        );
    }
}

#[test]
fn removing_a_user_removes_every_trace() {
    let root = Root::initialised("remove");
    root.add("ada");
    let bob = root
        .db
        .add_user(&NewUser {
            groups: &["video", "ada"],
            ..NewUser::new("bob")
        })
        .unwrap()
        .user;
    fs::write(root.file("home/bob/Documents/letter"), "x").unwrap();
    fs::create_dir(root.file("home/bob/open")).unwrap();
    // A link out of the home directory must not be followed.
    fs::write(root.file("precious"), "keep").unwrap();
    symlink(root.file(""), root.file("home/bob/open/out")).unwrap();
    symlink(root.file("precious"), root.file("home/bob/file")).unwrap();

    let gone = root
        .db
        .remove_user(
            "bob",
            Removal {
                home: true,
                force: false,
            },
        )
        .unwrap();
    assert_eq!(gone, bob);
    assert!(!root.file("home/bob").exists());
    assert_eq!(root.text("precious"), "keep");
    let left: Vec<_> = fs::read_dir(root.file("home"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["ada"]);
    for file in ["etc/passwd", "etc/group", "etc/shadow"] {
        assert!(!root.text(file).contains("bob"), "{file}");
    }
    assert!(root.file("home/ada").exists());
    assert_eq!(
        root.db.remove_user("root", Removal::default()).err(),
        Some(Error::Protected)
    );
}

#[test]
fn a_home_that_is_a_link_or_elsewhere_is_not_deleted() {
    let root = Root::initialised("link-home");
    root.add("ada");
    fs::create_dir(root.file("victim")).unwrap();
    fs::write(root.file("victim/data"), "keep").unwrap();
    fs::remove_dir_all(root.file("home/ada")).unwrap();
    symlink(root.file("victim"), root.file("home/ada")).unwrap();
    let how = Removal {
        home: true,
        force: false,
    };
    assert_eq!(root.db.remove_user("ada", how).err(), Some(Error::Insecure));
    assert_eq!(root.text("victim/data"), "keep");

    // A hand edited entry that points at a system directory.
    fs::create_dir_all(root.file("usr/lib")).unwrap();
    root.append(
        "etc/passwd",
        b"eve:x:3000:3000::/home/../usr:/bin/sh\nmal:x:3001:3001::/usr/lib:/bin/sh\n",
    );
    for name in ["eve", "mal"] {
        assert_eq!(
            root.db.remove_user(name, how).err(),
            Some(Error::InvalidField("home directory")),
            "{name}"
        );
    }
    assert!(root.file("usr/lib").exists());
}

#[test]
fn an_existing_home_is_left_as_it_is() {
    let root = Root::initialised("existing");
    fs::create_dir_all(root.file("home/ada")).unwrap();
    fs::write(root.file("home/ada/old"), "x").unwrap();
    let added = root.db.add_user(&NewUser::new("ada")).unwrap();
    assert_eq!(added.home, Some(HomeStatus::Existed));
    assert_eq!(root.text("home/ada/old"), "x");
    assert!(!root.file("home/ada/Documents").exists());
}

#[test]
fn the_last_administrator_stays() {
    let root = Root::initialised("admin");
    let admin = |name| NewUser {
        admin: true,
        password: Some(b"long enough"),
        ..NewUser::new(name)
    };
    root.db.add_user(&admin("ada")).unwrap();
    assert_eq!(
        root.db.remove_user("ada", Removal::default()).err(),
        Some(Error::LastAdmin)
    );
    let demote = UserChange {
        remove_groups: &["admin"],
        ..UserChange::default()
    };
    assert_eq!(root.db.update_user("ada", &demote), Err(Error::LastAdmin));
    // An administrator without a password does not count.
    root.db
        .add_user(&NewUser {
            admin: true,
            ..NewUser::new("ghost")
        })
        .unwrap();
    assert_eq!(root.db.update_user("ada", &demote), Err(Error::LastAdmin));
    root.db.add_user(&admin("bob")).unwrap();
    root.db.update_user("ada", &demote).unwrap();
    assert!(
        !root
            .db
            .is_admin(&root.db.user("ada").unwrap().unwrap())
            .unwrap()
    );
    assert_eq!(
        root.db.remove_user("bob", Removal::default()).err(),
        Some(Error::LastAdmin)
    );
    let force = Removal {
        home: false,
        force: true,
    };
    root.db.remove_user("bob", force).unwrap();
    assert!(root.file("home/bob").exists());
}

#[test]
fn users_and_groups_can_be_changed() {
    let root = Root::initialised("change");
    root.add("ada");
    let staff = root.db.add_group("staff", None).unwrap();
    assert_eq!(staff.gid, 1001);
    root.db.add_group("lab", Some(2000)).unwrap();
    let groups = |name: &str| {
        let user = root.db.user(name).unwrap().unwrap();
        root.db.group_ids(&user).unwrap()
    };
    let change = |c: UserChange| root.db.update_user("ada", &c);

    change(UserChange {
        full_name: Some("Ada"),
        shell: Some("/bin/other"),
        add_groups: &["staff", "lab"],
        ..UserChange::default()
    })
    .unwrap();
    let ada = root.db.user("ada").unwrap().unwrap();
    assert_eq!(
        (ada.full_name.as_str(), ada.shell.as_str()),
        ("Ada", "/bin/other")
    );
    assert_eq!(groups("ada"), [1000, 1001, 2000]);
    change(UserChange {
        set_groups: Some(&["video"]),
        ..UserChange::default()
    })
    .unwrap();
    assert_eq!(groups("ada"), [1000, GID_VIDEO]);
    assert_eq!(
        change(UserChange {
            add_groups: &["nope"],
            ..UserChange::default()
        }),
        Err(Error::NoSuchGroup)
    );
    assert_eq!(
        change(UserChange {
            shell: Some("a:b"),
            ..UserChange::default()
        }),
        Err(Error::InvalidField("shell"))
    );

    assert_eq!(root.db.add_group("staff", None).err(), Some(Error::Exists));
    assert_eq!(
        root.db.add_group("other", Some(2000)).err(),
        Some(Error::Exists)
    );
    assert_eq!(root.db.remove_group("ada"), Err(Error::PrimaryGroup));
    assert_eq!(root.db.remove_group("admin"), Err(Error::Protected));
    assert_eq!(root.db.remove_group("nope"), Err(Error::NoSuchGroup));
    root.db.remove_group("lab").unwrap();
    assert_eq!(root.db.group("lab").unwrap(), None);
    // The next user does not get the number of a group that exists.
    assert_eq!(root.add("bob").uid, 1002);
}

#[test]
fn a_missing_database_is_empty_not_an_error() {
    let root = Root::new("missing");
    assert_eq!(root.db.users().unwrap(), []);
    assert_eq!(root.db.groups().unwrap(), []);
    assert_eq!(root.db.authenticate("root", b"x").unwrap(), None);
}

#[test]
fn threads_changing_at_once_lose_nothing() {
    let root = Root::initialised("threads");
    std::thread::scope(|scope| {
        for t in 0..6 {
            let db = root.db.clone();
            scope.spawn(move || {
                for i in 0..4 {
                    let name = format!("t{t}-{i}");
                    db.add_user(&NewUser::new(&name)).unwrap();
                    db.lock_password(&name).unwrap();
                }
            });
        }
    });
    check_all_present(&root, 24);
}

fn check_all_present(root: &Root, count: usize) {
    let users = root.db.users().unwrap();
    assert_eq!(users.len(), count + 1);
    let ids: BTreeSet<u32> = users.iter().map(|u| u.uid).collect();
    assert_eq!(ids.len(), count + 1, "a number was given out twice");
    assert_eq!(root.text("etc/shadow").lines().count(), count + 1);
    for user in &users {
        assert!(
            root.db.group(&user.name).unwrap().is_some(),
            "{}",
            user.name
        );
    }
    let strays: Vec<_> = fs::read_dir(root.file("etc"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(strays.is_empty(), "left behind: {strays:?}");
}

const HELPER_ROOT: &str = "FE_USERS_HELPER_ROOT";
const HELPER_PREFIX: &str = "FE_USERS_HELPER_PREFIX";

/// Not a test of its own: what each process of the next test runs.
#[test]
fn helper_process() {
    let (Ok(root), Ok(prefix)) = (std::env::var(HELPER_ROOT), std::env::var(HELPER_PREFIX)) else {
        return;
    };
    let db = Database::at(&root);
    for i in 0..5 {
        db.add_user(&NewUser::new(&format!("{prefix}-{i}")))
            .unwrap();
    }
}

#[test]
fn processes_changing_at_once_lose_nothing() {
    let root = Root::initialised("processes");
    let me = std::env::current_exe().unwrap();
    let children: Vec<_> = (0..5)
        .map(|p| {
            Command::new(&me)
                .args(["--exact", "helper_process"])
                .env(HELPER_ROOT, &root.dir)
                .env(HELPER_PREFIX, format!("p{p}"))
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    check_all_present(&root, 25);
}

#[test]
fn a_session_starts_clean() {
    let root = Root::initialised("session");
    let me = fs::metadata(&root.dir).unwrap();
    if me.uid() == 0 {
        eprintln!(
            "skipping a_session_starts_clean: running as uid 0 where uid 0 is already held by root"
        );
        return;
    }
    let new = NewUser {
        uid: Some(me.uid()),
        ..NewUser::new("ada")
    };
    let user = root.db.add_user(&new).unwrap().user;
    let session = root.db.session(&user, Some("bad term\n")).unwrap();
    assert_eq!(session.var("TERM"), Some("xterm-256color"));
    assert_eq!(session.shell(), "/bin/sh");
    assert_eq!(session.directory(), root.file("home/ada").to_str().unwrap());
    assert_eq!(session.groups(), [me.uid()]);

    let mut homeless = user.clone();
    homeless.home = "/home/not-there".into();
    homeless.shell = String::new();
    let fallback = root.db.session(&homeless, Some("vt100")).unwrap();
    assert_eq!(fallback.directory(), "/");
    assert_eq!(fallback.shell(), "/bin/sh");

    // Running a program needs the laptop account to have equal numbers, as a
    // new user does.
    if me.uid() != me.gid() {
        return;
    }
    let out = session.command("/usr/bin/env").output().unwrap();
    assert!(out.status.success());
    let mut lines: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            "HOME=/home/ada",
            "LOGNAME=ada",
            "PATH=/bin",
            "SHELL=/bin/sh",
            "TERM=xterm-256color",
            "USER=ada",
        ]
    );
    let out = session
        .shell_command()
        .args(["-c", "echo $0; pwd"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("-sh\n{}\n", session.directory())
    );
}

#[test]
fn logs_and_last_logins() {
    let root = Root::initialised("journal");
    root.db
        .log("sudo", "ada : COMMAND=ls\nforged line")
        .unwrap();
    root.db.log("login", "second").unwrap();
    let log = root.text("var/log/auth.log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].ends_with(" UTC sudo: ada : COMMAND=ls?forged line"),
        "{log}"
    );
    assert_eq!(root.mode("var/log/auth.log"), 0o600);
    // Rotation keeps the log bounded.
    fs::write(root.file("var/log/auth.log"), vec![b'x'; 600 * 1024]).unwrap();
    root.db.log("login", "after").unwrap();
    assert!(root.file("var/log/auth.log.1").exists());
    assert_eq!(root.text("var/log/auth.log").lines().count(), 1);

    assert_eq!(root.db.last_login("ada"), None);
    root.db.record_login("ada", "console").unwrap();
    let last = root.db.last_login("ada").unwrap();
    assert_eq!(last.from, "console");
    assert!(last.time > 1_700_000_000);
    root.db.record_login("../../etc/shadow", "x").unwrap();
    assert_eq!(root.db.last_login("../../etc/passwd"), None);
    assert!(root.text("etc/shadow").starts_with("root:"));
}

#[test]
fn session_environment_and_fallbacks_work_under_any_uid() {
    let root = Root::initialised("session-any");
    let host_uid = fs::metadata(&root.dir).unwrap().uid();
    let user = root
        .db
        .add_user(&NewUser {
            uid: (host_uid != 0).then_some(host_uid),
            ..NewUser::new("ada")
        })
        .unwrap()
        .user;
    let session = root.db.session(&user, Some("../bad")).unwrap();
    assert_eq!(session.var("TERM"), Some("xterm-256color"));
    assert_eq!(session.shell(), "/bin/sh");
    assert_eq!(session.directory(), root.file("home/ada").to_str().unwrap());
    assert_eq!(session.groups(), [user.gid]);

    let mut homeless = user.clone();
    homeless.home = "/home/not-there".into();
    homeless.shell = String::new();
    let fallback = root.db.session(&homeless, Some("vt100")).unwrap();
    assert_eq!(fallback.var("TERM"), Some("vt100"));
    assert_eq!(fallback.directory(), "/");
    assert_eq!(fallback.shell(), "/bin/sh");

    // When running as root, spawning a session actually drops to the user's uid and gid.
    let me = fs::metadata(&root.dir).unwrap();
    if me.uid() == 0 {
        let out = session.command("/usr/bin/env").output().unwrap();
        assert!(out.status.success());
        let mut lines: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
        lines.sort();
        assert_eq!(
            lines,
            [
                "HOME=/home/ada",
                "LOGNAME=ada",
                "PATH=/bin",
                "SHELL=/bin/sh",
                "TERM=xterm-256color",
                "USER=ada",
            ]
        );
        let out = session
            .shell_command()
            .args(["-c", "echo $0; pwd; id -u; id -g"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("-sh\n{}\n{}\n{}\n", session.directory(), user.uid, user.gid)
        );
    }
}

#[test]
fn add_user_with_hash_and_set_password_hash_validate_and_authenticate() {
    let root = Root::initialised("password-hash");
    // Reference Argon2id vector for password "password".
    let reference =
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
    assert_eq!(validate_password_hash(reference), Ok(()));

    let added = root
        .db
        .add_user_with_hash(
            &NewUser {
                full_name: "First Boot",
                admin: true,
                ..NewUser::new("ada")
            },
            reference,
        )
        .unwrap();
    assert_eq!(added.user.name, "ada");
    assert_eq!(root.mode("etc/shadow"), 0o600);
    assert_eq!(root.db.password_state("ada").unwrap(), PasswordState::Set);
    assert_eq!(
        root.db.authenticate("ada", b"password").unwrap(),
        Some(added.user.clone())
    );
    assert_eq!(root.db.authenticate("ada", b"wrongpass").unwrap(), None);

    // Reject supplying both a plain password and a hash.
    assert_eq!(
        root.db
            .add_user_with_hash(
                &NewUser {
                    password: Some(b"plain pass"),
                    ..NewUser::new("both")
                },
                reference,
            )
            .err(),
        Some(Error::InvalidField("password"))
    );
    assert!(root.db.user("both").unwrap().is_none());

    // Reject plaintext, bad params, colons, newlines and malformed base64.
    for bad in [
        "plaintext",
        "$argon2i$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc",
        "$argon2id$v=19$m=999999,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc",
        "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc",
        "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc:extra",
        "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc\n",
        "$argon2id$v=19$m=19456,t=2,p=1$$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc",
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHR$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc",
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPd",
        "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAB$BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA",
    ] {
        assert_eq!(
            root.db.add_user_with_hash(&NewUser::new("bad"), bad).err(),
            Some(Error::InvalidField("password hash")),
            "{bad:?}"
        );
        assert_eq!(
            root.db.set_password_hash("ada", bad),
            Err(Error::InvalidField("password hash")),
            "{bad:?}"
        );
    }
    assert!(root.db.user("bad").unwrap().is_none());

    // set_password_hash sets a valid hash, unlocks the account and preserves mode 0600.
    let bob = root.add("bob");
    assert_eq!(
        root.db.password_state("bob").unwrap(),
        PasswordState::Locked
    );
    root.db.set_password_hash("bob", reference).unwrap();
    assert_eq!(root.mode("etc/shadow"), 0o600);
    assert_eq!(root.db.password_state("bob").unwrap(), PasswordState::Set);
    assert_eq!(root.db.authenticate("bob", b"password").unwrap(), Some(bob));
    assert_eq!(
        root.db.set_password_hash("nobody", reference),
        Err(Error::NoSuchUser)
    );
}

#[test]
fn userdel_remove_force_refuses_when_user_has_running_process() {
    let root = Root::initialised("remove-live-force");
    let ada = root.add("ada");
    let note = root.dir.join("home/ada/note");
    fs::write(&note, "keep me").unwrap();

    // Provide a procfs view under the test root.
    let proc_dir = root.dir.join("proc");
    let mut live_child: Option<std::process::Child> = None;
    let fake_pid_dir = proc_dir.join("999999");

    if fe_ulib::process::getuid() == 0 {
        // As root we can spawn a real child process owned by ada's UID and
        // point `<root>/proc` at the real `/proc`.
        use std::os::unix::process::CommandExt;
        std::os::unix::fs::symlink("/proc", &proc_dir).unwrap();
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .uid(ada.uid)
            .gid(ada.gid)
            .spawn()
            .unwrap();
        // Wait briefly until the child's status reflects ada's UID.
        let status_path = format!("/proc/{}/status", child.id());
        let expected = format!("Uid:\t{}", ada.uid);
        for _ in 0..50 {
            if fs::read_to_string(&status_path).is_ok_and(|s| s.contains(&expected)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        live_child = Some(child);
    } else {
        fs::create_dir_all(&fake_pid_dir).unwrap();
        fs::write(
            fake_pid_dir.join("status"),
            format!(
                "Name:\tsleep\nState:\tS (sleeping)\nUid:\t{0}\t{0}\t{0}\t{0}\n",
                ada.uid
            ),
        )
        .unwrap();
    }

    let force_remove = Removal {
        home: true,
        force: true,
    };
    let res = root.db.remove_user("ada", force_remove);
    if let Some(mut child) = live_child {
        let _ = child.kill();
        let _ = child.wait();
    } else {
        let _ = fs::remove_dir_all(&fake_pid_dir);
    }

    assert_eq!(res, Err(Error::InUse));
    assert!(root.db.user("ada").unwrap().is_some());
    assert_eq!(fs::read_to_string(&note).unwrap(), "keep me");

    // Once no live processes remain for ada, `userdel -r -f` succeeds.
    root.db.remove_user("ada", force_remove).unwrap();
    assert!(root.db.user("ada").unwrap().is_none());
    assert!(!root.dir.join("home/ada").exists());
}

#[test]
fn removing_home_with_symlink_traps_never_deletes_outside_targets() {
    let root = Root::initialised("remove-symlink-trap");
    let _ada = root.add("ada");
    let outside_dir = root.dir.join("outside_secret");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_nested = outside_dir.join("keep.txt");
    fs::write(&outside_nested, "must survive").unwrap();
    let outside_file = root.dir.join("outside_file.txt");
    fs::write(&outside_file, "also survive").unwrap();

    // Plant symlink traps pointing outside the home directory.
    let nested = root.dir.join("home/ada/sub");
    fs::create_dir_all(&nested).unwrap();
    std::os::unix::fs::symlink(&outside_dir, root.dir.join("home/ada/escape_dir")).unwrap();
    std::os::unix::fs::symlink(&outside_file, nested.join("escape_file")).unwrap();
    std::os::unix::fs::symlink("../..", nested.join("escape_parent")).unwrap();

    root.db
        .remove_user(
            "ada",
            Removal {
                home: true,
                force: true,
            },
        )
        .unwrap();

    assert!(!root.dir.join("home/ada").exists());
    assert_eq!(fs::read_to_string(&outside_nested).unwrap(), "must survive");
    assert_eq!(fs::read_to_string(&outside_file).unwrap(), "also survive");

    // If `/home` itself is replaced by a symlink, removal refuses with Insecure.
    let root2 = Root::initialised("remove-symlink-parent");
    let _bob = root2.add("bob");
    let decoy = root2.dir.join("decoy_home");
    fs::rename(root2.dir.join("home"), &decoy).unwrap();
    std::os::unix::fs::symlink(&decoy, root2.dir.join("home")).unwrap();
    assert_eq!(
        root2.db.remove_user(
            "bob",
            Removal {
                home: true,
                force: true,
            },
        ),
        Err(Error::Insecure)
    );
    assert!(decoy.join("bob").exists());
}

#[test]
fn existing_root_owned_home_is_repaired_and_symlink_is_refused() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let root = Root::initialised("repair-home");
    let home = root.dir.join("home/ada");
    fs::create_dir_all(home.join(".config")).unwrap();
    fs::write(home.join(".config/pref"), "kept").unwrap();
    // Simulate a power cut after `mkdir` left `home/ada` with default 0755 mode
    // (and root ownership when running as root).
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();

    let added = root.db.add_user(&NewUser::new("ada")).unwrap();
    assert_eq!(added.home, Some(HomeStatus::Existed));
    assert_eq!(root.text("home/ada/.config/pref"), "kept");

    let home_meta = fs::symlink_metadata(&home).unwrap();
    assert_eq!(home_meta.mode() & 0o7777, 0o700);
    if fe_ulib::process::getuid() == 0 {
        assert_eq!(home_meta.uid(), added.user.uid);
        assert_eq!(home_meta.gid(), added.user.gid);
        let nested_meta = fs::symlink_metadata(home.join(".config/pref")).unwrap();
        assert_eq!(nested_meta.uid(), added.user.uid);
        assert_eq!(nested_meta.gid(), added.user.gid);
    }

    // An existing symlink at `/home/<user>` must be refused, leaving its target untouched.
    let outside = root.dir.join("outside_target");
    fs::create_dir_all(&outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&outside, root.dir.join("home/evil")).unwrap();

    assert_eq!(
        root.db.add_user(&NewUser::new("evil")).err(),
        Some(Error::Insecure)
    );
    assert!(root.db.user("evil").unwrap().is_none());
    let outside_meta = fs::symlink_metadata(&outside).unwrap();
    assert_eq!(outside_meta.mode() & 0o7777, 0o755);
    if fe_ulib::process::getuid() == 0 {
        assert_eq!(outside_meta.uid(), 0);
    }
}

#[test]
fn existing_home_with_hardlink_is_refused() {
    let root = Root::initialised("repair-hardlink");
    let outside = root.dir.join("outside_secret.txt");
    fs::write(&outside, "root secret").unwrap();
    let home = root.dir.join("home/ada");
    fs::create_dir_all(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
    fs::hard_link(&outside, home.join("trap_link")).unwrap();

    let res = root.db.add_user(&NewUser {
        uid: Some(2000),
        ..NewUser::new("ada")
    });
    assert_eq!(res.err(), Some(Error::Insecure));
    assert!(root.db.user("ada").unwrap().is_none());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "root secret");
    if fe_ulib::process::getuid() == 0 {
        assert_eq!(fs::symlink_metadata(&outside).unwrap().uid(), 0);
    }
}

#[test]
fn remove_user_in_use_leaves_database_files_unchanged() {
    let root = Root::initialised("remove-inuse-atomic");
    let ada = root.add("ada");
    let _bob = root.add("bob");
    let note = root.dir.join("home/ada/note.txt");
    fs::write(&note, "keep").unwrap();

    // Simulate a setuid-root process whose real UID is ada while effective UID is 0.
    let fake_proc = root.dir.join("proc/777777");
    fs::create_dir_all(&fake_proc).unwrap();
    fs::write(
        fake_proc.join("status"),
        format!(
            "Name:\tsudo\nState:\tS (sleeping)\nUid:\t{}\t0\t0\t0\n",
            ada.uid
        ),
    )
    .unwrap();

    let before = (
        root.text("etc/passwd"),
        root.text("etc/shadow"),
        root.text("etc/group"),
    );

    for force in [false, true] {
        let res = root.db.remove_user("ada", Removal { home: true, force });
        assert_eq!(res, Err(Error::InUse));
        assert_eq!(
            (
                root.text("etc/passwd"),
                root.text("etc/shadow"),
                root.text("etc/group"),
            ),
            before
        );
        assert_eq!(fs::read_to_string(&note).unwrap(), "keep");
    }

    // A zombie process with ada's real UID must not block removal.
    fs::write(
        fake_proc.join("status"),
        format!(
            "Name:\tsudo\nState:\tZ (zombie)\nUid:\t{}\t0\t0\t0\n",
            ada.uid
        ),
    )
    .unwrap();
    root.db
        .remove_user(
            "ada",
            Removal {
                home: true,
                force: false,
            },
        )
        .unwrap();
    assert!(root.db.user("ada").unwrap().is_none());
    assert!(!root.dir.join("home/ada").exists());
}

#[test]
fn removing_home_with_readonly_subdirs_and_symlinks_succeeds() {
    let root = Root::initialised("remove-ro-subdir");
    let _ada = root.add("ada");
    let outside = root.dir.join("outside.txt");
    fs::write(&outside, "intact").unwrap();

    let ro_dir = root.dir.join("home/ada/locked_dir");
    fs::create_dir_all(&ro_dir).unwrap();
    fs::write(ro_dir.join("inner.txt"), "remove me").unwrap();
    std::os::unix::fs::symlink(&outside, ro_dir.join("escape")).unwrap();
    // Make the subdirectory read-only (0500) so unlinking inside requires
    // fd-pinned fchmod(0700) before descending.
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();

    root.db
        .remove_user(
            "ada",
            Removal {
                home: true,
                force: true,
            },
        )
        .unwrap();

    assert!(!root.dir.join("home/ada").exists());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "intact");
}

#[test]
fn session_falls_back_to_root_when_ancestor_is_0700() {
    let root = Root::initialised("session-ancestor-0700");
    let locked = root.dir.join("locked_parent");
    let nested = locked.join("sysroot");
    fs::create_dir_all(&nested).unwrap();
    let db = Database::at(nested.to_str().unwrap());
    db.init().unwrap();
    let ada = db
        .add_user(&NewUser {
            uid: Some(2000),
            ..NewUser::new("ada")
        })
        .unwrap()
        .user;
    let ada_home = nested.join("home/ada");
    // Leaf directory itself is traversable by everyone, while an ancestor is 0700.
    fs::set_permissions(&ada_home, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();

    let session = db.session(&ada, None).unwrap();
    assert_eq!(session.directory(), "/");

    // Once the ancestor grants execute permission, the home directory is usable.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let usable = db.session(&ada, None).unwrap();
    assert_eq!(usable.directory(), ada_home.to_str().unwrap());
}

#[test]
fn reserved_usernames_are_rejected_before_init() {
    let root = Root::new("reserved-before-init");
    fs::create_dir_all(root.file("etc")).unwrap();
    fs::create_dir_all(root.file("home")).unwrap();
    let reference =
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
    for name in ["root", "admin", "video"] {
        assert_eq!(
            root.db.add_user(&NewUser::new(name)).err(),
            Some(Error::InvalidName),
            "add_user({name})"
        );
        assert_eq!(
            root.db
                .add_user_with_hash(&NewUser::new(name), reference)
                .err(),
            Some(Error::InvalidName),
            "add_user_with_hash({name})"
        );
    }
    assert!(root.db.users().unwrap().is_empty());
    assert!(root.db.groups().unwrap().is_empty());
}

#[test]
fn removing_home_with_non_utf8_entries_succeeds() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = Root::initialised("remove-non-utf8");
    let _ada = root.add("ada");
    let home = root.dir.join("home/ada");
    let outside = root.dir.join("outside_keep.txt");
    fs::write(&outside, "keep me").unwrap();

    let bad_file = home.join(OsStr::from_bytes(b"bad\xff\xfe.txt"));
    fs::write(&bad_file, "junk").unwrap();
    let bad_dir = home.join(OsStr::from_bytes(b"dir\x80\xff"));
    fs::create_dir(&bad_dir).unwrap();
    fs::write(bad_dir.join(OsStr::from_bytes(b"inner\xc3\x28")), "junk").unwrap();
    symlink(&outside, bad_dir.join(OsStr::from_bytes(b"escape\xff"))).unwrap();

    root.db
        .remove_user(
            "ada",
            Removal {
                home: true,
                force: true,
            },
        )
        .unwrap();

    assert!(!home.exists());
    let left: Vec<_> = fs::read_dir(root.file("home")).unwrap().collect();
    assert!(left.is_empty(), "leftover entries under /home: {left:?}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "keep me");
}

#[test]
fn reserved_groups_and_uid_zero_are_rejected_before_init() {
    let root = Root::new("reserved-groups-uid0-before-init");
    fs::create_dir_all(root.file("etc")).unwrap();
    fs::create_dir_all(root.file("home")).unwrap();
    let reference =
        "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";

    for name in ["root", "admin", "video"] {
        assert_eq!(
            root.db.add_group(name, None).err(),
            Some(Error::InvalidName),
            "add_group({name}, None)"
        );
    }
    for gid in [0, fe_users::GID_ADMIN, fe_users::GID_VIDEO] {
        assert_eq!(
            root.db.add_group("custom", Some(gid)).err(),
            Some(Error::Exists),
            "add_group(custom, Some({gid}))"
        );
    }
    assert_eq!(
        root.db
            .add_user(&NewUser {
                uid: Some(0),
                ..NewUser::new("mallory")
            })
            .err(),
        Some(Error::Exists),
        "add_user with uid 0 before init"
    );
    assert_eq!(
        root.db
            .add_user_with_hash(
                &NewUser {
                    uid: Some(0),
                    ..NewUser::new("mallory")
                },
                reference
            )
            .err(),
        Some(Error::Exists),
        "add_user_with_hash with uid 0 before init"
    );

    assert!(root.db.users().unwrap().is_empty());
    assert!(root.db.groups().unwrap().is_empty());
}
