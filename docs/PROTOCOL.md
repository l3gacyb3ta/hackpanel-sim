# HackPanel protocol

The HackPanel is a 1-bit touch display. The host draws by writing 8x8 *regions*;
the panel reports touches on an interrupt endpoint.

This document is the implementation reference for the simulator. Where the
design document leaves something open, the choice made here is called out as a
**convention** — those are the parts most likely to move before hardware exists.

## The device

| | |
|---|---|
| Vendor / product id | `0x1209:0xC0DE` (configurable) |
| USB version | 2.1 (needed for the BOS descriptor) |
| Speed | full speed |
| Class | vendor specific, per interface |
| Endpoints | EP0 control, EP1 IN interrupt (8-byte packets, `bInterval` 8) |
| Display | 320 x 480 pixels = 40 x 60 regions (configurable) |

Windows binds WinUSB to the device automatically: the BOS descriptor carries an
MS OS 2.0 platform capability, and the descriptor set it points at declares the
`WINUSB` compatible id plus a `DeviceInterfaceGUIDs` registry property. No .inf
file, no Zadig.

## Addressing

The display is a grid of 8x8 regions. Every drawing instruction acts on the
region selected by `SET_REGION_X` and `SET_REGION_Y`, both 8-bit — hence the
256-region-per-axis ceiling.

A **bitboard** is 8 bytes, one per row, top to bottom. Within a row, **bit 7 is
the leftmost pixel** and bit 0 the rightmost. A set bit is lit.

```
byte 0:  b7 b6 b5 b4 b3 b2 b1 b0     <- top row, b7 at the left
byte 1:  ...
byte 7:                              <- bottom row
```

## Host -> device: control transfers

The instruction number lives in the low nibble of `bRequest`, with bit 7 always
set so a HackPanel command can never collide with a Standard Device Request. The
data byte the tables call `D7:D0` is the **low byte of `wValue`**.

```
bmRequestType: 0xC0 (device -> host)  or  0x40 (host -> device)
bRequest:      1 0 0 0 | INST3 INST2 INST1 INST0
wValue:        0x00 | D7:D0
wIndex:        0
```

| Instruction | `bRequest` | Data byte | Data stage |
|---|---|---|---|
| `CLEAR` | `0x81` | `S` in D7 | — |
| `SET_REGION_X` | `0x82` | x | — |
| `SET_REGION_Y` | `0x83` | y | — |
| `SET_REGION_BITBOARD` | `0x84` | — | 8 bytes, host -> device |
| `SET_REGION_SPRITESHEET` | `0x85` | sprite index | — |
| `QUERY_REGION` | `0x86` | — | 8 bytes, device -> host |
| `CLEAR_REGION` | `0x87` | `S` in D7 | — |
| `GET_STATUS` | `0x8F` | — | — (**simulator extension**) |

`S` is the fill colour: 0 dark, 1 light.

### Status codes

| Code | Meaning | When |
|---|---|---|
| `0x00` | ok | |
| `0x80` | undefined error | unassigned instruction number |
| `0x81` | missing required field | a region instruction before both coordinates were set, or `SET_REGION_BITBOARD` with a data stage that is not exactly 8 bytes |
| `0x82` | out of bounds | a coordinate past the edge of the display; the coordinate is *not* latched |

### How status is returned — convention

The design document says every command returns a status code, but a control
transfer with no IN data stage has nowhere to put one. So:

* **Device -> host transfers** (`bmRequestType` `0xC0`) answer with the **status
  byte first**, followed by any payload. `QUERY_REGION` therefore returns nine
  bytes: status, then the eight bitboard bytes. Ask for `wLength` 9.
* **Host -> device transfers** (`0x40`) ACK on success and **STALL** on failure.
  `SET_REGION_BITBOARD` has to be one of these, because its 8 bytes travel in
  the host -> device data stage.
* `GET_STATUS` (`0x8F`) returns the status code of the previous command, and
  does not disturb it. It exists because some host stacks flatten every STALL
  into one generic error; it is not part of the hardware spec.

Every instruction accepts either direction. `CLEAR` sent as `0x40` with
`wLength` 0 works and stalls on failure; sent as `0xC0` with `wLength` 1 it
returns its status byte.

### The target register

`SET_REGION_X` and `SET_REGION_Y` latch into a target register that persists
until the next write or a bus reset. Region instructions issued while either
coordinate is unset return `0x81` — that is what "missing required field" means
here. An out-of-range coordinate is rejected *and not stored*, so a failed
`SET_REGION_X` leaves the previous target intact.

A bus reset (attach, or `SET_CONFIGURATION`) clears the target register and
drops queued input, **but does not clear the display**: a USB reset is not a
power cycle, and the panel's own controller keeps driving the screen.

## Device -> host: the interrupt endpoint

`INPUT` packets arrive on EP1 IN. The first byte is the spec's flag byte:

```
byte 0:  0  D/C  T/R  -  -  -  -  -
```

`D/C` low means the event is a drag. When it is high, `T/R` distinguishes a
touch (0) from a release (1).

**Convention:** the flag byte has no room for a location, so three bytes follow.

```
byte 1:  region x
byte 2:  region y
byte 3:  sub-pixel x (high nibble), sub-pixel y (low nibble)
```

The full pixel coordinate is `region * 8 + sub`. Packets are 4 bytes;
`wMaxPacketSize` is 8, so there is room to grow.

The device queues up to 64 packets and drops the oldest when full. Between a
touch and its release, a drag is emitted only when the finger lands on a
different pixel. While the queue is empty the device does not answer the URB at
all, which the host sees as a NAK.

## The spritesheet

256 glyphs of 8x8, addressed by `SET_REGION_SPRITESHEET`.

| Range | Contents |
|---|---|
| `0x00`-`0x1F` | UI symbols: arrows, transport controls, battery, wifi, check, cross |
| `0x20`-`0x7E` | ASCII — **the index is the character's own code** |
| `0x7F` | solid cursor block |
| `0x80`-`0x9F` | block and shading elements |
| `0xA0`-`0xBF` | box drawing |
| `0xC0`-`0xDF` | pictograms |
| `0xE0`-`0xFF` | Latin-1 accented letters |

Because ASCII is identity-mapped, writing a string is one `SET_REGION_X` and one
`SET_REGION_SPRITESHEET` per character. The simulator's spritesheet window shows
every glyph with its index.

## A worked exchange

Drawing an `A` at region (3, 5) and reading it back:

```
-> 40 82 03 00 00 00 00 00        SET_REGION_X 3        <- ACK
-> 40 83 05 00 00 00 00 00        SET_REGION_Y 5        <- ACK
-> 40 85 41 00 00 00 00 00        SET_REGION_SPRITESHEET 'A'   <- ACK
-> C0 86 00 00 00 00 09 00        QUERY_REGION
<- 00 30 78 CC CC FC CC CC 00     status ok, then the eight glyph rows
```

And a touch at pixel (17, 42), which is region (2, 5) plus offset (1, 2):

```
<- 40 02 05 12                    D/C high, T/R low: a touch
```
