//! Unit and integration tests for `files::ops` data safety, Trash, and conflict handling.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use files::ops::{
    ConflictChoice, OpManager, copy_entry_verified, copy_file_verified, create_empty_file,
    create_folder, delete_from_trash, empty_trash, explain_errno, is_same_or_descendant,
    list_trash, move_entry_safe, move_to_trash, percent_decode, percent_encode_path,
    remove_entry_recursive, rename_entry, restore_from_trash, set_entry_mode, validate_entry_name,
};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ferrite_files_ops_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        TempDir { path: dir }
    }

    fn p(&self, rel: &str) -> String {
        self.path.join(rel).to_string_lossy().into_owned()
    }

    fn root(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn wait_op_idle(mgr: &OpManager, timeout: Duration) -> files::OpProgress {
    let start = Instant::now();
    loop {
        let snap = mgr.snapshot();
        if !snap.running {
            return snap;
        }
        assert!(
            start.elapsed() < timeout,
            "OpManager did not finish within {timeout:?}: {snap:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_op_conflict(mgr: &OpManager, timeout: Duration) -> files::OpProgress {
    let start = Instant::now();
    loop {
        let snap = mgr.snapshot();
        if snap.conflict.is_some() {
            return snap;
        }
        assert!(
            start.elapsed() < timeout,
            "Expected conflict prompt within {timeout:?}: {snap:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn copy_file_verified_preserves_bytes_mode_and_mtime() {
    let td = TempDir::new("copy_verify");
    let src = td.p("source.bin");
    let dst = td.p("copied.bin");

    let payload: Vec<u8> = (0..150_000).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
    fs::write(&src, &payload).expect("write src");
    set_entry_mode(&src, 0o751).expect("chmod src");

    let cancel = AtomicBool::new(false);
    let mut reported = 0u64;
    let copied = copy_file_verified(&src, &dst, &cancel, &mut |n| reported += n)
        .expect("copy_file_verified");
    assert_eq!(copied, payload.len() as u64);
    assert_eq!(reported, payload.len() as u64);
    assert_eq!(fs::read(&dst).expect("read dst"), payload);

    let mode = fs::metadata(&dst).expect("meta dst").permissions().mode() & 0o777;
    assert_eq!(mode, 0o751, "copied file must preserve mode bits");

    let src_mtime = fe_ulib::fs::metadata(&src).unwrap().modified().unwrap();
    let dst_mtime = fe_ulib::fs::metadata(&dst).unwrap().modified().unwrap();
    assert_eq!(src_mtime, dst_mtime, "copied file must preserve mtime");
}

#[test]
fn copy_and_move_directory_tree_preserves_symlinks_without_following() {
    let td = TempDir::new("tree_symlink");
    let tree = td.p("src_tree");
    let sub = format!("{tree}/nested");
    fs::create_dir_all(&sub).expect("mkdir sub");
    fs::write(format!("{sub}/note.txt"), b"hello ferrite").expect("write note");
    std::os::unix::fs::symlink("nested/note.txt", format!("{tree}/link_note")).expect("symlink");
    std::os::unix::fs::symlink("/nonexistent/dangling", format!("{tree}/broken_link"))
        .expect("broken symlink");

    let dst_copy = td.p("copied_tree");
    let cancel = AtomicBool::new(false);
    let mut bytes = 0u64;
    copy_entry_verified(&tree, &dst_copy, &cancel, &mut |n| bytes += n, &mut |_| {})
        .expect("copy tree");
    assert_eq!(
        fs::read_to_string(format!("{dst_copy}/nested/note.txt")).unwrap(),
        "hello ferrite"
    );
    assert!(
        fs::symlink_metadata(format!("{dst_copy}/link_note"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(format!("{dst_copy}/link_note"))
            .unwrap()
            .to_string_lossy(),
        "nested/note.txt"
    );
    assert!(
        fs::symlink_metadata(format!("{dst_copy}/broken_link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Move copied tree to a new location and verify source disappears cleanly.
    let dst_moved = td.p("moved_tree");
    move_entry_safe(
        &dst_copy,
        &dst_moved,
        false,
        &cancel,
        &mut |_| {},
        &mut |_| {},
    )
    .expect("move tree");
    assert!(!Path::new(&dst_copy).exists());
    assert_eq!(
        fs::read_to_string(format!("{dst_moved}/nested/note.txt")).unwrap(),
        "hello ferrite"
    );

    // Recursive removal deletes symlinks and nested dirs safely.
    remove_entry_recursive(&dst_moved, &cancel).expect("remove tree");
    assert!(!Path::new(&dst_moved).exists());
}

#[test]
fn move_replace_overwrites_safely_without_losing_data() {
    let td = TempDir::new("move_replace");
    let a = td.p("a.txt");
    let b = td.p("b.txt");
    fs::write(&a, b"new content").unwrap();
    fs::write(&b, b"old content").unwrap();

    let cancel = AtomicBool::new(false);
    // Without replace_existing it must refuse and preserve both files.
    assert!(move_entry_safe(&a, &b, false, &cancel, &mut |_| {}, &mut |_| {}).is_err());
    assert_eq!(fs::read_to_string(&a).unwrap(), "new content");
    assert_eq!(fs::read_to_string(&b).unwrap(), "old content");

    // With replace_existing it atomically replaces destination.
    move_entry_safe(&a, &b, true, &cancel, &mut |_| {}, &mut |_| {}).expect("replace move");
    assert!(!Path::new(&a).exists());
    assert_eq!(fs::read_to_string(&b).unwrap(), "new content");
}

#[test]
fn trash_xdg_layout_percent_encoding_restore_delete_and_empty() {
    let td = TempDir::new("trash_xdg");
    let trash_root = td.p("Trash");
    let work = td.p("work");
    fs::create_dir_all(&work).unwrap();

    let spaced = format!("{work}/my report 2026.txt");
    fs::write(&spaced, b"quarterly data").unwrap();

    let cancel = AtomicBool::new(false);
    let trashed = move_to_trash(&spaced, &trash_root, &cancel, &mut |_| {}, &mut |_| {})
        .expect("move_to_trash");
    assert!(!Path::new(&spaced).exists());
    assert!(Path::new(&trashed.trashed_path).exists());
    assert_eq!(trashed.original_path.as_deref(), Some(spaced.as_str()));
    assert!(trashed.deletion_date.is_some());

    // Verify XDG Trash/info/*.trashinfo file format and percent-encoding roundtrip.
    let info_file = format!("{trash_root}/info/{}.trashinfo", trashed.trash_name);
    let info_txt = fs::read_to_string(&info_file).expect("read trashinfo");
    assert!(info_txt.starts_with("[Trash Info]\n"));
    assert!(info_txt.contains("Path="));
    assert!(info_txt.contains("%20"));
    assert!(info_txt.contains("DeletionDate="));

    let enc = percent_encode_path("/home/user/My File #1%.txt");
    assert_eq!(percent_decode(&enc), "/home/user/My File #1%.txt");

    let listed = list_trash(&trash_root).expect("list_trash");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].trash_name, trashed.trash_name);

    // Restore back to exact original path.
    let restored = restore_from_trash(
        &trash_root,
        &trashed.trash_name,
        &work,
        ConflictChoice::Replace,
        &cancel,
        &mut |_| {},
        &mut |_| {},
    )
    .expect("restore_from_trash");
    assert_eq!(restored, Some(spaced.clone()));
    assert_eq!(fs::read_to_string(&spaced).unwrap(), "quarterly data");
    assert!(list_trash(&trash_root).unwrap().is_empty());

    // Trash two files, delete one permanently, then empty the remaining one.
    let f1 = format!("{work}/one.txt");
    let f2 = format!("{work}/two.txt");
    fs::write(&f1, b"1").unwrap();
    fs::write(&f2, b"2").unwrap();
    let t1 = move_to_trash(&f1, &trash_root, &cancel, &mut |_| {}, &mut |_| {}).unwrap();
    let _t2 = move_to_trash(&f2, &trash_root, &cancel, &mut |_| {}, &mut |_| {}).unwrap();
    assert_eq!(list_trash(&trash_root).unwrap().len(), 2);

    delete_from_trash(&trash_root, &t1.trash_name, &cancel).expect("delete_from_trash");
    assert_eq!(list_trash(&trash_root).unwrap().len(), 1);

    let removed = empty_trash(&trash_root, &cancel).expect("empty_trash");
    assert_eq!(removed, 1);
    assert!(list_trash(&trash_root).unwrap().is_empty());
}

#[test]
fn create_rename_chmod_and_validation_rejects_bad_names() {
    let td = TempDir::new("basic_ops");
    let root = td.root();

    assert!(validate_entry_name("").is_err());
    assert!(validate_entry_name(".").is_err());
    assert!(validate_entry_name("..").is_err());
    assert!(validate_entry_name("a/b").is_err());
    assert!(validate_entry_name("good.txt").is_ok());

    assert!(is_same_or_descendant("/a/b", "/a/b"));
    assert!(is_same_or_descendant("/a/b", "/a/b/c"));
    assert!(!is_same_or_descendant("/a/b", "/a/bc"));

    let dir_p = create_folder(&root, "docs").expect("create_folder");
    assert!(Path::new(&dir_p).is_dir());
    let file_p = create_empty_file(&dir_p, "draft.md").expect("create_empty_file");
    assert!(Path::new(&file_p).is_file());

    let renamed = rename_entry(&dir_p, "draft.md", "final.md").expect("rename_entry");
    assert!(Path::new(&renamed).is_file());
    assert!(!Path::new(&file_p).exists());

    set_entry_mode(&renamed, 0o640).expect("chmod 640");
    let mode = fs::metadata(&renamed).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);

    assert!(explain_errno(fe_ulib::Errno::EACCES).contains("Permission"));
    assert!(explain_errno(fe_ulib::Errno::ENOSPC).contains("space"));
}

#[test]
fn op_manager_conflict_replace_keep_both_skip_and_apply_all() {
    let td = TempDir::new("op_conflicts");
    let src_dir = td.p("src");
    let dst_dir = td.p("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();

    fs::write(format!("{src_dir}/a.txt"), b"from_src_a").unwrap();
    fs::write(format!("{src_dir}/b.txt"), b"from_src_b").unwrap();
    fs::write(format!("{src_dir}/c.txt"), b"from_src_c").unwrap();
    fs::write(format!("{dst_dir}/a.txt"), b"existing_a").unwrap();
    fs::write(format!("{dst_dir}/b.txt"), b"existing_b").unwrap();
    fs::write(format!("{dst_dir}/c.txt"), b"existing_c").unwrap();

    let mgr = OpManager::new(None);
    mgr.start_copy(
        vec![
            format!("{src_dir}/a.txt"),
            format!("{src_dir}/b.txt"),
            format!("{src_dir}/c.txt"),
        ],
        dst_dir.clone(),
    )
    .expect("start_copy");

    // 1st conflict (a.txt): Replace
    let c1 = wait_op_conflict(&mgr, Duration::from_secs(5));
    let id1 = c1.conflict.as_ref().unwrap().conflict_id;
    assert!(c1.conflict.as_ref().unwrap().dest_path.ends_with("a.txt"));
    // Stale conflict ID must be ignored without resolving the active prompt.
    mgr.resolve_conflict(id1.wrapping_add(999), ConflictChoice::Skip, true);
    assert!(mgr.snapshot().conflict.is_some());
    mgr.resolve_conflict(id1, ConflictChoice::Replace, false);

    // 2nd conflict (b.txt): Keep Both
    let c2 = wait_op_conflict(&mgr, Duration::from_secs(5));
    let id2 = c2.conflict.as_ref().unwrap().conflict_id;
    assert!(c2.conflict.as_ref().unwrap().dest_path.ends_with("b.txt"));
    mgr.resolve_conflict(id2, ConflictChoice::KeepBoth, false);

    // 3rd conflict (c.txt): Skip
    let c3 = wait_op_conflict(&mgr, Duration::from_secs(5));
    let id3 = c3.conflict.as_ref().unwrap().conflict_id;
    assert!(c3.conflict.as_ref().unwrap().dest_path.ends_with("c.txt"));
    mgr.resolve_conflict(id3, ConflictChoice::Skip, false);

    let done = wait_op_idle(&mgr, Duration::from_secs(5));
    assert!(done.succeeded, "copy job failed: {:?}", done.error);
    assert_eq!(
        fs::read_to_string(format!("{dst_dir}/a.txt")).unwrap(),
        "from_src_a"
    );
    assert_eq!(
        fs::read_to_string(format!("{dst_dir}/b.txt")).unwrap(),
        "existing_b"
    );
    assert_eq!(
        fs::read_to_string(format!("{dst_dir}/b (2).txt")).unwrap(),
        "from_src_b"
    );
    assert_eq!(
        fs::read_to_string(format!("{dst_dir}/c.txt")).unwrap(),
        "existing_c"
    );

    // Apply-to-all Skip across multiple conflicts completes with a single prompt.
    mgr.start_copy(
        vec![format!("{src_dir}/a.txt"), format!("{src_dir}/c.txt")],
        dst_dir.clone(),
    )
    .expect("start_copy apply_all");
    let c_all = wait_op_conflict(&mgr, Duration::from_secs(5));
    let id_all = c_all.conflict.as_ref().unwrap().conflict_id;
    mgr.resolve_conflict(id_all, ConflictChoice::Skip, true);
    let done2 = wait_op_idle(&mgr, Duration::from_secs(5));
    assert!(done2.succeeded);
}

#[test]
fn replace_failure_and_cancellation_preserve_existing_entries() {
    let td = TempDir::new("replace_safety");
    let src_file = td.p("incoming.txt");
    let dst_dir = td.p("target_dir");
    let dst_dir_child = format!("{dst_dir}/precious.txt");
    fs::write(&src_file, b"new-content").unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(&dst_dir_child, b"keep-me").unwrap();

    // Cancelled file-over-dir copy must leave existing directory intact.
    let pre_cancel = AtomicBool::new(true);
    let err = copy_entry_verified(&src_file, &dst_dir, &pre_cancel, &mut |_| {}, &mut |_| {});
    assert!(err.is_err());
    assert_eq!(fs::read(&dst_dir_child).unwrap(), b"keep-me");

    // Dir-over-file copy that cancels after reading children must restore the original file.
    let src_dir = td.p("src_dir");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(format!("{src_dir}/child.bin"), vec![0x5Au8; 128 * 1024]).unwrap();
    let dst_file = td.p("target_file.txt");
    fs::write(&dst_file, b"original-file").unwrap();

    let mid_cancel = AtomicBool::new(false);
    let err = copy_entry_verified(
        &src_dir,
        &dst_file,
        &mid_cancel,
        &mut |_| {
            mid_cancel.store(true, Ordering::Release);
        },
        &mut |_| {},
    );
    assert!(err.is_err());
    assert!(fs::symlink_metadata(&dst_file).unwrap().is_file());
    assert_eq!(fs::read(&dst_file).unwrap(), b"original-file");

    // Symlink-over-file and symlink-over-dir replacement must succeed atomically/safely.
    let link_src = td.p("sym_src");
    std::os::unix::fs::symlink("/some/target", &link_src).unwrap();
    let link_dst_file = td.p("sym_over_file");
    fs::write(&link_dst_file, b"old").unwrap();
    files::ops::copy_symlink_safe(&link_src, &link_dst_file, true).unwrap();
    assert_eq!(
        fs::read_link(&link_dst_file).unwrap(),
        Path::new("/some/target")
    );

    let link_dst_dir = td.p("sym_over_dir");
    fs::create_dir_all(format!("{link_dst_dir}/nested")).unwrap();
    files::ops::copy_symlink_safe(&link_src, &link_dst_dir, true).unwrap();
    assert_eq!(
        fs::read_link(&link_dst_dir).unwrap(),
        Path::new("/some/target")
    );
}

#[test]
fn trash_rejects_traversal_and_malicious_trashinfo_and_deletes_async() {
    let td = TempDir::new("trash_security");
    let trash_root = td.p("Trash");
    let fallback = td.p("fallback");
    fs::create_dir_all(&fallback).unwrap();
    let (files_dir, info_dir) = files::ops::ensure_trash_dirs(&trash_root).unwrap();

    // Outside file that a traversal attack tries to touch.
    let victim = td.p("victim.txt");
    fs::write(&victim, b"do-not-delete").unwrap();

    // Traversal trash_name must be rejected by both restore_from_trash and delete_from_trash.
    let cancel = AtomicBool::new(false);
    assert!(
        restore_from_trash(
            &trash_root,
            "../../victim.txt",
            &fallback,
            ConflictChoice::Replace,
            &cancel,
            &mut |_| {},
            &mut |_| {},
        )
        .is_err()
    );
    assert!(delete_from_trash(&trash_root, "../../victim.txt", &cancel).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"do-not-delete");

    // Malicious .trashinfo entries (traversal, NUL, missing header, inside trash_root) must be ignored
    // so restore falls back safely into `fallback`.
    let bad_self = format!("[Trash Info]\nPath={trash_root}/files/bad_self.txt\n");
    let bad_cases = [
        ("bad_dotdot.txt", "[Trash Info]\nPath=/tmp/../etc/passwd\n"),
        ("bad_nul.txt", "[Trash Info]\nPath=/tmp/evil%00name\n"),
        ("bad_rel.txt", "[Trash Info]\nPath=relative/path.txt\n"),
        ("bad_nohdr.txt", "Path=/tmp/untrusted.txt\n"),
        ("bad_self.txt", bad_self.as_str()),
    ];
    for (name, body) in bad_cases {
        fs::write(format!("{files_dir}/{name}"), b"payload").unwrap();
        fs::write(format!("{info_dir}/{name}.trashinfo"), body.as_bytes()).unwrap();
        let restored = restore_from_trash(
            &trash_root,
            name,
            &fallback,
            ConflictChoice::Replace,
            &cancel,
            &mut |_| {},
            &mut |_| {},
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored, format!("{fallback}/{name}"));
        assert_eq!(fs::read(&restored).unwrap(), b"payload");
    }

    // Rename must also reject traversal in old_name.
    assert!(rename_entry(&fallback, "../victim.txt", "renamed.txt").is_err());

    // Async OpManager::start_delete_from_trash must remove both file and .trashinfo off UI thread.
    let victim2 = td.p("trash_me.txt");
    fs::write(&victim2, b"gone-soon").unwrap();
    let entry = move_to_trash(&victim2, &trash_root, &cancel, &mut |_| {}, &mut |_| {}).unwrap();
    let mgr = OpManager::new(None);
    mgr.start_delete_from_trash(vec![entry.trash_name.clone()], trash_root.clone())
        .unwrap();
    let done = wait_op_idle(&mgr, Duration::from_secs(5));
    assert!(done.succeeded, "async trash delete failed: {done:?}");
    assert!(list_trash(&trash_root).unwrap().is_empty());
    mgr.shutdown_and_join();
}
