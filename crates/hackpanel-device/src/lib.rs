//! The HackPanel device model: protocol decoding, display state and touch
//! reporting, with no transport attached.
//!
//! The simulator binary wires this to a USB/IP endpoint; the same model backs
//! the direct TCP bridge and the debug UI's manual command sender, so all three
//! see identical behaviour.

pub mod device;
pub mod framebuffer;
pub mod protocol;
pub mod spritesheet;

pub use device::{Command, HackPanel, Response, Stats};
pub use framebuffer::Framebuffer;
pub use protocol::{
    Bitboard, InputKind, InputPacket, Instruction, Status, BITBOARD_LEN, INPUT_PACKET_LEN,
    REGION_SIZE,
};
