# Protocol 07: RUNTIMEIPC calls and the play-area boundary

Calls the PC makes on the headset's runtime service over topic `0x1f`, and the boundary reply that
gives the floor height. Implemented by `openlink-proto::{ripc_call, boundary}` and used by
`openlink pair|run --floor`.

**Markers:** **[V]** seen identically in every session that has the exchange; **[I]** inferred.
Hash-like values are written in wire byte order. All example values are invented.

## Message framing

One message is four frames on topic `0x1f`. Every payload starts with the topic's per-direction
sequence number (`u32le`, +1 per frame; the PC's and the headset's are independent).

| Frame | Payload after `seq` |
| --- | --- |
| A, announce | `00000000 02000000` |
| B, offer | `00000000 01000000 H B` (u32 each): `H` = raw header size (32), `B` = unpadded body size |
| C, raw header | `H` bytes, below |
| D, body | `B` bytes, then `01` padding to a multiple of four |

Frames A to C are class `0x10`. D is class `0x18` when padded, `0x10` otherwise. **[V]**

## Raw header (frame C, 32 bytes)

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

## Start sequence

Before calling methods, the PC binds the service and looks up its session object:

1. **bind** (kind 4), counter 0, a handle of its own;
2. **lookup #1** (kind 1) on the root handle, sent immediately;
3. wait for the headset's kind-1 reply on the root handle (a ~13 KB table of runtime state types);
4. **lookup #2** (kind 1) on the PC's session handle, counter +1;
5. wait for the headset's 164-byte kind-1 reply on the session handle;
6. one **stamp** (kind 17) on the session handle;
7. calls (kind 2) on the session handle, counter +1 each, one at a time: each call waits for the
   previous reply.

This order was observed; which steps are strictly required is not known. The headset also sends a
full state record (kind 20) and then periodic zstd-compressed state deltas (kinds 7 and 19).

### Request bodies

Bind and lookup bodies are lists of tagged records followed by a 4-byte zero terminator:

```
record = value_len u32le | tag [4 bytes] | value [value_len bytes]
string = len u32le | ASCII bytes (no NUL)
```

**Bind** (95-byte body):

| Tag | Value |
| --- | --- |
| `289f04c1` | string `com.oculus.systemdriver` |
| `00defe74` | string `com.oculus.vrruntimeservice.VrRuntimeService` |

**Lookup** (244-byte body, identical for #1 and #2):

| # | Tag | Value |
| --- | --- | --- |
| 1 | `289f04c1` | string `com.oculus.systemdriver` |
| 2 | `fb18636a` | string `com.oculus.vrruntimeservice` |
| 3 | `f3447798` | string `RuntimeServiceServer` |
| 4 | `e9fecb69` | string `link` |
| 5 | `ed62717f` | u32 15 |
| 6 | `db636931` | u32 0 |
| 7 | `1b124072` | u8 0 |
| 8 | `02bc41e7` | u32 5 |
| 9 | `ac0f0a47` | u32 0 |
| 10 | `d0fdb0e5` | five u32: 16, 5, 0, 1, 1 |
| 11 | `20f4678a` | 25 opaque bytes: `15000000 01 03d7ad93 ec19adb5 02 00 01 08000000 00000000 00` |

Records 5 to 11 have unknown meaning and are sent as written. Older headset software omits records
10 and 11. **[V]**

**Stamp** (15-byte body): `24 00 4e c1 3f bd 10 | i64 timestamp`; header field at offset 22 is
`a8030500`. The timestamp is a nanosecond clock of unknown origin. **[I]**

### Handles and counters

| Handle | Low u32 | High u32 |
| --- | --- | --- |
| bind | random | N − 1 |
| root (lookup #1) | `0xf0000000 \| N` | N |
| session (lookup #2, calls, stamps) | random | N |

N was 8 in the newest software observed (6 in an older session). The headset echoes handles; whether
it validates them is unknown. Bind and stamps use counter 0; lookups and calls share one counter
that rises by one per message, from a start value that varies between sessions. **[I]**

## Play-area boundary

The reply to `be3bd83e`:

```
05 00 01 | b1e632de | u16 (unknown) | 19 00 | N × (f32 x, f32 y, f32 z) | 01 (pad)
```

The points form a closed outline in one horizontal plane: every point has the same `y`, the floor
height in the pose space of topic `0x22`. The outline is presumably the guardian boundary. The
pose origin moves between sessions, so the floor has to be read every session. **[V]** for the
layout and the constant `y`; **[I]** that it is the guardian boundary and the floor.

The parser rejects a reply whose points do not all share one `y`, so an unexpected layout is an
error rather than a wrong floor.

## Example call (invented values)

Handle `d4c3b2a1 08000000`, counter 3, frame sequence from `0x40`, method `be3bd83e`:

```
A: 10 1f 03 00 | 40000000 | 00000000 02000000
B: 10 1f 05 00 | 41000000 | 00000000 01000000 20000000 07000000
C: 10 1f 09 00 | 42000000 | 3e 02000000 07000000 d4c3b2a108000000 00 03000000 be3bd83e 000000000000
D: 18 1f 03 00 | 43000000 | 0500 be3bd83e 60 01
```

`words` in the transport header counts the payload in 4-byte words including `seq`.
