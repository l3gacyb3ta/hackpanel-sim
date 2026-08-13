//! The HackPanel itself: display state, command execution, touch reporting.
//!
//! This type knows nothing about USB. It takes decoded control requests and
//! produces status codes and payloads, which lets the same logic drive the
//! USB/IP endpoint, the direct TCP bridge and the debug UI's command sender.

use std::collections::VecDeque;

use crate::framebuffer::Framebuffer;
use crate::protocol::{
    Bitboard, InputKind, InputPacket, Instruction, Status, BITBOARD_LEN, REGION_SIZE,
};
use crate::spritesheet;

/// How many INPUT packets the device will hold before dropping the oldest.
/// A real panel has a small ring buffer; so does this one, so that drivers
/// which stop polling see the same behaviour.
pub const INPUT_QUEUE_CAPACITY: usize = 64;

/// A decoded control request destined for the panel.
#[derive(Debug, Clone)]
pub struct Command {
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    /// Payload of a host -> device data stage (only `SET_REGION_BITBOARD` uses one).
    pub data: Vec<u8>,
    /// `wLength` from the setup packet: how many bytes the host will accept back.
    pub w_length: u16,
}

impl Command {
    /// Build a command with the data byte the spec calls `D7:D0`.
    pub fn new(inst: Instruction, data_byte: u8) -> Self {
        Command {
            b_request: inst.request(),
            w_value: data_byte as u16,
            w_index: 0,
            data: Vec::new(),
            w_length: 1,
        }
    }

    pub fn with_payload(inst: Instruction, payload: Vec<u8>) -> Self {
        Command {
            b_request: inst.request(),
            w_value: 0,
            w_index: 0,
            data: payload,
            w_length: 0,
        }
    }

    /// `D7:D0` — the low byte of `wValue`.
    pub fn data_byte(&self) -> u8 {
        (self.w_value & 0xFF) as u8
    }

    /// The `S` bit (D7) used by `CLEAR` and `CLEAR_REGION`.
    pub fn s_bit(&self) -> bool {
        self.data_byte() & 0x80 != 0
    }
}

/// What executing a command produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: Status,
    /// Device -> host payload, currently only ever a `QUERY_REGION` bitboard.
    pub payload: Vec<u8>,
}

impl Response {
    fn ok() -> Self {
        Response { status: Status::Ok, payload: Vec::new() }
    }

    fn err(status: Status) -> Self {
        Response { status, payload: Vec::new() }
    }

    pub fn is_ok(&self) -> bool {
        self.status.is_ok()
    }
}

/// Rolling counters shown in the debug UI.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub commands: u64,
    pub errors: u64,
    pub input_events: u64,
    pub input_dropped: u64,
}

pub struct HackPanel {
    fb: Framebuffer,
    region_x: Option<u8>,
    region_y: Option<u8>,
    last_status: Status,
    inputs: VecDeque<InputPacket>,
    /// Last reported pixel while a finger is down, if any.
    pointer: Option<(u32, u32)>,
    stats: Stats,
}

impl HackPanel {
    pub fn new(width: u32, height: u32) -> Self {
        HackPanel {
            fb: Framebuffer::new(width, height),
            region_x: None,
            region_y: None,
            last_status: Status::Ok,
            inputs: VecDeque::new(),
            pointer: None,
            stats: Stats::default(),
        }
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        &self.fb
    }

    pub fn framebuffer_mut(&mut self) -> &mut Framebuffer {
        &mut self.fb
    }

    pub fn target(&self) -> (Option<u8>, Option<u8>) {
        (self.region_x, self.region_y)
    }

    pub fn last_status(&self) -> Status {
        self.last_status
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Bus reset: forget everything the host set up, but keep showing what is
    /// on screen.
    ///
    /// A USB reset is not a power cycle. The panel's own controller keeps
    /// driving the display, so unplugging the host — or attaching a second
    /// driver — leaves the picture alone. That also makes the command line
    /// usable: `hpctl text ...` draws something that is still there afterwards.
    pub fn reset(&mut self) {
        self.region_x = None;
        self.region_y = None;
        self.last_status = Status::Ok;
        self.inputs.clear();
        self.pointer = None;
    }

    /// Execute one control command.
    pub fn execute(&mut self, cmd: &Command) -> Response {
        let response = self.dispatch(cmd);
        self.stats.commands += 1;
        if !response.is_ok() {
            self.stats.errors += 1;
        }
        // GET_STATUS reports the previous command's result, so it must not
        // overwrite what it just reported.
        if Instruction::from_request(cmd.b_request) != Some(Instruction::GetStatus) {
            self.last_status = response.status;
        }
        response
    }

    fn dispatch(&mut self, cmd: &Command) -> Response {
        let Some(inst) = Instruction::from_request(cmd.b_request) else {
            return Response::err(Status::Undefined);
        };

        match inst {
            Instruction::Clear => {
                self.fb.fill(cmd.s_bit());
                Response::ok()
            }
            Instruction::SetRegionX => {
                let x = cmd.data_byte();
                if (x as usize) >= self.fb.regions_x() {
                    return Response::err(Status::OutOfBounds);
                }
                self.region_x = Some(x);
                Response::ok()
            }
            Instruction::SetRegionY => {
                let y = cmd.data_byte();
                if (y as usize) >= self.fb.regions_y() {
                    return Response::err(Status::OutOfBounds);
                }
                self.region_y = Some(y);
                Response::ok()
            }
            Instruction::SetRegionBitboard => {
                let (x, y) = match self.targeted_region() {
                    Ok(r) => r,
                    Err(s) => return Response::err(s),
                };
                if cmd.data.len() != BITBOARD_LEN {
                    // The 8 bytes of bitboard are the required field here.
                    return Response::err(Status::MissingField);
                }
                let mut board: Bitboard = [0; BITBOARD_LEN];
                board.copy_from_slice(&cmd.data);
                self.fb.set_region(x, y, &board);
                Response::ok()
            }
            Instruction::SetRegionSpritesheet => {
                let (x, y) = match self.targeted_region() {
                    Ok(r) => r,
                    Err(s) => return Response::err(s),
                };
                self.fb.set_region(x, y, &spritesheet::sprite(cmd.data_byte()));
                Response::ok()
            }
            Instruction::QueryRegion => {
                let (x, y) = match self.targeted_region() {
                    Ok(r) => r,
                    Err(s) => return Response::err(s),
                };
                Response { status: Status::Ok, payload: self.fb.region(x, y).to_vec() }
            }
            Instruction::ClearRegion => {
                let (x, y) = match self.targeted_region() {
                    Ok(r) => r,
                    Err(s) => return Response::err(s),
                };
                self.fb.clear_region(x, y, cmd.s_bit());
                Response::ok()
            }
            Instruction::GetStatus => {
                Response { status: self.last_status, payload: Vec::new() }
            }
        }
    }

    /// The region that region-scoped instructions act on.
    ///
    /// Both coordinates must have been set since reset — that is the "required
    /// field" behind status `0x81`.
    fn targeted_region(&self) -> Result<(u8, u8), Status> {
        match (self.region_x, self.region_y) {
            (Some(x), Some(y)) => {
                if self.fb.in_bounds(x, y) {
                    Ok((x, y))
                } else {
                    Err(Status::OutOfBounds)
                }
            }
            _ => Err(Status::MissingField),
        }
    }

    // ---- touch input -----------------------------------------------------

    /// Finger down at a pixel. Coordinates outside the panel are ignored.
    pub fn pointer_down(&mut self, x: u32, y: u32) {
        if !self.pixel_in_bounds(x, y) {
            return;
        }
        self.pointer = Some((x, y));
        self.push_input(InputPacket::from_pixel(InputKind::Touch, x, y));
    }

    /// Finger moved. Only reported while a finger is down, and only when it
    /// actually lands on a different pixel.
    pub fn pointer_move(&mut self, x: u32, y: u32) {
        if self.pointer.is_none() || !self.pixel_in_bounds(x, y) {
            return;
        }
        if self.pointer == Some((x, y)) {
            return;
        }
        self.pointer = Some((x, y));
        self.push_input(InputPacket::from_pixel(InputKind::Drag, x, y));
    }

    /// Finger up. Reports at the last known position if the pointer left the panel.
    pub fn pointer_up(&mut self, x: u32, y: u32) {
        let Some(last) = self.pointer.take() else { return };
        let (x, y) = if self.pixel_in_bounds(x, y) { (x, y) } else { last };
        self.push_input(InputPacket::from_pixel(InputKind::Release, x, y));
    }

    pub fn pointer(&self) -> Option<(u32, u32)> {
        self.pointer
    }

    /// Queue an event directly. Used by the UI's manual event injector.
    pub fn push_input(&mut self, packet: InputPacket) {
        if self.inputs.len() >= INPUT_QUEUE_CAPACITY {
            self.inputs.pop_front();
            self.stats.input_dropped += 1;
        }
        self.inputs.push_back(packet);
        self.stats.input_events += 1;
    }

    /// Take the next INPUT packet, if the device has one to report.
    pub fn poll_input(&mut self) -> Option<InputPacket> {
        self.inputs.pop_front()
    }

    pub fn pending_inputs(&self) -> usize {
        self.inputs.len()
    }

    fn pixel_in_bounds(&self, x: u32, y: u32) -> bool {
        (x as usize) < self.fb.width() && (y as usize) < self.fb.height()
    }

    /// Draw the power-on splash: a frame around the edge and "HACKPANEL"
    /// centred, so an unconfigured simulator does not just show a black slab.
    pub fn draw_splash(&mut self) {
        self.fb.fill(false);
        let (rx, ry) = (self.fb.regions_x(), self.fb.regions_y());
        for x in 0..rx {
            self.fb.set_region(x as u8, 0, &spritesheet::sprite(0x94));
            self.fb.set_region(x as u8, (ry - 1) as u8, &spritesheet::sprite(0x94));
        }
        let text = b"HACKPANEL";
        if rx >= text.len() && ry >= 3 {
            let start = (rx - text.len()) / 2;
            let row = (ry / 2) as u8;
            for (i, ch) in text.iter().enumerate() {
                self.fb.set_region((start + i) as u8, row, &spritesheet::sprite(*ch));
            }
        }
        // Leave the target registers unset: the splash is drawn behind the
        // host's back and must not look like a command it issued.
        let _ = REGION_SIZE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> HackPanel {
        HackPanel::new(320, 480)
    }

    #[test]
    fn region_ops_need_both_coordinates() {
        let mut p = panel();
        let r = p.execute(&Command::new(Instruction::QueryRegion, 0));
        assert_eq!(r.status, Status::MissingField);

        assert!(p.execute(&Command::new(Instruction::SetRegionX, 3)).is_ok());
        let r = p.execute(&Command::new(Instruction::QueryRegion, 0));
        assert_eq!(r.status, Status::MissingField, "Y is still unset");

        assert!(p.execute(&Command::new(Instruction::SetRegionY, 4)).is_ok());
        let r = p.execute(&Command::new(Instruction::QueryRegion, 0));
        assert_eq!(r.status, Status::Ok);
        assert_eq!(r.payload, vec![0; 8]);
    }

    #[test]
    fn out_of_range_coordinates_are_rejected_and_not_latched() {
        let mut p = panel(); // 40 x 60 regions
        assert_eq!(
            p.execute(&Command::new(Instruction::SetRegionX, 40)).status,
            Status::OutOfBounds
        );
        assert_eq!(p.target().0, None);
        assert_eq!(
            p.execute(&Command::new(Instruction::SetRegionY, 60)).status,
            Status::OutOfBounds
        );
        assert!(p.execute(&Command::new(Instruction::SetRegionX, 39)).is_ok());
        assert!(p.execute(&Command::new(Instruction::SetRegionY, 59)).is_ok());
    }

    #[test]
    fn bitboard_write_then_read_back() {
        let mut p = panel();
        p.execute(&Command::new(Instruction::SetRegionX, 1));
        p.execute(&Command::new(Instruction::SetRegionY, 2));
        let board = vec![0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81];
        let r = p.execute(&Command::with_payload(
            Instruction::SetRegionBitboard,
            board.clone(),
        ));
        assert!(r.is_ok());
        let r = p.execute(&Command::new(Instruction::QueryRegion, 0));
        assert_eq!(r.payload, board);
    }

    #[test]
    fn short_bitboard_is_a_missing_field() {
        let mut p = panel();
        p.execute(&Command::new(Instruction::SetRegionX, 0));
        p.execute(&Command::new(Instruction::SetRegionY, 0));
        let r = p.execute(&Command::with_payload(
            Instruction::SetRegionBitboard,
            vec![0xFF; 4],
        ));
        assert_eq!(r.status, Status::MissingField);
    }

    #[test]
    fn clear_uses_the_s_bit() {
        let mut p = panel();
        assert!(p.execute(&Command::new(Instruction::Clear, 0x80)).is_ok());
        assert_eq!(p.framebuffer().lit_count(), 320 * 480);
        assert!(p.execute(&Command::new(Instruction::Clear, 0x00)).is_ok());
        assert_eq!(p.framebuffer().lit_count(), 0);
    }

    #[test]
    fn unknown_instruction_is_undefined() {
        let mut p = panel();
        let r = p.execute(&Command {
            b_request: 0x8A,
            w_value: 0,
            w_index: 0,
            data: vec![],
            w_length: 1,
        });
        assert_eq!(r.status, Status::Undefined);
    }

    #[test]
    fn reset_clears_protocol_state_but_not_the_display() {
        let mut p = panel();
        p.execute(&Command::new(Instruction::Clear, 0x80));
        p.execute(&Command::new(Instruction::SetRegionX, 3));
        p.execute(&Command::new(Instruction::SetRegionY, 4));
        p.pointer_down(1, 1);

        p.reset();

        assert_eq!(p.framebuffer().lit_count(), 320 * 480, "the picture survives");
        assert_eq!(p.target(), (None, None));
        assert_eq!(p.pending_inputs(), 0);
        assert_eq!(
            p.execute(&Command::new(Instruction::QueryRegion, 0)).status,
            Status::MissingField
        );
    }

    #[test]
    fn get_status_reports_the_previous_command() {
        let mut p = panel();
        p.execute(&Command::new(Instruction::SetRegionX, 200));
        let r = p.execute(&Command::new(Instruction::GetStatus, 0));
        assert_eq!(r.status, Status::OutOfBounds);
        // ...and reading it twice still reports the same thing.
        let r = p.execute(&Command::new(Instruction::GetStatus, 0));
        assert_eq!(r.status, Status::OutOfBounds);
    }

    #[test]
    fn touch_drag_release_sequence() {
        let mut p = panel();
        p.pointer_move(10, 10); // no finger down yet: ignored
        assert_eq!(p.pending_inputs(), 0);

        p.pointer_down(10, 10);
        p.pointer_move(10, 10); // same pixel: not a new drag
        p.pointer_move(11, 12);
        p.pointer_up(11, 12);

        let kinds: Vec<_> = std::iter::from_fn(|| p.poll_input()).map(|e| e.kind).collect();
        assert_eq!(kinds, vec![InputKind::Touch, InputKind::Drag, InputKind::Release]);
    }

    #[test]
    fn input_queue_drops_oldest_when_full() {
        let mut p = panel();
        for i in 0..(INPUT_QUEUE_CAPACITY + 5) {
            p.push_input(InputPacket::from_pixel(InputKind::Touch, i as u32, 0));
        }
        assert_eq!(p.pending_inputs(), INPUT_QUEUE_CAPACITY);
        assert_eq!(p.stats().input_dropped, 5);
        assert_eq!(p.poll_input().unwrap().pixel().0, 5);
    }
}
