//! mkimg <output> <path in image>[=<host file>[:<octal mode>]]...
//! A path without a file is a directory.
use fe_vfs::romfs::{Entry, build};

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("output");
    let mut list = Vec::new();
    for a in args {
        let Some((path, src)) = a.split_once('=') else {
            list.push(Entry::dir(&a));
            continue;
        };
        let (src, mode) = match src.rsplit_once(':') {
            Some((s, m)) => (s, u32::from_str_radix(m, 8).expect("mode")),
            None => (src, 0o755),
        };
        let data = std::fs::read(src).unwrap_or_else(|e| panic!("{src}: {e}"));
        list.push(Entry::file(path, data).mode(mode));
    }
    let image = build(&list).unwrap_or_else(|e| panic!("{}: {:?}", e.path, e.kind));
    std::fs::write(&out, &image).expect("write");
    println!("{out}: {} bytes, {} entries", image.len(), list.len());
}
