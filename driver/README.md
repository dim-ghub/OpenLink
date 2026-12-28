# OpenLink SteamVR driver

The OpenVR side of OpenLink. It presents the headset and both controllers to SteamVR, takes the
compositor's frames, encodes them on the GPU and hands them to the server. It talks to the server
over the loopback driver link described in [`docs/driver-link.md`](../docs/driver-link.md) and has
no network protocol of its own: pairing, the headset session, encryption and tracking decode all
live in the server.

## Layout

| Path | Contents |
| --- | --- |
| `src/driver.cpp` | Device provider, headset, controllers, input components, haptics |
| `src/device/pose_math.h` | Pose, velocity and button mapping (pure, unit tested) |
| `src/link/` | Driver link codec and socket client |
| `src/linux/` | Direct-mode display, DMA-BUF images and the VA-API HEVC encoder ([`docs/linux-driver.md`](../docs/linux-driver.md)) |
| `src/video/` | Encoder settings and bit-rate control |
| `tests/` | Unit tests, the interop client, and GPU probes run by hand |
| `manifest/` | The driver manifest, default settings and controller input profile |

## Build

Needs CMake, a C++17 compiler, pkg-config, and the Vulkan and libva headers.

```bash
cmake -S driver -B build/driver -DCMAKE_BUILD_TYPE=Release
cmake --build build/driver
ctest --test-dir build/driver
```

Install and register it with SteamVR:

```bash
cmake --install build/driver --prefix ~/.local/share/openlink/driver
~/.local/share/Steam/steamapps/common/SteamVR/bin/vrpathreg.sh adddriver ~/.local/share/openlink/driver/openlink
```

The driver registers its devices only while an OpenLink server is running (it looks for the
server's token file), so it stays out of the way of other headsets.

### Tests

`ctest` runs the pure tests (link codec against the golden vectors, pose math, HEVC headers, bit-rate
control, token-file parsing). The interop test runs the C++ link client against the Rust listener:

```bash
OPENLINK_CPP_INTEROP_EXE=$PWD/build/driver/interop_client \
  cargo test -p openlink-server --test cpp_interop -- --ignored
```

Two probes need a GPU and are run by hand: `dmabuf_images_probe` allocates and reads back an
exportable image, and `vaapi_encoder_probe <out.hevc>` encodes a test stream for checking with
ffmpeg.

## Settings

Edit `resources/settings/default.vrsettings` in the installed driver folder, then restart SteamVR.
The server's `--refresh-hz`, `--video-mbps` and `--eye-size` options override `fps`,
`bitrate_mbps` and the eye size.

| Key | Default | Meaning |
| --- | --- | --- |
| `fps` | 72 | Frame rate, also used as the display refresh rate. |
| `eye_width`, `eye_height` | 1920, 2080 | Picture size per eye (both eyes are sent side by side), rounded to 16. |
| `bitrate_mbps` | 100 | Highest average bit rate. Capped at what fits one frame per picture. |
| `intra_only` | 0 | 1 makes every picture a keyframe: more robust, much less efficient. |
| `min_qp` | 14 | Quality floor, 0 to 51 (lower is sharper). Use about 36 with `intra_only`. |
| `floor_offset_m` | 1.6 | Height added to every pose until the headset reports its floor (always, if `floor_from_headset` is 0). |
| `floor_from_headset` | 1 | Use the floor height the headset reports (needs the server's `--floor`). |
| `exact_pose` | 1 | Echo the head pose SteamVR rendered each picture with. 0 uses `render_pose_age_ms` instead. |
| `render_pose_age_ms` | -1 | With `exact_pose` 0: how old the echoed pose is. -1 means one frame plus 4 ms. |
| `photon_latency_ms` | 25 | Time from SteamVR's display moment to light reaching the eyes. Raise it if controllers lag behind your hands, lower it if they overshoot. |
| `controller_prediction_gain` | 1.0 | Scale on controller velocities used for prediction; 0 turns prediction off. |
| `head_prediction` | 0 | The same for the head. |
| `render_lead_ms` | 0 | With head prediction: moves the echoed pose ahead to match SteamVR's extrapolation. |
| `controller_velocity` | 1 | 1 estimates controller velocities from recent poses; 0 uses the headset's reported velocities. |
| `velocity_smoothing` | 0.4 | 0.05 to 1: how quickly the velocity estimate follows new samples (lower is smoother). |
| `pose_age_compensation` | 1.0 | 0 to 1: how much of a sample's age SteamVR extrapolates over. |
| `controller_pitch_left_degrees`, `controller_pitch_right_degrees` | 45 | Rotation from the headset's controller grip frame to OpenVR's. |
| `controller_offset_x_m`, `_y_m`, `_z_m` | 0, 0.024, -0.044 | Where the controller model sits relative to the reported pose, in the controller's frame (right hand; X is mirrored for the left). The default matches Valve's Steam Link. |
| `quit_after_headset_left_s` | 10 | Close SteamVR this many seconds after the headset ends its session (its Disconnect button). Negative keeps SteamVR running. |

The driver logs `OpenLink input <hand> pressed=0x...` to SteamVR's `vrserver` log whenever a
hand's pressed buttons change.

## Known limitations

- Only the scene layer of each frame is encoded; overlays drawn over a running game (such as the
  SteamVR dashboard) are not composited.
- A picture is sent as one message, at most 700 KB. The bit rate is steered between pictures to
  stay under that (`src/video/rate_control.h`); a picture that is still too large is dropped and
  followed by a keyframe. The headset takes larger pictures, but they take too long over Wi-Fi.
- Display geometry (field of view, no lens distortion) approximates a Quest 3 and is not
  calibrated.
- The play area given to SteamVR is a hidden 3 m square around where the head first appears
  (`src/device/chaperone.h`), so SteamVR never asks for Room Setup. It is not the headset's own
  boundary.
- The controllers use their own SteamVR type, `openlink_touch`, which games treat as Touch
  controllers. Its input profile is built at start from SteamVR's own Touch files (none are
  shipped), with the system button moved from the left menu button to the right Meta button.
- With several GPUs, the driver uses the first one rather than the one the compositor uses.

## License

The OpenVR headers are from Valve's OpenVR SDK (BSD 3-clause); see `LICENSE.openvr`.
