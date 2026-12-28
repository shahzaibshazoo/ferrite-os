extern crate std;

use std::string::String;
use std::vec;
use std::vec::Vec;

use fe_hal::Env;
use fe_hal::mock::{MockEnv, TestLock};

use crate::model::{Func, Model, vl805};
use crate::{BarKind, Bdf, CLASS_XHCI, ConfigError, Link, Pcie, PcieError, REGISTERS_SIZE, Window};

type Host = Pcie<Model, TestLock>;

const XHCI: Bdf = Bdf::new(1, 0, 0);
const ROOT: Bdf = Bdf::new(0, 0, 0);

fn start(env: &'static MockEnv, model: &Model) -> Result<Host, PcieError> {
    let firmware = model.clone();
    Host::new(env, model.clone(), Window::BCM2711, &mut |at| {
        firmware.notify(at);
        true
    })
}

fn clean(model: &Model) {
    assert_eq!(model.violations(), Vec::<String>::new());
}

/// Every assigned BAR must be reachable from the processor, decode to exactly
/// that function and register, and the interrupt must be the swizzled one.
fn check_addresses(model: &Model, host: &Host) {
    for d in host.devices().iter().filter(|d| d.address.bus != 0) {
        for bar in &d.bars {
            let Some(cpu) = bar.cpu_addr else { continue };
            assert!(bar.size.is_power_of_two());
            assert_eq!(cpu % bar.size, 0, "{d:?} not aligned");
            let pci = bar.pci_addr.unwrap();
            assert!(pci >= 0xC000_0000 && pci + bar.size <= 0x1_0000_0000);
            for offset in [0, bar.size - 1] {
                assert_eq!(
                    model.route_memory(cpu + offset),
                    Some((d.address, usize::from(bar.index), offset)),
                    "{} bar {}",
                    d.address,
                    bar.index
                );
            }
        }
        assert_eq!(d.irq, model.gic_interrupt(d.address), "{}", d.address);
    }
}

#[test]
fn finds_the_vl805_of_the_board() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let host = start(env, &model).unwrap();
    clean(&model);

    assert_eq!(host.devices().len(), 2);
    let root = &host.devices()[0];
    assert_eq!((root.address, root.vendor_id), (ROOT, 0x14E4));
    assert_eq!(root.secondary_bus, Some(1));
    assert_eq!(root.subordinate_bus, Some(1));
    assert_eq!(model.peek(ROOT, 0x0A, 2), 0x0604, "class not rewritten");

    let usb = host.find_class(CLASS_XHCI).unwrap();
    assert_eq!(usb.address, XHCI);
    assert_eq!((usb.vendor_id, usb.device_id), (0x1106, 0x3483));
    assert_eq!(usb.mem_bar(0), Some((0x6_0000_0000, 4096)));
    assert_eq!(usb.bars[0].kind, BarKind::Memory64);
    assert_eq!(usb.irq, Some(175));
    assert!(usb.enabled);
    assert_eq!(usb.firmware_version, Some(0x0001_38A1));
    check_addresses(&model, &host);

    // Memory space and bus master on, INTx not disabled.
    assert_eq!(model.peek(XHCI, 0x04, 2), 0x0006);
    assert_eq!(model.peek(ROOT, 0x04, 2), 0x0006);
    // D0, MSI off.
    assert_eq!(model.peek(XHCI, 0x84, 2) & 3, 0);
    assert_eq!(model.peek(XHCI, 0x92, 2) & 1, 0);
    assert_eq!(model.peek(XHCI, 0xD4, 2) & 3, 0, "ASPM");
    assert_eq!(model.state().notified, vec![XHCI]);
    assert_eq!(
        host.link(),
        Link {
            generation: 2,
            width: 1
        }
    );
    assert_eq!(host.link().speed(), "5.0 GT/s");
}

#[test]
fn programs_the_controller_for_the_bcm2711() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let _host = start(env, &model).unwrap();
    clean(&model);
    // SCB access, UR mode, 128 byte bursts, 4 GiB inbound.
    let misc = model.register(0x4008);
    assert_eq!(misc & (1 << 12 | 1 << 13), 1 << 12 | 1 << 13);
    assert_eq!(misc & (3 << 20), 0);
    assert_eq!(misc >> 27, 0x11);
    assert_eq!(model.register(0x4034), 0x11);
    assert_eq!(model.register(0x4038), 0);
    // Outbound: 0x6_0000_0000 to 0xC000_0000, 1 GiB.
    assert_eq!(model.register(0x400c), 0xC000_0000);
    assert_eq!(model.register(0x4010), 0);
    assert_eq!(model.register(0x4070), 0x3FF0_0000);
    assert_eq!(model.register(0x4080), 6);
    assert_eq!(model.register(0x4084), 6);
    // MSI off, interrupts masked, SerDes on, no clock gating.
    assert_eq!(model.register(0x4044), 0);
    assert_eq!(model.register(0x4310), u32::MAX);
    assert_eq!(model.register(0x4510), u32::MAX);
    assert_eq!(model.register(0x4204) & (1 << 27 | 1 << 21 | 0x10002), 0);
    assert_eq!(model.peek(ROOT, 0x188, 4) & 0xC, 0, "endian mode");
    assert_eq!(model.peek(ROOT, 0xC8, 2) & 0x10, 0x10, "retry visibility");
}

#[test]
fn devices_reach_memory_at_the_same_addresses() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let _host = start(env, &model).unwrap();
    for address in [0, 0x1000, 0x3FFF_FFF0, 0xBFFF_FFFC] {
        assert_eq!(model.dma_target(XHCI, address), Some(address));
    }
}

#[test]
fn takes_over_from_the_boot_firmware() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    model.leave_running();
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    assert_eq!(host.find_class(CLASS_XHCI).unwrap().irq, Some(175));
    assert_eq!(model.register(0x402c), 0);
    assert_eq!(model.register(0x403c), 0);
    assert_eq!(model.register(0x4034), 0x11);

    // And again over its own running state.
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    assert_eq!(model.state().notified, vec![XHCI, XHCI]);
}

#[test]
fn works_the_same_in_the_emulator() {
    let env = MockEnv::leak();
    let mut xhci = Func::endpoint(0x1B36, 0x000D, CLASS_XHCI)
        .bar64(0, 0x4000)
        .pin(1);
    xhci.add_pcie(0xA0, 0);
    xhci.add_msix(0x90);
    xhci.add_msi(0x70);
    let model = Model::qemu(env, vec![(0, xhci)]);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    let usb = host.find_class(CLASS_XHCI).unwrap();
    assert_eq!(usb.mem_bar(0), Some((0x6_0000_0000, 0x4000)));
    assert_eq!(usb.irq, Some(175));
    assert_eq!(model.peek(XHCI, 0x92, 2) & 0x8000, 0, "MSI-X");
    // Not a VL805, so the firmware is left alone.
    assert!(model.state().notified.is_empty());
    assert_eq!(usb.firmware_version, None);
}

#[test]
fn an_empty_slot_in_the_emulator_is_not_an_error() {
    let env = MockEnv::leak();
    let model = Model::qemu(env, vec![]);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 1);
    assert!(env.now_us() < 1_500_000);
}

#[test]
fn a_link_that_never_comes_up_gives_up_without_touching_the_window() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    model.state().link_delay_us = None;
    assert_eq!(start(env, &model).err(), Some(PcieError::LinkDown));
    clean(&model);
    assert_eq!(model.state().data_accesses, 0);
    let spent = env.now_us();
    assert!((1_000_000..1_200_000).contains(&spent), "{spent}");
}

#[test]
fn a_slow_link_is_given_its_settle_time() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    model.state().link_delay_us = Some(450_000);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
}

#[test]
fn an_endpoint_strap_is_refused() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    model.state().root_complex = false;
    assert_eq!(start(env, &model).err(), Some(PcieError::NotRootComplex));
}

#[test]
fn a_device_that_never_answers_is_left_out_in_time() {
    let env = MockEnv::leak();
    let mut dead = vl805();
    dead.silent = true;
    let model = Model::with_device(env, dead);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 1);
    assert!(model.state().notified.is_empty());
    assert!(env.now_us() < 1_500_000);
}

#[test]
fn retry_status_is_waited_out() {
    let env = MockEnv::leak();
    let mut slow = vl805();
    slow.ready_after_us = 600_000;
    let model = Model::with_device(env, slow);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    assert!(env.now_us() >= 600_000);
}

#[test]
fn retry_status_forever_ends() {
    let env = MockEnv::leak();
    let mut never = vl805();
    never.ready_after_us = u64::MAX;
    let model = Model::with_device(env, never);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 1);
    assert!(env.now_us() < 1_500_000);
}

#[test]
fn a_link_lost_during_discovery_is_an_error_at_every_point() {
    // Cut the link after each possible number of accesses.
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    start(env, &model).unwrap();
    let total = model.state().data_accesses;
    assert!(total > 20);
    for cut in 0..total {
        let env = MockEnv::leak();
        let model = Model::with_device(env, vl805());
        model.state().drop_after = Some(cut);
        let result = start(env, &model);
        assert_eq!(result.err(), Some(PcieError::LinkDown), "cut at {cut}");
        // The model's notify goes through the dead link, the driver itself
        // must never have touched it.
        let bad: Vec<_> = model
            .violations()
            .into_iter()
            .filter(|v| !v.starts_with("firmware call"))
            .collect();
        assert_eq!(bad, Vec::<String>::new(), "cut at {cut}");
        assert!(env.now_us() < 2_000_000);
    }
}

#[test]
fn a_firmware_that_refuses_does_not_stop_the_boot() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let mut calls = 0;
    let host = Host::new(env, model.clone(), Window::BCM2711, &mut |at| {
        assert_eq!(at.ecam_offset(), 0x10_0000);
        calls += 1;
        false
    })
    .unwrap();
    assert_eq!(calls, 1);
    let usb = host.device(XHCI).unwrap();
    assert_eq!(usb.firmware_version, None);
    assert!(usb.enabled);
    assert!(env.now_us() < 800_000);
    check_addresses(&model, &host);
}

fn nic(n: u16) -> Func {
    let mut f = Func::endpoint(0x8086, 0x1000 + n, 0x02_0000)
        .bar32(0, 0x20000)
        .bar_io(1, 0x40)
        .bar64(2, 0x4000)
        .pin(1 + (n % 4) as u8);
    f.add_power(0x40);
    f
}

fn pci_bridge() -> Func {
    let mut bridge = Func::bridge(0x1B36, 0x000E, Some(7)).bar64(0, 0x100);
    bridge.add_msi(0x50);
    bridge
        .with(1, 0, nic(1))
        .with(2, 0, {
            let mut f = nic(2);
            f.set(0x0E, 1, 0x80);
            f
        })
        .with(2, 3, nic(3))
        .with(31, 0, nic(4))
}

#[test]
fn configures_what_is_behind_a_bridge() {
    for qemu in [false, true] {
        let env = MockEnv::leak();
        let link = vec![(0, pci_bridge())];
        let model = if qemu {
            Model::qemu(env, link)
        } else {
            Model::new(env, link)
        };
        let host = start(env, &model).unwrap();
        clean(&model);
        let found: Vec<Bdf> = host.devices().iter().map(|d| d.address).collect();
        assert_eq!(
            found,
            [
                ROOT,
                XHCI,
                Bdf::new(2, 1, 0),
                Bdf::new(2, 2, 0),
                Bdf::new(2, 2, 3),
                Bdf::new(2, 31, 0),
            ]
        );
        let bridge = host.device(XHCI).unwrap();
        assert_eq!(bridge.secondary_bus, Some(2));
        assert_eq!(bridge.subordinate_bus, Some(2));
        assert_eq!(host.devices()[0].subordinate_bus, Some(2));
        let (base, size) = bridge.bridge_window.unwrap();
        for d in host.devices().iter().skip(2) {
            assert!(d.enabled);
            for bar in d.bars.iter().filter(|b| b.kind != BarKind::Io) {
                let pci = bar.pci_addr.unwrap();
                assert!(pci >= base && pci + bar.size <= base + size);
                assert_eq!(model.dma_target(d.address, 0x1234), Some(0x1234));
            }
            assert!(d.bars.iter().any(|b| b.kind == BarKind::Io));
            assert_eq!(d.mem_bar(1), None);
        }
        check_addresses(&model, &host);
        // INTB of device 1: (1 + 1) % 4 is INTC.
        assert_eq!(host.device(Bdf::new(2, 1, 0)).unwrap().irq, Some(177));
    }
}

#[test]
fn walks_a_switch() {
    let env = MockEnv::leak();
    let port = |n| Func::bridge(0x104C, 0x8233, Some(6)).with(0, 0, nic(n));
    let upstream = Func::bridge(0x104C, 0x8232, Some(5))
        .with(0, 0, port(1))
        .with(3, 0, port(2))
        .with(7, 0, Func::bridge(0x104C, 0x8233, Some(6)));
    let model = Model::with_device(env, upstream);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    let root = &host.devices()[0];
    assert_eq!(root.subordinate_bus, Some(5));
    assert_eq!(host.device(XHCI).unwrap().secondary_bus, Some(2));
    assert_eq!(host.device(Bdf::new(3, 0, 0)).unwrap().device_id, 0x1001);
    assert_eq!(host.device(Bdf::new(4, 0, 0)).unwrap().device_id, 0x1002);
    // An empty port forwards nothing.
    assert_eq!(host.device(Bdf::new(2, 7, 0)).unwrap().bridge_window, None);
}

#[test]
fn an_endless_chain_of_bridges_ends() {
    let env = MockEnv::leak();
    let mut chain = nic(1);
    for _ in 0..40 {
        chain = Func::bridge(0x1B36, 0x000E, Some(7)).with(0, 0, chain);
    }
    let model = Model::with_device(env, chain);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 9);
    assert!(host.devices().iter().all(|d| d.vendor_id != 0x8086));
    check_addresses(&model, &host);
}

#[test]
fn a_bus_full_of_functions_is_bounded() {
    let env = MockEnv::leak();
    let mut bridge = Func::bridge(0x1B36, 0x000E, Some(7));
    for device in 0..32 {
        for function in 0..8 {
            let mut f = Func::endpoint(0x1234, device.into(), 0xFF_0000).bar32(0, 4096);
            f.set(0x0E, 1, 0x80);
            bridge = bridge.with(device, function, f);
        }
    }
    let model = Model::with_device(env, bridge);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 64);
    check_addresses(&model, &host);
}

#[test]
fn hostile_capability_lists_end() {
    // A loop, pointers into the header and past the end, id 0xFF, and
    // capabilities that would reach beyond the first 256 bytes.
    let loops = |f: &mut Func| {
        f.add_capability(0x40, 0x09);
        f.add_capability(0x50, 0x09);
        f.set(0x41, 1, 0x50);
    };
    let into_header = |f: &mut Func| {
        f.add_capability(0x40, 0x09);
        f.set(0x41, 1, 0x10);
    };
    let unaligned = |f: &mut Func| {
        f.add_capability(0x40, 0x09);
        f.set(0x34, 1, 0x43);
    };
    let ends_in_ff = |f: &mut Func| {
        f.add_capability(0x40, 0xFF);
    };
    let at_the_edge = |f: &mut Func| {
        f.add_capability(0xFC, 0x10);
        f.add_capability(0xF8, 0x01);
        f.add_capability(0xF4, 0x11);
    };
    let very_long = |f: &mut Func| {
        for offset in (0x40..=0xFC).step_by(4) {
            f.add_capability(offset, 0x09);
        }
    };
    type Case<'a> = (&'a dyn Fn(&mut Func), usize);
    let cases: [Case; 6] = [
        (&loops, 2),
        (&into_header, 1),
        (&unaligned, 1),
        (&ends_in_ff, 0),
        (&at_the_edge, 3),
        (&very_long, 48),
    ];
    for (build, expected) in cases {
        let env = MockEnv::leak();
        let mut f = Func::endpoint(0x1234, 1, 0xFF_0000).bar32(0, 4096);
        build(&mut f);
        let model = Model::with_device(env, f);
        let host = start(env, &model).unwrap();
        clean(&model);
        assert_eq!(host.device(XHCI).unwrap().capabilities.len(), expected);
        check_addresses(&model, &host);
    }
}

#[test]
fn bars_that_do_not_fit_leave_the_function_off() {
    let env = MockEnv::leak();
    // 2 GiB and 8 GiB cannot fit into a 1 GiB window.
    let big = Func::endpoint(0x1234, 1, 0x03_0000)
        .bar32(0, 0x1000)
        .bar32(1, 0x8000_0000);
    let huge = Func::endpoint(0x1234, 2, 0x03_0000).bar64(0, 8 << 30);
    let good = Func::endpoint(0x1234, 3, 0x02_0000)
        .bar32(0, 0x10000)
        .pin(9);
    let mut bridge = Func::bridge(0x1B36, 0x000E, Some(7));
    for (n, f) in [big, huge, good].into_iter().enumerate() {
        bridge = bridge.with(n as u8, 0, f);
    }
    let model = Model::with_device(env, bridge);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    for n in 0..2 {
        let d = host.device(Bdf::new(2, n, 0)).unwrap();
        assert!(!d.enabled);
        assert!(d.bars.iter().all(|b| b.cpu_addr.is_none()));
        assert_eq!(model.peek(d.address, 0x04, 2), 0);
    }
    let d = host.device(Bdf::new(2, 2, 0)).unwrap();
    assert!(d.enabled);
    assert!(d.mem_bar(0).is_some());
    assert_eq!(d.irq, None, "pin 9 does not exist");
    assert!(host.lspci().contains("not assigned"));
}

#[test]
fn nonsense_bar_registers_are_refused() {
    let env = MockEnv::leak();
    let cases = [
        // Address bits with a hole.
        Func::endpoint(0x1234, 1, 0).bar_raw(0, 0, 0xFF0F_0000),
        // Reads back all ones.
        Func::endpoint(0x1234, 1, 0).bar_raw(0, 0xFFFF_FFFF, 0),
        // Reserved memory type.
        Func::endpoint(0x1234, 1, 0).bar_raw(0, 0x2, 0xFFFF_F000),
        // A 64 bit BAR in the last register.
        Func::endpoint(0x1234, 1, 0).bar_raw(5, 0x4, 0xFFFF_F000),
        // Cannot hold an address above 64 KiB.
        Func::endpoint(0x1234, 1, 0).bar_raw(0, 0, 0x0000_F000),
    ];
    for f in cases {
        let env = MockEnv::leak();
        let model = Model::with_device(env, f);
        let host = start(env, &model).unwrap();
        clean(&model);
        let d = host.device(XHCI).unwrap();
        assert!(!d.enabled, "{d:?}");
        assert_eq!(d.bars.len(), 1);
        assert_eq!((d.bars[0].size, d.bars[0].cpu_addr), (0, None));
    }
    // A 64 bit BAR with type bits and nothing else is simply not there.
    let f = Func::endpoint(0x1234, 1, 0).bar_raw(0, 0x4, 0);
    let model = Model::with_device(env, f);
    let host = start(env, &model).unwrap();
    assert!(host.device(XHCI).unwrap().bars.is_empty());
}

#[test]
fn a_full_window_is_filled_exactly() {
    let env = MockEnv::leak();
    let f = Func::endpoint(0x1234, 1, 0x03_0000).bar64(0, 1 << 30);
    let model = Model::with_device(env, f);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    assert_eq!(
        host.device(XHCI).unwrap().mem_bar(0),
        Some((0x6_0000_0000, 1 << 30))
    );
}

#[test]
fn drivers_get_checked_configuration_access() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let host = start(env, &model).unwrap();
    assert_eq!(host.config_read32(XHCI, 0), Ok(0x3483_1106));
    assert_eq!(host.config_read16(XHCI, 2), Ok(0x3483));
    assert_eq!(host.config_read8(XHCI, 0x3D), Ok(1));
    assert_eq!(host.config_read32(ROOT, 0), Ok(0x2711_14E4));
    assert_eq!(host.config_read32(XHCI, 0x50), Ok(0x0001_38A1));
    assert_eq!(host.config_read32(XHCI, 4092), Ok(0));

    for at in [
        Bdf::new(1, 1, 0),
        Bdf::new(0, 1, 0),
        Bdf::new(2, 0, 0),
        Bdf::new(1, 0, 1),
        Bdf::new(255, 31, 7),
    ] {
        assert_eq!(host.config_read32(at, 0), Err(ConfigError::NoDevice));
        assert_eq!(host.config_write32(at, 4, 0), Err(ConfigError::NoDevice));
    }
    assert_eq!(host.config_read32(XHCI, 2), Err(ConfigError::BadOffset));
    assert_eq!(host.config_read16(XHCI, 1), Err(ConfigError::BadOffset));
    assert_eq!(host.config_read32(XHCI, 4096), Err(ConfigError::BadOffset));
    assert_eq!(
        host.config_read8(XHCI, u16::MAX),
        Err(ConfigError::BadOffset)
    );

    for offset in [0x10, 0x14, 0x24, 0x30] {
        assert_eq!(
            host.config_write32(XHCI, offset, 0),
            Err(ConfigError::ReadOnly)
        );
    }
    assert_eq!(
        host.config_write8(XHCI, 0x13, 0),
        Err(ConfigError::ReadOnly)
    );
    assert_eq!(
        host.config_write32(ROOT, 0x18, 0),
        Err(ConfigError::ReadOnly)
    );
    host.config_write16(XHCI, 0x04, 0x0002).unwrap();
    assert_eq!(model.peek(XHCI, 0x04, 2), 0x0002);
    host.config_write8(XHCI, 0x3C, 0xAB).unwrap();
    assert_eq!(model.peek(XHCI, 0x3C, 1), 0xAB);
    clean(&model);

    // The link goes away while the system runs.
    model.state().drop_after = Some(0);
    assert!(!host.link_up());
    assert_eq!(host.config_read32(XHCI, 0), Err(ConfigError::LinkDown));
    assert_eq!(
        host.config_write16(XHCI, 0x04, 0),
        Err(ConfigError::LinkDown)
    );
    assert_eq!(host.config_read32(ROOT, 0), Ok(0x2711_14E4));
    clean(&model);
}

#[test]
fn lists_the_functions() {
    let env = MockEnv::leak();
    let model = Model::with_device(env, vl805());
    let host = start(env, &model).unwrap();
    assert_eq!(
        host.lspci(),
        "link 5.0 GT/s x1\n\
         00:00.0 PCI bridge [060400]: 14e4:2711 rev 14\n    \
         buses 01 to 01\n    \
         forwards PCI c0000000 to c00fffff\n    \
         interrupt 175 (INTA)\n\
         01:00.0 USB controller (xHCI) [0c0330]: 1106:3483 rev 01\n    \
         bar 0: 64 bit memory, size 1000 at 600000000\n    \
         interrupt 175 (INTA)\n    \
         firmware 000138a1\n"
    );
}

#[test]
fn refuses_windows_it_cannot_program() {
    let env = MockEnv::leak();
    let good = Window::BCM2711;
    for window in [
        Window { size: 0, ..good },
        Window {
            size: 0x1000,
            ..good
        },
        Window {
            size: 0x8000_0000,
            ..good
        },
        Window {
            pci_base: 0x8000_0000,
            ..good
        },
        Window {
            pci_base: 0xC000_1000,
            ..good
        },
        Window {
            cpu_base: 0x6_0000_1000,
            ..good
        },
        Window {
            cpu_base: 1 << 40,
            ..good
        },
        Window {
            cpu_base: u64::MAX - 0xF_FFFF,
            ..good
        },
    ] {
        let model = Model::with_device(env, vl805());
        let result = Host::new(env, model.clone(), window, &mut |_| true);
        assert_eq!(result.err(), Some(PcieError::BadWindow), "{window:?}");
    }
    assert!(good.valid());
    assert_eq!(REGISTERS_SIZE, 0x9310);
}

#[test]
fn a_smaller_window_elsewhere_works() {
    let env = MockEnv::leak();
    let window = Window {
        cpu_base: 0x6_8010_0000,
        pci_base: 0xF800_0000,
        size: 0x0200_0000,
    };
    let model = Model::with_device(env, vl805());
    let firmware = model.clone();
    let host = Host::new(env, model.clone(), window, &mut |at| {
        firmware.notify(at);
        true
    })
    .unwrap();
    clean(&model);
    assert_eq!(
        host.device(XHCI).unwrap().mem_bar(0),
        Some((0x6_8010_0000, 4096))
    );
    assert_eq!(model.route_memory(0x6_8010_0000), Some((XHCI, 0, 0)));
    // Past the end of the window nothing answers.
    assert_eq!(model.route_memory(0x6_8210_0000), None);
}

#[test]
fn a_late_link_still_gives_a_device_its_second() {
    // The link trains 950 ms after reset and the device reports retry status
    // for a while after that.
    let env = MockEnv::leak();
    let mut slow = vl805();
    slow.ready_after_us = 1_300_000;
    let model = Model::with_device(env, slow);
    model.state().link_delay_us = Some(950_000);
    let host = start(env, &model).unwrap();
    clean(&model);
    assert_eq!(host.devices().len(), 2);
    check_addresses(&model, &host);
}

#[test]
fn a_bridge_whose_own_bar_does_not_fit_stays_off() {
    // Turned on with its BAR at 0 it would take the DMA of everything below.
    let env = MockEnv::leak();
    let greedy = Func::bridge(0x1B36, 0x000E, Some(7))
        .bar32(0, 0x8000_0000)
        .with(1, 0, nic(1));
    let model = Model::with_device(env, greedy);
    let host = start(env, &model).unwrap();
    clean(&model);
    check_addresses(&model, &host);
    assert_eq!(model.peek(XHCI, 0x04, 2), 0, "bridge decodes");
    let bridge = host.device(XHCI).unwrap();
    assert!(!bridge.enabled);
    assert_eq!(bridge.bridge_window, None);
    let below = host.device(Bdf::new(2, 1, 0)).unwrap();
    assert!(!below.enabled);
    assert!(below.bars.iter().all(|b| b.cpu_addr.is_none()));
    assert_eq!(model.peek(below.address, 0x04, 2), 0);
}
