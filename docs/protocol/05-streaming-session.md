# Protocol 05: Streaming session and topics

What runs on the launch connection after the streaming handshake
([04-control-messages.md](04-control-messages.md) §7). Implemented by
`openlink-proto::{ripc, tracking, audio, haptics}` and `openlink-server::control_session`.

**Markers:** **[V]** confirmed; **[I]** inferred.

## Connections

The headset connects twice to the launch port. Each socket carries data in one direction: the
headset writes on the first and only reads the second. The PC writes everything on the silent
socket. **[V]**

## Topics

After `Echo`, frames use the transport header with a topic id as the channel. Most topic messages
start each frame with a per-topic, per-direction `u32le` sequence number.

| Id | Name | Direction | Content |
| --- | --- | --- | --- |
| `0x02` | statistics | both | 36-byte records every 5 s (below) |
| `0x04` | mesh | PC → headset | rectification mesh ([06-video.md](06-video.md)) |
| `0x06` | audio | both | playback and microphone samples |
| `0x07` | haptics | PC → headset | controller vibration |
| `0x0a`–`0x0d` | `SLICE0`–`SLICE3` | PC → headset | encrypted video; only `SLICE0` is used |
| `0x1a` | `AUDIOCONTROL` | both | audio startup |
| `0x1b` | guardian visibility | both | the PC asks for the guardian visibility setting |
| `0x1c` | | PC → headset | one record at the first picture (value 1) |
| `0x1f` | `RUNTIMEIPC` | both | runtime service calls ([07-runtimeipc.md](07-runtimeipc.md)) |
| `0x21` | `LOGGING` | headset → PC | the headset's log, plaintext |
| `0x22` | pose | headset → PC | head and controller poses |
| `0x23` | input | headset → PC | controller buttons and axes |

Topic names come from the headset's topic table **[V]**; the ids of `0x22` and `0x23` match the
table's `UNRELIABLEVIDEO`/`UNRELIABLEPOSE` entries, but their content is tracking. **[I]**

## Two-frame messages

Tracking, audio and haptics messages use the same shape: a 12-byte frame
`seq u32 | 0 u32 | length u32` (length of the segment in 8-byte words), then a frame holding
`seq + 1` followed by a bare Cap'n Proto segment (no segment table) of exactly that length.
**[V]**

## Startup

After `Echo`, the PC:

1. sends the AUDIOCONTROL startup frames;
2. sends its RUNTIMEIPC capability offer, waits for the headset's, and confirms the intersection
   of the two capability lists;
3. sends the rectification mesh, then pictures.

### RUNTIMEIPC capability offer

Each RUNTIMEIPC message is four frames on `0x1f` (see [07-runtimeipc.md](07-runtimeipc.md) for
the general form). The first message in each direction lists capability ids. The PC offers `[1, 2]`;
newer headset firmware offers `[2, 5, 4, 3, 6, 1]` and the official software answers with
`[1, 3, 4, 5, 6, 2]`. A headset that accepts `[1, 2]` streams normally. When both sides report the
same endpoint identity, id 2 is dropped. The meaning of the ids is unknown. **[I]**

The offer is `[0, 1, 8, size]`, where `size` is the unpadded size of the next body. The header frame
carries `seq | marker 0xff753234 | version u16 = 2 | kind u16` (kind 1 from the PC, 2 from the
headset). **[V]**

## Tracking

### Poses (`0x22`)

Head and controller poses: orientation quaternion, position in metres and a timestamp in the
headset clock. Controller ids: 0 is the left hand, 1 the right. Poses are in a headset tracking
space whose origin is neither the floor nor fixed between sessions; the floor height comes from
the play-area boundary ([07-runtimeipc.md](07-runtimeipc.md)).

### Input (`0x23`)

Per controller: pressed and touched bit masks, trigger and grip as `f32`, and the thumbstick.
Trigger and grip are inverted on the wire (1.0 = released). Known pressed bits:

| Hand | Bit | Button |
| --- | --- | --- |
| left | `0x100`, `0x200`, `0x400` | X, Y, stick click |
| left | `0x40000000` | menu |
| right | `0x1`, `0x2`, `0x4` | A, B, stick click |
| right | `0x01000000` | Meta |

## Audio (`0x06`)

Segment root: one data word (timestamp in ns) and one `List(UInt8)` of samples.

- PC → headset: 48 kHz stereo `f32`, 10 ms blocks (480 frames). The official software sends silent
  blocks while nothing plays.
- Headset → PC: microphone, 48 kHz mono signed 16-bit, 960-byte buffers.

## Haptics (`0x07`)

Segment root: a struct with 3 data words and 1 pointer (null):

| Offset | Type | Field |
| --- | --- | --- |
| 0 | u64 | timestamp, ns |
| 8 | u16 | device: 1 left, 2 right |
| 10 | u16 | 0 = simple vibration |
| 12 | f32 | frequency (ignored by the headset's playback) |
| 16 | f32 | amplitude, 0 to 1 |

A vibration ends with a message of amplitude 0 after its duration. The clock the timestamp is read
against is unknown.

## Statistics (`0x02`)

36-byte records `seq u32 | timestamp u64 | type u32 | 0 | values`:

- type `0x17` (headset → PC, every 5 s): two Wi-Fi link rates in Mb/s and the RSSI in dBm;
- type `0x12` (headset → PC, once): two `f64` startup times in seconds;
- the official PC sends four records at startup (types 12, 15, 17, 19); OpenLink does not, and the
  headset streams without them.

## Logging (`0x21`)

The headset's log as binary records with embedded text. Useful lines include, every 5 s,
`Glitches: N, Deadline: x ms, Transmission: x ms, Pipeline Prediction Delta MA: x ms`, and at
startup the refresh rate and swapchain size it chose.
