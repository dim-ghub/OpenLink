// Linux-only part of SteamVR's driver API that the bundled openvr_driver.h (SDK 2.5.1) predates:
// IVRIPCResourceManagerClient_004 with its DMA-BUF calls, copied from Valve's openvr_driver.h of
// SDK 2.18.4 (BSD-3-Clause, see driver/LICENSE.openvr). The declaration order of the virtual
// functions is the ABI, so it must match that header exactly.
//
// A direct-mode driver on Linux allocates its own DMA-BUF images, registers them here with
// ImportDmabuf and returns the handles from CreateSwapTextureSet; the compositor renders into them.
// Verified against SteamVR on Linux (one AMD GPU) by the display probe (driver/linux_probe); see
// docs/linux-driver.md.
#pragma once

#include <cstdint>
#include <cstring>
#include <iterator>

#include "openvr_driver.h"

namespace ulnk::linux_vr {

#pragma pack(push, 8)
constexpr uint32_t kMaxDmabufPlanes = 4;

struct DmabufPlane {
    uint32_t offset;
    uint32_t stride;
    int32_t fd;  // dup'ed by SteamVR, not consumed
};

struct DmabufAttributes {
    void* next = nullptr;  // must be null
    uint32_t width = 0;
    uint32_t height = 0;
    uint32_t depth = 1;
    uint32_t mip_levels = 1;
    uint32_t array_layers = 1;
    uint32_t sample_count = 1;
    uint32_t drm_format = 0;    // DRM_FORMAT_*
    uint64_t drm_modifier = 0;  // DRM_FORMAT_MOD_*
    uint32_t plane_count = 0;
    DmabufPlane plane[kMaxDmabufPlanes]{};
};
#pragma pack(pop)

class IPCResourceManager {
public:
    virtual bool NewSharedVulkanImage(uint32_t format, uint32_t width, uint32_t height, bool renderable, bool mappable,
                                      bool depth_stencil, bool compute_access, bool mutable_format, uint32_t mip_levels,
                                      uint32_t array_layers, uint32_t extra_create_flags, uint32_t extra_usage_flags,
                                      vr::SharedTextureHandle_t* out) = 0;
    virtual bool NewSharedVulkanBuffer(uint32_t size, uint32_t usage, vr::SharedTextureHandle_t* out) = 0;
    virtual bool NewSharedVulkanSemaphore(bool counting, vr::SharedTextureHandle_t* out) = 0;
    virtual bool RefResource(vr::SharedTextureHandle_t handle, uint64_t* new_ipc_handle) = 0;
    virtual bool UnrefResource(vr::SharedTextureHandle_t handle) = 0;
    virtual bool GetDmabufFormats(uint32_t* count, uint32_t* formats) = 0;
    virtual bool GetDmabufModifiers(vr::EVRApplicationType app, uint32_t drm_format, uint32_t* count,
                                    uint64_t* modifiers) = 0;
    virtual bool ImportDmabuf(vr::EVRApplicationType app, DmabufAttributes* attributes,
                              vr::SharedTextureHandle_t* out) = 0;
    virtual bool ReceiveSharedFd(uint64_t ipc_handle, int* out_fd) = 0;

protected:
    virtual ~IPCResourceManager() = default;
};

constexpr const char* kIPCResourceManagerVersion = "IVRIPCResourceManagerClient_004";

// The driver's interface list (IServerTrackedDeviceProvider::GetInterfaceVersions) with the
// resource manager at version 004: SteamVR hands a driver only the versions it declares, and the
// bundled header declares 001.
inline const char* const* interface_versions() {
    static const char* list[64]{};
    if (!list[0]) {
        size_t n = 0;
        for (const char* const* v = vr::k_InterfaceVersions; *v && n + 1 < std::size(list); ++v)
            list[n++] = std::strncmp(*v, "IVRIPCResourceManagerClient_", 28) == 0 ? kIPCResourceManagerVersion : *v;
    }
    return list;
}

// SteamVR's resource manager, or null if this SteamVR does not offer version 004.
inline IPCResourceManager* ipc_resource_manager() {
    vr::EVRInitError err = vr::VRInitError_None;
    void* p = vr::VRDriverContext()->GetGenericInterface(kIPCResourceManagerVersion, &err);
    return err == vr::VRInitError_None ? static_cast<IPCResourceManager*>(p) : nullptr;
}

}  // namespace ulnk::linux_vr
