//! End-to-end check: attach to our own USB/IP server and drive the panel over
//! real USB transfers.
//!
//! This exercises the whole stack — TCP framing, URB handling, enumeration,
//! every instruction, the error paths and the interrupt endpoint — without
//! needing a kernel client, so it runs the same on Linux, macOS and Windows.

use std::net::SocketAddr;
use std::time::Duration;

use hackpanel_device::protocol::{InputKind, InputPacket, Instruction, Status, BITBOARD_LEN};
use hackpanel_device::spritesheet;
use usbip::client::{Client, TransferError};
use usbip::descriptors::{DESC_BOS, DESC_CONFIGURATION, DESC_DEVICE, DESC_STRING};
use usbip::usb::{request, SetupPacket};

use crate::hostsetup::display_addr;
use crate::sim::Sim;

struct Checks {
    passed: usize,
    failed: Vec<String>,
}

impl Checks {
    fn check(&mut self, name: &str, ok: bool, detail: impl FnOnce() -> String) {
        if ok {
            self.passed += 1;
            println!("  ok    {name}");
        } else {
            let detail = detail();
            println!("  FAIL  {name}: {detail}");
            self.failed.push(format!("{name}: {detail}"));
        }
    }
}

/// Returns true when every check passed.
pub fn run(sim: &Sim) -> bool {
    let Some(server) = sim.server() else {
        println!("selftest: the USB/IP server is not running (did you pass --no-listen?)");
        return false;
    };
    let addr = server.local_addr();
    println!("selftest: connecting to {}", display_addr(addr));

    let mut checks = Checks { passed: 0, failed: Vec::new() };
    if let Err(e) = exercise(sim, addr, &mut checks) {
        println!("  FAIL  transport: {e}");
        checks.failed.push(format!("transport: {e}"));
    }

    println!();
    if checks.failed.is_empty() {
        println!("selftest: {} checks passed", checks.passed);
        true
    } else {
        println!(
            "selftest: {} passed, {} FAILED",
            checks.passed,
            checks.failed.len()
        );
        false
    }
}

fn exercise(sim: &Sim, addr: SocketAddr, checks: &mut Checks) -> std::io::Result<()> {
    let devices = usbip::client::list_devices(addr)?;
    checks.check(
        "devlist exports one device",
        devices.len() == 1,
        || format!("got {} devices", devices.len()),
    );

    let mut client = Client::attach(addr, &sim.config.busid)?;

    // ---- enumeration ----
    let device = get_descriptor(&mut client, DESC_DEVICE, 0, 18)?.expect("device descriptor");
    checks.check("device descriptor is 18 bytes", device.len() == 18, || {
        format!("got {}", device.len())
    });
    let vid = u16::from_le_bytes([device[8], device[9]]);
    let pid = u16::from_le_bytes([device[10], device[11]]);
    checks.check(
        "device descriptor carries the configured ids",
        vid == sim.config.vid && pid == sim.config.pid,
        || format!("got {vid:04x}:{pid:04x}"),
    );
    checks.check(
        "bcdUSB is 2.1 so the BOS descriptor is legal",
        u16::from_le_bytes([device[2], device[3]]) == 0x0210,
        || format!("got 0x{:04x}", u16::from_le_bytes([device[2], device[3]])),
    );

    let config = get_descriptor(&mut client, DESC_CONFIGURATION, 0, 64)?.expect("configuration");
    checks.check(
        "configuration declares one interrupt IN endpoint",
        config.len() == 25 && config[20] == 0x81 && config[21] == 0x03,
        || format!("got {:02X?}", config),
    );

    let product = get_descriptor(&mut client, DESC_STRING, 2, 255)?.expect("product string");
    let name: String = product[2..]
        .chunks_exact(2)
        .filter_map(|c| char::from_u32(u16::from_le_bytes([c[0], c[1]]) as u32))
        .collect();
    checks.check("product string reads back", name == "HackPanel", || name.clone());

    let bos = get_descriptor(&mut client, DESC_BOS, 0, 255)?.expect("BOS descriptor");
    checks.check("BOS descriptor is present", bos.len() == 33, || {
        format!("got {} bytes", bos.len())
    });

    let vendor_code = { sim.device.lock().expect("device mutex poisoned").spec.ms_os_vendor_code };
    let ms_os = client
        .control(
            SetupPacket {
                bm_request_type: 0xC0,
                b_request: vendor_code,
                w_value: 0,
                w_index: 0x0007,
                w_length: 512,
            },
            &[],
        )?
        .map_err(to_io)?;
    checks.check(
        "Windows can fetch the MS OS 2.0 descriptor set (WinUSB binding)",
        ms_os.windows(6).any(|w| w == b"WINUSB"),
        || format!("{} bytes, no compatible id", ms_os.len()),
    );

    let setup = SetupPacket {
        bm_request_type: 0x00,
        b_request: request::SET_CONFIGURATION,
        w_value: 1,
        w_index: 0,
        w_length: 0,
    };
    checks.check(
        "SET_CONFIGURATION is accepted",
        client.control(setup, &[])?.is_ok(),
        || "stalled".into(),
    );

    // ---- the HackPanel instruction set ----
    checks.check(
        "CLEAR with S=1 lights the whole display",
        status_of(&mut client, Instruction::Clear, 0x80)? == Status::Ok.code()
            && lit_pixels(sim) == (sim.config.width * sim.config.height),
        || format!("{} pixels lit", lit_pixels(sim)),
    );
    checks.check(
        "CLEAR with S=0 darkens it again",
        status_of(&mut client, Instruction::Clear, 0x00)? == Status::Ok.code()
            && lit_pixels(sim) == 0,
        || format!("{} pixels lit", lit_pixels(sim)),
    );

    checks.check(
        "region commands before SET_REGION_X/Y report 0x81",
        status_of(&mut client, Instruction::QueryRegion, 0)? == Status::MissingField.code(),
        || "expected missing-field".into(),
    );
    checks.check(
        "an out-of-range coordinate reports 0x82",
        status_of(&mut client, Instruction::SetRegionX, 250)? == Status::OutOfBounds.code(),
        || "expected out-of-bounds".into(),
    );

    assert_ok(checks, "SET_REGION_X 3", status_of(&mut client, Instruction::SetRegionX, 3)?);
    assert_ok(checks, "SET_REGION_Y 5", status_of(&mut client, Instruction::SetRegionY, 5)?);

    let board = [0x81u8, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81];
    let written = client.control(
        SetupPacket {
            bm_request_type: 0x40,
            b_request: Instruction::SetRegionBitboard.request(),
            w_value: 0,
            w_index: 0,
            w_length: BITBOARD_LEN as u16,
        },
        &board,
    )?;
    checks.check("SET_REGION_BITBOARD accepts 8 bytes", written.is_ok(), || {
        "stalled".into()
    });

    let queried = client
        .control(
            SetupPacket {
                bm_request_type: 0xC0,
                b_request: Instruction::QueryRegion.request(),
                w_value: 0,
                w_index: 0,
                w_length: 1 + BITBOARD_LEN as u16,
            },
            &[],
        )?
        .map_err(to_io)?;
    checks.check(
        "QUERY_REGION returns status then the bitboard just written",
        queried.len() == 9 && queried[0] == Status::Ok.code() && queried[1..] == board,
        || format!("got {queried:02X?}"),
    );

    assert_ok(
        checks,
        "SET_REGION_SPRITESHEET 'A'",
        status_of(&mut client, Instruction::SetRegionSpritesheet, b'A')?,
    );
    let sprite_landed = {
        let panel = sim.panel.lock().expect("panel mutex poisoned");
        panel.framebuffer().region(3, 5) == spritesheet::sprite(b'A')
    };
    checks.check("the glyph reached the framebuffer", sprite_landed, || {
        "region does not match the spritesheet".into()
    });

    assert_ok(
        checks,
        "CLEAR_REGION",
        status_of(&mut client, Instruction::ClearRegion, 0x00)?,
    );

    // A failing host -> device transfer must stall, and the code must survive.
    let stalled = client.control(
        SetupPacket {
            bm_request_type: 0x40,
            b_request: Instruction::SetRegionBitboard.request(),
            w_value: 0,
            w_index: 0,
            w_length: 3,
        },
        &[1, 2, 3],
    )?;
    checks.check(
        "a short bitboard stalls the endpoint",
        stalled == Err(TransferError(usbip::proto::errno::EPIPE)),
        || format!("got {stalled:?}"),
    );
    checks.check(
        "GET_STATUS still reports 0x81 afterwards",
        status_of(&mut client, Instruction::GetStatus, 0)? == Status::MissingField.code(),
        || "expected missing-field".into(),
    );

    // ---- the interrupt endpoint ----
    sim.inject_input(InputPacket::from_pixel(InputKind::Touch, 17, 42));
    let packet = client
        .interrupt_in(0x81, 8, Duration::from_secs(3))?
        .transpose()
        .map_err(to_io)?;
    let decoded = packet.as_deref().and_then(InputPacket::decode);
    checks.check(
        "an injected touch arrives on the interrupt endpoint",
        decoded.map(|p| (p.kind, p.pixel())) == Some((InputKind::Touch, (17, 42))),
        || format!("got {packet:02X?}"),
    );

    let silent = client.interrupt_in(0x81, 8, Duration::from_millis(300))?;
    checks.check(
        "an idle device leaves the URB parked instead of answering",
        silent.is_none(),
        || format!("got {silent:?}"),
    );

    Ok(())
}

fn assert_ok(checks: &mut Checks, name: &str, status: u8) {
    checks.check(name, status == Status::Ok.code(), || {
        format!("status 0x{status:02X}")
    });
}

/// Send an instruction as a device -> host transfer and return its status byte.
fn status_of(
    client: &mut Client,
    instruction: Instruction,
    data_byte: u8,
) -> std::io::Result<u8> {
    let setup = SetupPacket {
        bm_request_type: 0xC0,
        b_request: instruction.request(),
        w_value: data_byte as u16,
        w_index: 0,
        w_length: 1,
    };
    Ok(client
        .control(setup, &[])?
        .map_err(to_io)?
        .first()
        .copied()
        .unwrap_or(0xFF))
}

fn get_descriptor(
    client: &mut Client,
    descriptor_type: u8,
    index: u8,
    length: u16,
) -> std::io::Result<Option<Vec<u8>>> {
    let setup = SetupPacket {
        bm_request_type: 0x80,
        b_request: request::GET_DESCRIPTOR,
        w_value: ((descriptor_type as u16) << 8) | index as u16,
        w_index: 0,
        w_length: length,
    };
    Ok(client.control(setup, &[])?.ok())
}

fn lit_pixels(sim: &Sim) -> u32 {
    sim.panel
        .lock()
        .expect("panel mutex poisoned")
        .framebuffer()
        .lit_count()
}

fn to_io(e: TransferError) -> std::io::Error {
    std::io::Error::other(e.to_string())
}
