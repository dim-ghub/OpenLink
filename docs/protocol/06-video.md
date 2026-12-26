# Protocol 06: Video

How pictures reach the headset: the slice envelope and its encryption, the media key, the
per-picture chunks and metadata, and the rectification mesh. Implemented by
`openlink-proto::{slice, media}`.

**Markers:** **[V]** confirmed; **[I]** inferred.

## Slice envelope (`SLICE0`, topic `0x0a`)

Payload of each frame, before padding:

```
u32le topic_sequence
u8    version = 1
u8    header_len = 22
u32le crypto_sequence
[16]  AES-GCM tag
      ciphertext
```

Padding to four bytes is applied after sealing: `0xde` filler with the pad count in the last byte,
and the frame class changes from `0x10` to `0x18`. **[V]**

Encryption is AES-128-GCM with no additional authenticated data. The 12-byte nonce is
`u32le crypto_sequence | topic id (0x0a) | 81 73 a0 ee d0 66 84`. A sequence number must never be
reused with the same key. **[V]**

## Media key

The 16-byte key is the first 16 characters of the standard base64 encoding of the 64-byte
streaming secret ([04-control-messages.md](04-control-messages.md) §6.4), used as ASCII bytes.
**[V]** The key changes with every pairing handshake.

## Pictures

Each picture is sent as consecutive sealed frames on `SLICE0`, with the same value for the topic
and crypto sequence:

1. an 8-byte table record;
2. the 200-byte metadata record;
3. the HEVC parameter sets (VPS, SPS, PPS), on keyframes;
4. the picture data (HEVC Annex B, start codes kept).

The official software never splits a picture across frames or uses `SLICE1`–`SLICE3`, even at its
200 Mb/s setting; it keeps pictures under the 262,140-byte frame limit with rate control. Whether
the headset accepts a picture split across frames is unknown. **[V]** for the observed sessions.

### Metadata record (200 bytes)

| Offset | Type | Field |
| --- | --- | --- |
| 0 | u64 | `(2 << 48) \| (18 << 32)` |
| 8 | u64 | frame index |
| 16 | u32 | mesh id (see below) |
| 20 | 4 × f32 | render pose orientation (x, y, z, w) |
| 36 | 3 × f32 | render pose position (m) |
| 48 | i64 | render pose time (headset clock, ns) |
| 56 | u8 × 2 | `0, 3` |
| 58 | u16 | 1 |
| 64 | u32 | 68 |
| 68 | u32 | parameter-set length |
| 72 | u32 | picture data length |
| 80 | i64 | timestamp (headset clock, ns) |
| 96, 104 | i64 | timestamp + 30 ms, + 60 ms |
| 128 | u64 | frame index |
| 152 | u64 | `(2 << 32) \| 4` |
| 160 | u64 | `(2 << 32) \| 8` |
| 168 | 8 × f32 | field-of-view tangents, both eyes |

Everything else is zero. With a render pose the headset reprojects the picture to the current head
pose; without one (identity orientation) the picture is head-locked. Field names are inferred from
their values; the constants are sent as observed. **[I]**

The headset clock is the PC clock plus the offset measured from `Echo` replies.

## Rectification mesh (topic `0x04`)

Before it shows any picture, the headset needs a mesh whose id the pictures name. The mesh is four
frames, each starting with its own sequence number from zero: a Cap'n Proto segment table and
three segments (a header, vertices, indices). The header has three data words: the mesh id
(1000 or 1001), a size pair A and a size pair B.

| Official encode size | A | B |
| --- | --- | --- |
| default | 4096 × 2208 | 4128 × 2272 |
| 5408 × 2912 | 4096 × 2208 | 5440 × 2976 |

A matches the headset's swapchain (2048 × 2208 per eye, named in its log) and never changes; B
follows the encode size plus (32, 64). **[I]** The official vertex and index data do not change with
size. OpenLink sends a flat grid per eye and writes the picture size into both pairs.

`--sharp-centre` warps the mesh vertices to undo a driver-side resampling that gives the picture's
centre more pixels. How the headset interprets the warped mesh is not confirmed.

## Sizes and bit rate

- The official software's highest setting encodes about 5408 × 2912 (both eyes).
- Bit rate is not negotiated: no PC → headset message changes with the bit-rate setting. It is
  configuration of the PC's encoder only. **[I]**
- In a 120 Hz session at the 200 Mb/s setting the official stream averaged about 100 Mb/s, peaked
  near 130 Mb/s over one second, and its largest picture was 163,856 bytes.
- At one frame per picture the limit allows at most about 251 Mb/s at 120 Hz; OpenLink caps the
  average at 0.84 of that to leave room for peaks.
