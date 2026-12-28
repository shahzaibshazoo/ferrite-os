//! MDIO and the PHY.
//!
//! Registers 0 to 15 are IEEE 802.3 clause 22 and clause 28. The Broadcom
//! specific ones follow FreeBSD `sys/dev/mii/brgphy.c` and `brgphyreg.h`, and
//! EDK2 `Silicon/Broadcom/Drivers/Net/BcmGenetDxe/GenetUtil.c`.

use crate::GenetError;
use crate::regs::*;
use fe_hal::{Env, Level, Mmio, wait_until};

pub const PHY_ADDRESS: u8 = 1;

/// FreeBSD and EDK2 wait up to 10 ms for one transaction.
const MDIO_TIMEOUT_US: u64 = 10_000;
/// IEEE 802.3 22.2.4.1.1: a PHY reset completes within 0.5 s.
const RESET_TIMEOUT_US: u64 = 500_000;
/// How long a silent PHY gets to show its identifier.
const ID_TIMEOUT_US: u64 = 100_000;

const BMCR: u8 = 0;
const BMSR: u8 = 1;
const PHYSID1: u8 = 2;
const PHYSID2: u8 = 3;
const ADVERTISE: u8 = 4;
const LPA: u8 = 5;
const CTRL1000: u8 = 9;
const STAT1000: u8 = 10;
const MMD_CTRL: u8 = 13;
const MMD_DATA: u8 = 14;
const BCM_EXP_DATA: u8 = 0x15;
const BCM_EXP_SELECT: u8 = 0x17;
const BCM_AUXCTL: u8 = 0x18;
const BCM_AUXSTS: u8 = 0x19;
const BCM_SHADOW_1C: u8 = 0x1C;

const BMCR_RESET: u16 = 1 << 15;
const BMCR_ANENABLE: u16 = 1 << 12;
const BMCR_ANRESTART: u16 = 1 << 9;
const BMSR_LSTATUS: u16 = 1 << 2;
const BMSR_ANEGCOMPLETE: u16 = 1 << 5;

/// 10 and 100 Mbit/s, half and full duplex, selector 802.3, symmetric and asymmetric pause.
const ADVERTISE_VALUE: u16 = 0x0001 | 0x01E0 | ADV_PAUSE | ADV_PAUSE_ASYM;
const ADV_10_HALF: u16 = 1 << 5;
const ADV_10_FULL: u16 = 1 << 6;
const ADV_100_HALF: u16 = 1 << 7;
const ADV_100_FULL: u16 = 1 << 8;
const ADV_PAUSE: u16 = 1 << 10;
const ADV_PAUSE_ASYM: u16 = 1 << 11;
/// 1000BASE-T full (bit 9) and half (bit 8) duplex.
const CTRL1000_VALUE: u16 = 0x0300;
/// The partner's abilities sit two bits higher in the status register.
const STAT1000_FULL: u16 = 1 << 11;
const STAT1000_HALF: u16 = 1 << 10;

/// Broadcom BCM54213PE without the revision nibble (brgphy `MII_MODEL_BROADCOM4_BCM54213PE`).
const ID_BCM54213PE: u32 = 0x600D_84A0;

/// Auxiliary status summary: the mode the PHY really runs in, bits 8 to 10
/// (brgphy `BRGPHY_AUXSTS_AN_RES` and `BRGPHY_RES_*`).
const AUXSTS_MODE_SHIFT: u16 = 8;

/// Expansion register TOP_MISC 6, power control (Linux `brcmphy.h`
/// `BCM54XX_TOP_MISC_IDDQ_CTRL`, bits `IDDQ_LP` and `IDDQ_SR`).
const EXP_IDDQ_CTRL: u16 = 0x0D06;
const EXP_IDDQ_BITS: u16 = (1 << 0) | (1 << 3);
/// The PHY stays in an internal reset for 40 us after power down ends
/// (Linux `bcm54xx_resume`).
const WAKE_US: u64 = 100;

/// Auxiliary control shadow 7, miscellaneous control.
const AUX_SHADOW_MISC: u16 = 0x7;
const AUX_MISC_READ_SHIFT: u16 = 12;
const AUX_MISC_DATA: u16 = 0x7FF8;
const AUX_MISC_WRITE: u16 = 0x8000;
/// Delay of the receive clock against receive data. This is bit 8 in the Linux
/// header `include/linux/brcmphy.h` (`..._MISC_RGMII_SKEW_EN` 0x0100), which
/// is what runs on every Pi 4. The BSD headers say 0x0200, which Linux names
/// "force auto MDIX". Bit 8 is used here and bit 9 is left as it was.
const AUX_MISC_RGMII_RXC_SKEW: u16 = 0x0100;
/// Shadow register 3 behind register 0x1C, clock alignment control.
const SHADOW_CLK_CTRL: u16 = 0x03 << 10;
const SHADOW_WRITE: u16 = 0x8000;
const SHADOW_DATA: u16 = 0x03FF;
/// Delay of the transmit clock inside the PHY (brgphy `BRGPHY_SHADOW_1C_GTXCLK_EN`).
const SHADOW_GTXCLK_DELAY: u16 = 1 << 9;

/// MMD device 7 is auto-negotiation. Register 0x3C advertises energy efficient
/// Ethernet (IEEE 802.3 45.2.7.13).
const MMD_AN: u16 = 7;
const MMD_AN_EEE_ADV: u16 = 0x3C;
/// Broadcom's own EEE switch, Linux `BRCM_CL45VEN_EEE_CONTROL` with
/// `LPI_FEATURE_EN` and `LPI_FEATURE_EN_DIG1000X`.
const MMD_BRCM_EEE: u16 = 0x803D;
const MMD_BRCM_EEE_ENABLE: u16 = 0xC000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Negotiated {
    pub mbps: u32,
    pub full_duplex: bool,
    /// The MAC may send pause frames.
    pub tx_pause: bool,
    /// The MAC obeys pause frames.
    pub rx_pause: bool,
}

/// One PHY behind the MDIO interface of the MAC. The caller makes sure that
/// only one thread uses it at a time.
pub struct Mdio<'a, M: Mmio> {
    pub regs: &'a M,
    pub env: &'static dyn Env,
}

impl<M: Mmio> Mdio<'_, M> {
    fn wait_idle(&self) -> Result<u32, GenetError> {
        let mut last = 0;
        let done = wait_until(self.env, MDIO_TIMEOUT_US, || {
            last = self.regs.read32(MDIO_CMD);
            last & MDIO_START_BUSY == 0
        });
        if done {
            Ok(last)
        } else {
            Err(GenetError::Mdio)
        }
    }

    fn transact(&self, command: u32) -> Result<u32, GenetError> {
        self.wait_idle()?;
        // The command first, then the start bit, as FreeBSD does.
        self.regs.write32(MDIO_CMD, command);
        self.regs.write32(MDIO_CMD, command | MDIO_START_BUSY);
        self.wait_idle()
    }

    fn address(reg: u8) -> u32 {
        ((PHY_ADDRESS as u32) << MDIO_PHY_SHIFT) | (((reg & 0x1F) as u32) << MDIO_REG_SHIFT)
    }

    pub fn read(&self, reg: u8) -> Result<u16, GenetError> {
        let v = self.transact(MDIO_READ | Self::address(reg))?;
        if v & MDIO_READ_FAILED != 0 {
            return Err(GenetError::NoPhy);
        }
        Ok(v as u16)
    }

    pub fn write(&self, reg: u8, value: u16) -> Result<(), GenetError> {
        self.transact(MDIO_WRITE | Self::address(reg) | value as u32)?;
        Ok(())
    }

    fn mmd_select(&self, device: u16, reg: u16) -> Result<(), GenetError> {
        self.write(MMD_CTRL, device)?;
        self.write(MMD_DATA, reg)?;
        // Data, without address increment.
        self.write(MMD_CTRL, 0x4000 | device)
    }

    /// Waits for the PHY to answer with an identifier.
    fn identify(&self) -> Result<u32, GenetError> {
        let start = self.env.now_us();
        loop {
            let id = self
                .read(PHYSID1)
                .and_then(|high| Ok(((high as u32) << 16) | self.read(PHYSID2)? as u32));
            match id {
                Ok(id) if id != 0 && id != u32::MAX => return Ok(id),
                _ if self.env.now_us().saturating_sub(start) >= ID_TIMEOUT_US => {
                    return Err(match id {
                        Err(e) => e,
                        Ok(_) => GenetError::NoPhy,
                    });
                }
                _ => self.env.sleep_us(1000),
            }
        }
    }

    /// Ends the deep power down an earlier owner may have left. Linux puts
    /// the PHY of the Pi 4 into it when it shuts the interface down, and a
    /// reset through BMCR alone is not documented to end it.
    fn leave_iddq(&self) -> Result<(), GenetError> {
        self.write(BCM_EXP_SELECT, EXP_IDDQ_CTRL)?;
        let v = self.read(BCM_EXP_DATA)?;
        if v != u16::MAX && v & EXP_IDDQ_BITS != 0 {
            self.write(BCM_EXP_DATA, v & !EXP_IDDQ_BITS)?;
        }
        self.write(BCM_EXP_SELECT, 0)
    }

    fn reset(&self) -> Result<(), GenetError> {
        self.write(BMCR, BMCR_RESET)?;
        let cleared = wait_until(self.env, RESET_TIMEOUT_US, || {
            // Reads may fail while the PHY is busy with itself.
            matches!(self.read(BMCR), Ok(v) if v != u16::MAX && v & BMCR_RESET == 0)
        });
        if !cleared {
            // QEMU keeps the bit until the register is written again. On a
            // real board the link would stay down, which poll reports.
            self.env.log(
                Level::Warn,
                format_args!("genet: PHY reset bit did not clear"),
            );
        }
        Ok(())
    }

    /// RGMII delays for phy-mode "rgmii-rxid".
    ///
    /// RGMII needs the clock to arrive about 2 ns after the data changes, in
    /// both directions, and each direction needs that delay exactly once.
    /// "rxid" means the PHY adds the delay on receive and nothing is said
    /// about transmit, so the MAC adds that one:
    ///
    /// - receive (PHY drives RXC): the PHY's RXC skew is switched on here.
    ///   The GENET has no receive delay of its own.
    /// - transmit (MAC drives TXC): the MAC delays TXC because
    ///   `ID_MODE_DISABLE` is clear in `EXT_RGMII_OOB_CTRL`. So the PHY's
    ///   GTXCLK delay is switched off here. Both on would shift TXC by 4 ns,
    ///   which is as wrong as none.
    ///
    /// With a wrong setting the link still comes up, because negotiation does
    /// not use RGMII, but frames are corrupted and dropped.
    fn set_delays(&self) -> Result<(), GenetError> {
        self.write(
            BCM_AUXCTL,
            AUX_SHADOW_MISC | (AUX_SHADOW_MISC << AUX_MISC_READ_SHIFT),
        )?;
        let misc = self.read(BCM_AUXCTL)? & AUX_MISC_DATA;
        self.write(
            BCM_AUXCTL,
            AUX_MISC_WRITE | misc | AUX_MISC_RGMII_RXC_SKEW | AUX_SHADOW_MISC,
        )?;

        self.write(BCM_SHADOW_1C, SHADOW_CLK_CTRL)?;
        let clock = self.read(BCM_SHADOW_1C)? & SHADOW_DATA & !SHADOW_GTXCLK_DELAY;
        self.write(BCM_SHADOW_1C, SHADOW_WRITE | SHADOW_CLK_CTRL | clock)
    }

    /// Energy efficient Ethernet off: nothing advertised, so the partner
    /// never enters low power idle.
    fn disable_eee(&self, broadcom: bool) -> Result<(), GenetError> {
        self.mmd_select(MMD_AN, MMD_AN_EEE_ADV)?;
        self.write(MMD_DATA, 0)?;
        if broadcom {
            self.mmd_select(MMD_AN, MMD_BRCM_EEE)?;
            let v = self.read(MMD_DATA)?;
            self.write(MMD_DATA, v & !MMD_BRCM_EEE_ENABLE)?;
        }
        Ok(())
    }

    /// Reset, configure and start auto-negotiation. Returns the identifier.
    /// Does not wait for the link.
    pub fn init(&self) -> Result<u32, GenetError> {
        // Power down off first: a powered down PHY ignores other writes.
        self.write(BMCR, BMCR_ANENABLE)?;
        self.env.delay_us(WAKE_US);
        let id = self.identify()?;
        let known = is_bcm54213pe(id);
        if known {
            self.leave_iddq()?;
        }
        self.reset()?;
        if known {
            self.set_delays()?;
        } else {
            self.env.log(
                Level::Warn,
                format_args!("genet: unknown PHY {id:#010x}, its clock delays stay as they are"),
            );
        }
        self.disable_eee(known)?;
        self.write(ADVERTISE, ADVERTISE_VALUE)?;
        self.write(CTRL1000, CTRL1000_VALUE)?;
        self.write(BMCR, BMCR_ANENABLE | BMCR_ANRESTART)?;
        Ok(id)
    }

    /// `None` while there is no link. `id` is what [`Mdio::init`] returned.
    pub fn status(&self, id: u32) -> Result<Option<Negotiated>, GenetError> {
        // Link status is latched low: the first read reports a loss since the
        // last read, the second one the present state.
        self.read(BMSR)?;
        let bmsr = self.read(BMSR)?;
        let ready = BMSR_LSTATUS | BMSR_ANEGCOMPLETE;
        if bmsr == u16::MAX || bmsr & ready != ready {
            return Ok(None);
        }
        let partner = self.read(LPA)?;
        let partner_1000 = self.read(STAT1000)?;
        // The standard registers hold what was agreed on. A Broadcom PHY
        // that fell back to a slower speed because of the cable only shows it
        // here, and the MAC has to follow the real speed (FreeBSD reads the
        // same register). Zero (QEMU) leaves the standard result.
        let mode = if is_bcm54213pe(id) {
            (self.read(BCM_AUXSTS)? >> AUXSTS_MODE_SHIFT) & 7
        } else {
            0
        };
        let actual = match mode {
            7 => Some((1000, true)),
            6 => Some((1000, false)),
            5 => Some((100, true)),
            3 => Some((100, false)),
            2 => Some((10, true)),
            1 => Some((10, false)),
            _ => None,
        };
        Ok(resolve(partner, partner_1000, actual))
    }
}

fn is_bcm54213pe(id: u32) -> bool {
    id & 0xFFFF_FFF0 == ID_BCM54213PE
}

/// Best common mode (IEEE 802.3 annex 28B.3) and pause (table 28B-3).
pub fn resolve(partner: u16, partner_1000: u16, actual: Option<(u32, bool)>) -> Option<Negotiated> {
    let common = ADVERTISE_VALUE & partner;
    let (mbps, full_duplex) = if let Some(mode) = actual {
        mode
    } else if partner_1000 & STAT1000_FULL != 0 {
        (1000, true)
    } else if partner_1000 & STAT1000_HALF != 0 {
        (1000, false)
    } else if common & ADV_100_FULL != 0 {
        (100, true)
    } else if common & ADV_100_HALF != 0 {
        (100, false)
    } else if common & ADV_10_FULL != 0 {
        (10, true)
    } else if common & ADV_10_HALF != 0 {
        (10, false)
    } else {
        return None;
    };
    // We advertise both pause bits.
    let symmetric = full_duplex && partner & ADV_PAUSE != 0;
    let receive_only = full_duplex && !symmetric && partner & ADV_PAUSE_ASYM != 0;
    Some(Negotiated {
        mbps,
        full_duplex,
        tx_pause: symmetric,
        rx_pause: symmetric || receive_only,
    })
}
