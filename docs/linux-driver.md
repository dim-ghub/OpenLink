# SteamVR driver on Linux: display and encoding

How frames get from SteamVR's Linux compositor to the encoder. Tested with SteamVR on a Wayland
session with an AMD RDNA2 GPU (RADV, radeonsi); other GPUs, X11 and game workloads have not been
tested.

## Why not a virtual display

On Linux the compositor never calls `IVRVirtualDisplay::Present()`. It insists on a real display,
asks the Wayland compositor for a DRM lease, finds none and exits (`VR requires direct mode`,
`VRInitError_Compositor_CannotDRMLeaseDisplay`).

A driver also cannot change the compositor's environment: `vrserver` does not start
`vrcompositor` with its own environment, so a Vulkan capture layer cannot be enabled by `setenv`.

## Direct mode with DMA-BUF swap textures

1. The headset device exposes `IVRDriverDirectModeComponent`
   (`Prop_HasDriverDirectModeComponent_Bool`, with `IsDisplayOnDesktop` and `IsDisplayRealDisplay`
   false). The compositor logs `Headset is using driver direct mode` and does not look for a
   display. The manifest sets `redirectsDisplay` to false.
2. `CreateSwapTextureSet` arrives with a Vulkan format (`nFormat` is a `VkFormat`, typically
   `VK_FORMAT_R8G8B8A8_SRGB`). The size includes SteamVR's supersampling, so it is usually larger
   than the requested eye size.
3. The driver allocates three images per set on its own Vulkan device, exportable as DMA-BUFs with
   an explicit DRM format modifier (`VK_EXT_image_drm_format_modifier`), restricted to the
   modifiers SteamVR accepts, and registers each with
   `IVRIPCResourceManagerClient_004::ImportDmabuf`. The returned handles go back in the
   `SwapTextureSet_t`.
4. `SubmitLayer` names those handles per eye, with the pose each layer was rendered with; `Present`
   follows (its sync handle is 0).

Implementation notes:

- The bundled `openvr_driver.h` (SDK 2.5.1) predates the DMA-BUF calls.
  `src/linux/ipc_resource_manager.h` declares version 004 from SDK 2.18.4, and the driver lists
  that version in `GetInterfaceVersions()`: SteamVR only hands out interface versions a driver
  declares.
- The resource manager is not available during the provider's `Init` (error 300,
  `VRInitError_IPC_ServerInitFailed`); it is fetched on first use in `CreateSwapTextureSet`.
- Without a real display nothing paces the compositor, so `PostPresent()` sleeps until one period
  after the previous wake. Pacing to fixed period boundaries instead halves the rate whenever a
  frame runs slightly late.
- `vrserver`, and so the driver, runs inside Steam's container runtime (pressure-vessel). Its `/usr`
  is the runtime's, and of `/run/user/<uid>` it sees only the D-Bus, PipeWire, Pulse and Wayland
  sockets. The home directory is shared, so the driver-link token file lives in
  `$XDG_STATE_HOME/openlink` (default `~/.local/state/openlink`). Host libraries such as ffmpeg are
  not visible to the driver; the graphics stack (Vulkan, libva) is.
- A driver crash can put it, and other drivers loaded at the time, into SteamVR's safe mode
  (`blocked_by_safe_mode` in the driver's section of `steamvr.vrsettings`).

## Per-frame flow

The compositor's first layer gives both eye images, their bounds and the head pose they were
rendered with. `Present()` hands that to a worker thread (the newest frame wins) and returns at
once. The worker encodes the frame and sends it over the driver link with the render pose, so the
headset can reproject with the exact pose the picture was rendered from.

Only the scene layer is encoded. In tests the SteamVR dashboard appeared in the scene layer, so
SteamVR seems to composite its own overlays before the driver gets the frame; overlays drawn over
a running game have not been checked.

## Encoder (VA-API through libva)

`src/linux/vaapi_encoder.cpp`:

- imports the eye images as VA surfaces (DRM PRIME 2 with the image's modifier);
- places both eyes side by side in one NV12 picture with the video processor (scaling and sRGB to
  BT.601 limited range in one pass);
- encodes HEVC Main with application-packed VPS, SPS, PPS and slice headers
  (`src/linux/hevc_headers.cpp`, unit tested by `tests/hevc_headers_test.cpp`).

Pictures are IDR (every picture with `intra_only`) or P pictures predicting from the previous one.
Rate control is VBR capped at the requested rate: CBR on radeonsi pads every picture with filler
data up to the budget. Before encoding, the worker waits at most 50 ms on the image's implicit
fence (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`). The link client requests a keyframe on every new
connection, so a restarted server never receives a P picture first.

The encoder uses the GPU the images live on (`VK_EXT_physical_device_drm`);
`OPENLINK_VAAPI_DEVICE` overrides the render node.

NVIDIA's VA-API driver can only decode, so NVIDIA GPUs are not supported.

## Measurements

On an RX 6700 XT (Mesa 26.3):

- `tests/vaapi_encoder_probe.cpp`, two 1832x1920 eyes in a 3664x1920 picture at 100 Mb/s: about
  9.4 ms per picture on average including the video processor, 16 to 22 ms worst case. Intra-only
  and IDR+P streams decode with ffmpeg without errors.
- In SteamVR with a stand-in server: 3840x2080 pictures at the full 72 Hz (1401 of 1405 presented
  frames encoded and sent over 20 s, about 120 kB per picture). The captured pictures decode
  cleanly and show the SteamVR home in both eyes. The echoed pose matched the render pose exactly
  for almost every picture.
