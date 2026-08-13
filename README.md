# HackPanel simulator

A simulated Hack Club HackPanel — a 1-bit touch display that speaks a small
vendor USB protocol — exported over **USB/IP**, so a driver on your machine can
bind it as though you had plugged one in.

It exists so you can write a driver before the hardware does.

```bash
cargo run                    # the simulator
cargo run --bin hpctl demo   # a host program driving it
```

## What is in here

| Crate | What it is |
|---|---|
| `crates/hackpanel-device` | The device: framebuffer, instruction decoding, spritesheet, touch reporting. No I/O, no USB. |
| `crates/usbip` | A device-side USB/IP server and a minimal USB device model, in safe `std` Rust with no C dependencies. Also a userspace *client*. |
| `crates/hackpanel-sim` | The simulator binary (`pixels` for the panel, `egui` for everything else) and `hpctl`, a host-side driver. |

The protocol is documented in [docs/PROTOCOL.md](docs/PROTOCOL.md); attaching
from each OS is in [docs/HOST-SETUP.md](docs/HOST-SETUP.md).

## Running it

The window shows the panel at its true pixel size, scaled with nearest-neighbour
so it looks like a 1-bit display and not a blurry photo of one. Click and drag on
it to generate touch events. Everything else is a floating window:

* **HackPanel** — server state, USB identity, and the attach commands for the OS
  you are on, with copy buttons
* **Transfer log** — every control transfer and INPUT packet, decoded, filterable
* **Inspector** — the target region, lit-pixel count, region grid overlay,
  palette, screenshots
* **Send command** — issue any instruction by hand, including an 8x8 bitboard
  editor, and see the status code that comes back
* **Spritesheet** — all 256 glyphs with their indices; click one to draw it
* **Touch** — inject touch, drag and release events at exact coordinates

`F1` opens all of them, `Escape` closes them, `g` toggles the region grid.

Useful flags:

```
--listen 0.0.0.0:3240     accept clients from a VM or another machine
--width / --height        a different panel size (rounded to whole 8x8 regions)
--scale 3                 open the window at 3x
--headless                no window; log to stdout. Good over SSH or in CI
--selftest                attach to ourselves, exercise the protocol, exit
--print-udev-rule         the Linux rule that makes the device usable non-root
```

## Checking it works

`--selftest` attaches to the running server as a USB/IP client and drives the
whole stack — enumeration, every instruction, the error paths, the interrupt
endpoint — then reports:

```
$ cargo run -- --selftest
selftest: connecting to 127.0.0.1
  ok    devlist exports one device
  ok    device descriptor is 18 bytes
  ...
  ok    an idle device leaves the URB parked instead of answering

selftest: 24 checks passed
```

It needs no kernel client, so it is the same check on every platform.

```bash
cargo test --workspace
```

## Attaching

Short version, on Linux:

```bash
sudo modprobe vhci-hcd
sudo usbip attach -r 127.0.0.1 -b 1-1
```

Windows needs [usbip-win2](https://github.com/vadimgrn/usbip-win2) and then
binds WinUSB by itself — the device ships MS OS 2.0 descriptors, so there is no
.inf file and no Zadig. macOS has no kernel USB/IP client at all; use `hpctl`,
or point a Linux VM at the simulator. [docs/HOST-SETUP.md](docs/HOST-SETUP.md)
has the details, including the udev rule you will otherwise trip over.

## Writing a driver against it

`hpctl` is a working one, in about a hundred lines
([crates/hackpanel-sim/src/bin/hpctl.rs](crates/hackpanel-sim/src/bin/hpctl.rs)).

```bash
hpctl list                 # what the server exports
hpctl info                 # attach and read the descriptors back
hpctl text 2 3 "HELLO"     # draw
hpctl query 2 3            # read a region back as a bitboard
hpctl watch                # print touches as they happen
hpctl demo                 # a clock, and paint-on-touch
```

Once attached over `vhci-hcd` or usbip-win2 the device is an ordinary USB
device, so libusb, WinUSB, a Linux kernel module, or anything else that can do
control and interrupt transfers will work against it unchanged.

## Nix

```bash
nix develop      # toolchain, plus the graphics libraries wgpu dlopens
nix run          # build and run the simulator
```

There is an `.envrc` for direnv users.

## Notes on the implementation

* **One device model, three front ends.** `HackPanel` takes decoded commands and
  returns status codes. The USB/IP endpoint, `hpctl` and the UI's command sender
  all go through it, so they cannot drift apart.
* **No async runtime.** The server is threads and blocking sockets: an accept
  loop, a reader per connection, and a pump that completes interrupt URBs when
  the device finally has something to say. An unanswered URB is exactly what a
  NAK looks like to the host.
* **The pixel path is exact.** The framebuffer is 1 bit per pixel, expanded to
  RGBA with no filtering, and the surface is configured without sRGB conversion
  where the platform allows it, so the bytes on screen are the palette colours.
