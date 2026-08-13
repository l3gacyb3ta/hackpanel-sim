//! A device-side USB/IP implementation in safe `std` Rust, with no async
//! runtime and no C dependencies — so it builds and runs wherever Rust does.
//!
//! * [`usb`] models a USB device and answers the standard requests a host sends
//!   during enumeration.
//! * [`descriptors`] builds descriptors, including the BOS + MS OS 2.0 pair that
//!   makes Windows bind WinUSB without an .inf file.
//! * [`server`] exports one device over TCP for `usbip attach`.
//! * [`client`] is the other half: a userspace host stack, used for self-tests
//!   and for platforms with no kernel USB/IP client.

pub mod client;
pub mod descriptors;
pub mod proto;
pub mod server;
pub mod usb;

pub use descriptors::DeviceSpec;
pub use server::{ServerConfig, ServerEvent, ServerHandle};
pub use usb::{ControlResult, DeviceHandler, SetupPacket, UsbDevice};

#[cfg(test)]
mod integration_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::descriptors::DESC_DEVICE;
    use crate::usb::{request, ControlResult, SetupPacket};

    /// A device that echoes its vendor requests and reports one canned
    /// interrupt packet after it has been polled a couple of times.
    struct Echo {
        polls: AtomicUsize,
    }

    impl DeviceHandler for Echo {
        fn control(&mut self, setup: &SetupPacket, out_data: &[u8]) -> ControlResult {
            match setup.b_request {
                0x86 => ControlResult::Data(vec![0x00, 0xDE, 0xAD]),
                0x84 => {
                    if out_data == [1, 2, 3, 4] {
                        ControlResult::ack()
                    } else {
                        ControlResult::Stall
                    }
                }
                _ => ControlResult::Stall,
            }
        }

        fn interrupt_in(&mut self, _endpoint: u8, _max: usize) -> Option<Vec<u8>> {
            // Silent at first, so the URB has to be parked and completed later
            // by the pump thread.
            if self.polls.fetch_add(1, Ordering::Relaxed) < 2 {
                None
            } else {
                Some(vec![0x40, 0x01, 0x02, 0x30])
            }
        }
    }

    fn start_server() -> (ServerHandle, Arc<Mutex<UsbDevice>>) {
        let device = Arc::new(Mutex::new(UsbDevice::new(
            DeviceSpec::default(),
            Box::new(Echo { polls: AtomicUsize::new(0) }),
        )));
        let config = ServerConfig {
            // Port 0: let the OS pick, so tests never collide with a real server.
            bind: "127.0.0.1:0".parse().unwrap(),
            poll_ms: 1,
            ..Default::default()
        };
        let handle = server::start(config, device.clone(), Arc::new(|_| {})).unwrap();
        (handle, device)
    }

    #[test]
    fn devlist_reports_the_exported_device() {
        let (handle, _device) = start_server();
        let devices = client::list_devices(handle.local_addr()).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].busid, "1-1");
        assert_eq!(devices[0].id_vendor, 0x1209);
        assert_eq!(devices[0].b_num_interfaces, 1);
    }

    #[test]
    fn attach_then_enumerate_and_transfer() {
        let (handle, _device) = start_server();
        let mut client = client::Client::attach(handle.local_addr(), "1-1").unwrap();
        assert!(handle.is_attached());

        // Enumeration: the device descriptor, as a real host would ask for it.
        let setup = SetupPacket {
            bm_request_type: 0x80,
            b_request: request::GET_DESCRIPTOR,
            w_value: (DESC_DEVICE as u16) << 8,
            w_index: 0,
            w_length: 18,
        };
        let desc = client.control(setup, &[]).unwrap().unwrap();
        assert_eq!(desc.len(), 18);
        assert_eq!(u16::from_le_bytes([desc[8], desc[9]]), 0x1209);

        // Vendor IN transfer.
        let setup = SetupPacket {
            bm_request_type: 0xC0,
            b_request: 0x86,
            w_value: 0,
            w_index: 0,
            w_length: 9,
        };
        assert_eq!(client.control(setup, &[]).unwrap().unwrap(), vec![0x00, 0xDE, 0xAD]);

        // Vendor OUT transfer with a data stage.
        let setup = SetupPacket {
            bm_request_type: 0x40,
            b_request: 0x84,
            w_value: 0,
            w_index: 0,
            w_length: 4,
        };
        assert!(client.control(setup, &[1, 2, 3, 4]).unwrap().is_ok());

        // ...and one the device rejects, which must arrive as a stall.
        let setup = SetupPacket { b_request: 0x84, ..setup };
        let err = client.control(setup, &[9, 9]).unwrap().unwrap_err();
        assert_eq!(err.0, proto::errno::EPIPE);
    }

    #[test]
    fn parked_interrupt_urbs_complete_when_data_arrives() {
        let (handle, _device) = start_server();
        let mut client = client::Client::attach(handle.local_addr(), "1-1").unwrap();
        let data = client
            .interrupt_in(0x81, 8, Duration::from_secs(5))
            .unwrap()
            .expect("device should report an event")
            .unwrap();
        assert_eq!(data, vec![0x40, 0x01, 0x02, 0x30]);
    }

    #[test]
    fn a_second_attach_is_refused_while_one_is_live() {
        let (handle, _device) = start_server();
        let _first = client::Client::attach(handle.local_addr(), "1-1").unwrap();
        assert!(client::Client::attach(handle.local_addr(), "1-1").is_err());
        // A different bus id is refused too.
        assert!(client::Client::attach(handle.local_addr(), "9-9").is_err());
    }

    #[test]
    fn detaching_frees_the_device_for_the_next_client() {
        let (handle, _device) = start_server();
        {
            let _client = client::Client::attach(handle.local_addr(), "1-1").unwrap();
        }
        // The server notices the closed socket on its own schedule.
        for _ in 0..100 {
            if !handle.is_attached() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!handle.is_attached(), "server never released the device");
        assert!(client::Client::attach(handle.local_addr(), "1-1").is_ok());
    }
}
