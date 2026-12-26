#include "linux/dmabuf_images.h"

#include <unistd.h>

#include <algorithm>
#include <cstdio>
#include <cstring>

namespace openlink::linux_vr {

namespace {
constexpr uint32_t fourcc(char a, char b, char c, char d) {
    return uint32_t(uint8_t(a)) | uint32_t(uint8_t(b)) << 8 | uint32_t(uint8_t(c)) << 16 | uint32_t(uint8_t(d)) << 24;
}

std::string hex(uint64_t v) {
    char buf[24];
    std::snprintf(buf, sizeof(buf), "0x%llx", static_cast<unsigned long long>(v));
    return buf;
}

constexpr VkFormatFeatureFlags kNeeded =
    VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT | VK_FORMAT_FEATURE_TRANSFER_SRC_BIT;
constexpr VkImageUsageFlags kUsage =
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
}  // namespace

uint32_t drm_format_for(VkFormat format) {
    switch (format) {
    case VK_FORMAT_R8G8B8A8_UNORM:
    case VK_FORMAT_R8G8B8A8_SRGB:
        return fourcc('A', 'B', '2', '4');  // DRM_FORMAT_ABGR8888
    case VK_FORMAT_B8G8R8A8_UNORM:
    case VK_FORMAT_B8G8R8A8_SRGB:
        return fourcc('A', 'R', '2', '4');  // DRM_FORMAT_ARGB8888
    case VK_FORMAT_A2B10G10R10_UNORM_PACK32:
        return fourcc('A', 'B', '3', '0');  // DRM_FORMAT_ABGR2101010
    default:
        return 0;
    }
}

DmabufAllocator::~DmabufAllocator() {
    if (device_) {
        vkDeviceWaitIdle(device_);
        if (pool_) vkDestroyCommandPool(device_, pool_, nullptr);
        vkDestroyDevice(device_, nullptr);
    }
    if (instance_) vkDestroyInstance(instance_, nullptr);
}

bool DmabufAllocator::init(Log sink) {
    log_ = std::move(sink);
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "openlink-driver";
    app.apiVersion = VK_API_VERSION_1_2;
    VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    ici.pApplicationInfo = &app;
    if (vkCreateInstance(&ici, nullptr, &instance_) != VK_SUCCESS) {
        log("vulkan: no instance");
        return false;
    }

    uint32_t n = 0;
    vkEnumeratePhysicalDevices(instance_, &n, nullptr);
    std::vector<VkPhysicalDevice> devices(n);
    vkEnumeratePhysicalDevices(instance_, &n, devices.data());
    // A discrete GPU first, then an integrated one; never a CPU renderer.
    // With several GPUs, this should pick the one the compositor uses.
    for (VkPhysicalDeviceType want : {VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU, VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU}) {
        for (VkPhysicalDevice d : devices) {
            VkPhysicalDeviceProperties p;
            vkGetPhysicalDeviceProperties(d, &p);
            if (p.deviceType == want && !physical_) {
                physical_ = d;
                log(std::string("vulkan: using ") + p.deviceName);
            }
        }
    }
    if (!physical_) {
        log("vulkan: no GPU");
        return false;
    }

    uint32_t qn = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical_, &qn, nullptr);
    std::vector<VkQueueFamilyProperties> qf(qn);
    vkGetPhysicalDeviceQueueFamilyProperties(physical_, &qn, qf.data());
    family_ = UINT32_MAX;
    for (uint32_t i = 0; i < qn; ++i)
        if (qf[i].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) {
            family_ = i;
            break;
        }
    if (family_ == UINT32_MAX) {
        log("vulkan: no graphics or compute queue");
        return false;
    }

    const char* exts[] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME, VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
                          VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME, VK_EXT_QUEUE_FAMILY_FOREIGN_EXTENSION_NAME};
    uint32_t en = 0;
    vkEnumerateDeviceExtensionProperties(physical_, nullptr, &en, nullptr);
    std::vector<VkExtensionProperties> have(en);
    vkEnumerateDeviceExtensionProperties(physical_, nullptr, &en, have.data());
    for (const char* e : exts) {
        if (std::none_of(have.begin(), have.end(), [e](const VkExtensionProperties& p) { return std::strcmp(p.extensionName, e) == 0; })) {
            log(std::string("vulkan: missing device extension ") + e);
            return false;
        }
    }

    // The DRM render node of this GPU, so the video encoder opens the same one (a DMA-BUF from one
    // GPU does not import into another's encoder).
    if (std::any_of(have.begin(), have.end(), [](const VkExtensionProperties& p) {
            return std::strcmp(p.extensionName, VK_EXT_PHYSICAL_DEVICE_DRM_EXTENSION_NAME) == 0;
        })) {
        VkPhysicalDeviceDrmPropertiesEXT drm{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
        VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};
        p2.pNext = &drm;
        vkGetPhysicalDeviceProperties2(physical_, &p2);
        if (drm.hasRender) render_node_ = "/dev/dri/renderD" + std::to_string(drm.renderMinor);
    }

    const float priority = 1.f;
    VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    qci.queueFamilyIndex = family_;
    qci.queueCount = 1;
    qci.pQueuePriorities = &priority;
    VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    dci.queueCreateInfoCount = 1;
    dci.pQueueCreateInfos = &qci;
    dci.enabledExtensionCount = uint32_t(std::size(exts));
    dci.ppEnabledExtensionNames = exts;
    if (vkCreateDevice(physical_, &dci, nullptr, &device_) != VK_SUCCESS) {
        log("vulkan: no device");
        return false;
    }
    vkGetDeviceQueue(device_, family_, 0, &queue_);
    get_memory_fd_ = reinterpret_cast<PFN_vkGetMemoryFdKHR>(vkGetDeviceProcAddr(device_, "vkGetMemoryFdKHR"));
    get_modifier_ = reinterpret_cast<PFN_vkGetImageDrmFormatModifierPropertiesEXT>(
        vkGetDeviceProcAddr(device_, "vkGetImageDrmFormatModifierPropertiesEXT"));
    VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    pci.flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
    pci.queueFamilyIndex = family_;
    if (!get_memory_fd_ || !get_modifier_ || vkCreateCommandPool(device_, &pci, nullptr, &pool_) != VK_SUCCESS) {
        log("vulkan: device functions unavailable");
        return false;
    }
    return true;
}

std::vector<uint64_t> DmabufAllocator::supported_modifiers(VkFormat format) const {
    VkDrmFormatModifierPropertiesListEXT list{VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT};
    VkFormatProperties2 props{VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2};
    props.pNext = &list;
    vkGetPhysicalDeviceFormatProperties2(physical_, format, &props);
    std::vector<VkDrmFormatModifierPropertiesEXT> mods(list.drmFormatModifierCount);
    list.pDrmFormatModifierProperties = mods.data();
    vkGetPhysicalDeviceFormatProperties2(physical_, format, &props);
    std::vector<uint64_t> out;
    for (const auto& m : mods)
        if (m.drmFormatModifierPlaneCount == 1 && (m.drmFormatModifierTilingFeatures & kNeeded) == kNeeded)
            out.push_back(m.drmFormatModifier);
    return out;
}

uint32_t DmabufAllocator::memory_type(uint32_t bits, VkMemoryPropertyFlags want) const {
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(physical_, &mp);
    for (uint32_t i = 0; i < mp.memoryTypeCount; ++i)
        if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want) return i;
    return UINT32_MAX;
}

bool DmabufAllocator::create(uint32_t width, uint32_t height, VkFormat format, const std::vector<uint64_t>& allowed,
                             DmabufImage& out) {
    out = DmabufImage{};
    out.width = width;
    out.height = height;
    out.format = format;
    out.drm_format = drm_format_for(format);
    if (!out.drm_format) {
        log("dmabuf: no DRM format for Vulkan format " + std::to_string(int(format)));
        return false;
    }
    // Candidates: what Vulkan can do, limited to what the consumer accepts.
    std::vector<uint64_t> candidates;
    const bool linear_only = allowed.empty() || (allowed.size() == 1 && allowed[0] == kDrmModInvalid);
    for (uint64_t m : supported_modifiers(format)) {
        if (linear_only ? m == kDrmModLinear : std::find(allowed.begin(), allowed.end(), m) != allowed.end())
            candidates.push_back(m);
    }
    // Drop modifiers Vulkan cannot export at this size.
    std::vector<uint64_t> usable;
    for (uint64_t m : candidates) {
        VkPhysicalDeviceImageDrmFormatModifierInfoEXT mi{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT};
        mi.drmFormatModifier = m;
        mi.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
        VkPhysicalDeviceExternalImageFormatInfo ei{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO};
        ei.pNext = &mi;
        ei.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
        VkPhysicalDeviceImageFormatInfo2 fi{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2};
        fi.pNext = &ei;
        fi.format = format;
        fi.type = VK_IMAGE_TYPE_2D;
        fi.tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT;
        fi.usage = kUsage;
        VkExternalImageFormatProperties ep{VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
        VkImageFormatProperties2 fp{VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2};
        fp.pNext = &ep;
        if (vkGetPhysicalDeviceImageFormatProperties2(physical_, &fi, &fp) != VK_SUCCESS) continue;
        if (!(ep.externalMemoryProperties.externalMemoryFeatures & VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT)) continue;
        if (fp.imageFormatProperties.maxExtent.width < width || fp.imageFormatProperties.maxExtent.height < height)
            continue;
        usable.push_back(m);
    }
    if (usable.empty()) {
        log("dmabuf: no modifier both Vulkan and SteamVR accept");
        return false;
    }

    VkImageDrmFormatModifierListCreateInfoEXT ml{VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT};
    ml.drmFormatModifierCount = uint32_t(usable.size());
    ml.pDrmFormatModifiers = usable.data();
    VkExternalMemoryImageCreateInfo emi{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
    emi.pNext = &ml;
    emi.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
    VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
    ici.pNext = &emi;
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.format = format;
    ici.extent = {width, height, 1};
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT;
    ici.usage = kUsage;
    ici.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    ici.initialLayout = VK_IMAGE_LAYOUT_UNDEFINED;
    if (vkCreateImage(device_, &ici, nullptr, &out.image) != VK_SUCCESS) {
        log("dmabuf: vkCreateImage failed");
        return false;
    }

    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(device_, out.image, &req);
    VkMemoryDedicatedAllocateInfo ded{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO};
    ded.image = out.image;
    VkExportMemoryAllocateInfo exp{VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO};
    exp.pNext = &ded;
    exp.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
    VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    mai.pNext = &exp;
    mai.allocationSize = req.size;
    mai.memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (mai.memoryTypeIndex == UINT32_MAX || vkAllocateMemory(device_, &mai, nullptr, &out.memory) != VK_SUCCESS ||
        vkBindImageMemory(device_, out.image, out.memory, 0) != VK_SUCCESS) {
        log("dmabuf: memory allocation failed");
        destroy(out);
        return false;
    }

    VkMemoryGetFdInfoKHR gfi{VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR};
    gfi.memory = out.memory;
    gfi.handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
    VkImageDrmFormatModifierPropertiesEXT mp{VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT};
    if (get_memory_fd_(device_, &gfi, &out.fd) != VK_SUCCESS || get_modifier_(device_, out.image, &mp) != VK_SUCCESS) {
        log("dmabuf: export failed");
        destroy(out);
        return false;
    }
    out.modifier = mp.drmFormatModifier;
    VkImageSubresource sub{VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT, 0, 0};
    VkSubresourceLayout layout{};
    vkGetImageSubresourceLayout(device_, out.image, &sub, &layout);
    out.offset = uint32_t(layout.offset);
    out.stride = uint32_t(layout.rowPitch);
    log("dmabuf: " + std::to_string(width) + "x" + std::to_string(height) + " modifier " + hex(out.modifier) +
        " stride " + std::to_string(out.stride) + " (" + std::to_string(usable.size()) + " candidates)");
    return true;
}

void DmabufAllocator::destroy(DmabufImage& image) {
    if (image.fd >= 0) close(image.fd);
    if (image.image) vkDestroyImage(device_, image.image, nullptr);
    if (image.memory) vkFreeMemory(device_, image.memory, nullptr);
    image = DmabufImage{};
}

bool DmabufAllocator::read_back(const DmabufImage& image, std::vector<uint8_t>& rgba) {
    return transfer(image, rgba, false);
}

bool DmabufAllocator::upload(const DmabufImage& image, const std::vector<uint8_t>& rgba) {
    std::vector<uint8_t> copy = rgba;
    return transfer(image, copy, true);
}

bool DmabufAllocator::transfer(const DmabufImage& image, std::vector<uint8_t>& rgba, bool up) {
    const VkDeviceSize size = VkDeviceSize(image.width) * image.height * 4;
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    VkFence fence = VK_NULL_HANDLE;
    bool ok = false;

    if (up && rgba.size() < size) return false;
    VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    bci.size = size;
    bci.usage = up ? VK_BUFFER_USAGE_TRANSFER_SRC_BIT : VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    if (vkCreateBuffer(device_, &bci, nullptr, &buffer) == VK_SUCCESS) {
        VkMemoryRequirements req;
        vkGetBufferMemoryRequirements(device_, buffer, &req);
        VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        mai.allocationSize = req.size;
        mai.memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                                  VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
        cai.commandPool = pool_;
        cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
        cai.commandBufferCount = 1;
        VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
        if (mai.memoryTypeIndex != UINT32_MAX && vkAllocateMemory(device_, &mai, nullptr, &memory) == VK_SUCCESS &&
            vkBindBufferMemory(device_, buffer, memory, 0) == VK_SUCCESS &&
            vkAllocateCommandBuffers(device_, &cai, &cmd) == VK_SUCCESS &&
            vkCreateFence(device_, &fci, nullptr, &fence) == VK_SUCCESS) {
            VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
            begin.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
            vkBeginCommandBuffer(cmd, &begin);
            void* staging = nullptr;
            if (up) {
                if (vkMapMemory(device_, memory, 0, size, 0, &staging) != VK_SUCCESS) staging = nullptr;
                if (staging) {
                    std::memcpy(staging, rgba.data(), size_t(size));
                    vkUnmapMemory(device_, memory);
                }
            }
            // Acquire from the compositor (foreign queue), copy, release back. An upload discards
            // the old contents (layout UNDEFINED).
            const VkImageLayout copy_layout =
                up ? VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL : VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
            const VkAccessFlags copy_access = up ? VK_ACCESS_TRANSFER_WRITE_BIT : VK_ACCESS_TRANSFER_READ_BIT;
            VkImageMemoryBarrier b{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
            b.srcAccessMask = 0;
            b.dstAccessMask = copy_access;
            b.oldLayout = up ? VK_IMAGE_LAYOUT_UNDEFINED : VK_IMAGE_LAYOUT_GENERAL;
            b.newLayout = copy_layout;
            b.srcQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT;
            b.dstQueueFamilyIndex = family_;
            b.image = image.image;
            b.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
            vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, nullptr,
                                 0, nullptr, 1, &b);
            VkBufferImageCopy region{};
            region.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
            region.imageExtent = {image.width, image.height, 1};
            if (up)
                vkCmdCopyBufferToImage(cmd, buffer, image.image, copy_layout, 1, &region);
            else
                vkCmdCopyImageToBuffer(cmd, image.image, copy_layout, buffer, 1, &region);
            b.srcAccessMask = copy_access;
            b.dstAccessMask = 0;
            b.oldLayout = copy_layout;
            b.newLayout = VK_IMAGE_LAYOUT_GENERAL;
            b.srcQueueFamilyIndex = family_;
            b.dstQueueFamilyIndex = VK_QUEUE_FAMILY_FOREIGN_EXT;
            vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0,
                                 nullptr, 0, nullptr, 1, &b);
            vkEndCommandBuffer(cmd);
            VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};
            si.commandBufferCount = 1;
            si.pCommandBuffers = &cmd;
            void* mapped = nullptr;
            if (up && staging && vkQueueSubmit(queue_, 1, &si, fence) == VK_SUCCESS &&
                vkWaitForFences(device_, 1, &fence, VK_TRUE, 2'000'000'000ULL) == VK_SUCCESS) {
                ok = true;
            } else if (!up && vkQueueSubmit(queue_, 1, &si, fence) == VK_SUCCESS &&
                vkWaitForFences(device_, 1, &fence, VK_TRUE, 2'000'000'000ULL) == VK_SUCCESS &&
                vkMapMemory(device_, memory, 0, size, 0, &mapped) == VK_SUCCESS) {
                rgba.assign(static_cast<uint8_t*>(mapped), static_cast<uint8_t*>(mapped) + size);
                vkUnmapMemory(device_, memory);
                ok = true;
            }
        }
    }
    if (fence) vkDestroyFence(device_, fence, nullptr);
    if (cmd) vkFreeCommandBuffers(device_, pool_, 1, &cmd);
    if (buffer) vkDestroyBuffer(device_, buffer, nullptr);
    if (memory) vkFreeMemory(device_, memory, nullptr);
    if (!ok) log(up ? "dmabuf: upload failed" : "dmabuf: read back failed");
    return ok;
}

}  // namespace openlink::linux_vr
