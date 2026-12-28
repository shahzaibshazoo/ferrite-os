//! Long random sequences of operations, compared with a model in memory.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use common::*;
use fe_abi::Errno;
use fe_hal::fs::{FileSystem, FileType, Ino, SetAttr};
use fe_hal::mock::RamDisk;

const CHUNK: u64 = 1024;

/// File contents, sparse.
#[derive(Default, Clone)]
struct Data {
    size: u64,
    chunks: BTreeMap<u64, Vec<u8>>,
}

impl Data {
    fn write(&mut self, off: u64, data: &[u8]) {
        for (i, &c) in data.iter().enumerate() {
            let at = off + i as u64;
            self.chunks
                .entry(at / CHUNK)
                .or_insert_with(|| vec![0; CHUNK as usize])[(at % CHUNK) as usize] = c;
        }
        self.size = self.size.max(off + data.len() as u64);
    }
    fn read(&self, off: u64, len: usize) -> Vec<u8> {
        let end = self.size.min(off + len as u64).max(off);
        let mut out = vec![0; (end - off) as usize];
        for (&i, c) in self.chunks.range(off / CHUNK..end.div_ceil(CHUNK)) {
            let from = off.max(i * CHUNK);
            let to = end.min((i + 1) * CHUNK);
            if from < to {
                out[(from - off) as usize..(to - off) as usize]
                    .copy_from_slice(&c[(from - i * CHUNK) as usize..(to - i * CHUNK) as usize]);
            }
        }
        out
    }
    fn truncate(&mut self, size: u64) {
        self.size = size;
        self.chunks.retain(|&i, _| i * CHUNK < size);
        if let Some(c) = self.chunks.get_mut(&(size / CHUNK)) {
            c[(size % CHUNK) as usize..].fill(0);
        }
    }
}

enum Body {
    File(Data),
    Dir(BTreeMap<String, usize>),
    Link(String),
}

struct Node {
    ino: Ino,
    body: Body,
    mode: u32,
    nlink: u32,
    holds: u32,
}

struct Model {
    nodes: Vec<Option<Node>>,
}

impl Model {
    fn node(&self, id: usize) -> &Node {
        self.nodes[id].as_ref().expect("live node")
    }
    fn node_mut(&mut self, id: usize) -> &mut Node {
        self.nodes[id].as_mut().expect("live node")
    }
    fn dir(&self, id: usize) -> &BTreeMap<String, usize> {
        match &self.node(id).body {
            Body::Dir(d) => d,
            _ => panic!("not a directory"),
        }
    }
    fn dir_mut(&mut self, id: usize) -> &mut BTreeMap<String, usize> {
        match &mut self.node_mut(id).body {
            Body::Dir(d) => d,
            _ => panic!("not a directory"),
        }
    }
    fn is_dir(&self, id: usize) -> bool {
        matches!(self.node(id).body, Body::Dir(_))
    }
    fn live(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].is_some())
            .collect()
    }
    /// Directories that have a name.
    fn dirs(&self) -> Vec<usize> {
        self.live()
            .into_iter()
            .filter(|&i| self.is_dir(i) && self.node(i).nlink > 0)
            .collect()
    }
    fn below(&self, dir: usize, ancestor: usize) -> bool {
        dir == ancestor
            || self
                .dir(ancestor)
                .values()
                .any(|&c| self.is_dir(c) && self.below(dir, c))
    }
    fn add(&mut self, parent: usize, name: &str, node: Node) -> usize {
        self.nodes.push(Some(node));
        let id = self.nodes.len() - 1;
        self.dir_mut(parent).insert(name.into(), id);
        id
    }
    fn release_if_gone(&mut self, id: usize) {
        let n = self.node(id);
        if n.nlink == 0 && n.holds == 0 {
            self.nodes[id] = None;
        }
    }
}

fn name(rng: &mut Rng) -> String {
    match rng.below(20) {
        0 => "x".repeat(200 + rng.pick(56)),
        1 => format!("uni-ø-{}", rng.below(3)),
        2..5 => format!("n{}", rng.below(60)),
        _ => ((b'a' + rng.below(8) as u8) as char).to_string(),
    }
}

/// Mostly small, sometimes far enough out to need every kind of indirect block.
fn offset(rng: &mut Rng, bs: u64) -> u64 {
    let p = bs / 4;
    match rng.below(20) {
        0 => (12 + p) * bs + rng.below(4 * bs),
        1 => (12 + p + p * p) * bs - rng.below(3 * bs),
        2 => rng.below(2_000_000),
        3..8 => rng.below(20 * bs),
        _ => rng.below(5000),
    }
}

fn verify(fs: &Fs, model: &Model, rng: &mut Rng) {
    for id in model.live() {
        let n = model.node(id);
        let s = fs.stat(n.ino).expect("stat");
        assert_eq!(s.nlink, n.nlink, "links of {}", n.ino);
        assert_eq!(s.mode, n.mode, "mode of {}", n.ino);
        match &n.body {
            Body::File(d) => {
                assert_eq!(s.kind, FileType::File);
                assert_eq!(s.size, d.size, "size of {}", n.ino);
                let mut spots: Vec<u64> = d.chunks.keys().map(|&c| c * CHUNK).collect();
                spots.push(rng.below(d.size + 10));
                if spots.len() > 6 {
                    spots = (0..6).map(|_| spots[rng.pick(spots.len())]).collect();
                }
                for at in spots {
                    let len = 1 + rng.pick(3000);
                    let mut got = vec![0xAB; len];
                    let read = fs.read(n.ino, at, &mut got).expect("read");
                    got.truncate(read);
                    assert!(got == d.read(at, len), "data of {} at {at}", n.ino);
                }
            }
            Body::Dir(children) => {
                assert_eq!(s.kind, FileType::Dir);
                if n.nlink == 0 {
                    continue;
                }
                let mut got: Vec<(String, Ino, FileType)> = list(fs, n.ino)
                    .into_iter()
                    .filter(|e| e.name != "lost+found")
                    .map(|e| (e.name, e.ino, e.kind))
                    .collect();
                got.sort_by(|a, b| a.0.cmp(&b.0));
                let want: Vec<(String, Ino, FileType)> = children
                    .iter()
                    .map(|(name, &c)| {
                        let kind = match model.node(c).body {
                            Body::File(_) => FileType::File,
                            Body::Dir(_) => FileType::Dir,
                            Body::Link(_) => FileType::Symlink,
                        };
                        (name.clone(), model.node(c).ino, kind)
                    })
                    .collect();
                assert_eq!(got, want, "entries of {}", n.ino);
            }
            Body::Link(target) => {
                assert_eq!(&fs.readlink(n.ino).expect("readlink"), target);
            }
        }
    }
}

fn run(bs: u32, seed: u64, steps: usize) {
    let mut rng = Rng::new(seed);
    let disk: Arc<RamDisk> = format(24 * MIB, bs);
    let mut fs = mount(&disk);
    let root = fs.stat(fs.root()).unwrap();
    let mut model = Model {
        nodes: vec![Some(Node {
            ino: fs.root(),
            body: Body::Dir(BTreeMap::new()),
            mode: root.mode,
            nlink: root.nlink,
            holds: 0,
        })],
    };
    // lost+found counts towards the links of the root and is never touched.
    let mut counts = BTreeMap::<&str, usize>::new();
    for step in 0..steps {
        let dirs = model.dirs();
        let parent = dirs[rng.pick(dirs.len())];
        let pino = model.node(parent).ino;
        let entry = {
            let d = model.dir(parent);
            (!d.is_empty()).then(|| {
                let k = d.keys().nth(rng.pick(d.len())).unwrap().clone();
                let v = d[&k];
                (k, v)
            })
        };
        let files: Vec<usize> = model
            .live()
            .into_iter()
            .filter(|&i| matches!(model.node(i).body, Body::File(_)))
            .collect();
        let file = (!files.is_empty()).then(|| files[rng.pick(files.len())]);
        let op = rng.below(100);
        let what = match op {
            0..14 => {
                let kind = rng.below(10);
                let n = name(&mut rng);
                let mode = rng.below(0o1000) as u32;
                let longest = if rng.below(2) == 0 { 20 } else { 400 };
                let target = "t/".repeat(1 + rng.pick(longest));
                let result = match kind {
                    0..6 => fs.create(pino, &n, node(mode)),
                    6..8 => fs.mkdir(pino, &n, node(mode)),
                    _ => fs.symlink(pino, &n, &target, node(mode)),
                };
                if model.dir(parent).contains_key(&n) {
                    assert_eq!(result, Err(Errno::EEXIST), "step {step} {n}");
                } else {
                    let ino = result.unwrap_or_else(|e| panic!("step {step} create {n}: {e}"));
                    let (body, nlink) = match kind {
                        0..6 => (Body::File(Data::default()), 1),
                        6..8 => (Body::Dir(BTreeMap::new()), 2),
                        _ => (Body::Link(target), 1),
                    };
                    if nlink == 2 {
                        model.node_mut(parent).nlink += 1;
                    }
                    model.add(
                        parent,
                        &n,
                        Node {
                            ino,
                            body,
                            mode,
                            nlink,
                            holds: 0,
                        },
                    );
                }
                "make"
            }
            14..38 => {
                let Some(f) = file else { continue };
                let off = offset(&mut rng, u64::from(bs));
                let len = match rng.below(10) {
                    0 => 20_000 + rng.pick(60_000),
                    1 => 0,
                    2..5 => bs as usize * (1 + rng.pick(4)),
                    _ => rng.pick(3000),
                };
                let data = bytes(rng.next(), len);
                let ino = model.node(f).ino;
                assert_eq!(fs.write(ino, off, &data, NOW), Ok(len), "step {step}");
                if let Body::File(d) = &mut model.node_mut(f).body
                    && len > 0
                {
                    d.write(off, &data);
                }
                "write"
            }
            38..47 => {
                let Some(f) = file else { continue };
                let Body::File(d) = &model.node(f).body else {
                    continue;
                };
                let size = match rng.below(4) {
                    0 => 0,
                    1 => rng.below(d.size + 1),
                    2 => d.size + rng.below(10_000),
                    _ => offset(&mut rng, u64::from(bs)),
                };
                fs.truncate(model.node(f).ino, size, NOW).expect("truncate");
                if let Body::File(d) = &mut model.node_mut(f).body {
                    d.truncate(size);
                }
                "truncate"
            }
            47..57 => {
                let Some((n, c)) = entry else { continue };
                if parent == 0 && n == "lost+found" {
                    continue;
                }
                let rmdir = rng.below(2) == 0;
                let result = if rmdir {
                    fs.rmdir(pino, &n, NOW)
                } else {
                    fs.unlink(pino, &n, NOW)
                };
                if model.is_dir(c) != rmdir {
                    let want = if rmdir { Errno::ENOTDIR } else { Errno::EISDIR };
                    assert_eq!(result, Err(want), "step {step}");
                } else if rmdir && !model.dir(c).is_empty() {
                    assert_eq!(result, Err(Errno::ENOTEMPTY), "step {step}");
                } else {
                    assert_eq!(result, Ok(()), "step {step}");
                    model.dir_mut(parent).remove(&n);
                    if rmdir {
                        model.node_mut(c).nlink = 0;
                        model.node_mut(parent).nlink -= 1;
                    } else {
                        model.node_mut(c).nlink -= 1;
                    }
                    model.release_if_gone(c);
                }
                "remove"
            }
            57..72 => {
                let Some((n, c)) = entry else { continue };
                let to = dirs[rng.pick(dirs.len())];
                let new = match model.dir(to).keys().nth(rng.pick(8)) {
                    Some(k) if rng.below(2) == 0 => k.clone(),
                    _ => name(&mut rng),
                };
                if new == "lost+found" || n == "lost+found" {
                    continue;
                }
                let result = fs.rename(pino, &n, model.node(to).ino, &new, NOW);
                let target = model.dir(to).get(&new).copied();
                let same_name = parent == to && n == new;
                let moves_dir = model.is_dir(c);
                if same_name {
                    assert_eq!(result, Ok(()), "step {step}");
                } else if moves_dir && model.below(to, c) {
                    assert_eq!(result, Err(Errno::EINVAL), "step {step}");
                } else if target == Some(c) {
                    assert_eq!(result, Ok(()), "step {step}");
                } else if target.is_some_and(|t| moves_dir && !model.is_dir(t)) {
                    assert_eq!(result, Err(Errno::ENOTDIR), "step {step}");
                } else if target.is_some_and(|t| !moves_dir && model.is_dir(t)) {
                    assert_eq!(result, Err(Errno::EISDIR), "step {step}");
                } else if target.is_some_and(|t| moves_dir && !model.dir(t).is_empty()) {
                    assert_eq!(result, Err(Errno::ENOTEMPTY), "step {step}");
                } else {
                    assert_eq!(result, Ok(()), "step {step} rename {n} to {new}");
                    if let Some(t) = target {
                        if moves_dir {
                            model.node_mut(t).nlink = 0;
                            model.node_mut(to).nlink -= 1;
                        } else {
                            model.node_mut(t).nlink -= 1;
                        }
                    }
                    model.dir_mut(parent).remove(&n);
                    model.dir_mut(to).insert(new, c);
                    if moves_dir {
                        model.node_mut(parent).nlink -= 1;
                        model.node_mut(to).nlink += 1;
                    }
                    if let Some(t) = target {
                        model.release_if_gone(t);
                    }
                }
                "rename"
            }
            72..76 => {
                let Some(f) = file else { continue };
                let n = name(&mut rng);
                let result = fs.link(model.node(f).ino, pino, &n, NOW);
                if model.node(f).nlink == 0 {
                    assert_eq!(result, Err(Errno::ENOENT), "step {step}");
                } else if model.dir(parent).contains_key(&n) {
                    assert_eq!(result, Err(Errno::EEXIST), "step {step}");
                } else {
                    assert_eq!(result, Ok(()), "step {step}");
                    model.node_mut(f).nlink += 1;
                    model.dir_mut(parent).insert(n, f);
                }
                "link"
            }
            76..80 => {
                let Some((_, c)) = entry else { continue };
                fs.hold(model.node(c).ino);
                model.node_mut(c).holds += 1;
                "hold"
            }
            80..85 => {
                let held: Vec<usize> = model
                    .live()
                    .into_iter()
                    .filter(|&i| model.node(i).holds > 0)
                    .collect();
                if held.is_empty() {
                    continue;
                }
                let h = held[rng.pick(held.len())];
                fs.forget(model.node(h).ino);
                model.node_mut(h).holds -= 1;
                model.release_if_gone(h);
                "forget"
            }
            85..89 => {
                let Some((_, c)) = entry else { continue };
                let mode = rng.below(0o7777) as u32;
                let attr = SetAttr {
                    mode: Some(mode),
                    mtime: Some(NOW + step as i64),
                    ..SetAttr::default()
                };
                fs.set_attr(model.node(c).ino, attr, NOW).expect("set_attr");
                model.node_mut(c).mode = mode;
                assert_eq!(fs.stat(model.node(c).ino).unwrap().mtime, NOW + step as i64);
                "attr"
            }
            89..94 => {
                fs.sync().expect("sync");
                "sync"
            }
            94 if rng.below(3) == 0 => {
                // Held files without a name disappear with the mount.
                for id in model.live() {
                    model.node_mut(id).holds = 0;
                    model.release_if_gone(id);
                }
                fs.unmount().expect("unmount");
                drop(fs);
                assert_clean(&disk, "model-remount");
                fs = mount(&disk);
                assert!(fs.was_clean());
                "remount"
            }
            95 => {
                verify(&fs, &model, &mut rng);
                "verify"
            }
            _ => continue,
        };
        *counts.entry(what).or_default() += 1;
    }
    // The root also has lost+found, which the model does not list.
    verify(&fs, &model, &mut rng);
    fs.unmount().unwrap();
    drop(fs);
    assert_clean(&disk, "model-end");
    let fs = mount(&disk);
    for id in model.live() {
        model.node_mut(id).holds = 0;
        model.release_if_gone(id);
    }
    verify(&fs, &model, &mut rng);
    assert!(counts["rename"] > steps / 20 && counts["remove"] > steps / 25);
}

#[test]
fn model_with_1k_blocks() {
    run(1024, 1, 4000);
    run(1024, 2, 2000);
}

#[test]
fn model_with_2k_blocks() {
    run(2048, 3, 3000);
}

#[test]
fn model_with_4k_blocks() {
    run(4096, 4, 4000);
    run(4096, 5, 2000);
}

/// Random operations on a volume that is nearly always full. Whatever fails
/// with "no space" must leave nothing half done: no repair is needed and every
/// byte that was reported as written is there.
#[test]
fn random_work_on_a_full_volume_stays_consistent() {
    for (bs, seed) in [(1024u32, 11), (4096, 12)] {
        let mut rng = Rng::new(seed);
        let disk: Arc<RamDisk> = format(2 * MIB, bs);
        let fs = mount(&disk);
        let mut dirs = vec![fs.root()];
        let mut files: Vec<(Ino, String, Ino, Data)> = Vec::new();
        let mut full = 0;
        for step in 0..1500u64 {
            let dir = dirs[rng.pick(dirs.len())];
            let name = format!("{}-{step}", "f".repeat(rng.pick(240)));
            let pick = (!files.is_empty()).then(|| rng.pick(files.len()));
            let result = match rng.below(12) {
                0 => fs.create(dir, &name, node(0o644)).map(|ino| {
                    files.push((dir, name.clone(), ino, Data::default()));
                }),
                1 => fs.mkdir(dir, &name, node(0o755)).map(|ino| dirs.push(ino)),
                2 => fs
                    .symlink(dir, &name, &"t".repeat(1 + rng.pick(200)), node(0o777))
                    .map(|_| ()),
                3..8 => match pick {
                    Some(i) => {
                        let off = offset(&mut rng, u64::from(bs));
                        let data = bytes(step, 1 + rng.pick(150_000));
                        let (_, _, ino, model) = &mut files[i];
                        fs.write(*ino, off, &data, NOW).map(|n| {
                            model.write(off, &data[..n]);
                        })
                    }
                    None => continue,
                },
                8 => match pick {
                    Some(i) => {
                        let size = rng.below(400_000);
                        let (_, _, ino, model) = &mut files[i];
                        fs.truncate(*ino, size, NOW).map(|()| model.truncate(size))
                    }
                    None => continue,
                },
                9 => match pick {
                    Some(i) if rng.below(3) == 0 => {
                        let (parent, old, ..) = files.swap_remove(i);
                        fs.unlink(parent, &old, NOW)
                    }
                    _ => continue,
                },
                10 => match pick {
                    Some(i) => fs
                        .rename(files[i].0, &files[i].1, dir, &name, NOW)
                        .map(|()| {
                            files[i].0 = dir;
                            files[i].1 = name.clone();
                        }),
                    None => continue,
                },
                _ => match pick {
                    // A second name, taken away again at once.
                    Some(i) => fs
                        .link(files[i].2, dir, &name, NOW)
                        .and_then(|()| fs.unlink(dir, &name, NOW)),
                    None => continue,
                },
            };
            match result {
                Ok(()) => {}
                Err(Errno::ENOSPC) => full += 1,
                Err(e) => panic!("step {step}: {e}"),
            }
            assert!(!fs.read_only(), "step {step}");
            if step % 300 == 299 {
                fs.sync().unwrap();
                assert_clean(&disk, "full-load");
            }
        }
        assert!(full > 100, "the volume was not full often enough: {full}");
        for (parent, name, ino, model) in &files {
            assert_eq!(fs.lookup(*parent, name), Ok(*ino), "{name}");
            let got = read_all(&fs, *ino);
            assert!(got == model.read(0, model.size as usize), "{name}");
        }
        drop(fs);
        assert_clean(&disk, "full-load-end");
    }
}
