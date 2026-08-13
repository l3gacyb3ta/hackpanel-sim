//! The USB/IP server: exports one [`UsbDevice`] over TCP.
//!
//! Threading: one thread accepts connections, one reads URBs from the attached
//! client, and one "pump" thread completes interrupt IN URBs when the device
//! finally has something to say. Writes to the socket are serialised by a
//! mutex, which is all the ordering USB/IP requires.

use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::proto::{self, *};
use crate::usb::{ControlResult, SetupPacket, UsbDevice};

/// How long accept/read block before re-checking the shutdown flag.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    /// Bus id the client passes to `usbip attach -b ...`.
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: u32,
    /// Fake sysfs path reported in device listings.
    pub path: String,
    /// How often the pump looks for new interrupt data, in milliseconds. Mirrors
    /// the endpoint's `bInterval`.
    pub poll_ms: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            bind: "127.0.0.1:3240".parse().expect("valid literal address"),
            busid: "1-1".into(),
            busnum: 1,
            devnum: 1,
            speed: speed::FULL,
            path: "/sys/devices/hackpanel/usb1/1-1".into(),
            poll_ms: 4,
        }
    }
}

/// Things worth telling the user about. The simulator turns these into log lines.
#[derive(Debug, Clone)]
pub enum ServerEvent {
    Listening(SocketAddr),
    ListenFailed(String),
    Connected(SocketAddr),
    DeviceListed(SocketAddr),
    Attached(SocketAddr),
    AttachRejected { peer: SocketAddr, reason: String },
    Detached(SocketAddr),
    /// A control transfer, after the device answered it.
    Control {
        seqnum: u32,
        setup: SetupPacket,
        out_data: Vec<u8>,
        stalled: bool,
        in_data: Vec<u8>,
    },
    /// An interrupt IN URB completed with data.
    Interrupt { seqnum: u32, endpoint: u32, data: Vec<u8> },
    /// The host cancelled an outstanding URB.
    Unlink { seqnum: u32, found: bool },
    Error(String),
}

pub type EventSink = Arc<dyn Fn(ServerEvent) + Send + Sync>;

#[derive(Default)]
pub struct ServerStats {
    pub control_transfers: AtomicU64,
    pub stalls: AtomicU64,
    pub interrupts: AtomicU64,
    pub urbs_pending: AtomicU64,
    pub attached: AtomicBool,
}

/// Handle to a running server. Dropping it stops the server.
pub struct ServerHandle {
    running: Arc<AtomicBool>,
    local_addr: SocketAddr,
    stats: Arc<ServerStats>,
}

impl ServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stats(&self) -> &Arc<ServerStats> {
        &self.stats
    }

    pub fn is_attached(&self) -> bool {
        self.stats.attached.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Shared {
    config: ServerConfig,
    device: Arc<Mutex<UsbDevice>>,
    sink: EventSink,
    running: Arc<AtomicBool>,
    stats: Arc<ServerStats>,
}

impl Shared {
    fn emit(&self, event: ServerEvent) {
        (self.sink)(event);
    }

    /// The `usbip_usb_device` record describing what we export.
    fn device_info(&self) -> UsbDeviceInfo {
        let dev = self.device.lock().expect("device mutex poisoned");
        let spec = &dev.spec;
        UsbDeviceInfo {
            path: self.config.path.clone(),
            busid: self.config.busid.clone(),
            busnum: self.config.busnum,
            devnum: self.config.devnum,
            speed: self.config.speed,
            id_vendor: spec.vendor_id,
            id_product: spec.product_id,
            bcd_device: spec.device_version,
            b_device_class: 0x00,
            b_device_subclass: 0x00,
            b_device_protocol: 0x00,
            b_configuration_value: 1,
            b_num_configurations: 1,
            b_num_interfaces: 1,
        }
    }
}

/// Bind and start serving. The listener thread runs until the handle is dropped
/// or [`ServerHandle::stop`] is called.
pub fn start(
    config: ServerConfig,
    device: Arc<Mutex<UsbDevice>>,
    sink: EventSink,
) -> io::Result<ServerHandle> {
    let listener = TcpListener::bind(config.bind)?;
    listener.set_nonblocking(true)?;
    let local_addr = listener.local_addr()?;

    let running = Arc::new(AtomicBool::new(true));
    let stats = Arc::new(ServerStats::default());
    let shared = Arc::new(Shared {
        config,
        device,
        sink,
        running: running.clone(),
        stats: stats.clone(),
    });

    shared.emit(ServerEvent::Listening(local_addr));

    std::thread::Builder::new()
        .name("usbip-accept".into())
        .spawn(move || accept_loop(listener, shared))?;

    Ok(ServerHandle { running, local_addr, stats })
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    while shared.running.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let conn_shared = shared.clone();
                let name = format!("usbip-conn-{peer}");
                let spawned = std::thread::Builder::new().name(name).spawn(move || {
                    let shared = conn_shared;
                    shared.emit(ServerEvent::Connected(peer));
                    if let Err(e) = serve_connection(&shared, stream, peer) {
                        if e.kind() != io::ErrorKind::UnexpectedEof {
                            shared.emit(ServerEvent::Error(format!("{peer}: {e}")));
                        }
                    }
                    if shared.stats.attached.swap(false, Ordering::SeqCst) {
                        shared.stats.urbs_pending.store(0, Ordering::Relaxed);
                        shared.device.lock().expect("device mutex poisoned").reset();
                        shared.emit(ServerEvent::Detached(peer));
                    }
                });
                if let Err(e) = spawned {
                    shared.emit(ServerEvent::Error(format!("spawn failed: {e}")));
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(e) => {
                shared.emit(ServerEvent::Error(format!("accept: {e}")));
                break;
            }
        }
    }
}

fn serve_connection(shared: &Arc<Shared>, mut stream: TcpStream, peer: SocketAddr) -> io::Result<()> {
    stream.set_nodelay(true)?;
    // The op phase is request/response, so a plain blocking read is fine here.
    stream.set_read_timeout(None)?;

    let header = OpHeader::read(&mut stream)?;
    match header.code {
        OP_REQ_DEVLIST => {
            let mut out = Vec::new();
            OpHeader::new(OP_REP_DEVLIST, 0).write(&mut out)?;
            out.extend_from_slice(&1u32.to_be_bytes()); // one exported device
            shared.device_info().encode(&mut out);
            InterfaceInfo {
                b_interface_class: 0xFF,
                b_interface_subclass: 0x00,
                b_interface_protocol: 0x00,
            }
            .encode(&mut out);
            stream.write_all(&out)?;
            shared.emit(ServerEvent::DeviceListed(peer));
            Ok(())
        }
        OP_REQ_IMPORT => {
            let busid = proto::read_str(&mut stream, 32)?;
            if busid != shared.config.busid {
                let mut out = Vec::new();
                OpHeader::new(OP_REP_IMPORT, 1).write(&mut out)?;
                stream.write_all(&out)?;
                shared.emit(ServerEvent::AttachRejected {
                    peer,
                    reason: format!("no such busid: {busid:?}"),
                });
                return Ok(());
            }
            if shared.stats.attached.swap(true, Ordering::SeqCst) {
                let mut out = Vec::new();
                OpHeader::new(OP_REP_IMPORT, 1).write(&mut out)?;
                stream.write_all(&out)?;
                shared.emit(ServerEvent::AttachRejected {
                    peer,
                    reason: "device is already attached elsewhere".into(),
                });
                return Ok(());
            }

            let mut out = Vec::new();
            OpHeader::new(OP_REP_IMPORT, 0).write(&mut out)?;
            shared.device_info().encode(&mut out);
            stream.write_all(&out)?;

            // Attaching is a fresh plug-in as far as the panel is concerned.
            shared.device.lock().expect("device mutex poisoned").reset();
            shared.emit(ServerEvent::Attached(peer));
            urb_loop(shared, stream)
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected op code 0x{other:04x}"),
        )),
    }
}

/// An interrupt IN URB the host is waiting on.
struct PendingUrb {
    seqnum: u32,
    endpoint: u32,
    length: usize,
}

struct Connection {
    writer: Mutex<TcpStream>,
    pending: Mutex<Vec<PendingUrb>>,
    devid: u32,
    open: AtomicBool,
}

impl Connection {
    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut w = self.writer.lock().expect("writer mutex poisoned");
        w.write_all(bytes)
    }
}

fn urb_loop(shared: &Arc<Shared>, stream: TcpStream) -> io::Result<()> {
    let devid = shared.device_info().devid();
    let conn = Arc::new(Connection {
        writer: Mutex::new(stream.try_clone()?),
        pending: Mutex::new(Vec::new()),
        devid,
        open: AtomicBool::new(true),
    });

    let pump = {
        let shared = shared.clone();
        let conn = conn.clone();
        std::thread::Builder::new()
            .name("usbip-pump".into())
            .spawn(move || interrupt_pump(&shared, &conn))?
    };

    let mut reader = stream;
    // A timeout lets the reader notice a stopped server even when the host is
    // idle. Read timeouts surface as WouldBlock/TimedOut depending on platform.
    reader.set_read_timeout(Some(POLL_INTERVAL))?;

    let result = loop {
        if !shared.running.load(Ordering::Relaxed) {
            break Ok(());
        }
        match read_request(&mut reader) {
            Ok(Request::Submit(submit)) => {
                if let Err(e) = handle_submit(shared, &conn, submit) {
                    break Err(e);
                }
            }
            Ok(Request::Unlink(unlink)) => {
                let found = {
                    let mut pending = conn.pending.lock().expect("pending mutex poisoned");
                    let before = pending.len();
                    pending.retain(|u| u.seqnum != unlink.unlink_seqnum);
                    shared
                        .stats
                        .urbs_pending
                        .store(pending.len() as u64, Ordering::Relaxed);
                    pending.len() != before
                };
                let status = if found { errno::ECONNRESET } else { 0 };
                shared.emit(ServerEvent::Unlink { seqnum: unlink.unlink_seqnum, found });
                if let Err(e) =
                    conn.send(&encode_ret_unlink(unlink.header.seqnum, devid, status))
                {
                    break Err(e);
                }
            }
            Err(ref e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => break Err(e),
        }
    };

    conn.open.store(false, Ordering::Relaxed);
    let _ = pump.join();
    match result {
        Err(ref e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        other => other,
    }
}

fn handle_submit(shared: &Arc<Shared>, conn: &Arc<Connection>, submit: CmdSubmit) -> io::Result<()> {
    let seqnum = submit.header.seqnum;
    let ep = submit.header.ep;
    let devid = conn.devid;

    if ep == 0 {
        let setup = SetupPacket::parse(&submit.setup);
        let result = {
            let mut device = shared.device.lock().expect("device mutex poisoned");
            device.control(&setup, &submit.data)
        };
        shared.stats.control_transfers.fetch_add(1, Ordering::Relaxed);
        let (status, data) = match result {
            ControlResult::Data(mut bytes) => {
                if !setup.is_in() {
                    bytes.clear();
                }
                // Never exceed what the host asked for.
                bytes.truncate(submit.transfer_buffer_length.max(0) as usize);
                (0, bytes)
            }
            ControlResult::Stall => {
                shared.stats.stalls.fetch_add(1, Ordering::Relaxed);
                (errno::EPIPE, Vec::new())
            }
        };
        shared.emit(ServerEvent::Control {
            seqnum,
            setup,
            out_data: submit.data,
            stalled: status != 0,
            in_data: data.clone(),
        });
        return conn.send(&encode_ret_submit(
            seqnum,
            devid,
            submit.header.direction,
            ep,
            status,
            &data,
        ));
    }

    if !submit.is_in() {
        // Interrupt/bulk OUT: the panel has no OUT endpoint today, so this
        // stalls unless a handler opts in.
        let accepted = {
            let mut device = shared.device.lock().expect("device mutex poisoned");
            device.endpoint_out(ep as u8, &submit.data)
        };
        let status = if accepted { 0 } else { errno::ESHUTDOWN };
        return conn.send(&encode_ret_submit(
            seqnum,
            devid,
            submit.header.direction,
            ep,
            status,
            &[],
        ));
    }

    let length = submit.transfer_buffer_length.max(0) as usize;
    // Complete immediately when the device already has data queued; otherwise
    // hold the URB open, which is what a NAK looks like from the host's side.
    let ready = {
        let mut device = shared.device.lock().expect("device mutex poisoned");
        device.endpoint_in(0x80 | ep as u8, length)
    };
    match ready {
        Some(data) => {
            shared.stats.interrupts.fetch_add(1, Ordering::Relaxed);
            shared.emit(ServerEvent::Interrupt { seqnum, endpoint: ep, data: data.clone() });
            conn.send(&encode_ret_submit(seqnum, devid, USBIP_DIR_IN, ep, 0, &data))
        }
        None => {
            let mut pending = conn.pending.lock().expect("pending mutex poisoned");
            pending.push(PendingUrb { seqnum, endpoint: ep, length });
            shared
                .stats
                .urbs_pending
                .store(pending.len() as u64, Ordering::Relaxed);
            Ok(())
        }
    }
}

/// Completes queued interrupt IN URBs as the device produces data.
fn interrupt_pump(shared: &Arc<Shared>, conn: &Arc<Connection>) {
    let interval = Duration::from_millis(shared.config.poll_ms.max(1));
    while conn.open.load(Ordering::Relaxed) && shared.running.load(Ordering::Relaxed) {
        std::thread::sleep(interval);

        loop {
            // The pending list stays locked across the poll. Polling the device
            // consumes an event, so releasing the lock in between would let the
            // reader thread unlink the URB underneath us and leave that event
            // with nowhere to go. Nothing else acquires these two locks nested,
            // so holding one while taking the other cannot deadlock.
            let (seqnum, endpoint, data) = {
                let mut pending = conn.pending.lock().expect("pending mutex poisoned");
                let Some(urb) = pending.first() else { break };
                let (seqnum, endpoint, length) = (urb.seqnum, urb.endpoint, urb.length);

                let data = {
                    let mut device = shared.device.lock().expect("device mutex poisoned");
                    device.endpoint_in(0x80 | endpoint as u8, length)
                };
                // Nothing to report: the URB stays queued, which the host reads
                // as a NAK.
                let Some(data) = data else { break };

                pending.remove(0);
                shared
                    .stats
                    .urbs_pending
                    .store(pending.len() as u64, Ordering::Relaxed);
                (seqnum, endpoint, data)
            };

            shared.stats.interrupts.fetch_add(1, Ordering::Relaxed);
            shared.emit(ServerEvent::Interrupt { seqnum, endpoint, data: data.clone() });
            if conn
                .send(&encode_ret_submit(
                    seqnum,
                    conn.devid,
                    USBIP_DIR_IN,
                    endpoint,
                    0,
                    &data,
                ))
                .is_err()
            {
                conn.open.store(false, Ordering::Relaxed);
                return;
            }
        }
    }
}
