//! Disks with partitions, and the file systems on them. Writes only to partitions whose volume label
//! or contents say that they belong to a test, see `kernel/tools/disk.sh`.

use crate::{Check, check, ok};
use fe_abi::Errno;
use fe_ulib::prelude::*;
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{fs, thread};

/// Partitions with this ending, on every disk. Waits a little, disks take a moment to appear.
fn partitions(end: &str) -> Result<Vec<String>, Errno> {
    let start = Instant::now();
    loop {
        let mut found = Vec::new();
        for e in fs::read_dir("/dev")? {
            let name = e?.file_name();
            if name.ends_with(end) {
                found.push(format!("/dev/{name}"));
            }
        }
        if !found.is_empty() || start.elapsed() > Duration::from_secs(10) {
            return Ok(found);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Contents that differ from block to block.
pub(crate) fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn names(dir: &str) -> Result<Vec<String>, Errno> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir)? {
        v.push(e?.file_name());
    }
    v.sort();
    Ok(v)
}

fn remove_old(dir: &str) -> Check {
    if fs::exists(dir) {
        ok!(fs::remove_dir_all(dir));
    }
    Ok(())
}

pub(crate) fn exercise(device: &str, kind: &str, place: &str) -> Check {
    ok!(fs::create_dir_all(place));
    ok!(fs::mount(device, place, kind, 0));
    // One mount at a time, and nobody writes behind its back.
    let second = fs::mount(device, place, kind, 0);
    check!(second == Err(Errno::EBUSY), "second mount: {second:?}");
    let raw = fs::OpenOptions::new()
        .write(true)
        .open(device)
        .and_then(|mut f| f.write(&[0; 512]));
    check!(raw == Err(Errno::EBUSY), "raw write: {raw:?}");

    let dir = format!("{place}/ktest directory");
    remove_old(&dir)?;
    ok!(fs::create_dir(&dir));
    let big = pattern(1_300_001, 1);
    let small = pattern(77, 2);
    ok!(fs::write(
        &format!("{dir}/A big file with a long name.bin"),
        &big
    ));
    ok!(fs::write(&format!("{dir}/small"), &small));
    for i in 0..60 {
        ok!(fs::write(
            &format!("{dir}/file {i}"),
            format!("contents {i}\n")
        ));
    }
    for i in (0..60).step_by(2) {
        ok!(fs::remove_file(&format!("{dir}/file {i}")));
    }
    ok!(fs::rename(
        &format!("{dir}/small"),
        &format!("{dir}/renamed")
    ));
    // Changes in the middle and at the end.
    let mut f = ok!(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&format!("{dir}/file 1")));
    ok!(f.write_at(b"CONT", 0));
    ok!(f.set_len(5));
    ok!(f.write_at(b"!", 9000));
    let mut text = String::new();
    ok!(f.read_to_string(&mut text));
    check!(text.len() == 9001 && text.starts_with("CONTe\0") && text.ends_with("\0!"));
    drop(f);
    // A file that is deleted while it is open can still be read.
    let mut gone = ok!(fs::File::open(&format!("{dir}/file 3")));
    ok!(fs::remove_file(&format!("{dir}/file 3")));
    let mut text = String::new();
    ok!(gone.read_to_string(&mut text));
    check!(text == "contents 3\n");
    check!(
        fs::umount(place) == Err(Errno::EBUSY),
        "unmounted with an open file"
    );
    drop(gone);
    if kind == "ext2" {
        ok!(fs::symlink("renamed", &format!("{dir}/link")));
        ok!(fs::hard_link(
            &format!("{dir}/renamed"),
            &format!("{dir}/hard")
        ));
        ok!(fs::set_permissions(
            &format!("{dir}/hard"),
            fs::Permissions::from_mode(0o640)
        ));
        ok!(fs::chown(&format!("{dir}/hard"), Some(1000), Some(1001)));
    }
    ok!(fs::umount(place));
    check!(!fs::exists(&dir));

    // Everything must come from the disk now.
    ok!(fs::mount(device, place, kind, 1));
    let list = ok!(names(&dir));
    let expected = 2 + 29 + if kind == "ext2" { 2 } else { 0 };
    check!(list.len() == expected, "{} names: {list:?}", list.len());
    check!(ok!(fs::read(&format!("{dir}/A big file with a long name.bin"))) == big);
    check!(ok!(fs::read(&format!("{dir}/renamed"))) == small);
    check!(ok!(fs::read_to_string(&format!("{dir}/file 59"))) == "contents 59\n");
    check!(ok!(fs::metadata(&format!("{dir}/file 1"))).len() == 9001);
    if kind == "ext2" {
        let m = ok!(fs::metadata(&format!("{dir}/link")));
        check!((m.mode() & 0o7777, m.uid(), m.gid(), m.nlink()) == (0o640, 1000, 1001, 2));
        check!(ok!(fs::read_link(&format!("{dir}/link"))) == "renamed");
    }
    let r = fs::write(&format!("{dir}/new"), b"x");
    check!(r == Err(Errno::EROFS), "write to a read only mount: {r:?}");
    let s = ok!(fs::statfs(place));
    check!(s.total_bytes > 0 && s.free_bytes < s.total_bytes);
    ok!(fs::umount(place));
    Ok(())
}

/// How fast blocks come from the disk. They must not have been read before.
pub(crate) fn raw_rate(device: &str) -> Check {
    let f = ok!(fs::File::open(device));
    let size = ok!(f.metadata()).len();
    const PART: usize = 256 << 10;
    let mut data = vec![0; PART];
    let count = 8;
    let start = Instant::now();
    for i in 0..count {
        let n = ok!(f.read_at(&mut data, size / 2 + (i * PART) as u64));
        check!(n == PART, "{n}");
    }
    let rate = (count * PART) as f64 / 1e6 / start.elapsed().as_secs_f64();
    println!("  {device}: {rate:.1} MB/s from the disk itself");
    Ok(())
}

/// How fast a file goes to the disk and comes back from the cache.
pub(crate) fn rates(device: &str, kind: &str, place: &str) -> Check {
    ok!(fs::mount(device, place, kind, 0));
    let file = format!("{place}/ktest directory/speed");
    let data = pattern(8 << 20, 3);
    let rate = |start: Instant| data.len() as f64 / 1e6 / start.elapsed().as_secs_f64();
    let start = Instant::now();
    let mut f = ok!(fs::File::create(&file));
    ok!(f.write_all(&data));
    ok!(f.sync_all());
    let write = rate(start);
    drop(f);
    ok!(fs::umount(place));
    ok!(fs::mount(device, place, kind, 0));
    let start = Instant::now();
    let back = ok!(fs::read(&file));
    let read = rate(start);
    check!(back == data);
    ok!(fs::remove_file(&file));
    ok!(fs::umount(place));
    println!("  {device} as {kind}: write {write:.1} MB/s, read from the cache {read:.1} MB/s");
    Ok(())
}

fn every(end: &str, kind: &str) -> Check {
    let mut tested = 0;
    println!();
    for device in ok!(partitions(end)) {
        let place = format!("/tmp/{kind}");
        exercise(&device, kind, &place).map_err(|e| format!("{device}: {e}"))?;
        rates(&device, kind, &place).map_err(|e| format!("{device}: {e}"))?;
        raw_rate(&device)?;
        tested += 1;
    }
    print!("{}", ok!(fs::read_to_string("/proc/disks")));
    if tested == 0 {
        println!("  no such partition, nothing was tested");
    }
    Ok(())
}

pub fn fat() -> Check {
    every("p1", "fat")
}

pub fn ext2() -> Check {
    every("p2", "ext2")
}
