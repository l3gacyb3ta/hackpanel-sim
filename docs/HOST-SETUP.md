# Attaching to the simulator

The simulator is a USB/IP **server**: it speaks the same TCP protocol a real
`usbipd` speaks, so anything that can attach a remote USB device can attach the
HackPanel. What differs per platform is the client half.

The simulator itself builds and runs on Linux, macOS and Windows. So does
`hpctl`. Only the *kernel* attach path is platform-dependent.

| Platform | Kernel attach (device appears in the OS) | Userspace (`hpctl`, `usbip::client`) |
|---|---|---|
| Linux | yes, `vhci-hcd` is in the mainline kernel | yes |
| Windows | yes, with [usbip-win2](https://github.com/vadimgrn/usbip-win2) | yes |
| macOS | no client exists | yes |
| Anything else Rust targets | depends | yes |

The simulator's **HackPanel** window has an "Attach from ..." section that
prints these commands for the machine you are on, with copy buttons.

## Linux

```bash
sudo modprobe vhci-hcd
usbip list -r 127.0.0.1
sudo usbip attach -r 127.0.0.1 -b 1-1
```

`lsusb` should now show `1209:c0de Hack Club HackPanel`, and `dmesg | tail` will
show it enumerating. To unplug it:

```bash
sudo usbip detach -p 0
```

### udev

Without a rule the device node belongs to root, and a driver run as your user
fails on its first transfer with `EACCES`. This is the single most common wall
people hit.

```bash
hackpanel-sim --print-udev-rule            # look at it first
sudo hackpanel-sim --install-udev-rule     # write it and reload udev
```

The rule tags the device with `uaccess`, which hands it to whoever is logged in
at the seat:

```
SUBSYSTEM=="usb", ATTR{idVendor}=="1209", ATTR{idProduct}=="c0de", MODE="0660", TAG+="uaccess"
```

Re-attach the device after installing the rule — udev only applies rules when a
device appears.

## Windows

Install [usbip-win2](https://github.com/vadimgrn/usbip-win2) once, then:

```
usbip.exe list -r 127.0.0.1
usbip.exe attach -r 127.0.0.1 -b 1-1
```

The device's MS OS 2.0 descriptors make Windows bind WinUSB on its own, so
libusb and WinUSB programs can open it without an .inf file and without Zadig.

## macOS

There is no kernel USB/IP client for macOS, so nothing will show up in System
Information. Two options:

**Talk to it from userspace.** `hpctl` and the `usbip::client` module perform
real USB control and interrupt transfers over the wire protocol. Everything
about the device is the same — descriptors, setup packets, status codes, STALLs,
NAKs — except that the transfers originate in your process instead of the
kernel. That is enough to write and debug a driver's logic.

```bash
hpctl demo
hpctl watch
```

**Run a Linux VM** for the kernel-side experience. Start the simulator with
`--listen 0.0.0.0:3240` so the VM can reach it, then attach from inside the VM
with the host's address. UTM, Lima, Docker Desktop's VM and OrbStack all work;
whatever gives you a real kernel.

## From another machine

```bash
hackpanel-sim --listen 0.0.0.0:3240
```

Then attach with this machine's address instead of `127.0.0.1`. USB/IP has no
authentication and no encryption — anything that can reach the port can drive
the panel and read what is on it, so keep it to a network you trust.

## Ports and multiple panels

Port 3240 is the USB/IP default. Run several simulators at once by giving each
its own port and bus id:

```bash
hackpanel-sim --listen 127.0.0.1:3240 --busid 1-1
hackpanel-sim --listen 127.0.0.1:3241 --busid 1-2 --pid c0df
```

Only one client may attach at a time — a second attach is refused, exactly as a
real device that is already claimed would be.
