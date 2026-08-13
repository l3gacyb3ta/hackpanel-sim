//! `hpctl` — a host-side HackPanel driver you can run today.
//!
//! It attaches over USB/IP from userspace, which means it works on every
//! platform, including the ones with no kernel USB/IP client. The `Panel` type
//! below is the whole driver: about a hundred lines wrapping control transfers
//! and one interrupt endpoint. That is roughly the shape of what a Stage 2
//! project starts from.

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use hackpanel_device::protocol::{Bitboard, InputKind, InputPacket, Instruction, Status};
use usbip::client::{Client, TransferError};
use usbip::usb::SetupPacket;

#[derive(Parser)]
#[command(name = "hpctl", version, about = "Talk to a HackPanel over USB/IP")]
struct Cli {
    /// Simulator address.
    #[arg(long, default_value = "127.0.0.1:3240", global = true)]
    server: SocketAddr,

    /// Bus id to import.
    #[arg(long, default_value = "1-1", global = true)]
    busid: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the devices the server exports.
    List,
    /// Attach and print what the device says about itself.
    Info,
    /// Clear the whole display.
    Clear {
        /// Fill with light instead of dark (the S bit).
        #[arg(long)]
        lit: bool,
    },
    /// Write text starting at a region.
    Text { x: u8, y: u8, text: String },
    /// Draw one spritesheet glyph.
    Sprite { x: u8, y: u8, index: u8 },
    /// Read a region back as a bitboard.
    Query { x: u8, y: u8 },
    /// Print touch events until interrupted.
    Watch,
    /// Draw a little clock face and paint wherever you touch.
    Demo,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hpctl: {e}");
            if e.kind() == io::ErrorKind::ConnectionRefused {
                eprintln!("Is the simulator running? Start it with `hackpanel-sim`.");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> io::Result<()> {
    if let Command::List = cli.command {
        for device in usbip::client::list_devices(cli.server)? {
            println!(
                "{}  {:04x}:{:04x}  {}",
                device.busid, device.id_vendor, device.id_product, device.path
            );
        }
        return Ok(());
    }

    let mut panel = Panel::attach(cli.server, &cli.busid)?;

    match &cli.command {
        Command::List => unreachable!("handled above"),
        Command::Info => {
            let info = panel.client.info().clone();
            println!("busid        {}", info.busid);
            println!("vid:pid      {:04x}:{:04x}", info.id_vendor, info.id_product);
            println!("device ver   {:04x}", info.bcd_device);
            println!("product      {}", panel.string_descriptor(2)?);
            println!("manufacturer {}", panel.string_descriptor(1)?);
            println!("serial       {}", panel.string_descriptor(3)?);
        }
        Command::Clear { lit } => panel.clear(*lit)?,
        Command::Text { x, y, text } => {
            panel.write_text(*x, *y, text)?;
        }
        Command::Sprite { x, y, index } => {
            panel.target(*x, *y)?;
            panel.sprite(*index)?;
        }
        Command::Query { x, y } => {
            panel.target(*x, *y)?;
            let board = panel.query()?;
            for row in board {
                println!(
                    "{}",
                    (0..8)
                        .map(|bit| if row & (0x80 >> bit) != 0 { '#' } else { '.' })
                        .collect::<String>()
                );
            }
        }
        Command::Watch => {
            println!("watching for touches; Ctrl-C to stop");
            loop {
                if let Some(event) = panel.poll_input(Duration::from_millis(500))? {
                    let (x, y) = event.pixel();
                    println!(
                        "{:<8} pixel ({x:>3}, {y:>3})  region ({:>2}, {:>2})",
                        event.kind.name(),
                        event.region_x,
                        event.region_y
                    );
                }
            }
        }
        Command::Demo => demo(&mut panel)?,
    }
    Ok(())
}

/// Draws a frame and a running clock, and paints regions as you touch them.
fn demo(panel: &mut Panel) -> io::Result<()> {
    println!("drawing; touch the panel to paint, Ctrl-C to stop");
    panel.clear(false)?;

    // A rule across the top and bottom, and a title. 0x19 is the horizontal
    // bar in the spritesheet's symbol range.
    let (columns, rows) = (40u8, 60u8);
    for x in 0..columns {
        panel.target(x, 0)?;
        panel.sprite(0x19)?;
        panel.target(x, rows - 1)?;
        panel.sprite(0x19)?;
    }
    panel.write_text(2, 2, "HACKPANEL")?;
    panel.write_text(2, 4, "TOUCH TO PAINT")?;

    let start = Instant::now();
    let mut last_second = u64::MAX;
    loop {
        let seconds = start.elapsed().as_secs();
        if seconds != last_second {
            last_second = seconds;
            let clock = format!("{:02}:{:02}", seconds / 60, seconds % 60);
            panel.write_text(2, 7, &clock)?;
        }

        if let Some(event) = panel.poll_input(Duration::from_millis(100))? {
            match event.kind {
                InputKind::Touch | InputKind::Drag => {
                    panel.target(event.region_x, event.region_y)?;
                    panel.fill_region(true)?;
                }
                InputKind::Release => {
                    let (x, y) = event.pixel();
                    println!("released at ({x}, {y})");
                }
            }
        }
    }
}

/// The driver: every HackPanel instruction, over USB.
struct Panel {
    client: Client,
}

impl Panel {
    fn attach(server: SocketAddr, busid: &str) -> io::Result<Self> {
        let client = Client::attach(server, busid)?;
        Ok(Panel { client })
    }

    /// Device -> host: the reply is the status byte followed by any payload.
    fn command(&mut self, instruction: Instruction, data_byte: u8, extra: u16) -> io::Result<Vec<u8>> {
        let setup = SetupPacket {
            bm_request_type: 0xC0,
            b_request: instruction.request(),
            w_value: data_byte as u16,
            w_index: 0,
            w_length: 1 + extra,
        };
        let reply = self.client.control(setup, &[]).and_then(|r| match r {
            Ok(bytes) => Ok(bytes),
            Err(e) => Err(transfer_error(e)),
        })?;
        match reply.first() {
            Some(0x00) => Ok(reply[1..].to_vec()),
            Some(code) => Err(status_error(*code, instruction)),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} returned nothing", instruction.name()),
            )),
        }
    }

    fn clear(&mut self, lit: bool) -> io::Result<()> {
        self.command(Instruction::Clear, if lit { 0x80 } else { 0x00 }, 0)?;
        Ok(())
    }

    /// Point the next region command at (x, y).
    fn target(&mut self, x: u8, y: u8) -> io::Result<()> {
        self.command(Instruction::SetRegionX, x, 0)?;
        self.command(Instruction::SetRegionY, y, 0)?;
        Ok(())
    }

    fn sprite(&mut self, index: u8) -> io::Result<()> {
        self.command(Instruction::SetRegionSpritesheet, index, 0)?;
        Ok(())
    }

    fn fill_region(&mut self, lit: bool) -> io::Result<()> {
        self.command(Instruction::ClearRegion, if lit { 0x80 } else { 0x00 }, 0)?;
        Ok(())
    }

    fn query(&mut self) -> io::Result<Bitboard> {
        let payload = self.command(Instruction::QueryRegion, 0, 8)?;
        let mut board = [0u8; 8];
        if payload.len() != 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected 8 bytes of bitboard, got {}", payload.len()),
            ));
        }
        board.copy_from_slice(&payload);
        Ok(board)
    }

    /// Host -> device: the 8 bitboard bytes ride in the data stage.
    #[allow(dead_code)]
    fn set_bitboard(&mut self, board: &Bitboard) -> io::Result<()> {
        let setup = SetupPacket {
            bm_request_type: 0x40,
            b_request: Instruction::SetRegionBitboard.request(),
            w_value: 0,
            w_index: 0,
            w_length: board.len() as u16,
        };
        self.client
            .control(setup, board)
            .and_then(|r| r.map_err(transfer_error))?;
        Ok(())
    }

    fn write_text(&mut self, x: u8, y: u8, text: &str) -> io::Result<()> {
        for (offset, ch) in text.chars().enumerate() {
            let Some(column) = x.checked_add(offset as u8) else { break };
            self.target(column, y)?;
            // Index 0x20..0x7E of the spritesheet is ASCII itself.
            self.sprite(if ch.is_ascii() { ch as u8 } else { b'?' })?;
        }
        Ok(())
    }

    fn poll_input(&mut self, timeout: Duration) -> io::Result<Option<InputPacket>> {
        let Some(result) = self.client.interrupt_in(0x81, 8, timeout)? else {
            return Ok(None);
        };
        let bytes = result.map_err(transfer_error)?;
        Ok(InputPacket::decode(&bytes))
    }

    fn string_descriptor(&mut self, index: u8) -> io::Result<String> {
        let setup = SetupPacket {
            bm_request_type: 0x80,
            b_request: usbip::usb::request::GET_DESCRIPTOR,
            w_value: 0x0300 | index as u16,
            w_index: 0x0409,
            w_length: 255,
        };
        let bytes = self
            .client
            .control(setup, &[])
            .and_then(|r| r.map_err(transfer_error))?;
        Ok(bytes
            .get(2..)
            .unwrap_or_default()
            .chunks_exact(2)
            .filter_map(|c| char::from_u32(u16::from_le_bytes([c[0], c[1]]) as u32))
            .collect())
    }
}

fn transfer_error(e: TransferError) -> io::Error {
    io::Error::other(e.to_string())
}

/// Turn a HackPanel status code into something worth reading.
fn status_error(code: u8, instruction: Instruction) -> io::Error {
    let meaning = match code {
        c if c == Status::MissingField.code() => {
            "missing required field — set the target region with SET_REGION_X and SET_REGION_Y first"
        }
        c if c == Status::OutOfBounds.code() => "out of bounds — that region is off the display",
        _ => "undefined error",
    };
    io::Error::other(format!(
        "{} failed: 0x{code:02X}, {meaning}",
        instruction.name()
    ))
}

/// Keeps the spritesheet import honest: `hpctl sprite` indexes are the same
/// numbers the simulator shows in its spritesheet window.
#[cfg(test)]
mod tests {
    use hackpanel_device::spritesheet;

    #[test]
    fn ascii_indices_map_to_ascii_glyphs() {
        assert_eq!(spritesheet::sprite(b'A'), spritesheet::sprite(0x41));
        assert_ne!(spritesheet::sprite(b'A'), spritesheet::sprite(b'B'));
    }
}
