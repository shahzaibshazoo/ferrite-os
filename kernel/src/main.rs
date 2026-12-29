//! The Ferrite kernel for the Raspberry Pi 4. See KERNEL.md for the internal interfaces.
#![no_std]
#![no_main]

extern crate alloc;

#[macro_use]
mod log;
mod arch;
mod board;
mod boot;
mod dev;
mod env;
mod file;
mod irq;
mod mm;
mod net;
mod panic;
mod profile;
mod random;
mod sched;
mod selftest;
mod sync;
mod time;
mod uart;
mod user;

use sync::Once;

static BOOT: Once<boot::BootInfo> = Once::new();

/// What the boot firmware told us.
pub fn boot_info() -> &'static boot::BootInfo {
    BOOT.get().expect("set at the start of kmain")
}

/// First Rust code, on the boot stack of the first core with interrupts masked.
#[unsafe(no_mangle)]
extern "C" fn kmain(device_tree: u64) -> ! {
    sched::adopt_boot_thread(0);
    arch::timer::init();
    arch::trap::init();
    BOOT.set(boot::read_device_tree(device_tree));
    let boot = boot_info();
    let desc = board::select(boot);
    uart::init();
    // Nothing is written to memory before it is clear that nobody else's data lies there.
    if let Some(r) = boot.initrd
        && !mm::is_outside_kernel(r)
    {
        panic!(
            "system.img is at {:x}, in memory that the kernel uses. config.txt must have: initramfs system.img 0x02000000",
            r.start
        );
    }
    log::init();
    info!("Ferrite {}", env!("CARGO_PKG_VERSION"));
    info!(
        "board: {} ({}, {})",
        boot.model.as_str(),
        desc.name,
        desc.soc
    );
    info!("command line: {}", boot.args.as_str());
    for r in boot.memory() {
        debug!("memory: {:09x} to {:09x}", r.start, r.end);
    }
    if let Some(r) = boot.initrd {
        info!("ramdisk: {} KiB at {:x}", (r.end - r.start) >> 10, r.start);
    }
    mm::init(boot);
    // Stage 1: MMU and linear map up, turn green ACT LED on.
    dev::board::act_led_set(true);
    irq::init();
    sched::cpu_online(0);
    arch::irq_enable();
    arch::smp::start_others();
    sched::start_reaper();
    if let Err(e) = sched::spawn("[main]", sched::Class::Fair, main_thread) {
        panic!("cannot start the main thread: {e}");
    }
    sched::idle()
}

/// The rest of the start, in a thread that may sleep.
fn main_thread() {
    let boot = boot_info();
    if let Some(seconds) = boot.arg("panic").and_then(|v| v.parse().ok()) {
        panic::set_wait(seconds);
    }
    if boot.has_flag("selftest") || boot.arg("selftest").is_some() {
        selftest::run();
    }
    log::start_console_thread();
    if let Some(hz) = boot.arg("profile").and_then(|v| v.parse().ok()) {
        profile::start(hz);
    }
    if let Err(e) = start_programs() {
        panic!("cannot start the first program: {}", e.message());
    }
}

fn start_programs() -> fe_abi::Result<()> {
    dev::init()?;
    dev::board::init();
    dev::pins::init()?;
    dev::block::init();
    dev::sd::init();
    dev::usb::init();
    net::inet::init();
    dev::screen::init();
    let boot = boot_info();
    let Some(ramdisk) = boot.initrd else {
        panic!(
            "no ramdisk: system.img is missing on the boot partition or not named in config.txt"
        );
    };
    file::tree::init(ramdisk)?;
    let first = boot.arg("init").unwrap_or("/bin/init");
    info!("starting {first}");
    // Stage 2: kernel services ready, handing over to init (LED off until user/disk activity).
    dev::board::act_led_set(false);
    let console = dev::tty::console()?;
    let mut args = alloc::vec![first];
    args.extend(boot.program_args());
    user::start_first(&args, &[console.clone(), console.clone(), console])
}
