# OpenLink for Millennium (Linux)

A [Millennium](https://steambrew.app) plugin that starts the OpenLink server when Steam starts and stops it
when Steam closes. It also adds an **OpenLink** panel to Steam for pairing a headset (with the code check)
and a few settings.

The plugin does no streaming itself. It runs the `openlink` program in its background mode
(`openlink service`) and talks to it with `openlink ctl <request>` over a socket that only your user can
open (`$XDG_STATE_HOME/openlink/control.sock`, by default `~/.local/state/openlink/control.sock`).

## Install

1. Build the server and put it where the plugin looks for it:

   ```bash
   cargo build --release -p openlink-server
   install -D -m 0755 target/release/openlink ~/.local/share/openlink/bin/openlink
   ```

   The plugin looks in these places, in order: the path set in its settings, `$OPENLINK_BIN`,
   `$XDG_DATA_HOME/openlink/bin/openlink` (by default `~/.local/share/openlink/bin/openlink`),
   `~/.local/bin`, `~/.cargo/bin`, then `PATH`. It only uses a program that answers
   `openlink ctl status` like the OpenLink server.

2. Build and register the SteamVR driver (see `driver/README.md`).

3. Build the plugin straight into Millennium's plugin folder (needs [Bun](https://bun.sh) or npm):

   ```bash
   cd millennium-plugin
   bun install
   bun run build
   ```

   Then enable **OpenLink** under Millennium's plugins in Steam's settings, and restart Steam.

## Use

- **Pairing:** open the OpenLink panel and choose **Pair a headset**. On the Quest, open Quick Settings, then
  Quest Link (Air Link), and pick the PC. The panel shows a code: if it matches the code on the headset,
  choose **Codes match**. When a headset asks to pair, a Steam notification opens the panel. The
  notification never contains the code.
- **Afterwards:** the server waits for the paired headset whenever Steam runs. Start SteamVR or a VR game
  once the panel says it is streaming.
- **Settings:** start with Steam, refresh rate and video bit rate. Restart the server from the panel after
  changing the refresh rate or bit rate.

Without the plugin, the same mode works from a terminal: run `openlink service`, then from a second terminal
`openlink ctl status`, `openlink ctl pair`, `openlink ctl confirm`, `openlink ctl reject`, `openlink ctl cancel` and
`openlink ctl stop`. Each prints one line of JSON.

## Notes

- Neither the service nor the plugin writes the pairing code to a log or a file. The code appears only in
  the `ctl status` answer while a headset is waiting for confirmation. The plugin throws away the
  service's own output.
- If Steam is force-quit, the server keeps running. Stop it with `openlink ctl stop`, or leave it: the next
  Steam start uses it.
- Linux only for now: on Windows, `openlink service` exits with "not implemented". The desktop app in `app/`
  is the Windows route.
- Tested on one Arch-based PC with Millennium 3.7 beta. The server started when Steam started and stopped
  when Steam closed. The pairing panel has not yet been used with a headset.
