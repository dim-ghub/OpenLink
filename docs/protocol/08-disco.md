# Protocol 08: Disco (December 2026 firmware)

Headset firmware from December 2026 replaced the older Air Link session with a new stack the
headset calls Disco; it is the only protocol OpenLink speaks. This note covers the session, the
typed-message encoding it uses and the messages a PC needs to stream. Implemented by
`openlink-proto::{disco, reflect, disco_ripc, disco_session, disco_video, disco_input}`,
`openlink-server::disco_server` (the session) and `openlink-server::server` (sockets).

**Markers:** **[V]** confirmed on one Quest 3 (December 2026 firmware) from a test server;
**[I]** inferred from the headset's library.

## Session (summary)

Everything below was enough to reach streaming with a test server. **[V]** unless marked.

1. **Discovery.** The PC advertises `_metaal_sp_v1._tcp`. TXT keys:
   - `tt=tcp`
   - `etn=HighwindService`: any other name makes the headset report an incompatible type.
   - `etv`: a dotted version.
   - `ein`: the display name.
   - `eiu`: a UUID.
   - `ovrservice_version`: the host app version.

   Headsets on this firmware do not list PCs that only advertise `_oculusal_sp_v2`.
2. **TLS.** The same TLS 1.2 handshake as `openlink-tls` (the same suite, a client certificate),
   but over a single TCP connection.
3. **Commlib framing.** Each message is a `u32be length, u32be topic` header followed by the body.
   Bodies on the control topics start `u32le version, u32le type`. The control topics are:

   | topic | role |
   |---|---|
   | `0xcd` (205) | state |
   | `0xce` (206) | pairing |

   On the state topic:
   - `ConnectReq` is v2 `0x10`, 208 bytes. The reply is `ConnectAck`, v2 `0x11`, 176 bytes,
     within 2 s. Its fields are the UUID at 16 (it must equal the advertised `eiu`), the host name
     at 32, the service name `HighwindService` at 96, and bytes 184..200 of the request echoed at
     160.
   - Clock sync: v1 `0x30` arrives about once a second. The reply is `0x31` with the headset's
     `t0` and the PC's receive and send times, in nanoseconds.
   - The headset answers each `0x31` with v1 `0x32` (32 bytes, no reply expected): the PC's send
     time from that `0x31`, then the headset's receive and send times. Together with the time
     the `0x32` arrives, that is a full four-time exchange, so the PC can measure the round
     trip and correct the offset for it. On one Quest 3 over Wi-Fi the round trip was 1.8 to
     9 ms (median 3.3 ms) and the corrected offset differed from the request-only one by about
     1 ms. **[V]**
   - Topic create: v2 `0x50`, 56 bytes. The reply is v2 `0x51`, 48 bytes: the first 40 request
     bytes echoed, then `u32 maxFragmentSize` (it must be greater than 7, or the headset's process
     aborts), then `u32 topic index`.
   - Disconnect: v1 `0x20`; the reply is `0x21`.
4. **Pairing (topic 206).**
   - `PairingReq` v3 `0x10` (48 bytes) → `PairingAck` v1 `0x11`. The u32 at byte 12 is
     `autoConfirm`: 1 when the headset already trusts this PC and will not ask the user. The last
     16 bytes are the pairing-attempt id. The headset sends version 3 only when the advertised
     `etv` is new enough (`1.0.0` works; with `0.1.0` it sends an older version). **[V]**
   - `ExchangingCert` v1 `0x20` → `ExchangingCertAck` `0x21`, laid out as
     `u32 metaLen, u32 sigLen, meta, sig, 32-byte server random`. Empty meta and signature are
     accepted; the headset then asks for manual code confirmation.
   - `AwaitingUser` `0x30` → `0x31`.
   - The headset ends the exchange with `ConcludePairing` `0x41`.
   - The headset shows a 64-bit code: for each side, SHA-256 over that side's certificate written
     through a BIO followed by one more per-side buffer; the two digests are XORed and folded by
     XORing their little-endian 64-bit words **[I]**. The code changes from session to session even
     when both certificates stay the same **[V]**, so the extra buffers are per-session values.
     They are not the plain randoms of the exchange or the pairing request's identifier (tested
     against recorded sessions), so the PC cannot show the code yet.
5. **RUNTIMEIPC over commlib.** Topics 0 and 1 carry RUNTIMEIPC (call header below), each
   message prefixed by `u16 0, u32 header size, u32 0, u64 body size`.
   - The capability handshake: the headset sends kind 1, the PC replies kind 2 with the same
     fields, and the headset confirms with kind 3.
   - Calls use the version-0 encoding. A reply's type is the method name, capitalised, followed by
     `Response`, with `bool success`.
   - Events from the PC are kind 11, laid out as
     `u16 1, djb2(event), djb2(payload type), records`.
6. **Session start.**
   - The headset calls `sessionGotInvited` with `InviteMessage`: `invite`,
     `inviteSessionFeatures`, `deviceConfig` and `clientChannelInfo`.
   - The PC replies, then posts the `sessionInviteAccepted` event with `InviteOkMessage`:
     `inviteOk`, `inviteSessionFeatures` and `hostChannelInfo`.
   - The features and channel list must repeat the invite's. With an empty feature list the
     headset uses an older tracking call that fails with `XRS_RESULT_UNSUPPORTED`.
   - `inviteOk` includes `videoCodec` (2 bytes), `adapterType` (0 unknown, 1 Ethernet, 2 Wi-Fi; 1 was used), `initialRefreshRate`,
     `numberOfSlices` and `transmissionType = "AIRLINK_DISCO"`.
7. **Stream channels.**
   - The headset sets up one buffer stream per channel through `SetupBufferStream` calls. Each
     gets a commlib topic, numbered in setup order from 2: mesh, audio, audio control, haptics,
     hands, skeleton, user settings, camera, input control, tracking, device input, runtime IPC,
     KPI, and last the picture channel.
   - Every channel topic opens with a 30-byte handshake, which the PC echoes.
   - The picture channel's buffer-pool handshake is answered once: the first message is echoed,
     and the second, the final pass, is not.
   - After `sessionInviteOkAck` for the streaming session, the PC posts
     `gpuStreamChannelDidCreate`: `width`, `height`, `imageSize` and `encoderConfig` (`numSlices`,
     `codec`, `fps`, and so on).
8. **Video packets** on the picture channel's topic:
   - Header: `u8 0, u8 0, u8 header length, u16 flags`, then LEB128 frame id, packet number,
     timestamp (ns) and `0`.
   - The packet number counts packets within one picture (0 when it is not split). The headset
     discards a packet numbered over 2048 ("Discarding invalid packet seq"). Sending the
     picture count there stopped the picture after 2048 pictures (28 s at 72 Hz). **[V]**
   - With flag `0x01`, a LEB128 metadata length.
   - With flags `0x200 | 0x400`, a count of 1, a length and a Thrift-compact config of six i32
     fields. The values shown on hardware were 0, width, height, 2, 2 and 1; the fixed ones' meanings are unknown
     **[I]**.
   - Then the metadata: `u32 0` followed by an `XrsFrameData` message (below), then the HEVC
     access unit.

## RUNTIMEIPC call header (32 bytes)

| Offset | Size | Field | PC call | Headset reply |
| --- | --- | --- | --- | --- |
| 0 | 1 | length byte | `3e` (2 × 31) | `3e` |
| 1 | 4 | kind | 2 (call) | 2 (response) |
| 5 | 4 | body size (`B`) | | |
| 9 | 8 | object handle | session handle | same handle |
| 17 | 1 | zero | | |
| 18 | 4 | counter | N | same N |
| 22 | 4 | method hash | | same hash |
| 26 | 6 | flags | all zero | byte 27 = 1 |

A reply is matched to its call by (handle, counter). Older headset software uses a 28-byte header
(length byte `36`, two flag bytes). **[V]**

## Call and reply bodies

- Call: `05 00 | method u32 | 60`, 7 bytes; some methods append a `u32` argument. **[V]**
- Reply: `05 00 01 | type u32 | data`. The type hash identifies the reply object, not the method.
  **[V]**

| Method | Reply type | Reply |
| --- | --- | --- |
| `0ac30c68` | `4b9dd9b1` | two small constant values (24 bytes) |
| `be3bd83e` | `b1e632de` | the play-area boundary (below) |
| `3c15a462` | `f0134527` | a small struct (16 bytes) |

## RuntimeReflect

Typed messages are serialized with a reflection library. Hashes are djb2 (`h = h * 33 + byte`,
seed 5381) over UTF-8 names. Two encodings are in use.

### Version 0 (frame metadata)

```
u8    flags = 0x01        (has type hash)
u8    version = 0
u32le djb2(type name)
records...
u32le 0
```

A record is `u32le length, u32le djb2(type name + member name), value`. **[V]**

- A nested struct's value is its records followed by `u32le 0`, with no type hash. **[V]**
- A `std::array` or `std::vector` of structs is `u32le count` followed by each element's records
  and terminator. **[V]**
- Container type names are composed: `std::array<` + element type name + `>`, for example
  `std::array<::xrs::XrsFovPort>`. **[V]**
- The reader skips records whose hash it does not recognise, so a wrong name fails silently. **[V]**
- Sending raw struct bytes where records are expected fails with "Failed to read struct member".
  **[V]**

### Version 2 (stream channels, tracking)

There is no top-level type hash.

- A struct is `varint((byte size << 1) | has_extra_ids)`, followed by its fields in member order.
  If the flag is set, a varint count of extra ids and the ids follow the header. **[V]**
- Varints are unsigned LEB128. Primitives are raw little-endian. **[V]**
- Padding members are serialized as byte arrays (`varint count` + bytes). **[V]**
- An array is a varint count. For an array of structs, one shared element header follows:
  `varint((element size << 1) | 1)`, then `varint 0` (id count), then the element bodies. **[V]**

## Per-frame metadata: `::xrs::XrsFrameData` (version 0)

Carried in each video packet's metadata section. The members used so far, in this order:

| member | type |
|---|---|
| `renderPose` | `::xrs::XrsRenderPose` |
| `renderFovPorts` | `std::array<::xrs::XrsFovPort>` (2) |
| `presentIndex` | `uint64_t` |
| `pcPresentIndex` | `uint64_t` |
| `targetDeadlineSeconds` | `double` |
| `targetVsyncSeconds` | `double` |
| `pcPresentBeginSeconds` | `double` |
| `estimatedGpuEndSeconds` | `double` |

- `XrsRenderPose` is `orientation` (`::xrs::XrsQuat`: `float x, y, z, w`), then `translation`
  (`::xrs::XrsVector3`: `float x, y, z`), then `double timeInSeconds` (headset clock). **[V]**
- `XrsFovPort` is `float UpTan, DownTan, LeftTan, RightTan`. **[V]**

The tangents set the angular extent of each eye's half of the picture. **[V]**

- The four timing members are seconds on the **headset's** clock, taken from its clock-sync
  requests (the request carries the headset's time in nanoseconds at bytes 8..16). The picture
  packet's timestamp is on the same clock. With the timing members zero or on the PC's clock the
  headset computed a display time about 1000 s ahead (the PC clock's base), clamped every frame
  and showed fewer of them (47 against 65 per second at 72 Hz, one Quest 3). Aiming two refresh
  periods ahead works; the best values are not known. **[V]**
- Tracking poses arrive with `timeInSeconds` already on the PC's clock. **[V]**

The struct has further members that have not been needed yet (`recetifyMeshId`, `envBlendMode`,
and others). **[I]** `envBlendMode` is a 4-byte `::xrs::XrsEnvironmentBlendMode` (invalid, opaque,
additive, alpha blend) followed by `passthroughLayerId`, a `uint64_t`; sending additive alone did
not show the room on one Quest 3. **[I]**

## Controller input

The device-input channel carries one version-2 message per tracking update (about 550 a second
on one Quest 3). Its leading members are not understood. Then comes an array of three
controller entries, 61 bytes each: left, right, and one unused (all zero). **[V]**

| offset | member |
|---|---|
| 0 | `u8` status: 100 for a connected controller, 0 for the unused entry (battery level?) **[I]** |
| 1 | `u32` buttons: A `0x1`, B `0x2`, right stick `0x4`, X `0x100`, Y `0x200`, left stick `0x400`, menu `0x40000000`, any stick click also `0x80000000` |
| 5 | `u32` touches: A/X `0x1`, B/Y `0x2`, stick `0x4`, trigger `0x8`, held `0x10` **[I]**, thumb rest `0x20` |
| 9 | `f32` trigger, 1.0 released, 0.0 fully pressed |
| 13 | `f32` grip, the same way |
| 17 | thumbstick: a struct of `f32 x, y` (x right, y up) |
| 26 | further members, not decoded |

The Meta button never reaches the PC. The hands and skeleton channels sent nothing in that
session (hand tracking off). Derived from one recorded session in which each control was used
in a known order; the recording is not published. **[V]**

## Throughput

Pictures travel over the one TCP connection. On one Wi-Fi 6 link (about 1% of segments
retransmitted) Linux's default CUBIC congestion control kept the window at 10 to 19 segments,
so pictures left at about 20 Mb/s (18 of 72 per second at 44 Mb/s). With BBR on the socket the
full 72 per second went out and the headset showed 60 to 72 of them. **[V]**

Other metadata types are rejected for every frame with a hash-mismatch warning, for example
`highwind::ripc::detail::StreamingMetadata`. The headset then stops returning picture buffers.
**[V]**

## Picture layout

Pictures are HEVC, both eyes side by side (left eye on the left), and **bottom-up**: the PC flips
them vertically before encoding. **[V]**

Both keyframe-only streams and streams with predicted pictures (no B-frames) decode. **[V]**

## Field of view

The headset's streaming invite describes its lenses. Under `deviceConfig`
(`::xrs::XrsDeviceConfiguration`), one struct further down, are `leftLens` and `rightLens`
(`::xrs::XrsLens`). Each has `eyeFovDegrees` (`::xrs::XrsLens::EyeFovDegrees`), holding the floats
`up`, `down`, `left` and `right` in degrees. **[V]**

On one Quest 3 the values were 44, 55, 54 and 40 for the left eye, mirrored left to right for the
right eye. Their tangents used as `renderFovPorts` gave an undistorted picture. **[V]**

## Tracking: `::xrs::XrsDiscoTracking` (version 2)

Sent on the tracking stream channel. Its first member is `trackingEntries`, an array of
`{ XrsRigidBodyPose rigidBodyPose, uint32_t statusFlags }`. Then comes `headPose`
(`XrsRigidBodyPose`), followed by timing members. **[V]**

`XrsRigidBodyPose` is `angularVelocity`, `linearVelocity`, `angularAcceleration` and
`linearAcceleration` (each an `XrsVector3`), then `renderPose`. Inside `renderPose`, a 4-byte
padding member sits between `translation` and `timeInSeconds`. **[V]**

## Rectification mesh: `::xrs::XrsRectifyMesh` (version 2)

The mesh stream channel accepts a mesh with these members, in order:

1. `vertexBuffer`: `std::vector` of `{ XrsVector2 position, XrsVector2 uv }`
2. 8 bytes of padding
3. `indexBuffer`: `std::vector<uint16_t>`
4. 8 bytes of padding
5. `inputResolution`: `XrsVector2i`
6. `outputResolution`: `XrsVector2i`
7. `uint32_t id`
8. 4 bytes of padding

The headset decodes this mesh and logs its vertex and index counts. **[V]** On the display path
tested, changing the mesh's texture coordinates had no visible effect, so a flat picture does not
need one. **[V]**

## Audio: `::xrs::XrsAudio` (version 2)

The audio stream channel (`AudioChannel`, 4096-byte buffers, 16 of them) carries one `XrsAudio`
struct per block: `buffer` (varint length, then the sample bytes), `bufferSize` (`u64`, the same
length) and `timestampSteadyClockNanosecondsSinceEpoch` (`u64`).

- **Microphone (headset to PC).** 100 blocks a second of 960 bytes: 10 ms of 48 kHz mono
  signed 16-bit samples. Measured over 8 s on one Quest 3 by both clocks. **[V]**
- **Playback (PC to headset).** Blocks of 48 kHz stereo 16-bit samples in the same struct were
  sent 100 times a second. The headset's player (OpenSL ES, "pcm float16" encoding in its log)
  showed no sign of them. This looks like the same problem as haptics: data the PC sends on a
  channel with a buffer pool goes unused, while the mesh channel (no pool) works. **[I]**
- `AudioControlChannel` carries `XrsAudioControl` (`type`, `sourceType`, then a variant of
  `XrsAudioControlConnectivity { isMicConnected }` and `XrsAudioControlVolume
  { isHeadphonesMute, headphonesVolume, isMicMute, micVolume }`). Not used yet.

## Haptics: `::xrs::XrsHapticData` (version 2) — not working yet

The headset sets up a `HapticChannel` stream (256-byte buffers, 16 of them) and runs a haptic
thread that reads `XrsHapticData` and calls VrApi's simple or buffered vibration. Layout, from the
headset library's type tables **[I]**:

- `XrsHapticData`: `haptic` (`XrsHaptic`), then `pSamples` (`XrsHapticBuffer`).
- `XrsHaptic`: `type` (4 bytes: 1 simple, 2 buffered), 4 bytes of padding, `commandTimeSec`
  (double), `deviceType` (4 bytes: 0 left, 1 right, 2 gamepad, refused), 4 bytes of padding,
  `hapticData` (`std::variant<XrsSimpleHaptic, XrsBufferedHaptic>`).
- A variant is written as a `u32` size, a `u32` type id of the alternative, then the value.
  The type id is assumed to be djb2 of the type name **[I]**.
- `XrsSimpleHaptic`: `float frequency`, `float amplitude`. `XrsBufferedHaptic`: `double
  playTimeSec`, `uint32_t samplesCount`.

`openlink-proto::disco_haptics` writes simple commands this way and the server sends them on the
haptic channel's topic (`--test-haptics` pulses the controllers in turn). On one Quest 3 nothing
happened, with verbose logging on (`setprop log.tag.xrstreaming V`). Not even deliberately
broken messages or the gamepad device type, which the haptic thread always logs, produced a
line. The messages are not left queued: 48 over 70 s caused no trouble, but 200 a second ended
the session within 6 s. So they are taken off the channel but never reach the haptic thread's
handling. The cause is unknown. Candidates: the variant or outer layout, or the thread having no
VrApi handle in this mode (it then skips silently).

### What PC data on pooled channels may need

Haptics and audio playback fail the same way, and both channels have buffer pools (16 buffers),
unlike the mesh channel. Known so far **[I]**:

- The 30-byte channel handshake is pass 0 of a three-pass buffer-pool handshake
  (`BufferPoolHandshakeHelper`): the client (headset) writes passes 0 and 2, the server (PC)
  writes pass 1. The PC currently echoes the headset's pass 0 as its pass 1, and sends both
  echoes.
- After 18 zero bytes, each pass holds `u16 reflectVersion` (3), then an
  `RPCHandshakeCapabilities`: `bufferPoolInfo` (`clientToServerBufferPoolId`,
  `serverToClientBufferPoolId`, both `u32`) and a list of `RPCHandshakeCapability`. The bytes
  are the same on every channel: `03 00 00 05 00 00 00 01 01 00 00 00`.
- Inside a pool buffer, the headset writes a `u32` chunk header (0 for a message in one piece)
  before the message. With the 18-byte transport header, that makes the 22-byte prefix seen on
  every channel message.
- The headset's channel bridge (`BufferStreamThread` in the link service) passes each message on
  as metadata plus a list of buffer handles.

The likely gap is the server's pass 1: it may have to name a server-to-client pool of its own
before the headset reads PC data from pool buffers.

