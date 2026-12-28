//! An environment with a clock that runs faster than the real one, and a sink that
//! records what the stack delivers.

use fe_abi::input::InputEvent;
use fe_hal::{BlockDevice, DmaRegion, Env, Level};
use fe_usb::{DeviceInfo, DiskId, DiskInfo, InputId, InputInfo, Sink};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Virtual microseconds per real one.
const SCALE: u64 = 10;

pub struct TestEnv {
    start: Instant,
    pub log: Mutex<Vec<(Level, String)>>,
}

impl TestEnv {
    pub fn leak() -> &'static TestEnv {
        Box::leak(Box::new(TestEnv {
            start: Instant::now(),
            log: Mutex::new(Vec::new()),
        }))
    }

    pub fn lines(&self, containing: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.1.contains(containing))
            .count()
    }
}

impl Env for TestEnv {
    fn now_us(&self) -> u64 {
        1 + self.start.elapsed().as_micros() as u64 * SCALE
    }
    fn delay_us(&self, us: u64) {
        let end = self.now_us() + us;
        while self.now_us() < end {
            std::hint::spin_loop();
        }
    }
    fn sleep_us(&self, us: u64) {
        std::thread::sleep(Duration::from_micros(us / SCALE));
    }
    fn dma_alloc(&self, _len: usize, _align: usize) -> Option<DmaRegion> {
        None
    }
    unsafe fn dma_free(&self, _region: DmaRegion) {}
    fn dma_wmb(&self) {}
    fn dma_rmb(&self) {}
    fn log(&self, level: Level, args: std::fmt::Arguments<'_>) {
        if std::env::var_os("FE_MOCK_LOG").is_some() {
            eprintln!("{:>9} [{level:?}] {args}", self.now_us());
        }
        self.log.lock().unwrap().push((level, args.to_string()));
    }
}

#[derive(Default)]
pub struct Seen {
    pub inputs: BTreeMap<InputId, InputInfo>,
    pub removed_inputs: Vec<InputId>,
    pub events: Vec<(InputId, InputEvent)>,
    pub disks: BTreeMap<DiskId, (Arc<dyn BlockDevice>, DiskInfo)>,
    pub removed_disks: Vec<DiskId>,
    pub devices: Vec<DeviceInfo>,
    disks_added: usize,
}

#[derive(Default)]
pub struct TestSink(pub Mutex<Seen>);

impl Sink for TestSink {
    fn input_added(&self, id: InputId, info: &InputInfo) {
        let old = self.0.lock().unwrap().inputs.insert(id, info.clone());
        assert!(old.is_none(), "input id used twice");
    }
    fn input_events(&self, id: InputId, events: &[InputEvent]) {
        let mut s = self.0.lock().unwrap();
        assert!(s.inputs.contains_key(&id), "events for an unknown device");
        assert_eq!(
            events.last().map(|e| e.kind),
            Some(0),
            "no EV_SYN at the end"
        );
        s.events.extend(events.iter().map(|&e| (id, e)));
    }
    fn input_removed(&self, id: InputId) {
        let mut s = self.0.lock().unwrap();
        assert!(s.inputs.remove(&id).is_some(), "removed twice");
        s.removed_inputs.push(id);
    }
    fn disk_added(&self, id: DiskId, disk: Arc<dyn BlockDevice>, info: &DiskInfo) {
        // The kernel reads the partition table right here.
        let mut first = [0u8; 512];
        let _ = disk.read_blocks(0, &mut first);
        let mut s = self.0.lock().unwrap();
        s.disks_added += 1;
        assert!(s.disks.insert(id, (disk, info.clone())).is_none());
    }
    fn disk_removed(&self, id: DiskId) {
        let mut s = self.0.lock().unwrap();
        assert!(s.disks.remove(&id).is_some(), "unknown disk removed");
        s.removed_disks.push(id);
    }
    fn devices_changed(&self, devices: &[DeviceInfo]) {
        self.0.lock().unwrap().devices = devices.to_vec();
    }
}

impl TestSink {
    /// Key and button events as (code, value), in order.
    pub fn keys(&self) -> Vec<(u16, i32)> {
        self.0
            .lock()
            .unwrap()
            .events
            .iter()
            .filter(|e| e.1.kind == 1)
            .map(|e| (e.1.code, e.1.value))
            .collect()
    }
    pub fn events(&self) -> Vec<(u16, u16, i32)> {
        self.0
            .lock()
            .unwrap()
            .events
            .iter()
            .map(|e| (e.1.kind, e.1.code, e.1.value))
            .collect()
    }
    pub fn clear_events(&self) {
        self.0.lock().unwrap().events.clear();
    }
    pub fn disks_added(&self) -> usize {
        self.0.lock().unwrap().disks_added
    }
    pub fn disk(&self) -> Arc<dyn BlockDevice> {
        self.0
            .lock()
            .unwrap()
            .disks
            .values()
            .next()
            .expect("no disk")
            .0
            .clone()
    }
}
