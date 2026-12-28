use super::*;
use crate::time::Duration;

/// A directory of its own that is removed again.
pub(crate) struct Scratch(String);

impl Scratch {
    pub(crate) fn new(label: &str) -> Scratch {
        let base = std::env::var("CARGO_TARGET_DIR").map_or("/tmp".into(), |d| d + "/tmp");
        let dir = alloc::format!("{base}/ulib-{label}-{:x}", crate::rand::u64());
        create_dir_all(&dir).unwrap();
        Scratch(canonicalize(&dir).unwrap())
    }
    pub(crate) fn at(&self, name: &str) -> String {
        path::join(&self.0, name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = remove_dir_all(&self.0);
    }
}

#[test]
fn write_read_seek_and_truncate() {
    let dir = Scratch::new("rw");
    let file = dir.at("f");
    write(&file, "hello world").unwrap();
    assert_eq!(read_to_string(&file).unwrap(), "hello world");

    let mut f = File::options().read(true).write(true).open(&file).unwrap();
    assert_eq!(f.seek(SeekFrom::End(-5)), Ok(6));
    f.write_all(b"there").unwrap();
    f.rewind().unwrap();
    let mut text = String::new();
    f.read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello there");
    let mut four = [0; 4];
    assert_eq!(f.read_at(&mut four, 2), Ok(4));
    assert_eq!(&four, b"llo ");
    assert_eq!(f.stream_position(), Ok(11));
    f.set_len(5).unwrap();
    assert_eq!(f.metadata().unwrap().len(), 5);
    f.sync_all().unwrap();

    let mut a = File::options().append(true).open(&file).unwrap();
    a.rewind().unwrap();
    a.write_all(b"!").unwrap();
    assert_eq!(read(&file).unwrap(), b"hello!");
}

#[test]
fn open_options_refuse_what_std_refuses() {
    let dir = Scratch::new("opts");
    let p = dir.at("x");
    let einval = |o: &OpenOptions| assert_eq!(o.open(&p).err(), Some(Errno::EINVAL));
    einval(&OpenOptions::new());
    einval(OpenOptions::new().read(true).create(true));
    einval(OpenOptions::new().read(true).truncate(true));
    einval(OpenOptions::new().append(true).truncate(true));
    assert_eq!(File::open(&p).err(), Some(Errno::ENOENT));
    File::create_new(&p).unwrap();
    assert_eq!(File::create_new(&p).err(), Some(Errno::EEXIST));
    assert_eq!(File::open("a\0b").err(), Some(Errno::EINVAL));
}

#[test]
fn metadata_links_and_times() {
    let dir = Scratch::new("meta");
    let file = dir.at("f");
    let link = dir.at("l");
    write(&file, "abc").unwrap();
    symlink("f", &link).unwrap();
    assert!(metadata(&link).unwrap().is_file());
    assert!(symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(read_link(&link).unwrap(), "f");

    hard_link(&file, &dir.at("h")).unwrap();
    assert_eq!(metadata(&file).unwrap().nlink(), 2);

    set_permissions(&file, Permissions::from_mode(0o400)).unwrap();
    let m = metadata(&file).unwrap();
    assert_eq!(m.mode(), 0o400);
    assert!(m.permissions().readonly());

    let when = SystemTime::from_unix_nanos(1_000_000_000_123_456_789);
    set_times(&file, None, Some(when)).unwrap();
    assert_eq!(metadata(&file).unwrap().modified().unwrap(), when);
    set_times(&file, Some(when + Duration::from_secs(1)), None).unwrap();
    let m = metadata(&file).unwrap();
    assert_eq!(m.modified().unwrap(), when);
    assert_eq!(m.accessed().unwrap(), when + Duration::from_secs(1));

    chown(&file, None, None).unwrap();
    let fs = statfs(&dir.at("")).unwrap();
    assert!(fs.total_bytes >= fs.free_bytes && fs.block_size > 0);
}

#[test]
fn directories_list_and_remove_without_following_links() {
    let dir = Scratch::new("tree");
    let outside = dir.at("outside");
    create_dir(&outside).unwrap();
    write(&path::join(&outside, "keep"), "1").unwrap();

    let tree = dir.at("tree");
    create_dir_all(&path::join(&tree, "a/b/c")).unwrap();
    create_dir_all(&path::join(&tree, "a/b/c")).unwrap();
    write(&path::join(&tree, "a/b/c/file"), "x").unwrap();
    write(&path::join(&tree, "a/top"), "y").unwrap();
    symlink(&outside, &path::join(&tree, "a/away")).unwrap();

    let mut names: Vec<String> = read_dir(&path::join(&tree, "a"))
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let kind = e.file_type().unwrap();
            alloc::format!(
                "{}{}{}",
                e.file_name(),
                if kind.is_dir() { "/" } else { "" },
                if kind.is_symlink() { "@" } else { "" }
            )
        })
        .collect();
    names.sort();
    assert_eq!(names, ["away@", "b/", "top"]);

    assert_eq!(remove_dir(&tree), Err(Errno::ENOTEMPTY));
    remove_dir_all(&tree).unwrap();
    assert!(!exists(&tree));
    assert!(exists(&path::join(&outside, "keep")), "followed a link");

    assert_eq!(
        create_dir_all(&path::join(&outside, "keep/no")),
        Err(Errno::ENOTDIR)
    );
    assert_eq!(read_dir(&dir.at("none")).err(), Some(Errno::ENOENT));
}

#[test]
fn atomic_write_keeps_mode_and_links() {
    let dir = Scratch::new("atomic");
    let file = dir.at("conf");
    write_atomic(&file, "one").unwrap();
    assert_eq!(metadata(&file).unwrap().mode(), 0o644);
    set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
    let before = metadata(&file).unwrap().ino();
    write_atomic(&file, "two").unwrap();
    let after = metadata(&file).unwrap();
    assert_eq!(after.mode(), 0o640);
    assert_ne!(after.ino(), before, "not a new file");
    assert_eq!(read_to_string(&file).unwrap(), "two");

    symlink("conf", &dir.at("link")).unwrap();
    write_atomic_mode(&dir.at("link"), "three", 0o600).unwrap();
    assert!(symlink_metadata(&dir.at("link")).unwrap().is_symlink());
    assert_eq!(read_to_string(&file).unwrap(), "three");
    assert_eq!(metadata(&file).unwrap().mode(), 0o600);

    // A name of the greatest length still leaves room for the temporary one.
    let long = dir.at(&"n".repeat(NAME_MAX));
    write_atomic(&long, "x").unwrap();

    assert_eq!(write_atomic(&dir.at(""), "no"), Err(Errno::EISDIR));
    assert_eq!(write_atomic(&dir.at("missing/f"), "no"), Err(Errno::ENOENT));
    let left: Vec<String> = read_dir(&dir.at(""))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "temporary files left: {left:?}");
}

#[test]
fn copy_keeps_contents_and_mode_and_spares_the_source() {
    let dir = Scratch::new("copy");
    let from = dir.at("from");
    let to = dir.at("to");
    write(&from, "data").unwrap();
    set_permissions(&from, Permissions::from_mode(0o750)).unwrap();
    assert_eq!(copy(&from, &to), Ok(4));
    assert_eq!(metadata(&to).unwrap().mode(), 0o750);
    assert_eq!(read_to_string(&to).unwrap(), "data");

    assert_eq!(copy(&from, &from), Err(Errno::EINVAL));
    hard_link(&from, &dir.at("same")).unwrap();
    assert_eq!(copy(&from, &dir.at("same")), Err(Errno::EINVAL));
    assert_eq!(read_to_string(&from).unwrap(), "data");
    assert_eq!(copy(&dir.at(""), &to), Err(Errno::EISDIR));
    assert_eq!(copy(&from, "/dev/null"), Ok(4));

    rename(&to, &dir.at("renamed")).unwrap();
    assert!(!exists(&to) && try_exists(&dir.at("renamed")) == Ok(true));
}

#[test]
fn canonicalize_resolves_links_and_dots() {
    let dir = Scratch::new("canon");
    create_dir_all(&dir.at("real/sub")).unwrap();
    write(&dir.at("real/sub/f"), "").unwrap();
    symlink("real", &dir.at("rel")).unwrap();
    symlink(&dir.at("rel/sub"), &dir.at("abs")).unwrap();
    let expected = dir.at("real/sub/f");
    assert_eq!(canonicalize(&dir.at("abs/f")).unwrap(), expected);
    assert_eq!(canonicalize(&dir.at("abs/../sub/./f")).unwrap(), expected);
    assert_eq!(canonicalize("/..").unwrap(), "/");
    assert_eq!(canonicalize(&dir.at("abs/f/")), Err(Errno::ENOTDIR));
    assert_eq!(canonicalize(&dir.at("abs/none")), Err(Errno::ENOENT));
    symlink("loop", &dir.at("loop")).unwrap();
    assert_eq!(canonicalize(&dir.at("loop")), Err(Errno::ELOOP));
    assert_eq!(write_atomic(&dir.at("loop"), ""), Err(Errno::ELOOP));
}

#[test]
fn changes_to_the_machine_are_refused_on_the_laptop() {
    assert_eq!(mount("", "/mnt", "tmpfs", 0), Err(Errno::EPERM));
    assert_eq!(umount("/"), Err(Errno::EPERM));
}
