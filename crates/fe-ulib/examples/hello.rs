//! The smallest program.

#![no_std]
#![cfg_attr(not(test), no_main)]

use fe_ulib::prelude::*;

fe_ulib::entry!(main);

fn main() -> i32 {
    println!("hello");
    0
}
