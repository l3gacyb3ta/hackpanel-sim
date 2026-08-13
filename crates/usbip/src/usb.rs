//! A minimal USB device model: setup packets, standard requests, endpoints.
//!
//! USB/IP hands us raw setup packets and expects a device to answer them, so
//! enumeration (`GET_DESCRIPTOR`, `SET_CONFIGURATION`, ...) has to be
//! implemented here. Vendor requests fall through to the [`DeviceHandler`].

use crate::descriptors::{
    DeviceSpec, DESC_BOS, DESC_CONFIGURATION, DESC_DEVICE, DESC_STRING,
};

/// Standard request codes.
pub mod request {
    pub const GET_STATUS: u8 = 0;
    pub const CLEAR_FEATURE: u8 = 1;
    pub const SET_FEATURE: u8 = 3;
    pub const SET_ADDRESS: u8 = 5;
    pub const GET_DESCRIPTOR: u8 = 6;
    pub const SET_DESCRIPTOR: u8 = 7;
    pub const GET_CONFIGURATION: u8 = 8;
    pub const SET_CONFIGURATION: u8 = 9;
    pub const GET_INTERFACE: u8 = 10;
    pub const SET_INTERFACE: u8 = 11;
}

/// `bmRequestType` type field.
pub const TYPE_STANDARD: u8 = 0x00;
pub const TYPE_CLASS: u8 = 0x20;
pub const TYPE_VENDOR: u8 = 0x40;
pub const TYPE_MASK: u8 = 0x60;

/// The 8-byte SETUP packet of a control transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupPacket {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
}

impl SetupPacket {
    pub fn parse(raw: &[u8; 8]) -> Self {
        SetupPacket {
            bm_request_type: raw[0],
            b_request: raw[1],
            w_value: u16::from_le_bytes([raw[2], raw[3]]),
            w_index: u16::from_le_bytes([raw[4], raw[5]]),
            w_length: u16::from_le_bytes([raw[6], raw[7]]),
        }
    }

    pub fn encode(&self) -> [u8; 8] {
        let v = self.w_value.to_le_bytes();
        let i = self.w_index.to_le_bytes();
        let l = self.w_length.to_le_bytes();
        [self.bm_request_type, self.b_request, v[0], v[1], i[0], i[1], l[0], l[1]]
    }

    /// True when the data stage flows device -> host.
    pub fn is_in(&self) -> bool {
        self.bm_request_type & 0x80 != 0
    }

    pub fn request_type(&self) -> u8 {
        self.bm_request_type & TYPE_MASK
    }

    pub fn is_vendor(&self) -> bool {
        self.request_type() == TYPE_VENDOR
    }

    /// High byte of `wValue`, i.e. the descriptor type in `GET_DESCRIPTOR`.
    pub fn descriptor_type(&self) -> u8 {
        (self.w_value >> 8) as u8
    }

    /// Low byte of `wValue`, i.e. the descriptor index in `GET_DESCRIPTOR`.
    pub fn descriptor_index(&self) -> u8 {
        (self.w_value & 0xFF) as u8
    }
}

/// Outcome of a control transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlResult {
    /// Completed. The payload is the device -> host data, empty for an OUT.
    Data(Vec<u8>),
    /// The device rejected the request; the host sees a STALL.
    Stall,
}

impl ControlResult {
    pub fn ack() -> Self {
        ControlResult::Data(Vec::new())
    }
}

/// Device behaviour that is not part of the USB standard.
pub trait DeviceHandler: Send {
    /// Handle a class or vendor control transfer. `out_data` is the host ->
    /// device payload, empty for IN transfers.
    fn control(&mut self, setup: &SetupPacket, out_data: &[u8]) -> ControlResult;

    /// Produce up to `max_len` bytes for an interrupt/bulk IN endpoint.
    /// `None` means "nothing to report yet", which the host sees as a NAK.
    fn interrupt_in(&mut self, endpoint: u8, max_len: usize) -> Option<Vec<u8>>;

    /// Accept data written to an interrupt/bulk OUT endpoint.
    fn interrupt_out(&mut self, _endpoint: u8, _data: &[u8]) -> bool {
        false
    }

    /// Bus reset, or `SET_CONFIGURATION`.
    fn reset(&mut self) {}
}

/// A device: descriptors plus the handler that gives it behaviour.
pub struct UsbDevice {
    pub spec: DeviceSpec,
    handler: Box<dyn DeviceHandler>,
    configuration: u8,
    /// Set by `SET_ADDRESS`. USB/IP never sends one, but a driver test harness
    /// might, so track it rather than stalling.
    address: u8,
}

impl UsbDevice {
    pub fn new(spec: DeviceSpec, handler: Box<dyn DeviceHandler>) -> Self {
        UsbDevice { spec, handler, configuration: 0, address: 0 }
    }

    pub fn handler_mut(&mut self) -> &mut dyn DeviceHandler {
        self.handler.as_mut()
    }

    pub fn configuration(&self) -> u8 {
        self.configuration
    }

    pub fn address(&self) -> u8 {
        self.address
    }

    pub fn reset(&mut self) {
        self.configuration = 0;
        self.address = 0;
        self.handler.reset();
    }

    /// Dispatch a control transfer: standard requests here, everything else to
    /// the handler.
    pub fn control(&mut self, setup: &SetupPacket, out_data: &[u8]) -> ControlResult {
        // Windows fetches the MS OS 2.0 descriptor set with a vendor request on
        // the device, using the bRequest advertised in the BOS descriptor.
        if setup.is_vendor()
            && setup.b_request == self.spec.ms_os_vendor_code
            && setup.w_index == 0x0007
        {
            let set = self.spec.ms_os_20_descriptor_set();
            return ControlResult::Data(truncate(set, setup.w_length));
        }

        if setup.request_type() != TYPE_STANDARD {
            return self.handler.control(setup, out_data);
        }

        match setup.b_request {
            request::GET_DESCRIPTOR => self.get_descriptor(setup),
            request::SET_CONFIGURATION => {
                let value = (setup.w_value & 0xFF) as u8;
                if value > 1 {
                    return ControlResult::Stall;
                }
                self.configuration = value;
                // Configuring the device is the point at which a real panel
                // would come up clean.
                self.handler.reset();
                ControlResult::ack()
            }
            request::GET_CONFIGURATION => ControlResult::Data(vec![self.configuration]),
            request::SET_ADDRESS => {
                self.address = (setup.w_value & 0x7F) as u8;
                ControlResult::ack()
            }
            request::GET_STATUS => {
                // Bus powered, no remote wakeup, endpoints never halted.
                ControlResult::Data(truncate(vec![0, 0], setup.w_length))
            }
            request::CLEAR_FEATURE | request::SET_FEATURE => ControlResult::ack(),
            request::GET_INTERFACE => ControlResult::Data(vec![0]),
            request::SET_INTERFACE => {
                if setup.w_value == 0 {
                    ControlResult::ack()
                } else {
                    ControlResult::Stall
                }
            }
            request::SET_DESCRIPTOR => ControlResult::Stall,
            _ => ControlResult::Stall,
        }
    }

    fn get_descriptor(&self, setup: &SetupPacket) -> ControlResult {
        let bytes = match setup.descriptor_type() {
            DESC_DEVICE => self.spec.device_descriptor(),
            DESC_CONFIGURATION => self.spec.configuration_descriptor(),
            DESC_STRING => match self.spec.string_descriptor(setup.descriptor_index()) {
                Some(s) => s,
                None => return ControlResult::Stall,
            },
            DESC_BOS => self.spec.bos_descriptor(),
            // DEVICE_QUALIFIER and OTHER_SPEED_CONFIGURATION: a full-speed-only
            // device must stall these, and Linux relies on that to know the
            // device has no high-speed alternative.
            _ => return ControlResult::Stall,
        };
        ControlResult::Data(truncate(bytes, setup.w_length))
    }

    /// Poll an IN endpoint. `None` means NAK.
    pub fn endpoint_in(&mut self, endpoint: u8, max_len: usize) -> Option<Vec<u8>> {
        self.handler.interrupt_in(endpoint, max_len)
    }

    /// Write to an OUT endpoint. `false` means STALL.
    pub fn endpoint_out(&mut self, endpoint: u8, data: &[u8]) -> bool {
        self.handler.interrupt_out(endpoint, data)
    }
}

/// A device must never return more than `wLength` bytes.
fn truncate(mut bytes: Vec<u8>, w_length: u16) -> Vec<u8> {
    bytes.truncate(w_length as usize);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nop;
    impl DeviceHandler for Nop {
        fn control(&mut self, _: &SetupPacket, _: &[u8]) -> ControlResult {
            ControlResult::Stall
        }
        fn interrupt_in(&mut self, _: u8, _: usize) -> Option<Vec<u8>> {
            None
        }
    }

    fn device() -> UsbDevice {
        UsbDevice::new(DeviceSpec::default(), Box::new(Nop))
    }

    fn get_descriptor(desc_type: u8, index: u8, len: u16) -> SetupPacket {
        SetupPacket {
            bm_request_type: 0x80,
            b_request: request::GET_DESCRIPTOR,
            w_value: ((desc_type as u16) << 8) | index as u16,
            w_index: 0,
            w_length: len,
        }
    }

    #[test]
    fn setup_packets_round_trip() {
        let raw = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x40, 0x00];
        let s = SetupPacket::parse(&raw);
        assert_eq!(s.descriptor_type(), DESC_DEVICE);
        assert_eq!(s.w_length, 64);
        assert!(s.is_in());
        assert_eq!(s.encode(), raw);
    }

    #[test]
    fn enumeration_requests_are_answered() {
        let mut d = device();
        let dev = d.control(&get_descriptor(DESC_DEVICE, 0, 64), &[]);
        assert!(matches!(dev, ControlResult::Data(ref b) if b.len() == 18));

        // The host's first probe asks for only 8 bytes.
        let short = d.control(&get_descriptor(DESC_DEVICE, 0, 8), &[]);
        assert!(matches!(short, ControlResult::Data(ref b) if b.len() == 8));

        let cfg = d.control(&get_descriptor(DESC_CONFIGURATION, 0, 255), &[]);
        assert!(matches!(cfg, ControlResult::Data(ref b) if b.len() == 25));

        let bos = d.control(&get_descriptor(DESC_BOS, 0, 255), &[]);
        assert!(matches!(bos, ControlResult::Data(ref b) if b.len() == 33));
    }

    #[test]
    fn unknown_descriptors_stall() {
        let mut d = device();
        // DEVICE_QUALIFIER
        assert_eq!(d.control(&get_descriptor(6, 0, 10), &[]), ControlResult::Stall);
        assert_eq!(d.control(&get_descriptor(DESC_STRING, 42, 255), &[]), ControlResult::Stall);
    }

    #[test]
    fn set_configuration_tracks_state() {
        let mut d = device();
        assert_eq!(d.configuration(), 0);
        let setup = SetupPacket {
            bm_request_type: 0x00,
            b_request: request::SET_CONFIGURATION,
            w_value: 1,
            w_index: 0,
            w_length: 0,
        };
        assert_eq!(d.control(&setup, &[]), ControlResult::ack());
        assert_eq!(d.configuration(), 1);

        let bad = SetupPacket { w_value: 7, ..setup };
        assert_eq!(d.control(&bad, &[]), ControlResult::Stall);
    }

    #[test]
    fn windows_can_fetch_the_ms_os_20_set() {
        let mut d = device();
        let code = d.spec.ms_os_vendor_code;
        let setup = SetupPacket {
            bm_request_type: 0xC0,
            b_request: code,
            w_value: 0,
            w_index: 0x0007,
            w_length: 512,
        };
        match d.control(&setup, &[]) {
            ControlResult::Data(bytes) => {
                assert_eq!(bytes, d.spec.ms_os_20_descriptor_set());
            }
            ControlResult::Stall => panic!("Windows would fail to bind WinUSB"),
        }
    }

    #[test]
    fn vendor_requests_reach_the_handler() {
        struct Echo;
        impl DeviceHandler for Echo {
            fn control(&mut self, setup: &SetupPacket, _: &[u8]) -> ControlResult {
                ControlResult::Data(vec![setup.b_request])
            }
            fn interrupt_in(&mut self, _: u8, _: usize) -> Option<Vec<u8>> {
                None
            }
        }
        let mut d = UsbDevice::new(DeviceSpec::default(), Box::new(Echo));
        let setup = SetupPacket {
            bm_request_type: 0xC0,
            b_request: 0x86,
            w_value: 0,
            w_index: 0,
            w_length: 9,
        };
        assert_eq!(d.control(&setup, &[]), ControlResult::Data(vec![0x86]));
    }
}
