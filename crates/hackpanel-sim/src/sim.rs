//! Glue: the panel behind a USB endpoint, plus the server lifecycle the UI drives.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use hackpanel_device::protocol::INPUT_PACKET_LEN;
use hackpanel_device::{Command, HackPanel, InputPacket, Instruction, Status};
use usbip::server::{self, ServerEvent, ServerHandle, ServerStats};
use usbip::usb::{ControlResult, DeviceHandler, SetupPacket};
use usbip::{DeviceSpec, ServerConfig, UsbDevice};

use crate::config::Config;
use crate::logbuf::{hex, Category, LogBuffer};

/// Presents a [`HackPanel`] as a USB device.
///
/// Transport conventions, which the protocol doc spells out in full:
///
/// * device -> host transfers answer with the status byte first, then any
///   payload (`QUERY_REGION` returns 9 bytes: status + bitboard);
/// * host -> device transfers ACK on success and STALL on failure, and the
///   exact status code stays readable via `GET_STATUS`.
pub struct PanelHandler {
    panel: Arc<Mutex<HackPanel>>,
    logs: Arc<LogBuffer>,
    interrupt_endpoint: u8,
}

impl PanelHandler {
    pub fn new(panel: Arc<Mutex<HackPanel>>, logs: Arc<LogBuffer>, interrupt_endpoint: u8) -> Self {
        PanelHandler { panel, logs, interrupt_endpoint }
    }
}

impl DeviceHandler for PanelHandler {
    fn control(&mut self, setup: &SetupPacket, out_data: &[u8]) -> ControlResult {
        if !setup.is_vendor() {
            return ControlResult::Stall;
        }
        let command = Command {
            b_request: setup.b_request,
            w_value: setup.w_value,
            w_index: setup.w_index,
            data: out_data.to_vec(),
            w_length: setup.w_length,
        };
        let response = {
            let mut panel = self.panel.lock().expect("panel mutex poisoned");
            panel.execute(&command)
        };
        self.logs.push(
            if response.is_ok() { Category::Control } else { Category::Error },
            describe(&command, response.status, &response.payload),
        );

        if setup.is_in() {
            let mut bytes = Vec::with_capacity(1 + response.payload.len());
            bytes.push(response.status.code());
            bytes.extend_from_slice(&response.payload);
            bytes.truncate(setup.w_length as usize);
            ControlResult::Data(bytes)
        } else if response.is_ok() {
            ControlResult::ack()
        } else {
            ControlResult::Stall
        }
    }

    fn interrupt_in(&mut self, endpoint: u8, max_len: usize) -> Option<Vec<u8>> {
        if endpoint != self.interrupt_endpoint || max_len == 0 {
            return None;
        }
        let packet = {
            let mut panel = self.panel.lock().expect("panel mutex poisoned");
            panel.poll_input()?
        };
        let mut bytes = packet.encode().to_vec();
        bytes.truncate(max_len.min(INPUT_PACKET_LEN));
        let (x, y) = packet.pixel();
        self.logs.push(
            Category::Input,
            format!(
                "INPUT {} at ({x},{y}) region ({},{}) [{}]",
                packet.kind.name(),
                packet.region_x,
                packet.region_y,
                hex(&bytes)
            ),
        );
        Some(bytes)
    }

    fn reset(&mut self) {
        self.panel.lock().expect("panel mutex poisoned").reset();
        self.logs.push(Category::Sim, "bus reset: target region unset, input queue dropped");
    }
}

/// One line describing a command and how it went, for the transfer log.
pub fn describe(command: &Command, status: Status, payload: &[u8]) -> String {
    let name = match Instruction::from_request(command.b_request) {
        Some(inst) => inst.name().to_string(),
        None => format!("UNKNOWN(0x{:02X})", command.b_request),
    };
    let args = match Instruction::from_request(command.b_request) {
        Some(Instruction::Clear) | Some(Instruction::ClearRegion) => {
            format!(" S={}", command.s_bit() as u8)
        }
        Some(Instruction::SetRegionX) | Some(Instruction::SetRegionY) => {
            format!(" {}", command.data_byte())
        }
        Some(Instruction::SetRegionSpritesheet) => {
            let index = command.data_byte();
            format!(
                " 0x{index:02X} ({})",
                hackpanel_device::spritesheet::sprite_name(index)
            )
        }
        Some(Instruction::SetRegionBitboard) => format!(" [{}]", hex(&command.data)),
        _ => String::new(),
    };
    let result = if payload.is_empty() {
        format!("-> {} (0x{:02X})", status.describe(), status.code())
    } else {
        format!("-> {} [{}]", status.describe(), hex(payload))
    };
    format!("{name}{args} {result}")
}

/// Everything the UI and the server threads share.
pub struct Sim {
    pub panel: Arc<Mutex<HackPanel>>,
    pub device: Arc<Mutex<UsbDevice>>,
    pub logs: Arc<LogBuffer>,
    pub config: Config,
    server: Option<ServerHandle>,
}

impl Sim {
    pub fn new(config: Config) -> Self {
        let logs = Arc::new(LogBuffer::default());
        let panel = Arc::new(Mutex::new(HackPanel::new(config.width, config.height)));
        panel.lock().expect("panel mutex poisoned").draw_splash();

        let spec = DeviceSpec {
            vendor_id: config.vid,
            product_id: config.pid,
            serial: config.serial.clone(),
            ..DeviceSpec::default()
        };
        let handler = PanelHandler::new(panel.clone(), logs.clone(), spec.interrupt_endpoint);
        let device = Arc::new(Mutex::new(UsbDevice::new(spec, Box::new(handler))));

        Sim { panel, device, logs, config, server: None }
    }

    pub fn server(&self) -> Option<&ServerHandle> {
        self.server.as_ref()
    }

    pub fn is_serving(&self) -> bool {
        self.server.is_some()
    }

    pub fn is_attached(&self) -> bool {
        self.server.as_ref().is_some_and(|s| s.is_attached())
    }

    pub fn stats(&self) -> Option<&Arc<ServerStats>> {
        self.server.as_ref().map(|s| s.stats())
    }

    /// Bind the USB/IP port. Errors are logged and returned.
    pub fn start_server(&mut self) -> Result<(), String> {
        if self.server.is_some() {
            return Ok(());
        }
        let logs = self.logs.clone();
        let sink = Arc::new(move |event: ServerEvent| log_server_event(&logs, event));
        let server_config = ServerConfig {
            bind: self.config.listen,
            busid: self.config.busid.clone(),
            poll_ms: self.config.poll_ms,
            ..ServerConfig::default()
        };
        match server::start(server_config, self.device.clone(), sink) {
            Ok(handle) => {
                self.server = Some(handle);
                Ok(())
            }
            Err(e) => {
                let message = format!("could not listen on {}: {e}", self.config.listen);
                self.logs.push(Category::Error, message.clone());
                Err(message)
            }
        }
    }

    pub fn stop_server(&mut self) {
        if let Some(handle) = self.server.take() {
            handle.stop();
            self.logs.push(Category::Sim, "USB/IP server stopped");
        }
    }

    /// Run a command against the panel directly, as the UI's command sender does.
    pub fn execute_local(&self, command: &Command) -> hackpanel_device::Response {
        let response = {
            let mut panel = self.panel.lock().expect("panel mutex poisoned");
            panel.execute(command)
        };
        self.logs.push(
            if response.is_ok() { Category::Sim } else { Category::Error },
            format!("[ui] {}", describe(command, response.status, &response.payload)),
        );
        response
    }

    /// Queue an INPUT event as if someone had touched the panel.
    pub fn inject_input(&self, packet: InputPacket) {
        self.panel.lock().expect("panel mutex poisoned").push_input(packet);
    }

    pub fn pending_urbs(&self) -> u64 {
        self.stats().map_or(0, |s| s.urbs_pending.load(Ordering::Relaxed))
    }
}

fn log_server_event(logs: &LogBuffer, event: ServerEvent) {
    match event {
        ServerEvent::Listening(addr) => {
            logs.push(Category::Usbip, format!("listening on {addr}"))
        }
        ServerEvent::ListenFailed(e) => logs.push(Category::Error, e),
        ServerEvent::Connected(peer) => {
            logs.push(Category::Usbip, format!("connection from {peer}"))
        }
        ServerEvent::DeviceListed(peer) => {
            logs.push(Category::Usbip, format!("{peer} listed exported devices"))
        }
        ServerEvent::Attached(peer) => {
            logs.push(Category::Usbip, format!("attached by {peer}"))
        }
        ServerEvent::AttachRejected { peer, reason } => {
            logs.push(Category::Error, format!("refused {peer}: {reason}"))
        }
        ServerEvent::Detached(peer) => {
            logs.push(Category::Usbip, format!("detached by {peer}"))
        }
        ServerEvent::Control { seqnum, setup, out_data, stalled, in_data } => {
            // Vendor transfers are logged in full by the handler; this covers
            // enumeration, which is the part people get stuck on.
            if !setup.is_vendor() {
                let mut line = format!(
                    "#{seqnum} standard request 0x{:02X} wValue=0x{:04X} wLength={}",
                    setup.b_request, setup.w_value, setup.w_length
                );
                if !in_data.is_empty() {
                    line.push_str(&format!(" -> [{}]", hex(&in_data)));
                }
                if !out_data.is_empty() {
                    line.push_str(&format!(" <- [{}]", hex(&out_data)));
                }
                if stalled {
                    line.push_str(" -> STALL");
                }
                logs.push(
                    if stalled { Category::Error } else { Category::Control },
                    line,
                );
            }
        }
        ServerEvent::Interrupt { .. } => {
            // The handler already logged the packet it produced.
        }
        ServerEvent::Unlink { seqnum, found } => logs.push(
            Category::Usbip,
            format!("host cancelled URB #{seqnum}{}", if found { "" } else { " (already done)" }),
        ),
        ServerEvent::Error(e) => logs.push(Category::Error, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hackpanel_device::Instruction;

    fn handler() -> (Arc<Mutex<HackPanel>>, PanelHandler) {
        let panel = Arc::new(Mutex::new(HackPanel::new(320, 480)));
        let handler = PanelHandler::new(panel.clone(), Arc::new(LogBuffer::default()), 0x81);
        (panel, handler)
    }

    fn setup(inst: Instruction, data_byte: u8, is_in: bool, w_length: u16) -> SetupPacket {
        SetupPacket {
            bm_request_type: if is_in { 0xC0 } else { 0x40 },
            b_request: inst.request(),
            w_value: data_byte as u16,
            w_index: 0,
            w_length,
        }
    }

    #[test]
    fn in_transfers_lead_with_the_status_byte() {
        let (_panel, mut h) = handler();
        h.control(&setup(Instruction::SetRegionX, 2, true, 1), &[]);
        h.control(&setup(Instruction::SetRegionY, 2, true, 1), &[]);
        let result = h.control(&setup(Instruction::QueryRegion, 0, true, 9), &[]);
        match result {
            ControlResult::Data(bytes) => {
                assert_eq!(bytes.len(), 9);
                assert_eq!(bytes[0], Status::Ok.code());
            }
            ControlResult::Stall => panic!("query should have succeeded"),
        }
    }

    #[test]
    fn failing_out_transfers_stall_but_stay_readable() {
        let (_panel, mut h) = handler();
        // X = 200 is past the right edge of a 40-region-wide panel.
        assert_eq!(
            h.control(&setup(Instruction::SetRegionX, 200, false, 0), &[]),
            ControlResult::Stall
        );
        match h.control(&setup(Instruction::GetStatus, 0, true, 1), &[]) {
            ControlResult::Data(bytes) => assert_eq!(bytes, vec![Status::OutOfBounds.code()]),
            ControlResult::Stall => panic!("GET_STATUS must always answer"),
        }
    }

    #[test]
    fn standard_requests_are_not_the_handlers_business() {
        let (_panel, mut h) = handler();
        let setup = SetupPacket {
            bm_request_type: 0x80,
            b_request: 6,
            w_value: 0x0100,
            w_index: 0,
            w_length: 18,
        };
        assert_eq!(h.control(&setup, &[]), ControlResult::Stall);
    }

    #[test]
    fn interrupt_endpoint_reports_queued_touches_only() {
        let (panel, mut h) = handler();
        assert_eq!(h.interrupt_in(0x81, 8), None);
        panel.lock().unwrap().pointer_down(9, 17);
        assert_eq!(h.interrupt_in(0x82, 8), None, "wrong endpoint");
        let packet = h.interrupt_in(0x81, 8).expect("touch should be reported");
        assert_eq!(packet.len(), INPUT_PACKET_LEN);
        let decoded = InputPacket::decode(&packet).unwrap();
        assert_eq!(decoded.pixel(), (9, 17));
        assert_eq!(h.interrupt_in(0x81, 8), None, "queue is drained");
    }

    #[test]
    fn descriptions_name_the_instruction_and_outcome() {
        let cmd = Command::new(Instruction::SetRegionX, 5);
        assert_eq!(describe(&cmd, Status::Ok, &[]), "SET_REGION_X 5 -> ok (0x00)");
        let cmd = Command::new(Instruction::QueryRegion, 0);
        assert_eq!(
            describe(&cmd, Status::Ok, &[0xFF, 0x00]),
            "QUERY_REGION -> ok [FF 00]"
        );
    }
}
