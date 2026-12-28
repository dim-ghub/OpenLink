<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/openlink-mark-dark.svg">
    <img src="assets/logo/openlink-mark-light.svg" alt="OpenLink logo" width="128">
  </picture>
</p>

# OpenLink

**Wireless PC VR for Meta Quest, without Meta's PC software.**

OpenLink is an open source implementation of the PC side of Air Link, written in Rust with a C++ SteamVR
driver. Your Quest connects to it through the headset's built-in Air Link menu, so there is nothing to
install on the headset. Games run in SteamVR on your Linux PC.

> [!WARNING]
> OpenLink is alpha software. It has been tested on few headsets and PCs, and things will break. Please
> report what you find.

## Features

- **Native Air Link protocol.** Your Quest sees the PC in Quick Settings › Quest Link and connects as it
  would to Meta's software. No sideloaded app, no developer mode. OpenLink speaks the protocol of the
  headset software released in December 2026; older headset software is not supported.
- **SteamVR driver.** Headset, both controllers (buttons, sticks, triggers, touch) and the SteamVR
  dashboard.
- **Hardware video encoding.** HEVC through VA-API. The compositor renders into DMA-BUF images that the
  encoder reads directly; pictures never go through system memory.
- **Fits into a Linux desktop.** The PC's identity key lives in the Secret Service keyring, and a
  [Millennium](https://steambrew.app) plugin starts OpenLink with Steam and handles pairing from the
  Steam UI.
- **Safe by default.** No `unsafe` Rust. You confirm pairing on the headset, and the PC never handles the
  code. Keys stay in your OS's secret storage. Logs go only to stderr.

## Status

| Feature | Status |
| --- | --- |
| Pairing (confirmed on the headset) | Works |
| Reconnecting a paired headset | Works |
| Head tracking | Works |
| Controller buttons, sticks and triggers | Works in SteamVR games. The right Meta button opens the SteamVR dashboard; the left menu button goes to the game |
| Controller tracking | Works. The controller model sits where Valve's Steam Link puts it (measured on one Quest 3) |
| Room setup | Not needed: OpenLink gives SteamVR a hidden play area, so Room Setup does not start, and floor tools such as WayVR's floor fix work |
| Video (test pattern from the server) | Works: about 65 frames a second at 72 Hz |
| Games in SteamVR | Works (`--steamvr`): SteamVR Home and games at 72 Hz |
| Passthrough | Not yet |
| Haptics | Not yet: commands are sent, but the headset does not act on them |
| Microphone | Works with `--microphone`: the headset microphone becomes the PC input device "OpenLink-microphone" (PipeWire). Checked on one Quest 3 by recording it, not yet with a voice call |
| Headset audio (PC sound in the headset) | Not yet |
| Start with Steam | Plugin updated for the new pairing; untested |

Tested with a Quest 3 and an AMD GPU. Other Quest models, GPUs and distributions are untested. Reports
in either direction are welcome.

Windows and NVIDIA GPUs are not supported at the moment. NVIDIA's VA-API driver cannot encode.

## Requirements

- A Meta Quest headset with Air Link, on the same network as the PC. Use 5 GHz or 6 GHz Wi-Fi; the PC is
  best on a wired connection.
- Steam with SteamVR.
- A GPU with VA-API HEVC encoding (Mesa on AMD or Intel).
- For full frame rates over Wi-Fi, BBR congestion control must be allowed (OpenLink asks for it on its
  own connection and warns when it cannot have it):

  ```bash
  sudo modprobe tcp_bbr
  sudo sysctl net.ipv4.tcp_allowed_congestion_control="reno cubic bbr"
  ```

  These last until reboot; make them permanent the way your distribution does boot settings.

## Install

On Arch Linux, [`packaging/arch/PKGBUILD`](packaging/arch/PKGBUILD) builds a package from the main
branch (`makepkg -si` in that folder). It installs `openlink` and puts the SteamVR driver in
`/opt/openlink/driver/openlink`. Register that folder with step 3's `vrpathreg.sh` command, since
SteamVR's container sees `/opt` but not `/usr`. Otherwise build from source:

1. **Install the build tools.** You need Rust (1.85 or newer), CMake, a C++17 compiler, pkg-config, and the Vulkan
   and libva headers. On Arch:

   ```bash
   sudo pacman -S --needed rust cmake gcc pkgconf vulkan-headers vulkan-icd-loader libva
   ```

2. **Build and install the server:**

   ```bash
   cargo build --release -p openlink-server
   install -Dm755 target/release/openlink ~/.local/bin/openlink
   ```

3. **Build the SteamVR driver and register it:**

   ```bash
   cmake -S driver -B build/driver -DCMAKE_BUILD_TYPE=Release
   cmake --build build/driver
   cmake --install build/driver --prefix ~/.local/share/openlink/driver
   ~/.local/share/Steam/steamapps/common/SteamVR/bin/vrpathreg.sh adddriver ~/.local/share/openlink/driver/openlink
   ```

4. **Optional: start with Steam.** See [`millennium-plugin/`](millennium-plugin/README.md).

## Usage

**Pair once.** Run the following, then on the Quest open Quick Settings › Quest Link, turn on Air Link and
pick OpenLink. Confirm the code the headset shows there.

```bash
openlink pair
```

**Then, every time:**

```bash
openlink run
```

`openlink run` waits for a paired headset, serves it again each time it reconnects, and stops with
Ctrl-C. Both show a moving test pattern (or a file given with `--video`). With `--steamvr` they
stream SteamVR instead: start the server first, then SteamVR, so the driver reads the picture size,
refresh rate and bit rate the server offers the headset. Add `--launch-steamvr` and the server
starts SteamVR itself when a headset connects (the Steam plugin does this).

Other useful commands:

| Command | What it does |
| --- | --- |
| `openlink status` | Show whether this PC has an identity headsets can pair with |
| `openlink forget` | Delete this PC's identity; every headset must pair again |
| `openlink service` / `openlink ctl` | Background mode for front ends such as the Steam plugin |

Common options for `pair` and `run`:

| Option | What it sets |
| --- | --- |
| `--refresh-hz 72\|80\|90\|120` | Display refresh rate |
| `--bitrate-mbps N` | Test pattern bit rate |
| `--show-input` | Print controller buttons and touches as they change |
| `--steamvr` | Stream SteamVR instead of the test pattern |
| `--launch-steamvr` | With `--steamvr`: start SteamVR when a headset connects |
| `--microphone` | Offer the headset microphone to PC applications (needs `pactl` and `pw-cat`) |

`openlink help run` lists every option.

## How it works

```mermaid
flowchart LR
    Q[Quest] <-->|Air Link over Wi-Fi| S[openlink server]
    S <-->|local link| D[SteamVR driver]
    D <--> V[SteamVR and games]
```

- The **server** (`crates/`) talks to the headset over one TLS connection: tracking and input in,
  video out (`docs/protocol/08-disco.md`).
- The **driver** (`driver/`) presents the headset and controllers to SteamVR. It also takes the
  compositor's frames and encodes them on the GPU.
- The two talk over a loopback socket that only your user can open. The server does not use this link
  yet with the new headset protocol.

| Path | Contents |
| --- | --- |
| `crates/openlink-proto` | Wire formats: messages, typed encoding, video packets, tracking and input. Pure code with no I/O |
| `crates/openlink-tls` | The TLS 1.2 server for the headset connection |
| `crates/openlink-server` | The `openlink` program |
| `driver/` | The SteamVR driver (C++) |
| `millennium-plugin/` | Steam integration (Millennium plugin) |
| `docs/` | Protocol and design notes |

## Building and testing

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cmake -S driver -B build/driver && cmake --build build/driver && ctest --test-dir build/driver
```

The tests are deterministic and need no headset. Anything about real hardware (a headset, a GPU or
SteamVR) has to be tried by hand. Please say in a pull request what you tested and on what.

## Contributing

Issues and pull requests are welcome. Reverse engineering, testing on hardware this project hasn't seen,
packaging and documentation are all especially useful.

Never post private keys, certificates, packet captures or device serial numbers in issues or pull
requests.

## Credits

OpenLink is a hard fork of [Unlink](https://github.com/unlink-org/Unlink) by unlink-org, which first did
the protocol research and wrote the original server and driver. It is still under the MIT license.

## License and disclaimer

[MIT](LICENSE).

OpenLink is an independent project. It is not affiliated with, endorsed by or supported by Meta Platforms,
Inc. or Valve Corporation. "Meta", "Quest" and "Air Link" are trademarks of Meta Platforms, Inc.; "Steam"
and "SteamVR" are trademarks of Valve Corporation. The software comes with no warranty.
