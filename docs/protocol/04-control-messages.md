# Protocol 04: Control messages and pairing math

The built-in control messages used on the pairing channel and at the start of the streaming
connection, their Cap'n Proto layouts, and the confirmation-code and streaming-secret
derivations. Implemented by `openlink-proto::{transport, control, builtin, capnp, pairing,
pairing_code, launch}` and `openlink-server::pairing_machine`.

**Markers:** **[V]** confirmed on the wire or in the headset's code; **[I]** inferred from sizes,
values or names. Constants marked [I] are sent exactly as the official software sends them.

## 1. Transport frame

Every message on every connection is carried in transport frames:

```
u8 class | u8 channel | u16le payload_words | payload (payload_words * 4 bytes)
```

A frame carries at most 65,535 words (262,140 bytes). Class `0x10` is a plain payload; class
`0x18` marks a payload whose last byte gives the count of padding bytes. Channel `0x01` carries
built-in control messages; other channels are topics ([05-streaming-session.md](05-streaming-session.md)).
TCP segment boundaries are unrelated to frame boundaries. **[V]**

## 2. Built-in message header

Inside a class `0x10`, channel `0x01` frame:

```
u32le seq | u32le word0 | u32le word1 | Cap'n Proto message
```

- `seq` counts messages per direction, from 0.
- `word0 = (len << 12) | 0xc80 | type`, where `len = 8 + capnp.len()` (the bytes from `word0`
  on) and `type` is the low nibble. The headset sets the low two bits of the length field as
  flags, so the length is read as `(word0 >> 12) & 0xffffc`. **[V]**
- `word1` is `1` for pairing messages and the request id for `Echo`. **[V]**

On the pairing channel these frames travel inside TLS application data
([03-split-tls.md](03-split-tls.md)); on the streaming connection they are sent in the clear.

## 3. Cap'n Proto encoding

Messages are standard Cap'n Proto, always a single segment:
`u32le segment_count_minus_one (= 0) | u32le segment_words | segment`. No schema is embedded in
the headset's binaries; layouts below come from the inlined accessors and from message sizes.
**[V]**

## 4. Message types

| Type | Name | Direction |
| --- | --- | --- |
| 0 | `PairingAck` | headset → PC |
| 1 | `Invite` | headset → PC |
| 2 | `InviteOk` (`OK`) | PC → headset |
| 3 | `InviteAck` (`ACK`) | headset → PC |
| 4 | `InviteError` | either |
| 5 | `Bye` | either |
| 6 | `Echo` | either |
| 7 | `Pairing` | PC → headset |
| 9 | `CodeGeneration` | PC → headset |
| 10 | `CodeGenerationAck` | headset → PC |
| 11 | `ProcessRecovered` | PC → headset |

**[V]** from the headset's message-type table.

## 5. Pairing exchange (TLS channel)

| # | Message | Framed size | Root (data/pointer words) |
| --- | --- | --- | --- |
| 1 | headset `Invite` | 1112 | 7 / 13 |
| 2 | PC `InviteOk` | 240 | 15 / 4 |
| 3 | headset `InviteAck` | 144 | 2 / 2 |
| 4 | PC `CodeGeneration` | 120 | 2 / 1 |
| 5 | headset `CodeGenerationAck` | 48 | 2 / 0 |
| 6 | PC `Pairing` | 48 | 2 / 0 |
| 7 | headset `PairingAck` | 48 | 2 / 0 |
| 8 | PC `ProcessRecovered` | 40 | 1 / 0 |

The PC sends `Pairing` only after the user confirmed the code (see
[02-pairing.md](02-pairing.md)). After `PairingAck` the PC must send `ProcessRecovered` and keep
both pairing sockets open; otherwise the headset sends `Bye` within seconds and stops offering
Launch.

### 5.1 `Invite` (headset → PC) [V]

`sessionType` u16 at data byte 0, `sessionId` u64 at data byte 48. The other pointers hold device
metadata and lists; none carries the client pairing value. Pointer 0 holds the headset's serial
number, which must never be logged or stored.

### 5.2 `InviteOk` (PC → headset)

Root data 15 words, 4 pointers:

- `sessionType` u16 at data byte 0, `sessionId` u64 at data byte 80, all other data zero; **[V]**
- pointer 0: 32-byte `Data`, the SHA-256 commitment to the server value revealed later in
  `CodeGeneration`. The headset checks it and rejects a mismatch with
  `invalid pairing code (31)`; **[V]**
- pointer 1: `List(UInt16)` `[1, 3, 2, 4, 8]`; **[I]**
- pointer 2: a one-word struct holding u32 `0xfffffffe`; **[I]**
- pointer 3: null.

Objects are laid out in the official order (list, data, struct).

### 5.3 `InviteAck` (headset → PC) [V]

Pointer 0: `List(UInt8)` of 64 bytes, the **client value**. Pointer 1: a five-element
`List(UInt16)`.

### 5.4 `CodeGeneration` (PC → headset)

Pointer 0: 64-byte `Data`, the **server value** (fresh random bytes per pairing, the same value
committed to in `InviteOk`). **[V]** `sessionType` u16 at data byte 0 and `sessionId` u64 at data
byte 8. **[I]**

### 5.5 `Pairing` (PC → headset)

- u16 at data byte 2: must be `1`; the headset answers `0` with `InviteError`; **[V]**
- u16 at data byte 4: the **launch port**, where the headset opens the streaming connection
  next; **[V]**
- `sessionType` and `sessionId` as in `CodeGeneration`. **[I]**

### 5.6 Acknowledgements, `Bye`, `ProcessRecovered` [V]

`CodeGenerationAck`, `PairingAck` and `Bye` carry `sessionType` u16 at data byte 0 and `sessionId`
u64 at data byte 8. `ProcessRecovered` carries `sessionId` u64 at data byte 0. `InviteError` has a
four-word data section.

## 6. Pairing math [V]

All values are little-endian; both pairing values are exactly 64 bytes.

### 6.1 Fingerprints

A certificate fingerprint is the raw 32-byte SHA-256 of the certificate's DER (not hex).

### 6.2 Confirmation code

```
x    = clientValue XOR serverValue
h    = SHA-256(clientFingerprint || serverFingerprint || x)
code = u32le(h[0..4]) mod 1_000_000
```

Shown as six digits on both sides. The code is a short-lived secret: it may be shown on screen but
is never logged.

### 6.3 Server value commitment

`InviteOk` pointer 0 is `SHA-256(serverValue)`. The headset compares it in constant time when
`CodeGeneration` arrives.

### 6.4 Streaming secret

```
streamingSecret = SHA-512(clientValue XOR serverValue)
```

It seeds the media key ([06-video.md](06-video.md)). A new secret is derived on every pairing
handshake, so `openlink run` performs one per connection.

## 7. Streaming handshake (launch connection)

After pairing, the headset opens two plain TCP connections to the launch port: one it writes on
(it sends first) and one it only reads. The same built-in messages run again, in the clear, with
their own layouts:

| Direction | Type | Message | Framed size |
| --- | --- | --- | --- |
| headset → PC | 1 | `Invite` | 1144 |
| PC → headset | 2 | `OK` | 216 |
| headset → PC | 3 | `InviteAck` | 120 |
| PC → headset | 9 | `CodeGeneration` | 56 |
| headset → PC | 10 | `CodeGenerationAck` | 48 |
| PC → headset | 7 | `Pairing` | 48 |
| headset → PC | 0 | `PairingAck` | 48 |
| either | 6 | `Echo` | 48 |

After the first `Echo` both sides switch to topic frames.

### 7.1 Headset `Invite` (data 7 words, 13 pointers)

| Field | Value | Notes |
| --- | --- | --- |
| u16 @0 | 3 | session type, copied back by the PC |
| u16 @4 | `0x2f` | the PC answers `0x0f` at the same offset **[I]** |
| u64 @48 | session id | copied back by the PC |
| ptr 0 | serial number | private: never log or store |
| ptr 4 | `List(UInt32)` `[72, 80, 90, 120]` | refresh rates the link supports **[I]** |
| ptr 6 | `List(UInt16)` of feature ids | the `OK` selects a subset **[I]** |

The other pointers hold a device description (display modes, lens parameters, panel sizes), the
firmware build name, a per-session UUID and small id lists.

### 7.2 PC `OK` (data 15 words, 4 pointers)

| Field | Value |
| --- | --- |
| u16 @0, @2, @4, @6 | 3, 1, 15, 1 |
| u64 @8 | 1 |
| **u64 @16** | **display refresh rate in Hz** **[V]** |
| u64 @24 | 1 |
| u16 @32, @34 | 1, 2 |
| u32 @92 | 1 |
| ptr 1 | `List(UInt16)` `[1, 3, 2, 19, 7, 14, 15]` |
| ptr 2 | text `TCP` |
| ptr 3 | `List(UInt16)` `[0, 2]` |

The refresh rate is the only field that changes with the user's settings; the headset switches its
display to it (`vrapi_SetDisplayRefreshRate`).

### 7.3 Headset `InviteAck`

Pointer 0 is a struct whose first data word holds the refresh rate echoed back, with two nested
structs: two `f64` (0.65 and 0.60 at 72 Hz, 0.75 and 0.70 at 120 Hz) and one `u64` (123,875,920 at
72 Hz, 188,753,520 at 120 Hz). These depend only on the refresh rate; their meaning is unknown,
possibly a bit-rate budget with utilisation fractions. **[I]**

### 7.4 Other messages

- `CodeGeneration`: a compact root (data 2, pointer 1 null, 40-byte body) with session type and
  id; unlike the pairing channel it carries no server value.
- `Pairing`: as on the pairing channel, with port 0.
- `Echo`: four little-endian i64 values. `Echo` exchanges continue for the whole session and let
  the PC measure the headset clock offset and round-trip time.
