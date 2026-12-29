//! Microchip LAN7515 / LAN78xx USB Gigabit Ethernet driver behind [`fe_hal::NetDevice`].
//!
//! Raspberry Pi 3 Model B+ routes Ethernet through an onboard LAN7515 USB 2.0 hub
//! and Gigabit Ethernet bridge (VID `0x0424`, PID `0x7800`) attached to the BCM2837
//! DWC2 USB host controller.
#![no_std]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use fe_hal::{Env, Level, LinkState, Mutex, NetDevice, NetError, NetStats, RawMutex};
use fe_usb::host::{ControlData, DeviceId, HostController, Setup, UsbError, UsbResult};

/// Microchip / SMSC USB vendor ID.
pub const VENDOR_MICROCHIP: u16 = 0x0424;
/// LAN7515 / LAN7800 USB Gigabit Ethernet product ID (Raspberry Pi 3 Model B+).
pub const PRODUCT_LAN7800: u16 = 0x7800;
/// LAN7801 USB Gigabit Ethernet product ID.
pub const PRODUCT_LAN7801: u16 = 0x7801;
/// LAN7850 USB 2.0 Ethernet product ID.
pub const PRODUCT_LAN7850: u16 = 0x7850;
/// LAN7500 USB Gigabit Ethernet product ID.
pub const PRODUCT_LAN7500: u16 = 0x7500;

/// Returns true if `(vendor, product)` is a Microchip LAN7515/LAN78xx Ethernet device.
pub const fn is_supported(vendor: u16, product: u16) -> bool {
    vendor == VENDOR_MICROCHIP
        && matches!(
            product,
            PRODUCT_LAN7800 | PRODUCT_LAN7801 | PRODUCT_LAN7850 | PRODUCT_LAN7500
        )
}

// USB vendor control requests
const VENDOR_WRITE_REG: u8 = 0xA0;
const VENDOR_READ_REG: u8 = 0xA1;
const REQ_VENDOR_OUT: u8 = 0x40;
const REQ_VENDOR_IN: u8 = 0xC0;

// LAN78xx / LAN7515 register offsets (Microchip LAN7800 Data Sheet)
const ID_REV: u16 = 0x000;
const INT_STS: u16 = 0x00C;
const HW_CFG: u16 = 0x010;
const PMT_CTL: u16 = 0x014;
const BURST_CAP: u16 = 0x090;
const BULK_IN_DLY: u16 = 0x094;
const RFE_CTL: u16 = 0x0B0;
const FCT_RX_CTL: u16 = 0x0C0;
const FCT_TX_CTL: u16 = 0x0C4;
const FCT_RX_FIFO_END: u16 = 0x0C8;
const FCT_TX_FIFO_END: u16 = 0x0CC;
const MAC_CR: u16 = 0x100;
const MAC_RX: u16 = 0x104;
const MAC_TX: u16 = 0x108;
const FLOW: u16 = 0x10C;
const RX_ADDRH: u16 = 0x118;
const RX_ADDRL: u16 = 0x11C;
const MII_ACC: u16 = 0x120;
const MII_DATA: u16 = 0x124;

// Register bit definitions
const HW_CFG_LRST: u32 = 1 << 1;
const HW_CFG_MEF: u32 = 1 << 4;
const HW_CFG_LED0_EN: u32 = 1 << 5;
const HW_CFG_LED1_EN: u32 = 1 << 6;

const PMT_CTL_PHY_RST: u32 = 1 << 4;
const PMT_CTL_READY: u32 = 1 << 7;

const RFE_CTL_AB: u32 = 1 << 10; // Accept broadcast
const RFE_CTL_AM: u32 = 1 << 9; // Accept multicast
const RFE_CTL_AU: u32 = 1 << 8; // Accept unicast

const FCT_CTL_EN: u32 = 1 << 31;
const FCT_CTL_RST: u32 = 1 << 30;

const MAC_CR_AUTO_DUPLEX: u32 = 1 << 12;
const MAC_CR_AUTO_SPEED: u32 = 1 << 11;
const MAC_RX_RXEN: u32 = 1 << 0;
const MAC_RX_FCS_STRIP: u32 = 1 << 4;
const MAC_RX_MAX_SIZE_SHIFT: u32 = 16;
const MAC_TX_TXEN: u32 = 1 << 0;

// MII access register
const MII_ACC_BUSY: u32 = 1 << 0;
#[cfg(test)]
const MII_ACC_WRITE: u32 = 1 << 1;
const MII_ACC_REG_SHIFT: u32 = 6;
const MII_ACC_PHY_SHIFT: u32 = 11;
const INTERNAL_PHY_ADDR: u32 = 1;

// Standard IEEE 802.3 MII PHY registers
const PHY_BMSR: u16 = 1;
const PHY_ANAR: u16 = 4;
const PHY_ANLPAR: u16 = 5;
const PHY_GBCR: u16 = 9;
const PHY_GBSR: u16 = 10;

const BMSR_LSTATUS: u16 = 1 << 2;
const ANAR_100FULL: u16 = 1 << 8;
const ANAR_100HALF: u16 = 1 << 7;
const ANAR_10FULL: u16 = 1 << 6;
const ANAR_10HALF: u16 = 1 << 5;
const GBCR_1000FULL: u16 = 1 << 9;
const GBCR_1000HALF: u16 = 1 << 8;
const GBSR_1000FULL: u16 = 1 << 11;
const GBSR_1000HALF: u16 = 1 << 10;

// USB bulk TX/RX command headers
const TX_CMD_A_LEN_MASK: u32 = 0x000F_FFFF;
const TX_CMD_A_FCS: u32 = 1 << 22;
const RX_CMD_A_LEN_MASK: u32 = 0x0000_3FFF;
const RX_CMD_A_RED: u32 = 1 << 22;

const TX_HEADER_LEN: usize = 8;
const RX_HEADER_LEN: usize = 10;
const MAX_FRAME_LEN: usize = 1536;
const MAX_RX_QUEUE: usize = 64;
const CTRL_TIMEOUT_US: u64 = 200_000;
const TX_TIMEOUT_US: u64 = 200_000;

/// Endpoints and MAC address for initializing [`Lan7515`].
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub dev: DeviceId,
    pub bulk_in: u8,
    pub bulk_out: u8,
    pub mac: [u8; 6],
}

struct Inner {
    link: LinkState,
    stats: NetStats,
    rx_queue: VecDeque<Vec<u8>>,
}

/// Microchip LAN7515/LAN78xx USB Ethernet device.
pub struct Lan7515<L: RawMutex> {
    env: &'static dyn Env,
    host: Arc<dyn HostController>,
    config: Config,
    detached: AtomicBool,
    inner: Mutex<L, Inner>,
}

impl<L: RawMutex> Lan7515<L> {
    /// Resets and configures the LAN7515/LAN78xx device and reads its initial PHY link state.
    pub fn new(
        env: &'static dyn Env,
        host: Arc<dyn HostController>,
        config: Config,
    ) -> UsbResult<Self> {
        let dev = Self {
            env,
            host,
            config,
            detached: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                link: LinkState::default(),
                stats: NetStats::default(),
                rx_queue: VecDeque::new(),
            }),
        };
        dev.init_chip()?;
        Ok(dev)
    }

    fn read_reg(&self, reg: u16) -> UsbResult<u32> {
        let mut buf = [0u8; 4];
        let n = self.host.control(
            self.config.dev,
            Setup {
                request_type: REQ_VENDOR_IN,
                request: VENDOR_READ_REG,
                value: 0,
                index: reg,
            },
            ControlData::In(&mut buf),
            CTRL_TIMEOUT_US,
        )?;
        if n < 4 {
            return Err(UsbError::Io);
        }
        Ok(u32::from_le_bytes(buf))
    }

    fn write_reg(&self, reg: u16, value: u32) -> UsbResult<()> {
        let buf = value.to_le_bytes();
        self.host.control(
            self.config.dev,
            Setup {
                request_type: REQ_VENDOR_OUT,
                request: VENDOR_WRITE_REG,
                value: 0,
                index: reg,
            },
            ControlData::Out(&buf),
            CTRL_TIMEOUT_US,
        )?;
        Ok(())
    }

    fn read_phy(&self, reg: u16) -> UsbResult<u16> {
        self.wait_mii_idle()?;
        let cmd = (INTERNAL_PHY_ADDR << MII_ACC_PHY_SHIFT)
            | (u32::from(reg & 0x1F) << MII_ACC_REG_SHIFT)
            | MII_ACC_BUSY;
        self.write_reg(MII_ACC, cmd)?;
        self.wait_mii_idle()?;
        Ok((self.read_reg(MII_DATA)? & 0xFFFF) as u16)
    }

    fn wait_mii_idle(&self) -> UsbResult<()> {
        for _ in 0..100 {
            if self.read_reg(MII_ACC)? & MII_ACC_BUSY == 0 {
                return Ok(());
            }
            self.env.delay_us(100);
        }
        Err(UsbError::Timeout)
    }

    fn init_chip(&self) -> UsbResult<()> {
        let id_rev = self.read_reg(ID_REV)?;

        // Lite reset and wait for completion.
        self.write_reg(HW_CFG, HW_CFG_LRST)?;
        for _ in 0..100 {
            if self.read_reg(HW_CFG)? & HW_CFG_LRST == 0 {
                break;
            }
            self.env.sleep_us(1_000);
        }

        // Wait for PMT ready and reset PHY if needed.
        let pmt = self.read_reg(PMT_CTL)?;
        if pmt & PMT_CTL_READY == 0 {
            self.write_reg(PMT_CTL, pmt | PMT_CTL_PHY_RST)?;
            for _ in 0..100 {
                let v = self.read_reg(PMT_CTL)?;
                if (v & PMT_CTL_PHY_RST == 0) && (v & PMT_CTL_READY != 0) {
                    break;
                }
                self.env.sleep_us(1_000);
            }
        }

        // Enable multiple Ethernet frames per USB transfer and link LEDs.
        self.write_reg(HW_CFG, HW_CFG_MEF | HW_CFG_LED0_EN | HW_CFG_LED1_EN)?;

        // Program board MAC address.
        let m = self.config.mac;
        let addr_lo = u32::from_le_bytes([m[0], m[1], m[2], m[3]]);
        let addr_hi = u32::from_le_bytes([m[4], m[5], 0, 0]);
        self.write_reg(RX_ADDRL, addr_lo)?;
        self.write_reg(RX_ADDRH, addr_hi)?;

        // Configure USB burst cap, bulk-IN delay, and FIFOs (12 KiB RX, 12 KiB TX).
        self.write_reg(BURST_CAP, 16)?;
        self.write_reg(BULK_IN_DLY, 0x0800)?;
        self.write_reg(FCT_RX_FIFO_END, (12 * 1024 - 512) / 512)?;
        self.write_reg(FCT_TX_FIFO_END, (12 * 1024 - 512) / 512)?;
        self.write_reg(FCT_RX_CTL, FCT_CTL_RST)?;
        self.write_reg(FCT_TX_CTL, FCT_CTL_RST)?;
        self.write_reg(FLOW, 0)?;

        // Accept broadcast, multicast, and unicast frames matching RX_ADDR.
        self.write_reg(RFE_CTL, RFE_CTL_AB | RFE_CTL_AM | RFE_CTL_AU)?;
        self.write_reg(INT_STS, u32::MAX)?;

        // Enable MAC auto speed/duplex, RX (with FCS strip), TX, and FCT engines.
        self.write_reg(MAC_CR, MAC_CR_AUTO_DUPLEX | MAC_CR_AUTO_SPEED)?;
        self.write_reg(
            MAC_RX,
            MAC_RX_RXEN | MAC_RX_FCS_STRIP | ((MAX_FRAME_LEN as u32) << MAC_RX_MAX_SIZE_SHIFT),
        )?;
        self.write_reg(MAC_TX, MAC_TX_TXEN)?;
        self.write_reg(FCT_RX_CTL, FCT_CTL_EN)?;
        self.write_reg(FCT_TX_CTL, FCT_CTL_EN)?;

        let link = self.read_link_state().unwrap_or_default();
        self.inner.lock().link = link;
        self.env.log(
            Level::Info,
            format_args!(
                "lan7515: id {id_rev:#010x}, mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}",
                m[0],
                m[1],
                m[2],
                m[3],
                m[4],
                m[5],
                if link.up { "up" } else { "down" }
            ),
        );
        Ok(())
    }

    fn read_link_state(&self) -> UsbResult<LinkState> {
        // BMSR link status is latched-low; read twice to get current link state.
        let _ = self.read_phy(PHY_BMSR)?;
        let bmsr = self.read_phy(PHY_BMSR)?;
        if bmsr & BMSR_LSTATUS == 0 {
            return Ok(LinkState::default());
        }
        let gbcr = self.read_phy(PHY_GBCR).unwrap_or(0);
        let gbsr = self.read_phy(PHY_GBSR).unwrap_or(0);
        if (gbcr & GBCR_1000FULL != 0) && (gbsr & GBSR_1000FULL != 0) {
            return Ok(LinkState {
                up: true,
                mbps: 1000,
                full_duplex: true,
            });
        }
        if (gbcr & GBCR_1000HALF != 0) && (gbsr & GBSR_1000HALF != 0) {
            return Ok(LinkState {
                up: true,
                mbps: 1000,
                full_duplex: false,
            });
        }
        let common = self.read_phy(PHY_ANAR).unwrap_or(0) & self.read_phy(PHY_ANLPAR).unwrap_or(0);
        if common & ANAR_100FULL != 0 {
            Ok(LinkState {
                up: true,
                mbps: 100,
                full_duplex: true,
            })
        } else if common & ANAR_100HALF != 0 {
            Ok(LinkState {
                up: true,
                mbps: 100,
                full_duplex: false,
            })
        } else if common & ANAR_10FULL != 0 {
            Ok(LinkState {
                up: true,
                mbps: 10,
                full_duplex: true,
            })
        } else if common & ANAR_10HALF != 0 {
            Ok(LinkState {
                up: true,
                mbps: 10,
                full_duplex: false,
            })
        } else {
            Ok(LinkState {
                up: true,
                mbps: 100,
                full_duplex: true,
            })
        }
    }

    /// Reads one bulk-IN USB transfer, deframes all Ethernet packets inside it,
    /// and returns how many frames were queued for [`NetDevice::receive`].
    pub fn poll_rx(&self, timeout_us: u64) -> usize {
        if self.detached.load(Ordering::Acquire) {
            return 0;
        }
        let mut buf = vec![0u8; 4096];
        let n = match self
            .host
            .bulk_in(self.config.dev, self.config.bulk_in, &mut buf, timeout_us)
        {
            Ok(n) if n >= RX_HEADER_LEN => n,
            Ok(_) => return 0,
            Err(UsbError::Gone) => {
                self.detach();
                return 0;
            }
            Err(_) => return 0,
        };
        let mut inner = self.inner.lock();
        let mut offset = 0usize;
        let mut pushed = 0usize;
        while offset + RX_HEADER_LEN <= n {
            let cmd_a = u32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
            let frame_len = (cmd_a & RX_CMD_A_LEN_MASK) as usize;
            let payload_start = offset + RX_HEADER_LEN;
            let payload_end = payload_start.saturating_add(frame_len);
            if payload_end > n {
                inner.stats.rx_errors += 1;
                break;
            }
            if cmd_a & RX_CMD_A_RED != 0 || !(14..=MAX_FRAME_LEN).contains(&frame_len) {
                inner.stats.rx_errors += 1;
            } else {
                if inner.rx_queue.len() >= MAX_RX_QUEUE {
                    inner.rx_queue.pop_front();
                }
                inner
                    .rx_queue
                    .push_back(buf[payload_start..payload_end].to_vec());
                inner.stats.rx_packets += 1;
                inner.stats.rx_bytes += frame_len as u64;
                pushed += 1;
            }
            // Frames inside a batched bulk-IN transfer are aligned to 4-byte boundaries.
            offset = (payload_end + 3) & !3;
        }
        pushed
    }

    /// Marks the USB adapter as detached so future transmits return `LinkDown`.
    pub fn detach(&self) {
        self.detached.store(true, Ordering::Release);
        self.inner.lock().link = LinkState::default();
    }

    /// Returns true if the USB adapter was detached.
    pub fn is_detached(&self) -> bool {
        self.detached.load(Ordering::Acquire)
    }
}

impl<L: RawMutex + Send + Sync> NetDevice for Lan7515<L> {
    fn mac(&self) -> [u8; 6] {
        self.config.mac
    }

    fn link(&self) -> LinkState {
        if self.detached.load(Ordering::Acquire) {
            return LinkState::default();
        }
        self.inner.lock().link
    }

    fn receive(&self, buf: &mut [u8]) -> Option<usize> {
        let frame = self.inner.lock().rx_queue.pop_front()?;
        if frame.len() > buf.len() {
            return None;
        }
        buf[..frame.len()].copy_from_slice(&frame);
        Some(frame.len())
    }

    fn transmit(&self, frame: &[u8]) -> Result<(), NetError> {
        if self.detached.load(Ordering::Acquire) || !self.inner.lock().link.up {
            return Err(NetError::LinkDown);
        }
        if frame.len() > MAX_FRAME_LEN {
            return Err(NetError::TooLong);
        }
        let mut pkt = Vec::with_capacity(TX_HEADER_LEN + frame.len());
        let cmd_a = ((frame.len() as u32) & TX_CMD_A_LEN_MASK) | TX_CMD_A_FCS;
        let cmd_b = 0u32;
        pkt.extend_from_slice(&cmd_a.to_le_bytes());
        pkt.extend_from_slice(&cmd_b.to_le_bytes());
        pkt.extend_from_slice(frame);

        match self
            .host
            .bulk_out(self.config.dev, self.config.bulk_out, &pkt, TX_TIMEOUT_US)
        {
            Ok(_) => {
                let mut inner = self.inner.lock();
                inner.stats.tx_packets += 1;
                inner.stats.tx_bytes += frame.len() as u64;
                Ok(())
            }
            Err(UsbError::Gone) => {
                self.detach();
                Err(NetError::LinkDown)
            }
            Err(_) => {
                self.inner.lock().stats.tx_errors += 1;
                Err(NetError::Busy)
            }
        }
    }

    fn interrupt(&self) -> bool {
        !self.inner.lock().rx_queue.is_empty()
    }

    fn poll(&self) {
        if self.detached.load(Ordering::Acquire) {
            return;
        }
        match self.read_link_state() {
            Ok(link) => self.inner.lock().link = link,
            Err(UsbError::Gone) => self.detach(),
            Err(_) => {}
        }
    }

    fn stats(&self) -> NetStats {
        self.inner.lock().stats
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::collections::BTreeMap;
    use fe_hal::mock::{MockEnv, TestLock};
    use fe_usb::host::{EndpointConfig, HubInfo, PortStatus, Speed, Topology};
    use std::sync::Mutex as StdMutex;

    struct MockUsbNetState {
        regs: BTreeMap<u16, u32>,
        phy: BTreeMap<u16, u16>,
        tx_packets: Vec<Vec<u8>>,
        rx_bulk: VecDeque<Vec<u8>>,
    }

    struct MockHost(StdMutex<MockUsbNetState>);

    impl MockHost {
        fn new() -> Arc<Self> {
            let mut regs = BTreeMap::new();
            regs.insert(ID_REV, 0x7800_0002);
            regs.insert(PMT_CTL, PMT_CTL_READY);
            let mut phy = BTreeMap::new();
            phy.insert(PHY_BMSR, BMSR_LSTATUS);
            phy.insert(PHY_GBCR, GBCR_1000FULL);
            phy.insert(PHY_GBSR, GBSR_1000FULL);
            phy.insert(PHY_ANAR, ANAR_100FULL);
            phy.insert(PHY_ANLPAR, ANAR_100FULL);
            Arc::new(Self(StdMutex::new(MockUsbNetState {
                regs,
                phy,
                tx_packets: Vec::new(),
                rx_bulk: VecDeque::new(),
            })))
        }
    }

    impl HostController for MockHost {
        fn port_count(&self) -> u8 {
            1
        }
        fn port_status(&self, _: u8) -> PortStatus {
            PortStatus::default()
        }
        fn reset_port(&self, _: u8) -> UsbResult<Speed> {
            Ok(Speed::High)
        }
        fn clear_port_changes(&self, _: u8) {}
        fn attach(&self, _: Topology) -> UsbResult<DeviceId> {
            Ok(1)
        }
        fn set_control_packet_size(&self, _: DeviceId, _: u16) -> UsbResult<()> {
            Ok(())
        }
        fn configure(
            &self,
            _: DeviceId,
            _: &[EndpointConfig],
            _: Option<HubInfo>,
        ) -> UsbResult<()> {
            Ok(())
        }
        fn detach(&self, _: DeviceId) {}
        fn interrupt_start(&self, _: DeviceId, _: u8, _: usize) -> UsbResult<()> {
            Ok(())
        }
        fn interrupt_read(&self, _: DeviceId, _: u8, _: &mut [u8]) -> UsbResult<Option<usize>> {
            Ok(None)
        }
        fn reset_endpoint(&self, _: DeviceId, _: u8) -> UsbResult<()> {
            Ok(())
        }
        fn wait_event(&self, _: u64) {}

        fn control(
            &self,
            _: DeviceId,
            setup: Setup,
            data: ControlData<'_>,
            _: u64,
        ) -> UsbResult<usize> {
            let mut st = self.0.lock().unwrap();
            match (setup.request_type, setup.request) {
                (REQ_VENDOR_IN, VENDOR_READ_REG) => {
                    let v = *st.regs.get(&setup.index).unwrap_or(&0);
                    if let ControlData::In(buf) = data {
                        buf[..4].copy_from_slice(&v.to_le_bytes());
                        return Ok(4);
                    }
                    Err(UsbError::Invalid)
                }
                (REQ_VENDOR_OUT, VENDOR_WRITE_REG) => {
                    if let ControlData::Out(buf) = data {
                        let v = u32::from_le_bytes(buf[..4].try_into().unwrap());
                        match setup.index {
                            HW_CFG => {
                                // Clear LRST bit immediately.
                                st.regs.insert(HW_CFG, v & !HW_CFG_LRST);
                            }
                            MII_ACC => {
                                let reg = ((v >> MII_ACC_REG_SHIFT) & 0x1F) as u16;
                                if v & MII_ACC_WRITE == 0 {
                                    let pv = *st.phy.get(&reg).unwrap_or(&0);
                                    st.regs.insert(MII_DATA, u32::from(pv));
                                }
                                st.regs.insert(MII_ACC, v & !MII_ACC_BUSY);
                            }
                            other => {
                                st.regs.insert(other, v);
                            }
                        }
                        return Ok(4);
                    }
                    Err(UsbError::Invalid)
                }
                _ => Err(UsbError::Invalid),
            }
        }

        fn bulk_in(&self, _: DeviceId, _: u8, buf: &mut [u8], _: u64) -> UsbResult<usize> {
            let mut st = self.0.lock().unwrap();
            let Some(pkt) = st.rx_bulk.pop_front() else {
                return Err(UsbError::Timeout);
            };
            let n = pkt.len().min(buf.len());
            buf[..n].copy_from_slice(&pkt[..n]);
            Ok(n)
        }

        fn bulk_out(&self, _: DeviceId, _: u8, data: &[u8], _: u64) -> UsbResult<usize> {
            self.0.lock().unwrap().tx_packets.push(data.to_vec());
            Ok(data.len())
        }
    }

    #[test]
    fn lan7515_init_mac_link_tx_and_batched_rx() {
        assert!(is_supported(0x0424, 0x7800));
        assert!(is_supported(0x0424, 0x7500));
        assert!(!is_supported(0x1234, 0x5678));

        let env = MockEnv::leak();
        let host = MockHost::new();
        let mac = [0xB8, 0x27, 0xEB, 0x12, 0x34, 0x56];
        let nic = Lan7515::<TestLock>::new(
            env,
            host.clone(),
            Config {
                dev: 2,
                bulk_in: 0x81,
                bulk_out: 0x02,
                mac,
            },
        )
        .unwrap();

        assert_eq!(nic.mac(), mac);
        assert_eq!(
            nic.link(),
            LinkState {
                up: true,
                mbps: 1000,
                full_duplex: true,
            }
        );

        // Verify MAC address written to RX_ADDRL and RX_ADDRH.
        {
            let st = host.0.lock().unwrap();
            assert_eq!(
                st.regs[&RX_ADDRL],
                u32::from_le_bytes([0xB8, 0x27, 0xEB, 0x12])
            );
            assert_eq!(
                st.regs[&RX_ADDRH],
                u32::from_le_bytes([0x34, 0x56, 0x00, 0x00])
            );
        }

        // Transmit an Ethernet frame and verify 8-byte TX command header.
        let frame = [0xFFu8; 60];
        nic.transmit(&frame).unwrap();
        {
            let st = host.0.lock().unwrap();
            assert_eq!(st.tx_packets.len(), 1);
            let tx = &st.tx_packets[0];
            assert_eq!(tx.len(), TX_HEADER_LEN + 60);
            assert_eq!(
                u32::from_le_bytes(tx[0..4].try_into().unwrap()),
                60 | TX_CMD_A_FCS
            );
            assert_eq!(&tx[TX_HEADER_LEN..], &frame);
        }

        // Queue a batched bulk-IN transfer with 2 valid frames + 1 error frame.
        let mut batch = Vec::new();
        let f1 = vec![0x11u8; 42];
        batch.extend_from_slice(&(f1.len() as u32).to_le_bytes());
        batch.extend_from_slice(&0u32.to_le_bytes());
        batch.extend_from_slice(&0u16.to_le_bytes());
        batch.extend_from_slice(&f1);
        while batch.len() % 4 != 0 {
            batch.push(0);
        }
        let f_err = vec![0xEEu8; 20];
        batch.extend_from_slice(&((f_err.len() as u32) | RX_CMD_A_RED).to_le_bytes());
        batch.extend_from_slice(&0u32.to_le_bytes());
        batch.extend_from_slice(&0u16.to_le_bytes());
        batch.extend_from_slice(&f_err);
        while batch.len() % 4 != 0 {
            batch.push(0);
        }
        let f2 = vec![0x22u8; 64];
        batch.extend_from_slice(&(f2.len() as u32).to_le_bytes());
        batch.extend_from_slice(&0u32.to_le_bytes());
        batch.extend_from_slice(&0u16.to_le_bytes());
        batch.extend_from_slice(&f2);

        host.0.lock().unwrap().rx_bulk.push_back(batch);
        assert_eq!(nic.poll_rx(10_000), 2);
        assert!(nic.interrupt());

        let mut rx_buf = [0u8; 1536];
        assert_eq!(nic.receive(&mut rx_buf), Some(42));
        assert_eq!(&rx_buf[..42], &f1[..]);
        assert_eq!(nic.receive(&mut rx_buf), Some(64));
        assert_eq!(&rx_buf[..64], &f2[..]);
        assert_eq!(nic.receive(&mut rx_buf), None);

        let stats = nic.stats();
        assert_eq!(stats.tx_packets, 1);
        assert_eq!(stats.rx_packets, 2);
        assert_eq!(stats.rx_errors, 1);

        // Detach transitions link down and rejects further TX.
        nic.detach();
        assert!(!nic.link().up);
        assert_eq!(nic.transmit(&frame), Err(NetError::LinkDown));
    }
}
