//! USB host controller, HID input, mass storage and hotplug checks.
//!
//! Expects QEMU started with `qemu-xhci`, `usb-kbd`, `usb-tablet` and `usb-storage`
//! backed by the test disk image (`kernel/tools/disk.sh`), plus a QMP driver that
//! injects keyboard and tablet events on `usb-hid: ready` and unplugs `usbstick`
//! on `usb-hotplug: ready`.

use crate::disks;
use crate::{Check, check, ok};
use fe_abi::Errno;
use fe_abi::input::{ABS_MAX, ABS_X, ABS_Y, BTN_LEFT, EV_ABS, EV_KEY, EV_SYN, KEY_A, KEY_ENTER};
use fe_ulib::poll;
use fe_ulib::prelude::*;
use fe_ulib::time::{Duration, Instant};
use fe_ulib::{fs, io, thread};

const WAIT_USB: Duration = Duration::from_secs(15);

fn wait_proc_usb(required: &[&str]) -> Result<String, String> {
    let start = Instant::now();
    loop {
        let text = fs::read_to_string("/proc/usb").map_err(|e| format!("/proc/usb: {e}"))?;
        if required.iter().all(|tag| text.contains(tag)) {
            return Ok(text);
        }
        if start.elapsed() > WAIT_USB {
            return Err(format!(
                "timed out waiting for {required:?} in /proc/usb:\n{text}"
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_devices(paths: &[&str]) -> Check {
    let start = Instant::now();
    loop {
        if paths.iter().all(|p| fs::exists(p)) {
            return Ok(());
        }
        if start.elapsed() > WAIT_USB {
            return Err(format!("timed out waiting for {paths:?}"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Checks PCIe discovery, xHCI IRQ delivery and USB device listing in /proc.
pub fn enumeration() -> Check {
    let usb_list = wait_proc_usb(&["[keyboard]", "[pointer]", "[storage]"])?;

    let pci = ok!(fs::read_to_string("/proc/pci"));
    check!(
        pci.contains("link ") && pci.contains("GT/s x1"),
        "pci: {pci}"
    );
    check!(
        pci.contains("00:00.0"),
        "missing root port in /proc/pci:\n{pci}"
    );
    check!(
        pci.contains("01:00.0") && pci.contains("0c0330"),
        "missing xHCI function in /proc/pci:\n{pci}"
    );
    check!(
        pci.contains("bar 0:") && pci.contains("at 600000000"),
        "missing xHCI BAR 0 in /proc/pci:\n{pci}"
    );
    check!(
        pci.contains("interrupt 175 (INTA)"),
        "missing xHCI IRQ 175 in /proc/pci:\n{pci}"
    );

    let bus_usb = ok!(fs::read_to_string("/proc/bus/usb/devices"));
    let t_count = bus_usb
        .lines()
        .filter(|l| l.starts_with("T:  Bus=01"))
        .count();
    let p_count = bus_usb
        .lines()
        .filter(|l| l.starts_with("P:  Vendor="))
        .count();
    check!(
        t_count >= 3 && p_count >= 3,
        "/proc/bus/usb/devices:\n{bus_usb}"
    );
    check!(
        bus_usb.contains("Spd="),
        "missing speed in /proc/bus/usb/devices:\n{bus_usb}"
    );

    let interrupts = ok!(fs::read_to_string("/proc/interrupts"));
    let irq175 = interrupts.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let irq = parts.next()?.parse::<u32>().ok()?;
        let count = parts.next()?.parse::<u64>().ok()?;
        (irq == 175).then_some(count)
    });
    check!(
        irq175.is_some_and(|n| n > 0),
        "xHCI IRQ 175 did not fire:\n{interrupts}"
    );

    println!();
    print!("{usb_list}");
    Ok(())
}

/// Checks real keyboard and tablet HID reports delivered through xHCI to /dev/input.
pub fn hid() -> Check {
    let mut input = ok!(fs::OpenOptions::new().read(true).open("/dev/input"));
    let _ = wait_proc_usb(&["[keyboard]", "[pointer]"])?;

    println!();
    println!("usb-hid: ready");
    let _ = io::stdout().flush();

    let mut key_a_down = false;
    let mut key_a_up = false;
    let mut key_enter_down = false;
    let mut key_enter_up = false;
    let mut abs_x = false;
    let mut abs_y = false;
    let mut btn_left_down = false;
    let mut btn_left_up = false;
    let mut syn_count = 0u32;
    let mut last_time = 0u64;

    let start = Instant::now();
    let mut buf = [0u8; 16 * 32];
    while start.elapsed() < WAIT_USB {
        let ready = ok!(poll::wait_readable(
            &input,
            Some(Duration::from_millis(100))
        ));
        if !ready {
            continue;
        }
        let n = ok!(input.read(&mut buf));
        check!(n > 0 && n % 16 == 0, "short /dev/input read: {n}");
        for chunk in buf[..n].as_chunks::<16>().0 {
            let time_ns = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
            let kind = u16::from_le_bytes([chunk[8], chunk[9]]);
            let code = u16::from_le_bytes([chunk[10], chunk[11]]);
            let value = i32::from_le_bytes(chunk[12..16].try_into().unwrap());
            check!(time_ns > 0, "zero timestamp on input event");
            check!(
                time_ns >= last_time,
                "non-monotonic input time {time_ns} < {last_time}"
            );
            last_time = time_ns;
            match (kind, code, value) {
                (EV_KEY, KEY_A, 1) => key_a_down = true,
                (EV_KEY, KEY_A, 0) => key_a_up = true,
                (EV_KEY, KEY_ENTER, 1) => key_enter_down = true,
                (EV_KEY, KEY_ENTER, 0) => key_enter_up = true,
                (EV_KEY, BTN_LEFT, 1) => btn_left_down = true,
                (EV_KEY, BTN_LEFT, 0) => btn_left_up = true,
                (EV_ABS, ABS_X, v) if (1..=ABS_MAX).contains(&v) => abs_x = true,
                (EV_ABS, ABS_Y, v) if (1..=ABS_MAX).contains(&v) => abs_y = true,
                (EV_SYN, 0, 0) => syn_count += 1,
                _ => {}
            }
        }
        if key_a_down
            && key_a_up
            && key_enter_down
            && key_enter_up
            && abs_x
            && abs_y
            && btn_left_down
            && btn_left_up
            && syn_count >= 2
        {
            return Ok(());
        }
    }

    Err(format!(
        "missing HID events: key_a=({key_a_down},{key_a_up}) enter=({key_enter_down},{key_enter_up}) abs=({abs_x},{abs_y}) btn_left=({btn_left_down},{btn_left_up}) syn={syn_count}"
    ))
}

/// Checks raw block I/O, FAT32 and ext2 on a USB mass-storage stick (/dev/usb0).
pub fn storage() -> Check {
    wait_devices(&["/dev/usb0", "/dev/usb0p1", "/dev/usb0p2"])?;

    let mut raw = ok!(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/usb0"));
    let total = ok!(raw.seek(io::SeekFrom::End(0)));
    check!(total == 128 << 20, "unexpected /dev/usb0 size {total}");

    let mut mbr = [0u8; 512];
    check!(ok!(raw.read_at(&mut mbr, 0)) == 512);
    check!(
        mbr[510] == 0x55 && mbr[511] == 0xAA,
        "missing MBR signature on /dev/usb0"
    );

    // Sectors 2048..2064 (offset 1 MiB) lie in the unallocated gap before partition 1 at 4 MiB.
    const SCRATCH_OFFSET: u64 = 1 << 20;
    const SCRATCH_LEN: usize = 8192;
    let mut saved = vec![0u8; SCRATCH_LEN];
    check!(ok!(raw.read_at(&mut saved, SCRATCH_OFFSET)) == SCRATCH_LEN);
    let payload = disks::pattern(SCRATCH_LEN, 0x55AA);
    check!(ok!(raw.write_at(&payload, SCRATCH_OFFSET)) == SCRATCH_LEN);
    ok!(raw.sync_all());
    let mut back = vec![0u8; SCRATCH_LEN];
    check!(ok!(raw.read_at(&mut back, SCRATCH_OFFSET)) == SCRATCH_LEN);
    check!(back == payload, "raw /dev/usb0 readback mismatch");
    check!(ok!(raw.write_at(&saved, SCRATCH_OFFSET)) == SCRATCH_LEN);
    ok!(raw.sync_all());
    drop(raw);

    println!();
    disks::exercise("/dev/usb0p1", "fat", "/tmp/usb-fat")
        .map_err(|e| format!("/dev/usb0p1: {e}"))?;
    disks::rates("/dev/usb0p1", "fat", "/tmp/usb-fat").map_err(|e| format!("/dev/usb0p1: {e}"))?;
    disks::raw_rate("/dev/usb0p1")?;

    disks::exercise("/dev/usb0p2", "ext2", "/tmp/usb-ext2")
        .map_err(|e| format!("/dev/usb0p2: {e}"))?;
    disks::rates("/dev/usb0p2", "ext2", "/tmp/usb-ext2")
        .map_err(|e| format!("/dev/usb0p2: {e}"))?;
    disks::raw_rate("/dev/usb0p2")?;

    let stats = ok!(fs::read_to_string("/proc/disks"));
    print!("{stats}");
    check!(
        stats.contains("usb0"),
        "usb0 missing in /proc/disks:\n{stats}"
    );
    Ok(())
}

/// Checks clean removal of /dev/usb0 and /proc/usb entry on USB mass-storage unplug.
pub fn hotplug() -> Check {
    wait_devices(&["/dev/usb0"])?;
    println!();
    println!("usb-hotplug: ready");
    let _ = io::stdout().flush();

    let start = Instant::now();
    while start.elapsed() < WAIT_USB {
        let gone_dev = fs::metadata("/dev/usb0").err() == Some(Errno::ENOENT);
        let gone_p1 = fs::metadata("/dev/usb0p1").err() == Some(Errno::ENOENT);
        let gone_p2 = fs::metadata("/dev/usb0p2").err() == Some(Errno::ENOENT);
        let list = ok!(fs::read_to_string("/proc/usb"));
        if gone_dev && gone_p1 && gone_p2 && !list.contains("[storage]") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(String::from("/dev/usb0 did not disappear after unplug"))
}
