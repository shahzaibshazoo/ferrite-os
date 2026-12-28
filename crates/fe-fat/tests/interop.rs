//! Volumes made and filled by the tools of the laptop are read here, changed,
//! and read back by the tools.

mod common;

use std::collections::BTreeMap;
use std::process::Command;

use common::*;
use fe_fat::FatType;
use fe_hal::fs::FileSystem;

type Tree = BTreeMap<String, Option<Vec<u8>>>;

fn sample() -> Tree {
    let mut rng = Rng(77);
    let mut tree = Tree::new();
    for dir in [
        "/overlays",
        "/Long Directory Name",
        "/Long Directory Name/deeper",
    ] {
        tree.insert(dir.into(), None);
    }
    let files = [
        ("/config.txt", 40),
        ("/kernel8.img", 900_000),
        ("/EMPTY", 0),
        ("/bcm2711-rpi-4-b.dtb", 55_000),
        ("/overlays/README.TXT", 4096),
        ("/Long Directory Name/Grüße und 日本.txt", 1),
        ("/Long Directory Name/deeper/a b c.d e", 512),
        ("/Long Directory Name/deeper/.profile", 513),
        ("/Long Directory Name/deeper/MiXeD.TxT", 8193),
    ];
    for (path, len) in files {
        tree.insert(path.into(), Some(rng.bytes(len)));
    }
    // Enough similar names to need many numbered short names.
    for i in 0..60 {
        tree.insert(
            format!("/overlays/overlay number {i}.dtbo"),
            Some(rng.bytes(100 + i)),
        );
    }
    tree
}

/// Fills an image with `mmd` and `mcopy`.
fn fill(image: &TempFile, tree: &Tree) {
    for (path, content) in tree {
        match content {
            None => {
                run_ok(mtool("mmd", &image.0).arg(format!("::{path}")));
            }
            Some(data) => {
                let name = image.0.file_name().unwrap().to_str().unwrap();
                let source = TempFile::new(&format!("{name}.source"), data);
                run_ok(
                    mtool("mcopy", &image.0)
                        .arg(&source.0)
                        .arg(format!("::{path}")),
                );
            }
        }
    }
}

fn round_trip(name: &str, mib: usize, args: &[&str], want: FatType) {
    let image = TempFile::new(name, &vec![0; mib * MIB]);
    run_ok(
        Command::new("/usr/sbin/mkfs.vfat")
            .args(args)
            .args(["-n", "LAPTOP"])
            .arg(&image.0),
    );
    let mut expect = sample();
    fill(&image, &expect);

    let disk = image.load();
    let fs = mount(&disk);
    assert_eq!(fs.fat_type(), want);
    assert_eq!(fs.label(), "LAPTOP");
    assert!(fs.was_clean());
    assert!(tree(&fs) == expect, "what mcopy wrote reads differently");

    // Change all sorts of things in what another system made.
    let root = fs.root();
    let long = path(&fs, "Long Directory Name").unwrap();
    let overlays = path(&fs, "overlays").unwrap();
    let kernel = path(&fs, "kernel8.img").unwrap();
    fs.write(kernel, 500_000, &[3; 70_000], NOW).unwrap();
    let data = expect.get_mut("/kernel8.img").unwrap().as_mut().unwrap();
    data[500_000..570_000].fill(3);
    put(&fs, root, "new config.txt", b"arm_64bit=1\n");
    fs.rename(root, "new config.txt", root, "CONFIG.TXT", NOW)
        .unwrap();
    expect.insert("/config.txt".into(), Some(b"arm_64bit=1\n".to_vec()));
    for i in (0..60).step_by(2) {
        let name = format!("overlay number {i}.dtbo");
        fs.unlink(overlays, &name, NOW).unwrap();
        expect.remove(&format!("/overlays/{name}"));
    }
    for i in 100..140 {
        let name = format!("overlay number {i}.dtbo");
        put(&fs, overlays, &name, &[i as u8; 300]);
        expect.insert(format!("/overlays/{name}"), Some(vec![i as u8; 300]));
    }
    // Move a directory with its contents to the root.
    fs.rename(long, "deeper", root, "Moved Up", NOW).unwrap();
    let moved: Vec<String> = expect
        .keys()
        .filter(|k| k.starts_with("/Long Directory Name/deeper"))
        .cloned()
        .collect();
    for k in moved {
        let v = expect.remove(&k).unwrap();
        expect.insert(k.replace("/Long Directory Name/deeper", "/Moved Up"), v);
    }
    assert!(tree(&fs) == expect);
    fs.unmount().unwrap();
    drop(fs);

    let report = check(&disk.snapshot());
    assert!(
        report.cross_links.is_empty() && report.broken.is_empty() && report.sizes.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.lost, 0);
    assert_clean(&disk, &format!("after-{name}"));
    let after = TempFile::new(&format!("read-{name}"), &disk.snapshot());
    let seen = mtools_tree(&after.0, name);
    assert_eq!(
        seen.keys().collect::<Vec<_>>(),
        expect.keys().collect::<Vec<_>>()
    );
    assert!(seen == expect, "mcopy reads other contents");
}

#[test]
fn fat32_from_the_laptop() {
    round_trip("laptop32.img", 40, &["-F", "32", "-s", "1"], FatType::Fat32);
}

#[test]
fn large_sectors() {
    round_trip(
        "laptop4k.img",
        24,
        &["-F", "16", "-S", "4096", "-s", "1"],
        FatType::Fat16,
    );
}

#[test]
fn fat16_from_the_laptop() {
    round_trip("laptop16.img", 16, &["-F", "16"], FatType::Fat16);
}

#[test]
fn fat12_from_the_laptop() {
    round_trip("laptop12.img", 4, &["-F", "12", "-s", "4"], FatType::Fat12);
}

#[test]
fn a_single_table_and_large_clusters() {
    round_trip(
        "laptop1fat.img",
        64,
        &["-F", "16", "-f", "1", "-s", "32"],
        FatType::Fat16,
    );
}
