//! The USB/IP wire protocol (kernel documentation: `usbip_protocol.txt`).
//!
//! Everything is big-endian. Two phases share the connection: an "op" phase
//! where the client lists or imports a device, followed — if an import
//! succeeded — by an unbounded stream of URB submissions.

use std::io::{self, Read, Write};

pub const USBIP_VERSION: u16 = 0x0111;

pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;

pub const USBIP_CMD_SUBMIT: u32 = 0x0000_0001;
pub const USBIP_CMD_UNLINK: u32 = 0x0000_0002;
pub const USBIP_RET_SUBMIT: u32 = 0x0000_0003;
pub const USBIP_RET_UNLINK: u32 = 0x0000_0004;

pub const USBIP_DIR_OUT: u32 = 0;
pub const USBIP_DIR_IN: u32 = 1;

/// `usbip_usb_device` is this many bytes on the wire.
pub const USB_DEVICE_INFO_LEN: usize = 312;
/// Both `usbip_header_basic` + command/reply body.
pub const URB_HEADER_LEN: usize = 48;

/// Linux speed enum as used by USB/IP.
pub mod speed {
    pub const LOW: u32 = 1;
    pub const FULL: u32 = 2;
    pub const HIGH: u32 = 3;
    pub const SUPER: u32 = 5;
}

/// Negative errno values that URB replies use for failure.
pub mod errno {
    /// `-EPIPE`: the endpoint stalled.
    pub const EPIPE: i32 = -32;
    /// `-ECONNRESET`: the URB was unlinked.
    pub const ECONNRESET: i32 = -104;
    /// `-ESHUTDOWN`: the endpoint does not exist.
    pub const ESHUTDOWN: i32 = -108;
}

// ---- primitive helpers ---------------------------------------------------

fn read_exact<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn read_u16(r: &mut impl Read) -> io::Result<u16> {
    Ok(u16::from_be_bytes(read_exact::<2>(r)?))
}

pub fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_be_bytes(read_exact::<4>(r)?))
}

pub fn read_i32(r: &mut impl Read) -> io::Result<i32> {
    Ok(i32::from_be_bytes(read_exact::<4>(r)?))
}

/// Read a fixed-width, NUL-padded string field.
pub fn read_str(r: &mut impl Read, len: usize) -> io::Result<String> {
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    Ok(String::from_utf8_lossy(&buf[..end]).into_owned())
}

fn push_str_field(out: &mut Vec<u8>, s: &str, len: usize) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(len - 1);
    out.extend_from_slice(&bytes[..n]);
    out.extend(std::iter::repeat_n(0u8, len - n));
}

// ---- op phase ------------------------------------------------------------

/// The 8-byte header every op-phase message starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpHeader {
    pub version: u16,
    pub code: u16,
    pub status: u32,
}

impl OpHeader {
    pub fn new(code: u16, status: u32) -> Self {
        OpHeader { version: USBIP_VERSION, code, status }
    }

    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        Ok(OpHeader {
            version: read_u16(r)?,
            code: read_u16(r)?,
            status: read_u32(r)?,
        })
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(&self.version.to_be_bytes())?;
        w.write_all(&self.code.to_be_bytes())?;
        w.write_all(&self.status.to_be_bytes())
    }
}

/// One exported device, as `usbip_usb_device`.
#[derive(Debug, Clone)]
pub struct UsbDeviceInfo {
    pub path: String,
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: u32,
    pub id_vendor: u16,
    pub id_product: u16,
    pub bcd_device: u16,
    pub b_device_class: u8,
    pub b_device_subclass: u8,
    pub b_device_protocol: u8,
    pub b_configuration_value: u8,
    pub b_num_configurations: u8,
    pub b_num_interfaces: u8,
}

impl UsbDeviceInfo {
    /// `devid` identifies the device inside a URB header.
    pub fn devid(&self) -> u32 {
        (self.busnum << 16) | self.devnum
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        push_str_field(out, &self.path, 256);
        push_str_field(out, &self.busid, 32);
        out.extend_from_slice(&self.busnum.to_be_bytes());
        out.extend_from_slice(&self.devnum.to_be_bytes());
        out.extend_from_slice(&self.speed.to_be_bytes());
        out.extend_from_slice(&self.id_vendor.to_be_bytes());
        out.extend_from_slice(&self.id_product.to_be_bytes());
        out.extend_from_slice(&self.bcd_device.to_be_bytes());
        out.push(self.b_device_class);
        out.push(self.b_device_subclass);
        out.push(self.b_device_protocol);
        out.push(self.b_configuration_value);
        out.push(self.b_num_configurations);
        out.push(self.b_num_interfaces);
    }

    pub fn decode(r: &mut impl Read) -> io::Result<Self> {
        let path = read_str(r, 256)?;
        let busid = read_str(r, 32)?;
        let busnum = read_u32(r)?;
        let devnum = read_u32(r)?;
        let speed = read_u32(r)?;
        let id_vendor = read_u16(r)?;
        let id_product = read_u16(r)?;
        let bcd_device = read_u16(r)?;
        let tail = read_exact::<6>(r)?;
        Ok(UsbDeviceInfo {
            path,
            busid,
            busnum,
            devnum,
            speed,
            id_vendor,
            id_product,
            bcd_device,
            b_device_class: tail[0],
            b_device_subclass: tail[1],
            b_device_protocol: tail[2],
            b_configuration_value: tail[3],
            b_num_configurations: tail[4],
            b_num_interfaces: tail[5],
        })
    }
}

/// Per-interface tail appended to each device in a DEVLIST reply.
#[derive(Debug, Clone, Copy)]
pub struct InterfaceInfo {
    pub b_interface_class: u8,
    pub b_interface_subclass: u8,
    pub b_interface_protocol: u8,
}

impl InterfaceInfo {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.b_interface_class);
        out.push(self.b_interface_subclass);
        out.push(self.b_interface_protocol);
        out.push(0); // padding
    }
}

// ---- URB phase -----------------------------------------------------------

/// `usbip_header_basic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrbHeader {
    pub command: u32,
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub ep: u32,
}

/// A URB submission from the host.
#[derive(Debug, Clone)]
pub struct CmdSubmit {
    pub header: UrbHeader,
    pub transfer_flags: u32,
    pub transfer_buffer_length: i32,
    pub start_frame: i32,
    pub number_of_packets: i32,
    pub interval: i32,
    pub setup: [u8; 8],
    /// Host -> device payload, read off the socket after the header.
    pub data: Vec<u8>,
}

impl CmdSubmit {
    pub fn is_in(&self) -> bool {
        self.header.direction == USBIP_DIR_IN
    }
}

/// A cancellation request for a previously submitted URB.
#[derive(Debug, Clone, Copy)]
pub struct CmdUnlink {
    pub header: UrbHeader,
    /// Sequence number of the URB being cancelled.
    pub unlink_seqnum: u32,
}

/// Either kind of host -> device message in the URB phase.
#[derive(Debug, Clone)]
pub enum Request {
    Submit(CmdSubmit),
    Unlink(CmdUnlink),
}

/// Read one URB-phase request. The 48-byte header is followed by the OUT
/// payload, when there is one.
pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let header = UrbHeader {
        command: read_u32(r)?,
        seqnum: read_u32(r)?,
        devid: read_u32(r)?,
        direction: read_u32(r)?,
        ep: read_u32(r)?,
    };
    match header.command {
        USBIP_CMD_SUBMIT => {
            let transfer_flags = read_u32(r)?;
            let transfer_buffer_length = read_i32(r)?;
            let start_frame = read_i32(r)?;
            let number_of_packets = read_i32(r)?;
            let interval = read_i32(r)?;
            let setup = read_exact::<8>(r)?;
            let mut data = Vec::new();
            if header.direction == USBIP_DIR_OUT && transfer_buffer_length > 0 {
                // Guard against a hostile or confused peer asking us to
                // allocate gigabytes before a single byte has arrived.
                if transfer_buffer_length > MAX_TRANSFER_LEN {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("transfer_buffer_length {transfer_buffer_length} too large"),
                    ));
                }
                data = vec![0u8; transfer_buffer_length as usize];
                r.read_exact(&mut data)?;
            }
            Ok(Request::Submit(CmdSubmit {
                header,
                transfer_flags,
                transfer_buffer_length,
                start_frame,
                number_of_packets,
                interval,
                setup,
                data,
            }))
        }
        USBIP_CMD_UNLINK => {
            let unlink_seqnum = read_u32(r)?;
            let mut padding = [0u8; 24];
            r.read_exact(&mut padding)?;
            Ok(Request::Unlink(CmdUnlink { header, unlink_seqnum }))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown USB/IP command 0x{other:08x}"),
        )),
    }
}

/// Largest single transfer we will accept, in bytes.
pub const MAX_TRANSFER_LEN: i32 = 1 << 20;

/// Serialise a `USBIP_RET_SUBMIT`, with its IN payload if any.
pub fn encode_ret_submit(seqnum: u32, devid: u32, direction: u32, ep: u32, status: i32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(URB_HEADER_LEN + data.len());
    out.extend_from_slice(&USBIP_RET_SUBMIT.to_be_bytes());
    out.extend_from_slice(&seqnum.to_be_bytes());
    out.extend_from_slice(&devid.to_be_bytes());
    out.extend_from_slice(&direction.to_be_bytes());
    out.extend_from_slice(&ep.to_be_bytes());
    out.extend_from_slice(&status.to_be_bytes());
    out.extend_from_slice(&(data.len() as i32).to_be_bytes());
    out.extend_from_slice(&0i32.to_be_bytes()); // start_frame
    out.extend_from_slice(&0i32.to_be_bytes()); // number_of_packets
    out.extend_from_slice(&0i32.to_be_bytes()); // error_count
    out.extend_from_slice(&[0u8; 8]); // padding
    debug_assert_eq!(out.len(), URB_HEADER_LEN);
    out.extend_from_slice(data);
    out
}

/// Serialise a `USBIP_RET_UNLINK`. `status` is `-ECONNRESET` when the URB was
/// found and cancelled, `0` when it had already completed.
pub fn encode_ret_unlink(seqnum: u32, devid: u32, status: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(URB_HEADER_LEN);
    out.extend_from_slice(&USBIP_RET_UNLINK.to_be_bytes());
    out.extend_from_slice(&seqnum.to_be_bytes());
    out.extend_from_slice(&devid.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // direction
    out.extend_from_slice(&0u32.to_be_bytes()); // ep
    out.extend_from_slice(&status.to_be_bytes());
    out.extend_from_slice(&[0u8; 24]);
    debug_assert_eq!(out.len(), URB_HEADER_LEN);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_device() -> UsbDeviceInfo {
        UsbDeviceInfo {
            path: "/sys/devices/hackpanel/1-1".into(),
            busid: "1-1".into(),
            busnum: 1,
            devnum: 1,
            speed: speed::FULL,
            id_vendor: 0x1209,
            id_product: 0xC0DE,
            bcd_device: 0x0100,
            b_device_class: 0xFF,
            b_device_subclass: 0,
            b_device_protocol: 0,
            b_configuration_value: 1,
            b_num_configurations: 1,
            b_num_interfaces: 1,
        }
    }

    #[test]
    fn device_info_is_312_bytes_and_round_trips() {
        let dev = sample_device();
        let mut buf = Vec::new();
        dev.encode(&mut buf);
        assert_eq!(buf.len(), USB_DEVICE_INFO_LEN);

        let back = UsbDeviceInfo::decode(&mut buf.as_slice()).unwrap();
        assert_eq!(back.busid, dev.busid);
        assert_eq!(back.path, dev.path);
        assert_eq!(back.id_product, dev.id_product);
        assert_eq!(back.b_num_interfaces, 1);
    }

    #[test]
    fn urb_replies_are_48_bytes_plus_payload() {
        assert_eq!(encode_ret_submit(1, 0x10001, USBIP_DIR_IN, 1, 0, &[]).len(), 48);
        assert_eq!(
            encode_ret_submit(1, 0x10001, USBIP_DIR_IN, 1, 0, &[0xAA; 8]).len(),
            56
        );
        assert_eq!(encode_ret_unlink(2, 0x10001, errno::ECONNRESET).len(), 48);
    }

    #[test]
    fn submit_with_out_data_reads_the_payload() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        wire.extend_from_slice(&7u32.to_be_bytes()); // seqnum
        wire.extend_from_slice(&0x10001u32.to_be_bytes());
        wire.extend_from_slice(&USBIP_DIR_OUT.to_be_bytes());
        wire.extend_from_slice(&0u32.to_be_bytes()); // ep0
        wire.extend_from_slice(&0u32.to_be_bytes()); // flags
        wire.extend_from_slice(&8i32.to_be_bytes()); // length
        wire.extend_from_slice(&0i32.to_be_bytes());
        wire.extend_from_slice(&(-1i32).to_be_bytes());
        wire.extend_from_slice(&0i32.to_be_bytes());
        wire.extend_from_slice(&[0x40, 0x84, 0, 0, 0, 0, 8, 0]); // setup
        wire.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        match read_request(&mut wire.as_slice()).unwrap() {
            Request::Submit(s) => {
                assert_eq!(s.header.seqnum, 7);
                assert_eq!(s.data, vec![1, 2, 3, 4, 5, 6, 7, 8]);
                assert_eq!(s.setup[1], 0x84);
                assert!(!s.is_in());
            }
            _ => panic!("expected a submit"),
        }
    }

    #[test]
    fn oversized_transfers_are_rejected_before_allocating() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        wire.extend_from_slice(&1u32.to_be_bytes());
        wire.extend_from_slice(&0x10001u32.to_be_bytes());
        wire.extend_from_slice(&USBIP_DIR_OUT.to_be_bytes());
        wire.extend_from_slice(&0u32.to_be_bytes());
        wire.extend_from_slice(&0u32.to_be_bytes());
        wire.extend_from_slice(&i32::MAX.to_be_bytes());
        wire.extend_from_slice(&[0u8; 12]);
        wire.extend_from_slice(&[0u8; 8]);
        assert!(read_request(&mut wire.as_slice()).is_err());
    }
}
