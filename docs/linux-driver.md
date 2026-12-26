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
  projects inject a capture layer by replacing the `vrcompositor` binary; Unlink does not need to.)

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

## Not yet done

- Synchronisation: the probe read a frame after `Present` without an explicit fence. The real
  driver should take the image's implicit fence (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`) before
  encoding.
- Encoding: VA-API can import the same DMA-BUF (RGB to NV12 in the video processor, then HEVC);
  not written. ffmpeg's libraries are not available inside the container, so either libva is used
  directly or the encoder runs outside `vrserver`.
- The real driver (`driver.cpp`) still builds only on Windows; its display and encoder parts need
  Linux counterparts, and the token-file location needs a home-directory default on Linux.
