//! File and text commands.
//!
//! One program with many names. It looks at the name it was started with,
//! usually a symbolic link in `/bin`, and runs that command. It can also be
//! called as `coreutils NAME ARGUMENTS`. `coreutils --list` prints every name,
//! one per line, which is what the image builder needs to create the links.
#![no_std]
#![cfg_attr(not(test), no_main)]

extern crate alloc;

mod cmd;
mod util;

use fe_ulib::prelude::*;
use fe_ulib::{env, path};

fe_ulib::entry!(main);

/// A command: gets the arguments after its name and returns the exit code.
type Run = fn(&[String]) -> i32;

/// Every command, sorted by name.
const COMMANDS: &[(&str, Run)] = &[
    ("[", cmd::test::bracket),
    ("base64", cmd::dump::base64),
    ("basename", cmd::paths::basename),
    ("cal", cmd::date::cal),
    ("cat", cmd::cat::cat),
    ("chmod", cmd::perm::chmod),
    ("chown", cmd::perm::chown),
    ("clear", cmd::misc::clear),
    ("cmp", cmd::diff::cmp),
    ("column", cmd::layout::column),
    ("cp", cmd::copy::cp),
    ("cut", cmd::layout::cut),
    ("date", cmd::date::date),
    ("dd", cmd::blocks::dd),
    ("df", cmd::usage::df),
    ("diff", cmd::diff::diff),
    ("dirname", cmd::paths::dirname),
    ("du", cmd::usage::du),
    ("echo", cmd::echo::echo),
    ("env", cmd::run::env),
    ("expr", cmd::expr::expr),
    ("false", cmd::misc::false_),
    ("file", cmd::file::file),
    ("find", cmd::find::find),
    ("fmt", cmd::layout::fmt),
    ("fold", cmd::layout::fold),
    ("grep", cmd::grep::grep),
    ("gunzip", cmd::gzip::gunzip),
    ("gzip", cmd::gzip::gzip),
    ("head", cmd::cat::head),
    ("hexdump", cmd::dump::hexdump),
    ("less", cmd::less::less),
    ("ln", cmd::files::ln),
    ("ls", cmd::ls::ls),
    ("md5sum", cmd::sum::md5sum),
    ("mkdir", cmd::files::mkdir),
    ("mktemp", cmd::paths::mktemp),
    ("mv", cmd::copy::mv),
    ("nl", cmd::cat::nl),
    ("nohup", cmd::run::nohup),
    ("od", cmd::dump::od),
    ("paste", cmd::layout::paste),
    ("printenv", cmd::run::printenv),
    ("printf", cmd::echo::printf),
    ("pwd", cmd::paths::pwd),
    ("readlink", cmd::paths::readlink),
    ("realpath", cmd::paths::realpath),
    ("reset", cmd::misc::reset),
    ("rev", cmd::cat::rev),
    ("rm", cmd::files::rm),
    ("rmdir", cmd::files::rmdir),
    ("sed", cmd::sed::sed),
    ("seq", cmd::misc::seq),
    ("sha1sum", cmd::sum::sha1sum),
    ("sha256sum", cmd::sum::sha256sum),
    ("sha512sum", cmd::sum::sha512sum),
    ("sleep", cmd::misc::sleep),
    ("sort", cmd::sort::sort),
    ("split", cmd::blocks::split),
    ("stat", cmd::stat::stat),
    ("strings", cmd::dump::strings),
    ("stty", cmd::tty::stty),
    ("sync", cmd::blocks::sync),
    ("tac", cmd::cat::tac),
    ("tail", cmd::tail::tail),
    ("tar", cmd::tar::tar),
    ("tee", cmd::misc::tee),
    ("test", cmd::test::test),
    ("time", cmd::run::time),
    ("timeout", cmd::run::timeout),
    ("touch", cmd::files::touch),
    ("tr", cmd::tr::tr),
    ("tree", cmd::tree::tree),
    ("true", cmd::misc::true_),
    ("truncate", cmd::blocks::truncate),
    ("tty", cmd::tty::tty),
    ("uniq", cmd::sort::uniq),
    ("wc", cmd::wc::wc),
    ("which", cmd::paths::which),
    ("watch", cmd::run::watch),
    ("xargs", cmd::xargs::xargs),
    ("yes", cmd::misc::yes),
    ("zcat", cmd::gzip::zcat),
];

fn main() -> i32 {
    let mut args: Vec<String> = env::args().collect();
    let first = if args.is_empty() {
        String::new()
    } else {
        args.remove(0)
    };
    let mut name = String::from(path::file_name(&first).unwrap_or(""));
    if name == "coreutils" {
        match args.first().map(String::as_str) {
            Some("--list") => {
                for (name, _) in COMMANDS {
                    println!("{name}");
                }
                return 0;
            }
            None | Some("--help") => {
                usage();
                return if args.is_empty() { 2 } else { 0 };
            }
            Some(_) => name = args.remove(0),
        }
    }
    match COMMANDS.iter().find(|(n, _)| *n == name) {
        Some((_, run)) => run(&args),
        None => {
            eprintln!("coreutils: {name}: unknown command");
            2
        }
    }
}

fn usage() {
    println!("Usage: coreutils NAME [ARGUMENT]...");
    println!("File and text commands. Each command understands --help.");
    println!();
    let mut line = String::new();
    for (name, _) in COMMANDS {
        if line.len() + name.len() >= 76 {
            println!("{line}");
            line.clear();
        }
        line.push_str(name);
        line.push(' ');
    }
    println!("{}", line.trim_end());
}
