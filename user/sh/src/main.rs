//! The Ferrite shell, `/bin/sh`.
#![no_std]
#![cfg_attr(not(test), no_main)]

fe_ulib::entry!(main);

fn main() -> i32 {
    sh::run(fe_ulib::env::args().collect())
}
