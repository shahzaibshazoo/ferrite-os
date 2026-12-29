//! Ferrite OS display server library.
//!
//! Hosts the core [`Compositor`] state machine, damage-tracked and
//! occlusion-culled [`Renderer`], output backends, input translation and the
//! socket event loop [`run_server`].

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod compositor;
pub mod config;
pub mod input;
pub mod math;
pub mod output;
pub mod render;
pub mod server;
pub mod window;

pub use compositor::{Compositor, req_kind};
pub use config::{
    CliOutcome, CompositorConfig, DEFAULT_HEIGHT, DEFAULT_WIDTH, FRAME_INTERVAL, Limits, MAX_FPS,
    apply_appearance_config, cli_command, default_appearance, load_appearance_from_disk,
    load_keyboard_from_disk, parse_args, parse_size,
};
pub use input::InputState;
pub use output::{FrameStats, MemoryOutput, Output};
pub use render::{Renderer, SceneOverlay, SwitcherItem, SwitcherView, subtract_rect};
pub use server::run_server;
pub use window::{
    AnimKind, ButtonVisual, FrameMetrics, HitZone, Layer, SnapKind, TitleButton, Window, WindowAnim,
};
