// Linux: GPU images the SteamVR compositor renders into, allocated by the driver's own Vulkan device
// and exported as DMA-BUFs (VK_EXT_image_drm_format_modifier), so the same memory can be handed to
// SteamVR (IPCResourceManager::ImportDmabuf) and to the video encoder (VA-API imports DMA-BUFs).
//
// Status: used by the display probe, where SteamVR rendered into these images on one AMD GPU
// (RADV); tests/dmabuf_images_probe.cpp allocates and reads one back. See docs/linux-driver.md.
#pragma once

#include <vulkan/vulkan.h>

#include <cstdint>
#include <functional>
#include <string>
#include <vector>

namespace ulnk::linux_vr {

constexpr uint64_t kDrmModInvalid = 0x00ffffffffffffffULL;
constexpr uint64_t kDrmModLinear = 0;

// DRM fourcc for a Vulkan colour format, or 0 if it has none here. R8G8B8A8 in memory order is
// DRM_FORMAT_ABGR8888 (the fourcc names a little-endian 32-bit word).
uint32_t drm_format_for(VkFormat format);

struct DmabufImage {
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    int fd = -1;  // owned; the DMA-BUF
    uint32_t width = 0, height = 0;
    VkFormat format = VK_FORMAT_UNDEFINED;
    uint32_t drm_format = 0;
    uint64_t modifier = kDrmModInvalid;
    uint32_t offset = 0, stride = 0;
};

class DmabufAllocator {
public:
    using Log = std::function<void(const std::string&)>;

    DmabufAllocator() = default;
    DmabufAllocator(const DmabufAllocator&) = delete;
    DmabufAllocator& operator=(const DmabufAllocator&) = delete;
    ~DmabufAllocator();

    // Creates the Vulkan instance and device. False (with a log line) if the GPU lacks DMA-BUF export.
    bool init(Log sink);

    // Modifiers Vulkan can render into and export for `format`, single plane only.
    std::vector<uint64_t> supported_modifiers(VkFormat format) const;

    // Allocates one exportable image. `allowed` is the consumer's modifier list (SteamVR's
    // GetDmabufModifiers); an empty list or a lone DRM_FORMAT_MOD_INVALID means "linear only".
    bool create(uint32_t width, uint32_t height, VkFormat format, const std::vector<uint64_t>& allowed,
                DmabufImage& out);
    void destroy(DmabufImage& image);

    // Copies the image into `rgba` (width * height * 4 bytes, rows tightly packed), taking it from
    // and returning it to the foreign queue family (the compositor). Blocks until done. Diagnostic.
    bool read_back(const DmabufImage& image, std::vector<uint8_t>& rgba);
    // The reverse, for tests: fills the image from `rgba` (same layout) and hands it to the foreign
    // queue family as if the compositor had rendered it.
    bool upload(const DmabufImage& image, const std::vector<uint8_t>& rgba);

    VkDevice device() const { return device_; }
    // The GPU's DRM render node (/dev/dri/renderD...), or empty if Vulkan does not say.
    const std::string& render_node() const { return render_node_; }

private:
    void log(const std::string& s) const {
        if (log_) log_(s);
    }
    bool transfer(const DmabufImage& image, std::vector<uint8_t>& rgba, bool up);
    uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) const;

    Log log_;
    std::string render_node_;
    VkInstance instance_ = VK_NULL_HANDLE;
    VkPhysicalDevice physical_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    VkQueue queue_ = VK_NULL_HANDLE;
    uint32_t family_ = 0;
    VkCommandPool pool_ = VK_NULL_HANDLE;
    PFN_vkGetMemoryFdKHR get_memory_fd_ = nullptr;
    PFN_vkGetImageDrmFormatModifierPropertiesEXT get_modifier_ = nullptr;
};

}  // namespace ulnk::linux_vr
