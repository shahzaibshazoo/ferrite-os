//! Ferrite OS Welcome Tour and Help Browser (`help`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod app;
pub mod config;
pub mod corpus;
pub mod markdown;
pub mod tour;
pub mod worker;

pub use app::HelpApp;
pub use config::{HelpConfig, HelpMode};
pub use corpus::{HelpCategory, HelpCorpus, HelpPage, SearchHit};
pub use markdown::{Block, Document, Inline, parse_markdown};
pub use tour::{TOUR_PAGE_COUNT, TOUR_PAGES};
pub use worker::{HelpWorker, WorkerEvent};
