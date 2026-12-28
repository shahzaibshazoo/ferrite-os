//! Contact sheets of everything the crate draws, as PNG files.
//!
//! ```text
//! cargo run --release -p fe-theme --example sheets -- [out directory] [sheet ...]
//! ```
//!
//! Without sheet names all of them are written. The default directory is
//! `$CARGO_TARGET_DIR/tmp/theme`.

mod apps;
mod common;
mod icons;
mod logo;
mod palettes;
mod pointers;
mod walls;

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let out = args.next().map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from("target"), PathBuf::from)
            .join("tmp/theme")
    });
    let wanted: Vec<String> = args.collect();
    let run = |name: &str| wanted.is_empty() || wanted.iter().any(|w| w == name);
    if let Err(error) = std::fs::create_dir_all(&out) {
        eprintln!("sheets: {}: {error}", out.display());
        return ExitCode::FAILURE;
    }
    let mut kit = match common::Kit::new(out) {
        Ok(kit) => kit,
        Err(error) => {
            eprintln!("sheets: fonts: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut result = Ok(());
    if run("icons") {
        result = result.and(icons::sheets(&mut kit));
    }
    if run("apps") {
        result = result.and(apps::sheets(&mut kit));
    }
    if run("logo") {
        result = result.and(logo::sheets(&mut kit));
    }
    if run("pointers") {
        result = result.and(pointers::sheets(&mut kit));
    }
    if run("walls") {
        result = result.and(walls::sheets(&mut kit));
    }
    if run("palettes") {
        result = result.and(palettes::sheets(&mut kit));
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sheets: {error}");
            ExitCode::FAILURE
        }
    }
}
