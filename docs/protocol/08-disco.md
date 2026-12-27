# Protocol 08: Disco (December 2026 firmware)

Headset firmware from December 2026 replaces the streaming session described in 05 to 07 with a
new stack the headset calls Disco. This note covers the typed-message encoding it uses and the
messages a PC needs to show a picture. Implemented so far by `openlink-proto::reflect`; the
transport, session setup and channel handshakes are not yet in this repository.

**Markers:** **[V]** confirmed on one Quest 3 (December 2026 firmware) from a test server;
**[I]** inferred from the headset's library.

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

- `XrsRenderPose` is `orientation` (`::xrs::XrsQuat`: `float x, y, z, w`), then `translation`
  (`::xrs::XrsVector3`: `float x, y, z`), then `double timeInSeconds` (headset clock). **[V]**
- `XrsFovPort` is `float UpTan, DownTan, LeftTan, RightTan`. **[V]**

The tangents set the angular extent of each eye's half of the picture. **[V]**

The struct has further timing members that have not been needed yet (`recetifyMeshId`,
`pcPresentBeginSeconds`, `targetVsyncSeconds`, `estimatedGpuEndSeconds`, `envBlendMode`, and
others). **[I]**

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
