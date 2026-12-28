//! Network cards.

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LinkState {
    pub up: bool,
    pub mbps: u32,
    pub full_duplex: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct NetStats {
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NetError {
    /// The transmit ring is full, try again after the next interrupt.
    Busy,
    /// Frame longer than the hardware accepts.
    TooLong,
    LinkDown,
}

/// An Ethernet card. Frames start at the destination address and carry no
/// checksum trailer.
pub trait NetDevice: Send + Sync {
    fn mac(&self) -> [u8; 6];
    fn link(&self) -> LinkState;
    /// Copies the next received frame into `buf` and returns its length.
    /// `buf` holds at least 1536 bytes.
    fn receive(&self, buf: &mut [u8]) -> Option<usize>;
    fn transmit(&self, frame: &[u8]) -> Result<(), NetError>;
    /// Called from the interrupt handler. Acknowledges the device and returns
    /// true when the network thread should look for work.
    fn interrupt(&self) -> bool;
    /// Called about twice a second from a thread, for link changes and stalled rings.
    fn poll(&self) {}
    fn stats(&self) -> NetStats;
}
