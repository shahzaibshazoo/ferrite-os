//! Text editor for the terminal.
#![no_std]
#![cfg_attr(not(test), no_main)]

fe_ulib::entry!(main);

fn main() -> i32 {
    edit::app::run(fe_ulib::env::args().collect())
}
