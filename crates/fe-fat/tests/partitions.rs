//! Partition tables against `sfdisk`, and telling file systems apart against
//! the tools that make them.

mod common;

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_fat::{
    ALIGNMENT, Content, FatType, Kind, MbrPartition, MkfsOptions, Scheme, Table, detect, mbr_type,
    read_table, write_mbr,
};
use fe_hal::fs::FileSystem;
use fe_hal::mock::RamDisk;
use fe_hal::{BlockDevice, BlockError};

fn disk_of(mib: usize) -> Arc<RamDisk> {
    Arc::new(RamDisk::new(mib * MIB))
}

/// Runs `sfdisk` with a script on an image of `disk` and returns the result.
fn sfdisk_write(disk: &RamDisk, name: &str, script: &str) -> Arc<RamDisk> {
    let image = TempFile::new(name, &disk.snapshot());
    let mut child = Command::new("/usr/sbin/sfdisk")
        .arg("--no-reread")
        .arg("--no-tell-kernel")
        .arg(&image.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    image.load()
}

/// Number, start, size, type and bootable flag.
type Listed = (u32, u64, u64, String, bool);

/// The kind of table and the partitions as `sfdisk -d` lists them.
fn sfdisk_read(disk: &RamDisk, name: &str) -> (String, Vec<Listed>) {
    let image = TempFile::new(name, &disk.snapshot());
    let text = run_ok(Command::new("/usr/sbin/sfdisk").arg("-d").arg(&image.0));
    let prefix = image.0.to_str().unwrap().to_string();
    let label = text
        .lines()
        .find_map(|l| l.strip_prefix("label: "))
        .unwrap_or("")
        .to_string();
    let parts = text
        .lines()
        .filter_map(|l| l.strip_prefix(&prefix))
        .filter_map(|l| {
            let (number, fields) = l.split_once(':')?;
            let field = |key: &str| {
                fields.split(',').find_map(|f| {
                    let (k, v) = f.trim().split_once('=')?;
                    (k == key).then(|| v.trim().to_string())
                })
            };
            Some((
                number.trim().parse().ok()?,
                field("start")?.parse().ok()?,
                field("size")?.parse().ok()?,
                field("type")?,
                fields.contains("bootable"),
            ))
        })
        .collect();
    (label, parts)
}

fn mbr(table: &Table) -> Vec<(u32, u64, u64, u8, bool)> {
    table
        .entries
        .iter()
        .map(|e| {
            let Kind::Mbr(kind) = e.kind else {
                panic!("not an MBR entry")
            };
            (e.number, e.start, e.blocks, kind, e.bootable)
        })
        .collect()
}

#[test]
fn an_mbr_written_here_is_read_by_sfdisk() {
    let disk = disk_of(64);
    patch(&disk, 0, &[0xFA; 440]);
    patch(&disk, 440, &0xCAFE_F00Du32.to_le_bytes());
    let first = ALIGNMENT / 512;
    let parts = [
        MbrPartition {
            bootable: true,
            kind: mbr_type::FAT32_LBA,
            start: first,
            blocks: 40_960,
        },
        MbrPartition {
            bootable: false,
            kind: mbr_type::LINUX,
            start: first + 40_960,
            blocks: 40_960,
        },
        MbrPartition {
            bootable: false,
            kind: mbr_type::LINUX_SWAP,
            start: first + 81_920,
            blocks: 8192,
        },
        MbrPartition {
            bootable: false,
            kind: mbr_type::NTFS,
            start: 2048,
            blocks: 2048,
        },
    ];
    write_mbr(disk.as_ref(), &parts, None).unwrap();
    let data = disk.snapshot();
    assert_eq!(&data[..440], [0xFA; 440], "boot code is kept");

    let (label, seen) = sfdisk_read(&disk, "mbr.img");
    assert_eq!(label, "dos");
    let want: Vec<_> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            (
                i as u32 + 1,
                p.start,
                p.blocks,
                format!("{:x}", p.kind),
                p.bootable,
            )
        })
        .collect();
    assert_eq!(seen, want);
    let image = TempFile::new("mbr-verify.img", &data);
    let verify = run_ok(
        Command::new("/usr/sbin/sfdisk")
            .arg("--verify")
            .arg(&image.0),
    );
    assert!(verify.contains("No errors"), "{verify}");

    let table = read_table(disk.as_ref()).unwrap();
    assert_eq!(
        table.scheme,
        Scheme::Mbr {
            signature: 0xCAFE_F00D
        }
    );
    assert_eq!(table.problems, [] as [&str; 0]);
    assert_eq!(table.entries[0].kind.describe(), "FAT32");
    assert_eq!(mbr(&table).len(), 4);

    write_mbr(disk.as_ref(), &parts[..1], Some(7)).unwrap();
    let table = read_table(disk.as_ref()).unwrap();
    assert_eq!(table.scheme, Scheme::Mbr { signature: 7 });
    assert_eq!(table.entries.len(), 1);
}

#[test]
fn write_mbr_refuses_bad_layouts() {
    let disk = disk_of(8);
    let part = |start, blocks| MbrPartition {
        bootable: false,
        kind: mbr_type::LINUX,
        start,
        blocks,
    };
    let bad: [&[MbrPartition]; 8] = [
        &[part(0, 10)],
        &[part(1, 0)],
        &[part(16_000, 1000)],
        &[part(2048, u64::MAX)],
        &[part(2048, 100), part(2147, 100)],
        &[part(100, 1); 5],
        &[MbrPartition {
            kind: 0,
            ..part(1, 1)
        }],
        &[MbrPartition {
            kind: mbr_type::EXTENDED,
            ..part(1, 100)
        }],
    ];
    for parts in bad {
        assert_eq!(
            write_mbr(disk.as_ref(), parts, None),
            Err(Errno::EINVAL),
            "{parts:?}"
        );
    }
    assert_eq!(writes(&disk), 0);
}

#[test]
fn logical_partitions_written_by_sfdisk_are_read() {
    let script = "label: dos\nlabel-id: 0x1234abcd\n\
        start=2048, size=8192, type=c, bootable\n\
        start=10240, size=100000, type=5\n\
        start=12288, size=4096, type=83\n\
        start=18432, size=4096, type=82\n\
        start=24576, size=20000, type=7\n\
        start=111000, size=2000, type=83\n";
    let disk = sfdisk_write(&disk_of(64), "logical.img", script);
    let table = read_table(disk.as_ref()).unwrap();
    assert_eq!(table.problems, [] as [&str; 0]);
    let mut got = mbr(&table);
    got.sort_unstable();
    let (_, mut theirs) = sfdisk_read(&disk, "logical-read.img");
    theirs.sort_unstable();
    assert_eq!(
        got,
        theirs
            .iter()
            .map(|(n, s, l, t, b)| (*n, *s, *l, u8::from_str_radix(t, 16).unwrap(), *b))
            .collect::<Vec<_>>()
    );
    assert_eq!(got.len(), 6);
    assert_eq!(got[2], (3, 111_000, 2000, 0x83, false));
    assert_eq!(got[3], (5, 12_288, 4096, 0x83, false));
}

#[test]
fn damaged_extended_partitions_end_the_search() {
    let script = "label: dos\n\
        start=2048, size=60000, type=5\n\
        start=4096, size=1000, type=83\n\
        start=8192, size=1000, type=83\n";
    let good = sfdisk_write(&disk_of(32), "ebr.img", script);
    assert_eq!(read_table(good.as_ref()).unwrap().entries.len(), 3);
    // The second record links back to the first.
    let data = good.snapshot();
    let link = 2048 * 512 + 446 + 16;
    let next = u32::from_le_bytes(data[link + 8..link + 12].try_into().unwrap());
    let second = (2048 + next as usize) * 512 + 446 + 16;
    for target in [0u32, next, u32::MAX] {
        let disk = copy(&good);
        let mut entry = [0; 16];
        entry[4] = 5;
        entry[8..12].copy_from_slice(&target.to_le_bytes());
        entry[12] = 1;
        patch(&disk, second, &entry);
        let table = read_table(disk.as_ref()).unwrap();
        assert_eq!(table.entries.len(), 3, "{target}");
    }
    // No signature where a record should be.
    let disk = copy(&good);
    patch(&disk, 2048 * 512 + 510, &[0, 0]);
    let table = read_table(disk.as_ref()).unwrap();
    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.problems, ["damaged extended partition"]);
}

#[test]
fn overlapping_and_outside_partitions_are_left_out() {
    let disk = disk_of(8);
    write_mbr(
        disk.as_ref(),
        &[
            MbrPartition {
                bootable: false,
                kind: 0x83,
                start: 100,
                blocks: 100,
            },
            MbrPartition {
                bootable: false,
                kind: 0x83,
                start: 300,
                blocks: 100,
            },
        ],
        None,
    )
    .unwrap();
    // Make the second start inside the first, then past the end.
    for (start, problem) in [
        (150u32, "partitions overlap"),
        (1 << 30, "partition outside its range"),
        (0, "partition outside its range"),
    ] {
        patch(&disk, 446 + 16 + 8, &start.to_le_bytes());
        let table = read_table(disk.as_ref()).unwrap();
        assert_eq!(mbr(&table), [(1, 100, 100, 0x83, false)]);
        assert_eq!(table.problems, [problem]);
    }
    // A status byte that is neither value: not a partition table at all.
    patch(&disk, 446, &[0x12]);
    assert_eq!(read_table(disk.as_ref()).unwrap().scheme, Scheme::None);
}

const GPT: &str = "label: gpt\nlabel-id: 11111111-2222-3333-4444-555555555555\n\
    start=2048, size=8192, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI boot\", uuid=AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE\n\
    start=10240, size=20480, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"Daten ü\"\n\
    start=30720, size=1000, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\n";

#[test]
fn a_gpt_written_by_sfdisk_is_read_with_both_headers() {
    let good = sfdisk_write(&disk_of(32), "gpt.img", GPT);
    let check = |disk: &RamDisk, problems: &[&str]| {
        let table = read_table(disk).unwrap();
        let Scheme::Gpt { disk: id } = table.scheme else {
            panic!("{:?}", table.scheme)
        };
        assert_eq!(id.to_string(), "11111111-2222-3333-4444-555555555555");
        assert_eq!(table.problems, problems);
        let parts: Vec<_> = table
            .entries
            .iter()
            .map(|e| {
                (
                    e.number,
                    e.start,
                    e.blocks,
                    e.name.as_str(),
                    e.kind.describe(),
                )
            })
            .collect();
        assert_eq!(
            parts,
            [
                (1, 2048, 8192, "EFI boot", "EFI system"),
                (2, 10240, 20480, "Daten ü", "Linux"),
                (3, 30720, 1000, "", "Basic data"),
            ]
        );
        assert_eq!(
            table.entries[0].id.unwrap().to_string(),
            "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"
        );
    };
    check(&good, &[]);

    let last = good.block_count() as usize - 1;
    // A changed header, then changed entries: the checksums notice both.
    for at in [512 + 40, 1024 + 32] {
        let disk = copy(&good);
        patch(&disk, at, &[0x5A]);
        check(&disk, &["the primary GPT is damaged, using the backup"]);
    }
    let disk = copy(&good);
    patch(&disk, last * 512 + 40, &[0x5A]);
    check(&disk, &["the backup GPT is damaged"]);
    patch(&disk, 512, b"nothing here");
    assert_eq!(read_table(disk.as_ref()), Err(Errno::EINVAL));

    // Copied to a larger disk, the backup is where the primary says.
    let mut data = good.snapshot();
    data.resize(data.len() + MIB, 0);
    check(&RamDisk::from_vec(data), &[]);

    // A new MBR leaves no GPT behind.
    let disk = copy(&good);
    write_mbr(
        disk.as_ref(),
        &[MbrPartition {
            bootable: false,
            kind: mbr_type::FAT32_LBA,
            start: 8192,
            blocks: 8192,
        }],
        None,
    )
    .unwrap();
    let data = disk.snapshot();
    assert!(!data.windows(8).any(|w| w == b"EFI PART"));
    let (label, seen) = sfdisk_read(&disk, "gpt-to-mbr.img");
    assert_eq!((label.as_str(), seen.len()), ("dos", 1));
}

#[test]
fn damaged_tables_never_panic() {
    let mbr_disk = sfdisk_write(
        &disk_of(8),
        "fuzz-mbr.img",
        "label: dos\nstart=2048, size=10000, type=5\nstart=4096, size=1000, type=83\n",
    );
    let gpt_disk = sfdisk_write(
        &disk_of(8),
        "fuzz-gpt.img",
        "label: gpt\nstart=2048, size=1000\n",
    );
    let mut rng = Rng(0xBAD);
    for (disk, spots) in [(&mbr_disk, [0usize, 2048 * 512]), (&gpt_disk, [512, 1024])] {
        for _ in 0..1500 {
            let damaged = copy(disk);
            for _ in 0..1 + rng.below(8) {
                let at = spots[rng.below(2)] + rng.below(512);
                patch(&damaged, at, &[rng.next() as u8]);
            }
            if let Ok(table) = read_table(damaged.as_ref()) {
                for e in &table.entries {
                    assert!(e.start + e.blocks <= damaged.block_count());
                }
            }
        }
    }
}

/// Part of another disk.
struct View {
    disk: Arc<RamDisk>,
    start: u64,
    blocks: u64,
}

impl BlockDevice for View {
    fn block_count(&self) -> u64 {
        self.blocks
    }
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        assert!(lba + buf.len() as u64 / 512 <= self.blocks);
        self.disk.read_blocks(self.start + lba, buf)
    }
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        assert!(lba + buf.len() as u64 / 512 <= self.blocks);
        self.disk.write_blocks(self.start + lba, buf)
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush()
    }
}

#[test]
fn a_boot_stick_as_the_image_builder_makes_it() {
    let disk = disk_of(96);
    let start = ALIGNMENT / 512;
    let blocks = disk.block_count() - start;
    write_mbr(
        disk.as_ref(),
        &[MbrPartition {
            bootable: true,
            kind: mbr_type::FAT32_LBA,
            start,
            blocks,
        }],
        Some(0x0BAD_CAFE),
    )
    .unwrap();
    let view = Arc::new(View {
        disk: disk.clone(),
        start,
        blocks,
    });
    let options = MkfsOptions {
        label: "BOOT",
        volume_id: 1,
        hidden_sectors: start as u32,
        ..MkfsOptions::default()
    };
    assert_eq!(fe_fat::mkfs(view.clone(), &options), Ok(FatType::Fat32));
    let fs = Fs::mount(view.clone(), Default::default()).unwrap();
    put(&fs, fs.root(), "config.txt", b"arm_64bit=1\n");
    put(&fs, fs.root(), "kernel8.img", &[0xD5; 200_000]);
    fs.unmount().unwrap();

    assert_eq!(detect(disk.as_ref(), start, blocks), Ok(Content::Fat32));
    let image = TempFile::new("stick.img", &disk.snapshot());
    let blkid = run_ok(
        Command::new("/usr/sbin/blkid")
            .args(["-p", "-O", &ALIGNMENT.to_string()])
            .arg(&image.0),
    );
    assert!(
        blkid.contains("TYPE=\"vfat\"") && blkid.contains("LABEL=\"BOOT\""),
        "{blkid}"
    );
    let at = format!("{}@@{ALIGNMENT}", image.0.display());
    let listing = run_ok(&mut mtool("mdir", std::path::Path::new(&at)));
    assert!(
        listing.contains("kernel8") && listing.contains("config"),
        "{listing}"
    );
}

#[test]
fn a_volume_without_partitions_has_no_table() {
    let disk = formatted(8 * MIB, FatType::Fat16, 2);
    let table = read_table(disk.as_ref()).unwrap();
    assert_eq!((table.scheme, table.entries.len()), (Scheme::None, 0));
    // Repartitioning it clears the old boot sector, or it would still be seen.
    write_mbr(disk.as_ref(), &[], None).unwrap();
    assert!(disk.snapshot()[..446].iter().all(|&b| b == 0));
    assert_eq!(detect(disk.as_ref(), 0, 16_384), Ok(Content::Unknown));
    assert_eq!(
        read_table(disk_of(1).as_ref()).unwrap().scheme,
        Scheme::None
    );
}

#[test]
fn file_systems_are_told_apart() {
    let cases: [(&str, &[&str], usize, Content); 10] = [
        ("/usr/sbin/mkfs.ext2", &["-q", "-F"], 4, Content::Ext2),
        ("/usr/sbin/mkfs.ext3", &["-q", "-F"], 8, Content::Ext3),
        ("/usr/sbin/mkfs.ext4", &["-q", "-F"], 8, Content::Ext4),
        ("/usr/sbin/mkfs.vfat", &["-F", "12"], 2, Content::Fat12),
        (
            "/usr/sbin/mkfs.vfat",
            &["-F", "16", "-s", "1"],
            8,
            Content::Fat16,
        ),
        (
            "/usr/sbin/mkfs.vfat",
            &["-F", "32", "-s", "1"],
            40,
            Content::Fat32,
        ),
        ("/usr/sbin/mkfs.exfat", &[], 8, Content::ExFat),
        ("/usr/sbin/mkfs.ntfs", &["-q", "-F", "-f"], 4, Content::Ntfs),
        ("/usr/sbin/mkswap", &["-q"], 2, Content::Swap),
        ("/usr/sbin/mkswap", &["-q", "-p", "16384"], 2, Content::Swap),
    ];
    for (tool, args, mib, want) in cases {
        let image = TempFile::new("probe.img", &vec![0; mib * MIB]);
        run_ok(Command::new(tool).args(args).arg(&image.0));
        let disk = image.load();
        let blocks = disk.block_count();
        assert_eq!(
            detect(disk.as_ref(), 0, blocks),
            Ok(want),
            "{tool} {args:?}"
        );
        assert_eq!(read_table(disk.as_ref()).unwrap().scheme, Scheme::None);
    }
    let disk = disk_of(1);
    assert_eq!(detect(disk.as_ref(), 0, 2048), Ok(Content::Unknown));
    assert_eq!(detect(disk.as_ref(), 2047, 1), Ok(Content::Unknown));
    assert_eq!(detect(disk.as_ref(), 2048, 1), Err(Errno::EINVAL));
    assert_eq!(detect(disk.as_ref(), u64::MAX, 2), Err(Errno::EINVAL));
    assert!(Content::Fat16.is_fat() && !Content::ExFat.is_fat());
}
