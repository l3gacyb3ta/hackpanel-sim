//! Command line and runtime configuration.

use std::net::SocketAddr;

use clap::Parser;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "hackpanel-sim",
    version,
    about = "Simulates a Hack Club HackPanel and exports it over USB/IP",
    long_about = "Simulates a Hack Club HackPanel: a 1-bit touch display that speaks a small \
                  vendor protocol over USB. The simulated device is exported over USB/IP, so a \
                  driver on this machine (or another one) can bind it as if it were plugged in."
)]
pub struct Cli {
    /// Display width in pixels; rounded up to a multiple of 8.
    #[arg(long, default_value_t = 320)]
    pub width: u32,

    /// Display height in pixels; rounded up to a multiple of 8.
    #[arg(long, default_value_t = 480)]
    pub height: u32,

    /// Initial zoom of the panel window.
    #[arg(long, default_value_t = 2)]
    pub scale: u32,

    /// Address to serve USB/IP on. Use 0.0.0.0:3240 to accept clients from a VM
    /// or another machine.
    #[arg(long, default_value = "127.0.0.1:3240")]
    pub listen: SocketAddr,

    /// Bus id clients pass to `usbip attach -b`.
    #[arg(long, default_value = "1-1")]
    pub busid: String,

    /// USB vendor id.
    #[arg(long, value_parser = parse_u16, default_value = "0x1209")]
    pub vid: u16,

    /// USB product id.
    #[arg(long, value_parser = parse_u16, default_value = "0xC0DE")]
    pub pid: u16,

    /// USB serial number string.
    #[arg(long, default_value = "HACKPANEL-0001")]
    pub serial: String,

    /// How often, in milliseconds, a parked interrupt URB is re-checked.
    #[arg(long, default_value_t = 4)]
    pub poll_ms: u64,

    /// Do not start the USB/IP server at launch; start it from the UI instead.
    #[arg(long)]
    pub no_listen: bool,

    /// Run without a window. Useful over SSH, in CI, or on a build server.
    #[arg(long)]
    pub headless: bool,

    /// Attach to our own server and exercise the protocol end to end, then exit.
    #[arg(long)]
    pub selftest: bool,

    /// Print the Linux udev rule that gives your user access to the panel, then exit.
    #[arg(long)]
    pub print_udev_rule: bool,

    /// Write that udev rule to /etc/udev/rules.d and reload udev. Needs root.
    #[arg(long)]
    pub install_udev_rule: bool,
}

/// Accepts `0x1209`, `1209` (hex, as USB ids are always written) and `4617d`.
fn parse_u16(raw: &str) -> Result<u16, String> {
    let text = raw.trim();
    let parsed = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16)
    } else if let Some(dec) = text.strip_suffix('d') {
        dec.parse::<u16>()
    } else {
        u16::from_str_radix(text, 16)
    };
    parsed.map_err(|e| format!("{raw:?} is not a USB id: {e}"))
}

/// Runtime configuration. Starts as the CLI values; the UI can change some of it.
#[derive(Debug, Clone)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
    pub listen: SocketAddr,
    pub busid: String,
    pub vid: u16,
    pub pid: u16,
    pub serial: String,
    pub poll_ms: u64,
}

impl From<&Cli> for Config {
    fn from(cli: &Cli) -> Self {
        Config {
            width: cli.width.max(8),
            height: cli.height.max(8),
            scale: cli.scale.clamp(1, 8),
            listen: cli.listen,
            busid: cli.busid.clone(),
            vid: cli.vid,
            pid: cli.pid,
            serial: cli.serial.clone(),
            poll_ms: cli.poll_ms.clamp(1, 1000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_ids_parse_as_hex_by_default() {
        assert_eq!(parse_u16("0x1209").unwrap(), 0x1209);
        assert_eq!(parse_u16("1209").unwrap(), 0x1209);
        assert_eq!(parse_u16("c0de").unwrap(), 0xC0DE);
        assert_eq!(parse_u16("4617d").unwrap(), 4617);
        assert!(parse_u16("nope").is_err());
    }

    #[test]
    fn config_clamps_hostile_values() {
        let cli = Cli::parse_from(["hackpanel-sim", "--scale", "99", "--poll-ms", "0"]);
        let config = Config::from(&cli);
        assert_eq!(config.scale, 8);
        assert_eq!(config.poll_ms, 1);
    }

    #[test]
    fn defaults_match_the_documented_panel() {
        let cli = Cli::parse_from(["hackpanel-sim"]);
        let config = Config::from(&cli);
        assert_eq!((config.width, config.height), (320, 480));
        assert_eq!(config.listen.port(), 3240);
    }
}
