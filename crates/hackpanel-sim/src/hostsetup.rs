//! Per-OS instructions for attaching to the simulator, and the udev rule that
//! makes the panel usable without root on Linux.

use std::net::SocketAddr;

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Linux,
    Windows,
    MacOs,
    Other,
}

impl HostOs {
    pub fn detect() -> Self {
        match std::env::consts::OS {
            "linux" => HostOs::Linux,
            "windows" => HostOs::Windows,
            "macos" => HostOs::MacOs,
            _ => HostOs::Other,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            HostOs::Linux => "Linux",
            HostOs::Windows => "Windows",
            HostOs::MacOs => "macOS",
            HostOs::Other => std::env::consts::OS,
        }
    }
}

/// Path of the udev rule this tool writes.
pub const UDEV_RULE_PATH: &str = "/etc/udev/rules.d/70-hackpanel.rules";

/// A udev rule granting the logged-in user read/write access to the panel.
///
/// Without it the device node is root-only, and a driver run as your user gets
/// `EACCES` from the very first transfer — the single most common wall people
/// hit on Linux.
pub fn udev_rule(vid: u16, pid: u16) -> String {
    format!(
        r#"# Hack Club HackPanel (also matches the simulator over USB/IP).
# Installed by hackpanel-sim --install-udev-rule
SUBSYSTEM=="usb", ATTR{{idVendor}}=="{vid:04x}", ATTR{{idProduct}}=="{pid:04x}", MODE="0660", TAG+="uaccess"
"#
    )
}

/// Write the rule and reload udev. Linux only, needs root.
pub fn install_udev_rule(vid: u16, pid: u16) -> Result<String, String> {
    if HostOs::detect() != HostOs::Linux {
        return Err(format!(
            "udev is Linux-only; nothing to install on {}",
            HostOs::detect().name()
        ));
    }
    std::fs::write(UDEV_RULE_PATH, udev_rule(vid, pid))
        .map_err(|e| format!("could not write {UDEV_RULE_PATH}: {e} (try again as root)"))?;

    let mut notes = vec![format!("wrote {UDEV_RULE_PATH}")];
    match std::process::Command::new("udevadm")
        .args(["control", "--reload-rules"])
        .status()
    {
        Ok(status) if status.success() => notes.push("reloaded udev rules".into()),
        Ok(status) => notes.push(format!("udevadm exited with {status}; reload it yourself")),
        Err(e) => notes.push(format!("could not run udevadm ({e}); reload it yourself")),
    }
    Ok(notes.join("; "))
}

/// The commands to attach from this machine, in the order to run them.
pub fn attach_steps(config: &Config, os: HostOs) -> Vec<Step> {
    let addr = display_addr(config.listen);
    let busid = &config.busid;
    match os {
        HostOs::Linux => vec![
            Step::note("The client half lives in the kernel; load it once per boot."),
            Step::command("sudo modprobe vhci-hcd"),
            Step::command(format!("usbip list -r {addr}")),
            Step::command(format!("sudo usbip attach -r {addr} -b {busid}")),
            Step::note("Check it landed with `lsusb` or `dmesg | tail`."),
            Step::command("sudo usbip detach -p 0"),
        ],
        HostOs::Windows => vec![
            Step::note("Install the USB/IP client once: https://github.com/vadimgrn/usbip-win2"),
            Step::command(format!("usbip.exe list -r {addr}")),
            Step::command(format!("usbip.exe attach -r {addr} -b {busid}")),
            Step::note(
                "The device binds WinUSB automatically thanks to its MS OS 2.0 descriptors, \
                 so libusb and WinUSB apps can open it with no .inf file.",
            ),
        ],
        HostOs::MacOs => vec![
            Step::note(
                "macOS has no kernel USB/IP client, so nothing will appear in System \
                 Information. Talk to the simulator from userspace instead:",
            ),
            Step::command(format!("hpctl --server {addr} demo")),
            Step::note(
                "`usbip::client::Client` performs real USB control and interrupt transfers \
                 over the same wire protocol, which is enough to write and test a driver's \
                 logic here before moving it into a kernel module on Linux.",
            ),
            Step::note(
                "For the kernel-side experience, run a Linux VM and point it at this host's \
                 address — start the simulator with --listen 0.0.0.0:3240.",
            ),
        ],
        HostOs::Other => vec![
            Step::note(
                "No USB/IP client is known for this platform. The userspace client works \
                 anywhere Rust does:",
            ),
            Step::command(format!("hpctl --server {addr} demo")),
        ],
    }
}

#[derive(Debug, Clone)]
pub enum Step {
    /// A shell command the user can copy.
    Command(String),
    /// Prose.
    Note(String),
}

impl Step {
    fn command(s: impl Into<String>) -> Self {
        Step::Command(s.into())
    }

    fn note(s: impl Into<String>) -> Self {
        Step::Note(s.into())
    }
}

/// `usbip` wants a bare host, and a wildcard bind is not a connectable address.
pub fn display_addr(addr: SocketAddr) -> String {
    let host = if addr.ip().is_unspecified() {
        "127.0.0.1".to_string()
    } else {
        addr.ip().to_string()
    };
    if addr.port() == 3240 {
        host
    } else {
        format!("{host}:{}", addr.port())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn config() -> Config {
        Config::from(&crate::config::Cli::parse_from(["hackpanel-sim"]))
    }

    #[test]
    fn udev_rule_matches_the_configured_ids() {
        let rule = udev_rule(0x1209, 0xC0DE);
        assert!(rule.contains(r#"ATTR{idVendor}=="1209""#));
        assert!(rule.contains(r#"ATTR{idProduct}=="c0de""#));
        assert!(rule.contains("uaccess"));
    }

    #[test]
    fn wildcard_binds_are_shown_as_loopback() {
        assert_eq!(display_addr("0.0.0.0:3240".parse().unwrap()), "127.0.0.1");
        assert_eq!(display_addr("127.0.0.1:3240".parse().unwrap()), "127.0.0.1");
        // A non-default port has to be spelled out.
        assert_eq!(display_addr("10.0.0.5:9000".parse().unwrap()), "10.0.0.5:9000");
    }

    #[test]
    fn every_platform_has_a_path_to_the_device() {
        for os in [HostOs::Linux, HostOs::Windows, HostOs::MacOs, HostOs::Other] {
            let steps = attach_steps(&config(), os);
            assert!(
                steps.iter().any(|s| matches!(s, Step::Command(_))),
                "{} has no runnable command",
                os.name()
            );
        }
    }
}
