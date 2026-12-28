# Roadmap

What works today, what is missing, and the findings that shape the next steps. The user-facing
status table is in the [README](../README.md).

OpenLink speaks only the protocol of headset software from December 2026, which the headset calls
Disco (`docs/protocol/08-disco.md`). Headsets on this software list new PCs only when they advertise
it, so the older Air Link session was removed.

## Next steps

| Area | State |
| --- | --- |
| SteamVR driver on Disco | Connected (`--steamvr`, `driver_feed.rs`): pictures, tracking, input and state; tested on loopback only. To check with a headset: which tracking entry is which hand (taken as left first), the vertical flip, and the rendered field of view (Quest 3 lenses plus 15%) |
| Controller poses | Decoded from the tracking channel with velocities (`reflect::parse_tracking`); entry 0 and 1 are taken as left and right, entry 2 is always empty |
| Audio | Not built for Disco |
| Haptics | Not built for Disco |
| Hand tracking | The hands and skeleton channels sent nothing in the one recorded session |
| Pairing code on the PC | The headset shows a code the PC cannot compute yet (`08-disco.md`, step 4); pairing is confirmed on the headset only |
| An unanswered state message | The headset sends a state-topic message (version 1, type `0x50`) every second that the PC does not answer; meaning unknown |
| Multi-GPU systems | The driver uses the first GPU, not necessarily the compositor's |
| Packaging | No distribution packages yet |
| NVIDIA | Not supported: needs an NVENC path, since NVIDIA's VA-API driver cannot encode |
| USB (Link cable) | Not planned; Air Link is the target |

## Findings

### Frame timing on the headset's clock

The frame metadata's timing members (deadline, vsync, present and GPU end times) and the picture
timestamp must be on the headset's clock, learned from its clock-sync requests. On the PC's clock the
headset clamped every frame and showed fewer of them (47 against 65 frames a second at 72 Hz).

### Picture packets are numbered within a picture

The second header field of a picture packet counts packets within one picture, and the headset
discards numbers over 2048. Filled with the running picture count, the picture froze after 2048
pictures (28 s at 72 Hz) while tracking went on.

### Throughput over Wi-Fi

About 1% of TCP segments were retransmitted on one Wi-Fi 6 link. With CUBIC the congestion window
stayed at 10 to 19 segments and pictures left at about 20 Mb/s (18 of 72 a second); BBR sent the full
rate. The server asks for BBR on its connection; Linux allows that only once `tcp_bbr` is loaded and
allowed.

### Render pose

SteamVR does not tell a driver which pose a frame was rendered with through `Present()`. On Linux
the compositor passes it with each submitted layer, and the driver echoes it with the picture so
the headset reprojects precisely. Controller velocities come from a least-squares fit over recent
samples (`driver/src/device/pose_math.h`).
