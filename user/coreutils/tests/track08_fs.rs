//! Track 8 integration and differential tests for coreutils filesystem and archive commands.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_coreutils")
}

struct TempDir {
    path: PathBuf,
    chmod_restore: Vec<PathBuf>,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ferrite-cu-t08-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self {
            path,
            chmod_restore: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn join(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }

    fn write(&self, rel: &str, data: &[u8]) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, data).expect("write test file");
        p
    }

    fn mkdir(&self, rel: &str) -> PathBuf {
        let p = self.path.join(rel);
        fs::create_dir_all(&p).expect("create subdir");
        p
    }

    fn lock_dir(&mut self, rel: &str) -> PathBuf {
        let p = self.mkdir(rel);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).expect("chmod 000");
        self.chmod_restore.push(p.clone());
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for p in &self.chmod_restore {
            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_cu(cmd: &str, args: &[&str], cwd: Option<&Path>, stdin_data: Option<&[u8]>) -> Output {
    let mut c = Command::new(bin());
    c.arg(cmd).args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn coreutils");
    if let Some(data) = stdin_data {
        let mut sin = child.stdin.take().expect("stdin handle");
        sin.write_all(data).expect("write stdin");
    }
    child.wait_with_output().expect("wait coreutils")
}

fn run_host(
    cmd: &str,
    args: &[&str],
    cwd: Option<&Path>,
    stdin_data: Option<&[u8]>,
) -> Option<Output> {
    let mut c = Command::new(cmd);
    c.args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    if stdin_data.is_some() {
        c.stdin(Stdio::piped());
    } else {
        c.stdin(Stdio::null());
    }
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().ok()?;
    if let Some(data) = stdin_data {
        let mut sin = child.stdin.take()?;
        sin.write_all(data).ok()?;
    }
    child.wait_with_output().ok()
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn is_root() -> bool {
    fe_ulib::process::getuid() == 0
}

fn tar_header(name: &str, typeflag: u8, size: usize, linkname: &str) -> [u8; 512] {
    let mut h = [0u8; 512];
    let nb = name.as_bytes();
    h[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    let sz = format!("{size:011o}\0");
    h[124..136].copy_from_slice(sz.as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[148..156].fill(b' ');
    h[156] = typeflag;
    let lb = linkname.as_bytes();
    h[157..157 + lb.len().min(100)].copy_from_slice(&lb[..lb.len().min(100)]);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(chk.as_bytes());
    h
}

fn build_raw_tar(entries: &[(&str, u8, &[u8], &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, tf, data, link) in entries {
        out.extend_from_slice(&tar_header(name, tf, data.len(), link));
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
    }
    out.resize(out.len() + 1024, 0);
    out
}

#[test]
fn all_track08_commands_support_help_without_disallowed_punctuation() {
    let cmds = [
        "ls", "cut", "paste", "fold", "fmt", "column", "tree", "find", "file", "tar", "gzip",
        "gunzip", "zcat", "sync", "dd", "truncate", "split",
    ];
    for cmd in cmds {
        let out = run_cu(cmd, &["--help"], None, None);
        assert!(
            out.status.success(),
            "{cmd} --help failed: {}",
            stderr_str(&out)
        );
        let text = stdout_str(&out);
        assert!(
            !text.trim().is_empty(),
            "{cmd} --help produced empty output"
        );
        assert!(!text.contains('\u{2014}'), "{cmd} --help contains em dash");
        assert!(
            !text.contains(';'),
            "{cmd} --help contains semicolon: {text}"
        );
    }
}

#[test]
fn ls_flags_natural_sort_symlinks_and_errors() {
    let mut tmp = TempDir::new("ls");
    tmp.write(".hidden", b"h");
    tmp.write("file2.txt", b"ab");
    tmp.write("file10.txt", b"abcdefghij");
    tmp.write("file1.txt", b"a");
    tmp.write("sub/nested.txt", b"hello");
    let exec_p = tmp.write("run.sh", b"#!/bin/sh\n");
    fs::set_permissions(&exec_p, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("file1.txt", tmp.join("good_link")).unwrap();
    symlink("does_not_exist", tmp.join("broken_link")).unwrap();

    // Default hides dotfiles and uses natural sort (file1, file2, file10).
    let out = run_cu("ls", &["-1"], Some(tmp.path()), None);
    assert!(out.status.success());
    let lines: Vec<String> = stdout_str(&out).lines().map(String::from).collect();
    assert!(!lines.contains(&".hidden".to_string()));
    let pos1 = lines.iter().position(|s| s == "file1.txt").unwrap();
    let pos2 = lines.iter().position(|s| s == "file2.txt").unwrap();
    let pos10 = lines.iter().position(|s| s == "file10.txt").unwrap();
    assert!(
        pos1 < pos2 && pos2 < pos10,
        "expected natural sort: {lines:?}"
    );

    // -A includes .hidden without . and ..
    let out_a_cap = run_cu("ls", &["-A", "-1"], Some(tmp.path()), None);
    assert!(out_a_cap.status.success());
    let lines_ac: Vec<String> = stdout_str(&out_a_cap).lines().map(String::from).collect();
    assert!(lines_ac.contains(&".hidden".to_string()));
    assert!(!lines_ac.contains(&".".to_string()));
    assert!(!lines_ac.contains(&"..".to_string()));

    // -a includes . and ..
    let out_a = run_cu("ls", &["-a", "-1"], Some(tmp.path()), None);
    let lines_a: Vec<String> = stdout_str(&out_a).lines().map(String::from).collect();
    assert!(lines_a.contains(&".".to_string()));
    assert!(lines_a.contains(&"..".to_string()));
    assert!(lines_a.contains(&".hidden".to_string()));

    // -l shows symlink target, -F classifies types, -h formats sizes, -i shows inodes.
    let out_l = run_cu("ls", &["-l", "-h", "-i", "-F"], Some(tmp.path()), None);
    assert!(out_l.status.success());
    let l_text = stdout_str(&out_l);
    assert!(
        l_text.contains("good_link@ -> file1.txt") || l_text.contains("good_link -> file1.txt")
    );
    assert!(l_text.contains("sub/"));
    assert!(l_text.contains("run.sh*"));

    // -S sorts largest first (file10.txt before file2.txt before file1.txt).
    let out_s = run_cu(
        "ls",
        &["-S", "-1", "file1.txt", "file2.txt", "file10.txt"],
        Some(tmp.path()),
        None,
    );
    assert!(out_s.status.success());
    assert_eq!(stdout_str(&out_s), "file10.txt\nfile2.txt\nfile1.txt\n");

    // -R recurses into subdirectories.
    let out_r = run_cu("ls", &["-R", "-1"], Some(tmp.path()), None);
    assert!(out_r.status.success());
    assert!(stdout_str(&out_r).contains("nested.txt"));

    // --color=always emits ANSI sequences and --color=never does not.
    let out_col = run_cu("ls", &["--color=always", "-1"], Some(tmp.path()), None);
    assert!(stdout_str(&out_col).contains("\x1b["));
    let out_nocol = run_cu("ls", &["--color=never", "-1"], Some(tmp.path()), None);
    assert!(!stdout_str(&out_nocol).contains("\x1b["));

    // -C -w 30 packs multiple entries per line within width.
    let out_c = run_cu("ls", &["-C", "-w", "40"], Some(tmp.path()), None);
    assert!(out_c.status.success());
    assert!(stdout_str(&out_c).lines().all(|l| l.len() <= 40));

    // Unreadable directory produces error exit code while still listing siblings.
    if !is_root() {
        tmp.lock_dir("secret");
        let out_err = run_cu("ls", &["-R", "-1"], Some(tmp.path()), None);
        assert!(!out_err.status.success());
        assert!(stdout_str(&out_err).contains("nested.txt"));
        assert!(!stderr_str(&out_err).is_empty());
    }
}

#[test]
fn layout_cut_paste_fold_fmt_column_and_differential() {
    let tmp = TempDir::new("layout");
    let csv = b"a,b,c,d\n1,2,3,4\nno_delim_line\nx,y,z,w\n";
    tmp.write("in.csv", csv);

    // cut -d, -f2,4 -s differential vs host
    let ours = run_cu(
        "cut",
        &["-d,", "-f2,4", "-s", "in.csv"],
        Some(tmp.path()),
        None,
    );
    assert!(ours.status.success());
    assert_eq!(stdout_str(&ours), "b,d\n2,4\ny,w\n");
    if let Some(host) = run_host(
        "cut",
        &["-d,", "-f2,4", "-s", "in.csv"],
        Some(tmp.path()),
        None,
    ) && host.status.success()
    {
        assert_eq!(ours.stdout, host.stdout);
    }

    // cut --complement --output-delimiter=:
    let ours_comp = run_cu(
        "cut",
        &[
            "-d,",
            "-f2",
            "--complement",
            "--output-delimiter=:",
            "in.csv",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(ours_comp.status.success());
    assert_eq!(
        stdout_str(&ours_comp),
        "a:c:d\n1:3:4\nno_delim_line\nx:z:w\n"
    );

    // cut -c1-3
    let ours_c = run_cu("cut", &["-c1-3", "in.csv"], Some(tmp.path()), None);
    assert_eq!(stdout_str(&ours_c), "a,b\n1,2\nno_\nx,y\n");

    // paste default, -d, and -s differential vs host
    tmp.write("p1.txt", b"alpha\nbeta\ngamma\n");
    tmp.write("p2.txt", b"1\n2\n");
    let p_ours = run_cu(
        "paste",
        &["-d:,", "p1.txt", "p2.txt"],
        Some(tmp.path()),
        None,
    );
    assert!(p_ours.status.success());
    assert_eq!(stdout_str(&p_ours), "alpha:1\nbeta:2\ngamma:\n");
    if let Some(p_host) = run_host(
        "paste",
        &["-d:,", "p1.txt", "p2.txt"],
        Some(tmp.path()),
        None,
    ) && p_host.status.success()
    {
        assert_eq!(p_ours.stdout, p_host.stdout);
    }
    let ps_ours = run_cu(
        "paste",
        &["-s", "-d,", "p1.txt", "p2.txt"],
        Some(tmp.path()),
        None,
    );
    assert_eq!(stdout_str(&ps_ours), "alpha,beta,gamma\n1,2\n");

    // fold -s -w 10 differential vs host
    let fold_in = b"one two three four five\nsuperlongwordhere end\n";
    let f_ours = run_cu("fold", &["-s", "-w", "10"], Some(tmp.path()), Some(fold_in));
    assert!(f_ours.status.success());
    if let Some(f_host) = run_host("fold", &["-s", "-w", "10"], Some(tmp.path()), Some(fold_in))
        && f_host.status.success()
    {
        assert_eq!(f_ours.stdout, f_host.stdout);
    }

    // fmt -w 20 preserves paragraph boundaries and wraps cleanly
    let fmt_in = b"alpha beta gamma delta epsilon zeta\n\n  indented one two three four five\n";
    let fmt_out = run_cu("fmt", &["-w", "20"], Some(tmp.path()), Some(fmt_in));
    assert!(fmt_out.status.success());
    let fmt_text = stdout_str(&fmt_out);
    assert!(fmt_text.contains("\n\n"));
    for line in fmt_text.lines() {
        assert!(line.len() <= 20, "fmt line exceeded width 20: {line:?}");
    }

    // column -t -s: -o ' | '
    let col_in = b"name:role:id\nalice:admin:1\nbob:user:42\n";
    let col_out = run_cu(
        "column",
        &["-t", "-s:", "-o", " | "],
        Some(tmp.path()),
        Some(col_in),
    );
    assert!(col_out.status.success());
    assert_eq!(
        stdout_str(&col_out),
        "name  | role  | id\nalice | admin | 1\nbob   | user  | 42\n"
    );
}

#[test]
fn tree_hierarchy_filters_depth_and_symlink_loop() {
    let tmp = TempDir::new("tree");
    tmp.write("a/b/c.rs", b"fn main() {}\n");
    tmp.write("a/skip.tmp", b"x");
    tmp.write(".secret", b"s");
    symlink("..", tmp.join("a/loop_up")).unwrap();

    // Depth 1 without hidden files
    let out1 = run_cu(
        "tree",
        &["-L", "1", "--charset=ascii"],
        Some(tmp.path()),
        None,
    );
    assert!(out1.status.success());
    let t1 = stdout_str(&out1);
    assert!(t1.contains("`-- a"));
    assert!(!t1.contains(".secret"));
    assert!(!t1.contains("c.rs"));
    assert!(t1.contains("1 directory, 0 files"));

    // -a -P '*.rs' -I 'skip*' --dirsfirst -f
    let out2 = run_cu(
        "tree",
        &[
            "-a",
            "-P",
            "*.rs",
            "-I",
            "skip*",
            "--dirsfirst",
            "-f",
            "--noreport",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(out2.status.success());
    let t2 = stdout_str(&out2);
    assert!(t2.contains("./a/b/c.rs"));
    assert!(!t2.contains("skip.tmp"));
    assert!(!t2.contains("directories"));
}

#[test]
fn file_identifies_magic_headers_text_symlinks_and_gzip_inner() {
    let tmp = TempDir::new("file");
    // ELF64 little-endian AArch64 executable header (64 bytes)
    let mut elf = [0u8; 64];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2; // 64-bit
    elf[5] = 1; // little-endian
    elf[6] = 1; // version
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    tmp.write("prog.elf", &elf);

    // PNG header (24 bytes with 320x240 IHDR)
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&320u32.to_be_bytes());
    png.extend_from_slice(&240u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0]);
    tmp.write("img.png", &png);

    tmp.write("doc.pdf", b"%PDF-1.7\n1 0 obj\n");
    tmp.write("data.json", b"{\"hello\": [1, 2, 3]}\n");
    tmp.write("script.sh", b"#!/bin/sh\necho hi\n");
    tmp.write("empty.txt", b"");
    tmp.write("utf8.txt", "caf\u{00e9} na\u{00ef}ve\n".as_bytes());
    tmp.mkdir("adir");
    symlink("script.sh", tmp.join("link_sh")).unwrap();
    symlink("missing", tmp.join("broken")).unwrap();

    // Compress prog.elf into prog.elf.gz for -z inner inspection
    let gz = run_cu("gzip", &["-k", "prog.elf"], Some(tmp.path()), None);
    assert!(gz.status.success());

    let out = run_cu(
        "file",
        &[
            "-b",
            "prog.elf",
            "img.png",
            "doc.pdf",
            "data.json",
            "script.sh",
            "empty.txt",
            "utf8.txt",
            "adir",
            "link_sh",
            "broken",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(out.status.success());
    let lines: Vec<String> = stdout_str(&out).lines().map(String::from).collect();
    assert_eq!(lines.len(), 10, "got: {lines:?}");
    assert!(
        lines[0].contains("ELF") && lines[0].contains("64-bit") && lines[0].contains("aarch64"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("PNG") && lines[1].contains("320 x 240"),
        "{}",
        lines[1]
    );
    assert!(
        lines[2].contains("PDF") && lines[2].contains("1.7"),
        "{}",
        lines[2]
    );
    assert!(lines[3].contains("JSON"), "{}", lines[3]);
    assert!(
        lines[4].contains("script") || lines[4].contains("shell"),
        "{}",
        lines[4]
    );
    assert_eq!(lines[5], "empty");
    assert!(lines[6].contains("UTF-8"), "{}", lines[6]);
    assert_eq!(lines[7], "directory");
    assert!(
        lines[8].contains("symbolic link to script.sh"),
        "{}",
        lines[8]
    );
    assert!(lines[9].contains("broken symbolic link"), "{}", lines[9]);

    // -i MIME types
    let mime = run_cu(
        "file",
        &["-b", "-i", "img.png", "doc.pdf", "data.json"],
        Some(tmp.path()),
        None,
    );
    assert!(mime.status.success());
    let mlines: Vec<String> = stdout_str(&mime).lines().map(String::from).collect();
    assert_eq!(mlines[0], "image/png");
    assert_eq!(mlines[1], "application/pdf");
    assert_eq!(mlines[2], "application/json");

    // -L follows symlink
    let follow = run_cu("file", &["-b", "-L", "link_sh"], Some(tmp.path()), None);
    assert!(stdout_str(&follow).contains("script"));

    // -z peeks inside gzip
    let peek = run_cu("file", &["-b", "-z", "prog.elf.gz"], Some(tmp.path()), None);
    assert!(peek.status.success());
    let pt = stdout_str(&peek);
    assert!(pt.contains("ELF") && pt.contains("gzip"), "got: {pt}");
}

#[test]
fn gzip_gunzip_zcat_streaming_concat_and_host_interop() {
    let tmp = TempDir::new("gzip");
    // Mix of repetitive and pseudo-random binary data (~300 KiB)
    let mut payload = Vec::with_capacity(300_000);
    let mut x = 0x1234_5678u32;
    for i in 0..300_000 {
        if (i / 1024) % 2 == 0 {
            payload.push((i % 13) as u8);
        } else {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.push((x >> 24) as u8);
        }
    }
    tmp.write("big.bin", &payload);
    tmp.write("empty.bin", b"");

    // Compress big.bin and empty.bin with -k
    assert!(
        run_cu(
            "gzip",
            &["-k", "big.bin", "empty.bin"],
            Some(tmp.path()),
            None
        )
        .status
        .success()
    );
    assert!(tmp.join("big.bin.gz").exists());

    // Integrity check -t and list -l
    assert!(
        run_cu("gzip", &["-t", "big.bin.gz"], Some(tmp.path()), None)
            .status
            .success()
    );
    let list_out = run_cu("gzip", &["-l", "big.bin.gz"], Some(tmp.path()), None);
    assert!(list_out.status.success());
    assert!(stdout_str(&list_out).contains("300000"));

    // Host gunzip interoperability (our gzip -> host gunzip)
    if let Some(host_out) = run_host("gzip", &["-dc", "big.bin.gz"], Some(tmp.path()), None) {
        assert!(host_out.status.success(), "host gzip rejected our .gz");
        assert_eq!(host_out.stdout, payload);
    }

    // Our zcat on concatenated multi-member gzip archive (part1.gz + part2.gz)
    tmp.write("p1.txt", b"first member payload\n");
    tmp.write("p2.txt", b"second member payload\n");
    let g1 = run_cu("gzip", &["-c", "p1.txt"], Some(tmp.path()), None);
    let g2 = run_cu("gzip", &["-c", "p2.txt"], Some(tmp.path()), None);
    assert!(g1.status.success() && g2.status.success());
    let mut concat = g1.stdout;
    concat.extend_from_slice(&g2.stdout);
    tmp.write("concat.gz", &concat);

    let zc = run_cu("zcat", &["concat.gz"], Some(tmp.path()), None);
    assert!(zc.status.success());
    assert_eq!(zc.stdout, b"first member payload\nsecond member payload\n");

    // Host gzip -> our gunzip interoperability
    if let Some(hg) = run_host("gzip", &["-c", "big.bin"], Some(tmp.path()), None)
        && hg.status.success()
    {
        tmp.write("from_host.gz", &hg.stdout);
        let ours = run_cu("gunzip", &["-c", "from_host.gz"], Some(tmp.path()), None);
        assert!(ours.status.success());
        assert_eq!(ours.stdout, payload);
    }

    // Corrupted payload must fail
    let mut bad = fs::read(tmp.join("big.bin.gz")).unwrap();
    let mid = bad.len() / 2;
    bad[mid] ^= 0xff;
    tmp.write("corrupt.gz", &bad);
    let bad_out = run_cu("gzip", &["-t", "corrupt.gz"], Some(tmp.path()), None);
    assert!(!bad_out.status.success());
}

#[test]
fn tar_roundtrip_longpaths_symlinks_gzip_and_host_interop() {
    let tmp = TempDir::new("tar");
    let src = tmp.mkdir("src");
    tmp.write("src/plain.txt", b"hello tar world\n");
    tmp.write("src/empty.dat", b"");
    tmp.write("src/with spaces/file name.bin", &[0, 1, 2, 255, 254, 10]);
    // Deep path exceeding 150 bytes (forces PAX / long name handling)
    let long_rel = format!(
        "src/{}/{}/{}/deep_leaf_file.txt",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60)
    );
    tmp.write(&long_rel, b"deep content");
    symlink("plain.txt", src.join("rel_link")).unwrap();
    fs::hard_link(src.join("plain.txt"), src.join("hard_copy.txt")).unwrap();
    let exec_p = tmp.write("src/tool.sh", b"#!/bin/sh\n");
    fs::set_permissions(&exec_p, fs::Permissions::from_mode(0o755)).unwrap();

    // Create .tar.gz with our tar
    let c_out = run_cu(
        "tar",
        &["-czf", "archive.tar.gz", "-C", "src", "."],
        Some(tmp.path()),
        None,
    );
    assert!(
        c_out.status.success(),
        "tar -czf failed: {}",
        stderr_str(&c_out)
    );

    // List contents with auto-detected gzip (-tf without -z)
    let t_out = run_cu("tar", &["-tf", "archive.tar.gz"], Some(tmp.path()), None);
    assert!(
        t_out.status.success(),
        "tar -tf failed: {}",
        stderr_str(&t_out)
    );
    let listing = stdout_str(&t_out);
    assert!(listing.contains("plain.txt"));
    assert!(listing.contains("deep_leaf_file.txt"));
    assert!(listing.contains("rel_link"));

    // Extract with our tar (auto-detecting gzip)
    let dst = tmp.mkdir("dst");
    let x_out = run_cu(
        "tar",
        &["-xf", "archive.tar.gz", "-C", "dst"],
        Some(tmp.path()),
        None,
    );
    assert!(
        x_out.status.success(),
        "tar -xf failed: {}",
        stderr_str(&x_out)
    );
    assert_eq!(
        fs::read(dst.join("plain.txt")).unwrap(),
        b"hello tar world\n"
    );
    assert_eq!(fs::read(dst.join("empty.dat")).unwrap(), b"");
    assert_eq!(
        fs::read(dst.join("with spaces/file name.bin")).unwrap(),
        vec![0, 1, 2, 255, 254, 10]
    );
    assert_eq!(
        fs::read(dst.join(&long_rel["src/".len()..])).unwrap(),
        b"deep content"
    );
    assert_eq!(
        fs::read_link(dst.join("rel_link")).unwrap(),
        PathBuf::from("plain.txt")
    );
    assert_eq!(
        fs::read(dst.join("hard_copy.txt")).unwrap(),
        b"hello tar world\n"
    );
    assert_eq!(
        fs::metadata(dst.join("tool.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0o111
    );

    // Interoperability with host GNU tar in both directions
    let host_dst = tmp.mkdir("host_dst");
    if let Some(hx) = run_host(
        "tar",
        &["-xzf", "archive.tar.gz", "-C", "host_dst"],
        Some(tmp.path()),
        None,
    ) {
        assert!(
            hx.status.success(),
            "host tar failed on our archive: {}",
            stderr_str(&hx)
        );
        assert_eq!(
            fs::read(host_dst.join(&long_rel["src/".len()..])).unwrap(),
            b"deep content"
        );
    }

    if let Some(hc) = run_host(
        "tar",
        &["-czf", "host.tar.gz", "-C", "src", "."],
        Some(tmp.path()),
        None,
    ) && hc.status.success()
    {
        let from_host = tmp.mkdir("from_host");
        let ox = run_cu(
            "tar",
            &["-xf", "host.tar.gz", "-C", "from_host"],
            Some(tmp.path()),
            None,
        );
        assert!(
            ox.status.success(),
            "our tar failed on host archive: {}",
            stderr_str(&ox)
        );
        assert_eq!(
            fs::read(from_host.join(&long_rel["src/".len()..])).unwrap(),
            b"deep content"
        );
    }
}

#[test]
fn tar_security_blocks_traversal_and_symlink_escape() {
    let tmp = TempDir::new("tar_sec");

    // 1. Direct parent traversal
    let trav = build_raw_tar(&[("../pwned1.txt", b'0', b"bad", "")]);
    tmp.write("trav.tar", &trav);
    let d1 = tmp.mkdir("d1");
    let r1 = run_cu(
        "tar",
        &["-xf", "trav.tar", "-C", "d1"],
        Some(tmp.path()),
        None,
    );
    assert!(!r1.status.success());
    assert!(!tmp.join("pwned1.txt").exists());

    // 2. Absolute path
    let abs_target = tmp.join("pwned2.txt");
    let abs_tar = build_raw_tar(&[(abs_target.to_str().unwrap(), b'0', b"bad", "")]);
    tmp.write("abs.tar", &abs_tar);
    let d2 = tmp.mkdir("d2");
    let r2 = run_cu(
        "tar",
        &["-xf", "abs.tar", "-C", "d2"],
        Some(tmp.path()),
        None,
    );
    assert!(!r2.status.success());
    assert!(!abs_target.exists());

    // 3. Symlink escaping root
    let sym_escape = build_raw_tar(&[("evil", b'2', b"", "../../etc/passwd")]);
    tmp.write("sym.tar", &sym_escape);
    let d3 = tmp.mkdir("d3");
    let r3 = run_cu(
        "tar",
        &["-xf", "sym.tar", "-C", "d3"],
        Some(tmp.path()),
        None,
    );
    assert!(!r3.status.success());
    assert!(!d3.join("evil").exists());

    // 4. Symlink parent traversal (valid-looking relative symlink then file through it)
    let sym_parent = build_raw_tar(&[
        ("sub", b'5', b"", ""),
        ("sub/link", b'2', b"", ".."),
        ("sub/link/through.txt", b'0', b"bad", ""),
    ]);
    tmp.write("symparent.tar", &sym_parent);
    let d4 = tmp.mkdir("d4");
    let r4 = run_cu(
        "tar",
        &["-xf", "symparent.tar", "-C", "d4"],
        Some(tmp.path()),
        None,
    );
    assert!(!r4.status.success());
    assert!(!d4.join("through.txt").exists());
    assert!(!d1.join("pwned1.txt").exists());
    assert!(!d2.join("pwned2.txt").exists());
}

#[test]
fn blocks_sync_dd_truncate_split_and_differential() {
    let tmp = TempDir::new("blocks");

    // sync
    let s_out = run_cu("sync", &[], Some(tmp.path()), None);
    assert!(s_out.status.success());

    // dd with binary data, skip, count, conv=ucase, status=none
    let mut bin_in = Vec::new();
    bin_in.extend_from_slice(b"0000hello world\x00test");
    tmp.write("dd.in", &bin_in);
    let dd_out = run_cu(
        "dd",
        &[
            "if=dd.in",
            "of=dd.out",
            "bs=4",
            "skip=1",
            "count=3",
            "conv=ucase",
            "status=none",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(
        dd_out.status.success(),
        "dd failed: {}",
        stderr_str(&dd_out)
    );
    assert!(stderr_str(&dd_out).is_empty());
    assert_eq!(fs::read(tmp.join("dd.out")).unwrap(), b"HELLO WORLD\x00");

    // truncate extend, shrink, relative +/-, -c no-create, -r reference
    tmp.write("tr.bin", b"1234567890");
    assert!(
        run_cu("truncate", &["-s", "+5", "tr.bin"], Some(tmp.path()), None)
            .status
            .success()
    );
    assert_eq!(fs::metadata(tmp.join("tr.bin")).unwrap().len(), 15);
    assert!(
        run_cu("truncate", &["-s", "-10", "tr.bin"], Some(tmp.path()), None)
            .status
            .success()
    );
    assert_eq!(fs::metadata(tmp.join("tr.bin")).unwrap().len(), 5);
    assert_eq!(fs::read(tmp.join("tr.bin")).unwrap(), b"12345");
    assert!(
        run_cu(
            "truncate",
            &["-c", "-s", "10", "nonexistent.bin"],
            Some(tmp.path()),
            None
        )
        .status
        .success()
    );
    assert!(!tmp.join("nonexistent.bin").exists());
    assert!(
        run_cu(
            "truncate",
            &["-r", "tr.bin", "refcopy.bin"],
            Some(tmp.path()),
            None
        )
        .status
        .success()
    );
    assert_eq!(fs::metadata(tmp.join("refcopy.bin")).unwrap().len(), 5);

    // split by lines (-l 2 -d -a 3 --additional-suffix=.part)
    tmp.write("lines.txt", b"l1\nl2\nl3\nl4\nl5\n");
    let sp = run_cu(
        "split",
        &[
            "-l",
            "2",
            "-d",
            "-a",
            "3",
            "--additional-suffix=.part",
            "lines.txt",
            "chunk_",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(sp.status.success(), "split failed: {}", stderr_str(&sp));
    assert_eq!(fs::read(tmp.join("chunk_000.part")).unwrap(), b"l1\nl2\n");
    assert_eq!(fs::read(tmp.join("chunk_001.part")).unwrap(), b"l3\nl4\n");
    assert_eq!(fs::read(tmp.join("chunk_002.part")).unwrap(), b"l5\n");

    // split by bytes (-b 4) differential vs host split
    tmp.write("bytes.bin", b"0123456789");
    let sp_b = run_cu(
        "split",
        &["-b", "4", "bytes.bin", "our_"],
        Some(tmp.path()),
        None,
    );
    assert!(sp_b.status.success());
    assert_eq!(fs::read(tmp.join("our_aa")).unwrap(), b"0123");
    assert_eq!(fs::read(tmp.join("our_ab")).unwrap(), b"4567");
    assert_eq!(fs::read(tmp.join("our_ac")).unwrap(), b"89");
    if let Some(hsp) = run_host(
        "split",
        &["-b", "4", "bytes.bin", "host_"],
        Some(tmp.path()),
        None,
    ) && hsp.status.success()
    {
        for suf in ["aa", "ab", "ac"] {
            assert_eq!(
                fs::read(tmp.join(&format!("our_{suf}"))).unwrap(),
                fs::read(tmp.join(&format!("host_{suf}"))).unwrap()
            );
        }
    }
}

#[test]
fn find_predicates_boolean_prune_exec_delete_and_differential() {
    let mut tmp = TempDir::new("find");
    tmp.write("a.rs", b"fn a() {}");
    tmp.write("BIG.RS", &vec![b'x'; 2048]);
    tmp.write("empty.txt", b"");
    tmp.mkdir("empty_dir");
    tmp.write("sub/keep.rs", b"12345");
    tmp.write("sub/deep/leaf.txt", b"leaf");
    tmp.write("skip/hidden.rs", b"should be pruned");
    tmp.write("space dir/with space.txt", b"sp");
    let exec_f = tmp.write("run.sh", b"#!/bin/sh\n");
    fs::set_permissions(&exec_f, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("a.rs", tmp.join("link_a")).unwrap();

    // Case-insensitive name + boolean grouping + size rounding
    let out = run_cu(
        "find",
        &[".", "(", "-iname", "*.rs", "-a", "-size", "+1k", ")"],
        Some(tmp.path()),
        None,
    );
    assert!(out.status.success(), "find failed: {}", stderr_str(&out));
    assert_eq!(stdout_str(&out), "./BIG.RS\n");

    // -empty finds both empty regular files and empty directories
    let emp = run_cu("find", &[".", "-empty"], Some(tmp.path()), None);
    assert!(emp.status.success());
    let emp_set: BTreeSet<String> = stdout_str(&emp).lines().map(String::from).collect();
    assert!(emp_set.contains("./empty.txt"));
    assert!(emp_set.contains("./empty_dir"));
    assert!(!emp_set.contains("./a.rs"));

    // -prune skips skip/ subtree cleanly
    let pr = run_cu(
        "find",
        &[
            ".", "-path", "./skip", "-prune", "-o", "-iname", "*.rs", "-print",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(pr.status.success());
    let pr_set: BTreeSet<String> = stdout_str(&pr).lines().map(String::from).collect();
    assert!(pr_set.contains("./a.rs"));
    assert!(pr_set.contains("./BIG.RS"));
    assert!(pr_set.contains("./sub/keep.rs"));
    assert!(!pr_set.contains("./skip/hidden.rs"));

    // Differential check against host GNU find for prune + maxdepth + type
    if let Some(hpr) = run_host(
        "find",
        &[
            ".", "-path", "./skip", "-prune", "-o", "-iname", "*.rs", "-print",
        ],
        Some(tmp.path()),
        None,
    ) && hpr.status.success()
    {
        let host_set: BTreeSet<String> = stdout_str(&hpr).lines().map(String::from).collect();
        assert_eq!(pr_set, host_set);
    }

    // -mindepth 2 -maxdepth 2 -type f
    let depth = run_cu(
        "find",
        &[".", "-mindepth", "2", "-maxdepth", "2", "-type", "f"],
        Some(tmp.path()),
        None,
    );
    assert!(depth.status.success());
    let d_set: BTreeSet<String> = stdout_str(&depth).lines().map(String::from).collect();
    assert!(d_set.contains("./sub/keep.rs"));
    assert!(d_set.contains("./skip/hidden.rs"));
    assert!(!d_set.contains("./a.rs"));
    assert!(!d_set.contains("./sub/deep/leaf.txt"));

    // -print0 preserves spaces safely
    let p0 = run_cu(
        "find",
        &[".", "-name", "*space*", "-print0"],
        Some(tmp.path()),
        None,
    );
    assert!(p0.status.success());
    let items0: BTreeSet<&[u8]> = p0
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    assert!(items0.contains(&b"./space dir"[..]));
    assert!(items0.contains(&b"./space dir/with space.txt"[..]));

    // -perm /0111 finds executable regular files
    let perm = run_cu(
        "find",
        &[".", "-type", "f", "-perm", "/0111"],
        Some(tmp.path()),
        None,
    );
    assert!(perm.status.success());
    assert_eq!(stdout_str(&perm), "./run.sh\n");

    // -exec ... ; runs once per match (verify with /bin/sh or echo)
    let ex1 = run_cu(
        "find",
        &[
            ".",
            "-maxdepth",
            "1",
            "-name",
            "*.txt",
            "-exec",
            "echo",
            "ITEM:{}",
            ";",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(ex1.status.success(), "-exec ; failed: {}", stderr_str(&ex1));
    assert_eq!(stdout_str(&ex1), "ITEM:./empty.txt\n");

    // -exec ... {} + batches multiple paths into a single invocation (single line from echo!)
    let ex_plus = run_cu(
        "find",
        &[
            ".",
            "-maxdepth",
            "1",
            "-iname",
            "*.rs",
            "-exec",
            "echo",
            "BATCH",
            "{}",
            "+",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(
        ex_plus.status.success(),
        "-exec + failed: {}",
        stderr_str(&ex_plus)
    );
    let batch_out = stdout_str(&ex_plus);
    let batch_lines: Vec<&str> = batch_out.lines().collect();
    assert_eq!(
        batch_lines.len(),
        1,
        "expected 1 batched call, got: {batch_lines:?}"
    );
    assert!(batch_lines[0].contains("./a.rs") && batch_lines[0].contains("./BIG.RS"));

    // -execdir runs inside the parent directory with ./basename
    let exd = run_cu(
        "find",
        &["sub", "-name", "leaf.txt", "-execdir", "echo", "{}", ";"],
        Some(tmp.path()),
        None,
    );
    assert!(
        exd.status.success(),
        "-execdir failed: {}",
        stderr_str(&exd)
    );
    assert_eq!(stdout_str(&exd), "./leaf.txt\n");

    // Symlink loop under -L is detected without hanging and returns exit code 1
    symlink(".", tmp.join("sub/self_loop")).unwrap();
    let loop_out = run_cu(
        "find",
        &["-L", "sub", "-name", "leaf.txt"],
        Some(tmp.path()),
        None,
    );
    assert!(!loop_out.status.success());
    assert!(stdout_str(&loop_out).contains("sub/deep/leaf.txt"));
    assert!(stderr_str(&loop_out).to_lowercase().contains("loop"));

    // -delete deletes subtree bottom-up cleanly
    tmp.write("delme/sub/f1", b"1");
    tmp.write("delme/f2", b"2");
    let del = run_cu("find", &["delme", "-delete"], Some(tmp.path()), None);
    assert!(del.status.success(), "-delete failed: {}", stderr_str(&del));
    assert!(!tmp.join("delme").exists());

    // Unreadable directory emits diagnostic and returns exit code 1 while continuing
    if !is_root() {
        tmp.lock_dir("noaccess");
        let u_out = run_cu("find", &[".", "-name", "leaf.txt"], Some(tmp.path()), None);
        assert!(!u_out.status.success());
        assert!(stdout_str(&u_out).contains("./sub/deep/leaf.txt"));
        assert!(!stderr_str(&u_out).is_empty());
    }
}

#[test]
fn tar_strip_components_and_exclude() {
    let tmp = TempDir::new("tar_strip");
    tmp.write("pkg/src/main.rs", b"fn main() {}\n");
    tmp.write("pkg/src/ignore.tmp", b"junk");
    tmp.write("pkg/README.md", b"# pkg\n");

    let c_out = run_cu(
        "tar",
        &["-cf", "pkg.tar", "--exclude=*.tmp", "pkg"],
        Some(tmp.path()),
        None,
    );
    assert!(
        c_out.status.success(),
        "tar -cf failed: {}",
        stderr_str(&c_out)
    );

    let t_out = run_cu("tar", &["-tf", "pkg.tar"], Some(tmp.path()), None);
    let listing = stdout_str(&t_out);
    assert!(listing.contains("pkg/src/main.rs"));
    assert!(!listing.contains("ignore.tmp"));

    let dst = tmp.mkdir("out");
    let x_out = run_cu(
        "tar",
        &["-xf", "pkg.tar", "--strip-components=1", "-C", "out"],
        Some(tmp.path()),
        None,
    );
    assert!(
        x_out.status.success(),
        "tar --strip-components failed: {}",
        stderr_str(&x_out)
    );
    assert_eq!(
        fs::read(dst.join("src/main.rs")).unwrap(),
        b"fn main() {}\n"
    );
    assert_eq!(fs::read(dst.join("README.md")).unwrap(), b"# pkg\n");
    assert!(!dst.join("pkg").exists());
}

#[test]
fn find_newline_filename_newer_comma_and_quit() {
    let tmp = TempDir::new("find_edge");
    tmp.write("older.txt", b"old");
    std::thread::sleep(std::time::Duration::from_millis(25));
    tmp.write("newer.txt", b"new");
    tmp.write("line1\nline2.txt", b"nl");

    // -print0 safely delimits filenames containing embedded newlines
    let p0 = run_cu(
        "find",
        &[".", "-type", "f", "-print0"],
        Some(tmp.path()),
        None,
    );
    assert!(p0.status.success());
    let entries: BTreeSet<Vec<u8>> = p0
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    assert!(entries.contains(b"./line1\nline2.txt".as_slice()));

    // -newer selects strictly newer files
    let nw = run_cu(
        "find",
        &[".", "-type", "f", "-newer", "older.txt"],
        Some(tmp.path()),
        None,
    );
    assert!(nw.status.success());
    let nw_set: BTreeSet<String> = stdout_str(&nw).lines().map(String::from).collect();
    assert!(nw_set.contains("./newer.txt"));
    assert!(!nw_set.contains("./older.txt"));

    // -quit stops after first match (use -print0 because a filename contains a newline)
    let q = run_cu(
        "find",
        &[".", "-type", "f", "-print0", "-quit"],
        Some(tmp.path()),
        None,
    );
    assert!(q.status.success());
    let q_entries: Vec<&[u8]> = q
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(q_entries.len(), 1);
}

#[test]
fn tar_regression_hardlink_symlink_and_inode_escapes() {
    let tmp = TempDir::new("tar_reg_escapes");
    let victim = tmp.write("outside_victim.txt", b"untouched");

    // 1a. Pre-existing directory symlink + hardlink escape
    let d1 = tmp.mkdir("d1");
    symlink(tmp.path(), d1.join("extdir")).unwrap();
    let hl_dir_sym = build_raw_tar(&[
        ("evil_hl", b'1', b"", "extdir/outside_victim.txt"),
        ("evil_hl", b'0', b"pwned", ""),
    ]);
    tmp.write("hl_dir_sym.tar", &hl_dir_sym);
    let r1 = run_cu(
        "tar",
        &["-xf", "hl_dir_sym.tar", "-C", "d1"],
        Some(tmp.path()),
        None,
    );
    assert!(
        !r1.status.success(),
        "hardlink through pre-existing dir symlink must fail"
    );
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");

    // 1b. Hardlink targeting a symlink leaf must be refused
    let d1b = tmp.mkdir("d1b");
    let hl_leaf_sym = build_raw_tar(&[
        ("real.txt", b'0', b"ok", ""),
        ("sym", b'2', b"", "real.txt"),
        ("hl_to_sym", b'1', b"", "sym"),
    ]);
    tmp.write("hl_leaf_sym.tar", &hl_leaf_sym);
    let r1b = run_cu(
        "tar",
        &["-xf", "hl_leaf_sym.tar", "-C", "d1b"],
        Some(tmp.path()),
        None,
    );
    assert!(!r1b.status.success(), "hardlink to symlink leaf must fail");
    assert!(fs::symlink_metadata(d1b.join("hl_to_sym")).is_err());

    // 2a. Chained symlink escape on disk (sub/up -> .., then sub/esc -> up/../outside_victim.txt)
    let d2 = tmp.mkdir("d2");
    let sym_chain = build_raw_tar(&[
        ("sub", b'5', b"", ""),
        ("sub/up", b'2', b"", ".."),
        ("sub/esc", b'2', b"", "up/../outside_victim.txt"),
    ]);
    tmp.write("sym_chain.tar", &sym_chain);
    let r2 = run_cu(
        "tar",
        &["-xf", "sym_chain.tar", "-C", "d2"],
        Some(tmp.path()),
        None,
    );
    assert!(!r2.status.success(), "chained symlink escape must fail");
    assert!(fs::symlink_metadata(d2.join("sub/esc")).is_err());

    // 2b. Symlink loop must be rejected
    let d2b = tmp.mkdir("d2b");
    let sym_loop = build_raw_tar(&[("a", b'2', b"", "b"), ("b", b'2', b"", "a")]);
    tmp.write("sym_loop.tar", &sym_loop);
    let r2b = run_cu(
        "tar",
        &["-xf", "sym_loop.tar", "-C", "d2b"],
        Some(tmp.path()),
        None,
    );
    assert!(!r2b.status.success(), "symlink loop must be rejected");
    assert!(fs::symlink_metadata(d2b.join("b")).is_err());

    // 2c. Regular file extraction must unlink existing hardlink rather than mutating inode in place
    let d3 = tmp.mkdir("d3");
    let external = tmp.write("shared_outside.txt", b"original_inode_data");
    fs::hard_link(&external, d3.join("target.txt")).unwrap();
    let overwrite_tar = build_raw_tar(&[("target.txt", b'0', b"new_extracted_data", "")]);
    tmp.write("overwrite.tar", &overwrite_tar);
    let r3 = run_cu(
        "tar",
        &["-xf", "overwrite.tar", "-C", "d3"],
        Some(tmp.path()),
        None,
    );
    assert!(
        r3.status.success(),
        "overwrite extract failed: {}",
        stderr_str(&r3)
    );
    assert_eq!(
        fs::read(d3.join("target.txt")).unwrap(),
        b"new_extracted_data"
    );
    assert_eq!(
        fs::read(&external).unwrap(),
        b"original_inode_data",
        "existing hardlinked external inode must NOT be mutated in place"
    );
}

#[test]
fn tar_regression_utf8_long_name_pax_overflow_gzip_crc_and_dir_collision() {
    let tmp = TempDir::new("tar_reg_misc");

    // 4. Multibyte UTF-8 filename > 100 bytes where byte 100 falls mid-codepoint
    // 35 x U+4E2D (3 bytes each) = 105 bytes; byte 100 is inside a 3-byte char.
    let utf8_name = format!("{}.txt", "\u{4e2d}".repeat(35));
    assert!(utf8_name.len() > 100);
    assert!(!utf8_name.is_char_boundary(100));
    tmp.write(&format!("utf8src/{utf8_name}"), b"utf8 payload");
    let c_utf8 = run_cu(
        "tar",
        &["-cf", "utf8.tar", "-C", "utf8src", &utf8_name],
        Some(tmp.path()),
        None,
    );
    assert!(
        c_utf8.status.success(),
        "tar -cf panicked/failed on multibyte >100B filename: {}",
        stderr_str(&c_utf8)
    );
    let dst_utf8 = tmp.mkdir("utf8dst");
    let x_utf8 = run_cu(
        "tar",
        &["-xf", "utf8.tar", "-C", "utf8dst"],
        Some(tmp.path()),
        None,
    );
    assert!(
        x_utf8.status.success(),
        "tar -xf utf8 failed: {}",
        stderr_str(&x_utf8)
    );
    assert_eq!(
        fs::read(dst_utf8.join(&utf8_name)).unwrap(),
        b"utf8 payload"
    );

    // 6. PAX size overflow must be a fatal archive error, not silently fall back to ustar size
    let pax_body = b"36 size=999999999999999999999999999\n";
    let pax_tar = build_raw_tar(&[
        ("PaxHeader/f", b'x', pax_body, ""),
        ("f.txt", b'0', b"", ""),
    ]);
    tmp.write("pax_overflow.tar", &pax_tar);
    tmp.mkdir("paxdst");
    let r_pax = run_cu(
        "tar",
        &["-xf", "pax_overflow.tar", "-C", "paxdst"],
        Some(tmp.path()),
        None,
    );
    assert!(
        !r_pax.status.success(),
        "PAX overflowing size must fail instead of falling back to ustar size"
    );

    // 8. tar -xzf on GNU-padded (10 KiB) archive with corrupted gzip CRC32 trailer must fail
    let mut padded_tar = build_raw_tar(&[("hello.txt", b'0', b"hello world\n", "")]);
    padded_tar.resize(10_240, 0);
    let gz = run_cu("gzip", &["-c"], Some(tmp.path()), Some(&padded_tar));
    assert!(gz.status.success());
    let mut corrupt_tgz = gz.stdout;
    let crc_idx = corrupt_tgz.len() - 8;
    corrupt_tgz[crc_idx] ^= 0xff;
    tmp.write("corrupt_padded.tar.gz", &corrupt_tgz);
    tmp.mkdir("gzdst");
    let r_gz = run_cu(
        "tar",
        &["-xzf", "corrupt_padded.tar.gz", "-C", "gzdst"],
        Some(tmp.path()),
        None,
    );
    assert!(
        !r_gz.status.success(),
        "tar -xzf must detect corrupted gzip CRC32 on padded archives"
    );

    // 12. deferred_dirs must not chmod a non-directory file on directory collision
    let dst_col = tmp.mkdir("coldst");
    let collider = dst_col.join("collide");
    fs::write(&collider, b"regular file").unwrap();
    fs::set_permissions(&collider, fs::Permissions::from_mode(0o644)).unwrap();
    let mut dir_hdr = tar_header("collide/", b'5', 0, "");
    dir_hdr[100..108].copy_from_slice(b"0000700\0");
    dir_hdr[148..156].fill(b' ');
    let sum: u32 = dir_hdr.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    dir_hdr[148..156].copy_from_slice(chk.as_bytes());
    let mut col_tar = Vec::new();
    col_tar.extend_from_slice(&dir_hdr);
    col_tar.resize(col_tar.len() + 1024, 0);
    tmp.write("collide.tar", &col_tar);
    let r_col = run_cu(
        "tar",
        &["-xpf", "collide.tar", "-C", "coldst"],
        Some(tmp.path()),
        None,
    );
    assert!(!r_col.status.success());
    let mode_after = fs::symlink_metadata(&collider)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(
        mode_after, 0o644,
        "regular file permissions must not be mutated by failed directory entry"
    );
}

#[test]
fn find_regression_delete_never_follows_symlinks() {
    let tmp = TempDir::new("find_reg_del");
    let ext = tmp.mkdir("external");
    let keep = tmp.write("external/keep.txt", b"must survive");

    // 3a. find -L ... -delete must be rejected without touching external files
    let root_l = tmp.mkdir("root_l");
    symlink(&ext, root_l.join("link_ext")).unwrap();
    let r_l = run_cu("find", &["-L", "root_l", "-delete"], Some(tmp.path()), None);
    assert!(!r_l.status.success(), "find -L -delete must fail");
    assert_eq!(
        fs::read(&keep).unwrap(),
        b"must survive",
        "find -L -delete must not delete external symlink target"
    );

    // 3b. find ... -follow -delete must be rejected without touching external files
    let r_f = run_cu(
        "find",
        &["root_l", "-follow", "-delete"],
        Some(tmp.path()),
        None,
    );
    assert!(!r_f.status.success(), "find -follow -delete must fail");
    assert_eq!(
        fs::read(&keep).unwrap(),
        b"must survive",
        "find -follow -delete must not delete external symlink target"
    );

    // 3c. find -H <symlink-to-dir> -delete must unlink the symlink, never descend into external
    let sym_root = tmp.join("sym_to_ext");
    symlink(&ext, &sym_root).unwrap();
    let r_h = run_cu(
        "find",
        &["-H", "sym_to_ext", "-delete"],
        Some(tmp.path()),
        None,
    );
    assert!(
        r_h.status.success(),
        "find -H sym -delete failed: {}",
        stderr_str(&r_h)
    );
    assert!(
        fs::symlink_metadata(&sym_root).is_err(),
        "symlink itself should be removed"
    );
    assert_eq!(
        fs::read(&keep).unwrap(),
        b"must survive",
        "find -H -delete must not descend into external directory"
    );
}

#[test]
fn gzip_regression_force_does_not_overwrite_through_symlink() {
    let tmp = TempDir::new("gzip_reg_sym");

    // 9a. gzip -f with destination .gz being a symlink to victim
    let victim1 = tmp.write("victim1.txt", b"victim1 intact");
    tmp.write("plain.txt", b"compress me please");
    symlink(&victim1, tmp.join("plain.txt.gz")).unwrap();
    let gz = run_cu("gzip", &["-f", "-k", "plain.txt"], Some(tmp.path()), None);
    assert!(gz.status.success(), "gzip -f failed: {}", stderr_str(&gz));
    assert_eq!(
        fs::read(&victim1).unwrap(),
        b"victim1 intact",
        "gzip -f must not overwrite through destination symlink"
    );
    assert!(
        !fs::symlink_metadata(tmp.join("plain.txt.gz"))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // 9b. gunzip -f with destination being a symlink to victim2
    let victim2 = tmp.write("victim2.txt", b"victim2 intact");
    fs::remove_file(tmp.join("plain.txt")).unwrap();
    symlink(&victim2, tmp.join("plain.txt")).unwrap();
    let gunz = run_cu(
        "gunzip",
        &["-f", "-k", "plain.txt.gz"],
        Some(tmp.path()),
        None,
    );
    assert!(
        gunz.status.success(),
        "gunzip -f failed: {}",
        stderr_str(&gunz)
    );
    assert_eq!(
        fs::read(&victim2).unwrap(),
        b"victim2 intact",
        "gunzip -f must not overwrite through destination symlink"
    );
    assert_eq!(
        fs::read(tmp.join("plain.txt")).unwrap(),
        b"compress me please"
    );

    // 9c. gzip -f refuses when destination is an existing directory
    tmp.write("dirtest.txt", b"hello");
    tmp.mkdir("dirtest.txt.gz");
    let gz_dir = run_cu("gzip", &["-f", "dirtest.txt"], Some(tmp.path()), None);
    assert!(!gz_dir.status.success(), "gzip -f into directory must fail");
    assert!(tmp.join("dirtest.txt.gz").is_dir());
}

#[test]
fn dd_regression_conv_notrunc_sparse_preserves_longer_file() {
    let tmp = TempDir::new("dd_reg_sparse");
    let zeros_16 = vec![0u8; 16];
    tmp.write("zeros16.bin", &zeros_16);
    let existing = vec![b'A'; 64];
    let target = tmp.write("existing64.bin", &existing);

    let r = run_cu(
        "dd",
        &[
            "if=zeros16.bin",
            "of=existing64.bin",
            "bs=16",
            "count=1",
            "conv=notrunc,sparse",
            "status=none",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(r.status.success(), "dd failed: {}", stderr_str(&r));
    let after = fs::read(&target).unwrap();
    assert_eq!(
        after.len(),
        64,
        "dd conv=notrunc,sparse must not truncate longer output file"
    );
    assert_eq!(&after[16..], &[b'A'; 48]);

    // Extending a shorter file with conv=notrunc,sparse must still extend to pos
    let zeros_64 = vec![0u8; 64];
    tmp.write("zeros64.bin", &zeros_64);
    let short = tmp.write("short16.bin", &[b'B'; 16]);
    let r2 = run_cu(
        "dd",
        &[
            "if=zeros64.bin",
            "of=short16.bin",
            "bs=64",
            "count=1",
            "conv=notrunc,sparse",
            "status=none",
        ],
        Some(tmp.path()),
        None,
    );
    assert!(r2.status.success(), "dd extend failed: {}", stderr_str(&r2));
    assert_eq!(fs::metadata(&short).unwrap().len(), 64);
}

#[test]
fn ls_and_tree_regression_width_zero_cycles_and_control_escaping() {
    let tmp = TempDir::new("ls_tree_reg");
    tmp.write("a.txt", b"a");
    tmp.write("b.txt", b"b");
    tmp.write("c.txt", b"c");

    // 7. ls -C -w 0 must not overflow/panic
    let w0 = run_cu("ls", &["-C", "-w", "0"], Some(tmp.path()), None);
    assert!(
        w0.status.success(),
        "ls -C -w 0 failed: {}",
        stderr_str(&w0)
    );
    let w0_out = stdout_str(&w0);
    assert_eq!(w0_out.lines().count(), 1);
    assert!(w0_out.contains("a.txt") && w0_out.contains("b.txt") && w0_out.contains("c.txt"));

    // 13. ls -RL on symlink directory cycle must return exit code 2
    let cyc = tmp.mkdir("cyc");
    symlink(".", cyc.join("self_dir")).unwrap();
    let r_cyc = run_cu("ls", &["-RL", "cyc"], Some(tmp.path()), None);
    assert_eq!(
        r_cyc.status.code(),
        Some(2),
        "ls -RL symlink cycle must exit with code 2, got {:?}, stderr: {}",
        r_cyc.status.code(),
        stderr_str(&r_cyc)
    );

    // 15. Control characters and embedded newlines in filenames must be escaped in ls and tree
    tmp.mkdir("esc");
    tmp.write("esc/line1\nline2.txt", b"nl");
    tmp.write("esc/ansi\x1b[31mred.txt", b"ansi");

    let ls1 = run_cu(
        "ls",
        &["-1", "--color=never", "esc"],
        Some(tmp.path()),
        None,
    );
    assert!(ls1.status.success());
    let ls1_out = stdout_str(&ls1);
    assert_eq!(
        ls1_out.lines().count(),
        2,
        "ls -1 must escape embedded newline so 2 files stay on 2 lines: {ls1_out:?}"
    );
    assert!(
        !ls1_out.contains('\x1b'),
        "ls must escape raw ESC control character: {ls1_out:?}"
    );

    let tr = run_cu(
        "tree",
        &["-n", "--noreport", "--charset=ascii", "esc"],
        Some(tmp.path()),
        None,
    );
    assert!(tr.status.success());
    let tr_out = stdout_str(&tr);
    assert_eq!(
        tr_out.lines().count(),
        3,
        "tree must keep root + 2 files on 3 lines without newline corruption: {tr_out:?}"
    );
    assert!(
        !tr_out.contains('\x1b'),
        "tree must escape raw ESC control character: {tr_out:?}"
    );
}

#[test]
fn layout_regression_non_utf8_cut_fold_paste_empty_and_fmt_balance() {
    let tmp = TempDir::new("layout_reg");

    // 11a. cut -f with single-byte delimiter must preserve non-UTF-8 bytes verbatim
    let raw_csv = b"a\xff,b\x80,c\xfe\n";
    let cut_out = run_cu("cut", &["-d,", "-f1,3"], Some(tmp.path()), Some(raw_csv));
    assert!(cut_out.status.success());
    assert_eq!(
        cut_out.stdout, b"a\xff,c\xfe\n",
        "cut -f corrupted non-UTF-8 bytes: {:?}",
        cut_out.stdout
    );

    // 11b. fold -b must preserve non-UTF-8 bytes verbatim and wrap by byte count
    let raw_bin = b"\xff\xfe\xfd\xfc\xfb\n";
    let fold_out = run_cu("fold", &["-b", "-w", "2"], Some(tmp.path()), Some(raw_bin));
    assert!(fold_out.status.success());
    assert_eq!(
        fold_out.stdout, b"\xff\xfe\n\xfd\xfc\n\xfb\n",
        "fold -b corrupted non-UTF-8 bytes: {:?}",
        fold_out.stdout
    );

    // 14. paste -s must emit line_delim once per empty file
    tmp.write("empty1.txt", b"");
    tmp.write("empty2.txt", b"");
    let ps = run_cu(
        "paste",
        &["-s", "empty1.txt", "empty2.txt"],
        Some(tmp.path()),
        None,
    );
    assert!(ps.status.success());
    assert_eq!(
        ps.stdout, b"\n\n",
        "paste -s must emit one delimiter per empty file"
    );
    let ps_z = run_cu("paste", &["-s", "-z", "empty1.txt"], Some(tmp.path()), None);
    assert!(ps_z.status.success());
    assert_eq!(ps_z.stdout, b"\0");

    // 16. fmt -w balances lines via DP rather than greedy wrapping
    let bal = run_cu(
        "fmt",
        &["-w", "12"],
        Some(tmp.path()),
        Some(b"aaa bbb ccc ddd\n"),
    );
    assert!(bal.status.success());
    assert_eq!(
        stdout_str(&bal),
        "aaa bbb\nccc ddd\n",
        "fmt -w 12 should balance lines instead of greedy 11/3 split"
    );
}

#[test]
fn tar_regression_reverse_order_chained_symlink_escape() {
    let tmp = TempDir::new("tar_reg_rev_symlink");
    let victim = tmp.write("outside_victim.txt", b"untouched");

    // 1. Reverse-order chained relative symlink escape:
    //    sub/ dir, then sub/esc -> up/../outside_victim.txt, then sub/up -> ..
    let extract = tmp.mkdir("extract");
    let rev_escape = build_raw_tar(&[
        ("sub/", b'5', b"", ""),
        ("sub/esc", b'2', b"", "up/../outside_victim.txt"),
        ("sub/up", b'2', b"", ".."),
    ]);
    tmp.write("rev_escape.tar", &rev_escape);
    let res = run_cu(
        "tar",
        &["-xf", "rev_escape.tar", "-C", "extract"],
        Some(tmp.path()),
        None,
    );
    assert!(
        !res.status.success(),
        "reverse-order chained symlink escape must exit non-zero (stderr: {})",
        stderr_str(&res)
    );
    assert!(
        fs::symlink_metadata(extract.join("sub/esc")).is_err(),
        "escaping symlink extract/sub/esc must be removed and not remain pointing outside extract"
    );
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");

    // 2. Multi-hop reverse-order chained relative symlink escape
    let extract_multi = tmp.mkdir("extract_multi");
    let rev_multi = build_raw_tar(&[
        ("sub/", b'5', b"", ""),
        ("sub/esc", b'2', b"", "mid/../outside_victim.txt"),
        ("sub/mid", b'2', b"", "up"),
        ("sub/up", b'2', b"", ".."),
    ]);
    tmp.write("rev_multi.tar", &rev_multi);
    let res_multi = run_cu(
        "tar",
        &["-xf", "rev_multi.tar", "-C", "extract_multi"],
        Some(tmp.path()),
        None,
    );
    assert!(
        !res_multi.status.success(),
        "multi-hop reverse-order chained symlink escape must exit non-zero"
    );
    assert!(
        fs::symlink_metadata(extract_multi.join("sub/esc")).is_err(),
        "escaping multi-hop symlink extract_multi/sub/esc must be removed"
    );
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");

    // 3. Harmless reverse-order in-root symlink chain must still succeed with exit 0
    let extract_safe = tmp.mkdir("extract_safe");
    let rev_safe = build_raw_tar(&[
        ("a/", b'5', b"", ""),
        ("a/b/", b'5', b"", ""),
        ("a/b/link", b'2', b"", "up/in_root.txt"),
        ("a/b/up", b'2', b"", ".."),
        ("a/in_root.txt", b'0', b"safe_in_root", ""),
    ]);
    tmp.write("rev_safe.tar", &rev_safe);
    let res_safe = run_cu(
        "tar",
        &["-xf", "rev_safe.tar", "-C", "extract_safe"],
        Some(tmp.path()),
        None,
    );
    assert!(
        res_safe.status.success(),
        "harmless reverse-order in-root symlink chain must succeed (stderr: {})",
        stderr_str(&res_safe)
    );
    assert!(
        fs::symlink_metadata(extract_safe.join("a/b/link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read(extract_safe.join("a/b/link")).unwrap(),
        b"safe_in_root"
    );

    // 4. Reverse-order escape followed by a corrupt header must still unlink escaping symlink
    let extract_corrupt = tmp.mkdir("extract_corrupt");
    let mut rev_corrupt = Vec::new();
    rev_corrupt.extend_from_slice(&tar_header("sub/", b'5', 0, ""));
    rev_corrupt.extend_from_slice(&tar_header("sub/esc", b'2', 0, "up/../outside_victim.txt"));
    rev_corrupt.extend_from_slice(&tar_header("sub/up", b'2', 0, ".."));
    rev_corrupt.extend_from_slice(&[0x55u8; 512]);
    tmp.write("rev_corrupt.tar", &rev_corrupt);
    let res_corrupt = run_cu(
        "tar",
        &["-xf", "rev_corrupt.tar", "-C", "extract_corrupt"],
        Some(tmp.path()),
        None,
    );
    assert!(!res_corrupt.status.success());
    assert!(
        fs::symlink_metadata(extract_corrupt.join("sub/esc")).is_err(),
        "escaping symlink must still be unlinked even when archive aborts on a later corrupt header"
    );
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
}
