// Linux, needs a GPU: allocates an exportable DMA-BUF image the way the driver does for SteamVR,
// clears it to a known colour and reads it back. Not a ctest (it needs a GPU); run by hand.
#include <cstdio>
#include <vector>

#include "linux/dmabuf_images.h"

using namespace openlink::linux_vr;

int main() {
    DmabufAllocator alloc;
    if (!alloc.init([](const std::string& m) { std::printf("%s\n", m.c_str()); })) return 1;
    const auto mods = alloc.supported_modifiers(VK_FORMAT_R8G8B8A8_SRGB);
    std::printf("vulkan offers %zu single-plane modifiers for R8G8B8A8_SRGB\n", mods.size());
    DmabufImage img;
    if (!alloc.create(2752, 2980, VK_FORMAT_R8G8B8A8_SRGB, {}, img)) return 2;  // linear
    std::printf("linear: fd %d stride %u\n", img.fd, img.stride);
    std::vector<uint8_t> px;
    const bool ok = alloc.read_back(img, px);
    std::printf("read back: %s, %zu bytes\n", ok ? "ok" : "FAILED", px.size());
    alloc.destroy(img);
    if (!mods.empty()) {
        DmabufImage tiled;
        if (!alloc.create(2752, 2980, VK_FORMAT_R8G8B8A8_SRGB, mods, tiled)) return 3;
        alloc.destroy(tiled);
    }
    return ok ? 0 : 4;
}
