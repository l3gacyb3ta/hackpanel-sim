//! A userspace USB/IP client.
//!
//! The simulator uses it for `--selftest`, but it is also the answer to "how do
//! I talk to this on macOS?", where no kernel-side USB/IP client exists: a
//! driver written against this type performs real USB transfers over the same
//! wire protocol the Linux and Windows kernels speak.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::proto::*;
use crate::usb::SetupPacket;

/// A transfer that the device refused, carrying the errno the host would see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferError(pub i32);

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.0 {
            errno::EPIPE => " (stall)",
            errno::ECONNRESET => " (unlinked)",
            errno::ESHUTDOWN => " (no such endpoint)",
            _ => "",
        };
        write!(f, "transfer failed: {}{}", self.0, name)
    }
}

impl std::error::Error for TransferError {}

/// Ask a server what it exports, without attaching.
pub fn list_devices(addr: impl ToSocketAddrs) -> io::Result<Vec<UsbDeviceInfo>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_nodelay(true)?;
    let mut out = Vec::new();
    OpHeader::new(OP_REQ_DEVLIST, 0).write(&mut out)?;
    stream.write_all(&out)?;

    let header = OpHeader::read(&mut stream)?;
    if header.code != OP_REP_DEVLIST || header.status != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("devlist refused (code 0x{:04x}, status {})", header.code, header.status),
        ));
    }
    let count = read_u32(&mut stream)?;
    let mut devices = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let dev = UsbDeviceInfo::decode(&mut stream)?;
        let mut iface = [0u8; 4];
        for _ in 0..dev.b_num_interfaces {
            stream.read_exact(&mut iface)?;
        }
        devices.push(dev);
    }
    Ok(devices)
}

/// An attached device.
pub struct Client {
    stream: TcpStream,
    info: UsbDeviceInfo,
    seqnum: u32,
    /// Direction of each in-flight URB, so replies can be parsed correctly:
    /// only IN transfers carry a payload after the reply header.
    inflight: HashMap<u32, bool>,
}

impl Client {
    /// Import a device by bus id, e.g. `"1-1"`.
    pub fn attach(addr: impl ToSocketAddrs, busid: &str) -> io::Result<Self> {
        let mut stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true)?;

        let mut out = Vec::new();
        OpHeader::new(OP_REQ_IMPORT, 0).write(&mut out)?;
        let mut field = [0u8; 32];
        let bytes = busid.as_bytes();
        let n = bytes.len().min(31);
        field[..n].copy_from_slice(&bytes[..n]);
        out.extend_from_slice(&field);
        stream.write_all(&out)?;

        let header = OpHeader::read(&mut stream)?;
        if header.code != OP_REP_IMPORT || header.status != 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("import of {busid:?} refused (status {})", header.status),
            ));
        }
        let info = UsbDeviceInfo::decode(&mut stream)?;
        Ok(Client { stream, info, seqnum: 0, inflight: HashMap::new() })
    }

    pub fn info(&self) -> &UsbDeviceInfo {
        &self.info
    }

    fn next_seqnum(&mut self) -> u32 {
        self.seqnum = self.seqnum.wrapping_add(1).max(1);
        self.seqnum
    }

    /// Control transfer. `data` is the OUT payload; the returned bytes are the
    /// IN payload, empty for an OUT transfer.
    pub fn control(
        &mut self,
        setup: SetupPacket,
        data: &[u8],
    ) -> io::Result<Result<Vec<u8>, TransferError>> {
        let is_in = setup.is_in();
        let length = if is_in { setup.w_length as i32 } else { data.len() as i32 };
        let seqnum = self.submit(0, is_in, length, Some(setup.encode()), data)?;
        let reply = self.await_reply(seqnum, None)?.expect("no timeout was requested");
        Ok(reply)
    }

    /// Poll an interrupt IN endpoint. `Ok(None)` means the device stayed silent
    /// for `timeout`; the URB is unlinked before returning, exactly as a host
    /// controller would do.
    pub fn interrupt_in(
        &mut self,
        endpoint: u8,
        length: usize,
        timeout: Duration,
    ) -> io::Result<Option<Result<Vec<u8>, TransferError>>> {
        let ep = (endpoint & 0x0F) as u32;
        let seqnum = self.submit(ep, true, length as i32, None, &[])?;
        match self.await_reply(seqnum, Some(timeout))? {
            Some(result) => Ok(Some(result)),
            None => {
                self.unlink(seqnum)?;
                Ok(None)
            }
        }
    }

    fn submit(
        &mut self,
        ep: u32,
        is_in: bool,
        length: i32,
        setup: Option<[u8; 8]>,
        data: &[u8],
    ) -> io::Result<u32> {
        let seqnum = self.next_seqnum();
        let direction = if is_in { USBIP_DIR_IN } else { USBIP_DIR_OUT };
        let mut msg = Vec::with_capacity(URB_HEADER_LEN + data.len());
        msg.extend_from_slice(&USBIP_CMD_SUBMIT.to_be_bytes());
        msg.extend_from_slice(&seqnum.to_be_bytes());
        msg.extend_from_slice(&self.info.devid().to_be_bytes());
        msg.extend_from_slice(&direction.to_be_bytes());
        msg.extend_from_slice(&ep.to_be_bytes());
        msg.extend_from_slice(&0u32.to_be_bytes()); // transfer_flags
        msg.extend_from_slice(&length.to_be_bytes());
        msg.extend_from_slice(&0i32.to_be_bytes()); // start_frame
        msg.extend_from_slice(&(-1i32).to_be_bytes()); // not isochronous
        msg.extend_from_slice(&0i32.to_be_bytes()); // interval
        msg.extend_from_slice(&setup.unwrap_or([0; 8]));
        if !is_in {
            msg.extend_from_slice(data);
        }
        self.stream.write_all(&msg)?;
        self.inflight.insert(seqnum, is_in);
        Ok(seqnum)
    }

    fn unlink(&mut self, victim: u32) -> io::Result<()> {
        let seqnum = self.next_seqnum();
        let mut msg = Vec::with_capacity(URB_HEADER_LEN);
        msg.extend_from_slice(&USBIP_CMD_UNLINK.to_be_bytes());
        msg.extend_from_slice(&seqnum.to_be_bytes());
        msg.extend_from_slice(&self.info.devid().to_be_bytes());
        msg.extend_from_slice(&0u32.to_be_bytes());
        msg.extend_from_slice(&0u32.to_be_bytes());
        msg.extend_from_slice(&victim.to_be_bytes());
        msg.extend_from_slice(&[0u8; 24]);
        self.stream.write_all(&msg)?;

        // Drain until the unlink is acknowledged; the victim may still complete
        // first, in which case its reply arrives ahead of the acknowledgement.
        self.stream.set_read_timeout(None)?;
        loop {
            let (command, _, _) = self.read_reply()?;
            if command == USBIP_RET_UNLINK {
                self.inflight.remove(&victim);
                return Ok(());
            }
        }
    }

    /// Wait for a specific URB to complete. `None` means the timeout expired.
    fn await_reply(
        &mut self,
        seqnum: u32,
        timeout: Option<Duration>,
    ) -> io::Result<Option<Result<Vec<u8>, TransferError>>> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            match deadline {
                Some(d) => {
                    let left = d.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    self.stream.set_read_timeout(Some(left))?;
                }
                None => self.stream.set_read_timeout(None)?,
            }
            match self.read_reply() {
                Ok((command, reply_seqnum, payload)) => {
                    if command == USBIP_RET_SUBMIT && reply_seqnum == seqnum {
                        return Ok(Some(payload));
                    }
                    // A reply for some other URB; keep waiting for ours.
                }
                Err(ref e)
                    if deadline.is_some()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Read one reply. Returns its command, sequence number and — for
    /// `RET_SUBMIT` — the transfer result.
    fn read_reply(&mut self) -> io::Result<(u32, u32, Result<Vec<u8>, TransferError>)> {
        let command = read_u32(&mut self.stream)?;
        let seqnum = read_u32(&mut self.stream)?;
        let _devid = read_u32(&mut self.stream)?;
        let _direction = read_u32(&mut self.stream)?;
        let _ep = read_u32(&mut self.stream)?;
        let status = read_i32(&mut self.stream)?;
        let actual_length = read_i32(&mut self.stream)?;
        let mut rest = [0u8; 20];
        self.stream.read_exact(&mut rest)?;

        if command != USBIP_RET_SUBMIT {
            return Ok((command, seqnum, Ok(Vec::new())));
        }

        let was_in = self.inflight.remove(&seqnum).unwrap_or(false);
        let mut data = Vec::new();
        if was_in && actual_length > 0 {
            if actual_length > MAX_TRANSFER_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "reply claims an implausible payload length",
                ));
            }
            data = vec![0u8; actual_length as usize];
            self.stream.read_exact(&mut data)?;
        }
        let result = if status == 0 { Ok(data) } else { Err(TransferError(status)) };
        Ok((command, seqnum, result))
    }
}
