//! The driver against the `qemu-xhci` of a real QEMU, without a guest.
//!
//! QEMU runs in qtest mode: the test reads and writes the registers of the
//! emulated Raspberry Pi 4 over a pipe, maps the guest memory for DMA and looks
//! at the interrupt controller to see the INTx line. Run with
//! `FE_QEMU=/path/to/qemu-system-aarch64 cargo test -p fe-xhci --test qemu -- --ignored`.
#![cfg(target_os = "linux")]

use fe_hal::mock::TestLock;
use fe_hal::{DmaRegion, Env, Level, Mmio};
use fe_usb::host::{
    ControlData, DeviceId, EndpointConfig, EndpointKind, HostController, HubInfo, Setup, Speed,
    Topology, Translator, UsbError,
};
use fe_xhci::{Config, Xhci};
use std::ffi::c_void;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

unsafe extern "C" {
    fn mmap(at: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn prctl(option: i32, value: u64) -> i32;
}

const RAM: usize = 2 << 30;
const DMA_START: u64 = 0x1000_0000;
const PCIE: u64 = 0xFD50_0000;
/// CPU address of the PCIe window and the bus address it maps to.
const WINDOW: u64 = 0x6_0000_0000;
const WINDOW_PCI: u32 = 0xC000_0000;
const GIC_PENDING: u64 = 0xFF84_1200;
/// INTA of the PCIe root complex.
const INTA: u32 = 175;

struct Pipe {
    to: ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Pipe {
    fn command(&mut self, line: &str) -> u64 {
        writeln!(self.to, "{line}").expect("QEMU is gone");
        loop {
            let mut reply = String::new();
            assert!(
                self.from.read_line(&mut reply).expect("QEMU is gone") > 0,
                "QEMU closed the pipe"
            );
            if let Some(rest) = reply.trim().strip_prefix("OK") {
                let rest = rest.trim().trim_start_matches("0x");
                return u64::from_str_radix(rest, 16).unwrap_or(0);
            }
            assert!(
                !reply.starts_with("FAIL") && !reply.starts_with("ERR"),
                "{reply}"
            );
        }
    }
}

type Shared = Arc<Mutex<Pipe>>;

fn readl(q: &Shared, at: u64) -> u32 {
    q.lock().unwrap().command(&format!("readl {at:#x}")) as u32
}

fn writel(q: &Shared, at: u64, v: u32) {
    q.lock().unwrap().command(&format!("writel {at:#x} {v:#x}"));
}

struct Registers {
    q: Shared,
    base: u64,
}

impl Mmio for Registers {
    fn read32(&self, offset: usize) -> u32 {
        readl(&self.q, self.base + offset as u64)
    }
    fn write32(&self, offset: usize, value: u32) {
        writel(&self.q, self.base + offset as u64, value);
    }
}

type Driver = Xhci<Registers, TestLock>;

struct Guest {
    q: Shared,
    ram: usize,
    next: AtomicU64,
    clock_us: AtomicU64,
    driver: OnceLock<&'static Driver>,
    interrupts: AtomicU64,
    stuck: AtomicU64,
}

impl Guest {
    fn pending(&self) -> bool {
        readl(&self.q, GIC_PENDING + 4 * (INTA / 32) as u64) >> (INTA % 32) & 1 != 0
    }

    fn pass(&self, us: u64) {
        self.clock_us.fetch_add(us, Ordering::SeqCst);
        let ns = us.max(1) * 1000;
        self.q.lock().unwrap().command(&format!("clock_step {ns}"));
    }
}

impl Env for Guest {
    fn now_us(&self) -> u64 {
        self.clock_us.fetch_add(1, Ordering::SeqCst)
    }
    fn delay_us(&self, us: u64) {
        self.pass(us);
    }
    fn sleep_us(&self, us: u64) {
        self.pass(us);
        // Disk requests of the emulator complete in real time.
        std::thread::sleep(Duration::from_micros(20));
        if let Some(x) = self.driver.get()
            && self.pending()
        {
            x.handle_interrupt();
            self.interrupts.fetch_add(1, Ordering::SeqCst);
            // A level triggered line has to drop, or a new event arrived.
            if self.pending() {
                x.handle_interrupt();
                if self.pending() {
                    self.stuck.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }
    fn dma_alloc(&self, len: usize, align: usize) -> Option<DmaRegion> {
        let align = align.max(64) as u64;
        let taken = self.next.fetch_add(len as u64 + align, Ordering::SeqCst);
        let start = taken.next_multiple_of(align);
        if start + len as u64 > 0x4000_0000 {
            return None;
        }
        // Guest memory that was never used is zero.
        let virt = NonNull::new((self.ram + start as usize) as *mut u8)?;
        Some(DmaRegion {
            virt,
            phys: start,
            len,
        })
    }
    unsafe fn dma_free(&self, _region: DmaRegion) {}
    fn dma_wmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn dma_rmb(&self) {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
    fn log(&self, level: Level, args: fmt::Arguments<'_>) {
        eprintln!("[{level:?}] {args}");
    }
}

/// Ends QEMU and removes its files, also when the test fails.
struct Qemu(Child, [String; 2]);

impl Drop for Qemu {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        for f in &self.1 {
            let _ = std::fs::remove_file(f);
        }
    }
}

struct Qmp(BufReader<UnixStream>);

impl Qmp {
    fn connect(path: &str) -> Qmp {
        for _ in 0..200 {
            if let Ok(s) = UnixStream::connect(path) {
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut q = Qmp(BufReader::new(s));
                q.line();
                q.run(r#"{"execute":"qmp_capabilities"}"#);
                return q;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no QMP socket");
    }
    fn line(&mut self) -> String {
        let mut s = String::new();
        self.0.read_line(&mut s).expect("QMP");
        s
    }
    fn run(&mut self, command: &str) {
        writeln!(self.0.get_mut(), "{command}").unwrap();
        loop {
            let s = self.line();
            assert!(!s.contains("\"error\""), "{command}: {s}");
            if s.contains("\"return\"") {
                return;
            }
        }
    }
}

fn start(qemu: &str) -> (Qemu, &'static Guest, Qmp) {
    let dir = env!("CARGO_TARGET_TMPDIR");
    let disk = format!("{dir}/xhci-qemu-disk.img");
    std::fs::File::create(&disk)
        .and_then(|f| f.set_len(16 << 20))
        .unwrap();
    let socket = format!("{dir}/qmp-{}.sock", std::process::id());
    let _ = std::fs::remove_file(&socket);
    let mut command = Command::new(qemu);
    command
        .args(["-M", "raspi4b", "-accel", "qtest", "-qtest", "stdio"])
        .args(["-qtest-log", "/dev/null", "-display", "none"])
        .args(["-serial", "null", "-monitor", "none"])
        .args(["-object", "memory-backend-memfd,id=ram,size=2G,share=on"])
        .args(["-machine", "memory-backend=ram"])
        .args(["-qmp", &format!("unix:{socket},server=on,wait=off")])
        .args(["-device", "qemu-xhci,id=xhci,bus=pcie.1,msi=off,msix=off"])
        .args(["-drive", &format!("if=none,id=s,format=raw,file={disk}")])
        .args(["-device", "usb-storage,id=stick,bus=xhci.0,port=1,drive=s"])
        .args(["-device", "usb-kbd,bus=xhci.0,port=2"])
        .args(["-device", "usb-hub,bus=xhci.0,port=3"])
        .args(["-device", "usb-mouse,bus=xhci.0,port=3.2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    // SAFETY: the call only asks to be killed (signal 9) when the test dies.
    unsafe {
        command.pre_exec(|| {
            prctl(1, 9);
            Ok(())
        });
    }
    let mut child = command.spawn().expect("cannot start QEMU");
    let q: Shared = Arc::new(Mutex::new(Pipe {
        to: child.stdin.take().unwrap(),
        from: BufReader::new(child.stdout.take().unwrap()),
    }));
    let pid = child.id();
    let child = Qemu(child, [disk, socket.clone()]);
    // Answers once the machine exists.
    readl(&q, PCIE + 0x406c);

    // Guest memory is an anonymous file of the QEMU process.
    let memory = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .flatten()
        .find(|e| {
            std::fs::read_link(e.path())
                .is_ok_and(|l| l.to_string_lossy().contains("memfd:memory-backend"))
        })
        .expect("guest memory not found");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(memory.path())
        .unwrap();
    // SAFETY: a new shared mapping (read and write) of the whole guest memory,
    // never unmapped while the test runs.
    let ram = unsafe { mmap(std::ptr::null_mut(), RAM, 3, 1, file.as_raw_fd(), 0) };
    assert!(ram as isize != -1, "mmap failed");

    // The little PCIe set-up that is needed: bus numbers, the window from the
    // processor to the bus, the window from the device to memory and BAR 0.
    writel(&q, PCIE + 0x4034, 0x11);
    writel(&q, PCIE + 0x400c, WINDOW_PCI);
    writel(&q, PCIE + 0x4070, 0x03F0_0000);
    writel(&q, PCIE + 0x4080, 6);
    writel(&q, PCIE + 0x4084, 6);
    writel(&q, PCIE + 0x18, 0x0001_0100);
    writel(&q, PCIE + 0x20, 0xC000_C000);
    writel(&q, PCIE + 0x04, 6);
    writel(&q, PCIE + 0x9000, 1 << 20);
    assert_eq!(readl(&q, PCIE + 0x8000), 0x000d_1b36, "no qemu-xhci");
    writel(&q, PCIE + 0x8010, WINDOW_PCI);
    writel(&q, PCIE + 0x8014, 0);
    writel(&q, PCIE + 0x8004, 6);

    let guest = Box::leak(Box::new(Guest {
        q,
        ram: ram as usize,
        next: AtomicU64::new(DMA_START),
        clock_us: AtomicU64::new(0),
        driver: OnceLock::new(),
        interrupts: AtomicU64::new(0),
        stuck: AtomicU64::new(0),
    }));
    (child, guest, Qmp::connect(&socket))
}

const WAIT: u64 = 3_000_000;

fn request(
    x: &Driver,
    id: DeviceId,
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    data: ControlData<'_>,
) -> Result<usize, UsbError> {
    let setup = Setup {
        request_type,
        request,
        value,
        index,
    };
    x.control(id, setup, data, WAIT)
}

/// Endpoints of the first configuration.
fn endpoints(x: &Driver, id: DeviceId) -> Vec<EndpointConfig> {
    let mut d = [0; 512];
    let n = request(x, id, 0x80, 6, 0x200, 0, ControlData::In(&mut d)).unwrap();
    let mut out: Vec<EndpointConfig> = Vec::new();
    let mut at = 0;
    while at + 2 <= n && d[at] >= 2 {
        let len = d[at] as usize;
        if d[at + 1] == 5 && len >= 7 {
            let size = u16::from_le_bytes([d[at + 4], d[at + 5]]);
            out.push(EndpointConfig {
                address: d[at + 2],
                kind: match d[at + 3] & 3 {
                    2 => EndpointKind::Bulk,
                    3 => EndpointKind::Interrupt,
                    _ => EndpointKind::Isochronous,
                },
                max_packet: size & 0x7FF,
                extra_transactions: (size >> 11) as u8 & 3,
                interval: d[at + 6],
                max_burst: 0,
            });
        }
        if d[at + 1] == 0x30 && len >= 6 {
            out.last_mut().unwrap().max_burst = d[at + 2];
        }
        at += len;
    }
    out
}

fn address(x: &Driver, place: Topology) -> (DeviceId, Vec<EndpointConfig>) {
    let id = x.attach(place).expect("attach");
    let mut head = [0; 8];
    assert_eq!(
        request(x, id, 0x80, 6, 0x100, 0, ControlData::In(&mut head)),
        Ok(8)
    );
    let packet = if place.speed >= Speed::Super {
        1 << head[7]
    } else {
        head[7] as u16
    };
    x.set_control_packet_size(id, packet).unwrap();
    let mut all = [0; 18];
    assert_eq!(
        request(x, id, 0x80, 6, 0x100, 0, ControlData::In(&mut all)),
        Ok(18)
    );
    let eps = endpoints(x, id);
    x.configure(id, &eps, None).unwrap();
    request(x, id, 0, 9, 1, 0, ControlData::None).unwrap();
    (id, eps)
}

/// One SCSI command over the bulk only transport. Returns bytes moved and status.
fn scsi(
    x: &Driver,
    id: DeviceId,
    cdb: &[u8],
    input: Option<&mut [u8]>,
    output: Option<&[u8]>,
) -> (usize, u8) {
    let len = input
        .as_ref()
        .map_or(output.map_or(0, <[u8]>::len), |b| b.len());
    let mut cbw = [0; 31];
    cbw[..4].copy_from_slice(b"USBC");
    cbw[4] = 7;
    cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    cbw[12] = if input.is_some() { 0x80 } else { 0 };
    cbw[14] = cdb.len() as u8;
    cbw[15..15 + cdb.len()].copy_from_slice(cdb);
    assert_eq!(x.bulk_out(id, 0x02, &cbw, WAIT), Ok(31));
    let mut moved = 0;
    if let Some(buf) = input {
        moved = x.bulk_in(id, 0x81, buf, WAIT).expect("data in");
    } else if let Some(data) = output {
        moved = x.bulk_out(id, 0x02, data, WAIT).expect("data out");
    }
    let mut csw = [0; 13];
    assert_eq!(x.bulk_in(id, 0x81, &mut csw, WAIT), Ok(13));
    assert_eq!(&csw[..4], b"USBS");
    (moved, csw[12])
}

fn rw10(write: bool, lba: u32, blocks: u16) -> [u8; 10] {
    let mut c = [0; 10];
    c[0] = if write { 0x2A } else { 0x28 };
    c[2..6].copy_from_slice(&lba.to_be_bytes());
    c[7..9].copy_from_slice(&blocks.to_be_bytes());
    c
}

fn report(x: &Driver, id: DeviceId, endpoint: u8) -> Vec<u8> {
    let mut buf = [0; 8];
    for _ in 0..100 {
        if let Some(n) = x.interrupt_read(id, endpoint, &mut buf).unwrap() {
            return buf[..n].to_vec();
        }
        x.wait_event(20_000);
    }
    panic!("no report");
}

#[test]
#[ignore = "needs QEMU, set FE_QEMU"]
fn qemu_xhci() {
    let Ok(qemu) = std::env::var("FE_QEMU") else {
        panic!("set FE_QEMU to the path of qemu-system-aarch64");
    };
    let (_child, guest, mut qmp) = start(&qemu);
    let registers = Registers {
        q: guest.q.clone(),
        base: WINDOW,
    };
    let x = Driver::new(guest, registers, Config::new(0x4000)).expect("controller");
    let x: &'static Driver = Box::leak(Box::new(x));
    assert!(guest.driver.set(x).is_ok());
    let info = x.info();
    assert_eq!((info.usb2_ports, info.usb3_ports), (4, 4));

    x.wait_event(200_000);
    let connected: Vec<u8> = (1..=x.port_count())
        .filter(|p| x.port_status(*p).connected)
        .collect();
    assert_eq!(connected.len(), 3, "{connected:?}");

    let (mut disk, mut keyboard, mut hub) = (None, None, None);
    for port in connected {
        let speed = x.reset_port(port).expect("port reset");
        x.clear_port_changes(port);
        assert!(x.port_status(port).enabled);
        let (id, eps) = address(
            x,
            Topology {
                root_port: port,
                route: 0,
                speed,
                translator: None,
            },
        );
        let mut class = [0; 64];
        request(x, id, 0x80, 6, 0x200, 0, ControlData::In(&mut class)).unwrap();
        match class[14] {
            8 => disk = Some((id, port, speed)),
            3 => keyboard = Some((id, port, speed, eps)),
            _ => hub = Some((id, port, speed, eps)),
        }
        eprintln!("port {port}: {speed:?}, interface class {}", class[14]);
    }

    // Mass storage: short reads, large writes and reads over the rings.
    let (disk, disk_port, disk_speed) = disk.expect("no disk");
    assert_eq!(disk_speed, Speed::Super);
    for _ in 0..3 {
        let mut sense = [0; 18];
        scsi(x, disk, &[0; 6], None, None);
        scsi(x, disk, &[3, 0, 0, 0, 18, 0], Some(&mut sense), None);
    }
    let mut inquiry = [0; 100_000];
    let (n, status) = scsi(
        x,
        disk,
        &[0x12, 0, 0, 0, 36, 0],
        Some(&mut inquiry[..36]),
        None,
    );
    assert_eq!((n, status), (36, 0));
    assert_eq!(&inquiry[8..12], b"QEMU");
    let data: Vec<u8> = (0..1 << 20).map(|i| (i % 253) as u8).collect();
    for round in 0..40 {
        let (n, status) = scsi(x, disk, &rw10(true, round, 2048), None, Some(&data));
        assert_eq!((n, status), (data.len(), 0));
        let mut back = vec![0; data.len()];
        let (n, status) = scsi(x, disk, &rw10(false, round, 2048), Some(&mut back), None);
        assert_eq!((n, status), (data.len(), 0));
        assert!(back == data, "round {round}");
    }
    x.reset_endpoint(disk, 0x81).unwrap();
    x.reset_endpoint(disk, 0x02).unwrap();
    let mut one = [0; 512];
    assert_eq!(
        scsi(x, disk, &rw10(false, 39, 1), Some(&mut one), None),
        (512, 0)
    );
    assert_eq!(one[..], data[..512]);
    // Nothing was asked for: the transfer is taken back after its time.
    let mut b = [0; 512];
    let r = x.bulk_in(disk, 0x81, &mut b, 50_000);
    assert!(
        matches!(r, Err(UsbError::Timeout | UsbError::Stall)),
        "{r:?}"
    );
    if r == Err(UsbError::Stall) {
        x.reset_endpoint(disk, 0x81).unwrap();
        request(x, disk, 2, 1, 0, 0x81, ControlData::None).unwrap();
    }

    // A refused request and the control endpoint afterwards.
    let mut b = [0; 18];
    assert_eq!(
        request(x, disk, 0x80, 0x55, 0, 0, ControlData::In(&mut b)),
        Err(UsbError::Stall)
    );
    assert_eq!(
        request(x, disk, 0x80, 6, 0x100, 0, ControlData::In(&mut b)),
        Ok(18)
    );

    // Keyboard: time out on the idle endpoint, then reports.
    let (keyboard, _, _, eps) = keyboard.expect("no keyboard");
    let ep = eps[0].address;
    let mut b = [0; 8];
    assert_eq!(
        x.bulk_in(keyboard, ep, &mut b, 100_000),
        Err(UsbError::Timeout)
    );
    x.interrupt_start(keyboard, ep, 8).unwrap();
    for _ in 0..20 {
        qmp.run(r#"{"execute":"send-key","arguments":{"keys":[{"type":"qcode","data":"a"}],"hold-time":10}}"#);
        let down = report(x, keyboard, ep);
        assert_eq!((down.len(), down[2]), (8, 4), "{down:?}");
        let up = report(x, keyboard, ep);
        assert_eq!(up[2], 0, "{up:?}");
    }

    // Hub with a mouse behind it: route string and hub slot context.
    let (hub, hub_port, hub_speed, eps) = hub.expect("no hub");
    assert_eq!(hub_speed, Speed::Full);
    x.configure(
        hub,
        &eps,
        Some(HubInfo {
            ports: 8,
            think_time: 0,
            per_port_translators: false,
        }),
    )
    .unwrap();
    request(x, hub, 0, 9, 1, 0, ControlData::None).unwrap();
    x.interrupt_start(hub, eps[0].address, 2).unwrap();
    request(x, hub, 0x23, 3, 8, 2, ControlData::None).unwrap();
    let changed = report(x, hub, eps[0].address);
    assert_eq!(changed[0] & 4, 4, "{changed:?}");
    request(x, hub, 0x23, 3, 4, 2, ControlData::None).unwrap();
    x.wait_event(20_000);
    let mut status = [0; 4];
    request(x, hub, 0xA3, 0, 0, 2, ControlData::In(&mut status)).unwrap();
    assert_eq!(status[0] & 3, 3, "connected and enabled");
    let speed = if status[1] & 2 != 0 {
        Speed::Low
    } else {
        Speed::Full
    };
    let (mouse, _) = address(
        x,
        Topology {
            root_port: hub_port,
            route: 2,
            speed,
            translator: None::<Translator>,
        },
    );

    // Unplug the disk.
    x.clear_port_changes(disk_port);
    qmp.run(r#"{"execute":"device_del","arguments":{"id":"stick"}}"#);
    x.wait_event(200_000);
    for _ in 0..50 {
        if !x.port_status(disk_port).connected {
            break;
        }
        x.wait_event(20_000);
    }
    let s = x.port_status(disk_port);
    assert!(s.changed && !s.connected, "{s:?}");
    assert!(x.bulk_in(disk, 0x81, &mut [0; 13], WAIT).is_err());
    for id in [disk, mouse, hub, keyboard] {
        x.detach(id);
    }
    assert!(x.is_alive());
    x.stop();

    let interrupts = guest.interrupts.load(Ordering::SeqCst);
    eprintln!("{interrupts} interrupts taken");
    assert!(interrupts > 100, "{interrupts}");
    assert_eq!(
        guest.stuck.load(Ordering::SeqCst),
        0,
        "line stayed asserted"
    );
}
