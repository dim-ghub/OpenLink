# Roadmap

What works today, what is missing, and the findings that shape the next steps. The user-facing
status table is in the [README](../README.md).

## Next steps

| Area | State |
| --- | --- |
| Headsets on December 2026 firmware (Disco) | `openlink disco` plays an HEVC file; its session code streamed at 72 Hz to one Quest 3 with a trusted test identity. Not yet: pairing a new headset end to end, the SteamVR driver, controllers, audio. See `docs/protocol/08-disco.md` |
| Games through the Linux driver on a headset | Driver runs in SteamVR with a stand-in server; needs a headset run |
| Reconnecting after a dropped link (`openlink run`) | Built (bounded backoff, fresh pairing handshake per attempt); untested on hardware |
| Predicted (P) pictures | Default in the driver; the metadata flags for them are unconfirmed |
| Haptics | Built (topic `0x07`); untested on hardware |
| Headset audio and microphone | Built behind `--audio` (PulseAudio/PipeWire virtual devices through `pactl`); untested |
| Floor height from the headset's boundary | Built behind `--floor`; whether the headset answers is unknown |
| Adaptive bit rate | A rate governor reacts to queueing on the link; no decoder feedback |
| Foveated encoding | Experimental `--sharp-centre`; how the headset reads the warped mesh is unconfirmed |
| Overlays over running games | Only the scene layer is encoded |
| Multi-GPU systems | The driver uses the first GPU, not necessarily the compositor's |
| Packaging | No distribution packages yet |
| NVIDIA | Not supported: needs an NVENC path, since NVIDIA's VA-API driver cannot encode |
| AV1 | Not supported: no evidence that Air Link negotiates it |
| USB (Link cable) | Not planned; Air Link is the target |

## Findings

### December 2026 firmware lists only Disco PCs

Headsets on firmware from December 2026 list new PCs only if they advertise `_metaal_sp_v1`
(Disco), and then talk a different protocol over one TLS connection. The older streaming session
still serves a headset that already remembers the PC. Everything above that concerns the older
session (slices, topic `0x07`, `--floor`) does not apply to Disco yet.

### One frame per picture

The official PC software sends each picture as a table record, a metadata record and exactly one
video frame on `SLICE0`; pictures are not split across frames or topics, even at its 200 Mb/s
setting. It stays under the 262,140-byte frame limit with rate control: in recorded sessions the
largest picture was about 238 kB at 72 Hz and about 164 kB at 120 Hz. OpenLink does the same
(`driver/src/video/rate_control.h`). Whether the headset accepts more than one slice per picture is
unknown, so splitting is not built.

The frame limit caps the average bit rate at roughly 0.84 of one frame per picture: about 123 Mb/s
at 72 Hz, 154 Mb/s at 90 Hz and 205 Mb/s at 120 Hz.

### Resolution

The official software at its highest setting sends about 5400x2900 (both eyes). The driver defaults
to 1920x2080 per eye. Larger sizes cost encode time; the headset's decoder limit is unmeasured.

### Render pose

SteamVR does not tell a driver which pose a frame was rendered with through `Present()`. On Linux
the compositor passes it with each submitted layer, and the driver echoes it with the picture so
the headset reprojects precisely. Controller velocities come from a least-squares fit over recent
samples (`driver/src/device/pose_math.h`).

### Refresh rate

The raw `OK` message carries the display refresh rate (`docs/protocol/04-control-messages.md` §7.2).
`--refresh-hz 72|80|90|120` sends it and sets the driver's frame rate to match.

## Latency instrumentation

Every picture from the driver is timed (driver copy, encoder wait, encode, send; server queue and
write), and the server prints p50/p95 on the console. Read these before changing anything to fix
lag. The driver feed wakes the session loop as soon as a picture is queued, so pictures do not wait
for a timer.
