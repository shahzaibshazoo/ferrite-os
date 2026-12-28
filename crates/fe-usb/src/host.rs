//! What a USB host controller offers to the USB core.
//!
//! `fe-xhci` implements [`HostController`], the rest of this crate uses it.
//! All calls come from ordinary threads and may sleep. Several threads may call at
//! the same time, for example one that reads a disk while another handles a new device.

use fe_abi::Errno;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Speed {
    /// 1.5 Mbit/s
    Low,
    /// 12 Mbit/s
    Full,
    /// 480 Mbit/s
    High,
    /// 5 Gbit/s
    Super,
    /// 10 Gbit/s and more
    SuperPlus,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbError {
    /// The device refused the request. The endpoint is halted until [`HostController::reset_endpoint`],
    /// except for the control endpoint, which recovers by itself.
    Stall,
    Timeout,
    /// The device or the controller is gone.
    Gone,
    /// Transmission errors, or more data than asked for.
    Io,
    /// The controller has no slot, memory or bandwidth left.
    NoResources,
    /// The caller passed something that cannot work.
    Invalid,
}

impl From<UsbError> for Errno {
    fn from(e: UsbError) -> Errno {
        match e {
            UsbError::Stall => Errno::EPIPE,
            UsbError::Timeout => Errno::ETIMEDOUT,
            UsbError::Gone => Errno::ENODEV,
            UsbError::Io => Errno::EIO,
            UsbError::NoResources => Errno::ENOMEM,
            UsbError::Invalid => Errno::EINVAL,
        }
    }
}

pub type UsbResult<T> = Result<T, UsbError>;

/// A device the controller knows, for xHCI the slot number. Never 0.
pub type DeviceId = u8;

/// State of a port of the root hub.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PortStatus {
    pub connected: bool,
    pub enabled: bool,
    pub over_current: bool,
    /// Known while a device is connected, for USB 2 ports reliable only after a reset.
    pub speed: Option<Speed>,
    /// Something changed since the last [`HostController::clear_port_changes`].
    pub changed: bool,
}

/// Where a device is plugged in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Topology {
    /// Port of the root hub, counted from 1.
    pub root_port: u8,
    /// Port numbers of the hubs in between, 4 bits per level, the hub next to the
    /// root in the lowest bits. 0 for a device directly at the root hub.
    pub route: u32,
    pub speed: Speed,
    /// For a low or full speed device behind a high speed hub: that hub and the port there.
    pub translator: Option<Translator>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Translator {
    pub hub: DeviceId,
    pub port: u8,
    /// The hub has one transaction translator per port and this mode is active.
    pub per_port: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndpointKind {
    Isochronous,
    Bulk,
    Interrupt,
}

/// An endpoint other than the control endpoint, as described by the device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EndpointConfig {
    /// Endpoint address of the descriptor, bit 7 set for IN.
    pub address: u8,
    pub kind: EndpointKind,
    /// Bytes per packet without the bits for additional transactions.
    pub max_packet: u16,
    /// Additional transactions per microframe for high speed periodic endpoints, 0 to 2.
    pub extra_transactions: u8,
    /// `bInterval` of the descriptor.
    pub interval: u8,
    /// `bMaxBurst` of the SuperSpeed companion descriptor, else 0.
    pub max_burst: u8,
}

/// Told to the controller when a hub is configured.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HubInfo {
    pub ports: u8,
    /// Transaction translator think time from the hub descriptor, 0 to 3.
    pub think_time: u8,
    pub per_port_translators: bool,
}

/// The eight bytes that start a control transfer. Direction is bit 7 of `request_type`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
}

/// Data stage of a control transfer. Its length becomes `wLength`.
#[derive(Debug)]
pub enum ControlData<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

pub trait HostController: Send + Sync {
    /// Ports of the root hub are numbered from 1 to this value.
    fn port_count(&self) -> u8;
    fn port_status(&self, port: u8) -> PortStatus;
    /// Resets the port and waits until the device can be addressed, including recovery time.
    /// Returns its speed.
    fn reset_port(&self, port: u8) -> UsbResult<Speed>;
    fn clear_port_changes(&self, port: u8);

    /// Takes the device that answers on the default address and gives it an address of its own.
    /// The caller has reset the port in front of it. The control endpoint works afterwards.
    fn attach(&self, place: Topology) -> UsbResult<DeviceId>;
    /// Packet size of the control endpoint, once the first 8 bytes of the device descriptor are known.
    fn set_control_packet_size(&self, dev: DeviceId, bytes: u16) -> UsbResult<()>;
    /// Prepares the endpoints of the chosen configuration. Called before SET_CONFIGURATION is sent.
    /// Replaces an earlier list.
    fn configure(
        &self,
        dev: DeviceId,
        endpoints: &[EndpointConfig],
        hub: Option<HubInfo>,
    ) -> UsbResult<()>;
    /// Ends all transfers of the device with [`UsbError::Gone`] and forgets it.
    fn detach(&self, dev: DeviceId);

    /// Returns the number of bytes in the data stage. Transfers on one control endpoint are done one after the other.
    fn control(
        &self,
        dev: DeviceId,
        setup: Setup,
        data: ControlData<'_>,
        timeout_us: u64,
    ) -> UsbResult<usize>;
    /// Reads until the buffer is full or a short packet arrives. Any length, any alignment.
    fn bulk_in(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
        timeout_us: u64,
    ) -> UsbResult<usize>;
    fn bulk_out(
        &self,
        dev: DeviceId,
        endpoint: u8,
        data: &[u8],
        timeout_us: u64,
    ) -> UsbResult<usize>;
    /// Starts to poll an interrupt IN endpoint for reports of at most `report_len` bytes.
    /// Reports are collected until somebody reads them, the oldest are dropped when too many wait.
    fn interrupt_start(&self, dev: DeviceId, endpoint: u8, report_len: usize) -> UsbResult<()>;
    /// Next report, `Ok(None)` when there is none now.
    fn interrupt_read(
        &self,
        dev: DeviceId,
        endpoint: u8,
        buf: &mut [u8],
    ) -> UsbResult<Option<usize>>;
    /// Clears a halted endpoint in the controller and sets its data toggle to 0. The caller sends
    /// CLEAR_FEATURE to the device as well.
    fn reset_endpoint(&self, dev: DeviceId, endpoint: u8) -> UsbResult<()>;

    /// Sleeps until a port changed, a report arrived or the time is up. Returns at once when
    /// something happened since the last call.
    fn wait_event(&self, timeout_us: u64);
}
