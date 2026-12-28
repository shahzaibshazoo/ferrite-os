//! Board revision codes.
//!
//! Source: Raspberry Pi documentation, "Raspberry Pi revision codes".

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// The revision code of the board, as the firmware reports it.
pub struct BoardRevision(pub u32);

impl BoardRevision {
    /// Bit 23 marks the codes that describe themselves. All Pi 4 codes do.
    pub fn is_new_style(self) -> bool {
        self.0 & (1 << 23) != 0
    }

    /// Revision of the circuit board.
    pub fn revision(self) -> u32 {
        self.0 & 0xF
    }

    /// Number of the model.
    pub fn board_type(self) -> u32 {
        (self.0 >> 4) & 0xFF
    }

    /// 3 is the BCM2711.
    pub fn processor(self) -> u32 {
        (self.0 >> 12) & 0xF
    }

    /// Who built the board.
    pub fn manufacturer(self) -> &'static str {
        match ((self.0 >> 16) & 0xF, self.is_new_style()) {
            (0, true) => "Sony UK",
            (1, true) => "Egoman",
            (2 | 4, true) => "Embest",
            (3, true) => "Sony Japan",
            (5, true) => "Stadium",
            _ => "unknown",
        }
    }

    /// Installed memory in MiB, `None` when the code does not say.
    pub fn memory_mib(self) -> Option<u32> {
        let code = (self.0 >> 20) & 7;
        (self.is_new_style() && code <= 6).then(|| 256 << code)
    }

    /// Name of the model for people to read.
    pub fn model_name(self) -> &'static str {
        if !self.is_new_style() {
            return "Raspberry Pi (first generation)";
        }
        match self.board_type() {
            0x00 => "Raspberry Pi Model A",
            0x01 => "Raspberry Pi Model B",
            0x02 => "Raspberry Pi Model A+",
            0x03 => "Raspberry Pi Model B+",
            0x04 => "Raspberry Pi 2 Model B",
            0x06 => "Raspberry Pi Compute Module 1",
            0x08 => "Raspberry Pi 3 Model B",
            0x09 => "Raspberry Pi Zero",
            0x0A => "Raspberry Pi Compute Module 3",
            0x0C => "Raspberry Pi Zero W",
            0x0D => "Raspberry Pi 3 Model B+",
            0x0E => "Raspberry Pi 3 Model A+",
            0x10 => "Raspberry Pi Compute Module 3+",
            0x11 => "Raspberry Pi 4 Model B",
            0x12 => "Raspberry Pi Zero 2 W",
            0x13 => "Raspberry Pi 400",
            0x14 => "Raspberry Pi Compute Module 4",
            0x15 => "Raspberry Pi Compute Module 4S",
            0x17 => "Raspberry Pi 5",
            0x18 => "Raspberry Pi Compute Module 5",
            0x19 => "Raspberry Pi 500",
            _ => "Raspberry Pi (unknown model)",
        }
    }
}
