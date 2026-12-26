# OpenLink

**Wireless PC VR for Meta Quest, without Meta's PC software.**

OpenLink is an open source implementation of the PC side of Air Link, written in Rust with a C++ SteamVR
driver. Your Quest connects to it through the headset's built-in Air Link menu, so there is nothing to
install on the headset. Games run in SteamVR on your PC, on Linux or Windows.

> [!WARNING]
> OpenLink is alpha software. It has been tested on few headsets and PCs, and things will break. Please
> report what you find.

## Features

- **Native Air Link protocol.** Your Quest sees the PC in Quick Settings › Quest Link and connects as it
  would to Meta's software. No sideloaded app, no developer mode.
- **SteamVR driver.** Headset, both controllers (buttons, sticks, triggers, touch) and the SteamVR
  dashboard.
- **Hardware video encoding.** HEVC through VA-API on Linux and Media Foundation on Windows. The GPU copies
  each picture directly; it never goes through system memory.
- **Linux first-class.** Runs with SteamVR's Linux compositor (direct mode with DMA-BUF), keeps pairing
  credentials in the Secret Service keyring, and can start with Steam through a
  [Millennium](https://steambrew.app) plugin.
- **Windows.** A desktop app with an installer, a setup wizard and a Steam library. Headset audio and
  microphone are meant to appear as a USB audio device (via
  [usbip-win2](https://github.com/vadimgrn/usbip-win2)); this works on Windows itself but has not yet
  been tried with a headset.
- **Safe by default.** No `unsafe` Rust. The pairing code is never written to a log or a file. Credentials
  stay in your OS's secret storage. Logs go only to stderr.

## Status

| | Linux | Windows |
| --- | --- | --- |
| Pairing | Works | Works |
| Reconnecting after a drop | Untested | Untested |
| Head and controller tracking | Works | Works |
| Games in SteamVR | Driver works in SteamVR; not yet played with a headset | Played (Beat Saber) |
| Video encoding | VA-API (tested on AMD) | Media Foundation (tested on NVIDIA) |
| Haptics | Untested | Untested |
| Headset audio and microphone | Not yet | Built; not yet tried with a headset |
| Start with Steam | Millennium plugin | Desktop app |

Tested with the Quest 3. Other Quest models, GPUs and distributions are untested. Reports in either
direction are welcome.

## Requirements

- A Meta Quest headset with Air Link, on the same network as the PC. Use 5 GHz or 6 GHz Wi-Fi; the PC is
  best on a wired connection.
- Steam with SteamVR.
- A GPU with a hardware HEVC encoder:
  - Linux: VA-API (Mesa on AMD or Intel).
  - Windows: Media Foundation (NVIDIA, AMD or Intel drivers).

## Install

### Linux

There are no packages yet, so build from source.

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

### Windows

Build the desktop app and its installer with `scripts/build-app.ps1`; see [`driver/README.md`](driver/README.md)
for the driver on its own. The installer registers the driver, adds a firewall rule and guides you
through the optional audio driver.

## Usage

**Pair once.** Run the following, then on the Quest open Quick Settings › Quest Link, turn on Air Link and
pick your PC:

```bash
openlink pair --driver-link
```

Check that the code on the headset matches the one in your terminal, then confirm on both.

**Then, every time:**

```bash
openlink run --driver-link
```

Then start SteamVR or a VR game from Steam. `openlink run` waits for the headset, reconnects if the link
drops, and stops with Ctrl-C.

Other useful commands:

| Command | What it does |
| --- | --- |
| `openlink status` | Show the paired headset |
| `openlink forget` | Remove the pairing and its credentials |
| `openlink doctor` | Check this PC for everything OpenLink needs (changes nothing) |
| `openlink service` / `openlink ctl` | Background mode for front ends such as the Steam plugin |

Common options for `pair` and `run`:

| Option | What it sets |
| --- | --- |
| `--refresh-hz 72\|80\|90\|120` | Display refresh rate |
| `--video-mbps N` | Video bit rate |
| `--eye-size WxH` | Resolution per eye |
| `--audio` | Headset audio and microphone |

`openlink help run` lists every option.

## How it works

```mermaid
flowchart LR
    Q[Quest] <-->|Air Link over Wi-Fi| S[openlink server]
    S <-->|local link| D[SteamVR driver]
    D <--> V[SteamVR and games]
```

- The **server** (`crates/`) pairs with the headset over TLS and serves the streaming session: tracking
  and input in, video, audio and haptics out.
- The **driver** (`driver/`) presents the headset and controllers to SteamVR. It also takes the
  compositor's frames and encodes them on the GPU.
- The two talk over a loopback socket that only your user can open.

| Path | Contents |
| --- | --- |
| `crates/openlink-proto` | Wire formats: framing, encryption envelope, tracking, audio, video metadata. Pure code with no I/O |
| `crates/openlink-tls` | The TLS 1.2 server used for pairing |
| `crates/openlink-server` | The `openlink` program |
| `driver/` | The SteamVR driver (C++) |
| `app/` | The Windows desktop app (Tauri) |
| `millennium-plugin/` | Steam integration for Linux |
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
the protocol research and wrote the server and Windows driver. It is still under the MIT license.

## License and disclaimer

[MIT](LICENSE).

OpenLink is an independent project. It is not affiliated with, endorsed by or supported by Meta Platforms,
Inc. or Valve Corporation. "Meta", "Quest" and "Air Link" are trademarks of Meta Platforms, Inc.; "Steam"
and "SteamVR" are trademarks of Valve Corporation. The software comes with no warranty.
