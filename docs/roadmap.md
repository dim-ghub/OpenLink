# Roadmap

What works today, what is missing, and the findings that shape the next steps. The user-facing
status table is in the [README](../README.md).

OpenLink speaks only the protocol of headset software from December 2026, which the headset calls
Disco (`docs/protocol/08-disco.md`). Headsets on this software list new PCs only when they advertise
it, so the older Air Link session was removed.

## Next steps

| Area | State |
| --- | --- |
| SteamVR driver on Disco | Works on one Quest 3 (`--steamvr`, `driver_feed.rs`): SteamVR Home and games at 72 Hz, controllers, the dashboard on the right Meta button. Picture quality and controller prediction are not tuned |
| Controller poses | Decoded from the tracking channel (`reflect::parse_tracking`): entry 0 is left, 1 right, 2 always empty |
| Passthrough | Not built. Setting `envBlendMode` in the frame data alone did not show the room (below) |
| Audio | Microphone to the PC works (`--microphone`, `virtual_mic.rs`: a PipeWire null sink fed by `pw-cat`, exposed through a remapped source). PC sound to the headset is not built: blocks sent on the audio channel are not played, like haptics (`08-disco.md`) |
| Haptics | Commands are built and sent (`disco_haptics.rs`, `--test-haptics`), but the headset does not act on them yet (`08-disco.md`, Haptics) |
| Hand tracking | The hands and skeleton channels sent nothing in the one recorded session |
| Pairing code on the PC | The headset shows a code the PC cannot compute yet (`08-disco.md`, step 4); pairing is confirmed on the headset only |
| Multi-GPU systems | The driver uses the first GPU, not necessarily the compositor's |
| Packaging | An Arch PKGBUILD (`packaging/arch`), built and tested offline; the package has not been installed and run |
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

### Field of view

OpenVR's projection gives the top tangent first and the bottom second, with negative meaning up;
the pictures go to the headset bottom-up, so the vertical pair of the headset's field of view has
to be swapped (`Display::projection` in `driver/src/driver.cpp`). With the headset's order the
picture showed an inverted perspective: near things looked small and far ones large.

### Tracking times are on the PC's clock

The headset sends tracking poses with their times already on the PC's clock (it learns the
offset from the server's clock-sync replies), unlike the picture timing, which is on the
headset's. Taking the poses' age against the headset clock gave them a wrong age and made
the controllers float; against the PC clock they are 5 to 6 ms old.

### Controller model

SteamVR draws its Quest controller model from the model's origin. Placed at the pose the headset
reports, the model sat low and close to the hand. Valve's Steam Link (same model) was compared on
one Quest 3: the point a twisting wrist turns about lay 2.4 cm lower and 4.4 cm further back in
the reported frame than in Steam Link's, the same for both hands, and two controllers pressed
together showed the same relative rotation in both, so Steam Link applies no tilt. The driver now
moves the model by that offset (`dev::kModelOffset`). The OpenXR grip component in the model file
did not fit: moving the model by it put the controllers too high and tilted.

### Room Setup and the dashboard button

SteamVR starts Room Setup when the headset has no play area. The driver publishes a hidden 3 m
play area through `Prop_DriverProvidedChaperoneJson_String` when the headset activates, which
stops that and lets floor tools (WayVR's floor fix) commit a new floor; without collision bounds
those commits fail with "Unable to parse perimeter".

The right Meta button reaches the PC (`0x0100_0000` in the device input). SteamVR keeps one input
profile per controller type and the Oculus driver's wins for `oculus_touch`, so the controllers
have their own type, `openlink_touch`, in compatibility mode with Touch. Its profile is built at
start from SteamVR's Touch files, with the system button on the right Meta button.

### Passthrough

The frame data has an `envBlendMode` member (`::xrs::XrsEnvironmentBlendMode`, 4 bytes; the
headset's enum is invalid, opaque, additive, alpha blend) and a `passthroughLayerId` (`uint64_t`).
Sending additive in every picture's frame data did not show the room on one Quest 3, so the
session probably has to enable passthrough first. SteamVR's own room-view button appears when
the headset sets `Hmd_SupportsChromaKeyPassthrough_Bool` (2119), but it sends the driver no event:
Steam Link implements an internal interface for it that is not public.

### Picture size

Disco carries a picture as one message, and the 262,140-byte limit of the old Air Link frames does
not apply. On one Quest 3, with one large picture in twelve at 72 Hz, every picture of 390 KB, 1 MB
and 1.6 MB was received and decoded (headset log: "Total frames received from ULL", 72 a second).
From 1 MB on, fewer arrived on time (58 and 51 of 72 a second shown), the time such a picture takes
over Wi-Fi. The driver's limit is now 700 KB, so a requested 100 Mb/s is no longer cut back
whenever a scene's pictures approach 255 KB.

