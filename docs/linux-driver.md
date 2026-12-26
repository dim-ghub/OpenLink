# SteamVR driver on Linux: how frames reach the driver

Status: findings from the display probe (`driver/linux_probe`) on one PC: SteamVR build
1796954977 on an Arch-based distribution, Wayland session, AMD RDNA2 GPU (RADV), no headset
needed. Nothing here has been tried on NVIDIA or Intel, on X11, or with a game running.

## What does not work

- **`IVRVirtualDisplay`** (the Windows driver's path). SteamVR asks for the component, but the
  Linux compositor never calls `Present()`: it insists on a real display, asks the Wayland
  compositor for a DRM lease, finds none and exits (`VR requires direct mode`,
  `VRInitError_Compositor_CannotDRMLeaseDisplay`).
- **Environment variables set by the driver.** `vrserver` does not start `vrcompositor` with its own
  environment, so a driver cannot switch on a Vulkan layer in the compositor by `setenv`. (Other
  projects inject a capture layer by replacing the `vrcompositor` binary; OpenLink does not need to.)

## What works: driver direct mode with DMA-BUF swap textures

1. The headset exposes `IVRDriverDirectModeComponent` (`Prop_HasDriverDirectModeComponent_Bool`,
   `IsDisplayOnDesktop` and `IsDisplayRealDisplay` false). The compositor then logs
   `Headset is using driver direct mode` and does not look for a display.
2. `CreateSwapTextureSet` arrives with a **Vulkan** format (`nFormat` is a `VkFormat`; 43,
   `VK_FORMAT_R8G8B8A8_SRGB`, at about 2760x2990 per eye with the probe's 1920x2080 request
   and SteamVR's default supersampling).
3. The driver allocates three images per set on its own Vulkan device, exportable as DMA-BUFs with
   an explicit DRM format modifier (`VK_EXT_image_drm_format_modifier`), limited to the modifiers
   SteamVR accepts, and registers each with **`IVRIPCResourceManagerClient_004::ImportDmabuf`**. The
   returned handles go back in the `SwapTextureSet_t`.
4. `SubmitLayer` names our handles per eye with the pose each layer was rendered with; `Present`
   follows (its sync handle is 0). The driver read the left eye back through a foreign-queue
   acquire and saw the SteamVR dashboard, upright, with correct colours.

Details that cost time:

- The bundled `openvr_driver.h` (SDK 2.5.1) predates the DMA-BUF calls. `src/linux/
  ipc_resource_manager.h` declares version 004 from SDK 2.18.4, and the driver must list that
  version in `GetInterfaceVersions()`: SteamVR only hands out versions a driver declares
  (Valve's own `vrlink` and `lighthouse` drivers declare 004).
- The resource manager is not reachable during the provider's `Init` (error 300,
  `VRInitError_IPC_ServerInitFailed`); fetch it on first use in `CreateSwapTextureSet`.
- Without a real display nothing paces the compositor: it ran at about 170 frames per second
  until `PostPresent` slept to the next display period.
- SteamVR accepted 11 DRM formats (including `AB24`, `XB24`, `NV12`, `P010`) and 7 modifiers for
  `AB24` on this GPU; Vulkan offered 4 single-plane modifiers that render and export.
- `vrserver` (and so the driver) runs inside Steam's container runtime (pressure-vessel): its
  `/usr` is the runtime's, and of `/run/user/<uid>` it only sees the D-Bus, PipeWire, Pulse and
  Wayland sockets. The home directory is shared. The driver-link token therefore cannot live in
  `$XDG_RUNTIME_DIR` on Linux, and host libraries (ffmpeg) are not visible to the driver; the
  graphics stack (Vulkan) is.
- A driver crash puts it, and possibly other drivers loaded at the time, into SteamVR's safe mode
  (`blocked_by_safe_mode` in the driver's section of `steamvr.vrsettings`).

## Encoder (VA-API, libva directly)

`src/linux/vaapi_encoder.cpp` imports the eye images as VA surfaces (DRM PRIME 2 with the
image's modifier), places both eyes side by side in one NV12 picture with the video processor
(scaling and sRGB to BT.601 limited range in one pass), and encodes HEVC Main with
application-packed VPS/SPS/PPS and slice headers (`src/linux/hevc_headers.cpp`, unit tested by
`tests/hevc_headers_test.cpp`). Pictures are IDR (every picture when `intra_only`) or P pictures
predicting from the previous one; rate control is VBR capped at the requested rate, because CBR
on radeonsi pads every picture with filler data up to the budget. Before encoding it waits
(at most 50 ms) on the image's implicit fence (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`).

Measured with `tests/vaapi_encoder_probe.cpp` on one AMD RX 6700 XT (radeonsi, Mesa 26.3):
two 1832x1920 linear images, a 3664x1920 picture, 120 pictures at 100 Mb/s. Both intra-only
and IDR+P streams decode with ffmpeg with no errors, and decoded pictures show the expected
content (eyes in the right halves, moving box at the expected position). Encode time per
picture including the video processor: about 9.4 ms average, 16 to 22 ms worst. Not measured:
tiled (non-linear) images, other GPUs (Intel), images rendered by the compositor, the headset.

## The driver (`driver.cpp` on Linux)

The same device model as on Windows (headset, controllers, input, haptics, poses); the display is
`src/linux/direct_display.cpp`, a direct-mode component on the headset device, instead of the
display redirect with a virtual display. The manifest on Linux has `redirectsDisplay` false
(`driver/linux_manifest`). Per frame: the compositor's first layer gives both eye images, their
bounds and the head pose it rendered with; `Present()` hands that to a worker thread that encodes
it (newest frame wins) and sends it over the driver link. The pose goes through the same
`RenderMatch` as on Windows, so the echoed pose is the tracking sample the picture was rendered
from. `PostPresent()` paces the compositor to the refresh rate, one period after the previous
wake (pacing to fixed period boundaries halved the rate whenever a frame ran slightly late).
The encoder uses the GPU the images live on (`VK_EXT_physical_device_drm`; `OPENLINK_VAAPI_DEVICE`
overrides). The token file is under the home directory, `$XDG_STATE_HOME/openlink` or
`~/.local/state/openlink`, because vrserver's `/run/user` is private to its container.

Verified on one AMD RX 6700 XT, SteamVR on Wayland, with a stand-in for the server (a script that
speaks the driver link, sends a fixed head pose so the compositor renders, and saves the pictures;
not in the repository) and with the real server (link up; no headset was available):

- SteamVR loads the driver, the compositor renders into its images (about 2752x2980 per eye,
  modifier 0x200000018801b03, swap sets recreated mid-session at a new size without trouble),
  and the driver encodes 3840x2080 pictures at the full 72 Hz: over 20 s, 1401 of 1405 presented
  frames were encoded and sent, about 120 kB per picture (VBR, 100 Mb/s cap).
- 1500 captured pictures decode with ffmpeg with no errors; a decoded picture shows the SteamVR
  home and dashboard in both eyes, upright, in stereo. The dashboard is in the scene layer, so
  overlays seem to be composited by SteamVR before the driver gets the frame.
- The echoed pose was matched exactly for almost every picture (1186 exact, 10 close, 5 estimated).
- Two faults found and fixed: the encoder thread held the swap-set lock for the whole encode, which
  blocked the compositor's next frame (58 Hz instead of 72); and after the server was restarted
  the first pictures were predicted from pictures the new server never had. The link client now
  asks for a keyframe on every new connection (this applies on Windows too).

Not yet done or not verified: the headset (nothing on a Quest yet), games (only the SteamVR home
was rendered), controllers and haptics on Linux, the latency of the encode on a busy GPU, other GPUs.
NVIDIA: its VA-API driver decodes only, so NVIDIA on Linux would need NVENC.
