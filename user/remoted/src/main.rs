//! Remote desktop server daemon binary (`remoted`).
#![no_std]
#![cfg_attr(not(test), no_main)]

fe_ulib::entry!(main);

fn main() -> i32 {
    remoted::run_cli()
}
