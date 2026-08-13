//! Wire-level definitions for the HackPanel protocol.
//!
//! Host -> device commands ride on vendor control transfers. The instruction
//! number lives in the low nibble of `bRequest` and bit 7 is always set so that
//! a HackPanel command can never be mistaken for a Standard Device Request.
//!
//! ```text
//!   bRequest:  1 0 0 0 | INST3 INST2 INST1 INST0
//!   data byte: wValue & 0x00FF        (named D7:D0 in the spec)
//! ```

/// Every HackPanel `bRequest` has bit 7 set.
pub const REQUEST_FLAG: u8 = 0x80;

/// Length of a region bitboard, in bytes. One byte per row of an 8x8 region.
pub const BITBOARD_LEN: usize = 8;

/// Pixels along each axis of a region.
pub const REGION_SIZE: usize = 8;

/// A bitboard describing one 8x8 region.
///
/// `board[row]` is the top-to-bottom row index; bit 7 of a row is the *leftmost*
/// pixel, bit 0 the rightmost. A set bit is a lit pixel.
pub type Bitboard = [u8; BITBOARD_LEN];

/// Host -> device instructions (control transfers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Instruction {
    /// Fill the whole display with dark (S=0) or light (S=1).
    Clear = 0x1,
    /// Set the X coordinate of the targeted region.
    SetRegionX = 0x2,
    /// Set the Y coordinate of the targeted region.
    SetRegionY = 0x3,
    /// Write the 8 bytes of the data stage into the targeted region.
    SetRegionBitboard = 0x4,
    /// Fill the targeted region with a glyph from the spritesheet.
    SetRegionSpritesheet = 0x5,
    /// Read the targeted region back as a bitboard.
    QueryRegion = 0x6,
    /// Fill the targeted region with dark (S=0) or light (S=1).
    ClearRegion = 0x7,
    /// Simulator extension: read the status code left by the previous command.
    ///
    /// Not part of the hardware spec. It exists because a control transfer that
    /// carries no IN data can only report failure as a STALL, and some host
    /// stacks flatten every STALL into one generic error. Drivers that want the
    /// exact status code can ask for it here.
    GetStatus = 0xF,
}

impl Instruction {
    /// Decode a `bRequest` byte. Returns `None` if bit 7 is clear (i.e. it is a
    /// standard request, not ours) or the instruction number is unassigned.
    pub fn from_request(b_request: u8) -> Option<Self> {
        if b_request & REQUEST_FLAG == 0 {
            return None;
        }
        Some(match b_request & 0x0F {
            0x1 => Instruction::Clear,
            0x2 => Instruction::SetRegionX,
            0x3 => Instruction::SetRegionY,
            0x4 => Instruction::SetRegionBitboard,
            0x5 => Instruction::SetRegionSpritesheet,
            0x6 => Instruction::QueryRegion,
            0x7 => Instruction::ClearRegion,
            0xF => Instruction::GetStatus,
            _ => return None,
        })
    }

    /// The `bRequest` byte that selects this instruction.
    pub fn request(self) -> u8 {
        REQUEST_FLAG | self as u8
    }

    /// Short mnemonic, as written in the protocol table.
    pub fn name(self) -> &'static str {
        match self {
            Instruction::Clear => "CLEAR",
            Instruction::SetRegionX => "SET_REGION_X",
            Instruction::SetRegionY => "SET_REGION_Y",
            Instruction::SetRegionBitboard => "SET_REGION_BITBOARD",
            Instruction::SetRegionSpritesheet => "SET_REGION_SPRITESHEET",
            Instruction::QueryRegion => "QUERY_REGION",
            Instruction::ClearRegion => "CLEAR_REGION",
            Instruction::GetStatus => "GET_STATUS",
        }
    }

    /// Every instruction, in numeric order. Handy for building UI menus.
    pub const ALL: [Instruction; 8] = [
        Instruction::Clear,
        Instruction::SetRegionX,
        Instruction::SetRegionY,
        Instruction::SetRegionBitboard,
        Instruction::SetRegionSpritesheet,
        Instruction::QueryRegion,
        Instruction::ClearRegion,
        Instruction::GetStatus,
    ];
}

/// Status code returned by every command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Status {
    Ok = 0x00,
    Undefined = 0x80,
    MissingField = 0x81,
    OutOfBounds = 0x82,
}

impl Status {
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn is_ok(self) -> bool {
        matches!(self, Status::Ok)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Undefined => "undefined error",
            Status::MissingField => "missing required field",
            Status::OutOfBounds => "out of bounds",
        }
    }
}

/// Device -> host INPUT packet (interrupt IN endpoint).
///
/// The spec defines the flag bits of the first byte:
///
/// ```text
///   byte 0:  0  D/C  T/R  -  -  -  -  -
/// ```
///
/// `D/C` low means the event is a drag; when it is high, `T/R` distinguishes a
/// touch (0) from a release (1). The three bytes that follow carry the location,
/// which the flag byte has no room for: the region the user hit, then the pixel
/// offset inside that region packed as `xxxx_yyyy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputPacket {
    pub kind: InputKind,
    /// Region coordinate, i.e. pixel x / 8.
    pub region_x: u8,
    /// Region coordinate, i.e. pixel y / 8.
    pub region_y: u8,
    /// Pixel offset within the region, 0..8.
    pub sub_x: u8,
    /// Pixel offset within the region, 0..8.
    pub sub_y: u8,
}

/// Length of an INPUT packet on the wire.
pub const INPUT_PACKET_LEN: usize = 4;

/// D/C bit: high for touch/release, low for drag.
pub const INPUT_FLAG_DC: u8 = 0x40;
/// T/R bit: 0 = touch, 1 = release. Only meaningful when D/C is high.
pub const INPUT_FLAG_TR: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Touch,
    Drag,
    Release,
}

impl InputKind {
    pub fn name(self) -> &'static str {
        match self {
            InputKind::Touch => "TOUCH",
            InputKind::Drag => "DRAG",
            InputKind::Release => "RELEASE",
        }
    }

    fn flags(self) -> u8 {
        match self {
            InputKind::Touch => INPUT_FLAG_DC,
            InputKind::Drag => 0,
            InputKind::Release => INPUT_FLAG_DC | INPUT_FLAG_TR,
        }
    }
}

impl InputPacket {
    /// Build a packet from absolute pixel coordinates.
    pub fn from_pixel(kind: InputKind, x: u32, y: u32) -> Self {
        InputPacket {
            kind,
            region_x: (x / REGION_SIZE as u32) as u8,
            region_y: (y / REGION_SIZE as u32) as u8,
            sub_x: (x % REGION_SIZE as u32) as u8,
            sub_y: (y % REGION_SIZE as u32) as u8,
        }
    }

    /// Absolute pixel coordinates this packet points at.
    pub fn pixel(&self) -> (u32, u32) {
        (
            self.region_x as u32 * REGION_SIZE as u32 + self.sub_x as u32,
            self.region_y as u32 * REGION_SIZE as u32 + self.sub_y as u32,
        )
    }

    pub fn encode(&self) -> [u8; INPUT_PACKET_LEN] {
        [
            self.kind.flags(),
            self.region_x,
            self.region_y,
            (self.sub_x << 4) | (self.sub_y & 0x0F),
        ]
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let b = bytes.get(..INPUT_PACKET_LEN)?;
        let kind = if b[0] & INPUT_FLAG_DC == 0 {
            InputKind::Drag
        } else if b[0] & INPUT_FLAG_TR == 0 {
            InputKind::Touch
        } else {
            InputKind::Release
        };
        Some(InputPacket {
            kind,
            region_x: b[1],
            region_y: b[2],
            sub_x: b[3] >> 4,
            sub_y: b[3] & 0x0F,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_have_bit7_set_and_round_trip() {
        for inst in Instruction::ALL {
            let req = inst.request();
            assert_eq!(req & REQUEST_FLAG, REQUEST_FLAG);
            assert_eq!(Instruction::from_request(req), Some(inst));
        }
        // A standard request (e.g. GET_DESCRIPTOR = 0x06) must not decode.
        assert_eq!(Instruction::from_request(0x06), None);
    }

    #[test]
    fn input_packets_round_trip() {
        for kind in [InputKind::Touch, InputKind::Drag, InputKind::Release] {
            let p = InputPacket::from_pixel(kind, 123, 457);
            assert_eq!(p.pixel(), (123, 457));
            assert_eq!(InputPacket::decode(&p.encode()), Some(p));
        }
    }
}
