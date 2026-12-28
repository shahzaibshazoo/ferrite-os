//! Random operations compared with a model, then judged by the tools of the
//! laptop.

mod common;

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_fat::FatType;
use fe_hal::fs::{FileSystem, FileType, Ino};
use fe_hal::mock::RamDisk;

/// Names with everything that needs care. No two are equal ignoring case and
/// none looks like a generated short name. `mtools` cannot read characters
/// outside the basic plane, so there are none here.
const NAMES: &[&str] = &[
    "a",
    "B.TXT",
    "readme.md",
    "ReadMe First.txt",
    "kernel8.img",
    "config.txt",
    "Some Long File Name.dat",
    "another long file name.dat",
    "überraschung",
    "日本語のファイル.txt",
    ".hidden",
    "x+y=z,[1];.log",
    "dots.in.the.name.tar.gz",
    " leading space",
    "UPPER.BIN",
    "lower.bin",
    "a very long name that goes on and on and on, far past what a single entry can hold, and then some more to need many of them.extension",
];

#[derive(Debug)]
struct Item {
    /// Spelling of each component.
    name: String,
    ino: Ino,
    /// `None` for a directory.
    data: Option<Vec<u8>>,
}

/// Items by folded path.
type Model = BTreeMap<String, Item>;

fn key(parent: &str, name: &str) -> String {
    format!("{parent}/{}", name.to_lowercase())
}

fn parent_of(k: &str) -> &str {
    &k[..k.rfind('/').unwrap()]
}

fn ino_of(model: &Model, fs: &Fs, dir: &str) -> Ino {
    if dir.is_empty() {
        fs.root()
    } else {
        model[dir].ino
    }
}

fn has_children(model: &Model, dir: &str) -> bool {
    let prefix = format!("{dir}/");
    model.keys().any(|k| k.starts_with(&prefix))
}

/// Compares everything the file system says with the model.
fn verify(fs: &Fs, model: &Model) {
    let mut dirs = vec![String::new()];
    dirs.extend(
        model
            .iter()
            .filter(|(_, i)| i.data.is_none())
            .map(|(k, _)| k.clone()),
    );
    for dir in &dirs {
        let dir_ino = ino_of(model, fs, dir);
        let mut seen: Vec<_> = list(fs, dir_ino)
            .into_iter()
            .map(|(name, ino, kind)| (name, ino, kind == FileType::Dir))
            .collect();
        seen.sort();
        let mut want: Vec<_> = model
            .iter()
            .filter(|(k, _)| parent_of(k) == dir)
            .map(|(_, i)| (i.name.clone(), i.ino, i.data.is_none()))
            .collect();
        want.sort();
        assert_eq!(seen, want, "listing of {dir:?}");
        for (name, ino, _) in want {
            assert_eq!(fs.lookup(dir_ino, &name), Ok(ino), "{dir}/{name}");
            assert_eq!(fs.lookup(dir_ino, &name.to_uppercase()), Ok(ino), "{name}");
        }
    }
    for item in model.values() {
        let stat = fs.stat(item.ino).unwrap();
        match &item.data {
            Some(data) => {
                assert_eq!(stat.size, data.len() as u64, "{}", item.name);
                assert!(contents(fs, item.ino) == *data, "contents of {}", item.name);
            }
            None => assert_eq!(stat.kind, FileType::Dir),
        }
    }
}

fn expected_tree(model: &Model) -> BTreeMap<String, Option<Vec<u8>>> {
    model
        .iter()
        .map(|(k, item)| {
            // Replace each folded component with the stored spelling.
            let mut path = String::new();
            let mut at = String::new();
            for part in k.split('/').skip(1) {
                at = format!("{at}/{part}");
                path = format!("{path}/{}", model[&at].name);
            }
            (path, item.data.clone())
        })
        .collect()
}

/// Records what `create` or `mkdir` should have done.
fn new_item(
    model: &mut Model,
    key: String,
    name: &str,
    got: fe_abi::Result<Ino>,
    data: Option<Vec<u8>>,
    step: usize,
) {
    match model.entry(key) {
        Entry::Occupied(_) => assert_eq!(got, Err(Errno::EEXIST), "step {step}"),
        Entry::Vacant(free) => {
            free.insert(Item {
                name: name.into(),
                ino: got.unwrap(),
                data,
            });
        }
    }
}

fn random_ops(disk: Arc<RamDisk>, seed: u64, steps: usize, max_file: usize, image: &str) {
    let mut fs = mount(&disk);
    let mut model = Model::new();
    let mut rng = Rng(seed);
    // Files that are kept open, with what they must still hold after removal.
    let mut open: Vec<Ino> = Vec::new();
    let mut orphans: BTreeMap<Ino, Vec<u8>> = BTreeMap::new();
    for step in 0..steps {
        let dirs: Vec<String> = std::iter::once(String::new())
            .chain(
                model
                    .iter()
                    .filter(|(k, i)| i.data.is_none() && k.matches('/').count() < 4)
                    .map(|(k, _)| k.clone()),
            )
            .collect();
        let dir = dirs[rng.below(dirs.len())].clone();
        let dir_ino = ino_of(&model, &fs, &dir);
        let name = NAMES[rng.below(NAMES.len())];
        let k = key(&dir, name);
        let existing = |rng: &mut Rng, model: &Model| {
            let keys: Vec<&String> = model.keys().collect();
            (!keys.is_empty()).then(|| keys[rng.below(keys.len())].clone())
        };
        match rng.below(12) {
            0..2 => {
                let got = fs.create(dir_ino, name, node());
                new_item(&mut model, k, name, got, Some(Vec::new()), step);
            }
            2 => {
                let got = fs.mkdir(dir_ino, name, node());
                new_item(&mut model, k, name, got, None, step);
            }
            3..6 => {
                let Some(k) = existing(&mut rng, &model) else {
                    continue;
                };
                let item = model.get_mut(&k).unwrap();
                let Some(data) = &mut item.data else {
                    assert_eq!(fs.write(item.ino, 0, b"x", NOW), Err(Errno::EISDIR));
                    continue;
                };
                let offset = match rng.below(4) {
                    0 => data.len(),
                    1 => rng.below(data.len() + 1),
                    // Past the end, the gap must read as zeros.
                    2 => data.len() + rng.below(5000),
                    _ => 0,
                };
                let len = 1 + rng.below(max_file / 4);
                if offset + len > max_file {
                    continue;
                }
                let bytes = rng.bytes(len);
                assert_eq!(fs.write(item.ino, offset as u64, &bytes, NOW), Ok(len));
                if data.len() < offset + len {
                    data.resize(offset + len, 0);
                }
                data[offset..offset + len].copy_from_slice(&bytes);
            }
            6 => {
                let Some(k) = existing(&mut rng, &model) else {
                    continue;
                };
                let item = model.get_mut(&k).unwrap();
                if let Some(data) = &mut item.data {
                    let size = match rng.below(3) {
                        0 => 0,
                        1 => rng.below(data.len() + 1),
                        _ => data.len() + rng.below(3000),
                    };
                    fs.truncate(item.ino, size as u64, NOW).unwrap();
                    data.resize(size, 0);
                }
            }
            7 => {
                let Some(k) = existing(&mut rng, &model) else {
                    continue;
                };
                let parent = ino_of(&model, &fs, parent_of(&k));
                let item = &model[&k];
                // Removal by the upper case spelling must work as well.
                let name = item.name.to_uppercase();
                if item.data.is_some() {
                    assert_eq!(fs.rmdir(parent, &name, NOW), Err(Errno::ENOTDIR));
                    fs.unlink(parent, &name, NOW).unwrap();
                    let item = model.remove(&k).unwrap();
                    if open.contains(&item.ino) {
                        orphans.insert(item.ino, item.data.unwrap());
                    } else {
                        assert_eq!(fs.stat(item.ino), Err(Errno::ENOENT));
                    }
                } else {
                    assert_eq!(fs.unlink(parent, &name, NOW), Err(Errno::EISDIR));
                    let got = fs.rmdir(parent, &name, NOW);
                    if has_children(&model, &k) {
                        assert_eq!(got, Err(Errno::ENOTEMPTY));
                    } else {
                        got.unwrap();
                        model.remove(&k);
                    }
                }
            }
            8..10 => {
                let Some(from) = existing(&mut rng, &model) else {
                    continue;
                };
                // Sometimes onto something that exists.
                let to = match existing(&mut rng, &model) {
                    Some(t) if rng.below(3) == 0 => t,
                    _ => k,
                };
                let to_name = model
                    .get(&to)
                    .map_or_else(|| name.to_string(), |i| i.name.clone());
                let (src_dir, dst_dir) = (parent_of(&from).to_string(), parent_of(&to).to_string());
                let is_dir = model[&from].data.is_none();
                if is_dir && to.starts_with(&format!("{from}/")) {
                    continue;
                }
                // The destination directory may sit below the source, the
                // kernel refuses that before it reaches the file system.
                if is_dir && (dst_dir == from || dst_dir.starts_with(&format!("{from}/"))) {
                    continue;
                }
                let old_name = model[&from].name.clone();
                let got = fs.rename(
                    ino_of(&model, &fs, &src_dir),
                    &old_name,
                    ino_of(&model, &fs, &dst_dir),
                    &to_name,
                    NOW,
                );
                if from == to {
                    got.unwrap();
                    continue;
                }
                if let Some(target) = model.get(&to) {
                    let target_dir = target.data.is_none();
                    let want = match (is_dir, target_dir) {
                        (true, false) => Err(Errno::ENOTDIR),
                        (false, true) => Err(Errno::EISDIR),
                        (true, true) if has_children(&model, &to) => Err(Errno::ENOTEMPTY),
                        _ => Ok(()),
                    };
                    assert_eq!(got, want, "step {step}: {from} over {to}");
                    if want.is_err() {
                        continue;
                    }
                    let old = model.remove(&to).unwrap();
                    if open.contains(&old.ino)
                        && let Some(data) = old.data
                    {
                        orphans.insert(old.ino, data);
                    }
                } else {
                    assert_eq!(got, Ok(()), "step {step}: {from} to {to}");
                }
                let mut moved = model.remove(&from).unwrap();
                moved.name = to_name;
                model.insert(to.clone(), moved);
                let prefix = format!("{from}/");
                let below: Vec<String> = model
                    .keys()
                    .filter(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                for k in below {
                    let item = model.remove(&k).unwrap();
                    model.insert(format!("{to}{}", &k[from.len()..]), item);
                }
            }
            10 => {
                if open.len() < 4
                    && let Some(k) = existing(&mut rng, &model)
                    && model[&k].data.is_some()
                {
                    fs.hold(model[&k].ino);
                    open.push(model[&k].ino);
                } else if !open.is_empty() {
                    let ino = open.swap_remove(rng.below(open.len()));
                    fs.forget(ino);
                    if !open.contains(&ino) && orphans.remove(&ino).is_some() {
                        assert_eq!(fs.stat(ino), Err(Errno::ENOENT));
                    }
                }
            }
            _ => match rng.below(20) {
                0 => fs.sync().unwrap(),
                1 => {
                    // A new mount numbers everything again.
                    open.drain(..).for_each(|i| fs.forget(i));
                    orphans.clear();
                    fs.unmount().unwrap();
                    drop(fs);
                    fs = mount(&disk);
                    assert!(fs.was_clean());
                    for k in model.keys().cloned().collect::<Vec<_>>() {
                        let parent = ino_of(&model, &fs, parent_of(&k));
                        let ino = fs.lookup(parent, &model[&k].name).unwrap();
                        model.get_mut(&k).unwrap().ino = ino;
                    }
                }
                _ => {
                    let free = fs.statfs().unwrap();
                    assert!(free.free_bytes <= free.total_bytes);
                }
            },
        }
        // Removed files that are open still read as before.
        for (&ino, data) in &orphans {
            assert_eq!(fs.stat(ino).unwrap().nlink, 0);
            if step % 16 == 0 {
                assert!(
                    contents(&fs, ino) == *data,
                    "step {step}: open removed file"
                );
            }
        }
        if step % 97 == 0 {
            verify(&fs, &model);
        }
    }
    verify(&fs, &model);
    open.drain(..).for_each(|i| fs.forget(i));
    fs.unmount().unwrap();
    drop(fs);

    let report = check(&disk.snapshot());
    assert!(
        report.cross_links.is_empty() && report.broken.is_empty() && report.sizes.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.lost, 0);
    assert_clean(&disk, image);
    let file = TempFile::new(&format!("{image}.copy"), &disk.snapshot());
    let seen = mtools_tree(&file.0, image);
    let want = expected_tree(&model);
    assert_eq!(
        seen.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>()
    );
    assert!(seen == want, "mcopy reads other contents");
    // And a fresh mount sees the same.
    let fs = mount(&disk);
    assert!(tree(&fs) == want, "a new mount reads something else");
}

#[test]
fn random_operations_on_fat32() {
    let disk = formatted(36 * MIB, FatType::Fat32, 1);
    random_ops(disk, 0x5EED_0001, 2500, 40_000, "model32.img");
}

#[test]
fn random_operations_on_fat16() {
    let disk = formatted(16 * MIB, FatType::Fat16, 4);
    random_ops(disk, 0x5EED_0002, 2500, 60_000, "model16.img");
}

#[test]
fn random_operations_on_fat12() {
    // mkfs of this crate makes no FAT12, the laptop's tool does.
    let image = TempFile::new("model12.base", &vec![0; 3 * MIB]);
    run_ok(
        std::process::Command::new("/usr/sbin/mkfs.vfat")
            .args(["-F", "12", "-s", "2", "-r", "112"])
            .arg(&image.0),
    );
    let disk = image.load();
    assert_eq!(mount(&disk).fat_type(), FatType::Fat12);
    random_ops(disk, 0x5EED_0003, 1500, 9_000, "model12.img");
}
