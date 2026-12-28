//! Track 15 integration tests for disk image creation, host filesystem
//! validation (`sfdisk`, `fsck.vfat`, `e2fsck`, `mdir`), and `fe-users`
//! Argon2id password hashing.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use xtask::config::{DisplayResolution, ImageConfig, SetupConf, valid_argon2id_phc};
use xtask::image::{
    BootInputs, build_disk_image, compute_partition_layout, hash_password_with_fe_users,
};
use xtask::paths::{
    BOOT_FIRMWARE_FILES, BOOT_PARTITION_SIZE_BYTES, CONFIG_TXT_NAME, KERNEL_IMAGE_NAME,
    SECTOR_SIZE, SETUP_CONF_NAME, SYSTEM_IMAGE_NAME, WorkspacePaths,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ferrite-xtask-it-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create integration temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Copies a byte slice from `src` into a sparse file at `dst` (skipping all-zero
/// chunks so extracting a 256 MiB partition takes milliseconds).
fn extract_partition_sparse(src: &Path, offset: u64, len: u64, dst: &Path) {
    let mut reader = File::open(src).expect("open disk image");
    reader
        .seek(SeekFrom::Start(offset))
        .expect("seek to partition start");
    let mut writer = File::create(dst).expect("create partition slice");
    writer.set_len(len).expect("size partition slice");

    let mut buf = vec![0u8; 1024 * 1024];
    let mut pos = 0u64;
    while pos < len {
        let want = usize::try_from((len - pos).min(buf.len() as u64)).unwrap();
        reader.read_exact(&mut buf[..want]).expect("read slice");
        if buf[..want].iter().any(|&b| b != 0) {
            writer.seek(SeekFrom::Start(pos)).expect("seek slice");
            writer.write_all(&buf[..want]).expect("write slice");
        }
        pos += want as u64;
    }
    writer.flush().expect("flush slice");
}

fn run_host_tool(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("failed to run {program}: {err}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{program} {:?} failed ({})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        args,
        output.status
    );
    stdout
}

#[test]
fn builds_sparse_mbr_image_and_passes_sfdisk_fsck_vfat_e2fsck_and_mdir() {
    let paths = WorkspacePaths::discover();
    let tmp = TempDir::new("mbr");

    let dummy_kernel = tmp.path.join(KERNEL_IMAGE_NAME);
    let dummy_system = tmp.path.join(SYSTEM_IMAGE_NAME);
    fs::write(&dummy_kernel, vec![0xA5u8; 64 * 1024]).expect("write dummy kernel");
    fs::write(&dummy_system, vec![0x5Au8; 128 * 1024]).expect("write dummy system");

    let mut setup = SetupConf::new("ferrite");
    setup.password_hash = Some(
        "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNo".into(),
    );
    setup.ssh_key = Some(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl test@host"
            .into(),
    );
    setup.hostname = "ferrite-pi".into();
    setup.timezone = "UTC".into();
    setup.keyboard = "us".into();
    setup.theme = "core-light".into();

    let image_path = tmp.path.join("ferrite.img");
    let size_bytes = 336 * 1024 * 1024;
    let boot_size_bytes = BOOT_PARTITION_SIZE_BYTES;

    let cfg = ImageConfig {
        output: image_path.clone(),
        size_bytes,
        boot_size_bytes,
        resolution: DisplayResolution::Hd720,
        sparse: true,
        setup: Some(setup),
        prompt_password: false,
    };
    let inputs = BootInputs {
        firmware_dir: paths.firmware_dir(),
        kernel_image: dummy_kernel,
        system_image: dummy_system,
    };

    build_disk_image(&cfg, &inputs).expect("build_disk_image");

    // Verify logical size and sparseness (when the host filesystem reports sparse holes).
    let meta = fs::metadata(&image_path).expect("stat disk image");
    assert_eq!(meta.len(), size_bytes);
    let probe_path = tmp.path.join("sparse-probe.bin");
    let probe_file = File::create(&probe_path).expect("create sparse probe");
    probe_file.set_len(1024 * 1024).expect("set probe len");
    drop(probe_file);
    let probe_blocks = fs::metadata(&probe_path).expect("stat probe").blocks() * 512;
    if probe_blocks < 512 * 1024 {
        let allocated_bytes = meta.blocks() * 512;
        assert!(
            allocated_bytes < size_bytes / 2,
            "expected sparse image (< {} bytes allocated), got {} bytes",
            size_bytes / 2,
            allocated_bytes
        );
    }

    // 1. sfdisk -l checks MBR geometry and both partition types.
    let img_str = image_path.to_str().unwrap();
    let sfdisk_out = run_host_tool("sfdisk", &["-l", img_str]);
    assert!(sfdisk_out.contains("Disklabel type: dos"), "{sfdisk_out}");
    assert!(sfdisk_out.contains("W95 FAT32 (LBA)"), "{sfdisk_out}");
    assert!(sfdisk_out.contains("Linux"), "{sfdisk_out}");

    // 2. mdir inspects FAT32 root directory directly via @@offset.
    let (p1, p2) = compute_partition_layout(size_bytes, boot_size_bytes).expect("layout");
    let p1_offset = p1.start * SECTOR_SIZE;
    let p1_len = p1.blocks * SECTOR_SIZE;
    let p2_offset = p2.start * SECTOR_SIZE;
    let p2_len = p2.blocks * SECTOR_SIZE;

    let mtools_spec = format!("{img_str}@@{p1_offset}");
    let mdir_out = run_host_tool("mdir", &["-i", &mtools_spec, "::"]);
    assert!(mdir_out.contains("Volume in drive : is BOOT"), "{mdir_out}");
    let mdir_bare = run_host_tool("mdir", &["-b", "-i", &mtools_spec, "::"]);
    let bare_lines: Vec<String> = mdir_bare
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .collect();
    for expected in BOOT_FIRMWARE_FILES.iter().copied().chain([
        CONFIG_TXT_NAME,
        KERNEL_IMAGE_NAME,
        SYSTEM_IMAGE_NAME,
        SETUP_CONF_NAME,
    ]) {
        let want = format!("::/{}", expected.to_ascii_lowercase());
        assert!(
            bare_lines.iter().any(|l| l == &want),
            "expected {want} in mdir -b output:\n{mdir_bare}"
        );
    }

    // Verify config.txt and setup.conf contents via mtype.
    let config_txt = run_host_tool("mtype", &["-i", &mtools_spec, "::config.txt"]);
    assert!(
        config_txt.contains("kernel_address=0x200000"),
        "{config_txt}"
    );
    assert!(
        config_txt.contains("initramfs system.img 0x02000000"),
        "{config_txt}"
    );
    assert!(config_txt.contains("hdmi_force_hotplug=1"), "{config_txt}");
    assert!(config_txt.contains("disable_overscan=1"), "{config_txt}");

    let setup_txt = run_host_tool("mtype", &["-i", &mtools_spec, "::setup.conf"]);
    assert!(setup_txt.contains("user = ferrite"), "{setup_txt}");
    assert!(
        setup_txt.contains("password_hash = $argon2id$"),
        "{setup_txt}"
    );
    assert!(
        !setup_txt.lines().any(|l| l.starts_with("password =")),
        "plaintext password must never be written to setup.conf:\n{setup_txt}"
    );

    // 3. fsck.vfat -n validates FAT32 boot partition.
    let p1_path = tmp.path.join("p1.fat32");
    extract_partition_sparse(&image_path, p1_offset, p1_len, &p1_path);
    let fsck_out = run_host_tool("fsck.vfat", &["-n", p1_path.to_str().unwrap()]);
    assert!(
        fsck_out.contains("files") || fsck_out.contains("clusters"),
        "{fsck_out}"
    );

    // 4. e2fsck -fn validates ext2 ferrite-data partition.
    let p2_path = tmp.path.join("p2.ext2");
    extract_partition_sparse(&image_path, p2_offset, p2_len, &p2_path);
    let e2fsck_out = run_host_tool("e2fsck", &["-fn", p2_path.to_str().unwrap()]);
    assert!(
        e2fsck_out.contains("ferrite-data") || e2fsck_out.contains("Pass 5"),
        "{e2fsck_out}"
    );
}

#[test]
fn fe_users_password_hashing_produces_valid_argon2id_phc() {
    let paths = WorkspacePaths::discover();
    let hash = hash_password_with_fe_users(&paths, "ferrite-test-pass-123")
        .expect("hash_password_with_fe_users");
    assert!(
        valid_argon2id_phc(&hash),
        "expected valid argon2id PHC string, got: {hash}"
    );
}

#[test]
fn fe_users_password_hashing_is_safe_under_concurrent_invocations() {
    let p1 = WorkspacePaths::discover();
    let p2 = p1.clone();
    let t1 =
        std::thread::spawn(move || hash_password_with_fe_users(&p1, "concurrent-pass-one-123"));
    let t2 =
        std::thread::spawn(move || hash_password_with_fe_users(&p2, "concurrent-pass-two-456"));
    let h1 = t1.join().expect("thread 1 panicked").expect("hash 1");
    let h2 = t2.join().expect("thread 2 panicked").expect("hash 2");
    assert!(valid_argon2id_phc(&h1), "invalid hash 1: {h1}");
    assert!(valid_argon2id_phc(&h2), "invalid hash 2: {h2}");
    assert_ne!(h1, h2);
}
