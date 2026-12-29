//! Mines, Snake and Blocks — single binary launched as:
//!   games mines
//!   games snake
//!   games blocks
#![cfg_attr(target_os = "none", no_std, no_main)]
#![forbid(unsafe_code)]

extern crate alloc;

use fe_ui::{WindowOptions, run};
use games::{GameKind, GamesApp, GamesConfig};

fn run_main() -> i32 {
    let mut selected: Option<GameKind> = None;
    for arg in fe_ulib::env::args().skip(1) {
        if let Some(kind) = GameKind::parse(&arg) {
            selected = Some(kind);
            break;
        }
    }
    let cfg = GamesConfig::load();
    let kind = selected.unwrap_or(cfg.last_game);
    let title = match kind {
        GameKind::Mines => "Games - Mines",
        GameKind::Snake => "Games - Snake",
        GameKind::Blocks => "Games - Blocks",
    };
    let opts = WindowOptions::new("games", title)
        .size(cfg.window_width as f32, cfg.window_height as f32)
        .min_size(760.0, 520.0)
        .icon("games");
    let app = GamesApp::new(cfg, selected);
    match run(app, opts) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[cfg(target_os = "none")]
fe_ulib::entry!(run_main);

#[cfg(not(target_os = "none"))]
fn main() {
    std::process::exit(run_main());
}
